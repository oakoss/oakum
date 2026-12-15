//! Containment-safe filesystem primitives over a repository [`Dir`].
//!
//! Identity is the held capability, not the ambient path it was opened from.
//! Subprocess callers that still need a path must go through
//! [`super::repository::Repository::ambient_path`].

use std::collections::VecDeque;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Component, Path, PathBuf};

use cap_std::fs::{Dir, File, OpenOptions};

use super::consume::{is_consume_leftover, CONSUME_CLAIM};
use super::say_out;
use super::CliError;

/// Repo-relative paths in CLI output use `/`, matching git. Replace the
/// platform separator, not a literal `\` in a Unix filename.
pub(super) fn repo_path_display(path: &Path) -> String {
    path.display()
        .to_string()
        .replace(std::path::MAIN_SEPARATOR, "/")
}

/// The mark every staging name carries (the writer below interpolates it); a
/// hard kill between `create_new` and the rename leaves one behind, and
/// nothing sweeps it, so the commands name it instead.
pub(super) const STAGING_MARK: &str = ".oakum-write.";

/// The mark a consume leaves instead: a bump file `version` set aside, or the
/// marker it holds while it writes and consumes. Its own mark because the
/// recovery differs — removing one can lose a bump the changelog lacks.
pub(super) const CONSUME_MARK: &str = ".oakum-consume.";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum StagingKind {
    Write,
    Consume,
}

/// A staging name, `.<target><mark><pid>.<nanos>.<attempt>`, split at its mark.
#[derive(Debug)]
pub(super) struct StagingName<'a> {
    pub(super) target: &'a str,
    pub(super) kind: StagingKind,
    pub(super) tail: &'a str,
}

impl StagingName<'_> {
    fn pid(&self) -> Option<u32> {
        self.tail.split('.').next()?.parse().ok()
    }
}

/// The last mark decides, because the target's own name may carry either: a
/// write's staging copy of the consume marker is a write. A mark may start at
/// the leading `.`, which leaves the target empty.
pub(super) fn parse_staging_name(name: &str) -> Option<StagingName<'_>> {
    if !name.starts_with('.') {
        return None;
    }
    let write = name
        .rfind(STAGING_MARK)
        .map(|at| (at, STAGING_MARK, StagingKind::Write));
    let consume = name
        .rfind(CONSUME_MARK)
        .map(|at| (at, CONSUME_MARK, StagingKind::Consume));
    let (at, mark, kind) = write
        .into_iter()
        .chain(consume)
        .max_by_key(|(at, ..)| *at)?;
    Some(StagingName {
        target: name.get(1..at).unwrap_or_default(),
        kind,
        tail: &name[at + mark.len()..],
    })
}

pub(super) fn is_staging_name(name: &str) -> bool {
    parse_staging_name(name).is_some()
}

/// A staging name a consume left: a set-aside bump file or the consume marker.
pub(super) fn is_consume_staging_name(name: &str) -> bool {
    parse_staging_name(name).is_some_and(|staging| staging.kind == StagingKind::Consume)
}

/// Staging files left under `sub` by an interrupted write, as `sub/name`
/// (`name` alone for `.`).
///
/// # Errors
///
/// A listing that cannot be read; a missing `sub` is an empty list.
pub(super) fn stray_staging_files(dir: &Dir, sub: &str) -> Result<Vec<String>, CliError> {
    let unread = |err: io::Error| {
        let detail = outside_repository_message(dir, Path::new(sub), &err)
            .unwrap_or_else(|| format!("failed to read `{sub}`: {err}"));
        unreadable(
            dir,
            Path::new(sub),
            "looks for unfinished writes",
            &err,
            detail,
        )
    };
    let entries = match dir.read_dir(sub) {
        Ok(entries) => entries,
        Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(err) => return Err(unread(err)),
    };
    let mut strays = Vec::new();
    for entry in entries {
        let entry = entry.map_err(unread)?;
        // The writer only ever creates regular files; a directory or symlink
        // with the name is not oakum's to speak for.
        let is_file = entry.metadata().is_ok_and(|meta| meta.is_file());
        if let Some(name) = entry.file_name().to_str() {
            if is_file && is_staging_name(name) {
                strays.push(if sub == "." {
                    name.to_owned()
                } else {
                    format!("{sub}/{name}")
                });
            }
        }
    }
    strays.sort();
    Ok(strays)
}

/// Staging files under `sub` that this process wrote. Telling someone to remove
/// a concurrent run's file is worse than staying quiet about it.
///
/// # Errors
///
/// A listing that cannot be read; a missing `sub` is an empty list.
pub(super) fn own_staging_files(
    dir: &Dir,
    sub: &str,
) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let pid = std::process::id();
    Ok(stray_staging_files(dir, sub)?
        .into_iter()
        .filter(|path| {
            parse_staging_name(path.rsplit('/').next().unwrap_or(path))
                .and_then(|staging| staging.pid())
                == Some(pid)
        })
        .collect())
}

/// The one line every command prints for a stray. An interrupted write and a
/// run still in progress leave the same file, so it states what was seen and
/// conditions the advice on no run being in progress. A consume's leftovers
/// are not removable on sight: `version` reads them to say how to recover.
pub(super) fn stray_staging_message(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    if is_consume_leftover(name) {
        format!("`{path}` is {CONSUME_CLAIM}")
    } else {
        format!("`{path}` is {STAGING_CLAIM}")
    }
}

/// The claim both wordings make, so a list entry and a standalone line cannot
/// drift into saying different things about the same file.
pub(super) const STAGING_CLAIM: &str =
    "an oakum staging file; if no oakum run is in progress, remove it";

/// Print one line per stray staging file under `.changeset/`. Runs before a
/// command decides whether it has anything else to do, so the
/// already-initialized and already-migrated paths report them too.
///
/// # Errors
///
/// A listing that cannot be read.
pub(super) fn report_stray_staging(dir: &Dir) -> Result<(), Box<dyn std::error::Error>> {
    for path in stray_staging_files(dir, ".changeset")? {
        say_out(&stray_staging_message(&path));
    }
    Ok(())
}

