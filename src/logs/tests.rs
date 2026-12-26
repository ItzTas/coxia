use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use super::*;
use crate::config::{ProcessDef, ServiceDef, Vars};

fn process(name: &str) -> ProcessDef {
    ProcessDef {
        name: name.to_string(),
        path: PathBuf::new(),
        run: String::new(),
        runner: None,
        vars: Vars::Table(BTreeMap::new()),
        env_files: Vec::new(),
        ready: None,
        after: Vec::new(),
        url: None,
        grace: Duration::from_secs(5),
    }
}

fn env(names: &[&str], logs: LogsDef) -> EnvDef {
    EnvDef {
        name: "e".into(),
        origin: PathBuf::new(),
        base_dir: PathBuf::new(),
        rule: None,
        applies: Vec::new(),
        groups: Vec::new(),
        requires: Vec::new(),
        runner: None,
        vars: Vars::Table(BTreeMap::new()),
        processes: names
            .iter()
            .map(|name| (name.to_string(), process(name)))
            .collect(),
        contributions: BTreeMap::new(),
        logs,
        plugin_settings: BTreeMap::new(),
    }
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|item| item.to_string()).collect()
}

fn names(sources: &[LogSource]) -> Vec<&str> {
    sources.iter().map(LogSource::name).collect()
}

fn entry(source: &str, ts_ms: Option<u64>, line: &str) -> LogEntry {
    LogEntry {
        source: source.into(),
        ts_ms,
        line: line.into(),
    }
}

fn no_hide() -> BTreeMap<String, Vec<String>> {
    BTreeMap::new()
}

fn no_containers() -> BTreeMap<String, LogSource> {
    BTreeMap::new()
}

fn container(name: &str, project: &str) -> LogSource {
    LogSource::Container {
        name: name.into(),
        project: project.into(),
        service: name.into(),
    }
}

fn service(lua: &mlua::Lua, name: &str) -> ServiceDef {
    ServiceDef {
        name: name.into(),
        origin: PathBuf::new(),
        kind: "k".into(),
        shared: false,
        keep: false,
        options: lua.create_table().unwrap(),
    }
}

fn service_node(handle: serde_json::Value) -> crate::state::NodeState {
    crate::state::NodeState {
        id: "service:kc".into(),
        status: crate::state::NodeStatus::Ready,
        runner: None,
        handle,
        url: None,
        log: None,
        stop_grace_secs: 0,
        started_at_ms: 0,
        start_order: 0,
    }
}

#[test]
fn every_process_is_selected_when_nothing_is_configured() {
    let def = env(&["api", "web"], LogsDef::default());
    let sources = resolve_sources(
        Path::new("/l"),
        Some(&def),
        None,
        &no_containers(),
        &[],
        &[],
    )
    .unwrap();
    assert_eq!(names(&sources), ["api", "web"]);
    assert_eq!(
        sources[0],
        LogSource::File {
            name: "api".into(),
            path: PathBuf::from("/l/api.log")
        }
    );
}

#[test]
fn default_selection_used_without_names() {
    let logs = LogsDef {
        default: strings(&["web"]),
        ..LogsDef::default()
    };
    let def = env(&["api", "web"], logs);
    let sources = resolve_sources(
        Path::new("/l"),
        Some(&def),
        None,
        &no_containers(),
        &[],
        &[],
    )
    .unwrap();
    assert_eq!(names(&sources), ["web"]);
    let given = resolve_sources(
        Path::new("/l"),
        Some(&def),
        None,
        &no_containers(),
        &strings(&["api"]),
        &[],
    );
    assert_eq!(names(&given.unwrap()), ["api"]);
}

#[test]
fn view_expands_to_members() {
    let logs = LogsDef {
        views: BTreeMap::from([("backend".into(), strings(&["web", "api"]))]),
        ..LogsDef::default()
    };
    let def = env(&["api", "web", "db"], logs);
    let sources = resolve_sources(
        Path::new("/l"),
        Some(&def),
        None,
        &no_containers(),
        &strings(&["backend", "api"]),
        &[],
    )
    .unwrap();
    assert_eq!(names(&sources), ["web", "api"]);
}

