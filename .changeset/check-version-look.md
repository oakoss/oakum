---
oakum: major
---

`check` now fails a plan `oakum version` would refuse, in a new `version` look after `changelogs`: an `extra-files` key it cannot find, a manifest or lockfile it cannot rewrite, a changelog template that does not parse, or a changelog entry it would refuse. Such a plan used to pass `check`, merge, and fail the version job on the default branch. The look reads `version`'s own planning, as `status` does, so the three agree; it is unverified (exit 2) when planning cannot read a file it would write, and it names the changelog entries that render only with the commit and pull request the merge will supply, as the `changelogs` look did. The `changelogs` look keeps only the changelogs `version` cannot append to. `check --json` lists the new look. With nothing pending, `version` renders no entry, so it no longer reads the repository for the template, and no longer refuses a template that does not parse until an entry would use it.
