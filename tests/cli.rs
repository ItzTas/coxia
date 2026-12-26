mod common;

#[test]
fn version_prints_name_and_version() {
    let out = common::Sandbox::new().coxia(&["--version"]);
    assert!(out.status.success());
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        format!("coxia {}", env!("CARGO_PKG_VERSION"))
    );
}

#[test]
fn unknown_flag_exits_with_2() {
    let out = common::Sandbox::new().coxia(&["--nope"]);
    assert_eq!(out.status.code(), Some(2));
}

#[test]
fn bare_coxia_prints_help_and_exits_with_2() {
    let out = common::Sandbox::new().coxia(&[]);
    assert_eq!(out.status.code(), Some(2));
    let help = String::from_utf8_lossy(&out.stderr);
    assert!(help.contains("Usage: coxia"), "{help}");
    assert!(help.contains("Bring an environment up"), "{help}");
    assert!(help.contains("tmux attach"), "{help}");
}

#[test]
fn completions_script_covers_the_subcommands_of_each_shell() {
    for shell in ["bash", "zsh", "fish"] {
        let out = common::Sandbox::new().coxia(&["completions", shell]);
        assert!(out.status.success(), "{shell}");
        let script = String::from_utf8_lossy(&out.stdout);
        assert!(script.contains("coxia"), "{shell}: {script}");
        assert!(script.contains("snapshot"), "{shell}: {script}");
        assert!(!script.contains("__logpipe"), "{shell}: {script}");
    }
}

#[test]
fn completions_work_with_a_broken_configuration() {
    let sandbox = common::Sandbox::new();
    sandbox.write_config("env (");
    let out = sandbox.coxia(&["completions", "bash"]);
    assert!(out.status.success());
}

#[test]
fn completions_for_an_unknown_shell_exit_with_2() {
    let out = common::Sandbox::new().coxia(&["completions", "tcsh"]);
    assert_eq!(out.status.code(), Some(2));
}
