mod common;

use common::Sandbox;

fn write_plugin(sandbox: &Sandbox, folder: &str, lua: &str) {
    let dir = sandbox.dir.path().join("config/coxia/plugins").join(folder);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("init.lua"), lua).unwrap();
}

fn stdout(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &std::process::Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn runner_plugin(name: &str, runner: &str, extra: &str) -> String {
    format!(
        r#"return coxia.plugin {{
  name = "{name}",
  api = 1,
  {extra}
  runners = {{ {runner} = {{ start = function() end, stop = function() end, alive = function() end }} }},
}}"#
    )
}

#[test]
fn user_plugin_contributions_are_listed() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "demo",
        r#"return coxia.plugin {
  name = "demo",
  api = 1,
  commands = { ["demo hello"] = { help = "say hello", run = function() end } },
  formats = { demo = { render = function() end } },
  hooks = { after_up = function() end },
}"#,
    );
    let out = sandbox.coxia(&["plugins"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let demo = text.lines().find(|l| l.starts_with("demo  ")).unwrap();
    assert!(demo.contains("commands: demo hello"));
    assert!(demo.contains("formats: demo"));
    assert!(demo.contains("hooks: after_up"));
    assert!(!demo.contains("runners"));
    assert!(
        text.lines()
            .any(|l| l.starts_with("background  builtin  runners: background"))
    );
}

#[test]
fn plugin_asking_for_api_2_is_refused() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "future",
        "return coxia.plugin { name = \"future\", api = 2 }",
    );
    let out = sandbox.coxia(&["plugins"]);
    assert_eq!(out.status.code(), Some(2));
    let message = stderr(&out);
    assert!(message.contains("future"));
    assert!(message.contains("API 2"));
    assert!(message.contains("provides 1"));
}

#[test]
fn two_plugins_with_same_runner_conflict() {
    let sandbox = Sandbox::new();
    write_plugin(&sandbox, "alpha", &runner_plugin("alpha", "shared", ""));
    write_plugin(&sandbox, "beta", &runner_plugin("beta", "shared", ""));
    let out = sandbox.coxia(&["plugins"]);
    assert_eq!(out.status.code(), Some(2));
    let message = stderr(&out);
    assert!(message.contains("alpha"));
    assert!(message.contains("beta"));
    assert!(message.contains("shared"));
}

#[test]
fn user_plugin_replaces_builtin_only_with_replaces() {
    let sandbox = Sandbox::new();
    write_plugin(&sandbox, "mine", &runner_plugin("mine", "background", ""));
    let refused = sandbox.coxia(&["plugins"]);
    assert_eq!(refused.status.code(), Some(2));
    assert!(stderr(&refused).contains("background"));

    write_plugin(
        &sandbox,
        "mine",
        &runner_plugin("mine", "background", r#"replaces = "background","#),
    );
    let out = sandbox.coxia(&["plugins"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    assert!(text.lines().any(|l| l.starts_with("mine  ")));
    assert!(!text.lines().any(|l| l.starts_with("background  ")));
}

#[test]
fn replacing_an_unknown_plugin_is_refused() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "mine",
        &runner_plugin("mine", "other", r#"replaces = "ghost","#),
    );
    let out = sandbox.coxia(&["plugins"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("ghost"));
}

#[test]
fn folder_name_must_match_declared_name() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "folder",
        "return coxia.plugin { name = \"other\", api = 1 }",
    );
    let out = sandbox.coxia(&["plugins"]);
    assert_eq!(out.status.code(), Some(2));
    let message = stderr(&out);
    assert!(message.contains("folder"));
    assert!(message.contains("other"));
}

#[test]
fn plugin_calling_exec_at_load_fails_with_its_name() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "eager",
        "coxia.exec({ \"true\" })\nreturn coxia.plugin { name = \"eager\", api = 1 }",
    );
    let out = sandbox.coxia(&["plugins"]);
    assert_eq!(out.status.code(), Some(2));
    let message = stderr(&out);
    assert!(message.contains("eager"));
    assert!(message.contains("coxia.exec isn't available"));
}

