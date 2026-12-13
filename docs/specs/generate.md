# generate

- Status: draft
- Version: 0.1
- Last updated: 2026-11-01
- Driving ADRs: ADR-0003, ADR-0019, ADR-0023, ADR-0029, ADR-0038, ADR-0039

## Overview

`oakum generate` derives one bump file from commits on the current branch and writes it under `.changeset/`. It is the commit→file bridge: humans (and later `status` / `version`) still reason about pending `.md` files, not about a second parallel plan input.

That role is fixed by [ADR-0029](../decisions/0029-plan-from-one-intent-artifact.md) and [ADR-0023](../decisions/0023-name-every-verb-and-what-it-owns.md). When change files are enabled, the plan reads only those files; commits enter the plan only by becoming a file first. When change files are disabled and conventional commits are enabled, the plan reads commit-derived intent directly (no orphan write) — that path shares the same mapper as `generate` but is not this verb.

`generate` therefore requires **both** `change-files` and `conventional-commits` in `.changeset/_config.toml`. With either off it refuses. That keeps a disabled commits switch from leaving a commit parser online, and keeps a commits-only repository from writing files the plan would ignore.

## Requirements

### Functional

- Scan `from..HEAD` (exclusive base) and map commits to package release levels
- Write exactly one bump file per successful run (or print that body under `--dry-run`)
- Aggregate highest-wins per package across the range; include a note body built from commit summaries
- Refuse when either intent mechanism is disabled
- Refuse when the range yields no package bumps
- Never feed the release plan except by writing a bump file the plan already knows how to read

### Non-functional

- Own only the derived `.changeset/*.md` it writes ([ADR-0003](../decisions/0003-write-only-what-a-command-owns.md) / [ADR-0023](../decisions/0023-name-every-verb-and-what-it-owns.md))
- Read-only against git and the workspace except for that write (or no write under `--dry-run`)
- Honor the ADR-0038 install-pin gate before doing work

## Interface / Contract

**Writes:** one `.changeset/<stem>.md` bump file (unless `--dry-run`).

**Flags:**

| Flag | Effect | Status |
|---|---|---|
| `--from <ref>` | Exclusive git base for the scan (`from..HEAD`). Default: try the ref `origin/HEAD` points at when it is under `refs/remotes/origin/` or `refs/heads/` (passing over any other with a note), then `refs/remotes/origin/main`, `refs/remotes/origin/master`, `refs/heads/main` and `refs/heads/master`; for the first ref that exists, use `merge-base(ref, HEAD)` when that succeeds, otherwise the ref itself (do not fall through to later candidates). If none exist, report it unverified (exit 2) and name `--from`. A `--from` git lacks exits 1 when it is a range, an option, a revision git cannot read, or a name whose remote-tracking branch exists (naming it), and, outside a shallow clone, any other name that is no remote's branch or steps past the history of a local name or full commit id git has; it exits 2 with the fetch to run when it is a remote's branch, a full commit id git lacks, or, in a shallow clone, any other ref. A `--from` naming a file or tree (`main:package.json`), a submodule's commit, or a reflog entry past the log's end (`HEAD@{99}`) exits 1 | settled |
| `--dry-run` | Print the bump-file body to stdout; write nothing | settled |
| `--name <slug>` | Filename stem, slugified; defaults to a generated name (same rule as `add`) | settled |

**Config gate:** `_config.toml` present (ADR-0007; absent is `unverified`, naming `oakum init` / `oakum migrate`), and both `change-files = true` and `conventional-commits = true`. Otherwise exit non-zero naming the gate and ADR-0029.

**Never writes:** the plan, tags, manifests, lockfiles, CI, git config, or any file outside `.changeset/`.

## Behavior

### Mapping one commit

Parsing uses `git-conventional` (case-insensitive type compares). Level selection:

| Commit shape | Level |
|---|---|
| Breaking (`!` or `BREAKING CHANGE` footer, any type) | `major` |
| `feat` | `minor` |
| `fix` | `patch` |
| Every other conventional type (`docs`, `chore`, `ci`, …) | `none`: covers the packages it names without releasing them, like a `name: none` bump file ([ADR-0028](../decisions/0028-releaseless-bump-files-like-bumpy.md)) |
| Not conventional | treated as path fallback at `patch`, using the first line as summary |

Only `feat`, `fix` and a breaking change release, as knope (knope-versioning 0.8.1, `changes/conventional_commit.rs`) and release-please read the convention. Unlike knope, which ignores a message it cannot parse, oakum releases a patch for one, git's default `Revert "…"` subject included, except that a revert (or `Reapply "…"`) whose target (`This reverts commit <sha>.`) is in the same range cancels with it, for each package whose own range holds both: neither releases ([ADR-0039](../decisions/0039-derive-what-a-change-reaches-and-what-covers-it.md)). A `none` commit is never reported as intent the config dropped, and its summary stays out of a generated note unless nothing in the file releases.

**Scoped conventional commit.** Resolve the scope against the workspace package names:

- Exactly one match → attribute that package at the commit's level
- Missing / unknown scope → path fallback at the commit's level
- Ambiguous scope (same name in more than one ecosystem) → hard error on a releasing commit; path fallback on one that releases nothing, since there is no ecosystem to choose

A scope is a package name or nothing: there is no alias table mapping other words to packages. A scope that names no package falls back to the commit's paths, which say which package it touched (ADR-0004). knope's per-package `scopes` lists have no equivalent. `fix(alpha,beta)` names no package and is not split; its paths decide.

