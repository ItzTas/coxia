mod types;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mlua::{Function, LuaSerdeExt, Value};

use crate::app::App;
use crate::graph::NodeId;
use crate::orchestrator::{
    DataTargets, ResetEntry, data_targets, kind_call_with, set_snapshot_dir,
};
use crate::paths::Paths;
use crate::plugins::{PluginError, call};
use crate::state::{NodeStatus, StateStore, create_private_dir, read_json, write_json};

pub use types::{
    MANIFEST_VERSION, Manifest, ManifestEntry, RestorePlan, SaveReport, SnapshotError,
    SnapshotStore,
};

const MANIFEST_FILE: &str = "manifest.json";

pub fn check_name(name: &str) -> Result<(), SnapshotError> {
    let mut chars = name.chars();
    let first = chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit());
    let rest = chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || ".-_".contains(c));
    if first && rest {
        return Ok(());
    }
    Err(SnapshotError::BadName {
        name: name.to_string(),
    })
}

pub fn default_name(now: &jiff::ZonedDateTime) -> String {
    now.strftime("%Y%m%d-%H%M%S").to_string()
}

fn io_error(path: &Path) -> impl FnOnce(std::io::Error) -> SnapshotError + '_ {
    |source| SnapshotError::Io {
        path: path.to_path_buf(),
        source,
    }
}

fn remove_if_present(dir: &Path) -> Result<(), SnapshotError> {
    match std::fs::remove_dir_all(dir) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => Err(io_error(dir)(err)),
        _ => Ok(()),
    }
}

fn check_names(env: &str, name: &str) -> Result<(), SnapshotError> {
    crate::state::check_name(env)?;
    check_name(name)
}

impl SnapshotStore {
    pub fn open(paths: &Paths) -> SnapshotStore {
        SnapshotStore {
            root: paths.state_dir.join("snapshots"),
        }
    }

    pub fn dir(&self, env: &str, name: &str) -> PathBuf {
        self.root.join(env).join(name)
    }

    pub fn service_dir(&self, env: &str, name: &str, service: &str) -> PathBuf {
        self.dir(env, name).join(service)
    }

    fn manifest_file(&self, env: &str, name: &str) -> PathBuf {
        self.dir(env, name).join(MANIFEST_FILE)
    }

    fn staging_dir(&self, env: &str, name: &str) -> PathBuf {
        self.root.join(env).join(format!(".{name}.partial"))
    }

    fn replaced_dir(&self, env: &str, name: &str) -> PathBuf {
        self.root.join(env).join(format!(".{name}.old"))
    }

    pub fn create(&self, env: &str, name: &str, force: bool) -> Result<PathBuf, SnapshotError> {
        check_names(env, name)?;
        let manifest = self.manifest_file(env, name);
        if !force && manifest.try_exists().map_err(io_error(&manifest))? {
            return Err(SnapshotError::Exists {
                env: env.to_string(),
                name: name.to_string(),
            });
        }
        let staging = self.staging_dir(env, name);
        remove_if_present(&staging)?;
        create_private_dir(&staging).map_err(io_error(&staging))?;
        Ok(staging)
    }

    pub fn discard(&self, env: &str, name: &str) -> Result<(), SnapshotError> {
        check_names(env, name)?;
        remove_if_present(&self.staging_dir(env, name))
    }

    pub fn publish(&self, manifest: &Manifest) -> Result<(), SnapshotError> {
        let (env, name) = (manifest.env.as_str(), manifest.name.as_str());
        check_names(env, name)?;
        let staging = self.staging_dir(env, name);
        write_json(&staging.join(MANIFEST_FILE), manifest)?;
        let (live, replaced) = (self.dir(env, name), self.replaced_dir(env, name));
        remove_if_present(&replaced)?;
        let moved_aside = match std::fs::rename(&live, &replaced) {
            Ok(()) => true,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => false,
            Err(err) => return Err(io_error(&live)(err)),
        };
        if let Err(err) = std::fs::rename(&staging, &live) {
            if moved_aside && let Err(back) = std::fs::rename(&replaced, &live) {
                eprintln!(
                    "coxia: the previous snapshot is in {}: {back}",
                    replaced.display()
                );
            }
            return Err(io_error(&live)(err));
        }
        remove_if_present(&replaced)
    }

