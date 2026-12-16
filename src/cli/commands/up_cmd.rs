use std::io::IsTerminal;

use clap::Args;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::error::Error;
use crate::orchestrator::{NodeReport, UpOptions, UpReport, up};
use crate::select::resolve_env;

#[derive(Debug, Args)]
pub struct UpArgs {
    pub env: Option<String>,
    #[arg(long)]
    pub json: bool,
}

fn node_line(node: &NodeReport) -> String {
    let mut line = format!("✓ {}  ready", node.name);
    if let Some(url) = &node.url {
        line.push_str(&format!("  {url}"));
    }
    if let Some(runner) = &node.runner {
        line.push_str(&format!("  ({runner})"));
    }
    line
}

pub fn print_report(report: &UpReport) {
    for node in &report.nodes {
        println!("{}", node_line(node));
    }
    for line in &report.summary {
        println!("{line}");
    }
    let names: Vec<&str> = report.nodes.iter().map(|node| node.name.as_str()).collect();
    println!("logs:  coxia logs [{}] -f", names.join("|"));
}

pub fn up_document(report: &UpReport) -> serde_json::Value {
    serde_json::json!({
        "version": 1,
        "env": report.env,
        "nodes": report.nodes,
        "summary": report.summary,
    })
}

pub fn hook_result(failures: &[String]) -> Result<(), Error> {
    for failure in failures {
        eprintln!("coxia: {failure}");
    }
    match failures.len() {
        0 => Ok(()),
        count => Err(Error::Hooks(count)),
    }
}

pub async fn up_cmd(_app_args: &AppArgs, args: UpArgs) -> Result<(), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd, UntrustedMode::Refuse).await?;
    let interactive = std::io::stdin().is_terminal();
    let env = resolve_env(&app, args.env.as_deref(), interactive)?;
    let report = up(&app, &env, &UpOptions::default()).await?;
    if args.json {
        println!("{}", up_document(&report));
        return hook_result(&report.hook_failures);
    }
    print_report(&report);
    hook_result(&report.hook_failures)
}
