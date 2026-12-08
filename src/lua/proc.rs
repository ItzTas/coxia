use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, kill_process_group};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

const POLL_INTERVAL: Duration = Duration::from_millis(100);
const PIPELINE: &str = r#"run=$COXIA_RUN; log=$COXIA_LOG; exe=$COXIA_EXE; unset COXIA_RUN COXIA_LOG COXIA_EXE; { eval "$run"; } 2>&1 | "$exe" __logpipe "$log""#;

#[derive(Debug, thiserror::Error)]
pub enum ProcError {
    #[error("couldn't start the process: {0}")]
    Spawn(#[source] std::io::Error),
    #[error("couldn't read the state of process {0}")]
    Stat(i32),
    #[error("couldn't signal process group {pgid}: {source}")]
    Signal {
        pgid: i32,
        #[source]
        source: Errno,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcHandle {
    pub pgid: i32,
    pub start_ticks: u64,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SpawnSpec {
    pub run: String,
    pub cwd: PathBuf,
    #[serde(default)]
    pub vars: BTreeMap<String, String>,
    pub log: PathBuf,
}

#[derive(Debug, PartialEq, Eq)]
struct Stat {
    state: char,
    pgrp: i32,
    start_ticks: u64,
}

fn parse_stat(text: &str) -> Option<Stat> {
    let (_, rest) = text.rsplit_once(')')?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    Some(Stat {
        state: fields.first()?.chars().next()?,
        pgrp: fields.get(2)?.parse().ok()?,
        start_ticks: fields.get(19)?.parse().ok()?,
    })
}

fn read_stat(pid: i32) -> Option<Stat> {
    parse_stat(&std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?)
}

fn group_has_live_member(pgid: i32) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    entries
        .flatten()
        .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
        .filter_map(read_stat)
        .any(|stat| stat.pgrp == pgid && stat.state != 'Z')
}

pub async fn spawn(spec: &SpawnSpec, exe: &Path) -> Result<ProcHandle, ProcError> {
    let child = Command::new("sh")
        .args(["-c", PIPELINE])
        .envs(&spec.vars)
        .env("COXIA_RUN", &spec.run)
        .env("COXIA_LOG", &spec.log)
        .env("COXIA_EXE", exe)
        .current_dir(&spec.cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .map_err(ProcError::Spawn)?;
    let pid = child.id().ok_or(ProcError::Stat(0))? as i32;
    let stat = read_stat(pid).ok_or(ProcError::Stat(pid))?;
    Ok(ProcHandle {
        pgid: pid,
        start_ticks: stat.start_ticks,
    })
}

pub fn identify(pid: i32) -> Option<ProcHandle> {
    let stat = read_stat(pid).filter(|stat| stat.state != 'Z' && stat.pgrp == pid)?;
    Some(ProcHandle {
        pgid: pid,
        start_ticks: stat.start_ticks,
    })
}

pub fn alive(handle: &ProcHandle) -> bool {
    if handle.pgid <= 1 {
        return false;
    }
    let leader = read_stat(handle.pgid);
    let leads_group = |stat: &Stat| {
        stat.state != 'Z' && stat.pgrp == handle.pgid && stat.start_ticks == handle.start_ticks
    };
    if leader.as_ref().is_some_and(leads_group) {
        return true;
    }
    let leader_matches = leader.is_none_or(|s| s.start_ticks == handle.start_ticks);
    leader_matches && group_has_live_member(handle.pgid)
}

fn signal_group(handle: &ProcHandle, signal: Signal) -> Result<(), ProcError> {
    if handle.pgid <= 1 {
        return Ok(());
    }
    let Some(pgid) = Pid::from_raw(handle.pgid) else {
        return Ok(());
    };
    match kill_process_group(pgid, signal) {
        Ok(()) | Err(Errno::SRCH) => Ok(()),
        Err(source) => Err(ProcError::Signal {
            pgid: handle.pgid,
            source,
        }),
    }
}

pub async fn stop(handle: &ProcHandle, grace: Duration) -> Result<(), ProcError> {
    if !alive(handle) {
        return Ok(());
    }
    signal_group(handle, Signal::TERM)?;
    let deadline = tokio::time::Instant::now() + grace;
    while tokio::time::Instant::now() < deadline {
        if !alive(handle) {
            return Ok(());
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
    if !alive(handle) {
        return Ok(());
    }
    signal_group(handle, Signal::KILL)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_stat_handles_parens_and_spaces_in_comm() {
        let text = "123 (a ) b (c) S 1 456 456 0 -1 4194560 100 0 0 0 0 0 0 0 20 0 1 0 98765 1 2 3";
        let stat = parse_stat(text).unwrap();
        assert_eq!(
            stat,
            Stat {
                state: 'S',
                pgrp: 456,
                start_ticks: 98765
            }
        );
    }
}