A releasing commit whose scope names no package and whose paths reach none is reported, not dropped without a word: `generate`, `version` and `check` say it on stderr (never gating), and `status` and `ci pr-status` list it, under `unresolved_scopes` in `status --json` and the templates. A commit with no scope, or a message that is not conventional, is not reported when its paths reach no package: it named no package it could have meant, and reporting every `fix: typo` in a README would bury the scopes that did. A merge under such a scope is reported, since its paths are not read: its own release reaches no package, whatever the merged commits carry.

**Path fallback.** When there is no usable scope (or the message is not conventional), attribute the commit's level to every package whose repository-relative directory is a longest prefix of a changed path. Co-located packages that share that prefix (Cargo + npm in one directory) all receive the bump. Merge commits contribute no paths (no parent-union attribution).

**A commit that moves only dependencies** ([ADR-0040](../decisions/0040-dependency-updates-need-no-intent.md)). Every commit's paths are read, scoped or not, against its first parent. A package the commit reaches only by dependency updates, as [What covers a change](../guide/coverage.md#dependency-updates) defines them, and development-only edits is not attributed to it, whatever its type or scope; a scope naming only such a package gives way to what the paths reach by changes that need intent, as a scope naming no package does. A commit whose every path is a dependency update or a development-only edit releases and covers nothing. When nothing in the range is attributed and every commit that asks for a release is one, `generate` writes no file, says `no bump file written: N commit(s) moved only dependencies, which need no intent (ADR-0040)`, and exits 0; a releasing commit that reaches nothing still fails as before. A scoped commit whose paths cannot be read is attributed by its scope, `generate` says so on stderr, and `check` reads the coverage it would decide as `unverified`. A commit whose own sides cannot be compared, such as one that left the workspace unreadable to cargo, is read as before by its message. Such commits are never reported as naming an unknown scope.

**Shipped through a package oakum does not version** ([ADR-0039](../decisions/0039-derive-what-a-change-reaches-and-what-covers-it.md)). A package attributed by scope or by path that the config does not version (unmanaged or excluded) passes the commit's level to every versioned package that depends on it at runtime (ADR-0008's edges), through further unversioned packages, stopping at the first versioned one. Only an unversioned package that no versioned package ships is left out and reported as before. `check`'s coverage reads the same reach.

### Aggregating the range

Commits are processed oldest-first. Per package, the highest release level wins (`major` > `minor` > `patch`). The note body is one Markdown list line per contribution (`- <package>: <summary>`), in encounter order. The commits-only plan instead reads each commit as its own input, so a summary reaches only the changelogs of the packages that commit names.

`generate` reads `from..HEAD` for every package. The commits-only plan reads each package from its own last release, per the ADR-0029 amendment: after its highest reachable tag, all history when it was never tagged, nothing while `version`'s release awaits its tag (listed as `awaiting_tag` in `status --json`), the merge-base range when oakum does not tag it, and `from..HEAD` for every package when `--from` is given. A commit counts only for the packages whose range holds it, and a scope naming no package is reported only while every range holds the commit.

Empty `from..HEAD` or a non-empty range that maps to no packages is an error for `generate` (nothing to write). The commits-only **plan** path treats the same empty aggregate as “nothing to release”; that divergence is intentional.

### Writing

The file uses the same writer as `oakum add`: intersection grammar for release levels, knope-aware quoting rules. Pending files already in `.changeset/` are not consulted — overlap becomes ordinary multi-file highest-wins at plan time, matching bumpy's generate ([intent-mechanism composition](../research/intent-mechanism-composition.md)).

## Edge cases

- **Either mechanism off** — refuse; do not write. Commits-only plan input is a different path ([specs/bump-files.md](./bump-files.md) / ADR-0029).
- **No default base ref** — unverified (exit 2); name `--from`.
- **Default base exists but has no merge-base with HEAD** — use that ref as the exclusive base; do not try the next candidate.
- **Ambiguous conventional scope** — on a releasing commit, refuse naming the scope; do not guess an ecosystem.
- **Merge commits** — skipped for path attribution so merging `main` into a feature branch does not credit base-only paths.
- **Root package vs nested paths** — longest-prefix wins; the repository-root package does not steal paths under a nested package directory.
- **`--dry-run` with a successful map** — prints the file body; exit zero; `.changeset/` unchanged.
- **Pending bump files already covering a package** — not skipped today; product preference left open (peers append).

## Testing strategy

- Unit tests: conventional level mapping, ambiguous scope errors, path-fallback longest-prefix and co-located packages, aggregation highest-wins (`commits` module).
- Integration tests (`generate_cli`): both-mechanism gate refusals; scoped write; dry-run writes nothing; path fallback for plain / unscoped messages; empty intent errors; multi-commit highest-wins.

## Open questions

- ~~Whether `generate` may run when change files are off.~~ **Answered by ADR-0029:** no — both mechanisms required; commits-only plan does not write.
- Should `generate` warn or skip packages already listed in pending bump files? Peers do not; preference only ([research](../research/intent-mechanism-composition.md)).

## Change log

- 2026-08-21: initial draft from shipped `oakum generate` / `okm-j1r` and ADR-0029 (v0.1)
- 2026-10-15: the version gate reads the install pin, not `tool-version` (ADR-0038, `okm-muxr`) (v0.1)
- 2026-10-26: only `feat`, `fix` and breaking commits release; scopes naming no package are reported; the commits-only plan reads each package from its own last tag (`okm-1o2d`) (v0.1)
- 2026-11-01: a change to an unversioned package reaches the versioned packages that ship it (ADR-0039, `okm-e9p8.4`) (v0.1)
- 2026-11-01: a revert of a commit in the same range cancels both, for the packages whose range holds both (ADR-0039, `okm-e9p8.3`) (v0.1)
