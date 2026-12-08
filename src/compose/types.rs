use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::state::{NodeState, StateError};

#[derive(Debug, Clone, PartialEq)]
pub struct ComposeProject {
    pub name: String,
    pub file: PathBuf,
    pub services: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComposeOutput {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerState {
    pub service: String,
    pub state: String,
    pub health: Option<String>,
}

impl ContainerState {
    pub fn running(&self) -> bool {
        self.state == "running"
    }

    pub fn exited(&self) -> bool {
        matches!(self.state.as_str(), "exited" | "dead")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContainerRef {
    pub project: String,
    pub service: String,
    pub shared: bool,
    pub keep: bool,
}

impl ContainerRef {
    pub fn of(node: &NodeState) -> Option<ContainerRef> {
        if node.runner.is_some() {
            return None;
        }
        serde_json::from_value(node.handle.clone()).ok()
    }

    pub fn handle(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("a container reference is plain data")
    }

    pub fn find<'a>(
        &self,
        states: &'a BTreeMap<String, Vec<ContainerState>>,
    ) -> Option<&'a ContainerState> {
        states
            .get(&self.project)?
            .iter()
            .find(|state| state.service == self.service)
    }
}

fn command_line(args: &[String]) -> String {
    format!("docker {}", args.join(" "))
}

fn indented(stderr: &str) -> String {
    if stderr.is_empty() {
        return String::new();
    }
    let lines: Vec<String> = stderr.lines().map(|line| format!("  {line}")).collect();
    format!(":\n{}", lines.join("\n"))
}

#[derive(Debug, thiserror::Error)]
pub enum ComposeError {
    #[error("cannot run `docker`: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("`{}` exited with code {code}{}", command_line(.args), indented(.stderr))]
    Failed {
        args: Vec<String>,
        code: i32,
        stderr: String,
    },
    #[error("talking to `docker compose`: {0}")]
    Pipe(#[source] std::io::Error),
    #[error("a `docker compose` call stopped: {0}")]
    Task(#[from] tokio::task::JoinError),
    #[error(transparent)]
    State(#[from] StateError),
    #[error("docker compose ps printed a line that is not JSON: {line}: {source}")]
    Ps {
        line: String,
        source: serde_json::Error,
    },
}
