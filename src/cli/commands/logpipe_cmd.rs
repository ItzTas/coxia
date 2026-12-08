use std::path::PathBuf;

use clap::Args;

use crate::error::Error;

#[derive(Debug, Args)]
pub struct LogpipeArgs {
    pub path: PathBuf,
    #[arg(long)]
    pub tee: bool,
}

pub async fn logpipe_cmd(args: LogpipeArgs) -> Result<(), Error> {
    crate::logpipe::run(&args.path, args.tee)?;
    Ok(())
}
