mod common;

use std::io::{BufRead, BufReader, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Output, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use common::Sandbox;
use coxia::compose::{ContainerState, parse_ps};
use coxia::lua::proc::ProcHandle;
use rustix::process::{Pid, Signal, kill_process, kill_process_group};

const BOX_SCRIPT: &str = "echo box-started; sleep 3600";

const OWNED: &str = r#"service "svc" { kind = "box" }
env "e" { requires = { "svc" }, processes = {} }"#;

fn box_plugin(script: &str, extra: &str) -> String {
    format!(
        r#"return coxia.plugin {{
  name = "box",
  api = 1,
  kinds = {{ box = {{
    options = {{}},
    fragment = function(svc, ctx)
      return {{
        image = "busybox:stable",
        command = {{ "sh", "-c", [[{script}]] }},
        stop_signal = "SIGKILL",
        volumes = {{ "data:/data" }},
        {extra}
      }}
    end,
    ready = function(svc, ctx)
      local r = coxia.compose.exec(svc.name, {{ "cat" }}, {{ stdin = "ok", env = ctx.env }})
      return r.code == 0 and r.stdout == "ok"
    end,
  }} }},
}}"#
    )
}

const FAKE_PLUGIN: &str = r#"return coxia.plugin {
  name = "box",
  api = 1,
  kinds = { box = {
    options = {},
    fragment = function() return { image = "busybox:stable" } end,
    ready = function() return true end,
  } },
}"#;

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

