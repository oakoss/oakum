# Report what `version` would refuse from `version`'s own planning

- Status: accepted
- Date: 2026-12-07
- Deciders: Jace Babin

## Context and Problem Statement

`status` showed a plan clear, and `version` then refused it. `status` named only the refusals someone had coded into it (hand-set versions, and from `okm-dnbo.14` an unreadable changelog), while `version` refuses whatever its planning meets: a changelog entry that leaves a comment open, an `extra-files` key it cannot find, a manifest or lockfile it cannot rewrite, a template that does not parse. Measured on 0.18.0: a package at its tag whose changelog leaves `<!--` open gave `status` exit 0 and `version` exit 1. How does `status` stay in step with `version` without a list kept by hand?

## Decision Drivers

- A pull request that leaves a plan `version` refuses should say so before it merges, not when the version-PR job on main fails.
- `status` writes nothing ([ADR-0023](0023-name-every-verb-and-what-it-owns.md)); the planning it runs must not write either.
- A look that could not happen is never reported as a finding (`AGENTS.md`).
- `hand_set` is part of the documented `status --json` document and the template context, so changing it breaks readers.

## Considered Options

- Add each new refusal to `status` by hand, as `hand_set` was
- Run `version`'s planning in `status`, reporting what it refuses

## Decision Outcome

Chosen option: **run `version`'s planning in `status`**, because the two then agree by construction rather than by upkeep. `planned_writes` holds every step `version` plans and writes nothing; `version` and `ci version-pr` run it after their own preconditions, and `status` and `ci pr-status` run it to report. It collects every refusal rather than stopping at the first, so `version` names them all in one run too.

`status --json` gains `blocked`: every refusal, hand-set versions first, each with a stable `reason` (`hand_set`, `template`, `manifest`, `extra_file`, `lockfile`, `changelog`), the package where there is one (`null` for a template, a lockfile, or a changelog shared by several packages), and the detail. It is empty exactly when `version`'s planning refuses nothing; `version`'s own preconditions, a config and an install pin, are reported where they always were. `hand_set` stays as it was, a subset `blocked` repeats, so nothing that reads it breaks. The text and the pull-request comment put the Blocked section before the plan.

What counts:

- A refusal is content `version` read and refuses, or a file it looked for and did not find. A read that failed for another reason, or a look that could not happen, stops planning, and `status` reports the plan unverified (exit 2), not blocked, naming any refusal found before the stop.
- Off the base branch, including CI's detached pull-request checkout, `status` plans with the provenance a merge into the base records, so a changelog refusal the merge lifts is not reported; with the base unknown, every bump file's provenance is the merge's. On the base branch (the branch the default base was found from, or the branch `--from` names) no merge is coming, so only a bump file with no commit yet stands in, for the commit it will get. The merge's provenance only lifts a refusal; an entry it renders still meets its changelog's checks.
- `blocked` describes a plain `version`: `status` takes no `--notes-file`.
- `status` exits 0 when the plan is blocked; failing a pull request on it is `check`'s (`okm-dnbo.16`).

### Consequences

- Good, because a refusal `version` gains reaches `status` without a change to `status`
- Good, because `version` names every problem in one run instead of revealing them one at a time
- Bad, because `status` runs `version`'s planning on every call: measured on a 300-crate workspace with every crate planned, release build, `status` went from 302 ms to 494 ms
- Neutral, because `blocked` is in the template context too, where it is always empty: templates render only when `version` runs

### Confirmation

`status_blocks_exactly_what_version_refuses` in `tests/it/version_cli.rs` pins, per kind of refusal, that `status` lists a plan as blocked exactly when `version` refuses it, and that `status` leaves the tree unchanged.

## More Information

- Extends [ADR-0020](0020-one-precondition-path.md)'s one precondition path from `check` and `release` to `status` and `version`.

**Amended 2026-12-07 (`okm-dnbo.16`):** `check` runs the same planning as its `version` look, after `changelogs`, so a pull request cannot merge a plan the version job then refuses: the look fails on any refusal planning makes, is unverified when planning cannot read, and names the changelog entries the merge's provenance lifts. Hand-set versions stay the tag look's. It replaces `check`'s own changelog-entry preview, so `status`, `check` and `version` read one path. `status_blocks_exactly_what_version_refuses` pins the `version` look against `status` and `version`.

**Amended 2026-12-12 (`okm-k8my.8`):** without `--from`, the base branch is the one the default base was found from: the branch `origin/HEAD` names, else the first of `origin/main`, `origin/master`, `main` and `master` that exists. It had been `main` or `master` whatever the default, so `master` counted as the base branch when the base was `origin/main`.

**Amended 2026-12-13 (`okm-k8my.9`):** a symlink whose target does not exist, at a file this run needs, is a file it looked for and did not find: a released package's changelog and a declared extra file are refusals (`version` exit 1, `status` blocked, `check` fails its look), and a bump file exits 1 everywhere, each naming the link and its target. They were unverified, or for an extra-file a refusal in `version` alone. A link a look only asks about, such as a changelog searched for a version section, reads as absent, so a dangling changelog of a package the plan does not release is no finding. A released package whose manifest became a dangling link, which pnpm discovery skips, is refused by `check`'s tags look rather than read as retired, and a bump file naming it says so; a run releasing other packages does not need that manifest, so `version` and `status` pass it. Only a missing target: a loop, a link leaving the repository, or a permission error still stops planning.

