use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use mlua::{Function, Table, Value};

use super::constants::{
    CONFIG_PLUGIN, DEFAULT_READY_TIMEOUT_SECS, DEFAULT_RUNNER, DEFAULT_STOP_GRACE_SECS, ENV_KEYS,
    HOOK_EVENTS, SHARED_SLUG, USE_KEY,
};
use super::dsl::{Declarations, RawDecl};
use super::rules::{
    collect_seeds, describe, instance_decl, instance_name, parse_rules, rule_failure,
};
use super::types::{
    Config, ConfigError, EnvDef, LogsDef, ProcessDef, ReadyCheck, ReadyKind, RuleDef, RuleOrigin,
    SeedSource, ServiceDef, Settings, Vars,
};
use crate::paths::Paths;
use crate::plugins::{CommandImpl, FormatImpl, HookImpl, PluginError, PluginRegistry};
use crate::schema::{Fields, Scalar, Schema, SchemaError};

struct Ctx<'a> {
    registry: &'a PluginRegistry,
    paths: &'a Paths,
    services: &'a BTreeMap<String, ServiceDef>,
    env_names: &'a BTreeSet<String>,
    rules: &'a BTreeMap<String, RuleDef>,
}

fn bad(err: mlua::Error) -> SchemaError {
    SchemaError::BadSchema(err.to_string())
}

fn wrong_type(path: &str, expected: &str, found: &str) -> SchemaError {
    SchemaError::WrongType {
        path: path.to_string(),
        expected: expected.to_string(),
        found: found.to_string(),
    }
}

fn child(path: &str, key: &str) -> String {
    format!("{path}.{key}")
}

pub(super) fn sch<T>(file: &Path, result: Result<T, SchemaError>) -> Result<T, ConfigError> {
    result.map_err(|source| ConfigError::Schema {
        file: file.to_path_buf(),
        source,
    })
}

fn invalid(file: &Path, message: String) -> ConfigError {
    ConfigError::Invalid {
        file: file.to_path_buf(),
        message,
    }
}

fn string_schema() -> Schema {
    Schema::Scalar {
        ty: Scalar::String,
        optional: false,
    }
}

fn list_schema() -> Schema {
    Schema::List {
        elem: Box::new(string_schema()),
        optional: false,
    }
}

fn string_key(key: &Value, path: &str) -> Result<String, SchemaError> {
    match key {
        Value::String(text) => Ok(text.to_string_lossy()),
        other => Err(wrong_type(path, "string key", other.type_name())),
    }
}

fn read_list(table: &Table, path: &str) -> Result<Vec<String>, SchemaError> {
    list_schema().check(&Value::Table(table.clone()), path)?;
    table
        .sequence_values::<String>()
        .collect::<Result<_, _>>()
        .map_err(bad)
}

pub(super) fn list_field(
    fields: &mut Fields,
    key: &str,
    path: &str,
) -> Result<Vec<String>, SchemaError> {
    match fields.opt::<Table>(key)? {
        Some(table) => read_list(&table, &child(path, key)),
        None => Ok(Vec::new()),
    }
}

fn one_or_list(
    fields: &mut Fields,
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Vec<String>, SchemaError> {
    if let Value::String(_) = table.get::<Value>(key).map_err(bad)? {
        return Ok(fields.opt::<String>(key)?.into_iter().collect());
    }
    list_field(fields, key, path)
}

fn list_map(
    fields: &mut Fields,
    key: &str,
    path: &str,
) -> Result<BTreeMap<String, Vec<String>>, SchemaError> {
    let mut out = BTreeMap::new();
    let Some(table) = fields.opt::<Table>(key)? else {
        return Ok(out);
    };
    let path = child(path, key);
    for pair in table.pairs::<Value, Value>() {
        let (name, value) = pair.map_err(bad)?;
        let name = string_key(&name, &path)?;
        let entry = child(&path, &name);
        let Value::Table(list) = value else {
            return Err(wrong_type(&entry, "list", value.type_name()));
        };
        out.insert(name, read_list(&list, &entry)?);
    }
    Ok(out)
}

fn string_map(table: &Table, path: &str) -> Result<BTreeMap<String, String>, SchemaError> {
    let mut out = BTreeMap::new();
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair.map_err(bad)?;
        let key = string_key(&key, path)?;
        string_schema().check(&value, &child(path, &key))?;
        let Value::String(text) = value else {
            continue;
        };
        out.insert(key, text.to_string_lossy());
    }
    Ok(out)
}

fn read_vars(
    fields: &mut Fields,
    table: &Table,
    key: &str,
    path: &str,
) -> Result<Vars, SchemaError> {
    if let Value::Function(_) = table.get::<Value>(key).map_err(bad)? {
        return Ok(Vars::Function(fields.req::<Function>(key)?));
    }
    match fields.opt::<Table>(key)? {
        Some(vars) => Ok(Vars::Table(string_map(&vars, &child(path, key))?)),
        None => Ok(Vars::Table(BTreeMap::new())),
    }
}

fn seconds(
    file: &Path,
    value: Option<f64>,
    default: u64,
    path: &str,
) -> Result<Duration, ConfigError> {
    let Some(value) = value else {
        return Ok(Duration::from_secs(default));
    };
    if !value.is_finite() || value < 0.0 {
        let message = format!("{path}: expected a non-negative number of seconds");
        return Err(invalid(file, message));
    }
    Ok(Duration::from_secs_f64(value))
}

fn resolve(paths: &Paths, base: &Path, text: &str) -> PathBuf {
    let expanded = paths.expand_home(text);
    if expanded.is_absolute() {
        return expanded;
    }
    base.join(expanded)
}

fn origin_dir(origin: &Path) -> &Path {
    origin.parent().unwrap_or(Path::new("."))
}

pub(super) fn applies_patterns(
    paths: &Paths,
    owner: &str,
    patterns: &[String],
) -> Result<Vec<String>, ConfigError> {
    patterns
        .iter()
        .map(|pattern| {
            let expanded = paths.expand_home(pattern).to_string_lossy().into_owned();
            build_glob(&expanded).map_err(|source| ConfigError::BadGlob {
                owner: owner.to_string(),
                pattern: pattern.clone(),
                source,
            })?;
            Ok(expanded)
        })
        .collect()
}

pub(super) fn valid_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    let head = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit();
    head(first) && chars.all(|c| head(c) || matches!(c, '.' | '_' | ':' | '-'))
}

pub fn env_slug(name: &str) -> String {
    name.replace([':', '.'], "-")
}

fn check_env_slugs<'a>(envs: impl Iterator<Item = &'a RawDecl>) -> Result<(), ConfigError> {
    let mut seen: BTreeMap<String, &RawDecl> = BTreeMap::new();
    for decl in envs {
        let mapped = env_slug(&decl.name);
        if mapped == SHARED_SLUG {
            return Err(ConfigError::ReservedEnvName {
                name: decl.name.clone(),
                file: decl.origin.clone(),
            });
        }
        if let Some(first) = seen.insert(mapped, decl) {
            return Err(ConfigError::EnvNameClash {
                first: first.name.clone(),
                first_file: first.origin.clone(),
                second: decl.name.clone(),
                second_file: decl.origin.clone(),
            });
        }
    }
    Ok(())
}

