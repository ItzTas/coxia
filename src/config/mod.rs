mod constants;
mod dsl;
mod parse;
mod types;

pub use dsl::{Declarations, evaluate_file};
pub use parse::build_config;
pub use types::{
    Config, ConfigError, EnvDef, LogsDef, ProcessDef, ReadyCheck, ReadyKind, ServiceDef, Settings,
    Vars,
};
