use std::io::IsTerminal;

use clap::{Args, Subcommand};
use jiff::Timestamp;
use jiff::tz::TimeZone;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::reset_cmd::{
    data_hook_result, print_stopped, replace_data, skipped_json,
};
use crate::cli::commands::up_cmd::{print_report, up_document};
use crate::error::Error;
use crate::orchestrator::DataStep;
use crate::select::resolve_env;
use crate::snapshot::{Manifest, RestorePlan, SnapshotStore, default_name, restore_plan, save};

#[derive(Debug, Args)]
pub struct SnapshotArgs {
    #[command(subcommand)]
    pub command: SnapshotCommand,
}

#[derive(Debug, Subcommand)]
pub enum SnapshotCommand {
    /// Save the data an environment owns (name defaults to the local time, YYYYMMDD-HHMMSS)
    Save(SaveArgs),
    /// Replace the data an environment owns with a snapshot and bring it up again
    Restore(RestoreArgs),
    /// List the snapshots of an environment
    List(SnapshotListArgs),
    /// Delete a snapshot
    Rm(RmArgs),
}

#[derive(Debug, Args)]
pub struct SaveArgs {
    pub name: Option<String>,
    #[arg(long)]
    pub env: Option<String>,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RestoreArgs {
    pub name: String,
    #[arg(long)]
    pub env: Option<String>,
    #[arg(long)]
    pub force: bool,
    #[arg(long)]
    pub yes: bool,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct SnapshotListArgs {
    #[arg(long)]
    pub env: Option<String>,
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RmArgs {
    pub name: String,
    #[arg(long)]
    pub env: Option<String>,
    #[arg(long)]
    pub json: bool,
}

fn human_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut value = bytes as f64 / 1024.0;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if value < 10.0 {
        return format!("{value:.1} {}", UNITS[unit]);
    }
    format!("{value:.0} {}", UNITS[unit])
}

fn local_time(ms: u64) -> Result<String, Error> {
    let stamp = Timestamp::from_millisecond(ms as i64)
        .map_err(|err| Error::Usage(format!("bad snapshot time {ms}: {err}")))?;
    let zoned = stamp.to_zoned_datetime(TimeZone::system());
    Ok(zoned.strftime("%Y-%m-%d %H:%M:%S").to_string())
}

fn service_names(manifest: &Manifest) -> String {
    let names: Vec<&str> = manifest.services.keys().map(String::as_str).collect();
    names.join(",")
}

fn snapshot_json(manifest: &Manifest) -> serde_json::Value {
    let services: Vec<serde_json::Value> = manifest
        .services
        .iter()
        .map(|(service, entry)| {
            serde_json::json!({
                "service": service,
                "kind": entry.kind,
                "owned": entry.owned,
                "image": entry.image,
                "bytes": entry.bytes,
            })
        })
        .collect();
    serde_json::json!({
        "name": manifest.name,
        "env": manifest.env,
        "created_at_ms": manifest.created_at_ms,
        "services": services,
        "bytes": manifest.bytes(),
    })
}

async fn load(env: Option<&str>, untrusted: UntrustedMode) -> Result<(App, String), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd, untrusted).await?;
    let interactive = std::io::stdin().is_terminal();
    let env = resolve_env(&app, env, interactive)?;
    Ok((app, env))
}

async fn save_cmd(args: SaveArgs) -> Result<(), Error> {
    let (app, env) = load(args.env.as_deref(), UntrustedMode::Refuse).await?;
    let name = match args.name {
        Some(name) => name,
        None => default_name(&jiff::ZonedDateTime::now()),
    };
    let report = save(&app, &env, &name, args.force).await?;
    if args.json {
        let document = serde_json::json!({
            "version": 1,
            "snapshot": snapshot_json(&report.manifest),
            "skipped": skipped_json(&report.skipped),
        });
        println!("{document}");
        return Ok(());
    }
    for (service, reason) in &report.skipped {
        println!("skipped: {service} ({reason})");
    }
    let manifest = &report.manifest;
    println!(
        "saved: {} ({}, {})",
        manifest.name,
        service_names(manifest),
        human_size(manifest.bytes())
    );
    Ok(())
}

