use std::collections::BTreeMap;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;
use std::time::Duration;

use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::{ContainerLog, LogEntry, LogsError};
use crate::ready::split_timestamp;

pub const POLL_INTERVAL: Duration = Duration::from_millis(200);

pub struct Tail {
    source: String,
    path: PathBuf,
    file: Option<std::fs::File>,
    pos: u64,
    partial: Vec<u8>,
}

impl Tail {
    pub fn new(source: &str, path: &std::path::Path) -> Tail {
        Tail {
            source: source.to_string(),
            path: path.to_path_buf(),
            file: None,
            pos: 0,
            partial: Vec::new(),
        }
    }

    fn io_error(&self, source: std::io::Error) -> LogsError {
        LogsError::Io {
            file: self.path.clone(),
            source,
        }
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

    fn drain(&mut self, entries: &mut Vec<LogEntry>) -> Result<(), LogsError> {
        let Some(mut file) = self.file.take() else {
            return Ok(());
        };
        let mut chunk = Vec::new();
        let read = file
            .seek(SeekFrom::Start(self.pos))
            .and_then(|_| file.read_to_end(&mut chunk));
        self.file = Some(file);
        read.map_err(|err| self.io_error(err))?;
        self.pos += chunk.len() as u64;
        self.partial.extend_from_slice(&chunk);
        while let Some(end) = self.partial.iter().position(|b| *b == b'\n') {
            let raw: Vec<u8> = self.partial.drain(..=end).collect();
            entries.push(self.entry(&raw[..end]));
        }
        Ok(())
    }

    fn close(&mut self, entries: &mut Vec<LogEntry>) {
        entries.extend(self.finish());
        self.file = None;
        self.pos = 0;
    }

    pub fn poll(&mut self) -> Result<Vec<LogEntry>, LogsError> {
        let mut entries = Vec::new();
        let on_disk = match std::fs::metadata(&self.path) {
            Ok(meta) => Some(meta),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => None,
            Err(err) => return Err(self.io_error(err)),
        };
        let open_inode = match &self.file {
            Some(file) => Some(file.metadata().map_err(|err| self.io_error(err))?.ino()),
            None => None,
        };
        let replaced =
            open_inode.is_some_and(|inode| on_disk.as_ref().is_none_or(|m| m.ino() != inode));
        if replaced {
            self.drain(&mut entries)?;
            self.close(&mut entries);
        }
        if on_disk.is_none() {
            return Ok(entries);
        }
        if self.file.is_none() {
            match std::fs::File::open(&self.path) {
                Ok(file) => self.file = Some(file),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(entries),
                Err(err) => return Err(self.io_error(err)),
            }
        }
        let len = on_disk.map_or(0, |meta| meta.len());
        if len < self.pos {
            self.pos = 0;
            self.partial.clear();
        }
        self.drain(&mut entries)?;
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
    tails: &mut BTreeMap<usize, Tail>,
    containers: Vec<ContainerLog>,
    mut emit: impl FnMut(usize, LogEntry) -> Result<(), LogsError>,
) -> Result<(), LogsError> {
    let mut interval = tokio::time::interval(POLL_INTERVAL);
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let (sender, mut lines) = mpsc::unbounded_channel();
    let mut pumps = JoinSet::new();
    for container in containers {
        pumps.spawn(container.pump(sender.clone()));
    }
    drop(sender);
    loop {
        for (index, tail) in tails.iter_mut() {
            for entry in tail.poll()? {
                emit(*index, entry)?;
            }
        }
        tokio::select! {
            biased;
            _ = interrupt.recv() => return Ok(()),
            _ = terminate.recv() => return Ok(()),
            _ = hangup.recv() => return Ok(()),
            Some(line) = lines.recv() => {
                let (index, entry) = line?;
                emit(index, entry)?;
            }
            _ = interval.tick() => {}
        }
    }
}
