use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::paths::Paths;
use crate::state::create_private_dir;

const TRUST_FILE: &str = "trust.json";
const TRUST_VERSION: u32 = 1;

#[derive(Debug, thiserror::Error)]
pub enum TrustError {
    #[error("{} is not trusted, run `coxia allow {}` to trust it", .path.display(), .path.display())]
    Untrusted { path: PathBuf },
    #[error("{} does not exist, so there is nothing to trust", .path.display())]
    Missing { path: PathBuf },
    #[error("{}: {source}", .file.display())]
    Io {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {source}", .file.display())]
    Json {
        file: PathBuf,
        source: serde_json::Error,
    },
}

#[derive(Debug, Serialize, Deserialize)]
struct TrustFile {
    version: u32,
    files: BTreeMap<String, String>,
}

#[derive(Debug)]
pub struct TrustStore {
    file: PathBuf,
    files: BTreeMap<String, String>,
}

pub fn content_hash(content: &[u8]) -> String {
    Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn key(path: &Path) -> String {
    path.display().to_string()
}

impl TrustStore {
    pub fn load(paths: &Paths) -> Result<TrustStore, TrustError> {
        let file = paths.state_dir.join(TRUST_FILE);
        let io = |source| TrustError::Io {
            file: file.clone(),
            source,
        };
        let text = match std::fs::read_to_string(&file) {
            Ok(text) => text,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                return Ok(TrustStore {
                    file,
                    files: BTreeMap::new(),
                });
            }
            Err(err) => return Err(io(err)),
        };
        let parsed: TrustFile = serde_json::from_str(&text).map_err(|source| TrustError::Json {
            file: file.clone(),
            source,
        })?;
        Ok(TrustStore {
            file,
            files: parsed.files,
        })
    }

    pub fn is_trusted(&self, path: &Path, content: &[u8]) -> bool {
        self.files
            .get(&key(path))
            .is_some_and(|hash| *hash == content_hash(content))
    }

    pub fn allow(&mut self, path: &Path) -> Result<(), TrustError> {
        let content = std::fs::read(path).map_err(|source| match source.kind() {
            std::io::ErrorKind::NotFound => TrustError::Missing {
                path: path.to_path_buf(),
            },
            _ => TrustError::Io {
                file: path.to_path_buf(),
                source,
            },
        })?;
        self.files.insert(key(path), content_hash(&content));
        self.save()
    }

    pub fn deny(&mut self, path: &Path) -> Result<(), TrustError> {
        self.files.remove(&key(path));
        self.save()
    }

    fn save(&self) -> Result<(), TrustError> {
        let io = |source| TrustError::Io {
            file: self.file.clone(),
            source,
        };
        let document = TrustFile {
            version: TRUST_VERSION,
            files: self.files.clone(),
        };
        let text = serde_json::to_string_pretty(&document).map_err(|source| TrustError::Json {
            file: self.file.clone(),
            source,
        })?;
        if let Some(parent) = self.file.parent() {
            create_private_dir(parent).map_err(io)?;
        }
        let temp = self.file.with_extension("json.tmp");
        std::fs::write(&temp, text).map_err(io)?;
        std::fs::rename(&temp, &self.file).map_err(io)
    }
}
