---
oakum: major
---

A `--from` naming a ref git does not have is now refused by `oakum status` and `oakum ci pr-status` under every config: exit 1, in `check`'s words (``no base ref to diff from (git has no `<ref>`)``), before a plan, plan comment or job summary is written. `status` used to exit 0 with an unverified coverage note when intent comes from bump files, exit 1 with git's raw error when it comes from commits alone, and exit 2 under `dependency-updates = "release"`; `ci pr-status` exited 2 (`unverified`) with git's raw error under bump files and under `dependency-updates = "release"`, and 1 with it under commits alone. A full commit sha the clone does not have now counts as missing too: both commands refuse it where they used to pass it to git as though it existed, and `check` reports it as `no base ref to diff from` rather than diffing from it, with its notes look `unverified` where it read `ok` without having looked (still exit 2).