#[test]
fn except_removes_sources() {
    let logs = LogsDef {
        views: BTreeMap::from([("noisy".into(), strings(&["web"]))]),
        ..LogsDef::default()
    };
    let def = env(&["api", "web", "db"], logs);
    let sources = resolve_sources(
        Path::new("/l"),
        Some(&def),
        None,
        &no_containers(),
        &[],
        &strings(&["db", "noisy"]),
    )
    .unwrap();
    assert_eq!(names(&sources), ["api"]);
}

#[test]
fn unknown_name_lists_accepted() {
    let logs = LogsDef {
        views: BTreeMap::from([("backend".into(), strings(&["api"]))]),
        ..LogsDef::default()
    };
    let def = env(&["api"], logs);
    let err = resolve_sources(
        Path::new("/l"),
        Some(&def),
        None,
        &no_containers(),
        &strings(&["nope"]),
        &[],
    )
    .unwrap_err();
    assert!(matches!(&err, LogsError::UnknownName { name, .. } if name == "nope"));
    assert_eq!(
        err.to_string(),
        "unknown log source `nope`, accepted: api, backend"
    );
}

#[test]
fn recorded_log_wins_and_state_only_envs_list_their_logs() {
    let mut state = crate::state::EnvState::new("e");
    let mut node = crate::state::NodeState {
        id: "process:api@e".into(),
        status: crate::state::NodeStatus::Ready,
        runner: None,
        handle: serde_json::Value::Null,
        url: None,
        log: Some(PathBuf::from("/elsewhere/api.log")),
        stop_grace_secs: 5,
        started_at_ms: 0,
        start_order: 0,
    };
    state.nodes.insert(node.id.clone(), node.clone());
    node.id = "service:db".into();
    state.nodes.insert(node.id.clone(), node);
    let from_state = resolve_sources(
        Path::new("/l"),
        None,
        Some(&state),
        &no_containers(),
        &[],
        &[],
    )
    .unwrap();
    assert_eq!(
        from_state,
        [LogSource::File {
            name: "api".into(),
            path: PathBuf::from("/elsewhere/api.log")
        }]
    );
    let def = env(&["api", "web"], LogsDef::default());
    let both = resolve_sources(
        Path::new("/l"),
        Some(&def),
        Some(&state),
        &no_containers(),
        &[],
        &[],
    )
    .unwrap();
    assert_eq!(
        both,
        [
            LogSource::File {
                name: "api".into(),
                path: PathBuf::from("/elsewhere/api.log")
            },
            LogSource::File {
                name: "web".into(),
                path: PathBuf::from("/l/web.log")
            }
        ]
    );
}

#[test]
fn services_with_a_container_are_log_sources_next_to_processes() {
    let def = env(&["api"], LogsDef::default());
    let containers = BTreeMap::from([("db".to_string(), container("db", "coxia-e"))]);
    let all = resolve_sources(Path::new("/l"), Some(&def), None, &containers, &[], &[]).unwrap();
    assert_eq!(names(&all), ["api", "db"]);
    let picked = resolve_sources(
        Path::new("/l"),
        Some(&def),
        None,
        &containers,
        &strings(&["db"]),
        &[],
    )
    .unwrap();
    assert_eq!(picked, [container("db", "coxia-e")]);
    let err = resolve_sources(
        Path::new("/l"),
        Some(&def),
        None,
        &containers,
        &strings(&["nope"]),
        &[],
    )
    .unwrap_err();
    assert_eq!(
        err.to_string(),
        "unknown log source `nope`, accepted: api, db"
    );
}

