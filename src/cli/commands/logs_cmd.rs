use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::Args;
use jiff::tz::TimeZone;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::list_cmd::warn_skipped;
use crate::compose::ComposeError;
use crate::error::Error;
use crate::logs::{
    ContainerLog, Filter, LogEntry, LogSource, LogsError, Style, Tail, column_width, follow,
    known_containers, parse_since, resolve_sources,
};
use crate::select::{require_known, resolve_env};
use crate::state::StateStore;

#[derive(Debug, Args)]
pub struct LogsArgs {
    pub names: Vec<String>,
    #[arg(long)]
    pub env: Option<String>,
    #[arg(short = 'f', long)]
    pub follow: bool,
    #[arg(long, value_delimiter = ',')]
    pub except: Vec<String>,
    #[arg(long)]
    pub since: Option<String>,
    #[arg(long)]
    pub grep: Option<String>,
    #[arg(long)]
    pub timestamps: bool,
    #[arg(long)]
    pub json: bool,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

struct Readers {
    tails: BTreeMap<usize, Tail>,
    containers: Vec<ContainerLog>,
}

fn readers(
    state_dir: &Path,
    sources: &[LogSource],
    follow: bool,
    since: Option<Duration>,
) -> Result<Readers, LogsError> {
    let mut readers = Readers {
        tails: BTreeMap::new(),
        containers: Vec::new(),
    };
    for (index, source) in sources.iter().enumerate() {
        match source {
            LogSource::File { name, path } => {
                readers.tails.insert(index, Tail::new(name, path));
            }
            LogSource::Container {
                name,
                project,
                service,
            } => {
                let target = (name.as_str(), project.as_str(), service.as_str());
                let log = ContainerLog::new(state_dir, index, target, follow, since)?;
                readers.containers.push(log);
            }
        }
    }
    Ok(readers)
}

fn emit(
    style: &Style,
    filter: &Filter<'_>,
    index: usize,
    entry: LogEntry,
) -> Result<(), LogsError> {
    if !filter.keeps(&entry) {
        return Ok(());
    }
    let mut out = std::io::stdout().lock();
    writeln!(out, "{}", style.render(index, &entry)?)?;
    out.flush()?;
    Ok(())
}

fn closed_pipe_is_clean(result: Result<(), LogsError>) -> Result<(), LogsError> {
    match result {
        Err(LogsError::Output(err)) if err.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        other => other,
    }
}

pub async fn logs_cmd(_app_args: &AppArgs, args: LogsArgs) -> Result<(), Error> {
    let cwd = std::env::current_dir()?;
    let app = App::load(cwd, UntrustedMode::Skip).await?;
    warn_skipped(&app);
    let env = match &args.env {
        Some(env) => {
            require_known(&app, env)?;
            env.clone()
        }
        None => resolve_env(&app, None, std::io::stdin().is_terminal())?,
    };
    let state = StateStore::open(&app.paths)?.read_env(&env)?;
    let state_dir = &app.paths.state_dir;
    let logs_dir = state_dir.join("logs").join(&env);
    let env_def = app.config.envs.get(&env);
    let services = &app.config.services;
    let containers = known_containers(state_dir, services, &env, env_def, state.as_ref())?;
    let sources = resolve_sources(
        &logs_dir,
        env_def,
        state.as_ref(),
        &containers,
        &args.names,
        &args.except,
    )?;
    let window = args.since.as_deref().map(parse_since).transpose()?;
    let since_ms = window.map(|window| now_ms().saturating_sub(window.as_millis() as u64));
    let no_hide = Default::default();
    let filter = Filter {
        hide: env_def.map_or(&no_hide, |env| &env.logs.hide),
        grep: args.grep.as_deref(),
        since_ms,
    };
    let style = Style {
        width: column_width(&sources),
        color: !args.json && std::io::stdout().is_terminal(),
        clock: (args.timestamps && !args.json).then(TimeZone::system),
        json: args.json,
    };
    let Readers {
        mut tails,
        containers,
    } = readers(state_dir, &sources, args.follow, window)?;
    let result = match args.follow {
        true => {
            follow(&mut tails, containers, |index, entry| {
                emit(&style, &filter, index, entry)
            })
            .await
        }
        false => print_all(tails, containers, &style, &filter).await,
    };
    closed_pipe_is_clean(result)?;
    Ok(())
}

async fn print_all(
    mut tails: BTreeMap<usize, Tail>,
    containers: Vec<ContainerLog>,
    style: &Style,
    filter: &Filter<'_>,
) -> Result<(), LogsError> {
    let mut fetches: BTreeMap<usize, _> = containers
        .into_iter()
        .map(|container| (container.index, tokio::spawn(container.read())))
        .collect();
    let count = tails.len() + fetches.len();
    for index in 0..count {
        let entries = match (tails.get_mut(&index), fetches.remove(&index)) {
            (Some(tail), _) => {
                let mut entries = tail.poll()?;
                entries.extend(tail.finish());
                entries
            }
            (None, Some(fetch)) => fetch.await.map_err(ComposeError::from)??,
            (None, None) => Vec::new(),
        };
        for entry in entries {
            emit(style, filter, index, entry)?;
        }
    }
    Ok(())
}
