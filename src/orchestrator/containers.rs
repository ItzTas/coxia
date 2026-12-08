use std::collections::BTreeSet;
use std::path::Path;

use crate::compose::{ComposeError, ContainerRef, ContainerState, ps_many};
use crate::state::{EnvState, StateStore};

use super::runner::Runners;
use super::types::RunnerError;

pub(super) enum Holding<'a> {
    Join(&'a [String]),
    Leave(&'a str),
}

fn counted(state: &EnvState) -> Vec<ContainerRef> {
    let containers = state.nodes.values().filter_map(ContainerRef::of);
    let (owned, shared): (Vec<_>, Vec<_>) = containers.partition(|container| !container.shared);
    let has_processes = state.nodes.values().any(|node| node.runner.is_some());
    match has_processes || !owned.is_empty() {
        true => owned,
        false => shared,
    }
}

pub(super) async fn containers_alive(
    state_dir: &Path,
    state: &EnvState,
) -> Result<bool, ComposeError> {
    let containers = counted(state);
    if containers.is_empty() {
        return Ok(false);
    }
    let projects: BTreeSet<String> = containers
        .iter()
        .map(|container| container.project.clone())
        .collect();
    let states = ps_many(state_dir, projects).await?;
    Ok(containers
        .iter()
        .any(|container| container.find(&states).is_some_and(ContainerState::running)))
}

pub(super) async fn prune_holders(
    runners: &Runners<'_>,
    store: &StateStore,
    service: &str,
    holding: Holding<'_>,
) -> Result<Vec<String>, RunnerError> {
    let (leaving, joining): (Vec<String>, Vec<String>) = match holding {
        Holding::Join(envs) => (Vec::new(), envs.to_vec()),
        Holding::Leave(env) => (vec![env.to_string()], Vec::new()),
    };
    let unchanged = |holder: &&String| !leaving.contains(holder) && !joining.contains(holder);
    let current = store
        .read_shared()?
        .holders
        .remove(service)
        .unwrap_or_default();
    let mut dead = Vec::new();
    for holder in current.iter().filter(unchanged) {
        if !runners.env_live(holder).await? {
            dead.push(holder.clone());
        }
    }
    let mut shared = store.read_shared()?;
    let mut holders = shared.holders.remove(service).unwrap_or_default();
    holders.retain(|holder| !dead.contains(holder) && !leaving.contains(holder));
    for env in joining {
        if !holders.contains(&env) {
            holders.push(env);
        }
    }
    if !holders.is_empty() {
        shared.holders.insert(service.to_string(), holders.clone());
    }
    store.write_shared(&shared)?;
    Ok(holders)
}
