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
    /// Jobs that read workflow files themselves, so a change to a workflow is always an input of theirs.
    /// [`Config::plan`] and [`Config::plan_with_contents`] ignore it: the command uses it when it scopes a
    /// workflow change to the jobs whose blocks it touches.
    #[serde(default)]
    pub workflow_readers: Vec<String>,
    /// Jobs the `explain` command may rerun, and the job-level `env:` their workflow may set.
    /// [`Config::plan`] and [`Config::plan_with_contents`] ignore it.
    #[serde(default)]
    pub replay: Vec<ReplaySettings>,
    /// The checks by name. Empty until [`Config::new`] refuses a config with none, so a config
    /// naming only a `replay` table can still be read and validated on its own.
    #[serde(default)]
    pub check: BTreeMap<String, CheckSettings>,
}

/// One job `explain` may rerun: `<workflow-file-stem>/<job-id>`, such as `ci/test`.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplaySettings {
    /// `<workflow-file-stem>/<job-id>`, such as `ci/test`.
    pub job: String,
    /// Job-level `env:` keys copied into the rerun, when their value is a plain literal.
    #[serde(default)]
    pub copy: Vec<String>,
    /// Job-level `env:` keys the rerun may leave out.
    #[serde(default)]
    pub ignore: Vec<String>,
}

/// When a check runs: always, or for the paths and crates it names, or for what a changed file contains.
#[derive(Clone, Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct CheckSettings {
    /// For every change. Then `paths`, `crates` and `contains` must be empty.
    #[serde(default)]
    pub always: bool,
    /// When one of these paths changed.
    #[serde(default)]
    pub paths: Vec<String>,
    /// When one of these crates of the workspace changed, or one that they build from.
    #[serde(default)]
    pub crates: Vec<String>,
    /// Also when a changed file's contents hold one of these substrings (literal, not a pattern). This is an
    /// additional, independent trigger: it is not gated by `paths`, so a check such as loom's is
    /// `paths = ["Cargo.lock"]` with `contains = ["cfg(loom)", "[target.'cfg(loom)'.dev-dependencies]"]` --
    /// the lockfile runs it, and so does any changed file holding a needle. `contains` covers no path, for
    /// `strict` or [`Config::covers`], and stops no file from running everything. [`Config::plan`] cannot
    /// see contents, so a `contains` check runs there; [`Config::plan_with_contents`] runs it only when a
    /// changed file holds a needle, or when one can't be read.
    #[serde(default)]
    pub contains: Vec<String>,
}

impl Settings {
    /// Reads them from TOML, as in a `ci-verdict.toml`.
    pub fn parse(text: &str) -> Result<Self, Error> {
        toml::from_str(text).map_err(|e| Error(e.to_string()))
    }

