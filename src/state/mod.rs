mod instances;
mod lock;
mod types;

use std::collections::BTreeMap;
use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use mlua::{Lua, LuaSerdeExt, UserData, UserDataMethods, Value};
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::paths::Paths;

pub use instances::InstanceRegistry;
pub use lock::FileLock;
pub use types::{
    EnvSnapshot, EnvState, NodeState, NodeStatus, ProcessSnapshot, STATE_VERSION, SharedState,
};

const FILE_MODE: u32 = 0o600;
const DIR_MODE: u32 = 0o700;

#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("{}: {source}", .file.display())]
    Io {
        file: PathBuf,
        source: std::io::Error,
    },
    #[error("`{0}` is not a valid name for a state file")]
    BadName(String),
    #[error("{}: {source}", .file.display())]
    Json {
        file: PathBuf,
        source: serde_json::Error,
    },
}

#[derive(Debug, Clone)]
pub struct StateStore {
    dir: PathBuf,
}

pub fn check_name(name: &str) -> Result<(), StateError> {
    let bad = name.is_empty() || name == "." || name == ".." || name.contains(['/', '\0']);
    match bad {
        true => Err(StateError::BadName(name.to_string())),
        false => Ok(()),
    }
}

fn io_error(file: &Path) -> impl FnOnce(std::io::Error) -> StateError + '_ {
    |source| StateError::Io {
        file: file.to_path_buf(),
        source,
    }
}

pub(crate) fn read_json<T: DeserializeOwned>(file: &Path) -> Result<Option<T>, StateError> {
    let text = match std::fs::read_to_string(file) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => return Err(io_error(file)(err)),
    };
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|source| StateError::Json {
            file: file.to_path_buf(),
            source,
        })
}

pub fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(DIR_MODE)
        .create(dir)
}

pub(crate) fn write_json(file: &Path, value: &impl Serialize) -> Result<(), StateError> {
    let text = serde_json::to_string_pretty(value).map_err(|source| StateError::Json {
        file: file.to_path_buf(),
        source,
    })?;
    let io = io_error(file);
    let parent = file.parent().unwrap_or(Path::new("."));
    create_private_dir(parent).map_err(io_error(file))?;
    let name = file.file_name().unwrap_or_default().to_string_lossy();
    let temp = parent.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut handle = std::fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(FILE_MODE)
        .open(&temp)
        .map_err(io_error(file))?;
    handle.write_all(text.as_bytes()).map_err(io_error(file))?;
    handle.sync_all().map_err(io_error(file))?;
    std::fs::rename(&temp, file).map_err(io)
}

impl StateStore {
    pub fn open(paths: &Paths) -> Result<StateStore, StateError> {
        Ok(StateStore::at(&paths.state_dir))
    }

    pub fn at(dir: &Path) -> StateStore {
        StateStore {
            dir: dir.to_path_buf(),
        }
    }

    fn env_file(&self, env: &str) -> PathBuf {
        self.dir.join("envs").join(format!("{env}.json"))
    }

    fn shared_file(&self) -> PathBuf {
        self.dir.join("shared.json")
    }

    pub fn read_env(&self, env: &str) -> Result<Option<EnvState>, StateError> {
        check_name(env)?;
        read_json(&self.env_file(env))
    }

    pub fn write_env(&self, state: &EnvState) -> Result<(), StateError> {
        check_name(&state.name)?;
        write_json(&self.env_file(&state.name), state)
    }

