//! Runs the built binary the way CI does.

use std::process::Command;

#[test]
fn prints_its_version() {
    let out = Command::new(env!("CARGO_BIN_EXE_ci-verdict")).arg("--version").output().expect("run ci-verdict");
    assert!(out.status.success());
    assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), concat!("ci-verdict ", env!("CARGO_PKG_VERSION")));
}
