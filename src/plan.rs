//! Which checks a set of changed paths needs.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::Error;
use crate::globs::Globs;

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
/// What one plan may cost, in steps of [`Search`](crate::globs::Search).
const MAX_STEPS: usize = 10_000_000;
/// How much of a path a reason shows, in characters.
const MAX_SHOWN: usize = 200;

/// What a pattern is for.
#[derive(Clone, Copy, Debug)]
enum Use {
    Full,
    Nothing,
    /// The check with this place in the list.
    Check(usize),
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
    globs: Globs,
    /// For each pattern.
    uses: Vec<Use>,
    /// For each check that names crates, by its place in the list.
    folders: Vec<(usize, Folders)>,
    strict: bool,
    /// Whether each always runs.
    checks: BTreeMap<String, bool>,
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
    /// the repository. It is given the name of the check and the crates. An empty path is all of the repository. No path at all is an error, and
    /// so is one that can't match, such as `./a` or `/a`.
    pub fn with_crates<E: From<Error>>(
        settings: Settings,
        mut find: impl FnMut(&str, &[String]) -> Result<Vec<PathBuf>, E>,
    ) -> Result<Self, E> {
        limit(&settings)?;
        let patterns = |list: &[String], to: Use| list.iter().map(|p| (p.clone(), to)).collect::<Vec<_>>();
        let mut all = patterns(&settings.full, Use::Full);
        all.extend(patterns(&settings.nothing, Use::Nothing));
        let (mut checks, mut folders) = (BTreeMap::new(), Vec::new());
        for (place, (name, c)) in settings.check.into_iter().enumerate() {
            if c.always == (!c.paths.is_empty() || !c.crates.is_empty()) {
                return Err(Error(format!("check `{name}`: set either `paths`, `crates` or both, or `always = true`")).into());
            }
            if !c.crates.is_empty() {
                let found = find(&name, &c.crates)?;
                if found.is_empty() {
                    return Err(Error(format!("check `{name}`: no folders for its crates, so it would never run")).into());
                }
                if let Some(odd) = found.iter().find(|f| f.components().any(|c| !matches!(c, Component::Normal(_)))) {
                    let odd = odd.display();
                    return Err(Error(format!("check `{name}`: `{odd}` isn't a path from the top, so it would never match")).into());
                }
                folders.push((place, Folders(found.into_iter().collect())));
            }
            all.extend(patterns(&c.paths, Use::Check(place)));
            checks.insert(name, c.always);
        }
        let globs = Globs::new(all.iter().map(|(pattern, _)| pattern))?;
        Ok(Self { globs, uses: all.into_iter().map(|(_, to)| to).collect(), folders, strict: settings.strict, checks })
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

    /// Whether a pattern covers `path`. A check that always runs has none, and none covers a path that takes too many steps.
    pub fn covers(&self, path: &str) -> bool {
        let matches = self.globs.search(MAX_STEPS).find(path).map(|found| !found.is_empty());
        matches.is_some_and(|m| m || self.folders.iter().any(|(_, folders)| folders.have(path)))
    }

    /// Which checks the change of these paths needs. They are from the top of the repository, with `/`, and both names of a
    /// renamed file are in the list.
    ///
    /// In doubt everything runs: without any path, for a path that nothing covers or that git wouldn't write like this, such as
    /// `./a`, and for a change that takes too many steps to look at. Each byte of a path takes one for each place in the
    /// patterns that it can still be at. A backslash is part of a name, as it is for git.
    pub fn plan(&self, changed: &[String]) -> Plan {
        if changed.is_empty() {
            return self.all("no changed files found, so everything runs");
        }
        let mut search = self.globs.search(MAX_STEPS);
        let mut unknown = None;
        // The first path that needs each check.
        let mut first = vec![None; self.checks.len()];
        for path in changed {
            if path.split('/').any(|part| matches!(part, "" | "." | "..")) {
                return self.all(&format!("{} isn't a path as git writes it, so everything runs", shown(path)));
            }
            let Some(found) = search.find(path) else {
                return self.all("the change takes too long to look at, so everything runs");
            };
            let mut known = !found.is_empty();
            for &pattern in found {
                match self.uses[pattern] {
                    Use::Full => return self.all(&format!("{} needs every check", shown(path))),
                    Use::Nothing => {}
                    Use::Check(place) => _ = first[place].get_or_insert(path),
                }
            }
            for (place, folders) in &self.folders {
                if folders.have(path) {
                    known = true;
                    first[*place].get_or_insert(path);
                }
            }
            if !known {
                unknown.get_or_insert(path);
            }
        }
        if let Some(path) = unknown {
            return self.all(&format!("nothing in the config covers {}, so everything runs", shown(path)));
        }
        let decide = |((name, always), first): ((&String, &bool), Option<&String>)| {
            let (run, why) = match first {
                _ if *always => (true, "always runs".into()),
                Some(path) => (true, format!("{} changed", shown(path))),
                None => (false, "no changed file needs it".into()),
            };
            (name.clone(), Check { run, why })
        };
        Plan { checks: self.checks.iter().zip(first).map(decide).collect() }
    }
}

/// Each check repeats the path, so a long one is cut.
fn shown(path: &str) -> String {
    match path.char_indices().nth(MAX_SHOWN) {
        Some((end, _)) => format!("{}…", &path[..end]),
        None => path.to_owned(),
    }
}

/// Refuses what would take long to compile.
fn limit(settings: &Settings) -> Result<(), Error> {
    if settings.check.is_empty() {
        return Err(Error("no checks".into()));
    }
    let checks = settings.check.values();
    let lists = || [&settings.full, &settings.nothing].into_iter().chain(checks.clone().flat_map(|c| [&c.paths, &c.crates]));
    let texts = || lists().flatten().chain(settings.check.keys());
    if texts().count() > MAX_ENTRIES {
        return Err(Error(format!("more than {MAX_ENTRIES} checks, patterns and crates")));
    }
    let size = texts().map(String::len).sum::<usize>();
    if size > MAX_CONFIG {
        return Err(Error(format!("the patterns and names have more than {MAX_CONFIG} bytes")));
    }
    Ok(())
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
