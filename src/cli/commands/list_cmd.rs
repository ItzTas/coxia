use clap::Args;
use mlua::LuaSerdeExt;
use serde::Serialize;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::config::EnvDef;
use crate::error::Error;
use crate::lua::{Phase, set_phase};
use crate::orchestrator::Runners;
use crate::plugins::{FormatImpl, call_sync};
use crate::select::applies_here;
use crate::state::StateStore;

#[derive(Debug, Args)]
pub struct ListArgs {
    pub group: Option<String>,
    #[arg(long)]
    pub here: bool,
    #[arg(long, conflicts_with = "json")]
    pub format: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Serialize)]
struct ListEntry {
    name: String,
    groups: Vec<String>,
    running: bool,
    here: bool,
    rule: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    live: Option<bool>,
}

fn entries(app: &App, args: &ListArgs) -> Result<Vec<ListEntry>, Error> {
    let store = StateStore::open(&app.paths)?;
    let selected = app
        .config
        .envs
        .values()
        .filter(|env| args.group.as_ref().is_none_or(|g| env.groups.contains(g)));
    let mut entries = Vec::new();
    for env in selected {
        let here = applies_here(env, &app.cwd, &app.paths);
        if args.here && !here {
            continue;
        }
        entries.push(entry(&store, env, here)?);
    }
    Ok(entries)
}

fn entry(store: &StateStore, env: &EnvDef, here: bool) -> Result<ListEntry, Error> {
    let running = store
        .read_env(&env.name)?
        .is_some_and(|state| state.is_running());
    Ok(ListEntry {
        name: env.name.clone(),
        groups: env.groups.clone(),
        running,
        here,
        rule: env.rule.as_ref().map(|origin| origin.rule.clone()),
        live: None,
    })
}

fn find_format<'a>(app: &'a App, name: &str) -> Result<&'a FormatImpl, Error> {
    let user = app.config.formats.get(name);
    let plugin = app.registry.formats.get(name);
    if let (Some(user), Some(plugin)) = (user, plugin) {
        return Err(Error::Usage(format!(
            "format `{name}` is defined by both `{}` and `{}`",
            user.plugin, plugin.plugin
        )));
    }
    user.or(plugin).ok_or_else(|| {
        let mut known: Vec<&String> = app
            .config
            .formats
            .keys()
            .chain(app.registry.formats.keys())
            .collect();
        known.sort();
        known.dedup();
        let known = known
            .iter()
            .map(|name| name.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        Error::Usage(format!(
            "unknown format `{name}`, known formats: {}",
            if known.is_empty() { "none" } else { &known }
        ))
    })
}

fn render(app: &App, format: &FormatImpl, entries: &[ListEntry]) -> Result<String, Error> {
    set_phase(&app.lua, Phase::Running);
    let envs = app
        .lua
        .to_value(entries)
        .map_err(|err| Error::Usage(err.to_string()))?;
    Ok(call_sync(&format.render, &format.plugin, "render", envs)?)
}

async fn mark_live(app: &App, entries: &mut [ListEntry]) -> Result<(), Error> {
    set_phase(&app.lua, Phase::Running);
    let store = StateStore::open(&app.paths)?;
    let runners = Runners::new(app, &store);
    for entry in entries {
        let Some(state) = store.read_env(&entry.name)? else {
            entry.live = Some(false);
            continue;
        };
        match runners.host_live(&state).await {
            Ok(live) => entry.live = Some(live),
            Err(err) => eprintln!("coxia: warning: env `{}`: {err}", entry.name),
        }
    }
    Ok(())
}

pub fn warn_skipped(app: &App) {
    for path in &app.skipped {
        eprintln!(
            "coxia: warning: {} is not trusted and was skipped, run `coxia allow {}` to trust it",
            path.display(),
            path.display()
        );
    }
}

pub async fn list_cmd(_app_args: &AppArgs, args: ListArgs) -> Result<(), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd, UntrustedMode::Skip).await?;
    warn_skipped(&app);
    let format = args
        .format
        .as_deref()
        .map(|name| find_format(&app, name))
        .transpose()?;
    let mut entries = entries(&app, &args)?;
    if let Some(format) = format {
        mark_live(&app, &mut entries).await?;
        println!("{}", render(&app, format, &entries)?);
        return Ok(());
    }
    if args.json {
        println!("{}", serde_json::json!({ "version": 1, "envs": entries }));
        return Ok(());
    }
    for entry in &entries {
        match &entry.rule {
            Some(rule) => println!("{}  (rule {rule})", entry.name),
            None => println!("{}", entry.name),
        }
    }
    Ok(())
}
