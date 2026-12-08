mod commands;

use clap::{Parser, Subcommand};

use crate::error::Error;
use commands::allow_cmd::{AllowArgs, allow_cmd, deny_cmd};
use commands::down_cmd::{DownArgs, down_cmd};
use commands::exclude_cmd::{ExcludeArgs, exclude_cmd};
use commands::list_cmd::{ListArgs, list_cmd};
use commands::logpipe_cmd::{LogpipeArgs, logpipe_cmd};
use commands::logs_cmd::{LogsArgs, logs_cmd};
use commands::plugins_cmd::{PluginsArgs, plugins_cmd};
use commands::status_cmd::{StatusArgs, status_cmd};
use commands::up_cmd::{UpArgs, up_cmd};

#[derive(Debug, Clone, Default, clap::Args)]
pub struct AppArgs {}

#[derive(Debug, Parser)]
#[command(name = "coxia", version)]
pub struct Cli {
    #[command(flatten)]
    app_args: AppArgs,
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(name = "__logpipe", hide = true)]
    Logpipe(LogpipeArgs),
    /// Bring an environment up
    Up(UpArgs),
    /// Stop an environment
    Down(DownArgs),
    /// Show what is running
    Status(StatusArgs),
    /// Show and follow the logs of an environment
    Logs(LogsArgs),
    /// List the configured environments
    List(ListArgs),
    /// List the loaded plugins and what they provide
    Plugins(PluginsArgs),
    /// Add Coxia files to the repository exclude file
    Exclude(ExcludeArgs),
    /// Trust a repository configuration file
    Allow(AllowArgs),
    /// Withdraw trust from a repository configuration file
    Deny(AllowArgs),
}

pub fn run() -> i32 {
    let cli = Cli::parse();
    match execute(cli) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("coxia: {err}");
            err.exit_code()
        }
    }
}

fn execute(cli: Cli) -> Result<(), Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        match cli.command {
            Some(Command::Logpipe(args)) => logpipe_cmd(args).await,
            Some(Command::Up(args)) => up_cmd(&cli.app_args, args).await,
            Some(Command::Down(args)) => down_cmd(&cli.app_args, args).await,
            Some(Command::Status(args)) => status_cmd(&cli.app_args, args).await,
            Some(Command::Logs(args)) => logs_cmd(&cli.app_args, args).await,
            Some(Command::List(args)) => list_cmd(&cli.app_args, args).await,
            Some(Command::Plugins(args)) => plugins_cmd(&cli.app_args, args).await,
            Some(Command::Exclude(args)) => exclude_cmd(&cli.app_args, args).await,
            Some(Command::Allow(args)) => allow_cmd(&cli.app_args, args).await,
            Some(Command::Deny(args)) => deny_cmd(&cli.app_args, args).await,
            None => Ok(()),
        }
    })
}
