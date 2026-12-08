use std::path::Path;

use clap::Args;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::list_cmd::warn_skipped;
use crate::config::find_repo_file;
use crate::envfile::{append_to_exclude, repo_root};
use crate::error::Error;

#[derive(Debug, Args)]
pub struct ExcludeArgs {
    #[arg(long)]
    pub json: bool,
}

fn env_file_entries(app: &App, root: &Path) -> Vec<String> {
    app.config
        .envs
        .values()
        .flat_map(|env| env.processes.values())
        .filter(|process| {
            process
                .path
                .canonicalize()
                .is_ok_and(|path| path.starts_with(root))
        })
        .flat_map(|process| process.env_files.iter())
        .map(|file| file.to_string_lossy().into_owned())
        .collect()
}

pub async fn exclude_cmd(_app_args: &AppArgs, args: ExcludeArgs) -> Result<(), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd.clone(), UntrustedMode::Skip).await?;
    warn_skipped(&app);
    let root =
        repo_root(&cwd).ok_or_else(|| Error::Usage("not inside a git repository".to_string()))?;
    let mut entries: Vec<String> = find_repo_file(&cwd)
        .map(|file| file.to_string_lossy().into_owned())
        .into_iter()
        .collect();
    entries.extend(env_file_entries(&app, &root));
    let refs: Vec<&str> = entries.iter().map(String::as_str).collect();
    let added = append_to_exclude(&root, &refs)?.unwrap_or_default();
    if args.json {
        println!("{}", serde_json::json!({ "version": 1, "added": added }));
        return Ok(());
    }
    for entry in &added {
        println!("{entry}");
    }
    Ok(())
}
