use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use coxia::lua::proc::{ProcHandle, SpawnSpec, alive, spawn, stop};

const EXE: &str = env!("CARGO_BIN_EXE_coxia");

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn spec(run: &str, cwd: &Path, log: PathBuf) -> SpawnSpec {
    SpawnSpec {
        run: run.to_string(),
        cwd: cwd.to_path_buf(),
        vars: BTreeMap::new(),
        log,
    }
}

async fn wait_for_lines(log: &Path, count: usize) -> Vec<String> {
    for _ in 0..100 {
        let text = std::fs::read_to_string(log).unwrap_or_default();
        let lines: Vec<String> = text.lines().map(str::to_string).collect();
        if lines.len() >= count {
            return lines;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("log never reached {count} lines");
}

fn live_group_members(pgid: i32) -> Vec<String> {
    let out = Command::new("ps")
        .args(["-o", "stat=", "-g", &pgid.to_string()])
        .output()
        .unwrap();
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|line| line.trim().to_string())
        .filter(|stat| !stat.is_empty() && !stat.starts_with('Z'))
        .collect()
}

#[test]
fn stop_kills_the_whole_group() {
    let dir = tempfile::tempdir().unwrap();
    runtime().block_on(async {
        let log = dir.path().join("out.log");
        let handle = spawn(
            &spec("sleep 300 & sleep 300", dir.path(), log),
            Path::new(EXE),
        )
        .await
        .unwrap();
        assert!(alive(&handle));
        stop(&handle, Duration::from_secs(2)).await.unwrap();
        assert!(live_group_members(handle.pgid).is_empty());
        assert!(!alive(&handle));
    });
}

#[test]
fn output_goes_to_log_with_timestamps() {
    let dir = tempfile::tempdir().unwrap();
    runtime().block_on(async {
        let log = dir.path().join("out.log");
        spawn(
            &spec("echo one; echo two >&2", dir.path(), log.clone()),
            Path::new(EXE),
        )
        .await
        .unwrap();
        let lines = wait_for_lines(&log, 2).await;
        for line in lines {
            let (stamp, text) = line.split_once(' ').unwrap();
            assert_eq!(stamp.len(), 13);
            assert!(stamp.chars().all(|c| c.is_ascii_digit()));
            assert!(text == "one" || text == "two", "unexpected line {line}");
        }
    });
}

#[test]
fn cwd_with_spaces_and_vars_reach_the_process() {
    let dir = tempfile::tempdir().unwrap();
    let cwd = dir.path().join("a b");
    std::fs::create_dir_all(&cwd).unwrap();
    runtime().block_on(async {
        let log = dir.path().join("out.log");
        let mut spec = spec("pwd; echo \"$X\"", &cwd, log.clone());
        spec.vars.insert("X".into(), "1 2".into());
        spawn(&spec, Path::new(EXE)).await.unwrap();
        let lines = wait_for_lines(&log, 2).await;
        let texts: Vec<&str> = lines
            .iter()
            .map(|line| line.split_once(' ').unwrap().1)
            .collect();
        let expected = cwd.canonicalize().unwrap();
        assert_eq!(texts[0], expected.display().to_string());
        assert_eq!(texts[1], "1 2");
    });
}

#[test]
fn alive_is_false_for_a_reused_pid() {
    let dir = tempfile::tempdir().unwrap();
    runtime().block_on(async {
        let log = dir.path().join("out.log");
        let handle = spawn(&spec("sleep 300", dir.path(), log), Path::new(EXE))
            .await
            .unwrap();
        assert!(alive(&handle));
        let reused = ProcHandle {
            pgid: handle.pgid,
            start_ticks: handle.start_ticks + 1,
        };
        assert!(!alive(&reused));
        stop(&handle, Duration::from_secs(2)).await.unwrap();
    });
}
