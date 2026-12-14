# Task tracking

Use `tm`. Run `tm guide` for how to find, start, record and finish work, and `tm prime` for the state a session starts from.

`.config/tm.toml` maps this repository to a Workspace that lives outside it, under `~/.tm`; nothing tm writes lands in git. A new machine restores the Workspace from an export: `tm export` on one machine, `tm import` on the other, then stop using tm on the first until they sync, or both hand out the same next keys. For Claude Code to start each session from `tm prime`, run `tm setup claude` once from your own terminal; it shows its hooks and writes them to `.claude/settings.local.json` on your yes.

Issues before OKM-708 came from beads (2026-12-14). Each one's description ends with `Beads id: okm-xxxx`, so the ids that commits, ADRs and code comments cite are found by `tm list okm-xxxx --all`. Beads' type and a deferred status survive as `beads-type:` and `beads-status:` labels. Cite a beads id in prose, never in a `Closes` line: `tm git scan` reads keys without regard to case, so `Closes okm-707` finishes OKM-707, whatever that beads id named.

## Versions, branches, and order

Four facts about an Issue live in four places: a version label says what it does to a user, a parent says which branch it rides, a link says what comes first, and priority says how urgent it is. Rationale and sources: [research/version-lines-and-backport-labels.md](../research/version-lines-and-backport-labels.md).

### Version labels

Labels are `<dimension>:<value>`: a version label is `version:` followed by the table's value (`version:patch`, `version:0.13.0`, `version:none`), `kind:regression` sits beside one, and `area:docs` or `area:process` is optional. `tm list labels:version:0.21.0` selects one.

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

Label at triage; re-label when a decision picks the costlier outcome. A review finding that would change output becomes an Issue with a label, not an inline fix. Epics and branch parents carry no version label; their children do. A `none` file's note never reaches the changelog: write it for the reviewer, not the release. Never let a `patch` note describe a new refusal.

### Branches and parents

A branch is the unit of review and of history: one theme, sized so a reviewer reads one thing, squash-merged as one commit. Name it `<type>/okm-<n>-<theme>` after the Issue it carries (`fix/okm-707-typed-reads` for OKM-707), with the conventional type (`feat`, `fix`, `perf`, `refactor`, `test`, `chore`, `ci`, `docs`), or `<type>/<theme>` when it carries none.

A branch that carries several Issues has a **parent Issue** (`tm create --type task`, members moved under it with `tm edit <key> --parent <parent>`); the parent's key is the one in the branch name, `tm list parent:<parent>` is the branch's checklist, and its description grows into the PR body. A single-Issue branch needs no parent. Reserve `epic` for a finding set or a rollout, not for a branch.

Follow-ups go to the standing successor, never to the branch in flight: a started parent takes no new children. A parent finishes only when `tm list parent:<parent>` is empty; anything left moves to the successor first.

A new finding joins the not-yet-started parent whose branch already edits its file; when that parent is started, or the finding cannot ride its branch, the finding takes a `relates to` link to it instead. A standalone Issue is for work no unfinished parent touches. `tm list <path-or-key>` matches titles, descriptions and comments, so confirm the path or key in each hit before relying on it.

The type says what kind of change the branch is; the version label says what it does to a user. A `fix/` branch can need a minor bump.

### Order and urgency

- **Links** say which branch comes first (`tm link <earlier> blocks <later>`, parent to parent); `tm ready` lists only unclaimed `todo` Issues no open Issue blocks, and `tm list is:blocked` shows the rest. When a held Issue's trigger is itself an Issue, that is a `blocks` link, not triage.
- **Priority** is urgency across the backlog, not order within a branch: `urgent` a hotfix now; `high` the next branch opened; `medium` must ship in the version it is labeled for; `low` scheduled under a parent; `none` may slip a version. Work not yet scheduled waits in `triage`, which `tm ready` leaves out.
- **Decision Issues** finish on a pointer: the ADR amendment or spec line that recorded the answer.

### Merging, releases, and hotfixes

- Patch and `none` branches merge whenever green; neither opens a minor window. A patch rides the pending patch release, a `none` adds nothing to it.

- **Merging the first minor branch opens the window for that minor.** From then on every merge rides it, and the window closes by merging the version PR. Open it on purpose, when the rest of the minor is close.

- A version accumulates as many branches as merge before it ships; a branch never mixes a patch note with a minor one, so each stays separately shippable.

- **A hotfix is a patch Issue that is a regression from the last tag, a security issue, or a defect with no workaround (`kind:regression` labels the first), on its own `fix/` branch, merged ahead of the queue, followed by merging the version PR.** With minor work already merged, ship the minor early instead; the rest of its plan rolls forward. A maintenance line off a tag is not planned until a user cannot leave a release; the shape it would take is sketched in [ideas/0007](../ideas/0007-maintenance-release-branches.md).

- When a minor ships, its label retires: open Issues still carrying it move to the next minor, and finished ones keep it as the record of what shipped.

  ```sh
  tm list labels:version:0.5.0 --json | jq -r '.data.issues[].key' \
    | xargs -I{} tm edit {} --label version:0.6.0 --remove-label version:0.5.0
  ```

### At ship and merge

At ship, `mise run check && mise run test`, then the publish commit, whose body names each Issue the branch finishes as `Closes OKM-<n>`, and `tm move <key> in_review` for each (pr-kit's ship does this step). After the merge and a fetch, `tm git scan` moves each Issue a `Closes` line names on the default branch to `done`, with a comment naming the commit and pull request.
