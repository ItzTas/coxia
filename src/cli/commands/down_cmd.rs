use std::io::IsTerminal;

use clap::Args;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::list_cmd::warn_skipped;
use crate::cli::commands::up_cmd::hook_result;
use crate::error::Error;
use crate::orchestrator::down;
use crate::paths::Paths;
use crate::select::{SelectError, require_known, resolve_env};
use crate::state::StateStore;

#[derive(Debug, Args)]
pub struct DownArgs {
    pub env: Option<String>,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub json: bool,
}

async fn load() -> Result<(App, bool), Error> {
    let cwd = std::env::current_dir()?;
    let paths = Paths::from_env()?;
    match App::load_with(paths.clone(), cwd.clone(), UntrustedMode::Skip).await {
        Ok(app) => {
            warn_skipped(&app);
            Ok((app, true))
        }
        Err(err) => {
            eprintln!("coxia: warning: {err}");
            eprintln!(
                "coxia: warning: the config did not load, so `down` works from the state that `up` recorded"
            );
            Ok((App::without_config(paths, cwd).await?, false))
        }
    }
}

fn unnamed(app: &App, reason: &str) -> Error {
    let names = match StateStore::open(&app.paths).and_then(|store| store.env_names()) {
        Ok(names) => names,
        Err(err) => return err.into(),
    };
    let listed = match names.is_empty() {
        true => "no env has state".to_string(),
        false => format!("envs with state: {}", names.join(", ")),
    };
    Error::Usage(format!("{reason}, so name the env to stop ({listed})"))
}

fn target(app: &App, env: Option<String>, config_loaded: bool) -> Result<String, Error> {
    match (env, config_loaded) {
        (Some(env), _) => {
            require_known(app, &env)?;
            Ok(env)
        }
        (None, true) => match resolve_env(app, None, std::io::stdin().is_terminal()) {
            Err(err @ SelectError::NoneHere { .. }) => Err(unnamed(app, &err.to_string())),
            resolved => Ok(resolved?),
        },
        (None, false) => Err(unnamed(app, "the config did not load")),
    }
}

pub async fn down_cmd(_app_args: &AppArgs, args: DownArgs) -> Result<(), Error> {
    let (app, config_loaded) = load().await?;
    let env = target(&app, args.env, config_loaded)?;
    let report = down(&app, &env, args.force).await?;
    if args.json {
        let document = serde_json::json!({
            "version": 1,
            "env": report.env,
            "nodes": report.nodes,
            "kept": report.kept,
            "summary": [],
        });
        println!("{document}");
        return hook_result(&report.hook_failures);
    }
    for node in &report.nodes {
        println!("✓ {}  stopped", node.name);
    }
    for node in &report.kept {
        println!("✓ {}  kept ({})", node.name, node.reason());
    }
    hook_result(&report.hook_failures)
}
