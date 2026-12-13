---
oakum: major
---

A `--from` naming a reflog entry past the end of its log (`HEAD@{99}`, or any entry of an empty log) now exits 1 quoting git's reason, and one naming a submodule's commit (`HEAD:vendor/sub`) exits 1 saying only the submodule holds it, in every command that reads one; both exited 2 as a look that could not run, though git had looked and found nothing. An object a partial clone has not fetched still exits 2.