/// Replace `target` via a sibling temp file so rename stays on one filesystem
/// (no EXDEV across mounts). Staging uses `create_new` so a pre-existing
/// path cannot redirect the write. On collision, pick another name rather
/// than removing the entry; sweeping orphans would reintroduce that race.
///
/// The staged copy takes the replaced file's permissions; owner and inode do
/// not survive a rename, and a symlink at `target` is replaced by a regular
/// file. [`write_landing`] is the variant that follows one.
pub(super) fn write_file_via_rename(
    dir: &Dir,
    target: &Path,
    body: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    stage_and_replace(dir, target, body).map_err(|failure| failure.into_error(target).into())
}

/// [`write_file_via_rename`] through a symlink, returning the file the text
/// landed in: the file the link names gets the text, staged beside it, and
/// the link stays. Where that cannot be done safely (a link into a `.git`,
/// one that cannot be followed, or a file that refuses the new text) the link
/// is replaced by a regular file, and stderr says so. A link whose file
/// another write of the same run also names (`shared`) is replaced too: the
/// writers each render from the text they read, so following both would keep
/// only the last one's edit.
pub(super) fn write_landing(
    dir: &Dir,
    target: &Path,
    body: &str,
    shared: bool,
) -> Result<Landing, Box<dyn std::error::Error>> {
    let unfollowed = match link_target(dir, target) {
        Ok(None) => None,
        Ok(Some(resolved)) if shared => Some(Unfollowed {
            names: Some(resolved),
            why: String::from("another file this run writes names the same file"),
        }),
        // Any failure leaves the named file as it was, so replacing the link
        // instead is what a run that never followed it would have done.
        Ok(Some(resolved)) => match stage_and_replace(dir, &resolved, body) {
            Ok(()) => return Ok(Landing::plain(resolved)),
            Err(failure) => Some(Unfollowed {
                why: failure.into_error(&resolved).to_string(),
                names: Some(resolved),
            }),
        },
        Err(unfollowed) => Some(unfollowed),
    };
    // Read while the link is still there: the replace below removes it.
    let replaced_link = unfollowed.as_ref().map(|_| ReplacedLink {
        target: dir.read_link_contents(target).ok(),
    });
    if let Err(failure) = stage_and_replace(dir, target, body) {
        let err = failure.into_error(target);
        return Err(Box::new(match unfollowed {
            Some(unfollowed) => CliError::new(format!(
                "{err}, after not following it as a link: {}",
                unfollowed.why
            )),
            None => err,
        }));
    }
    if let Some(Unfollowed { names, why }) = unfollowed {
        let shown = repo_path_display(target);
        super::say_err(&match names {
            Some(names) => {
                let names = repo_path_display(&names);
                format!(
                    "note: `{shown}` is a link to `{names}` that oakum did not follow ({why}), \
                     so `{shown}` was replaced by a regular file holding the new text and \
                     `{names}` did not get it"
                )
            }
            None => format!(
                "note: `{shown}` is a link oakum did not follow ({why}), so it was replaced by \
                 a regular file holding the new text"
            ),
        });
    }
    Ok(Landing {
        at: target.to_path_buf(),
        replaced_link,
    })
}

/// Where [`write_landing`] put the text, and the link it replaced to get there.
pub(super) struct Landing {
    pub(super) at: PathBuf,
    pub(super) replaced_link: Option<ReplacedLink>,
}

impl Landing {
    pub(super) const fn plain(at: PathBuf) -> Self {
        Self {
            at,
            replaced_link: None,
        }
    }
}

/// A link replaced by a regular file. `target` is the link's text, when it
/// could be read.
pub(super) struct ReplacedLink {
    pub(super) target: Option<PathBuf>,
}

/// Why a link is not followed, and the file it names when that is known.
pub(super) struct Unfollowed {
    names: Option<PathBuf>,
    why: String,
}

/// The file a symlink at `target` names, inside the repository. `Ok(None)` for
/// anything that is not a symlink.
pub(super) fn link_target(dir: &Dir, target: &Path) -> Result<Option<PathBuf>, Unfollowed> {
    match dir.symlink_metadata(target) {
        Ok(meta) if meta.file_type().is_symlink() => {}
        _ => return Ok(None),
    }
    let resolved = dir.canonicalize(target).map_err(|err| Unfollowed {
        names: None,
        why: format!("it could not be followed: {err}"),
    })?;
    // Any `.git`, nested or differently cased (macOS folds case), is git's.
    if resolved.components().any(
        |component| matches!(component, Component::Normal(name) if name.eq_ignore_ascii_case(".git")),
    ) {
        return Err(Unfollowed {
            names: Some(resolved),
            why: String::from("it names a file inside `.git`"),
        });
    }
    Ok(Some(resolved))
}

/// The directory a followed link's staging file lands in, for the looks that
/// sweep staging leftovers; `None` when `path` is not a link oakum follows.
pub(super) fn link_staging_dir(dir: &Dir, path: &Path) -> Option<String> {
    let resolved = link_target(dir, path).ok()??;
    Some(match resolved.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => repo_path_display(parent),
        _ => String::from("."),
    })
}

/// Which step of [`stage_and_replace`] failed.
enum Failure {
    Stage(io::Error),
    Write(io::Error),
    Replace(io::Error),
}

impl Failure {
    fn into_error(self, target: &Path) -> CliError {
        let (step, err) = match self {
            Self::Stage(err) | Self::Write(err) => ("stage", err),
            Self::Replace(err) => ("replace", err),
        };
        CliError::new(format!(
            "failed to {step} `{}`: {err}",
            repo_path_display(target)
        ))
    }
}

fn stage_and_replace(dir: &Dir, target: &Path, body: &str) -> Result<(), Failure> {
    let permissions = dir.metadata(target).ok().map(|meta| meta.permissions());
    let (parent, file_name) =
        staging_parts(target).map_err(|err| Failure::Stage(io::Error::other(err.to_string())))?;
    let mut attempt: u32 = 0;
    let (tmp, mut staged) = loop {
        let candidate = staging_candidate(&parent, file_name, STAGING_MARK, attempt);
        match dir.open_with(&candidate, OpenOptions::new().create_new(true).write(true)) {
            Ok(file) => break (candidate, file),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists && attempt < 16 => {
                attempt += 1;
            }
            Err(err) => return Err(Failure::Stage(err)),
        }
    };
    staged.write_all(body.as_bytes()).map_err(|err| {
        let _ = dir.remove_file(&tmp);
        Failure::Write(err)
    })?;
    // A filesystem without modes (vfat) refuses this; the text matters more.
    if let Some(Err(err)) = permissions.map(|permissions| staged.set_permissions(permissions)) {
        super::say_err(&format!(
            "warning: `{}` was written with default permissions, since its old ones could not be kept: {err}",
            repo_path_display(target)
        ));
    }
    drop(staged);
    dir.rename(&tmp, dir, target).map_err(|err| {
        let _ = dir.remove_file(&tmp);
        Failure::Replace(err)
    })
}

