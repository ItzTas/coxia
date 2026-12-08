use std::collections::BTreeMap;
use std::fmt;

use crate::plugins::PluginError;

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum NodeId {
    Env(String),
    Service(String),
    Apply { service: String, env: String },
    Late { service: String, env: String },
    Process { env: String, name: String },
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NodeId::Env(env) => write!(f, "env:{env}"),
            NodeId::Service(service) => write!(f, "service:{service}"),
            NodeId::Apply { service, env } => write!(f, "apply:{service}@{env}"),
            NodeId::Late { service, env } => write!(f, "late:{service}@{env}"),
            NodeId::Process { env, name } => write!(f, "process:{name}@{env}"),
        }
    }
}

#[derive(Debug)]
pub struct Graph {
    pub(super) root: String,
    pub(super) envs: Vec<String>,
    pub(super) edges: BTreeMap<NodeId, Vec<NodeId>>,
}

fn join_path(path: &[NodeId]) -> String {
    path.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(" -> ")
}

#[derive(Debug, thiserror::Error)]
pub enum GraphError {
    #[error("dependency cycle: {}", join_path(.0))]
    Cycle(Vec<NodeId>),
    #[error("unknown env `{0}`")]
    UnknownEnv(String),
    #[error(
        "env `{env}`: process `{process}` runs after `{after}`, which is not a process of the env"
    )]
    UnknownAfter {
        env: String,
        process: String,
        after: String,
    },
    #[error("env `{env}`: `{service}` uses `{owner}`, which has no `{service}` contribution")]
    UnknownUse {
        env: String,
        service: String,
        owner: String,
    },
    #[error(
        "service `{service}`: `{name}` is declared by both env `{first_env}` and env `{second_env}`"
    )]
    DuplicateOwned {
        service: String,
        name: String,
        first_env: String,
        second_env: String,
    },
    #[error(transparent)]
    Plugin(#[from] PluginError),
}
