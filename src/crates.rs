//! Which folders a crate builds from: its own and those of every crate in this repository that it depends on.
//!
//! The manifests of the checkout are enough. A change that takes a dependency away also changes the manifest that had
//! it, and the crate with that manifest is still among the folders.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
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
            for name in ["Cargo.toml", ".cargo/config.toml", ".cargo/config"] {
                self.patches.extend(patches(folder, name)?);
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
            // What is outside the repository can't change in it.
            if !seen.insert(folder.clone()) || !folder.starts_with(self.top) {
                continue;
            }
            if !self.packages.contains_key(&folder) {
                self.load(&folder.join("Cargo.toml"))?;
            }
            let package = self.packages.get(&folder).with_context(|| format!("cargo metadata doesn't know {}", folder.display()))?;
            // Cargo builds the dev-dependencies of the crates it tests only.
            let built = |d: &&Dependency| d.kind.as_deref() != Some("dev") || named.contains(&folder);
            todo.extend(package.dependencies.iter().filter(built).filter_map(|d| d.path.clone()));
            if folder == self.top {
                // All of the repository is below this one. Only its code counts, and the rest needs a rule.
                found.extend(["src", "tests", "benches", "examples", "build.rs"].map(|name| folder.join(name)));
                for target in &package.targets {
                    let parent = target.src_path.parent().filter(|p| *p != folder);
                    found.insert(parent.unwrap_or(&target.src_path).to_owned());
                }
            } else {
                found.insert(folder);
            }
        }
        found.extend(self.shared.iter().cloned());
        // A link changes where it leads to.
        let real: Vec<PathBuf> = found.iter().filter_map(|f| f.canonicalize().ok()).collect();
        Ok(Folders(found.iter().chain(&real).filter_map(|f| f.strip_prefix(self.top).ok()).map(Path::to_owned).collect()))
    }
}

/// The folders that a manifest or a cargo config puts in place of dependencies.
fn patches(folder: &Path, name: &str) -> anyhow::Result<Vec<PathBuf>> {
    let file = folder.join(name);
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let table: toml::Table = text.parse().with_context(|| format!("{}", file.display()))?;
    let tables = |v: &toml::Value| v.as_table().map_or_default(|t| t.values().cloned().collect::<Vec<_>>());
    let mut entries: Vec<toml::Value> = table.get("patch").map_or_default(tables).iter().flat_map(tables).collect();
    entries.extend(table.get("replace").map_or_default(tables));
    let mut found: Vec<PathBuf> = entries.iter().filter_map(|e| e.get("path")?.as_str()).map(PathBuf::from).collect();
    if let Some(paths) = table.get("paths").and_then(toml::Value::as_array) {
        found.extend(paths.iter().filter_map(toml::Value::as_str).map(PathBuf::from));
    }
    found
        .iter()
        .map(|p| folder.join(p))
        .filter(|p| p.exists())
        .map(|p| p.canonicalize().with_context(|| format!("resolve {}", p.display())))
        .collect()
}
