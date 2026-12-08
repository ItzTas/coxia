use mlua::{Function, Lua, Table, Value};

use super::api_fs::checked_in_config;

fn render(lua: &Lua, (path, vars): (String, Option<Table>)) -> mlua::Result<String> {
    let resolved = checked_in_config(lua, &path)?;
    let source = std::fs::read_to_string(&resolved)
        .map_err(|err| mlua::Error::external(format!("render: cannot read {path}: {err}")))?;
    let env = lua.create_table()?;
    if let Some(vars) = vars {
        for pair in vars.pairs::<Value, Value>() {
            let (key, value) = pair?;
            env.set(key, value)?;
        }
    }
    let fallback = lua.create_table()?;
    fallback.set("__index", lua.globals())?;
    env.set_metatable(Some(fallback))?;
    let output: Value = lua
        .load(source)
        .set_name(format!("@{path}"))
        .set_environment(env)
        .eval()?;
    match output {
        Value::String(text) => Ok(text.to_str()?.to_owned()),
        other => Err(mlua::Error::external(format!(
            "render: template {path:?} must return a string, got {}",
            other.type_name()
        ))),
    }
}

pub fn install(lua: &Lua) -> mlua::Result<Function> {
    lua.create_function(render)
}
