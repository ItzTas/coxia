mod common;

use std::io::Read;
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::Sandbox;

const DATABASE_PASSWORD: &str = r"p@ss w:rd$/x'\y";
const ENCODED_PASSWORD: &str = "p%40ss%20w%3Ard%24%2Fx%27%5Cy";
const SECRET: &str = "Xq7Jv2Kw9Zp";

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

fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .expect("bind a free port")
        .local_addr()
        .unwrap()
        .port()
}

fn conninfo(db: &str) -> String {
    format!("dbname='{}'", db.replace('\\', "\\\\").replace('\'', "\\'"))
}

fn leaks(text: &str, secret: &str) -> bool {
    secret
        .as_bytes()
        .windows(4)
        .any(|part| text.contains(std::str::from_utf8(part).unwrap()))
}

struct Stack {
    sandbox: Sandbox,
    prefix: String,
    port: u16,
    envs: Vec<String>,
}

impl Stack {
    fn new(envs: &[&str]) -> Stack {
        Stack {
            sandbox: Sandbox::new(),
            prefix: format!("coxia-test-{}", random_suffix()),
            port: free_port(),
            envs: envs.iter().map(|env| env.to_string()).collect(),
        }
    }

    fn config_dir(&self) -> PathBuf {
        self.sandbox.dir.path().join("config/coxia")
    }

    fn state_dir(&self) -> PathBuf {
        self.sandbox.dir.path().join("state/coxia")
    }

    fn path(&self) -> String {
        self.sandbox.dir.path().display().to_string()
    }

    fn project(&self, env: &str) -> String {
        format!("{}-{env}", self.prefix)
    }

    fn compose_file(&self, env: &str) -> String {
        self.state_dir()
            .join(format!("compose/{}.json", self.project(env)))
            .display()
            .to_string()
    }

    fn command(&self, cwd: &std::path::Path, args: &[&str]) -> Command {
        let mut command = self.sandbox.coxia_command(cwd, args);
        command.env("COXIA_COMPOSE_PREFIX", &self.prefix);
        command
    }

    fn coxia(&self, args: &[&str]) -> Output {
        self.command(self.sandbox.dir.path(), args)
            .output()
            .expect("run coxia")
    }

    fn up(&self, env: &str) {
        let out = self.coxia(&["up", env]);
        assert!(out.status.success(), "coxia up {env}: {}", stderr(&out));
    }

    fn compose(&self, env: &str) -> Command {
        let mut command = Command::new("docker");
        command
            .args(["compose", "-p", &self.project(env), "-f"])
            .arg(self.compose_file(env))
            .current_dir(self.sandbox.dir.path());
        command
    }

    fn psql(&self, env: &str, user: &str, db: &str, sql: &str) -> Output {
        self.compose(env)
            .args(["exec", "-T", "pg", "psql", "-tA", "-U", user, "-d"])
            .arg(conninfo(db))
            .args(["-c", sql])
            .stderr(Stdio::null())
            .output()
            .expect("run docker compose exec")
    }

