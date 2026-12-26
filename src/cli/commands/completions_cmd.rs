use std::io::Write;

use clap::{Args, Command, CommandFactory};
use clap_complete::Shell;

use crate::cli::{AppArgs, Cli};
use crate::error::Error;

#[derive(Debug, Args)]
pub struct CompletionsArgs {
    pub shell: Shell,
}

fn visible_command() -> Command {
    let full = Cli::command();
    let visible: Vec<Command> = full
        .get_subcommands()
        .filter(|command| !command.is_hide_set())
        .cloned()
        .collect();
    Command::new("coxia")
        .version(env!("CARGO_PKG_VERSION"))
        .args(full.get_arguments().cloned())
        .subcommands(visible)
}

pub async fn completions_cmd(_app_args: &AppArgs, args: CompletionsArgs) -> Result<(), Error> {
    let mut script = Vec::new();
    clap_complete::generate(args.shell, &mut visible_command(), "coxia", &mut script);
    std::io::stdout().write_all(&script)?;
    Ok(())
}
