use crate::app::App;
use crate::lua::{Phase, set_phase};
use crate::state::{EnvState, NodeStatus, StateStore};

use super::runner::Runners;
use super::types::{EnvStatus, RunnerError, StatusError, StatusNode};

fn shown(status: NodeStatus, alive: bool) -> NodeStatus {
    match status {
        NodeStatus::Ready | NodeStatus::Starting if !alive => NodeStatus::Stopped,
        other => other,
    }
}

async fn env_status(runners: &Runners<'_>, state: EnvState) -> Result<EnvStatus, StatusError> {
    let mut nodes: Vec<_> = state.nodes.into_iter().collect();
    nodes.sort_by_key(|(_, node)| node.start_order);
    let mut out = Vec::new();
    for (name, node) in nodes {
        let alive = match &node.runner {
            None => None,
            Some(_) if node.handle.is_null() => Some(false),
            Some(runner) => match runners.alive(runner, &node.handle).await {
                Ok(alive) => Some(alive),
                Err(RunnerError::Unknown(_)) => Some(false),
                Err(err) => return Err(err.into()),
            },
        };
        let name = name
            .strip_prefix("service:")
            .map_or(name.clone(), str::to_string);
        out.push(StatusNode {
            name,
            id: node.id,
            status: alive.map_or(node.status, |alive| shown(node.status, alive)),
            runner: node.runner,
            url: node.url,
            alive,
        });
    }
    Ok(EnvStatus {
        env: state.name,
        nodes: out,
    })
}

pub async fn status(app: &App, env: Option<&str>) -> Result<Vec<EnvStatus>, StatusError> {
    set_phase(&app.lua, Phase::Running);
    let store = StateStore::open(&app.paths)?;
    let names = match env {
        Some(name) => vec![name.to_string()],
        None => store.env_names()?,
    };
    let runners = Runners::new(app, &store);
    let mut out = Vec::new();
    for name in names {
        let state = match store.read_env(&name)? {
            Some(state) => state,
            None if env.is_some() => EnvState::new(&name),
            None => continue,
        };
        out.push(env_status(&runners, state).await?);
    }
    Ok(out)
}
