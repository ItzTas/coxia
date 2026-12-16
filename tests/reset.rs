mod common;

use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::time::Duration;

use common::{Sandbox, stop_host_processes};
use coxia::lua::proc::{ProcHandle, alive};

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn state_dir(sandbox: &Sandbox) -> PathBuf {
    sandbox.dir.path().join("state/coxia")
}

struct Cleanup<'a>(&'a Sandbox);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        let envs = ["a", "b"].map(str::to_string);
        stop_host_processes(self.0, &envs, &[]);
    }
}

fn install_stubs(sandbox: &Sandbox) {
    let folder = sandbox.dir.path().join("config/coxia/plugins/stubs");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("init.lua"),
        include_str!("fixtures/config_stubs/stubs/init.lua"),
    )
    .unwrap();
}

fn process(sandbox: &Sandbox, name: &str) -> String {
    format!(
        r#"processes = {{ {name} = {{ path = "{}", run = "sleep 300", runner = "background" }} }}"#,
        sandbox.dir.path().display()
    )
}

fn configure(sandbox: &Sandbox, envs: &str) {
    install_stubs(sandbox);
    sandbox.write_config(&format!(
        r#"
service "db" {{ kind = "pgstub", port = 1 }}
service "db2" {{ kind = "pgstub", port = 1 }}
service "idp" {{ kind = "idstub", port = 1 }}
{envs}
"#
    ));
}

fn owner(sandbox: &Sandbox) -> String {
    format!(
        r#"env "a" {{ applies = {{ "{}" }}, requires = {{ "db", "idp" }}, db = {{ database = "shop" }}, idp = {{ realm = "ra" }}, {} }}"#,
        sandbox.dir.path().display(),
        process(sandbox, "pa")
    )
}

fn user(sandbox: &Sandbox, requires: &str) -> String {
    format!(
        r#"env "b" {{ requires = {{ {requires} }}, db = {{ use = "a" }}, {} }}"#,
        process(sandbox, "pb")
    )
}

fn store(sandbox: &Sandbox) -> serde_json::Value {
    let file = state_dir(sandbox).join("plugins/stubs.json");
    match std::fs::read_to_string(file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => serde_json::json!({}),
    }
}

fn handle(sandbox: &Sandbox, env: &str, name: &str) -> ProcHandle {
    let file = state_dir(sandbox).join(format!("envs/{env}.json"));
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    serde_json::from_value(state["nodes"][name]["handle"].clone()).unwrap()
}

fn up(sandbox: &Sandbox, env: &str) {
    let out = sandbox.coxia(&["up", env]);
    assert!(out.status.success(), "{}", stderr(&out));
}

fn statuses(sandbox: &Sandbox, env: &str) -> Vec<(String, String)> {
    let out = sandbox.coxia(&["status", env, "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    doc["envs"][0]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| {
            let id = node["id"].as_str().unwrap().to_string();
            (id, node["status"].as_str().unwrap().to_string())
        })
        .collect()
}

fn assert_up(sandbox: &Sandbox, env: &str) {
    let nodes = statuses(sandbox, env);
    assert!(!nodes.is_empty(), "{env} has no nodes");
    assert!(
        nodes.iter().all(|(_, status)| status == "ready"),
        "{nodes:?}"
    );
}

#[test]
fn reset_without_terminal_needs_yes() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, &owner(&sandbox));
    let out = sandbox.coxia(&["reset", "a"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("--yes"), "{}", stderr(&out));
    let store = store(&sandbox);
    let keys: Vec<&String> = store.as_object().unwrap().keys().collect();
    assert!(
        keys.iter().all(|key| !key.starts_with("reset:")),
        "{keys:?}"
    );
}

#[test]
fn reset_calls_kind_reset_then_apply_and_restarts_processes() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, &owner(&sandbox));
    up(&sandbox, "a");
    let before = handle(&sandbox, "a", "pa");
    assert!(alive(&before));

    let out = sandbox.coxia(&["reset", "a", "--yes"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("reset: db (shop)"),
        "{}",
        stdout(&out)
    );
    let store = store(&sandbox);
    assert_eq!(store["reset:shop"], 1);
    assert_eq!(store["applied:shop"], true);
    let after = handle(&sandbox, "a", "pa");
    assert_ne!(after.pgid, before.pgid);
    assert!(!alive(&before));
    assert!(alive(&after));
    assert_up(&sandbox, "a");
}

