mod group;
mod ps;
mod stderr;
mod types;

use std::collections::{BTreeMap, BTreeSet};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Stdio;

use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::process::Command;

use group::Group;
use stderr::{command_stderr, failure_stderr};

use crate::config::{SHARED_SLUG, ServiceDef, env_slug};
use crate::state::{StateError, check_name, read_json, write_json};

pub use ps::parse_ps;
pub use types::{ComposeError, ComposeOutput, ComposeProject, ContainerRef, ContainerState};

const PREFIX_VAR: &str = "COXIA_COMPOSE_PREFIX";
const DEFAULT_PREFIX: &str = "coxia";
const DOCKER: &str = "docker";
const COMPOSE_DIR: &str = "compose";
const PODMAN_WARNINGS_VAR: &str = "PODMAN_COMPOSE_WARNING_LOGS";

#[derive(Deserialize)]
struct Document {
    #[serde(default)]
    services: BTreeMap<String, Value>,
}

fn prefix() -> String {
    std::env::var(PREFIX_VAR).unwrap_or_else(|_| DEFAULT_PREFIX.to_string())
}

pub fn shared_project() -> String {
    format!("{}-{SHARED_SLUG}", prefix())
}

pub fn env_project(env: &str) -> String {
    format!("{}-{}", prefix(), env_slug(env))
}

pub fn project_name(service: &ServiceDef, env: &str) -> String {
    if service.shared {
        return shared_project();
    }
    env_project(env)
}

pub fn escape_dollars(value: Value) -> Value {
    match value {
        Value::String(text) => Value::String(text.replace('$', "$$")),
        Value::Array(items) => Value::Array(items.into_iter().map(escape_dollars).collect()),
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, escape_dollars(value)))
                .collect(),
        ),
        other => other,
    }
}

fn is_named(source: &str) -> bool {
    source.starts_with(|c: char| c.is_ascii_alphanumeric()) && !source.contains('/')
}

fn owned(own: &str, name: &str) -> String {
    match name.starts_with(own) {
        true => name.to_string(),
        false => format!("{own}{name}"),
    }
}

fn rename_short(entry: &str, own: &str) -> Option<(Value, String)> {
    let (name, rest) = entry.split_once(':')?;
    if !is_named(name) {
        return None;
    }
    let name = owned(own, name);
    Some((Value::String(format!("{name}:{rest}")), name))
}

fn rename_long(entry: &Value, own: &str) -> Option<(Value, String)> {
    if entry.get("type")?.as_str()? != "volume" {
        return None;
    }
    let source = entry.get("source")?.as_str()?;
    if !is_named(source) {
        return None;
    }
    let name = owned(own, source);
    let mut renamed = entry.clone();
    renamed["source"] = Value::String(name.clone());
    Some((renamed, name))
}

fn prefix_volumes(service: &str, definition: &mut Value, declared: &mut BTreeSet<String>) {
    let Some(volumes) = definition.get_mut("volumes").and_then(Value::as_array_mut) else {
        return;
    };
    let own = format!("{service}-");
    for volume in volumes {
        let renamed = match volume.as_str() {
            Some(entry) => rename_short(entry, &own),
            None => rename_long(volume, &own),
        };
        let Some((entry, name)) = renamed else {
            continue;
        };
        *volume = entry;
        declared.insert(name);
    }
}

impl ComposeProject {
    pub fn open(state_dir: &Path, name: &str) -> Result<ComposeProject, ComposeError> {
        check_name(name)?;
        let file = state_dir.join(COMPOSE_DIR).join(format!("{name}.json"));
        let document: Option<Document> = read_json(&file)?;
        Ok(ComposeProject {
            name: name.to_string(),
            file,
            services: document
                .map(|document| document.services)
                .unwrap_or_default(),
        })
    }

    pub fn write(&self) -> Result<(), ComposeError> {
        let mut services = self.services.clone();
        let mut declared = BTreeSet::new();
        for (name, definition) in &mut services {
            prefix_volumes(name, definition, &mut declared);
        }
        let mut document = json!({ "services": services });
        if !declared.is_empty() {
            let volumes = declared.into_iter().map(|name| (name, json!({})));
            document["volumes"] = Value::Object(volumes.collect());
        }
        Ok(write_json(&self.file, &document)?)
    }
}

