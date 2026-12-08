use mlua::{Lua, Table};

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let log = lua.create_table()?;
    for name in ["info", "warn"] {
        log.set(
            name,
            lua.create_function(|_, message: String| {
                eprintln!("coxia: {message}");
                Ok(())
            })?,
        )?;
    }
    Ok(log)
}
