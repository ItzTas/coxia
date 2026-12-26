mod common;

use std::path::{Path, PathBuf};
use std::process::Output;

use common::Sandbox;

const INSTANCE: &str = "kc-theme:foo-keycloak";

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn root(sandbox: &Sandbox) -> PathBuf {
    sandbox.dir.path().canonicalize().unwrap()
}

fn theme_rule(root: &Path) -> String {
    format!(
        r#"
rule "kc-theme" {{
  applies = {{ "{}/repos/*-keycloak" }},
  env = function(m)
    return {{
      processes = {{ theme = {{
        path = ".",
        run = "echo cwd=$(pwd); sleep 300",
        ready = {{ log = "cwd=", timeout = 10 }},
      }} }},
    }}
  end,
}}
"#,
        root.display()
    )
}

fn matched_dir(sandbox: &Sandbox) -> PathBuf {
    let dir = root(sandbox).join("repos/foo-keycloak");
    std::fs::create_dir_all(dir.join("src")).unwrap();
    dir
}

struct Down<'a> {
    sandbox: &'a Sandbox,
    cwd: PathBuf,
}

impl Drop for Down<'_> {
    fn drop(&mut self) {
        let out = self.sandbox.coxia_in(&self.cwd, &["down", INSTANCE]);
        if !std::thread::panicking() {
            assert!(out.status.success(), "{}", stderr(&out));
        }
    }
}

#[test]
fn up_from_inside_a_matched_dir_brings_the_instance_up() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let src = dir.join("src");
    let out = sandbox.coxia_in(&src, &["up"]);
    let _down = Down {
        sandbox: &sandbox,
        cwd: src.clone(),
    };
    assert!(out.status.success(), "{}", stderr(&out));

    let out = sandbox.coxia_in(&src, &["status", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let envs = doc["envs"].as_array().unwrap();
    assert_eq!(envs.len(), 1, "{doc}");
    assert_eq!(envs[0]["env"], INSTANCE);
    let theme = &envs[0]["nodes"][0];
    assert_eq!(theme["id"], format!("process:theme@{INSTANCE}"), "{doc}");
    assert_eq!(theme["status"], "ready", "{doc}");

    let log = sandbox
        .dir
        .path()
        .join("state/coxia/logs")
        .join(INSTANCE)
        .join("theme.log");
    let log = std::fs::read_to_string(log).unwrap();
    assert!(log.contains(&format!("cwd={}\n", dir.display())), "{log}");

    let out = sandbox.coxia_in(&src, &["list", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["envs"][0]["name"], INSTANCE, "{doc}");
    assert_eq!(doc["envs"][0]["rule"], "kc-theme", "{doc}");
    assert_eq!(doc["envs"][0]["here"], true, "{doc}");
    let out = sandbox.coxia_in(&src, &["list"]);
    assert_eq!(stdout(&out), format!("{INSTANCE}  (rule kc-theme)\n"));
}

#[test]
fn instance_and_env_both_applying_prompt_or_list_candidates() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&format!(
        r#"{}
env "plain" {{ applies = {{ "{}/repos/*" }}, processes = {{}} }}
"#,
        theme_rule(&root),
        root.display()
    ));
    let out = sandbox.coxia_in(&dir, &["up"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let text = stderr(&out);
    assert!(text.contains("several environments apply here"), "{text}");
    assert!(text.contains(INSTANCE), "{text}");
    assert!(text.contains("plain"), "{text}");
}

#[test]
fn instance_name_clash_with_env_is_an_error() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&format!(
        r#"{}
env "{INSTANCE}" {{ processes = {{}} }}
"#,
        theme_rule(&root)
    ));
    let out = sandbox.coxia_in(&dir, &["list"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let text = stderr(&out);
    assert!(text.contains(&format!("env `{INSTANCE}`")), "{text}");
    assert!(text.contains("rule `kc-theme`"), "{text}");
    assert!(text.contains("init.lua"), "{text}");
}

fn json(out: &Output) -> serde_json::Value {
    serde_json::from_slice(&out.stdout).unwrap_or_else(|err| panic!("{err}: {}", stderr(out)))
}

fn listed(sandbox: &Sandbox, cwd: &Path) -> Vec<serde_json::Value> {
    let out = sandbox.coxia_in(cwd, &["list", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    json(&out)["envs"].as_array().unwrap().clone()
}

fn up_inside<'a>(sandbox: &'a Sandbox, dir: &Path) -> Down<'a> {
    let down = Down {
        sandbox,
        cwd: sandbox.dir.path().to_path_buf(),
    };
    let out = sandbox.coxia_in(dir, &["up"]);
    assert!(out.status.success(), "{}", stderr(&out));
    down
}

fn registry(sandbox: &Sandbox) -> serde_json::Value {
    let file = sandbox.dir.path().join("state/coxia/instances.json");
    serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
}

#[test]
fn instance_is_listed_and_downed_from_elsewhere() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let _down = up_inside(&sandbox, &dir);

    let elsewhere = sandbox.dir.path();
    let envs = listed(&sandbox, elsewhere);
    assert_eq!(envs.len(), 1, "{envs:?}");
    assert_eq!(envs[0]["name"], INSTANCE);
    assert_eq!(envs[0]["rule"], "kc-theme");
    assert_eq!(envs[0]["running"], true);
    assert_eq!(envs[0]["here"], false);

    let out = sandbox.coxia_in(elsewhere, &["status", "--json"]);
    assert_eq!(json(&out)["envs"][0]["env"], INSTANCE);

    let out = sandbox.coxia_in(elsewhere, &["down", INSTANCE]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("theme  stopped"), "{}", stdout(&out));
}

#[test]
fn instance_stays_listed_after_down() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let _down = up_inside(&sandbox, &dir);
    let out = sandbox.coxia_in(&dir, &["down", INSTANCE]);
    assert!(out.status.success(), "{}", stderr(&out));

    let envs = listed(&sandbox, sandbox.dir.path());
    assert_eq!(envs.len(), 1, "{envs:?}");
    assert_eq!(envs[0]["name"], INSTANCE);
    assert_eq!(envs[0]["running"], false);
    assert_eq!(
        registry(&sandbox)["instances"][INSTANCE]["rule"],
        "kc-theme"
    );
}

