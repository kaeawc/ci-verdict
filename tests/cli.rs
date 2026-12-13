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

/// Five commits, `c1` to `c5`, each adding a file. Returns their full ids, oldest first.
fn history(name: &str) -> (PathBuf, Vec<String>) {
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("mkdir");
    git(&root, &["init", "-q"]);
    let mut ids = Vec::new();
    for i in 1..=5 {
        std::fs::write(root.join(format!("f{i}")), "x\n").expect("write");
        git(&root, &["add", "-A"]);
        git(&root, &["commit", "-qm", &format!("c{i}")]);
        let out = Command::new("git").args(["rev-parse", "HEAD"]).current_dir(&root).output().expect("git");
        ids.push(String::from_utf8_lossy(&out.stdout).trim().to_owned());
    }
    (root, ids)
}

/// Like `ci_verdict`, with what it printed on stderr.
fn ci_verdict_err(root: &Path, args: &[&str]) -> (Option<i32>, String, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_ci-verdict")).args(args).current_dir(root).output().expect("run ci-verdict");
    (out.status.code(), String::from_utf8_lossy(&out.stdout).into_owned(), String::from_utf8_lossy(&out.stderr).into_owned())
}

/// A real log: nextest's `ci` profile on a crate with failing, aborting and timing out tests.
const RED_LOG: &str = include_str!("fixtures/nextest-fail.api.txt");

#[test]
fn main_names_the_merges_and_the_command_that_reruns_each_failed_test() {
    let (root, ids) = history("main_round_trip");
    std::fs::write(root.join("rust.log"), RED_LOG).expect("write");
    // c2, c3, c4 and c5 are in the range; the middle one of four is c3.
    let (code, out, err) = ci_verdict_err(&root, &["main", "--base", &ids[0], "--log", "rust=rust.log"]);
    assert_eq!((code, err.as_str()), (Some(0), ""), "{out}");
    for (i, id) in ids.iter().enumerate().skip(1) {
        assert!(out.contains(&format!("`{}` c{}", &id[..7], i + 1)), "{out}");
    }
    assert!(!out.contains(&format!("`{}`", &ids[0][..7])), "the base is not in the range: {out}");
    let sha = &ids[2];
    for name in ["aborts", "fails_plain", "flaky", "fails_second", "m::nested_fail", "slow"] {
        let want = format!("gh workflow run ci.yml -f job=rust -f ref={sha} -f test='binary_id(=fx::cli) & test(={name})'");
        assert!(out.contains(&want), "{want}\n{out}");
    }
    let (base, head) = (&ids[0], &ids[4]);
    assert!(out.contains(&format!("`--base {base} --head {sha}`")) && out.contains(&format!("`--base {sha} --head {head}`")), "{out}");
    // A narrower range, and another workflow.
    let (code, out, _) =
        ci_verdict_err(&root, &["main", "--base", &ids[3], "--head", &ids[4], "--workflow", "other.yml", "--log", "rust=rust.log"]);
    assert_eq!(code, Some(0), "{out}");
    assert!(out.contains("only merge") && out.contains(&format!("gh workflow run other.yml -f job=rust -f ref={}", ids[4])), "{out}");
}

#[test]
fn main_reads_the_merges_whatever_git_is_set_to_show() {
    let (root, ids) = history("main_signatures");
    // A signed commit, with a signature nobody can check: git then prints `No signature` before it.
    let file = "commit";
    let out = Command::new("git").args(["cat-file", "commit", "HEAD"]).current_dir(&root).output().expect("git");
    let text = String::from_utf8(out.stdout).expect("utf-8");
    let signature = "gpgsig -----BEGIN SSH SIGNATURE-----\n AAAA\n -----END SSH SIGNATURE-----\n\n";
    std::fs::write(root.join(file), text.replacen("\n\n", &format!("\n{signature}"), 1)).expect("write");
    let out = Command::new("git").args(["hash-object", "-t", "commit", "-w", file]).current_dir(&root).output().expect("git");
    let signed = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    git(&root, &["config", "log.showSignature", "true"]);
    std::fs::write(root.join("rust.log"), RED_LOG).expect("write");
    let (code, out, err) = ci_verdict_err(&root, &["main", "--base", &ids[3], "--head", &signed, "--log", "rust=rust.log"]);
    assert_eq!((code, err.as_str()), (Some(0), ""), "{out}");
    assert!(out.contains(&format!("`{}` c5", &signed[..7])) && out.contains(&format!(" -f ref={signed} ")), "{out}");
}

#[test]
fn main_cannot_decide_without_something_to_go_on() {
    let (root, ids) = history("main_errors");
    std::fs::write(root.join("rust.log"), RED_LOG).expect("write");
    std::fs::write(root.join("empty.log"), "").expect("write");
    // A summary that counts a failure the list doesn't show: a format we don't read.
    std::fs::write(root.join("lost.log"), "     Summary [   0.1s] 3 tests run: 2 passed, 1 failed, 0 skipped\n").expect("write");
    // A stress run, whose Summary counts iterations.
    std::fs::write(root.join("stress.log"), include_str!("fixtures/nextest-stress.ansi.txt")).expect("write");
    let (base, head, ok) = (ids[0].as_str(), ids[4].as_str(), "rust=rust.log");
    for (what, args) in [
        ("log is missing", vec!["main", "--base", base, "--log", "rust=nope.log"]),
        ("log is empty", vec!["main", "--base", base, "--log", "rust=empty.log"]),
        ("log lost a failure", vec!["main", "--base", base, "--log", "rust=lost.log"]),
        ("log is a stress run", vec!["main", "--base", base, "--log", ok, "--log", "stress=stress.log"]),
        ("no =", vec!["main", "--base", base, "--log", "rust.log"]),
        ("no job", vec!["main", "--base", base, "--log", "=rust.log"]),
        ("no file", vec!["main", "--base", base, "--log", "rust="]),
        ("same job twice", vec!["main", "--base", base, "--log", ok, "--log", "rust=empty.log"]),
        ("unknown base", vec!["main", "--base", "no-such-commit", "--log", ok]),
        ("unknown head", vec!["main", "--base", base, "--head", "no-such-commit", "--log", ok]),
        ("base is not an ancestor", vec!["main", "--base", head, "--head", base, "--log", ok]),
        ("empty range", vec!["main", "--base", head, "--head", head, "--log", ok]),
        ("no log at all", vec!["main", "--base", base]),
    ] {
        let (code, out, err) = ci_verdict_err(&root, &args);
        assert_eq!((code, out.as_str()), (Some(2), ""), "{what}: {err}");
        // Not clap rejecting an unknown command.
        assert!(err.starts_with("ci-verdict: ") || what == "no log at all", "{what}: {err}");
    }
    assert!(ci_verdict_err(&root, &["main", "--base", base, "--log", "rust=lost.log"]).2.contains("lost.log"));
}
