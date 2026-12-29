mod common;

use std::io::{BufRead, Read, Write};
use std::net::TcpListener;
use std::process::{Command, Output, Stdio};

use base64::Engine;
use common::Sandbox;
use serde_json::Value;

const USER_PASSWORD: &str = "dev-pass-1";
const PKCE_CHALLENGE: &str = "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM";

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

fn free_ports() -> (u16, u16) {
    let first = TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    let second = TcpListener::bind("127.0.0.1:0").expect("bind a free port");
    (
        first.local_addr().unwrap().port(),
        second.local_addr().unwrap().port(),
    )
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

fn organizations_in(claims: &Value) -> Vec<String> {
    match &claims["organization"] {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item.as_str().map(String::from))
            .collect(),
        Value::Object(map) => map.keys().cloned().collect(),
        Value::Null => Vec::new(),
        other => panic!("unexpected organization claim: {other}"),
    }
}

fn role_names(value: &Value) -> Vec<String> {
    match value {
        Value::Array(items) => items
            .iter()
            .filter_map(|item| item["name"].as_str().map(String::from))
            .collect(),
        _ => Vec::new(),
    }
}

fn scopes_in(claims: &Value) -> Vec<String> {
    claims["scope"]
        .as_str()
        .unwrap_or_default()
        .split_whitespace()
        .map(String::from)
        .collect()
}

fn get_json(url: &str) -> Value {
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(async {
        let response = client().get(url).send().await.expect("get json");
        response.json().await.expect("a json body")
    })
}