#[test]
fn containers_come_from_the_compose_file_and_from_state() {
    let dir = tempfile::tempdir().unwrap();
    let project = crate::compose::ComposeProject {
        name: "coxia-e".into(),
        file: dir.path().join("compose/coxia-e.json"),
        services: BTreeMap::from([("pg".to_string(), serde_json::json!({ "image": "x" }))]),
    };
    project.write().unwrap();
    let lua = mlua::Lua::new();
    let services = BTreeMap::from([
        ("pg".to_string(), service(&lua, "pg")),
        ("kc".to_string(), service(&lua, "kc")),
    ]);
    let mut def = env(&[], LogsDef::default());
    def.requires = strings(&["pg", "kc"]);
    let from_file = known_containers(dir.path(), &services, "e", Some(&def), None).unwrap();
    assert_eq!(
        from_file.into_values().collect::<Vec<_>>(),
        [container("pg", "coxia-e")]
    );
    let mut state = crate::state::EnvState::new("e");
    let handle = serde_json::json!({ "project": "coxia-shared", "service": "kc", "shared": true, "keep": false });
    state
        .nodes
        .insert("service:kc".into(), service_node(handle));
    let both = known_containers(dir.path(), &services, "e", Some(&def), Some(&state)).unwrap();
    assert_eq!(
        both.into_values().collect::<Vec<_>>(),
        [container("kc", "coxia-shared"), container("pg", "coxia-e")]
    );
    let state_only = known_containers(dir.path(), &services, "e", None, Some(&state)).unwrap();
    assert_eq!(
        state_only.into_values().collect::<Vec<_>>(),
        [container("kc", "coxia-shared")]
    );
}

#[test]
fn container_logs_ask_compose_for_the_window() {
    assert_eq!(
        container_log_args("pg", false, None),
        ["logs", "--no-log-prefix", "pg"]
    );
    assert_eq!(
        container_log_args("pg", true, Some(Duration::from_secs(600))),
        ["logs", "-f", "--since", "600s", "--no-log-prefix", "pg"]
    );
}

#[test]
fn parse_since_units() {
    assert_eq!(parse_since("30s").unwrap(), Duration::from_secs(30));
    assert_eq!(parse_since("5m").unwrap(), Duration::from_secs(300));
    assert_eq!(parse_since("2h").unwrap(), Duration::from_secs(7200));
    assert_eq!(parse_since("1d").unwrap(), Duration::from_secs(86400));
    for bad in ["", "m", "10", "1x", "-5m", "1.5h", "5 m"] {
        assert!(
            matches!(parse_since(bad), Err(LogsError::BadDuration(_))),
            "{bad}"
        );
    }
}

#[test]
fn since_filters_by_timestamp() {
    let hide = no_hide();
    let filter = Filter {
        hide: &hide,
        grep: None,
        since_ms: Some(1000),
    };
    assert!(filter.keeps(&entry("a", Some(1000), "on the edge")));
    assert!(!filter.keeps(&entry("a", Some(999), "too old")));
    assert!(filter.keeps(&entry("a", None, "no stamp")));
}

#[test]
fn hide_and_grep_select_lines_per_source() {
    let hide = BTreeMap::from([("api".to_string(), strings(&["noise", "spam"]))]);
    let filter = Filter {
        hide: &hide,
        grep: Some("keep"),
        since_ms: None,
    };
    assert!(filter.keeps(&entry("api", None, "keep this")));
    assert!(!filter.keeps(&entry("api", None, "keep the noise")));
    assert!(!filter.keeps(&entry("api", None, "other")));
    assert!(filter.keeps(&entry("web", None, "keep the noise")));
}

fn style(color: bool, clock: Option<TimeZone>, json: bool) -> Style {
    Style {
        width: 5,
        color,
        clock,
        json,
    }
}

#[test]
fn no_color_when_not_a_tty() {
    let line = style(false, None, false)
        .render(0, &entry("api", None, "hi"))
        .unwrap();
    assert_eq!(line, "api   | hi");
}