fn prepare<'a>(
    command: &'a mut Command,
    project: &ComposeProject,
    args: &[&str],
) -> &'a mut Command {
    command
        .args(["compose", "-p", &project.name, "-f"])
        .arg(&project.file)
        .args(args)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env(PODMAN_WARNINGS_VAR, "false")
}

async fn read_all(mut pipe: impl AsyncRead + Unpin) -> Result<String, ComposeError> {
    let mut bytes = Vec::new();
    pipe.read_to_end(&mut bytes)
        .await
        .map_err(ComposeError::Pipe)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[derive(Debug, Default, Clone, Copy)]
pub struct ExecIo<'a> {
    pub stdin: Option<&'a str>,
    pub stdin_file: Option<&'a Path>,
    pub stdout_file: Option<&'a Path>,
    pub user: Option<&'a str>,
    pub tty: bool,
}

async fn open_private(path: &Path) -> Result<tokio::fs::File, ComposeError> {
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .await
        .map_err(ComposeError::Pipe)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))
        .await
        .map_err(ComposeError::Pipe)?;
    Ok(file)
}

async fn feed(
    mut pipe: impl AsyncWrite + Unpin,
    text: &str,
    file: Option<&Path>,
) -> Result<(), ComposeError> {
    let sent = match file {
        Some(path) => {
            let mut source = tokio::fs::File::open(path)
                .await
                .map_err(ComposeError::Pipe)?;
            tokio::io::copy(&mut source, &mut pipe).await.map(drop)
        }
        None => pipe.write_all(text.as_bytes()).await,
    };
    match sent {
        Err(err) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => other.map_err(ComposeError::Pipe),
    }
}

async fn drain(
    mut pipe: impl AsyncRead + Unpin,
    file: Option<&Path>,
) -> Result<String, ComposeError> {
    let Some(path) = file else {
        return read_all(pipe).await;
    };
    let mut target = open_private(path).await?;
    tokio::io::copy(&mut pipe, &mut target)
        .await
        .map_err(ComposeError::Pipe)?;
    Ok(String::new())
}

async fn run(
    command: Command,
    project: &ComposeProject,
    args: &[&str],
    stdin: Option<&str>,
) -> Result<ComposeOutput, ComposeError> {
    let io = ExecIo {
        stdin,
        ..ExecIo::default()
    };
    run_io(command, project, args, io).await
}

async fn run_io(
    mut command: Command,
    project: &ComposeProject,
    args: &[&str],
    io: ExecIo<'_>,
) -> Result<ComposeOutput, ComposeError> {
    let piped_in = io.stdin.is_some() || io.stdin_file.is_some();
    prepare(&mut command, project, args).stdin(if piped_in {
        Stdio::piped()
    } else {
        Stdio::null()
    });
    let mut group = Group::spawn(&mut command)?;
    let pipe = group.child.stdin.take();
    let stdout = group.child.stdout.take().expect("stdout is piped");
    let stderr = group.child.stderr.take().expect("stderr is piped");
    let feeding = async {
        match pipe {
            Some(pipe) => feed(pipe, io.stdin.unwrap_or_default(), io.stdin_file).await,
            None => Ok(()),
        }
    };
    let (fed, stdout, stderr) =
        tokio::join!(feeding, drain(stdout, io.stdout_file), read_all(stderr));
    fed?;
    let (stdout, stderr) = (stdout?, stderr?);
    let status = group.wait().await?;
    Ok(ComposeOutput {
        code: status.code().unwrap_or(-1),
        stdout,
        stderr: command_stderr(&stderr),
    })
}

async fn run_tty(
    mut command: Command,
    project: &ComposeProject,
    args: &[&str],
) -> Result<ComposeOutput, ComposeError> {
    command
        .args(["compose", "-p", &project.name, "-f"])
        .arg(&project.file)
        .args(args)
        .env(PODMAN_WARNINGS_VAR, "false");
    let status = command.status().await.map_err(ComposeError::Spawn)?;
    Ok(ComposeOutput {
        code: status.code().unwrap_or(-1),
        stdout: String::new(),
        stderr: String::new(),
    })
}

fn failed(project: &ComposeProject, args: &[&str], code: i32, stderr: &str) -> ComposeError {
    ComposeError::Failed {
        args: ["compose", "-p", &project.name]
            .iter()
            .chain(args)
            .map(|arg| arg.to_string())
            .collect(),
        code,
        stderr: failure_stderr(stderr),
    }
}

