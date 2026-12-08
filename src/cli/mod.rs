use clap::Parser;

use crate::error::Error;

#[derive(Debug, Parser)]
#[command(name = "coxia", version)]
pub struct Cli {}

pub fn run() -> i32 {
    let _cli = Cli::parse();
    match execute() {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("coxia: {err}");
            err.exit_code()
        }
    }
}

fn execute() -> Result<(), Error> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async { Ok(()) })
}
