use std::path::Path;
use std::time::Duration;

use tokio::sync::mpsc::UnboundedSender;

use super::{LogEntry, LogsError};
use crate::compose::{ComposeProject, compose, stream};

pub fn container_log_args(service: &str, follow: bool, since: Option<Duration>) -> Vec<String> {
    let mut args = vec!["logs".to_string()];
    if follow {
        args.push("-f".to_string());
    }
    if let Some(window) = since {
        args.push("--since".to_string());
        args.push(format!("{}s", window.as_secs()));
    }
    args.push("--no-log-prefix".to_string());
    args.push(service.to_string());
    args
}

pub type Line = Result<(usize, LogEntry), LogsError>;

pub struct ContainerLog {
    pub index: usize,
    name: String,
    project: ComposeProject,
    args: Vec<String>,
}

impl ContainerLog {
    pub fn new(
        state_dir: &Path,
        index: usize,
        (name, project, service): (&str, &str, &str),
        follow: bool,
        since: Option<Duration>,
    ) -> Result<ContainerLog, LogsError> {
        Ok(ContainerLog {
            index,
            name: name.to_string(),
            project: ComposeProject::open(state_dir, project)?,
            args: container_log_args(service, follow, since),
        })
    }

    fn entry(&self, line: &str) -> LogEntry {
        LogEntry {
            source: self.name.clone(),
            ts_ms: None,
            line: line.to_string(),
        }
    }

    fn args(&self) -> Vec<&str> {
        self.args.iter().map(String::as_str).collect()
    }

    pub async fn read(self) -> Result<Vec<LogEntry>, LogsError> {
        if !self.project.file.exists() {
            return Ok(Vec::new());
        }
        let output = compose(&self.project, &self.args()).await?;
        Ok(output.stdout.lines().map(|line| self.entry(line)).collect())
    }

    pub async fn pump(self, lines: UnboundedSender<Line>) {
        if !self.project.file.exists() {
            return;
        }
        let index = self.index;
        let streamed = stream(&self.project, &self.args(), |line| {
            let _ = lines.send(Ok((index, self.entry(&line))));
        })
        .await;
        if let Err(err) = streamed {
            let _ = lines.send(Err(err.into()));
        }
    }
}
