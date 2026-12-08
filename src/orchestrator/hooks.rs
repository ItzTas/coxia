use mlua::Table;

use crate::app::App;
use crate::config::EnvDef;
use crate::plugins::{PluginError, call};
use crate::state::StateStore;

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

fn env_table(app: &App, def: &EnvDef) -> mlua::Result<Table> {
    let lua = &app.lua;
    let processes = lua.create_table()?;
    for process in def.processes.values() {
        let entry = lua.create_table()?;
        entry.set("path", process.path.display().to_string())?;
        entry.set("runner", runner_for(app, def, process))?;
        processes.set(process.name.as_str(), entry)?;
    }
    let settings = lua.create_table()?;
    for (plugin, table) in &def.plugin_settings {
        settings.set(plugin.as_str(), table.clone())?;
    }
    let env = lua.create_table()?;
    env.set("name", def.name.as_str())?;
    env.set("processes", processes)?;
    env.set("settings", settings)?;
    Ok(env)
}

pub async fn run_hooks(
    app: &App,
    store: &StateStore,
    event: HookEvent,
    env: &str,
) -> Result<(), PluginError> {
    let Some(def) = app.config.envs.get(env) else {
        return Ok(());
    };
    let name = event.name();
    let hooks = app
        .registry
        .hooks
        .iter()
        .chain(&app.config.hooks)
        .filter(|hook| hook.hook == name);
    for hook in hooks {
        let lua_error = |source| PluginError::Lua {
            plugin: hook.plugin.clone(),
            source,
        };
        let table = env_table(app, def).map_err(lua_error)?;
        let ctx = plugin_context(app, store, &hook.plugin, Some(env))?;
        call::<()>(
            &hook.function,
            &hook.plugin,
            &format!("hooks.{name}"),
            (table, ctx),
        )
        .await?;
    }
    Ok(())
}
