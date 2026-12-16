//! Which crates have Kani harnesses, found in a checkout: a file under a crate's `src/` with a
//! `cfg(…kani…)` line, as the script this replaces grepped for.

use std::path::{Path, PathBuf};

use anyhow::Context;

/// Whether `line` holds `cfg(` and later a word `kani`, as `grep -E 'cfg\(.*\bkani\b'` sees it:
/// a word character is a letter, a digit or `_`, so `kani_verifier` and `kant` are not one, and a
/// comment counts like any other line.
fn line_has_kani(line: &str) -> bool {
    let Some(at) = line.find("cfg(") else {
        return false;
    };
    let rest = &line[at + 4..];
    let word = |c: char| c.is_alphanumeric() || c == '_';
    rest.match_indices("kani").any(|(i, _)| {
        let before = rest[..i].chars().next_back().is_none_or(|c| !word(c));
        let after = rest[i + 4..].chars().next().is_none_or(|c| !word(c));
        before && after
    })
}

/// Every crate with a Kani harness under `crates/*/src` then `apps/*/src` in `root`, sorted by
/// path within each, by folder name and each once. A crate folder without a `src/` has none, and
/// a repository with no such folders has none either; a file that isn't UTF-8 or can't be read
/// holds none, but a folder that can't be read is an error.
pub(crate) fn harness_crates(root: &Path) -> anyhow::Result<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for top in ["crates", "apps"] {
        let dir = root.join(top);
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e).with_context(|| format!("read {}", dir.display())),
        };
        let mut srcs: Vec<PathBuf> = Vec::new();
        for entry in entries {
            // An entry that can't be read says nothing about the folders around it.
            let Ok(entry) = entry else { continue };
            let src = entry.path().join("src");
            if src.is_dir() {
                srcs.push(src);
            }
        }
        srcs.sort();
        for src in srcs {
            if !has_harness(&src)? {
                continue;
            }
            let Some(name) = src.parent().and_then(|crate_dir| crate_dir.file_name()).map(|name| name.to_string_lossy().into_owned())
            else {
                continue;
            };
            if !names.contains(&name) {
                names.push(name);
            }
        }
    }
    Ok(names)
}

/// Whether any file under `src` has a line [`line_has_kani`] accepts.
fn has_harness(src: &Path) -> anyhow::Result<bool> {
    let mut stack = vec![src.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let entries = std::fs::read_dir(&dir).with_context(|| format!("read {}", dir.display()))?;
        for entry in entries {
            let Ok(entry) = entry else { continue };
            let Ok(file_type) = entry.file_type() else { continue };
            if file_type.is_dir() {
                stack.push(entry.path());
            } else if file_type.is_file() {
                // A file that can't be read or isn't UTF-8 holds no harness this scan can see.
                let Ok(text) = std::fs::read_to_string(entry.path()) else { continue };
                if text.lines().any(line_has_kani) {
                    return Ok(true);
                }
            }
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_a_harness_as_grep_sees_it() {
        for line in [
            "#[cfg(kani)] mod proofs {}",
            "#[cfg(all(kani, feature = \"x\"))] mod proofs {}",
            "#[cfg(not(kani))] mod proofs {}",
            "cfg(kani)",
            "// a comment mentioning cfg(kani) counts, as it did for grep",
            "x cfg( test ) kani",
        ] {
            assert!(line_has_kani(line), "{line}");
        }
        for line in [
            "#[cfg(kani_verifier)]",
            "#[cfg(kant)]",
            "#[cfg(_kani)]",
            "#[cfg(kani_)]",
            "kani cfg(test)",
            "#[cfg (kani)]",
            "cfg(",
            "fn main() {}",
        ] {
            assert!(!line_has_kani(line), "{line}");
        }
        // `cfg(` and `kani` on different lines is not one line's match.
        assert!(!line_has_kani("cfg(") && !line_has_kani("kani)"));
    }

    // The scan itself is exercised over fixture repositories in `tests/cli.rs`, where
    // `CARGO_TARGET_TMPDIR` is available; a binary's unit tests are not given it.
}
