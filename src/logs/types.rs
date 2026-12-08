use std::path::PathBuf;

use crate::compose::ComposeError;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogSource {
    File {
        name: String,
        path: PathBuf,
    },
    Container {
        name: String,
        project: String,
        service: String,
    },
}

impl LogSource {
    pub fn name(&self) -> &str {
        match self {
            LogSource::File { name, .. } | LogSource::Container { name, .. } => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogEntry {
    pub source: String,
    pub ts_ms: Option<u64>,
    pub line: String,
}

#[derive(Debug, thiserror::Error)]
pub enum LogsError {
    #[error("unknown log source `{name}`, accepted: {}", .accepted.join(", "))]
    UnknownName { name: String, accepted: Vec<String> },
    #[error("`{0}` is not a duration, use <n>s, <n>m, <n>h or <n>d")]
    BadDuration(String),
    #[error("{}: {source}", .file.display())]
    Io {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("writing output: {0}")]
    Output(#[from] std::io::Error),
    #[error("formatting a timestamp: {0}")]
    Time(#[from] jiff::Error),
    #[error(transparent)]
    Compose(#[from] ComposeError),
}
