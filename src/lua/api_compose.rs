use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;

use super::api_fs::checked_path;
use super::{LuaCtx, require_running};
use crate::compose::{ComposeProject, ExecIo, cp, env_project, exec_with, shared_project};

#[derive(Debug, Default, Deserialize)]
struct ExecOpts {
    stdin: Option<String>,
    stdin_file: Option<String>,
    stdout_file: Option<String>,
    user: Option<String>,
    env: Option<String>,
}

fn parse_opts(lua: &Lua, opts: Option<Value>) -> mlua::Result<ExecOpts> {
    match opts {
        Some(value) => lua.from_value(value),
        None => Ok(ExecOpts::default()),
    }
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
                let opts = parse_opts(&lua, opts)?;
                if argv.is_empty() {
                    return Err(failure("argv is empty".to_string()));
                }
                if opts.stdin.is_some() && opts.stdin_file.is_some() {
                    return Err(failure(
                        "opts.stdin and opts.stdin_file are exclusive".to_string(),
                    ));
                }
                let stdin_file = opts
                    .stdin_file
                    .as_deref()
                    .map(|raw| checked_path(&lua, raw))
                    .transpose()?;
                let stdout_file = opts
                    .stdout_file
                    .as_deref()
                    .map(|raw| checked_path(&lua, raw))
                    .transpose()?;
                let project = project(&lua, &service, opts.env.as_deref())?;
                let io = ExecIo {
                    stdin: opts.stdin.as_deref(),
                    stdin_file: stdin_file.as_deref(),
                    stdout_file: stdout_file.as_deref(),
                    user: opts.user.as_deref(),
                    tty: false,
                };
                let output = exec_with(&project, &service, &argv, io)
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
    compose.set(
        "exec_tty",
        lua.create_async_function(
            |lua, (service, argv, opts): (String, Vec<String>, Option<Value>)| async move {
                require_running(&lua, "compose.exec_tty")?;
                let opts = parse_opts(&lua, opts)?;
                if argv.is_empty() {
                    return Err(failure("argv is empty".to_string()));
                }
                let project = project(&lua, &service, opts.env.as_deref())?;
                let io = ExecIo {
                    user: opts.user.as_deref(),
                    tty: true,
                    ..ExecIo::default()
                };
                let output = exec_with(&project, &service, &argv, io)
                    .await
                    .map_err(mlua::Error::external)?;
                Ok(output.code)
            },
        )?,
    )?;
    compose.set(
        "cp",
        lua.create_async_function(
            |lua, (service, src, dest, opts): (String, String, String, Option<Value>)| async move {
                require_running(&lua, "compose.cp")?;
                let opts = parse_opts(&lua, opts)?;
                let src = checked_path(&lua, &src)?;
                let project = project(&lua, &service, opts.env.as_deref())?;
                cp(&project, &service, &src, &dest)
                    .await
                    .map_err(mlua::Error::external)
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

    #[tokio::test]
    async fn exec_rejects_stdin_with_stdin_file() {
        let (lua, dir) = running_runtime();
        let file = dir.path().join("config/in.txt");
        lua.globals()
            .set("file", file.display().to_string())
            .unwrap();
        let err = lua
            .load(
                r#"return coxia.compose.exec("pg", { "cat" }, { stdin = "a", stdin_file = file })"#,
            )
            .exec_async()
            .await
            .unwrap_err();
        let text = err.to_string();
        assert!(
            text.contains("stdin") && text.contains("stdin_file") && text.contains("exclusive"),
            "{text}"
        );
    }

    #[tokio::test]
    async fn exec_rejects_file_outside_allowed_roots() {
        let (lua, _dir) = running_runtime();
        for key in ["stdout_file", "stdin_file"] {
            let err = lua
                .load(format!(
                    r#"return coxia.compose.exec("pg", {{ "cat" }}, {{ {key} = "/etc/x" }})"#
                ))
                .exec_async()
                .await
                .unwrap_err();
            assert!(err.to_string().contains("coxia.fs"), "{key}: {err}");
        }
    }

    #[tokio::test]
    async fn cp_rejects_a_source_outside_allowed_roots() {
        let (lua, _dir) = running_runtime();
        let err = lua
            .load(r#"return coxia.compose.cp("pg", "/etc/x", "/tmp/x")"#)
            .exec_async()
            .await
            .unwrap_err();
        assert!(err.to_string().contains("coxia.fs"), "{err}");
    }

    #[tokio::test]
    async fn exec_tty_and_cp_are_refused_while_loading() {
        let (lua, _dir) = running_runtime();
        crate::lua::set_phase(&lua, crate::lua::Phase::Loading);
        for (name, call) in [
            (
                "compose.exec_tty",
                r#"coxia.compose.exec_tty("pg", { "sh" })"#,
            ),
            ("compose.cp", r#"coxia.compose.cp("pg", "/a", "/b")"#),
        ] {
            let err = lua
                .load(format!("return {call}"))
                .exec_async()
                .await
                .unwrap_err();
            assert!(
                err.to_string()
                    .contains(&format!("coxia.{name} isn't available")),
                "{err}"
            );
        }
    }
}
