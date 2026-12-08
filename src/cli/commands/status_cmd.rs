use clap::Args;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::list_cmd::warn_skipped;
use crate::error::Error;
use crate::orchestrator::{StatusNode, status};
use crate::select::require_known;

#[derive(Debug, Args)]
pub struct StatusArgs {
    pub env: Option<String>,
    #[arg(long)]
    pub json: bool,
}

fn node_line(node: &StatusNode) -> String {
    let mut line = format!("  {}  {}", node.name, node.status.label());
    if let Some(url) = &node.url {
        line.push_str(&format!("  {url}"));
    }
    match &node.runner {
        Some(runner) => line.push_str(&format!("  ({runner})")),
        None => line.push_str("  -"),
    }
    line
}

pub async fn status_cmd(_app_args: &AppArgs, args: StatusArgs) -> Result<(), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd, UntrustedMode::Skip).await?;
    warn_skipped(&app);
    if let Some(env) = &args.env {
        require_known(&app, env)?;
    }
    let envs = status(&app, args.env.as_deref()).await?;
    if args.json {
        println!("{}", serde_json::json!({ "version": 1, "envs": envs }));
        return Ok(());
    }
    for env in &envs {
        println!("{}", env.env);
        for node in &env.nodes {
            println!("{}", node_line(node));
        }
    }
    Ok(())
}
