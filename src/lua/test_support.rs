use mlua::Lua;

use super::{Phase, new_runtime, set_phase};
use crate::paths::Paths;

pub fn running_runtime() -> (Lua, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        home: dir.path().to_path_buf(),
        config_dir: dir.path().join("config"),
        state_dir: dir.path().join("state"),
    };
    std::fs::create_dir_all(&paths.config_dir).unwrap();
    let lua = new_runtime(&paths).unwrap();
    set_phase(&lua, Phase::Running);
    (lua, dir)
}
