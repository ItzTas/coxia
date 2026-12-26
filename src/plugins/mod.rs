mod builtin;
mod types;

use std::collections::BTreeMap;
use std::path::Path;

use mlua::{FromLuaMulti, Function, IntoLuaMulti, Lua, Table, Value};

use crate::lua::{API_VERSION, Phase, set_phase};
use crate::paths::Paths;
use crate::schema::{Fields, Scalar, Schema, SchemaError};

pub use builtin::BUILTINS;
use builtin::{MODULES, install_modules};
pub(crate) use types::without_traceback;
pub use types::{
    CommandImpl, FormatImpl, HookImpl, KindImpl, PluginError, PluginInfo, PluginRegistry,
    PluginSource, Provides, RunnerImpl,
};

#[derive(Default)]
struct Contributions {
    runners: Vec<(String, RunnerImpl)>,
    kinds: Vec<(String, KindImpl)>,
    commands: Vec<(String, CommandImpl)>,
    formats: Vec<(String, FormatImpl)>,
    hooks: Vec<HookImpl>,
    env_settings: Option<Schema>,
    check: Option<Function>,
}

struct Loaded {
    info: PluginInfo,
    replaces: Option<String>,
    contributions: Contributions,
}

trait Owned {
    fn plugin(&self) -> &str;
}

macro_rules! owned {
    ($($ty:ty),*) => {
        $(impl Owned for $ty {
            fn plugin(&self) -> &str {
                &self.plugin
            }
        })*
    };
}

owned!(RunnerImpl, KindImpl, CommandImpl, FormatImpl);

fn record(fields: &[(&str, Scalar, bool)]) -> Schema {
    Schema::Record {
        fields: fields
            .iter()
            .map(|(name, ty, optional)| {
                (
                    name.to_string(),
                    Schema::Scalar {
                        ty: *ty,
                        optional: *optional,
                    },
                )
            })
            .collect(),
        optional: false,
    }
}

fn runner_schema() -> Schema {
    record(&[
        ("start", Scalar::Function, false),
        ("stop", Scalar::Function, false),
        ("alive", Scalar::Function, false),
    ])
}

fn kind_schema() -> Schema {
    record(&[
        ("options", Scalar::Table, false),
        ("contribution", Scalar::Table, true),
        ("owns", Scalar::Function, true),
        ("fragment", Scalar::Function, false),
        ("ready", Scalar::Function, false),
        ("apply", Scalar::Function, true),
        ("reset", Scalar::Function, true),
        ("snapshot", Scalar::Function, true),
        ("restore", Scalar::Function, true),
        ("late", Scalar::Function, true),
        ("late_after", Scalar::Function, true),
        ("exports", Scalar::Function, true),
        ("summary", Scalar::Function, true),
        ("ready_timeout", Scalar::Integer, true),
        ("commands", Scalar::Table, true),
    ])
}

fn command_schema() -> Schema {
    record(&[
        ("help", Scalar::String, false),
        ("run", Scalar::Function, false),
    ])
}

fn format_schema() -> Schema {
    record(&[("render", Scalar::Function, false)])
}

fn hooks_schema() -> Schema {
    record(&[
        ("before_up", Scalar::Function, true),
        ("after_up", Scalar::Function, true),
        ("after_down", Scalar::Function, true),
    ])
}

fn declaration(plugin: &str, source: SchemaError) -> PluginError {
    PluginError::Declaration {
        plugin: plugin.to_string(),
        source,
    }
}

fn bad(err: mlua::Error) -> SchemaError {
    SchemaError::BadSchema(err.to_string())
}

fn entries(
    table: Option<Table>,
    schema: &Schema,
    path: &str,
) -> Result<Vec<(String, Table)>, SchemaError> {
    let Some(table) = table else {
        return Ok(Vec::new());
    };
    let mut found = Vec::new();
    for pair in table.pairs::<String, Value>() {
        let (name, value) = pair.map_err(bad)?;
        schema.check(&value, &format!("{path}.{name}"))?;
        let Value::Table(entry) = value else {
            continue;
        };
        found.push((name, entry));
    }
    found.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(found)
}

