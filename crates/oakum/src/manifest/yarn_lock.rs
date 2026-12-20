//! Rewrite the Yarn 2+ `yarn.lock` entries a workspace range rewrite
//! invalidates, and compare the lockfile with the manifests.
//!
//! Yarn records each workspace project as an entry keyed by every descriptor
//! that resolves to it (`"@x/core@npm:^1.0.0, @x/core@workspace:packages/core"`),
//! and lists each project's dependencies as the descriptors it declares. A
//! bump that rewrites a range changes both, and `yarn install --immutable`
//! refuses the lockfile until they match (measured on Yarn 3.8.7 and 4.5.0).
//! Rewriting those descriptors in place, merged and sorted as Yarn writes
//! them, is the whole fix: a workspace entry's `version` stays
//! `0.0.0-use.local` and the header and checksums do not move. A descriptor a
//! project outside the bump still declares would need the registry, so it is
//! left for `yarn install` and named.
//!
//! A Yarn 1 lockfile records no workspace project, so it has nothing to
//! rewrite. A `__metadata.version` nobody measured is left whole and named.
//!
//! Returns the new text; filesystem writes belong to `version`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::Installed;

/// The lockfile formats measured: 6 from Yarn 3.8.7, 8 from Yarn 4.5.0.
const MEASURED: [u32; 2] = [6, 8];

/// The dependency sections a workspace entry's `dependencies` records, in the
/// order Yarn folds them: a later section's range wins for the same key.
const RESOLVED: [&str; 3] = ["dependencies", "optionalDependencies", "devDependencies"];

/// A workspace project's `package.json` before and after `version`'s writes.
pub struct YarnProjectChange<'a> {
    /// Its directory relative to the lockfile's, `.` for the same directory:
    /// the path its entry records after `workspace:`.
    pub dir: &'a str,
    pub original: &'a str,
    pub next: &'a str,
}

/// The rewritten lockfile, and a line for each entry left for `yarn install`.
#[derive(Debug, PartialEq, Eq)]
pub struct YarnRetarget {
    pub text: String,
    pub left: Vec<String>,
}

/// A workspace project's `package.json`, for [`yarn_lock_drift`].
pub struct YarnManifest<'a> {
    /// As [`YarnProjectChange::dir`].
    pub dir: &'a str,
    pub text: &'a str,
}

/// Where `yarn.lock` and the manifests disagree.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct YarnLockDrift {
    pub drifted: Vec<String>,
    /// Declared dependencies not compared: a protocol whose recorded form
    /// oakum has not measured.
    pub skipped: usize,
}

struct Lockfile {
    /// The comment header and `__metadata` block, kept byte for byte.
    head: String,
    version: Option<u32>,
    entries: Vec<Entry>,
}

struct Entry {
    quoted: bool,
    descriptors: Vec<String>,
    /// The entry's lines after its key, without their newlines.
    body: Vec<String>,
}

impl Entry {
    fn key(&self) -> String {
        self.descriptors.join(", ")
    }

    /// The project at `dir`, as its `workspace:` descriptor names it.
    fn is_project(&self, dir: &str) -> bool {
        let tail = format!("@workspace:{dir}");
        self.descriptors.iter().any(|descriptor| {
            descriptor
                .strip_suffix(&tail)
                .is_some_and(|name| !name.is_empty() && !name.ends_with('@'))
        })
    }

    fn resolution(&self) -> Option<String> {
        self.body.iter().find_map(|line| {
            let value = line.strip_prefix("  resolution: ")?;
            if value.starts_with('"') {
                unquote(value)
            } else {
                Some(value.to_owned())
            }
        })
    }

    fn is_workspace(&self) -> bool {
        self.resolution()
            .is_some_and(|resolution| resolution.contains("@workspace:"))
    }

    fn name(&self) -> &str {
        self.descriptors
            .first()
            .map_or("", |descriptor| split_descriptor(descriptor).0)
    }

