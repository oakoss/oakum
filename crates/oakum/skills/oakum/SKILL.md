---
name: oakum
description: >
  Use when a change to a repository released with oakum needs a bump file,
  when `oakum check` fails or reports uncovered packages, or when setting up or
  upgrading oakum. Covers running oakum's commands and the judgment calls they
  leave to you: the release note's wording and the bump level.
metadata:
  purpose: >
    Teach an agent to drive oakum's commands and make the two calls oakum
    cannot: whether a release note reads well, and whether a bump level matches
    what users see.
  type: core
  library: '@oakoss/oakum'
---

# oakum

oakum derives which packages a change releases, the versions they get, and what cascades to their dependents. Do not work any of that out yourself from a diff: the commands below compute it from the commits and the dependency graph, and a guess made from reading the code will disagree with them. Your part is judgment: the release note's wording, and whether the bump level matches what users of the package will see.

Every command exits 0 when it is satisfied, 1 when it refuses (the message names the fix), and 2 when it could not decide, such as in a shallow clone. An exit of 2 is never a pass: fix what it names and run the command again.

## Record a change

Commit the change with a conventional message: `fix` asks for a patch, `feat` for a minor, and a `!` after the type or a `BREAKING CHANGE:` footer for a major; any other type (`refactor`, `perf`, `chore`) releases nothing. What comes next depends on `change-files` and `conventional-commits` in `.changeset/_config.toml`, both on unless set to `false`:

- **Both on.** Run `oakum generate`. It reads every conventional commit on the branch and writes one bump file under `.changeset/`; `oakum generate --dry-run` prints it without writing. On a branch that already has a bump file, run `oakum generate --from <commit>`, naming the commit before this change, so earlier changes are not noted twice.
- **Only `change-files` on.** Write the bump file with `oakum add --packages <name>:<level> --message <note>`, covering the packages `oakum check --strict` names as uncovered. Inside a note, use `####` or bold text for a sub-heading: a `#`, `##` or `###` heading that is not one of Keep a Changelog's sections is refused, since it would split the changelog section.
- **Only `conventional-commits` on.** There are no bump files: the commit is the release intent, so its type is the level and its subject, after the type, is the release note. Make the judgments below on the commit instead.

When `oakum generate` reports `no package bumps detected`, the change releases nothing unless `oakum check --strict` names a package as uncovered; cover only those.

Then edit the bump file this change produced, never one from another change, and decide:

- **The note.** It becomes the changelog entry of each package the file gives a level, read by someone months from now who never saw this branch; oakum writes the entries for dependents it releases. Say what changed for a user of the package and what they must do, not how the code changed. Rewrite the generated text when it does not.
- **The level.** `patch` changes nothing a user relies on, `minor` adds without breaking, and `major` breaks something a user relied on: a removed or renamed item, a changed output, a refusal of input that used to work. The commit type chose the generated level; change it when the user-visible effect differs. Keep `major` for a break even on a 0.x package: with `versioning = "zero-major"` oakum advances the minor for it.
- **The other packages.** Do not add a package only because it depends on one that changed: oakum releases dependents itself, from the dependency graph. When `oakum check --strict` names a package as changed but uncovered, judge it by its own users. If they see no change (it only follows a renamed call, say), cover it with `<name>: none` in the same bump file; otherwise give it the level its users see. A level `oakum check` suggests comes from the commit type, not from that judgment. A change inside a pnpm project with no `version` names the packages that take it, `cli (npm): changed (via glue)`: cover those, since the project itself has no version to bump.

Commit the bump file on the same branch as the change: a pull request sees only what is committed, so `oakum check` warns about a bump file that covers a package on disk but not in `HEAD`. Never edit a version, a changelog, or a lockfile yourself: `oakum version` writes them from the bump files.

## Verify

Run `oakum check --strict`, as the workflow CI runs it does. It fails on anything `oakum version` would refuse and on any changed package no bump file covers; plain `oakum check` reports uncovered packages but still exits 0. `oakum check --strict --explain` also shows each bump and whether each dependent cascades and why.

When the ref in `oakum check --from <ref>`, or any command's, is one git lacks, the command exits 1 for a range, an option, a revision git cannot read, or a name with a "did you mean" remote branch, and outside a shallow clone for any other unknown name or steps past the history of a local name or full commit id git has (fix the ref); it exits 2 for a remote's branch or a full commit id not fetched yet, or in a shallow clone any other ref (run the fetch the message names). A ref naming a file or tree (`main:package.json`), a submodule's commit, or a reflog entry past the log's end (`HEAD@{99}`) exits 1. No default base exits 2 in `check`, `generate` and `ci pr-status`: name one with `oakum check --from <ref>`.