#[test]
fn color_cycles_through_six_colors() {
    let styled = style(true, None, false);
    let first = styled.render(0, &entry("api", None, "hi")).unwrap();
    let seventh = styled.render(6, &entry("api", None, "hi")).unwrap();
    let second = styled.render(1, &entry("api", None, "hi")).unwrap();
    assert_eq!(first, "\x1b[31mapi  \x1b[0m | hi");
    assert_eq!(first, seventh);
    assert_eq!(second, "\x1b[32mapi  \x1b[0m | hi");
}

#[test]
fn timestamps_use_the_given_zone() {
    let zone = jiff::tz::offset(-3).to_time_zone();
    let styled = style(false, Some(zone), false);
    let line = styled
        .render(0, &entry("api", Some(1_700_000_000_123), "hi"))
        .unwrap();
    assert_eq!(line, "19:13:20.123 api   | hi");
    let blank = styled.render(0, &entry("api", None, "hi")).unwrap();
    assert_eq!(blank, "             api   | hi");
}

#[test]
fn json_render_carries_source_and_ts() {
    let line = style(true, None, true)
        .render(0, &entry("api", Some(7), "hi"))
        .unwrap();
    let doc: serde_json::Value = serde_json::from_str(&line).unwrap();
    assert_eq!(
        doc,
        serde_json::json!({ "version": 1, "source": "api", "ts_ms": 7, "line": "hi" })
    );
}

#[test]
fn tail_reads_lines_and_keeps_partial_ones() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.log");
    let mut tail = Tail::new("a", &path);
    assert!(tail.poll().unwrap().is_empty());
    std::fs::write(&path, "1700000000000 one\nplain two\n1700000000002 thr").unwrap();
    let lines = tail.poll().unwrap();
    assert_eq!(
        lines,
        [
            entry("a", Some(1_700_000_000_000), "one"),
            entry("a", None, "plain two")
        ]
    );
    assert_eq!(
        tail.finish(),
        Some(entry("a", Some(1_700_000_000_002), "thr"))
    );
    assert_eq!(tail.finish(), None);
}

#[test]
fn tail_restarts_when_the_file_shrinks_or_is_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.log");
    std::fs::write(&path, "1700000000000 first run line\n").unwrap();
    let mut tail = Tail::new("a", &path);
    assert_eq!(tail.poll().unwrap().len(), 1);
    std::fs::write(&path, "1700000000001 b\n").unwrap();
    assert_eq!(
        tail.poll().unwrap(),
        [entry("a", Some(1_700_000_000_001), "b")]
    );
    std::fs::rename(&path, dir.path().join("a.log.1")).unwrap();
    assert!(tail.poll().unwrap().is_empty());
    std::fs::write(&path, "1700000000002 c is a longer line than before\n").unwrap();
    assert_eq!(
        tail.poll().unwrap(),
        [entry(
            "a",
            Some(1_700_000_000_002),
            "c is a longer line than before"
        )]
    );
}

#[test]
fn column_width_counts_characters_not_bytes() {
    let sources = ["açaí", "api"].map(|name| LogSource::File {
        name: name.into(),
        path: PathBuf::new(),
    });
    assert_eq!(column_width(&sources), 4);
}

#[test]
fn rotation_drains_the_old_file_before_the_new_one() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("a.log");
    std::fs::write(&path, "1700000000000 a1\n").unwrap();
    let mut tail = Tail::new("a", &path);
    assert_eq!(tail.poll().unwrap().len(), 1);
    let mut old = std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap();
    std::fs::rename(&path, dir.path().join("a.log.1")).unwrap();
    std::io::Write::write_all(&mut old, b"1700000000001 a2\n1700000000002 a3\n").unwrap();
    std::fs::write(&path, "1700000000003 b1\n").unwrap();
    let lines: Vec<String> = tail.poll().unwrap().into_iter().map(|e| e.line).collect();
    assert_eq!(lines, ["a2", "a3", "b1"]);
    assert!(tail.poll().unwrap().is_empty());
}
