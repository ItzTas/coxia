#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    #[error("usage: {0}")]
    Usage(String),
    #[error("cancelled, nothing was {0}")]
    Cancelled(&'static str),
    #[error("{0} hook(s) failed")]
    Hooks(usize),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Paths(#[from] crate::paths::PathsError),
    #[error(transparent)]
    Schema(#[from] crate::schema::SchemaError),
    #[error(transparent)]
    Proc(#[from] crate::lua::proc::ProcError),
    #[error(transparent)]
    Plugin(#[from] crate::plugins::PluginError),
    #[error(transparent)]
    Config(#[from] crate::config::ConfigError),
    #[error(transparent)]
    Trust(#[from] crate::trust::TrustError),
    #[error(transparent)]
    State(#[from] crate::state::StateError),
    #[error(transparent)]
    Select(#[from] crate::select::SelectError),
    #[error(transparent)]
    Ready(#[from] crate::ready::ReadyError),
    #[error(transparent)]
    EnvFile(#[from] crate::envfile::EnvFileError),
    #[error(transparent)]
    Logs(#[from] crate::logs::LogsError),
    #[error(transparent)]
    Graph(Box<crate::graph::GraphError>),
    #[error(transparent)]
    Up(Box<crate::orchestrator::UpError>),
    #[error(transparent)]
    Down(Box<crate::orchestrator::DownError>),
    #[error(transparent)]
    Status(Box<crate::orchestrator::StatusError>),
    #[error(transparent)]
    Snapshot(Box<crate::snapshot::SnapshotError>),
}

macro_rules! boxed_from {
    ($($error:ty => $variant:ident),*) => {$(
        impl From<$error> for Error {
            fn from(err: $error) -> Error {
                Error::$variant(Box::new(err))
            }
        }
    )*};
}

boxed_from!(
    crate::orchestrator::UpError => Up,
    crate::orchestrator::DownError => Down,
    crate::orchestrator::StatusError => Status,
    crate::snapshot::SnapshotError => Snapshot
);

fn envfile_exit_code(err: &crate::envfile::EnvFileError) -> i32 {
    match err {
        crate::envfile::EnvFileError::Tracked { .. } => 2,
        _ => 1,
    }
}

fn logs_exit_code(err: &crate::logs::LogsError) -> i32 {
    match err {
        crate::logs::LogsError::UnknownName { .. } | crate::logs::LogsError::BadDuration(_) => 2,
        _ => 1,
    }
}

fn graph_exit_code(err: &crate::graph::GraphError) -> i32 {
    match err {
        crate::graph::GraphError::Plugin(crate::plugins::PluginError::Call { .. }) => 1,
        _ => 2,
    }
}

fn up_exit_code(err: &crate::orchestrator::UpError) -> i32 {
    match err {
        crate::orchestrator::UpError::Usage(_) => 2,
        crate::orchestrator::UpError::Graph(err) => graph_exit_code(err),
        crate::orchestrator::UpError::EnvFile { source, .. } => envfile_exit_code(source),
        _ => 1,
    }
}

fn snapshot_exit_code(err: &crate::snapshot::SnapshotError) -> i32 {
    use crate::snapshot::SnapshotError;
    match err {
        SnapshotError::BadName { .. }
        | SnapshotError::Exists { .. }
        | SnapshotError::Missing { .. }
        | SnapshotError::Empty { .. } => 2,
        SnapshotError::Targets(err) => up_exit_code(err),
        _ => 1,
    }
}

impl From<crate::graph::GraphError> for Error {
    fn from(err: crate::graph::GraphError) -> Error {
        Error::Graph(Box::new(err))
    }
}

impl Error {
    pub fn exit_code(&self) -> i32 {
        match self {
            Error::Usage(_) => 2,
            Error::Io(_) | Error::Hooks(_) | Error::Cancelled(_) => 1,
            Error::Paths(_) => 2,
            Error::Schema(_) => 2,
            Error::Proc(_) => 1,
            Error::Plugin(crate::plugins::PluginError::Call { .. }) => 1,
            Error::Plugin(_) => 2,
            Error::Config(_) => 2,
            Error::Trust(crate::trust::TrustError::Untrusted { .. }) => 2,
            Error::Trust(crate::trust::TrustError::Missing { .. }) => 2,
            Error::Trust(_) => 1,
            Error::State(_) => 1,
            Error::Select(_) => 2,
            Error::Ready(_) => 1,
            Error::Logs(err) => logs_exit_code(err),
            Error::EnvFile(err) => envfile_exit_code(err),
            Error::Graph(err) => graph_exit_code(err),
            Error::Up(err) => up_exit_code(err),
            Error::Down(_) | Error::Status(_) => 1,
            Error::Snapshot(err) => snapshot_exit_code(err),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_errors_exit_with_2() {
        assert_eq!(Error::Usage("x".into()).exit_code(), 2);
    }

    #[test]
    fn a_declined_prompt_exits_with_1_and_says_nothing_happened() {
        let err = Error::Cancelled("reset");
        assert_eq!(err.exit_code(), 1);
        assert_eq!(err.to_string(), "cancelled, nothing was reset");
    }

    #[test]
    fn io_errors_exit_with_1() {
        let err = Error::Io(std::io::Error::other("x"));
        assert_eq!(err.exit_code(), 1);
    }
}
