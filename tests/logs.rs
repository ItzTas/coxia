mod common;

use std::io::{BufRead, BufReader};
use std::path::PathBuf;
use std::process::{Child, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use common::Sandbox;

const CONFIG: &str = r#"
env "e" {
  processes = {
    api = { path = "/", run = "true" },
    web = { path = "/", run = "true" },
    db = { path = "/", run = "true" },
  },
  logs = {
    default = { "api", "web" },
    views = { all = { "api", "web", "db" } },
    hide = { api = { "secret" } },
  },
}
"#;

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn logs_dir(sandbox: &Sandbox) -> PathBuf {
    sandbox.dir.path().join("state/coxia/logs/e")
}

fn write_log(sandbox: &Sandbox, name: &str, text: &str) {
    let dir = logs_dir(sandbox);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(format!("{name}.log")), text).unwrap();
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

fn seeded() -> Sandbox {
    let sandbox = Sandbox::new();
    sandbox.write_config(CONFIG);
    write_log(
        &sandbox,
        "api",
        "1700000000000 api one\n1700000000001 a secret\n",
    );
    write_log(&sandbox, "web", "1700000000002 web one\n");
    write_log(&sandbox, "db", "1700000000003 db one\n");
    sandbox
}

#[test]
fn default_selection_used_without_names() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "api | api one\nweb | web one\n");
}

#[test]
fn view_expands_to_members() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "all"]);
    assert_eq!(stdout(&out), "api | api one\nweb | web one\ndb  | db one\n");
}

#[test]
fn except_removes_sources() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "all", "--except", "web,db"]);
    assert_eq!(stdout(&out), "api | api one\n");
}

#[test]
fn hide_drops_lines_from_output_only() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "api"]);
    assert!(!stdout(&out).contains("secret"));
    let file = std::fs::read_to_string(logs_dir(&sandbox).join("api.log")).unwrap();
    assert!(file.contains("secret"));
}

#[test]
fn grep_keeps_matching_lines() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "all", "--grep", "web"]);
    assert_eq!(stdout(&out), "web | web one\n");
}

#[test]
fn since_filters_by_timestamp() {
    let sandbox = seeded();
    write_log(
        &sandbox,
        "api",
        &format!(
            "1700000000000 ancient\n{} recent\nunstamped\n",
            now_ms() - 1000
        ),
    );
    let out = sandbox.coxia(&["logs", "--env", "e", "api", "--since", "1h"]);
    assert_eq!(stdout(&out), "api | recent\napi | unstamped\n");
}

#[test]
fn bad_since_is_a_usage_error() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "--since", "soon"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("soon"), "{}", stderr(&out));
}

#[test]
fn unknown_name_lists_accepted() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "nope"]);
    assert_eq!(out.status.code(), Some(2));
    let text = stderr(&out);
    assert!(text.contains("`nope`"), "{text}");
    assert!(text.contains("accepted: api, db, web, all"), "{text}");
}

#[test]
fn unknown_env_is_a_usage_error() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "ghost"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn no_color_when_not_a_tty() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "all"]);
    assert!(!stdout(&out).contains('\x1b'));
}

#[test]
fn timestamps_prefix_a_clock_and_never_the_raw_stamp() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "web", "--timestamps"]);
    let text = stdout(&out);
    let line = text.trim_end();
    let (clock, rest) = line.split_once(' ').unwrap();
    assert_eq!(rest, "web | web one");
    assert_eq!(clock.len(), 12, "{clock}");
    assert_eq!(&clock[2..3], ":");
    assert_eq!(&clock[8..9], ".");
    assert_eq!(&clock[9..], "002");
    assert!(!text.contains("1700000000002"));
}

#[test]
fn json_lines_have_source_and_ts() {
    let sandbox = seeded();
    write_log(&sandbox, "web", "1700000000002 web one\nhand edited\n");
    let out = sandbox.coxia(&["logs", "--env", "e", "web", "--json"]);
    let docs: Vec<serde_json::Value> = stdout(&out)
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(
        docs,
        [
            serde_json::json!({ "version": 1, "source": "web", "ts_ms": 1_700_000_000_002u64, "line": "web one" }),
            serde_json::json!({ "version": 1, "source": "web", "ts_ms": null, "line": "hand edited" }),
        ]
    );
}