fn random_suffix() -> String {
    let mut bytes = [0u8; 6];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .expect("read /dev/urandom");
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

struct Stack {
    sandbox: Sandbox,
    prefix: String,
    envs: Vec<String>,
    path: Option<String>,
}

impl Stack {
    fn new(envs: &[&str]) -> Stack {
        let sandbox = Sandbox::new();
        let dir = sandbox.dir.path().join("config/coxia/plugins/box");
        std::fs::create_dir_all(&dir).unwrap();
        Stack {
            sandbox,
            prefix: format!("coxia-test-{}", random_suffix()),
            envs: envs.iter().map(|env| env.to_string()).collect(),
            path: None,
        }
    }

    fn plugin(&self, lua: &str) {
        let file = self
            .sandbox
            .dir
            .path()
            .join("config/coxia/plugins/box/init.lua");
        std::fs::write(file, lua).unwrap();
    }

    fn fake_docker(&mut self, script: &str) -> PathBuf {
        let bin = self.sandbox.dir.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let docker = bin.join("docker");
        std::fs::write(&docker, script).unwrap();
        std::fs::set_permissions(&docker, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = std::env::var("PATH").unwrap_or_default();
        self.path = Some(format!("{}:{path}", bin.display()));
        self.sandbox.dir.path().join("docker-calls")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.sandbox.coxia_command(self.sandbox.dir.path(), args);
        command.env("COXIA_COMPOSE_PREFIX", &self.prefix);
        if let Some(path) = &self.path {
            command.env("PATH", path);
        }
        command
    }

    fn coxia(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run coxia")
    }

    fn ok(&self, args: &[&str]) -> Output {
        let out = self.coxia(args);
        assert!(out.status.success(), "coxia {args:?}: {}", stderr(&out));
        out
    }

    fn follow_logs(&self, env: &str) -> Child {
        self.command(&["logs", "--env", env, "-f"])
            .stdout(Stdio::piped())
            .spawn()
            .expect("run coxia logs -f")
    }

    fn project(&self, env: Option<&str>) -> String {
        match env {
            Some(env) => format!("{}-{env}", self.prefix),
            None => format!("{}-shared", self.prefix),
        }
    }

    fn state_dir(&self) -> PathBuf {
        self.sandbox.dir.path().join("state/coxia")
    }

    fn container(&self, project: &str, service: &str) -> Option<ContainerState> {
        let file = self.state_dir().join(format!("compose/{project}.json"));
        let out = Command::new("docker")
            .args(["compose", "-p", project, "-f"])
            .arg(file)
            .args(["ps", "--all", "--format", "json"])
            .current_dir(self.sandbox.dir.path())
            .stderr(Stdio::null())
            .output()
            .expect("run docker compose ps");
        assert!(out.status.success(), "docker compose ps failed");
        parse_ps(&stdout(&out))
            .unwrap()
            .into_iter()
            .find(|container| container.service == service)
    }

    fn running(&self, project: &str, service: &str) -> bool {
        self.container(project, service)
            .is_some_and(|container| container.state == "running")
    }

    fn shared_holders(&self) -> serde_json::Value {
        let text = std::fs::read_to_string(self.state_dir().join("shared.json")).unwrap();
        serde_json::from_str::<serde_json::Value>(&text).unwrap()["holders"].clone()
    }

    fn node(&self, env: &str, name: &str) -> serde_json::Value {
        let file = self.state_dir().join(format!("envs/{env}.json"));
        let Ok(text) = std::fs::read_to_string(file) else {
            return serde_json::Value::Null;
        };
        let state: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
        state["nodes"][name].clone()
    }

    fn process_handle(&self, env: &str, name: &str) -> Option<ProcHandle> {
        serde_json::from_value(self.node(env, name)["handle"].clone()).ok()
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        let mut vars = vec![("COXIA_COMPOSE_PREFIX", self.prefix.as_str())];
        if let Some(path) = &self.path {
            vars.push(("PATH", path.as_str()));
        }
        common::stop_host_processes(&self.sandbox, &self.envs, &vars);
        if self.path.is_some() {
            return;
        }
        let envs = self.envs.clone();
        let projects = envs
            .iter()
            .map(|env| self.project(Some(env)))
            .chain([self.project(None)]);
        for project in projects {
            let _ = Command::new("docker")
                .args(["compose", "-p", &project, "down", "-v", "--remove-orphans"])
                .current_dir(self.sandbox.dir.path())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

fn in_terminal(command: &Command) -> Command {
    let line = std::iter::once(command.get_program())
        .chain(command.get_args())
        .map(|arg| format!("'{}'", arg.to_string_lossy()))
        .collect::<Vec<_>>()
        .join(" ");
    let mut wrapped = Command::new("script");
    wrapped
        .args(["-q", "-e", "-c", &line, "/dev/null"])
        .env("SHELL", "/bin/sh")
        .stdin(Stdio::null());
    for (key, value) in command.get_envs() {
        match value {
            Some(value) => wrapped.env(key, value),
            None => wrapped.env_remove(key),
        };
    }
    if let Some(dir) = command.get_current_dir() {
        wrapped.current_dir(dir);
    }
    wrapped
}

fn first_line(child: &mut Child) -> String {
    let stdout = child.stdout.take().expect("stdout is piped");
    let (sender, receiver) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        let _ = BufReader::new(stdout).read_line(&mut line);
        let _ = sender.send(line);
    });
    receiver
        .recv_timeout(Duration::from_secs(30))
        .expect("a first log line within 30s")
}

fn compose_children(project: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return Vec::new();
    };
    entries
        .filter_map(|entry| {
            let dir = entry.ok()?.path();
            let stat = std::fs::read_to_string(dir.join("stat")).ok()?;
            let state = stat.rsplit(')').next()?.trim_start();
            if state.starts_with('Z') {
                return None;
            }
            let cmdline = std::fs::read(dir.join("cmdline")).ok()?;
            let args: Vec<String> = cmdline
                .split(|byte| *byte == 0)
                .map(|arg| String::from_utf8_lossy(arg).into_owned())
                .collect();
            let ours = args
                .windows(2)
                .any(|pair| pair[0] == "-p" && pair[1] == project);
            (ours && args.iter().any(|arg| arg == "logs")).then(|| args.join(" "))
        })
        .collect()
}

fn sleeper(path: &Path) -> String {
    format!(
        r#"p = {{ path = "{}", run = "echo ready; sleep 300", ready = {{ log = "ready", timeout = 10 }} }}"#,
        path.display()
    )
}

const DAEMON_ERROR: &str = "Error response from daemon: rootlessport listen tcp 127.0.0.1:5432: bind: address already in use";

#[test]
fn up_failure_shows_the_service_the_command_and_only_the_daemon_error() {
    let mut stack = Stack::new(&["e"]);
    stack.plugin(FAKE_PLUGIN);
    stack.fake_docker(&format!(
        r#"#!/bin/sh
echo 'Emulate Docker CLI using podman. Create /etc/containers/nodocker to quiet msg.' >&2
[ "$PODMAN_COMPOSE_WARNING_LOGS" = false ] || printf '\033[4m>>>> Executing external compose provider "/usr/lib/docker/cli-plugins/docker-compose". Please see podman-compose(1) for how to disable this message. <<<<\n\n\033[0m' >&2
case " $* " in
  *" up -d "*)
    printf ' Image busybox:stable Pulling \n Network p_default Creating \n Volume p_svc-data Created \n Container p-svc-1 Creating \n Container p-svc-1 Starting \n Container p-svc-1 {DAEMON_ERROR} \n' >&2
    printf '\033[31m{DAEMON_ERROR}\033[0m\n' >&2
    echo "Error: executing /usr/lib/docker/cli-plugins/docker-compose $*: exit status 1" >&2
    exit 1 ;;
esac
exit 0
"#
    ));
    stack.sandbox.write_config(OWNED);
    let out = stack.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert_eq!(
        stderr(&out),
        format!(
            "coxia: service:svc failed: `docker compose -p {} up -d svc` exited with code 1:\n  {DAEMON_ERROR}\n",
            stack.project(Some("e"))
        )
    );
}

#[test]
fn dead_holder_does_not_keep_a_shared_service_running() {
    let mut stack = Stack::new(&["a", "b"]);
    stack.plugin(FAKE_PLUGIN);
    let calls = stack.fake_docker(&format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\nexit 0\n",
        stack.sandbox.dir.path().join("docker-calls").display()
    ));
    stack.sandbox.write_config(&format!(
        r#"service "svc" {{ kind = "box", shared = true }}
env "a" {{ requires = {{ "svc" }}, processes = {{ {} }} }}
env "b" {{ requires = {{ "svc" }}, processes = {{}} }}"#,
        sleeper(stack.sandbox.dir.path())
    ));
    stack.ok(&["up", "a"]);
    stack.ok(&["up", "b"]);
    assert_eq!(stack.shared_holders()["svc"], serde_json::json!(["a", "b"]));
    let handle = stack.process_handle("a", "p").unwrap();
    kill_process_group(Pid::from_raw(handle.pgid).unwrap(), Signal::KILL).unwrap();

    stack.ok(&["down", "b"]);
    let calls = std::fs::read_to_string(calls).unwrap();
    assert!(
        calls.lines().any(|call| call.ends_with(" stop svc")),
        "{calls}"
    );
    assert!(stack.shared_holders().get("svc").is_none());
}

