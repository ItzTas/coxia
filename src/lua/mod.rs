mod api_compose;
mod api_exec;
mod api_fs;
mod api_hash;
mod api_http;
mod api_json;
mod api_log;
mod api_proc;
mod api_render;
mod api_state;
mod api_wait;
mod api_zip;
pub mod proc;
#[cfg(test)]
pub mod test_support;
mod types;

use std::cell::RefCell;
use std::collections::BTreeMap;

use mlua::Lua;

use crate::paths::Paths;

pub use types::{LuaCtx, Phase, PrintTarget};

pub const API_VERSION: i64 = 1;

pub fn new_runtime(paths: &Paths) -> mlua::Result<Lua> {
    let lua = Lua::new();
    restrict_stdlib(&lua)?;
    let exe = std::env::current_exe().map_err(mlua::Error::external)?;
    lua.set_app_data(LuaCtx {
        exe,
        config_dir: paths.config_dir.clone(),
        state_dir: paths.state_dir.clone(),
        allowed_roots: RefCell::new(vec![paths.config_dir.clone(), paths.state_dir.clone()]),
        services: RefCell::new(BTreeMap::new()),
    });
    lua.set_app_data(Phase::Loading);
    lua.set_app_data(PrintTarget::Stderr);

    let config = paths.config_dir.display();
    let package: mlua::Table = lua.globals().get("package")?;
    package.set("path", format!("{config}/?.lua;{config}/?/init.lua"))?;

    let coxia = lua.create_table()?;
    coxia.set("API_VERSION", API_VERSION)?;
    coxia.set("json", api_json::install(&lua)?)?;
    coxia.set("log", api_log::install(&lua)?)?;
    coxia.set("render", api_render::install(&lua)?)?;
    coxia.set("exec", api_exec::install(&lua)?)?;
    coxia.set("exec_tty", api_exec::install_tty(&lua)?)?;
    coxia.set("proc", api_proc::install(&lua)?)?;
    coxia.set("http", api_http::install(&lua)?)?;
    coxia.set("wait", api_wait::install(&lua)?)?;
    coxia.set("fs", api_fs::install(&lua)?)?;
    coxia.set("hash", api_hash::install(&lua)?)?;
    coxia.set("compose", api_compose::install(&lua)?)?;
    coxia.set("zip", api_zip::install(&lua)?)?;
    coxia.set("state", api_state::install(&lua)?)?;
    coxia.set("schema", crate::schema::install(&lua)?)?;
    coxia.set(
        "plugin",
        lua.create_function(|_, decl: mlua::Table| Ok(decl))?,
    )?;
    lua.globals().set("coxia", coxia)?;
    Ok(lua)
}

fn restrict_stdlib(lua: &Lua) -> mlua::Result<()> {
    let globals = lua.globals();
    globals.set("io", mlua::Value::Nil)?;
    globals.set("dofile", mlua::Value::Nil)?;
    globals.set("loadfile", mlua::Value::Nil)?;
    globals.set(
        "print",
        lua.create_function(|lua, values: mlua::Variadic<mlua::Value>| {
            let parts = values
                .iter()
                .map(mlua::Value::to_string)
                .collect::<mlua::Result<Vec<_>>>()?;
            let line = parts.join("\t");
            match lua.app_data_ref::<PrintTarget>().as_deref() {
                Some(PrintTarget::Stdout) => println!("{line}"),
                _ => eprintln!("{line}"),
            }
            Ok(())
        })?,
    )?;
    let os: mlua::Table = globals.get("os")?;
    let safe = lua.create_table()?;
    for name in ["getenv", "time", "date", "clock"] {
        safe.set(name, os.get::<mlua::Value>(name)?)?;
    }
    globals.set("os", safe)?;
    let package: mlua::Table = globals.get("package")?;
    package.set("cpath", "")?;
    package.set("loadlib", mlua::Value::Nil)?;
    Ok(())
}

pub fn set_phase(lua: &Lua, phase: Phase) {
    lua.set_app_data(phase);
}

pub fn set_print_target(lua: &Lua, target: PrintTarget) {
    lua.set_app_data(target);
}

