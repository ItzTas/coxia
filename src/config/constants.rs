pub const CONFIG_PLUGIN: &str = "config";
pub const DEFAULT_RUNNER: &str = "background";
pub const DEFAULT_READY_TIMEOUT_SECS: u64 = 180;
pub const DEFAULT_STOP_GRACE_SECS: u64 = 10;
pub const USE_KEY: &str = "use";
pub const SHARED_SLUG: &str = "shared";
pub const HOOK_EVENTS: [&str; 3] = ["before_up", "after_up", "after_down"];
pub const ENV_KEYS: [&str; 7] = [
    "applies",
    "groups",
    "requires",
    "runner",
    "vars",
    "processes",
    "logs",
];
