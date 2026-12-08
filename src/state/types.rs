use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

pub const STATE_VERSION: u32 = 1;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeStatus {
    Starting,
    Ready,
    Stopped,
    Failed,
}

impl NodeStatus {
    pub fn label(self) -> &'static str {
        match self {
            NodeStatus::Starting => "starting",
            NodeStatus::Ready => "ready",
            NodeStatus::Stopped => "stopped",
            NodeStatus::Failed => "failed",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NodeState {
    pub id: String,
    pub status: NodeStatus,
    pub runner: Option<String>,
    pub handle: serde_json::Value,
    pub url: Option<String>,
    pub log: Option<PathBuf>,
    pub stop_grace_secs: u64,
    pub started_at_ms: u64,
    #[serde(default)]
    pub start_order: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessSnapshot {
    pub path: PathBuf,
    pub runner: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct EnvSnapshot {
    pub processes: BTreeMap<String, ProcessSnapshot>,
    pub settings: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EnvState {
    pub version: u32,
    pub name: String,
    pub snapshot: EnvSnapshot,
    pub nodes: BTreeMap<String, NodeState>,
    pub held_by: Vec<String>,
    pub holds: Vec<String>,
    pub started_for: Option<String>,
}

impl EnvState {
    pub fn new(name: &str) -> EnvState {
        EnvState {
            version: STATE_VERSION,
            name: name.to_string(),
            snapshot: EnvSnapshot::default(),
            nodes: BTreeMap::new(),
            held_by: Vec::new(),
            holds: Vec::new(),
            started_for: None,
        }
    }

    pub fn is_running(&self) -> bool {
        self.nodes
            .values()
            .any(|node| node.status != NodeStatus::Stopped)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SharedState {
    pub version: u32,
    pub holders: BTreeMap<String, Vec<String>>,
}

impl Default for SharedState {
    fn default() -> SharedState {
        SharedState {
            version: STATE_VERSION,
            holders: BTreeMap::new(),
        }
    }
}
