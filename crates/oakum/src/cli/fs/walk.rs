//! A path resolved inside the repository as the kernel walks it, one link at
//! a time, so the link a read stopped at is the one named.

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};

use cap_std::fs::Dir;

use super::{
    repo_path_display, stopped_at_a_link, Absolute, LinkFault, UnfollowedLink, MOST_LINKS,
};

/// Why [`walk`] stopped.
pub(super) enum Stop {
    Fault(LinkFault),
    /// The path names nothing, or its own text leaves the repository.
    Refused(String),
    Unverified(String),
}

fn stop_at(link: UnfollowedLink) -> Stop {
    Stop::Fault(LinkFault::Unfollowed(link))
}

/// `link`, whose `target` names nothing, as a walk stops at it.
fn stop_dangling(link: &Path, target: &Path) -> Stop {
    Stop::Fault(LinkFault::Dangling {
        link: link.to_path_buf(),
        hops: vec![target.to_path_buf()],
    })
}

/// `path` resolved inside `dir` as the kernel walks it: each link's target
/// replaces the link, and a `..` steps back from where the walk stands.
pub(super) fn walk(dir: &Dir, path: &Path, absolute: Absolute<'_>) -> Result<PathBuf, Stop> {
    let mut pending = relative_components(path, None).ok_or_else(|| outside_repository(path))?;
    let mut resolved = PathBuf::new();
    let mut followed = 0;
    let mut last_link: Option<(PathBuf, PathBuf)> = None;
    // The last link whose target landed above the link itself: the one a
    // written `..` past the root climbs out through.
    let mut lowered_by: Option<(PathBuf, PathBuf)> = None;
    while let Some(component) = pending.pop_front() {
        match component {
            PendingComponent::Here(origin) => {
                #[cfg(unix)]
                require_directory(dir, &resolved)
                    .map_err(|err| names_nothing(path, origin.as_ref(), &err))?;
                #[cfg(not(unix))]
                let _ = origin;
            }
            PendingComponent::Parent(origin) => {
                // With no link followed, text that leaves is the caller's to
                // fix, whatever stops the walk on the way out.
                #[cfg(unix)]
                require_directory(dir, &resolved).map_err(|err| {
                    if last_link.is_none() && written_to_leave(path) {
                        outside_repository(path)
                    } else {
                        names_nothing(path, origin.as_ref(), &err)
                    }
                })?;
                if !resolved.pop() {
                    return Err(match (origin, lowered_by.or(last_link)) {
                        (Some((link, target)), _) => {
                            stop_at(UnfollowedLink::Leaves { link, target })
                        }
                        (None, Some((link, target))) if !written_to_leave(path) => {
                            stop_at(UnfollowedLink::Through {
                                path: path.to_path_buf(),
                                link,
                                target,
                            })
                        }
                        _ => outside_repository(path),
                    });
                }
            }
            PendingComponent::Normal(component, origin) => {
                let candidate = resolved.join(&component);
                let metadata = dir.symlink_metadata(&candidate).map_err(|err| {
                    if last_link.is_none() && written_to_leave(path) {
                        outside_repository(path)
                    } else {
                        names_nothing(path, origin.as_ref(), &err)
                    }
                })?;
                if !metadata.file_type().is_symlink() {
                    resolved.push(component);
                    continue;
                }
                followed += 1;
                if followed > MOST_LINKS {
                    return Err(stop_at(UnfollowedLink::Loop { link: candidate }));
                }
                let target =
                    read_link(dir, &candidate, absolute).map_err(|err| unresolved(path, &err))?;
                last_link = Some((candidate.clone(), target.clone()));
                let leaves = || {
                    stop_at(UnfollowedLink::Leaves {
                        link: candidate.clone(),
                        target: target.clone(),
                    })
                };
                let link_depth = resolved.components().count() + 1;
                let (within, landing) = if target.is_absolute() {
                    let Absolute::FollowedInside(repo_path) = absolute else {
                        return Err(stop_at(UnfollowedLink::Absolute {
                            link: candidate,
                            target,
                        }));
                    };
                    resolved.clear();
                    let within = within_repository(repo_path, &candidate, &target, path)?;
                    let landing = written_depth(&within, 0);
                    (within, landing)
                } else {
                    (target.clone(), written_depth(&target, link_depth - 1))
                };
                let origin = (candidate.clone(), target.clone());
                if landing < Some(link_depth) {
                    lowered_by = Some(origin.clone());
                }
                let mut target_components =
                    relative_components(&within, Some(&origin)).ok_or_else(leaves)?;
                while let Some(target_component) = target_components.pop_back() {
                    pending.push_front(target_component);
                }
            }
        }
    }
    if resolved.as_os_str().is_empty() {
        Ok(PathBuf::from("."))
    } else {
        Ok(resolved)
    }
}

