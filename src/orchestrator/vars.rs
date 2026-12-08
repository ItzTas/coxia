use std::collections::BTreeMap;

use mlua::{Table, Value};

use crate::app::App;
use crate::config::{EnvDef, ProcessDef, Vars};
use crate::graph::used_owner;

use super::types::VarsError;

pub type Exports = BTreeMap<(String, String), Value>;

fn service_exports(app: &App, exports: &Exports, env: &EnvDef) -> mlua::Result<Table> {
    let table = app.lua.create_table()?;
    for name in env
        .requires
        .iter()
        .filter(|name| app.config.services.contains_key(*name))
    {
        let owner = env
            .contributions
            .get(name)
            .and_then(used_owner)
            .unwrap_or_else(|| env.name.clone());
        let value = exports
            .get(&(name.clone(), owner))
            .cloned()
            .unwrap_or(Value::Nil);
        table.set(name.as_str(), value)?;
    }
    Ok(table)
}

fn scope(app: &App, exports: &Exports, env: &EnvDef) -> mlua::Result<Table> {
    let scope = service_exports(app, exports, env)?;
    let required = app.lua.create_table()?;
    for other in env
        .requires
        .iter()
        .filter_map(|name| app.config.envs.get(name))
    {
        required.set(other.name.as_str(), service_exports(app, exports, other)?)?;
    }
    scope.set("env", required)?;
    Ok(scope)
}

fn text(value: Value) -> Option<String> {
    match value {
        Value::String(text) => text.to_str().ok().map(|text| text.to_string()),
        Value::Integer(number) => Some(number.to_string()),
        Value::Number(number) => Some(number.to_string()),
        Value::Boolean(flag) => Some(flag.to_string()),
        _ => None,
    }
}

async fn evaluate(
    vars: &Vars,
    scope: &Table,
    env: &str,
    process: &str,
) -> Result<BTreeMap<String, String>, VarsError> {
    let lua_error = |source| VarsError::Lua {
        env: env.to_string(),
        process: process.to_string(),
        source,
    };
    let function = match vars {
        Vars::Table(map) => return Ok(map.clone()),
        Vars::Function(function) => function,
    };
    let table: Option<Table> = function
        .call_async(scope.clone())
        .await
        .map_err(lua_error)?;
    let mut out = BTreeMap::new();
    let Some(table) = table else {
        return Ok(out);
    };
    for pair in table.pairs::<String, Value>() {
        let (key, value) = pair.map_err(lua_error)?;
        let value = text(value).ok_or_else(|| VarsError::BadValue {
            env: env.to_string(),
            process: process.to_string(),
            key: key.clone(),
        })?;
        out.insert(key, value);
    }
    Ok(out)
}

pub async fn resolve(
    app: &App,
    exports: &Exports,
    env: &EnvDef,
    process: &ProcessDef,
) -> Result<BTreeMap<String, String>, VarsError> {
    let scope = scope(app, exports, env).map_err(|source| VarsError::Lua {
        env: env.name.clone(),
        process: process.name.clone(),
        source,
    })?;
    let mut merged = evaluate(&env.vars, &scope, &env.name, &process.name).await?;
    merged.extend(evaluate(&process.vars, &scope, &env.name, &process.name).await?);
    Ok(merged)
}