pub async fn compose(
    project: &ComposeProject,
    args: &[&str],
) -> Result<ComposeOutput, ComposeError> {
    checked(Command::new(DOCKER), project, args).await
}

async fn checked(
    command: Command,
    project: &ComposeProject,
    args: &[&str],
) -> Result<ComposeOutput, ComposeError> {
    let output = run(command, project, args, None).await?;
    if output.code == 0 {
        return Ok(output);
    }
    Err(failed(project, args, output.code, &output.stderr))
}

pub async fn exec(
    project: &ComposeProject,
    service: &str,
    argv: &[String],
    stdin: Option<&str>,
) -> Result<ComposeOutput, ComposeError> {
    let io = ExecIo {
        stdin,
        ..ExecIo::default()
    };
    exec_with(project, service, argv, io).await
}

pub async fn exec_with(
    project: &ComposeProject,
    service: &str,
    argv: &[String],
    io: ExecIo<'_>,
) -> Result<ComposeOutput, ComposeError> {
    let mut args = vec!["exec"];
    if !io.tty {
        args.push("-T");
    }
    if let Some(user) = io.user {
        args.extend(["--user", user]);
    }
    args.push(service);
    args.extend(argv.iter().map(String::as_str));
    match io.tty {
        true => run_tty(Command::new(DOCKER), project, &args).await,
        false => run_io(Command::new(DOCKER), project, &args, io).await,
    }
}

pub async fn cp(
    project: &ComposeProject,
    service: &str,
    src: &Path,
    dest: &str,
) -> Result<(), ComposeError> {
    let src = src.to_string_lossy();
    let target = format!("{service}:{dest}");
    compose(project, &["cp", &src, &target]).await?;
    Ok(())
}

pub async fn check_service(
    project: &ComposeProject,
    service: &str,
    definition: &Value,
) -> Result<(), ComposeError> {
    let staged = ComposeProject {
        name: project.name.clone(),
        file: project
            .file
            .with_file_name(format!(".{}.{service}.check.json", project.name)),
        services: BTreeMap::from([(service.to_string(), definition.clone())]),
    };
    staged.write()?;
    let checked = compose(&staged, &["config", "-q"]).await;
    let removed = std::fs::remove_file(&staged.file).map_err(|source| StateError::Io {
        file: staged.file.clone(),
        source,
    });
    checked?;
    removed?;
    Ok(())
}

pub async fn log_tail(
    project: &ComposeProject,
    service: &str,
    lines: usize,
) -> Result<Vec<String>, ComposeError> {
    let count = lines.to_string();
    let output = compose(
        project,
        &["logs", "--no-log-prefix", "--tail", &count, service],
    )
    .await?;
    Ok(output.stdout.lines().map(str::to_string).collect())
}

pub async fn ps(project: &ComposeProject) -> Result<Vec<ContainerState>, ComposeError> {
    if !project.file.exists() {
        return Ok(Vec::new());
    }
    let output = compose(project, &["ps", "--all", "--format", "json"]).await?;
    parse_ps(&output.stdout)
}

pub async fn ps_many(
    state_dir: &Path,
    names: BTreeSet<String>,
) -> Result<BTreeMap<String, Vec<ContainerState>>, ComposeError> {
    let mut tasks = Vec::new();
    for name in names {
        let project = ComposeProject::open(state_dir, &name)?;
        tasks.push((name, tokio::spawn(async move { ps(&project).await })));
    }
    let mut states = BTreeMap::new();
    for (name, task) in tasks {
        states.insert(name, task.await??);
    }
    Ok(states)
}

