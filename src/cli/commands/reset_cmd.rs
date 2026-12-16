use std::collections::BTreeSet;
use std::io::IsTerminal;

use clap::Args;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::up_cmd::{hook_result, print_report, up_document};
use crate::cli::confirm::confirm;
use crate::error::Error;
use crate::orchestrator::{
    DataStep, DataTargets, DownError, StopReport, UpOptions, UpReport, data_dependants,
    data_targets, stop_for_data, up,
};
use crate::select::resolve_env;
use crate::state::StateStore;

#[derive(Debug, Args)]
pub struct ResetArgs {
    pub env: Option<String>,
    #[arg(long = "service", value_name = "NAME")]
    pub services: Vec<String>,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

fn nothing_to_reset(env: &str, skipped: &[(String, String)]) -> Error {
    let reasons: Vec<String> = skipped
        .iter()
        .map(|(service, reason)| format!("{service}: {reason}"))
        .collect();
    let mut message = format!("env `{env}` owns no data that reset can delete");
    if !reasons.is_empty() {
        message.push_str(&format!(" ({})", reasons.join("; ")));
    }
    Error::Usage(message)
}

fn confirm_lines(env: &str, targets: &DataTargets) -> Vec<String> {
    let mut lines = vec![format!("reset deletes this data of env `{env}`:")];
    lines.extend(
        targets
            .entries
            .iter()
            .map(|entry| format!("  {}  {}  {}", entry.kind, entry.service, entry.name)),
    );
    lines
}

pub fn skipped_json(skipped: &[(String, String)]) -> serde_json::Value {
    skipped
        .iter()
        .map(|(service, reason)| serde_json::json!({ "service": service, "reason": reason }))
        .collect()
}

pub async fn replace_data(
    app: &App,
    env: &str,
    step: DataStep,
    (force, yes): (bool, bool),
    mut lines: Vec<String>,
) -> Result<Option<(StopReport, UpReport)>, Error> {
    let services = step.services().unwrap_or_default();
    let store = StateStore::open(&app.paths)?;
    let dependants = data_dependants(app, &store, env, &services).await?;
    if !dependants.is_empty() && !force {
        let env = env.to_string();
        return Err(DownError::DataInUse { env, dependants }.into());
    }
    if !dependants.is_empty() {
        lines.push(format!(
            "and stops {} (not restarted)",
            dependants.join(", ")
        ));
    }
    if !confirm(&lines, yes)? {
        return Ok(None);
    }
    let stopped = stop_for_data(app, env, &services, force).await?;
    match up(app, env, &UpOptions { data: step }).await {
        Ok(report) => Ok(Some((stopped, report))),
        Err(err) => {
            stopped.warn();
            Err(err.into())
        }
    }
}

pub fn data_hook_result(stopped: &StopReport, report: &UpReport) -> Result<(), Error> {
    let failures: Vec<String> = stopped
        .hook_failures
        .iter()
        .chain(&report.hook_failures)
        .cloned()
        .collect();
    hook_result(&failures)
}

pub async fn reset_cmd(_app_args: &AppArgs, args: ResetArgs) -> Result<(), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd, UntrustedMode::Refuse).await?;
    let interactive = std::io::stdin().is_terminal();
    let env = resolve_env(&app, args.env.as_deref(), interactive)?;
    let targets = data_targets(&app, &env, &args.services, "reset")?;
    if targets.entries.is_empty() {
        return Err(nothing_to_reset(&env, &targets.skipped));
    }
    let services: BTreeSet<String> = targets
        .entries
        .iter()
        .map(|entry| entry.service.clone())
        .collect();
    let step = DataStep::Reset { services };
    let flags = (args.force, args.yes);
    let lines = confirm_lines(&env, &targets);
    let Some((stopped, report)) = replace_data(&app, &env, step, flags, lines).await? else {
        eprintln!("coxia: cancelled, nothing was reset");
        return Ok(());
    };
    if args.json {
        let mut document = up_document(&report);
        document["reset"] = serde_json::json!(report.data);
        document["skipped"] = skipped_json(&targets.skipped);
        document["stopped_dependants"] = serde_json::json!(stopped.stopped);
        println!("{document}");
        return data_hook_result(&stopped, &report);
    }
    print_stopped(&stopped);
    for (service, reason) in &targets.skipped {
        println!("skipped: {service} ({reason})");
    }
    for entry in &report.data {
        println!("reset: {} ({})", entry.service, entry.name);
    }
    print_report(&report);
    data_hook_result(&stopped, &report)
}

pub fn print_stopped(stopped: &StopReport) {
    if stopped.stopped.is_empty() {
        return;
    }
    println!("stopped: {} (not restarted)", stopped.stopped.join(", "));
}
