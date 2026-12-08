mod common;

use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::time::Duration;

use common::Sandbox;
use coxia::lua::proc::{ProcHandle, alive};
use rustix::process::{Pid, Signal, kill_process, kill_process_group};

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn state_dir(sandbox: &Sandbox) -> PathBuf {
    sandbox.dir.path().join("state/coxia")
}

fn handles(sandbox: &Sandbox) -> Vec<ProcHandle> {
    let Ok(entries) = std::fs::read_dir(state_dir(sandbox).join("envs")) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| std::fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .flat_map(|state| {
            state["nodes"]
                .as_object()
                .map(|nodes| nodes.values().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        })
        .filter_map(|node| serde_json::from_value(node["handle"].clone()).ok())
        .collect()
}

fn node_handle(sandbox: &Sandbox, env: &str, name: &str) -> ProcHandle {
    let text = std::fs::read_to_string(state_dir(sandbox).join(format!("envs/{env}.json")))
        .expect("read env state");
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    serde_json::from_value(state["nodes"][name]["handle"].clone()).expect("node handle")
}

struct Cleanup<'a>(&'a Sandbox);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        for handle in handles(self.0) {
            if let Some(pgid) = Pid::from_raw(handle.pgid) {
                let _ = kill_process_group(pgid, Signal::KILL);
            }
        }
    }
}

async fn until(what: &str, check: impl Fn() -> bool) {
    for _ in 0..200 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

fn dir(sandbox: &Sandbox) -> String {
    sandbox.dir.path().display().to_string()
}

fn sleeper(sandbox: &Sandbox, extra: &str) -> String {
    format!(
        r#"path = "{}", run = "echo ready; sleep 300", ready = {{ log = "ready", timeout = 10 }}, {extra}"#,
        dir(sandbox)
    )
}

fn single(sandbox: &Sandbox) {
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ {} }} }} }}"#,
        sleeper(sandbox, "")
    ));
}

fn write_plugin(sandbox: &Sandbox, lua: &str) {
    let dir = sandbox.dir.path().join("config/coxia/plugins/probe");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("init.lua"), lua).unwrap();
}

#[test]
fn status_lists_no_container_services() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    write_plugin(
        &sandbox,
        r#"return coxia.plugin {
  name = "probe",
  api = 1,
  kinds = { probe = {
    options = {},
    fragment = function() return nil end,
    ready = function() return true end,
  } },
}"#,
    );
    sandbox.write_config(&format!(
        r#"service "svc" {{ kind = "probe" }}
env "e" {{ requires = {{ "svc" }}, processes = {{ p = {{ {} }} }} }}"#,
        sleeper(&sandbox, "")
    ));
    assert!(sandbox.coxia(&["up", "e"]).status.success());
    let out = sandbox.coxia(&["status", "e", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let nodes = doc["envs"][0]["nodes"].as_array().unwrap();
    let svc = nodes.iter().find(|n| n["id"] == "service:svc").unwrap();
    assert_eq!(svc["status"], "ready");
    assert!(svc["runner"].is_null());
    assert!(svc["alive"].is_null());
    let out = sandbox.coxia(&["status", "e"]);
    assert!(
        stdout(&out).contains("  svc  ready  -\n"),
        "{}",
        stdout(&out)
    );
    assert!(sandbox.coxia(&["down", "e"]).status.success());
    assert!(!state_dir(&sandbox).join("envs/e.json").exists());
}

#[test]
fn up_then_down_leaves_no_process() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    let out = sandbox.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("✓ p  ready  (background)"),
        "{}",
        stdout(&out)
    );
    let started = handles(&sandbox);
    assert_eq!(started.len(), 1);
    assert!(alive(&started[0]));

    let out = sandbox.coxia(&["down", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!alive(&started[0]));
    assert!(!state_dir(&sandbox).join("envs/e.json").exists());
}

#[test]
fn up_json_has_version_nodes_and_summary() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    let out = sandbox.coxia(&["up", "e", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["env"], "e");
    assert_eq!(doc["nodes"][0]["id"], "process:p@e");
    assert_eq!(doc["nodes"][0]["status"], "ready");
    assert_eq!(doc["nodes"][0]["runner"], "background");
    assert_eq!(doc["summary"], serde_json::json!([]));
}

