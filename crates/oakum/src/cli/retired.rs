//! Tags of packages the workspace no longer has. A removed package's tags are
//! history; a renamed package's tags are history its new name has not taken
//! over yet (okm-16ak).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use oakum::plan::{Ecosystem, Package, PackageId, PackageManager, Workspace};
use oakum::state::RetiredPackage;
use oakum::tags::{absent_package_tag, prefixed_package};
use semver::Version;

use super::fs::{read_regular, walked_fault, Absolute, Found, LinkFault};
use super::git::{Commit, Git, Op};
use super::tags::CommitTags;
use super::CliError;

/// `groups` without the tags of retired packages, so every reader attributes
/// what is left exactly as before. `tag_managed` names the packages oakum tags:
/// only one of those can have taken over a removed package's tags.
///
/// # Errors
///
/// `unverified` when a tag's commit cannot be read, when the manifest of a
/// package that could be a rename is a symlink or does not parse there, or when
/// an absent name was renamed in place to a tagged package with no tags of its
/// own: that package's history would otherwise read as never released.
pub(super) fn without_retired(
    git: &Git,
    workspace: &Workspace,
    tag_managed: &BTreeSet<PackageId>,
    groups: Vec<CommitTags>,
) -> Result<Retirement, CliError> {
    let Retired {
        tags,
        packages,
        lost,
    } = retired_tags(git, workspace, tag_managed, &groups)?;
    let groups = if tags.is_empty() {
        groups
    } else {
        groups
            .into_iter()
            .filter_map(|group| group.without(&tags))
            .collect()
    };
    Ok(Retirement {
        groups,
        packages,
        lost,
    })
}

/// The tags left to attribute, and the packages whose tags were set aside.
#[derive(Debug)]
pub(super) struct Retirement {
    pub(super) groups: Vec<CommitTags>,
    pub(super) packages: Vec<RetiredPackage>,
    /// Absent packages whose manifest is now a link to nowhere, as `check`
    /// refuses them: tags set aside, but not listed as retired.
    pub(super) lost: Vec<String>,
}

/// Each absent name's tags with the version each states, and the commit of its
/// highest version.
struct Absent<'a> {
    newest: Version,
    commit: &'a str,
    tag: &'a str,
    tags: Vec<(&'a str, Version)>,
}

/// The tags set aside, and what [`Retirement`] says of their packages.
#[derive(Default)]
struct Retired {
    tags: BTreeSet<String>,
    packages: Vec<RetiredPackage>,
    lost: Vec<String>,
}

fn retired_tags(
    git: &Git,
    workspace: &Workspace,
    tag_managed: &BTreeSet<PackageId>,
    groups: &[CommitTags],
) -> Result<Retired, CliError> {
    let absent = absent_names(groups, workspace);
    if absent.is_empty() {
        return Ok(Retired::default());
    }
    let tagged: BTreeSet<PackageId> = groups
        .iter()
        .flat_map(CommitTags::tags)
        .filter_map(|tag| prefixed_package(tag, workspace))
        .collect();
    let heirs: Vec<&Package> = workspace
        .packages()
        .filter(|package| tag_managed.contains(package.id()) && !tagged.contains(package.id()))
        .collect();
    let mut retired = BTreeMap::new();
    let mut packages = Vec::new();
    let mut lost_manifests = Vec::new();
    for (name, found) in absent {
        let commit = Commit::from_tag_listing(found.commit)?;
        if let Some(heir) = renamed_to(git, &heirs, &name, &commit)? {
            let retag = found.tag.replacen(name.as_str(), heir, 1);
            return Err(CliError::unverified(format!(
                "unverified: tag `{}` names `{name}`, which this workspace no longer has; `{heir}` now sits where `{name}` was declared and has no tags of its own, so its history would read as never released. Tag its last release under its new name: `git tag {retag} {}`",
                found.tag,
                commit.as_str(),
            )));
        }
        if let Some(declared) = declared(git, &name, &commit)? {
            match lost(git, &name, &declared.manifests, found.tag) {
                Some(lost) => lost_manifests.push(lost),
                None => packages.push(RetiredPackage::new(
                    PackageId::new(declared.ecosystem, &name),
                    found.newest,
                    found.tag.to_owned(),
                )),
            }
            retired.extend(
                found
                    .tags
                    .into_iter()
                    .map(|(tag, version)| (tag.to_owned(), version)),
            );
        }
    }
    RetiredPackage::canonical(&mut packages);
    Ok(Retired {
        tags: refusing_bare_twins(groups, retired)?,
        packages,
        lost: lost_manifests,
    })
}