    /// The `key: value` lines under `block`, with their indices in `body`.
    fn block(&self, block: &str) -> Vec<(usize, String, String)> {
        let header = format!("  {block}:");
        let Some(start) = self.body.iter().position(|line| *line == header) else {
            return Vec::new();
        };
        self.body[start + 1..]
            .iter()
            .enumerate()
            .take_while(|(_, line)| line.starts_with("    "))
            .filter(|(_, line)| !line.starts_with("     "))
            .filter_map(|(offset, line)| {
                let (key, value) = split_field(line.trim_start())?;
                Some((start + 1 + offset, key, value))
            })
            .collect()
    }
}

/// `name@range` split at the `@` that ends the name, a scope's own `@` aside.
fn split_descriptor(descriptor: &str) -> (&str, &str) {
    let from = usize::from(descriptor.starts_with('@'));
    descriptor[from..].find('@').map_or((descriptor, ""), |at| {
        (&descriptor[..from + at], &descriptor[from + at + 1..])
    })
}

/// A `key: value` line, each side quoted or bare.
fn split_field(line: &str) -> Option<(String, String)> {
    let (key, rest) = if line.starts_with('"') {
        let end = closing_quote(line)?;
        (unquote(&line[..=end])?, line[end + 1..].strip_prefix(": ")?)
    } else {
        let (key, rest) = line.split_once(": ")?;
        (key.to_owned(), rest)
    };
    let value = if rest.starts_with('"') {
        unquote(rest)?
    } else {
        rest.to_owned()
    };
    Some((key, value))
}

fn closing_quote(text: &str) -> Option<usize> {
    let mut escaped = false;
    for (index, ch) in text.char_indices().skip(1) {
        match ch {
            '\\' if !escaped => escaped = true,
            '"' if !escaped => return Some(index),
            _ => escaped = false,
        }
    }
    None
}

fn unquote(text: &str) -> Option<String> {
    serde_json::from_str::<String>(text).ok()
}

fn quote(text: &str) -> String {
    Value::from(text).to_string()
}

/// The lockfile of a workspace discovery read as Yarn 2+, in a format oakum
/// has measured, or why it is not one.
fn read(text: &str) -> Result<(Lockfile, u32), String> {
    if text.contains('\r') {
        return Err(String::from(
            "it has CRLF line endings, a layout oakum has not measured",
        ));
    }
    if !text.lines().any(|line| line == "__metadata:") {
        return Err(if text.lines().any(|line| line == "# yarn lockfile v1") {
            String::from("it is a Yarn 1 lockfile, where the workspace declares Yarn 2 or later")
        } else {
            String::from("it has no `__metadata`, a layout oakum has not measured")
        });
    }
    let lock =
        parse(text).ok_or_else(|| String::from("it is in a layout oakum has not measured"))?;
    match lock.version.filter(|v| MEASURED.contains(v)) {
        Some(version) => Ok((lock, version)),
        None => Err(format!(
            "its `__metadata.version` is {}, a format oakum has not measured",
            lock.version
                .map_or_else(|| String::from("missing"), |v| v.to_string())
        )),
    }
}

fn parse(text: &str) -> Option<Lockfile> {
    let mut blocks = text.split("\n\n");
    let mut head = String::new();
    let mut version = None;
    let mut entries = Vec::new();
    for block in blocks.by_ref() {
        head.push_str(block);
        head.push_str("\n\n");
        if block.lines().all(|line| line.starts_with('#')) {
            continue;
        }
        if !block.starts_with("__metadata:\n") {
            return None;
        }
        version = block
            .lines()
            .find_map(|line| line.strip_prefix("  version: "))
            .and_then(|v| v.trim().parse().ok());
        break;
    }
    for block in blocks {
        let block = block.strip_suffix('\n').unwrap_or(block);
        if block.is_empty() {
            continue;
        }
        let mut lines = block.lines();
        let key_line = lines
            .next()
            .filter(|line| !line.starts_with(char::is_whitespace))?
            .strip_suffix(':')?;
        let (quoted, key) = if key_line.starts_with('"') {
            (true, unquote(key_line)?)
        } else {
            (false, key_line.to_owned())
        };
        entries.push(Entry {
            quoted,
            descriptors: key.split(", ").map(str::to_owned).collect(),
            body: lines.map(str::to_owned).collect(),
        });
    }
    Some(Lockfile {
        head,
        version,
        entries,
    })
}

