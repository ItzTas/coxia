use std::process::ExitStatus;
use std::time::{Duration, Instant};

use rustix::process::{Pid, Signal, kill_process_group, test_kill_process_group};
use tokio::process::{Child, Command};

use super::types::ComposeError;

const STOP_GRACE: Duration = Duration::from_secs(2);
const GONE_POLL: Duration = Duration::from_millis(50);

pub(super) struct Group {
    pub child: Child,
    pgid: Option<Pid>,
    finished: bool,
}

impl Group {
    pub fn spawn(command: &mut Command) -> Result<Group, ComposeError> {
        let child = command
            .process_group(0)
            .spawn()
            .map_err(ComposeError::Spawn)?;
        let pgid = child.id().and_then(|id| Pid::from_raw(id as i32));
        Ok(Group {
            child,
            pgid,
            finished: false,
        })
    }

    pub async fn wait(&mut self) -> Result<ExitStatus, ComposeError> {
        let status = self.child.wait().await.map_err(ComposeError::Spawn)?;
        self.finished = true;
        Ok(status)
    }

    fn gone(&mut self, pgid: Pid) -> bool {
        let _ = self.child.try_wait();
        test_kill_process_group(pgid).is_err()
    }
}

impl Drop for Group {
    fn drop(&mut self) {
        let Some(pgid) = self.pgid.filter(|_| !self.finished) else {
            return;
        };
        let _ = kill_process_group(pgid, Signal::INT);
        let deadline = Instant::now() + STOP_GRACE;
        while Instant::now() < deadline {
            if self.gone(pgid) {
                return;
            }
            std::thread::sleep(GONE_POLL);
        }
        let _ = kill_process_group(pgid, Signal::KILL);
    }
}
