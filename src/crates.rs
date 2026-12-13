//! Which folders a crate builds from: its own and those of every crate in this repository that it depends on.
//!
//! The manifests of the checkout are enough. A change that takes a dependency away also changes the manifest that had
//! it, and the crate with that manifest is still among the folders.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use anyhow::{Context, ensure};
use serde::Deserialize;

#[derive(Deserialize)]
struct Metadata {
    packages: Vec<Package>,
    workspace_root: PathBuf,
}

#[derive(Clone, Deserialize)]
struct Package {
    name: String,
    manifest_path: PathBuf,
    dependencies: Vec<Dependency>,
    targets: Vec<Target>,
}

#[derive(Clone, Deserialize)]
struct Dependency {
    path: Option<PathBuf>,
    kind: Option<String>,
}

#[derive(Clone, Deserialize)]
struct Target {
    kind: Vec<String>,
    src_path: PathBuf,
}

/// Paths from the top of the repository, each with all that is below it.
#[derive(Default)]
pub(crate) struct Folders(BTreeSet<PathBuf>);

impl Folders {
    pub(crate) fn have(&self, path: &str) -> bool {
        // A submodule changes under its own name, not that of a folder in it.
        self.0.iter().any(|f| Path::new(path).starts_with(f) || f.starts_with(path))
    }
}

/// The packages of the workspace at `root/Cargo.toml`, and others as dependencies lead to them.
pub(crate) struct Graph<'a> {
    top: &'a Path,
    members: BTreeMap<String, PathBuf>,
    packages: BTreeMap<PathBuf, Package>,
    /// What every crate builds from: manifests, lockfiles, the toolchain, cargo's settings.
    shared: BTreeSet<PathBuf>,
    /// Folders that take the place of a dependency from elsewhere. Which crate uses them isn't in its manifest.
    patches: BTreeSet<PathBuf>,
}

impl<'a> Graph<'a> {
    /// `top` is the top of the repository, and `root` a folder in it.
    pub(crate) fn read(top: &'a Path, root: &Path) -> anyhow::Result<Self> {
        let (members, packages, shared, patches) = Default::default();
        let mut graph = Self { top, members, packages, shared, patches };
        let names = graph.load(&root.join("Cargo.toml"))?;
        graph.members = names;
        Ok(graph)
    }

    /// Reads the workspace that `manifest` belongs to, and returns its packages.
    fn load(&mut self, manifest: &Path) -> anyhow::Result<BTreeMap<String, PathBuf>> {
        let cargo = |folder: &Path| {
            let args = ["metadata", "--no-deps", "--offline", "--format-version", "1", "--manifest-path"];
            let out = Command::new("cargo").args(args).arg(manifest).current_dir(folder).output();
            out.context("start cargo, which `crates` needs")
        };
        // Outside the repository first: inside, rustup may install the toolchain that the repository pins. That is only
        // worth the wait if the one at hand is too old for the manifest.
        let mut out = cargo(self.top.ancestors().last().unwrap_or(self.top))?;
        if !out.status.success() {
            let first = out.stderr;
            out = cargo(self.top)?;
            let errors = [&first, &out.stderr].map(|e| String::from_utf8_lossy(e).trim().to_owned());
            ensure!(out.status.success(), "cargo metadata: {}\nin the repository: {}", errors[0], errors[1]);
        }
        let metadata: Metadata = serde_json::from_slice(&out.stdout).context("read cargo metadata")?;
        for folder in metadata.workspace_root.ancestors().take_while(|f| f.starts_with(self.top)) {
            for name in ["Cargo.toml", "Cargo.lock", "rust-toolchain", "rust-toolchain.toml", ".cargo"] {
                self.shared.insert(folder.join(name));
            }
            let settings = ["Cargo.toml", ".cargo/config.toml", ".cargo/config"];
            // Asked by name, so that the answer is short. In a submodule, they came with the manifest.
            let tracked = git(&[&["--literal-pathspecs", "ls-files", "-z", "--"], &settings[..]].concat(), folder)?;
            for name in settings {
                let Some(table) = table(&folder.join(name))? else {
                    ensure!(
                        !tracked.split('\0').any(|t| t == name),
                        "{}: git has it, but the checkout doesn't",
                        folder.join(name).display()
                    );
                    continue;
                };
                ensure!(!table.contains_key("include"), "{}: with `crates`, `include` isn't supported", folder.join(name).display());
                self.patches.extend(patches(&table).iter().map(|p| normal(&folder.join(p))));
                self.shared.extend(sources(&table).iter().map(|p| normal(&folder.join(p))));
            }
        }
        let mut names = BTreeMap::new();
        for package in metadata.packages {
            let folder = package.manifest_path.parent().context("a manifest without a folder")?.to_owned();
            names.insert(package.name.clone(), folder.clone());
            self.packages.insert(folder, package);
        }
        Ok(names)
    }

