use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use mlua::{Function, Lua, Table};

use super::types::ConfigError;
use crate::lua::{Phase, set_phase};

#[derive(Debug)]
pub struct RawDecl {
    pub name: String,
    pub origin: PathBuf,
    pub table: Table,
}

#[derive(Debug)]
pub struct RawHook {
    pub event: String,
    pub origin: PathBuf,
    pub function: Function,
}

#[derive(Debug, Default)]
pub struct Raw {
    pub current: PathBuf,
    pub envs: Vec<RawDecl>,
    pub rules: Vec<RawDecl>,
    pub services: Vec<RawDecl>,
    pub formats: Vec<RawDecl>,
    pub commands: Vec<RawDecl>,
    pub settings: Vec<(PathBuf, Table)>,
    pub hooks: Vec<RawHook>,
    pub includes: Vec<(PathBuf, String)>,
    sealed: bool,
}

#[derive(Debug, Clone, Default)]
pub struct Declarations(Rc<RefCell<Raw>>);

impl Declarations {
    pub fn new() -> Declarations {
        Declarations::default()
    }

    pub fn includes(&self) -> Vec<(PathBuf, String)> {
        self.0.borrow().includes.clone()
    }

    pub(super) fn take(&self) -> Raw {
        let mut raw = self.0.borrow_mut();
        let taken = std::mem::take(&mut *raw);
        raw.sealed = true;
        taken
    }

    fn check_open(&self, call: &str) -> mlua::Result<()> {
        if !self.0.borrow().sealed {
            return Ok(());
        }
        Err(mlua::Error::external(format!(
            "`{call}` cannot be called inside a rule's env function or after the configuration has loaded"
        )))
    }

    fn set_current(&self, file: &Path) {
        self.0.borrow_mut().current = file.to_path_buf();
    }

    fn origin(&self, lua: &Lua) -> PathBuf {
        let from_chunk = lua
            .inspect_stack(1, |debug| {
                let source = debug.source().source?;
                source.strip_prefix('@').map(PathBuf::from)
            })
            .flatten();
        from_chunk.unwrap_or_else(|| self.0.borrow().current.clone())
    }
}

type Pick = fn(&mut Raw) -> &mut Vec<RawDecl>;

fn named_declarer(
    lua: &Lua,
    sink: &Declarations,
    call: &'static str,
    pick: Pick,
) -> mlua::Result<Function> {
    let sink = sink.clone();
    lua.create_function(move |lua, name: String| {
        sink.check_open(call)?;
        let sink = sink.clone();
        lua.create_function(move |lua, table: Table| {
            let origin = sink.origin(lua);
            let decl = RawDecl {
                name: name.clone(),
                origin,
                table,
            };
            pick(&mut sink.0.borrow_mut()).push(decl);
            Ok(())
        })
    })
}

fn hook_declarer(lua: &Lua, sink: &Declarations) -> mlua::Result<Function> {
    let sink = sink.clone();
    lua.create_function(move |lua, event: String| {
        sink.check_open("hook")?;
        let sink = sink.clone();
        lua.create_function(move |lua, function: Function| {
            let hook = RawHook {
                event: event.clone(),
                origin: sink.origin(lua),
                function,
            };
            sink.0.borrow_mut().hooks.push(hook);
            Ok(())
        })
    })
}

fn install_globals(lua: &Lua, sink: &Declarations) -> mlua::Result<()> {
    let globals = lua.globals();
    let declarers: [(&'static str, Pick); 5] = [
        ("env", |raw| &mut raw.envs),
        ("rule", |raw| &mut raw.rules),
        ("service", |raw| &mut raw.services),
        ("format", |raw| &mut raw.formats),
        ("command", |raw| &mut raw.commands),
    ];
    for (call, pick) in declarers {
        globals.set(call, named_declarer(lua, sink, call, pick)?)?;
    }
    globals.set("hook", hook_declarer(lua, sink)?)?;
    let settings_sink = sink.clone();
    globals.set(
        "settings",
        lua.create_function(move |lua, table: Table| {
            settings_sink.check_open("settings")?;
            let origin = settings_sink.origin(lua);
            settings_sink.0.borrow_mut().settings.push((origin, table));
            Ok(())
        })?,
    )?;
    let include_sink = sink.clone();
    globals.set(
        "include",
        lua.create_function(move |lua, paths: Vec<String>| {
            include_sink.check_open("include")?;
            let origin = include_sink.origin(lua);
            let mut raw = include_sink.0.borrow_mut();
            raw.includes
                .extend(paths.into_iter().map(|path| (origin.clone(), path)));
            Ok(())
        })?,
    )?;
    Ok(())
}

pub async fn evaluate_file(lua: &Lua, path: &Path, sink: &Declarations) -> Result<(), ConfigError> {
    let code = std::fs::read(path).map_err(|source| ConfigError::Io {
        file: path.to_path_buf(),
        source,
    })?;
    evaluate_source(lua, path, &code, sink).await
}

pub async fn evaluate_source(
    lua: &Lua,
    path: &Path,
    code: &[u8],
    sink: &Declarations,
) -> Result<(), ConfigError> {
    let lua_error = |source| ConfigError::Lua {
        file: path.to_path_buf(),
        source,
    };
    set_phase(lua, Phase::Loading);
    sink.set_current(path);
    install_globals(lua, sink).map_err(lua_error)?;
    lua.load(code)
        .set_name(format!("@{}", path.display()))
        .exec_async()
        .await
        .map_err(lua_error)
}
