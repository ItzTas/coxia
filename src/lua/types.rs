use std::cell::RefCell;
use std::collections::BTreeMap;
use std::path::PathBuf;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Loading,
    Running,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrintTarget {
    Stderr,
    Stdout,
}

#[derive(Debug)]
pub struct LuaCtx {
    pub exe: PathBuf,
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub allowed_roots: RefCell<Vec<PathBuf>>,
    pub services: RefCell<BTreeMap<String, bool>>,
}
