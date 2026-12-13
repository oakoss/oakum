---
oakum: major
---

Without `--from`, the default base is now the merge-base with the branch `origin/HEAD` names, and then the first of `origin/main`, `origin/master`, `main` and `master` that exists. A repository whose default branch is not `main` no longer fails with "could not find a default base ref" where `origin/HEAD` is set, and an `actions/checkout` clone of a `master`-default repository, which has `origin/master` but no `origin/HEAD`, now finds its base. Where `origin/HEAD` names a branch other than `main`, that branch is now the base even when `origin/main` exists. `status` and `check` read the changelog links `version` would write as written on the base branch only when `HEAD` is on the default base's branch: on `master` with `origin/main` as the base, they now read them as a merge into `origin/main` would record them.
