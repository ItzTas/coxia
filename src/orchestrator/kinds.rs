use std::path::Path;

use mlua::{Lua, Table, Value};

use crate::app::App;
use crate::compose::project_name;
use crate::config::ServiceDef;
use crate::graph::used_owner;
use crate::lua::LuaCtx;
use crate::plugins::{KindImpl, PluginError};
use crate::state::StateStore;

use super::runner::plugin_context;

pub struct KindCall {
    pub svc: Table,
    pub c: Value,
    pub ctx: Table,
    pub kind: KindImpl,
    pub owner_env: String,
}

fn lua_error(plugin: &str) -> impl FnOnce(mlua::Error) -> PluginError {
    let plugin = plugin.to_string();
    |source| PluginError::Lua { plugin, source }
}

pub(super) fn kind_args(
    app: &App,
    store: &StateStore,
    def: &ServiceDef,
    kind: &KindImpl,
    env: &str,
) -> Result<(Table, Table), PluginError> {
    let build = || -> mlua::Result<Table> {
        let svc = app.lua.create_table()?;
        svc.set("name", def.name.as_str())?;
        svc.set("options", def.options.clone())?;
        svc.set("project", project_name(def, env))?;
        svc.set("shared", def.shared)?;
        Ok(svc)
    };
    let svc = build().map_err(lua_error(&kind.plugin))?;
    let ctx = plugin_context(app, store, &kind.plugin, Some(env))?;
    Ok((svc, ctx))
}

pub fn set_snapshot_dir(lua: &Lua, ctx: &Table, dir: &Path) -> mlua::Result<()> {
    let lua_ctx = lua
        .app_data_ref::<LuaCtx>()
        .ok_or_else(|| mlua::Error::external("missing Lua context"))?;
    let mut roots = lua_ctx.allowed_roots.borrow_mut();
    if !roots.iter().any(|root| root == dir) {
        roots.push(dir.to_path_buf());
    }
    ctx.set("snapshot_dir", dir.display().to_string())
}

fn contribution_of(app: &App, env: &str, service: &str) -> Option<Table> {
    app.config
        .envs
        .get(env)?
        .contributions
        .get(service)
        .cloned()
}

pub fn kind_call(
    app: &App,
    store: &StateStore,
    service: &str,
    env: &str,
) -> Result<KindCall, PluginError> {
    kind_call_with(app, store, service, env, |_| Ok(()))
}

pub fn kind_call_with(
    app: &App,
    store: &StateStore,
    service: &str,
    env: &str,
    extra: impl FnOnce(&Table) -> mlua::Result<()>,
) -> Result<KindCall, PluginError> {
    let unknown = |what: &str, name: &str| PluginError::Unknown {
        what: what.to_string(),
        name: name.to_string(),
    };
    let def = app
        .config
        .services
        .get(service)
        .ok_or_else(|| unknown("service", service))?;
    let kind = app
        .registry
        .kinds
        .get(&def.kind)
        .ok_or_else(|| unknown("kind", &def.kind))?;
    let own = contribution_of(app, env, service);
    let owner_env = own
        .as_ref()
        .and_then(used_owner)
        .unwrap_or_else(|| env.to_string());
    let resolved = if owner_env == env {
        own
    } else {
        contribution_of(app, &owner_env, service)
    };
    let (svc, ctx) = kind_args(app, store, def, kind, &owner_env)?;
    extra(&ctx).map_err(lua_error(&kind.plugin))?;
    Ok(KindCall {
        svc,
        c: resolved.map_or(Value::Nil, Value::Table),
        ctx,
        kind: kind.clone(),
        owner_env,
    })
}
