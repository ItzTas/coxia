use std::collections::BTreeSet;
use std::path::Path;

use crate::compose::{ComposeError, ContainerRef, ContainerState, ps_many};
use crate::state::EnvState;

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
