use std::fs::OpenOptions;
use std::io::{self, BufRead, Write};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::state::create_private_dir;

fn unix_millis() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis())
}

pub fn copy<R: BufRead, L: Write, T: Write>(
    mut input: R,
    log: &mut L,
    mut tee: Option<T>,
) -> io::Result<()> {
    let mut raw = Vec::new();
    loop {
        raw.clear();
        if input.read_until(b'\n', &mut raw)? == 0 {
            return Ok(());
        }
        if raw.last() == Some(&b'\n') {
            raw.pop();
            if raw.last() == Some(&b'\r') {
                raw.pop();
            }
        }
        let line = String::from_utf8_lossy(&raw);
        writeln!(log, "{} {line}", unix_millis())?;
        log.flush()?;
        if let Some(out) = tee.as_mut() {
            writeln!(out, "{line}")?;
            out.flush()?;
        }
    }
}

pub fn run(path: &Path, tee: bool) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        create_private_dir(parent)?;
    }
    let mut log = OpenOptions::new().create(true).append(true).open(path)?;
    let stdout = tee.then(io::stdout);
    copy(io::stdin().lock(), &mut log, stdout)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logpipe_tee_copies_to_stdout() {
        let mut log = Vec::new();
        let mut out = Vec::new();
        copy(&b"one\r\ntwo"[..], &mut log, Some(&mut out)).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), "one\ntwo\n");
        let text = String::from_utf8(log).unwrap();
        let lines: Vec<&str> = text.split_terminator('\n').collect();
        assert_eq!(lines.len(), 2);
        assert!(lines[0].ends_with(" one"));
        assert!(lines[1].ends_with(" two"));
    }

    #[test]
    fn logpipe_without_tee_only_writes_the_log() {
        let mut log = Vec::new();
        copy(&b"a\n"[..], &mut log, None::<Vec<u8>>).unwrap();
        assert!(String::from_utf8(log).unwrap().ends_with(" a\n"));
    }
}
