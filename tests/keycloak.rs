mod common;

use std::io::Read;
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};

use base64::Engine;
use common::Sandbox;
use serde_json::Value;

const USER_PASSWORD: &str = "dev-pass-1";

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

fn form_body(pairs: &[(&str, &str)]) -> String {
    let mut url = reqwest::Url::parse("http://form.invalid/").unwrap();
    url.query_pairs_mut().extend_pairs(pairs);
    url.query().unwrap_or_default().to_string()
}

fn client() -> reqwest::Client {
    reqwest::Client::builder().no_proxy().build().unwrap()
}

fn payload_of(token: &str) -> Value {
    let part = token.split('.').nth(1).expect("a jwt payload");
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(part)
        .expect("base64url payload");
    serde_json::from_slice(&bytes).expect("json payload")
}

struct Stack {
    sandbox: Sandbox,
    prefix: String,
    port: u16,
    management_port: u16,
    envs: Vec<String>,
}

impl Stack {
    fn new(envs: &[&str]) -> Stack {
        Stack {
            sandbox: Sandbox::new(),
            prefix: format!("coxia-test-{}", random_suffix()),
            port: free_port(),
            management_port: free_port(),
            envs: envs.iter().map(|env| env.to_string()).collect(),
        }
    }

    fn url(&self) -> String {
        format!("http://localhost:{}", self.port)
    }

    fn project(&self, env: &str) -> String {
        format!("{}-{env}", self.prefix)
    }

    fn state_dir(&self) -> std::path::PathBuf {
        self.sandbox.dir.path().join("state/coxia")
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = self.sandbox.coxia_command(self.sandbox.dir.path(), args);
        command.env("COXIA_COMPOSE_PREFIX", &self.prefix);
        command
    }

    fn coxia(&self, args: &[&str]) -> Output {
        self.command(args).output().expect("run coxia")
    }

    fn up(&self, env: &str) -> Output {
        self.coxia(&["up", env])
    }

    fn up_ok(&self, env: &str) {
        let out = self.up(env);
        assert!(out.status.success(), "coxia up {env}: {}", stderr(&out));
    }

    fn config(&self, body: &str) {
        self.sandbox.write_config(&format!(
            r#"service "kc" {{ kind = "keycloak", port = {}, management_port = {} }}
{body}"#,
            self.port, self.management_port
        ));
    }