/// Move `target` to a fresh staging name beside it and return that name. The
/// bytes never exist only in memory: a run killed partway leaves a file the
/// staging looks name, recoverable by renaming it back.
///
/// The name is claimed with a hard link, which fails rather than replace an
/// existing file. Where links are unsupported it falls back to a free-name
/// check and a rename, two steps the pid and nanoseconds in the name guard.
pub(super) fn stage_aside(dir: &Dir, target: &Path) -> Result<PathBuf, CliError> {
    let (parent, file_name) = staging_parts(target)?;
    for attempt in 0..16 {
        let candidate = staging_candidate(&parent, file_name, CONSUME_MARK, attempt);
        match dir.hard_link(target, dir, &candidate) {
            Ok(()) => {
                return match dir.remove_file(target) {
                    Ok(()) => Ok(candidate),
                    Err(err) => {
                        let _ = dir.remove_file(&candidate);
                        Err(stage_aside_failed(target, &err))
                    }
                };
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(_) => return stage_aside_by_rename(dir, target, &parent, file_name, attempt),
        }
    }
    Err(stage_names_taken(target))
}

fn stage_aside_by_rename(
    dir: &Dir,
    target: &Path,
    parent: &Path,
    file_name: &str,
    first: u32,
) -> Result<PathBuf, CliError> {
    for attempt in first..16 {
        let candidate = staging_candidate(parent, file_name, CONSUME_MARK, attempt);
        match dir.symlink_metadata(&candidate) {
            Ok(_) => continue,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(CliError::new(format!(
                    "failed to check staging name `{}` for `{}`: {err}",
                    repo_path_display(&candidate),
                    repo_path_display(target)
                )));
            }
        }
        return dir
            .rename(target, dir, &candidate)
            .map(|()| candidate)
            .map_err(|err| stage_aside_failed(target, &err));
    }
    Err(stage_names_taken(target))
}

fn stage_names_taken(target: &Path) -> CliError {
    CliError::new(format!(
        "failed to move `{}` aside: every staging name was taken",
        repo_path_display(target)
    ))
}

fn stage_aside_failed(target: &Path, err: &io::Error) -> CliError {
    CliError::new(format!(
        "failed to move `{}` aside: {err}",
        repo_path_display(target)
    ))
}

fn staging_parts(target: &Path) -> Result<(PathBuf, &str), CliError> {
    let file_name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| CliError::new("write target has no file name"))?;
    let parent = target.parent().map_or_default(Path::to_path_buf);
    Ok((parent, file_name))
}

/// Longest stretch of the target's name a staging name carries, so the
/// staging suffix fits a 255-byte name limit for any target that fits it.
const STAGING_NAME_KEEP: usize = 200;

pub(super) fn staging_candidate(
    parent: &Path,
    file_name: &str,
    mark: &str,
    attempt: u32,
) -> PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    let mut keep = file_name.len().min(STAGING_NAME_KEEP);
    while !file_name.is_char_boundary(keep) {
        keep -= 1;
    }
    parent.join(format!(
        ".{}{mark}{}.{nanos}.{attempt}",
        &file_name[..keep],
        std::process::id()
    ))
}

/// `create_new` so a file that appears between the check and the write is not replaced.
pub(super) fn write_file_exclusive(dir: &Dir, target: &Path, body: &str) -> io::Result<()> {
    let mut file = dir
        .open_with(target, OpenOptions::new().create_new(true).write(true))
        .map_err(|err| {
            let shown = repo_path_display(target);
            // A dangling symlink refuses `create_new` as "File exists", which
            // names neither the link nor what is wrong with it.
            let dangling = err.kind() == io::ErrorKind::AlreadyExists
                && dir
                    .symlink_metadata(target)
                    .is_ok_and(|meta| meta.file_type().is_symlink())
                && dir
                    .metadata(target)
                    .is_err_and(|err| err.kind() == io::ErrorKind::NotFound);
            let message = if dangling {
                dangling_link(target, &link_chain(dir, target))
            } else {
                format!("failed to create `{shown}`: {err}")
            };
            io::Error::new(err.kind(), message)
        })?;
    file.write_all(body.as_bytes()).map_err(|err| {
        let _ = dir.remove_file(target);
        io::Error::new(
            err.kind(),
            format!("failed to write `{}`: {err}", repo_path_display(target)),
        )
    })?;
    Ok(())
}

pub(super) fn open_read_only(dir: &Dir, path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use cap_std::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    dir.open_with(path, &options)
}

/// Where [`read_regular`] stopped; each reader words it for its own command.
pub(super) enum ReadFailure {
    Open(io::Error),
    Inspect(io::Error),
    NotRegular,
    Read(io::Error),
}

/// What [`read_regular`] found where nothing failed. A dangling symlink opens
/// as `NotFound`, as an absent file does, and the two mean opposite things:
/// one is a file that was never there, the other one oakum could not resolve.
pub(super) enum Found {
    Text(String),
    Absent,
    Broken(LinkFault),
}

impl Found {
    /// The text, with absent and a broken link alike `None`.
    pub(super) fn text(self) -> Option<String> {
        match self {
            Self::Text(text) => Some(text),
            Self::Absent | Self::Broken(_) => None,
        }
    }

    pub(super) fn broken(&self) -> Option<&LinkFault> {
        match self {
            Self::Broken(fault) => Some(fault),
            Self::Text(_) | Self::Absent => None,
        }
    }
}

/// A link a read stopped at that the repository's own content must fix: one
/// to nothing, or one oakum does not follow.
#[derive(Debug)]
pub(super) enum LinkFault {
    /// `hops` are the targets its chain of links names, as spelled.
    Dangling {
        link: PathBuf,
        hops: Vec<PathBuf>,
    },
    Unfollowed(UnfollowedLink),
}

