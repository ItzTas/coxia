use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::Stdio;

use mlua::{Lua, LuaSerdeExt, Table, Value};
use serde::Deserialize;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use super::require_running;

#[derive(Debug, Default, Deserialize)]
struct ExecOpts {
    cwd: Option<PathBuf>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    stdin: Option<String>,
}

async fn exec(argv: Vec<String>, opts: ExecOpts) -> mlua::Result<(i32, String, String)> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| mlua::Error::external("coxia.exec: argv is empty"))?;
    let mut command = Command::new(program);
    command
        .args(args)
        .envs(&opts.env)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(cwd) = &opts.cwd {
        command.current_dir(cwd);
    }
    let mut child = command
        .spawn()
        .map_err(|e| mlua::Error::external(format!("coxia.exec: {program}: {e}")))?;
    let mut stdin = child.stdin.take();
    let input = opts.stdin.unwrap_or_default();
    let feed = async move {
        if let Some(pipe) = stdin.as_mut() {
            let _ = pipe.write_all(input.as_bytes()).await;
        }
        drop(stdin);
    };
    let (_, output) = tokio::join!(feed, child.wait_with_output());
    let output = output.map_err(mlua::Error::external)?;
    Ok((
        output.status.code().unwrap_or(-1),
        String::from_utf8_lossy(&output.stdout).into_owned(),
        String::from_utf8_lossy(&output.stderr).into_owned(),
    ))
}

pub fn install_tty(lua: &Lua) -> mlua::Result<mlua::Function> {
    lua.create_async_function(|lua, argv: Vec<String>| async move {
        require_running(&lua, "exec_tty")?;
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| mlua::Error::external("coxia.exec_tty: argv is empty"))?;
        let status = Command::new(program)
            .args(args)
            .status()
            .await
            .map_err(|e| mlua::Error::external(format!("coxia.exec_tty: {program}: {e}")))?;
        Ok(status.code().unwrap_or(-1))
    })
}

pub fn install(lua: &Lua) -> mlua::Result<mlua::Function> {
    lua.create_async_function(
        |lua, (argv, opts): (Vec<String>, Option<Value>)| async move {
            require_running(&lua, "exec")?;
            let opts: ExecOpts = match opts {
                Some(value) => lua.from_value(value)?,
                None => ExecOpts::default(),
            };
            let (code, stdout, stderr) = exec(argv, opts).await?;
            let result: Table = lua.create_table()?;
            result.set("code", code)?;
            result.set("stdout", stdout)?;
            result.set("stderr", stderr)?;
            Ok(result)
        },
    )
}

#[cfg(test)]
mod tests {
    use crate::lua::test_support::running_runtime;

    #[tokio::test]
    async fn exec_tty_returns_the_exit_code_with_inherited_streams() {
        let (lua, _dir) = running_runtime();
        let code: i32 = lua
            .load(r#"return coxia.exec_tty({ "sh", "-c", "exit 4" })"#)
            .eval_async()
            .await
            .unwrap();
        assert_eq!(code, 4);
    }

    #[tokio::test]
    async fn exec_with_large_stdin_does_not_deadlock() {
        let (lua, _dir) = running_runtime();
        let input = "x".repeat(200_000);
        lua.globals().set("input", input.clone()).unwrap();
        let stdout: String = lua
            .load(r#"return coxia.exec({ "cat" }, { stdin = input }).stdout"#)
            .eval_async()
            .await
            .unwrap();
        assert_eq!(stdout, input);
    }

    #[tokio::test]
    async fn exec_captures_code_stdout_stderr_and_stdin() {
        let (lua, _dir) = running_runtime();
        let (code, stdout, stderr): (i32, String, String) = lua
            .load(
                r#"
                local r = coxia.exec({ "sh", "-c", "cat; echo err >&2; echo $V; exit 3" },
                    { stdin = "in\n", env = { V = "v" } })
                return r.code, r.stdout, r.stderr
                "#,
            )
            .eval_async()
            .await
            .unwrap();
        assert_eq!(code, 3);
        assert_eq!(stdout, "in\nv\n");
        assert_eq!(stderr, "err\n");
    }
}