#[test]
fn up_keeps_the_previous_log_as_dot_one() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    for _ in 0..2 {
        assert!(sandbox.coxia(&["up", "e"]).status.success());
        assert!(sandbox.coxia(&["down", "e"]).status.success());
    }
    let logs = state_dir(&sandbox).join("logs/e");
    assert!(
        std::fs::read_to_string(logs.join("p.log.1"))
            .unwrap()
            .contains("ready")
    );
    assert!(
        std::fs::read_to_string(logs.join("p.log"))
            .unwrap()
            .contains("ready")
    );
}

#[test]
fn status_lists_nodes_per_env() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    assert!(sandbox.coxia(&["up", "e"]).status.success());
    let out = sandbox.coxia(&["status"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "e\n  p  ready  (background)\n");
}

#[test]
fn after_orders_processes() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let path = dir(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{
  a = {{ path = "{path}", run = "sleep 1; echo ready; sleep 300", ready = {{ log = "ready", timeout = 10 }} }},
  b = {{ path = "{path}", run = "echo started; sleep 300", after = {{ "a" }}, ready = {{ log = "started", timeout = 10 }} }},
}} }}"#
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let stamp = |name: &str| -> u128 {
        let text = std::fs::read_to_string(state_dir(&sandbox).join(format!("logs/e/{name}.log")))
            .unwrap();
        text.split_whitespace().next().unwrap().parse().unwrap()
    };
    assert!(stamp("b") >= stamp("a"));
}

#[test]
fn failing_process_reports_tail_and_keeps_others() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let path = dir(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{
  good = {{ {} }},
  bad = {{ path = "{path}", run = "echo boom; exit 3", ready = {{ log = "never", timeout = 10 }} }},
}} }}"#,
        sleeper(&sandbox, "")
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1));
    let message = stderr(&out);
    assert!(message.contains("process:bad@e"), "{message}");
    assert!(message.contains("boom"), "{message}");
    assert!(alive(&node_handle(&sandbox, "e", "good")));
}

#[test]
fn up_twice_keeps_running_processes() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    assert!(sandbox.coxia(&["up", "e"]).status.success());
    let first = node_handle(&sandbox, "e", "p");
    let out = sandbox.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(node_handle(&sandbox, "e", "p"), first);
    assert!(alive(&first));
}

