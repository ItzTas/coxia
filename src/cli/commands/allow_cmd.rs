use std::path::PathBuf;

use clap::Args;

use crate::cli::AppArgs;
use crate::config::find_repo_file;
use crate::error::Error;
use crate::paths::Paths;
use crate::state::StateStore;
use crate::trust::TrustStore;

#[derive(Debug, Args)]
pub struct AllowArgs {
    pub path: Option<PathBuf>,
    #[arg(long)]
    pub json: bool,
}

fn target(args: &AllowArgs) -> Result<PathBuf, Error> {
    let found = match &args.path {
        Some(path) => Some(path.clone()),
        None => find_repo_file(&std::env::current_dir()?),
    };
    let path = found
        .ok_or_else(|| Error::Usage("no .coxia.lua found above the current directory".into()))?;
    Ok(std::fs::canonicalize(&path).unwrap_or(path))
}

fn report(path: &std::path::Path, trusted: bool, json: bool) {
    if json {
        let document = serde_json::json!({ "version": 1, "path": path, "trusted": trusted });
        println!("{document}");
        return;
    }
    println!("{}", path.display());
}

pub async fn allow_cmd(_app_args: &AppArgs, args: AllowArgs) -> Result<(), Error> {
    let path = target(&args)?;
    let paths = Paths::from_env()?;
    let _lock = StateStore::open(&paths)?.lock_trust()?;
    let mut store = TrustStore::load(&paths)?;
    store.allow(&path)?;
    report(&path, true, args.json);
    Ok(())
}

pub async fn deny_cmd(_app_args: &AppArgs, args: AllowArgs) -> Result<(), Error> {
    let path = target(&args)?;
    let paths = Paths::from_env()?;
    let _lock = StateStore::open(&paths)?.lock_trust()?;
    let mut store = TrustStore::load(&paths)?;
    store.deny(&path)?;
    report(&path, false, args.json);
    Ok(())
}
