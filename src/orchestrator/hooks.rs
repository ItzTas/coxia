use std::collections::BTreeMap;

use mlua::serde::{DeserializeOptions, SerializeOptions};
use mlua::{LuaSerdeExt, Table, Value};

use crate::app::App;
use crate::config::EnvDef;
use crate::plugins::{HookImpl, PluginError, call};
use crate::state::{EnvSnapshot, ProcessSnapshot, StateStore};

use super::runner::{plugin_context, runner_for};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    BeforeUp,
    AfterUp,
    AfterDown,
}

impl HookEvent {
    fn name(self) -> &'static str {
        match self {
            HookEvent::BeforeUp => "before_up",
            HookEvent::AfterUp => "after_up",
            HookEvent::AfterDown => "after_down",
        }
    }
}

pub fn env_snapshot(app: &App, def: &EnvDef) -> Result<EnvSnapshot, PluginError> {
    let processes = def
        .processes
        .values()
        .map(|process| {
            let snapshot = ProcessSnapshot {
                path: process.path.clone(),
                runner: runner_for(app, def, process),
            };
            (process.name.clone(), snapshot)
        })
        .collect();
    let options = DeserializeOptions::new().deny_unsupported_types(false);
    let mut settings = BTreeMap::new();
    for (plugin, table) in &def.plugin_settings {
        let value = app
            .lua
            .from_value_with(Value::Table(table.clone()), options)
            .map_err(|source| PluginError::Lua {
                plugin: plugin.clone(),
                source,
            })?;
        settings.insert(plugin.clone(), value);
    }
    Ok(EnvSnapshot {
        processes,
        settings,
    })
}

fn env_table(app: &App, name: &str, snapshot: &EnvSnapshot) -> mlua::Result<Table> {
    let lua = &app.lua;
    let processes = lua.create_table()?;
    for (process, recorded) in &snapshot.processes {
        let entry = lua.create_table()?;
        entry.set("path", recorded.path.display().to_string())?;
        entry.set("runner", recorded.runner.as_str())?;
        processes.set(process.as_str(), entry)?;
    }
    let options = SerializeOptions::new().serialize_unit_to_null(false);
    let settings = lua.create_table()?;
    for (plugin, value) in &snapshot.settings {
        settings.set(plugin.as_str(), lua.to_value_with(value, options)?)?;
    }
    let env = lua.create_table()?;
    env.set("name", name)?;
    env.set("processes", processes)?;
    env.set("settings", settings)?;
    Ok(env)
}

fn matching(app: &App, event: HookEvent) -> impl Iterator<Item = &HookImpl> {
    app.registry
        .hooks
        .iter()
        .chain(&app.config.hooks)
        .filter(move |hook| hook.hook == event.name())
}

async fn call_hook(
    app: &App,
    store: &StateStore,
    hook: &HookImpl,
    (name, snapshot): (&str, &EnvSnapshot),
    event: HookEvent,
) -> Result<(), PluginError> {
    let lua_error = |source| PluginError::Lua {
        plugin: hook.plugin.clone(),
        source,
    };
    let table = env_table(app, name, snapshot).map_err(lua_error)?;
    let ctx = plugin_context(app, store, &hook.plugin, Some(name))?;
    call::<()>(
        &hook.function,
        &hook.plugin,
        &format!("hooks.{}", event.name()),
        (table, ctx),
    )
    .await
}

pub async fn run_hooks(
    app: &App,
    store: &StateStore,
    event: HookEvent,
    (name, snapshot): (&str, &EnvSnapshot),
) -> Result<(), PluginError> {
    for hook in matching(app, event) {
        call_hook(app, store, hook, (name, snapshot), event).await?;
    }
    Ok(())
}

pub async fn run_after_hooks(
    app: &App,
    store: &StateStore,
    event: HookEvent,
    envs: &[(String, EnvSnapshot)],
) -> Vec<String> {
    let mut failures = Vec::new();
    for (name, snapshot) in envs {
        for hook in matching(app, event) {
            if let Err(err) = call_hook(app, store, hook, (name, snapshot), event).await {
                failures.push(err.to_string());
            }
        }
    }
    failures
}