#[test]
fn down_uses_state_after_config_change() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    assert!(sandbox.coxia(&["up", "e"]).status.success());
    let started = node_handle(&sandbox, "e", "p");
    sandbox.write_config(r#"env "e" { processes = {} }"#);
    let out = sandbox.coxia(&["down", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!alive(&started));
}

#[test]
fn stale_state_is_restarted() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    let envs = state_dir(&sandbox).join("envs");
    std::fs::create_dir_all(&envs).unwrap();
    let stale = serde_json::json!({
        "version": 1, "name": "e",
        "nodes": { "p": {
            "id": "process:p@e", "status": "ready", "runner": "background",
            "handle": { "pgid": 2147483000, "start_ticks": 1 }, "url": null, "log": null,
            "stop_grace_secs": 1, "started_at_ms": 0, "start_order": 1
        } },
        "held_by": [], "holds": [], "started_for": null
    });
    std::fs::write(envs.join("e.json"), stale.to_string()).unwrap();

    let out = sandbox.coxia(&["status", "e", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["envs"][0]["nodes"][0]["status"], "stopped");
    assert_eq!(doc["envs"][0]["nodes"][0]["alive"], false);

    let out = sandbox.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(alive(&node_handle(&sandbox, "e", "p")));
    let out = sandbox.coxia(&["status", "e", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["envs"][0]["nodes"][0]["status"], "ready");
    assert_eq!(doc["envs"][0]["nodes"][0]["alive"], true);
}

fn two_envs(sandbox: &Sandbox) {
    sandbox.write_config(&format!(
        r#"
env "a" {{ processes = {{ pa = {{ {} }} }} }}
env "b" {{ requires = {{ "a" }}, processes = {{ pb = {{ {} }} }} }}
"#,
        sleeper(sandbox, ""),
        sleeper(sandbox, "")
    ));
}

fn both_dead(sandbox: &Sandbox, a: &ProcHandle, b: &ProcHandle) {
    assert!(!alive(a) && !alive(b));
    assert!(!state_dir(sandbox).join("envs/a.json").exists());
    assert!(!state_dir(sandbox).join("envs/b.json").exists());
}

#[test]
fn required_env_is_held_and_released() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    two_envs(&sandbox);
    let out = sandbox.coxia(&["up", "b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let (a, b) = (
        node_handle(&sandbox, "a", "pa"),
        node_handle(&sandbox, "b", "pb"),
    );
    assert!(alive(&a) && alive(&b));

    let out = sandbox.coxia(&["down", "a"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("b"), "{}", stderr(&out));
    assert!(alive(&a) && alive(&b));

    let out = sandbox.coxia(&["down", "b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    both_dead(&sandbox, &a, &b);

    assert!(sandbox.coxia(&["up", "b"]).status.success());
    let (a, b) = (
        node_handle(&sandbox, "a", "pa"),
        node_handle(&sandbox, "b", "pb"),
    );
    let out = sandbox.coxia(&["down", "--force", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    both_dead(&sandbox, &a, &b);
}

#[test]
fn explicitly_started_required_env_survives_the_holder() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    two_envs(&sandbox);
    assert!(sandbox.coxia(&["up", "a"]).status.success());
    assert!(sandbox.coxia(&["up", "b"]).status.success());
    let a = node_handle(&sandbox, "a", "pa");
    let out = sandbox.coxia(&["down", "b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(alive(&a));
}

#[test]
fn vars_function_sees_required_env_exports() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    write_plugin(
        &sandbox,
        r#"return coxia.plugin {
  name = "probe",
  api = 1,
  kinds = { probe = {
    options = {},
    fragment = function() end,
    ready = function() return true end,
    exports = function(svc, c, ctx) return { url = "x-" .. ctx.env } end,
  } },
}"#,
    );
    let path = dir(&sandbox);
    sandbox.write_config(&format!(
        r#"
service "svc" {{ kind = "probe" }}
env "a" {{ requires = {{ "svc" }}, processes = {{}} }}
env "b" {{
  requires = {{ "a", "svc" }},
  vars = {{ BASE = "base", OVERRIDDEN = "env" }},
  processes = {{ pb = {{
    path = "{path}",
    run = "echo got=$U/$V/$BASE/$OVERRIDDEN; sleep 300",
    ready = {{ log = "got=", timeout = 10 }},
    vars = function(s) return {{ U = s.env.a.svc.url, V = s.svc.url, OVERRIDDEN = "process" }} end,
  }} }},
}}
"#
    ));
    let out = sandbox.coxia(&["up", "b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let log = std::fs::read_to_string(state_dir(&sandbox).join("logs/b/pb.log")).unwrap();
    assert!(log.contains("got=x-a/x-b/base/process"), "{log}");
}

#[tokio::test]
async fn interrupt_during_up_leaves_recoverable_state() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ path = "{}", run = "echo starting; sleep 300", ready = {{ log = "never", timeout = 60 }} }} }} }}"#,
        dir(&sandbox)
    ));
    let child = sandbox
        .coxia_command(sandbox.dir.path(), &["up", "e"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let log = state_dir(&sandbox).join("logs/e/p.log");
    until("the process to be waiting for readiness", || {
        std::fs::read_to_string(&log).is_ok_and(|text| text.contains("starting"))
            && handles(&sandbox).iter().any(alive)
    })
    .await;
    let pid = Pid::from_raw(child.id() as i32).unwrap();
    kill_process(pid, Signal::INT).unwrap();
    let out = child.wait_with_output().unwrap();

    assert_eq!(out.status.code(), Some(1));
    let message = stderr(&out);
    assert!(message.contains("interrupted"), "{message}");
    assert!(message.contains("coxia down e"), "{message}");
    let started = node_handle(&sandbox, "e", "p");
    assert!(alive(&started));

    let out = sandbox.coxia(&["down", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!alive(&started));
}

#[test]
fn up_refuses_untrusted_repo_file() {
    let sandbox = Sandbox::new();
    let repo = sandbox.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let file = repo.join(".coxia.lua");
    std::fs::write(&file, r#"env "r" { processes = {} }"#).unwrap();
    sandbox.write_config("");
    let out = sandbox.coxia_in(&repo, &["up", "r"]);
    assert_eq!(out.status.code(), Some(2));
    let file = file.canonicalize().unwrap();
    assert!(
        stderr(&out).contains(&format!("coxia allow {}", file.display())),
        "{}",
        stderr(&out)
    );
}
