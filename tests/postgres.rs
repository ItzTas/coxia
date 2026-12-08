mod common;

use std::io::Read;
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use common::Sandbox;

const DATABASE_PASSWORD: &str = r"p@ss w:rd$/x'\y";
const ENCODED_PASSWORD: &str = "p%40ss%20w%3Ard%24%2Fx%27%5Cy";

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

    fn config_dir(&self) -> std::path::PathBuf {
        self.sandbox.dir.path().join("config/coxia")
    }

    fn state_dir(&self) -> std::path::PathBuf {
        self.sandbox.dir.path().join("state/coxia")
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

    fn coxia(&self, args: &[&str]) -> Output {
        self.sandbox
            .coxia_command(self.sandbox.dir.path(), args)
            .env("COXIA_COMPOSE_PREFIX", &self.prefix)
            .output()
            .expect("run coxia")
    }

    fn up(&self, env: &str) {
        let out = self.coxia(&["up", env]);
        assert!(out.status.success(), "coxia up {env}: {}", stderr(&out));
    }

    fn psql(&self, env: &str, user: &str, db: &str, sql: &str) -> Output {
        Command::new("docker")
            .args(["compose", "-p", &self.project(env), "-f"])
            .arg(self.compose_file(env))
            .args([
                "exec", "-T", "pg", "psql", "-tA", "-U", user, "-d", db, "-c", sql,
            ])
            .current_dir(self.sandbox.dir.path())
            .stderr(Stdio::null())
            .output()
            .expect("run docker compose exec")
    }

    fn logs_in(&self, env: &str, user: &str, db: &str, password: &str) -> bool {
        Command::new("docker")
            .args(["compose", "-p", &self.project(env), "-f"])
            .arg(self.compose_file(env))
            .args(["exec", "-T", "-e", "PGPASSWORD", "pg"])
            .args(["psql", "-h", "pg", "-U", user, "-d", db, "-c", "select 1"])
            .env("PGPASSWORD", password)
            .current_dir(self.sandbox.dir.path())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }

    fn scalar(&self, env: &str, user: &str, db: &str, sql: &str) -> String {
        let out = self.psql(env, user, db, sql);
        assert!(out.status.success(), "psql `{sql}` failed");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn log(&self, env: &str, process: &str) -> String {
        std::fs::read_to_string(self.state_dir().join(format!("logs/{env}/{process}.log")))
            .unwrap_or_default()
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
}

impl Drop for Stack {
    fn drop(&mut self) {
        let _ = self.coxia_down_all();
        for env in &self.envs {
            let _ = Command::new("docker")
                .args([
                    "compose",
                    "-p",
                    &self.project(env),
                    "down",
                    "-v",
                    "--remove-orphans",
                ])
                .current_dir(self.sandbox.dir.path())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl Stack {
    fn coxia_down_all(&self) -> std::io::Result<()> {
        for env in &self.envs {
            self.sandbox
                .coxia_command(self.sandbox.dir.path(), &["down", env])
                .env("COXIA_COMPOSE_PREFIX", &self.prefix)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()?;
        }
        Ok(())
    }
}

fn logging_process(path: &str, vars: &str) -> String {
    format!(
        r#"processes = {{ show = {{
      path = "{path}",
      run = "echo url=$PG_URL jdbc=$PG_JDBC; sleep 300",
      ready = {{ log = "jdbc=", timeout = 20 }},
      vars = function(s) return {vars} end,
    }} }}"#
    )
}

#[test]
#[ignore]
fn apply_creates_db_and_user_idempotently() {
    let stack = Stack::new(&["a"]);
    let path = stack.sandbox.dir.path().display().to_string();
    let process = logging_process(&path, "{ PG_URL = s.pg.url, PG_JDBC = s.pg.jdbc_url }");
    stack.sandbox.write_config(&format!(
        r#"service "pg" {{ kind = "postgres", port = {port} }}
env "a" {{
  requires = {{ "pg" }},
  pg = {{ database = "appdb", user = "appuser", password = [==[{DATABASE_PASSWORD}]==] }},
  {process},
}}"#,
        port = stack.port
    ));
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
}

#[test]
#[ignore]
fn use_shares_owner_database() {
    let stack = Stack::new(&["a", "b"]);
    let path = stack.sandbox.dir.path().display().to_string();
    let process = |name: &str| {
        format!(
            r#"processes = {{ {name} = {{
      path = "{path}",
      run = "echo jdbc=$PG_JDBC; sleep 300",
      ready = {{ log = "jdbc=", timeout = 20 }},
      vars = function(s) return {{ PG_JDBC = s.pg.jdbc_url }} end,
    }} }}"#
        )
    };
    stack.sandbox.write_config(&format!(
        r#"service "pg" {{ kind = "postgres", port = {port} }}
env "a" {{ requires = {{ "pg" }}, pg = {{ database = "shared" }}, {a} }}
env "b" {{ requires = {{ "a", "pg" }}, pg = {{ use = "a" }}, {b} }}"#,
        port = stack.port,
        a = process("pa"),
        b = process("pb"),
    ));
    stack.up("a");
    stack.up("b");

    let line = |env: &str, name: &str| {
        stack
            .log(env, name)
            .lines()
            .find_map(|line| line.find("jdbc=").map(|at| line[at..].to_string()))
    };
    let expected = format!("jdbc=jdbc:postgresql://localhost:{}/shared", stack.port);
    assert_eq!(line("a", "pa"), Some(expected.clone()));
    assert_eq!(line("b", "pb"), Some(expected));
}

#[test]
#[ignore]
fn seed_runs_after_process_and_once() {
    let stack = Stack::new(&["a"]);
    let path = stack.sandbox.dir.path().display().to_string();
    let create = format!(
        "docker compose -p {} -f {} exec -T pg psql -U appdb -d appdb -c 'create table if not exists t(x int)'",
        stack.project("a"),
        stack.compose_file("a")
    );
    let seed = stack.config_dir().join("seed.sql");
    std::fs::create_dir_all(stack.config_dir()).unwrap();
    std::fs::write(&seed, "insert into t values (1);").unwrap();
    stack.sandbox.write_config(&format!(
        r#"service "pg" {{ kind = "postgres", port = {port} }}
env "a" {{
  requires = {{ "pg" }},
  pg = {{ database = "appdb", seed = {{ files = {{ "seed.sql" }}, after = "api" }} }},
  processes = {{ api = {{
    path = "{path}",
    run = "until {create}; do sleep 1; done; echo ready; sleep 300",
    ready = {{ log = "ready", timeout = 60 }},
  }} }},
}}"#,
        port = stack.port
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
}

#[test]
#[ignore]
fn seed_declared_in_a_repo_file_runs_from_its_directory() {
    let stack = Stack::new(&["r"]);
    let repo = stack.sandbox.dir.path().join("repo");
    std::fs::create_dir_all(&repo).unwrap();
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
    let run = |args: &[&str]| {
        stack
            .sandbox
            .coxia_command(&repo, args)
            .env("COXIA_COMPOSE_PREFIX", &stack.prefix)
            .output()
            .expect("run coxia")
    };
    assert!(
        run(&["allow", repo.join(".coxia.lua").to_str().unwrap()])
            .status
            .success()
    );
    let out = run(&["up", "r"]);
    assert!(out.status.success(), "coxia up r: {}", stderr(&out));
    assert_eq!(
        stack.scalar("r", "appdb", "appdb", "select count(*) from t"),
        "1"
    );
}
