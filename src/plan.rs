//! Which checks a set of changed paths needs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};

use crate::Error;

/// What a config says, before it is checked. [`Config::new`] takes it.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Settings {
    /// Paths that need every check. `*` stops at `/`, and `**` doesn't.
    #[serde(default)]
    pub full: Vec<String>,
    /// Paths known to need no check beyond the ones that always run.
    #[serde(default)]
    pub nothing: Vec<String>,
    /// Refuse a file that no pattern covers, where otherwise every check would run. [`Config::plan`] doesn't refuse
    /// anything: ask [`Config::covers`].
    #[serde(default)]
    pub strict: bool,
    /// The checks by name.
    pub check: BTreeMap<String, CheckSettings>,
}

/// When a check runs: always, or for the paths and crates it names.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CheckSettings {
    /// For every change. Then `paths` and `crates` must be empty.
    #[serde(default)]
    pub always: bool,
    /// When one of these paths changed.
    #[serde(default)]
    pub paths: Vec<String>,
    /// When one of these crates of the workspace changed, or one that they build from.
    #[serde(default)]
    pub crates: Vec<String>,
}

impl Settings {
    /// Reads them from TOML, as in a `ci-verdict.toml`.
    pub fn parse(text: &str) -> Result<Self, Error> {
        toml::from_str(text).map_err(|e| Error(e.to_string()))
    }
}

/// Names and patterns of a whole config, in bytes. A large one takes long to compile.
const MAX_CONFIG: usize = 64 * 1024;
/// Patterns and checks in a config.
const MAX_ENTRIES: usize = 1000;
/// Alternatives in alternatives, `{a,{b,c}}`. Each level is one more call on the stack.
const MAX_NESTING: usize = 8;
/// Paths of one change, in bytes.
const MAX_CHANGED: usize = 1024 * 1024;
/// The bytes of the paths times those of the patterns. A pattern like `*a????????` has too many states for a table, and then
/// each byte of a path costs a step for each byte of the patterns.
const MAX_STEPS: usize = 500_000_000;
/// How much of a path a reason shows, in characters.
const MAX_SHOWN: usize = 200;

#[derive(Debug)]
struct Rule {
    always: bool,
    paths: GlobSet,
    folders: Folders,
}

impl Rule {
    fn is_match(&self, path: &str) -> bool {
        self.paths.is_match(path) || self.folders.have(path)
    }
}

/// Paths from the top of the repository, each with all that is below it.
#[derive(Debug, Default)]
struct Folders(BTreeSet<PathBuf>);

impl Folders {
    fn have(&self, path: &str) -> bool {
        // A submodule changes under its own name, not that of a folder in it.
        self.0.iter().any(|f| Path::new(path).starts_with(f) || f.starts_with(path))
    }
}

/// The rules that say which checks a path needs.
#[derive(Debug)]
pub struct Config {
    full: GlobSet,
    nothing: GlobSet,
    strict: bool,
    checks: BTreeMap<String, Rule>,
    /// How many bytes of paths it looks at.
    most: usize,
}

/// What each check has to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Plan {
    /// Every check of the config, by name.
    pub checks: BTreeMap<String, Check>,
}

/// What a check has to do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct Check {
    /// Whether it has to run.
    pub run: bool,
    /// Why, for people. It can hold a path from the change.
    pub why: String,
}

impl Config {
    /// Checks the settings. A check that names crates is an error here: which folders they are is only known with a
    /// checkout, see [`Config::with_crates`].
    pub fn new(settings: Settings) -> Result<Self, Error> {
        Self::with_crates(settings, |check, _| {
            Err(Error(format!("check `{check}`: `crates` needs a checkout to find their folders in, and there is none")))
        })
    }

    /// [`Config::new`] on TOML.
    pub fn parse(text: &str) -> Result<Self, Error> {
        Self::new(Settings::parse(text)?)
    }

    /// [`Config::new`], and `find` says for each check that names crates which folders and files it needs, from the top of
    /// the repository. It is given the name of the check and the crates. An empty path is all of the repository, and no path at
    /// all is an error.
    pub fn with_crates<E: From<Error>>(
        settings: Settings,
        mut find: impl FnMut(&str, &[String]) -> Result<Vec<PathBuf>, E>,
    ) -> Result<Self, E> {
        let most = limit(&settings)?;
        let mut checks = BTreeMap::new();
        for (name, c) in settings.check {
            if c.always == (!c.paths.is_empty() || !c.crates.is_empty()) {
                return Err(Error(format!("check `{name}`: set either `paths`, `crates` or both, or `always = true`")).into());
            }
            let folders = if c.crates.is_empty() { Vec::new() } else { find(&name, &c.crates)? };
            if folders.is_empty() != c.crates.is_empty() {
                return Err(Error(format!("check `{name}`: no folders for its crates, so it would never run")).into());
            }
            checks.insert(name, Rule { always: c.always, paths: globs(&c.paths)?, folders: Folders(folders.into_iter().collect()) });
        }
        Ok(Self { full: globs(&settings.full)?, nothing: globs(&settings.nothing)?, strict: settings.strict, checks, most })
    }