#[test]
fn up_by_name_from_elsewhere_after_first_up() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let _down = up_inside(&sandbox, &dir);
    let out = sandbox.coxia_in(&dir, &["down", INSTANCE]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = sandbox.coxia_in(sandbox.dir.path(), &["up", INSTANCE]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = sandbox.coxia_in(sandbox.dir.path(), &["status", "--json"]);
    assert_eq!(json(&out)["envs"][0]["nodes"][0]["status"], "ready");
}

#[test]
fn up_unknown_instance_hints_to_run_inside() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let out = sandbox.coxia_in(sandbox.dir.path(), &["up", "kc-theme:foo"]);
    assert!(!out.status.success());
    let text = stderr(&out);
    assert!(
        text.contains("run `coxia up` from inside that directory once"),
        "{text}"
    );
}

#[test]
fn list_prunes_a_deleted_directory() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let down = up_inside(&sandbox, &dir);
    let out = sandbox.coxia_in(&dir, &["down", INSTANCE]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(listed(&sandbox, sandbox.dir.path()).len(), 1);

    std::mem::forget(down);
    std::fs::remove_dir_all(&dir).unwrap();
    assert!(listed(&sandbox, sandbox.dir.path()).is_empty());
    assert!(
        registry(&sandbox)["instances"]
            .as_object()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn a_symlinked_path_does_not_clash_with_the_registered_dir() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let link = root.join("link");
    std::os::unix::fs::symlink(&dir, &link).unwrap();
    let _down = up_inside(&sandbox, &link);
    assert_eq!(
        registry(&sandbox)["instances"][INSTANCE]["dir"],
        dir.display().to_string()
    );
    let envs = listed(&sandbox, &dir);
    assert_eq!(envs.len(), 1, "{envs:?}");
    let envs = listed(&sandbox, &link);
    assert_eq!(envs.len(), 1, "{envs:?}");
    assert_eq!(envs[0]["here"], true);
}

#[test]
fn down_works_for_an_instance_whose_rule_was_removed() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let down = up_inside(&sandbox, &dir);
    sandbox.write_config("");
    let out = sandbox.coxia_in(sandbox.dir.path(), &["down", INSTANCE]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("theme  stopped"), "{}", stdout(&out));
    std::mem::forget(down);
}