    fn scalar(&self, env: &str, user: &str, db: &str, sql: &str) -> String {
        let out = self.psql(env, user, db, sql);
        assert!(out.status.success(), "psql `{sql}` failed");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn logs_in(&self, env: &str, user: &str, db: &str, password: &str) -> bool {
        self.compose(env)
            .args(["exec", "-T", "-e", "PGPASSWORD", "pg", "psql", "-h", "pg"])
            .args(["-U", user, "-d"])
            .arg(conninfo(db))
            .args(["-c", "select 1"])
            .env("PGPASSWORD", password)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn container_log(&self, env: &str) -> String {
        let out = self
            .compose(env)
            .args(["logs", "pg"])
            .output()
            .expect("run docker compose logs");
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn log(&self, env: &str, process: &str) -> String {
        std::fs::read_to_string(self.state_dir().join(format!("logs/{env}/{process}.log")))
            .unwrap_or_default()
    }

    fn logged(&self, env: &str, key: &str) -> String {
        let log = self.log(env, "show");
        let at = log.find(&format!("{key}=")).expect("a logged value");
        log[at + key.len() + 1..]
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string()
    }

    fn wait_log(&self, env: &str, process: &str, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(30);
        while Instant::now() < deadline {
            if self.log(env, process).contains(needle) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        panic!("`{needle}` never reached the log of {env}/{process}");
    }

    fn config(&self, envs: &str) {
        let shared = if self.envs.iter().any(|env| env == "shared") {
            ", shared = true"
        } else {
            ""
        };
        self.sandbox.write_config(&format!(
            r#"service "pg" {{ kind = "postgres", port = {port}{shared} }}
{envs}"#,
            port = self.port
        ));
    }

    fn env_block(&self, env: &str, contribution: &str, fields: &[(&str, &str)]) -> String {
        let contribution = if contribution.is_empty() {
            String::new()
        } else {
            format!("pg = {{ {contribution} }},")
        };
        let echo = fields
            .iter()
            .map(|(key, _)| format!("{key}=${}", key.to_uppercase()))
            .collect::<Vec<_>>()
            .join(" ");
        let vars = fields
            .iter()
            .map(|(key, field)| format!("{} = s.pg.{field}", key.to_uppercase()))
            .collect::<Vec<_>>()
            .join(", ");
        let first = fields.first().map_or("x", |(key, _)| key);
        format!(
            r#"env "{env}" {{
  requires = {{ "pg" }},
  {contribution}
  processes = {{ show = {{
    path = "{path}",
    run = "echo {echo}; sleep 300",
    ready = {{ log = "{first}=", timeout = 20 }},
    vars = function(s) return {{ {vars} }} end,
  }} }},
}}"#,
            path = self.path()
        )
    }
}

impl Drop for Stack {
    fn drop(&mut self) {
        let vars = [("COXIA_COMPOSE_PREFIX", self.prefix.as_str())];
        common::stop_host_processes(&self.sandbox, &self.envs, &vars);
        for env in &self.envs {
            let _ = Command::new("docker")
                .args(["compose", "-p", &self.project(env), "down", "-v"])
                .arg("--remove-orphans")
                .current_dir(self.sandbox.dir.path())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

#[test]
#[ignore]
fn apply_creates_db_and_user_idempotently() {
    let stack = Stack::new(&["a"]);
    let contribution =
        format!("database = \"appdb\", user = \"appuser\", password = [==[{DATABASE_PASSWORD}]==]");
    let block = stack.env_block("a", &contribution, &[("url", "url"), ("jdbc", "jdbc_url")]);
    stack.config(&block);
    stack.up("a");
    stack.up("a");

    assert_eq!(stack.scalar("a", "appuser", "appdb", "select 1"), "1");
    assert_eq!(
        stack.scalar(
            "a",
            "postgres",
            "postgres",
            "select count(*) from pg_database where datname = 'appdb'"
        ),
        "1"
    );
    assert!(stack.logs_in("a", "appuser", "appdb", DATABASE_PASSWORD));
    assert!(!stack.logs_in("a", "appuser", "appdb", "wrong"));
    let expected = format!(
        "url=postgres://appuser:{ENCODED_PASSWORD}@localhost:{}/appdb",
        stack.port
    );
    assert!(stack.log("a", "show").contains(&expected));
    let file = std::fs::read_to_string(stack.compose_file("a")).unwrap();
    let project: serde_json::Value = serde_json::from_str(&file).unwrap();
    assert_eq!(
        project["services"]["pg"]["ports"],
        serde_json::json!([format!("127.0.0.1:{}:5432", stack.port)])
    );
}

#[test]
#[ignore]
fn use_shares_owner_database() {
    let stack = Stack::new(&["a", "b"]);
    let a = stack.env_block("a", r#"database = "shared""#, &[("jdbc", "jdbc_url")]);
    let b = stack
        .env_block("b", r#"use = "a""#, &[("jdbc", "jdbc_url")])
        .replace(r#"requires = { "pg" }"#, r#"requires = { "a", "pg" }"#);
    stack.config(&format!("{a}\n{b}"));
    stack.up("a");
    stack.up("b");

    let expected = format!("jdbc:postgresql://localhost:{}/shared", stack.port);
    assert_eq!(stack.logged("a", "jdbc"), expected);
    assert_eq!(stack.logged("b", "jdbc"), expected);
}

#[test]
#[ignore]
fn seed_runs_after_process_and_once() {
    let stack = Stack::new(&["a"]);
    let path = stack.path();
    let create = format!(
        "docker compose -p {} -f {} exec -T pg psql -U appdb -d appdb -c 'create table if not exists t(x int)'",
        stack.project("a"),
        stack.compose_file("a")
    );
    let seed = stack.config_dir().join("seed.sql");
    std::fs::create_dir_all(stack.config_dir()).unwrap();
    std::fs::write(&seed, "insert into t values (1);").unwrap();
    stack.config(&format!(
        r#"env "a" {{
  requires = {{ "pg" }},
  pg = {{ database = "appdb", seed = {{ files = {{ "seed.sql" }}, after = "api" }} }},
  processes = {{ api = {{
    path = "{path}",
    run = "until {create}; do sleep 1; done; echo ready; sleep 300",
    ready = {{ log = "ready", timeout = 60 }},
  }} }},
}}"#
    ));
    stack.up("a");
    stack.wait_log("a", "api", "ready");
    let count = || stack.scalar("a", "appdb", "appdb", "select count(*) from t");
    assert_eq!(count(), "1");

    stack.up("a");
    assert_eq!(count(), "1");

    std::fs::write(&seed, "insert into t values (2);").unwrap();
    stack.up("a");
    assert_eq!(count(), "2");

    let sandbox = stack.path();
    common::stop_host_processes(&stack.sandbox, &stack.envs, &[]);
    assert!(
        !host_processes_of(&sandbox),
        "host processes of the sandbox are still running"
    );
}

fn host_processes_of(sandbox: &str) -> bool {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return false;
    };
    let me = std::process::id().to_string();
    entries.flatten().any(|entry| {
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(cmdline) = std::fs::read(entry.path().join("cmdline")) else {
            return false;
        };
        name != me
            && String::from_utf8_lossy(&cmdline).contains(sandbox)
            && !std::fs::read_to_string(entry.path().join("stat")).is_ok_and(|stat| {
                stat.rsplit(')')
                    .next()
                    .is_some_and(|rest| rest.trim_start().starts_with('Z'))
            })
    })
}

#[test]
#[ignore]
fn seed_declared_in_a_repo_file_runs_from_its_directory() {
    let stack = Stack::new(&["r"]);
    let repo = stack.sandbox.dir.path().join("repo");
    let sub = repo.join("sub");
    std::fs::create_dir_all(&sub).unwrap();
    std::fs::write(
        repo.join("seed.sql"),
        "create table t(x int); insert into t values (1);",
    )
    .unwrap();
    std::fs::write(
        repo.join(".coxia.lua"),
        format!(
            r#"service "pg" {{ kind = "postgres", port = {} }}
env "r" {{
  requires = {{ "pg" }},
  pg = {{ database = "appdb", seed = {{ files = {{ "seed.sql" }} }} }},
  processes = {{}},
}}"#,
            stack.port
        ),
    )
    .unwrap();
    let allowed = stack
        .command(&sub, &["allow", repo.join(".coxia.lua").to_str().unwrap()])
        .output()
        .unwrap();
    assert!(allowed.status.success());
    let out = stack.command(&sub, &["up", "r"]).output().unwrap();
    assert!(out.status.success(), "coxia up r: {}", stderr(&out));
    assert_eq!(
        stack.scalar("r", "appdb", "appdb", "select count(*) from t"),
        "1"
    );
}

#[test]
#[ignore]
fn unsafe_values_are_rejected_naming_the_key() {
    let stack = Stack::new(&["a"]);
    let cases = [
        ("user", r#"database = "d", user = "u\0""#),
        ("user", r#"database = "d", user = "u\nx""#),
        ("password", r#"database = "d", password = "p\0""#),
        ("password", r#"database = "d", password = "p\nq""#),
        ("database", r#"database = "d\0b""#),
        ("database", r#"database = "d\nb""#),
    ];
    for (key, contribution) in cases {
        stack.config(&stack.env_block("a", contribution, &[("jdbc", "jdbc_url")]));
        let out = stack.coxia(&["up", "a"]);
        assert_eq!(out.status.code(), Some(1), "{contribution}");
        let text = stderr(&out);
        assert!(text.contains(&format!("`{key}`")), "{key}: {text}");
        assert!(!text.contains("stack traceback"), "{key}: {text}");
    }
}

#[test]
#[ignore]
fn failed_role_statements_leak_no_password() {
    let stack = Stack::new(&["a"]);
    for (user, message) in [("public", Some("reserved")), ("", None)] {
        let contribution = format!(r#"database = "d", user = "{user}", password = "{SECRET}""#);
        stack.config(&stack.env_block("a", &contribution, &[("jdbc", "jdbc_url")]));
        let out = stack.coxia(&["up", "a"]);
        assert_eq!(out.status.code(), Some(1));
        let text = stderr(&out);
        assert!(!leaks(&text, SECRET), "the error leaks the password");
        if let Some(message) = message {
            assert!(text.contains(message), "{text}");
        }
    }
    assert!(!leaks(&stack.container_log("a"), SECRET), "the log leaks");
}

#[test]
#[ignore]
fn pg_prefixed_and_special_role_names_are_reserved() {
    let stack = Stack::new(&["a"]);
    for user in [
        "postgres",
        "pg_monitor",
        "none",
        "current_user",
        "session_user",
        "current_role",
    ] {
        let contribution = format!(r#"database = "d", user = "{user}""#);
        stack.config(&stack.env_block("a", &contribution, &[("jdbc", "jdbc_url")]));
        let out = stack.coxia(&["up", "a"]);
        assert_eq!(out.status.code(), Some(1), "{user}");
        assert!(
            stderr(&out).contains("reserved"),
            "{user}: {}",
            stderr(&out)
        );
    }
}

#[test]
#[ignore]
fn shared_user_keeps_one_password_for_every_database() {
    let stack = Stack::new(&["shared", "a", "b"]);
    let a = stack.env_block(
        "a",
        r#"database = "da", user = "app""#,
        &[("pw", "password")],
    );
    let b = stack.env_block(
        "b",
        r#"database = "db", user = "app""#,
        &[("pw", "password")],
    );
    stack.config(&format!("{a}\n{b}"));
    stack.up("a");
    stack.up("b");
    let (first, second) = (stack.logged("a", "pw"), stack.logged("b", "pw"));
    assert_eq!(first, second);
    assert!(stack.logs_in("shared", "app", "da", &first));
    assert!(stack.logs_in("shared", "app", "db", &second));
    stack.up("a");
    assert!(stack.logs_in("shared", "app", "da", &first));
}

#[test]
#[ignore]
fn an_env_declaring_no_password_follows_the_declared_one() {
    let stack = Stack::new(&["shared", "a", "b"]);
    let a = stack.env_block(
        "a",
        r#"database = "da", user = "app", password = "Aaaa1111""#,
        &[("pw", "password")],
    );
    let b = stack.env_block(
        "b",
        r#"database = "db", user = "app""#,
        &[("pw", "password")],
    );
    stack.config(&format!("{a}\n{b}"));
    stack.up("a");
    stack.up("b");
    assert_eq!(stack.logged("b", "pw"), "Aaaa1111");
    assert!(stack.logs_in("shared", "app", "da", "Aaaa1111"));
    assert!(stack.logs_in("shared", "app", "db", "Aaaa1111"));

    let b = stack.env_block(
        "b",
        r#"database = "db", user = "app", password = "Bbbb2222""#,
        &[("jdbc", "jdbc_url")],
    );
    stack.config(&b);
    stack.up("b");
    assert!(stack.logs_in("shared", "app", "db", "Bbbb2222"));
    assert!(!stack.logs_in("shared", "app", "db", "Aaaa1111"));
}

#[test]
#[ignore]
fn an_env_without_a_contribution_gets_a_clear_message() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", "", &[("jdbc", "jdbc_url")]));
    let out = stack.coxia(&["up", "a"]);
    assert_eq!(out.status.code(), Some(1));
    let text = stderr(&out);
    assert!(text.contains("needs `database` or `use`"), "{text}");
    assert!(text.contains("`a`"), "{text}");
    assert!(!text.contains("stack traceback"), "{text}");
}

#[test]
#[ignore]
fn a_failing_seed_is_atomic_names_the_file_and_stores_nothing() {
    let stack = Stack::new(&["a"]);
    let seed = stack.config_dir().join("seed.sql");
    std::fs::create_dir_all(stack.config_dir()).unwrap();
    stack.config(&stack.env_block(
        "a",
        r#"database = "appdb", seed = { files = { "seed.sql" } }"#,
        &[("jdbc", "jdbc_url")],
    ));
    let table = || stack.scalar("a", "appdb", "appdb", "select to_regclass('t') is not null");

    std::fs::write(
        &seed,
        "create table t(x int); insert into t values (1); insert into missing values (2);",
    )
    .unwrap();
    let out = stack.coxia(&["up", "a"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("seed `seed.sql` failed"),
        "{}",
        stderr(&out)
    );
    assert_eq!(table(), "f");

    std::fs::write(&seed, "create table t(x int); insert into t values (1);").unwrap();
    stack.up("a");
    assert_eq!(
        stack.scalar("a", "appdb", "appdb", "select count(*) from t"),
        "1"
    );

    std::fs::write(&seed, "insert into t values (2); select 'cut").unwrap();
    let out = stack.coxia(&["up", "a"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("seed `seed.sql` failed"),
        "{}",
        stderr(&out)
    );
}

#[test]
#[ignore]
fn down_v_then_up_reseeds() {
    let stack = Stack::new(&["a"]);
    std::fs::create_dir_all(stack.config_dir()).unwrap();
    std::fs::write(
        stack.config_dir().join("seed.sql"),
        "create table t(x int); insert into t values (1);",
    )
    .unwrap();
    stack.config(&stack.env_block(
        "a",
        r#"database = "appdb", seed = { files = { "seed.sql" } }"#,
        &[("jdbc", "jdbc_url")],
    ));
    stack.up("a");
    let down = stack.coxia(&["down", "a"]);
    assert!(down.status.success());
    let wiped = stack
        .compose("a")
        .args(["down", "-v", "--remove-orphans"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(wiped.success());
    stack.up("a");
    assert_eq!(
        stack.scalar("a", "appdb", "appdb", "select count(*) from t"),
        "1"
    );
}

#[test]
#[ignore]
fn declared_password_changes_take_effect_and_generated_ones_stay() {
    let stack = Stack::new(&["a"]);
    let pick = |password: &str| {
        format!(r#"database = "appdb", user = "appuser", password = "{password}""#)
    };
    stack.config(&stack.env_block("a", &pick("First1234"), &[("jdbc", "jdbc_url")]));
    stack.up("a");
    assert!(stack.logs_in("a", "appuser", "appdb", "First1234"));
    stack.config(&stack.env_block("a", &pick("Second5678"), &[("jdbc", "jdbc_url")]));
    stack.up("a");
    assert!(stack.logs_in("a", "appuser", "appdb", "Second5678"));
    assert!(!stack.logs_in("a", "appuser", "appdb", "First1234"));

    let other = Stack::new(&["b"]);
    other.config(&other.env_block("b", r#"database = "gen""#, &[("pw", "password")]));
    other.up("b");
    let first = other.logged("b", "pw");
    other.up("b");
    assert!(other.logs_in("b", "gen", "gen", &first));
}

#[test]
#[ignore]
fn special_names_work_and_are_encoded() {
    let stack = Stack::new(&["a"]);
    let seed = stack.config_dir().join("seed.sql");
    std::fs::create_dir_all(stack.config_dir()).unwrap();
    std::fs::write(&seed, "create table t(x int); insert into t values (1);").unwrap();
    stack.config(&stack.env_block(
        "a",
        r#"database = [==[a=b'"]==], user = [==[u"'x]==], seed = { files = { "seed.sql" } }"#,
        &[("jdbc", "jdbc_url"), ("pw", "password")],
    ));
    stack.up("a");
    assert_eq!(
        stack.scalar("a", "u\"'x", "a=b'\"", "select count(*) from t"),
        "1"
    );
    let password = stack.logged("a", "pw");
    assert!(stack.logs_in("a", "u\"'x", "a=b'\"", &password));
    assert!(stack.logged("a", "jdbc").ends_with("/a%3Db%27%22"));
}

#[test]
#[ignore]
fn postgres_reset_recreates_the_database_and_reruns_seeds() {
    let stack = Stack::new(&["a"]);
    let path = stack.path();
    let create = format!(
        "docker compose -p {} -f {} exec -T pg psql -U appdb -d appdb -c 'create table if not exists t(x int)'",
        stack.project("a"),
        stack.compose_file("a")
    );
    let seed = stack.config_dir().join("seed.sql");
    std::fs::create_dir_all(stack.config_dir()).unwrap();
    std::fs::write(&seed, "insert into t values (1);").unwrap();
    stack.config(&format!(
        r#"env "a" {{
  requires = {{ "pg" }},
  pg = {{ database = "appdb", seed = {{ files = {{ "seed.sql" }}, after = "api" }} }},
  processes = {{ api = {{
    path = "{path}",
    run = "until {create}; do sleep 1; done; echo ready; sleep 300",
    ready = {{ log = "ready", timeout = 60 }},
  }} }},
}}"#
    ));
    stack.up("a");
    let rows = || {
        stack.scalar(
            "a",
            "appdb",
            "appdb",
            "select string_agg(x::text, ',' order by x) from t",
        )
    };
    assert_eq!(rows(), "1");
    assert!(
        stack
            .psql("a", "appdb", "appdb", "insert into t values (2)")
            .status
            .success()
    );
    assert_eq!(rows(), "1,2");

    let mut session = stack
        .compose("a")
        .args(["exec", "-T", "pg", "psql", "-U", "appdb", "-d"])
        .arg(conninfo("appdb"))
        .args(["-c", "select pg_sleep(60)"])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .expect("start the open session");
    let connected = || {
        stack.scalar(
            "a",
            "postgres",
            "postgres",
            "select count(*) from pg_stat_activity where datname = 'appdb' and query like '%pg_sleep%' and pid <> pg_backend_pid()",
        ) == "1"
    };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !connected() {
        assert!(
            std::time::Instant::now() < deadline,
            "the session never connected"
        );
        std::thread::sleep(std::time::Duration::from_millis(250));
    }

    let out = stack.coxia(&["reset", "a", "--yes"]);
    let ended = session.try_wait();
    let _ = session.kill();
    let _ = session.wait();
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        matches!(ended, Ok(Some(status)) if !status.success()),
        "{ended:?}"
    );
    assert_eq!(rows(), "1");
}

fn seeded_config(stack: &Stack, seed_sql: &str) -> PathBuf {
    let path = stack.path();
    let create = format!(
        "docker compose -p {} -f {} exec -T pg psql -U appdb -d appdb -c 'create table if not exists t(x int)'",
        stack.project("a"),
        stack.compose_file("a")
    );
    let seed = stack.config_dir().join("seed.sql");
    std::fs::create_dir_all(stack.config_dir()).unwrap();
    std::fs::write(&seed, seed_sql).unwrap();
    stack.config(&format!(
        r#"env "a" {{
  requires = {{ "pg" }},
  pg = {{ database = "appdb", seed = {{ files = {{ "seed.sql" }}, after = "api" }} }},
  processes = {{ api = {{
    path = "{path}",
    run = "until {create}; do sleep 1; done; echo ready; sleep 300",
    ready = {{ log = "ready", timeout = 60 }},
  }} }},
}}"#
    ));
    seed
}

fn rows(stack: &Stack) -> String {
    stack.scalar(
        "a",
        "appdb",
        "appdb",
        "select coalesce(string_agg(x::text, ',' order by x), '') from t",
    )
}

#[test]
#[ignore]
fn postgres_snapshot_round_trip() {
    let stack = Stack::new(&["a"]);
    seeded_config(&stack, "insert into t values (1);");
    stack.up("a");
    assert!(
        stack
            .psql("a", "appdb", "appdb", "insert into t values (2)")
            .status
            .success()
    );

    let saved = stack.coxia(&["snapshot", "save", "one", "--env", "a"]);
    assert!(saved.status.success(), "{}", stderr(&saved));
    assert!(
        stack
            .psql("a", "appdb", "appdb", "delete from t")
            .status
            .success()
    );
    assert_eq!(rows(&stack), "");

    let restored = stack.coxia(&["snapshot", "restore", "one", "--env", "a", "--yes"]);
    assert!(restored.status.success(), "{}", stderr(&restored));
    assert_eq!(rows(&stack), "1,2");
    assert_eq!(
        stack.scalar(
            "a",
            "postgres",
            "appdb",
            "select tableowner from pg_tables where tablename = 't'"
        ),
        "appdb"
    );
}

#[test]
#[ignore]
fn postgres_restore_follows_seed_hashes() {
    let stack = Stack::new(&["a"]);
    let seed = seeded_config(&stack, "insert into t values (1);");
    stack.up("a");
    assert_eq!(rows(&stack), "1");

    let saved = stack.coxia(&["snapshot", "save", "one", "--env", "a"]);
    assert!(saved.status.success(), "{}", stderr(&saved));
    std::fs::write(&seed, "insert into t values (2);").unwrap();

    let restored = stack.coxia(&["snapshot", "restore", "one", "--env", "a", "--yes"]);
    assert!(restored.status.success(), "{}", stderr(&restored));
    assert_eq!(rows(&stack), "1,2");
}

#[test]
#[ignore]
fn postgres_snapshot_of_binary_data() {
    let stack = Stack::new(&["a"]);
    let block = stack.env_block("a", r#"database = "appdb""#, &[("url", "url")]);
    stack.config(&block);
    stack.up("a");
    let mut bytes = [0u8; 256];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .expect("read /dev/urandom");
    let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
    let sql = format!("create table b(d bytea); insert into b values (decode('{hex}', 'hex'))");
    assert!(stack.psql("a", "appdb", "appdb", &sql).status.success());

    let saved = stack.coxia(&["snapshot", "save", "bin", "--env", "a"]);
    assert!(saved.status.success(), "{}", stderr(&saved));
    assert!(
        stack
            .psql("a", "appdb", "appdb", "drop table b")
            .status
            .success()
    );

    let restored = stack.coxia(&["snapshot", "restore", "bin", "--env", "a", "--yes"]);
    assert!(restored.status.success(), "{}", stderr(&restored));
    assert_eq!(
        stack.scalar("a", "appdb", "appdb", "select encode(d, 'hex') from b"),
        hex
    );
}

fn dump_of(stack: &Stack, snapshot: &str) -> PathBuf {
    let root = stack.state_dir().join("snapshots/a").join(snapshot);
    for service in std::fs::read_dir(&root).unwrap().flatten() {
        let dump = service.path().join("appdb.dump");
        if dump.exists() {
            return dump;
        }
    }
    panic!("no dump under {}", root.display());
}

#[test]
#[ignore]
fn postgres_failed_restore_reseeds() {
    let stack = Stack::new(&["a"]);
    seeded_config(&stack, "insert into t values (1);");
    stack.up("a");
    assert!(
        stack
            .psql("a", "appdb", "appdb", "insert into t values (2)")
            .status
            .success()
    );
    let saved = stack.coxia(&["snapshot", "save", "one", "--env", "a"]);
    assert!(saved.status.success(), "{}", stderr(&saved));

    let dump = dump_of(&stack, "one");
    let bytes = std::fs::read(&dump).unwrap();
    std::fs::write(&dump, &bytes[..bytes.len() - 12]).unwrap();
    let failed = stack.coxia(&["snapshot", "restore", "one", "--env", "a", "--yes"]);
    assert_eq!(failed.status.code(), Some(1), "{}", stderr(&failed));
    assert!(
        stderr(&failed).contains("pg_restore failed"),
        "{}",
        stderr(&failed)
    );

    stack.up("a");
    assert_eq!(rows(&stack), "1");

    std::fs::remove_file(&dump).unwrap();
    let missing = stack.coxia(&["snapshot", "restore", "one", "--env", "a", "--yes"]);
    assert_eq!(missing.status.code(), Some(1));
    assert!(stderr(&missing).contains("dump"), "{}", stderr(&missing));
    assert_eq!(rows(&stack), "1");
}
