//! Runs the built binary on a throwaway git repository.

use std::path::{Path, PathBuf};
use std::process::Command;

fn git(root: &Path, args: &[&str]) {
    let id = ["-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"];
    assert!(Command::new("git").args(id).args(args).current_dir(root).status().expect("git").success(), "{args:?}");
}

fn ci_verdict(root: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ci-verdict")).args(args).current_dir(root).output().expect("run ci-verdict");
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Two commits: the second moves `a.rs` into `docs/`.
fn repo(name: &str) -> PathBuf {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("docs")).expect("mkdir");
    git(&root, &["init", "-q"]);
    let config = "nothing = ['docs/**']\n[check.rust]\npaths = ['*.rs']\n[check.deny]\npaths = ['Cargo.lock']\n";
    std::fs::write(root.join("ci-verdict.toml"), config).expect("write");
    std::fs::write(root.join("a.rs"), "fn a() {}\n").expect("write");
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "one"]);
    git(&root, &["mv", "a.rs", "docs/a.rs"]);
    git(&root, &["commit", "-qm", "two"]);
    root
}

#[test]
fn a_plan_is_judged_against_what_ran() {
    let root = repo("round_trip");
    let (code, plan) = ci_verdict(&root, &["plan", "--base", "HEAD^"]);
    let want = r#"{"checks":{"deny":{"run":false,"why":"no changed file needs it"},"rust":{"run":true,"why":"a.rs changed"}}}"#;
    assert_eq!((code, plan.trim()), (Some(0), want), "moving a file away counts as changing it");
    std::fs::write(root.join("plan.json"), plan).expect("write");
    for (rust, code) in [("success", 0), ("skipped", 1)] {
        let needs = format!(r#"{{"rust":{{"result":"{rust}"}},"deny":{{"result":"skipped"}}}}"#);
        std::fs::write(root.join("needs.json"), needs).expect("write");
        let (got, summary) = ci_verdict(&root, &["result", "--plan", "plan.json", "--needs", "needs.json"]);
        assert_eq!(got, Some(code), "{summary}");
    }
}

#[test]
fn what_cannot_be_decided_is_neither_green_nor_red() {
    let root = repo("errors");
    assert_eq!(ci_verdict(&root, &["plan", "--base", "no-such-commit"]), (Some(2), String::new()));
    assert_eq!(ci_verdict(&root, &["plan", "--base", "HEAD^", "--config", "no.toml"]).0, Some(2));
    assert_eq!(ci_verdict(&root, &["result", "--plan", "no.json", "--needs", "no.json"]).0, Some(2));
}
