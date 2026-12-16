use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;

use std::time::Duration;

use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::watch;

use crate::app::App;
use crate::graph::{Graph, NodeId};
use crate::lua::{Phase, set_phase};
use crate::plugins::PluginError;
use crate::state::{EnvSnapshot, EnvState, StateStore};

use super::data::{UpOptions, clear_for_data};
use super::hooks::{HookEvent, env_snapshot, run_after_hooks, run_hooks};
use super::nodes::Run;
use super::runner::Runners;
use super::types::{Failure, NodeReport, UpError, UpReport};

type Outcome = Result<Option<NodeReport>, Failure>;

type Task<'a> = Pin<Box<dyn Future<Output = Outcome> + 'a>>;

struct Pool<'a> {
    tasks: Vec<(NodeId, Task<'a>)>,
}

impl<'a> Pool<'a> {
    fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    fn push(&mut self, id: NodeId, task: impl Future<Output = Outcome> + 'a) {
        self.tasks.push((id, Box::pin(task)));
    }

    async fn next(&mut self) -> (NodeId, Outcome) {
        poll_fn(|cx| {
            for index in 0..self.tasks.len() {
                if let Poll::Ready(outcome) = self.tasks[index].1.as_mut().poll(cx) {
                    let (id, _) = self.tasks.swap_remove(index);
                    return Poll::Ready((id, outcome));
                }
            }
            Poll::Pending
        })
        .await
    }
}

fn has_shared_service(app: &App, graph: &Graph) -> bool {
    graph.nodes().any(|node| match node {
        NodeId::Service(name) => app.config.services.get(name).is_some_and(|def| def.shared),
        _ => false,
    })
}

fn required_envs(app: &App, graph: &Graph, env: &str) -> Vec<String> {
    let known = graph.envs();
    app.config.envs[env]
        .requires
        .iter()
        .filter(|name| known.contains(name))
        .cloned()
        .collect()
}

fn snapshots(app: &App, graph: &Graph) -> Result<BTreeMap<String, EnvSnapshot>, PluginError> {
    graph
        .envs()
        .into_iter()
        .map(|name| {
            let snapshot = env_snapshot(app, &app.config.envs[&name])?;
            Ok((name, snapshot))
        })
        .collect()
}

async fn prepare(
    app: &App,
    store: &StateStore,
    graph: &Graph,
    root: &str,
    snapshots: &BTreeMap<String, EnvSnapshot>,
) -> Result<BTreeMap<String, EnvState>, UpError> {
    let members: BTreeSet<String> = graph.envs().into_iter().collect();
    let mut states = BTreeMap::new();
    for name in &members {
        let mut state = store.read_env(name)?.unwrap_or_else(|| EnvState::new(name));
        state.snapshot = snapshots[name].clone();
        states.insert(name.clone(), state);
    }
    let runners = Runners::new(app, store);
    let mut running = BTreeSet::new();
    for (name, state) in &states {
        if runners.env_alive(state).await? {
            running.insert(name.clone());
        }
    }
    for state in states.values_mut() {
        let mut kept = Vec::new();
        for holder in std::mem::take(&mut state.held_by) {
            if members.contains(&holder) || runners.env_live(&holder).await? {
                kept.push(holder);
            }
        }
        state.held_by = kept;
    }
    for name in &members {
        for required in required_envs(app, graph, name) {
            let held = states.get_mut(&required).expect("required env has a state");
            if !held.held_by.contains(name) {
                held.held_by.push(name.clone());
            }
            if !running.contains(&required) && held.started_for.is_none() {
                held.started_for = Some(name.clone());
            }
            let holder = states.get_mut(name).expect("env has a state");
            if !holder.holds.contains(&required) {
                holder.holds.push(required);
            }
        }
    }
    if let Some(state) = states.get_mut(root) {
        state.started_for = None;
    }
    for state in states.values() {
        store.write_env(state)?;
    }
    Ok(states)
}

async fn brought_up(
    app: &App,
    store: &StateStore,
    graph: &Graph,
    root: &str,
) -> Result<Vec<String>, UpError> {
    let runners = Runners::new(app, store);
    let mut members = graph.envs();
    members.sort();
    let mut brought = Vec::new();
    for name in members.into_iter().filter(|name| name != root) {
        let running = match store.read_env(&name)? {
            Some(state) => runners.env_alive(&state).await?,
            None => false,
        };
        if !running {
            brought.push(name);
        }
    }
    brought.push(root.to_string());
    Ok(brought)
}

async fn signal_pending(interrupt: &mut Signal) -> bool {
    tokio::time::timeout(Duration::ZERO, interrupt.recv())
        .await
        .is_ok()
}

fn first_order(states: &BTreeMap<String, EnvState>) -> u64 {
    states
        .values()
        .flat_map(|state| state.nodes.values())
        .map(|node| node.start_order)
        .max()
        .map_or(1, |last| last + 1)
}