#[test]
#[ignore = "needs docker compose"]
fn shared_service_stops_with_last_holder() {
    let stack = Stack::new(&["a", "b"]);
    stack.plugin(&box_plugin(BOX_SCRIPT, ""));
    stack.sandbox.write_config(
        r#"service "svc" { kind = "box", shared = true }
env "a" { requires = { "svc" }, processes = {} }
env "b" { requires = { "svc" }, processes = {} }"#,
    );
    let shared = stack.project(None);
    stack.ok(&["up", "a"]);
    assert!(stack.running(&shared, "svc"));
    stack.ok(&["up", "b"]);
    assert_eq!(stack.shared_holders()["svc"], serde_json::json!(["a", "b"]));

    let out = stack.ok(&["down", "a"]);
    assert_eq!(stdout(&out), "✓ svc  kept (held by b)\n");
    assert!(stack.running(&shared, "svc"));
    assert_eq!(stack.shared_holders()["svc"], serde_json::json!(["b"]));

    let out = stack.ok(&["down", "b", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["nodes"][0]["id"], "service:svc");
    assert_eq!(doc["nodes"][0]["status"], "stopped");
    assert_eq!(doc["kept"], serde_json::json!([]));
    assert_eq!(stack.container(&shared, "svc").unwrap().state, "exited");
    assert!(stack.shared_holders().get("svc").is_none());
}

#[test]
#[ignore = "needs docker compose"]
fn keep_true_survives_last_down() {
    let stack = Stack::new(&["a"]);
    stack.plugin(&box_plugin(BOX_SCRIPT, ""));
    stack.sandbox.write_config(
        r#"service "svc" { kind = "box", shared = true, keep = true }
env "a" { requires = { "svc" }, processes = {} }"#,
    );
    let shared = stack.project(None);
    stack.ok(&["up", "a"]);
    let out = stack.ok(&["down", "a", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["nodes"], serde_json::json!([]));
    assert_eq!(
        doc["kept"],
        serde_json::json!([{ "id": "service:svc", "held_by": [], "keep": true }])
    );
    assert!(stack.running(&shared, "svc"));
    assert!(stack.shared_holders().get("svc").is_none());

    stack.ok(&["up", "a"]);
    let out = stack.ok(&["down", "a"]);
    assert_eq!(stdout(&out), "✓ svc  kept (keep = true)\n");
}

#[test]
#[ignore = "needs docker compose"]
fn owned_container_shows_in_status_and_logs_and_stops_with_its_env() {
    let stack = Stack::new(&["e"]);
    stack.plugin(&box_plugin(BOX_SCRIPT, ""));
    stack.sandbox.write_config(OWNED);
    let own = stack.project(Some("e"));
    stack.ok(&["up", "e"]);
    assert!(stack.running(&own, "svc"));

    let out = stack.ok(&["status", "e", "--json"]);
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    let node = &doc["envs"][0]["nodes"][0];
    assert_eq!(node["id"], "service:svc");
    assert_eq!(node["status"], "ready");
    assert_eq!(node["alive"], true);
    assert!(node["runner"].is_null());

    let out = stack.ok(&["logs", "--env", "e", "svc", "--json"]);
    let line: serde_json::Value =
        serde_json::from_str(stdout(&out).lines().next().unwrap()).unwrap();
    assert_eq!(line["source"], "svc");
    assert_eq!(line["line"], "box-started");
    assert!(line["ts_ms"].is_null());

    let mut child = stack.follow_logs("e");
    let first = first_line(&mut child);
    assert!(first.ends_with("svc | box-started\n"), "{first}");
    kill_process(Pid::from_raw(child.id() as i32).unwrap(), Signal::INT).unwrap();
    assert!(child.wait().unwrap().success());

    let out = stack.ok(&["down", "e"]);
    assert!(stdout(&out).contains("✓ svc  stopped"), "{}", stdout(&out));
    assert_eq!(stack.container(&own, "svc").unwrap().state, "exited");
}

#[test]
#[ignore = "needs docker compose"]
fn dollar_signs_reach_the_container_as_written() {
    let stack = Stack::new(&["e"]);
    stack.plugin(&box_plugin(
        r#"echo "value=$VALUE"; for i in 1; do echo line$i; done; sleep 3600"#,
        "environment = { VALUE = [[pa$$word${HOME}x]] },",
    ));
    stack.sandbox.write_config(OWNED);
    stack.ok(&["up", "e"]);
    let out = stack.ok(&["logs", "--env", "e", "svc", "--json"]);
    let lines: Vec<String> = stdout(&out)
        .lines()
        .map(|line| {
            let entry: serde_json::Value = serde_json::from_str(line).unwrap();
            entry["line"].as_str().unwrap().to_string()
        })
        .collect();
    assert_eq!(lines, ["value=pa$$word${HOME}x", "line1"]);
}

#[test]
#[ignore = "needs docker compose"]
fn a_failed_container_shows_thirty_log_lines() {
    let stack = Stack::new(&["e"]);
    stack.plugin(&box_plugin(
        "for i in $(seq 1 25); do echo line-$i; done; exit 1",
        "",
    ));
    stack.sandbox.write_config(OWNED);
    let out = stack.coxia(&["up", "e"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).lines().any(|line| line.ends_with("line-1")),
        "{}",
        stderr(&out)
    );
}

#[test]
#[ignore = "needs docker compose"]
fn logs_follow_exits_on_sigterm_and_sighup_and_stops_compose() {
    let stack = Stack::new(&["e"]);
    stack.plugin(&box_plugin(BOX_SCRIPT, ""));
    stack.sandbox.write_config(OWNED);
    stack.ok(&["up", "e"]);
    let own = stack.project(Some("e"));
    for signal in [Signal::TERM, Signal::HUP] {
        let mut child = stack.follow_logs("e");
        first_line(&mut child);
        kill_process(Pid::from_raw(child.id() as i32).unwrap(), signal).unwrap();
        let status = child.wait().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        while !compose_children(&own).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(status.success(), "{signal:?}: {status}");
        assert_eq!(compose_children(&own), Vec::<String>::new(), "{signal:?}");
    }
}

#[test]
fn up_in_a_terminal_says_when_a_container_starts() {
    let mut stack = Stack::new(&["e"]);
    stack.plugin(FAKE_PLUGIN);
    stack.fake_docker("#!/bin/sh\nexit 0\n");
    stack.sandbox.write_config(OWNED);
    let out = in_terminal(&stack.command(&["up", "e"])).output().unwrap();
    let text = stdout(&out);
    assert!(out.status.success(), "{text}");
    assert!(
        text.contains("svc: starting container (first run pulls the image)"),
        "{text}"
    );
}

#[test]
fn an_interrupted_up_marks_the_starting_service_failed_and_down_stops_it() {
    let mut stack = Stack::new(&["e"]);
    stack.plugin(FAKE_PLUGIN);
    let marker = stack.sandbox.dir.path().join("up-started");
    let calls = stack.fake_docker(&format!(
        "#!/bin/sh\necho \"$*\" >> '{}'\ncase \" $* \" in\n  *\" up -d \"*) touch '{}'; sleep 30 ;;\nesac\nexit 0\n",
        stack.sandbox.dir.path().join("docker-calls").display(),
        marker.display()
    ));
    stack.sandbox.write_config(OWNED);
    let child = stack
        .command(&["up", "e"])
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(10);
    while !marker.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(marker.exists(), "up -d never started");
    kill_process(Pid::from_raw(child.id() as i32).unwrap(), Signal::INT).unwrap();
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("interrupted"), "{}", stderr(&out));
    assert_eq!(stack.node("e", "service:svc")["status"], "failed");

    stack.ok(&["down", "e"]);
    let calls = std::fs::read_to_string(calls).unwrap();
    assert!(
        calls.lines().any(|call| call.ends_with(" stop svc")),
        "{calls}"
    );
}

#[test]
fn an_env_using_an_owned_service_needs_the_owner_running() {
    let mut stack = Stack::new(&["a", "b"]);
    stack.plugin(
        r#"return coxia.plugin {
  name = "box",
  api = 1,
  kinds = { box = {
    options = {},
    contribution = { db = "string" },
    fragment = function() return { image = "busybox:stable" } end,
    ready = function() return true end,
  } },
}"#,
    );
    let owner = stack.project(Some("a"));
    let up_marker = stack.sandbox.dir.path().join("a-up");
    let calls = stack.fake_docker(&format!(
        r#"#!/bin/sh
echo "$*" >> '{calls}'
case " $* " in
  *" -p {owner} "*" up -d "*) touch '{up}' ;;
  *" -p {owner} "*" ps "*) [ -f '{up}' ] && echo '{{"Service":"svc","State":"running"}}' ;;
esac
exit 0
"#,
        calls = stack.sandbox.dir.path().join("docker-calls").display(),
        up = up_marker.display(),
    ));
    stack.sandbox.write_config(
        r#"service "svc" { kind = "box" }
env "a" { requires = { "svc" }, processes = {}, svc = { db = "a" } }
env "b" { requires = { "svc" }, processes = {}, svc = { use = "a" } }"#,
    );
    let out = stack.coxia(&["up", "b"]);
    assert_eq!(out.status.code(), Some(1), "{}", stdout(&out));
    assert!(
        stderr(&out).contains("service `svc` of env `a` is not running; run `coxia up a` first"),
        "{}",
        stderr(&out)
    );

    stack.ok(&["up", "a"]);
    stack.ok(&["up", "b"]);
    let user = format!(" -p {} ", stack.project(Some("b")));
    let calls = std::fs::read_to_string(calls).unwrap();
    assert!(
        !calls
            .lines()
            .any(|call| call.contains(&user) && call.contains(" up -d ")),
        "{calls}"
    );
}

