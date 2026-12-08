use std::io::IsTerminal;

use clap::Args;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::up_cmd::hook_result;
use crate::error::Error;
use crate::orchestrator::down;
use crate::select::{require_known, resolve_env};

#[derive(Debug, Args)]
pub struct DownArgs {
    pub env: Option<String>,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub json: bool,
}

pub async fn down_cmd(_app_args: &AppArgs, args: DownArgs) -> Result<(), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd, UntrustedMode::Refuse).await?;
    let env = match args.env {
        Some(env) => {
            require_known(&app, &env)?;
            env
        }
        None => resolve_env(&app, None, std::io::stdin().is_terminal())?,
    };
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
