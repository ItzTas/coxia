use mlua::{Lua, Table};

use super::{LuaCtx, require_running};
use crate::state::StateStore;

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let state = lua.create_table()?;
    state.set(
        "envs",
        lua.create_function(|lua, ()| {
            require_running(lua, "state.envs")?;
            let dir = lua
                .app_data_ref::<LuaCtx>()
                .ok_or_else(|| mlua::Error::external("missing Lua context"))?
                .state_dir
                .clone();
            StateStore::at(&dir)
                .env_names()
                .map_err(|err| mlua::Error::external(format!("coxia.state.envs: {err}")))
        })?,
    )?;
    Ok(state)
}

#[cfg(test)]
mod tests {
    use crate::lua::test_support::running_runtime;

    #[test]
    fn envs_lists_the_envs_with_a_state_file() {
        let (lua, dir) = running_runtime();
        let envs = dir.path().join("state/envs");
        std::fs::create_dir_all(&envs).unwrap();
        for file in ["b.json", "a.json", ".a.json.7.tmp"] {
            std::fs::write(envs.join(file), "{}").unwrap();
        }
        let names: Vec<String> = lua.load("return coxia.state.envs()").eval().unwrap();
        assert_eq!(names, ["a", "b"]);
    }
}
