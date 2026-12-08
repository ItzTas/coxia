use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;

use super::{LuaCtx, require_running};
use crate::compose::{ComposeProject, env_project, exec, shared_project};

#[derive(Debug, Default, Deserialize)]
struct ExecOpts {
    stdin: Option<String>,
    env: Option<String>,
}

fn failure(message: String) -> mlua::Error {
    mlua::Error::external(format!("coxia.compose.exec: {message}"))
}

fn project(lua: &Lua, service: &str, env: Option<&str>) -> mlua::Result<ComposeProject> {
    let ctx = lua
        .app_data_ref::<LuaCtx>()
        .ok_or_else(|| mlua::Error::external("missing Lua context"))?;
    let shared = *ctx
        .services
        .borrow()
        .get(service)
        .ok_or_else(|| failure(format!("unknown service `{service}`")))?;
    let name = match (shared, env) {
        (true, _) => shared_project(),
        (false, Some(env)) => env_project(env),
        (false, None) => {
            return Err(failure(format!(
                "`{service}` runs once per env that requires it, pass opts.env"
            )));
        }
    };
    ComposeProject::open(&ctx.state_dir, &name).map_err(mlua::Error::external)
}

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let compose = lua.create_table()?;
    compose.set(
        "exec",
        lua.create_async_function(
            |lua, (service, argv, opts): (String, Vec<String>, Option<Value>)| async move {
                require_running(&lua, "compose.exec")?;
                let opts: ExecOpts = match opts {
                    Some(value) => lua.from_value(value)?,
                    None => ExecOpts::default(),
                };
                if argv.is_empty() {
                    return Err(failure("argv is empty".to_string()));
                }
                let project = project(&lua, &service, opts.env.as_deref())?;
                let output = exec(&project, &service, &argv, opts.stdin.as_deref())
                    .await
                    .map_err(mlua::Error::external)?;
                let result = lua.create_table()?;
                result.set("code", output.code)?;
                result.set("stdout", output.stdout)?;
                result.set("stderr", output.stderr)?;
                Ok(result)
            },
        )?,
    )?;
    Ok(compose)
}

#[cfg(test)]
mod tests {
    use crate::lua::LuaCtx;
    use crate::lua::test_support::running_runtime;

    #[tokio::test]
    async fn compose_exec_needs_a_known_service_and_an_env_for_an_owned_one() {
        let (lua, _dir) = running_runtime();
        lua.app_data_ref::<LuaCtx>()
            .unwrap()
            .services
            .borrow_mut()
            .insert("pg".to_string(), false);
        let unknown = lua
            .load(r#"return coxia.compose.exec("nope", { "true" })"#)
            .exec_async()
            .await
            .unwrap_err();
        assert!(
            unknown.to_string().contains("unknown service `nope`"),
            "{unknown}"
        );
        let owned = lua
            .load(r#"return coxia.compose.exec("pg", { "true" })"#)
            .exec_async()
            .await
            .unwrap_err();
        assert!(owned.to_string().contains("opts.env"), "{owned}");
    }

    #[tokio::test]
    async fn compose_exec_is_refused_while_loading() {
        let (lua, _dir) = running_runtime();
        crate::lua::set_phase(&lua, crate::lua::Phase::Loading);
        let err = lua
            .load(r#"return coxia.compose.exec("pg", { "true" })"#)
            .exec_async()
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("coxia.compose.exec isn't available"),
            "{err}"
        );
    }
}