    /// An error if git has this file, or a submodule where it would be. Then what it says is unknown, and not gone.
    fn not_left_out(&self, file: &Path) -> anyhow::Result<()> {
        let Ok(path) = file.strip_prefix(self.top) else { return Ok(()) };
        for entry in git(&["ls-files", "-s", "-z"], self.top)?.split_terminator('\0') {
            let (about, name) = entry.split_once('\t').context("git ls-files: no tab")?;
            let left_out = Path::new(name) == path || (about.starts_with("160000 ") && path.starts_with(name));
            ensure!(
                !left_out,
                "{}: git has it, but the checkout doesn't (`crates` needs every manifest, also in submodules)",
                path.display()
            );
        }
        Ok(())
    }

    /// Everything that `crates` and their tests build from.
    pub(crate) fn folders(&mut self, crates: &[String]) -> anyhow::Result<Folders> {
        let mut todo = Vec::new();
        for name in crates {
            let folder = self.members.get(name).with_context(|| {
                let known: Vec<&str> = self.members.keys().map(String::as_str).collect();
                format!("no crate `{}` in the workspace; the crates are: {}", name.escape_debug(), known.join(", "))
            })?;
            todo.push(folder.clone());
        }
        let named = todo.clone();
        let mut seen = BTreeSet::new();
        let mut found = BTreeSet::new();
        loop {
            // Reading another workspace can add patches.
            let next = todo.pop().or_else(|| self.patches.iter().find(|p| !seen.contains(*p)).cloned());
            let Some(folder) = next else { break };
            if !seen.insert(folder.clone()) {
                continue;
            }
            if !self.packages.contains_key(&folder) {
                // Most crates outside the workspace say all there is to know. Cargo takes a while, and refuses one that is
                // below the workspace and not in it, though it builds it as a dependency.
                let manifest = folder.join("Cargo.toml");
                found.insert(manifest.clone());
                match table(&manifest)? {
                    Some(table) if !inherits(&table) => {
                        for path in paths("", &table) {
                            let path = folder.join(path);
                            if path.is_file() || path.extension().is_some_and(|e| e == "rs") {
                                found.extend(places(&path, |_| true));
                            } else {
                                todo.push(normal(&path));
                            }
                        }
                        found.insert(folder);
                        continue;
                    }
                    Some(_) => _ = self.load(&manifest)?,
                    // It was taken away. Cargo will say so, if the check runs.
                    None => {
                        self.not_left_out(&manifest)?;
                        found.insert(folder);
                        continue;
                    }
                }
            }
            let package = self.packages.get(&folder).with_context(|| format!("cargo metadata doesn't know {}", folder.display()))?;
            // Cargo builds the dev-dependencies of the crates it tests only.
            let built = |d: &&Dependency| d.kind.as_deref() != Some("dev") || named.contains(&folder);
            todo.extend(package.dependencies.iter().filter(built).filter_map(|d| d.path.clone()));
            if folder == self.top {
                // All of the repository is below this one. Only its code counts, and the rest needs a rule.
                found.extend(["src", "tests", "benches", "examples", "build.rs"].map(|name| folder.join(name)));
            }
            // The manifest can be a link.
            found.insert(folder.join("Cargo.toml"));
            for target in &package.targets {
                // A build script at the top is usual, and has no modules beside it.
                let script = target.kind.iter().any(|k| k == "custom-build");
                found.extend(places(&target.src_path, |path| !script || path.parent() != Some(self.top)));
            }
            if folder != self.top {
                found.insert(folder);
            }
        }
        found.extend(self.shared.iter().cloned());
        // A link changes where it leads to. What is outside the repository can't change in it.
        let real: Vec<PathBuf> = found.iter().filter_map(|f| f.canonicalize().ok()).collect();
        Ok(Folders(found.iter().chain(&real).filter_map(|f| f.strip_prefix(self.top).ok()).map(Path::to_owned).collect()))
    }
}

