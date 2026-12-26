mod common;

use std::path::{Path, PathBuf};

use common::Sandbox;
use coxia::app::{App, UntrustedMode};
use coxia::paths::Paths;
use coxia::select::{SelectError, resolve_env};

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn root(sandbox: &Sandbox) -> PathBuf {
    sandbox.dir.path().canonicalize().unwrap()
}

fn write_state(sandbox: &Sandbox, env: &str, status: &str) {
    let dir = sandbox.dir.path().join("state/coxia/envs");
    std::fs::create_dir_all(&dir).unwrap();
    let document = serde_json::json!({
        "version": 1,
        "name": env,
        "snapshot": { "processes": {}, "settings": {} },
        "nodes": { "api": {
            "id": "api", "status": status, "runner": "background",
            "handle": { "pid": 1 }, "url": null, "log": null,
            "stop_grace_secs": 5, "started_at_ms": 0
        } },
        "held_by": [], "holds": [], "started_for": null
    });
    std::fs::write(dir.join(format!("{env}.json")), document.to_string()).unwrap();
}

const TWO_ENVS: &str = r#"
env "a" { groups = { "work" }, processes = {} }
env "b" { groups = { "play" }, processes = {} }
"#;

#[test]
fn list_prints_one_name_per_line() {
    let sandbox = Sandbox::new();
    sandbox.write_config(TWO_ENVS);
    let out = sandbox.coxia(&["list"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "a\nb\n");
}

#[test]
fn list_filters_by_group() {
    let sandbox = Sandbox::new();
    sandbox.write_config(TWO_ENVS);
    let out = sandbox.coxia(&["list", "work"]);
    assert_eq!(stdout(&out), "a\n");
}

#[test]
fn list_here_uses_ancestors() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let deep = root.join("repo-x/src/deep");
    std::fs::create_dir_all(&deep).unwrap();
    sandbox.write_config(&format!(
        r#"
env "a" {{ applies = {{ "{0}/repo-*" }}, processes = {{}} }}
env "b" {{ applies = {{ "{0}/other-*" }}, processes = {{}} }}
"#,
        root.display()
    ));
    let out = sandbox.coxia_in(&deep, &["list", "--here"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "a\n");
}

#[test]
fn user_format_renders_running_dot() {
    let sandbox = Sandbox::new();
    sandbox.write_config(&format!(
        r#"
{TWO_ENVS}
format "sesh" {{
  render = function(envs)
    local lines = {{}}
    for _, e in ipairs(envs) do
      lines[#lines + 1] = (e.running and "● " or "○ ") .. e.name
    end
    return table.concat(lines, "\n")
  end,
}}
"#
    ));
    write_state(&sandbox, "a", "ready");
    write_state(&sandbox, "b", "stopped");
    let out = sandbox.coxia(&["list", "--format", "sesh"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "● a\n○ b\n");
}

#[test]
fn plugin_format_is_found() {
    let sandbox = Sandbox::new();
    sandbox.write_config(TWO_ENVS);
    write_plugin(&sandbox, "fmt", "shout");
    let out = sandbox.coxia(&["list", "--format", "shout"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "2\n");
}

fn write_plugin(sandbox: &Sandbox, name: &str, format: &str) {
    let dir = sandbox.dir.path().join("config/coxia/plugins").join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("init.lua"),
        format!(
            r#"return coxia.plugin {{
  name = "{name}",
  api = 1,
  formats = {{ {format} = {{ render = function(envs) return tostring(#envs) end }} }},
}}"#
        ),
    )
    .unwrap();
}

#[test]
fn format_defined_twice_exits_2_naming_both() {
    let sandbox = Sandbox::new();
    sandbox.write_config(&format!(
        r#"{TWO_ENVS}
format "shout" {{ render = function() return "x" end }}"#
    ));
    write_plugin(&sandbox, "fmt", "shout");
    let out = sandbox.coxia(&["list", "--format", "shout"]);
    assert_eq!(out.status.code(), Some(2));
    let text = stderr(&out);
    assert!(text.contains("config") && text.contains("fmt"), "{text}");
}

#[test]
fn unknown_format_exits_2() {
    let sandbox = Sandbox::new();
    sandbox.write_config(&format!(
        r#"{TWO_ENVS}
format "sesh" {{ render = function() return "x" end }}"#
    ));
    let out = sandbox.coxia(&["list", "--format", "nope"]);
    assert_eq!(out.status.code(), Some(2));
    let text = stderr(&out);
    assert!(text.contains("unknown format `nope`"), "{text}");
    assert!(text.contains("sesh"), "{text}");
}

#[test]
fn failing_render_exits_1_naming_the_function() {
    let sandbox = Sandbox::new();
    sandbox.write_config(&format!(
        r#"{TWO_ENVS}
format "bad" {{ render = function() error("boom") end }}"#
    ));
    let out = sandbox.coxia(&["list", "--format", "bad"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(stderr(&out).contains("boom"));
}

#[test]
fn list_json_shape() {
    let sandbox = Sandbox::new();
    sandbox.write_config(TWO_ENVS);
    write_state(&sandbox, "a", "starting");
    let out = sandbox.coxia(&["list", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let value: serde_json::Value = serde_json::from_str(&stdout(&out)).unwrap();
    assert_eq!(
        value,
        serde_json::json!({
            "version": 1,
            "envs": [
                { "name": "a", "groups": ["work"], "running": true, "here": false, "rule": null },
                { "name": "b", "groups": ["play"], "running": false, "here": false, "rule": null },
            ]
        })
    );
}

fn load(sandbox: &Sandbox, cwd: &Path) -> App {
    let home = sandbox.dir.path().to_path_buf();
    let paths = Paths::from_vars(|key| match key {
        "HOME" => Some(home.display().to_string()),
        "XDG_CONFIG_HOME" => Some(home.join("config").display().to_string()),
        "XDG_STATE_HOME" => Some(home.join("state").display().to_string()),
        _ => None,
    })
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime
        .block_on(App::load_with(
            paths,
            cwd.to_path_buf(),
            UntrustedMode::Skip,
        ))
        .unwrap()
}

#[test]
fn resolve_env_ambiguous_lists_candidates() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let cwd = root.join("repo-x");
    std::fs::create_dir_all(&cwd).unwrap();
    sandbox.write_config(&format!(
        r#"
env "a" {{ applies = {{ "{0}/repo-*" }}, processes = {{}} }}
env "b" {{ applies = {{ "{0}/repo-x" }}, processes = {{}} }}
env "c" {{ applies = {{ "{0}/zzz" }}, processes = {{}} }}
"#,
        root.display()
    ));
    let app = load(&sandbox, &cwd);
    let err = resolve_env(&app, None, false).unwrap_err();
    assert!(matches!(
        &err,
        SelectError::Ambiguous { candidates } if candidates == &["a", "b"]
    ));
    assert!(err.to_string().contains("a, b"));
}

#[test]
fn resolve_env_by_name_and_by_directory() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let cwd = root.join("repo-x");
    std::fs::create_dir_all(&cwd).unwrap();
    sandbox.write_config(&format!(
        r#"
env "a" {{ applies = {{ "{0}/repo-*" }}, processes = {{}} }}
env "b" {{ processes = {{}} }}
"#,
        root.display()
    ));
    let app = load(&sandbox, &cwd);
    assert_eq!(resolve_env(&app, Some("b"), false).unwrap(), "b");
    assert_eq!(resolve_env(&app, None, false).unwrap(), "a");
    assert!(matches!(
        resolve_env(&app, Some("zzz"), false),
        Err(SelectError::NoSuchEnv { .. })
    ));
    let elsewhere = load(&sandbox, &root);
    assert!(matches!(
        resolve_env(&elsewhere, None, false),
        Err(SelectError::NoneHere { .. })
    ));
}

#[test]
fn list_warns_once_about_untrusted_repo_file() {
    let sandbox = Sandbox::new();
    sandbox.write_config(TWO_ENVS);
    let repo = root(&sandbox).join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    std::fs::write(repo.join(".coxia.lua"), r#"env "r" { processes = {} }"#).unwrap();
    let out = sandbox.coxia_in(&repo, &["list"]);
    assert_eq!(out.status.code(), Some(0));
    let text = stderr(&out);
    assert_eq!(text.lines().count(), 1, "{text}");
    assert!(text.contains(repo.join(".coxia.lua").to_str().unwrap()));
    assert!(text.contains("coxia allow"));
    assert_eq!(stdout(&out), "a\nb\n");
}

#[test]
fn invalid_applies_glob_is_a_config_error() {
    let sandbox = Sandbox::new();
    sandbox.write_config(r#"env "a" { applies = { "/x/[abc" }, processes = {} }"#);
    let out = sandbox.coxia(&["list"]);
    assert_eq!(out.status.code(), Some(2));
    let text = stderr(&out);
    assert!(
        text.contains("env `a`") && text.contains("/x/[abc"),
        "{text}"
    );
}
