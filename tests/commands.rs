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

fn install_stubs(sandbox: &Sandbox) {
    let folder = sandbox.dir.path().join("config/coxia/plugins/stubs");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(
        folder.join("init.lua"),
        include_str!("fixtures/config_stubs/stubs/init.lua"),
    )
    .unwrap();
}

fn service_config(sandbox: &Sandbox, service: &str, requires: &str) {
    install_stubs(sandbox);
    let dir = sandbox.dir.path().display();
    sandbox.write_config(&format!(
        r#"
service "{service}" {{ kind = "idstub", port = 1 }}
env "a" {{ applies = {{ "{dir}" }}, requires = {{ {requires} }}, {service} = {{ realm = "ra" }} }}
env "b" {{ applies = {{ "{dir}/none" }}, requires = {{ {requires} }}, {service} = {{ use = "a" }} }}
"#
    ));
}

fn with_service() -> Sandbox {
    let sandbox = Sandbox::new();
    service_config(&sandbox, "idp", r#""idp""#);
    sandbox
}

#[test]
fn service_command_runs_with_the_env_contribution() {
    let sandbox = with_service();
    let out = sandbox.coxia(&["idp", "show", "x", "y", "--env", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "idp ra a x,y\n");
}

#[test]
fn service_command_follows_use() {
    let sandbox = with_service();
    let out = sandbox.coxia(&["idp", "show", "--env", "b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "idp ra b \n");
}

#[test]
fn env_flag_equals_form_and_position() {
    let sandbox = with_service();
    let out = sandbox.coxia(&["idp", "--env=a", "show", "z"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "idp ra a z\n");
}

#[test]
fn service_command_resolves_the_env_from_the_directory() {
    let sandbox = with_service();
    let out = sandbox.coxia(&["idp", "show"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "idp ra a \n");
}

#[test]
fn env_flag_without_value_is_usage_error() {
    let sandbox = with_service();
    let out = sandbox.coxia(&["idp", "show", "--env"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test]
fn env_flag_twice_is_usage_error() {
    let sandbox = with_service();
    let out = sandbox.coxia(&["idp", "show", "--env", "a", "--env=b"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
}

#[test]
fn unknown_service_command_lists_known_ones() {
    let sandbox = with_service();
    let out = sandbox.coxia(&["idp", "nope", "--env", "a"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("show"), "{}", stderr(&out));
}

#[test]
fn env_must_require_the_service() {
    let sandbox = Sandbox::new();
    service_config(&sandbox, "idp", "");
    let out = sandbox.coxia(&["idp", "show", "--env", "a"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("idp"), "{}", stderr(&out));
}

#[test]
fn service_named_like_builtin_is_rejected() {
    let sandbox = Sandbox::new();
    service_config(&sandbox, "up", r#""up""#);
    let out = sandbox.coxia(&["list"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("`up`"), "{}", stderr(&out));
}

#[test]
fn service_named_like_a_command_is_rejected() {
    let sandbox = Sandbox::new();
    service_config(&sandbox, "idp", r#""idp""#);
    let config = sandbox.dir.path().join("config/coxia/init.lua");
    let mut text = std::fs::read_to_string(&config).unwrap();
    text.push_str(r#"command "idp sync" { help = "x", run = function() end }"#);
    std::fs::write(&config, text).unwrap();
    let out = sandbox.coxia(&["list"]);
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("idp sync"), "{}", stderr(&out));
}

#[test]
fn help_lists_service_commands() {
    let sandbox = with_service();
    let out = sandbox.coxia(&["--help"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let text = stdout(&out);
    let section = text.split("Service commands:").nth(1).expect("section");
    for expected in ["idp show", "Show the contribution", "stubs"] {
        assert!(section.contains(expected), "{expected}: {section}");
    }
}
