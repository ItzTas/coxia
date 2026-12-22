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
    assert_eq!(stdout(&out), "idp ra a \n");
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

fn keycloak_env(sandbox: &Sandbox, clients: &str) {
    keycloak_env_with_users(
        sandbox,
        clients,
        r#"{ name = "admin", password = "dev-pass-1" }, { name = "bob", password = "dev-pass-2" }"#,
    );
}

fn keycloak_env_with_users(sandbox: &Sandbox, clients: &str, users: &str) {
    let dir = sandbox.dir.path().display();
    sandbox.write_config(&format!(
        r#"
service "kc" {{ kind = "keycloak", port = 1 }}
env "a" {{
  applies = {{ "{dir}" }},
  requires = {{ "kc" }},
  kc = {{
    realm = "t",
    clients = {{ {clients} }},
    users = {{ {users} }},
  }},
}}
"#
    ));
}

#[test]
fn service_account_clients_cannot_be_public() {
    let sandbox = Sandbox::new();
    keycloak_env(
        &sandbox,
        r#"{ id = "c", direct_access = true }, { id = "w", public = true, service_account = {} }"#,
    );
    let out = sandbox.coxia(&["kc", "token", "admin"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("clients[w]"), "{message}");
    assert!(message.contains("public = true"), "{message}");
}

#[test]
fn service_account_clients_accept_a_declared_secret() {
    let sandbox = Sandbox::new();
    keycloak_env(
        &sandbox,
        r#"{ id = "w", secret = "dev-secret", service_account = {} }"#,
    );
    let out = sandbox.coxia(&["kc", "token", "--env", "a"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(
        !message.contains("only a confidential client has a secret"),
        "{message}"
    );
    assert!(
        message.contains("keycloak: cannot reach http://localhost:1"),
        "{message}"
    );
}

#[test]
fn client_roles_map_client_ids_to_lists_of_role_names() {
    let sandbox = Sandbox::new();
    keycloak_env(
        &sandbox,
        r#"{ id = "c", direct_access = true }, { id = "w", service_account = { client_roles = { "view-users" } } }"#,
    );
    let listed = sandbox.coxia(&["kc", "token", "admin"]);
    assert_eq!(listed.status.code(), Some(1), "{}", stderr(&listed));
    let message = stderr(&listed);
    assert!(
        message.contains("clients[w].service_account.client_roles"),
        "{message}"
    );
    assert!(message.contains("client ids"), "{message}");

    keycloak_env_with_users(
        &sandbox,
        r#"{ id = "c", direct_access = true }"#,
        r#"{ name = "ana", password = "p", client_roles = { ["realm-management"] = "view-users" } }"#,
    );
    let flat = sandbox.coxia(&["kc", "token", "ana"]);
    assert_eq!(flat.status.code(), Some(1), "{}", stderr(&flat));
    let message = stderr(&flat);
    assert!(
        message.contains("users[ana].client_roles[realm-management]"),
        "{message}"
    );
    assert!(message.contains("list of role names"), "{message}");

    keycloak_env_with_users(
        &sandbox,
        r#"{ id = "c", direct_access = true }"#,
        r#"{ name = "ana", password = "p", client_roles = { ["realm-management"] = { [1] = "a", [3] = "b" } } }"#,
    );
    let sparse = sandbox.coxia(&["kc", "token", "ana"]);
    assert_eq!(sparse.status.code(), Some(1), "{}", stderr(&sparse));
    let message = stderr(&sparse);
    assert!(
        message.contains("users[ana].client_roles[realm-management]"),
        "{message}"
    );
    assert!(message.contains("list of role names"), "{message}");
}

#[test]
fn client_secrets_need_a_confidential_client() {
    let sandbox = Sandbox::new();
    for (clients, wanted) in [
        (
            r#"{ id = "c", direct_access = true, secret = "s" }"#,
            "public = false",
        ),
        (
            r#"{ id = "c", direct_access = true, public = false, secret = "" }"#,
            "empty",
        ),
    ] {
        keycloak_env(&sandbox, clients);
        let out = sandbox.coxia(&["kc", "token", "admin"]);
        assert_eq!(out.status.code(), Some(1), "{clients}: {}", stderr(&out));
        let message = stderr(&out);
        assert!(
            message.contains("clients[c].secret"),
            "{clients}: {message}"
        );
        assert!(message.contains(wanted), "{clients}: {message}");
    }
}

#[test]
fn token_unknown_user_lists_declared_users() {
    let sandbox = Sandbox::new();
    keycloak_env(&sandbox, r#"{ id = "c", direct_access = true }"#);
    let out = sandbox.coxia(&["kc", "token", "ghost"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("ghost"), "{message}");
    assert!(message.contains("admin"), "{message}");
    assert!(message.contains("bob"), "{message}");
}

#[test]
fn token_without_direct_access_client_says_how_to_fix() {
    let sandbox = Sandbox::new();
    keycloak_env(&sandbox, r#"{ id = "c" }"#);
    let out = sandbox.coxia(&["kc", "token", "admin"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("direct_access = true"),
        "{}",
        stderr(&out)
    );
}

#[test]
fn token_with_two_direct_access_clients_needs_client_flag() {
    let sandbox = Sandbox::new();
    keycloak_env(
        &sandbox,
        r#"{ id = "c", direct_access = true }, { id = "d", direct_access = true }"#,
    );
    let out = sandbox.coxia(&["kc", "token", "admin"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("--client"), "{}", stderr(&out));
}

#[test]
fn token_client_flag_must_name_a_declared_client() {
    let sandbox = Sandbox::new();
    keycloak_env(&sandbox, r#"{ id = "c", direct_access = true }"#);
    let out = sandbox.coxia(&["kc", "token", "admin", "--client", "zzz"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("zzz"), "{}", stderr(&out));
}

#[test]
fn token_rejects_unknown_flags_and_a_second_user() {
    let sandbox = Sandbox::new();
    keycloak_env(&sandbox, r#"{ id = "c", direct_access = true }"#);
    let flag = sandbox.coxia(&["kc", "token", "admin", "--bogus"]);
    assert_eq!(flag.status.code(), Some(1), "{}", stderr(&flag));
    assert!(stderr(&flag).contains("--json"), "{}", stderr(&flag));
    let user = sandbox.coxia(&["kc", "token", "admin", "bob"]);
    assert_eq!(user.status.code(), Some(1), "{}", stderr(&user));
    assert!(stderr(&user).contains("usage"), "{}", stderr(&user));
}

#[test]
fn token_without_a_user_needs_one_service_account_client() {
    let sandbox = Sandbox::new();
    for clients in [
        r#"{ id = "c", direct_access = true }"#,
        r#"{ id = "w", service_account = {} }, { id = "v", service_account = {} }"#,
    ] {
        keycloak_env(&sandbox, clients);
        let out = sandbox.coxia(&["kc", "token"]);
        assert_eq!(out.status.code(), Some(1), "{clients}: {}", stderr(&out));
        let message = stderr(&out);
        assert!(message.contains("service_account"), "{clients}: {message}");
        assert!(message.contains("--client"), "{clients}: {message}");
    }
}

#[test]
fn token_client_without_a_service_account_needs_a_user() {
    let sandbox = Sandbox::new();
    keycloak_env(&sandbox, r#"{ id = "c", direct_access = true }"#);
    let out = sandbox.coxia(&["kc", "token", "--client", "c"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let message = stderr(&out);
    assert!(message.contains("client `c`"), "{message}");
    assert!(message.contains("service_account"), "{message}");
}

#[test]
fn token_param_flag_needs_a_key_and_a_value() {
    let sandbox = Sandbox::new();
    keycloak_env(&sandbox, r#"{ id = "c", direct_access = true }"#);
    for tail in [
        &["--param"][..],
        &["--param", "scope"],
        &["--param", "=openid"],
    ] {
        let args = [&["kc", "token", "admin"][..], tail].concat();
        let out = sandbox.coxia(&args);
        assert_eq!(out.status.code(), Some(1), "{tail:?}: {}", stderr(&out));
        assert!(
            stderr(&out).contains("KEY=VALUE"),
            "{tail:?}: {}",
            stderr(&out)
        );
    }
}

#[test]
fn token_params_cannot_set_what_coxia_sends() {
    let sandbox = Sandbox::new();
    keycloak_env(
        &sandbox,
        r#"{ id = "c", direct_access = true, token_params = { password = "x" } }"#,
    );
    let configured = sandbox.coxia(&["kc", "token", "admin"]);
    assert_eq!(configured.status.code(), Some(1), "{}", stderr(&configured));
    let message = stderr(&configured);
    assert!(message.contains("`password`"), "{message}");
    assert!(message.contains("client `c`"), "{message}");

    keycloak_env(&sandbox, r#"{ id = "c", direct_access = true }"#);
    let flagged = sandbox.coxia(&["kc", "token", "admin", "--param", "grant_type=x"]);
    assert_eq!(flagged.status.code(), Some(1), "{}", stderr(&flagged));
    assert!(
        stderr(&flagged).contains("`grant_type`"),
        "{}",
        stderr(&flagged)
    );
}

#[test]
fn token_params_map_names_to_strings() {
    let sandbox = Sandbox::new();
    for params in [r#"{ scope = 1 }"#, r#"{ "openid" }"#] {
        keycloak_env(
            &sandbox,
            &format!(r#"{{ id = "c", direct_access = true, token_params = {params} }}"#),
        );
        let out = sandbox.coxia(&["kc", "token", "admin"]);
        assert_eq!(out.status.code(), Some(1), "{params}: {}", stderr(&out));
        let message = stderr(&out);
        assert!(message.contains("token_params"), "{params}: {message}");
        assert!(message.contains("string"), "{params}: {message}");
    }
}

#[test]
fn a_service_without_a_command_or_with_help_lists_its_commands() {
    let sandbox = Sandbox::new();
    sandbox.write_config(r#"service "db" { kind = "postgres" }"#);
    for args in [&["db"][..], &["db", "--help"], &["db", "-h"]] {
        let out = sandbox.coxia(args);
        assert!(out.status.success(), "{args:?}: {}", stderr(&out));
        let text = stdout(&out);
        assert!(text.contains("psql"), "{args:?}: {text}");
        assert!(
            text.contains("Open psql in the container"),
            "{args:?}: {text}"
        );
    }
}