#[test]
fn reset_on_a_down_env_leaves_it_up() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, &owner(&sandbox));
    let out = sandbox.coxia(&["reset", "a", "--yes"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(store(&sandbox)["reset:shop"], 1);
    assert!(alive(&handle(&sandbox, "a", "pa")));
    assert_up(&sandbox, "a");
}

#[test]
fn reset_skips_use_contributions_and_required_envs() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let user = format!(
        r#"env "b" {{ requires = {{ "a", "db", "db2" }}, db = {{ use = "a" }}, db2 = {{ database = "blog" }}, {} }}"#,
        process(&sandbox, "pb")
    );
    configure(&sandbox, &format!("{}\n{user}", owner(&sandbox)));
    let out = sandbox.coxia(&["reset", "b", "--yes"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let store = store(&sandbox);
    assert_eq!(store["reset:blog"], 1);
    assert!(store["reset:shop"].is_null(), "{store}");
    assert_eq!(store["applied:shop"], true);
    assert_up(&sandbox, "a");
    assert_up(&sandbox, "b");
}

#[test]
fn reset_refuses_while_a_user_of_the_data_runs() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(
        &sandbox,
        &format!("{}\n{}", owner(&sandbox), user(&sandbox, r#""db""#)),
    );
    up(&sandbox, "a");
    up(&sandbox, "b");
    let user_process = handle(&sandbox, "b", "pb");

    let out = sandbox.coxia(&["reset", "a", "--yes"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains('b'), "{}", stderr(&out));
    assert!(store(&sandbox)["reset:shop"].is_null());
    assert!(alive(&user_process));

    let out = sandbox.coxia(&["reset", "a", "--yes", "--force"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("stopped: b (not restarted)"),
        "{}",
        stdout(&out)
    );
    assert_eq!(store(&sandbox)["reset:shop"], 1);
    assert!(!alive(&user_process));
    assert_up(&sandbox, "a");
}

#[test]
fn reset_reports_hook_failures_of_the_envs_it_stops() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let hook = r#"hook "after_down" (function(env, ctx) if env.name == "b" then error("b hook broke") end end)"#;
    configure(
        &sandbox,
        &format!("{}\n{}\n{hook}", owner(&sandbox), user(&sandbox, r#""db""#)),
    );
    up(&sandbox, "a");
    up(&sandbox, "b");

    let out = sandbox.coxia(&["reset", "a", "--yes", "--force"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("b hook broke"), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("stopped: b (not restarted)"),
        "{}",
        stdout(&out)
    );
    assert_eq!(store(&sandbox)["reset:shop"], 1);
    assert_up(&sandbox, "a");

    up(&sandbox, "b");
    let out = sandbox
        .coxia_command(sandbox.dir.path(), &["reset", "a", "--yes", "--force"])
        .env("STUB_RESET_FAIL", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let errors = stderr(&out);
    assert!(errors.contains("reset failed"), "{errors}");
    assert!(errors.contains("b hook broke"), "{errors}");
    assert!(errors.contains("stopped: b (not restarted)"), "{errors}");
}

#[test]
fn reset_refuses_while_an_env_requiring_it_runs() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(
        &sandbox,
        &format!("{}\n{}", owner(&sandbox), user(&sandbox, r#""a", "db""#)),
    );
    up(&sandbox, "b");

    let out = sandbox.coxia(&["reset", "a", "--yes"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains('b'), "{}", stderr(&out));
    assert!(store(&sandbox)["reset:shop"].is_null());
}

#[tokio::test]
async fn reset_checks_users_of_the_data_again_once_it_holds_the_lock() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(
        &sandbox,
        &format!("{}\n{}", owner(&sandbox), user(&sandbox, r#""db""#)),
    );
    up(&sandbox, "a");
    let owner_process = handle(&sandbox, "a", "pa");
    let locks = state_dir(&sandbox).join("locks/env");
    std::fs::create_dir_all(&locks).unwrap();
    let lock = std::fs::File::create(locks.join("a.lock")).unwrap();
    rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let errors = sandbox.dir.path().join("reset.err");
    let mut reset = sandbox
        .coxia_command(sandbox.dir.path(), &["reset", "a", "--yes"])
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&errors).unwrap())
        .spawn()
        .unwrap();
    let mut waiting = false;
    for _ in 0..200 {
        let text = std::fs::read_to_string(&errors).unwrap_or_default();
        if text.contains("waiting for another coxia") {
            waiting = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    if !waiting {
        let _ = reset.kill();
    }
    assert!(waiting, "reset never waited for the env lock");

    up(&sandbox, "b");
    drop(lock);
    let status = reset.wait().unwrap();
    let message = std::fs::read_to_string(&errors).unwrap();
    assert_eq!(status.code(), Some(1), "{message}");
    assert!(message.contains("in use by b"), "{message}");
    assert!(store(&sandbox)["reset:shop"].is_null());
    assert_eq!(handle(&sandbox, "a", "pa").pgid, owner_process.pgid);
    assert!(alive(&owner_process));
}

#[test]
fn reset_service_flag_rejects_a_service_not_owned() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(
        &sandbox,
        &format!("{}\n{}", owner(&sandbox), user(&sandbox, r#""db""#)),
    );
    for args in [
        ["reset", "b", "--service", "db", "--yes"],
        ["reset", "a", "--service", "nope", "--yes"],
        ["reset", "a", "--service", "idp", "--yes"],
    ] {
        let out = sandbox.coxia(&args);
        assert_eq!(out.status.code(), Some(2), "{args:?}: {}", stderr(&out));
        assert!(stderr(&out).contains(args[3]), "{}", stderr(&out));
    }
    assert!(!state_dir(&sandbox).join("envs/a.json").exists());
}

#[test]
fn reset_json_lists_reset_entries() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, &owner(&sandbox));
    let out = sandbox.coxia(&["reset", "a", "--yes", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["env"], "a");
    assert_eq!(
        doc["reset"],
        serde_json::json!([{ "service": "db", "kind": "pgstub", "name": "shop" }])
    );
    assert_eq!(doc["skipped"][0]["service"], "idp");
    assert_eq!(doc["stopped_dependants"], serde_json::json!([]));
    assert_eq!(doc["summary"], serde_json::json!([]));
    let ids: Vec<&str> = doc["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["id"].as_str().unwrap())
        .collect();
    assert!(ids.contains(&"process:pa@a"), "{ids:?}");
}
