use std::time::Duration;

use coxia::config::{Declarations, ReadyKind, Vars, build_config, evaluate_file};
use coxia::lua::new_runtime;
use coxia::paths::Paths;
use coxia::plugins::load_plugins;

const SPEC_EXAMPLE: &str = r#"
local dv = "~/Workspace/github.com/ItzTas/digitalventura"

service "keycloak" { kind = "keycloak", shared = true, port = 8080 }
service "postgres" { kind = "postgres", shared = true, port = 5432 }

env "gestao-dv" {
  applies  = { dv .. "/gestao-dv-*" },
  groups   = { "sesh", "work" },
  requires = { "keycloak", "postgres" },

  keycloak = {
    realm   = "gestao-dv",
    roles   = { "admin", "user" },
    clients = { { id = "gestao-dv-front", public = true } },
    users   = {
      { name = "admin", password = "admin", roles = { "admin" } },
      { name = "comum", password = "comum", roles = { "user" } },
    },
  },

  postgres = { database = "gestao_dv" },

  processes = {
    api = {
      path  = dv .. "/gestao-dv-api",
      run   = "./mvnw spring-boot:run -Dspring-boot.run.profiles=dev",
      ready = { tcp = 8081 },
      vars  = function(s) return {
        SERVER_PORT         = "8081",
        DB_URL              = s.postgres.jdbc_url,
        DB_USER             = s.postgres.user,
        DB_PASSWORD         = s.postgres.password,
        KEYCLOAK_ISSUER_URI = s.keycloak.issuer_uri,
      } end,
    },
    front = {
      path    = dv .. "/gestao-dv-front",
      run     = "npm run dev",
      runner  = "tmux",
      after   = { "api" },
      env_file = ".env.local",
      vars    = function(s) return {
        VITE_KEYCLOAK_URL       = s.keycloak.url,
        VITE_KEYCLOAK_REALM     = s.keycloak.realm,
        VITE_KEYCLOAK_CLIENT_ID = "gestao-dv-front",
        VITE_API_TARGET         = "http://localhost:8081",
      } end,
    },
  },

  logs = {
    default = { "api", "front" },
    views   = { backend = { "api", "keycloak", "postgres" } },
    hide    = { front = { "hmr update" } },
  },

  tmux = {
    windows = {
      { name = "editor", dir = "front", cmd = "nvim ." },
      { name = "api",    proc = "api" },
      { name = "front",  proc = "front" },
      { name = "shell",  dir = "api" },
      { name = "logs",   logs = { "api", "keycloak" } },
    },
  },
}

format "sesh" {
  render = function(envs)
    local lines = {}
    for _, e in ipairs(envs) do
      lines[#lines + 1] = (e.running and "● " or "○ ") .. e.name
    end
    return table.concat(lines, "\n")
  end,
}
"#;

async fn parse(code: &str) -> (coxia::config::Config, Paths, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_path_buf();
    let paths = Paths {
        home: root.join("home"),
        config_dir: root.join("config"),
        state_dir: root.join("state"),
    };
    let stubs = [
        (
            "stubs",
            include_str!("fixtures/config_stubs/stubs/init.lua"),
        ),
        ("tmux", include_str!("fixtures/config_stubs/tmux/init.lua")),
    ];
    for (name, stub) in stubs {
        let folder = paths.plugins_dir().join(name);
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("init.lua"), stub).unwrap();
    }
    let lua = new_runtime(&paths).unwrap();
    let registry = load_plugins(&lua, &paths).await.unwrap();
    let file = paths.config_dir.join("init.lua");
    std::fs::write(&file, code).unwrap();
    let sink = Declarations::new();
    evaluate_file(&lua, &file, &sink).await.unwrap();
    let config = build_config(sink, &registry, &paths).unwrap();
    (config, paths, dir)
}

#[tokio::test]
async fn parses_spec_example_shape() {
    let (config, paths, _dir) = parse(SPEC_EXAMPLE).await;
    let env = &config.envs["gestao-dv"];
    let dv = paths
        .home
        .join("Workspace/github.com/ItzTas/digitalventura");

    assert_eq!(env.groups, vec!["sesh", "work"]);
    assert_eq!(env.requires, vec!["keycloak", "postgres"]);
    assert_eq!(env.applies, vec![format!("{}/gestao-dv-*", dv.display())]);
    assert_eq!(env.contributions.len(), 2);
    assert!(env.plugin_settings.contains_key("tmux"));
    assert_eq!(env.logs.default, vec!["api", "front"]);
    assert_eq!(
        env.logs.views["backend"],
        vec!["api", "keycloak", "postgres"]
    );
    assert_eq!(env.logs.hide["front"], vec!["hmr update"]);

    let front = &env.processes["front"];
    assert_eq!(front.runner.as_deref(), Some("tmux"));
    assert_eq!(front.after, vec!["api"]);
    assert_eq!(front.path, dv.join("gestao-dv-front"));
    assert_eq!(front.env_files, vec![dv.join("gestao-dv-front/.env.local")]);
    assert!(matches!(front.vars, Vars::Function(_)));

    let ready = env.processes["api"].ready.clone().unwrap();
    assert_eq!(ready.kind, ReadyKind::Tcp(8081));
    assert_eq!(ready.timeout, Duration::from_secs(180));

    assert!(config.services["keycloak"].shared);
    assert!(config.formats.contains_key("sesh"));
}

#[tokio::test]
async fn tilde_paths_are_expanded() {
    let (config, paths, _dir) = parse(
        r#"env "x" { applies = { "~/w/*" }, processes = { p = { path = "~/w/p", run = "r", env_file = "~/e/.env" } } }"#,
    )
    .await;
    let env = &config.envs["x"];
    assert_eq!(env.applies, vec![format!("{}/w/*", paths.home.display())]);
    assert_eq!(env.processes["p"].path, paths.home.join("w/p"));
    assert_eq!(
        env.processes["p"].env_files,
        vec![paths.home.join("e/.env")]
    );
}
