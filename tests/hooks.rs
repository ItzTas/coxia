mod common;

use std::path::PathBuf;
use std::process::Output;

use common::{Sandbox, stop_host_processes};

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

struct Cleanup<'a>(&'a Sandbox);

impl Drop for Cleanup<'_> {
    fn drop(&mut self) {
        stop_host_processes(
            self.0,
            &["a".to_string(), "b".to_string(), "e".to_string()],
            &[],
        );
    }
}

fn dir(sandbox: &Sandbox) -> String {
    sandbox.dir.path().display().to_string()
}

fn trace(sandbox: &Sandbox) -> PathBuf {
    sandbox.dir.path().join("trace.txt")
}

fn write_probe_plugin(sandbox: &Sandbox, hooks: &str) {
    let folder = sandbox.dir.path().join("config/coxia/plugins/probe");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("init.lua"),
        format!(
            r#"return coxia.plugin {{
  name = "probe",
  api = 1,
  env_settings = {{ mark = "string" }},
  hooks = {{ {hooks} }},
}}"#
        ),
    )
    .unwrap();
}

fn append(sandbox: &Sandbox, text: &str) -> String {
    format!(
        r#"coxia.exec({{ "sh", "-c", "printf '%s\n' \"$1\" >> '{}'", "sh", {text} }})"#,
        trace(sandbox).display()
    )
}

fn env_block(sandbox: &Sandbox, extra: &str) -> String {
    format!(
        r#"env "e" {{
  probe = {{ mark = "m" }},
  processes = {{ p = {{ path = "{}", run = "sleep 300" }} }},
}}
{extra}"#,
        dir(sandbox)
    )
}

