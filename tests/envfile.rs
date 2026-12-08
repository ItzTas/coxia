mod common;

use std::path::Path;
use std::process::Command;

use common::Sandbox;

fn git(dir: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .status()
        .unwrap();
    assert!(status.success());
}

fn trust(sandbox: &Sandbox, file: &Path) {
    let out = sandbox.coxia(&["allow", file.to_str().unwrap()]);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn exclude_adds_the_repo_file_and_env_files_once() {
    let sandbox = Sandbox::new();
    let repo = sandbox.dir.path().join("repo");
    std::fs::create_dir_all(repo.join("api")).unwrap();
    git(&repo, &["init", "-q"]);
    let repo = repo.canonicalize().unwrap();
    let config = repo.join(".coxia.lua");
    std::fs::write(
        &config,
        r#"
        env "dev" {
          processes = { api = { path = "api", run = "true", env_file = ".env" } },
        }
        "#,
    )
    .unwrap();
    trust(&sandbox, &config);

    let first = sandbox.coxia_in(&repo, &["exclude", "--json"]);
    assert!(
        first.status.success(),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&first.stdout).unwrap();
    assert_eq!(
        json,
        serde_json::json!({ "version": 1, "added": [".coxia.lua", "api/.env"] })
    );

    let second = sandbox.coxia_in(&repo, &["exclude", "--json"]);
    let json: serde_json::Value = serde_json::from_slice(&second.stdout).unwrap();
    assert_eq!(json, serde_json::json!({ "version": 1, "added": [] }));
}

#[test]
fn exclude_outside_a_repository_exits_with_2() {
    let sandbox = Sandbox::new();
    let out = sandbox.coxia(&["exclude"]);
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("git repository"));
}
