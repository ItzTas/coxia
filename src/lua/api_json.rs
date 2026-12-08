use mlua::serde::SerializeOptions;
use mlua::{Lua, LuaSerdeExt, Table, Value};

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let json = lua.create_table()?;
    json.set(
        "encode",
        lua.create_function(|lua, value: Value| {
            let parsed: serde_json::Value = lua.from_value(value)?;
            serde_json::to_string(&parsed).map_err(mlua::Error::external)
        })?,
    )?;
    json.set(
        "array",
        lua.create_function(|lua, table: Option<Table>| {
            let table = match table {
                Some(table) => table,
                None => lua.create_table()?,
            };
            table.set_metatable(Some(lua.array_metatable()))?;
            Ok(table)
        })?,
    )?;
    json.set(
        "decode",
        lua.create_function(|lua, text: String| {
            let parsed: serde_json::Value =
                serde_json::from_str(&text).map_err(mlua::Error::external)?;
            let options = SerializeOptions::new()
                .serialize_none_to_null(false)
                .serialize_unit_to_null(false);
            lua.to_value_with(&parsed, options)
        })?,
    )?;
    Ok(json)
}
