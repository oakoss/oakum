//! Rewrite the npm lockfile (`package-lock.json` or `npm-shrinkwrap.json`)
//! entries a workspace bump leaves stale.
//!
//! npm records each workspace project's `version` and dependency blocks under
//! `packages["<dir>"]` (`lockfileVersion` 2 and 3), the root's `version` at
//! the top level, and in 1 and 2 each member's folded ranges under
//! `dependencies["<name>"].requires`. After a bump,
//! `npm install` rewrites exactly those values and nothing else (measured on
//! npm 11.19.1 and 10.9.2), so each is rewritten in place, keeping the file's
//! layout. `npm ci` accepts the stale lockfile, so an entry oakum cannot
//! rewrite is left and named, never refused.
//!
//! Returns the new text; filesystem writes belong to `version`.

use std::collections::BTreeMap;
use std::fmt::Write as _;

use jsonc_parser::cst::CstRootNode;
use serde_json::{Map, Value};

use super::json::{jsonc_options, replace_in};

/// The `lockfileVersion`s measured: 1 and 2 written on request, 3 by default.
const MEASURED: [u64; 3] = [1, 2, 3];

/// The blocks a `packages` entry copies from its `package.json`.
const BLOCKS: [&str; 4] = [
    "dependencies",
    "devDependencies",
    "optionalDependencies",
    "peerDependencies",
];

/// The blocks a legacy `requires` folds in, a later one's range winning for
/// the same key; peers are left out (measured on npm 10.9.2 and 11.19.1).
const REQUIRED: [&str; 3] = ["dependencies", "optionalDependencies", "devDependencies"];

/// A workspace project's `package.json` before and after `version`'s writes.
pub struct NpmProjectChange<'a> {
    /// Its directory relative to the lockfile's, `.` for the same directory.
    pub dir: &'a str,
    pub original: &'a str,
    pub next: &'a str,
}

/// The rewritten lockfile, and a line for each entry left for `npm install`.
pub struct NpmRetarget {
    pub text: String,
    pub left: Vec<String>,
}

struct Edit {
    path: Vec<String>,
    old: String,
    new: String,
}