    pub fn env_names(&self) -> Result<Vec<String>, StateError> {
        let dir = self.dir.join("envs");
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_error(&dir)(err)),
        };
        let mut names: Vec<String> = entries
            .flatten()
            .filter_map(|entry| {
                let file = entry.file_name().into_string().ok()?;
                file.strip_suffix(".json").map(str::to_string)
            })
            .collect();
        names.sort();
        Ok(names)
    }

    pub fn remove_env(&self, env: &str) -> Result<(), StateError> {
        check_name(env)?;
        let file = self.env_file(env);
        match std::fs::remove_file(&file) {
            Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(io_error(&file)(err)),
            _ => Ok(()),
        }
    }

    pub fn read_shared(&self) -> Result<SharedState, StateError> {
        Ok(read_json(&self.shared_file())?.unwrap_or_default())
    }

    pub fn write_shared(&self, state: &SharedState) -> Result<(), StateError> {
        write_json(&self.shared_file(), state)
    }

    pub fn lock_env(&self, env: &str) -> Result<FileLock, StateError> {
        check_name(env)?;
        FileLock::acquire(
            &self
                .dir
                .join("locks")
                .join("env")
                .join(format!("{env}.lock")),
        )
    }

    pub fn lock_shared(&self) -> Result<FileLock, StateError> {
        FileLock::acquire(&self.dir.join("locks").join("shared.lock"))
    }

    pub fn lock_trust(&self) -> Result<FileLock, StateError> {
        FileLock::acquire(&self.dir.join("locks").join("trust.lock"))
    }

    pub fn plugin_store(&self, plugin: &str) -> PluginStore {
        PluginStore {
            name: plugin.to_string(),
            lock: self
                .dir
                .join("locks")
                .join("plugin")
                .join(format!("{plugin}.lock")),
            file: self.dir.join("plugins").join(format!("{plugin}.json")),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PluginStore {
    name: String,
    file: PathBuf,
    lock: PathBuf,
}

impl PluginStore {
    pub fn get(&self, key: &str) -> Result<Option<serde_json::Value>, StateError> {
        check_name(&self.name)?;
        let mut values: BTreeMap<String, serde_json::Value> =
            read_json(&self.file)?.unwrap_or_default();
        Ok(values.remove(key))
    }

    pub fn set(&self, key: &str, value: serde_json::Value) -> Result<(), StateError> {
        check_name(&self.name)?;
        let _guard = FileLock::acquire(&self.lock)?;
        let mut values: BTreeMap<String, serde_json::Value> =
            read_json(&self.file)?.unwrap_or_default();
        values.insert(key.to_string(), value);
        write_json(&self.file, &values)
    }
}

impl UserData for PluginStore {
    fn add_methods<M: UserDataMethods<Self>>(methods: &mut M) {
        methods.add_method("get", |lua: &Lua, this, key: String| {
            match this.get(&key).map_err(mlua::Error::external)? {
                Some(value) => lua.to_value(&value),
                None => Ok(Value::Nil),
            }
        });
        methods.add_method("set", |lua: &Lua, this, (key, value): (String, Value)| {
            let json = lua.from_value(value)?;
            this.set(&key, json).map_err(mlua::Error::external)
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn store() -> (StateStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let store = StateStore {
            dir: dir.path().to_path_buf(),
        };
        (store, dir)
    }

    fn running_state(name: &str) -> EnvState {
        let mut state = EnvState::new(name);
        state.nodes.insert(
            "api".into(),
            NodeState {
                id: "api".into(),
                status: NodeStatus::Ready,
                runner: Some("background".into()),
                handle: serde_json::json!({ "pid": 7 }),
                url: None,
                log: None,
                stop_grace_secs: 5,
                started_at_ms: 1,
                start_order: 1,
            },
        );
        state
    }

    #[test]
    fn env_state_round_trips() {
        let (store, _dir) = store();
        let state = running_state("a");
        store.write_env(&state).unwrap();
        assert_eq!(store.read_env("a").unwrap(), Some(state));
        assert_eq!(store.read_env("missing").unwrap(), None);
    }

    #[test]
    fn remove_env_deletes_the_file_and_tolerates_missing() {
        let (store, _dir) = store();
        store.write_env(&running_state("a")).unwrap();
        store.remove_env("a").unwrap();
        store.remove_env("a").unwrap();
        assert_eq!(store.read_env("a").unwrap(), None);
    }

    #[test]
    fn shared_state_defaults_and_round_trips() {
        let (store, _dir) = store();
        assert_eq!(store.read_shared().unwrap(), SharedState::default());
        let mut shared = SharedState::default();
        shared.holders.insert("keycloak".into(), vec!["a".into()]);
        store.write_shared(&shared).unwrap();
        assert_eq!(store.read_shared().unwrap(), shared);
    }

    #[test]
    fn bad_names_are_rejected_before_touching_the_disk() {
        let (store, dir) = store();
        for name in ["", ".", "..", "../x", "a/b"] {
            assert!(matches!(store.read_env(name), Err(StateError::BadName(_))));
            assert!(matches!(store.lock_env(name), Err(StateError::BadName(_))));
            assert!(matches!(
                store.remove_env(name),
                Err(StateError::BadName(_))
            ));
            let plugin = store.plugin_store(name);
            assert!(matches!(
                plugin.set("k", 1.into()),
                Err(StateError::BadName(_))
            ));
        }
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[test]
    fn env_and_plugin_locks_do_not_share_a_file() {
        let (store, dir) = store();
        let _env = store.lock_env("plugin-probe").unwrap();
        store.plugin_store("probe").set("k", 1.into()).unwrap();
        let _shared = store.lock_env("shared").unwrap();
        store.lock_shared().unwrap();
        assert!(dir.path().join("locks/env/plugin-probe.lock").exists());
        assert!(dir.path().join("locks/plugin/probe.lock").exists());
    }

    #[test]
    fn env_names_lists_state_files_sorted() {
        let (store, _dir) = store();
        assert!(store.env_names().unwrap().is_empty());
        store.write_env(&running_state("b")).unwrap();
        store.write_env(&running_state("a:x")).unwrap();
        assert_eq!(store.env_names().unwrap(), ["a:x", "b"]);
    }

    #[test]
    fn running_means_a_node_that_is_not_stopped() {
        let mut state = running_state("a");
        assert!(state.is_running());
        state.nodes.get_mut("api").unwrap().status = NodeStatus::Stopped;
        assert!(!state.is_running());
        assert!(!EnvState::new("a").is_running());
    }

    #[test]
    fn write_env_is_atomic() {
        let (store, dir) = store();
        let good = running_state("a");
        store.write_env(&good).unwrap();
        let envs = dir.path().join("envs");
        std::fs::write(envs.join(".a.json.99.tmp"), r#"{"version":1,"na"#).unwrap();
        std::fs::write(envs.join("a.json.tmp"), "").unwrap();
        assert_eq!(store.read_env("a").unwrap(), Some(good));
    }

    #[test]
    fn write_env_leaves_no_temp_file_and_uses_mode_0600() {
        let (store, dir) = store();
        store.write_env(&running_state("a")).unwrap();
        let envs = dir.path().join("envs");
        let names: Vec<_> = std::fs::read_dir(&envs)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["a.json"]);
        let mode = std::fs::metadata(envs.join("a.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn lock_is_exclusive_until_dropped() {
        let (store, _dir) = store();
        let first = store.lock_env("a").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let contender = store.clone();
        let handle = std::thread::spawn(move || {
            let _second = contender.lock_env("a").unwrap();
            tx.send(()).unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );
        drop(first);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn concurrent_plugin_store_sets_keep_every_key() {
        let (store, _dir) = store();
        let handles: Vec<_> = (0..8)
            .map(|n| {
                let plugin = store.plugin_store("demo");
                std::thread::spawn(move || {
                    for round in 0..10 {
                        plugin
                            .set(&format!("k{n}-{round}"), serde_json::json!(n))
                            .unwrap();
                    }
                })
            })
            .collect();
        handles.into_iter().for_each(|h| h.join().unwrap());
        let plugin = store.plugin_store("demo");
        for n in 0..8 {
            for round in 0..10 {
                assert!(plugin.get(&format!("k{n}-{round}")).unwrap().is_some());
            }
        }
    }

    #[test]
    fn second_acquire_blocks_until_the_first_lock_is_dropped() {
        let (store, _dir) = store();
        let first = store.lock_shared().unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let contender = store.clone();
        let handle = std::thread::spawn(move || {
            let _second = contender.lock_shared().unwrap();
            tx.send(()).unwrap();
        });
        assert!(
            rx.recv_timeout(std::time::Duration::from_millis(200))
                .is_err()
        );
        drop(first);
        rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        handle.join().unwrap();
    }

    #[test]
    fn plugin_store_is_usable_from_lua_and_persists_with_mode_0600() {
        let (store, dir) = store();
        let lua = Lua::new();
        lua.globals()
            .set("store", store.plugin_store("demo"))
            .unwrap();
        let got: serde_json::Value = lua
            .load(
                r#"
                assert(store:get("missing") == nil)
                store:set("n", { port = 5432, tags = { "a", "b" } })
                return store:get("n")
                "#,
            )
            .eval()
            .map(|value: Value| lua.from_value(value).unwrap())
            .unwrap();
        assert_eq!(got, serde_json::json!({ "port": 5432, "tags": ["a", "b"] }));
        let again = store.plugin_store("demo");
        assert_eq!(again.get("n").unwrap(), Some(got));
        let file = dir.path().join("plugins/demo.json");
        let mode = std::fs::metadata(file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