    /// The names of the checks, sorted.
    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.checks.keys().map(String::as_str)
    }

    /// Whether a file that no pattern covers is to be refused.
    pub fn strict(&self) -> bool {
        self.strict
    }

    /// Every check runs, without looking at any path.
    pub fn all(&self, why: &str) -> Plan {
        Plan { checks: self.checks.keys().map(|name| (name.clone(), Check { run: true, why: why.into() })).collect() }
    }

    /// Whether a pattern covers `path`. A check that always runs has none, and none covers a path that is too long to look at.
    pub fn covers(&self, path: &str) -> bool {
        path.len() < self.most && (self.full.is_match(path) || self.known(path))
    }

    fn known(&self, path: &str) -> bool {
        self.nothing.is_match(path) || self.checks.values().any(|rule| rule.is_match(path))
    }

    /// Which checks the change of these paths needs. They are from the top of the repository, with `/`, and both names of a
    /// renamed file are in the list.
    ///
    /// In doubt everything runs: without any path, for a path that nothing covers, and for paths that are too long together.
    /// That is 1 MB, and less for a config with more than 500 bytes of patterns and names: 100 kB for one with 5 kB.
    pub fn plan(&self, changed: &[String]) -> Plan {
        let mut size = 0_usize;
        // What forces everything: a path that asks for it, or one no entry knows.
        let everything = if changed.is_empty() {
            Some("no changed files found, so everything runs".to_owned())
        } else if changed.iter().any(|p| {
            size = size.saturating_add(p.len() + 1);
            size > self.most
        }) {
            Some("the change has too many files to look at each, so everything runs".to_owned())
        } else if let Some(p) = changed.iter().find(|p| self.full.is_match(p)) {
            Some(format!("{} needs every check", shown(p)))
        } else {
            changed.iter().find(|p| !self.known(p)).map(|p| format!("nothing in the config covers {}, so everything runs", shown(p)))
        };
        let decide = |(name, rule): (&String, &Rule)| {
            let (run, why) = if let Some(why) = &everything {
                (true, why.clone())
            } else if rule.always {
                (true, "always runs".into())
            } else if let Some(p) = changed.iter().find(|p| rule.is_match(p)) {
                (true, format!("{} changed", shown(p)))
            } else {
                (false, "no changed file needs it".into())
            };
            (name.clone(), Check { run, why })
        };
        Plan { checks: self.checks.iter().map(decide).collect() }
    }
}

/// Each check repeats the path, so a long one is cut.
fn shown(path: &str) -> String {
    match path.char_indices().nth(MAX_SHOWN) {
        Some((end, _)) => format!("{}…", &path[..end]),
        None => path.to_owned(),
    }
}

/// Refuses what would take long to compile, or too much stack. Returns how many bytes of paths to look at.
fn limit(settings: &Settings) -> Result<usize, Error> {
    if settings.check.is_empty() {
        return Err(Error("no checks".into()));
    }
    let checks = settings.check.values();
    let patterns = || [&settings.full, &settings.nothing].into_iter().chain(checks.clone().map(|c| &c.paths)).flatten();
    let texts = || patterns().chain(settings.check.keys()).chain(checks.clone().flat_map(|c| &c.crates));
    if texts().count() > MAX_ENTRIES {
        return Err(Error(format!("more than {MAX_ENTRIES} checks, patterns and crates")));
    }
    let size = texts().map(String::len).sum::<usize>();
    if size > MAX_CONFIG {
        return Err(Error(format!("the patterns and names have more than {MAX_CONFIG} bytes")));
    }
    for pattern in patterns() {
        // Escaped ones count too, which is only stricter.
        let mut depth = 0_usize;
        for byte in pattern.bytes() {
            match byte {
                b'{' => depth += 1,
                b'}' => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth > MAX_NESTING {
                return Err(Error(format!("`{}`: more than {MAX_NESTING} `{{` in each other", shown(pattern))));
            }
        }
    }
    Ok(MAX_CHANGED.min(MAX_STEPS / size.max(1)))
}

/// `*` stops at `/`; `**` doesn't.
fn globs(patterns: &[String]) -> Result<GlobSet, Error> {
    let mut set = GlobSetBuilder::new();
    for p in patterns {
        set.add(GlobBuilder::new(p).literal_separator(true).build().map_err(|e| Error(e.to_string()))?);
    }
    set.build().map_err(|e| Error(e.to_string()))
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
        assert!(!config.strict() && Config::parse(&format!("strict = true\n{CONFIG}")).unwrap().strict());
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