#[test]
fn logs_stay_readable_for_an_env_that_only_exists_in_state() {
    let sandbox = Sandbox::new();
    sandbox.write_config("");
    let state = sandbox.dir.path().join("state/coxia/envs");
    std::fs::create_dir_all(&state).unwrap();
    let log = logs_dir(&sandbox).join("old.log");
    let document = serde_json::json!({
        "version": 1, "name": "e",
        "snapshot": { "processes": {}, "settings": {} },
        "nodes": { "process:old@e": {
            "id": "process:old@e", "status": "stopped", "runner": "background",
            "handle": null, "url": null, "log": log,
            "stop_grace_secs": 5, "started_at_ms": 0, "start_order": 0
        } },
        "held_by": [], "holds": [], "started_for": null
    });
    std::fs::write(state.join("e.json"), document.to_string()).unwrap();
    write_log(&sandbox, "old", "1700000000000 gone but not lost\n");
    let out = sandbox.coxia(&["logs", "--env", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "old | gone but not lost\n");
}

struct Follower {
    child: Child,
    lines: mpsc::Receiver<String>,
}

impl Follower {
    fn spawn(sandbox: &Sandbox, args: &[&str]) -> Follower {
        let mut child = sandbox
            .coxia_command(sandbox.dir.path(), args)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let reader = BufReader::new(child.stdout.take().unwrap());
        let (sender, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in reader.lines().map_while(Result::ok) {
                if sender.send(line).is_err() {
                    return;
                }
            }
        });
        Follower { child, lines }
    }

    fn wait_for(&self, wanted: &str) {
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        let mut seen = Vec::new();
        while let Some(left) = deadline.checked_duration_since(std::time::Instant::now()) {
            match self.lines.recv_timeout(left) {
                Ok(line) if line.contains(wanted) => return,
                Ok(line) => seen.push(line),
                Err(_) => break,
            }
        }
        panic!("`{wanted}` never appeared, saw {seen:?}");
    }
}

impl Drop for Follower {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn follow_reopens_after_rotation() {
    let sandbox = seeded();
    let follower = Follower::spawn(&sandbox, &["logs", "--env", "e", "web", "-f"]);
    follower.wait_for("web one");
    let current = logs_dir(&sandbox).join("web.log");
    let mut previous = current.clone().into_os_string();
    previous.push(".1");
    std::fs::rename(&current, PathBuf::from(previous)).unwrap();
    std::fs::write(&current, "1700000000009 after rotation\n").unwrap();
    follower.wait_for("after rotation");
}

#[test]
fn follow_waits_for_a_missing_file() {
    let sandbox = seeded();
    std::fs::remove_file(logs_dir(&sandbox).join("web.log")).unwrap();
    let follower = Follower::spawn(&sandbox, &["logs", "--env", "e", "web", "-f"]);
    std::fs::write(
        logs_dir(&sandbox).join("web.log"),
        "1700000000009 born late\n",
    )
    .unwrap();
    follower.wait_for("born late");
}

#[test]
fn follow_exits_cleanly_on_interrupt() {
    let sandbox = seeded();
    let mut follower = Follower::spawn(&sandbox, &["logs", "--env", "e", "web", "-f"]);
    follower.wait_for("web one");
    rustix::process::kill_process(
        rustix::process::Pid::from_raw(follower.child.id() as i32).unwrap(),
        rustix::process::Signal::INT,
    )
    .unwrap();
    let status = follower.child.wait().unwrap();
    assert_eq!(status.code(), Some(0));
}

#[test]
fn except_takes_one_name_and_leaves_positionals_alone() {
    let sandbox = seeded();
    let out = sandbox.coxia(&["logs", "--env", "e", "--except", "web", "api"]);
    assert_eq!(stdout(&out), "api | api one\n");
}

#[test]
fn except_accepts_comma_lists_and_repeats() {
    let sandbox = seeded();
    let comma = sandbox.coxia(&["logs", "--env", "e", "all", "--except=db,web"]);
    assert_eq!(stdout(&comma), "api | api one\n");
    let repeated = sandbox.coxia(&[
        "logs", "--env", "e", "all", "--except", "db", "--except", "web",
    ]);
    assert_eq!(stdout(&repeated), "api | api one\n");
}

#[test]
fn closed_pipe_is_a_clean_exit() {
    let sandbox = seeded();
    let big: String = (0..20000)
        .map(|i| format!("1700000000000 line {i}\n"))
        .collect();
    write_log(&sandbox, "web", &big);
    let mut child = sandbox
        .coxia_command(sandbox.dir.path(), &["logs", "--env", "e", "web"])
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    drop(child.stdout.take());
    assert_eq!(child.wait().unwrap().code(), Some(0));
}
