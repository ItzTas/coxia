mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Output;

use common::{Sandbox, stop_host_processes};
use coxia::lua::proc::{ProcHandle, alive};

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn json(out: &Output) -> serde_json::Value {
    assert!(out.status.success(), "{}", stderr(out));
    serde_json::from_slice(&out.stdout).unwrap()
}

fn state_dir(sandbox: &Sandbox) -> PathBuf {
    sandbox.dir.path().join("state/coxia")
}

fn snapshot_dir(sandbox: &Sandbox, name: &str) -> PathBuf {
    state_dir(sandbox).join("snapshots/a").join(name)
}

struct Cleanup<'a>(&'a Sandbox);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        stop_host_processes(self.0, &["a".to_string()], &[]);
    }
}

fn configure(sandbox: &Sandbox, contributions: &str) {
    let folder = sandbox.dir.path().join("config/coxia/plugins/stubs");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("init.lua"),
        include_str!("fixtures/config_stubs/stubs/init.lua"),
    )
    .unwrap();
    sandbox.write_config(&format!(
        r#"
service "db" {{ kind = "pgstub", port = 1 }}
service "idp" {{ kind = "idstub", port = 1 }}
env "a" {{
  applies = {{ "{dir}" }},
  {contributions},
  processes = {{ pa = {{ path = "{dir}", run = "sleep 300", runner = "background" }} }},
}}
"#,
        dir = sandbox.dir.path().display()
    ));
}

const OWNER: &str =
    r#"requires = { "db", "idp" }, db = { database = "shop" }, idp = { realm = "ra" }"#;

fn store(sandbox: &Sandbox) -> serde_json::Value {
    let file = state_dir(sandbox).join("plugins/stubs.json");
    match std::fs::read_to_string(file) {
        Ok(text) => serde_json::from_str(&text).unwrap(),
        Err(_) => serde_json::json!({}),
    }
}

fn handle(sandbox: &Sandbox) -> ProcHandle {
    let file = state_dir(sandbox).join("envs/a.json");
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap();
    serde_json::from_value(state["nodes"]["pa"]["handle"].clone()).unwrap()
}

fn up_with_data(sandbox: &Sandbox, data: &str) {
    let out = sandbox
        .coxia_command(sandbox.dir.path(), &["up", "a"])
        .env("STUB_DATA", data)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(store(sandbox)["data:shop"], data);
}