fn render(lock: &Lockfile) -> String {
    let mut out = lock.head.clone();
    let blocks: Vec<String> = lock
        .entries
        .iter()
        .map(|entry| {
            let key = entry.key();
            let key = if entry.quoted { quote(&key) } else { key };
            let mut block = format!("{key}:\n");
            for line in &entry.body {
                block.push_str(line);
                block.push('\n');
            }
            block
        })
        .collect();
    out.push_str(&blocks.join("\n"));
    out
}

/// The range as a workspace entry's `dependencies` records it: Yarn 4 gives a
/// bare range or tag the `npm:` protocol, Yarn 3 does not (measured). An
/// `owner/repo` or path has a `/`, and Yarn reads it as another protocol.
fn recorded_form(value: &str, version: u32) -> String {
    if version >= 8 && !value.contains(':') && !value.contains('/') {
        format!("npm:{value}")
    } else {
        value.to_owned()
    }
}

/// The declared dependencies of `manifest`, per lockfile block, in their
/// recorded form beside the form `package.json` writes.
fn declared(manifest: &Value, version: u32) -> BTreeMap<(&'static str, String), (String, String)> {
    let mut found = BTreeMap::new();
    for section in RESOLVED {
        for (key, value) in deps(manifest, section) {
            found.insert(
                ("dependencies", key),
                (recorded_form(&value, version), value),
            );
        }
    }
    for (key, value) in deps(manifest, "peerDependencies") {
        found.insert(("peerDependencies", key), (value.clone(), value));
    }
    found
}

fn deps(manifest: &Value, section: &str) -> Vec<(String, String)> {
    manifest
        .get(section)
        .and_then(Value::as_object)
        .into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned())))
        .collect()
}

fn both_forms(key: &str, value: &str) -> [String; 2] {
    [
        format!("{key}@{value}"),
        format!("{key}@{}", recorded_form(value, 8)),
    ]
}

/// Whether oakum has measured how Yarn records `value`.
fn comparable(value: &str) -> bool {
    (!value.contains(':') && !value.contains('/'))
        || value.starts_with("npm:")
        || value.starts_with("workspace:")
}

