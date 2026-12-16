use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};

use globset::GlobBuilder;

use crate::app::App;
use crate::config::EnvDef;
use crate::error::Error;
use crate::paths::Paths;
use crate::state::{StateStore, check_name};

const GLOB_CHARS: [char; 4] = ['*', '?', '[', '{'];

#[derive(Debug, thiserror::Error)]
pub enum SelectError {
    #[error("no environment named `{name}`")]
    NoSuchEnv { name: String },
    #[error("no instance named `{name}` is known, run `coxia up` from inside that directory once")]
    NoSuchInstance { name: String },
    #[error("no environment applies to {}", .cwd.display())]
    NoneHere { cwd: PathBuf },
    #[error("several environments apply here, name one of: {}", .candidates.join(", "))]
    Ambiguous { candidates: Vec<String> },
    #[error("`{input}` is not one of the listed environments")]
    BadChoice { input: String },
    #[error("reading the choice: {0}")]
    Input(#[from] std::io::Error),
}

fn canonical_pattern(pattern: &str, paths: &Paths) -> String {
    let expanded = paths.expand_home(pattern).display().to_string();
    let glob_at = expanded.find(GLOB_CHARS).unwrap_or(expanded.len());
    let Some(split) = expanded[..glob_at].rfind('/') else {
        return expanded;
    };
    let (fixed, rest) = expanded.split_at(split);
    let root = if fixed.is_empty() { "/" } else { fixed };
    match std::fs::canonicalize(root) {
        Ok(real) => format!("{}{rest}", real.display().to_string().trim_end_matches('/')),
        Err(_) => expanded,
    }
}

pub fn build_glob(pattern: &str) -> Result<globset::Glob, globset::Error> {
    GlobBuilder::new(pattern).literal_separator(true).build()
}

fn matches(pattern: &str, candidate: &Path) -> bool {
    build_glob(pattern).is_ok_and(|glob| glob.compile_matcher().is_match(candidate))
}

fn canonical_dir(dir: &Path) -> PathBuf {
    std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf())
}

pub(crate) fn nearest_matching_ancestor(
    patterns: &[String],
    cwd: &Path,
    paths: &Paths,
) -> Option<PathBuf> {
    let patterns: Vec<String> = patterns
        .iter()
        .map(|pattern| canonical_pattern(pattern, paths))
        .collect();
    canonical_dir(cwd)
        .ancestors()
        .find(|candidate| patterns.iter().any(|pattern| matches(pattern, candidate)))
        .map(Path::to_path_buf)
}

pub fn applies_here(env: &EnvDef, cwd: &Path, paths: &Paths) -> bool {
    match &env.rule {
        Some(rule) => canonical_dir(cwd).starts_with(&rule.dir),
        None => nearest_matching_ancestor(&env.applies, cwd, paths).is_some(),
    }
}

fn choose(candidates: Vec<String>) -> Result<String, SelectError> {
    let mut err = std::io::stderr().lock();
    writeln!(err, "Several environments apply here:")?;
    for (index, name) in candidates.iter().enumerate() {
        writeln!(err, "  {}) {name}", index + 1)?;
    }
    write!(err, "Choose one: ")?;
    err.flush()?;
    let mut input = String::new();
    std::io::stdin().lock().read_line(&mut input)?;
    let input = input.trim();
    input
        .parse::<usize>()
        .ok()
        .and_then(|number| number.checked_sub(1))
        .and_then(|index| candidates.get(index))
        .cloned()
        .ok_or_else(|| SelectError::BadChoice {
            input: input.to_string(),
        })
}

fn missing(app: &App, name: &str) -> SelectError {
    let name = name.to_string();
    let is_instance = name
        .split_once(':')
        .is_some_and(|(rule, _)| app.config.rules.contains_key(rule));
    match is_instance {
        true => SelectError::NoSuchInstance { name },
        false => SelectError::NoSuchEnv { name },
    }
}

