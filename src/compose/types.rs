use std::collections::BTreeMap;
use std::path::PathBuf;

use crate::state::StateError;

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

fn command_line(args: &[String]) -> String {
    format!("docker {}", args.join(" "))
}

#[derive(Debug, thiserror::Error)]
pub enum ComposeError {
    #[error("cannot run `docker`: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("`{}` exited with code {code}: {}", command_line(.args), .stderr.trim())]
    Failed {
        args: Vec<String>,
        code: i32,
        stderr: String,
    },
    #[error("writing to `docker compose`: {0}")]
    Stdin(#[source] std::io::Error),
    #[error(transparent)]
    State(#[from] StateError),
    #[error("docker compose ps printed a line that is not JSON: {line}: {source}")]
    Ps {
        line: String,
        source: serde_json::Error,
    },
}
