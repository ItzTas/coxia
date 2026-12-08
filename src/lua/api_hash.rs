use mlua::{Lua, Table};
use sha2::{Digest, Sha256};

use super::require_running;

pub fn install(lua: &Lua) -> mlua::Result<Table> {
    let hash = lua.create_table()?;
    hash.set(
        "sha256",
        lua.create_function(|lua, text: mlua::LuaString| {
            require_running(lua, "hash.sha256")?;
            let digest = Sha256::digest(text.as_bytes());
            Ok(digest
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>())
        })?,
    )?;
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use crate::lua::test_support::running_runtime;

    #[test]
    fn sha256_of_abc_matches_known_digest() {
        let (lua, _dir) = running_runtime();
        let digest: String = lua
            .load(r#"return coxia.hash.sha256("abc")"#)
            .eval()
            .unwrap();
        assert_eq!(
            digest,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