pub fn require_running(lua: &Lua, what: &str) -> mlua::Result<()> {
    if lua.app_data_ref::<Phase>().as_deref() == Some(&Phase::Running) {
        return Ok(());
    }
    Err(mlua::Error::external(format!(
        "coxia.{what} isn't available while the configuration or a plugin is loading"
    )))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn runtime() -> (Lua, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
            config_dir: dir.path().join("config"),
            state_dir: dir.path().join("state"),
        };
        std::fs::create_dir_all(&paths.config_dir).unwrap();
        (new_runtime(&paths).unwrap(), dir)
    }

    #[test]
    fn json_array_marks_a_table_as_an_array() {
        let (lua, _dir) = runtime();
        let out: (String, String, String, String) = lua
            .load(
                r#"return coxia.json.encode(coxia.json.array()),
                    coxia.json.encode(coxia.json.array({ "a", "b" })),
                    coxia.json.encode({ list = coxia.json.array({}) }),
                    coxia.json.encode({})"#,
            )
            .eval()
            .unwrap();
        assert_eq!(
            out,
            (
                "[]".into(),
                r#"["a","b"]"#.into(),
                r#"{"list":[]}"#.into(),
                "{}".into()
            )
        );
    }

    #[test]
    fn json_round_trips_nested_tables() {
        let (lua, _dir) = runtime();
        let out: String = lua
            .load(
                r#"return coxia.json.encode(coxia.json.decode('{"a":[1,2,{"b":"x"}],"c":true}'))"#,
            )
            .eval()
            .unwrap();
        let value: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(
            value,
            serde_json::json!({"a": [1, 2, {"b": "x"}], "c": true})
        );
    }

    #[test]
    fn json_decode_keeps_empty_arrays_as_arrays() {
        let (lua, _dir) = runtime();
        let out: String = lua
            .load(r#"return coxia.json.encode(coxia.json.decode('{"a":[]}'))"#)
            .eval()
            .unwrap();
        assert_eq!(out, r#"{"a":[]}"#);
    }

    #[test]
    fn json_decode_null_is_nil() {
        let (lua, _dir) = runtime();
        let is_nil: bool = lua
            .load(r#"return coxia.json.decode("null") == nil"#)
            .eval()
            .unwrap();
        assert!(is_nil);
    }

    #[test]
    fn require_running_fails_while_loading() {
        let (lua, _dir) = runtime();
        let err = require_running(&lua, "exec").unwrap_err();
        assert!(
            err.to_string().contains(
                "coxia.exec isn't available while the configuration or a plugin is loading"
            )
        );
    }

    #[test]
    fn require_running_passes_once_running() {
        let (lua, _dir) = runtime();
        set_phase(&lua, Phase::Running);
        assert!(require_running(&lua, "exec").is_ok());
    }

    #[test]
    fn render_returns_template_string() {
        let (lua, dir) = runtime();
        let template = dir.path().join("config/t.lua");
        std::fs::write(&template, r#"return "hi " .. who"#).unwrap();
        lua.globals()
            .set("template", template.display().to_string())
            .unwrap();
        let out: String = lua
            .load(r#"return coxia.render(template, { who = "x" })"#)
            .eval()
            .unwrap();
        assert_eq!(out, "hi x");
    }

    #[test]
    fn render_rejects_non_string_result() {
        let (lua, dir) = runtime();
        let template = dir.path().join("config/bad.lua");
        std::fs::write(&template, "return 1").unwrap();
        lua.globals()
            .set("template", template.display().to_string())
            .unwrap();
        let err = lua
            .load(r#"return coxia.render(template, {})"#)
            .eval::<String>()
            .unwrap_err();
        assert!(err.to_string().contains("must return a string"));
    }

    #[test]
    fn render_finds_relative_template_in_config_dir() {
        let (lua, dir) = runtime();
        std::fs::write(dir.path().join("config/rel.lua"), r#"return "rel""#).unwrap();
        let out: String = lua
            .load(r#"return coxia.render("rel.lua", {})"#)
            .eval()
            .unwrap();
        assert_eq!(out, "rel");
    }

    #[test]
    fn render_refuses_template_outside_allowed_roots() {
        let (lua, dir) = runtime();
        let outside = dir.path().join("outside.lua");
        std::fs::write(&outside, r#"return "x""#).unwrap();
        lua.globals()
            .set("template", outside.display().to_string())
            .unwrap();
        let err = lua
            .load(r#"return coxia.render(template, {})"#)
            .eval::<String>()
            .unwrap_err();
        assert!(err.to_string().contains("outside the folders"), "{err}");
    }

    #[test]
    fn dofile_and_loadfile_are_removed() {
        let (lua, _dir) = runtime();
        let gone: bool = lua
            .load("return dofile == nil and loadfile == nil")
            .eval()
            .unwrap();
        assert!(gone);
    }

    #[test]
    fn require_finds_modules_in_config_dir() {
        let (lua, dir) = runtime();
        std::fs::write(dir.path().join("config/mod_a.lua"), "return { v = 7 }").unwrap();
        let value: i64 = lua.load(r#"return require("mod_a").v"#).eval().unwrap();
        assert_eq!(value, 7);
    }

    #[test]
    fn exposes_api_version_and_allowed_roots() {
        let (lua, _dir) = runtime();
        let version: i64 = lua.load("return coxia.API_VERSION").eval().unwrap();
        assert_eq!(version, 1);
        let ctx = lua.app_data_ref::<LuaCtx>().unwrap();
        assert_eq!(ctx.allowed_roots.borrow().len(), 2);
    }
}
