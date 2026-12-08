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
        std::fs::write(dir.join("config.lua"), lua).expect("write config");
    }

    pub fn coxia(&self, args: &[&str]) -> Output {
        self.coxia_in(self.dir.path(), args)
    }

    pub fn coxia_in(&self, cwd: &Path, args: &[&str]) -> Output {
        Command::new(env!("CARGO_BIN_EXE_coxia"))
            .args(args)
            .current_dir(cwd)
            .env("HOME", self.dir.path())
            .env("XDG_CONFIG_HOME", self.dir.path().join("config"))
            .env("XDG_STATE_HOME", self.dir.path().join("state"))
            .output()
            .expect("run coxia")
    }
}
