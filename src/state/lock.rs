use std::fs::File;
use std::path::Path;

use rustix::fs::{FlockOperation, flock};

use super::{StateError, create_private_dir};

#[derive(Debug)]
pub struct FileLock {
    _file: File,
}

impl FileLock {
    pub fn acquire(path: &Path) -> Result<FileLock, StateError> {
        let io = |source| StateError::Io {
            file: path.to_path_buf(),
            source,
        };
        if let Some(parent) = path.parent() {
            create_private_dir(parent).map_err(io)?;
        }
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .map_err(io)?;
        let busy = flock(&file, FlockOperation::NonBlockingLockExclusive);
        if busy.is_err() {
            eprintln!("coxia: waiting for another coxia ({})", path.display());
            flock(&file, FlockOperation::LockExclusive).map_err(|errno| io(errno.into()))?;
        }
        Ok(FileLock { _file: file })
    }
}