impl std::fmt::Display for LinkFault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Dangling { link, hops } => f.write_str(&dangling_link(link, hops)),
            Self::Unfollowed(unfollowed) => unfollowed.fmt(f),
        }
    }
}

impl LinkFault {
    pub(super) fn fix(&self) -> &'static str {
        match self {
            Self::Dangling { .. } => "point the link at what it should name, or remove it",
            Self::Unfollowed(unfollowed) => unfollowed.fix(),
        }
    }

    /// The refusal where `reader` met it; `reader` says who reads there and
    /// what for, as "oakum reads bump files".
    pub(super) fn refuse(&self, reader: &str) -> CliError {
        CliError::new(format!("{self}, where {reader}: {}", self.fix()))
    }
}

/// The link a walk stopped at and does not follow, where a path or a directory
/// above it leads: fixed by changing that link.
#[derive(Debug)]
pub(super) enum UnfollowedLink {
    Loop {
        link: PathBuf,
    },
    Leaves {
        link: PathBuf,
        target: PathBuf,
    },
    /// `path`'s own `..` climbs out once `link` is followed.
    Through {
        path: PathBuf,
        link: PathBuf,
        target: PathBuf,
    },
    Absolute {
        link: PathBuf,
        target: PathBuf,
    },
}

impl std::fmt::Display for UnfollowedLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Loop { link } => write!(
                f,
                "`{}` is a symlink loop, or a chain of more than {MOST_LINKS} links",
                repo_path_display(link)
            ),
            Self::Leaves { link, target } => write!(
                f,
                "`{}` is a symlink to `{}`, which leaves the repository",
                repo_path_display(link),
                target.display()
            ),
            Self::Through { path, link, target } => write!(
                f,
                "`{}` leaves the repository through `{}`, a symlink to `{}`",
                repo_path_display(path),
                repo_path_display(link),
                target.display()
            ),
            Self::Absolute { link, target } => write!(
                f,
                "`{}` is a symlink to `{}`, an absolute path, which oakum does not follow",
                repo_path_display(link),
                target.display()
            ),
        }
    }
}

/// Past this many links a walk is in a loop, as the OS would report.
const MOST_LINKS: usize = 40;

/// A cap-std read follows no absolute link; the resolver, cargo and pnpm
/// follow one into the canonical repository path.
#[derive(Clone, Copy)]
pub(super) enum Absolute<'a> {
    Unfollowed,
    FollowedInside(&'a Path),
}

/// The link a read of `path` stopped at, as the repository's content made
/// it: a link to nothing at `path` or a directory above it, or, when `err`
/// is what that read reports for a link, the one walking `path` as the read
/// does stops at. `None` leaves `err` to the caller: the look did not finish.
pub(super) fn link_fault(
    dir: &Dir,
    path: &Path,
    absolute: Absolute<'_>,
    err: &io::Error,
) -> Option<LinkFault> {
    // An ambient read follows an absolute link, and reports one to nothing
    // as missing.
    let met_a_link = stopped_at_a_link(err)
        || (matches!(absolute, Absolute::FollowedInside(_))
            && matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ));
    dangling_fault(dir, path).or_else(|| {
        met_a_link
            .then(|| walked_fault(dir, path, absolute))
            .flatten()
    })
}

/// The link walking `path` as a read in `absolute`'s mode stops at, whatever
/// stopped the read.
pub(super) fn walked_fault(dir: &Dir, path: &Path, absolute: Absolute<'_>) -> Option<LinkFault> {
    match walk(dir, path, absolute) {
        Err(Stop::Fault(fault)) => Some(fault),
        _ => None,
    }
}

/// A link to nothing at `path` or a directory above it.
pub(super) fn dangling_fault(dir: &Dir, path: &Path) -> Option<LinkFault> {
    path.ancestors()
        .filter(|prefix| !prefix.as_os_str().is_empty())
        .find_map(|prefix| dangling_at(dir, prefix))
}

/// Whether `err` is what a read reports for a link it would not follow: a
/// loop, or cap-std's refusal of a path that leaves the directory, which it
/// gives for any absolute link too.
fn stopped_at_a_link(err: &io::Error) -> bool {
    #[cfg(unix)]
    let looped = err.raw_os_error() == Some(libc::ELOOP);
    // ERROR_CANT_RESOLVE_FILENAME, Windows' word for a reparse-point loop.
    #[cfg(windows)]
    let looped = err.raw_os_error() == Some(1921);
    looped
        || (err.kind() == io::ErrorKind::PermissionDenied
            && err.to_string() == "a path led outside of the filesystem")
}

/// How every reader names a symlink to nothing: the link, and each target its
/// chain names, so a link to a link is not called missing.
pub(super) fn dangling_link(path: &Path, hops: &[PathBuf]) -> String {
    let shown = repo_path_display(path);
    if hops.is_empty() {
        return format!("`{shown}` is a symlink whose target does not exist");
    }
    let chain = hops
        .iter()
        .map(|hop| format!("`{}`", hop.display()))
        .collect::<Vec<_>>()
        .join(", a symlink to ");
    format!("`{shown}` is a symlink to {chain}, which does not exist")
}

/// The targets a chain of links starting at `path` names, as spelled, up to
/// the first that is not itself a link; empty when `path`'s cannot be read.
pub(super) fn link_chain(dir: &Dir, path: &Path) -> Vec<PathBuf> {
    // Past this many hops the OS would report a loop, which is no dangling link.
    const MOST: usize = 40;
    let mut hops = Vec::new();
    let mut at = path.to_path_buf();
    while hops.len() < MOST {
        let Ok(target) = dir.read_link(&at) else {
            break;
        };
        let next = at
            .parent()
            .map_or_else(|| target.clone(), |parent| parent.join(&target));
        hops.push(target);
        if !dir
            .symlink_metadata(&next)
            .is_ok_and(|meta| meta.file_type().is_symlink())
        {
            break;
        }
        at = next;
    }
    hops
}

/// A link to a missing target at `path`, one through a file included; `None`
/// for a loop or a link out of `dir`.
pub(super) fn dangling_at(dir: &Dir, path: &Path) -> Option<LinkFault> {
    let is_link = dir
        .symlink_metadata(path)
        .is_ok_and(|meta| meta.is_symlink());
    let missing = dir.metadata(path).is_err_and(|err| {
        matches!(
            err.kind(),
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
        )
    });
    (is_link && missing).then(|| dangling(dir, path))
}