/// Tags naming no workspace package, by name, each with its highest version's
/// tag and commit. Groups arrive in commit-hash order, so the highest is
/// chosen by version, never by position.
fn absent_names<'a>(
    groups: &'a [CommitTags],
    workspace: &Workspace,
) -> BTreeMap<String, Absent<'a>> {
    let mut absent: BTreeMap<String, Absent<'a>> = BTreeMap::new();
    for group in groups {
        for tag in group.tags() {
            let Some((name, version)) = absent_package_tag(tag, workspace) else {
                continue;
            };
            let entry = absent.entry(name).or_insert_with(|| Absent {
                newest: version.clone(),
                commit: group.commit(),
                tag,
                tags: Vec::new(),
            });
            if version > entry.newest {
                entry.newest = version.clone();
                entry.commit = group.commit();
                entry.tag = tag;
            }
            entry.tags.push((tag, version));
        }
    }
    absent
}

/// The package among `heirs` whose manifest declared `name` at `commit`, in
/// the directory it occupies today.
fn renamed_to<'a>(
    git: &Git,
    heirs: &[&'a Package],
    name: &str,
    commit: &Commit,
) -> Result<Option<&'a str>, CliError> {
    for heir in heirs {
        let path = heir.manifest_path();
        let entries = git.paths(Op::TreeEntry {
            commit,
            path: &path,
        })?;
        let Some(entry) = entries.first() else {
            continue;
        };
        if !entry.starts_with("100") {
            return Err(unreadable(name, &path, commit, "is not a regular file"));
        }
        let text = git.text(Op::BlobText {
            commit,
            path: &path,
        })?;
        match declared_name(heir.id().ecosystem.manifest_name(), &text) {
            Some(declared) if declared == name => return Ok(Some(&heir.id().name)),
            Some(_) => {}
            None => return Err(unreadable(name, &path, commit, "does not parse")),
        }
    }
    Ok(None)
}

/// Why a name the workspace lacks is absent.
pub(super) enum Absence {
    /// Released, and the manifest that declared it is now a link to nowhere.
    Lost(String),
    /// A pnpm project of that name with no `version`, which replaces the
    /// advice a removal or a typo would get.
    Unversioned(String),
    /// Released and gone: its tags are history. A guess rides the advice,
    /// since it can be wrong.
    Removed(Option<String>),
    /// No reachable tag in a shape oakum parses records it, with a guess.
    Untagged(Option<String>),
}

/// What is known of `name` outranks a guess: a pnpm project with no
/// `version`, then a released manifest now a link to nowhere, then
/// [`guessed_member`].
///
/// # Errors
///
/// A tag's commit or a manifest at it that cannot be read.
pub(super) fn absence(
    git: &Git,
    workspace: &Workspace,
    groups: &[CommitTags],
    name: &str,
) -> Result<Absence, CliError> {
    if let Some(seen) = unversioned(workspace, name) {
        return Ok(Absence::Unversioned(seen));
    }
    let guess = || guessed_member(git, workspace, name);
    let Some(found) = absent_names(groups, workspace).remove(name) else {
        return Ok(Absence::Untagged(guess()));
    };
    let commit = Commit::from_tag_listing(found.commit)?;
    Ok(
        match declared(git, name, &commit)?
            .and_then(|declared| lost(git, name, &declared.manifests, found.tag))
        {
            Some(lost) => Absence::Lost(lost),
            None => Absence::Removed(guess()),
        },
    )
}