/// Where `link`'s absolute `target` lands inside the repository, found by
/// resolving only the leading directories that reach it, so every link
/// inside is still walked one at a time.
fn within_repository(
    repo_path: &Path,
    link: &Path,
    target: &Path,
    path: &Path,
) -> Result<PathBuf, Stop> {
    let components: Vec<Component> = target.components().collect();
    for depth in 1..=components.len() {
        let ancestor: PathBuf = components[..depth].iter().collect();
        // A bare drive is that drive's working directory, not its root.
        if !ancestor.is_absolute() {
            continue;
        }
        // `realpath` drops a `..` as text; `stat` makes the kernel walk it.
        let canonical = match fs::metadata(&ancestor).and_then(|_| fs::canonicalize(&ancestor)) {
            Ok(canonical) => canonical,
            Err(err) if stopped_at_a_link(&err) => {
                return Err(stop_at(UnfollowedLink::Loop {
                    link: link.to_path_buf(),
                }));
            }
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Err(stop_dangling(link, target));
            }
            Err(err) => return Err(unresolved(path, &err)),
        };
        let Some(inside) = below_repository_root(repo_path, &canonical) else {
            continue;
        };
        let rest = &components[depth..];
        let is_link = |at: usize| {
            let prefix: PathBuf = components[..=depth + at].iter().collect();
            fs::symlink_metadata(&prefix).is_ok_and(|meta| meta.is_symlink())
        };
        if climbs_above_root(inside.components().count(), rest, is_link) {
            continue;
        }
        let within = if rest.is_empty() {
            inside
        } else {
            inside.join(rest.iter().collect::<PathBuf>())
        };
        // `Path::components` dropped the trailing separator the kernel reads.
        if !names_a_directory(target) {
            return Ok(within);
        }
        let mut text = if within.as_os_str().is_empty() {
            OsString::from(".")
        } else {
            within.into_os_string()
        };
        text.push(std::path::MAIN_SEPARATOR_STR);
        return Ok(PathBuf::from(text));
    }
    Err(stop_at(UnfollowedLink::Leaves {
        link: link.to_path_buf(),
        target: target.to_path_buf(),
    }))
}

/// Whether `rest`, read from `depth` directories below the root, climbs above
/// it with a written `..`, as `<root>/../<root's name>` does: the path is then
/// still on its way in. Past a component `is_link` reports, by its index in
/// `rest`, the walk decides, so that link is the one named.
pub(super) fn climbs_above_root(
    mut depth: usize,
    rest: &[Component],
    mut is_link: impl FnMut(usize) -> bool,
) -> bool {
    for (at, component) in rest.iter().enumerate() {
        if *component == Component::ParentDir {
            let Some(up) = depth.checked_sub(1) else {
                return true;
            };
            depth = up;
        } else {
            depth += 1;
            if is_link(at) {
                return false;
            }
        }
    }
    false
}