#[must_use]
pub fn retarget_npm_lock(text: &str, changes: &[NpmProjectChange<'_>]) -> NpmRetarget {
    let unchanged = |left: Vec<String>| NpmRetarget {
        text: text.to_owned(),
        left,
    };
    if changes.is_empty() {
        return unchanged(Vec::new());
    }
    let lock = match read(text) {
        Ok(lock) => lock,
        Err(why) => return unchanged(vec![format!("the whole lockfile: {why}")]),
    };
    let Ok(root) = CstRootNode::parse(text, &jsonc_options()) else {
        return unchanged(vec![String::from("the whole lockfile: it is not JSON")]);
    };
    let mut left = Vec::new();
    for change in changes {
        let Some(edits) = edits(&lock, change, &mut left) else {
            continue;
        };
        for edit in edits {
            let path: Vec<&str> = edit.path.iter().map(String::as_str).collect();
            match lookup(&lock.value, &path) {
                Some(Value::String(recorded)) if *recorded == edit.new => {}
                Some(Value::String(recorded)) if *recorded == edit.old => {
                    if let Err(why) = replace_in(&root, &path, &edit.new) {
                        left.push(format!(
                            "{}, which oakum could not rewrite: {why}",
                            shown(&path)
                        ));
                    }
                }
                Some(Value::String(recorded)) => left.push(format!(
                    "{}, which records `{recorded}` where `package.json` declared `{}`",
                    shown(&path),
                    edit.old
                )),
                _ => left.push(format!("{}, which it does not record", shown(&path))),
            }
        }
    }
    left.sort();
    left.dedup();
    NpmRetarget {
        text: root.to_string(),
        left,
    }
}

struct Lockfile {
    value: Value,
    version: u64,
}

fn read(text: &str) -> Result<Lockfile, String> {
    let value: Value = serde_json::from_str(text).map_err(|_| String::from("it is not JSON"))?;
    let version = value
        .get("lockfileVersion")
        .and_then(Value::as_u64)
        .ok_or_else(|| String::from("it has no `lockfileVersion`"))?;
    if !MEASURED.contains(&version) {
        return Err(format!(
            "its `lockfileVersion` is {version}, a format oakum has not measured"
        ));
    }
    Ok(Lockfile { value, version })
}

/// The values `change` moves, or `None` with the project named in `left`.
fn edits(
    lock: &Lockfile,
    change: &NpmProjectChange<'_>,
    left: &mut Vec<String>,
) -> Option<Vec<Edit>> {
    let parse = |text: &str| {
        serde_json::from_str::<Value>(text)
            .ok()
            .filter(Value::is_object)
    };
    let (Some(original), Some(next)) = (parse(change.original), parse(change.next)) else {
        left.push(format!(
            "the project at `{}`, whose `package.json` is not JSON",
            change.dir
        ));
        return None;
    };
    let key = if change.dir == "." { "" } else { change.dir };
    let entry = |rest: &[&str]| {
        let mut path = vec![String::from("packages"), key.to_owned()];
        path.extend(rest.iter().map(|segment| (*segment).to_owned()));
        path
    };
    let mut edits = Vec::new();
    if let Some((old, new)) = moved(original.get("version"), next.get("version")) {
        if lock.version >= 2 {
            edits.push(Edit {
                path: entry(&["version"]),
                old: old.clone(),
                new: new.clone(),
            });
        }
        if key.is_empty() {
            edits.push(Edit {
                path: vec![String::from("version")],
                old,
                new,
            });
        }
    }
    if lock.version >= 2 {
        // npm records an optional dependency only under `optionalDependencies`
        // (measured on npm 10.9.2 and 11.19.1); a `dependencies` copy it does
        // record is still rewritten or named.
        let optional = object(&next, "optionalDependencies");
        let unrecorded = |dependency: &str| {
            optional.is_some_and(|optional| optional.contains_key(dependency))
                && lookup(&lock.value, &["packages", key, "dependencies", dependency]).is_none()
        };
        for block in BLOCKS {
            let (Some(before), Some(after)) = (object(&original, block), object(&next, block))
            else {
                continue;
            };
            for (dependency, value) in after {
                if block == "dependencies" && unrecorded(dependency) {
                    continue;
                }
                if let Some((old, new)) = moved(before.get(dependency), Some(value)) {
                    edits.push(Edit {
                        path: entry(&[block, dependency]),
                        old,
                        new,
                    });
                }
            }
        }
    }
    let legacy = legacy(lock, &next, key);
    let mut unrewritten = false;
    let (before, after) = (required(&original), required(&next));
    for (dependency, value) in &after {
        let Some((old, new)) = moved(before.get(dependency).copied(), Some(*value)) else {
            continue;
        };
        match legacy {
            Legacy::Absent => {}
            Legacy::Linked(name) => edits.push(Edit {
                path: ["dependencies", name, "requires", dependency]
                    .map(String::from)
                    .to_vec(),
                old,
                new,
            }),
            Legacy::Nameless | Legacy::Missing(_) | Legacy::Foreign(_) => unrewritten = true,
        }
    }
    if let (true, Some(line)) = (unrewritten, legacy.why_left(key)) {
        left.push(line);
    }
    Some(edits)
}

/// A member's entry in a `lockfileVersion` 1 or 2 legacy `dependencies` tree.
#[derive(Clone, Copy)]
enum Legacy<'a> {
    /// `lockfileVersion` 3, or the root, which has none.
    Absent,
    /// No `name` to find it by.
    Nameless,
    Missing(&'a str),
    /// Under the member's name but not linking its directory: a registry
    /// package, whose `requires` is npm's to resolve.
    Foreign(&'a str),
    Linked(&'a str),
}

impl Legacy<'_> {
    /// Why a moved range in it is left, `None` when it is rewritten or there
    /// is nothing to rewrite.
    fn why_left(self, key: &str) -> Option<String> {
        match self {
            Self::Absent | Self::Linked(_) => None,
            Self::Nameless => Some(format!(
                "the project at `{key}`, whose `package.json` has no `name`"
            )),
            Self::Missing(name) => Some(format!(
                "{}, which it does not record",
                shown(&["dependencies", name])
            )),
            Self::Foreign(name) => Some(format!(
                "{}, which does not link `{key}`",
                shown(&["dependencies", name])
            )),
        }
    }
}

fn legacy<'a>(lock: &Lockfile, next: &'a Value, key: &str) -> Legacy<'a> {
    if lock.version > 2 || key.is_empty() {
        return Legacy::Absent;
    }
    let Some(name) = next.get("name").and_then(Value::as_str) else {
        return Legacy::Nameless;
    };
    let Some(entry) = lookup(&lock.value, &["dependencies", name]) else {
        return Legacy::Missing(name);
    };
    let linked = entry
        .get("version")
        .and_then(Value::as_str)
        .is_some_and(|version| version.strip_prefix("file:") == Some(key));
    if linked {
        Legacy::Linked(name)
    } else {
        Legacy::Foreign(name)
    }
}

/// The ranges a legacy `requires` records for `manifest`, folded as npm folds
/// them.
fn required(manifest: &Value) -> BTreeMap<&str, &Value> {
    REQUIRED
        .iter()
        .filter_map(|block| object(manifest, block))
        .flatten()
        .map(|(dependency, value)| (dependency.as_str(), value))
        .collect()
}

fn object<'a>(manifest: &'a Value, block: &str) -> Option<&'a Map<String, Value>> {
    manifest.get(block).and_then(Value::as_object)
}

fn moved(before: Option<&Value>, after: Option<&Value>) -> Option<(String, String)> {
    let (before, after) = (before?.as_str()?, after?.as_str()?);
    (before != after).then(|| (before.to_owned(), after.to_owned()))
}

fn lookup<'a>(value: &'a Value, path: &[&str]) -> Option<&'a Value> {
    path.iter()
        .try_fold(value, |value, segment| value.get(segment))
}

/// `packages["packages/app"].dependencies["@x/core"]`, as JavaScript reads it.
fn shown(path: &[&str]) -> String {
    let mut out = String::from("`");
    for (at, segment) in path.iter().enumerate() {
        let plain = !segment.is_empty()
            && segment
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_');
        if plain {
            if at > 0 {
                out.push('.');
            }
            out.push_str(segment);
        } else {
            let _ = write!(out, "[{}]", Value::String((*segment).to_owned()));
        }
    }
    out.push('`');
    out
}

#[cfg(test)]
mod tests;
