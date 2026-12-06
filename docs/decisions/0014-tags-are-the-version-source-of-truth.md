# Read the current version from tags; write manifests as output

- Status: accepted
- Date: 2026-08-18
- Deciders: Jace Babin

## Context and Problem Statement

Computing the next version requires knowing the current one. Three places claim to hold it: the package manifest, the git tag history, and a dedicated version file. They disagree exactly when it matters — inside an open version pull request, on a half-merged branch, after a bump that never shipped. Which one does oakum read?

## Decision Drivers

- The question being asked is "what shipped?", and only one of the three candidates records that
- [ADR-0011](0011-stop-at-the-tag.md) already makes the tag the boundary oakum owns
- Prerelease channels are out of scope for v0 ([ADR-0012](0012-scope-v0-to-version-math-and-the-github-layer.md)) but should not be made expensive later
- The failure this project exists to catch — a version bumped that never shipped — has to be detectable

## Considered Options

- **Manifests** — read the version from `package.json` or `Cargo.toml`, compute the next, write it back. What changesets and bumpy do.
- **Git tags** — derive the current version by scanning tags, write manifests as output. What knope does, in `PackageVersions::from_tags`.
- **A dedicated version file** — release-please's `.release-please-manifest.json`, one version per path.

## Decision Outcome

Chosen option: **git tags**. Manifests become output rather than input.

A manifest can be hand-edited, half-merged, or sitting in an unmerged pull request. A tag is the record of what actually shipped, which is the question being asked.

**Read tags reachable from `HEAD`, not every tag in the repository.** `git tag --merged` is the whole difference, and it is one qualifier on one query. Reading all tags means a maintenance branch sees the tags from `main` and computes a version from a release line it is not on. Reading reachable tags means a branch's own history *is* its release line, which is correct on trunk and correct on a maintenance branch without a branching model being built for it. Choose the unqualified query and [idea 0007](../ideas/0007-maintenance-release-branches.md) becomes unreachable without a rewrite.

### Consequences

- Good, because drift detection is the natural invariant rather than a feature: a manifest version above the highest reachable tag means something bumped without shipping
- Good, because prerelease channels stay cheap. The target comes from change files, the counter from the highest matching tag, and nothing derived is ever committed — the design that gives changesets its `pre.json` footguns is committed state, and this has none
- Good, because it deletes a manual step in the release-train workflow: the pull request that bumps `main` to the next minor after cutting a release branch exists only because the version lives in a manifest
- Bad, because it forces a precondition on every consumer. A shallow clone has no tags, so `check` must verify full history and fail loudly rather than concluding "never released" and computing a first version. As of 2026-08-21 every `actions/checkout` in this repository sets `fetch-depth: 0` (`ci.yml` static-analysis, tests, and secret-scan; `audit.yml`; `codeql.yml`). (When this ADR was written two of six did; [ADR-0025](0025-support-one-rust-version.md) dropped the MSRV job; `okm-cga` filled the remaining three.)
- Neutral, because manifests are still written and committed. They stop being *read* as authority, which is invisible until the two disagree

### Empty tag history (amended 2026-08-21)

A successful look that finds zero reachable tags is **never released**. Current version is none. A brand-new repository and a long-lived repository that never tagged are the same observable; there is no third "green-field" outcome.

This is not the shallow-clone case. A clone that did not look remains **unverified** (the precondition above). Never collapse the two.

Do not read the manifest as current because tags are empty. That is the changesets / cargo-release family this ADR already rejected. knope's file overlay is a later hybrid; it is not this decision.

Grounded in [empty tag history](../research/empty-tag-history.md).

### Untagged versions (amended 2026-10-04, `okm-kwra`)

**First `version` applies the bump to the manifest.** From `0.0.0` a patch writes `0.0.1` and a minor writes `0.1.0`; under [ADR-0022](0022-zero-major-versioning.md) a major advances the minor, so it writes `0.1.0` too. From a `cargo init` `0.1.0` a patch writes `0.1.1`. The bump level is how a user picks the first number, `0.0.x` included; no config key restates it. `cargo init` starts at `0.1.0`, which is why `0.1.0` is a placeholder — sources in [empty tag history](../research/empty-tag-history.md). To release a placeholder as-is, add its changelog section.

The 2026-08-21 amendment said first `version` writes `0.1.0` and treated `0.0.0` and `0.1.0` as placeholders. A `0.1.0` that `version` had just written then read as a placeholder, so `release` never tagged it, and a `0.0.1` fell below the rule entirely.