#[cfg(not(windows))]
fn below_repository_root(repo_path: &Path, canonical: &Path) -> Option<PathBuf> {
    canonical
        .strip_prefix(repo_path)
        .ok()
        .map(Path::to_path_buf)
}

#[cfg(windows)]
fn below_repository_root(repo_path: &Path, canonical: &Path) -> Option<PathBuf> {
    contained_windows_path(
        &normalized_windows_path(repo_path),
        &normalized_windows_path(canonical),
    )
}

/// A link's target as written; on Windows read through the repository's
/// ambient path when cap-std cannot open it.
fn read_link(dir: &Dir, candidate: &Path, absolute: Absolute<'_>) -> io::Result<PathBuf> {
    let read = dir.read_link_contents(candidate);
    #[cfg(windows)]
    let read = match (read, absolute) {
        (Err(_), Absolute::FollowedInside(repo_path)) => {
            read_symlink_via_ambient(repo_path, candidate)
        }
        (read, _) => read,
    }
    .map(|target| win32_from_nt_symlink_target(&target));
    #[cfg(not(windows))]
    let _ = absolute;
    read
}

#[cfg(unix)]
fn require_directory(dir: &Dir, resolved: &Path) -> io::Result<()> {
    if resolved.as_os_str().is_empty() {
        return Ok(());
    }
    dir.metadata(resolved.join(".")).map(drop)
}

/// A component a link's target supplied that names nothing makes that link
/// one to nothing, named with its target; any other failure is
/// [`unresolved`].
fn names_nothing(path: &Path, origin: Option<&(PathBuf, PathBuf)>, err: &io::Error) -> Stop {
    match origin {
        Some((link, target))
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            stop_dangling(link, target)
        }
        _ => unresolved(path, err),
    }
}

/// A path that names nothing is the caller's to fix; a walk that stopped for
/// any other reason is a look that did not finish (ADR-0043).
fn unresolved(path: &Path, err: &io::Error) -> Stop {
    let message = format!(
        "failed to resolve `{}` within the repository: {err}",
        repo_path_display(path)
    );
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
    ) {
        Stop::Refused(message)
    } else {
        Stop::Unverified(message)
    }
}

pub(super) enum PendingComponent {
    /// A trailing `/` or `/.`, which names a directory.
    Here(Origin),
    Parent(Origin),
    Normal(OsString, Origin),
}

/// The link, and its target, whose text supplied a component; `None` for one
/// the caller wrote.
type Origin = Option<(PathBuf, PathBuf)>;

/// How deep `path`'s text, links unread, lands from `from` directories below
/// the root; `None` when it climbs above the root.
fn written_depth(path: &Path, from: usize) -> Option<usize> {
    path.components()
        .try_fold(from, |depth, component| match component {
            Component::Normal(_) => Some(depth + 1),
            Component::CurDir => Some(depth),
            Component::ParentDir => depth.checked_sub(1),
            Component::RootDir | Component::Prefix(_) => None,
        })
}

/// Whether `path`'s own text, links unread, names a place above the root.
fn written_to_leave(path: &Path) -> bool {
    written_depth(path, 0).is_none()
}

