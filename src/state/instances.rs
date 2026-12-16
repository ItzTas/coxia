use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use super::{FileLock, STATE_VERSION, StateError, StateStore, read_json, write_json};
use crate::config::{RuleDef, RuleOrigin, instance_name, is_stale};
use crate::paths::Paths;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct InstanceRegistry {
    pub version: u32,
    pub instances: BTreeMap<String, RuleOrigin>,
}

impl InstanceRegistry {
    pub fn prune(
        &mut self,
        rules: &BTreeMap<String, RuleDef>,
        live: &BTreeSet<String>,
        undeclared_is_stale: bool,
        paths: &Paths,
    ) -> bool {
        let before = self.instances.len();
        self.instances
            .retain(|_, entry| !is_stale(rules, entry, live, undeclared_is_stale, paths));
        self.instances.len() != before
    }
}

impl StateStore {
    fn instances_file(&self) -> PathBuf {
        self.dir.join("instances.json")
    }

    pub fn read_instances(&self) -> Result<InstanceRegistry, StateError> {
        Ok(read_json(&self.instances_file())?.unwrap_or_default())
    }

    pub fn read_instances_or_empty(&self) -> InstanceRegistry {
        self.read_instances().unwrap_or_else(|err| {
            eprintln!("coxia: warning: ignoring the instance registry: {err}");
            InstanceRegistry::default()
        })
    }

    pub fn write_instances(&self, registry: &InstanceRegistry) -> Result<(), StateError> {
        write_json(&self.instances_file(), registry)
    }

    pub fn lock_instances(&self) -> Result<FileLock, StateError> {
        FileLock::acquire(&self.dir.join("locks").join("instances.lock"))
    }

    pub fn record_instances(&self, origins: &[RuleOrigin]) -> Result<(), StateError> {
        if origins.is_empty() {
            return Ok(());
        }
        let _guard = self.lock_instances()?;
        let mut registry = self.read_instances()?;
        let mut changed = false;
        for origin in origins {
            let dir = std::fs::canonicalize(&origin.dir).unwrap_or_else(|_| origin.dir.clone());
            let entry = RuleOrigin {
                rule: origin.rule.clone(),
                dir,
            };
            let name = instance_name(&entry.rule, &entry.dir);
            if registry.instances.get(&name) != Some(&entry) {
                registry.instances.insert(name, entry);
                changed = true;
            }
        }
        if !changed {
            return Ok(());
        }
        registry.version = STATE_VERSION;
        self.write_instances(&registry)
    }