fn kind_schema_field(table: &Table, kind: &str, key: &str) -> Result<Schema, SchemaError> {
    let value = table.get::<Value>(key).map_err(bad)?;
    if value.is_nil() {
        return Ok(Schema::Record {
            fields: BTreeMap::new(),
            optional: true,
        });
    }
    Schema::from_lua(&value).map_err(|err| match err {
        SchemaError::BadSchema(message) => {
            SchemaError::BadSchema(format!("kinds.{kind}.{key}: {message}"))
        }
        other => other,
    })
}

fn read_kind_commands(
    plugin: &str,
    kind: &str,
    table: &Table,
) -> Result<BTreeMap<String, CommandImpl>, SchemaError> {
    let path = format!("kinds.{kind}.commands");
    let mut commands = BTreeMap::new();
    for (name, entry) in entries(
        table.get("commands").map_err(bad)?,
        &command_schema(),
        &path,
    )? {
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(SchemaError::BadSchema(format!(
                "{path}.{name}: a command name is one word"
            )));
        }
        let command = CommandImpl {
            plugin: plugin.to_string(),
            help: entry.get("help").map_err(bad)?,
            run: entry.get("run").map_err(bad)?,
        };
        commands.insert(name, command);
    }
    Ok(commands)
}

fn read_hooks(plugin: &str, hooks: Table) -> Result<Vec<HookImpl>, SchemaError> {
    hooks_schema().check(&Value::Table(hooks.clone()), "hooks")?;
    let mut found = Vec::new();
    for hook in ["before_up", "after_up", "after_down"] {
        let Some(function) = hooks.get::<Option<Function>>(hook).map_err(bad)? else {
            continue;
        };
        found.push(HookImpl {
            plugin: plugin.to_string(),
            hook: hook.to_string(),
            function,
        });
    }
    Ok(found)
}

fn read_contributions(plugin: &str, fields: &mut Fields) -> Result<Contributions, SchemaError> {
    let mut contributions = Contributions::default();
    for (name, table) in entries(fields.opt("runners")?, &runner_schema(), "runners")? {
        let runner = RunnerImpl {
            plugin: plugin.to_string(),
            table,
        };
        contributions.runners.push((name, runner));
    }
    for (name, table) in entries(fields.opt("kinds")?, &kind_schema(), "kinds")? {
        let kind = KindImpl {
            plugin: plugin.to_string(),
            options: kind_schema_field(&table, &name, "options")?,
            contribution: kind_schema_field(&table, &name, "contribution")?,
            commands: read_kind_commands(plugin, &name, &table)?,
            table,
        };
        contributions.kinds.push((name, kind));
    }
    for (name, table) in entries(fields.opt("commands")?, &command_schema(), "commands")? {
        let command = CommandImpl {
            plugin: plugin.to_string(),
            help: table.get("help").map_err(bad)?,
            run: table.get("run").map_err(bad)?,
        };
        contributions.commands.push((name, command));
    }
    for (name, table) in entries(fields.opt("formats")?, &format_schema(), "formats")? {
        let format = FormatImpl {
            plugin: plugin.to_string(),
            render: table.get("render").map_err(bad)?,
        };
        contributions.formats.push((name, format));
    }
    if let Some(hooks) = fields.opt::<Table>("hooks")? {
        contributions.hooks = read_hooks(plugin, hooks)?;
    }
    if let Some(settings) = fields.opt::<Table>("env_settings")? {
        contributions.env_settings = Some(Schema::from_lua(&Value::Table(settings))?);
    }
    contributions.check = fields.opt::<Function>("check")?;
    Ok(contributions)
}

