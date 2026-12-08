use super::*;
use crate::app::UntrustedMode;
use crate::paths::Paths;

const PLUGIN: &str = r#"
local function noop() end
return coxia.plugin {
  name = "gt",
  api = 1,
  kinds = {
    keycloak = {
      options = { port = "integer" },
      contribution = {
        realm = "string",
        wait = coxia.schema.opt(coxia.schema.list("string")),
      },
      owns = function(c) return c.realm end,
      late = noop,
      late_after = function(c) return c.wait or {} end,
      fragment = noop,
      ready = noop,
    },
    postgres = {
      options = { port = "integer" },
      contribution = { database = "string" },
      owns = function(c) return c.database end,
      fragment = noop,
      ready = noop,
    },
  },
}
"#;

const SERVICES: &str = r#"
service "keycloak" { kind = "keycloak", port = 8080 }
service "postgres" { kind = "postgres", port = 5432 }
"#;

async fn app_for(config: &str) -> (tempfile::TempDir, App) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        home: dir.path().join("home"),
        config_dir: dir.path().join("config"),
        state_dir: dir.path().join("state"),
    };
    let folder = paths.plugins_dir().join("gt");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("init.lua"), PLUGIN).unwrap();
    std::fs::write(
        paths.config_dir.join("init.lua"),
        format!("{SERVICES}{config}"),
    )
    .unwrap();
    let cwd = dir.path().to_path_buf();
    let app = App::load_with(paths, cwd, UntrustedMode::Skip)
        .await
        .unwrap();
    (dir, app)
}

fn proc(env: &str, name: &str) -> NodeId {
    process(env, name)
}

fn has_dep(graph: &Graph, node: &NodeId, dep: &NodeId) -> bool {
    graph.deps(node).contains(dep)
}

const PROC: &str = r#"{ path = "/tmp", run = "x" }"#;

#[tokio::test]
async fn process_waits_for_contributions_and_after() {
    let (_dir, app) = app_for(&format!(
        r#"env "a" {{
            requires = {{ "postgres" }},
            postgres = {{ database = "d" }},
            processes = {{ api = {PROC}, web = {{ path = "/tmp", run = "x", after = {{ "api" }} }} }},
        }}"#
    ))
    .await;
    let graph = Graph::build(&app, "a").unwrap();
    let apply_node = apply("postgres", "a");
    assert!(has_dep(&graph, &proc("a", "api"), &apply_node));
    assert!(has_dep(&graph, &proc("a", "web"), &proc("a", "api")));
    assert!(has_dep(
        &graph,
        &apply_node,
        &NodeId::Service("postgres".into())
    ));
    assert!(has_dep(&graph, &NodeId::Env("a".into()), &proc("a", "web")));
    assert!(has_dep(&graph, &NodeId::Env("a".into()), &apply_node));
}

#[tokio::test]
async fn required_env_comes_before_dependent_processes() {
    let (_dir, app) = app_for(&format!(
        r#"env "base" {{ processes = {{ db = {PROC} }} }}
        env "a" {{ requires = {{ "base" }}, processes = {{ api = {PROC} }} }}"#
    ))
    .await;
    let graph = Graph::build(&app, "a").unwrap();
    assert!(has_dep(
        &graph,
        &proc("a", "api"),
        &NodeId::Env("base".into())
    ));
    assert_eq!(graph.envs(), vec!["a".to_string(), "base".to_string()]);
    let order = graph.order();
    let position = |id: &NodeId| order.iter().position(|node| node == id).unwrap();
    assert!(position(&proc("base", "db")) < position(&proc("a", "api")));
    assert!(position(&NodeId::Env("base".into())) < position(&NodeId::Env("a".into())));
}

#[tokio::test]
async fn cycle_through_env_requires_is_reported_in_order() {
    let (_dir, app) = app_for(&format!(
        r#"env "a" {{ requires = {{ "b" }}, processes = {{ pa = {PROC} }} }}
        env "b" {{ requires = {{ "a" }}, processes = {{ pb = {PROC} }} }}"#
    ))
    .await;
    let err = Graph::build(&app, "a").unwrap_err();
    assert_eq!(
        err.to_string(),
        "dependency cycle: env:a -> process:pa@a -> env:b -> process:pb@b -> env:a"
    );
}

