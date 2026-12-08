mod common;

use std::path::PathBuf;
use std::process::{Output, Stdio};
use std::time::{Duration, Instant};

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
        for handle in handles(self.0).into_iter().filter(alive) {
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

struct Spawned(Option<std::process::Child>);

impl Spawned {
    fn interrupt(&self) {
        let child = self.0.as_ref().unwrap();
        kill_process(Pid::from_raw(child.id() as i32).unwrap(), Signal::INT).unwrap();
    }

    fn finish(mut self) -> Output {
        self.0.take().unwrap().wait_with_output().unwrap()
    }

    fn pid(&self) -> u32 {
        self.0.as_ref().unwrap().id()
    }

    async fn exits_within(&mut self, secs: u64) -> bool {
        for _ in 0..secs * 20 {
            if self.0.as_mut().unwrap().try_wait().unwrap().is_some() {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        false
    }
}

impl Drop for Spawned {
    fn drop(&mut self) {
        if let Some(child) = self.0.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

fn spawn_up_args(sandbox: &Sandbox, args: &[&str]) -> Spawned {
    let child = sandbox
        .coxia_command(sandbox.dir.path(), args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    Spawned(Some(child))
}

fn spawn_up(sandbox: &Sandbox) -> Spawned {
    spawn_up_args(sandbox, &["up", "e"])
}

fn kill_all(sandbox: &Sandbox) {
    for handle in handles(sandbox) {
        if let Some(pgid) = Pid::from_raw(handle.pgid) {
            let _ = kill_process_group(pgid, Signal::KILL);
        }
    }
}

fn write_plugin(sandbox: &Sandbox, lua: &str) {
    write_plugin_named(sandbox, "probe", lua);
}

fn write_plugin_named(sandbox: &Sandbox, name: &str, lua: &str) {
    let dir = sandbox.dir.path().join("config/coxia/plugins").join(name);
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
fn lua_print_goes_to_stderr_and_leaves_up_json_parseable() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config(&format!(
        r#"
        hook "before_up" (function() print("from the hook") end)
        env "e" {{ processes = {{ p = {{ {} }} }} }}
        "#,
        sleeper(
            &sandbox,
            r#"vars = function() print("from vars") return {} end"#
        )
    ));
    let out = sandbox.coxia(&["up", "e", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value =
        serde_json::from_slice(&out.stdout).unwrap_or_else(|err| panic!("{err}: {}", stdout(&out)));
    assert_eq!(doc["env"], "e");
    assert!(stderr(&out).contains("from the hook"), "{}", stderr(&out));
    assert!(stderr(&out).contains("from vars"), "{}", stderr(&out));
}

#[test]
fn the_first_up_creates_state_folders_only_the_user_can_open() {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    let out = sandbox.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let mut pending = vec![state_dir(&sandbox)];
    let mut seen = Vec::new();
    while let Some(dir) = pending.pop() {
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        seen.push((dir.clone(), mode));
        for entry in std::fs::read_dir(&dir).unwrap().flatten() {
            if entry.file_type().unwrap().is_dir() {
                pending.push(entry.path());
            }
        }
    }
    assert!(seen.len() > 2, "{seen:?}");
    assert!(seen.iter().all(|(_, mode)| *mode == 0o700), "{seen:?}");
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
fn a_failed_node_ends_up_without_waiting_for_the_others() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let path = dir(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{
  bad = {{ path = "{path}", run = "echo boom; exit 3", ready = {{ log = "never", timeout = 10 }} }},
  slow = {{ path = "{path}", run = "echo waiting; sleep 300", ready = {{ log = "never", timeout = 8 }} }},
}} }}"#
    ));
    let started = Instant::now();
    let out = sandbox.coxia(&["up", "e"]);
    let took = started.elapsed();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(took < Duration::from_secs(2), "up took {took:?}");
    assert!(stderr(&out).contains("process:bad@e"), "{}", stderr(&out));
    let slow = node_handle(&sandbox, "e", "slow");
    assert!(alive(&slow));

    let out = sandbox.coxia(&["down", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!alive(&slow));
}

#[test]
fn a_node_whose_vars_resolve_after_a_sibling_failed_never_starts() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let path = dir(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{
  bad = {{ path = "{path}", run = "echo boom; exit 3", ready = {{ log = "never", timeout = 10 }} }},
  late = {{
    path = "{path}", run = "echo ready; sleep 300", ready = {{ log = "ready", timeout = 10 }},
    vars = function() coxia.exec({{ "sleep", "2" }}) return {{}} end,
  }},
}} }}"#
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("process:bad@e"), "{}", stderr(&out));
    let text = std::fs::read_to_string(state_dir(&sandbox).join("envs/e.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(state["nodes"].get("late").is_none(), "{state}");
    assert!(!state_dir(&sandbox).join("logs/e/late.log").exists());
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

fn after_down_probe(sandbox: &Sandbox) -> PathBuf {
    let trace = sandbox.dir.path().join("trace.txt");
    write_plugin(
        sandbox,
        &format!(
            r#"return coxia.plugin {{
  name = "probe",
  api = 1,
  env_settings = {{ mark = "string" }},
  hooks = {{ after_down = function(env, ctx)
    local line = env.name .. "|" .. env.processes.p.path .. "|" .. env.processes.p.runner .. "|" .. env.settings.probe.mark
    coxia.exec({{ "sh", "-c", "printf '%s\n' \"$1\" >> '{}'", "sh", line }})
  end }},
}}"#,
            trace.display()
        ),
    );
    trace
}

#[test]
fn down_with_a_broken_config_stops_the_env_and_runs_its_hooks() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let trace = after_down_probe(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ probe = {{ mark = "m" }}, processes = {{ p = {{ {} }} }} }}"#,
        sleeper(&sandbox, "")
    ));
    assert!(sandbox.coxia(&["up", "e"]).status.success());
    let started = node_handle(&sandbox, "e", "p");
    sandbox.write_config(r#"env "e" { processes = "#);

    let out = sandbox.coxia(&["down", "e"]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("init.lua"), "{}", stderr(&out));
    assert!(!alive(&started));
    let expected = format!("e|{}|background|m\n", dir(&sandbox));
    assert_eq!(std::fs::read_to_string(&trace).unwrap(), expected);
}