**Amended 2026-12-13 (`okm-iumx`):** a new pnpm member whose `package.json` links to nothing is one pnpm does not list and `pnpm install` passes over in silence, so discovery cannot see it, and matching the workspace globs to find it would risk inventing members pnpm does not have. It surfaces when a bump file or commit scope names it: that refusal or report, which stood already, names the link and its target when a directory named for the package beside the other members holds it, as a possible cause, since the directory's name is all that ties it to the package. A refusal of its own in `check` was tried and dropped: no layout rule told a member from a fixture or a docs site without the globs.

**Amended 2026-12-14 (`okm-271s`):** the same rule covers the files discovery looks for. On the walk from the working directory to the root, a `Cargo.toml`, `pnpm-workspace.yaml`, or `package.json` that links to nothing is refused (exit 1) naming the link and each hop. A `package.json` is skipped when a `pnpm-workspace.yaml` at the root, or in a directory above it, lists it as a package; discovery reads that file only at the root, so a nested one does not make the `package.json` beside it a package. It had read as "nothing to discover", or for `pnpm-workspace.yaml` as a workspace with no versioned packages. A loop, or an absolute link or one leaving the repository whose target does not exist, at one of them is unverified (exit 2), where it too read as nothing to discover: oakum's own reader follows neither kind, so it cannot confirm the target is missing. Discovery still follows such a link to a file that exists, as before. A Cargo workspace member manifest that links to nothing, which cargo refuses with its own message, is named the same way once oakum confirms on disk the path cargo's complaint gives, and one that loops, or is an absolute or out-of-repository link to nothing, is unverified; `version` exited 2 on the first through the install-pin look, and `check` and `status` exited 1 on the second with cargo's message. A root or member `Cargo.toml` cargo could not open, such as one without read permission, is unverified too, where cargo's message exited 1. `.changeset/_config.toml` or `.changeset` that links to nothing is named in every command, which said "failed to resolve" before; one that loops or leaves the repository is unverified, where it exited 1.

**Amended 2026-12-14 (OKM-707):** the config loader, the scan for unfinished writes, the install-pin directory and action scans, and `init`'s look for other release tools classify a path they could not read in one place (`fs::unreadable`): a link to nothing at the path or a directory above it, a link whose target runs through a regular file included, is refused naming it and each hop, and anything else that stopped the look (a loop, an absolute or out-of-repository link, a permission error) is unverified. That makes a `.changeset` or `_config.toml` oakum cannot open or read unverified in every command, where it exited 1, and `init` and `migrate` read a `.changeset` loop as unverified too, where their scan for unfinished writes exited 1. A link whose target runs through a regular file reads as a dangling one wherever a file is read through `fs::read_regular`, and in the bump-file listing, which names it: a released package's changelog, a declared extra file or `Cargo.lock` is refused (`status` lists it as blocked), an unreleased package's changelog is no finding, and a local action or pin directory is refused, where each was unverified. `check`'s look for unfinished writes reads a directory it cannot open as unverified, where it exited 1. An absolute link to a missing file is named as one rather than as resolving outside the repository. On Unix, `fs::resolve_capability_path` steps back over `..` only out of a directory the held repository handle can resolve `.` in (one it can search on Linux, one it can open and search on macOS), so a link whose `..` follows a regular file or such a directory fails to resolve rather than naming the file its text lands on; an absolute target is looked up by the system before it is placed in the repository, and a trailing `/` requires a directory, for the same reason. The resolver classifies its own failures: a path that names nothing, runs through a regular file or is written to leave the repository is refused; a permission error, a loop, an absolute target or a link out of the repository is unverified. A template file or `--notes-file` keeps that class through the config gate, and a link to nothing there is named. A path dependency outside the repository whose `Cargo.toml` cargo could not open is unverified, where cargo's message exited 1. Bump files keep their own rule, exit 1 whatever the cause (`okm-k8my.9`). Under a `pnpm-workspace.yaml`, a dangling `package.json` is one package, which the tags look handles as before.

**Amended 2026-12-14 (OKM-706):** `cargo metadata` leaves out a `[workspace] members` directory that is a symlink to nothing and exits 0, so discovery went on without that package. oakum now reads the root manifest's `members` itself, through the filesystem as cargo does, and refuses (exit 1) a literal entry whose directory links to nothing, a link through a regular file included, naming the link and each hop, or that names a file rather than a directory; an entry it cannot follow for another reason, such as a loop or an absolute link to nothing, is unverified (exit 2). An entry with a glob (`*`, `?`, `[`) is not checked: oakum does not expand cargo's globs (the `okm-271s` decision), so a dangling link one matches stays a known limit.
