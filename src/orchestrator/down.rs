use std::collections::BTreeSet;

use crate::app::App;
use crate::lua::{Phase, set_phase};
use crate::state::{EnvState, FileLock, NodeStatus, StateStore};

use super::runner::Runners;
use super::types::{DownError, DownReport, NodeReport};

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
        let locks = names
            .iter()
            .map(|name| store.lock_env(name))
            .collect::<Result<Vec<_>, _>>()?;
        if component(store, env)? == names {
            return Ok(locks);
        }
    }
    Err(DownError::Busy {
        env: env.to_string(),
    })
}

struct Downer<'a> {
    store: &'a StateStore,
    runners: Runners<'a>,
    force: bool,
    visiting: BTreeSet<String>,
    nodes: Vec<NodeReport>,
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
        self.stop_nodes(state).await?;
        self.release(env).await?;
        self.store.remove_env(env)?;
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
            if let (Some(runner), false, false) = (
                &node.runner,
                node.handle.is_null(),
                node.status == NodeStatus::Stopped,
            ) {
                self.runners
                    .stop(runner, &node.handle, node.stop_grace_secs)
                    .await?;
            }
            if let Some(entry) = state.nodes.get_mut(&name) {
                entry.status = NodeStatus::Stopped;
            }
            self.store.write_env(&state)?;
            if node.runner.is_none() {
                continue;
            }
            self.nodes.push(NodeReport {
                name,
                id: node.id,
                status: NodeStatus::Stopped,
                runner: node.runner,
                url: node.url,
            });
        }
        Ok(())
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
        store: &store,
        runners: Runners::new(app, &store),
        force,
        visiting: BTreeSet::new(),
        nodes: Vec::new(),
    };
    downer.down_env(env).await?;
    Ok(DownReport {
        env: env.to_string(),
        nodes: downer.nodes,
    })
}