#[tokio::test]
async fn use_points_at_owner_apply() {
    let (_dir, app) = app_for(&format!(
        r#"env "a" {{ requires = {{ "keycloak" }}, keycloak = {{ realm = "r" }} }}
        env "b" {{
            requires = {{ "keycloak" }},
            keycloak = {{ use = "a" }},
            processes = {{ api = {PROC} }},
        }}"#
    ))
    .await;
    let graph = Graph::build(&app, "b").unwrap();
    assert!(has_dep(&graph, &proc("b", "api"), &apply("keycloak", "a")));
    assert!(!graph.nodes().any(|node| node == &apply("keycloak", "b")));
    assert!(
        !graph
            .nodes()
            .any(|node| matches!(node, NodeId::Late { env, .. } if env == "b"))
    );
}

#[tokio::test]
async fn use_of_an_owner_without_contribution_is_rejected() {
    let (_dir, app) = app_for(
        r#"env "a" {}
        env "b" { requires = { "keycloak" }, keycloak = { use = "a" } }"#,
    )
    .await;
    let err = Graph::build(&app, "b").unwrap_err();
    assert!(matches!(err, GraphError::UnknownUse { .. }), "{err}");
}

#[tokio::test]
async fn same_realm_declared_twice_names_both_envs() {
    let (_dir, app) = app_for(
        r#"env "a" { requires = { "keycloak" }, keycloak = { realm = "r" } }
        env "b" { requires = { "keycloak" }, keycloak = { realm = "r" } }"#,
    )
    .await;
    let err = Graph::build(&app, "a").unwrap_err();
    assert_eq!(
        err.to_string(),
        "service `keycloak`: `r` is declared by both env `a` and env `b`"
    );
}

#[tokio::test]
async fn late_depends_on_listed_processes() {
    let (_dir, app) = app_for(&format!(
        r#"env "a" {{
            requires = {{ "keycloak" }},
            keycloak = {{ realm = "r", wait = {{ "api" }} }},
            processes = {{ api = {PROC} }},
        }}"#
    ))
    .await;
    let graph = Graph::build(&app, "a").unwrap();
    let late = NodeId::Late {
        service: "keycloak".into(),
        env: "a".into(),
    };
    assert!(has_dep(&graph, &late, &apply("keycloak", "a")));
    assert!(has_dep(&graph, &late, &proc("a", "api")));
    assert!(has_dep(&graph, &NodeId::Env("a".into()), &late));
}

#[tokio::test]
async fn unknown_after_is_rejected() {
    let (_dir, app) = app_for(
        r#"env "a" { processes = { api = { path = "/tmp", run = "x", after = { "ghost" } } } }"#,
    )
    .await;
    let err = Graph::build(&app, "a").unwrap_err();
    assert!(
        matches!(&err, GraphError::UnknownAfter { after, .. } if after == "ghost"),
        "{err}"
    );
}

#[tokio::test]
async fn cycle_between_envs_without_processes_is_reported() {
    let (_dir, app) = app_for(
        r#"env "a" { requires = { "b" } }
        env "b" { requires = { "a" } }"#,
    )
    .await;
    let err = Graph::build(&app, "a").unwrap_err();
    assert_eq!(err.to_string(), "dependency cycle: env:a -> env:b -> env:a");
}

#[tokio::test]
async fn grouping_env_waits_for_required_envs() {
    let (_dir, app) = app_for(
        r#"env "base" {}
        env "group" { requires = { "base" } }"#,
    )
    .await;
    let graph = Graph::build(&app, "group").unwrap();
    let order = graph.order();
    let position = |id: &NodeId| order.iter().position(|node| node == id).unwrap();
    assert!(position(&NodeId::Env("base".into())) < position(&NodeId::Env("group".into())));
}