#[test]
fn down_inside_a_repo_whose_file_lost_its_trust_stops_the_env() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config("");
    let repo = sandbox.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let file = repo.join(".coxia.lua");
    let process = sleeper(&sandbox, "");
    std::fs::write(
        &file,
        format!(r#"env "r" {{ processes = {{ p = {{ {process} }}, q = {{ {process} }} }} }}"#),
    )
    .unwrap();
    let allowed = sandbox.coxia(&["allow", file.to_str().unwrap()]);
    assert!(allowed.status.success(), "{}", stderr(&allowed));
    let out = sandbox.coxia_in(&repo, &["up", "r"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let started = [
        node_handle(&sandbox, "r", "p"),
        node_handle(&sandbox, "r", "q"),
    ];
    std::fs::write(
        &file,
        format!(r#"env "r" {{ processes = {{ p = {{ {process} }} }} }}"#),
    )
    .unwrap();

    let out = sandbox.coxia_in(&repo, &["down", "r"]);

    assert!(out.status.success(), "{}", stderr(&out));
    assert!(started.iter().all(|handle| !alive(handle)));
}

#[test]
fn unnamed_down_where_no_env_applies_lists_the_envs_with_state() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config("");
    let repo = sandbox.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let file = repo.join(".coxia.lua");
    let process = sleeper(&sandbox, "");
    std::fs::write(
        &file,
        format!(r#"env "r" {{ processes = {{ p = {{ {process} }} }} }}"#),
    )
    .unwrap();
    let allowed = sandbox.coxia(&["allow", file.to_str().unwrap()]);
    assert!(allowed.status.success(), "{}", stderr(&allowed));
    assert!(sandbox.coxia_in(&repo, &["up", "r"]).status.success());
    std::fs::write(
        &file,
        format!("-- edited\n{}", std::fs::read_to_string(&file).unwrap()),
    )
    .unwrap();

    let out = sandbox.coxia_in(&repo, &["down"]);

    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("envs with state: r"),
        "{}",
        stderr(&out)
    );
    assert!(alive(&node_handle(&sandbox, "r", "p")));
}

#[test]
fn down_without_a_name_or_a_loadable_config_lists_the_envs_with_state() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let process = sleeper(&sandbox, "");
    sandbox.write_config(&format!(
        r#"env "shop" {{ processes = {{ p = {{ {process} }} }} }}
env "blog" {{ processes = {{ p = {{ {process} }} }} }}"#
    ));
    assert!(sandbox.coxia(&["up", "shop"]).status.success());
    assert!(sandbox.coxia(&["up", "blog"]).status.success());
    sandbox.write_config(r#"env "shop" { processes = "#);

    let out = sandbox.coxia(&["down"]);

    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("blog, shop"), "{}", stderr(&out));
    assert!(handles(&sandbox).iter().all(alive));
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
        "snapshot": { "processes": {}, "settings": {} },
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

#[test]
fn a_node_whose_runner_is_gone_keeps_its_status_with_alive_unknown() {
    let sandbox = Sandbox::new();
    single(&sandbox);
    let envs = state_dir(&sandbox).join("envs");
    std::fs::create_dir_all(&envs).unwrap();
    let state = serde_json::json!({
        "version": 1, "name": "e",
        "snapshot": { "processes": {}, "settings": {} },
        "nodes": { "p": {
            "id": "process:p@e", "status": "ready", "runner": "ghost",
            "handle": { "pgid": 2147483000, "start_ticks": 1 }, "url": null, "log": null,
            "stop_grace_secs": 1, "started_at_ms": 0, "start_order": 1
        } },
        "held_by": [], "holds": [], "started_for": null
    });
    std::fs::write(envs.join("e.json"), state.to_string()).unwrap();

    let out = sandbox.coxia(&["status", "e", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["envs"][0]["nodes"][0]["status"], "ready", "{doc}");
    assert_eq!(doc["envs"][0]["nodes"][0]["alive"], serde_json::Value::Null);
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
    assert!(stderr(&out).contains("held by b"), "{}", stderr(&out));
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
fn ctx_base_dir_is_the_directory_of_the_declaring_file() {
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
    exports = function(svc, c, ctx) return { dir = ctx.base_dir } end,
  } },
}"#,
    );
    let path = dir(&sandbox);
    sandbox.write_config(&format!(
        r#"
service "svc" {{ kind = "probe" }}
env "e" {{
  requires = {{ "svc" }},
  processes = {{ p = {{
    path = "{path}",
    run = "echo base=$B; sleep 300",
    ready = {{ log = "base=", timeout = 10 }},
    vars = function(s) return {{ B = s.svc.dir }} end,
  }} }},
}}
"#
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let log = std::fs::read_to_string(state_dir(&sandbox).join("logs/e/p.log")).unwrap();
    let config = sandbox
        .dir
        .path()
        .join("config/coxia")
        .canonicalize()
        .unwrap();
    assert!(log.contains(&format!("base={}", config.display())), "{log}");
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
    let child = spawn_up(&sandbox);
    let log = state_dir(&sandbox).join("logs/e/p.log");
    until("the process to be waiting for readiness", || {
        std::fs::read_to_string(&log).is_ok_and(|text| text.contains("starting"))
            && handles(&sandbox).iter().any(alive)
    })
    .await;
    child.interrupt();
    let out = child.finish();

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

fn diamond(sandbox: &Sandbox) {
    let process = sleeper(sandbox, "");
    sandbox.write_config(&format!(
        r#"
env "a" {{ processes = {{ pa = {{ {process} }} }} }}
env "b" {{ requires = {{ "a" }}, processes = {{ pb = {{ {process} }} }} }}
env "c" {{ requires = {{ "a" }}, processes = {{ pc = {{ {process} }} }} }}
env "d" {{ requires = {{ "b", "c" }}, processes = {{ pd = {{ {process} }} }} }}
"#
    ));
}

#[test]
fn diamond_releases_the_shared_env_with_the_last_holder() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    diamond(&sandbox);
    let out = sandbox.coxia(&["up", "d"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let a = node_handle(&sandbox, "a", "pa");
    let out = sandbox.coxia(&["down", "d"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!alive(&a));
    assert!(handles(&sandbox).is_empty());
}

#[test]
fn shared_env_is_released_when_the_last_of_two_holders_leaves() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    diamond(&sandbox);
    assert!(sandbox.coxia(&["up", "b"]).status.success());
    assert!(sandbox.coxia(&["up", "c"]).status.success());
    let a = node_handle(&sandbox, "a", "pa");
    assert!(sandbox.coxia(&["down", "b"]).status.success());
    assert!(alive(&a));
    assert!(sandbox.coxia(&["down", "c"]).status.success());
    assert!(!alive(&a));
    assert!(!state_dir(&sandbox).join("envs/a.json").exists());
}

#[test]
fn dead_holders_do_not_block_down() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    two_envs(&sandbox);
    assert!(sandbox.coxia(&["up", "b"]).status.success());
    kill_all(&sandbox);
    let out = sandbox.coxia(&["down", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn explicit_up_takes_over_an_auto_started_env() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    two_envs(&sandbox);
    assert!(sandbox.coxia(&["up", "b"]).status.success());
    assert!(sandbox.coxia(&["up", "a"]).status.success());
    let a = node_handle(&sandbox, "a", "pa");
    assert!(sandbox.coxia(&["down", "b"]).status.success());
    assert!(alive(&a));
}

fn probe_plugin(sandbox: &Sandbox, exports: &str) {
    write_plugin(
        sandbox,
        &format!(
            r#"return coxia.plugin {{
  name = "probe",
  api = 1,
  kinds = {{ probe = {{
    options = {{}},
    fragment = function() return nil end,
    ready = function() return true end,
    exports = function(svc, c, ctx) {exports} return {{}} end,
  }} }},
}}"#
        ),
    );
}

#[tokio::test]
async fn env_named_like_a_plugin_lock_does_not_hang_up() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    probe_plugin(&sandbox, r#"ctx.store:set("k", 1)"#);
    sandbox.write_config(
        r#"service "svc" { kind = "probe" }
env "plugin-probe" { requires = { "svc" }, processes = {} }"#,
    );
    let mut child = spawn_up_args(&sandbox, &["up", "plugin-probe"]);
    assert!(child.exits_within(10).await, "up hung on its own lock");
    assert!(child.finish().status.success());
}

#[test]
fn an_env_named_shared_is_a_config_error() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config(&format!(
        r#"env "shared" {{ processes = {{ p = {{ {} }} }} }}"#,
        sleeper(&sandbox, "")
    ));
    let out = sandbox.coxia(&["up", "shared"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("env name `shared` is reserved"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn down_and_status_of_an_unknown_env_exit_2() {
    let sandbox = Sandbox::new();
    single(&sandbox);
    for command in ["down", "status"] {
        let out = sandbox.coxia(&[command, "typo"]);
        assert_eq!(out.status.code(), Some(2), "{command}: {}", stderr(&out));
        assert!(stderr(&out).contains("typo"), "{}", stderr(&out));
    }
}

#[test]
fn down_of_a_path_like_name_creates_nothing() {
    let sandbox = Sandbox::new();
    single(&sandbox);
    let out = sandbox.coxia(&["down", "../x"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(!state_dir(&sandbox).join("x.lock").exists());
    assert!(!state_dir(&sandbox).join("locks").exists());
}

#[tokio::test]
async fn interrupt_while_waiting_for_a_lock_ends_up_at_once() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    single(&sandbox);
    let locks = state_dir(&sandbox).join("locks/env");
    std::fs::create_dir_all(&locks).unwrap();
    let file = std::fs::File::create(locks.join("e.lock")).unwrap();
    rustix::fs::flock(&file, rustix::fs::FlockOperation::LockExclusive).unwrap();
    let errors = sandbox.dir.path().join("up.err");
    let child = sandbox
        .coxia_command(sandbox.dir.path(), &["up", "e"])
        .stdout(Stdio::null())
        .stderr(std::fs::File::create(&errors).unwrap())
        .spawn()
        .unwrap();
    let mut child = Spawned(Some(child));
    until("up to wait for the env lock", || {
        std::fs::read_to_string(&errors)
            .is_ok_and(|text| text.contains("waiting for another coxia"))
    })
    .await;
    child.interrupt();
    assert!(child.exits_within(2).await, "Ctrl-C was ignored");
    assert!(!child.finish().status.success());
    drop(file);
    assert!(handles(&sandbox).is_empty());
    assert!(!state_dir(&sandbox).join("logs").exists());
}

#[tokio::test]
async fn interrupt_pending_before_the_first_wave_starts_nothing() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ {} }} }} }}
hook "before_up" (function() coxia.exec({{ "sleep", "2" }}) end)"#,
        sleeper(&sandbox, "")
    ));
    let child = spawn_up(&sandbox);
    let status = format!("/proc/{}/status", child.pid());
    until("coxia to catch SIGINT", || {
        std::fs::read_to_string(&status)
            .ok()
            .and_then(|text| {
                let line = text.lines().find(|l| l.starts_with("SigCgt:"))?;
                u64::from_str_radix(line.split_whitespace().nth(1)?, 16).ok()
            })
            .is_some_and(|caught| caught & 0x2 != 0)
    })
    .await;
    child.interrupt();
    let out = child.finish();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("interrupted"), "{}", stderr(&out));
    assert!(handles(&sandbox).is_empty());
}

