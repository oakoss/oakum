---
oakum: major
---

A `--from` git lacks now exits the same way in every command that reads it, by whether a fetch could supply it. A range, an option, or a name that is no remote's branch exits 1, with "did you mean `origin/<name>`?" when that remote branch exists; `check` exited 2 for these, as did `version` with `dependency-updates = "release"`. A remote's branch git has not fetched, a full commit id git lacks, or any other ref in a shallow clone exits 2 and names the fetch that supplies it; `status`, `ci pr-status` and `generate` exited 1 for these, as did `version` reading conventional commits. A remote ref followed by a revision such as `~1` or `:path` is not a branch to fetch and exits 1 outside a shallow clone. No default base now exits 2 in `generate` and `ci pr-status` as it does in `check`, naming `git remote set-head origin -a` when `origin` is configured; both exited 1 there. `status` still exits 0 and reports coverage as not checked.
