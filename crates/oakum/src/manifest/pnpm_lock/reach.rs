//! Which workspace projects a `pnpm-lock.yaml` change reaches (ADR-0039): an
//! entry added, removed or resolved differently, followed up the lockfile's
//! dependency edges to the projects whose `dependencies` or
//! `optionalDependencies` lead to it.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use serde::Deserialize;

use super::read_model;
use crate::manifest::from_pnpm_yaml;
use crate::plan::PackageManager;

#[derive(Default, Deserialize)]
struct Lock {
    #[serde(default)]
    importers: BTreeMap<String, Importer>,
    #[serde(default)]
    packages: BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    snapshots: BTreeMap<String, Snapshot>,
}

#[derive(Default, Deserialize)]
struct Importer {
    #[serde(default)]
    dependencies: BTreeMap<String, Resolved>,
    #[serde(rename = "optionalDependencies", default)]
    optional_dependencies: BTreeMap<String, Resolved>,
}

#[derive(Deserialize)]
struct Resolved {
    version: String,
}

#[derive(Default, Deserialize)]
struct Snapshot {
    #[serde(default)]
    dependencies: BTreeMap<String, String>,
    #[serde(rename = "optionalDependencies", default)]
    optional_dependencies: BTreeMap<String, String>,
}

/// The two sides of a `pnpm-lock.yaml` comparison, each parsed once.
pub struct PnpmLockSides {
    base: Lock,
    head: Lock,
}

impl PnpmLockSides {
    /// # Errors
    ///
    /// A side that is not a lockfile oakum has measured, named by `base` or
    /// `head`; the base is read first.
    pub fn parse(base: Option<&str>, head: Option<&str>) -> Result<Self, (&'static str, String)> {
        Ok(Self {
            base: parse(base).map_err(|err| ("base", err))?,
            head: parse(head).map_err(|err| ("head", err))?,
        })
    }

    /// Each workspace project, by its importer path in the lockfile, whose
    /// runtime dependencies lead to an entry that changed between the sides,
    /// with the direct dependencies that lead there. A linked workspace
    /// project (`link:`) or a local directory (`file:`) is no entry: `version`
    /// rewrites the first, and the second's content is not in the lockfile.
    #[must_use]
    pub fn reach(&self) -> BTreeMap<String, BTreeSet<String>> {
        reach(&self.base, &self.head)
    }

    /// The `link:` entries of either side; `lock_dir` is the lockfile's
    /// repository-relative directory.
    #[must_use]
    pub fn links(&self, lock_dir: &str) -> PnpmLockLinks {
        let mut out = PnpmLockLinks::default();
        for lock in [&self.base, &self.head] {
            for (linker, links) in importer_links(lock, lock_dir) {
                for (name, target) in links {
                    out.0
                        .entry(target)
                        .or_default()
                        .insert((linker.clone(), name));
                }
            }
        }
        out
    }
}

/// Each linked importer key, with every importer key that links to it and the
/// name it links by. A link on either side counts: one added or removed in the
/// range still leads to what the other side bundled.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct PnpmLockLinks(BTreeMap<String, BTreeSet<(String, String)>>);

impl PnpmLockLinks {
    /// The members a change under `importer` reaches, each with the link names
    /// on the way, its own first: the member that owns `importer`, or else, as
    /// for an unversioned project, the members that link to it past others no
    /// member owns.
    #[must_use]
    pub fn reaching<M: Copy>(
        &self,
        importer: &str,
        members: &BTreeMap<String, M>,
    ) -> Vec<(M, Vec<String>)> {
        if let Some(member) = members.get(importer) {
            return vec![(*member, Vec::new())];
        }
        let mut out = Vec::new();
        let mut seen = BTreeSet::from([importer.to_owned()]);
        let mut queue = VecDeque::from([(importer.to_owned(), Vec::new())]);
        while let Some((at, via)) = queue.pop_front() {
            for (linker, name) in self.0.get(&at).into_iter().flatten() {
                let mut via = via.clone();
                via.insert(0, name.clone());
                if let Some(member) = members.get(linker) {
                    out.push((*member, via));
                } else if seen.insert(linker.clone()) {
                    queue.push_back((linker.clone(), via));
                }
            }
        }
        out
    }
}