fn provides_of(contributions: &Contributions) -> Provides {
    Provides {
        runners: contributions
            .runners
            .iter()
            .map(|(n, _)| n.clone())
            .collect(),
        kinds: contributions.kinds.iter().map(|(n, _)| n.clone()).collect(),
        commands: contributions
            .commands
            .iter()
            .map(|(n, _)| n.clone())
            .collect(),
        formats: contributions
            .formats
            .iter()
            .map(|(n, _)| n.clone())
            .collect(),
        hooks: contributions.hooks.iter().map(|h| h.hook.clone()).collect(),
    }
}

async fn load_one(
    lua: &Lua,
    folder: &str,
    source: PluginSource,
    code: &str,
    chunk: &str,
    env: Option<&Table>,
) -> Result<Loaded, PluginError> {
    let mut chunk_loader = lua.load(code).set_name(chunk);
    if let Some(env) = env {
        chunk_loader = chunk_loader.set_environment(env.clone());
    }
    let value = chunk_loader
        .eval_async::<Value>()
        .await
        .map_err(|source| PluginError::Lua {
            plugin: folder.to_string(),
            source,
        })?;
    let Value::Table(table) = value else {
        let source = SchemaError::WrongType {
            path: folder.to_string(),
            expected: "table".to_string(),
            found: value.type_name().to_string(),
        };
        return Err(declaration(folder, source));
    };
    let mut fields = Fields::new(table, folder);
    let name: String = fields.req("name").map_err(|e| declaration(folder, e))?;
    let api: i64 = fields.req("api").map_err(|e| declaration(folder, e))?;
    if api != API_VERSION {
        return Err(PluginError::Api {
            plugin: name,
            wanted: api,
            supported: API_VERSION,
        });
    }
    let replaces = fields
        .opt::<String>("replaces")
        .map_err(|e| declaration(&name, e))?;
    let contributions =
        read_contributions(&name, &mut fields).map_err(|e| declaration(&name, e))?;
    fields.finish().map_err(|e| declaration(&name, e))?;
    if name != folder {
        return Err(PluginError::NameMismatch {
            folder: folder.to_string(),
            declared: name,
        });
    }
    Ok(Loaded {
        info: PluginInfo {
            name,
            source,
            provides: provides_of(&contributions),
        },
        replaces,
        contributions,
    })
}

