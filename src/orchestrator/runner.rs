use mlua::{LuaSerdeExt, Table};
use std::path::Path;

use crate::app::App;
use crate::config::{EnvDef, ProcessDef};
use crate::lua::LuaCtx;
use crate::plugins::{PluginError, RunnerImpl, call};
use crate::state::{EnvState, StateStore};

use super::containers::containers_alive;
use super::types::RunnerError;

pub struct Runners<'a> {
    app: &'a App,
    store: &'a StateStore,
}

fn lua_error(plugin: &str) -> impl FnOnce(mlua::Error) -> PluginError {
    let plugin = plugin.to_string();
    |source| PluginError::Lua { plugin, source }
}

pub fn plugin_context(
    app: &App,
    store: &StateStore,
    plugin: &str,
    env: Option<&str>,
) -> Result<Table, PluginError> {
    let lua = &app.lua;
    let exe = lua
        .app_data_ref::<LuaCtx>()
        .map(|ctx| ctx.exe.display().to_string())
        .unwrap_or_default();
    let table = lua.create_table().map_err(lua_error(plugin))?;
    table.set("exe", exe).map_err(lua_error(plugin))?;
    table
        .set("home", app.paths.home.display().to_string())
        .map_err(lua_error(plugin))?;
    table
        .set("state_dir", app.paths.state_dir.display().to_string())
        .map_err(lua_error(plugin))?;
    if let Some(env) = env {
        table.set("env", env).map_err(lua_error(plugin))?;
        if let Some(def) = app.config.envs.get(env) {
            let base = def.origin.parent().unwrap_or(Path::new("."));
            table
                .set("base_dir", base.display().to_string())
                .map_err(lua_error(plugin))?;
            if let Some(settings) = def.plugin_settings.get(plugin) {
                table
                    .set("settings", settings.clone())
                    .map_err(lua_error(plugin))?;
            }
        }
    }
    let store = lua
        .create_userdata(store.plugin_store(plugin))
        .map_err(lua_error(plugin))?;
    table.set("store", store).map_err(lua_error(plugin))?;
    Ok(table)
}

pub fn runner_for(app: &App, env: &EnvDef, def: &ProcessDef) -> String {
    def.runner
        .clone()
        .or_else(|| env.runner.clone())
        .unwrap_or_else(|| app.config.settings.runner.clone())
}

impl<'a> Runners<'a> {
    pub fn new(app: &'a App, store: &'a StateStore) -> Runners<'a> {
        Runners { app, store }
    }

    fn find(&self, name: &str) -> Result<&'a RunnerImpl, RunnerError> {
        self.app
            .registry
            .runners
            .get(name)
            .ok_or_else(|| RunnerError::Unknown(name.to_string()))
    }

    fn function(&self, runner: &RunnerImpl, name: &str) -> Result<mlua::Function, PluginError> {
        runner.table.get(name).map_err(lua_error(&runner.plugin))
    }

    fn context(&self, plugin: &str, env: Option<&str>) -> Result<Table, PluginError> {
        plugin_context(self.app, self.store, plugin, env)
    }

    pub async fn start(&self, name: &str, proc: Table) -> Result<serde_json::Value, RunnerError> {
        let runner = self.find(name)?;
        let env = proc
            .get::<Option<String>>("env")
            .map_err(lua_error(&runner.plugin))?;
        let ctx = self.context(&runner.plugin, env.as_deref())?;
        let start = self.function(runner, "start")?;
        let handle: mlua::Value = call(&start, &runner.plugin, "start", (proc, ctx)).await?;
        let json = self
            .app
            .lua
            .from_value(handle)
            .map_err(lua_error(&runner.plugin))?;
        Ok(json)
    }

    pub async fn stop(
        &self,
        name: &str,
        handle: &serde_json::Value,
        grace_secs: u64,
    ) -> Result<(), RunnerError> {
        let runner = self.find(name)?;
        let ctx = self.context(&runner.plugin, None)?;
        let stop = self.function(runner, "stop")?;
        let handle = self.handle(runner, handle)?;
        call::<()>(&stop, &runner.plugin, "stop", (handle, grace_secs, ctx)).await?;
        Ok(())
    }

    pub async fn alive(&self, name: &str, handle: &serde_json::Value) -> Result<bool, RunnerError> {
        let runner = self.find(name)?;
        let ctx = self.context(&runner.plugin, None)?;
        let alive = self.function(runner, "alive")?;
        let handle = self.handle(runner, handle)?;
        Ok(call(&alive, &runner.plugin, "alive", (handle, ctx)).await?)
    }

    pub async fn env_alive(&self, state: &EnvState) -> Result<bool, RunnerError> {
        if self.processes_alive(state).await? {
            return Ok(true);
        }
        Ok(containers_alive(&self.app.paths.state_dir, state).await?)
    }

    pub async fn host_live(&self, state: &EnvState) -> Result<bool, RunnerError> {
        let has_processes = state.nodes.values().any(|node| node.runner.is_some());
        if !has_processes {
            return Ok(true);
        }
        self.processes_alive(state).await
    }

    async fn processes_alive(&self, state: &EnvState) -> Result<bool, RunnerError> {
        for node in state.nodes.values() {
            let Some(runner) = &node.runner else {
                continue;
            };
            if node.handle.is_null() {
                continue;
            }
            match self.alive(runner, &node.handle).await {
                Ok(true) => return Ok(true),
                Ok(false) | Err(RunnerError::Unknown(_)) => {}
                Err(err) => return Err(err),
            }
        }
        Ok(false)
    }

    pub async fn env_live(&self, env: &str) -> Result<bool, RunnerError> {
        let state = self.store.read_env(env).map_err(RunnerError::State)?;
        match state {
            Some(state) => self.env_alive(&state).await,
            None => Ok(false),
        }
    }

    fn handle(
        &self,
        runner: &RunnerImpl,
        handle: &serde_json::Value,
    ) -> Result<mlua::Value, PluginError> {
        self.app
            .lua
            .to_value(handle)
            .map_err(lua_error(&runner.plugin))
    }
}