fn reach(base_lock: &Lock, head_lock: &Lock) -> BTreeMap<String, BTreeSet<String>> {
    let changed: BTreeSet<&str> = base_lock
        .snapshots
        .keys()
        .chain(head_lock.snapshots.keys())
        .filter(|key| !same_snapshot(base_lock, head_lock, key))
        .map(String::as_str)
        .collect();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for lock in [base_lock, head_lock] {
        for (importer, names) in walk(lock, &changed) {
            out.entry(importer).or_default().extend(names);
        }
    }
    for (path, importer) in &head_lock.importers {
        let earlier = base_lock.importers.get(path);
        for (name, resolved) in importer.runtime() {
            let before = earlier.and_then(|earlier| earlier.runtime_version(name));
            if entry_key(name, &resolved.version).is_some()
                && before != Some(resolved.version.as_str())
            {
                out.entry(path.clone()).or_default().insert(name.clone());
            }
        }
    }
    out
}

/// Each importer's runtime dependencies on other workspace projects, from
/// their `link:` entries: the dependency's name beside the importer key it
/// links to.
fn importer_links(lock: &Lock, lock_dir: &str) -> BTreeMap<String, BTreeSet<(String, String)>> {
    let mut out: BTreeMap<String, BTreeSet<(String, String)>> = BTreeMap::new();
    for (path, importer) in &lock.importers {
        for (name, resolved) in importer.runtime() {
            if let Some(target) = resolved.version.strip_prefix("link:") {
                out.entry(path.clone())
                    .or_default()
                    .insert((name.clone(), linked_key(lock_dir, path, target)));
            }
        }
    }
    out
}