pub fn require_known(app: &App, name: &str) -> Result<(), Error> {
    check_name(name).map_err(|err| Error::Usage(err.to_string()))?;
    if app.config.envs.contains_key(name) {
        return Ok(());
    }
    let store = StateStore::open(&app.paths)?;
    match store.read_env(name)? {
        Some(_) => Ok(()),
        None => Err(missing(app, name).into()),
    }
}

pub fn resolve_env(
    app: &App,
    name: Option<&str>,
    interactive: bool,
) -> Result<String, SelectError> {
    if let Some(name) = name {
        return match app.config.envs.contains_key(name) {
            true => Ok(name.to_string()),
            false => Err(missing(app, name)),
        };
    }
    let mut candidates: Vec<String> = app
        .config
        .envs
        .values()
        .filter(|env| applies_here(env, &app.cwd, &app.paths))
        .map(|env| env.name.clone())
        .collect();
    match candidates.len() {
        0 => Err(SelectError::NoneHere {
            cwd: app.cwd.clone(),
        }),
        1 => Ok(candidates.remove(0)),
        _ if interactive => choose(candidates),
        _ => Err(SelectError::Ambiguous { candidates }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Vars;
    use std::collections::BTreeMap;

    fn paths(home: &Path) -> Paths {
        Paths::from_vars(|key| (key == "HOME").then(|| home.display().to_string())).unwrap()
    }

    fn env(applies: &[String]) -> EnvDef {
        EnvDef {
            name: "e".into(),
            origin: PathBuf::new(),
            base_dir: PathBuf::new(),
            rule: None,
            applies: applies.to_vec(),
            groups: Vec::new(),
            requires: Vec::new(),
            runner: None,
            vars: Vars::Table(BTreeMap::new()),
            processes: BTreeMap::new(),
            contributions: BTreeMap::new(),
            logs: Default::default(),
            plugin_settings: BTreeMap::new(),
        }
    }

    fn tree() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("x/y-api")).unwrap();
        std::fs::create_dir_all(root.join("repo-a/src/deep")).unwrap();
        (dir, root)
    }

    #[test]
    fn star_does_not_cross_slashes() {
        let (_dir, root) = tree();
        let paths = paths(&root);
        let pattern = [format!("{}/*-api", root.display())];
        assert!(!applies_here(&env(&pattern), &root.join("x/y-api"), &paths));
        let flat = [format!("{}/x/*-api", root.display())];
        assert!(applies_here(&env(&flat), &root.join("x/y-api"), &paths));
    }

    #[test]
    fn a_parent_directory_matches() {
        let (_dir, root) = tree();
        let paths = paths(&root);
        let pattern = [format!("{}/repo-*", root.display())];
        assert!(applies_here(
            &env(&pattern),
            &root.join("repo-a/src/deep"),
            &paths
        ));
    }

    #[test]
    fn tilde_expands_to_home() {
        let (_dir, root) = tree();
        let paths = paths(&root);
        let pattern = ["~/repo-*".to_string()];
        assert!(applies_here(
            &env(&pattern),
            &root.join("repo-a/src"),
            &paths
        ));
    }

    #[test]
    fn symlinked_pattern_roots_still_match() {
        let (_dir, root) = tree();
        let link = root.join("link");
        std::os::unix::fs::symlink(root.join("repo-a"), &link).unwrap();
        let paths = paths(&root);
        let pattern = [format!("{}/*", link.display())];
        assert!(applies_here(
            &env(&pattern),
            &root.join("repo-a/src/deep"),
            &paths
        ));
    }

    #[test]
    fn an_instance_applies_inside_its_matched_dir() {
        let (_dir, root) = tree();
        let paths = paths(&root);
        let instance = EnvDef {
            rule: Some(crate::config::RuleOrigin {
                rule: "r".into(),
                dir: root.join("repo-a"),
            }),
            ..env(&[])
        };
        assert!(applies_here(
            &instance,
            &root.join("repo-a/src/deep"),
            &paths
        ));
        assert!(applies_here(&instance, &root.join("repo-a"), &paths));
        assert!(!applies_here(&instance, &root.join("x/y-api"), &paths));
    }
}