An exit of 0 means each changed package is covered, not that its level still fits: a breaking commit added after a `patch` bump file still passes. After adding commits, check the level against them again. The warning about a bump file not in `HEAD` also exits 0.

For a machine-readable view, read `oakum status --json`. Its exit code stays 0 even when the plan cannot be versioned, so read the document:

- `.blocked[]`: each problem `oakum version` would refuse, as `.blocked[].reason`, `.blocked[].package`, and `.blocked[].detail`. Empty means the plan can be versioned.
- `.uncovered[]`: changed packages no bump file covers.
- `.packages[]`: the planned releases, as `.packages[].name`, `.packages[].from`, `.packages[].to`, and `.packages[].bump`.

`lockfile_look` says whether `status` compared the workspace's `pnpm-lock.yaml`, or its Yarn 2+ `yarn.lock`, with the manifests (`ran`, `failed`, `not-asked`). `ran` with `lockfile` null means there was no such lockfile to compare: neither `status` nor `check` compares an npm `package-lock.json`, since `npm ci` installs from a stale one, and a Yarn 1 `yarn.lock` records no workspace project. With `ran`, a non-empty `lockfile_unread` lists entries it could not compare; with `failed`, `lockfile_failure` says why the comparison could not run. `check` reports both as unverified (exit 2), and the plan may miss what they changed. A non-empty `lockfile_drifted` lists entries that disagree with their manifest or catalog, which `check` refuses (exit 1) until `pnpm install` or `yarn install`, run beside `lockfile` (the lockfile found, set too when `lockfile_look` is `failed` after finding it), updates it; `version` does not refuse them. `status` says all of these on stderr too, and exits 0. In a Yarn 2+ workspace, `version` rewrites `yarn.lock` the way Yarn would. In an npm workspace, `version` rewrites `package-lock.json` (or `npm-shrinkwrap.json`) the way npm would, naming any entry it leaves with `npm install` as the fix.

oakum reads an npm or Yarn workspace from its `package.json` `workspaces` field, by that manager's own rules, without running pnpm; a pnpm or Bun workspace is still read through pnpm. Run from inside a member, it finds the workspace root that manager would. The manager is the one the nearest `packageManager` names; without one, lockfiles of more than one manager in the nearest directory holding any are refused, even beside a `pnpm-workspace.yaml`; otherwise it is pnpm when a `pnpm-workspace.yaml` sits in the start directory or above it, else the manager of that one lockfile, else npm. Each of these exits 1 with a message naming the cause:

- a `packageManager` that is not a string or names none of pnpm, npm, Yarn and Bun; or Yarn with no major version (`yarn`, `yarn@stable`) and no `yarn.lock` to tell Berry from Classic;
- lockfiles of more than one manager in one directory, with no `packageManager`;
- a `yarn.lock` in neither Yarn's format, when no `packageManager` names a Yarn version;
- a `package.json` or lockfile that is not a regular file; a `bun.lock` or `bun.lockb` that is a directory is passed over, as Bun does, and a root `package.json` that is a FIFO exits 2, since reading it would wait forever;
- a `workspace:` range in a field npm or Yarn Classic would install;
- a `workspaces` field that is neither a list nor `{ packages }`, or a pattern using glob syntax oakum does not support or, on Windows, a drive (a pattern matching nothing is fine);
- two workspace packages of one name, a `name` or `version` that is not a string, a `private` that is neither a boolean nor `null`, a member that is the workspace root itself, or a workspace in which no package has a `version`;
- under Yarn, a start below a workspace whose `workspaces` do not list it; under Yarn Berry, a link that leads `workspaces` back into, or above, a directory it already passed through; under Yarn Classic, a workspace root whose `private` is not truthy.

A working directory oakum cannot read exits 2 in every command that looks for the repository.