pub async fn up(app: &App, env: &str, options: &UpOptions) -> Result<UpReport, UpError> {
    set_phase(&app.lua, Phase::Running);
    let graph = Graph::build(app, env)?;
    let snapshots = snapshots(app, &graph)?;
    let store = StateStore::open(&app.paths)?;
    let mut names = graph.envs();
    names.sort();
    let _locks = names
        .iter()
        .map(|name| store.lock_env(name))
        .collect::<Result<Vec<_>, _>>()?;
    let _shared = match has_shared_service(app, &graph) {
        true => Some(store.lock_shared()?),
        false => None,
    };
    if let Some(services) = options.data.services() {
        clear_for_data(app, &store, env, &services).await?;
    }
    let origins: Vec<_> = names
        .iter()
        .filter_map(|name| app.config.envs[name].rule.clone())
        .collect();
    store.record_instances(&origins)?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(UpError::Signal)?;
    let brought = brought_up(app, &store, &graph, env).await?;
    for name in &brought {
        run_hooks(app, &store, HookEvent::BeforeUp, (name, &snapshots[name])).await?;
    }
    let states = prepare(app, &store, &graph, env, &snapshots).await?;
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let run = Run {
        app,
        store: &store,
        root: env.to_string(),
        next_order: Cell::new(first_order(&states)),
        states: RefCell::new(states),
        exports: RefCell::new(BTreeMap::new()),
        cancel: cancel_rx,
        data: &options.data,
        data_entries: RefCell::new(Vec::new()),
    };

    let order = graph.order();
    let mut waiting = order.clone();
    let mut done: BTreeSet<NodeId> = BTreeSet::new();
    let mut reports: BTreeMap<NodeId, NodeReport> = BTreeMap::new();
    let mut pool = Pool { tasks: Vec::new() };
    let mut failure: Option<(NodeId, Failure)> = None;
    let mut interrupted = false;
    loop {
        if !interrupted && signal_pending(&mut interrupt).await {
            interrupted = true;
            let _ = cancel_tx.send(true);
        }
        if failure.is_none() && !interrupted {
            let (ready, rest) = waiting
                .into_iter()
                .partition(|id| graph.deps(id).iter().all(|dep| done.contains(dep)));
            waiting = rest;
            for id in ready {
                let task = {
                    let (run, id) = (&run, id.clone());
                    async move { run.exec(&id).await }
                };
                pool.push(id, task);
            }
        }
        if pool.is_empty() {
            break;
        }
        tokio::select! {
            (id, outcome) = pool.next() => match outcome {
                Ok(report) => {
                    done.insert(id.clone());
                    reports.extend(report.map(|report| (id, report)));
                }
                Err(Failure::Cancelled) => {}
                Err(err) => {
                    let _ = cancel_tx.send(true);
                    failure.get_or_insert((id, err));
                }
            },
            _ = interrupt.recv() => {
                if interrupted {
                    run.fail_starting_services()?;
                    return Err(UpError::Interrupted { env: env.to_string() });
                }
                interrupted = true;
                let _ = cancel_tx.send(true);
            }
        }
    }

    if interrupted {
        run.fail_starting_services()?;
        return Err(UpError::Interrupted {
            env: env.to_string(),
        });
    }
    if failure.is_some() {
        run.fail_starting_services()?;
    }
    match failure {
        Some((id, Failure::Node { reason, log_tail })) => {
            return Err(UpError::NodeFailed {
                node: id.to_string(),
                reason,
                log_tail,
            });
        }
        Some((id, Failure::EnvFile(source))) => {
            return Err(UpError::EnvFile {
                node: id.to_string(),
                source,
            });
        }
        _ => {}
    }
    let summary = run
        .summary(&app.config.envs[env])
        .await
        .map_err(|failure| UpError::NodeFailed {
            node: format!("summary of {env}"),
            reason: match failure {
                Failure::Node { reason, .. } => reason,
                Failure::EnvFile(err) => err.to_string(),
                Failure::Cancelled => "cancelled".to_string(),
            },
            log_tail: Vec::new(),
        })?;
    let brought: Vec<(String, EnvSnapshot)> = brought
        .into_iter()
        .map(|name| {
            let snapshot = snapshots[&name].clone();
            (name, snapshot)
        })
        .collect();
    let hook_failures = run_after_hooks(app, &store, HookEvent::AfterUp, &brought).await;
    let nodes = order.iter().filter_map(|id| reports.remove(id)).collect();
    let mut data = run.data_entries.take();
    data.sort_by(|left, right| left.service.cmp(&right.service));
    Ok(UpReport {
        env: env.to_string(),
        nodes,
        summary,
        data,
        hook_failures,
    })
}
