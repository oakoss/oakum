---
oakum: major
---

### Changed

`oakum status` compares a Yarn 2+ `yarn.lock` with the manifests as `oakum check` does: a lockfile `check` refuses now fills `lockfile_drifted` and sets `lockfile`, and one it cannot read, such as one with CRLF line endings, reads `lockfile_look: failed` with `lockfile_failure`, where `status --json` reported `ran` with nothing drifted. The pull request comment and job summary name `yarn install` for a drifted `yarn.lock`. `lockfile_look: ran` with `lockfile` null means no lockfile was compared: an npm `package-lock.json` (which `npm ci` installs from stale) or a Yarn 1 `yarn.lock`.

`status`'s unlinked look reads an npm `package-lock.json` and a Yarn 2+ `yarn.lock`, once the lockfile agrees with the manifests (otherwise it reads `failed` and names the installer's install), so a member dependency the installer fetched from the registry instead of linking is listed in `unlinked`, where `unlinked_look` was `failed` with "there is no `pnpm-lock.yaml`; run `pnpm install`". A Yarn 1 workspace still reads `failed`, now saying its lockfile records no workspace project.
