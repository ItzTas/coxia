use std::collections::HashSet;
use std::path::{Path, PathBuf};

use mlua::Lua;

use crate::config::{Config, ConfigError, Declarations, SeedSource, build_config, evaluate_source};
use crate::config::{REPO_FILE, find_repo_file};
use crate::error::Error;
use crate::lua::{LuaCtx, new_runtime};
use crate::paths::Paths;
use crate::plugins::{PluginRegistry, load_plugins};
use crate::state::StateStore;
use crate::trust::{TrustError, TrustStore};

const CENTRAL_FILE: &str = "init.lua";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UntrustedMode {
    Skip,
    Refuse,
}

pub struct App {
    pub paths: Paths,
    pub lua: Lua,
    pub registry: PluginRegistry,
    pub config: Config,
    pub skipped: Vec<PathBuf>,
    pub cwd: PathBuf,
}

struct Loader<'a> {
    lua: &'a Lua,
    paths: &'a Paths,
    trust: TrustStore,
    mode: UntrustedMode,
    decls: Declarations,
    seen: HashSet<PathBuf>,
    skipped: Vec<PathBuf>,
}

impl Loader<'_> {
    async fn load_repo_file(&mut self, file: &Path) -> Result<(), Error> {
        let canonical = std::fs::canonicalize(file).map_err(|source| ConfigError::Io {
            file: file.to_path_buf(),
            source,
        })?;
        if !self.seen.insert(canonical.clone()) {
            return Ok(());
        }
        let code = std::fs::read(&canonical).map_err(|source| ConfigError::Io {
            file: canonical.clone(),
            source,
        })?;
        if !self.trust.is_trusted(&canonical, &code) {
            return self.untrusted(canonical);
        }
        evaluate_source(self.lua, &canonical, &code, &self.decls).await?;
        Ok(())
    }

    fn untrusted(&mut self, path: PathBuf) -> Result<(), Error> {
        if self.mode == UntrustedMode::Refuse {
            return Err(TrustError::Untrusted { path }.into());
        }
        self.skipped.push(path);
        Ok(())
    }

    async fn load_includes(&mut self) -> Result<(), Error> {
        let mut done = 0;
        loop {
            let includes = self.decls.includes();
            let Some((listing, entry)) = includes.get(done) else {
                return Ok(());
            };
            done += 1;
            let target = self.include_target(listing, entry);
            if !target.is_file() {
                return Err(ConfigError::Invalid {
                    file: listing.clone(),
                    message: format!("include `{entry}`: {} does not exist", target.display()),
                }
                .into());
            }
            self.load_repo_file(&target).await?;
        }
    }

    fn include_target(&self, listing: &Path, entry: &str) -> PathBuf {
        let expanded = self.paths.expand_home(entry);
        let base = listing.parent().unwrap_or(Path::new("/"));
        base.join(expanded).join(REPO_FILE)
    }
}

impl App {
    pub async fn load(cwd: PathBuf, mode: UntrustedMode) -> Result<App, Error> {
        App::load_with(Paths::from_env()?, cwd, mode).await
    }

    pub async fn load_with(paths: Paths, cwd: PathBuf, mode: UntrustedMode) -> Result<App, Error> {
        let lua = new_runtime(&paths).map_err(|err| Error::Usage(err.to_string()))?;
        let registry = load_plugins(&lua, &paths).await?;
        let mut loader = Loader {
            lua: &lua,
            paths: &paths,
            trust: TrustStore::load(&paths)?,
            mode,
            decls: Declarations::new(),
            seen: HashSet::new(),
            skipped: Vec::new(),
        };
        let central = paths.config_dir.join(CENTRAL_FILE);
        match std::fs::read(&central) {
            Ok(code) => evaluate_source(&lua, &central, &code, &loader.decls).await?,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(source) => {
                return Err(ConfigError::Io {
                    file: central,
                    source,
                }
                .into());
            }
        }
        loader.load_includes().await?;
        if let Some(repo_file) = find_repo_file(&cwd) {
            loader.load_repo_file(&repo_file).await?;
            loader.load_includes().await?;
        }
        let (decls, skipped) = (loader.decls, loader.skipped);
        let store = StateStore::open(&paths)?;
        let known = store.read_instances_or_empty();
        let seeds = SeedSource {
            cwd: cwd.clone(),
            registered: known.instances.values().cloned().collect(),
            live: store.env_names()?.into_iter().collect(),
        };
        let config = build_config(decls, &registry, &paths, &seeds)?;
        if let Err(err) = store.prune_instances(&known, &config.rules, skipped.is_empty(), &paths) {
            eprintln!("coxia: warning: could not prune the instance registry: {err}");
        }
        reject_builtin_commands(&registry, &config)?;
        reject_clashing_services(&registry, &config)?;
        allow_process_paths(&lua, &config);
        register_services(&lua, &config);
        Ok(App {
            paths,
            lua,
            registry,
            config,
            skipped,
            cwd,
        })
    }