fn smtp_greeting(port: u16) -> String {
    let stream = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect to smtp");
    let mut line = String::new();
    std::io::BufReader::new(stream)
        .read_line(&mut line)
        .expect("read the smtp greeting");
    line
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
        let (port, management_port) = free_ports();
        Stack {
            sandbox: Sandbox::new(),
            prefix: format!("coxia-test-{}", random_suffix()),
            port,
            management_port,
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
        self.service_config("", body);
    }

    fn shared_config(&self, body: &str) {
        self.service_config("shared = true, ", body);
    }

    fn service_config(&self, extra: &str, body: &str) {
        self.sandbox.write_config(&format!(
            r#"service "kc" {{ kind = "keycloak", {extra}port = {}, management_port = {} }}
{body}"#,
            self.port, self.management_port
        ));
    }

    fn config_dir(&self) -> std::path::PathBuf {
        self.sandbox.dir.path().join("config/coxia")
    }

    fn write_theme_jar(&self, name: &str, marker: &str) {
        std::fs::create_dir_all(self.config_dir()).expect("create config dir");
        let file = std::fs::File::create(self.config_dir().join(name)).expect("create jar");
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default();
        let entries = [
            (
                "theme/coxtest/login/theme.properties",
                "parent=keycloak.v2\n".to_string(),
            ),
            (
                "theme/coxtest/login/messages/messages_en.properties",
                format!("loginAccountTitle={marker}\n"),
            ),
        ];
        for (entry, content) in entries {
            writer.start_file(entry, options).expect("start jar entry");
            writer
                .write_all(content.as_bytes())
                .expect("write jar entry");
        }
        writer.finish().expect("finish jar");
    }

    fn login_page(&self, realm: &str) -> String {
        self.login_page_on(&self.url(), realm)
    }

    fn login_page_on(&self, server: &str, realm: &str) -> String {
        let base = format!("{server}/realms/{realm}");
        let mut url = reqwest::Url::parse(&format!("{base}/protocol/openid-connect/auth")).unwrap();
        url.query_pairs_mut().extend_pairs([
            ("client_id", "account-console"),
            ("response_type", "code"),
            ("scope", "openid"),
            ("redirect_uri", &format!("{base}/account/")),
            ("code_challenge", PKCE_CHALLENGE),
            ("code_challenge_method", "S256"),
        ]);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            client()
                .get(url)
                .send()
                .await
                .expect("login page request")
                .text()
                .await
                .expect("login page body")
        })
    }

    fn started_at(&self, env: &str) -> String {
        let project = self.project(env);
        let file = self.state_dir().join(format!("compose/{project}.json"));
        let ps = Command::new("docker")
            .args(["compose", "-p", &project, "-f"])
            .arg(file)
            .args(["ps", "-q", "kc"])
            .current_dir(self.sandbox.dir.path())
            .stderr(Stdio::null())
            .output()
            .expect("run docker compose ps");
        let id = String::from_utf8_lossy(&ps.stdout).trim().to_string();
        assert!(!id.is_empty(), "no kc container in {project}");
        let inspect = Command::new("docker")
            .args(["inspect", "--format", "{{.State.StartedAt}}", &id])
            .stderr(Stdio::null())
            .output()
            .expect("run docker inspect");
        String::from_utf8_lossy(&inspect.stdout).trim().to_string()
    }

    fn env_block(&self, env: &str, contribution: &str) -> String {
        format!(
            r#"env "{env}" {{
  requires = {{ "kc" }},
  kc = {{ {contribution} }},
  processes = {{ show = {{
    path = "{path}",
    run = "echo url=$URL issuer=$ISSUER admin=$ADMIN realm=$REALM; sleep 300",
    ready = {{ log = "realm=", timeout = 20 }},
    vars = function(s) return {{ URL = s.kc.url, ISSUER = s.kc.issuer_uri, ADMIN = s.kc.admin_url, REALM = s.kc.realm }} end,
  }} }},
}}"#,
            path = self.sandbox.dir.path().display()
        )
    }

    fn env_block_exporting(
        &self,
        env: &str,
        contribution: &str,
        fields: &[(&str, &str)],
    ) -> String {
        let echo = fields
            .iter()
            .map(|(key, _)| format!("{key}=${}", key.to_uppercase()))
            .collect::<Vec<_>>()
            .join(" ");
        let vars = fields
            .iter()
            .map(|(key, field)| format!("{} = s.kc.{field}", key.to_uppercase()))
            .collect::<Vec<_>>()
            .join(", ");
        let first = fields.first().map_or("x", |(key, _)| key);
        format!(
            r#"env "{env}" {{
  requires = {{ "kc" }},
  kc = {{ {contribution} }},
  processes = {{ show = {{
    path = "{path}",
    run = "echo {echo}; sleep 300",
    ready = {{ log = "{first}=", timeout = 20 }},
    vars = function(s) return {{ {vars} }} end,
  }} }},
}}"#,
            path = self.sandbox.dir.path().display()
        )
    }

    fn client_uuid(&self, env: &str, realm: &str, client_id: &str) -> String {
        let found = self.admin_get(env, &format!("/{realm}/clients?clientId={client_id}"));
        found[0]["id"].as_str().expect("a client id").to_string()
    }

    fn client_secret(&self, env: &str, realm: &str, client_id: &str) -> String {
        let uuid = self.client_uuid(env, realm, client_id);
        let secret = self.admin_get(env, &format!("/{realm}/clients/{uuid}/client-secret"));
        secret["value"]
            .as_str()
            .expect("a client secret")
            .to_string()
    }

    fn log(&self, env: &str) -> String {
        std::fs::read_to_string(self.state_dir().join(format!("logs/{env}/show.log")))
            .unwrap_or_default()
    }

    fn exported(&self, env: &str, key: &str) -> String {
        let log = self.log(env);
        let at = log.find(&format!("{key}=")).expect("an exported value");
        log[at + key.len() + 1..]
            .split_whitespace()
            .next()
            .unwrap_or_default()
            .to_string()
    }

    fn admin_put(&self, env: &str, path: &str, body: &Value) {
        let token = self.admin_token(env);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let status = rt.block_on(async {
            client()
                .put(format!("{}/admin/realms{path}", self.url()))
                .bearer_auth(token)
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .await
                .expect("admin request")
                .status()
        });
        assert!(status.is_success(), "PUT {path}: {status}");
    }

    fn admin_post(&self, env: &str, path: &str, body: &Value) {
        let token = self.admin_token(env);
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let status = rt.block_on(async {
            client()
                .post(format!("{}/admin/realms{path}", self.url()))
                .bearer_auth(token)
                .header("content-type", "application/json")
                .body(body.to_string())
                .send()
                .await
                .expect("admin request")
                .status()
        });
        assert!(status.is_success(), "POST {path}: {status}");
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

    fn status_with_token(&self, path: &str, token: &str) -> u16 {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            client()
                .get(format!("{}{path}", self.url()))
                .bearer_auth(token)
                .send()
                .await
                .expect("request with token")
                .status()
                .as_u16()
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
        let shared = format!("{}-shared", self.prefix);
        for project in self
            .envs
            .iter()
            .map(|env| self.project(env))
            .chain([shared])
        {
            let _ = Command::new("docker")
                .args(["compose", "-p", &project, "down", "-v"])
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
  }, {
    id = "worker",
    service_account = { roles = { "PLATFORM_ADMIN" }, client_roles = { app = { "reader" } } },
  }, { id = "app", roles = { "reader" } } },
  groups = { { name = "acme", children = { { name = "gestor" } } } },
  organizations = { { name = "acme", domains = { "acme.test" } } },
  users = { {
    name = "usr",
    password = "dev-pass-1",
    roles = { "PLATFORM_ADMIN" },
    client_roles = { app = { "reader" } },
    groups = { "/acme/gestor" },
    organizations = { "acme" },
  } },
"#;

#[test]
#[ignore]
fn declared_client_roles_reach_service_accounts_and_users() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t",
  roles = { "platform" },
  clients = {
    { id = "worker", service_account = {
      roles = { "platform" },
      client_roles = { app = { "reader" }, ["realm-management"] = { "view-users" } },
    } },
    { id = "app", roles = { "reader" } },
  },
  users = { { name = "usr", password = "dev-pass-1", client_roles = { app = { "reader" } } } },"#,
    ));
    stack.up_ok("a");

    let worker = stack.client_uuid("a", "t", "worker");
    let client = stack.admin_get("a", &format!("/t/clients/{worker}"));
    assert_eq!(client["publicClient"], false);
    assert_eq!(client["serviceAccountsEnabled"], true);
    let account = stack.admin_get("a", &format!("/t/clients/{worker}/service-account-user"));
    let mappings = stack.admin_get(
        "a",
        &format!("/t/users/{}/role-mappings", account["id"].as_str().unwrap()),
    );
    assert!(
        role_names(&mappings["realmMappings"]).contains(&"platform".to_string()),
        "{mappings}"
    );
    assert!(
        role_names(&mappings["clientMappings"]["app"]["mappings"]).contains(&"reader".to_string()),
        "{mappings}"
    );
    assert!(
        role_names(&mappings["clientMappings"]["realm-management"]["mappings"])
            .contains(&"view-users".to_string()),
        "{mappings}"
    );
    let user = stack.admin_get(
        "a",
        &format!("/t/users/{}/role-mappings", stack.user_id("a", "t", "usr")),
    );
    assert!(
        role_names(&user["clientMappings"]["app"]["mappings"]).contains(&"reader".to_string()),
        "{user}"
    );
}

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
    let organizations = organizations_in(&claims);
    assert!(
        organizations.contains(&"acme".to_string()),
        "{organizations:?}"
    );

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
    let app = stack.client_uuid("a", "t", "app");
    assert_eq!(
        role_names(&stack.admin_get("a", &format!("/t/clients/{app}/roles"))),
        ["reader"]
    );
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
    let fields = [
        ("url", "url"),
        ("realm", "realm"),
        ("issuer", "issuer_uri"),
        ("admin", "admin_url"),
        ("w", "secrets.w"),
    ];
    let a = stack.env_block_exporting(
        "a",
        r#"realm = "shared", clients = { { id = "w", service_account = {} } },"#,
        &fields,
    );
    let b = stack
        .env_block_exporting("b", r#"use = "a""#, &fields)
        .replace(r#"requires = { "kc" }"#, r#"requires = { "a", "kc" }"#);
    stack.config(&format!("{a}\n{b}"));
    stack.up_ok("a");
    stack.up_ok("b");

    for key in ["url", "realm", "issuer", "admin", "w"] {
        assert_eq!(stack.exported("a", key), stack.exported("b", key), "{key}");
    }
    assert_eq!(
        stack.exported("b", "issuer"),
        format!("{}/realms/shared", stack.url())
    );
    assert_eq!(stack.exported("b", "realm"), "shared");

    let out = stack.coxia(&["kc", "token", "--env", "b"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let claims = payload_of(String::from_utf8_lossy(&out.stdout).trim_end());
    assert_eq!(claims["azp"], "w");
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
        (r#"realm = "t", smtp = { port = 1025 }"#, "smtp.host"),
        (
            r#"realm = "t", smtp = { host = "mail", port = { 1025 } }"#,
            "smtp.port",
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

    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", clients = { { id = "w", service_account = { client_roles = { ghost = { "x" } } } } },"#,
    ));
    let out = stack.up("a");
    assert_eq!(out.status.code(), Some(1));
    let text = stderr(&out);
    assert!(
        text.contains("clients[w].service_account.client_roles[ghost]"),
        "{text}"
    );
    assert!(text.contains("`ghost`"), "{text}");

    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", users = { { name = "usr", password = "p", client_roles = { ["realm-management"] = { "nope" } } } },"#,
    ));
    let out = stack.up("a");
    assert_eq!(out.status.code(), Some(1));
    let text = stderr(&out);
    assert!(
        text.contains("users[usr].client_roles[realm-management]"),
        "{text}"
    );
    assert!(text.contains("`nope`"), "{text}");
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
    let project = stack.project("a");
    let steps = [
        "coxia down a".to_string(),
        format!("docker compose -p {project} rm -sf kc"),
        format!("docker volume rm {project}_kc-data"),
        "coxia up a".to_string(),
    ];
    for step in &steps {
        assert!(text.contains(step.as_str()), "{step}: {text}");
    }
    assert!(!text.contains("not-the-bootstrap-password"), "{text}");

    assert!(stack.coxia(&["down", "a"]).status.success());
    let removed = Command::new("docker")
        .args(["compose", "-p", &project, "rm", "-sf", "kc"])
        .current_dir(stack.sandbox.dir.path())
        .output()
        .unwrap();
    assert!(removed.status.success(), "{}", stderr(&removed));
    let volume = Command::new("docker")
        .args(["volume", "rm", &format!("{project}_kc-data")])
        .output()
        .unwrap();
    assert!(volume.status.success(), "{}", stderr(&volume));
    stack.up_ok("a");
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

#[test]
#[ignore]
fn uppercase_usernames_converge_twice() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", clients = { { id = "c", direct_access = true } },
  users = { { name = "Alice", password = "dev-pass-1" } },"#,
    ));
    stack.up_ok("a");
    let before = stack.user_id("a", "t", "alice");
    stack.up_ok("a");
    assert_eq!(stack.user_id("a", "t", "alice"), before);
    let grant = stack.password_grant("t", "c", "Alice", USER_PASSWORD, "openid");
    assert!(grant["access_token"].is_string());
    let out = stack.coxia(&["up", "a", "--json"]);
    assert!(String::from_utf8_lossy(&out.stdout).contains("users: Alice/dev-pass-1"));
}