fn confirm_lines(env: &str, plan: &RestorePlan) -> Vec<String> {
    let manifest = &plan.manifest;
    let mut lines = vec![format!(
        "restore replaces this data of env `{env}` with snapshot `{}`:",
        manifest.name
    )];
    lines.extend(
        manifest
            .services
            .iter()
            .map(|(service, entry)| format!("  {}  {service}  {}", entry.kind, entry.owned)),
    );
    lines
}

async fn restore_cmd(args: RestoreArgs) -> Result<(), Error> {
    let (app, env) = load(args.env.as_deref(), UntrustedMode::Refuse).await?;
    let plan = restore_plan(&app, &env, &args.name)?;
    let lines = confirm_lines(&env, &plan);
    let step = DataStep::Restore(plan);
    let flags = (args.force, args.yes);
    let Some((stopped, report)) = replace_data(&app, &env, step, flags, lines).await? else {
        eprintln!("coxia: cancelled, nothing was restored");
        return Ok(());
    };
    if args.json {
        let mut document = up_document(&report);
        document["snapshot"] = serde_json::json!(args.name);
        document["restored"] = serde_json::json!(report.data);
        document["stopped_dependants"] = serde_json::json!(stopped.stopped);
        println!("{document}");
        return data_hook_result(&stopped, &report);
    }
    print_stopped(&stopped);
    for entry in &report.data {
        println!("restored: {} ({})", entry.service, entry.name);
    }
    print_report(&report);
    data_hook_result(&stopped, &report)
}

fn list_lines(manifests: &[Manifest]) -> Result<Vec<String>, Error> {
    let mut rows = Vec::new();
    for manifest in manifests {
        rows.push([
            manifest.name.clone(),
            local_time(manifest.created_at_ms)?,
            service_names(manifest),
            human_size(manifest.bytes()),
        ]);
    }
    let width = |column: usize| rows.iter().map(|row| row[column].len()).max().unwrap_or(0);
    let widths = [width(0), width(1), width(2)];
    Ok(rows
        .iter()
        .map(|[name, created, services, size]| {
            format!(
                "{name:<w0$}  {created:<w1$}  {services:<w2$}  {size}",
                w0 = widths[0],
                w1 = widths[1],
                w2 = widths[2]
            )
        })
        .collect())
}

async fn list_cmd(args: SnapshotListArgs) -> Result<(), Error> {
    let (app, env) = load(args.env.as_deref(), UntrustedMode::Skip).await?;
    let manifests = SnapshotStore::open(&app.paths).list(&env)?;
    if args.json {
        let snapshots: Vec<serde_json::Value> = manifests.iter().map(snapshot_json).collect();
        let document = serde_json::json!({ "version": 1, "env": env, "snapshots": snapshots });
        println!("{document}");
        return Ok(());
    }
    for line in list_lines(&manifests)? {
        println!("{line}");
    }
    Ok(())
}

async fn rm_cmd(args: RmArgs) -> Result<(), Error> {
    let (app, env) = load(args.env.as_deref(), UntrustedMode::Skip).await?;
    SnapshotStore::open(&app.paths).remove(&env, &args.name)?;
    if args.json {
        let document = serde_json::json!({ "version": 1, "env": env, "removed": args.name });
        println!("{document}");
        return Ok(());
    }
    println!("removed: {}", args.name);
    Ok(())
}

pub async fn snapshot_cmd(_app_args: &AppArgs, args: SnapshotArgs) -> Result<(), Error> {
    match args.command {
        SnapshotCommand::Save(args) => save_cmd(args).await,
        SnapshotCommand::Restore(args) => restore_cmd(args).await,
        SnapshotCommand::List(args) => list_cmd(args).await,
        SnapshotCommand::Rm(args) => rm_cmd(args).await,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn human_size_uses_binary_units() {
        for (bytes, expected) in [
            (0, "0 B"),
            (1023, "1023 B"),
            (1024, "1.0 KiB"),
            (12 * 1024 + 100, "12 KiB"),
            (3_565_158, "3.4 MiB"),
            (5 * 1024 * 1024 * 1024, "5.0 GiB"),
        ] {
            assert_eq!(human_size(bytes), expected, "{bytes}");
        }
    }
}