    pub fn read(&self, env: &str, name: &str) -> Result<Manifest, SnapshotError> {
        check_names(env, name)?;
        read_json(&self.manifest_file(env, name))?.ok_or_else(|| SnapshotError::Missing {
            env: env.to_string(),
            name: name.to_string(),
        })
    }

    pub fn list(&self, env: &str) -> Result<Vec<Manifest>, SnapshotError> {
        crate::state::check_name(env)?;
        let dir = self.root.join(env);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(err) => return Err(io_error(&dir)(err)),
        };
        let mut manifests = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_error(&dir))?;
            let listed = entry
                .file_name()
                .to_str()
                .is_some_and(|name| check_name(name).is_ok());
            if !listed {
                continue;
            }
            let file = entry.path().join(MANIFEST_FILE);
            manifests.extend(read_json::<Manifest>(&file)?);
        }
        manifests.sort_by(|left, right| {
            (left.created_at_ms, &left.name).cmp(&(right.created_at_ms, &right.name))
        });
        Ok(manifests)
    }

    pub fn remove(&self, env: &str, name: &str) -> Result<(), SnapshotError> {
        check_names(env, name)?;
        let dir = self.dir(env, name);
        match std::fs::remove_dir_all(&dir) {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Err(SnapshotError::Missing {
                env: env.to_string(),
                name: name.to_string(),
            }),
            Err(err) => Err(io_error(&dir)(err)),
            Ok(()) => Ok(()),
        }
    }
}

fn reasons(skipped: &[(String, String)]) -> String {
    if skipped.is_empty() {
        return String::new();
    }
    let reasons: Vec<String> = skipped
        .iter()
        .map(|(service, reason)| format!("{service}: {reason}"))
        .collect();
    format!(" ({})", reasons.join("; "))
}

fn ensure_running(
    store: &StateStore,
    env: &str,
    entries: &[ResetEntry],
) -> Result<(), SnapshotError> {
    let state = store.read_env(env)?;
    let ready = |entry: &ResetEntry| {
        let id = NodeId::Service(entry.service.clone()).to_string();
        state
            .as_ref()
            .and_then(|state| state.nodes.get(&id))
            .is_some_and(|node| node.status == NodeStatus::Ready)
    };
    if entries.iter().all(ready) {
        return Ok(());
    }
    Err(SnapshotError::NotRunning {
        env: env.to_string(),
    })
}

fn dir_size(dir: &Path) -> Result<u64, SnapshotError> {
    let mut total = 0;
    for entry in std::fs::read_dir(dir).map_err(io_error(dir))? {
        let entry = entry.map_err(io_error(dir))?;
        let path = entry.path();
        let meta = entry.metadata().map_err(io_error(&path))?;
        total += match meta.is_dir() {
            true => dir_size(&path)?,
            false => meta.len(),
        };
    }
    Ok(total)
}

fn lua_error(plugin: &str) -> impl FnOnce(mlua::Error) -> PluginError + '_ {
    |source| PluginError::Lua {
        plugin: plugin.to_string(),
        source,
    }
}