fn dangling(dir: &Dir, path: &Path) -> LinkFault {
    LinkFault::Dangling {
        link: path.to_path_buf(),
        hops: link_chain(dir, path),
    }
}

/// [`dangling_at`] read through the ambient path, for an entry written
/// outside the repository, which a [`Dir`] cannot reach; named as `shown`.
pub(super) fn ambient_dangling(ambient: &Path, shown: &Path) -> Option<LinkFault> {
    let mut hops = Vec::new();
    let mut at = ambient.to_path_buf();
    while hops.len() < MOST_LINKS {
        let target = fs::read_link(&at).ok()?;
        let next = at
            .parent()
            .map_or_else(|| target.clone(), |parent| parent.join(&target));
        hops.push(target);
        match fs::symlink_metadata(&next) {
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                ) =>
            {
                return Some(LinkFault::Dangling {
                    link: shown.to_path_buf(),
                    hops,
                });
            }
            Ok(meta) if meta.is_symlink() => at = next,
            _ => return None,
        }
    }
    None
}

/// Refuses a link to nothing at `path` or a directory above it, naming the
/// link and each hop; `place` says what oakum was looking for there.
pub(super) fn refuse_dangling(dir: &Dir, path: &Path, place: &str) -> Result<(), CliError> {
    match dangling_fault(dir, path) {
        Some(fault) => Err(fault.refuse(&format!("oakum {place}"))),
        None => Ok(()),
    }
}

/// What every cap-std reader reports for a path it could not read: a
/// [`link_fault`] is refused; anything else is a look that did not finish
/// (ADR-0043).
pub(super) fn unreadable(
    dir: &Dir,
    path: &Path,
    place: &str,
    err: &io::Error,
    detail: impl std::fmt::Display,
) -> CliError {
    match link_fault(dir, path, Absolute::Unfollowed, err) {
        Some(fault) => fault.refuse(&format!("oakum {place}")),
        None => CliError::unverified(format!("unverified: {detail}")),
    }
}

impl UnfollowedLink {
    fn fix(&self) -> &'static str {
        match self {
            Self::Loop { .. } => "point the link at what it should name, or remove it",
            Self::Leaves { .. } | Self::Through { .. } | Self::Absolute { .. } => {
                "point the link at a path inside the repository, relative to the link, or remove it"
            }
        }
    }
}

/// The text at `path`, or what stands there instead. The open is
/// non-blocking and the file type is checked after it, so a FIFO swapped in
/// mid-look cannot stall the read.
pub(super) fn read_regular(dir: &Dir, path: &Path) -> Result<Found, ReadFailure> {
    let mut file = match open_read_only(dir, path) {
        Ok(file) => file,
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Ok(if dir.symlink_metadata(path).is_ok() {
                Found::Broken(dangling(dir, path))
            } else {
                Found::Absent
            });
        }
        // A link whose target runs through a regular file names nothing either.
        Err(err)
            if err.kind() == io::ErrorKind::NotADirectory
                && dir
                    .symlink_metadata(path)
                    .is_ok_and(|meta| meta.is_symlink()) =>
        {
            return Ok(Found::Broken(dangling(dir, path)));
        }
        Err(err) => {
            return match stopped_at_a_link(&err)
                .then(|| walked_fault(dir, path, Absolute::Unfollowed))
                .flatten()
            {
                Some(fault) => Ok(Found::Broken(fault)),
                None => Err(ReadFailure::Open(err)),
            };
        }
    };
    if !file.metadata().map_err(ReadFailure::Inspect)?.is_file() {
        return Err(ReadFailure::NotRegular);
    }
    let mut text = String::new();
    file.read_to_string(&mut text).map_err(ReadFailure::Read)?;
    Ok(Found::Text(text))
}

/// The text at `path`, or `None` when it is absent.
///
/// # Errors
///
/// A path that is not a regular file, a dangling symlink, or one that cannot
/// be opened or read.
pub(super) fn read_text(dir: &Dir, path: &str) -> Result<Option<String>, CliError> {
    let failed = CliError::new;
    match read_regular(dir, Path::new(path)) {
        Ok(found) => match found.broken().map(ToString::to_string) {
            Some(broken) => Err(failed(broken)),
            None => Ok(found.text()),
        },
        Err(ReadFailure::Open(err)) => Err(failed(format!("failed to open `{path}`: {err}"))),
        Err(ReadFailure::Inspect(err)) => Err(failed(format!("failed to inspect `{path}`: {err}"))),
        Err(ReadFailure::NotRegular) => Err(failed(format!("`{path}` is not a regular file"))),
        Err(ReadFailure::Read(err)) => Err(failed(format!("failed to read `{path}`: {err}"))),
    }
}

/// [`read_resolved`] with a dangling symlink read as absent, and a link oakum
/// does not follow refused.
pub(super) fn read_resolved_text(dir: &Dir, path: &Path) -> Result<Option<String>, CliError> {
    match read_resolved(dir, path)? {
        Found::Broken(fault @ LinkFault::Unfollowed(_)) => {
            Err(CliError::new(format!("{fault}: {}", fault.fix())))
        }
        found => Ok(found.text()),
    }
}

/// What resolves at `path`; a FIFO is refused rather than read. Every
/// failure is `unverified`: the look did not happen.
pub(super) fn read_resolved(dir: &Dir, path: &Path) -> Result<Found, CliError> {
    let unreadable = |err: io::Error| {
        let detail = outside_repository_message(dir, path, &err)
            .unwrap_or_else(|| format!("failed to read `{}`: {err}", repo_path_display(path)));
        CliError::unverified(format!("unverified: {detail}"))
    };
    let not_regular = || {
        CliError::unverified(format!(
            "unverified: `{}` is not a regular file",
            repo_path_display(path)
        ))
    };
    read_regular(dir, path).map_err(|failure| match failure {
        // A socket, or a directory on Windows, fails to open as a file before
        // its type can be checked; name what is there, not the open error.
        ReadFailure::Open(err) => match dir.metadata(path) {
            Ok(meta) if !meta.is_file() => not_regular(),
            _ => unreadable(err),
        },
        ReadFailure::Inspect(err) | ReadFailure::Read(err) => unreadable(err),
        ReadFailure::NotRegular => not_regular(),
    })
}

