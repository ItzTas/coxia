mod commands;
pub mod confirm;
mod external;
mod service;

use clap::{CommandFactory, FromArgMatches, Parser, Subcommand};

use crate::error::Error;
use commands::allow_cmd::{AllowArgs, allow_cmd, deny_cmd};
use commands::completions_cmd::{CompletionsArgs, completions_cmd};
use commands::down_cmd::{DownArgs, down_cmd};
use commands::exclude_cmd::{ExcludeArgs, exclude_cmd};
use commands::list_cmd::{ListArgs, list_cmd};
use commands::logpipe_cmd::{LogpipeArgs, logpipe_cmd};
use commands::logs_cmd::{LogsArgs, logs_cmd};
use commands::plugins_cmd::{PluginsArgs, plugins_cmd};
use commands::reset_cmd::{ResetArgs, reset_cmd};
use commands::snapshot_cmd::{SnapshotArgs, snapshot_cmd};
use commands::status_cmd::{StatusArgs, status_cmd};
use commands::up_cmd::{UpArgs, up_cmd};
use external::{external_cmd, help_section};

#[derive(Debug, Clone, Default, clap::Args)]
pub struct AppArgs {}

#[derive(Debug, Parser)]
#[command(name = "coxia", version, arg_required_else_help = true)]
pub struct Cli {
    #[command(flatten)]
    app_args: AppArgs,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(name = "__logpipe", hide = true)]
    Logpipe(LogpipeArgs),
    /// Bring an environment up
    Up(UpArgs),
    /// Stop an environment
    Down(DownArgs),
    /// Delete the data an environment owns in its services and bring it up clean
    Reset(ResetArgs),
    /// Save, restore, list and delete snapshots of an environment's data
    Snapshot(SnapshotArgs),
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
    /// Print the completion script of a shell
    Completions(CompletionsArgs),
    #[command(external_subcommand)]
    External(Vec<String>),
}

pub fn builtin_command_names() -> Vec<String> {
    let mut names: Vec<String> = Cli::command()
        .get_subcommands()
        .map(|command| command.get_name().to_string())
        .collect();
    names.push("help".to_string());
    names
}

fn help_requested() -> bool {
    let first = std::env::args().nth(1);
    matches!(first.as_deref(), None | Some("-h" | "--help" | "help"))
}

fn parse() -> Cli {
    let mut command = Cli::command();
    if help_requested()
        && let Some(section) = help_section()
    {
        command = command.after_help(section);
    }
    let mut matches = command.get_matches();
    Cli::from_arg_matches_mut(&mut matches).unwrap_or_else(|err| err.exit())
}

pub fn run() -> i32 {
    let cli = parse();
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
            Command::Logpipe(args) => logpipe_cmd(args).await,
            Command::Up(args) => up_cmd(&cli.app_args, args).await,
            Command::Down(args) => down_cmd(&cli.app_args, args).await,
            Command::Reset(args) => reset_cmd(&cli.app_args, args).await,
            Command::Snapshot(args) => snapshot_cmd(&cli.app_args, args).await,
            Command::Status(args) => status_cmd(&cli.app_args, args).await,
            Command::Logs(args) => logs_cmd(&cli.app_args, args).await,
            Command::List(args) => list_cmd(&cli.app_args, args).await,
            Command::Plugins(args) => plugins_cmd(&cli.app_args, args).await,
            Command::Exclude(args) => exclude_cmd(&cli.app_args, args).await,
            Command::Allow(args) => allow_cmd(&cli.app_args, args).await,
            Command::Deny(args) => deny_cmd(&cli.app_args, args).await,
            Command::Completions(args) => completions_cmd(&cli.app_args, args).await,
            Command::External(words) => external_cmd(&cli.app_args, words).await,
        }
    })
}
