mod common;

use std::path::{Path, PathBuf};

use common::Sandbox;
use coxia::app::{App, UntrustedMode};
use coxia::error::Error;
use coxia::paths::Paths;

struct Repo {
    sandbox: Sandbox,
    dir: PathBuf,
}

fn repo(lua: &str) -> Repo {
    let sandbox = Sandbox::new();
    let dir = sandbox.dir.path().join("repo");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join(".coxia.lua"), lua).unwrap();
    Repo { sandbox, dir }
}

impl Repo {
    fn file(&self) -> PathBuf {
        self.dir.join(".coxia.lua")
    }

    fn load(&self, mode: UntrustedMode) -> Result<App, Error> {
        let root = self.sandbox.dir.path().to_path_buf();
        let paths = Paths::from_vars(|key| match key {
            "HOME" => Some(root.display().to_string()),
            "XDG_CONFIG_HOME" => Some(root.join("config").display().to_string()),
            "XDG_STATE_HOME" => Some(root.join("state").display().to_string()),
            _ => None,
        })
        .unwrap();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(App::load_with(paths, self.dir.clone(), mode))
    }

    fn run(&self, args: &[&str]) -> std::process::Output {
        self.sandbox.coxia_in(&self.dir, args)
    }

    fn allow(&self, path: &Path) {
        let out = self.run(&["allow", path.to_str().unwrap()]);
        assert!(out.status.success(), "{out:?}");
    }
}

const REPO_LUA: &str = r#"env "repo-env" { processes = {} }"#;

#[test]
fn skip_mode_records_untrusted_repo_file() {
    let repo = repo(REPO_LUA);
    let app = repo.load(UntrustedMode::Skip).unwrap();
    assert_eq!(app.skipped, vec![repo.file().canonicalize().unwrap()]);
    assert!(app.config.envs.is_empty());
}

#[test]
fn refuse_mode_fails_with_allow_hint() {
    let repo = repo(REPO_LUA);
    let err = repo.load(UntrustedMode::Refuse).err().unwrap();
    assert_eq!(err.exit_code(), 2);
    assert!(err.to_string().contains("coxia allow"), "{err}");
}

#[test]
fn allowed_file_is_loaded() {
    let repo = repo(REPO_LUA);
    repo.allow(&repo.file());
    let app = repo.load(UntrustedMode::Refuse).unwrap();
    assert!(app.skipped.is_empty());
    assert!(app.config.envs.contains_key("repo-env"));
}

#[test]
fn allow_without_argument_uses_the_repo_file_and_prints_json() {
    let repo = repo(REPO_LUA);
    let out = repo.run(&["allow", "--json"]);
    assert!(out.status.success());
    let doc: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(doc["version"], 1);
    assert_eq!(doc["trusted"], true);
    assert_eq!(
        doc["path"],
        repo.file().canonicalize().unwrap().to_str().unwrap()
    );
    assert!(repo.load(UntrustedMode::Refuse).is_ok());
}

#[test]
fn allow_outside_a_repository_exits_2() {
    let sandbox = Sandbox::new();
    let out = sandbox.coxia(&["allow"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains(".coxia.lua"));
}

#[test]
fn allow_of_a_missing_file_exits_2_naming_it() {
    let repo = repo(REPO_LUA);
    let missing = repo.dir.join("gone.lua");
    let out = repo.run(&["allow", missing.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(2), "{out:?}");
    let message = String::from_utf8_lossy(&out.stderr);
    assert!(message.contains(missing.to_str().unwrap()), "{message}");
    assert!(message.contains("does not exist"), "{message}");
}

#[test]
fn editing_an_allowed_file_needs_a_new_allow() {
    let repo = repo(REPO_LUA);
    repo.allow(&repo.file());
    std::fs::write(repo.file(), r#"env "other" { processes = {} }"#).unwrap();
    let err = repo.load(UntrustedMode::Refuse).err().unwrap();
    assert!(matches!(err, Error::Trust(_)));
    repo.allow(&repo.file());
    let app = repo.load(UntrustedMode::Refuse).unwrap();
    assert!(app.config.envs.contains_key("other"));
}

#[test]
fn deny_removes_trust() {
    let repo = repo(REPO_LUA);
    repo.allow(&repo.file());
    let out = repo.run(&["deny"]);
    assert!(out.status.success());
    assert_eq!(repo.load(UntrustedMode::Skip).unwrap().skipped.len(), 1);
}

#[test]
fn included_repo_files_need_trust_too() {
    let repo = repo(REPO_LUA);
    let other = repo.sandbox.dir.path().join("other");
    std::fs::create_dir_all(&other).unwrap();
    std::fs::write(
        other.join(".coxia.lua"),
        r#"env "included" { processes = {} }"#,
    )
    .unwrap();
    let central = repo.sandbox.dir.path().join("config/coxia");
    std::fs::create_dir_all(&central).unwrap();
    std::fs::write(
        central.join("init.lua"),
        format!(r#"include {{ "{}" }}"#, other.display()),
    )
    .unwrap();

    let app = repo.load(UntrustedMode::Skip).unwrap();
    assert_eq!(app.skipped.len(), 2);

    repo.allow(&other.join(".coxia.lua"));
    repo.allow(&repo.file());
    let app = repo.load(UntrustedMode::Refuse).unwrap();
    assert!(app.config.envs.contains_key("included"));
    assert!(app.config.envs.contains_key("repo-env"));
}

#[test]
fn unreadable_central_config_is_an_error_naming_the_file() {
    let repo = repo("");
    let central = repo.sandbox.dir.path().join("config/coxia/init.lua");
    std::fs::create_dir_all(&central).unwrap();
    let err = repo.load(UntrustedMode::Skip).err().unwrap();
    assert!(matches!(err, Error::Config(_)));
    assert!(err.to_string().contains("init.lua"), "{err}");
}

#[test]
fn central_config_needs_no_allow() {
    let repo = repo("");
    let central = repo.sandbox.dir.path().join("config/coxia");
    std::fs::create_dir_all(&central).unwrap();
    std::fs::write(
        central.join("init.lua"),
        r#"env "central" { processes = {} }"#,
    )
    .unwrap();
    std::fs::remove_file(repo.file()).unwrap();
    let app = repo.load(UntrustedMode::Refuse).unwrap();
    assert!(app.config.envs.contains_key("central"));
}
