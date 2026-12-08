mod common;

use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::{Command, Output};
use std::time::Duration;

use common::{Sandbox, stop_host_processes};
use tempfile::TempDir;

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

struct Tmux {
    sandbox: Sandbox,
    socket_dir: TempDir,
    envs: Vec<String>,
}

impl Tmux {
    fn new(envs: &[&str]) -> Tmux {
        Tmux {
            sandbox: Sandbox::new(),
            socket_dir: TempDir::new().expect("create tmux dir"),
            envs: envs.iter().map(|env| env.to_string()).collect(),
        }
    }

    fn dir(&self) -> String {
        self.sandbox.dir.path().display().to_string()
    }

    fn socket_var(&self) -> String {
        self.socket_dir.path().display().to_string()
    }

    fn coxia(&self, args: &[&str]) -> Output {
        let mut command = self.sandbox.coxia_command(self.sandbox.dir.path(), args);
        command.env("TMUX_TMPDIR", self.socket_dir.path());
        command.output().expect("run coxia")
    }

    fn tmux_command(&self, args: &[&str]) -> Command {
        let mut command = Command::new("tmux");
        command
            .args(args)
            .env_remove("TMUX")
            .env("TMUX_TMPDIR", self.socket_dir.path())
            .env("HOME", self.sandbox.dir.path())
            .env("XDG_CONFIG_HOME", self.sandbox.dir.path().join("config"));
        command
    }

    fn tmux(&self, args: &[&str]) -> Output {
        self.tmux_command(args).output().expect("run tmux")
    }

    fn windows(&self, session: &str) -> Vec<String> {
        let out = self.tmux(&["list-windows", "-t", session, "-F", "#{window_name}"]);
        stdout(&out).lines().map(str::to_string).collect()
    }

    fn has_session(&self, session: &str) -> bool {
        let target = format!("={session}");
        self.tmux(&["has-session", "-t", &target]).status.success()
    }

    fn log_of(&self, env: &str, process: &str) -> PathBuf {
        let text = std::fs::read_to_string(
            self.sandbox
                .dir
                .path()
                .join(format!("state/coxia/envs/{env}.json")),
        )
        .expect("read env state");
        let state: serde_json::Value = serde_json::from_str(&text).unwrap();
        PathBuf::from(state["nodes"][process]["log"].as_str().expect("log path"))
    }
}

impl Drop for Tmux {
    fn drop(&mut self) {
        let vars = [("TMUX_TMPDIR", self.socket_var())];
        let vars: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (*k, v.as_str())).collect();
        stop_host_processes(&self.sandbox, &self.envs, &vars);
        let _ = self.tmux_command(&["kill-server"]).output();
    }
}

