use std::path::{Component, Path, PathBuf};

use mlua::{Lua, Table};

use super::{LuaCtx, require_running};

fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

fn normalize(path: &Path) -> PathBuf {
    let clean = lexical(path);
    let mut existing = clean.as_path();
    let mut tail = Vec::new();
    while !existing.exists() {
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return clean;
        };
        tail.push(name);
        existing = parent;
    }
    let mut resolved = existing
        .canonicalize()
        .unwrap_or_else(|_| existing.to_path_buf());
    resolved.extend(tail.iter().rev());
    resolved
}

pub(super) fn checked_path(lua: &Lua, raw: &str) -> mlua::Result<PathBuf> {
    checked_target(lua, raw, normalize(Path::new(raw)))
}

pub(super) fn checked_in_config(lua: &Lua, raw: &str) -> mlua::Result<PathBuf> {
    let base = lua
        .app_data_ref::<LuaCtx>()
        .ok_or_else(|| mlua::Error::external("missing Lua context"))?
        .config_dir
        .clone();
    checked_target(lua, raw, normalize(&base.join(raw)))
}

fn checked_target(lua: &Lua, raw: &str, target: PathBuf) -> mlua::Result<PathBuf> {
    let ctx = lua
        .app_data_ref::<LuaCtx>()
        .ok_or_else(|| mlua::Error::external("missing Lua context"))?;
    let allowed = ctx
        .allowed_roots
        .borrow()
        .iter()
        .any(|root| target.starts_with(normalize(root)));
    if allowed {
        return Ok(target);
    }
    Err(mlua::Error::external(format!(
        "coxia.fs: {raw} is outside the folders Coxia may touch"
    )))
}

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let fs = lua.create_table()?;
    fs.set(
        "read",
        lua.create_async_function(|lua, raw: String| async move {
            require_running(&lua, "fs.read")?;
            let path = checked_path(&lua, &raw)?;
            match tokio::fs::read(&path).await {
                Ok(bytes) => Ok(Some(lua.create_string(bytes)?)),
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
                Err(err) => Err(mlua::Error::external(err)),
            }
        })?,
    )?;
    fs.set(
        "write",
        lua.create_async_function(
            |lua, (raw, content): (String, mlua::LuaString)| async move {
                require_running(&lua, "fs.write")?;
                let path = checked_path(&lua, &raw)?;
                if let Some(parent) = path.parent() {
                    tokio::fs::create_dir_all(parent)
                        .await
                        .map_err(mlua::Error::external)?;
                }
                tokio::fs::write(&path, content.as_bytes())
                    .await
                    .map_err(mlua::Error::external)
            },
        )?,
    )?;
    Ok(fs)
}

#[cfg(test)]
mod tests {
    use crate::lua::test_support::running_runtime;

    #[tokio::test]
    async fn fs_write_outside_allowed_folders_raises() {
        let (lua, dir) = running_runtime();
        lua.globals()
            .set(
                "target",
                dir.path().join("elsewhere.txt").display().to_string(),
            )
            .unwrap();
        let err = lua
            .load(r#"coxia.fs.write(target, "x")"#)
            .exec_async()
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("is outside the folders Coxia may touch")
        );
    }

    #[tokio::test]
    async fn fs_rejects_parent_traversal_out_of_the_config_dir() {
        let (lua, dir) = running_runtime();
        let sneaky = format!("{}/config/../escape.txt", dir.path().display());
        lua.globals().set("target", sneaky).unwrap();
        let err = lua
            .load(r#"coxia.fs.write(target, "x")"#)
            .exec_async()
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("is outside the folders Coxia may touch")
        );
    }

    #[tokio::test]
    async fn fs_writes_and_reads_inside_the_config_dir() {
        let (lua, dir) = running_runtime();
        lua.globals()
            .set(
                "target",
                dir.path().join("config/sub/a.txt").display().to_string(),
            )
            .unwrap();
        let (content, missing): (String, bool) = lua
            .load(
                r#"
                coxia.fs.write(target, "hello")
                return coxia.fs.read(target), coxia.fs.read(target .. ".nope") == nil
                "#,
            )
            .eval_async()
            .await
            .unwrap();
        assert_eq!(content, "hello");
        assert!(missing);
    }
}
