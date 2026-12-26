use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::time::Duration;

use mlua::{Function, Table};
use serde::{Deserialize, Serialize};

use crate::plugins::{CommandImpl, FormatImpl, HookImpl};
use crate::schema::SchemaError;

#[derive(Debug, Clone)]
pub enum Vars {
    Table(BTreeMap<String, String>),
    Function(Function),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadyKind {
    Tcp(u16),
    Http(String),
    Log(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyCheck {
    pub kind: ReadyKind,
    pub timeout: Duration,
}

#[derive(Debug, Clone)]
pub struct ProcessDef {
    pub name: String,
    pub path: PathBuf,
    pub run: String,
    pub runner: Option<String>,
    pub vars: Vars,
    pub env_files: Vec<PathBuf>,
    pub ready: Option<ReadyCheck>,
    pub after: Vec<String>,
    pub url: Option<String>,
    pub grace: Duration,
}

#[derive(Debug, Clone, Default)]
pub struct LogsDef {
    pub default: Vec<String>,
    pub views: BTreeMap<String, Vec<String>>,
    pub hide: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct EnvDef {
    pub name: String,
    pub origin: PathBuf,
    pub base_dir: PathBuf,
    pub rule: Option<RuleOrigin>,
    pub applies: Vec<String>,
    pub groups: Vec<String>,
    pub requires: Vec<String>,
    pub runner: Option<String>,
    pub vars: Vars,
    pub processes: BTreeMap<String, ProcessDef>,
    pub contributions: BTreeMap<String, Table>,
    pub logs: LogsDef,
    pub plugin_settings: BTreeMap<String, Table>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RuleOrigin {
    pub rule: String,
    pub dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct RuleDef {
    pub name: String,
    pub origin: PathBuf,
    pub applies: Vec<String>,
    pub env: Function,
}

#[derive(Debug, Clone, Default)]
pub struct SeedSource {
    pub cwd: PathBuf,
    pub registered: Vec<RuleOrigin>,
    pub live: BTreeSet<String>,
}

#[derive(Debug, Clone)]
pub struct ServiceDef {
    pub name: String,
    pub origin: PathBuf,
    pub kind: String,
    pub shared: bool,
    pub keep: bool,
    pub options: Table,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Settings {
    pub runner: String,
}

#[derive(Debug)]
pub struct Config {
    pub envs: BTreeMap<String, EnvDef>,
    pub rules: BTreeMap<String, RuleDef>,
    pub services: BTreeMap<String, ServiceDef>,
    pub settings: Settings,
    pub formats: BTreeMap<String, FormatImpl>,
    pub commands: BTreeMap<String, CommandImpl>,
    pub hooks: Vec<HookImpl>,
}

fn process_label(process: &Option<String>) -> String {
    match process {
        Some(name) => format!(" process `{name}`"),
        None => String::new(),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{}: {source}", .file.display())]
    Lua { file: PathBuf, source: mlua::Error },
    #[error("{}: {source}", .file.display())]
    Io {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("{}: {source}", .file.display())]
    Schema { file: PathBuf, source: SchemaError },
    #[error("{}: {message}", .file.display())]
    Invalid { file: PathBuf, message: String },
    #[error("{what} `{name}` is declared in both {} and {}", .first.display(), .second.display())]
    Duplicate {
        what: String,
        name: String,
        first: PathBuf,
        second: PathBuf,
    },
    #[error(
        "{}: env name `{name}` is invalid, it must match [a-z0-9][a-z0-9._:-]*",
        .file.display()
    )]
    BadEnvName { name: String, file: PathBuf },
    #[error(
        "{}: rule name `{name}` is invalid, it must match [a-z0-9][a-z0-9._-]*",
        .file.display()
    )]
    BadRuleName { name: String, file: PathBuf },
    #[error("{}: rule `{rule}` for {}: {message}", .file.display(), .dir.display())]
    Rule {
        rule: String,
        file: PathBuf,
        dir: PathBuf,
        message: String,
    },
    #[error(
        "{}: env `{name}` starts with `{rule}:`, which is reserved for the instances of rule `{rule}` ({})",
        .file.display(),
        .rule_file.display()
    )]
    EnvUnderRule {
        name: String,
        file: PathBuf,
        rule: String,
        rule_file: PathBuf,
    },
    #[error("`{name}` is made by both {first} and {second}")]
    InstanceClash {
        name: String,
        first: String,
        second: String,
    },
    #[error(
        "{}: env name `{name}` is reserved for the compose project of shared services",
        .file.display()
    )]
    ReservedEnvName { name: String, file: PathBuf },
    #[error(
        "{}: service name `{name}` is invalid, it must match [a-zA-Z0-9][a-zA-Z0-9._-]*",
        .file.display()
    )]
    BadServiceName { name: String, file: PathBuf },
    #[error(
        "envs `{first}` ({}) and `{second}` ({}) both map to `{}`, so they would share a compose project and a tmux session; rename one",
        .first_file.display(),
        .second_file.display(),
        super::parse::env_slug(.first)
    )]
    EnvNameClash {
        first: String,
        first_file: PathBuf,
        second: String,
        second_file: PathBuf,
    },
    #[error("{owner}: applies pattern `{pattern}` is not a valid glob: {source}")]
    BadGlob {
        owner: String,
        pattern: String,
        source: globset::Error,
    },
    #[error("service `{service}`: unknown kind `{kind}`")]
    UnknownKind { service: String, kind: String },
    #[error("env `{env}`{}: unknown runner `{runner}`", process_label(.process))]
    UnknownRunner {
        env: String,
        process: Option<String>,
        runner: String,
    },
    #[error("env `{env}`: requires `{name}`, but requiring a rule is not supported")]
    RequiresRule { env: String, name: String },
    #[error("env `{env}`: requires `{name}`, which is neither a service nor an env")]
    UnknownRequire { env: String, name: String },
    #[error(
        "env `{env}`: `{key}` is a service the env does not require, add it to `requires` to contribute to it"
    )]
    UnknownContributionTarget { env: String, key: String },
    #[error("env `{env}`: service `{service}` (kind `{kind}`) takes no contribution")]
    NoContribution {
        env: String,
        service: String,
        kind: String,
    },
}