fn io_error(path: &Path, source: std::io::Error) -> PluginError {
    PluginError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn user_plugin_folders(dir: &Path) -> Result<Vec<String>, PluginError> {
    let reader = match std::fs::read_dir(dir) {
        Ok(reader) => reader,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(io_error(dir, err)),
    };
    let mut names = Vec::new();
    for entry in reader {
        let entry = entry.map_err(|err| io_error(dir, err))?;
        if entry.path().join("init.lua").is_file() {
            names.push(entry.file_name().to_string_lossy().into_owned());
        }
    }
    names.sort();
    Ok(names)
}

fn insert<T: Owned>(
    what: &str,
    map: &mut BTreeMap<String, T>,
    name: String,
    item: T,
) -> Result<(), PluginError> {
    if let Some(first) = map.get(&name) {
        return Err(PluginError::Conflict {
            what: what.to_string(),
            name,
            first: first.plugin().to_string(),
            second: item.plugin().to_string(),
        });
    }
    map.insert(name, item);
    Ok(())
}

fn apply_replacements(loaded: &mut Vec<Loaded>) -> Result<(), PluginError> {
    let requests = loaded
        .iter()
        .filter_map(|item| Some((item.info.name.clone(), item.replaces.clone()?)))
        .collect::<Vec<_>>();
    for (plugin, name) in requests {
        let position = loaded
            .iter()
            .position(|item| item.info.name == name && item.info.source == PluginSource::Builtin);
        let Some(position) = position else {
            return Err(PluginError::ReplacesUnknown { plugin, name });
        };
        loaded.remove(position);
    }
    Ok(())
}

fn register(loaded: Vec<Loaded>) -> Result<PluginRegistry, PluginError> {
    let mut registry = PluginRegistry::default();
    for item in loaded {
        if let Some(first) = registry.plugins.iter().find(|p| p.name == item.info.name) {
            return Err(PluginError::Conflict {
                what: "plugin".to_string(),
                name: item.info.name.clone(),
                first: first.source.label(),
                second: item.info.source.label(),
            });
        }
        let name = item.info.name.clone();
        let contributions = item.contributions;
        for (key, runner) in contributions.runners {
            insert("runner", &mut registry.runners, key, runner)?;
        }
        for (key, kind) in contributions.kinds {
            insert("kind", &mut registry.kinds, key, kind)?;
        }
        for (key, command) in contributions.commands {
            insert("command", &mut registry.commands, key, command)?;
        }
        for (key, format) in contributions.formats {
            insert("format", &mut registry.formats, key, format)?;
        }
        registry.hooks.extend(contributions.hooks);
        if let Some(schema) = contributions.env_settings {
            registry.env_settings.insert(name.clone(), schema);
        }
        if let Some(check) = contributions.check {
            registry.checks.insert(name, check);
        }
        registry.plugins.push(item.info);
    }
    Ok(registry)
}

pub async fn load_plugins(lua: &Lua, paths: &Paths) -> Result<PluginRegistry, PluginError> {
    set_phase(lua, Phase::Loading);
    let mut loaded = Vec::new();
    let env = install_modules(lua, MODULES).map_err(|source| PluginError::Lua {
        plugin: "builtin".to_string(),
        source,
    })?;
    for (name, code) in BUILTINS {
        let chunk = format!("=builtin:{name}");
        let source = PluginSource::Builtin;
        loaded.push(load_one(lua, name, source, code, &chunk, Some(&env)).await?);
    }
    let dir = paths.plugins_dir();
    for name in user_plugin_folders(&dir)? {
        let path = dir.join(&name).join("init.lua");
        let code = std::fs::read_to_string(&path).map_err(|err| io_error(&path, err))?;
        let chunk = format!("@{}", path.display());
        let source = PluginSource::Folder(dir.join(&name));
        loaded.push(load_one(lua, &name, source, &code, &chunk, None).await?);
    }
    apply_replacements(&mut loaded)?;
    register(loaded)
}

pub async fn call<R: FromLuaMulti>(
    f: &Function,
    plugin: &str,
    function: &str,
    args: impl IntoLuaMulti,
) -> Result<R, PluginError> {
    f.call_async(args)
        .await
        .map_err(|source| PluginError::Call {
            plugin: plugin.to_string(),
            function: function.to_string(),
            source,
        })
}

pub fn call_sync<R: FromLuaMulti>(
    f: &Function,
    plugin: &str,
    function: &str,
    args: impl IntoLuaMulti,
) -> Result<R, PluginError> {
    f.call(args).map_err(|source| PluginError::Call {
        plugin: plugin.to_string(),
        function: function.to_string(),
        source,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lua::test_support::running_runtime;

    #[tokio::test]
    async fn call_failure_names_plugin_and_function() {
        let (lua, _dir) = running_runtime();
        let f: Function = lua
            .load(r#"return function() error("boom") end"#)
            .eval()
            .unwrap();
        let err = call::<()>(&f, "demo", "runners.demo.start", ())
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("demo"));
        assert!(text.contains("runners.demo.start"));
        assert!(text.contains("boom"));
    }

    #[test]
    fn call_sync_returns_the_function_result() {
        let (lua, _dir) = running_runtime();
        let f: Function = lua
            .load("return function(a) return a + 1 end")
            .eval()
            .unwrap();
        let out: i64 = call_sync(&f, "demo", "owns", 1).unwrap();
        assert_eq!(out, 2);
    }
}
