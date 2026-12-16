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
    assert!(text.contains(&format!("`{INSTANCE}`")), "{text}");
    assert!(text.contains("init.lua"), "{text}");
    assert!(text.contains(&dir.display().to_string()), "{text}");
}