A symlink to a file that does not exist, or whose target runs through a regular file, where `oakum version` needs a file (a released package's `CHANGELOG.md`, a declared extra file, or a bump file), is a problem to fix: `version` and `check` exit 1 naming the link and its target, and `status` lists it under `.blocked[]` (a bump file's exits 1 in `status` too). Point the link at a file or remove it. A dangling `CHANGELOG.md` of a package the plan does not release is no finding. A dangling link where oakum looks for its install pin (`package.json`, a mise file, a local action, or their directories, `.github/workflows` included) makes every command that reads the pin, `release` included, exit 1 naming the link and its target; `init` and `migrate` still write first. A workflow file in `.github/workflows` that is a symlink is skipped whatever it points to, with a stderr line naming it: GitHub Actions does not follow it, so no pin behind it runs. In a checkout without symlinks, where git writes the link as a file holding the target path, the file is skipped the same way when git's index records it as a symlink and the file still holds that link's target, whatever that text reads as. A released pnpm package whose `package.json` became a dangling link is refused (`check` exit 1, and `version` and `status` too when a bump file names it), not read as removed. A `Cargo.toml`, `pnpm-workspace.yaml`, or `package.json` (unless a `pnpm-workspace.yaml` at the root or above it lists it as a package) that links to nothing, at the root or between the working directory and it, makes every command that discovers the workspace exit 1 naming the link, as does a Cargo member's `Cargo.toml`, a member directory `[workspace] members` names without a glob (a file there too), and `.changeset/_config.toml`. A symlink loop (or a chain of more than 40 links), a link out of the repository, or an absolute link is handled as a link to nothing wherever oakum meets one: refused naming the link and what to change, `status` listing it under `.blocked[]` where `version` needs the file, and no finding at the changelog of a package the plan does not release. An absolute link to a file inside the repository still works where oakum resolves the path itself or a package manager reads it: `.changeset/_config.toml`, a template or `oakum version --notes-file`, a `[workspace] members` directory, and `pnpm-workspace.yaml`. The link named is the one the read stopped at, not a working link before it. A `[workspace] members` entry written as `../…` or an absolute path that links to nothing is refused the same way, and a version above its tag whose changelog is a broken link names the link rather than calling the version set by hand. A path oakum could not read for any other reason, such as a permission error (behind a working link too) or a `Cargo.toml` cargo could not open, exits 2, `init` and `migrate` included; a bump file oakum cannot read exits 1 whatever the cause.

A bump file or commit scope naming a package the workspace lacks says what oakum can see of it: a pnpm project of that name with no `version`, or, in a directory named for it beside the other members, a `package.json` that links to nothing, by a relative or an absolute link (pnpm then lists no project), or a `package.yaml` / `package.json5` oakum does not read, the last two as possible causes. A bump file keeps its typo-or-removal advice beside a guess. In `oakum status --json`, a commit scope's cause, when found, is the `cause` of its entry under `unresolved_scopes`.

oakum reads a pnpm project's `package.json` only. When a workspace has a project whose manifest is a `package.json5` or `package.yaml`, a change that must travel up the npm graph (from an unversioned package or a `pnpm-lock.yaml` entry) makes `check`, `status`, `version` and `generate` exit 2 naming that manifest, whatever the commit's scope. Any npm release does the same in `check`, `status`, `version` and `migrate` (before `migrate` writes anything), since a release cascades past such a project to the versioned packages above it; converting it to `package.json` resolves it. Two packages that take each other through pnpm projects with no `version` make every command that plans exit 1, naming both; dropping a link that closes the loop resolves it. `check` also says its `pnpm-lock.yaml` importer was not compared, without changing its exit, and `status` lists it in `lockfile_unread`.

## Which release is Latest

A release `oakum release` creates takes GitHub's Latest only when no release holds it or the holder is an earlier version of the same package, and never as a prerelease. For a stable release, `release` says on stderr when another package or an unrecognized tag holds Latest, or when it could not read the holder; the release is still created, so none of these is a failure, and no config key changes the rule. `gh release edit <tag> --latest` moves Latest to the release `<tag>` names, and later stable releases of its package then keep it. Latest is what `releases/latest/download/…` URLs follow, so move it only when the user asks.

## Set up and upgrade

To adopt oakum, run `oakum init` and do each `next:` step it prints, including pinning oakum's version (without a pin, `oakum check` and the release commands, such as `oakum add`, `oakum generate`, and `oakum version`, exit 2). Add the workflow it prints (`oakum workflow` prints it again), commit, and run `oakum check --strict`. In a JavaScript workspace that workflow installs and runs the `@oakoss/oakum` devDependency with the package manager discovery chooses: pnpm, npm, or Yarn. To come from another release tool, run `oakum migrate` and work through the steps it lists under `remaining`; a converted note keeps its headings, and one `oakum check --strict` would report is listed there, after any bump file naming a package the workspace lacks.

A pull request that raises oakum's version needs nothing more. Run `oakum upgrade` only when `oakum check` or a warning says a file oakum generated is out of date, and commit what it changes to that same pull request. When oakum cannot read `.changeset/_schema.json` or `.changeset/README.md` (a permission error, or a link into a directory it may not search), `check` says so as unverified and its `schema` look reads `unverified` in `oakum check --json`, without changing the exit code; a schema behind a link oakum does not follow (a loop, a link out of the repository, an absolute link) is named the same way and the look reads `reported`; `upgrade` exits 2 on a schema it cannot read before writing anything, and on a README it cannot read after regenerating the schema. Adopting a repository, `init` and `migrate` exit 2 on a schema they may not read and 1 on one that is a symlink, before writing anything.
