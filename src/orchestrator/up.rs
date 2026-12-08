use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::future::poll_fn;
use std::pin::Pin;
use std::task::Poll;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::watch;

use crate::app::App;
use crate::graph::{Graph, NodeId};
use crate::lua::{Phase, set_phase};
use crate::state::{EnvState, StateStore};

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

fn required_envs(app: &App, graph: &Graph, env: &str) -> Vec<String> {
    let known = graph.envs();
    app.config.envs[env]
        .requires
        .iter()
        .filter(|name| known.contains(name))
        .cloned()
        .collect()
}

async fn running_before(
    app: &App,
    store: &StateStore,
    states: &BTreeMap<String, EnvState>,
) -> Result<BTreeSet<String>, UpError> {
    let runners = Runners::new(app, store);
    let mut running = BTreeSet::new();
    for (name, state) in states {
        for node in state.nodes.values() {
            let Some(runner) = &node.runner else {
                continue;
            };
            if !node.handle.is_null() && runners.alive(runner, &node.handle).await? {
                running.insert(name.clone());
            }
        }
    }
    Ok(running)
}

async fn prepare(
    app: &App,
    store: &StateStore,
    graph: &Graph,
) -> Result<BTreeMap<String, EnvState>, UpError> {
    let mut states = BTreeMap::new();
    for name in graph.envs() {
        let state = store
            .read_env(&name)?
            .unwrap_or_else(|| EnvState::new(&name));
        states.insert(name, state);
    }
    let running = running_before(app, store, &states).await?;
    for name in graph.envs() {
        for required in required_envs(app, graph, &name) {
            let held = states.get_mut(&required).expect("required env has a state");
            if !held.held_by.contains(&name) {
                held.held_by.push(name.clone());
            }
            if !running.contains(&required) && held.started_for.is_none() {
                held.started_for = Some(name.clone());
            }
            let holder = states.get_mut(&name).expect("env has a state");
            if !holder.holds.contains(&required) {
                holder.holds.push(required);
            }
        }
    }
    for state in states.values() {
        store.write_env(state)?;
    }
    Ok(states)
}

fn first_order(states: &BTreeMap<String, EnvState>) -> u64 {
    states
        .values()
        .flat_map(|state| state.nodes.values())
        .map(|node| node.start_order)
        .max()
        .map_or(1, |last| last + 1)
}

pub async fn up(app: &App, env: &str) -> Result<UpReport, UpError> {
    set_phase(&app.lua, Phase::Running);
    let graph = Graph::build(app, env)?;
    let store = StateStore::open(&app.paths)?;
    let mut names = graph.envs();
    names.sort();
    let _locks = names
        .iter()
        .map(|name| store.lock_env(name))
        .collect::<Result<Vec<_>, _>>()?;
    let mut interrupt = signal(SignalKind::interrupt()).map_err(UpError::Signal)?;
    let states = prepare(app, &store, &graph).await?;
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let run = Run {
        app,
        store: &store,
        root: env.to_string(),
        next_order: Cell::new(first_order(&states)),
        states: RefCell::new(states),
        exports: RefCell::new(BTreeMap::new()),
        cancel: cancel_rx,
    };

    let order = graph.order();
    let mut waiting = order.clone();
    let mut done: BTreeSet<NodeId> = BTreeSet::new();
    let mut reports: BTreeMap<NodeId, NodeReport> = BTreeMap::new();
    let mut pool = Pool { tasks: Vec::new() };
    let mut failure: Option<(NodeId, Failure)> = None;
    let mut interrupted = false;
    loop {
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
                    failure.get_or_insert((id, err));
                }
            },
            _ = interrupt.recv(), if !interrupted => {
                interrupted = true;
                let _ = cancel_tx.send(true);
            }
        }
    }

    if interrupted {
        return Err(UpError::Interrupted {
            env: env.to_string(),
        });
    }
    if let Some((id, Failure::Node { reason, log_tail })) = failure {
        return Err(UpError::NodeFailed {
            node: id.to_string(),
            reason,
            log_tail,
        });
    }
    let summary = run
        .summary(&app.config.envs[env])
        .await
        .map_err(|failure| UpError::NodeFailed {
            node: format!("summary of {env}"),
            reason: match failure {
                Failure::Node { reason, .. } => reason,
                Failure::Cancelled => "cancelled".to_string(),
            },
            log_tail: Vec::new(),
        })?;
    let nodes = order.iter().filter_map(|id| reports.remove(id)).collect();
    Ok(UpReport {
        env: env.to_string(),
        nodes,
        summary,
    })
}