/// `None` for a path with a root or a drive in it.
pub(super) fn relative_components(
    path: &Path,
    origin: Option<&(PathBuf, PathBuf)>,
) -> Option<VecDeque<PendingComponent>> {
    let mut components = VecDeque::new();
    for component in path.components() {
        match component {
            Component::Normal(component) => {
                components.push_back(PendingComponent::Normal(
                    component.to_owned(),
                    origin.cloned(),
                ));
            }
            Component::CurDir => {}
            Component::ParentDir => {
                components.push_back(PendingComponent::Parent(origin.cloned()));
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    // `Path::components` drops the trailing separator the kernel reads.
    if names_a_directory(path) {
        components.push_back(PendingComponent::Here(origin.cloned()));
    }
    Some(components)
}

/// Whether `path` ends in a separator or `/.`, which only a directory meets.
fn names_a_directory(path: &Path) -> bool {
    match path.as_os_str().as_encoded_bytes() {
        [.., last] if std::path::is_separator(char::from(*last)) => true,
        [.., sep, b'.'] => std::path::is_separator(char::from(*sep)),
        _ => false,
    }
}

/// cap-std's Windows `read_link` strips `\??\` and leaves `UNC\host\share`.
/// That spelling is not a Win32 UNC path, so `Path::is_absolute` is false
/// and the walk looks for a `UNC` directory. Restore the `\\` form.
#[cfg(any(windows, test))]
pub(super) fn win32_from_nt_symlink_target(target: &Path) -> PathBuf {
    let text = target.to_string_lossy().replace('/', "\\");
    let win32 = if let Some(rest) = text.strip_prefix(r"\??\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = text.strip_prefix(r"\??\") {
        rest.to_owned()
    } else if let Some(rest) = text.strip_prefix(r"UNC\") {
        format!(r"\\{rest}")
    } else {
        text
    };
    PathBuf::from(win32)
}

/// cap-std's Windows `open` of a reparse point whose target is UNC fails with
/// `NotFound` (os error 2, GHA `windows-latest`). The link is still in the
/// repository; read its text via the ambient path so we can classify it.
#[cfg(windows)]
fn read_symlink_via_ambient(repo_path: &Path, candidate: &Path) -> io::Result<PathBuf> {
    std::fs::read_link(repo_path.join(candidate)).or_else(|_| {
        std::fs::read_link(PathBuf::from(normalized_windows_path(repo_path)).join(candidate))
    })
}

#[cfg(any(windows, test))]
pub(super) fn contained_windows_path(repo: &str, target: &str) -> Option<PathBuf> {
    let prefix = target.get(..repo.len())?;
    if !prefix.eq_ignore_ascii_case(repo) {
        return None;
    }
    let remainder = target.get(repo.len()..)?;
    let repo_ends_with_separator = repo.ends_with('\\') || repo.ends_with('/');
    if !remainder.is_empty()
        && !repo_ends_with_separator
        && !remainder.starts_with('\\')
        && !remainder.starts_with('/')
    {
        return None;
    }
    Some(PathBuf::from(remainder.trim_start_matches(|character| {
        character == '\\' || character == '/'
    })))
}

/// Unix tests compile this so CI type-checks the Windows prefix strip.
#[cfg(any(windows, test))]
pub(in crate::cli) fn normalized_windows_path(path: &Path) -> String {
    let path = path.to_string_lossy().replace('/', "\\");
    let path = if let Some(rest) = path.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = path.strip_prefix(r"\\?\") {
        rest.to_owned()
    } else {
        path
    };
    loopback_admin_share(&path).unwrap_or(path)
}

/// `\\localhost\C$\foo` is the same volume as `C:\foo`. A remote host's `C$`
/// is not: that would treat another machine's drive as this one.
#[cfg(any(windows, test))]
fn loopback_admin_share(path: &str) -> Option<String> {
    let rest = path.strip_prefix(r"\\")?;
    let mut parts = rest.splitn(3, '\\');
    let host = parts.next()?;
    let share = parts.next()?;
    let tail = parts.next();
    if !(host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1") {
        return None;
    }
    let bytes = share.as_bytes();
    if share.len() != 2 || bytes.get(1) != Some(&b'$') || !bytes[0].is_ascii_alphabetic() {
        return None;
    }
    let drive = bytes[0].to_ascii_uppercase() as char;
    Some(match tail {
        Some(tail) if !tail.is_empty() => format!(r"{drive}:\{tail}"),
        _ => format!(r"{drive}:\"),
    })
}

fn outside_repository(path: &Path) -> Stop {
    Stop::Refused(format!(
        "`{}` resolves outside the repository",
        repo_path_display(path)
    ))
}