/// What oakum can see of `name` that is not a package, as [`absence`] ranks
/// it, for a commit scope that names it.
pub(super) fn unlisted_member(git: &Git, workspace: &Workspace, name: &str) -> Option<String> {
    unversioned(workspace, name).or_else(|| guessed_member(git, workspace, name))
}

/// pnpm before 12 names a `package.yaml` project, which oakum then sees
/// as one with no `version`; its fix is the conversion, not a version.
pub(super) fn unversioned(workspace: &Workspace, name: &str) -> Option<String> {
    let dir = workspace.pass_through_dir(&PackageId::new(Ecosystem::Npm, name))?;
    let unread = workspace
        .unread_manifests()
        .iter()
        .find(|unread| unread.rsplit_once('/').map_or("", |(at, _)| at) == dir);
    Some(match unread {
        Some(unread) => format!(
            "pnpm lists `{name}` from `{unread}`, a manifest oakum does not read; a `package.json` in its place, with the same name and dependencies and a `version`, lets oakum version it"
        ),
        None => format!(
            "pnpm lists `{name}` with no `version`, so oakum does not version it; give its `package.json` a `version`"
        ),
    })
}

/// In a directory named for `name` beside the other pnpm projects, a
/// manifest that links to nothing or one oakum does not read. Only the
/// directory's name ties it to `name`, so the hint reads as a guess.
fn guessed_member(git: &Git, workspace: &Workspace, name: &str) -> Option<String> {
    let root = workspace.lock(PackageManager::Pnpm)?.dir();
    git.tree_dir()?;
    let leaf = name.rsplit('/').next()?;
    let parents: BTreeSet<&str> = workspace
        .pnpm_projects()
        .iter()
        .filter(|project| project.as_str() != root)
        .map(|project| project.rsplit_once('/').map_or("", |(parent, _)| parent))
        .collect();
    parents.into_iter().find_map(|parent| {
        let member = if parent.is_empty() {
            leaf.to_owned()
        } else {
            format!("{parent}/{leaf}")
        };
        let manifest = Path::new(&member).join(PackageManager::Pnpm.manifest_name());
        if let Some(fault) = dangling_manifest(git, &manifest) {
            return Some(format!(
                "{fault}; if `{name}` lives there, point the link at its manifest"
            ));
        }
        workspace
            .unread_manifests()
            .iter()
            .find(|unread| unread.rsplit_once('/').map(|(at, _)| at) == Some(member.as_str()))
            .map(|unread| {
                format!("`{unread}` is a manifest oakum does not read; if it declares `{name}`, a `package.json` in its place lets oakum see it")
            })
    })
}

/// `manifest` in the working tree as a link to nothing, as pnpm reads it: the
/// chain named hop by hop, and an absolute link into the repository followed.
fn dangling_manifest(git: &Git, manifest: &Path) -> Option<LinkFault> {
    let (dir, repo) = git.tree()?;
    if let Ok(Found::Broken(fault @ LinkFault::Dangling { .. })) = read_regular(dir, manifest) {
        return Some(fault);
    }
    let repo = std::fs::canonicalize(repo).ok()?;
    walked_fault(dir, manifest, Absolute::FollowedInside(&repo))
        .filter(|fault| matches!(fault, LinkFault::Dangling { .. }))
}

/// The first of `manifests` the working tree has as a link to nowhere.
fn lost(git: &Git, name: &str, manifests: &[String], tag: &str) -> Option<String> {
    let fault = manifests
        .iter()
        .find_map(|manifest| dangling_manifest(git, Path::new(manifest)))?;
    Some(format!(
        "{fault}, so `{name}`, last released as `{tag}`, would read as removed from the workspace; point the link at its manifest, or remove the link if `{name}` is gone"
    ))
}