    pub async fn without_config(paths: Paths, cwd: PathBuf) -> Result<App, Error> {
        let lua = new_runtime(&paths).map_err(|err| Error::Usage(err.to_string()))?;
        let registry = load_plugins(&lua, &paths).await?;
        let config = build_config(
            Declarations::new(),
            &registry,
            &paths,
            &SeedSource::default(),
        )?;
        Ok(App {
            paths,
            lua,
            registry,
            config,
            skipped: Vec::new(),
            cwd,
        })
    }
}

fn reject_builtin_commands(registry: &PluginRegistry, config: &Config) -> Result<(), Error> {
    let builtin = crate::cli::builtin_command_names();
    let commands = registry.commands.iter().chain(&config.commands);
    for (name, command) in commands {
        let first = name.split_whitespace().next().unwrap_or_default();
        if builtin.iter().any(|reserved| reserved == first) {
            return Err(Error::Usage(format!(
                "command `{name}` from `{}` starts with the built-in subcommand `{first}`, so it could never run",
                command.plugin
            )));
        }
    }
    Ok(())
}

fn reject_clashing_services(registry: &PluginRegistry, config: &Config) -> Result<(), Error> {
    let builtin = crate::cli::builtin_command_names();
    let firsts: Vec<(&str, &str, &str)> = registry
        .commands
        .iter()
        .chain(&config.commands)
        .filter_map(|(name, command)| {
            Some((
                name.split_whitespace().next()?,
                name.as_str(),
                command.plugin.as_str(),
            ))
        })
        .collect();
    for service in config.services.values() {
        let has_commands = registry
            .kinds
            .get(&service.kind)
            .is_some_and(|kind| !kind.commands.is_empty());
        if !has_commands {
            continue;
        }
        let name = service.name.as_str();
        if builtin.iter().any(|reserved| reserved == name) {
            return Err(Error::Usage(format!(
                "service `{name}` has commands but shares its name with the built-in subcommand `{name}`, so they could never run"
            )));
        }
        if let Some((_, command, plugin)) = firsts.iter().find(|(first, _, _)| *first == name) {
            return Err(Error::Usage(format!(
                "service `{name}` has commands but shares its name with the first word of the command `{command}` from `{plugin}`"
            )));
        }
    }
    Ok(())
}

fn register_services(lua: &Lua, config: &Config) {
    let Some(ctx) = lua.app_data_ref::<LuaCtx>() else {
        return;
    };
    let services = config
        .services
        .values()
        .map(|service| (service.name.clone(), service.shared));
    ctx.services.borrow_mut().extend(services);
}

fn allow_process_paths(lua: &Lua, config: &Config) {
    let Some(ctx) = lua.app_data_ref::<LuaCtx>() else {
        return;
    };
    let process_paths = config
        .envs
        .values()
        .flat_map(|env| env.processes.values())
        .map(|process| process.path.clone());
    let base_dirs = config.envs.values().map(|env| env.base_dir.clone());
    let mut roots = ctx.allowed_roots.borrow_mut();
    roots.extend(process_paths);
    roots.extend(base_dirs);
}