fn git(args: &[&str], folder: &Path) -> anyhow::Result<String> {
    let out = Command::new("git").arg("-C").arg(folder).args(args).output().context("start git")?;
    ensure!(out.status.success(), "git ls-files: {}", String::from_utf8_lossy(&out.stderr).trim());
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// What to watch for a file that a crate is built from: the folder, if modules can be beside it. `..` after a link leads
/// elsewhere than the text says.
fn places(path: &Path, modules: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let both = [Some(normal(path)), path.canonicalize().ok()];
    both.into_iter().flatten().map(|p| p.parent().filter(|_| modules(&p)).unwrap_or(&p).to_owned()).collect()
}

/// Without `..` and `.`, also where nothing is there any more.
fn normal(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for part in path.components() {
        match part {
            Component::ParentDir => _ = out.pop(),
            Component::CurDir => {}
            part => out.push(part),
        }
    }
    out
}

/// A TOML file, if it is there.
fn table(file: &Path) -> anyhow::Result<Option<toml::Table>> {
    match std::fs::read_to_string(file) {
        Ok(text) => text.parse().with_context(|| format!("{}", file.display())).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("read {}", file.display())),
    }
}

/// Whether a manifest takes anything from its workspace's.
fn inherits(table: &toml::Table) -> bool {
    table.iter().any(|(key, value)| match value {
        toml::Value::Boolean(true) => key == "workspace",
        toml::Value::Table(table) => inherits(table),
        _ => false,
    })
}

/// Every path in a manifest, or in its table `name`, that may lead to a dependency or a source file.
fn paths<'a>(name: &str, table: &'a toml::Table) -> Vec<&'a str> {
    let mut found = Vec::new();
    for (key, value) in table {
        match value {
            toml::Value::String(path) if key == "path" || key == "build" => found.push(path.as_str()),
            // Cargo builds these of the crates it tests only.
            toml::Value::Table(_) if key == "dev-dependencies" || key == "dev_dependencies" => {}
            // For other tools.
            toml::Value::Table(_) if name == "package" && key == "metadata" => {}
            toml::Value::Table(table) => found.extend(paths(key, table)),
            toml::Value::Array(values) if key == "build" => found.extend(values.iter().filter_map(toml::Value::as_str)),
            toml::Value::Array(values) => found.extend(values.iter().filter_map(toml::Value::as_table).flat_map(|t| paths(key, t))),
            _ => {}
        }
    }
    found
}

/// Folders that cargo's settings put in place of a registry, as `cargo vendor` does.
fn sources(table: &toml::Table) -> Vec<&str> {
    let sources = table.get("source").and_then(toml::Value::as_table).into_iter().flat_map(toml::Table::values);
    sources.flat_map(|s| ["directory", "local-registry"].into_iter().filter_map(|key| s.get(key)?.as_str())).collect()
}

/// The folders that a manifest or cargo's settings put in place of dependencies.
fn patches(table: &toml::Table) -> Vec<&str> {
    let tables = |key| table.get(key).and_then(toml::Value::as_table).into_iter().flat_map(toml::Table::values);
    let patch = tables("patch").filter_map(toml::Value::as_table).flat_map(toml::Table::values);
    let found = patch.chain(tables("replace")).filter_map(|e| e.get("path")?.as_str());
    let list = table.get("paths").and_then(toml::Value::as_array).into_iter().flatten().filter_map(toml::Value::as_str);
    found.chain(list).collect()
}
