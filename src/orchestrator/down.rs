use std::collections::BTreeSet;

use crate::app::App;
use crate::compose::{ComposeProject, ContainerRef, compose};
use crate::lua::{Phase, set_phase};
use crate::state::{EnvSnapshot, EnvState, FileLock, NodeState, NodeStatus, StateStore};

use super::containers::{Holding, prune_holders};
use super::hooks::{HookEvent, run_after_hooks};
use super::runner::Runners;
use super::types::{DownError, DownReport, KeptNode, NodeReport};

const LOCK_ATTEMPTS: usize = 3;

fn neighbours(state: &EnvState) -> impl Iterator<Item = &String> {
    state.held_by.iter().chain(&state.holds)
}

fn component(store: &StateStore, env: &str) -> Result<BTreeSet<String>, DownError> {
    let mut seen = BTreeSet::from([env.to_string()]);
    let mut queue = vec![env.to_string()];
    while let Some(name) = queue.pop() {
        let Some(state) = store.read_env(&name)? else {
            continue;
        };
        for other in neighbours(&state) {
            if seen.insert(other.clone()) {
                queue.push(other.clone());
            }
        }
    }
    Ok(seen)
}

fn lock_component(store: &StateStore, env: &str) -> Result<Vec<FileLock>, DownError> {
    for _ in 0..LOCK_ATTEMPTS {
        let names = component(store, env)?;
        let mut locks = names
            .iter()
            .map(|name| store.lock_env(name))
            .collect::<Result<Vec<_>, _>>()?;
        if component(store, env)? != names {
            continue;
        }
        if holds_shared_container(store, &names)? {
            locks.push(store.lock_shared()?);
        }
        return Ok(locks);
    }
    Err(DownError::Busy {
        env: env.to_string(),
    })
}