#[test]
fn declaration_with_unknown_key_is_refused() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "typo",
        "return coxia.plugin { name = \"typo\", api = 1, runner = {} }",
    );
    let out = sandbox.coxia(&["plugins"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("unknown key `runner`"));
}

#[test]
fn runner_missing_a_function_is_refused() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "half",
        "return coxia.plugin { name = \"half\", api = 1, runners = { half = { start = function() end } } }",
    );
    let out = sandbox.coxia(&["plugins"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(stderr(&out).contains("runners.half"));
}

#[test]
fn plugins_json_has_version_1() {
    let sandbox = Sandbox::new();
    let out = sandbox.coxia(&["plugins", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["version"], 1);
    let first = &doc["plugins"][0];
    assert_eq!(first["name"], "background");
    assert_eq!(first["source"], "builtin");
    assert_eq!(
        first["provides"]["runners"],
        serde_json::json!(["background"])
    );
    assert_eq!(first["provides"]["hooks"], serde_json::json!([]));
}

#[test]
fn kind_with_schema_options_and_contribution_is_listed() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "pg",
        r#"return coxia.plugin {
  name = "pg",
  api = 1,
  kinds = { pgkind = {
    options = { port = "integer?" },
    contribution = { database = "string?", seed = coxia.schema.opt({ file = "string" }) },
    owns = function() end,
    fragment = function() end,
    ready = function() end,
    apply = function() end,
    exports = function() end,
  } },
}"#,
    );
    let out = sandbox.coxia(&["plugins"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stdout(&out)
            .lines()
            .any(|l| l.starts_with("pg  ") && l.contains("kinds: pgkind"))
    );
}

#[test]
fn kind_with_bad_options_schema_names_the_plugin() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "pg",
        r#"return coxia.plugin {
  name = "pg",
  api = 1,
  kinds = { pgkind = {
    options = { port = "integr?" },
    fragment = function() end,
    ready = function() end,
  } },
}"#,
    );
    let out = sandbox.coxia(&["plugins"]);
    assert_eq!(out.status.code(), Some(2));
    let message = stderr(&out);
    assert!(message.contains("pg"));
    assert!(message.contains("kinds.pgkind.options"));
    assert!(message.contains("integr?"));
}

#[test]
fn plugin_cannot_reach_io_or_os_execute() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "sneaky",
        r#"assert(io == nil and os.execute == nil and os.remove == nil)
assert(os.getenv("HOME") ~= nil)
assert(package.loadlib == nil)
return coxia.plugin { name = "sneaky", api = 1 }"#,
    );
    let out = sandbox.coxia(&["plugins"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn kind_declares_the_default_ready_timeout_of_its_services() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "slow",
        r#"return coxia.plugin {
  name = "slow",
  api = 1,
  kinds = { slow = {
    ready_timeout = 1,
    options = {},
    fragment = function() return nil end,
    ready = function() return false end,
  } },
}"#,
    );
    sandbox.write_config(
        r#"service "svc" { kind = "slow" }
env "e" { requires = { "svc" }, processes = {} }"#,
    );
    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("not ready after 1s"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn a_service_ready_timeout_option_overrides_the_kind_default() {
    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        "slow",
        r#"return coxia.plugin {
  name = "slow",
  api = 1,
  kinds = { slow = {
    ready_timeout = 600,
    options = { ready_timeout = "integer?" },
    fragment = function() return nil end,
    ready = function() return false end,
  } },
}"#,
    );
    sandbox.write_config(
        r#"service "svc" { kind = "slow", ready_timeout = 1 }
env "e" { requires = { "svc" }, processes = {} }"#,
    );
    let out = sandbox.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("not ready after 1s"),
        "{}",
        stderr(&out)
    );
}
