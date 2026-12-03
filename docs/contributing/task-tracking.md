# Task tracking

Use `bd` (beads). Run `bd prime` for the command reference and session protocol.

Run `mise run setup` after cloning. A fresh clone has no beads database — `.dolt/` and `*.db` are gitignored. Setup runs `bd bootstrap` only when `bd` is on PATH and `bd list` reports `no beads database found`, then installs lefthook. When `BD_SYNC_REMOTE` is set in `.beads/.env`, bootstrap clones that remote; without it, it creates a fresh local database. Missing `bd`, or a `bd list` failure that is not that miss, still installs lefthook.

Prefer `bd bootstrap` to `bd init` generally. Bootstrap leaves `core.hooksPath` unset and `AGENTS.md` untouched; `bd init` sets the former — making git bypass lefthook silently — rewrites the latter, and commits with a message `cog verify` rejects. `core.hooksPath` must stay unset: `lefthook.yml` calls `.beads/hooks/*` directly, and `mise run check` fails if the setting reappears.

Do not run `bd setup codex`. This repository is worked in Claude Code; that command writes a `.codex/` directory and an `.agents/` skill nobody here reads. Both `bd init` and `bd setup codex` also append a managed block to `AGENTS.md` — strip it and keep the thin index.

## Versions, branches, and order

Four facts about a bead live in four places: a version label says what it does to a user, a parent says which branch it rides, a dependency says what comes first, and priority says how urgent it is. Rationale and sources: [research/version-lines-and-backport-labels.md](../research/version-lines-and-backport-labels.md).

### Version labels

Labels are `<dimension>:<value>`: a version label is `version:` followed by the table's value (`version:patch`, `version:0.13.0`, `version:none`), `kind:regression` sits beside one, and `area:docs` or `area:process` is optional. The prefix is what lets `bd query` select them: bd 1.3 reads a bare `label=none` as "has no labels".

The contract oakum keeps is the exit outcome ([ADR-0034](../decisions/0034-exit-two-for-unverified.md)), the `status --json` document ([ADR-0016](../decisions/0016-emit-release-state-render-it-never-deliver-it.md)), and the `check --json` document ([ADR-0036](../decisions/0036-report-the-whole-check-run-as-data.md)), which joins the surfaces the `patch` row holds unchanged. Stderr wording is not promised, so `check`'s finding wording is unpromised with it. SemVer requires nothing below 1.0.0, so this line is oakum's own; [ADR-0022](../decisions/0022-zero-major-versioning.md) makes `0.y` the breaking-or-feature slot.

| Label | Means | Bump file |
|---|---|---|
| `version:patch` | a fix, or a stderr-only diagnostic; every exit outcome and every stdout/`--json` byte unchanged on inputs that work today. A correction to a `--json` field that has never appeared in a release is patch too ([ADR-0016](../decisions/0016-emit-release-state-render-it-never-deliver-it.md)); a shipped field is not | `oakum: patch` |
| `version:0.5.0` (the next minor) | something new that breaks nothing: a new refusal on an input that failed before, a new look, a new stdout or `--json` field, a new command or flag | `oakum: minor` |
| `version:0.5.0` (the next minor) | a breaking change: a changed exit outcome, a removed or renamed field, a refusal on an input that worked. The file level stays `major`; zero-major renders it as the same minor version | `oakum: major` |
| `version:0.6.0` (the minor after next) | minor- or major-class work held because its trigger (a reader, a consumer, a dependency) has not fired | as above, later |
| `version:none` | internal, tests, CI, docs, wording | none when the branch's commits that reach `crates/oakum` all release nothing (`test:`, `refactor:`, `docs:`, …); otherwise `oakum: none`, even where `check` suggests a level from a `fix` commit |
| `kind:regression` (beside a version label) | worked in the last tag, measured against it; the description names the tag | — |

"Works today" means the command produced a result a user could use, so repairing output nobody could use — a printed workflow that cannot run — is patch. A patch never moves an input to a worse outcome: exit 0 never becomes nonzero, and exit 2 (`unverified`) never becomes exit 1. A look that stops being `unverified` and can now refuse is a new refusal on an input that failed before, the minor row.

This repository runs `versioning = "zero-major"` (`.changeset/_config.toml`): a `major` bump file still names a breaking change and still lands under `### Changed`, but below 1.0.0 it advances the minor component, so breaking and compatible changes share one version label ([ADR-0022](../decisions/0022-zero-major-versioning.md)). Graduating is a config edit in the pull request that cuts 1.0.0, per package where a workspace needs it (ADR-0022, *Graduating to 1.0.0*); the trigger is SemVer's, a contract users depend on, and the call is an ADR amendment. From 1.0.0 the `major` row gets its own version label, the patch and minor rows become SemVer's own rules rather than oakum's, and the contract surface is unchanged: stderr wording stays unpromised.

