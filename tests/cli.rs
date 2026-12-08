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
