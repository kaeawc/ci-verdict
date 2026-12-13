//! Which checks a set of changed paths needs.

use std::collections::BTreeMap;

use anyhow::ensure;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct File {
    /// Paths that need every check.
    #[serde(default)]
    full: Vec<String>,
    /// Paths known to need no check beyond the ones that always run.
    #[serde(default)]
    nothing: Vec<String>,
    /// Refuse a file that no pattern covers, where otherwise every check would run.
    #[serde(default)]
    strict: bool,
    check: BTreeMap<String, CheckFile>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct CheckFile {
    #[serde(default)]
    always: bool,
    #[serde(default)]
    paths: Vec<String>,
}

pub(crate) struct Config {
    full: GlobSet,
    nothing: GlobSet,
    pub(crate) strict: bool,
    checks: BTreeMap<String, (bool, GlobSet)>,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Plan {
    pub(crate) checks: BTreeMap<String, Check>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Check {
    pub(crate) run: bool,
    pub(crate) why: String,
}

impl Config {
    pub(crate) fn parse(text: &str) -> anyhow::Result<Self> {
        let file: File = toml::from_str(text)?;
        ensure!(!file.check.is_empty(), "no checks");
        let mut checks = BTreeMap::new();
        for (name, c) in file.check {
            ensure!(c.always == c.paths.is_empty(), "check `{name}`: set either `paths` or `always = true`");
            checks.insert(name, (c.always, globs(&c.paths)?));
        }
        Ok(Self { full: globs(&file.full)?, nothing: globs(&file.nothing)?, strict: file.strict, checks })
    }

    pub(crate) fn names(&self) -> impl Iterator<Item = &str> {
        self.checks.keys().map(String::as_str)
    }

    /// Every check runs, without looking at any path.
    pub(crate) fn all(&self, why: &str) -> Plan {
        Plan { checks: self.checks.keys().map(|name| (name.clone(), Check { run: true, why: why.into() })).collect() }
    }

    /// Whether a pattern covers `path`. A check that always runs has none.
    pub(crate) fn covers(&self, path: &str) -> bool {
        self.full.is_match(path) || self.nothing.is_match(path) || self.checks.values().any(|(_, paths)| paths.is_match(path))
    }

    pub(crate) fn plan(&self, changed: &[String]) -> Plan {
        // What forces everything: a path that asks for it, or one no entry knows.
        let everything = if changed.is_empty() {
            Some("no changed files found, so everything runs".to_owned())
        } else if let Some(p) = changed.iter().find(|p| self.full.is_match(p)) {
            Some(format!("{p} needs every check"))
        } else {
            changed.iter().find(|p| !self.covers(p)).map(|p| format!("nothing in the config covers {p}, so everything runs"))
        };
        let decide = |(name, (always, paths)): (&String, &(bool, GlobSet))| {
            let (run, why) = if let Some(why) = &everything {
                (true, why.clone())
            } else if *always {
                (true, "always runs".into())
            } else if let Some(p) = changed.iter().find(|p| paths.is_match(p)) {
                (true, format!("{p} changed"))
            } else {
                (false, "no changed file needs it".into())
            };
            (name.clone(), Check { run, why })
        };
        Plan { checks: self.checks.iter().map(decide).collect() }
    }
}

/// `*` stops at `/`; `**` doesn't.
fn globs(patterns: &[String]) -> anyhow::Result<GlobSet> {
    let mut set = GlobSetBuilder::new();
    for p in patterns {
        set.add(GlobBuilder::new(p).literal_separator(true).build()?);
    }
    Ok(set.build()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONFIG: &str = "full = ['.github/**']\nnothing = ['docs/**', '*.md']\n\
        [check.rust]\npaths = ['**/*.rs', 'Cargo.lock']\n[check.deny]\npaths = ['Cargo.lock']\n[check.typos]\nalways = true\n";

    /// The checks that run, and the reason given for `rust`.
    fn plan(changed: &[&str]) -> (Vec<String>, String) {
        let changed: Vec<String> = changed.iter().map(|p| (*p).to_owned()).collect();
        let plan = Config::parse(CONFIG).unwrap().plan(&changed);
        let why = plan.checks["rust"].why.clone();
        (plan.checks.into_iter().filter(|(_, c)| c.run).map(|(name, _)| name).collect(), why)
    }

    #[test]
    fn a_check_runs_when_one_of_its_paths_changed() {
        assert_eq!(plan(&["src/a.rs"]), (vec!["rust".into(), "typos".into()], "src/a.rs changed".into()));
        assert_eq!(plan(&["README.md", "docs/a/b.md"]).0, ["typos"]);
        assert_eq!(plan(&["README.md", "Cargo.lock"]).0, ["deny", "rust", "typos"]);
        // `nothing` doesn't take a path from the check that names it.
        assert_eq!(plan(&["docs/example.rs"]).0, ["rust", "typos"]);
    }

    #[test]
    fn in_doubt_everything_runs() {
        let all = ["deny", "rust", "typos"];
        assert_eq!(plan(&[".github/workflows/ci.yml"]).0, all);
        assert_eq!(
            plan(&["README.md", "new/thing.bin"]),
            (all.map(str::to_owned).to_vec(), "nothing in the config covers new/thing.bin, so everything runs".into())
        );
        assert_eq!(plan(&[]).0, all);
    }

    #[test]
    fn a_path_is_covered_by_any_pattern_but_not_by_a_check_that_always_runs() {
        let config = Config::parse(CONFIG).unwrap();
        assert!([".github/workflows/ci.yml", "README.md", "docs/a/b", "a/b.rs", "Cargo.lock"].iter().all(|p| config.covers(p)));
        assert!(!config.covers("new/thing.bin") && !config.covers("docs"));
        assert!(!config.strict && Config::parse(&format!("strict = true\n{CONFIG}")).unwrap().strict);
    }

    #[test]
    fn all_runs_every_check_and_says_why() {
        let plan = Config::parse(CONFIG).unwrap().all("--all was given");
        assert_eq!(plan.checks.keys().collect::<Vec<_>>(), ["deny", "rust", "typos"]);
        assert!(plan.checks.values().all(|c| c.run && c.why == "--all was given"));
    }

    #[test]
    fn a_check_that_could_never_run_is_refused() {
        for bad in
            ["", "[check.a]\n", "[check.a]\nalways = true\npaths = ['x']\n", "[check.a]\npath = ['x']\n", "[check.a]\npaths = ['[']\n"]
        {
            assert!(Config::parse(bad).is_err(), "{bad:?}");
        }
    }
}
