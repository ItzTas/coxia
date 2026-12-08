use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::Path;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::time::Instant;

use crate::config::{ReadyCheck, ReadyKind};
use crate::http_client::client_for;

const POLL_INTERVAL: Duration = Duration::from_millis(250);
const HTTP_ATTEMPT_TIMEOUT: Duration = Duration::from_secs(2);
const TAIL_LINES: usize = 20;
const TIMESTAMP_DIGITS: usize = 13;

#[derive(Debug, thiserror::Error)]
pub enum ReadyError {
    #[error("the process exited before it was ready{}", format_tail(.tail))]
    Exited { tail: Vec<String> },
    #[error("not ready after {after:?}{}", format_tail(.tail))]
    Timeout { after: Duration, tail: Vec<String> },
    #[error("cannot build an HTTP client: {0}")]
    Client(#[from] reqwest::Error),
}

fn format_tail(tail: &[String]) -> String {
    if tail.is_empty() {
        return String::new();
    }
    format!(", last log lines:\n{}", tail.join("\n"))
}

pub fn split_timestamp(line: &str) -> (Option<u64>, &str) {
    match line.split_once(' ') {
        Some((stamp, rest))
            if stamp.len() == TIMESTAMP_DIGITS && stamp.bytes().all(|b| b.is_ascii_digit()) =>
        {
            (stamp.parse().ok(), rest)
        }
        _ => (None, line),
    }
}

fn strip_timestamp(line: &str) -> &str {
    split_timestamp(line).1
}

fn read_lines(log: &Path) -> Vec<String> {
    std::fs::read_to_string(log)
        .unwrap_or_default()
        .lines()
        .map(|line| strip_timestamp(line).to_string())
        .collect()
}

pub fn log_tail(log: &Path, n: usize) -> Vec<String> {
    let lines = read_lines(log);
    let start = lines.len().saturating_sub(n);
    lines[start..].to_vec()
}

async fn loopback_accepts(port: u16) -> bool {
    tokio::select! {
        Ok(_) = TcpStream::connect((Ipv4Addr::LOCALHOST, port)) => true,
        Ok(_) = TcpStream::connect((Ipv6Addr::LOCALHOST, port)) => true,
        else => false,
    }
}

async fn check_once(kind: &ReadyKind, log: &Path) -> Result<bool, ReadyError> {
    match kind {
        ReadyKind::Tcp(port) => Ok(loopback_accepts(*port).await),
        ReadyKind::Http(url) => {
            let client = client_for(url, Some(HTTP_ATTEMPT_TIMEOUT))?;
            let reply = client.get(url).send().await;
            Ok(reply.is_ok_and(|response| response.status().as_u16() < 500))
        }
        ReadyKind::Log(text) => Ok(read_lines(log).iter().any(|line| line.contains(text))),
    }
}

pub async fn wait_ready(
    check: &ReadyCheck,
    log: &Path,
    alive: impl Fn() -> bool,
) -> Result<(), ReadyError> {
    let started = Instant::now();
    loop {
        if !alive() {
            return Err(ReadyError::Exited {
                tail: log_tail(log, TAIL_LINES),
            });
        }
        if check_once(&check.kind, log).await? {
            return Ok(());
        }
        if started.elapsed() >= check.timeout {
            return Err(ReadyError::Timeout {
                after: check.timeout,
                tail: log_tail(log, TAIL_LINES),
            });
        }
        tokio::time::sleep(POLL_INTERVAL).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn check(kind: ReadyKind, secs: u64) -> ReadyCheck {
        ReadyCheck {
            kind,
            timeout: Duration::from_secs(secs),
        }
    }

    #[tokio::test]
    async fn ready_fails_fast_when_process_exits() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("p.log");
        std::fs::write(&log, "1700000000000 boom\n").unwrap();
        let started = Instant::now();
        let err = wait_ready(&check(ReadyKind::Tcp(1), 30), &log, || false)
            .await
            .unwrap_err();
        assert!(started.elapsed() < Duration::from_secs(1));
        assert!(matches!(&err, ReadyError::Exited { tail } if tail == &["boom".to_string()]));
        assert!(err.to_string().contains("boom"));
    }

    #[tokio::test]
    async fn ready_tcp_succeeds_when_ipv4_loopback_listens() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        wait_ready(
            &check(ReadyKind::Tcp(port), 5),
            &dir.path().join("p.log"),
            || true,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ready_tcp_succeeds_when_only_ipv6_loopback_listens() {
        let Ok(listener) = TcpListener::bind("[::1]:0").await else {
            eprintln!("skipped: IPv6 loopback is unavailable");
            return;
        };
        let port = listener.local_addr().unwrap().port();
        let dir = tempfile::tempdir().unwrap();
        wait_ready(
            &check(ReadyKind::Tcp(port), 2),
            &dir.path().join("p.log"),
            || true,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ready_tcp_times_out_when_nothing_listens() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let dir = tempfile::tempdir().unwrap();
        let err = wait_ready(
            &check(ReadyKind::Tcp(port), 1),
            &dir.path().join("p.log"),
            || true,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ReadyError::Timeout { .. }));
    }

    #[tokio::test]
    async fn ready_http_accepts_404() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let mut buf = [0u8; 1024];
                let _ = socket.read(&mut buf).await;
                let _ = socket
                    .write_all(
                        b"HTTP/1.1 404 Not Found\r\ncontent-length: 0\r\nconnection: close\r\n\r\n",
                    )
                    .await;
            }
        });
        let dir = tempfile::tempdir().unwrap();
        let url = format!("http://127.0.0.1:{port}/health");
        wait_ready(
            &check(ReadyKind::Http(url), 5),
            &dir.path().join("p.log"),
            || true,
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn ready_log_ignores_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("p.log");
        std::fs::write(&log, "1700000000000 starting\n1700000000001 server ready\n").unwrap();
        wait_ready(
            &check(ReadyKind::Log("server ready".into()), 5),
            &log,
            || true,
        )
        .await
        .unwrap();
        let err = wait_ready(
            &check(ReadyKind::Log("1700000000000".into()), 1),
            &log,
            || true,
        )
        .await
        .unwrap_err();
        assert!(matches!(err, ReadyError::Timeout { .. }));
    }

    #[test]
    fn log_tail_returns_the_last_lines_without_timestamps() {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("p.log");
        std::fs::write(&log, "1700000000000 a\n1700000000001 b\nplain c\n").unwrap();
        assert_eq!(
            log_tail(&log, 2),
            vec!["b".to_string(), "plain c".to_string()]
        );
        assert!(log_tail(&dir.path().join("missing.log"), 5).is_empty());
    }
}
