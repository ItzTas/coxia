use std::time::Duration;

use mlua::{Lua, LuaSerdeExt, Table, Value};

use super::proc::{ProcHandle, SpawnSpec, alive, identify, spawn, stop};
use super::{LuaCtx, require_running};

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let proc = lua.create_table()?;
    proc.set(
        "spawn",
        lua.create_async_function(|lua, spec: Value| async move {
            require_running(&lua, "proc.spawn")?;
            let spec: SpawnSpec = lua.from_value(spec)?;
            let exe = lua
                .app_data_ref::<LuaCtx>()
                .ok_or_else(|| mlua::Error::external("missing Lua context"))?
                .exe
                .clone();
            let handle = spawn(&spec, &exe).await.map_err(mlua::Error::external)?;
            lua.to_value(&handle)
        })?,
    )?;
    proc.set(
        "alive",
        lua.create_function(|lua, handle: Value| {
            require_running(lua, "proc.alive")?;
            let handle: ProcHandle = lua.from_value(handle)?;
            Ok(alive(&handle))
        })?,
    )?;
    proc.set(
        "identify",
        lua.create_function(|lua, pid: i32| {
            require_running(lua, "proc.identify")?;
            identify(pid)
                .map(|handle| lua.to_value(&handle))
                .transpose()
        })?,
    )?;
    proc.set(
        "stop",
        lua.create_async_function(|lua, (handle, grace_secs): (Value, f64)| async move {
            require_running(&lua, "proc.stop")?;
            let handle: ProcHandle = lua.from_value(handle)?;
            let grace = Duration::from_secs_f64(grace_secs.max(0.0));
            stop(&handle, grace).await.map_err(mlua::Error::external)
        })?,
    )?;
    Ok(proc)
}

#[cfg(test)]
mod tests {
    use crate::lua::test_support::running_runtime;

    #[tokio::test]
    async fn spawn_alive_and_stop_round_trip_through_lua() {
        let (lua, dir) = running_runtime();
        lua.globals()
            .set("cwd", dir.path().display().to_string())
            .unwrap();
        lua.globals()
            .set("log", dir.path().join("p.log").display().to_string())
            .unwrap();
        let (before, after): (bool, bool) = lua
            .load(
                r#"
                local h = coxia.proc.spawn{ run = "sleep 300", cwd = cwd, vars = {}, log = log }
                local before = coxia.proc.alive(h)
                coxia.proc.stop(h, 2)
                return before, coxia.proc.alive(h)
                "#,
            )
            .eval_async()
            .await
            .unwrap();
        assert!(before);
        assert!(!after);
    }

    #[tokio::test]
    async fn identify_describes_a_group_leader_and_nothing_else() {
        use std::os::unix::process::CommandExt;
        let (lua, _dir) = running_runtime();
        let mut leader = std::process::Command::new("sleep")
            .arg("30")
            .process_group(0)
            .spawn()
            .unwrap();
        let mut member = std::process::Command::new("sleep")
            .arg("30")
            .spawn()
            .unwrap();
        lua.globals().set("leader", leader.id() as i64).unwrap();
        lua.globals().set("member", member.id() as i64).unwrap();
        let (is_leader, ticks, member_is_nil, missing): (bool, bool, bool, bool) = lua
            .load(
                r#"
                local h = coxia.proc.identify(leader)
                return h.pgid == leader, h.start_ticks > 0,
                    coxia.proc.identify(member) == nil, coxia.proc.identify(2147483000) == nil
                "#,
            )
            .eval_async()
            .await
            .unwrap();
        let _ = leader.kill();
        let _ = member.kill();
        let _ = leader.wait();
        let _ = member.wait();
        assert!(is_leader && ticks && member_is_nil && missing);
    }
}