/// `repo_path` is the discovery-time canonical prefix for absolute symlink
/// targets only; it is not reopened. On Unix a `..` steps back only out of a
/// directory `dir` can resolve `.` in: one it can search on Linux, one it can
/// open and search on macOS. A regular file stops it on both.
pub(super) fn resolve_capability_path(
    dir: &Dir,
    repo_path: &Path,
    path: &Path,
) -> Result<PathBuf, CliError> {
    walk(dir, path, Absolute::FollowedInside(repo_path)).map_err(|stop| match stop {
        Stop::Fault(fault @ LinkFault::Unfollowed(_)) => {
            CliError::new(format!("{fault}: {}", fault.fix()))
        }
        Stop::Fault(fault @ LinkFault::Dangling { .. }) => CliError::new(fault.to_string()),
        Stop::Refused(message) => CliError::new(message),
        Stop::Unverified(message) => CliError::unverified(message),
    })
}

/// Why [`walk`] stopped.
enum Stop {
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
fn walk(dir: &Dir, path: &Path, absolute: Absolute<'_>) -> Result<PathBuf, Stop> {
    let mut pending = relative_components(path, None).ok_or_else(|| outside_repository(path))?;
    let mut resolved = PathBuf::new();
    let mut followed = 0;
    let mut last_link: Option<(PathBuf, PathBuf)> = None;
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
                    return Err(match (origin, last_link) {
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
                let metadata = dir
                    .symlink_metadata(&candidate)
                    .map_err(|err| names_nothing(path, origin.as_ref(), &err))?;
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
                let within = if target.is_absolute() {
                    let Absolute::FollowedInside(repo_path) = absolute else {
                        return Err(stop_at(UnfollowedLink::Absolute {
                            link: candidate,
                            target,
                        }));
                    };
                    resolved.clear();
                    within_repository(repo_path, &candidate, &target, path)?
                } else {
                    target.clone()
                };
                let origin = (candidate.clone(), target.clone());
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
fn climbs_above_root(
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

enum PendingComponent {
    /// A trailing `/` or `/.`, which names a directory.
    Here(Origin),
    Parent(Origin),
    Normal(OsString, Origin),
}

/// The link, and its target, whose text supplied a component; `None` for one
/// the caller wrote.
type Origin = Option<(PathBuf, PathBuf)>;

/// Whether `path`'s own text, links unread, names a place above the root.
fn written_to_leave(path: &Path) -> bool {
    let mut depth = 0_usize;
    path.components().any(|component| match component {
        Component::Normal(_) => {
            depth += 1;
            false
        }
        Component::CurDir => false,
        Component::ParentDir => match depth.checked_sub(1) {
            Some(up) => {
                depth = up;
                false
            }
            None => true,
        },
        Component::RootDir | Component::Prefix(_) => true,
    })
}

/// `None` for a path with a root or a drive in it.
fn relative_components(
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
fn win32_from_nt_symlink_target(target: &Path) -> PathBuf {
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
fn contained_windows_path(repo: &str, target: &str) -> Option<PathBuf> {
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
pub(super) fn normalized_windows_path(path: &Path) -> String {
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

/// cap-std's refusal of a path that leaves the directory, worded for the
/// repository, or `None` for any other error.
pub(super) fn outside_repository_message(
    dir: &Dir,
    path: &Path,
    err: &io::Error,
) -> Option<String> {
    if err.kind() != io::ErrorKind::PermissionDenied
        || err.to_string() != "a path led outside of the filesystem"
    {
        return None;
    }
    let shown = repo_path_display(path);
    // cap-std refuses any absolute link on the path, even one naming a file
    // inside; only one at the leaf can be told apart from an escape.
    let absolute = dir
        .read_link_contents(path)
        .is_ok_and(|target| target.is_absolute());
    Some(if absolute {
        format!("`{shown}` is a symlink with an absolute target, which oakum does not follow")
    } else {
        format!(
            "`{shown}` is reached through a path that leaves the repository, or through a symlink with an absolute target, which oakum does not follow"
        )
    })
}

fn outside_repository(path: &Path) -> Stop {
    Stop::Refused(format!(
        "`{}` resolves outside the repository",
        repo_path_display(path)
    ))
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use super::{
        contained_windows_path, normalized_windows_path, repo_path_display,
        win32_from_nt_symlink_target,
    };

    fn open(root: &Path) -> cap_std::fs::Dir {
        cap_std::fs::Dir::open_ambient_dir(root, cap_std::ambient_authority()).unwrap()
    }

    #[test]
    fn a_written_climb_above_the_root_is_on_its_way_in() {
        // (depth below the root, rest, index of a link in rest, climbs above)
        let cases: [(usize, &str, Option<usize>, bool); 8] = [
            (0, "x", None, false),
            (0, "../repo/x", None, true),
            (1, "../x", None, false),
            (1, "../../repo/x", None, true),
            (0, "sub/../../repo/x", None, true),
            (0, "sub/../x", None, false),
            // Past a link the walk decides.
            (0, "link/../../repo/x", Some(0), false),
            (0, "sub/link/../../../x", Some(1), false),
        ];
        for (depth, rest, link, expected) in cases {
            let components: Vec<_> = Path::new(rest).components().collect();
            let climbs = super::climbs_above_root(depth, &components, |at| Some(at) == link);
            assert_eq!(climbs, expected, "{depth} {rest}");
        }
    }

    /// A root or a drive in a link's target is a path out of the repository,
    /// which only a Windows target can spell without being absolute.
    #[cfg(windows)]
    #[test]
    fn a_root_or_drive_in_a_target_is_no_relative_path() {
        assert!(super::relative_components(Path::new(r"\foo"), None).is_none());
        assert!(super::relative_components(Path::new(r"C:foo"), None).is_none());
        assert!(super::relative_components(Path::new(r"foo\bar"), None).is_some());
    }

    /// Only a dangling link is named as one; a link to a file that exists
    /// keeps the plain refusal.
    #[cfg(unix)]
    #[test]
    fn an_exclusive_create_names_only_a_dangling_link() {
        let root = crate::test_fixture::Fixture::new("fs", "exclusive-link");
        std::fs::write(root.join("real.md"), "x").unwrap();
        std::os::unix::fs::symlink("real.md", root.join("live.md")).unwrap();
        std::os::unix::fs::symlink("gone.md", root.join("dangling.md")).unwrap();
        let dir = open(&root);

        let live = super::write_file_exclusive(&dir, Path::new("live.md"), "y")
            .unwrap_err()
            .to_string();
        assert!(live.starts_with("failed to create `live.md`"), "{live}");
        let dangling = super::write_file_exclusive(&dir, Path::new("dangling.md"), "y")
            .unwrap_err()
            .to_string();
        assert_eq!(
            dangling,
            "`dangling.md` is a symlink to `gone.md`, which does not exist"
        );
    }

    /// A link to a link names each hop, so the one that exists is not called
    /// missing.
    #[cfg(unix)]
    #[test]
    fn a_chain_of_links_to_nothing_names_every_hop() {
        let root = crate::test_fixture::Fixture::new("fs", "link-chain");
        std::fs::create_dir(root.join("sub")).unwrap();
        std::os::unix::fs::symlink("sub/mid.md", root.join("first.md")).unwrap();
        std::os::unix::fs::symlink("gone.md", root.join("sub/mid.md")).unwrap();
        let dir = open(&root);
        let Ok(super::Found::Broken(fault)) = super::read_regular(&dir, Path::new("first.md"))
        else {
            panic!("a dangling chain");
        };
        assert_eq!(
            fault.to_string(),
            "`first.md` is a symlink to `sub/mid.md`, a symlink to `gone.md`, which does not exist"
        );
    }

    /// Only cap-std's escape refusal is reworded; any other permission error
    /// keeps its own text, and a path that is not a link gets the general wording.
    #[test]
    fn only_an_escape_is_worded_as_one() {
        let root = crate::test_fixture::Fixture::new("fs", "escape-wording");
        std::fs::write(root.join("plain.md"), "x").unwrap();
        let dir = open(&root);
        let escape = std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "a path led outside of the filesystem",
        );
        let denied = std::io::Error::new(std::io::ErrorKind::PermissionDenied, "denied");

        assert_eq!(
            super::outside_repository_message(&dir, Path::new("plain.md"), &denied),
            None
        );
        assert_eq!(
            super::outside_repository_message(&dir, Path::new("plain.md"), &escape).as_deref(),
            Some("`plain.md` is reached through a path that leaves the repository, or through a symlink with an absolute target, which oakum does not follow")
        );
    }

    /// Only `version`'s write set follows links: `migrate` copies a bump file
    /// out to a destination that may link back to its source, which must
    /// stay as it was.
    #[cfg(unix)]
    #[test]
    fn write_file_via_rename_replaces_a_link_without_following_it() {
        let root = crate::test_fixture::Fixture::new("fs", "replace-link");
        std::fs::write(root.join("source.md"), "old").unwrap();
        std::os::unix::fs::symlink("source.md", root.join("dest.md")).unwrap();
        let dir = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();

        super::write_file_via_rename(&dir, Path::new("dest.md"), "new").unwrap();

        assert!(!std::fs::symlink_metadata(root.join("dest.md"))
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(
            std::fs::read_to_string(root.join("dest.md")).unwrap(),
            "new"
        );
        assert_eq!(
            std::fs::read_to_string(root.join("source.md")).unwrap(),
            "old"
        );
    }

    #[test]
    fn a_failed_rename_leaves_no_staging_file() {
        let root = crate::test_fixture::Fixture::new("fs", "failed-rename");
        std::fs::create_dir_all(root.join("target.json/inner")).unwrap();
        let dir = cap_std::fs::Dir::open_ambient_dir(&root, cap_std::ambient_authority()).unwrap();

        assert!(super::write_file_via_rename(&dir, Path::new("target.json"), "{}").is_err());

        let mut left: Vec<_> = std::fs::read_dir(&*root)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["target.json"]);
    }

    /// Opening a socket fails before the type check on the opened file, so the
    /// refusal has to come from the failed open. Bound under the temp dir:
    /// a worktree's `target/` is too deep for macOS's 104-byte `sun_path`.
    #[cfg(unix)]
    #[test]
    fn a_socket_is_not_a_regular_file() {
        struct Removed(PathBuf);
        impl Drop for Removed {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let root =
            Removed(std::env::temp_dir().join(format!("oakum-socket-{}", std::process::id())));
        std::fs::create_dir_all(&root.0).expect("socket dir");
        let _listener =
            std::os::unix::net::UnixListener::bind(root.0.join("pin.toml")).expect("bind a socket");
        let dir =
            cap_std::fs::Dir::open_ambient_dir(&root.0, cap_std::ambient_authority()).expect("dir");
        let err = super::read_resolved_text(&dir, Path::new("pin.toml")).expect_err("refused");
        assert!(err.to_string().contains("is not a regular file"), "{err}");
    }

    #[test]
    fn repo_path_display_uses_forward_slashes() {
        assert_eq!(
            repo_path_display(&Path::new(".github/workflows").join("ci.yml")),
            ".github/workflows/ci.yml"
        );
    }

    #[cfg(windows)]
    #[test]
    fn repo_path_display_rewrites_a_backslash_separator() {
        assert_eq!(
            repo_path_display(Path::new(r".github\workflows\ci.yml")),
            ".github/workflows/ci.yml"
        );
    }

    #[test]
    fn windows_drive_root_contains_files() {
        assert_eq!(
            contained_windows_path(r"C:\", r"c:\config.toml"),
            Some(PathBuf::from("config.toml"))
        );
        assert_eq!(
            contained_windows_path(r"C:\repo", r"c:\repository\config.toml"),
            None
        );
    }

    #[test]
    fn path_component_case_is_ignored_for_windows_containment() {
        assert_eq!(
            contained_windows_path(r"C:\Users\repo", r"c:\users\REPO\.changeset\_config.toml"),
            Some(PathBuf::from(r".changeset\_config.toml"))
        );
        assert_eq!(
            contained_windows_path(r"C:\Users\repo", r"c:\users\repository\config.toml"),
            None
        );
    }

    #[test]
    fn verbatim_and_unc_prefixes_strip_to_the_drive_path() {
        assert_eq!(
            normalized_windows_path(Path::new(r"\\?\C:\repo\_config.toml")),
            r"C:\repo\_config.toml"
        );
        assert_eq!(
            normalized_windows_path(Path::new(r"\\?\UNC\localhost\C$\repo")),
            r"C:\repo"
        );
        assert_eq!(
            normalized_windows_path(Path::new(r"\\localhost\C$\repo\a")),
            r"C:\repo\a"
        );
        assert_eq!(
            normalized_windows_path(Path::new(r"\\127.0.0.1\c$\repo")),
            r"C:\repo"
        );
        assert_eq!(
            normalized_windows_path(Path::new(r"\\fileserver\C$\repo")),
            r"\\fileserver\C$\repo"
        );
        assert_eq!(
            normalized_windows_path(Path::new("C:/repo/a")),
            r"C:\repo\a"
        );
        assert_eq!(
            normalized_windows_path(Path::new("//localhost/C$/repo")),
            r"C:\repo"
        );
        assert_eq!(
            normalized_windows_path(Path::new("//?/C:/repo/a")),
            r"C:\repo\a"
        );
        assert_eq!(
            normalized_windows_path(Path::new(r"\\localhost\C$")),
            r"C:\"
        );
        assert_eq!(
            normalized_windows_path(Path::new(r"\\localhost\C$\")),
            r"C:\"
        );
    }

    #[test]
    fn nt_symlink_unc_becomes_win32_unc() {
        assert_eq!(
            win32_from_nt_symlink_target(Path::new(r"UNC\localhost\C$\repo")),
            PathBuf::from(r"\\localhost\C$\repo")
        );
        assert_eq!(
            win32_from_nt_symlink_target(Path::new(r"\??\UNC\localhost\C$\repo")),
            PathBuf::from(r"\\localhost\C$\repo")
        );
        assert_eq!(
            win32_from_nt_symlink_target(Path::new(r"\??\C:\repo")),
            PathBuf::from(r"C:\repo")
        );
        assert_eq!(
            win32_from_nt_symlink_target(Path::new(r"..\outside")),
            PathBuf::from(r"..\outside")
        );
    }

    #[test]
    fn a_loopback_unc_repo_contains_a_canonical_drive_target() {
        let repo = normalized_windows_path(Path::new(r"\\localhost\C$\repo"));
        assert_eq!(repo, r"C:\repo");
        assert_eq!(
            contained_windows_path(&repo, r"c:\repo\.changeset\_config.toml"),
            Some(PathBuf::from(r".changeset\_config.toml"))
        );
        assert_eq!(
            contained_windows_path(
                &repo,
                &normalized_windows_path(Path::new(r"\\?\C:\repo\.changeset\_config.toml"))
            ),
            Some(PathBuf::from(r".changeset\_config.toml"))
        );
        assert_eq!(
            contained_windows_path(&repo, r"D:\repo\.changeset\_config.toml"),
            None
        );
        assert_eq!(
            contained_windows_path(
                &normalized_windows_path(Path::new(r"\\fileserver\C$\repo")),
                r"C:\repo\.changeset\_config.toml"
            ),
            None
        );
    }

    #[test]
    fn staging_names_are_the_dot_prefixed_marked_ones() {
        use super::is_staging_name;
        assert!(is_staging_name(".one.md.oakum-write.123.456.0"));
        assert!(is_staging_name("._config.toml.oakum-write.1.2.3"));
        assert!(!is_staging_name("one.md"));
        assert!(!is_staging_name("oakum-write.md"));
        assert!(!is_staging_name("one.md.oakum-write.1.2.3"));
        assert!(!is_staging_name(".gitkeep"));
        assert!(is_staging_name(".one.md.oakum-consume.123.456.0"));
        assert!(is_staging_name(".oakum-write.1.2.3"));
    }

    #[test]
    fn consume_names_are_told_apart_from_write_names() {
        use super::{is_consume_staging_name, parse_staging_name, StagingKind};
        assert!(is_consume_staging_name(".one.md.oakum-consume.1.2.0"));
        assert!(!is_consume_staging_name("._config.toml.oakum-write.1.2.0"));
        let consume = parse_staging_name(".a.oakum-write.9.md.oakum-consume.42.1.0").unwrap();
        assert_eq!(
            (consume.target, consume.kind, consume.pid()),
            ("a.oakum-write.9.md", StagingKind::Consume, Some(42))
        );
        let write = parse_staging_name(".a.oakum-consume.9.md.oakum-write.43.1.0").unwrap();
        assert_eq!(
            (write.target, write.kind, write.pid()),
            ("a.oakum-consume.9.md", StagingKind::Write, Some(43))
        );
    }

    /// Removing a consume leftover on sight can lose a bump the changelog
    /// lacks, so `check` points at `version` instead.
    #[test]
    fn a_consume_leftover_is_not_advised_for_removal() {
        use super::{stray_staging_message, CONSUME_CLAIM, STAGING_CLAIM};
        let consume = stray_staging_message(".changeset/.a.md.oakum-consume.1.2.0");
        assert!(consume.ends_with(CONSUME_CLAIM), "{consume}");
        let write = stray_staging_message(".changeset/._config.toml.oakum-write.1.2.0");
        assert!(write.ends_with(STAGING_CLAIM), "{write}");
        // The marker's rewrite copy is a consume's evidence of a rollback;
        // removing it would turn `version`'s advice back to keeping writes.
        let rewrite =
            stray_staging_message(".changeset/..version.oakum-consume.1.2.0.oakum-write.9.8.0");
        assert!(rewrite.ends_with(CONSUME_CLAIM), "{rewrite}");
    }

    /// A write's staging copy of the marker carries both marks; the last one
    /// decides, so it is not counted as a set-aside bump file.
    #[test]
    fn the_last_mark_decides_a_staging_names_kind() {
        use super::is_consume_staging_name;
        assert!(is_consume_staging_name(".a.md.oakum-consume.1.2.0"));
        assert!(!is_consume_staging_name(
            "..version.oakum-consume.1.2.0.oakum-write.9.8.0"
        ));
        assert!(is_consume_staging_name(
            ".a.oakum-write.md.oakum-consume.1.2.0"
        ));
    }
}