    fn env_block(&self, env: &str, contribution: &str) -> String {
        format!(
            r#"env "{env}" {{
  requires = {{ "kc" }},
  kc = {{ {contribution} }},
  processes = {{ show = {{
    path = "{path}",
    run = "echo issuer=$ISSUER admin=$ADMIN realm=$REALM; sleep 300",
    ready = {{ log = "realm=", timeout = 20 }},
    vars = function(s) return {{ ISSUER = s.kc.issuer_uri, ADMIN = s.kc.admin_url, REALM = s.kc.realm }} end,
  }} }},
}}"#,
            path = self.sandbox.dir.path().display()
        )
    }

    fn log(&self, env: &str) -> String {
        std::fs::read_to_string(self.state_dir().join(format!("logs/{env}/show.log")))
            .unwrap_or_default()
    }

    fn admin_token(&self, env: &str) -> String {
        let store = self.state_dir().join("plugins/keycloak.json");
        let text = std::fs::read_to_string(store).expect("read the plugin store");
        let doc: Value = serde_json::from_str(&text).expect("store json");
        let password = doc
            .as_object()
            .and_then(|map| map.get(&format!("admin:{}", self.project(env))))
            .and_then(Value::as_str)
            .expect("a stored admin password")
            .to_string();
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let response = client()
                .post(format!(
                    "{}/realms/master/protocol/openid-connect/token",
                    self.url()
                ))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form_body(&[
                    ("grant_type", "password"),
                    ("client_id", "admin-cli"),
                    ("username", "admin"),
                    ("password", password.as_str()),
                ]))
                .send()
                .await
                .expect("token request");
            let doc: Value = response.json().await.expect("token json");
            doc["access_token"]
                .as_str()
                .expect("an access token")
                .to_string()
        })
    }

    fn admin_get(&self, env: &str, path: &str) -> Value {
        let token = self.admin_token(env);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let response = client()
                .get(format!("{}/admin/realms{path}", self.url()))
                .bearer_auth(token)
                .send()
                .await
                .expect("admin request");
            response.json().await.unwrap_or(Value::Null)
        })
    }

    fn password_grant(
        &self,
        realm: &str,
        client_id: &str,
        user: &str,
        password: &str,
        scope: &str,
    ) -> Value {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let response = client()
                .post(format!(
                    "{}/realms/{realm}/protocol/openid-connect/token",
                    self.url()
                ))
                .header("content-type", "application/x-www-form-urlencoded")
                .body(form_body(&[
                    ("grant_type", "password"),
                    ("client_id", client_id),
                    ("username", user),
                    ("password", password),
                    ("scope", scope),
                ]))
                .send()
                .await
                .expect("password grant");
            response.json().await.expect("grant json")
        })
    }

    fn user_id(&self, env: &str, realm: &str, name: &str) -> String {
        let users = self.admin_get(env, &format!("/{realm}/users?username={name}&exact=true"));
        users[0]["id"].as_str().expect("a user id").to_string()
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

const FULL_REALM: &str = r#"
  realm = "t",
  roles = { "PLATFORM_ADMIN" },
  client_scopes = { {
    name = "groups",
    mappers = { {
      name = "groups",
      type = "oidc-group-membership-mapper",
      config = { ["full.path"] = "true", ["claim.name"] = "groups", ["access.token.claim"] = "true" },
    } },
  } },
  clients = { {
    id = "c",
    direct_access = true,
    default_scopes = { "groups" },
    optional_scopes = { "organization" },
  } },
  groups = { { name = "acme", children = { { name = "gestor" } } } },
  organizations = { { name = "acme", domains = { "acme.test" } } },
  users = { {
    name = "usr",
    password = "dev-pass-1",
    roles = { "PLATFORM_ADMIN" },
    groups = { "/acme/gestor" },
    organizations = { "acme" },
  } },
"#;

#[test]
#[ignore]
fn token_has_roles_groups_and_organization() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", FULL_REALM));
    stack.up_ok("a");

    let grant = stack.password_grant("t", "c", "usr", USER_PASSWORD, "openid organization:*");
    let token = grant["access_token"]
        .as_str()
        .unwrap_or_else(|| panic!("no access token: {}", grant["error_description"]));
    let claims = payload_of(token);
    assert!(
        claims["realm_access"]["roles"]
            .as_array()
            .unwrap()
            .contains(&Value::from("PLATFORM_ADMIN"))
    );
    assert!(
        claims["groups"]
            .as_array()
            .unwrap()
            .contains(&Value::from("/acme/gestor"))
    );
    assert!(claims["organization"].to_string().contains("acme"));

    let log = stack.log("a");
    assert!(
        log.contains(&format!("issuer={}/realms/t", stack.url())),
        "{log}"
    );
    assert!(
        log.contains(&format!("admin={}/admin/master/console/#/t", stack.url())),
        "{log}"
    );
    let file = std::fs::read_to_string(
        stack
            .state_dir()
            .join(format!("compose/{}.json", stack.project("a"))),
    )
    .unwrap();
    let project: Value = serde_json::from_str(&file).unwrap();
    assert_eq!(
        project["services"]["kc"]["ports"],
        serde_json::json!([
            format!("127.0.0.1:{}:8080", stack.port),
            format!("127.0.0.1:{}:9000", stack.management_port),
        ])
    );
    let out = stack.coxia(&["up", "a", "--json"]);
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert!(
        doc.to_string().contains("users: usr/dev-pass-1"),
        "{}",
        String::from_utf8_lossy(&out.stdout)
    );
}

#[test]
#[ignore]
fn apply_twice_changes_nothing() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", FULL_REALM));
    stack.up_ok("a");
    let before = stack.user_id("a", "t", "usr");
    stack.up_ok("a");

    assert_eq!(stack.user_id("a", "t", "usr"), before);
    let groups = stack.admin_get("a", "/t/groups?search=acme&exact=true");
    assert_eq!(groups.as_array().unwrap().len(), 1);
    let children = stack.admin_get(
        "a",
        &format!("/t/groups/{}/children", groups[0]["id"].as_str().unwrap()),
    );
    assert_eq!(children.as_array().unwrap().len(), 1);
    let scope = stack
        .admin_get("a", "/t/client-scopes")
        .as_array()
        .unwrap()
        .iter()
        .find(|scope| scope["name"] == "groups")
        .cloned()
        .unwrap();
    let mappers = stack.admin_get(
        "a",
        &format!(
            "/t/client-scopes/{}/protocol-mappers/models",
            scope["id"].as_str().unwrap()
        ),
    );
    assert_eq!(mappers.as_array().unwrap().len(), 1);
    let orgs = stack.admin_get("a", "/t/organizations?search=acme&exact=true");
    assert_eq!(orgs.as_array().unwrap().len(), 1);
    assert_eq!(orgs[0]["domains"].as_array().unwrap().len(), 1);
    let client = stack.admin_get("a", "/t/clients?clientId=c");
    let defaults = stack.admin_get(
        "a",
        &format!(
            "/t/clients/{}/default-client-scopes",
            client[0]["id"].as_str().unwrap()
        ),
    );
    let named = |name: &str| {
        defaults
            .as_array()
            .unwrap()
            .iter()
            .filter(|scope| scope["name"] == name)
            .count()
    };
    assert_eq!(named("groups"), 1);
    let members = stack.admin_get(
        "a",
        &format!(
            "/t/organizations/{}/members",
            orgs[0]["id"].as_str().unwrap()
        ),
    );
    assert_eq!(members.as_array().unwrap().len(), 1);
}