pub(super) fn index<'a>(
    what: &str,
    items: &'a [RawDecl],
) -> Result<BTreeMap<&'a str, &'a RawDecl>, ConfigError> {
    let mut found: BTreeMap<&str, &RawDecl> = BTreeMap::new();
    for item in items {
        if let Some(first) = found.insert(&item.name, item) {
            return Err(ConfigError::Duplicate {
                what: what.to_string(),
                name: item.name.clone(),
                first: first.origin.clone(),
                second: item.origin.clone(),
            });
        }
    }
    Ok(found)
}

fn valid_service_name(name: &str) -> bool {
    name.chars()
        .next()
        .is_some_and(|c| c.is_ascii_alphanumeric())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

fn build_service(registry: &PluginRegistry, raw: &RawDecl) -> Result<ServiceDef, ConfigError> {
    let file = &raw.origin;
    if !valid_service_name(&raw.name) {
        return Err(ConfigError::BadServiceName {
            name: raw.name.clone(),
            file: file.clone(),
        });
    }
    let path = format!("service[{}]", raw.name);
    let mut fields = Fields::new(raw.table.clone(), &path);
    let kind: String = sch(file, fields.req("kind"))?;
    let shared: Option<bool> = sch(file, fields.opt("shared"))?;
    let keep: Option<bool> = sch(file, fields.opt("keep"))?;
    let Some(kind_impl) = registry.kinds.get(&kind) else {
        return Err(ConfigError::UnknownKind {
            service: raw.name.clone(),
            kind,
        });
    };
    for key in ["kind", "shared", "keep"] {
        raw.table
            .set(key, Value::Nil)
            .map_err(|source| ConfigError::Lua {
                file: file.clone(),
                source,
            })?;
    }
    sch(
        file,
        kind_impl
            .options
            .check(&Value::Table(raw.table.clone()), &path),
    )?;
    Ok(ServiceDef {
        name: raw.name.clone(),
        origin: file.clone(),
        kind,
        shared: shared.unwrap_or(false),
        keep: keep.unwrap_or(false),
        options: raw.table.clone(),
    })
}

fn check_runner(
    ctx: &Ctx,
    env: &str,
    process: Option<&str>,
    runner: &str,
) -> Result<(), ConfigError> {
    if ctx.registry.runners.contains_key(runner) {
        return Ok(());
    }
    Err(ConfigError::UnknownRunner {
        env: env.to_string(),
        process: process.map(str::to_string),
        runner: runner.to_string(),
    })
}

fn build_ready(file: &Path, table: Table, path: &str) -> Result<ReadyCheck, ConfigError> {
    let mut fields = Fields::new(table, path);
    let tcp: Option<i64> = sch(file, fields.opt("tcp"))?;
    let http: Option<String> = sch(file, fields.opt("http"))?;
    let log: Option<String> = sch(file, fields.opt("log"))?;
    let timeout: Option<f64> = sch(file, fields.opt("timeout"))?;
    sch(file, fields.finish())?;
    let kind = match (tcp, http, log) {
        (Some(port), None, None) => {
            let port = u16::try_from(port)
                .map_err(|_| invalid(file, format!("{path}: tcp port {port} is out of range")))?;
            ReadyKind::Tcp(port)
        }
        (None, Some(url), None) => ReadyKind::Http(url),
        (None, None, Some(text)) => ReadyKind::Log(text),
        _ => {
            let message = format!("{path}: ready takes exactly one of tcp, http, log");
            return Err(invalid(file, message));
        }
    };
    let timeout = seconds(
        file,
        timeout,
        DEFAULT_READY_TIMEOUT_SECS,
        &child(path, "timeout"),
    )?;
    Ok(ReadyCheck { kind, timeout })
}

fn build_process(
    ctx: &Ctx,
    env: &str,
    origin: &Path,
    base_dir: &Path,
    name: &str,
    table: Table,
) -> Result<ProcessDef, ConfigError> {
    let path = format!("env[{env}].processes.{name}");
    let mut fields = Fields::new(table.clone(), &path);
    let dir: String = sch(origin, fields.req("path"))?;
    let run: String = sch(origin, fields.req("run"))?;
    let runner: Option<String> = sch(origin, fields.opt("runner"))?;
    let vars = sch(origin, read_vars(&mut fields, &table, "vars", &path))?;
    let env_files = sch(origin, one_or_list(&mut fields, &table, "env_file", &path))?;
    let ready: Option<Table> = sch(origin, fields.opt("ready"))?;
    let after = sch(origin, list_field(&mut fields, "after", &path))?;
    let url: Option<String> = sch(origin, fields.opt("url"))?;
    let grace: Option<f64> = sch(origin, fields.opt("stop_grace"))?;
    sch(origin, fields.finish())?;
    if let Some(runner) = &runner {
        check_runner(ctx, env, Some(name), runner)?;
    }
    let dir = resolve(ctx.paths, base_dir, &dir);
    let ready = ready
        .map(|ready| build_ready(origin, ready, &child(&path, "ready")))
        .transpose()?;
    Ok(ProcessDef {
        name: name.to_string(),
        env_files: env_files
            .iter()
            .map(|file| resolve(ctx.paths, &dir, file))
            .collect(),
        path: dir,
        run,
        runner,
        vars,
        ready,
        after,
        url,
        grace: seconds(
            origin,
            grace,
            DEFAULT_STOP_GRACE_SECS,
            &child(&path, "stop_grace"),
        )?,
    })
}

fn build_processes(
    ctx: &Ctx,
    env: &str,
    origin: &Path,
    base_dir: &Path,
    table: Table,
) -> Result<BTreeMap<String, ProcessDef>, ConfigError> {
    let path = format!("env[{env}].processes");
    let mut found = BTreeMap::new();
    for pair in table.pairs::<Value, Value>() {
        let (name, value) = sch(origin, pair.map_err(bad))?;
        let name = sch(origin, string_key(&name, &path))?;
        let Value::Table(process) = value else {
            let source = wrong_type(&child(&path, &name), "table", value.type_name());
            return sch(origin, Err(source));
        };
        let process_def = build_process(ctx, env, origin, base_dir, &name, process)?;
        found.insert(name, process_def);
    }
    Ok(found)
}

fn build_logs(origin: &Path, table: Table, path: &str) -> Result<LogsDef, ConfigError> {
    let mut fields = Fields::new(table, path);
    let logs = LogsDef {
        default: sch(origin, list_field(&mut fields, "default", path))?,
        views: sch(origin, list_map(&mut fields, "views", path))?,
        hide: sch(origin, list_map(&mut fields, "hide", path))?,
    };
    sch(origin, fields.finish())?;
    Ok(logs)
}

fn check_use(table: &Table, path: &str) -> Result<(), SchemaError> {
    for pair in table.pairs::<Value, Value>() {
        let (key, value) = pair.map_err(bad)?;
        let key = string_key(&key, path)?;
        if key != USE_KEY {
            return Err(SchemaError::UnknownKey {
                path: path.to_string(),
                key,
                accepted: vec![USE_KEY.to_string()],
            });
        }
        string_schema().check(&value, &child(path, USE_KEY))?;
    }
    Ok(())
}

fn takes_no_contribution(schema: &Schema) -> bool {
    matches!(schema, Schema::Record { fields, .. } if fields.is_empty())
}

fn build_contribution(
    ctx: &Ctx,
    env: &str,
    origin: &Path,
    service: &ServiceDef,
    value: Value,
    path: &str,
) -> Result<Table, ConfigError> {
    let kind = ctx
        .registry
        .kinds
        .get(&service.kind)
        .ok_or_else(|| ConfigError::UnknownKind {
            service: service.name.clone(),
            kind: service.kind.clone(),
        })?;
    if takes_no_contribution(&kind.contribution) {
        return Err(ConfigError::NoContribution {
            env: env.to_string(),
            service: service.name.clone(),
            kind: service.kind.clone(),
        });
    }
    let Value::Table(table) = value else {
        return sch(origin, Err(wrong_type(path, "table", value.type_name())));
    };
    let uses = sch(origin, table.contains_key(USE_KEY).map_err(bad))?;
    let checked = match uses {
        true => check_use(&table, path),
        false => kind.contribution.check(&Value::Table(table.clone()), path),
    };
    sch(origin, checked)?;
    Ok(table)
}

#[derive(Default)]
struct Extras {
    contributions: BTreeMap<String, Table>,
    plugin_settings: BTreeMap<String, Table>,
}

fn build_plugin_settings(schema: &Schema, value: Value, path: &str) -> Result<Table, SchemaError> {
    schema.check(&value, path)?;
    match value {
        Value::Table(table) => Ok(table),
        other => Err(wrong_type(path, "table", other.type_name())),
    }
}

fn accepted_keys(ctx: &Ctx, requires: &[String], from_rule: bool) -> Vec<String> {
    let mut accepted: BTreeSet<String> = ENV_KEYS
        .iter()
        .filter(|key| !(from_rule && **key == "applies"))
        .map(|key| key.to_string())
        .collect();
    accepted.extend(
        requires
            .iter()
            .filter(|name| ctx.services.contains_key(*name))
            .cloned(),
    );
    accepted.extend(ctx.registry.env_settings.keys().cloned());
    accepted.into_iter().collect()
}

fn read_extras(
    ctx: &Ctx,
    raw: &RawDecl,
    requires: &[String],
    path: &str,
    from_rule: bool,
) -> Result<Extras, ConfigError> {
    let file = &raw.origin;
    let mut extras = Extras::default();
    for pair in raw.table.pairs::<Value, Value>() {
        let (key, value) = sch(file, pair.map_err(bad))?;
        let key = sch(file, string_key(&key, path))?;
        let entry = child(path, &key);
        if ENV_KEYS.contains(&key.as_str()) {
            continue;
        }
        if let Some(schema) = ctx.registry.env_settings.get(&key) {
            let settings = sch(file, build_plugin_settings(schema, value, &entry))?;
            extras.plugin_settings.insert(key, settings);
            continue;
        }
        let service = ctx.services.get(&key);
        if let (Some(service), true) = (service, requires.contains(&key)) {
            let table = build_contribution(ctx, &raw.name, file, service, value, &entry)?;
            extras.contributions.insert(key, table);
            continue;
        }
        if service.is_some() {
            return Err(ConfigError::UnknownContributionTarget {
                env: raw.name.clone(),
                key,
            });
        }
        let source = SchemaError::UnknownKey {
            path: path.to_string(),
            key,
            accepted: accepted_keys(ctx, requires, from_rule),
        };
        return sch(file, Err(source));
    }
    Ok(extras)
}

use crate::select::build_glob;

fn check_env_table(
    lua: &mlua::Lua,
    name: &str,
    processes: &BTreeMap<String, ProcessDef>,
) -> mlua::Result<Table> {
    let listed = lua.create_table()?;
    for process in processes.values() {
        let entry = lua.create_table()?;
        entry.set("path", process.path.display().to_string())?;
        entry.set("runner", process.runner.clone())?;
        listed.set(process.name.as_str(), entry)?;
    }
    let env = lua.create_table()?;
    env.set("name", name)?;
    env.set("processes", listed)?;
    Ok(env)
}

fn apply_checks(
    ctx: &Ctx,
    env: &str,
    file: &Path,
    settings: &BTreeMap<String, Table>,
    processes: &mut BTreeMap<String, ProcessDef>,
) -> Result<(), ConfigError> {
    for (plugin, table) in settings {
        let Some(check) = ctx.registry.checks.get(plugin) else {
            continue;
        };
        let invalid = |message: String| ConfigError::Invalid {
            file: file.to_path_buf(),
            message: format!("env `{env}`: {message}"),
        };
        let lua = table.weak_lua().upgrade();
        let env_table =
            check_env_table(&lua, env, processes).map_err(|e| invalid(e.to_string()))?;
        let verdict: Option<Table> = check
            .call((table.clone(), env_table))
            .map_err(|source| PluginError::Call {
                plugin: plugin.clone(),
                function: "check".to_string(),
                source,
            })
            .map_err(|err| invalid(err.to_string()))?;
        let runners: Option<Table> = match verdict {
            Some(verdict) => verdict.get("runners").map_err(|e| invalid(e.to_string()))?,
            None => None,
        };
        let Some(runners) = runners else {
            continue;
        };
        for pair in runners.pairs::<String, String>() {
            let (process, runner) = pair.map_err(|e| invalid(e.to_string()))?;
            check_runner(ctx, env, Some(&process), &runner)?;
            if let Some(def) = processes.get_mut(&process)
                && def.runner.is_none()
            {
                def.runner = Some(runner);
            }
        }
    }
    Ok(())
}

fn check_requires(ctx: &Ctx, env: &str, requires: &[String]) -> Result<(), ConfigError> {
    for required in requires {
        let rule = required
            .split_once(':')
            .map_or(required.as_str(), |(rule, _)| rule);
        if ctx.rules.contains_key(rule) {
            return Err(ConfigError::RequiresRule {
                env: env.to_string(),
                name: required.clone(),
            });
        }
        if ctx.services.contains_key(required) || ctx.env_names.contains(required) {
            continue;
        }
        return Err(ConfigError::UnknownRequire {
            env: env.to_string(),
            name: required.clone(),
        });
    }
    Ok(())
}

fn build_env(
    ctx: &Ctx,
    raw: &RawDecl,
    base_dir: &Path,
    rule: Option<RuleOrigin>,
) -> Result<EnvDef, ConfigError> {
    let file = &raw.origin;
    let name = &raw.name;
    if !valid_env_name(name) {
        return Err(ConfigError::BadEnvName {
            name: name.clone(),
            file: file.clone(),
        });
    }
    let path = format!("env[{name}]");
    let mut fields = Fields::new(raw.table.clone(), &path);
    let applies = sch(file, list_field(&mut fields, "applies", &path))?;
    let applies = applies_patterns(ctx.paths, &format!("env `{name}`"), &applies)?;
    let groups = sch(file, list_field(&mut fields, "groups", &path))?;
    let requires = sch(file, list_field(&mut fields, "requires", &path))?;
    let runner: Option<String> = sch(file, fields.opt("runner"))?;
    let vars = sch(file, read_vars(&mut fields, &raw.table, "vars", &path))?;
    let processes: Option<Table> = sch(file, fields.opt("processes"))?;
    let logs: Option<Table> = sch(file, fields.opt("logs"))?;
    if let Some(runner) = &runner {
        check_runner(ctx, name, None, runner)?;
    }
    check_requires(ctx, name, &requires)?;
    let processes = match processes {
        Some(table) => build_processes(ctx, name, file, base_dir, table)?,
        None => BTreeMap::new(),
    };
    let logs = match logs {
        Some(table) => build_logs(file, table, &child(&path, "logs"))?,
        None => LogsDef::default(),
    };
    let extras = read_extras(ctx, raw, &requires, &path, rule.is_some())?;
    let mut processes = processes;
    apply_checks(ctx, name, file, &extras.plugin_settings, &mut processes)?;
    Ok(EnvDef {
        name: name.clone(),
        origin: file.clone(),
        base_dir: base_dir.to_path_buf(),
        rule,
        applies,
        groups,
        requires,
        runner,
        vars,
        processes,
        contributions: extras.contributions,
        logs,
        plugin_settings: extras.plugin_settings,
    })
}

fn build_settings(
    registry: &PluginRegistry,
    settings: &[(PathBuf, Table)],
) -> Result<Settings, ConfigError> {
    let default = Settings {
        runner: DEFAULT_RUNNER.to_string(),
    };
    let Some((file, table)) = settings.first() else {
        return Ok(default);
    };
    if let Some((second, _)) = settings.get(1) {
        return Err(ConfigError::Duplicate {
            what: "settings".to_string(),
            name: "settings".to_string(),
            first: file.clone(),
            second: second.clone(),
        });
    }
    let mut fields = Fields::new(table.clone(), "settings");
    let runner: Option<String> = sch(file, fields.opt("runner"))?;
    sch(file, fields.finish())?;
    let runner = runner.unwrap_or(default.runner);
    if registry.runners.contains_key(&runner) {
        return Ok(Settings { runner });
    }
    Err(invalid(
        file,
        format!("settings: unknown runner `{runner}`"),
    ))
}

fn build_format(raw: &RawDecl) -> Result<FormatImpl, ConfigError> {
    let mut fields = Fields::new(raw.table.clone(), format!("format[{}]", raw.name));
    let render: Function = sch(&raw.origin, fields.req("render"))?;
    sch(&raw.origin, fields.finish())?;
    Ok(FormatImpl {
        plugin: CONFIG_PLUGIN.to_string(),
        render,
    })
}

fn build_command(raw: &RawDecl) -> Result<CommandImpl, ConfigError> {
    let mut fields = Fields::new(raw.table.clone(), format!("command[{}]", raw.name));
    let help: String = sch(&raw.origin, fields.req("help"))?;
    let run: Function = sch(&raw.origin, fields.req("run"))?;
    sch(&raw.origin, fields.finish())?;
    Ok(CommandImpl {
        plugin: CONFIG_PLUGIN.to_string(),
        help,
        run,
    })
}

fn build_hooks(raw: Vec<super::dsl::RawHook>) -> Result<Vec<HookImpl>, ConfigError> {
    let mut hooks = Vec::new();
    for hook in raw {
        if !HOOK_EVENTS.contains(&hook.event.as_str()) {
            let source = SchemaError::UnknownKey {
                path: "hook".to_string(),
                key: hook.event,
                accepted: HOOK_EVENTS.iter().map(|event| event.to_string()).collect(),
            };
            return sch(&hook.origin, Err(source));
        }
        hooks.push(HookImpl {
            plugin: CONFIG_PLUGIN.to_string(),
            hook: hook.event,
            function: hook.function,
        });
    }
    Ok(hooks)
}

fn check_namespaces(
    registry: &PluginRegistry,
    services: &[RawDecl],
    envs: &[RawDecl],
) -> Result<(), ConfigError> {
    for service in services {
        let clash = |what: &str, first: PathBuf| ConfigError::Duplicate {
            what: what.to_string(),
            name: service.name.clone(),
            first,
            second: service.origin.clone(),
        };
        if let Some(env) = envs.iter().find(|env| env.name == service.name) {
            return Err(clash("env and service", env.origin.clone()));
        }
        if ENV_KEYS.contains(&service.name.as_str()) {
            return Err(clash(
                "env key and service",
                PathBuf::from("<built-in env keys>"),
            ));
        }
        if registry.env_settings.contains_key(&service.name) {
            let first = PathBuf::from(format!("<plugin {}>", service.name));
            return Err(clash("plugin env settings and service", first));
        }
    }
    Ok(())
}

fn check_rule_names(
    rules: &BTreeMap<String, RuleDef>,
    services: &[RawDecl],
    envs: &[RawDecl],
) -> Result<(), ConfigError> {
    for env in envs {
        let Some((prefix, _)) = env.name.split_once(':') else {
            continue;
        };
        if let Some(rule) = rules.get(prefix) {
            return Err(ConfigError::EnvUnderRule {
                name: env.name.clone(),
                file: env.origin.clone(),
                rule: rule.name.clone(),
                rule_file: rule.origin.clone(),
            });
        }
    }
    for rule in rules.values() {
        let others = envs
            .iter()
            .map(|decl| ("env and rule", decl))
            .chain(services.iter().map(|decl| ("service and rule", decl)));
        for (what, decl) in others {
            if decl.name == rule.name {
                return Err(ConfigError::Duplicate {
                    what: what.to_string(),
                    name: rule.name.clone(),
                    first: decl.origin.clone(),
                    second: rule.origin.clone(),
                });
            }
        }
    }
    Ok(())
}

struct Instance {
    decl: RawDecl,
    seed: RuleOrigin,
}

fn instance_decls(
    rules: &BTreeMap<String, RuleDef>,
    seeds: Vec<RuleOrigin>,
) -> Result<BTreeMap<String, Instance>, ConfigError> {
    let mut instances: BTreeMap<String, Instance> = BTreeMap::new();
    for seed in seeds {
        let rule = &rules[&seed.rule];
        let name = instance_name(&rule.name, &seed.dir);
        if let Some(first) = instances.get(&name) {
            return Err(ConfigError::InstanceClash {
                name,
                first: describe(&first.seed),
                second: describe(&seed),
            });
        }
        let decl = instance_decl(rule, &seed)?;
        instances.insert(name, Instance { decl, seed });
    }
    Ok(instances)
}

fn strip_file(err: ConfigError, file: &Path) -> String {
    let text = err.to_string();
    let prefix = format!("{}: ", file.display());
    match text.strip_prefix(&prefix) {
        Some(rest) => rest.to_string(),
        None => text,
    }
}

pub fn build_config(
    decls: Declarations,
    registry: &PluginRegistry,
    paths: &Paths,
    seeds: &SeedSource,
) -> Result<Config, ConfigError> {
    let raw = decls.take();
    let rules = parse_rules(&raw, paths)?;
    let mut services = BTreeMap::new();
    for (name, decl) in index("service", &raw.services)? {
        services.insert(name.to_string(), build_service(registry, decl)?);
    }
    let env_decls = index("env", &raw.envs)?;
    check_namespaces(registry, &raw.services, &raw.envs)?;
    check_rule_names(&rules, &raw.services, &raw.envs)?;
    let instances = instance_decls(&rules, collect_seeds(&rules, seeds, paths))?;
    let instance_raws = instances.values().map(|instance| &instance.decl);
    check_env_slugs(env_decls.values().copied().chain(instance_raws))?;
    let env_names: BTreeSet<String> = env_decls.keys().map(|name| name.to_string()).collect();
    let ctx = Ctx {
        registry,
        paths,
        services: &services,
        env_names: &env_names,
        rules: &rules,
    };
    let mut envs = BTreeMap::new();
    for (name, decl) in env_decls {
        let env = build_env(&ctx, decl, origin_dir(&decl.origin), None)?;
        envs.insert(name.to_string(), env);
    }
    for (name, Instance { decl, seed }) in instances {
        let rule = &rules[&seed.rule];
        let env = build_env(&ctx, &decl, &seed.dir, Some(seed.clone()))
            .map_err(|err| rule_failure(rule, &seed, strip_file(err, &rule.origin)))?;
        envs.insert(name, env);
    }
    let mut formats = BTreeMap::new();
    for (name, decl) in index("format", &raw.formats)? {
        formats.insert(name.to_string(), build_format(decl)?);
    }
    let mut commands = BTreeMap::new();
    for (name, decl) in index("command", &raw.commands)? {
        commands.insert(name.to_string(), build_command(decl)?);
    }
    Ok(Config {
        envs,
        rules,
        services,
        settings: build_settings(registry, &raw.settings)?,
        formats,
        commands,
        hooks: build_hooks(raw.hooks)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::evaluate_file;
    use crate::lua::new_runtime;
    use crate::plugins::load_plugins;

    struct Fixture {
        dir: tempfile::TempDir,
        lua: mlua::Lua,
        paths: Paths,
        registry: PluginRegistry,
    }

    impl Fixture {
        async fn new() -> Fixture {
            let dir = tempfile::tempdir().unwrap();
            let paths = Paths {
                home: dir.path().join("home"),
                config_dir: dir.path().join("config"),
                state_dir: dir.path().join("state"),
            };
            let stubs = [(
                "stubs",
                include_str!("../../tests/fixtures/config_stubs/stubs/init.lua"),
            )];
            for (name, code) in stubs {
                let folder = paths.plugins_dir().join(name);
                std::fs::create_dir_all(&folder).unwrap();
                std::fs::write(folder.join("init.lua"), code).unwrap();
            }
            let lua = new_runtime(&paths).unwrap();
            let registry = load_plugins(&lua, &paths).await.unwrap();
            Fixture {
                dir,
                lua,
                paths,
                registry,
            }
        }

        async fn build_seeded(
            &self,
            files: &[(&str, &str)],
            seeds: &SeedSource,
        ) -> Result<Config, ConfigError> {
            let sink = Declarations::new();
            for (name, code) in files {
                let path = self.dir.path().join("repo").join(name);
                std::fs::create_dir_all(path.parent().unwrap()).unwrap();
                std::fs::write(&path, code).unwrap();
                evaluate_file(&self.lua, &path, &sink).await?;
            }
            build_config(sink, &self.registry, &self.paths, seeds)
        }

        async fn build(&self, files: &[(&str, &str)]) -> Result<Config, ConfigError> {
            self.build_seeded(files, &SeedSource::default()).await
        }

        async fn build_one(&self, code: &str) -> Result<Config, ConfigError> {
            self.build(&[("init.lua", code)]).await
        }

        fn root(&self) -> PathBuf {
            self.dir.path().canonicalize().unwrap()
        }

        fn made_dir(&self, relative: &str) -> PathBuf {
            let dir = self.root().join(relative);
            std::fs::create_dir_all(&dir).unwrap();
            dir
        }

        async fn build_in(&self, cwd: &Path, code: &str) -> Result<Config, ConfigError> {
            let seeds = SeedSource {
                cwd: cwd.to_path_buf(),
                registered: Vec::new(),
                live: BTreeSet::new(),
            };
            self.build_seeded(&[("init.lua", code)], &seeds).await
        }
    }

    fn theme_rule(root: &Path, body: &str) -> String {
        format!(
            r#"rule "kc" {{
                applies = {{ "{}/work/*-keycloak" }},
                env = function(m) {body} end,
            }}"#,
            root.display()
        )
    }

    async fn failure(code: &str) -> String {
        let fixture = Fixture::new().await;
        fixture.build_one(code).await.unwrap_err().to_string()
    }

    const SERVICES: &str = r#"
        service "keycloak" { kind = "idstub", shared = true, port = 8080 }
        service "postgres" { kind = "pgstub", port = 5432 }
        service "plain" { kind = "plain" }
    "#;

    #[tokio::test]
    async fn typo_in_env_key_lists_accepted_keys() {
        let code =
            format!(r#"{SERVICES} env "x" {{ requires = {{ "keycloak" }}, proceses = {{}} }}"#);
        let text = failure(&code).await;
        assert!(text.contains("unknown key `proceses`"), "{text}");
        let accepted = text.split("accepted: ").nth(1).unwrap();
        for key in ["processes", "keycloak", "tmux"] {
            assert!(accepted.contains(key), "{text}");
        }
        assert!(!accepted.contains("postgres"), "{text}");
    }

    #[tokio::test]
    async fn duplicate_env_across_two_files_names_both() {
        let fixture = Fixture::new().await;
        let err = fixture
            .build(&[("a.lua", r#"env "x" {}"#), ("b.lua", r#"env "x" {}"#)])
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(text.contains("env `x`"), "{text}");
        assert!(text.contains("a.lua"), "{text}");
        assert!(text.contains("b.lua"), "{text}");
    }

    #[tokio::test]
    async fn duplicate_service_is_rejected() {
        let text =
            failure(r#"service "a" { kind = "plain" } service "a" { kind = "plain" }"#).await;
        assert!(text.contains("service `a`"), "{text}");
    }

    #[tokio::test]
    async fn service_names_follow_compose_rules() {
        let fixture = Fixture::new().await;
        let config = fixture
            .build_one(r#"service "Pg_1.main-db" { kind = "plain" }"#)
            .await
            .unwrap();
        assert!(config.services.contains_key("Pg_1.main-db"));
        for name in ["pg db", "pg/x", "pg:1", "", ".", "..", "-a", "_a", ".a"] {
            let code = format!(r#"service "{name}" {{ kind = "plain" }}"#);
            let text = failure(&code).await;
            assert!(
                text.contains(&format!("service name `{name}` is invalid")),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn bad_env_name_is_rejected() {
        let text = failure(r#"env "Gestao" {}"#).await;
        assert!(text.contains("`Gestao`"), "{text}");
    }

    #[tokio::test]
    async fn envs_mapping_to_the_same_name_are_rejected_naming_both() {
        let fixture = Fixture::new().await;
        let err = fixture
            .build_one(r#"env "m.n" {} env "m-n" {}"#)
            .await
            .unwrap_err();
        assert!(matches!(err, ConfigError::EnvNameClash { .. }), "{err}");
        let text = err.to_string();
        assert!(text.contains("`m.n`"), "{text}");
        assert!(text.contains("`m-n`"), "{text}");
        assert!(text.contains("both map to `m-n`"), "{text}");
    }

    #[tokio::test]
    async fn env_names_may_use_dots_colons_and_dashes() {
        let fixture = Fixture::new().await;
        let config = fixture.build_one(r#"env "a1.b_c:d-e" {}"#).await.unwrap();
        assert!(config.envs.contains_key("a1.b_c:d-e"));
    }

    #[tokio::test]
    async fn ready_with_two_kinds_is_rejected() {
        let text = failure(
            r#"env "x" { processes = { p = { path = "/p", run = "r", ready = { tcp = 1, http = "u" } } } }"#,
        )
        .await;
        assert!(text.contains("exactly one of tcp, http, log"), "{text}");
    }

    #[tokio::test]
    async fn ready_variants_and_timeout_are_parsed() {
        let fixture = Fixture::new().await;
        let config = fixture
            .build_one(
                r#"env "x" { processes = {
                    a = { path = "/p", run = "r", ready = { http = "http://h", timeout = 5 } },
                    b = { path = "/p", run = "r", ready = { log = "up" } },
                } }"#,
            )
            .await
            .unwrap();
        let processes = &config.envs["x"].processes;
        let a = processes["a"].ready.clone().unwrap();
        assert_eq!(a.kind, ReadyKind::Http("http://h".into()));
        assert_eq!(a.timeout, Duration::from_secs(5));
        let b = processes["b"].ready.clone().unwrap();
        assert_eq!(b.kind, ReadyKind::Log("up".into()));
        assert_eq!(b.timeout, Duration::from_secs(180));
    }

    #[tokio::test]
    async fn contribution_for_service_not_required_is_rejected() {
        let code = format!(r#"{SERVICES} env "x" {{ keycloak = {{ realm = "r" }} }}"#);
        let text = failure(&code).await;
        assert!(text.contains("env `x`"), "{text}");
        assert!(text.contains("`keycloak`"), "{text}");
        assert!(text.contains("requires"), "{text}");
    }

    #[tokio::test]
    async fn contribution_is_checked_against_the_kind_schema() {
        let code = format!(
            r#"{SERVICES} env "x" {{ requires = {{ "postgres" }}, postgres = {{ db = "x" }} }}"#
        );
        let text = failure(&code).await;
        assert!(text.contains("unknown key `db`"), "{text}");
        assert!(text.contains("database"), "{text}");
    }

    #[tokio::test]
    async fn contribution_to_a_kind_without_one_is_rejected() {
        let code = format!(r#"{SERVICES} env "x" {{ requires = {{ "plain" }}, plain = {{}} }}"#);
        let text = failure(&code).await;
        assert!(
            text.contains("service `plain` (kind `plain`) takes no contribution"),
            "{text}"
        );
        assert!(!text.contains("accepted"), "{text}");
    }

    #[tokio::test]
    async fn use_contribution_references_another_env() {
        let fixture = Fixture::new().await;
        let code = format!(
            r#"{SERVICES}
            env "a" {{ requires = {{ "keycloak" }}, keycloak = {{ realm = "r" }} }}
            env "b" {{ requires = {{ "keycloak", "a" }}, keycloak = {{ use = "a" }} }}"#
        );
        let config = fixture.build_one(&code).await.unwrap();
        let used: String = config.envs["b"].contributions["keycloak"]
            .get("use")
            .unwrap();
        assert_eq!(used, "a");
    }

    #[tokio::test]
    async fn use_contribution_takes_no_other_keys() {
        let code = format!(
            r#"{SERVICES} env "x" {{ requires = {{ "keycloak" }}, keycloak = {{ use = "a", realm = "r" }} }}"#
        );
        let text = failure(&code).await;
        assert!(text.contains("unknown key `realm`"), "{text}");
    }

    #[tokio::test]
    async fn unknown_runner_is_rejected() {
        let text = failure(
            r#"env "x" { processes = { p = { path = "/p", run = "r", runner = "nope" } } }"#,
        )
        .await;
        assert!(text.contains("process `p`"), "{text}");
        assert!(text.contains("unknown runner `nope`"), "{text}");
    }

    #[tokio::test]
    async fn unknown_env_runner_is_rejected() {
        let text = failure(r#"env "x" { runner = "nope" }"#).await;
        assert!(text.contains("unknown runner `nope`"), "{text}");
    }

    #[tokio::test]
    async fn unknown_kind_is_rejected() {
        let text = failure(r#"service "s" { kind = "ghost" }"#).await;
        assert!(text.contains("unknown kind `ghost`"), "{text}");
    }

    #[tokio::test]
    async fn unknown_require_is_rejected() {
        let text = failure(r#"env "x" { requires = { "ghost" } }"#).await;
        assert!(text.contains("requires `ghost`"), "{text}");
    }

    #[tokio::test]
    async fn requires_accepts_other_envs() {
        let fixture = Fixture::new().await;
        let config = fixture
            .build_one(r#"env "a" {} env "b" { requires = { "a" } }"#)
            .await
            .unwrap();
        assert_eq!(config.envs["b"].requires, vec!["a".to_string()]);
    }

    #[tokio::test]
    async fn service_options_are_checked_against_the_kind() {
        let text = failure(r#"service "s" { kind = "pgstub", colour = "red" }"#).await;
        assert!(text.contains("unknown key `colour`"), "{text}");
    }

    #[tokio::test]
    async fn service_keeps_only_options_in_its_table() {
        let fixture = Fixture::new().await;
        let config = fixture.build_one(SERVICES).await.unwrap();
        let service = &config.services["keycloak"];
        assert!(service.shared);
        assert!(!service.keep);
        assert_eq!(service.kind, "idstub");
        assert_eq!(service.options.get::<i64>("port").unwrap(), 8080);
        assert!(!service.options.contains_key("kind").unwrap());
    }

    #[tokio::test]
    async fn plugin_settings_are_checked_against_the_plugin_schema() {
        let text = failure(r#"env "x" { tmux = { windows = {}, extra = 1 } }"#).await;
        assert!(text.contains("unknown key `extra`"), "{text}");
    }

    #[tokio::test]
    async fn relative_paths_resolve_against_the_declaring_file_then_the_process_path() {
        let fixture = Fixture::new().await;
        let config = fixture
            .build_one(
                r#"env "x" { processes = { p = {
                    path = "api", run = "r", env_file = { ".env", "/abs/.env" },
                } } }"#,
            )
            .await
            .unwrap();
        let process = &config.envs["x"].processes["p"];
        let api = fixture.dir.path().join("repo/api");
        assert_eq!(process.path, api);
        assert_eq!(
            process.env_files,
            vec![api.join(".env"), PathBuf::from("/abs/.env")]
        );
    }

    #[tokio::test]
    async fn defaults_apply_when_keys_are_absent() {
        let fixture = Fixture::new().await;
        let config = fixture
            .build_one(r#"env "x" { processes = { p = { path = "/p", run = "r" } } }"#)
            .await
            .unwrap();
        let process = &config.envs["x"].processes["p"];
        assert_eq!(process.grace, Duration::from_secs(10));
        assert!(process.ready.is_none());
        assert!(matches!(&process.vars, Vars::Table(vars) if vars.is_empty()));
        assert_eq!(config.settings.runner, "background");
    }

    #[tokio::test]
    async fn stop_grace_is_read_in_seconds() {
        let fixture = Fixture::new().await;
        let config = fixture
            .build_one(
                r#"env "x" { processes = { p = { path = "/p", run = "r", stop_grace = 2.5 } } }"#,
            )
            .await
            .unwrap();
        assert_eq!(
            config.envs["x"].processes["p"].grace,
            Duration::from_millis(2500)
        );
    }

    #[tokio::test]
    async fn settings_runner_must_exist() {
        let fixture = Fixture::new().await;
        let config = fixture
            .build_one(r#"settings { runner = "tmux" }"#)
            .await
            .unwrap();
        assert_eq!(config.settings.runner, "tmux");
        let text = failure(r#"settings { runner = "nope" }"#).await;
        assert!(text.contains("unknown runner `nope`"), "{text}");
    }

    #[tokio::test]
    async fn formats_commands_and_hooks_belong_to_the_config_plugin() {
        let fixture = Fixture::new().await;
        let config = fixture
            .build_one(
                r#"format "f" { render = function() end }
                command "c" { help = "h", run = function() end }
                hook "after_up" (function() end)"#,
            )
            .await
            .unwrap();
        assert_eq!(config.formats["f"].plugin, "config");
        assert_eq!(config.commands["c"].help, "h");
        assert_eq!(config.hooks[0].hook, "after_up");
        assert_eq!(config.hooks[0].plugin, "config");
    }

    #[tokio::test]
    async fn unknown_hook_event_lists_accepted_events() {
        let text = failure(r#"hook "sometime" (function() end)"#).await;
        assert!(text.contains("after_down"), "{text}");
    }

    #[tokio::test]
    async fn include_records_the_listing_file() {
        let fixture = Fixture::new().await;
        let sink = Declarations::new();
        let path = fixture.dir.path().join("init.lua");
        std::fs::write(&path, r#"include { "~/a", "b" }"#).unwrap();
        evaluate_file(&fixture.lua, &path, &sink).await.unwrap();
        assert_eq!(
            sink.includes(),
            vec![(path.clone(), "~/a".to_string()), (path, "b".to_string())]
        );
    }

    #[tokio::test]
    async fn exec_at_top_level_fails_with_the_loading_message() {
        let text = failure(r#"coxia.exec({ "true" })"#).await;
        assert!(
            text.contains("isn't available while the configuration or a plugin is loading"),
            "{text}"
        );
        assert!(text.contains("init.lua"), "{text}");
    }

    #[tokio::test]
    async fn env_and_service_share_no_name() {
        let text = failure(r#"service "x" { kind = "plain" } env "x" {}"#).await;
        assert!(text.contains("env and service `x`"), "{text}");
    }

    #[tokio::test]
    async fn service_cannot_be_named_like_an_env_key() {
        let text = failure(r#"service "logs" { kind = "plain" }"#).await;
        assert!(text.contains("service `logs`"), "{text}");
    }

    #[tokio::test]
    async fn service_cannot_be_named_like_a_plugin_with_env_settings() {
        let text = failure(r#"service "tmux" { kind = "plain" }"#).await;
        assert!(text.contains("service `tmux`"), "{text}");
        assert!(text.contains("<plugin tmux>"), "{text}");
    }

    #[tokio::test]
    async fn required_files_are_the_origin_of_their_declarations() {
        let fixture = Fixture::new().await;
        let envs = fixture.dir.path().join("repo/envs");
        std::fs::create_dir_all(&envs).unwrap();
        std::fs::write(
            envs.join("x.lua"),
            r#"env "x" { processes = { p = { path = "rel", run = "r" } } }
            env "dup" {}"#,
        )
        .unwrap();
        let pattern = format!("{}/repo/envs/?.lua;", fixture.dir.path().display());
        let init = format!(
            r#"package.path = "{pattern}" .. package.path
            require "x"
            env "dup" {{}}"#
        );
        let err = fixture.build_one(&init).await.unwrap_err().to_string();
        assert!(err.contains("envs/x.lua"), "{err}");
        assert!(err.contains("init.lua"), "{err}");

        let sink = Declarations::new();
        let init = fixture.dir.path().join("repo/init2.lua");
        std::fs::write(
            &init,
            format!(r#"package.path = "{pattern}" .. package.path package.loaded.x = nil require "x" env "dup2" {{}}"#),
        )
        .unwrap();
        evaluate_file(&fixture.lua, &init, &sink).await.unwrap();
        let config = build_config(
            sink,
            &fixture.registry,
            &fixture.paths,
            &SeedSource::default(),
        )
        .unwrap();
        assert_eq!(config.envs["x"].processes["p"].path, envs.join("rel"));
    }

    #[tokio::test]
    async fn rule_builds_an_instance_for_the_nearest_matched_dir() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/My-keycloak/src/login");
        let code = theme_rule(
            &root,
            r#"return { groups = { m.name }, vars = { DIR = m.dir } }"#,
        );
        let config = fixture.build_in(&cwd, &code).await.unwrap();
        let matched = root.join("work/My-keycloak");
        let env = &config.envs["kc:my-keycloak"];
        assert_eq!(env.groups, vec!["My-keycloak".to_string()]);
        assert!(
            matches!(&env.vars, Vars::Table(vars) if vars["DIR"] == matched.display().to_string())
        );
        assert_eq!(env.origin, root.join("repo/init.lua"));
        assert_eq!(env.base_dir, matched);
        assert_eq!(
            env.rule,
            Some(RuleOrigin {
                rule: "kc".into(),
                dir: matched
            })
        );
        assert!(config.rules.contains_key("kc"));
    }

    #[tokio::test]
    async fn rule_builds_nothing_outside_its_applies() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let code = theme_rule(&root, "return {}");
        let config = fixture.build_in(&root, &code).await.unwrap();
        assert!(config.envs.is_empty());
    }

    #[tokio::test]
    async fn registered_instances_of_declared_rules_are_built() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let dir = fixture.made_dir("elsewhere/b-keycloak");
        let code = theme_rule(&root, "return {}");
        let seeds = SeedSource {
            cwd: root.clone(),
            registered: vec![
                RuleOrigin {
                    rule: "kc".into(),
                    dir: dir.clone(),
                },
                RuleOrigin {
                    rule: "gone".into(),
                    dir,
                },
            ],
            live: BTreeSet::from(["kc:b-keycloak".to_string()]),
        };
        let config = fixture
            .build_seeded(&[("init.lua", &code)], &seeds)
            .await
            .unwrap();
        let names: Vec<&String> = config.envs.keys().collect();
        assert_eq!(names, vec!["kc:b-keycloak"]);
    }

    #[tokio::test]
    async fn rule_env_cannot_set_applies() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak");
        let code = theme_rule(&root, r#"return { applies = { "/x" } }"#);
        let err = fixture.build_in(&cwd, &code).await.unwrap_err();
        assert!(matches!(err, ConfigError::Rule { .. }), "{err}");
        let text = err.to_string();
        assert!(text.contains("`applies`"), "{text}");
    }

    #[tokio::test]
    async fn rule_env_error_names_rule_file_and_dir() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak");
        let code = theme_rule(&root, r#"error("boom")"#);
        let err = fixture.build_in(&cwd, &code).await.unwrap_err();
        assert!(matches!(err, ConfigError::Rule { .. }), "{err}");
        let text = err.to_string();
        assert!(text.contains("rule `kc`"), "{text}");
        assert!(text.contains("repo/init.lua"), "{text}");
        assert!(text.contains(&cwd.display().to_string()), "{text}");
        assert!(text.contains("boom"), "{text}");
    }

    #[tokio::test]
    async fn rule_env_can_only_declare() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak");
        let code = theme_rule(&root, r#"coxia.exec({ "true" }) return {}"#);
        let text = fixture.build_in(&cwd, &code).await.unwrap_err().to_string();
        assert!(
            text.contains("isn't available while the configuration or a plugin is loading"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn rule_env_must_return_a_table() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak");
        let code = theme_rule(&root, r#"return "nope""#);
        let err = fixture.build_in(&cwd, &code).await.unwrap_err();
        assert!(matches!(err, ConfigError::Rule { .. }), "{err}");
        assert!(err.to_string().contains("must return a table"), "{err}");
    }

    #[tokio::test]
    async fn rule_env_is_checked_like_an_env_body() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak");
        let code = theme_rule(&root, r#"return { proceses = {} }"#);
        let err = fixture.build_in(&cwd, &code).await.unwrap_err();
        assert!(matches!(err, ConfigError::Rule { .. }), "{err}");
        let text = err.to_string();
        assert!(text.contains("unknown key `proceses`"), "{text}");
        let accepted = text.split("accepted: ").nth(1).unwrap();
        assert!(accepted.starts_with("groups, logs, processes"), "{text}");
    }

    #[tokio::test]
    async fn requires_a_rule_is_rejected() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        for required in ["kc", "kc:a-keycloak"] {
            let code = format!(
                r#"{} env "x" {{ requires = {{ "{required}" }} }}"#,
                theme_rule(&root, "return {}")
            );
            let err = fixture.build_one(&code).await.unwrap_err();
            assert!(matches!(err, ConfigError::RequiresRule { .. }), "{err}");
            let text = err.to_string();
            assert!(text.contains(&format!("`{required}`")), "{text}");
            assert!(text.contains("requiring a rule is not supported"), "{text}");
        }
    }

    #[tokio::test]
    async fn relative_process_path_resolves_against_the_matched_dir() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak/src");
        let code = theme_rule(
            &root,
            r#"return { processes = {
                p = { path = ".", run = "r", env_file = ".env" },
                q = { path = "sub", run = "r" },
            } }"#,
        );
        let config = fixture.build_in(&cwd, &code).await.unwrap();
        let matched = root.join("work/a-keycloak");
        let processes = &config.envs["kc:a-keycloak"].processes;
        assert_eq!(processes["p"].path, matched.join("."));
        assert_eq!(processes["p"].env_files, vec![matched.join("./.env")]);
        assert_eq!(processes["q"].path, matched.join("sub"));
    }

    #[tokio::test]
    async fn rule_names_are_env_names_without_colons() {
        let fixture = Fixture::new().await;
        for name in ["k:c", "Kc", ""] {
            let code = format!(r#"rule "{name}" {{ applies = {{}}, env = function() end }}"#);
            let err = fixture.build_one(&code).await.unwrap_err();
            assert!(matches!(err, ConfigError::BadRuleName { .. }), "{err}");
            assert!(err.to_string().contains(&format!("`{name}`")), "{err}");
        }
    }

    #[tokio::test]
    async fn rule_takes_applies_and_env_only() {
        let text =
            failure(r#"rule "kc" { applies = {}, env = function() end, groups = {} }"#).await;
        assert!(text.contains("unknown key `groups`"), "{text}");
        let text = failure(r#"rule "kc" { applies = {} }"#).await;
        assert!(text.contains("env"), "{text}");
    }

    #[tokio::test]
    async fn rule_and_env_share_no_name() {
        let text = failure(r#"rule "x" { applies = {}, env = function() end } env "x" {}"#).await;
        assert!(text.contains("env and rule `x`"), "{text}");
        let text = failure(
            r#"rule "x" { applies = {}, env = function() end }
            rule "x" { applies = {}, env = function() end }"#,
        )
        .await;
        assert!(text.contains("rule `x`"), "{text}");
    }

    #[tokio::test]
    async fn env_named_under_a_rule_prefix_is_rejected() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let code = format!(
            r#"{} env "kc:a-keycloak" {{}} env "x" {{ requires = {{ "kc:a-keycloak" }} }}"#,
            theme_rule(&root, "return {}")
        );
        let err = fixture.build_one(&code).await.unwrap_err();
        assert!(matches!(err, ConfigError::EnvUnderRule { .. }), "{err}");
        let text = err.to_string();
        assert!(text.contains("env `kc:a-keycloak`"), "{text}");
        assert!(text.contains("rule `kc`"), "{text}");
        assert!(text.contains("repo/init.lua"), "{text}");
        let config = fixture
            .build_one(&format!(
                r#"{} env "kcx:a" {{}}"#,
                theme_rule(&root, "return {}")
            ))
            .await
            .unwrap();
        assert!(config.envs.contains_key("kcx:a"));
    }

    #[tokio::test]
    async fn two_dirs_making_one_instance_name_are_rejected_naming_both() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let here = fixture.made_dir("work/a-keycloak");
        let other = fixture.made_dir("work/A-Keycloak");
        let seeds = SeedSource {
            cwd: here.clone(),
            registered: vec![RuleOrigin {
                rule: "kc".into(),
                dir: other.clone(),
            }],
            live: BTreeSet::from(["kc:a-keycloak".to_string()]),
        };
        let code = theme_rule(&root, "return {}");
        let err = fixture
            .build_seeded(&[("init.lua", &code)], &seeds)
            .await
            .unwrap_err();
        assert!(matches!(err, ConfigError::InstanceClash { .. }), "{err}");
        let text = err.to_string();
        assert!(text.contains(&here.display().to_string()), "{text}");
        assert!(text.contains(&other.display().to_string()), "{text}");
    }

    #[tokio::test]
    async fn instance_mapping_to_an_env_name_is_rejected() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak");
        let code = format!(
            r#"{} env "kc-a-keycloak" {{}}"#,
            theme_rule(&root, "return {}")
        );
        let err = fixture.build_in(&cwd, &code).await.unwrap_err();
        assert!(matches!(err, ConfigError::EnvNameClash { .. }), "{err}");
        assert!(
            err.to_string().contains("both map to `kc-a-keycloak`"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn rule_env_cannot_declare() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak");
        let calls = [
            ("env", r#"env "hidden" {}"#),
            ("service", r#"service "svc" { kind = "plain" }"#),
            ("include", r#"include { "/nonexistent" }"#),
            (
                "rule",
                r#"rule "r2" { applies = {}, env = function() end }"#,
            ),
            ("hook", r#"hook "after_up" (function() end)"#),
            ("settings", r#"settings { runner = "tmux" }"#),
        ];
        for (call, body) in calls {
            let code = theme_rule(&root, &format!("{body} return {{}}"));
            let err = fixture.build_in(&cwd, &code).await.unwrap_err();
            assert!(matches!(err, ConfigError::Rule { .. }), "{err}");
            let text = err.to_string();
            assert!(
                text.contains(&format!(
                    "`{call}` cannot be called inside a rule's env function"
                )),
                "{text}"
            );
        }
    }

    #[tokio::test]
    async fn rule_env_runs_while_loading_and_leaves_the_phase_as_it_was() {
        let fixture = Fixture::new().await;
        let root = fixture.root();
        let cwd = fixture.made_dir("work/a-keycloak");
        let seeds = SeedSource {
            cwd,
            registered: Vec::new(),
            live: BTreeSet::new(),
        };
        let phase = || *fixture.lua.app_data_ref::<crate::lua::Phase>().unwrap();
        for (body, fails) in [("return {}", false), (r#"coxia.exec({ "true" })"#, true)] {
            let sink = Declarations::new();
            let path = root.join("repo/init.lua");
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, theme_rule(&root, body)).unwrap();
            evaluate_file(&fixture.lua, &path, &sink).await.unwrap();
            crate::lua::set_phase(&fixture.lua, crate::lua::Phase::Running);
            let built = build_config(sink, &fixture.registry, &fixture.paths, &seeds);
            assert_eq!(built.is_err(), fails, "{body}");
            if let Err(err) = built {
                assert!(err.to_string().contains("while the configuration"), "{err}");
            }
            assert_eq!(phase(), crate::lua::Phase::Running, "{body}");
        }
    }
}