    /// Refuses a `replay` entry with an empty or repeated `job`, and settings of more than
    /// 1000 entries or 64 kB of entries, `replay` entries counted. Unlike
    /// [`Config::new`] this asks for no checks, so it can judge the `replay` table of a config
    /// on its own, as `explain` does.
    pub fn validate(&self) -> Result<(), Error> {
        let mut seen: BTreeSet<&str> = BTreeSet::new();
        for entry in &self.replay {
            if entry.job.is_empty() {
                return Err(Error("a `replay` entry has an empty `job`".into()));
            }
            if !seen.insert(entry.job.as_str()) {
                return Err(Error(format!("`replay` job `{}` is given twice", entry.job)));
            }
        }
        let (mut count, mut size) = (0_usize, 0_usize);
        let mut add = |text: &String| {
            count += 1;
            size += text.len();
        };
        for text in &self.full {
            add(text);
        }
        for text in &self.nothing {
            add(text);
        }
        for (name, check) in &self.check {
            add(name);
            for text in check.paths.iter().chain(&check.crates).chain(&check.contains) {
                add(text);
            }
        }
        for text in &self.workflow_readers {
            add(text);
        }
        for entry in &self.replay {
            add(&entry.job);
            for text in entry.copy.iter().chain(&entry.ignore) {
                add(text);
            }
        }
        if count > MAX_ENTRIES {
            return Err(Error(format!("more than {MAX_ENTRIES} checks, patterns, crates and replay entries")));
        }
        if size > MAX_CONFIG {
            return Err(Error(format!("the patterns and names have more than {MAX_CONFIG} bytes")));
        }
        Ok(())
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
    /// The substrings each check also looks for, by its place in the list.
    contains: Vec<Vec<String>>,
    replay: Vec<ReplaySettings>,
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
        let (mut checks, mut folders, mut contains) = (BTreeMap::new(), Vec::new(), Vec::new());
        for (place, (name, c)) in settings.check.into_iter().enumerate() {
            if c.always == (!c.paths.is_empty() || !c.crates.is_empty() || !c.contains.is_empty()) {
                return Err(Error(format!("check `{name}`: set either `paths`, `crates` and/or `contains`, or `always = true`")).into());
            }
            // An empty substring is in every text, so it would run the check for any change that has a file.
            if c.contains.iter().any(String::is_empty) {
                return Err(Error(format!("check `{name}`: `contains` has an empty substring, which is in every file")).into());
            }
            contains.push(c.contains.clone());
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
        Ok(Self {
            globs,
            uses: all.into_iter().map(|(_, to)| to).collect(),
            folders,
            strict: settings.strict,
            checks,
            contains,
            replay: settings.replay,
        })
    }

    /// The jobs `explain` may rerun, as the config named them.
    pub fn replay(&self) -> &[ReplaySettings] {
        &self.replay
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

    /// Only the checks that always run, each with `why` -- for a change that, once what is not an input of
    /// the job being asked is set aside, leaves nothing for the other checks.
    pub fn only_always(&self, why: &str) -> Plan {
        Plan { checks: self.checks.iter().map(|(name, always)| (name.clone(), Check { run: *always, why: why.into() })).collect() }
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
    ///
    /// Paths alone can't tell whether a changed file contains a check's `contains` substrings, so such a check
    /// runs here: [`Config::plan_with_contents`] is the one that can leave it out.
    pub fn plan(&self, changed: &[String]) -> Plan {
        self.plan_with_contents(changed, &|_| None)
    }

    /// [`Config::plan`], with the contents of the changed files: `read` gives a changed path's text, or
    /// `None` when it is unknown, unreadable or too large to give. A `contains` check then runs when a
    /// changed file's text holds one of its substrings, and also when any changed file's text is unknown --
    /// unknown never proves absence. A file read as `Some("")`, such as a deleted one, holds nothing.
    pub fn plan_with_contents(&self, changed: &[String], read: &dyn Fn(&str) -> Option<String>) -> Plan {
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
        // What a changed file contains, for the checks that haven't run yet. The reader is called per
        // check and file and its text dropped straight away, so a caller handing over file contents
        // bounds the memory here by one file, however many files changed.
        let mut holds: Vec<Option<String>> = vec![None; self.checks.len()];
        for (place, needles) in self.contains.iter().enumerate() {
            if needles.is_empty() || first[place].is_some() || self.checks.values().nth(place) == Some(&true) {
                continue;
            }
            let (mut found, mut unreadable): (Option<(&String, &String)>, Option<&String>) = (None, None);
            'files: for path in changed {
                match read(path) {
                    None => {
                        let _ = unreadable.get_or_insert(path);
                    }
                    Some(text) if !text.is_empty() => {
                        for needle in needles {
                            if text.contains(needle.as_str()) {
                                found = Some((path, needle));
                                break 'files;
                            }
                        }
                    }
                    Some(_) => {}
                }
            }
            holds[place] = match found {
                Some((path, needle)) => Some(format!("{} contains `{}`", shown(path), shown(needle))),
                None => unreadable.map(|path| {
                    format!(
                        "can't read {}, so it runs: whether a changed file contains `{}`, which paths alone can't tell",
                        shown(path),
                        shown(&needles[0])
                    )
                }),
            };
        }
        let mut checks = BTreeMap::new();
        for (((name, always), first), held) in self.checks.iter().zip(first).zip(holds) {
            let (run, why) = match first {
                _ if *always => (true, "always runs".into()),
                Some(path) => (true, format!("{} changed", shown(path))),
                None => match held {
                    Some(why) => (true, why),
                    None => (false, "no changed file needs it".into()),
                },
            };
            checks.insert(name.clone(), Check { run, why });
        }
        Plan { checks }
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
    settings.validate()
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
        for bad in [
            "",
            "[check.a]\n",
            "[check.a]\ncontains = []\n",
            "[check.a]\nalways = true\npaths = ['x']\n",
            "[check.a]\nalways = true\ncontains = ['x']\n",
            "[check.a]\ncontains = ['']\n",
            "[check.a]\npath = ['x']\n",
            "[check.a]\npaths = ['[']\n",
        ] {
            assert!(Config::parse(bad).is_err(), "{bad:?}");
        }
        let refused = Config::parse("[check.a]\n").expect_err("an empty check");
        assert!(refused.to_string().contains("contains"), "{refused}");
        assert!(Config::parse("[check.a]\ncontains = ['x']\n").is_ok(), "a check with only `contains`");
    }

    const CONTAINS: &str = "[check.rust]\npaths = ['**/*.rs']\n[check.loom]\npaths = ['Cargo.lock']\ncontains = ['cfg(loom)']\n";

    #[test]
    fn contains_runs_the_check_when_a_changed_file_holds_a_needle() {
        let config = Config::parse(CONTAINS).unwrap();
        let read = |path: &str| match path {
            "src/a.rs" => Some("#[cfg(loom)]\nfn a() {}\n".to_owned()),
            "src/b.rs" => Some("fn b() {}\n".to_owned()),
            _ => Some(String::new()),
        };
        let held = config.plan_with_contents(&["src/a.rs".to_owned()], &read);
        assert!(held.checks["loom"].run && held.checks["loom"].why == "src/a.rs contains `cfg(loom)`", "{held:?}");
        let lacking = config.plan_with_contents(&["src/b.rs".to_owned()], &read);
        assert!(!lacking.checks["loom"].run && lacking.checks["loom"].why == "no changed file needs it", "{lacking:?}");
        // The paths trigger is independent: it runs the check even for a file proved empty.
        let locked = config.plan_with_contents(&["Cargo.lock".to_owned()], &read);
        assert!(locked.checks["loom"].run && locked.checks["loom"].why == "Cargo.lock changed", "{locked:?}");
    }

    #[test]
    fn contains_runs_when_the_text_is_unknown_and_not_when_a_file_is_gone() {
        let config = Config::parse(CONTAINS).unwrap();
        let unknown = config.plan_with_contents(&["src/b.rs".to_owned()], &|_| None);
        assert!(unknown.checks["loom"].run && unknown.checks["loom"].why.contains("can't read src/b.rs"), "{unknown:?}");
        let gone = config.plan_with_contents(&["src/b.rs".to_owned()], &|_| Some(String::new()));
        assert!(!gone.checks["loom"].run, "{gone:?}");
        // Without a reader, paths alone can't tell, so a `contains` check runs.
        let planned = config.plan(&["src/b.rs".to_owned()]);
        assert!(
            planned.checks["loom"].run
                && planned.checks["loom"].why.contains("whether a changed file contains `cfg(loom)`")
                && planned.checks["loom"].why.contains("which paths alone can't tell"),
            "{planned:?}"
        );
        // A needle found in a later file is named even though an earlier one couldn't be read.
        let read = |path: &str| (path == "src/a.rs").then(|| "#[cfg(loom)]\n".to_owned());
        let both = config.plan_with_contents(&["src/b.rs".to_owned(), "src/a.rs".to_owned()], &read);
        assert!(both.checks["loom"].run && both.checks["loom"].why == "src/a.rs contains `cfg(loom)`", "{both:?}");
    }

    #[test]
    fn contains_covers_nothing_for_strict() {
        let config = Config::parse("strict = true\n[check.loom]\ncontains = ['cfg(loom)']\n[check.typos]\nalways = true\n").unwrap();
        assert!(config.strict() && !config.covers("src/a.rs") && !config.covers("Cargo.lock"));
    }

    #[test]
    fn only_always_runs_only_the_always_checks_and_says_why() {
        let plan = Config::parse(CONFIG).unwrap().only_always("only src/a.rs changed, outside job a's block");
        assert!(plan.checks["typos"].run);
        assert!(!plan.checks["rust"].run);
        assert!(plan.checks.values().all(|c| c.why == "only src/a.rs changed, outside job a's block"), "{plan:?}");
    }

    #[test]
    fn replay_entries_are_validated_counted_and_ignored_by_plan() {
        let text = format!("{CONFIG}\n[[replay]]\njob = 'ci/test'\ncopy = ['PBT_SEED']\nignore = ['EVENT']\n");
        let config = Config::parse(&text).unwrap();
        assert_eq!(config.replay().len(), 1);
        assert_eq!(config.replay()[0].job, "ci/test");
        assert_eq!(config.replay()[0].copy, ["PBT_SEED"]);
        assert!(config.plan(&["README.md".to_owned()]).checks["typos"].run);
        for bad in [
            "[[replay]]\njob = ''\n",
            "[[replay]]\njob = 'ci/test'\n[[replay]]\njob = 'ci/test'\n",
            "[[replay]]\ncopy = ['X']\n",
            "[[replay]]\njob = 'ci/test'\nunknown = []\n",
        ] {
            assert!(Config::parse(&format!("{CONFIG}{bad}")).is_err(), "{bad:?}");
        }
        assert!(Settings::parse("[[replay]]\njob = ''\n").unwrap().validate().is_err());
        // `explain` judges the table on its own, with no checks to validate against crates.
        let alone = Settings::parse("[[replay]]\njob = 'ci/test'\n").unwrap();
        assert!(alone.validate().is_ok());
        assert!(Settings::parse("[[replay]]\njob = ''\n").unwrap().validate().is_err());
        // Replay entries count towards the entry limit, like checks and patterns.
        let many = (0..1001).fold(String::new(), |mut text, i| {
            text.push_str(&format!("[[replay]]\njob = 'ci/j{i}'\n"));
            text
        });
        let err = Config::parse(&format!("{CONFIG}{many}")).expect_err("too many entries");
        assert!(err.to_string().contains("more than 1000"), "{err}");
    }
}