#[test]
#[ignore]
fn password_is_reset_to_declared() {
    let stack = Stack::new(&["a"]);
    let realm = |password: &str| {
        format!(
            r#"realm = "t", clients = {{ {{ id = "c", direct_access = true }} }},
  users = {{ {{ name = "usr", password = "{password}" }} }},"#
        )
    };
    stack.config(&stack.env_block("a", &realm("first-pass")));
    stack.up_ok("a");
    let grant = |password: &str| stack.password_grant("t", "c", "usr", password, "openid");
    assert!(grant("first-pass")["access_token"].is_string());

    stack.config(&stack.env_block("a", &realm("second-pass")));
    stack.up_ok("a");
    assert!(grant("second-pass")["access_token"].is_string());
    assert!(!grant("first-pass")["access_token"].is_string());
}

#[test]
#[ignore]
fn customize_runs_with_admin_client() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t",
  customize = function(kc)
    local made = kc.post("/roles", { name = "x" })
    assert(made.status == 201 or made.status == 409, "unexpected status " .. made.status)
    assert(kc.get("/roles/x").json.name == "x")
  end,"#,
    ));
    stack.up_ok("a");
    stack.up_ok("a");
    assert_eq!(stack.admin_get("a", "/t/roles/x")["name"], "x");
}

#[test]
#[ignore]
fn use_reuses_owner_realm() {
    let stack = Stack::new(&["a", "b"]);
    let a = stack.env_block("a", r#"realm = "shared""#);
    let b = stack
        .env_block("b", r#"use = "a""#)
        .replace(r#"requires = { "kc" }"#, r#"requires = { "a", "kc" }"#);
    stack.config(&format!("{a}\n{b}"));
    stack.up_ok("a");
    stack.up_ok("b");

    let expected = format!("issuer={}/realms/shared", stack.url());
    assert!(stack.log("a").contains(&expected));
    assert!(stack.log("b").contains(&expected));
}

#[test]
#[ignore]
fn invalid_contributions_name_the_key() {
    let stack = Stack::new(&["a"]);
    let cases = [
        (r#"roles = { "r" }"#, "`realm` or `use`"),
        (
            r#"realm = "t", groups = { { name = "a/b" } }"#,
            "groups[1].name",
        ),
        (
            r#"realm = "t", groups = { { name = "a", children = { { name = "" } } } }"#,
            "groups[1].children[1].name",
        ),
    ];
    for (contribution, key) in cases {
        stack.config(&stack.env_block("a", contribution));
        let out = stack.up("a");
        assert_eq!(out.status.code(), Some(1), "{contribution}");
        let text = stderr(&out);
        assert!(text.contains(key), "{key}: {text}");
        assert!(!text.contains("stack traceback"), "{key}: {text}");
    }
}

#[test]
#[ignore]
fn unknown_references_name_the_key_and_the_status() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", clients = { { id = "c", default_scopes = { "nope" } } },"#,
    ));
    let out = stack.up("a");
    assert_eq!(out.status.code(), Some(1));
    let text = stderr(&out);
    assert!(text.contains("clients[c].default_scopes"), "{text}");
    assert!(text.contains("`nope`"), "{text}");

    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", users = { { name = "usr", password = "p", roles = { "ghost" } } },"#,
    ));
    let out = stack.up("a");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("users[usr].roles"),
        "{}",
        stderr(&out)
    );
}

#[test]
#[ignore]
fn a_refused_admin_password_tells_how_to_reset() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", r#"realm = "t""#));
    stack.up_ok("a");

    let store = stack.state_dir().join("plugins/keycloak.json");
    let mut doc: Value = serde_json::from_str(&std::fs::read_to_string(&store).unwrap()).unwrap();
    let key = format!("admin:{}", stack.project("a"));
    doc[&key] = Value::from("not-the-bootstrap-password");
    std::fs::write(&store, doc.to_string()).unwrap();

    let out = stack.up("a");
    assert_eq!(out.status.code(), Some(1));
    let text = stderr(&out);
    let volume = format!("docker volume rm {}_kc-data", stack.project("a"));
    assert!(text.contains(&volume), "{text}");
    assert!(text.contains("coxia down"), "{text}");
    assert!(!text.contains("not-the-bootstrap-password"), "{text}");
}

#[test]
#[ignore]
fn organizations_turn_on_in_an_existing_realm_and_grow_their_domains() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", r#"realm = "t""#));
    stack.up_ok("a");
    assert_ne!(
        stack.admin_get("a", "/t")["organizationsEnabled"],
        Value::Bool(true)
    );

    let with_domains = |domains: &str| {
        format!(
            r#"realm = "t", organizations = {{ {{ name = "acme", domains = {{ {domains} }} }} }},"#
        )
    };
    stack.config(&stack.env_block("a", &with_domains(r#""a.test""#)));
    stack.up_ok("a");
    assert_eq!(
        stack.admin_get("a", "/t")["organizationsEnabled"],
        Value::Bool(true)
    );

    stack.config(&stack.env_block("a", &with_domains(r#""a.test", "b.test""#)));
    stack.up_ok("a");
    let orgs = stack.admin_get("a", "/t/organizations?search=acme&exact=true");
    assert_eq!(orgs.as_array().unwrap().len(), 1);
    assert_eq!(orgs[0]["domains"].as_array().unwrap().len(), 2);
}
