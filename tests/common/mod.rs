#![allow(dead_code)]

use std::path::Path;
use std::process::{Command, Output};

use tempfile::TempDir;

pub struct Sandbox {
    pub dir: TempDir,
}

impl Sandbox {
    pub fn new() -> Sandbox {
        Sandbox {
            dir: TempDir::new().expect("create sandbox"),
        }
    }

    pub fn write_config(&self, lua: &str) {
        let dir = self.dir.path().join("config").join("coxia");
        std::fs::create_dir_all(&dir).expect("create config dir");
        std::fs::write(dir.join("init.lua"), lua).expect("write config");
    }

    pub fn coxia(&self, args: &[&str]) -> Output {
        self.coxia_in(self.dir.path(), args)
    }

    pub fn coxia_in(&self, cwd: &Path, args: &[&str]) -> Output {
        self.coxia_command(cwd, args).output().expect("run coxia")
    }

    pub fn coxia_command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_coxia"));
        command
            .args(args)
            .current_dir(cwd)
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env("XDG_STATE_HOME", self.dir.path().join("state"));
        command
    }
}

pub fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    for var in [
        "GIT_DIR",
        "GIT_WORK_TREE",
        "GIT_INDEX_FILE",
        "GIT_COMMON_DIR",
        "GIT_PREFIX",
    ] {
        command.env_remove(var);
    }
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .arg("-C")
        .arg(dir);
    command
}

pub fn git(dir: &Path, args: &[&str]) {
    let status = git_command(dir)
        .args([
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args)
        .stdout(std::process::Stdio::null())
        .status()
        .expect("run git");
    assert!(status.success(), "git {args:?}");
}
