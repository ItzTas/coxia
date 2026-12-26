use std::path::Path;

use serde::Serialize;

use crate::compose::ComposeError;
use crate::envfile::EnvFileError;
use crate::graph::GraphError;
use crate::plugins::PluginError;
use crate::ready::{ReadyError, log_tail};
use crate::state::{NodeStatus, StateError};

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct NodeReport {
    #[serde(skip)]
    pub name: String,
    pub id: String,
    pub status: NodeStatus,
    pub runner: Option<String>,
    pub url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ResetEntry {
    pub service: String,
    pub kind: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct UpReport {
    pub env: String,
    pub nodes: Vec<NodeReport>,
    pub summary: Vec<String>,
    pub data: Vec<ResetEntry>,
    #[serde(skip)]
    pub hook_failures: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct StopReport {
    pub stopped: Vec<String>,
    pub hook_failures: Vec<String>,
}

impl StopReport {
    pub fn warn(&self) {
        for failure in &self.hook_failures {
            eprintln!("coxia: {failure}");
        }
        if !self.stopped.is_empty() {
            eprintln!(
                "coxia: stopped: {} (not restarted)",
                self.stopped.join(", ")
            );
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct KeptNode {
    #[serde(skip)]
    pub name: String,
    pub id: String,
    pub held_by: Vec<String>,
    pub keep: bool,
}

impl KeptNode {
    pub fn reason(&self) -> String {
        if self.held_by.is_empty() {
            return "keep = true".to_string();
        }
        format!("held by {}", self.held_by.join(", "))
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct DownReport {
    pub env: String,
    pub nodes: Vec<NodeReport>,
    pub kept: Vec<KeptNode>,
    #[serde(skip)]
    pub hook_failures: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct StatusNode {
    #[serde(skip)]
    pub name: String,
    pub id: String,
    pub status: NodeStatus,
    pub runner: Option<String>,
    pub url: Option<String>,
    pub alive: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct EnvStatus {
    pub env: String,
    pub nodes: Vec<StatusNode>,
}

#[derive(Debug, thiserror::Error)]
pub enum RunnerError {
    #[error("unknown runner `{0}`")]
    Unknown(String),
    #[error(transparent)]
    Plugin(#[from] PluginError),
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Compose(#[from] ComposeError),
}

#[derive(Debug, thiserror::Error)]
pub enum VarsError {
    #[error("env `{env}`: vars of `{process}`: {source}")]
    Lua {
        env: String,
        process: String,
        source: mlua::Error,
    },
    #[error("env `{env}`: vars of `{process}`: `{key}` is not a string, number or boolean")]
    BadValue {
        env: String,
        process: String,
        key: String,
    },
}

fn log_tail_of(log: &Path) -> Vec<String> {
    log_tail(log, 10)
}

fn format_tail(tail: &[String]) -> String {
    if tail.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = tail.iter().map(|line| format!("  {line}")).collect();
    format!("\nlast log lines:\n{}", lines.join("\n"))
}

#[derive(Debug, thiserror::Error)]
pub enum UpError {
    #[error("usage: {0}")]
    Usage(String),
    #[error(transparent)]
    Graph(Box<GraphError>),
    #[error(transparent)]
    Data(Box<DownError>),
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Plugin(#[from] PluginError),
    #[error(transparent)]
    Runner(#[from] RunnerError),
    #[error("{0}")]
    Signal(#[source] std::io::Error),
    #[error("{node} failed: {reason}{}", format_tail(.log_tail))]
    NodeFailed {
        node: String,
        reason: String,
        log_tail: Vec<String>,
    },
    #[error("{node} failed: {source}")]
    EnvFile { node: String, source: EnvFileError },
    #[error("interrupted; run `coxia down {env}` to stop what started")]
    Interrupted { env: String },
}

impl From<GraphError> for UpError {
    fn from(err: GraphError) -> UpError {
        UpError::Graph(Box::new(err))
    }
}

impl From<DownError> for UpError {
    fn from(err: DownError) -> UpError {
        UpError::Data(Box::new(err))
    }
}

#[derive(Debug, thiserror::Error)]
pub enum DownError {
    #[error("env `{env}` is held by {}; stop them first or use --force", .holders.join(", "))]
    HeldBy { env: String, holders: Vec<String> },
    #[error("the data of env `{env}` is in use by {}; stop them first or use --force", .dependants.join(", "))]
    DataInUse {
        env: String,
        dependants: Vec<String>,
    },
    #[error("env `{env}`: the state keeps changing, try again")]
    Busy { env: String },
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Plugin(#[from] PluginError),
    #[error(transparent)]
    Runner(#[from] RunnerError),
    #[error(transparent)]
    Compose(#[from] ComposeError),
}

#[derive(Debug, thiserror::Error)]
pub enum StatusError {
    #[error(transparent)]
    State(#[from] StateError),
    #[error(transparent)]
    Plugin(#[from] PluginError),
    #[error(transparent)]
    Runner(#[from] RunnerError),
    #[error(transparent)]
    Compose(#[from] ComposeError),
}

#[derive(Debug)]
pub(super) enum Failure {
    Cancelled,
    EnvFile(EnvFileError),
    Node {
        reason: String,
        log_tail: Vec<String>,
    },
}

impl Failure {
    pub(super) fn with_tail(self, log: &Path) -> Failure {
        match self {
            Failure::Node { reason, log_tail } if log_tail.is_empty() => Failure::Node {
                reason,
                log_tail: log_tail_of(log),
            },
            other => other,
        }
    }

    pub(super) fn node(reason: impl ToString) -> Failure {
        Failure::Node {
            reason: reason.to_string(),
            log_tail: Vec::new(),
        }
    }
}

macro_rules! failure_from {
    ($($error:ty),*) => {$(
        impl From<$error> for Failure {
            fn from(err: $error) -> Failure {
                Failure::node(err)
            }
        }
    )*};
}

failure_from!(
    ComposeError,
    StateError,
    PluginError,
    RunnerError,
    VarsError,
    mlua::Error,
    std::io::Error
);

impl From<EnvFileError> for Failure {
    fn from(err: EnvFileError) -> Failure {
        Failure::EnvFile(err)
    }
}

impl From<ReadyError> for Failure {
    fn from(err: ReadyError) -> Failure {
        match err {
            ReadyError::Exited { .. } => Failure::node("the process exited before it was ready"),
            ReadyError::Timeout { after, .. } => {
                Failure::node(format!("not ready after {after:?}"))
            }
            ReadyError::Client(_) => Failure::node(err.to_string()),
        }
    }
}
