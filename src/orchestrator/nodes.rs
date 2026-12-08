use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mlua::{Function, Table, Value};
use tokio::sync::watch;
use tokio::time::Instant;

use crate::app::App;
use crate::config::{EnvDef, ProcessDef, ServiceDef};
use crate::envfile::write_env_files;
use crate::graph::{NodeId, used_owner};
use crate::plugins::{KindImpl, PluginError, call};
use crate::ready::wait_ready;
use crate::state::{EnvState, NodeState, NodeStatus, StateError, StateStore};

use super::runner::{Runners, plugin_context};
use super::types::{Failure, NodeReport, RunnerError};
use super::vars::{self, Exports};

const ALIVE_POLL: Duration = Duration::from_millis(200);
const SERVICE_POLL: Duration = Duration::from_secs(1);
const SERVICE_READY_SECS: u64 = 180;

pub(super) struct Run<'a> {
    pub app: &'a App,
    pub store: &'a StateStore,
    pub root: String,
    pub states: RefCell<BTreeMap<String, EnvState>>,
    pub exports: RefCell<Exports>,
    pub next_order: Cell<u64>,
    pub cancel: watch::Receiver<bool>,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as u64)
}

fn project(service: &ServiceDef, env: &str) -> String {
    if service.shared {
        return "coxia-shared".to_string();
    }
    format!("coxia-{}", env.replace([':', '.'], "-"))
}

fn kind_function(kind: &KindImpl, name: &str) -> Result<Option<Function>, PluginError> {
    kind.table
        .get::<Option<Function>>(name)
        .map_err(|source| PluginError::Lua {
            plugin: kind.plugin.clone(),
            source,
        })
}

fn rotate_log(log: &Path) -> std::io::Result<()> {
    if let Some(parent) = log.parent() {
        std::fs::create_dir_all(parent)?;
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
        let svc = self.app.lua.create_table()?;
        svc.set("name", def.name.as_str())?;
        svc.set("options", def.options.clone())?;
        svc.set("project", project(def, env))?;
        let ctx = plugin_context(self.app, self.store, &kind.plugin, Some(env))?;
        Ok((svc, ctx))
    }

    fn contribution(&self, env: &str, service: &str) -> Value {
        self.app
            .config
            .envs
            .get(env)
            .and_then(|env| env.contributions.get(service))
            .map_or(Value::Nil, |table| Value::Table(table.clone()))
    }

    fn record_service(&self, name: &str, status: NodeStatus) -> Result<(), StateError> {
        let id = NodeId::Service(name.to_string()).to_string();
        let order = self.next_order.get();
        self.next_order.set(order + 1);
        let envs: Vec<String> = self.states.borrow().keys().cloned().collect();
        for env in envs {
            let requires = self
                .app
                .config
                .envs
                .get(&env)
                .is_some_and(|def| def.requires.iter().any(|required| required == name));
            if !requires {
                continue;
            }
            self.edit(&env, |state| {
                let node = state.nodes.entry(id.clone()).or_insert_with(|| NodeState {
                    id: id.clone(),
                    status,
                    runner: None,
                    handle: serde_json::Value::Null,
                    url: None,
                    log: None,
                    stop_grace_secs: 0,
                    started_at_ms: now_ms(),
                    start_order: order,
                });
                node.status = status;
            })?;
        }
        Ok(())
    }

    async fn service(&self, name: &str) -> Result<Option<NodeReport>, Failure> {
        self.record_service(name, NodeStatus::Starting)?;
        let result = self.service_ready(name).await;
        match &result {
            Ok(_) => self.record_service(name, NodeStatus::Ready)?,
            Err(_) => self.record_service(name, NodeStatus::Failed)?,
        }
        result
    }

    async fn service_ready(&self, name: &str) -> Result<Option<NodeReport>, Failure> {
        let (def, kind) = self.kind_of(name)?;
        let report = NodeReport {
            name: name.to_string(),
            id: NodeId::Service(name.to_string()).to_string(),
            status: NodeStatus::Ready,
            runner: None,
            url: None,
        };
        let Some(ready) = kind_function(kind, "ready")? else {
            return Ok(Some(report));
        };
        let (svc, ctx) = self.kind_args(def, kind, &self.root)?;
        let timeout = def
            .options
            .get::<Option<u64>>("ready_timeout")?
            .unwrap_or(SERVICE_READY_SECS);
        let started = Instant::now();
        loop {
            let ok: bool = call(&ready, &kind.plugin, "ready", (svc.clone(), ctx.clone())).await?;
            if ok {
                return Ok(Some(report));
            }
            if started.elapsed() >= Duration::from_secs(timeout) {
                return Err(Failure::node(format!("not ready after {timeout}s")));
            }
            tokio::time::sleep(SERVICE_POLL).await;
        }
    }

    async fn apply(&self, service: &str, env: &str) -> Result<Option<NodeReport>, Failure> {
        let (def, kind) = self.kind_of(service)?;
        let (svc, ctx) = self.kind_args(def, kind, env)?;
        let contribution = self.contribution(env, service);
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
        self.process_in(env, name, &log)
            .await
            .map_err(|failure| failure.with_tail(&log))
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
                return Err(failure);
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
        def.runner
            .clone()
            .or_else(|| env.runner.clone())
            .unwrap_or_else(|| self.app.config.settings.runner.clone())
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

    async fn start(
        &self,
        runners: &Runners<'_>,
        env_def: &EnvDef,
        def: &ProcessDef,
        runner: &str,
        log: &Path,
    ) -> Result<serde_json::Value, Failure> {
        let exports = self.exports.borrow().clone();
        let vars = vars::resolve(self.app, &exports, env_def, def).await?;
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
                Err(err.into())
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