Label at triage; re-label when a decision picks the costlier outcome. A review finding that would change output becomes a bead with a label, not an inline fix. Epics and branch parents carry no version label; their children do. `bd create --parent` copies a parent's labels onto the child and re-parenting copies nothing, so a label on a container leaks one way only. A `none` file's note never reaches the changelog: write it for the reviewer, not the release. Never let a `patch` note describe a new refusal.

### Branches and parents

A branch is the unit of review and of history: one theme, sized so a reviewer reads one thing, squash-merged as one commit. Name it `<type>/okm-<id>-<theme>` with the conventional type (`feat`, `fix`, `perf`, `refactor`, `test`, `chore`, `ci`, `docs`), or `<type>/<theme>` when it carries no bead.

A branch that carries several beads is a **parent bead** (`bd create --type=task`, members re-parented with `bd update <id> --parent=<parent>`); the parent's id is the one in the branch name, `bd ready --parent <parent>` is the branch's checklist, and its description grows into the PR body. A single-bead branch needs no parent. Reserve `epic` for a finding set or a rollout, not for a branch.

Follow-ups go to the standing successor, never to the branch in flight: a claimed parent takes no new children (a convention; `bd create --parent` does not refuse). A parent closes at ship only when `bd list --parent <parent> --status open,in_progress,blocked,deferred --limit 0` is empty (`open` alone hides the other three); anything left is re-parented to the successor first.

A new finding joins the unclaimed parent whose branch already edits its file; when that parent is claimed, or the finding cannot ride its branch, the finding takes a `related` edge to it instead. A standalone bead is for work no unfinished parent touches. Before unparenting a bead, look for a parent whose description already names it as a child. Both are a description search (`bd search` matches only titles and ids); it matches substrings, so confirm the path or id in each hit's description:

```sh
bd list --status open,in_progress,blocked,deferred --desc-contains <path-or-id> --limit 0
```

The type says what kind of change the branch is; the version label says what it does to a user. A `fix/` branch can need a minor bump.

### Order and urgency

- **Dependencies** say which branch comes first (`bd dep add <later> <earlier>`, parent to parent). `bd ready --parent <parent>` is a branch's checklist; the top-level `bd ready` hides only what a dependency blocks, since a parent relation blocks nothing. The earlier parent closes at ship, before its merge, which is what makes the later one ready. When a deferred bead's trigger is itself a bead, that is a dependency, not `bd defer`.
- **Priority** is urgency across the backlog, not order within a branch: P0 a hotfix now; P1 the next branch opened; P2 must ship in the version it is labeled for; P3 scheduled under a parent; P4 may slip a version.
- **Decision beads** close on a pointer: the ADR amendment or spec line that recorded the answer.

### Merging, releases, and hotfixes

- Patch and `none` branches merge whenever green; neither opens a minor window. A patch rides the pending patch release, a `none` adds nothing to it.

- **Merging the first minor branch opens the window for that minor.** From then on every merge rides it, and the window closes by merging the version PR. Open it on purpose, when the rest of the minor is close.

- A version accumulates as many branches as merge before it ships; a branch never mixes a patch note with a minor one, so each stays separately shippable.

- **A hotfix is a patch bead that is a regression from the last tag, a security issue, or a defect with no workaround (`kind:regression` labels the first), on its own `fix/` branch, merged ahead of the queue, followed by merging the version PR.** With minor work already merged, ship the minor early instead; the rest of its plan rolls forward. A maintenance line off a tag is not planned until a user cannot leave a release; the shape it would take is sketched in [ideas/0007](../ideas/0007-maintenance-release-branches.md).

- When a minor ships, its label retires: open beads still carrying it move to the next minor, and closed ones keep it as the record of what shipped.

  ```sh
  unfinished=open,in_progress,blocked,deferred
  bd list --label version:0.5.0 --status $unfinished --limit 0 --json | jq -r '.[].id' \
    | xargs -I{} bd update {} --add-label version:0.6.0 --remove-label version:0.5.0
  ```

### At ship

Close the branch's beads and its parent (no open children), `mise run check && mise run test`, `bd dolt push`, then the publish commit. Beads close at ship, not at merge. `bd close` writes Dolt state only: bd 1.3.0 leaves the `interactions.jsonl` audit sidecar off (`audit.enabled` defaults to false), the tracked copy was retired once `bd history` was measured to hold everything it did, so nothing lands in git at close and `bd history <id> --events` is the record.
