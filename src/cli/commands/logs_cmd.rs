use std::io::{IsTerminal, Write};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Args;
use jiff::tz::TimeZone;

use crate::app::{App, UntrustedMode};
use crate::cli::AppArgs;
use crate::cli::commands::list_cmd::warn_skipped;
use crate::error::Error;
use crate::logs::{
    Filter, LogEntry, LogSource, LogsError, Style, Tail, column_width, follow, parse_since,
    resolve_sources,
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

fn tails(sources: &[LogSource]) -> Vec<Tail> {
    sources
        .iter()
        .filter_map(|source| match source {
            LogSource::File { name, path } => Some(Tail::new(name, path)),
            LogSource::Container { .. } => None,
        })
        .collect()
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
    let logs_dir = app.paths.state_dir.join("logs").join(&env);
    let env_def = app.config.envs.get(&env);
    let sources = resolve_sources(
        &logs_dir,
        env_def,
        state.as_ref(),
        &args.names,
        &args.except,
    )?;
    let since_ms = match &args.since {
        Some(text) => {
            let window = parse_since(text)?;
            Some(now_ms().saturating_sub(window.as_millis() as u64))
        }
        None => None,
    };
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
    let mut tails = tails(&sources);
    let result = match args.follow {
        true => {
            follow(&mut tails, |index, entry| {
                emit(&style, &filter, index, entry)
            })
            .await
        }
        false => print_all(&mut tails, &style, &filter),
    };
    closed_pipe_is_clean(result)?;
    Ok(())
}

fn print_all(tails: &mut [Tail], style: &Style, filter: &Filter<'_>) -> Result<(), LogsError> {
    for (index, tail) in tails.iter_mut().enumerate() {
        let entries = tail.poll()?;
        for entry in entries.into_iter().chain(tail.finish()) {
            emit(style, filter, index, entry)?;
        }
    }
    Ok(())
}