#[tokio::test]
async fn second_interrupt_ends_up_at_once() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    write_plugin_named(
        &sandbox,
        "slow",
        r#"return coxia.plugin {
  name = "slow",
  api = 1,
  runners = { slow = {
    start = function() coxia.exec({ "sleep", "4" }) return {} end,
    stop = function() end,
    alive = function() return false end,
  } },
}"#,
    );
    sandbox.write_config(&format!(
        r#"env "e" {{ runner = "slow", processes = {{ p = {{ path = "{}", run = "x" }} }} }}"#,
        dir(&sandbox)
    ));
    let mut child = spawn_up(&sandbox);
    let state = state_dir(&sandbox).join("envs/e.json");
    until("the node to be recorded as starting", || {
        std::fs::read_to_string(&state).is_ok_and(|text| text.contains("\"starting\""))
    })
    .await;
    child.interrupt();
    tokio::time::sleep(Duration::from_millis(300)).await;
    child.interrupt();
    assert!(child.exits_within(3).await, "second Ctrl-C was ignored");
    let out = child.finish();
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("interrupted"), "{}", stderr(&out));
}

#[test]
fn failure_before_start_shows_no_log_from_the_previous_run() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ path = "{}", run = "echo OLDLINE; sleep 300", ready = {{ log = "OLDLINE", timeout = 10 }} }} }} }}"#,
        dir(&sandbox)
    ));
    assert!(sandbox.coxia(&["up", "e"]).status.success());
    assert!(sandbox.coxia(&["down", "e"]).status.success());
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ path = "{}", run = "x", vars = function() error("no vars") end }} }} }}"#,
        dir(&sandbox)
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("no vars"), "{}", stderr(&out));
    assert!(!stderr(&out).contains("OLDLINE"), "{}", stderr(&out));
}