With no reachable tag, a manifest version (build metadata ignored) is one of two cases:

- **Placeholder:** `0.0.0` or `0.1.0`, and the package's changelog has no section for that version. Nothing is owed; the next `version` bumps from it.
- **Pending:** any other version. `check` fails on it as it does on a manifest above its tag, and `release` tags it. Two shapes reach here:
  - a version `version` wrote, which always has a changelog section, whatever its number. The next `version` stacks on it, as it does on a manifest above its tag;
  - a version with no section, hand-set to `0.0.5` or `0.1.1`. `check` names the fix: tag the version you meant. `version` and `ci version-pr` refuse before any write when their plan would bump past it (`okm-r4iy`), and `status` and `ci pr-status` show that plan as blocked from the same look (`okm-0f3j`); a hand-set version the plan leaves alone is `check`'s to report.

A manifest above its highest tag with no section for its version was set by hand the same way, and is refused and reported alike (`okm-olvi`); one with its section was written by `version` and is stacked on. For a placeholder, `version` needs tags only when its changelog has a section for an older version; a fresh package reads them where it can (below) and still versions in a shallow clone. A placeholder hand-set above a tag whose changelog has no such section, including one whose older sections are commented out, collapsed in `<details>`, or bare in a shared changelog, is bumped by `version`; `check` still reports it. Counting those as evidence was rejected: a commented-out example or a sibling's bare heading then sent a package that never released through tag validation, which fails in a shallow clone.

A manifest below its highest tag would bump to a version already released or below one, section or not (`okm-quuq`). `check` reports it in the tag look, and `version`, `ci version-pr`, `status` and `ci pr-status` refuse or block it as a version set by hand, so they read tags whenever their plan bumps a package oakum tags, tagged yet or not. A fresh placeholder is read too, except where the clone cannot hold its tags (*Amended 2026-12-05* below).

**Amended 2026-12-04 (`okm-dnbo.8`):** a placeholder above its tag whose changelog cannot be read is left to each command's role rather than made to agree. `check` refuses it as a version owed a tag, which needs no changelog; `status`, which writes nothing, cannot call the plan unblocked and is unverified; `version` refuses, since the changelog it would write cannot be read. Superseded by the 2026-12-06 amendment below.

**Amended 2026-12-05 (`okm-dnbo.9`):** under change files a fresh placeholder was not checked against tags, so a `0.1.0` below a released `v0.2.0`, as after reverting a first release, was bumped to `0.1.1` and caught by `check` alone. Its tags are now read too, and a placeholder below its tag is refused and reported as any other manifest below its tag. When every package the plan bumps is a fresh placeholder, why the tags cannot be read decides what follows:

- **No history to compare** (no commit, or git cannot open the repository): the plan goes ahead, as there is no tag to fall below. Any other failure to ask whether HEAD has a commit is unverified.
- **A clone missing tags** (shallow, or a remote set not to fetch them): the plan goes ahead, and stderr says the tags were not read, so the first release still works in a shallow CI checkout.
- **Any other clone**: the tags are read, and a read that fails (two versions on one commit, a bare tag several packages could own, a tag naming no package, git failing) is unverified, as for any plan. A readable tag above the manifest can sit behind any of these, so going ahead would bump below it unseen; `check` already reports them.

A sibling's bare heading still does not make a package unfresh, but a fresh package beside the sibling's ambiguous bare `v0.0.1` tag, which versioned because its tags were never read, is now unverified until the tag names its package. Measured with git 2.56.1 on a one-crate cargo repository, complete clone, 0 or 50 tags alike: `version` runs 8 git processes it did not, about 57 ms on a debug build (103 → 160 ms, best of 5); `status`, which already read the tags, runs 2 more (17 → 19). Versioning from the tag (writing `0.2.1`) instead of refusing was rejected: it writes a number the manifest never held, where every other version that disagrees with its tags is refused.

**Amended 2026-12-06 (`okm-dnbo.14`):** `version` writes the changelog of every package its plan bumps, so a planned changelog that cannot be read (not a file, not UTF-8, a dangling or escaping symlink) leaves `status` unverified, exit 2, whatever the package's tags. `version` is unverified too and stops before any write, except that it still refuses a version below its tag (exit 1), naming the changelog as well. The 2026-12-04 split let `status` clear a plan with such a changelog whenever the tags made the hand-set question moot, a placeholder untagged or at its tag or any package at its tag, while `version` then refused it at the write. `check` reports these as before. `unread_planned_changelogs_by_command` in `tests/it/version_cli.rs` pins it.

