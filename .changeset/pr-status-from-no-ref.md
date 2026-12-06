---
oakum: major
---

A `--from` naming a ref git does not have is now refused by `oakum ci pr-status` as `oakum status` refuses it: exit 1, ``no base ref to diff from (git has no `<ref>`)``, before a plan comment or job summary is written. It used to exit 2 (`unverified`) with git's raw error under bump files and under `dependency-updates = "release"`, and exit 1 with git's raw error when intent comes from commits alone. Both commands now also refuse a full commit sha the clone does not have, which they used to pass on to git as though it existed, and `check` reports one as `no base ref to diff from` rather than diffing from it, with its notes look `unverified` where it read `ok` without having looked (still exit 2).