async fn until(what: &str, check: impl Fn() -> bool) {
    for _ in 0..200 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

fn tmux_process(path: &str, echo: &str) -> String {
    format!(
        r#"{{ path = "{path}", run = "echo {echo}; sleep 300", runner = "tmux", ready = {{ log = "{echo}", timeout = 10 }} }}"#
    )
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn tmux_runner_logs_first_line() {
    let tmux = Tmux::new(&["e"]);
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ path = "{}", run = "echo first; sleep 300", runner = "tmux" }} }} }}"#,
        tmux.dir()
    ));

    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let log = tmux.log_of("e", "p");
    until("the log to hold `first`", || {
        std::fs::read_to_string(&log).is_ok_and(|text| text.contains("first"))
    })
    .await;
    assert_eq!(tmux.windows("coxia-e"), ["p"]);
    let go_dir = tmux.sandbox.dir.path().join("state/coxia/tmux");
    let leftovers = std::fs::read_dir(&go_dir).map_or(0, Iterator::count);
    assert_eq!(leftovers, 0, "the go file is removed by the pane script");
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn layout_windows_are_in_order() {
    let tmux = Tmux::new(&["e"]);
    let dir = tmux.dir();
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{
  processes = {{
    api = {api},
    web = {web},
    extra = {extra},
  }},
  tmux = {{ windows = {{
    {{ name = "shell", dir = "api" }},
    {{ name = "web", proc = "web" }},
    {{ name = "api", proc = "api" }},
    {{ name = "logs", logs = {{ "api" }} }},
  }} }},
}}"#,
        api = tmux_process(&dir, "api"),
        web = tmux_process(&dir, "web"),
        extra = tmux_process(&dir, "extra"),
    ));

    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    assert_eq!(
        tmux.windows("coxia-e"),
        ["shell", "web", "api", "logs", "extra"]
    );
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn windows_follow_the_base_index() {
    let tmux = Tmux::new(&["e"]);
    let conf = tmux.sandbox.dir.path().join("config/tmux");
    std::fs::create_dir_all(&conf).unwrap();
    std::fs::write(conf.join("tmux.conf"), "set -g base-index 1\n").unwrap();
    let dir = tmux.dir();
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{
  processes = {{ api = {api}, extra = {extra} }},
  tmux = {{ windows = {{
    {{ name = "shell", dir = "api" }},
    {{ name = "api", proc = "api" }},
  }} }},
}}"#,
        api = tmux_process(&dir, "api"),
        extra = tmux_process(&dir, "extra"),
    ));

    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let listed = tmux.tmux(&[
        "list-windows",
        "-t",
        "coxia-e",
        "-F",
        "#{window_index}:#{window_name}",
    ]);
    assert_eq!(stdout(&listed), "1:shell\n2:api\n3:extra\n");
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn down_closes_the_session() {
    let tmux = Tmux::new(&["a.b"]);
    let dir = tmux.dir();
    tmux.sandbox.write_config(&format!(
        r#"env "a.b" {{
  processes = {{ p = {p} }},
  tmux = {{ windows = {{ {{ name = "shell", dir = "p" }}, {{ name = "p", proc = "p" }} }} }},
}}"#,
        p = tmux_process(&dir, "p"),
    ));
    assert!(tmux.coxia(&["up", "a.b"]).status.success());
    assert!(tmux.has_session("coxia-a-b"));
    let log = tmux.log_of("a.b", "p");
    assert!(log.exists());

    let out = tmux.coxia(&["down", "a.b"]);
    assert!(out.status.success(), "{}", stderr(&out));

    assert!(!tmux.has_session("coxia-a-b"));
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn tmux_status_lists_running_envs() {
    let tmux = Tmux::new(&["a", "b", "c"]);
    let dir = tmux.dir();
    let env = |name: &str| {
        format!(
            r#"env "{name}" {{ processes = {{ p = {} }} }}"#,
            tmux_process(&dir, "p")
        )
    };
    tmux.sandbox
        .write_config(&format!("{}\n{}\n{}", env("a"), env("b"), env("c")));
    assert!(tmux.coxia(&["up", "a"]).status.success());
    assert!(tmux.coxia(&["up", "b"]).status.success());

    let out = tmux.coxia(&["list", "--format", "tmux-status"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(stdout(&out), "● a ● b\n");

    assert!(tmux.coxia(&["down", "a"]).status.success());
    assert!(tmux.coxia(&["down", "b"]).status.success());
    let out = tmux.coxia(&["list", "--format", "tmux-status"]);
    assert_eq!(stdout(&out), "\n");
}

struct FakeTmux {
    sandbox: Sandbox,
    record: PathBuf,
    path: String,
}

impl FakeTmux {
    fn new() -> FakeTmux {
        let sandbox = Sandbox::new();
        let bin = sandbox.dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let record = sandbox.dir.path().join("argv.txt");
        let script = bin.join("tmux");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{0}'\nprintf '%s\\n' \"$TMUX_TMPDIR\" > '{0}.dir'\n",
                record.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        sandbox.write_config(r#"env "a.b" { processes = {} }"#);
        FakeTmux {
            sandbox,
            record,
            path,
        }
    }

    fn attach(&self, inside: Option<&str>, args: &[&str]) -> Output {
        let mut command = self.sandbox.coxia_command(self.sandbox.dir.path(), args);
        command.env("PATH", &self.path);
        if let Some(socket) = inside {
            command.env("TMUX", socket);
        }
        command.output().expect("run coxia")
    }

    fn last_argv(&self) -> String {
        let text = std::fs::read_to_string(&self.record).unwrap_or_default();
        text.lines().last().unwrap_or_default().to_string()
    }
}

#[test]
fn attach_switches_the_client_inside_tmux() {
    let fake = FakeTmux::new();
    let out = fake.attach(Some("fake,1,0"), &["tmux", "attach", "a.b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fake.last_argv(), "switch-client -t =coxia-a-b");
}

#[test]
fn attach_attaches_outside_tmux() {
    let fake = FakeTmux::new();
    let out = fake.attach(None, &["tmux", "attach", "a.b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(fake.last_argv(), "attach -t =coxia-a-b");
}

#[test]
fn attach_without_a_name_needs_an_env_here() {
    let fake = FakeTmux::new();
    let out = fake.attach(None, &["tmux", "attach"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("tmux"), "{}", stderr(&out));
}

#[test]
fn coxia_runs_tmux_with_a_private_socket_dir() {
    let fake = FakeTmux::new();
    let out = fake.attach(None, &["tmux", "attach", "a.b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let used = std::fs::read_to_string(format!("{}.dir", fake.record.display())).unwrap();
    assert_eq!(used.trim(), fake.sandbox.dir.path().display().to_string());
}

fn failing_config(tmux: &Tmux, process_extra: &str, windows: &str) {
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{
  processes = {{ p = {{ path = "{}", run = "sleep 300", {process_extra} }} }},
  tmux = {{ windows = {{ {windows} }} }},
}}"#,
        tmux.dir()
    ));
}

#[test]
fn bad_windows_are_config_errors_naming_env_plugin_and_window() {
    let named = ["env `e`", "plugin `tmux`"];
    let cases: [(&str, &str, &[&str]); 6] = [
        ("", r#"{ name = "w1", proc = "p", cmd = "x" }"#, &["`w1`"]),
        (
            "",
            r#"{ name = "w2", proc = "ghost" }"#,
            &["`w2`", "`ghost`"],
        ),
        (
            "",
            r#"{ name = "d", cmd = "x" }, { name = "d", cmd = "y" }"#,
            &["`d`"],
        ),
        ("", r#"{ name = "w4" }"#, &["`w4`"]),
        (
            r#"runner = "background","#,
            r#"{ name = "w5", proc = "p" }"#,
            &["`w5`", "`background`"],
        ),
        (
            "",
            r#"{ name = "w6", cmd = "x", bogus = 1 }"#,
            &["env[e].tmux", "bogus"],
        ),
    ];
    for (process_extra, windows, needles) in cases {
        let tmux = Tmux::new(&[]);
        failing_config(&tmux, process_extra, windows);
        for args in [["list", "--json"], ["up", "e"]] {
            let out = tmux.coxia(&args);
            assert_eq!(out.status.code(), Some(2), "{windows}: {}", stderr(&out));
            let message = stderr(&out);
            let schema = needles[0].starts_with("env[");
            let expected = if schema { vec![] } else { named.to_vec() };
            for needle in expected.iter().chain(needles) {
                assert!(message.contains(needle), "{windows}: {message}");
            }
        }
    }
}

#[test]
fn cmd_may_come_with_dir() {
    let tmux = Tmux::new(&[]);
    failing_config(&tmux, "", r#"{ name = "w", cmd = "x", dir = "p" }"#);
    let out = tmux.coxia(&["list"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[test]
fn a_variable_name_that_is_not_a_shell_identifier_is_refused() {
    let tmux = Tmux::new(&["e"]);
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ path = "{}", run = "true", runner = "tmux", vars = {{ ["A-B"] = "x" }} }} }} }}"#,
        tmux.dir()
    ));
    let out = tmux.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("A-B"), "{}", stderr(&out));
}

fn pane_pid(tmux: &Tmux, env: &str, process: &str) -> i64 {
    let text = std::fs::read_to_string(
        tmux.sandbox
            .dir
            .path()
            .join(format!("state/coxia/envs/{env}.json")),
    )
    .unwrap();
    let state: serde_json::Value = serde_json::from_str(&text).unwrap();
    state["nodes"][process]["handle"]["pgid"].as_i64().unwrap()
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn an_unlisted_process_keeps_its_window_next_to_a_proc_only_layout() {
    let tmux = Tmux::new(&["e"]);
    let dir = tmux.dir();
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{
  processes = {{ aa = {aa}, zz = {zz} }},
  tmux = {{ windows = {{ {{ name = "zz", proc = "zz" }} }} }},
}}"#,
        aa = tmux_process(&dir, "aa"),
        zz = tmux_process(&dir, "zz"),
    ));

    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    assert_eq!(tmux.windows("coxia-e"), ["zz", "aa"]);
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn up_again_keeps_live_windows_when_indexes_shift() {
    let tmux = Tmux::new(&["e"]);
    let dir = tmux.dir();
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{
  processes = {{ api = {api} }},
  tmux = {{ windows = {{ {{ name = "shell", dir = "api" }}, {{ name = "api", proc = "api" }} }} }},
}}"#,
        api = tmux_process(&dir, "api"),
    ));
    assert!(tmux.coxia(&["up", "e"]).status.success());
    let before = pane_pid(&tmux, "e", "api");
    assert!(
        tmux.tmux(&["set", "-g", "renumber-windows", "on"])
            .status
            .success()
    );
    assert!(
        tmux.tmux(&["kill-window", "-t", "=coxia-e:shell"])
            .status
            .success()
    );

    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    assert_eq!(pane_pid(&tmux, "e", "api"), before);
    let mut names = tmux.windows("coxia-e");
    names.sort();
    assert_eq!(names, ["api", "shell"]);
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn a_proc_window_makes_the_runner_tmux() {
    let tmux = Tmux::new(&["e"]);
    let dir = tmux.dir();
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{
  processes = {{ api = {{ path = "{dir}", run = "echo api; sleep 300", ready = {{ log = "api", timeout = 10 }} }} }},
  tmux = {{ windows = {{ {{ name = "api", proc = "api" }} }} }},
}}"#
    ));

    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    assert_eq!(tmux.windows("coxia-e"), ["api"]);
    let status = tmux.coxia(&["status", "e", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(doc["envs"][0]["nodes"][0]["runner"], "tmux");
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn variables_reach_the_process_intact() {
    let tmux = Tmux::new(&["e"]);
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{
  path = "{}", run = [[echo "[$V]"; sleep 300]], runner = "tmux",
  vars = {{ V = [[it's a $HOME "x"]] }},
  ready = {{ log = "x\"]", timeout = 10 }},
}} }} }}"#,
        tmux.dir()
    ));

    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let log = std::fs::read_to_string(tmux.log_of("e", "p")).unwrap();
    assert!(log.contains(r#"[it's a $HOME "x"]"#), "{log}");
}

#[test]
fn a_reserved_variable_name_is_refused() {
    let tmux = Tmux::new(&["e"]);
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ path = "{}", run = "true", runner = "tmux", vars = {{ COXIA_RUN = "x" }} }} }} }}"#,
        tmux.dir()
    ));
    let out = tmux.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("`COXIA_RUN` is reserved"),
        "{}",
        stderr(&out)
    );
}