async fn save_service(
    app: &App,
    store: &StateStore,
    dir: &Path,
    env: &str,
    entry: &ResetEntry,
) -> Result<ManifestEntry, SnapshotError> {
    crate::state::check_name(&entry.service)?;
    let service_dir = dir.join(&entry.service);
    create_private_dir(&service_dir).map_err(io_error(&service_dir))?;
    let kind_call = kind_call_with(app, store, &entry.service, env, |ctx| {
        set_snapshot_dir(&app.lua, ctx, &service_dir)
    })?;
    let plugin = kind_call.kind.plugin.as_str();
    let snapshot: Function = kind_call
        .kind
        .table
        .get("snapshot")
        .map_err(lua_error(plugin))?;
    let args = (kind_call.svc.clone(), kind_call.c, kind_call.ctx);
    let returned: Value = call(&snapshot, plugin, "snapshot", args).await?;
    let saved = app.lua.from_value(returned).map_err(lua_error(plugin))?;
    let image = kind_call
        .svc
        .get::<mlua::Table>("options")
        .and_then(|options| options.get::<Option<String>>("image"))
        .map_err(lua_error(plugin))?;
    Ok(ManifestEntry {
        kind: entry.kind.clone(),
        owned: entry.name.clone(),
        image,
        saved,
        bytes: dir_size(&service_dir)?,
    })
}

async fn save_into(
    app: &App,
    store: &StateStore,
    dir: &Path,
    manifest: &mut Manifest,
    entries: &[ResetEntry],
) -> Result<(), SnapshotError> {
    for entry in entries {
        let saved = save_service(app, store, dir, &manifest.env, entry).await?;
        manifest.services.insert(entry.service.clone(), saved);
    }
    SnapshotStore::open(&app.paths).publish(manifest)
}

pub async fn save(
    app: &App,
    env: &str,
    name: &str,
    force: bool,
) -> Result<SaveReport, SnapshotError> {
    check_name(name)?;
    let targets = data_targets(app, env, &[], "snapshot")?;
    if targets.entries.is_empty() {
        return Err(SnapshotError::Empty {
            env: env.to_string(),
            reasons: reasons(&targets.skipped),
        });
    }
    let store = StateStore::open(&app.paths)?;
    let _lock = store.lock_env(env)?;
    ensure_running(&store, env, &targets.entries)?;
    let snapshots = SnapshotStore::open(&app.paths);
    let staging = snapshots.create(env, name, force)?;
    let mut manifest = Manifest {
        version: MANIFEST_VERSION,
        env: env.to_string(),
        name: name.to_string(),
        created_at_ms: jiff::Timestamp::now().as_millisecond() as u64,
        services: BTreeMap::new(),
    };
    let saved = save_into(app, &store, &staging, &mut manifest, &targets.entries).await;
    if let Err(err) = saved {
        if let Err(cleanup) = snapshots.discard(env, name) {
            eprintln!("coxia: {cleanup}");
        }
        return Err(err);
    }
    Ok(SaveReport {
        manifest,
        skipped: targets.skipped,
    })
}

fn check_entry(
    service: &str,
    saved: &ManifestEntry,
    targets: &DataTargets,
) -> Result<(), SnapshotError> {
    let mismatch = |reason: String| SnapshotError::Mismatch {
        service: service.to_string(),
        reason,
    };
    let Some(entry) = targets
        .entries
        .iter()
        .find(|entry| entry.service == service)
    else {
        let reason = targets
            .skipped
            .iter()
            .find(|(skipped, _)| skipped == service)
            .map_or("the env no longer owns data in it", |(_, reason)| reason);
        return Err(mismatch(reason.to_string()));
    };
    if entry.kind != saved.kind {
        return Err(mismatch(format!(
            "its kind is now `{}`, the snapshot holds `{}`",
            entry.kind, saved.kind
        )));
    }
    if entry.name != saved.owned {
        return Err(mismatch(format!(
            "the env now owns `{}`, the snapshot holds `{}`",
            entry.name, saved.owned
        )));
    }
    Ok(())
}