#[test]
#[ignore]
fn empty_lists_are_sent_as_json_arrays() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t",
  clients = { { id = "c", redirect_uris = {}, web_origins = {} } },
  organizations = { { name = "acme" } },"#,
    ));
    stack.up_ok("a");
    stack.up_ok("a");
    let client = stack.admin_get("a", "/t/clients?clientId=c");
    assert_eq!(client[0]["redirectUris"], serde_json::json!([]));
    assert_eq!(client[0]["webOrigins"], serde_json::json!([]));
}

#[test]
#[ignore]
fn undeclared_client_fields_set_by_hand_survive_an_apply() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", r#"realm = "t", clients = { { id = "c" } },"#));
    stack.up_ok("a");
    let client = stack.admin_get("a", "/t/clients?clientId=c");
    let id = client[0]["id"].as_str().unwrap().to_string();
    let mut edited = client[0].clone();
    edited["publicClient"] = Value::Bool(false);
    edited["directAccessGrantsEnabled"] = Value::Bool(true);
    edited["webOrigins"] = serde_json::json!(["http://hand.test"]);
    stack.admin_put("a", &format!("/t/clients/{id}"), &edited);

    stack.up_ok("a");
    let after = stack.admin_get("a", &format!("/t/clients/{id}"));
    assert_eq!(after["publicClient"], Value::Bool(false));
    assert_eq!(after["directAccessGrantsEnabled"], Value::Bool(true));
    assert_eq!(after["webOrigins"], serde_json::json!(["http://hand.test"]));
}

