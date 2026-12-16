use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mlua::serde::SerializeOptions;
use mlua::{Function, LuaSerdeExt, Table, Value};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::app::App;
use crate::compose::{
    ComposeProject, ContainerRef, ContainerState, check_service, compose, escape_dollars, log_tail,
    project_name, ps,
};
use crate::config::{EnvDef, ProcessDef, ServiceDef};
use crate::envfile::write_env_files;
use crate::graph::{NodeId, kind_function, used_owner};
use crate::plugins::{KindImpl, PluginError, call};
use crate::ready::wait_ready;
use crate::state::{EnvState, NodeState, NodeStatus, StateError, StateStore, create_private_dir};

use super::containers::{Holding, prune_holders};
use super::data::{DataStep, owned_name};
use super::kinds::{kind_args, set_snapshot_dir};
use super::runner::{Runners, runner_for};
use super::types::{Failure, NodeReport, ResetEntry, RunnerError};
use super::vars::{self, Exports};

const ALIVE_POLL: Duration = Duration::from_millis(200);
const SERVICE_POLL: Duration = Duration::from_secs(1);
const SERVICE_READY_SECS: u64 = 180;
const CONTAINER_LOG_TAIL_LINES: usize = 30;

pub(super) struct Run<'a> {
    pub app: &'a App,
    pub store: &'a StateStore,
    pub root: String,
    pub states: RefCell<BTreeMap<String, EnvState>>,
    pub exports: RefCell<Exports>,
    pub next_order: Cell<u64>,
    pub cancel: watch::Receiver<bool>,
    pub data: &'a DataStep,
    pub data_entries: RefCell<Vec<ResetEntry>>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn service_report(name: &str) -> NodeReport {
    NodeReport {
        name: name.to_string(),
        id: NodeId::Service(name.to_string()).to_string(),
        status: NodeStatus::Ready,
        runner: None,
        url: None,
    }
}

fn step_function(def: &ServiceDef, kind: &KindImpl, name: &str) -> Result<Function, Failure> {
    kind_function(kind, name)?
        .ok_or_else(|| Failure::node(format!("kind `{}` has no {name}", def.kind)))
}

fn rotate_log(log: &Path) -> std::io::Result<()> {
    if let Some(parent) = log.parent() {
        create_private_dir(parent)?;
    }
    let mut previous = log.as_os_str().to_owned();
    previous.push(".1");
    match std::fs::rename(log, PathBuf::from(previous)) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(err),
        _ => Ok(()),
    }
}

async fn watch_alive(
    runners: &Runners<'_>,
    runner: &str,
    handle: &serde_json::Value,
    flag: &Cell<bool>,
) -> RunnerError {
    loop {
        tokio::time::sleep(ALIVE_POLL).await;
        match runners.alive(runner, handle).await {
            Ok(alive) => flag.set(alive),
            Err(err) => return err,
        }
    }
}

