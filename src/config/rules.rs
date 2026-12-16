use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use mlua::Value;

use super::constants::CONFIG_PLUGIN;
use super::dsl::{Raw, RawDecl};
use super::parse::{applies_patterns, index, list_field, sch, valid_env_name};
use super::types::{ConfigError, RuleDef, RuleOrigin, SeedSource};
use crate::lua::{Phase, set_phase};
use crate::paths::Paths;
use crate::plugins::{PluginError, call_sync, without_traceback};
use crate::schema::Fields;
use crate::select::nearest_matching_ancestor;

fn slug_head(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit()
}

pub fn slug(name: &str) -> String {
    let replaced: String = name
        .to_lowercase()
        .chars()
        .map(|c| match slug_head(c) || matches!(c, '.' | '_' | '-') {
            true => c,
            false => '-',
        })
        .collect();
    match replaced.starts_with(slug_head) {
        true => replaced,
        false => format!("x{replaced}"),
    }
}

fn last_component(dir: &Path) -> String {
    dir.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn instance_name(rule: &str, dir: &Path) -> String {
    format!("{rule}:{}", slug(&last_component(dir)))
}

pub fn nearest_match(rule: &RuleDef, cwd: &Path, paths: &Paths) -> Option<PathBuf> {
    nearest_matching_ancestor(&rule.applies, cwd, paths)
}

fn valid_rule_name(name: &str) -> bool {
    valid_env_name(name) && !name.contains(':')
}

fn parse_rule(raw: &RawDecl, paths: &Paths) -> Result<RuleDef, ConfigError> {
    let file = &raw.origin;
    if !valid_rule_name(&raw.name) {
        return Err(ConfigError::BadRuleName {
            name: raw.name.clone(),
            file: file.clone(),
        });
    }
    let path = format!("rule[{}]", raw.name);
    let mut fields = Fields::new(raw.table.clone(), &path);
    let applies = sch(file, list_field(&mut fields, "applies", &path))?;
    let env = sch(file, fields.req("env"))?;
    sch(file, fields.finish())?;
    Ok(RuleDef {
        name: raw.name.clone(),
        origin: file.clone(),
        applies: applies_patterns(paths, &format!("rule `{}`", raw.name), &applies)?,
        env,
    })
}

pub(super) fn parse_rules(
    raw: &Raw,
    paths: &Paths,
) -> Result<BTreeMap<String, RuleDef>, ConfigError> {
    index("rule", &raw.rules)?
        .into_values()
        .map(|decl| Ok((decl.name.clone(), parse_rule(decl, paths)?)))
        .collect()
}

pub(super) fn collect_seeds(
    rules: &BTreeMap<String, RuleDef>,
    source: &SeedSource,
    paths: &Paths,
) -> Vec<RuleOrigin> {
    let mut seeds: Vec<RuleOrigin> = rules
        .values()
        .filter_map(|rule| {
            let dir = nearest_match(rule, &source.cwd, paths)?;
            Some(RuleOrigin {
                rule: rule.name.clone(),
                dir,
            })
        })
        .collect();
    for entry in &source.registered {
        let stale = source
            .live
            .as_ref()
            .is_some_and(|live| is_stale(rules, entry, live, paths));
        if rules.contains_key(&entry.rule) && !stale && !seeds.contains(entry) {
            seeds.push(entry.clone());
        }
    }
    seeds
}

pub fn is_stale(
    rules: &BTreeMap<String, RuleDef>,
    entry: &RuleOrigin,
    live: &BTreeSet<String>,
    paths: &Paths,
) -> bool {
    if live.contains(&instance_name(&entry.rule, &entry.dir)) {
        return false;
    }
    match rules.get(&entry.rule) {
        None => true,
        Some(rule) => {
            !entry.dir.is_dir()
                || nearest_match(rule, &entry.dir, paths).as_deref() != Some(entry.dir.as_path())
        }
    }
}

pub(super) fn describe(seed: &RuleOrigin) -> String {
    format!("rule `{}` for {}", seed.rule, seed.dir.display())
}

pub(super) fn rule_failure(rule: &RuleDef, seed: &RuleOrigin, message: String) -> ConfigError {
    ConfigError::Rule {
        rule: rule.name.clone(),
        file: rule.origin.clone(),
        dir: seed.dir.clone(),
        message,
    }
}

fn call_message(err: PluginError) -> String {
    match err {
        PluginError::Call { source, .. } => without_traceback(&source),
        other => other.to_string(),
    }
}

pub(super) fn instance_decl(rule: &RuleDef, seed: &RuleOrigin) -> Result<RawDecl, ConfigError> {
    let fail = |message: String| rule_failure(rule, seed, message);
    let lua = rule.env.weak_lua().upgrade();
    let m = lua.create_table().map_err(|err| fail(err.to_string()))?;
    m.set("dir", seed.dir.display().to_string())
        .and_then(|()| m.set("name", last_component(&seed.dir)))
        .map_err(|err| fail(err.to_string()))?;
    let previous = lua.app_data_ref::<Phase>().map(|phase| *phase);
    set_phase(&lua, Phase::Loading);
    let called: Result<Value, PluginError> = call_sync(&rule.env, CONFIG_PLUGIN, "env", m);
    if let Some(previous) = previous {
        set_phase(&lua, previous);
    }
    let value = called.map_err(|err| fail(call_message(err)))?;
    let Value::Table(table) = value else {
        return Err(fail(format!(
            "env(m) must return a table, got {}",
            value.type_name()
        )));
    };
    let sets_applies = table
        .contains_key("applies")
        .map_err(|err| fail(err.to_string()))?;
    if sets_applies {
        return Err(fail(
            "the table env(m) returns cannot set `applies`, the rule's own `applies` is used"
                .to_string(),
        ));
    }
    Ok(RawDecl {
        name: instance_name(&rule.name, &seed.dir),
        origin: rule.origin.clone(),
        table,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::Paths;
    use std::path::{Path, PathBuf};

    #[test]
    fn slug_lowercases_and_replaces() {
        assert_eq!(slug("My Theme"), "my-theme");
        assert_eq!(slug("gestao-dv_keycloak.v2"), "gestao-dv_keycloak.v2");
        assert_eq!(slug("ção"), "x--o");
    }

    #[test]
    fn slug_of_dot_dot_is_prefixed() {
        assert_eq!(slug(".."), "x..");
        assert_eq!(slug(""), "x");
        assert_eq!(slug("_a"), "x_a");
    }

    #[test]
    fn instance_name_joins_rule_and_slug() {
        let name = instance_name("kc-theme", Path::new("/w/Gestao-DV-Keycloak"));
        assert_eq!(name, "kc-theme:gestao-dv-keycloak");
    }

    #[test]
    fn nearest_match_picks_the_closest_ancestor() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let cwd = root.join("a-keycloak/src/x");
        std::fs::create_dir_all(&cwd).unwrap();
        std::fs::create_dir_all(root.join("a-keycloak/src/x-keycloak")).unwrap();
        let paths = Paths {
            home: root.clone(),
            config_dir: root.join("config"),
            state_dir: root.join("state"),
        };
        let lua = mlua::Lua::new();
        let rule = RuleDef {
            name: "kc".into(),
            origin: root.join("init.lua"),
            applies: vec![
                format!("{}/*-keycloak", root.display()),
                "~/a-keycloak/src/*-keycloak".into(),
            ],
            env: lua.create_function(|_, ()| Ok(())).unwrap(),
        };
        assert_eq!(
            nearest_match(&rule, &cwd, &paths),
            Some(root.join("a-keycloak"))
        );
        assert_eq!(
            nearest_match(&rule, &root.join("a-keycloak/src/x-keycloak"), &paths),
            Some(root.join("a-keycloak/src/x-keycloak"))
        );
        assert_eq!(nearest_match(&rule, &root, &paths), None::<PathBuf>);
    }
}