#[test]
fn a_corrupt_registry_warns_and_commands_still_work() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    sandbox.write_config(&theme_rule(&root));
    let state = sandbox.dir.path().join("state/coxia");
    std::fs::create_dir_all(&state).unwrap();
    std::fs::write(state.join("instances.json"), "{oops").unwrap();
    let out = sandbox.coxia_in(sandbox.dir.path(), &["list"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("instances.json"), "{}", stderr(&out));
}

fn stale_after_down(sandbox: &Sandbox) -> PathBuf {
    let dir = matched_dir(sandbox);
    sandbox.write_config(&theme_rule(&root(sandbox)));
    let down = up_inside(sandbox, &dir);
    let out = sandbox.coxia_in(&dir, &["down", INSTANCE]);
    assert!(out.status.success(), "{}", stderr(&out));
    std::mem::forget(down);
    dir
}

#[test]
fn a_prune_that_cannot_write_only_warns() {
    use std::os::unix::fs::PermissionsExt;
    let sandbox = Sandbox::new();
    let dir = stale_after_down(&sandbox);
    std::fs::remove_dir_all(&dir).unwrap();
    let state = sandbox.dir.path().join("state/coxia");
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o500)).unwrap();
    let out = sandbox.coxia_in(sandbox.dir.path(), &["list"]);
    std::fs::set_permissions(&state, std::fs::Permissions::from_mode(0o700)).unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("instances.json"), "{}", stderr(&out));
}

#[test]
fn an_entry_whose_rule_sits_in_a_skipped_file_survives() {
    let sandbox = Sandbox::new();
    let root = root(&sandbox);
    stale_after_down(&sandbox);
    sandbox.write_config("");
    let other = root.join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(other.join(".coxia.lua"), theme_rule(&root)).unwrap();
    let out = sandbox.coxia_in(&other, &["list"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stderr(&out).contains("not trusted"), "{}", stderr(&out));
    assert_eq!(
        registry(&sandbox)["instances"][INSTANCE]["rule"],
        "kc-theme"
    );
}

#[test]
fn a_removed_rule_is_forgotten_when_every_file_loaded() {
    let sandbox = Sandbox::new();
    stale_after_down(&sandbox);
    sandbox.write_config("");
    listed(&sandbox, sandbox.dir.path());
    assert!(
        registry(&sandbox)["instances"]
            .as_object()
            .unwrap()
            .is_empty()
    );
}

#[test]
fn up_with_a_corrupt_registry_fails_and_leaves_the_file_alone() {
    let sandbox = Sandbox::new();
    let dir = matched_dir(&sandbox);
    sandbox.write_config(&theme_rule(&root(&sandbox)));
    let state = sandbox.dir.path().join("state/coxia");
    std::fs::create_dir_all(&state).unwrap();
    let file = state.join("instances.json");
    std::fs::write(&file, "{oops").unwrap();
    let out = sandbox.coxia_in(&dir, &["up"]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("instances.json"), "{}", stderr(&out));
    assert_eq!(std::fs::read(&file).unwrap(), b"{oops");
    let out = sandbox.coxia_in(&dir, &["status", "--json"]);
    assert_eq!(json(&out)["envs"].as_array().map_or(0, Vec::len), 0);
}