struct Downed<'a>(&'a Sandbox);

impl Drop for Downed<'_> {
    fn drop(&mut self) {
        stop_host_processes(self.0, &["e".to_string()], &[]);
    }
}

#[test]
fn after_down_removes_the_leftover_start_files() {
    let fake = FakeTmux::new();
    let _downed = Downed(&fake.sandbox);
    fake.sandbox.write_config(&format!(
        r#"env "e" {{
  processes = {{ p = {{ path = "{}", run = "sleep 300" }} }},
  tmux = {{ windows = {{}} }},
}}"#,
        fake.sandbox.dir.path().display()
    ));
    let up = fake.attach(None, &["up", "e"]);
    assert!(up.status.success(), "{}", stderr(&up));
    let folder = fake.sandbox.dir.path().join("state/coxia/tmux");
    std::fs::create_dir_all(&folder).unwrap();
    let mine = folder.join("go-e.AAAA.part");
    let other = folder.join("go-f.AAAA.part");
    std::fs::write(&mine, "SECRET=1").unwrap();
    std::fs::write(&other, "SECRET=2").unwrap();

    let down = fake.attach(None, &["down", "e"]);
    assert!(down.status.success(), "{}", stderr(&down));

    assert!(!mine.exists());
    assert!(other.exists());
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn a_variable_named_n_arrives_intact() {
    let tmux = Tmux::new(&["e"]);
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{
  path = "{}", run = [[echo "[$n]"; sleep 300]], runner = "tmux",
  vars = {{ n = "v1" }},
  ready = {{ log = "[v1]", timeout = 10 }},
}} }} }}"#,
        tmux.dir()
    ));
    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn a_split_process_window_keeps_its_process_on_up() {
    let tmux = Tmux::new(&["e"]);
    let dir = tmux.dir();
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{
  processes = {{ api = {api}, extra = {extra} }},
  tmux = {{ windows = {{ {{ name = "api", proc = "api" }} }} }},
}}"#,
        api = tmux_process(&dir, "api"),
        extra = tmux_process(&dir, "extra"),
    ));
    assert!(tmux.coxia(&["up", "e"]).status.success());
    let before = (pane_pid(&tmux, "e", "api"), pane_pid(&tmux, "e", "extra"));
    for window in ["api", "extra"] {
        let target = format!("=coxia-e:{window}");
        assert!(
            tmux.tmux(&["split-window", "-d", "-t", &target])
                .status
                .success()
        );
        let split = tmux.tmux(&["select-pane", "-t", &format!("{target}.1")]);
        assert!(split.status.success(), "{}", stderr(&split));
    }

    let status = tmux.coxia(&["status", "e", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    for node in doc["envs"][0]["nodes"].as_array().unwrap() {
        assert_eq!(node["status"], "ready", "{doc}");
    }
    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    assert_eq!(
        (pane_pid(&tmux, "e", "api"), pane_pid(&tmux, "e", "extra")),
        before
    );
    for window in ["api", "extra"] {
        let panes = tmux.tmux(&["list-panes", "-t", &format!("=coxia-e:{window}")]);
        assert_eq!(stdout(&panes).lines().count(), 2, "{window}");
    }
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn a_pane_without_the_process_tag_is_neither_alive_nor_killed() {
    let tmux = Tmux::new(&["e"]);
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {} }} }}"#,
        tmux_process(&tmux.dir(), "p")
    ));
    assert!(tmux.coxia(&["up", "e"]).status.success());
    let created = tmux.tmux(&[
        "new-session",
        "-d",
        "-s",
        "other",
        "-P",
        "-F",
        "#{window_id} #{pane_id} #{pane_pid}",
        "sleep 300",
    ]);
    assert!(created.status.success(), "{}", stderr(&created));
    let text = stdout(&created);
    let [window, pane, pid] = text.split_whitespace().collect::<Vec<_>>()[..] else {
        panic!("unexpected new-session output: {text}");
    };
    let stranger = coxia::lua::proc::identify(pid.parse().unwrap()).expect("the pane process");
    let file = tmux.sandbox.dir.path().join("state/coxia/envs/e.json");
    let mut state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let handle = &mut state["nodes"]["p"]["handle"];
    handle["session"] = "other".into();
    handle["window"] = window.into();
    handle["pane"] = pane.into();
    handle["pgid"] = stranger.pgid.into();
    handle["start_ticks"] = (stranger.start_ticks + 1).into();
    std::fs::write(&file, state.to_string()).unwrap();

    let status = tmux.coxia(&["status", "e", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(doc["envs"][0]["nodes"][0]["alive"], false, "{doc}");
    let out = tmux.coxia(&["down", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));

    assert!(coxia::lua::proc::alive(&stranger));
    assert!(
        tmux.tmux(&["display-message", "-t", pane, "-p", "ok"])
            .status
            .success()
    );
}

struct KillGroupOnDrop(i32);

impl Drop for KillGroupOnDrop {
    fn drop(&mut self) {
        if let Some(pgid) = rustix::process::Pid::from_raw(self.0) {
            let _ = rustix::process::kill_process_group(pgid, rustix::process::Signal::KILL);
        }
    }
}

#[tokio::test]
#[ignore = "needs tmux"]
async fn down_stops_a_process_that_outlived_its_pane() {
    let tmux = Tmux::new(&["e"]);
    tmux.sandbox.write_config(&format!(
        r#"env "e" {{ processes = {{ p = {{ path = "{}", run = "trap '' HUP; echo ready; sleep 300", runner = "tmux", ready = {{ log = "ready", timeout = 10 }} }} }} }}"#,
        tmux.dir()
    ));
    let out = tmux.coxia(&["up", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let file = tmux.sandbox.dir.path().join("state/coxia/envs/e.json");
    let state: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&file).unwrap()).unwrap();
    let recorded = &state["nodes"]["p"]["handle"];
    let handle: coxia::lua::proc::ProcHandle = serde_json::from_value(recorded.clone()).unwrap();
    let _guard = KillGroupOnDrop(handle.pgid);
    let pane = recorded["pane"].as_str().unwrap();

    assert!(tmux.tmux(&["kill-pane", "-t", pane]).status.success());
    until("the pane to close", || {
        !tmux
            .tmux(&["display-message", "-t", pane, "-p", "ok"])
            .status
            .success()
    })
    .await;
    assert!(
        coxia::lua::proc::alive(&handle),
        "the process outlives its pane"
    );

    let out = tmux.coxia(&["down", "e"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!coxia::lua::proc::alive(&handle));
}
