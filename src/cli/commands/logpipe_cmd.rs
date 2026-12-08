use std::path::PathBuf;

use clap::Args;
use tokio::signal::unix::{SignalKind, signal};

use crate::error::Error;

#[derive(Debug, Args)]
pub struct LogpipeArgs {
    pub path: PathBuf,
    #[arg(long)]
    pub tee: bool,
}

pub async fn logpipe_cmd(args: LogpipeArgs) -> Result<(), Error> {
    let _guards = [
        signal(SignalKind::terminate())?,
        signal(SignalKind::interrupt())?,
        signal(SignalKind::hangup())?,
    ];
    crate::logpipe::run(&args.path, args.tee)?;
    Ok(())
}
