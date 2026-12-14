# AGENTS.md

Oakum is a release tool: version math, changelogs, tags, and GitHub releases across npm and Cargo workspaces. The differentiator is graph-derived dependent bumping — see `README.md` for why libraries and delivery artifacts need opposite rules.

`mise run check` and `mise run test` are the local gates. CI runs both, plus `mise run scan-secrets`, `mise run audit`, and check, audit and test again on Windows; on a pull request it also runs `cog check` over the branch's commits and `mise run oakum -- check --strict`. The bot's own version pull request skips the oakum check, the secret scan and the Windows jobs, and a pull request that changes only `docs/`, `.beads/` or Markdown outside `crates/` passes the Windows jobs without running them. [self-hosting.md](docs/contributing/self-hosting.md) covers the oakum steps.

## Rules that override defaults

Always-loaded copy of [docs/contributing/invariants.md](docs/contributing/invariants.md) — `@` / agent includes do not expand markdown links.

**Every command writes only the files it owns.** No git hooks, no git config, no edits to `AGENTS.md` or `CLAUDE.md`, no CI workflow files, no commits that were not requested. `version` owns the manifests it bumps, the lockfile entries those bumps invalidate, and declared `extra-files` for bumped packages; nothing else touches those. Anything else is printed, never performed. `check` is pure — it reports drift and names the fix.

**Discovery must be read-only.** `cargo metadata` without `--no-deps` writes a `Cargo.lock` into a lock-free crate, and `pnpm exec` performs an install. Neither belongs on a read path.

**Never collapse "we didn't look" into "it's fine."** Verifications report three outcomes. A tag whose downstream workflow could not be confirmed is `unverified`, not `ok`. Say it where a caller can read it, and pin it: for a command whose contract is "I checked X", a test drives the run that could not check X and asserts it reads differently from the run that checked and found nothing.

**A new test proves nothing until it has failed.** Revert the fix on a copy and watch the test go red before shipping; one that passes either way is reading something other than the fix. Two green tests here were doing exactly that — one asserting an exit code an unrelated look already produced, and one whose identical bytes left git on its racily-clean path, so it held with or without the change.

**Config expresses preference; facts are derived.** Before adding a config key, establish that it describes a preference rather than something readable from the repository. A key that restates the dependency graph will rot.

## Project defaults

- Work is tracked in tm; `okm-xxxx` ids in history are beads ids, which `tm list okm-xxxx --all` finds. Details: [docs/contributing/task-tracking.md](docs/contributing/task-tracking.md).
- An Issue carries a version label for what it does to a user (`version:patch`, `version:` and the next minor, `version:none`; `kind:regression` beside it when the last tag worked). A branch is named `<type>/okm-<n>-<theme>` after the Issue it carries, or after a parent Issue when it carries several, and is `<type>/<theme>` when it carries none; order is a `blocks` link, urgency is priority. Details: [docs/contributing/task-tracking.md](docs/contributing/task-tracking.md).
- The agent skill, [`crates/oakum/skills/oakum/SKILL.md`](crates/oakum/skills/oakum/SKILL.md), describes commands, flags, exit codes and `--json` fields; a branch that changes one it describes updates the skill too. Tests catch a name that no longer exists, not a behavior that changed.
- Commit messages: `type(scope): summary`. Details: [docs/contributing/conventions.md](docs/contributing/conventions.md).
- This repo dogfoods oakum with change files and conventional commits both on. A PR that changes published `oakum` behavior needs a bump file (`mise run oakum -- add …`); the plan reads only bump files, and a branch whose commits under `crates/oakum` all release nothing (`test:`, `refactor:`, `chore:`, …) needs none. Any other branch touching `crates/oakum` needs one, `oakum: none` when nothing user-visible changed; take the level from the version-label table, not from the level `check` suggests or `oakum generate` writes. Details: [docs/guide/coverage.md](docs/guide/coverage.md).

## More detail

- Contributor map: [docs/contributing/index.md](docs/contributing/index.md)
- Crate layout and split triggers: [docs/contributing/structure.md](docs/contributing/structure.md)
- Documentation discipline: [docs/contributing/documentation.md](docs/contributing/documentation.md)
- Docs layout (decisions, specs, research, ideas, guide): [docs/README.md](docs/README.md)
- Decision records (check before proposing something already decided against): [docs/decisions/](docs/decisions/)
- Pull requests: [docs/contributing/pull-requests.md](docs/contributing/pull-requests.md)
- Commits and branches: [docs/contributing/conventions.md](docs/contributing/conventions.md)

<!-- tm:start -->
This repo tracks its work in tm. Run `tm guide` for how to work with it.
<!-- tm:end -->