fn probe_plugin(body: &str) -> String {
    format!(
        r#"return coxia.plugin {{
  name = "box",
  api = 1,
  kinds = {{ box = {{
    options = {{}},
    fragment = function() return {{
      image = "busybox:stable",
      command = {{ "sh", "-c", "sleep 3600" }},
      stop_signal = "SIGKILL",
    }} end,
    ready = function(svc, ctx)
      local env = ctx.env
      {body}
      return true
    end,
  }} }},
}}"#
    )
}

fn probe_dir(stack: &Stack) -> PathBuf {
    let dir = stack.state_dir().join("probe");
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
#[ignore = "needs docker compose"]
fn exec_streams_stdout_to_a_file() {
    let stack = Stack::new(&["e"]);
    let dir = probe_dir(&stack);
    let out = dir.join("out.bin");
    stack.plugin(&probe_plugin(&format!(
        r#"local r = coxia.compose.exec(svc.name, {{ "head", "-c", "300000", "/dev/urandom" }}, {{ stdout_file = "{}", env = env }})
      coxia.fs.write("{}", r.code .. ":" .. #r.stdout)"#,
        out.display(),
        dir.join("result.txt").display()
    )));
    stack.sandbox.write_config(OWNED);
    stack.ok(&["up", "e"]);
    assert_eq!(
        std::fs::read_to_string(dir.join("result.txt")).unwrap(),
        "0:0"
    );
    let meta = std::fs::metadata(&out).unwrap();
    assert_eq!(meta.len(), 300000);
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
}

#[test]
#[ignore = "needs docker compose"]
fn exec_reads_stdin_file() {
    let stack = Stack::new(&["e"]);
    let dir = probe_dir(&stack);
    let input = dir.join("in.bin");
    std::fs::write(&input, vec![b'x'; 250000]).unwrap();
    stack.plugin(&probe_plugin(&format!(
        r#"local r = coxia.compose.exec(svc.name, {{ "wc", "-c" }}, {{ stdin_file = "{}", env = env }})
      coxia.fs.write("{}", r.stdout)"#,
        input.display(),
        dir.join("result.txt").display()
    )));
    stack.sandbox.write_config(OWNED);
    stack.ok(&["up", "e"]);
    let counted = std::fs::read_to_string(dir.join("result.txt")).unwrap();
    assert_eq!(counted.trim(), "250000");
}

#[test]
#[ignore = "needs docker compose"]
fn cp_copies_a_directory() {
    let stack = Stack::new(&["e"]);
    let dir = probe_dir(&stack);
    let source = dir.join("theme");
    std::fs::create_dir_all(source.join("sub")).unwrap();
    std::fs::write(source.join("sub/a.txt"), "hello").unwrap();
    stack.plugin(&probe_plugin(&format!(
        r#"coxia.compose.cp(svc.name, "{}", "/tmp/copied", {{ env = env }})
      local r = coxia.compose.exec(svc.name, {{ "cat", "/tmp/copied/sub/a.txt" }}, {{ env = env, user = "root" }})
      coxia.fs.write("{}", r.stdout)"#,
        source.display(),
        dir.join("result.txt").display()
    )));
    stack.sandbox.write_config(OWNED);
    stack.ok(&["up", "e"]);
    assert_eq!(
        std::fs::read_to_string(dir.join("result.txt")).unwrap(),
        "hello"
    );
}
