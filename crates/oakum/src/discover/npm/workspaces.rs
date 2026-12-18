//! The member directories a `package.json` `workspaces` list names, found by
//! walking below the workspace root.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::Value;

use super::globs::{Dialect, Glob, Segment, Spelling, Workspaces};
use crate::discover::DiscoverError;

/// A `workspaces` field: a list, or `{ packages }` with `nohoist` ignored;
/// `None` when the manifest has none.
fn workspaces_field(manifest: &Value, path: &Path) -> Result<Option<Vec<String>>, DiscoverError> {
    let field = |message: &str| DiscoverError::WorkspacesField {
        path: path.to_path_buf(),
        message: message.to_owned(),
    };
    let list = match manifest.get("workspaces") {
        None => return Ok(None),
        Some(Value::Object(object)) => match object.get("packages") {
            None => return Ok(Some(Vec::new())),
            Some(packages) => packages,
        },
        Some(list) => list,
    };
    let Value::Array(entries) = list else {
        return Err(field("expected a list of globs, or { packages: [...] }"));
    };
    entries
        .iter()
        .map(|entry| {
            entry
                .as_str()
                .map(str::to_owned)
                .ok_or_else(|| field("every entry must be a string"))
        })
        .collect::<Result<_, _>>()
        .map(Some)
}

