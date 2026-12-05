---
oakum: major
---

A `--from` naming a ref git does not have is now refused by `oakum status`, exit 1, with `check`'s wording (``no base ref to diff from (git has no `<ref>`)``) under every config. It used to exit 0 with an unverified coverage note when intent comes from bump files, exit 1 with git's raw error when it comes from commits alone, and exit 2 under `dependency-updates = "release"`.