fn holds_shared_container(store: &StateStore, names: &BTreeSet<String>) -> Result<bool, DownError> {
    for name in names {
        let Some(state) = store.read_env(name)? else {
            continue;
        };
        let shared = state
            .nodes
            .values()
            .filter_map(ContainerRef::of)
            .any(|container| container.shared);
        if shared {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn stop_process(runners: &Runners<'_>, node: &NodeState) -> Result<(), DownError> {
    let Some(runner) = &node.runner else {
        return Ok(());
    };
    if node.handle.is_null() || node.status == NodeStatus::Stopped {
        return Ok(());
    }
    runners
        .stop(runner, &node.handle, node.stop_grace_secs)
        .await?;
    Ok(())
}

pub(super) async fn stop_process_nodes(
    runners: &Runners<'_>,
    store: &StateStore,
    mut state: EnvState,
) -> Result<(), DownError> {
    let mut order: Vec<String> = state
        .nodes
        .iter()
        .filter(|(_, node)| node.runner.is_some())
        .map(|(name, _)| name.clone())
        .collect();
    order.sort_by_key(|name| std::cmp::Reverse(state.nodes[name].start_order));
    for name in order {
        stop_process(runners, &state.nodes[&name]).await?;
        if let Some(node) = state.nodes.get_mut(&name) {
            node.status = NodeStatus::Stopped;
        }
        store.write_env(&state)?;
    }
    Ok(())
}

struct Downer<'a> {
    app: &'a App,
    store: &'a StateStore,
    runners: Runners<'a>,
    force: bool,
    visiting: BTreeSet<String>,
    nodes: Vec<NodeReport>,
    kept: Vec<KeptNode>,
    downed: Vec<(String, EnvSnapshot)>,
}

enum Outcome {
    Stopped,
    Kept { held_by: Vec<String>, keep: bool },
    Skipped,
}

impl Downer<'_> {
    async fn down_env(&mut self, env: &str) -> Result<(), DownError> {
        if !self.visiting.insert(env.to_string()) {
            return Ok(());
        }
        let Some(state) = self.store.read_env(env)? else {
            return Ok(());
        };
        let holders = self.live_holders(state).await?;
        if !holders.is_empty() && !self.force {
            return Err(DownError::HeldBy {
                env: env.to_string(),
                holders,
            });
        }
        for holder in holders {
            Box::pin(self.down_env(&holder)).await?;
        }
        let Some(state) = self.store.read_env(env)? else {
            return Ok(());
        };
        let snapshot = state.snapshot.clone();
        self.stop_nodes(state).await?;
        self.release(env).await?;
        self.store.remove_env(env)?;
        self.downed.push((env.to_string(), snapshot));
        Ok(())
    }

    async fn live_holders(&self, mut state: EnvState) -> Result<Vec<String>, DownError> {
        let mut holders = Vec::new();
        for holder in &state.held_by {
            if self.runners.env_live(holder).await? {
                holders.push(holder.clone());
            }
        }
        if holders.len() != state.held_by.len() {
            state.held_by = holders.clone();
            self.store.write_env(&state)?;
        }
        Ok(holders)
    }

    async fn stop_nodes(&mut self, mut state: EnvState) -> Result<(), DownError> {
        let mut order: Vec<String> = state.nodes.keys().cloned().collect();
        order.sort_by_key(|name| std::cmp::Reverse(state.nodes[name].start_order));
        for name in order {
            let node = state.nodes[&name].clone();
            let outcome = self.stop_node(&state.name, &node).await?;
            if let Some(entry) = state.nodes.get_mut(&name) {
                entry.status = NodeStatus::Stopped;
            }
            self.store.write_env(&state)?;
            let name = name
                .strip_prefix("service:")
                .map_or(name.clone(), str::to_string);
            match outcome {
                Outcome::Stopped => self.nodes.push(NodeReport {
                    name,
                    id: node.id,
                    status: NodeStatus::Stopped,
                    runner: node.runner,
                    url: node.url,
                }),
                Outcome::Kept { held_by, keep } => self.kept.push(KeptNode {
                    name,
                    id: node.id,
                    held_by,
                    keep,
                }),
                Outcome::Skipped => {}
            }
        }
        Ok(())
    }

    async fn stop_node(&self, env: &str, node: &NodeState) -> Result<Outcome, DownError> {
        if let Some(container) = ContainerRef::of(node) {
            return self.stop_container(env, &container).await;
        }
        if node.runner.is_none() {
            return Ok(Outcome::Skipped);
        }
        stop_process(&self.runners, node).await?;
        Ok(Outcome::Stopped)
    }

    async fn stop_container(
        &self,
        env: &str,
        container: &ContainerRef,
    ) -> Result<Outcome, DownError> {
        if container.shared {
            let holding = Holding::Leave(env);
            let held_by =
                prune_holders(&self.runners, self.store, &container.service, holding).await?;
            if container.keep || !held_by.is_empty() {
                return Ok(Outcome::Kept {
                    held_by,
                    keep: container.keep,
                });
            }
        }
        let project = ComposeProject::open(&self.app.paths.state_dir, &container.project)?;
        if !project.services.contains_key(&container.service) {
            return Ok(Outcome::Skipped);
        }
        compose(&project, &["stop", &container.service]).await?;
        Ok(Outcome::Stopped)
    }

    async fn release(&mut self, env: &str) -> Result<(), DownError> {
        let Some(state) = self.store.read_env(env)? else {
            return Ok(());
        };
        for held in &state.holds {
            let Some(mut other) = self.store.read_env(held)? else {
                continue;
            };
            let mut remaining = Vec::new();
            for holder in &other.held_by {
                if holder != env && self.runners.env_live(holder).await? {
                    remaining.push(holder.clone());
                }
            }
            other.held_by = remaining;
            self.store.write_env(&other)?;
            if other.held_by.is_empty() && other.started_for.is_some() {
                Box::pin(self.down_env(held)).await?;
            }
        }
        Ok(())
    }
}

pub async fn down(app: &App, env: &str, force: bool) -> Result<DownReport, DownError> {
    set_phase(&app.lua, Phase::Running);
    let store = StateStore::open(&app.paths)?;
    let _locks = lock_component(&store, env)?;
    let mut downer = Downer {
        app,
        store: &store,
        runners: Runners::new(app, &store),
        force,
        visiting: BTreeSet::new(),
        nodes: Vec::new(),
        kept: Vec::new(),
        downed: Vec::new(),
    };
    downer.down_env(env).await?;
    let hook_failures = run_after_hooks(app, &store, HookEvent::AfterDown, &downer.downed).await;
    Ok(DownReport {
        env: env.to_string(),
        nodes: downer.nodes,
        kept: downer.kept,
        hook_failures,
    })
}