/// Each directory below `root` that `entries` list and that holds a
/// `package.json`, sorted. npm names a linked member by its real path, Yarn
/// by the link's path, and Yarn Berry also follows a member's own
/// `workspaces`. `follow` judges every link the walk would take, before it is
/// taken.
///
/// # Errors
///
/// A glob oakum does not match, a link `follow` refuses or that leads back
/// into a directory the walk is already below, a `package.json` that is not a
/// file, or [`DiscoverError::Unread`] where the walk could not look.
pub fn workspace_members<E: From<DiscoverError>>(
    root: &Path,
    entries: &[String],
    dialect: Dialect,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Vec<PathBuf>, E> {
    let root = canonical(root)?;
    let mut members = Vec::new();
    // Each pending workspace carries the real directories of the workspaces
    // whose `workspaces` led to it, its own last.
    let mut pending = vec![(root.clone(), entries.to_vec(), vec![root])];
    while let Some((root, entries, roots)) = pending.pop() {
        let workspaces = Workspaces::parse(&entries, dialect)?;
        // Every pattern is walked, its links judged, before any member's own
        // manifest is read.
        let mut found = Vec::new();
        for glob in workspaces.includes() {
            found.extend(expand(&root, glob, &workspaces, follow)?);
        }
        for member in found {
            if workspaces.rules().nested {
                if let Some(nested) = manifest_workspaces(&member)? {
                    let real = canonical(&member)?;
                    if roots.iter().any(|dir| dir.starts_with(&real)) {
                        return Err(DiscoverError::WorkspacesLinkLoop { link: member }.into());
                    }
                    let mut roots = roots.clone();
                    roots.push(real);
                    pending.push((member.clone(), nested, roots));
                }
            }
            members.push(member);
        }
    }
    members.sort();
    members.dedup();
    Ok(members)
}

/// The root's own `workspaces` list, for [`workspace_members`].
///
/// # Errors
///
/// The manifest does not read or parse, or its field is malformed.
pub fn root_workspaces(root: &Path) -> Result<Option<Vec<String>>, DiscoverError> {
    manifest_workspaces(root)
}

/// The `workspaces` list of the `package.json` in `dir`.
fn manifest_workspaces(dir: &Path) -> Result<Option<Vec<String>>, DiscoverError> {
    let manifest = dir.join("package.json");
    let bytes = fs::read(&manifest).map_err(|source| DiscoverError::Unread {
        path: manifest.clone(),
        source,
    })?;
    let value: Value =
        serde_json::from_slice(&bytes).map_err(|err| DiscoverError::InvalidMetadata {
            message: format!("{}: {err}", manifest.display()),
        })?;
    workspaces_field(&value, &manifest)
}

fn canonical(path: &Path) -> Result<PathBuf, DiscoverError> {
    fs::canonicalize(path).map_err(|source| DiscoverError::Unread {
        path: path.to_path_buf(),
        source,
    })
}

/// One directory a pattern's walk has reached, the segment it matches next,
/// and (where `**` goes through links) the real directories the walk entered
/// to reach it.
struct Reached {
    dir: PathBuf,
    names: Vec<String>,
    at: usize,
    chain: Vec<PathBuf>,
}

/// One pattern expanded as the manager's glob library expands it; a name or
/// `*` segment goes through a directory link for every manager, and where `**`
/// does not carry on through one, the rest of the pattern matches inside it.
fn expand<E: From<DiscoverError>>(
    root: &Path,
    glob: &Glob,
    workspaces: &Workspaces,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<Vec<PathBuf>, E> {
    let rules = workspaces.rules();
    let segments = glob.segments();
    let mut found = Vec::new();
    let mut pending = vec![Reached {
        dir: root.to_path_buf(),
        names: Vec::new(),
        at: 0,
        chain: if rules.deep_through_links {
            vec![canonical(root)?]
        } else {
            Vec::new()
        },
    }];
    while let Some(Reached {
        dir,
        names,
        at,
        chain,
    }) = pending.pop()
    {
        let Some(segment) = segments.get(at) else {
            let shown: Vec<&str> = names.iter().map(String::as_str).collect();
            if workspaces.lists_at(glob, names.len())
                && !workspaces.excludes(&shown)
                && holds_manifest(&dir, follow)?
            {
                found.push(match rules.spelling {
                    Spelling::RealPath => canonical(&dir)?,
                    Spelling::LinkPath => dir,
                });
            }
            continue;
        };
        let deep = matches!(segment, Segment::Deep);
        if deep {
            pending.push(Reached {
                dir: dir.clone(),
                names: names.clone(),
                at: at + 1,
                chain: chain.clone(),
            });
        }
        let children = match segment.literal() {
            Some(name) => vec![(dir.join(&name), name)],
            None => wildcard_children(&dir, segment)?,
        };
        for (path, name) in children {
            if rules.skips_named_node_modules && name == "node_modules" {
                continue;
            }
            let kind = match fs::symlink_metadata(&path) {
                Ok(meta) => meta.file_type(),
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                // A literal name is looked up, not listed: what failed is
                // reading the directory it sits in.
                Err(source) => {
                    return Err(DiscoverError::Unread { path: dir, source }.into());
                }
            };
            let mut next = names.clone();
            next.push(name);
            let shown: Vec<&str> = next.iter().map(String::as_str).collect();
            if workspaces.prunes(glob, &shown) {
                continue;
            }
            if kind.is_symlink() {
                follow(&path)?;
                match fs::metadata(&path) {
                    Ok(meta) if meta.is_dir() => {}
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Ok(_) => continue,
                    Err(source) => return Err(DiscoverError::Unread { path, source }.into()),
                }
            } else if !kind.is_dir() {
                continue;
            }
            let mut chain = chain.clone();
            if rules.deep_through_links {
                let real = canonical(&path)?;
                if kind.is_symlink() && deep && chain.iter().any(|dir| dir.starts_with(&real)) {
                    return Err(DiscoverError::WorkspacesLinkLoop { link: path }.into());
                }
                chain.push(real);
            }
            let at = if deep && (rules.deep_through_links || !kind.is_symlink()) {
                at
            } else {
                at + 1
            };
            pending.push(Reached {
                dir: path,
                names: next,
                at,
                chain,
            });
        }
    }
    Ok(found)
}

/// The directories and links in `dir` whose names a wildcard `segment`
/// matches, by name; `node_modules` and `.git` are never matched.
fn wildcard_children(
    dir: &Path,
    segment: &Segment,
) -> Result<Vec<(PathBuf, String)>, DiscoverError> {
    let mut entries = fs::read_dir(dir)
        .and_then(Iterator::collect::<io::Result<Vec<_>>>)
        .map_err(|source| DiscoverError::Unread {
            path: dir.to_path_buf(),
            source,
        })?;
    entries.sort_by_key(fs::DirEntry::file_name);
    let mut children = Vec::new();
    for entry in entries {
        let path = entry.path();
        let kind = entry.file_type().map_err(|source| DiscoverError::Unread {
            path: path.clone(),
            source,
        })?;
        if !kind.is_dir() && !kind.is_symlink() {
            continue;
        }
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(DiscoverError::InvalidMetadata {
                message: format!(
                    "{} is not valid UTF-8, so oakum cannot match `workspaces` against it",
                    path.display()
                ),
            });
        };
        if name != "node_modules" && name != ".git" && segment.matches_name(&name) {
            children.push((path, name));
        }
    }
    Ok(children)
}

/// Whether `dir` holds a `package.json`; one that is a link is judged first,
/// and one that links to nothing is passed over, as npm and Yarn pass it.
fn holds_manifest<E: From<DiscoverError>>(
    dir: &Path,
    follow: &mut impl FnMut(&Path) -> Result<(), E>,
) -> Result<bool, E> {
    let manifest = dir.join("package.json");
    let unread = |source| DiscoverError::Unread {
        path: manifest.clone(),
        source,
    };
    match fs::symlink_metadata(&manifest) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(source) => return Err(unread(source).into()),
        Ok(meta) if meta.is_symlink() => follow(&manifest)?,
        Ok(_) => {}
    }
    match fs::metadata(&manifest) {
        Ok(meta) if meta.is_file() => Ok(true),
        // npm and Yarn fail reading one.
        Ok(_) => Err(DiscoverError::InvalidMetadata {
            message: format!("{} is not a regular file", manifest.display()),
        }
        .into()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(source) => Err(unread(source).into()),
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::{Path, PathBuf};

    use super::{root_workspaces, workspace_members};
    use crate::discover::{Dialect, DiscoverError};
    use crate::test_fixture::Fixture;

    fn package(dir: &Path, name: &str, workspaces: Option<&str>) {
        fs::create_dir_all(dir).expect("mkdir");
        let field = workspaces.map_or_else(String::new, |list| format!(", \"workspaces\": {list}"));
        fs::write(
            dir.join("package.json"),
            format!("{{ \"name\": \"{name}\", \"version\": \"1.0.0\"{field} }}"),
        )
        .expect("manifest");
    }

    /// What each manager lists from this layout was measured on npm 11, Yarn
    /// 4.5.0 and Yarn 1.22.22.
    fn m3(label: &str) -> Fixture {
        let root = Fixture::new("npm-workspaces", label);
        package(
            &root,
            "root",
            Some(r#"["packages/*", "!packages/skip", "libs/**"]"#),
        );
        package(&root.join("packages/a"), "pa", None);
        package(&root.join("packages/skip"), "pskip", None);
        package(&root.join("packages/.hidden"), "phidden", None);
        fs::create_dir_all(root.join("packages/empty")).expect("mkdir");
        package(&root.join("packages/inner"), "pinner", Some(r#"["sub/*"]"#));
        package(&root.join("packages/inner/sub/s"), "pinnersub", None);
        package(&root.join("libs/x"), "lx", None);
        package(&root.join("libs/deep/y"), "ldeepy", None);
        package(&root.join("libs/node_modules/z"), "lnmz", None);
        package(&root.join("libs/test/t"), "ltestt", None);
        package(&root.join("libs/build/g"), "lbuildg", None);
        fs::write(root.join(".gitignore"), "libs/build/\n").expect("gitignore");
        package(&root.join("elsewhere/linked"), "plinked", None);
        package(&root.join("other/deep/q"), "pq", None);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../elsewhere/linked", root.join("packages/link"))
                .expect("link");
            std::os::unix::fs::symlink("../other", root.join("libs/viaLink")).expect("link");
        }
        root
    }

    fn members(root: &Path, dialect: Dialect) -> Result<Vec<String>, DiscoverError> {
        let entries = root_workspaces(root)?.expect("a workspaces field");
        let real = fs::canonicalize(root).expect("canonical");
        let found = workspace_members(root, &entries, dialect, &mut |_: &Path| {
            Ok::<(), DiscoverError>(())
        })?;
        Ok(found
            .iter()
            .map(|path| {
                path.strip_prefix(&real)
                    .expect("below the root")
                    .to_string_lossy()
                    .replace('\\', "/")
            })
            .collect())
    }

    #[test]
    fn each_manager_lists_what_it_was_measured_listing() {
        let root = m3("matrix");
        let common = [
            "libs/build/g",
            "libs/deep/y",
            "libs/test/t",
            "libs/x",
            "packages/a",
            "packages/inner",
        ];
        let with = |extra: &[&str]| {
            let mut all: Vec<String> = common
                .iter()
                .chain(extra)
                .map(|s| (*s).to_owned())
                .collect();
            all.sort();
            all
        };
        let (npm, berry, classic) = if cfg!(unix) {
            (
                with(&["elsewhere/linked"]),
                with(&[
                    "libs/viaLink/deep/q",
                    "packages/inner/sub/s",
                    "packages/link",
                ]),
                with(&["packages/link", "packages/skip"]),
            )
        } else {
            (
                with(&[]),
                with(&["packages/inner/sub/s"]),
                with(&["packages/skip"]),
            )
        };
        assert_eq!(members(&root, Dialect::Npm).expect("npm"), npm);
        assert_eq!(members(&root, Dialect::YarnBerry).expect("berry"), berry);
        assert_eq!(
            members(&root, Dialect::YarnClassic).expect("classic"),
            classic
        );
    }

    #[cfg(unix)]
    #[test]
    fn every_link_the_walk_takes_is_judged_first_and_a_refusal_stops_it() {
        let root = m3("judged");
        let entries = root_workspaces(&root).expect("reads").expect("field");
        fs::remove_file(root.join("packages/a/package.json")).expect("unlink");
        std::os::unix::fs::symlink("../skip/package.json", root.join("packages/a/package.json"))
            .expect("manifest link");
        for (dialect, judged) in [
            (
                Dialect::Npm,
                vec!["libs/viaLink", "packages/a/package.json", "packages/link"],
            ),
            (
                Dialect::YarnBerry,
                vec!["libs/viaLink", "packages/a/package.json", "packages/link"],
            ),
            (
                Dialect::YarnClassic,
                vec!["libs/viaLink", "packages/a/package.json", "packages/link"],
            ),
        ] {
            let mut seen: Vec<PathBuf> = Vec::new();
            workspace_members(&root, &entries, dialect, &mut |link: &Path| {
                seen.push(link.to_path_buf());
                Ok::<(), DiscoverError>(())
            })
            .expect("walks");
            let real = fs::canonicalize(&*root).expect("canonical");
            let mut seen: Vec<String> = seen
                .iter()
                .map(|link| {
                    link.strip_prefix(&real)
                        .expect("below")
                        .to_string_lossy()
                        .into_owned()
                })
                .collect();
            seen.sort();
            assert_eq!(seen, judged, "{dialect:?}");
            for refuse in &judged {
                let refused = workspace_members(&root, &entries, dialect, &mut |link: &Path| {
                    if link.ends_with(refuse) {
                        Err(DiscoverError::WorkspacesLinkLoop {
                            link: link.to_path_buf(),
                        })
                    } else {
                        Ok(())
                    }
                });
                assert!(refused.is_err(), "{dialect:?} {refuse}");
            }
        }
    }

    /// Unrefused, each loop would end at the OS's link limit, reported as a
    /// look that did not finish.
    #[cfg(unix)]
    #[test]
    fn a_berry_walk_back_into_a_directory_it_is_below_is_refused() {
        type Build = fn(&Path);
        let cases: [(&str, Build); 2] = [
            ("nested", |root| {
                package(root, "root", Some(r#"["packages/*"]"#));
                package(&root.join("packages/a"), "pa", Some(r#"["*"]"#));
                std::os::unix::fs::symlink(".", root.join("packages/a/self")).expect("link");
            }),
            ("sideways", |root| {
                package(root, "root", Some(r#"["libs/**"]"#));
                package(&root.join("other/x"), "ox", None);
                fs::create_dir_all(root.join("libs")).expect("mkdir");
                std::os::unix::fs::symlink("../other", root.join("libs/a")).expect("link");
                std::os::unix::fs::symlink("../libs", root.join("other/back")).expect("link");
            }),
        ];
        for (label, build) in cases {
            let root = Fixture::new("npm-workspaces", label);
            build(&root);
            let err = members(&root, Dialect::YarnBerry).expect_err(label);
            assert!(
                matches!(err, DiscoverError::WorkspacesLinkLoop { .. }),
                "{label}: {err}"
            );
        }
    }

    #[test]
    fn a_package_json_that_is_not_a_file_is_refused_as_npm_and_yarn_fail() {
        let root = Fixture::new("npm-workspaces", "manifest-dir");
        package(&root, "root", Some(r#"["packages/*"]"#));
        package(&root.join("packages/a"), "pa", None);
        fs::create_dir_all(root.join("packages/b/package.json")).expect("mkdir");
        for dialect in [Dialect::Npm, Dialect::YarnBerry, Dialect::YarnClassic] {
            let err = members(&root, dialect).expect_err("a directory");
            assert!(
                matches!(&err, DiscoverError::InvalidMetadata { message }
                    if message.contains(&Path::new("packages").join("b").join("package.json").display().to_string())),
                "{dialect:?}: {err}"
            );
        }
    }

    /// Measured: Berry lists `libs/x` for `libs/**` with `libs/package.json`
    /// present, and none below an excluded `packages/c`.
    #[test]
    fn berry_lists_nothing_at_a_trailing_double_star_base_or_below_an_exclusion() {
        let root = Fixture::new("npm-workspaces", "berry-deep");
        package(
            &root,
            "root",
            Some(r#"["libs/**", "packages/**", "!packages/c"]"#),
        );
        package(&root.join("libs"), "libs", None);
        package(&root.join("libs/x"), "lx", None);
        package(&root.join("packages/a"), "pa", None);
        package(&root.join("packages/c/d"), "pcd", None);
        assert_eq!(
            members(&root, Dialect::YarnBerry).expect("berry"),
            ["libs/x", "packages/a"]
        );
        for dialect in [Dialect::Npm, Dialect::YarnClassic] {
            assert_eq!(
                members(&root, dialect).expect("lists"),
                ["libs", "libs/x", "packages/a", "packages/c/d"],
                "{dialect:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_link_back_above_itself_is_refused_where_berry_would_walk_it() {
        let root = Fixture::new("npm-workspaces", "loop");
        package(&root, "root", Some(r#"["libs/**"]"#));
        package(&root.join("libs/x"), "lx", None);
        std::os::unix::fs::symlink("..", root.join("libs/up")).expect("link");
        let err = members(&root, Dialect::YarnBerry).expect_err("loops");
        assert!(
            matches!(err, DiscoverError::WorkspacesLinkLoop { .. }),
            "{err}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_directory_the_walk_cannot_read_is_unverified_not_empty() {
        use std::os::unix::fs::PermissionsExt;
        for list in [r#"["packages/*"]"#, r#"["packages/a"]"#] {
            let root = Fixture::new("npm-workspaces", "unread");
            package(&root, "root", Some(list));
            package(&root.join("packages/a"), "pa", None);
            assert_eq!(members(&root, Dialect::Npm).expect("reads"), ["packages/a"]);
            let packages = root.join("packages");
            fs::set_permissions(&packages, fs::Permissions::from_mode(0o000)).expect("chmod");
            let readable_anyway = fs::read_dir(&packages).is_ok();
            let walked = members(&root, Dialect::Npm);
            fs::set_permissions(&packages, fs::Permissions::from_mode(0o755)).expect("chmod back");
            if readable_anyway {
                // Root reads a 0o000 directory.
                return;
            }
            let err = walked.expect_err(list);
            assert!(err.is_unverified(), "{list}: {err}");
            assert!(
                matches!(&err, DiscoverError::Unread { path, .. } if path.ends_with("packages")),
                "{list}: {err}"
            );
        }
    }

    #[test]
    fn the_workspaces_field_reads_as_a_list_or_packages_and_nothing_else() {
        let root = Fixture::new("npm-workspaces", "field");
        let read = |body: &str| {
            fs::write(root.join("package.json"), body).expect("manifest");
            root_workspaces(&root)
        };
        assert_eq!(
            read(r#"{"workspaces": ["a/*"]}"#).expect("list"),
            Some(vec!["a/*".to_owned()])
        );
        assert_eq!(
            read(r#"{"workspaces": {"packages": ["a/*"], "nohoist": ["**/x"]}}"#).expect("object"),
            Some(vec!["a/*".to_owned()])
        );
        assert_eq!(read(r#"{"name": "x"}"#).expect("none"), None);
        for bad in [
            r#"{"workspaces": "a/*"}"#,
            r#"{"workspaces": [1]}"#,
            r#"{"workspaces": {"packages": "a"}}"#,
        ] {
            assert!(
                matches!(read(bad), Err(DiscoverError::WorkspacesField { .. })),
                "{bad}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn every_pattern_is_judged_before_a_nested_manifest_is_read() {
        let root = Fixture::new("npm-workspaces", "order");
        package(&root, "root", Some(r#"["a/*", "b/*"]"#));
        fs::create_dir_all(root.join("a/x")).expect("mkdir");
        fs::write(root.join("a/x/package.json"), "{ not json").expect("manifest");
        package(&root.join("other"), "o", None);
        fs::create_dir_all(root.join("b")).expect("mkdir");
        std::os::unix::fs::symlink("../other", root.join("b/link")).expect("link");
        let entries = root_workspaces(&root).expect("reads").expect("field");
        let err = workspace_members(&root, &entries, Dialect::YarnBerry, &mut |link: &Path| {
            Err(DiscoverError::WorkspacesLinkLoop {
                link: link.to_path_buf(),
            })
        })
        .expect_err("refused");
        assert!(
            matches!(&err, DiscoverError::WorkspacesLinkLoop { link } if link.ends_with("b/link")),
            "{err}"
        );
    }

    #[test]
    fn a_manifest_that_is_not_json_is_named() {
        for body in [&b"{ not json"[..], b"{\"name\": \"\xff\"}"] {
            let root = Fixture::new("npm-workspaces", "not-json");
            package(&root, "root", Some(r#"["packages/*"]"#));
            fs::create_dir_all(root.join("packages/a")).expect("mkdir");
            fs::write(root.join("packages/a/package.json"), body).expect("manifest");
            let nested = members(&root, Dialect::YarnBerry).expect_err("nested");
            fs::write(root.join("package.json"), body).expect("manifest");
            let top = root_workspaces(&root).expect_err("root");
            for (err, manifest) in [
                (nested, Path::new("packages").join("a").join("package.json")),
                (top, PathBuf::from("package.json")),
            ] {
                assert!(
                    matches!(&err, DiscoverError::InvalidMetadata { message }
                        if message.contains(&manifest.display().to_string())),
                    "{err}"
                );
            }
        }
    }

    /// Measured on npm 11, Yarn 4.5.0 and Yarn 1.22.22; `None`
    /// where that manager was not run on the layout.
    #[cfg(unix)]
    #[test]
    fn each_pattern_expands_as_its_managers_glob_library_expands_it() {
        type Build = fn(&Path);
        type Listed = Option<&'static [&'static str]>;
        let cases: [(&str, &str, Build, Listed, Listed, Listed); 12] = [
            (
                "through-a-named-link",
                r#"["libs/viaLink/deep/*"]"#,
                |root| {
                    package(&root.join("elsewhere/deep/q"), "q", None);
                    fs::create_dir_all(root.join("libs")).expect("mkdir");
                    std::os::unix::fs::symlink("../elsewhere", root.join("libs/viaLink"))
                        .expect("link");
                },
                Some(&["elsewhere/deep/q"]),
                Some(&["libs/viaLink/deep/q"]),
                Some(&["libs/viaLink/deep/q"]),
            ),
            (
                "star-through-a-link-up",
                r#"["libs/*/y"]"#,
                |root| {
                    package(&root.join("y"), "y", None);
                    fs::create_dir_all(root.join("libs")).expect("mkdir");
                    std::os::unix::fs::symlink("..", root.join("libs/up")).expect("link");
                },
                Some(&["y"]),
                Some(&["libs/up/y"]),
                Some(&["libs/up/y"]),
            ),
            (
                "exclusion-below-another-base",
                r#"["apps/**", "apps/c/*", "!apps/c"]"#,
                |root| {
                    package(&root.join("apps/a"), "a", None);
                    package(&root.join("apps/c/d"), "d", None);
                },
                None,
                Some(&["apps/a", "apps/c/d"]),
                None,
            ),
            (
                "double-star-bases",
                r#"["**/packages/**", "libs/**/**"]"#,
                |root| {
                    package(&root.join("packages/packages"), "nested", None);
                    package(&root.join("libs/x"), "x", None);
                },
                None,
                Some(&["libs/x", "packages/packages"]),
                None,
            ),
            (
                "bare-double-star",
                r#"["**"]"#,
                |root| package(&root.join("packages/a"), "a", None),
                Some(&["packages/a"]),
                Some(&["packages/a"]),
                Some(&["packages/a"]),
            ),
            (
                "double-star-then-a-name-through-a-link",
                r#"["libs/**/kid"]"#,
                |root| {
                    package(&root.join("src/kid"), "skid", None);
                    package(&root.join("src/more/kid"), "smkid", None);
                    fs::create_dir_all(root.join("libs")).expect("mkdir");
                    std::os::unix::fs::symlink("../src", root.join("libs/link")).expect("link");
                },
                Some(&["src/kid"]),
                Some(&["libs/link/kid", "libs/link/more/kid"]),
                Some(&["libs/link/kid"]),
            ),
            (
                "a-literal-entry",
                r#"["app", "packages/*"]"#,
                |root| {
                    package(&root.join("app"), "app", None);
                    package(&root.join("packages/a"), "a", None);
                },
                None,
                Some(&["app", "packages/a"]),
                Some(&["app", "packages/a"]),
            ),
            (
                "named-node-modules",
                r#"["node_modules/*", "libs/node_modules/*", "other"]"#,
                |root| {
                    package(&root.join("node_modules/a"), "a", None);
                    package(&root.join("libs/node_modules/b"), "b", None);
                    package(&root.join("other"), "other", None);
                },
                Some(&["other"]),
                Some(&["libs/node_modules/b", "node_modules/a", "other"]),
                Some(&["libs/node_modules/b", "node_modules/a", "other"]),
            ),
            (
                "a-directory-link-to-nothing",
                r#"["packages/*"]"#,
                |root| {
                    package(&root.join("packages/a"), "a", None);
                    std::os::unix::fs::symlink("missing", root.join("packages/gone"))
                        .expect("link");
                },
                Some(&["packages/a"]),
                Some(&["packages/a"]),
                Some(&["packages/a"]),
            ),
            (
                "berry-subtree-exclusion",
                r#"["libs/**", "!libs/skip/**"]"#,
                |root| {
                    package(&root.join("libs/plain"), "plain", None);
                    fs::create_dir_all(root.join("libs/skip")).expect("mkdir");
                    std::os::unix::fs::symlink("..", root.join("libs/skip/up")).expect("link");
                },
                None,
                Some(&["libs/plain"]),
                None,
            ),
            (
                "berry-wildcard-exclusion",
                r#"["libs/**", "!libs/*"]"#,
                |root| {
                    package(&root.join("libs/x"), "x", None);
                    package(&root.join("libs/deep/y"), "y", None);
                },
                Some(&[]),
                Some(&["libs/deep/y"]),
                None,
            ),
            (
                "nested-workspace-behind-a-bounded-link",
                r#"["libs/inner/up"]"#,
                |root| {
                    package(&root.join("libs"), "libs", Some(r#"["child"]"#));
                    package(&root.join("libs/child"), "child", None);
                    fs::create_dir_all(root.join("libs/inner")).expect("mkdir");
                    std::os::unix::fs::symlink("..", root.join("libs/inner/up")).expect("link");
                },
                None,
                Some(&["libs/inner/up", "libs/inner/up/child"]),
                None,
            ),
        ];
        for (label, list, build, npm, berry, classic) in cases {
            let root = Fixture::new("npm-workspaces", label);
            package(&root, "root", Some(list));
            build(&root);
            for (dialect, want) in [
                (Dialect::Npm, npm),
                (Dialect::YarnBerry, berry),
                (Dialect::YarnClassic, classic),
            ] {
                if let Some(want) = want {
                    assert_eq!(
                        members(&root, dialect).expect(label),
                        want,
                        "{label} {dialect:?}"
                    );
                }
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn a_package_json_link_to_nothing_is_passed_over_as_npm_and_yarn_pass_it() {
        let root = Fixture::new("npm-workspaces", "dangling-manifest");
        package(&root, "root", Some(r#"["packages/*"]"#));
        package(&root.join("packages/a"), "pa", None);
        fs::create_dir_all(root.join("packages/b")).expect("mkdir");
        std::os::unix::fs::symlink("missing.json", root.join("packages/b/package.json"))
            .expect("link");
        for dialect in [Dialect::Npm, Dialect::YarnBerry, Dialect::YarnClassic] {
            assert_eq!(
                members(&root, dialect).expect("lists"),
                ["packages/a"],
                "{dialect:?}"
            );
        }
    }
}