pub fn restore_plan(app: &App, env: &str, name: &str) -> Result<RestorePlan, SnapshotError> {
    let snapshots = SnapshotStore::open(&app.paths);
    let manifest = snapshots.read(env, name)?;
    let targets = data_targets(app, env, &[], "restore")?;
    for (service, saved) in &manifest.services {
        check_entry(service, saved, &targets)?;
    }
    Ok(RestorePlan {
        manifest,
        dir: snapshots.dir(env, name),
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn store() -> (SnapshotStore, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            home: dir.path().to_path_buf(),
            config_dir: dir.path().join("config"),
            state_dir: dir.path().join("state"),
        };
        (SnapshotStore::open(&paths), dir)
    }

    fn manifest(name: &str, created_at_ms: u64) -> Manifest {
        Manifest {
            version: MANIFEST_VERSION,
            env: "shop".to_string(),
            name: name.to_string(),
            created_at_ms,
            services: BTreeMap::new(),
        }
    }

    #[test]
    fn names_are_validated() {
        for bad in ["", ".", "..", "a/b", "Bad", "-x", ".x", "a b"] {
            let err = check_name(bad).unwrap_err();
            assert!(matches!(err, SnapshotError::BadName { .. }), "{bad}: {err}");
        }
        for good in ["antes", "2026.1-x", "a_b", "0"] {
            assert!(check_name(good).is_ok(), "{good}");
        }
    }

    #[test]
    fn default_name_formats_local_time() {
        let zone = jiff::tz::offset(-3).to_time_zone();
        let now = jiff::civil::date(2026, 1, 5)
            .at(7, 8, 9, 0)
            .to_zoned_datetime(zone)
            .unwrap();
        assert_eq!(default_name(&now), "20260105-070809");
        assert!(check_name(&default_name(&now)).is_ok());
    }

    #[test]
    fn create_refuses_an_existing_name_without_force() {
        let (store, _dir) = store();
        store.create("shop", "s1", false).unwrap();
        store.publish(&manifest("s1", 1)).unwrap();
        let err = store.create("shop", "s1", false).unwrap_err();
        assert!(matches!(err, SnapshotError::Exists { .. }), "{err}");
        assert_eq!(store.read("shop", "s1").unwrap(), manifest("s1", 1));
    }

    #[test]
    fn a_forced_save_keeps_the_old_snapshot_until_it_is_published() {
        let (store, _dir) = store();
        let staging = store.create("shop", "s1", false).unwrap();
        std::fs::write(staging.join("old"), "x").unwrap();
        store.publish(&manifest("s1", 1)).unwrap();
        let live = store.dir("shop", "s1");
        assert!(live.join("old").exists());

        let staging = store.create("shop", "s1", true).unwrap();
        assert_ne!(staging, live);
        assert!(live.join("old").exists());
        store.discard("shop", "s1").unwrap();
        assert!(!staging.exists());
        assert_eq!(store.read("shop", "s1").unwrap(), manifest("s1", 1));

        let staging = store.create("shop", "s1", true).unwrap();
        std::fs::write(staging.join("new"), "y").unwrap();
        store.publish(&manifest("s1", 2)).unwrap();
        assert!(live.join("new").exists());
        assert!(!live.join("old").exists());
        assert_eq!(store.read("shop", "s1").unwrap(), manifest("s1", 2));
        let entries: Vec<String> = std::fs::read_dir(live.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(entries, ["s1"]);
    }

    #[test]
    fn list_sorts_by_creation() {
        let (store, _dir) = store();
        assert!(store.list("shop").unwrap().is_empty());
        for (name, created) in [("b", 1), ("c", 3), ("a", 2)] {
            store.create("shop", name, false).unwrap();
            store.publish(&manifest(name, created)).unwrap();
        }
        store.create("shop", "partial", false).unwrap();
        let names: Vec<String> = store
            .list("shop")
            .unwrap()
            .into_iter()
            .map(|manifest| manifest.name)
            .collect();
        assert_eq!(names, ["b", "a", "c"]);

        store.remove("shop", "a").unwrap();
        assert_eq!(store.list("shop").unwrap().len(), 2);
        let err = store.remove("shop", "a").unwrap_err();
        assert!(matches!(err, SnapshotError::Missing { .. }), "{err}");
    }
}