/// The ecosystem and path of a manifest at `commit` that declared `name`, if
/// any. A tag no manifest explains is not a removed package's, so the leftover
/// look keeps it.
fn declared(git: &Git, name: &str, commit: &Commit) -> Result<Option<Declared>, CliError> {
    let Some(hits) = git.matched_paths(Op::ManifestsNaming { commit, name })? else {
        return Ok(None);
    };
    let prefix = format!("{}:", commit.as_str());
    let mut declared: Option<Declared> = None;
    for hit in &hits {
        let path = hit.strip_prefix(&prefix).unwrap_or(hit);
        let file = path.rsplit_once('/').map_or(path, |(_, file)| file);
        let Some(ecosystem) = [Ecosystem::Npm, Ecosystem::Cargo]
            .into_iter()
            .find(|ecosystem| ecosystem.manifest_name() == file)
        else {
            continue;
        };
        let text = git.text(Op::BlobText { commit, path })?;
        if declared_name(file, &text).as_deref() == Some(name) {
            declared
                .get_or_insert(Declared {
                    ecosystem,
                    manifests: Vec::new(),
                })
                .manifests
                .push(path.to_owned());
        }
    }
    Ok(declared)
}

/// The first declaring manifest's ecosystem, and every manifest that declared
/// the name: an example or fixture may declare it beside the member.
struct Declared {
    ecosystem: Ecosystem,
    manifests: Vec<String>,
}

fn unreadable(name: &str, path: &str, commit: &Commit, why: &str) -> CliError {
    CliError::unverified(format!(
        "unverified: `{path}` {why} at {}, where tags for `{name}`, a package this workspace no longer has, were cut; oakum cannot tell whether `{name}` was renamed",
        commit.as_str()
    ))
}

/// The `name` a manifest declares, or `None` when it does not parse.
fn declared_name(file: &str, text: &str) -> Option<String> {
    let name = if file == "package.json" {
        serde_json::from_str::<serde_json::Value>(text)
            .ok()?
            .get("name")
            .and_then(|n| n.as_str())
            .map(str::to_owned)
    } else {
        toml::from_str::<toml::Table>(text)
            .ok()?
            .get("package")
            .and_then(|package| package.get("name"))
            .and_then(|n| n.as_str())
            .map(str::to_owned)
    };
    Some(name.unwrap_or_default())
}

/// The retired tag names, unless a bare `v<version>` tag shares a commit with a
/// retired tag of that version. Either package could own it, and nothing left
/// in the repository says which; read alone it would credit whichever package
/// remains. Each retired tag's version is the one its name was matched with:
/// reparsing `gone-v1.0.0-v0.9.0` reads `1.0.0-v0.9.0`.
fn refusing_bare_twins(
    groups: &[CommitTags],
    retired: BTreeMap<String, Version>,
) -> Result<BTreeSet<String>, CliError> {
    for group in groups {
        for gone in group.tags() {
            let Some(version) = retired.get(gone) else {
                continue;
            };
            let twin = group.tags().iter().find(|tag| {
                tag.strip_prefix('v')
                    .and_then(|rest| Version::parse(rest).ok())
                    .is_some_and(|bare| bare == *version)
            });
            if let Some(twin) = twin {
                return Err(CliError::unverified(format!(
                    "unverified: tag `{twin}` shares a commit with `{gone}`, a release of a package this workspace no longer has, so oakum cannot tell which package `{twin}` released. If it released that package, delete `{twin}`: `{gone}` keeps the release. If it released another package, tag that commit under the package's name, then delete `{twin}`"
                )));
            }
        }
    }
    Ok(retired.into_keys().collect())
}

#[cfg(test)]
mod tests {
    use super::{absent_names, declared_name, refusing_bare_twins, unversioned, CommitTags};
    use oakum::plan::PassThrough;
    use std::collections::BTreeMap;

