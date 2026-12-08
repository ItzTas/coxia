use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};

use super::{LogEntry, LogsError};
use crate::ready::split_timestamp;

pub const POLL_INTERVAL: Duration = Duration::from_millis(200);

pub struct Tail {
    source: String,
    path: PathBuf,
    pos: u64,
    inode: Option<u64>,
    partial: Vec<u8>,
}

impl Tail {
    pub fn new(source: &str, path: &std::path::Path) -> Tail {
        Tail {
            source: source.to_string(),
            path: path.to_path_buf(),
            pos: 0,
            inode: None,
            partial: Vec::new(),
        }
    }

    fn reset(&mut self) {
        self.pos = 0;
        self.partial.clear();
    }

    fn entry(&self, raw: &[u8]) -> LogEntry {
        let text = String::from_utf8_lossy(raw);
        let (ts_ms, line) = split_timestamp(&text);
        LogEntry {
            source: self.source.clone(),
            ts_ms,
            line: line.to_string(),
        }
    }

    pub fn poll(&mut self) -> Result<Vec<LogEntry>, LogsError> {
        let path = self.path.clone();
        let io = |source| LogsError::Io {
            file: path.clone(),
            source,
        };
        let meta = match std::fs::metadata(&self.path) {
            Ok(meta) => meta,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
                self.reset();
                self.inode = None;
                return Ok(Vec::new());
            }
            Err(err) => return Err(io(err)),
        };
        if self.inode.is_some_and(|inode| inode != meta.ino()) || meta.len() < self.pos {
            self.reset();
        }
        self.inode = Some(meta.ino());
        if meta.len() == self.pos {
            return Ok(Vec::new());
        }
        let mut file = std::fs::File::open(&self.path).map_err(io)?;
        file.seek(SeekFrom::Start(self.pos)).map_err(io)?;
        let mut chunk = Vec::new();
        file.read_to_end(&mut chunk).map_err(io)?;
        self.pos += chunk.len() as u64;
        self.partial.extend_from_slice(&chunk);
        let mut entries = Vec::new();
        while let Some(end) = self.partial.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = self.partial.drain(..=end).collect();
            entries.push(self.entry(&raw[..end]));
        }
        Ok(entries)
    }

    pub fn finish(&mut self) -> Option<LogEntry> {
        if self.partial.is_empty() {
            return None;
        }
        let raw = std::mem::take(&mut self.partial);
        Some(self.entry(&raw))
    }
}

pub async fn follow(
    tails: &mut [Tail],
    mut emit: impl FnMut(usize, LogEntry) -> Result<(), LogsError>,
) -> Result<(), LogsError> {
    let mut interval = tokio::time::interval(POLL_INTERVAL);
    let mut interrupt = signal(SignalKind::interrupt())?;
    loop {
        for (index, tail) in tails.iter_mut().enumerate() {
            for entry in tail.poll()? {
                emit(index, entry)?;
            }
        }
        tokio::select! {
            _ = interval.tick() => {}
            _ = interrupt.recv() => return Ok(()),
        }
    }
}
