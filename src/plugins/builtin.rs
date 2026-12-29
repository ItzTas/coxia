use mlua::{Lua, Table, Value};

pub const BUILTINS: &[(&str, &str)] = &[
    (
        "background",
        include_str!("../../plugins/background/init.lua"),
    ),
    ("tmux", include_str!("../../plugins/tmux/init.lua")),
    ("postgres", include_str!("../../plugins/postgres/init.lua")),
    ("keycloak", include_str!("../../plugins/keycloak/init.lua")),
    ("mailpit", include_str!("../../plugins/mailpit/init.lua")),
];

pub const MODULES: &[(&str, &str)] = &[
    (
        "keycloak.admin",
        include_str!("../../plugins/keycloak/admin.lua"),
    ),
    (
        "keycloak.declaration",
        include_str!("../../plugins/keycloak/declaration.lua"),
    ),
    (
        "keycloak.secrets",
        include_str!("../../plugins/keycloak/secrets.lua"),
    ),
    (
        "keycloak.themes",
        include_str!("../../plugins/keycloak/themes.lua"),
    ),
    (
        "keycloak.token",
        include_str!("../../plugins/keycloak/token.lua"),
    ),
];

pub fn install_modules(
    lua: &Lua,
    modules: &'static [(&'static str, &'static str)],
) -> mlua::Result<Table> {
    let env = lua.create_table()?;
    let meta = lua.create_table()?;
    meta.set("__index", lua.globals())?;
    env.set_metatable(Some(meta))?;

    let preload: Table = lua.globals().get::<Table>("package")?.get("preload")?;
    for (name, code) in modules {
        let env = env.clone();
        let loader = lua.create_function(move |lua, _: Value| {
            lua.load(*code)
                .set_name(format!("=builtin:{name}"))
                .set_environment(env.clone())
                .eval::<Value>()
        })?;
        preload.set(*name, loader)?;
    }

    let names: Vec<&str> = modules.iter().map(|(name, _)| *name).collect();
    let require = lua.create_function(move |lua, name: String| {
        if !names.contains(&name.as_str()) {
            return Err(mlua::Error::external(format!(
                "module `{name}` is not embedded; built-in plugins can only require embedded modules"
            )));
        }
        let global: mlua::Function = lua.globals().get("require")?;
        global.call::<Value>(name)
    })?;
    env.set("require", require)?;
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lua::test_support::running_runtime;

    const TEST_MODULES: &[(&str, &str)] = &[("embedded.demo", "return { v = 41 }")];

    #[test]
    fn embedded_modules_resolve_for_builtin_and_user_code() {
        let (lua, _dir) = running_runtime();
        let env = install_modules(&lua, TEST_MODULES).unwrap();
        let from_builtin: i64 = lua
            .load(r#"return require("embedded.demo").v"#)
            .set_environment(env)
            .eval()
            .unwrap();
        let from_user: i64 = lua
            .load(r#"return require("embedded.demo").v"#)
            .eval()
            .unwrap();
        assert_eq!((from_builtin, from_user), (41, 41));
    }

    #[test]
    fn builtin_require_never_searches_the_filesystem() {
        let (lua, dir) = running_runtime();
        std::fs::write(dir.path().join("config/on_disk.lua"), "return { v = 1 }").unwrap();
        let env = install_modules(&lua, TEST_MODULES).unwrap();
        for name in ["on_disk", "./on_disk", "../config/on_disk"] {
            let err = lua
                .load(format!(r#"return require("{name}")"#))
                .set_environment(env.clone())
                .eval::<Value>()
                .unwrap_err()
                .to_string();
            assert!(err.contains("not embedded"), "{name}: {err}");
        }
    }

    #[test]
    fn keycloak_scrub_masks_longer_secrets_first() {
        let (lua, _dir) = running_runtime();
        let env = install_modules(&lua, MODULES).unwrap();
        let masked: Vec<String> = lua
            .load(
                r#"
                local secrets = require("keycloak.secrets")
                return {
                  secrets.scrub("a dev-secret-2 b dev-secret", { "dev-secret", "dev-secret-2" }),
                  secrets.scrub("a dev-secret-2 b dev-secret", { "dev-secret-2", "dev-secret" }),
                  secrets.scrub("x a%b.c-d y", { "a%b.c-d" }),
                  secrets.scrub("unchanged", { "" }),
                }
                "#,
            )
            .set_environment(env)
            .eval()
            .unwrap();
        assert_eq!(
            masked,
            ["a *** b ***", "a *** b ***", "x *** y", "unchanged"]
        );
    }
}