fn save(sandbox: &Sandbox, name: &str) {
    let out = sandbox.coxia(&["snapshot", "save", name, "--env", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

fn statuses(sandbox: &Sandbox) -> Vec<String> {
    let doc = json(&sandbox.coxia(&["status", "a", "--json"]));
    doc["envs"][0]["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|node| node["status"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn save_needs_a_running_env() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    let out = sandbox.coxia(&["snapshot", "save", "s1", "--env", "a"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("coxia up a"), "{}", stderr(&out));
    assert!(!snapshot_dir(&sandbox, "s1").exists());

    up_with_data(&sandbox, "one");
    let out = sandbox.coxia(&["down", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = sandbox.coxia(&["snapshot", "save", "s1", "--env", "a"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(!snapshot_dir(&sandbox, "s1").exists());
}

fn failing_save(sandbox: &Sandbox, args: &[&str]) {
    let out = sandbox
        .coxia_command(sandbox.dir.path(), args)
        .env("STUB_SNAPSHOT_FAIL", "1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("snapshot failed"), "{}", stderr(&out));
}

fn snapshot_entries(sandbox: &Sandbox) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(state_dir(sandbox).join("snapshots/a"))
        .map(|entries| {
            entries
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[test]
fn a_failed_save_keeps_what_was_there() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    up_with_data(&sandbox, "one");
    failing_save(&sandbox, &["snapshot", "save", "s1", "--env", "a"]);
    assert!(snapshot_entries(&sandbox).is_empty());

    save(&sandbox, "s1");
    up_with_data(&sandbox, "two");
    failing_save(
        &sandbox,
        &["snapshot", "save", "s1", "--env", "a", "--force"],
    );
    assert_eq!(snapshot_entries(&sandbox), ["s1"]);
    let data = snapshot_dir(&sandbox, "s1").join("db/data");
    assert_eq!(std::fs::read_to_string(data).unwrap(), "one");
    let doc = json(&sandbox.coxia(&["snapshot", "list", "--env", "a", "--json"]));
    assert_eq!(doc["snapshots"][0]["name"], "s1");
}

#[test]
fn save_then_restore_brings_data_back() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    up_with_data(&sandbox, "one");
    save(&sandbox, "s1");
    let dir = snapshot_dir(&sandbox, "s1");
    let mode = std::fs::metadata(&dir).unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o700);
    assert_eq!(std::fs::read_to_string(dir.join("db/data")).unwrap(), "one");
    up_with_data(&sandbox, "two");
    let before = handle(&sandbox);

    let out = sandbox.coxia(&["snapshot", "restore", "s1", "--env", "a", "--yes"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("restored: db (shop)"),
        "{}",
        stdout(&out)
    );
    let store = store(&sandbox);
    assert_eq!(store["data:shop"], "one");
    assert_eq!(store["restored-note"], "x");
    let after = handle(&sandbox);
    assert_ne!(after.pgid, before.pgid);
    assert!(!alive(&before));
    assert!(alive(&after));
    assert!(statuses(&sandbox).iter().all(|status| status == "ready"));
}

#[test]
fn restore_without_terminal_needs_yes() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    up_with_data(&sandbox, "one");
    save(&sandbox, "s1");
    up_with_data(&sandbox, "two");
    let before = handle(&sandbox);

    let out = sandbox.coxia(&["snapshot", "restore", "s1", "--env", "a"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("--yes"), "{}", stderr(&out));
    let store = store(&sandbox);
    assert_eq!(store["data:shop"], "two");
    assert!(store["restored-note"].is_null(), "{store}");
    assert_eq!(handle(&sandbox).pgid, before.pgid);
}

#[test]
fn save_over_existing_needs_force() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    up_with_data(&sandbox, "one");
    save(&sandbox, "s1");
    up_with_data(&sandbox, "two");

    let out = sandbox.coxia(&["snapshot", "save", "s1", "--env", "a"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("--force"), "{}", stderr(&out));
    let data = snapshot_dir(&sandbox, "s1").join("db/data");
    assert_eq!(std::fs::read_to_string(&data).unwrap(), "one");

    let out = sandbox.coxia(&["snapshot", "save", "s1", "--env", "a", "--force"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(std::fs::read_to_string(&data).unwrap(), "two");
}

#[test]
fn save_rejects_bad_name() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    up_with_data(&sandbox, "one");
    for name in ["../x", "Bad"] {
        let out = sandbox.coxia(&["snapshot", "save", name, "--env", "a"]);
        assert_eq!(out.status.code(), Some(2), "{name}: {}", stderr(&out));
        assert!(stderr(&out).contains(name), "{}", stderr(&out));
    }
    let created = std::fs::read_dir(state_dir(&sandbox).join("snapshots"))
        .map(|entries| entries.count())
        .unwrap_or(0);
    assert_eq!(created, 0);
}

#[test]
fn restore_refuses_when_the_env_no_longer_owns_the_service() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    up_with_data(&sandbox, "one");
    save(&sandbox, "s1");
    let before = handle(&sandbox);

    for (contributions, reason) in [
        (r#"requires = { "idp" }, idp = { realm = "ra" }"#, "db"),
        (
            r#"requires = { "db", "idp" }, db = { database = "blog" }, idp = { realm = "ra" }"#,
            "shop",
        ),
    ] {
        configure(&sandbox, contributions);
        let out = sandbox.coxia(&["snapshot", "restore", "s1", "--env", "a", "--yes"]);
        assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
        assert!(stderr(&out).contains(reason), "{}", stderr(&out));
        assert!(store(&sandbox)["restored-note"].is_null());
        assert_eq!(handle(&sandbox).pgid, before.pgid);
        assert!(alive(&before));
    }
}

#[test]
fn list_and_rm() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    up_with_data(&sandbox, "one");
    save(&sandbox, "s1");
    let saved = json(&sandbox.coxia(&["snapshot", "save", "--env", "a", "--json"]));
    let second = saved["snapshot"]["name"].as_str().unwrap().to_string();
    assert_eq!(second.len(), "20261215-103000".len(), "{second}");

    let doc = json(&sandbox.coxia(&["snapshot", "list", "--env", "a", "--json"]));
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["env"], "a");
    let snapshots = doc["snapshots"].as_array().unwrap();
    let names: Vec<&str> = snapshots
        .iter()
        .map(|snapshot| snapshot["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["s1", second.as_str()]);
    let first = &snapshots[0];
    assert!(first["created_at_ms"].as_u64().unwrap() > 0);
    assert_eq!(first["bytes"], 3);
    assert_eq!(
        first["services"],
        serde_json::json!([
            { "service": "db", "kind": "pgstub", "owned": "shop", "image": null, "bytes": 3 }
        ])
    );

    let out = sandbox.coxia(&["snapshot", "list", "--env", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let first_line = stdout(&out).lines().next().unwrap().to_string();
    assert!(first_line.starts_with("s1  "), "{first_line}");
    assert!(first_line.ends_with("  db  3 B"), "{first_line}");

    let doc = json(&sandbox.coxia(&["snapshot", "rm", "s1", "--env", "a", "--json"]));
    assert_eq!(
        doc,
        serde_json::json!({ "version": 1, "env": "a", "removed": "s1" })
    );
    assert!(!snapshot_dir(&sandbox, "s1").exists());
    let doc = json(&sandbox.coxia(&["snapshot", "list", "--env", "a", "--json"]));
    assert_eq!(doc["snapshots"][0]["name"], second.as_str());
    assert_eq!(doc["snapshots"].as_array().unwrap().len(), 1);

    let out = sandbox.coxia(&["snapshot", "rm", "s1", "--env", "a"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test]
fn save_lists_skipped_kinds() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    configure(&sandbox, OWNER);
    up_with_data(&sandbox, "one");

    let doc = json(&sandbox.coxia(&["snapshot", "save", "s1", "--env", "a", "--json"]));
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["snapshot"]["name"], "s1");
    assert_eq!(doc["snapshot"]["env"], "a");
    assert_eq!(doc["snapshot"]["services"][0]["service"], "db");
    assert_eq!(
        doc["skipped"],
        serde_json::json!([{ "service": "idp", "reason": "kind `idstub` has no snapshot" }])
    );

    let out = sandbox.coxia(&["snapshot", "save", "s2", "--env", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out).contains("skipped: idp (kind `idstub` has no snapshot)"),
        "{}",
        stdout(&out)
    );
}