#[test]
fn hooks_run_in_order() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let plugin_hooks = ["before_up", "after_up", "after_down"]
        .map(|event| {
            format!(
                r#"{event} = function(env, ctx) {} end"#,
                append(&sandbox, &format!(r#""probe:{event}:" .. env.name"#))
            )
        })
        .join(",\n");
    write_probe_plugin(&sandbox, &plugin_hooks);
    let config_hooks = ["before_up", "after_up", "after_down"]
        .map(|event| {
            format!(
                r#"hook "{event}" (function(env, ctx) {} end)
hook "{event}" (function(env, ctx) {} end)"#,
                append(&sandbox, &format!(r#""first:{event}""#)),
                append(&sandbox, &format!(r#""second:{event}""#)),
            )
        })
        .join("\n");
    sandbox.write_config(&env_block(&sandbox, &config_hooks));

    assert!(sandbox.coxia(&["up", "e"]).status.success());
    assert!(sandbox.coxia(&["down", "e"]).status.success());

    let lines: Vec<String> = std::fs::read_to_string(trace(&sandbox))
        .unwrap()
        .lines()
        .map(str::to_string)
        .collect();
    assert_eq!(
        lines,
        [
            "probe:before_up:e",
            "first:before_up",
            "second:before_up",
            "probe:after_up:e",
            "first:after_up",
            "second:after_up",
            "probe:after_down:e",
            "first:after_down",
            "second:after_down",
        ]
    );
}

#[test]
fn hooks_receive_the_env_table() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    write_probe_plugin(&sandbox, "");
    let line = append(
        &sandbox,
        r#"env.name .. "|" .. env.processes.p.path .. "|" .. env.processes.p.runner .. "|" .. env.settings.probe.mark"#,
    );
    sandbox.write_config(&env_block(
        &sandbox,
        &format!(r#"hook "before_up" (function(env, ctx) {line} end)"#),
    ));

    assert!(sandbox.coxia(&["up", "e"]).status.success());

    let text = std::fs::read_to_string(trace(&sandbox)).unwrap();
    let expected = format!("e|{}|background|m\n", dir(&sandbox));
    assert_eq!(text, expected);
}

#[test]
fn failing_hook_names_its_plugin() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    write_probe_plugin(
        &sandbox,
        r#"before_up = function(env, ctx) error("plugin hook broke") end"#,
    );
    sandbox.write_config(&env_block(&sandbox, ""));

    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("probe"), "{message}");
    assert!(message.contains("plugin hook broke"), "{message}");
    assert!(!message.contains("stack traceback"), "{message}");
    assert!(!sandbox.dir.path().join("state/coxia/envs/e.json").exists());

    write_probe_plugin(&sandbox, "");
    sandbox.write_config(&env_block(
        &sandbox,
        r#"hook "before_up" (function(env, ctx) error("config hook broke") end)"#,
    ));
    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("config"), "{message}");
    assert!(message.contains("config hook broke"), "{message}");
    assert!(!sandbox.dir.path().join("state/coxia/envs/e.json").exists());
}

fn two_envs(sandbox: &Sandbox, extra: &str) -> String {
    format!(
        r#"env "a" {{ processes = {{ p = {{ path = "{0}", run = "sleep 300" }} }} }}
env "b" {{ requires = {{ "a" }}, processes = {{ p = {{ path = "{0}", run = "sleep 300" }} }} }}
{extra}"#,
        dir(sandbox)
    )
}

fn traced(sandbox: &Sandbox) -> Vec<String> {
    std::fs::read_to_string(trace(sandbox))
        .unwrap_or_default()
        .lines()
        .map(str::to_string)
        .collect()
}

#[test]
fn up_and_down_hooks_run_for_every_env_brought_up() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    let hooks = ["before_up", "after_up", "after_down"]
        .map(|event| {
            format!(
                r#"hook "{event}" (function(env, ctx) {} end)"#,
                append(&sandbox, &format!(r#""{event}:" .. env.name"#))
            )
        })
        .join("\n");
    sandbox.write_config(&two_envs(&sandbox, &hooks));

    assert!(sandbox.coxia(&["up", "b"]).status.success());
    assert!(sandbox.coxia(&["down", "b"]).status.success());

    let lines = traced(&sandbox);
    assert_eq!(
        &lines[..4],
        ["before_up:a", "before_up:b", "after_up:a", "after_up:b"]
    );
    let mut downs = lines[4..].to_vec();
    downs.sort();
    assert_eq!(downs, ["after_down:a", "after_down:b"]);
}

#[test]
fn failing_after_hooks_still_report_and_run_the_rest() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    write_probe_plugin(
        &sandbox,
        r#"after_up = function(env, ctx) error("up hook broke") end,
  after_down = function(env, ctx) if env.name == "b" then error("down hook broke") end end"#,
    );
    let hooks = ["after_up", "after_down"]
        .map(|event| {
            format!(
                r#"hook "{event}" (function(env, ctx) {} end)"#,
                append(&sandbox, &format!(r#""{event}:" .. env.name"#))
            )
        })
        .join("\n");
    sandbox.write_config(&two_envs(&sandbox, &hooks));

    let up = sandbox.coxia(&["up", "b"]);
    assert_eq!(up.status.code(), Some(1), "{}", stderr(&up));
    assert!(String::from_utf8_lossy(&up.stdout).contains("p  ready"));
    assert!(stderr(&up).contains("probe"), "{}", stderr(&up));
    assert!(stderr(&up).contains("up hook broke"), "{}", stderr(&up));
    assert_eq!(traced(&sandbox), ["after_up:a", "after_up:b"]);

    let down = sandbox.coxia(&["down", "b"]);
    assert_eq!(down.status.code(), Some(1), "{}", stderr(&down));
    assert!(String::from_utf8_lossy(&down.stdout).contains("p  stopped"));
    assert!(
        stderr(&down).contains("down hook broke"),
        "{}",
        stderr(&down)
    );
    let lines = traced(&sandbox);
    assert!(lines.contains(&"after_down:a".to_string()), "{lines:?}");
    assert!(lines.contains(&"after_down:b".to_string()), "{lines:?}");
}

#[test]
fn down_works_where_tmux_is_not_installed() {
    let sandbox = Sandbox::new();
    let _cleanup = Cleanup(&sandbox);
    sandbox.write_config(&env_block(&sandbox, ""));
    write_probe_plugin(&sandbox, "");
    let bin = sandbox.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    for tool in ["sh", "sleep"] {
        let found = std::process::Command::new("sh")
            .args(["-c", &format!("command -v {tool}")])
            .output()
            .unwrap();
        let source = String::from_utf8_lossy(&found.stdout).trim().to_string();
        std::os::unix::fs::symlink(source, bin.join(tool)).unwrap();
    }
    let run = |args: &[&str]| {
        sandbox
            .coxia_command(sandbox.dir.path(), args)
            .env("PATH", &bin)
            .output()
            .unwrap()
    };
    let up = run(&["up", "e"]);
    assert!(up.status.success(), "{}", stderr(&up));
    let down = run(&["down", "e"]);
    assert!(down.status.success(), "{}", stderr(&down));
}