pub async fn stream(
    project: &ComposeProject,
    args: &[&str],
    mut line: impl FnMut(String),
) -> Result<(), ComposeError> {
    let mut command = Command::new(DOCKER);
    prepare(&mut command, project, args).stdin(Stdio::null());
    let mut group = Group::spawn(&mut command)?;
    let stdout = group.child.stdout.take().expect("stdout is piped");
    let stderr = group.child.stderr.take().expect("stderr is piped");
    let read_out = async {
        let mut segments = BufReader::new(stdout).split(b'\n');
        while let Some(bytes) = segments.next_segment().await.map_err(ComposeError::Pipe)? {
            line(String::from_utf8_lossy(&bytes).into_owned());
        }
        Ok::<(), ComposeError>(())
    };
    let (read, errors) = tokio::join!(read_out, read_all(stderr));
    read?;
    let errors = command_stderr(&errors?);
    let status = group.wait().await?;
    if status.success() {
        return Ok(());
    }
    Err(failed(project, args, status.code().unwrap_or(-1), &errors))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;
    use std::time::Duration;

    use serde_json::json;

    use super::*;

    const BANNER: &str =
        "Emulate Docker CLI using podman. Create /etc/containers/nodocker to quiet msg.";

    fn project(dir: &Path, services: serde_json::Value) -> ComposeProject {
        let services: BTreeMap<String, serde_json::Value> =
            serde_json::from_value(services).unwrap();
        ComposeProject {
            name: "coxia-shared".to_string(),
            file: dir.join("compose/coxia-shared.json"),
            services,
        }
    }

    fn read(file: &Path) -> serde_json::Value {
        serde_json::from_str(&std::fs::read_to_string(file).unwrap()).unwrap()
    }

    fn docker_script(dir: &Path, body: &str) -> Command {
        let bin = dir.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let script = bin.join("docker");
        std::fs::write(&script, format!("#!/bin/sh\n{body}")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut command = Command::new("docker");
        command.env("PATH", format!("{}:/usr/bin:/bin", bin.display()));
        command
    }

    fn fake_docker(dir: &Path, code: i32) -> Command {
        docker_script(
            dir,
            &format!(
                "echo '{BANNER}' >&2\necho \"$@\"\necho 'Error response from daemon: port is already allocated' >&2\nexit {code}\n"
            ),
        )
    }

    fn process_running(pid: i32) -> bool {
        let Ok(stat) = std::fs::read_to_string(format!("/proc/{pid}/stat")) else {
            return false;
        };
        let state = stat.rsplit(')').next().unwrap_or_default().trim_start();
        !state.starts_with('Z')
    }

    #[tokio::test]
    async fn a_cancelled_compose_call_stops_its_whole_process_group() {
        let dir = tempfile::tempdir().unwrap();
        let project = project(dir.path(), json!({}));
        let pid_file = dir.path().join("child.pid");
        let command = docker_script(
            dir.path(),
            &format!(
                "sleep 300 &\necho $! > '{}.tmp'\nmv '{0}.tmp' '{0}'\nwait\n",
                pid_file.display()
            ),
        );
        let started = async {
            while !pid_file.exists() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            _ = checked(command, &project, &["up", "-d", "pg"]) => panic!("the call ended"),
            () = started => {}
        }
        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while process_running(pid) && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!process_running(pid), "pid {pid} still runs");
    }

    fn file_arg(project: &ComposeProject) -> String {
        project.file.display().to_string()
    }

    #[test]
    fn volume_names_are_prefixed_and_declared() {
        let dir = tempfile::tempdir().unwrap();
        let project = project(
            dir.path(),
            json!({
                "pg": { "image": "postgres", "volumes": [
                    "data:/var/lib/postgresql",
                    "data:/backup:ro",
                    "./init:/docker-entrypoint-initdb.d",
                    "init/sql:/x",
                    "/srv/x:/x",
                    "/anonymous",
                    { "type": "volume", "source": "logs", "target": "/logs" },
                    { "type": "volume", "source": "pg-wal", "target": "/wal" },
                    { "type": "volume", "target": "/scratch" },
                    { "type": "bind", "source": "conf", "target": "/conf" },
                ] },
                "kc": { "image": "keycloak", "volumes": ["data:/opt/keycloak/data"] },
                "plain": { "image": "busybox" },
            }),
        );
        project.write().unwrap();
        let doc = read(&project.file);
        assert_eq!(
            doc["services"]["pg"]["volumes"],
            json!([
                "pg-data:/var/lib/postgresql",
                "pg-data:/backup:ro",
                "./init:/docker-entrypoint-initdb.d",
                "init/sql:/x",
                "/srv/x:/x",
                "/anonymous",
                { "type": "volume", "source": "pg-logs", "target": "/logs" },
                { "type": "volume", "source": "pg-wal", "target": "/wal" },
                { "type": "volume", "target": "/scratch" },
                { "type": "bind", "source": "conf", "target": "/conf" },
            ])
        );
        assert_eq!(
            doc["services"]["kc"]["volumes"],
            json!(["kc-data:/opt/keycloak/data"])
        );
        assert_eq!(
            doc["volumes"],
            json!({ "kc-data": {}, "pg-data": {}, "pg-logs": {}, "pg-wal": {} })
        );
        assert_eq!(doc["services"]["plain"], json!({ "image": "busybox" }));
    }

    #[test]
    fn an_opened_project_writes_back_the_same_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = project(
            dir.path(),
            json!({ "pg": { "image": "postgres", "volumes": ["data:/var/lib/postgresql"] } }),
        );
        first.write().unwrap();
        let written = std::fs::read_to_string(&first.file).unwrap();
        let reopened = ComposeProject::open(dir.path(), "coxia-shared").unwrap();
        assert_eq!(reopened.file, first.file);
        reopened.write().unwrap();
        assert_eq!(std::fs::read_to_string(&first.file).unwrap(), written);
        let mode = std::fs::metadata(&first.file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn dollar_signs_in_values_are_escaped_once_and_survive_a_rewrite() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = escape_dollars(json!({
            "environment": { "PASS$": "pa$word${HOME}" },
            "command": ["sh", "-c", "echo line$i"],
            "ports": [5432],
            "init": true,
        }));
        let expected = json!({
            "environment": { "PASS$": "pa$$word$${HOME}" },
            "command": ["sh", "-c", "echo line$$i"],
            "ports": [5432],
            "init": true,
        });
        assert_eq!(fragment, expected);
        let first = project(dir.path(), json!({ "pg": fragment }));
        first.write().unwrap();
        ComposeProject::open(dir.path(), "coxia-shared")
            .unwrap()
            .write()
            .unwrap();
        assert_eq!(read(&first.file)["services"]["pg"], expected);
    }

    #[test]
    fn a_project_never_written_has_no_services() {
        let dir = tempfile::tempdir().unwrap();
        let project = ComposeProject::open(dir.path(), "coxia-e").unwrap();
        assert_eq!(project.file, dir.path().join("compose/coxia-e.json"));
        assert!(project.services.is_empty());
    }

    #[test]
    fn project_names_are_shared_or_per_env() {
        let service = |shared| ServiceDef {
            name: "pg".to_string(),
            origin: PathBuf::new(),
            kind: "postgres".to_string(),
            shared,
            keep: false,
            options: mlua::Lua::new().create_table().unwrap(),
        };
        assert_eq!(project_name(&service(true), "a:b.c"), "coxia-shared");
        assert_eq!(project_name(&service(false), "a:b.c"), "coxia-a-b-c");
    }

    #[tokio::test]
    async fn a_failed_call_shows_the_command_and_the_indented_stderr() {
        let dir = tempfile::tempdir().unwrap();
        let project = project(dir.path(), json!({}));
        let err = checked(fake_docker(dir.path(), 1), &project, &["up", "-d", "pg"])
            .await
            .unwrap_err();
        assert_eq!(
            err.to_string(),
            "`docker compose -p coxia-shared up -d pg` exited with code 1:\n  Error response from daemon: port is already allocated"
        );
    }

    #[tokio::test]
    async fn exit_code_0_is_success_whatever_stderr_says() {
        let dir = tempfile::tempdir().unwrap();
        let project = project(dir.path(), json!({}));
        let output = checked(fake_docker(dir.path(), 0), &project, &["stop", "pg"])
            .await
            .unwrap();
        assert_eq!(output.code, 0);
        assert_eq!(
            output.stdout,
            format!(
                "compose -p coxia-shared -f {} stop pg\n",
                file_arg(&project)
            )
        );
        assert_eq!(
            output.stderr,
            "Error response from daemon: port is already allocated\n"
        );
    }

    #[tokio::test]
    async fn command_stderr_drops_podman_lines_and_ansi_escapes() {
        let dir = tempfile::tempdir().unwrap();
        let project = project(dir.path(), json!({}));
        let command = docker_script(
            dir.path(),
            &format!(
                "echo '{BANNER}' >&2\nprintf '\\033[1mcat: x: No such file\\033[0m\\n\\n' >&2\necho \"Error: executing /usr/lib/docker/cli-plugins/docker-compose $*: exit status 1\" >&2\nexit 1\n"
            ),
        );
        let output = run(command, &project, &["exec", "-T", "pg", "cat", "x"], None)
            .await
            .unwrap();
        assert_eq!(output.code, 1);
        assert_eq!(output.stderr, "cat: x: No such file\n\n");
    }
}
