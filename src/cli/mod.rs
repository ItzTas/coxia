mod commands;

use clap::{Parser, Subcommand};

use crate::error::Error;
use commands::logpipe_cmd::{LogpipeArgs, logpipe_cmd};

#[derive(Debug, Parser)]
#[command(name = "coxia", version)]
pub struct Cli {
    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    #[command(name = "__logpipe", hide = true)]
    Logpipe(LogpipeArgs),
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
            None => Ok(()),
        }
    })
}