#[test]
#[ignore]
fn keycloak_errors_carry_the_declaration_path_and_field() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", users = { { name = "ab", password = "dev-pass-1" } },"#,
    ));
    let out = stack.up("a");
    assert_eq!(out.status.code(), Some(1));
    let text = stderr(&out);
    assert!(
        text.contains("users[ab].username: error-invalid-length (3..255)"),
        "{text}"
    );

    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", organizations = { { name = "Big Corp", alias = "bad alias!" } },"#,
    ));
    let out = stack.up("a");
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("organizations[Big Corp].alias"),
        "{}",
        stderr(&out)
    );
}

#[test]
#[ignore]
fn organization_alias_defaults_to_a_slug_of_the_name() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", organizations = { { name = "Big Corp & Sons" } },"#,
    ));
    stack.up_ok("a");
    stack.up_ok("a");
    let orgs = stack.admin_get("a", "/t/organizations?search=Big&exact=false");
    assert_eq!(orgs.as_array().unwrap().len(), 1);
    assert_eq!(orgs[0]["alias"], "big-corp-sons");
}

#[test]
fn nested_group_children_are_validated_before_anything_starts() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", groups = { { name = "a", children = { { name = "b", children = { { name = "c", rolse = { "x" } } } } } } },"#,
    ));
    let out = stack.up("a");
    assert_eq!(out.status.code(), Some(2), "{}", stderr(&out));
    assert!(stderr(&out).contains("rolse"), "{}", stderr(&out));
}

