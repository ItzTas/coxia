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
