use std::path::{Path, PathBuf};

pub const REPO_FILE: &str = ".coxia.lua";

pub fn find_repo_file(cwd: &Path) -> Option<PathBuf> {
    cwd.ancestors()
        .map(|dir| dir.join(REPO_FILE))
        .find(|file| file.is_file())
}