const TOKEN_REALM: &str = r#"
  realm = "t",
  clients = { { id = "c", direct_access = true } },
  users = { { name = "admin", password = "dev-pass-1" } },
"#;

#[test]
#[ignore]
fn client_secrets_are_kept_applied_and_exported() {
    let stack = Stack::new(&["a"]);
    let write = |secret: &str| {
        let contribution = format!(
            r#"realm = "t",
  clients = {{
    {{ id = "api", public = false, direct_access = true{secret} }},
    {{ id = "job", public = false }},
  }},
  users = {{ {{ name = "usr", password = "dev-pass-1" }} }},"#
        );
        stack.config(&stack.env_block_exporting(
            "a",
            &contribution,
            &[("api", "secrets.api"), ("job", "secrets.job")],
        ));
    };
    write(r#", secret = "declared-secret""#);
    stack.up_ok("a");

    assert_eq!(stack.exported("a", "api"), "declared-secret");
    let job = stack.exported("a", "job");
    assert_eq!(job.len(), 32, "{job}");
    assert!(job.chars().all(|c| c.is_ascii_hexdigit()), "{job}");
    assert_eq!(stack.client_secret("a", "t", "api"), "declared-secret");
    assert_eq!(stack.client_secret("a", "t", "job"), job);
    let token = stack.coxia(&["kc", "token", "usr", "--env", "a"]);
    assert!(token.status.success(), "{}", stderr(&token));
    let again = stack.coxia(&["up", "a", "--json"]);
    assert!(again.status.success(), "{}", stderr(&again));
    let printed = format!(
        "{}{}",
        String::from_utf8_lossy(&again.stdout),
        stderr(&again)
    );
    assert!(!printed.contains("declared-secret"), "{printed}");
    assert!(!printed.contains(&job), "{printed}");

    let uuid = stack.client_uuid("a", "t", "job");
    stack.admin_post(
        "a",
        &format!("/t/clients/{uuid}/client-secret"),
        &serde_json::json!({}),
    );
    assert_ne!(stack.client_secret("a", "t", "job"), job);
    stack.up_ok("a");
    assert_eq!(stack.client_secret("a", "t", "job"), job);

    write(r#", secret = "declared-secret-2""#);
    stack.up_ok("a");
    assert_eq!(stack.client_secret("a", "t", "api"), "declared-secret-2");
    write("");
    stack.up_ok("a");
    assert_eq!(stack.client_secret("a", "t", "api"), "declared-secret-2");

    let reset = stack.coxia(&["reset", "a", "--yes"]);
    assert!(reset.status.success(), "{}", stderr(&reset));
    assert_eq!(stack.client_secret("a", "t", "job"), job);
    assert_eq!(stack.client_secret("a", "t", "api"), "declared-secret-2");
}

#[test]
#[ignore]
fn token_is_issued_for_the_realm() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", TOKEN_REALM));
    stack.up_ok("a");

    let out = stack.coxia(&["kc", "token", "admin", "--env", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let printed = String::from_utf8_lossy(&out.stdout).into_owned();
    assert_eq!(printed.trim_end().lines().count(), 1, "one line");
    let claims = payload_of(printed.trim_end());
    assert_eq!(
        claims["iss"].as_str().unwrap(),
        stack.exported("a", "issuer")
    );
}

#[test]
#[ignore]
fn token_json_wraps_the_response() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", TOKEN_REALM));
    stack.up_ok("a");

    let out = stack.coxia(&["kc", "token", "admin", "--json", "--env", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["version"], 1);
    assert!(doc["token"]["access_token"].is_string(), "{doc}");
    assert!(doc["token"]["expires_in"].is_number(), "{doc}");
}

const ORG_TOKEN_REALM: &str = r#"
  realm = "t",
  clients = { {
    id = "c",
    direct_access = true,
    optional_scopes = { "organization" },
    token_params = { scope = "openid organization:*" },
  } },
  organizations = { { name = "acme", domains = { "acme.test" } } },
  users = { { name = "usr", password = "dev-pass-1", organizations = { "acme" } } },
"#;

fn token_claims(stack: &Stack, flags: &[&str]) -> Value {
    let args = [&["kc", "token", "usr", "--env", "a"][..], flags].concat();
    let out = stack.coxia(&args);
    assert!(out.status.success(), "{flags:?}: {}", stderr(&out));
    payload_of(String::from_utf8_lossy(&out.stdout).trim_end())
}

#[test]
#[ignore]
fn token_params_go_into_the_request_and_param_flags_override_them() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block("a", ORG_TOKEN_REALM));
    stack.up_ok("a");

    let configured = token_claims(&stack, &[]);
    assert!(
        scopes_in(&configured).contains(&"organization:*".to_string()),
        "{configured}"
    );
    assert_eq!(organizations_in(&configured), vec!["acme".to_string()]);

    let replaced = token_claims(&stack, &["--param", "scope=openid"]);
    assert!(
        scopes_in(&replaced).contains(&"openid".to_string()),
        "{replaced}"
    );
    assert!(organizations_in(&replaced).is_empty(), "{replaced}");

    let removed = token_claims(&stack, &["--param", "scope="]);
    assert!(
        !scopes_in(&removed).contains(&"openid".to_string()),
        "{removed}"
    );
}

#[test]
#[ignore]
fn keycloak_reset_recreates_the_realm() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", clients = { { id = "c", direct_access = true } },
  users = { { name = "usr", password = "dev-pass-1" } },"#,
    ));
    stack.up_ok("a");
    stack.admin_post(
        "a",
        "/t/users",
        &serde_json::json!({ "username": "stray", "enabled": true }),
    );
    assert!(
        !stack
            .admin_get("a", "/t/users?username=stray&exact=true")
            .as_array()
            .unwrap()
            .is_empty()
    );

    let out = stack.coxia(&["reset", "a", "--yes"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(
        stack
            .admin_get("a", "/t/users?username=stray&exact=true")
            .as_array()
            .unwrap()
            .is_empty()
    );
    let grant = stack.password_grant("t", "c", "usr", USER_PASSWORD, "openid");
    assert!(grant["access_token"].is_string(), "{grant}");
}

const THEMED_REALM: &str = r#"realm = "t", themes = { { jar = "theme.jar" } }"#;

#[test]
#[ignore]
fn theme_is_installed_and_shown_on_the_login_page() {
    let stack = Stack::new(&["a"]);
    stack.write_theme_jar("theme.jar", "COXIA-MARKER-1");
    stack.config(&stack.env_block("a", THEMED_REALM));
    let out = stack.up("a");
    assert!(out.status.success(), "coxia up a: {}", stderr(&out));

    let page = stack.login_page("t");
    assert!(page.contains("COXIA-MARKER-1"), "{page}");
    assert_eq!(stack.admin_get("a", "/t")["loginTheme"], "coxtest");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        stdout.contains(&format!("login: {}/realms/t/account", stack.url())),
        "{stdout}"
    );
}