impl Run<'_> {
    pub(super) fn log_path(&self, env: &str, name: &str) -> PathBuf {
        self.app
            .paths
            .state_dir
            .join("logs")
            .join(env)
            .join(format!("{name}.log"))
    }

    async fn cancelled(&self) {
        let mut cancel = self.cancel.clone();
        if cancel.wait_for(|stop| *stop).await.is_err() {
            std::future::pending::<()>().await;
        }
    }

    async fn cancellable<T>(
        &self,
        work: impl Future<Output = Result<T, Failure>>,
    ) -> Result<T, Failure> {
        tokio::select! {
            result = work => result,
            () = self.cancelled() => Err(Failure::Cancelled),
        }
    }

    pub(super) async fn exec(&self, id: &NodeId) -> Result<Option<NodeReport>, Failure> {
        match id {
            NodeId::Env(_) => Ok(None),
            NodeId::Service(name) => self.cancellable(self.service(name)).await,
            NodeId::Apply { service, env } => self.cancellable(self.apply(service, env)).await,
            NodeId::Late { service, env } => self.cancellable(self.late(service, env)).await,
            NodeId::Process { env, name } => self.process(env, name).await.map(Some),
        }
    }

    fn edit(&self, env: &str, change: impl FnOnce(&mut EnvState)) -> Result<(), StateError> {
        let mut states = self.states.borrow_mut();
        let Some(state) = states.get_mut(env) else {
            return Ok(());
        };
        change(state);
        self.store.write_env(state)
    }

    fn update_node(
        &self,
        env: &str,
        name: &str,
        change: impl FnOnce(&mut NodeState),
    ) -> Result<(), StateError> {
        self.edit(env, |state| {
            if let Some(node) = state.nodes.get_mut(name) {
                change(node);
            }
        })
    }

    pub(super) fn fail_starting_services(&self) -> Result<(), StateError> {
        let envs: Vec<String> = self.states.borrow().keys().cloned().collect();
        for env in envs {
            self.edit(&env, |state| {
                let starting = state
                    .nodes
                    .values_mut()
                    .filter(|node| node.runner.is_none() && node.status == NodeStatus::Starting);
                for node in starting {
                    node.status = NodeStatus::Failed;
                }
            })?;
        }
        Ok(())
    }

    fn kind_of(&self, service: &str) -> Result<(&ServiceDef, &KindImpl), Failure> {
        let def = self
            .app
            .config
            .services
            .get(service)
            .ok_or_else(|| Failure::node(format!("unknown service `{service}`")))?;
        let kind = self
            .app
            .registry
            .kinds
            .get(&def.kind)
            .ok_or_else(|| Failure::node(format!("unknown kind `{}`", def.kind)))?;
        Ok((def, kind))
    }

    fn kind_args(
        &self,
        def: &ServiceDef,
        kind: &KindImpl,
        env: &str,
    ) -> Result<(Table, Table), Failure> {
        Ok(kind_args(self.app, self.store, def, kind, env)?)
    }

    fn contribution(&self, env: &str, service: &str) -> Value {
        self.app
            .config
            .envs
            .get(env)
            .and_then(|env| env.contributions.get(service))
            .map_or(Value::Nil, |table| Value::Table(table.clone()))
    }

    fn requiring(&self, service: &str) -> Vec<String> {
        let config = &self.app.config;
        self.states
            .borrow()
            .keys()
            .filter(|env| {
                config
                    .envs
                    .get(*env)
                    .is_some_and(|def| def.requires.iter().any(|name| name == service))
            })
            .cloned()
            .collect()
    }

    fn record_service(
        &self,
        name: &str,
        envs: &[String],
        change: impl Fn(&mut NodeState),
    ) -> Result<(), StateError> {
        let id = NodeId::Service(name.to_string()).to_string();
        let order = self.next_order.get();
        self.next_order.set(order + 1);
        for env in envs {
            self.edit(env, |state| {
                let node = state.nodes.entry(id.clone()).or_insert_with(|| NodeState {
                    id: id.clone(),
                    status: NodeStatus::Starting,
                    runner: None,
                    handle: serde_json::Value::Null,
                    url: None,
                    log: None,
                    stop_grace_secs: 0,
                    started_at_ms: now_ms(),
                    start_order: order,
                });
                change(node);
            })?;
        }
        Ok(())
    }

    fn used_owner_of(&self, env: &str, service: &str) -> Option<String> {
        self.app
            .config
            .envs
            .get(env)?
            .contributions
            .get(service)
            .and_then(used_owner)
    }

    async fn service(&self, name: &str) -> Result<Option<NodeReport>, Failure> {
        let (def, kind) = self.kind_of(name)?;
        let holders = self.requiring(name);
        if def.shared {
            self.instance(def, kind, &self.root, &holders).await?;
            return Ok(Some(service_report(name)));
        }
        let (owners, users): (Vec<String>, Vec<String>) = holders
            .into_iter()
            .partition(|env| self.used_owner_of(env, name).is_none());
        for env in &owners {
            self.instance(def, kind, env, std::slice::from_ref(env))
                .await?;
        }
        let used: BTreeSet<String> = users
            .iter()
            .filter_map(|env| self.used_owner_of(env, name))
            .collect();
        for owner in &used {
            self.owner_running(def, kind, owner).await?;
        }
        Ok(Some(service_report(name)))
    }

    async fn owner_running(
        &self,
        def: &ServiceDef,
        kind: &KindImpl,
        owner: &str,
    ) -> Result<(), Failure> {
        let (svc, ctx) = self.kind_args(def, kind, owner)?;
        if self.fragment(kind, &svc, &ctx).await?.is_none() {
            return Ok(());
        }
        let container = ContainerRef {
            project: project_name(def, owner),
            service: def.name.clone(),
            shared: false,
            keep: def.keep,
        };
        let running = self.container_state(&container).await?;
        if running.is_some_and(|state| state.running()) {
            return Ok(());
        }
        Err(Failure::node(format!(
            "service `{}` of env `{owner}` is not running; run `coxia up {owner}` first",
            def.name
        )))
    }

    async fn instance(
        &self,
        def: &ServiceDef,
        kind: &KindImpl,
        env: &str,
        records: &[String],
    ) -> Result<(), Failure> {
        self.record_service(&def.name, records, |node| {
            node.status = NodeStatus::Starting
        })?;
        let result = self.bring_up(def, kind, env, records).await;
        let status = match result {
            Ok(()) => NodeStatus::Ready,
            Err(_) => NodeStatus::Failed,
        };
        self.record_service(&def.name, records, |node| node.status = status)?;
        result
    }

    async fn bring_up(
        &self,
        def: &ServiceDef,
        kind: &KindImpl,
        env: &str,
        records: &[String],
    ) -> Result<(), Failure> {
        let (svc, ctx) = self.kind_args(def, kind, env)?;
        let container = match self.fragment(kind, &svc, &ctx).await? {
            Some(fragment) => Some(self.start_container(def, env, records, fragment).await?),
            None => None,
        };
        self.wait_service(def, kind, (&svc, &ctx), container.as_ref())
            .await
    }

    async fn fragment(
        &self,
        kind: &KindImpl,
        svc: &Table,
        ctx: &Table,
    ) -> Result<Option<serde_json::Value>, Failure> {
        let Some(fragment) = kind_function(kind, "fragment")? else {
            return Ok(None);
        };
        let args = (svc.clone(), ctx.clone());
        let table: Option<Table> = call(&fragment, &kind.plugin, "fragment", args).await?;
        let Some(table) = table else {
            return Ok(None);
        };
        let json = self
            .app
            .lua
            .from_value(Value::Table(table))
            .map_err(|source| PluginError::Lua {
                plugin: kind.plugin.clone(),
                source,
            })?;
        Ok(Some(json))
    }

    async fn start_container(
        &self,
        def: &ServiceDef,
        env: &str,
        records: &[String],
        fragment: serde_json::Value,
    ) -> Result<ContainerRef, Failure> {
        let container = ContainerRef {
            project: project_name(def, env),
            service: def.name.clone(),
            shared: def.shared,
            keep: def.keep,
        };
        let fragment = escape_dollars(fragment);
        let state_dir = &self.app.paths.state_dir;
        let staged = ComposeProject::open(state_dir, &container.project)?;
        check_service(&staged, &container.service, &fragment).await?;
        let mut project = ComposeProject::open(state_dir, &container.project)?;
        project.services.insert(container.service.clone(), fragment);
        project.write()?;
        let handle = container.handle();
        self.record_service(&def.name, records, |node| node.handle = handle.clone())?;
        if container.shared {
            let runners = Runners::new(self.app, self.store);
            let holding = Holding::Join(records);
            prune_holders(&runners, self.store, &container.service, holding).await?;
        }
        if std::io::stderr().is_terminal() {
            eprintln!(
                "{}: starting container (first run pulls the image)",
                container.service
            );
        }
        compose(&project, &["up", "-d", &container.service]).await?;
        Ok(container)
    }

    async fn wait_service(
        &self,
        def: &ServiceDef,
        kind: &KindImpl,
        (svc, ctx): (&Table, &Table),
        container: Option<&ContainerRef>,
    ) -> Result<(), Failure> {
        let Some(ready) = kind_function(kind, "ready")? else {
            return Ok(());
        };
        let timeout = match def.options.get::<Option<u64>>("ready_timeout")? {
            Some(timeout) => timeout,
            None => kind
                .table
                .get::<Option<u64>>("ready_timeout")?
                .unwrap_or(SERVICE_READY_SECS),
        };
        let started = Instant::now();
        loop {
            let ok: bool = call(&ready, &kind.plugin, "ready", (svc.clone(), ctx.clone())).await?;
            if ok {
                return Ok(());
            }
            if let Some(container) = container
                && let Some(state) = self.container_state(container).await?
                && state.exited()
            {
                let reason = "the container exited before it was ready";
                return Err(self.container_failure(container, reason).await);
            }
            if started.elapsed() >= Duration::from_secs(timeout) {
                let reason = format!("not ready after {timeout}s");
                return Err(match container {
                    Some(container) => self.container_failure(container, &reason).await,
                    None => Failure::node(reason),
                });
            }
            tokio::time::sleep(SERVICE_POLL).await;
        }
    }

    async fn container_state(
        &self,
        container: &ContainerRef,
    ) -> Result<Option<ContainerState>, Failure> {
        let project = ComposeProject::open(&self.app.paths.state_dir, &container.project)?;
        let states = ps(&project).await?;
        Ok(states
            .into_iter()
            .find(|state| state.service == container.service))
    }

    async fn container_failure(&self, container: &ContainerRef, reason: &str) -> Failure {
        let tail = match ComposeProject::open(&self.app.paths.state_dir, &container.project) {
            Ok(project) => log_tail(&project, &container.service, CONTAINER_LOG_TAIL_LINES).await,
            Err(err) => Err(err),
        };
        Failure::Node {
            reason: reason.to_string(),
            log_tail: tail
                .unwrap_or_else(|err| vec![format!("cannot read the container log: {err}")]),
        }
    }

    async fn apply(&self, service: &str, env: &str) -> Result<Option<NodeReport>, Failure> {
        let (def, kind) = self.kind_of(service)?;
        let (svc, ctx) = self.kind_args(def, kind, env)?;
        let contribution = self.contribution(env, service);
        if let Value::Table(table) = &contribution
            && env == self.root
            && self.data.selects(service)
            && used_owner(table).is_none()
        {
            self.data_step(def, kind, (&svc, table, &ctx)).await?;
        }
        if let (Some(apply), false) = (kind_function(kind, "apply")?, contribution.is_nil()) {
            let args = (svc.clone(), contribution.clone(), ctx.clone());
            call::<()>(&apply, &kind.plugin, "apply", args).await?;
        }
        let exported = match kind_function(kind, "exports")? {
            Some(exports) => {
                let args = (svc, contribution, ctx);
                call::<Option<Table>>(&exports, &kind.plugin, "exports", args).await?
            }
            None => None,
        };
        let table = match exported {
            Some(table) => table,
            None => self.app.lua.create_table()?,
        };
        self.exports
            .borrow_mut()
            .insert((service.to_string(), env.to_string()), Value::Table(table));
        Ok(None)
    }

    async fn data_step(
        &self,
        def: &ServiceDef,
        kind: &KindImpl,
        (svc, c, ctx): (&Table, &Table, &Table),
    ) -> Result<(), Failure> {
        match self.data {
            DataStep::None => return Ok(()),
            DataStep::Reset { .. } => {
                let reset = step_function(def, kind, "reset")?;
                let args = (svc.clone(), c.clone(), ctx.clone());
                call::<()>(&reset, &kind.plugin, "reset", args).await?;
            }
            DataStep::Restore(plan) => {
                let restore = step_function(def, kind, "restore")?;
                set_snapshot_dir(&self.app.lua, ctx, &plan.service_dir(&def.name)?)?;
                let saved = &plan.manifest.services[&def.name].saved;
                let options = SerializeOptions::new()
                    .serialize_none_to_null(false)
                    .serialize_unit_to_null(false);
                let saved = self.app.lua.to_value_with(saved, options)?;
                let args = (svc.clone(), c.clone(), ctx.clone(), saved);
                call::<()>(&restore, &kind.plugin, "restore", args).await?;
            }
        }
        let name = owned_name(kind, c, &self.root)?;
        self.data_entries.borrow_mut().push(ResetEntry {
            service: def.name.clone(),
            kind: def.kind.clone(),
            name,
        });
        Ok(())
    }

    async fn late(&self, service: &str, env: &str) -> Result<Option<NodeReport>, Failure> {
        let (def, kind) = self.kind_of(service)?;
        let Some(late) = kind_function(kind, "late")? else {
            return Ok(None);
        };
        let (svc, ctx) = self.kind_args(def, kind, env)?;
        let args = (svc, self.contribution(env, service), ctx);
        call::<()>(&late, &kind.plugin, "late", args).await?;
        Ok(None)
    }

    pub(super) async fn summary(&self, env: &EnvDef) -> Result<Vec<String>, Failure> {
        let mut lines = Vec::new();
        for name in &env.requires {
            let Ok((def, kind)) = self.kind_of(name) else {
                continue;
            };
            let Some(summary) = kind_function(kind, "summary")? else {
                continue;
            };
            let owner = env
                .contributions
                .get(name)
                .and_then(used_owner)
                .unwrap_or_else(|| env.name.clone());
            let (svc, ctx) = self.kind_args(def, kind, &owner)?;
            let args = (svc, self.contribution(&owner, name), ctx);
            let more: Option<Vec<String>> = call(&summary, &kind.plugin, "summary", args).await?;
            lines.extend(more.unwrap_or_default());
        }
        Ok(lines)
    }

    async fn process(&self, env: &str, name: &str) -> Result<NodeReport, Failure> {
        let log = self.log_path(env, name);
        self.process_in(env, name, &log).await
    }

    async fn process_in(&self, env: &str, name: &str, log: &Path) -> Result<NodeReport, Failure> {
        let env_def = &self.app.config.envs[env];
        let def = &env_def.processes[name];
        let runners = Runners::new(self.app, self.store);
        let existing = self
            .states
            .borrow()
            .get(env)
            .and_then(|state| state.nodes.get(name))
            .cloned();
        let live = match existing {
            Some(node) => self.live(&runners, node).await?,
            None => None,
        };
        let (runner, handle, ready) = match live {
            Some(live) => live,
            None => {
                let runner = self.runner_for(env_def, def);
                let handle = self.start(&runners, env_def, def, &runner, log).await?;
                (runner, handle, false)
            }
        };
        if !ready {
            let waited = self
                .cancellable(self.wait_ready(&runners, def, &runner, &handle, log))
                .await;
            if let Err(failure) = waited {
                if !matches!(failure, Failure::Cancelled) {
                    self.update_node(env, name, |node| node.status = NodeStatus::Failed)?;
                }
                return Err(failure.with_tail(log));
            }
            self.update_node(env, name, |node| node.status = NodeStatus::Ready)?;
        }
        Ok(NodeReport {
            name: name.to_string(),
            id: NodeId::Process {
                env: env.to_string(),
                name: name.to_string(),
            }
            .to_string(),
            status: NodeStatus::Ready,
            runner: Some(runner),
            url: def.url.clone(),
        })
    }

    fn runner_for(&self, env: &EnvDef, def: &ProcessDef) -> String {
        runner_for(self.app, env, def)
    }

    async fn live(
        &self,
        runners: &Runners<'_>,
        node: NodeState,
    ) -> Result<Option<(String, serde_json::Value, bool)>, Failure> {
        let Some(runner) = node.runner else {
            return Ok(None);
        };
        if node.handle.is_null() || node.status == NodeStatus::Stopped {
            return Ok(None);
        }
        if !runners.alive(&runner, &node.handle).await? {
            return Ok(None);
        }
        let ready = node.status == NodeStatus::Ready;
        Ok(Some((runner, node.handle, ready)))
    }

    fn unless_cancelled(&self) -> Result<(), Failure> {
        if *self.cancel.borrow() {
            return Err(Failure::Cancelled);
        }
        Ok(())
    }

    async fn start(
        &self,
        runners: &Runners<'_>,
        env_def: &EnvDef,
        def: &ProcessDef,
        runner: &str,
        log: &Path,
    ) -> Result<serde_json::Value, Failure> {
        self.unless_cancelled()?;
        let exports = self.exports.borrow().clone();
        let vars = vars::resolve(self.app, &exports, env_def, def).await?;
        self.unless_cancelled()?;
        write_env_files(def, &vars)?;
        rotate_log(log)?;
        let proc = self.app.lua.create_table()?;
        proc.set("env", env_def.name.as_str())?;
        proc.set("name", def.name.as_str())?;
        proc.set("cwd", def.path.display().to_string())?;
        proc.set("run", def.run.as_str())?;
        proc.set("vars", self.app.lua.create_table_from(vars)?)?;
        proc.set("log", log.display().to_string())?;
        let (env, name) = (env_def.name.as_str(), def.name.as_str());
        let order = self.next_order.get();
        self.next_order.set(order + 1);
        let node = NodeState {
            id: NodeId::Process {
                env: env.to_string(),
                name: name.to_string(),
            }
            .to_string(),
            status: NodeStatus::Starting,
            runner: Some(runner.to_string()),
            handle: serde_json::Value::Null,
            url: def.url.clone(),
            log: Some(log.to_path_buf()),
            stop_grace_secs: def.grace.as_secs_f64().ceil() as u64,
            started_at_ms: now_ms(),
            start_order: order,
        };
        self.edit(env, |state| {
            state.nodes.insert(name.to_string(), node);
        })?;
        match runners.start(runner, proc).await {
            Ok(handle) => {
                self.update_node(env, name, |node| node.handle = handle.clone())?;
                Ok(handle)
            }
            Err(err) => {
                self.update_node(env, name, |node| node.status = NodeStatus::Failed)?;
                Err(Failure::from(err).with_tail(log))
            }
        }
    }

    async fn wait_ready(
        &self,
        runners: &Runners<'_>,
        def: &ProcessDef,
        runner: &str,
        handle: &serde_json::Value,
        log: &Path,
    ) -> Result<(), Failure> {
        let Some(check) = &def.ready else {
            return Ok(());
        };
        let alive = Cell::new(true);
        tokio::select! {
            result = wait_ready(check, log, || alive.get()) => Ok(result?),
            err = watch_alive(runners, runner, handle, &alive) => Err(err.into()),
        }
    }
}