/// Rewrites each project's recorded dependencies that `changes` rewrote, and
/// the descriptors in the keys of the entries they resolve to.
#[must_use]
pub fn retarget_yarn_lock(text: &str, changes: &[YarnProjectChange<'_>]) -> YarnRetarget {
    let unchanged = |left: Vec<String>| YarnRetarget {
        text: text.to_owned(),
        left,
    };
    if changes.is_empty() {
        return unchanged(Vec::new());
    }
    let (mut lock, version) = match read(text) {
        Ok(read) => read,
        Err(why) => return unchanged(vec![format!("the whole lockfile: {why}")]),
    };

    let sorted_before = lock
        .entries
        .windows(2)
        .all(|pair| pair[0].key() <= pair[1].key());
    let mut left = Vec::new();
    let moves = rewrite_dependencies(&mut lock, changes, version, &mut left);
    // Yarn writes entries in key order; one written otherwise keeps its order.
    if move_descriptors(&mut lock, &moves, &mut left) && sorted_before {
        lock.entries.sort_by_key(Entry::key);
    }
    left.sort();
    left.dedup();
    YarnRetarget {
        text: render(&lock),
        left,
    }
}

/// Each project's recorded dependencies that `changes` rewrote, returning the
/// `(old, new)` descriptor of each one an entry's key names, once each.
fn rewrite_dependencies(
    lock: &mut Lockfile,
    changes: &[YarnProjectChange<'_>],
    version: u32,
    left: &mut Vec<String>,
) -> BTreeSet<(String, String)> {
    let mut moves = BTreeSet::new();
    for change in changes {
        let (Ok(before), Ok(after)) = (
            serde_json::from_str::<Value>(change.original),
            serde_json::from_str::<Value>(change.next),
        ) else {
            left.push(format!(
                "the project at `{}`, whose `package.json` is not JSON",
                change.dir
            ));
            continue;
        };
        let before = declared(&before, version);
        let after = declared(&after, version);
        let Some(entry) = lock
            .entries
            .iter_mut()
            .find(|entry| entry.is_project(change.dir))
        else {
            left.push(format!(
                "the project at `{}`, which it does not record",
                change.dir
            ));
            continue;
        };
        for ((block, key), (new, _)) in &after {
            let Some((old, _)) = before
                .get(&(block, key.clone()))
                .filter(|(old, _)| old != new)
            else {
                continue;
            };
            let recorded = entry
                .block(block)
                .into_iter()
                .find(|(_, recorded_key, _)| recorded_key == key);
            match recorded {
                Some((index, _, value)) if value == *old => {
                    entry.body[index] = rewrite_value(&entry.body[index], old, new);
                    if *block == "dependencies" {
                        moves.insert((format!("{key}@{old}"), format!("{key}@{new}")));
                    }
                }
                Some((_, _, value)) => left.push(format!(
                    "`{}`'s `{key}`, which records `{value}` where `package.json` declared `{old}`",
                    entry.name()
                )),
                None => left.push(format!(
                    "`{}`'s `{key}`, which it does not record",
                    entry.name()
                )),
            }
        }
    }
    moves
}

/// Moves each descriptor to its new range in the key of the workspace entry
/// it resolves to, keeping one a project still declares. A descriptor a
/// registry entry holds is the registry's, which only `yarn install` can
/// resolve anew. Returns whether any key changed.
fn move_descriptors(
    lock: &mut Lockfile,
    moves: &BTreeSet<(String, String)>,
    left: &mut Vec<String>,
) -> bool {
    let still_declared: BTreeSet<String> = lock
        .entries
        .iter()
        .flat_map(|entry| entry.block("dependencies"))
        .map(|(_, key, value)| format!("{key}@{value}"))
        .collect();
    let mut keyed = false;
    for (old, new) in moves {
        let Some(entry) = lock
            .entries
            .iter_mut()
            .find(|entry| entry.descriptors.contains(old))
        else {
            left.push(format!("`{old}`, which no entry records"));
            continue;
        };
        if !entry.is_workspace() {
            left.push(format!(
                "`{old}`, which resolves from the registry; `yarn install` resolves it anew"
            ));
            continue;
        }
        if !entry.descriptors.contains(new) {
            entry.descriptors.push(new.clone());
        }
        if still_declared.contains(old) {
            left.push(format!(
                "`{old}`, which a project still declares; `yarn install` resolves it"
            ));
        } else {
            entry.descriptors.retain(|descriptor| descriptor != old);
        }
        entry.descriptors.sort();
        entry.descriptors.dedup();
        keyed = true;
    }
    keyed
}

/// `line` with its recorded `old` replaced by `new`, quoted as it was.
fn rewrite_value(line: &str, old: &str, new: &str) -> String {
    let quoted_old = quote(old);
    if let Some(prefix) = line.strip_suffix(&quoted_old) {
        return format!("{prefix}{}", quote(new));
    }
    line.strip_suffix(old)
        .map_or_else(|| line.to_owned(), |prefix| format!("{prefix}{new}"))
}

/// Each workspace project's recorded dependencies against what its
/// `package.json` declares.
///
/// # Errors
///
/// A Yarn 2+ lockfile in a layout or `__metadata.version` oakum has not
/// measured, or a `package.json` that is not JSON.
pub fn yarn_lock_drift(
    text: &str,
    manifests: &[YarnManifest<'_>],
) -> Result<YarnLockDrift, String> {
    let (lock, version) = read(text)?;
    // Every descriptor a dependency names, as recorded and with the `npm:`
    // Yarn 3 leaves off a recorded range but writes in a key (measured).
    let mut named: BTreeSet<String> = lock
        .entries
        .iter()
        .flat_map(|entry| entry.block("dependencies"))
        .flat_map(|(_, key, value)| both_forms(&key, &value))
        .collect();
    let mut drift = YarnLockDrift::default();
    let mut parsed_manifests = Vec::new();
    for manifest in manifests {
        let parsed: Value = serde_json::from_str(manifest.text)
            .map_err(|err| format!("`{}/package.json` is not JSON: {err}", manifest.dir))?;
        for ((block, key), (_, written)) in declared(&parsed, version) {
            if block == "dependencies" {
                named.extend(both_forms(&key, &written));
            }
        }
        parsed_manifests.push((manifest, parsed));
    }
    for entry in lock.entries.iter().filter(|entry| entry.is_workspace()) {
        let own = entry.resolution();
        for descriptor in &entry.descriptors {
            if own.as_ref() != Some(descriptor) && !named.contains(descriptor) {
                drift.drifted.push(format!(
                    "`{}`'s key names `{descriptor}`, which no project or entry declares",
                    entry.name()
                ));
            }
        }
    }
    for (manifest, parsed) in parsed_manifests {
        let Some(entry) = lock
            .entries
            .iter()
            .find(|entry| entry.is_project(manifest.dir))
        else {
            drift
                .drifted
                .push(format!("the project at `{}` has no entry", manifest.dir));
            continue;
        };
        for ((block, key), (declared, written)) in declared(&parsed, version) {
            if !comparable(&declared) {
                drift.skipped += 1;
                continue;
            }
            let recorded = entry
                .block(block)
                .into_iter()
                .find(|(_, recorded_key, _)| *recorded_key == key)
                .map(|(_, _, value)| value);
            match recorded {
                Some(value) if value == declared => {}
                Some(value) => drift.drifted.push(format!(
                    "`{}`'s `{block}` records `{key}` as `{value}`, where `{}/package.json` declares `{written}`",
                    entry.name(),
                    manifest.dir
                )),
                None => drift.drifted.push(format!(
                    "`{}/package.json` declares `{key}` as `{written}`, which `{}`'s `{block}` does not record",
                    manifest.dir,
                    entry.name()
                )),
            }
        }
    }
    Ok(drift)
}

/// How the lockfile resolves each `(dir, key)`, `dir` as a project's
/// `workspace:` descriptor names it and `key` as its manifest declares it:
/// the entry keyed by its recorded descriptor resolves to a workspace or local
/// path, or to a fetched version (measured on Yarn 4.5.0).
///
/// # Errors
///
/// A lockfile [`yarn_lock_drift`] refuses, or one recording no such project
/// or no entry for a descriptor it records.
pub fn yarn_installed(text: &str, wanted: &[(&str, &str)]) -> Result<Vec<Installed>, String> {
    let (lock, _) = read(text)?;
    wanted
        .iter()
        .map(|&(dir, key)| {
            let project = lock
                .entries
                .iter()
                .find(|entry| entry.is_project(dir))
                .ok_or_else(|| format!("it records no project at `{dir}`"))?;
            let Some((_, _, value)) = project
                .block("dependencies")
                .into_iter()
                .find(|(_, name, _)| name == key)
            else {
                return Ok(Installed::Nothing);
            };
            let forms = both_forms(key, &value);
            let entry = lock
                .entries
                .iter()
                .find(|entry| entry.descriptors.iter().any(|d| forms.contains(d)))
                .ok_or_else(|| format!("it records no entry for `{key}@{value}`"))?;
            let local = entry.resolution().is_some_and(|resolution| {
                ["@workspace:", "@link:", "@portal:", "@file:"]
                    .iter()
                    .any(|protocol| resolution.contains(protocol))
            });
            Ok(if local {
                Installed::Local
            } else {
                Installed::Fetched
            })
        })
        .collect()
}

#[cfg(test)]
mod tests;