    /// pnpm 11 names a `package.yaml` project; pnpm 12, which the
    /// integration tests run, lists it with no name, so only this reaches it.
    #[test]
    fn a_named_project_oakum_cannot_read_is_told_to_convert_not_to_version() {
        let npm = |name: &str| PackageId::new(Ecosystem::Npm, name);
        let glue = |unread: Vec<String>| {
            Workspace::new([Package::new(
                npm("cli"),
                Version::new(1, 0, 0),
                ResolvesDependenciesAt::Install,
                true,
                vec![],
            )])
            .expect("workspace")
            .with_pass_through(vec![PassThrough {
                id: npm("glue"),
                dir: "packages/glue".into(),
                takes: vec![],
                taken_by: vec![],
            }])
            .expect("pass-through")
            .with_unread_manifests(unread)
        };
        let yaml =
            unversioned(&glue(vec!["packages/glue/package.yaml".into()]), "glue").expect("seen");
        assert!(
            yaml.contains("from `packages/glue/package.yaml`, a manifest oakum does not read")
                && yaml.contains("with the same name and dependencies"),
            "{yaml}"
        );
        let elsewhere =
            unversioned(&glue(vec!["packages/other/package.yaml".into()]), "glue").expect("seen");
        assert!(
            elsewhere.contains("give its `package.json` a `version`"),
            "{elsewhere}"
        );
    }

    /// `gone-v1.0.0-v0.9.0` names the npm package `gone-v1.0.0` at 0.9.0;
    /// reparsed alone it reads as version `1.0.0-v0.9.0`, which would miss
    /// the same-commit `v0.9.0`.
    #[test]
    fn a_bare_twin_is_found_by_the_version_the_retired_tag_was_matched_with() {
        let groups = [CommitTags::for_test(
            "aaaa",
            &["gone-v1.0.0-v0.9.0", "v0.9.0"],
        )];
        let retired = BTreeMap::from([("gone-v1.0.0-v0.9.0".to_owned(), Version::new(0, 9, 0))]);
        let err = refusing_bare_twins(&groups, retired).expect_err("twin");
        assert!(
            err.detail()
                .contains("tag `v0.9.0` shares a commit with `gone-v1.0.0-v0.9.0`"),
            "{}",
            err.detail()
        );
    }
    use oakum::plan::{Ecosystem, Package, PackageId, ResolvesDependenciesAt, Workspace};
    use semver::Version;

    #[test]
    fn the_newest_release_of_an_absent_name_is_chosen_in_either_order() {
        let workspace = Workspace::new(vec![Package::new(
            PackageId::new(Ecosystem::Cargo, "keep"),
            Version::new(0, 1, 0),
            ResolvesDependenciesAt::Install,
            true,
            Vec::new(),
        )])
        .expect("workspace");
        let older = CommitTags::for_test("aaaa", &["old@0.1.0"]);
        let newer = CommitTags::for_test("bbbb", &["old@0.2.0"]);
        for groups in [[older.clone(), newer.clone()], [newer, older]] {
            let absent = absent_names(&groups, &workspace);
            let old = &absent["old"];
            assert_eq!((old.commit, old.tag), ("bbbb", "old@0.2.0"));
            assert_eq!(old.tags.len(), 2);
        }
    }

    #[test]
    fn declared_name_reads_the_manifest_name_not_a_mention() {
        assert_eq!(
            declared_name("package.json", r#"{"name":"prose","version":"0.1.2"}"#).as_deref(),
            Some("prose")
        );
        assert_eq!(
            declared_name(
                "package.json",
                r#"{"name":"pr-kit","dependencies":{"prose":"0.1.2"}}"#
            )
            .as_deref(),
            Some("pr-kit")
        );
        assert_eq!(
            declared_name(
                "Cargo.toml",
                "[package]\nname = \"old-crate\"\nversion = \"1.0.0\"\n"
            )
            .as_deref(),
            Some("old-crate")
        );
        assert_eq!(
            declared_name("Cargo.toml", "[workspace]\nmembers = [\"old-crate\"]\n").as_deref(),
            Some("")
        );
        assert_eq!(declared_name("package.json", "{ not json"), None);
    }
}
