use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::orchestrator::UpError;
use crate::plugins::PluginError;
use crate::state::StateError;

pub const MANIFEST_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Manifest {
    pub version: u32,
    pub env: String,
    pub name: String,
    pub created_at_ms: u64,
    pub services: BTreeMap<String, ManifestEntry>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ManifestEntry {
    pub kind: String,
    pub owned: String,
    pub image: Option<String>,
    pub saved: serde_json::Value,
    pub bytes: u64,
}

impl Manifest {
    pub fn bytes(&self) -> u64 {
        self.services.values().map(|entry| entry.bytes).sum()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SaveReport {
    pub manifest: Manifest,
    pub skipped: Vec<(String, String)>,
}

#[derive(Debug, PartialEq)]
pub struct RestorePlan {
    pub manifest: Manifest,
    pub dir: PathBuf,
}

impl RestorePlan {
    pub fn service_dir(&self, service: &str) -> Result<PathBuf, StateError> {
        crate::state::check_name(service)?;
        Ok(self.dir.join(service))
    }
}

#[derive(Debug, Clone)]
pub struct SnapshotStore {
    pub(super) root: PathBuf,
}

#[derive(Debug, thiserror::Error)]
pub enum SnapshotError {
    #[error(
        "`{name}` is not a valid snapshot name: use lowercase letters, digits, `.`, `_` and `-`, starting with a letter or digit"
    )]
    BadName { name: String },
    #[error("env `{env}` already has a snapshot named `{name}`; use --force to replace it")]
    Exists { env: String, name: String },
    #[error("env `{env}` has no snapshot named `{name}`")]
    Missing { env: String, name: String },
    #[error("env `{env}` owns no data that a snapshot can save{reasons}")]
    Empty { env: String, reasons: String },
    #[error("the services of env `{env}` are not running; run `coxia up {env}` first")]
    NotRunning { env: String },
    #[error("cannot restore `{service}`: {reason}")]
    Mismatch { service: String, reason: String },
    #[error(transparent)]
    Targets(Box<UpError>),
    #[error(transparent)]
    State(#[from] StateError),
    #[error("{}: {source}", .path.display())]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error(transparent)]
    Plugin(#[from] PluginError),
}

impl From<UpError> for SnapshotError {
    fn from(err: UpError) -> SnapshotError {
        SnapshotError::Targets(Box::new(err))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn service_dir_refuses_names_that_climb() {
        let plan = RestorePlan {
            manifest: Manifest {
                version: MANIFEST_VERSION,
                env: "shop".to_string(),
                name: "a".to_string(),
                created_at_ms: 0,
                services: Default::default(),
            },
            dir: PathBuf::from("/s/shop/a"),
        };
        assert!(plan.service_dir("..").is_err());
        assert!(plan.service_dir(".").is_err());
        assert_eq!(
            plan.service_dir("db").unwrap(),
            PathBuf::from("/s/shop/a/db")
        );
    }
}
