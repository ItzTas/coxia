mod constants;
mod discover;
mod dsl;
mod parse;
mod types;

pub use constants::SHARED_SLUG;
pub use discover::{REPO_FILE, find_repo_file};
pub use dsl::{Declarations, evaluate_file, evaluate_source};
pub use parse::{build_config, env_slug};
pub use types::{
    Config, ConfigError, EnvDef, LogsDef, ProcessDef, ReadyCheck, ReadyKind, ServiceDef, Settings,
    Vars,
};
