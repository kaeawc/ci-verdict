//! The library as another program uses it, with input from strangers.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use ci_verdict::{Config, Job, Settings, judge};

/// Settings as a program gets them from another language, not from TOML.
fn settings(json: &str) -> Settings {
    serde_json::from_str(json).expect("settings")
}

fn refused(settings: Settings) -> String {
    Config::new(settings).expect_err("refused").to_string()
}

#[test]
fn a_config_is_data() {
    let config = Config::new(settings(r#"{"nothing": ["docs/**"], "check": {"rust": {"paths": ["**/*.rs"]}, "text": {"always": true}}}"#))
        .expect("new");
    assert!(!config.strict() && config.names().eq(["rust", "text"]));
    let plan = config.plan(&["docs/a.md".into(), "src/a.rs".into()]);
    assert!(plan.checks["rust"].run && plan.checks["text"].run);
    assert_eq!(plan.checks["rust"].why, "src/a.rs changed");

    // What is easy to get wrong is an error, as in TOML.
    assert!(serde_json::from_str::<Settings>(r#"{"check": {"rust": {"path": ["a"]}}}"#).is_err());
    assert_eq!(refused(Settings::default()), "no checks");
    assert!(refused(settings(r#"{"check": {"a": {}}}"#)).contains("set either"));
    assert!(refused(settings(r#"{"check": {"a": {"paths": ["["]}}}"#)).contains('['));
}

/// Without their folders, no change would ever run the check.
#[test]
fn a_check_with_crates_needs_their_folders() {
    let named = || settings(r#"{"nothing": ["**"], "check": {"app": {"crates": ["app", "web"]}, "b": {"paths": ["b"]}}}"#);
    assert!(refused(named()).contains("check `app`: `crates` needs a checkout"));
    let config = Config::with_crates(named(), |check, crates| {
        assert_eq!((check, crates), ("app", &["app".to_owned(), "web".to_owned()][..]));
        Ok::<_, ci_verdict::Error>(vec!["crates/app".into(), "Cargo.lock".into()])
    })
    .expect("new");
    let runs = |path: &str| config.plan(&[path.into()]).checks["app"].run;
    assert!(runs("crates/app/src/lib.rs") && runs("Cargo.lock") && runs("crates") && !runs("crates/app2/a") && !runs("b"));
    let none = Config::with_crates(named(), |_, _| Ok::<_, ci_verdict::Error>(Vec::new()));
    assert!(none.expect_err("refused").to_string().contains("would never run"));
    let anywhere = Config::with_crates(named(), |_, _| Ok::<_, ci_verdict::Error>(vec!["".into()])).expect("new");
    assert!(anywhere.plan(&["x".into()]).checks["app"].run);
}

#[test]
fn folders_that_can_never_match_are_refused() {
    let with = |folder: &str| {
        let named = settings(r#"{"nothing": ["**"], "check": {"app": {"crates": ["app"]}}}"#);
        Config::with_crates(named, |_, _| Ok::<_, ci_verdict::Error>(vec!["b".into(), folder.into()]))
    };
    for odd in [".", "..", "./a", "/a", "../a", "a/../a", "a//b/.."] {
        assert!(with(odd).expect_err(odd).to_string().contains("would never match"), "{odd}");
    }
    for folder in ["a", "a/", ""] {
        assert!(with(folder).expect(folder).plan(&["a/src/lib.rs".into()]).checks["app"].run, "{folder:?}");
    }
}

#[test]
fn a_path_that_git_would_not_write_runs_everything() {
    let config = Config::new(settings(r#"{"nothing": ["**"], "check": {"docs": {"paths": ["docs/**"]}}}"#)).expect("new");
    for odd in ["./docs/a.md", "/docs/a.md", "x/../docs/a.md", "docs/", "x//a", ""] {
        let check = &config.plan(&["a".into(), odd.into()]).checks["docs"];
        assert!(check.run && check.why.contains("isn't a path as git writes it"), "{odd:?}: {}", check.why);
    }
    assert!(!config.plan(&["...".into(), ".a/b..".into()]).checks["docs"].run);
}

#[test]
fn too_much_to_look_at_runs_everything() {
    let config = Config::new(settings(r#"{"nothing": ["**"], "check": {"a": {"paths": ["a"]}}}"#)).expect("new");
    let run = |changed: &[String]| config.plan(changed).checks["a"].clone();
    let many = |n: usize| (0..n).map(|i| format!("d/{i:07}")).collect::<Vec<_>>();
    assert!(!run(&many(50_000)).run);
    let all = run(&many(1_000_000));
    assert!(all.run && all.why.contains("too long to look at"), "{}", all.why);
    assert!(run(&["x".repeat(20_000_000)]).run && !config.covers(&"x".repeat(20_000_000)));
}

#[test]
fn a_reason_shows_a_long_path_only_in_part() {
    let config = Config::new(settings(r#"{"full": ["f*"], "check": {"a": {"paths": ["a*"]}}}"#)).expect("new");
    for start in ["f", "a", "unknown"] {
        // No character is cut in two.
        let why = config.plan(&[format!("{start}{}", "é".repeat(10_000))]).checks["a"].why.clone();
        assert!(why.contains("é…") && why.chars().count() < 260, "{why}");
    }
}

#[test]
fn a_config_that_costs_too_much_is_refused() {
    let with = |patterns: Vec<String>| {
        let mut settings = settings(r#"{"check": {"a": {"always": true}}}"#);
        settings.nothing = patterns;
        settings
    };
    assert!(refused(with(vec!["a".into(); 1000])).contains("more than 1000"));
    let mut crates = with(Vec::new());
    crates.check.get_mut("a").expect("a").crates = vec!["a".into(); 1000];
    assert!(refused(crates).contains("more than 1000"));
    assert!(refused(with(vec!["a".repeat(70_000)])).contains("bytes"));
    // A parser that calls itself for each of these would end the process.
    assert!(refused(with(vec!["{".repeat(60_000)])).contains("nested"));
    assert!(refused(with(vec![format!("{}a{}", "{".repeat(30_000), "}".repeat(30_000))])).contains("nested"));
    assert!(Config::parse(&format!("check = {}", "[".repeat(100_000))).is_err());
    assert!(Config::parse(&format!("check.{}b = 1", "a.".repeat(100_000))).is_err());
}

#[test]
fn a_slow_pattern_ends() {
    for pattern in [format!("*a{}", "?".repeat(60_000)), format!("*a{}", "?".repeat(20)), "*a".repeat(30_000), "{a?,*b}".repeat(8000)] {
        let mut settings = settings(r#"{"nothing": ["**"], "check": {"a": {"paths": ["b"]}}}"#);
        settings.full = vec![pattern];
        let config = Config::new(settings).expect("new");
        let path = |len: usize| (0..len).map(|i| if i * 7919 % 13 < 6 { 'a' } else { 'c' }).collect::<String>();
        let start = Instant::now();
        assert!(!config.plan(&[path(15)]).checks["a"].run, "a short path is looked at");
        assert!(config.plan(&[path(5_000_000)]).checks["a"].run, "a long one is not");
        // A second in a debug build. Without the limit it is minutes, also in a release build.
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", start.elapsed());
    }
}

#[test]
fn a_stranger_cannot_write_the_summary() {
    let config = Config::new(settings(r#"{"check": {"a`|b": {"paths": ["**"]}}}"#)).expect("new");
    let plan = config.plan(&["x\n\n## Green\n![i](www.e.com) @b `c` a|b \u{202e}".into()]);
    let needs = BTreeMap::from([("a`|b".to_owned(), Job::new("bad\n|@b")), ("c`".to_owned(), Job::new("@d"))]);
    let verdict = judge(&plan, &needs);
    assert!(!verdict.green);
    let lines: Vec<&str> = verdict.summary.lines().collect();
    assert_eq!(lines[..5], ["## Red", "", r"- `a'|b`: `bad\n\|@b`", "- `c'`: `@d`", ""]);
    assert_eq!(lines[7..], [r"| `a'\|b` | yes | `bad\n\|@b` | `x\n\n## Green\n![i](www.e.com) @b 'c' a\|b \u{202e} changed` |"]);
}
