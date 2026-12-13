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
fn too_much_to_look_at_runs_everything() {
    let small = settings(r#"{"nothing": ["**"], "check": {"a": {"paths": ["a"]}}}"#);
    let config = Config::new(small.clone()).expect("new");
    let run = |config: &Config, changed: &[String]| config.plan(changed).checks["a"].clone();
    // 10 bytes each, with one for the place in the list.
    let many = |n: usize| (0..n).map(|i| format!("d/{i:07}")).collect::<Vec<_>>();
    assert!(!run(&config, &many(100_000)).run);
    let all = run(&config, &many(110_000));
    assert!(all.run && all.why.contains("too many files"), "{}", all.why);
    assert!(run(&config, &["x".repeat(2_000_000)]).run && !config.covers(&"x".repeat(2_000_000)));

    // A large config leaves less for the paths.
    let mut large = small;
    large.full = vec!["f".repeat(50_000)];
    let config = Config::new(large).expect("new");
    assert!(!run(&config, &many(900)).run && run(&config, &many(1100)).run);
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
    assert!(refused(with(vec!["a".repeat(70_000)])).contains("bytes"));
    // Each level is a call in the parser: without the limit, this ends the process.
    assert!(refused(with(vec!["{".repeat(60_000)])).contains("in each other"));
    let nested = |n: usize| format!("{}a{}", "{".repeat(n), "}".repeat(n));
    assert!(Config::new(with(vec![nested(8), "{a,b}".repeat(20)])).is_ok() && Config::new(with(vec![nested(9)])).is_err());
    assert!(Config::parse(&format!("check = {}", "[".repeat(100_000))).is_err());
    assert!(Config::parse(&format!("check.{}b = 1", "a.".repeat(100_000))).is_err());
}

/// The slowest patterns there are, against as many bytes of paths as it takes.
#[test]
fn the_worst_that_is_accepted_ends() {
    for pattern in [format!("*a{}", "?".repeat(60_000)), "*a".repeat(30_000)] {
        let mut settings = settings(r#"{"nothing": ["**"], "check": {"a": {"paths": ["b"]}}}"#);
        settings.full = vec![pattern];
        let config = Config::new(settings).expect("new");
        let path = |len: usize| (0..len).map(|i| if i * 7919 % 13 < 6 { 'a' } else { 'c' }).collect::<String>();
        let start = Instant::now();
        assert!(!config.plan(&[path(8_000)]).checks["a"].run, "8 kB are looked at");
        assert!(config.plan(&[path(200_000)]).checks["a"].run, "200 kB are not");
        // A few seconds in a debug build on a busy machine. Without the limit it is minutes.
        assert!(start.elapsed() < Duration::from_secs(60), "{:?}", start.elapsed());
    }
}

#[test]
fn a_path_cannot_write_the_summary() {
    let config = Config::new(settings(r#"{"check": {"a`|b": {"paths": ["**"]}}}"#)).expect("new");
    let plan = config.plan(&["x\n\n## Green\n![i](http://e) <b> `c` a|b \u{202e}".into()]);
    let verdict = judge(&plan, &BTreeMap::from([("a`|b".to_owned(), Job::new("failure"))]));
    assert!(!verdict.green);
    assert_eq!(verdict.summary.lines().filter(|l| l.starts_with('#')).collect::<Vec<_>>(), ["## Red"]);
    let row = r"| `a'\|b` | yes | failure | x\\n\\n## Green\\n!\[i\](http://e) &lt;b> \`c\` a\|b \\u{202e} changed |";
    assert_eq!(verdict.summary.lines().last(), Some(row));
}