A changelog section is the signal because every entry `version` writes has one: the builtin entry's heading is `## <version>`, and `version` refuses a configured template whose heading it cannot read back (`okm-vf53`). A readable heading is `## <version>`, `## [<version>]`, `## v<version>` or `## <name>@<version>`; in a changelog more than one versioned package writes, only `## <name>@<version>` is a package's section, and `version` writes that shape there (`okm-x1pr`). The section is also read from the working tree beside the manifest without walking history, and `release` already reads it for the release body. Asking whether the manifest changed in a reachable commit would give the same answer in most repositories but needs a history walk, which a moved package or a squashed import defeats.

### Confirmation

It would have caught the review-cycle 0.14.0 state observed the morning this was decided: version bumped, release drafted, no tag. Under a manifest-as-truth model that state is indistinguishable from a completed release.

## Pros and Cons of the Options

### Manifests

- Good, because it is what the two closest reference tools do, so it is the least surprising
- Bad, because the authority is a file anyone can edit, and the tool cannot tell an intentional hand-edit from a bad merge
- Bad, because prerelease support then requires committed state to track the channel and counter

### A dedicated version file

- Good, because it separates the authority from the manifest, so hand-edits to `package.json` cannot confuse it
- Bad, because it is committed state with all of the manifest's failure modes and none of its other uses
- Bad, because it is a file oakum would own and users would have to understand, which [ADR-0004](0004-derive-facts-configure-preference.md) argues against when the fact is already derivable

## More Information

- [idea 0004](../ideas/0004-tags-as-the-version-source-of-truth.md) — the exploratory note this promotes, kept for its prerelease-channel design notes
- [ADR-0010](0010-derive-cascade-from-declared-ranges.md) reasons about the dependent's "published" range. Under this decision that means the range as of the last reachable tag, not as of the working tree — and those differ inside an open version pull request
- [ADR-0007](0007-pin-the-tool-version-in-config.md) — the self-hosting circularity: oakum's own version must come from a tag it has not yet cut
- knope's `PackageVersions::from_tags` is the reference implementation
- [empty tag history](../research/empty-tag-history.md) — knope, semantic-release, changesets, cargo-release, and release-plz on a full clone with no tags (`okm-coc`)

**Settled 2026-08-21:** how reachable tags are parsed is [ADR-0030](0030-derive-read-tag-shapes.md).

**Settled 2026-08-21 (`okm-coc`):** a successful look with zero tags is never released. See *Empty tag history* above. The remaining work is implementation: `version` must not write when the manifest is already above `0.1.0`; `check` must fail and name that case; `okm-tur` must stop treating untagged-and-ahead as "not drift." *Untagged versions* (2026-10-04) replaces the `0.1.0` threshold for `check`, `release` and `version`.

**Settled 2026-10-04 (`okm-kwra`):** which untagged versions are owed a tag. See *Untagged versions* above.

**Amended 2026-10-27 (`okm-x1pr`):** a section in a shared changelog speaks only for the package its heading names. Two packages in one directory (a crate and an npm package) write one `CHANGELOG.md`, and a bare `## 0.3.0` there made a hand-set sibling at 0.3.0 read as one `version` wrote, and gave both releases the first matching entry as their body. Shared means another package oakum versions or tags has the same changelog path, so a private sibling it manages on neither axis leaves the file the crate's own. A bare heading for the package's version in a shared changelog, as earlier releases wrote, may be either package's, so it is neither a section nor its absence: `version`, `ci version-pr`, commits-only planning and `release` refuse with the heading to write, and `check` reports the version as set by hand, until the heading names its package. Naming it in a later commit leaves the bare heading at the commit that set the version, where it still may be a sibling's, so `release` asks for that tag to be cut by hand. A heading inside an HTML comment or a `<details>` block is no section either: one is invisible and the other collapsed, and a `<details>` block runs to its `</details>`, not to the blank line where `CommonMark` ends the HTML block. One left open hides every later heading, so whether a section is there cannot be told: the changelog is refused, naming the block and its line, rather than read as if the block were absent. Matching a section against the entry `version` would render was rejected: the read paths do not have the consumed bump files.