    pub fn prune_instances(
        &self,
        seen: &InstanceRegistry,
        rules: &BTreeMap<String, RuleDef>,
        rules_complete: bool,
        paths: &Paths,
    ) -> Result<(), StateError> {
        let live: BTreeSet<String> = self.env_names()?.into_iter().collect();
        if !seen.clone().prune(rules, &live, rules_complete, paths) {
            return Ok(());
        }
        let _guard = self.lock_instances()?;
        let mut registry = self.read_instances()?;
        let live: BTreeSet<String> = self.env_names()?.into_iter().collect();
        if registry.prune(rules, &live, rules_complete, paths) {
            registry.version = STATE_VERSION;
            self.write_instances(&registry)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::EnvState;

    struct Fixture {
        _dir: tempfile::TempDir,
        root: PathBuf,
        store: StateStore,
        paths: Paths,
        rules: BTreeMap<String, RuleDef>,
    }

    fn fixture() -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let paths = Paths {
            home: root.clone(),
            config_dir: root.join("config"),
            state_dir: root.join("state"),
        };
        let lua = mlua::Lua::new();
        let rule = RuleDef {
            name: "kc".into(),
            origin: root.join("init.lua"),
            applies: vec![format!("{}/repos/*-keycloak", root.display())],
            env: lua.create_function(|_, ()| Ok(())).unwrap(),
        };
        let store = StateStore::open(&paths).unwrap();
        Fixture {
            _dir: dir,
            root,
            store,
            paths,
            rules: BTreeMap::from([("kc".to_string(), rule)]),
        }
    }

    fn entry(fixture: &Fixture, name: &str, make_dir: bool) -> (String, RuleOrigin) {
        let dir = fixture.root.join("repos").join(name);
        if make_dir {
            std::fs::create_dir_all(&dir).unwrap();
        }
        let origin = RuleOrigin {
            rule: "kc".into(),
            dir,
        };
        (instance_name("kc", &origin.dir), origin)
    }

    fn pruned(fixture: &Fixture, registry: &mut InstanceRegistry) -> bool {
        let live: BTreeSet<String> = fixture.store.env_names().unwrap().into_iter().collect();
        registry.prune(&fixture.rules, &live, true, &fixture.paths)
    }

    #[test]
    fn registry_round_trip() {
        let fixture = fixture();
        assert_eq!(
            fixture.store.read_instances().unwrap(),
            InstanceRegistry::default()
        );
        let (name, origin) = entry(&fixture, "a-keycloak", true);
        fixture
            .store
            .record_instances(std::slice::from_ref(&origin))
            .unwrap();
        let registry = fixture.store.read_instances().unwrap();
        assert_eq!(registry.version, STATE_VERSION);
        assert_eq!(registry.instances, BTreeMap::from([(name, origin.clone())]));
    }

    #[test]
    fn prune_removes_entries_whose_dir_is_gone() {
        let fixture = fixture();
        let (name, origin) = entry(&fixture, "a-keycloak", false);
        let mut registry = InstanceRegistry::default();
        registry.instances.insert(name, origin);
        assert!(pruned(&fixture, &mut registry));
        assert!(registry.instances.is_empty());
    }

    #[test]
    fn prune_keeps_entries_with_state() {
        let fixture = fixture();
        let (name, origin) = entry(&fixture, "a-keycloak", false);
        fixture.store.write_env(&EnvState::new(&name)).unwrap();
        let mut registry = InstanceRegistry::default();
        registry.instances.insert(name.clone(), origin);
        assert!(!pruned(&fixture, &mut registry));
        assert!(registry.instances.contains_key(&name));
    }

    #[test]
    fn prune_removes_entries_of_removed_rules() {
        let mut fixture = fixture();
        let (name, origin) = entry(&fixture, "a-keycloak", true);
        let mut registry = InstanceRegistry::default();
        registry.instances.insert(name, origin);
        assert!(!pruned(&fixture, &mut registry));
        fixture.rules.clear();
        assert!(pruned(&fixture, &mut registry));
        assert!(registry.instances.is_empty());
    }

    #[test]
    fn prune_removes_entries_the_rule_no_longer_matches() {
        let fixture = fixture();
        let dir = fixture.root.join("repos/plain");
        std::fs::create_dir_all(&dir).unwrap();
        let mut registry = InstanceRegistry::default();
        registry.instances.insert(
            "kc:plain".into(),
            RuleOrigin {
                rule: "kc".into(),
                dir,
            },
        );
        assert!(pruned(&fixture, &mut registry));
    }

    #[test]
    fn prune_instances_writes_only_when_something_changed() {
        let fixture = fixture();
        let (_, kept) = entry(&fixture, "a-keycloak", true);
        let (gone_name, gone) = entry(&fixture, "b-keycloak", false);
        fixture.store.record_instances(&[kept]).unwrap();
        let mut registry = fixture.store.read_instances().unwrap();
        registry.instances.insert(gone_name, gone);
        fixture.store.write_instances(&registry).unwrap();
        let seen = fixture.store.read_instances().unwrap();
        fixture
            .store
            .prune_instances(&seen, &fixture.rules, true, &fixture.paths)
            .unwrap();
        assert_eq!(fixture.store.read_instances().unwrap().instances.len(), 1);
    }

    #[test]
    fn a_corrupt_registry_is_an_error_naming_the_file_and_empty_when_lenient() {
        let fixture = fixture();
        std::fs::create_dir_all(&fixture.paths.state_dir).unwrap();
        std::fs::write(fixture.paths.state_dir.join("instances.json"), "{oops").unwrap();
        let err = fixture.store.read_instances().unwrap_err();
        assert!(err.to_string().contains("instances.json"), "{err}");
        assert_eq!(
            fixture.store.read_instances_or_empty(),
            InstanceRegistry::default()
        );
    }
}