#[test]
fn tracked_env_file_exits_2() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let repo = sandbox.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    common::git(&repo, &["init", "-q"]);
    std::fs::write(repo.join(".env"), "A=1\n").unwrap();
    common::git(&repo, &["add", ".env"]);
    common::git(&repo, &["commit", "-q", "-m", "init"]);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ path = "{}", run = "sleep 300", env_file = ".env" }} }} }}"#,
        repo.display()
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains(".env"), "{}", stderr(&out));
}

#[test]
fn a_node_after_a_failed_one_is_never_started() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let path = dir(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{
  a = {{ path = "{path}", run = "exit 3", ready = {{ log = "never", timeout = 10 }} }},
  b = {{ path = "{path}", run = "echo b; sleep 300", after = {{ "a" }} }},
}} }}"#
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(!state_dir(&sandbox).join("logs/e/b.log").exists());
    let text = std::fs::read_to_string(state_dir(&sandbox).join("envs/e.json")).unwrap();
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    assert!(state["nodes"].get("b").is_none(), "{text}");
}

#[test]
fn env_files_exist_before_the_process_starts() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{
  path = "{}", run = "cat .env; sleep 300", env_file = ".env",
  vars = {{ FOO = "bar" }}, ready = {{ log = "FOO=bar", timeout = 10 }},
}} }} }}"#,
        dir(&sandbox)
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
}