#[test]
#[ignore]
fn changed_theme_shows_after_up_without_restart() {
    let stack = Stack::new(&["a"]);
    stack.write_theme_jar("theme.jar", "COXIA-MARKER-1");
    stack.config(&stack.env_block("a", THEMED_REALM));
    stack.up_ok("a");
    let started = stack.started_at("a");

    stack.write_theme_jar("theme.jar", "COXIA-MARKER-2");
    stack.up_ok("a");

    let page = stack.login_page("t");
    assert!(page.contains("COXIA-MARKER-2"), "{page}");
    assert_eq!(stack.started_at("a"), started);
}

#[test]
#[ignore]
fn unknown_login_theme_is_refused() {
    let stack = Stack::new(&["a"]);
    stack.write_theme_jar("theme.jar", "COXIA-MARKER-1");
    stack.config(&stack.env_block("a", THEMED_REALM));
    stack.up_ok("a");

    stack.config(&stack.env_block("a", &format!(r#"{THEMED_REALM}, login_theme = "nope""#)));
    let out = stack.up("a");

    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(stderr(&out).contains("nope"), "{}", stderr(&out));
    assert_eq!(stack.admin_get("a", "/t")["loginTheme"], "coxtest");
}

#[test]
#[ignore]
fn same_theme_name_from_a_running_env_conflicts() {
    let stack = Stack::new(&["a", "b"]);
    stack.write_theme_jar("a.jar", "COXIA-MARKER-A");
    stack.write_theme_jar("b.jar", "COXIA-MARKER-B");
    let a = stack.env_block("a", r#"realm = "ta", themes = { { jar = "a.jar" } }"#);
    let b = stack.env_block("b", r#"realm = "tb", themes = { { jar = "b.jar" } }"#);
    stack.shared_config(&format!("{a}\n{b}"));
    stack.up_ok("a");

    let out = stack.up("b");
    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = stderr(&out);
    let jar = stack.config_dir().join("a.jar");
    assert!(
        text.contains(&format!(
            "theme coxtest is installed by running env a from {}; give one of them another themeName",
            jar.display()
        )),
        "{text}"
    );

    let down = stack.coxia(&["down", "a"]);
    assert!(down.status.success(), "coxia down a: {}", stderr(&down));
    stack.up_ok("b");
    let page = stack.login_page("tb");
    assert!(page.contains("COXIA-MARKER-B"), "{page}");
}

#[test]
#[ignore]
fn build_failure_shows_output() {
    let stack = Stack::new(&["a"]);
    stack.write_theme_jar("theme.jar", "COXIA-MARKER-1");
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", themes = { { jar = "theme.jar", build = "echo boom >&2; echo after-boom; exit 3" } }"#,
    ));
    let out = stack.up("a");

    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    assert!(
        stderr(&out).contains("boom\nafter-boom"),
        "{}",
        stderr(&out)
    );
}

#[test]
#[ignore]
fn same_theme_name_in_two_jars_of_one_env_is_refused() {
    let stack = Stack::new(&["a"]);
    stack.write_theme_jar("a.jar", "COXIA-MARKER-A");
    stack.write_theme_jar("b.jar", "COXIA-MARKER-B");
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t", themes = { { jar = "a.jar" }, { jar = "b.jar" } }"#,
    ));
    let out = stack.up("a");

    assert_eq!(out.status.code(), Some(1), "{}", stderr(&out));
    let text = stderr(&out);
    let dir = stack.config_dir();
    for needle in [
        "theme coxtest".to_string(),
        dir.join("a.jar").display().to_string(),
        dir.join("b.jar").display().to_string(),
    ] {
        assert!(text.contains(&needle), "{needle}: {text}");
    }
}

#[test]
#[ignore]
fn same_theme_name_on_another_keycloak_service_does_not_conflict() {
    let stack = Stack::new(&["a", "b"]);
    let (port, management_port) = free_ports();
    stack.write_theme_jar("a.jar", "COXIA-MARKER-A");
    stack.write_theme_jar("b.jar", "COXIA-MARKER-B");
    let a = stack.env_block("a", r#"realm = "ta", themes = { { jar = "a.jar" } }"#);
    let b = stack
        .env_block("b", r#"realm = "tb", themes = { { jar = "b.jar" } }"#)
        .replace(r#"requires = { "kc" }"#, r#"requires = { "kc2" }"#)
        .replace("  kc = {", "  kc2 = {")
        .replace("s.kc.", "s.kc2.");
    stack.shared_config(&format!(
        r#"service "kc2" {{ kind = "keycloak", shared = true, port = {port}, management_port = {management_port} }}
{a}
{b}"#
    ));
    stack.up_ok("a");
    stack.up_ok("b");

    let page = stack.login_page_on(&format!("http://localhost:{port}"), "tb");
    assert!(page.contains("COXIA-MARKER-B"), "{page}");
    assert!(stack.login_page("ta").contains("COXIA-MARKER-A"));
}

#[test]
#[ignore]
fn service_account_tokens_carry_their_roles_and_reach_the_admin_api() {
    let stack = Stack::new(&["a"]);
    stack.config(&stack.env_block(
        "a",
        r#"realm = "t",
  clients = { { id = "worker", default_scopes = { "kc-admin-api" }, service_account = {
    client_roles = { ["realm-management"] = { "view-users" } },
  } } },"#,
    ));
    stack.up_ok("a");

    let out = stack.coxia(&["kc", "token", "--env", "a"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let token = String::from_utf8_lossy(&out.stdout).trim_end().to_string();
    let claims = payload_of(&token);
    assert!(
        claims["resource_access"]["realm-management"]["roles"]
            .as_array()
            .unwrap()
            .contains(&Value::from("view-users")),
        "{claims}"
    );
    assert!(
        !scopes_in(&claims).contains(&"openid".to_string()),
        "{claims}"
    );
    assert_eq!(
        stack.status_with_token("/admin/realms/t/users", &token),
        200
    );

    let scoped = stack.coxia(&["kc", "token", "--env", "a", "--param", "scope=openid"]);
    assert!(scoped.status.success(), "{}", stderr(&scoped));
    let claims = payload_of(String::from_utf8_lossy(&scoped.stdout).trim_end());
    assert!(
        scopes_in(&claims).contains(&"openid".to_string()),
        "{claims}"
    );
}

#[test]
#[ignore]
fn realm_mail_reaches_the_mailpit_service() {
    let stack = Stack::new(&["a"]);
    let (web, smtp) = free_ports();
    let config = |mail_server: &str| {
        stack.config(&format!(
            r#"service "mail" {{ kind = "mailpit", port = {web}, smtp_port = {smtp} }}
env "a" {{
  requires = {{ "kc", "mail" }},
  kc = {{
    realm = "t",
    {mail_server}
    users = {{ {{ name = "usr", password = "{USER_PASSWORD}", email = "usr@acme.test" }} }},
  }},
  processes = {{ show = {{
    path = "{path}",
    run = "echo mail=$MAIL_URL smtp=$SMTP; sleep 300",
    ready = {{ log = "smtp=", timeout = 20 }},
    vars = function(s) return {{ MAIL_URL = s.mail.url, SMTP = s.mail.smtp_host .. ":" .. s.mail.smtp_port }} end,
  }} }},
}}"#,
            path = stack.sandbox.dir.path().display()
        ))
    };
    config("");
    stack.up_ok("a");
    config(r#"smtp = { host = "mail", port = 1025, fromDisplayName = "Dev" },"#);
    let out = stack.up("a");
    assert!(out.status.success(), "{}", stderr(&out));
    let inbox = format!("http://localhost:{web}");
    let report = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(report.contains(&format!("mail: {inbox}")), "{report}");
    assert_eq!(stack.exported("a", "mail"), inbox);
    assert_eq!(stack.exported("a", "smtp"), format!("localhost:{smtp}"));

    let user = stack.user_id("a", "t", "usr");
    stack.admin_put(
        "a",
        &format!("/t/users/{user}/execute-actions-email"),
        &serde_json::json!(["UPDATE_PASSWORD"]),
    );
    let messages = get_json(&format!("{inbox}/api/v1/messages"));
    assert_eq!(messages["total"], 1, "{messages}");
    let message = &messages["messages"][0];
    assert_eq!(message["To"][0]["Address"], "usr@acme.test");
    assert_eq!(message["From"]["Address"], "keycloak@example.com");
    assert_eq!(message["From"]["Name"], "Dev");

    let greeting = smtp_greeting(smtp);
    assert!(greeting.starts_with("220 "), "{greeting}");
}
