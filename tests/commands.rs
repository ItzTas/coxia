mod common;

use std::process::Output;

use common::Sandbox;

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn write_plugin(sandbox: &Sandbox, lua: &str) {
    let folder = sandbox.dir.path().join("config/coxia/plugins/greeter");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("init.lua"), lua).unwrap();
}

const GREETER: &str = r#"return coxia.plugin {
  name = "greeter",
  api = 1,
  commands = {
    ["greet"] = {
      help = "Say hello",
      run = function(args, ctx) print("hello:" .. table.concat(args, ",")) end,
    },
    ["greet loud"] = {
      help = "Say hello loudly",
      run = function(args, ctx) print("HELLO:" .. table.concat(args, ",")) end,
    },
    ["greet fail"] = {
      help = "Always fails",
      run = function(args, ctx) error("no greeting today") end,
    },
  },
}"#;

#[test]
fn plugin_command_receives_remaining_args() {
    let sandbox = Sandbox::new();
    write_plugin(&sandbox, GREETER);

    let short = sandbox.coxia(&["greet", "a", "b"]);
    assert!(short.status.success(), "{}", stderr(&short));
    assert_eq!(stdout(&short), "hello:a,b\n");

    let long = sandbox.coxia(&["greet", "loud", "a", "b"]);
    assert!(long.status.success(), "{}", stderr(&long));
    assert_eq!(stdout(&long), "HELLO:a,b\n");
}

#[test]
fn config_commands_run_too() {
    let sandbox = Sandbox::new();
    sandbox.write_config(
        r#"command "ping" { help = "Pong", run = function(args, ctx) print("pong " .. #args) end }"#,
    );
    let out = sandbox.coxia(&["ping", "x"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "pong 1\n");
}

#[test]
fn a_failing_command_exits_1_naming_its_plugin() {
    let sandbox = Sandbox::new();
    write_plugin(&sandbox, GREETER);
    let out = sandbox.coxia(&["greet", "fail"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("greeter"), "{message}");
    assert!(message.contains("no greeting today"), "{message}");
    assert!(!message.contains("stack traceback"), "{message}");
}

#[test]
fn unknown_plugin_command_exits_2() {
    let sandbox = Sandbox::new();
    write_plugin(&sandbox, GREETER);
    let out = sandbox.coxia(&["wave", "now"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("unknown command `wave now`"), "{message}");
    assert!(message.contains("coxia --help"), "{message}");
    for name in ["greet", "greet loud", "greet fail"] {
        assert!(message.contains(name), "{message}");
    }
}

#[test]
fn help_lists_plugin_commands() {
    let sandbox = Sandbox::new();
    write_plugin(&sandbox, GREETER);
    sandbox.write_config(r#"command "ping" { help = "Pong", run = function() end }"#);
    let out = sandbox.coxia(&["--help"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let section = text.split("Plugin commands:").nth(1).expect("section");
    for expected in [
        "greet loud",
        "Say hello loudly",
        "greeter",
        "ping",
        "Pong",
        "config",
    ] {
        assert!(section.contains(expected), "{expected}: {section}");
    }
}

#[test]
fn help_has_no_plugin_section_when_loading_fails() {
    let sandbox = Sandbox::new();
    sandbox.write_config("this is not lua");
    let out = sandbox.coxia(&["--help"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!stdout(&out).contains("Plugin commands:"));
}

#[test]
fn the_help_subcommand_lists_plugin_commands_too() {
    let sandbox = Sandbox::new();
    write_plugin(&sandbox, GREETER);
    let out = sandbox.coxia(&["help"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(stdout(&out).contains("Plugin commands:"));
    assert!(stdout(&out).contains("greet loud"));
}

#[test]
fn a_command_named_like_a_builtin_subcommand_is_refused() {
    let sandbox = Sandbox::new();
    sandbox.write_config(r#"command "up now" { help = "x", run = function() end }"#);
    let out = sandbox.coxia(&["list"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("up now"), "{message}");
    assert!(message.contains("config"), "{message}");

    let sandbox = Sandbox::new();
    write_plugin(
        &sandbox,
        r#"return coxia.plugin { name = "greeter", api = 1,
  commands = { ["logs tail"] = { help = "x", run = function() end } } }"#,
    );
    let out = sandbox.coxia(&["list"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("logs tail"), "{message}");
    assert!(message.contains("greeter"), "{message}");
}
