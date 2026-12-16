use std::collections::BTreeMap;
use std::path::PathBuf;

use mlua::{Function, Table};
use serde::Serialize;

use crate::schema::{Schema, SchemaError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PluginSource {
    Builtin,
    Folder(PathBuf),
}

impl PluginSource {
    pub fn label(&self) -> String {
        match self {
            PluginSource::Builtin => "builtin".to_string(),
            PluginSource::Folder(path) => path.display().to_string(),
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct Provides {
    pub runners: Vec<String>,
    pub kinds: Vec<String>,
    pub commands: Vec<String>,
    pub formats: Vec<String>,
    pub hooks: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub name: String,
    pub source: PluginSource,
    pub provides: Provides,
}

#[derive(Debug, Clone)]
pub struct RunnerImpl {
    pub plugin: String,
    pub table: Table,
}

#[derive(Debug, Clone)]
pub struct KindImpl {
    pub plugin: String,
    pub options: Schema,
    pub contribution: Schema,
    pub table: Table,
    pub commands: BTreeMap<String, CommandImpl>,
}

#[derive(Debug, Clone)]
pub struct CommandImpl {
    pub plugin: String,
    pub help: String,
    pub run: Function,
}

#[derive(Debug, Clone)]
pub struct FormatImpl {
    pub plugin: String,
    pub render: Function,
}

#[derive(Debug, Clone)]
pub struct HookImpl {
    pub plugin: String,
    pub hook: String,
    pub function: Function,
}

#[derive(Debug, Default)]
pub struct PluginRegistry {
    pub plugins: Vec<PluginInfo>,
    pub runners: BTreeMap<String, RunnerImpl>,
    pub kinds: BTreeMap<String, KindImpl>,
    pub commands: BTreeMap<String, CommandImpl>,
    pub formats: BTreeMap<String, FormatImpl>,
    pub hooks: Vec<HookImpl>,
    pub env_settings: BTreeMap<String, Schema>,
    pub checks: BTreeMap<String, Function>,
}

#[derive(Debug, thiserror::Error)]
pub enum PluginError {
    #[error("plugin `{plugin}` needs Lua API {wanted}, this coxia provides {supported}")]
    Api {
        plugin: String,
        wanted: i64,
        supported: i64,
    },
    #[error("{what} `{name}` is contributed by both `{first}` and `{second}`")]
    Conflict {
        what: String,
        name: String,
        first: String,
        second: String,
    },
    #[error("plugin `{plugin}` replaces `{name}`, which is not a built-in plugin")]
    ReplacesUnknown { plugin: String, name: String },
    #[error("plugin folder `{folder}` declares the name `{declared}`")]
    NameMismatch { folder: String, declared: String },
    #[error("plugin `{plugin}`: {source}")]
    Lua { plugin: String, source: mlua::Error },
    #[error("plugin `{plugin}`: {source}")]
    Declaration { plugin: String, source: SchemaError },
    #[error("plugin `{plugin}`: {function}: {}", without_traceback(.source))]
    Call {
        plugin: String,
        function: String,
        source: mlua::Error,
    },
    #[error("unknown {what} `{name}`")]
    Unknown { what: String, name: String },
    #[error("plugins: {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
}

pub(crate) fn without_traceback(source: &mlua::Error) -> String {
    let text = source.to_string();
    match text.split_once("\nstack traceback:") {
        Some((message, _)) => message.trim_end().to_string(),
        None => text,
    }
}