/// The importer key of `link`, which is relative to `importer`. Joined from
/// the repository root, since a `..` out of an importer outside `lock_dir`
/// can come back into it.
fn linked_key(lock_dir: &str, importer: &str, link: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for part in lock_dir
        .split('/')
        .chain(importer.split('/'))
        .chain(link.split('/'))
    {
        match part {
            "" | "." => {}
            ".." if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    PackageManager::Pnpm.importer_key(lock_dir, &parts.join("/"))
}

/// The version the lockfile resolves `name` to for `importer` at runtime,
/// as its `optionalDependencies` or `dependencies` record it, pnpm's peer
/// suffix kept and an `npm:` alias's `<target>@` dropped. `None` when the
/// importer or the entry is not there, or the entry is a `link:` or `file:`.
///
/// # Errors
///
/// The lockfile does not parse.
pub fn pnpm_locked_version(
    lock: Option<&str>,
    importer: &str,
    name: &str,
) -> Result<Option<String>, String> {
    let lock = parse(lock)?;
    let Some(recorded) = lock
        .importers
        .get(importer)
        .and_then(|importer| importer.runtime_version(name))
    else {
        return Ok(None);
    };
    let (resolved, peers) = recorded.split_at(recorded.find('(').unwrap_or(recorded.len()));
    if resolved.starts_with("link:") || resolved.starts_with("file:") {
        return Ok(None);
    }
    // `<target>@` names a package, scope included; a URL holds `:` before
    // any `@` in it, and a version none.
    let version = resolved
        .get(1..)
        .and_then(|rest| rest.find('@'))
        .map(|at| at + 1)
        .filter(|&at| !resolved[..at].contains(':'))
        .map_or(resolved, |at| &resolved[at + 1..]);
    Ok(Some(format!("{version}{peers}")))
}

fn parse(text: Option<&str>) -> Result<Lock, String> {
    let Some(text) = text else {
        return Ok(Lock::default());
    };
    let (_, body, _) = read_model(text)?;
    from_pnpm_yaml(body).map_err(|err| format!("the lockfile could not be read: {err}"))
}

fn same_snapshot(base: &Lock, head: &Lock, key: &str) -> bool {
    base.snapshots.get(key).map(Snapshot::edges) == head.snapshots.get(key).map(Snapshot::edges)
        && installed_as(base, key) == installed_as(head, key)
}

/// A package entry without `deprecated`, the one field the registry changes
/// after publish, and with an empty `bundledDependencies`, which newer pnpm
/// writes, read as absent; every other field (`hasBin`, `libc`, …) changes what
/// installs, even when a pnpm upgrade is what rewrote it.
fn installed_as(lock: &Lock, key: &str) -> Option<serde_json::Value> {
    let mut entry = lock.packages.get(package_key(key))?.clone();
    if let Some(fields) = entry.as_object_mut() {
        fields.remove("deprecated");
        if fields
            .get("bundledDependencies")
            .and_then(serde_json::Value::as_array)
            .is_some_and(Vec::is_empty)
        {
            fields.remove("bundledDependencies");
        }
    }
    Some(entry)
}

/// `name@version(peers…)` without its peer suffix, as `packages` keys it.
fn package_key(key: &str) -> &str {
    key.split_once('(').map_or(key, |(package, _)| package)
}

/// The snapshot key a dependency resolves to: `name@version`, or the
/// version itself when an alias already names the package
/// (`real@1.0.0`). `None` for a link or a local directory.
fn entry_key(name: &str, version: &str) -> Option<String> {
    if version.starts_with("link:") || version.starts_with("file:") {
        return None;
    }
    let bare = package_key(version);
    if bare.char_indices().any(|(at, c)| at > 0 && c == '@') {
        Some(version.to_owned())
    } else {
        Some(format!("{name}@{version}"))
    }
}

impl Importer {
    fn runtime(&self) -> impl Iterator<Item = (&String, &Resolved)> {
        self.dependencies.iter().chain(&self.optional_dependencies)
    }

    fn runtime_version(&self, name: &str) -> Option<&str> {
        self.optional_dependencies
            .get(name)
            .or_else(|| self.dependencies.get(name))
            .map(|resolved| resolved.version.as_str())
    }
}

impl Snapshot {
    fn edges(&self) -> BTreeSet<(&str, &str)> {
        self.dependencies
            .iter()
            .chain(&self.optional_dependencies)
            .map(|(name, version)| (name.as_str(), version.as_str()))
            .collect()
    }
}

/// Up the lockfile's edges from each changed entry this side holds, to the
/// importers whose runtime dependencies lead there, each with the direct
/// dependency it came through.
fn walk(lock: &Lock, changed: &BTreeSet<&str>) -> BTreeMap<String, BTreeSet<String>> {
    let mut dependents: BTreeMap<String, Vec<&str>> = BTreeMap::new();
    for (key, snapshot) in &lock.snapshots {
        for (name, version) in snapshot.edges() {
            if let Some(child) = entry_key(name, version) {
                dependents.entry(child).or_default().push(key);
            }
        }
    }
    let mut importers: BTreeMap<String, Vec<(&str, &str)>> = BTreeMap::new();
    for (path, importer) in &lock.importers {
        for (name, resolved) in importer.runtime() {
            if let Some(child) = entry_key(name, &resolved.version) {
                importers.entry(child).or_default().push((path, name));
            }
        }
    }
    let mut seen: BTreeSet<String> = changed
        .iter()
        .filter(|key| lock.snapshots.contains_key(**key))
        .map(|key| (*key).to_owned())
        .collect();
    let mut queue: VecDeque<String> = seen.iter().cloned().collect();
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    while let Some(key) = queue.pop_front() {
        for (path, name) in importers.get(&key).into_iter().flatten() {
            out.entry((*path).to_owned())
                .or_default()
                .insert((*name).to_owned());
        }
        for parent in dependents.get(&key).into_iter().flatten() {
            if seen.insert((*parent).to_owned()) {
                queue.push_back((*parent).to_owned());
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOCK: &str = "lockfileVersion: '9.0'

settings:
  autoInstallPeers: true
  excludeLinksFromLockfile: false

importers:

  .: {}

  packages/app:
    dependencies:
      is-odd:
        specifier: ^3.0.0
        version: 3.0.1
      lib:
        specifier: workspace:^
        version: link:../lib

  packages/tool:
    devDependencies:
      is-even:
        specifier: 1.0.0
        version: 1.0.0

packages:

  is-even@1.0.0:
    resolution: {integrity: sha512-even}

  is-number@6.0.0:
    resolution: {integrity: sha512-six}

  is-odd@3.0.1:
    resolution: {integrity: sha512-odd}

snapshots:

  is-even@1.0.0:
    dependencies:
      is-odd: 0.1.2

  is-number@6.0.0: {}

  is-odd@3.0.1:
    dependencies:
      is-number: 6.0.0
";

    #[test]
    fn a_locked_version_is_the_importers_runtime_entry() {
        let lock = LOCK.replace(
            "        version: link:../lib\n",
            "        version: link:../lib\n      odd:\n        specifier: npm:is-odd@^3.0.0\n        \
             version: is-odd@3.0.1\n      picker:\n        specifier: npm:@scope/pick@^4.0.0\n        \
             version: '@scope/pick@4.0.7(@scope/peer@1.0.0)'\n      ms:\n        specifier: x\n        \
             version: https://registry.example/@types/ms/-/ms-0.7.34.tgz\n      yms:\n        \
             specifier: x\n        \
             version: '@types/ms@https://registry.example/@types/ms/-/ms-0.7.34.tgz'\n",
        );
        let read = |importer: &str, name: &str| {
            pnpm_locked_version(Some(&lock), importer, name).expect("parses")
        };
        assert_eq!(read("packages/app", "is-odd").as_deref(), Some("3.0.1"));
        assert_eq!(read("packages/app", "lib"), None, "a link");
        assert_eq!(
            read("packages/app", "odd").as_deref(),
            Some("3.0.1"),
            "an alias"
        );
        assert_eq!(
            read("packages/app", "picker").as_deref(),
            Some("4.0.7(@scope/peer@1.0.0)"),
            "peers kept, a scoped alias target dropped"
        );
        let tarball = "https://registry.example/@types/ms/-/ms-0.7.34.tgz";
        assert_eq!(read("packages/app", "ms").as_deref(), Some(tarball));
        assert_eq!(read("packages/app", "yms").as_deref(), Some(tarball));
        assert_eq!(read("packages/tool", "is-even"), None, "a dev entry");
        assert_eq!(read("packages/missing", "is-odd"), None);
        assert_eq!(
            pnpm_locked_version(None, ".", "is-odd").expect("absent"),
            None
        );
        assert!(pnpm_locked_version(Some("importers: ["), ".", "x").is_err());
    }

    fn reach(base: &str, head: &str) -> BTreeMap<String, BTreeSet<String>> {
        PnpmLockSides::parse(Some(base), Some(head))
            .expect("parses")
            .reach()
    }

    fn reached(path: &str, names: &[&str]) -> (String, BTreeSet<String>) {
        (
            path.to_owned(),
            names.iter().map(|name| (*name).to_owned()).collect(),
        )
    }

    #[test]
    fn a_transitive_entry_reaches_the_importer_that_ships_it() {
        let head = LOCK.replace("sha512-six", "sha512-six-again");
        assert_eq!(
            reach(LOCK, &head),
            BTreeMap::from([reached("packages/app", &["is-odd"])])
        );
    }

    #[test]
    fn an_entry_only_a_dev_dependency_leads_to_reaches_nothing() {
        let head = LOCK.replace("sha512-even", "sha512-even-again");
        assert_eq!(reach(LOCK, &head), BTreeMap::new());
    }

    #[test]
    fn a_deprecation_reaches_nothing_but_a_field_pnpm_installs_by_does() {
        let field = |line: &str| {
            LOCK.replace(
                "    resolution: {integrity: sha512-six}\n",
                &format!("    resolution: {{integrity: sha512-six}}\n    {line}\n"),
            )
        };
        for inert in ["deprecated: use something else", "bundledDependencies: []"] {
            assert_eq!(reach(LOCK, &field(inert)), BTreeMap::new(), "{inert}");
        }
        assert_eq!(
            reach(LOCK, &field("hasBin: true")),
            BTreeMap::from([reached("packages/app", &["is-odd"])])
        );
    }

    #[test]
    fn a_direct_dependency_resolved_anew_reaches_its_importer() {
        let head = LOCK
            .replace("        version: 3.0.1", "        version: 3.0.2")
            .replace(
                "  is-odd@3.0.1:\n    resolution",
                "  is-odd@3.0.2:\n    resolution",
            )
            .replace(
                "  is-odd@3.0.1:\n    dependencies",
                "  is-odd@3.0.2:\n    dependencies",
            );
        assert_eq!(
            reach(LOCK, &head),
            BTreeMap::from([reached("packages/app", &["is-odd"])])
        );
    }

    #[test]
    fn a_linked_member_and_an_unchanged_lock_reach_nothing() {
        let head = LOCK.replace("specifier: workspace:^", "specifier: workspace:~");
        assert_eq!(reach(LOCK, &head), BTreeMap::new());
        assert_eq!(reach(LOCK, LOCK), BTreeMap::new());
    }

    #[test]
    fn an_alias_resolves_to_the_entry_it_names() {
        assert_eq!(
            entry_key("pad", "left-pad@1.3.0"),
            Some(String::from("left-pad@1.3.0"))
        );
        assert_eq!(
            entry_key("react-dom", "18.2.0(react@18.2.0)"),
            Some(String::from("react-dom@18.2.0(react@18.2.0)"))
        );
        assert_eq!(
            entry_key("x", "@scope/real@1.0.0"),
            Some(String::from("@scope/real@1.0.0"))
        );
        assert_eq!(entry_key("lib", "link:../lib"), None);
    }

    fn lock_linking(importer: &str, name: &str) -> String {
        format!(
            "lockfileVersion: '9.0'\n\nimporters:\n\n  packages/{importer}:\n    dependencies:\n      {name}:\n        specifier: workspace:*\n        version: link:../{name}\n"
        )
    }

    /// `(target, linker, name)` under `packages/`.
    fn links(pairs: &[(&str, &str, &str)]) -> PnpmLockLinks {
        let mut out = PnpmLockLinks::default();
        for (target, linker, name) in pairs {
            out.0
                .entry(format!("packages/{target}"))
                .or_default()
                .insert((format!("packages/{linker}"), (*name).to_owned()));
        }
        out
    }

    #[test]
    fn links_from_either_side_are_followed() {
        let base = lock_linking("cli", "lib");
        let head = lock_linking("app", "lib");
        assert_eq!(
            PnpmLockSides::parse(Some(&base), Some(&head))
                .expect("parses")
                .links(""),
            links(&[("lib", "cli", "lib"), ("lib", "app", "lib")])
        );
    }

    #[test]
    fn an_unowned_importer_reaches_the_members_linking_to_it() {
        let members = BTreeMap::from([
            (String::from("packages/cli"), "cli"),
            (String::from("packages/app"), "app"),
        ]);
        let via = |names: &[&str]| names.iter().map(|name| (*name).to_owned()).collect();
        assert_eq!(
            PnpmLockLinks::default().reaching("packages/cli", &members),
            vec![("cli", Vec::new())]
        );
        // glue and lib link to each other; cli links to glue, app to lib.
        let linked = links(&[
            ("glue", "cli", "glue"),
            ("glue", "lib", "glue"),
            ("lib", "glue", "lib"),
            ("lib", "app", "lib"),
        ]);
        assert_eq!(
            linked.reaching("packages/lib", &members),
            vec![("app", via(&["lib"])), ("cli", via(&["glue", "lib"]))]
        );
    }

    #[test]
    fn links_name_the_importer_they_reach() {
        let lock = "lockfileVersion: '9.0'\n\nimporters:\n\n  .:\n    dependencies:\n      app:\n        specifier: workspace:*\n        version: link:packages/app\n\n  ../outside:\n    optionalDependencies:\n      lib:\n        specifier: workspace:*\n        version: link:../js/packages/lib\n      other:\n        specifier: workspace:*\n        version: link:../other\n\n  packages/app:\n    dependencies:\n      lib:\n        specifier: workspace:*\n        version: link:../lib\n      is-odd:\n        specifier: ^3.0.0\n        version: 3.0.1\n    devDependencies:\n      tools:\n        specifier: workspace:*\n        version: link:../tools\n";
        let pair = |name: &str, key: &str| (name.to_owned(), key.to_owned());
        assert_eq!(
            importer_links(&parse(Some(lock)).expect("parses"), "js"),
            BTreeMap::from([
                (
                    String::from("."),
                    BTreeSet::from([pair("app", "packages/app")])
                ),
                (
                    String::from("../outside"),
                    BTreeSet::from([pair("lib", "packages/lib"), pair("other", "../other")])
                ),
                (
                    String::from("packages/app"),
                    BTreeSet::from([pair("lib", "packages/lib")])
                ),
            ])
        );
        assert_eq!(linked_key("", "packages/app", "../.."), ".");
    }

    #[test]
    fn an_unmeasured_side_is_named() {
        let unmeasured = "lockfileVersion: '6.0'\n";
        for (base, head, named) in [
            (LOCK, unmeasured, "head"),
            (unmeasured, LOCK, "base"),
            (unmeasured, unmeasured, "base"),
        ] {
            let Err((side, _)) = PnpmLockSides::parse(Some(base), Some(head)) else {
                panic!("{named}: parsed");
            };
            assert_eq!(side, named);
        }
    }
}
