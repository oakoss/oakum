---
oakum: minor
---

`version` and `ci version-pr` now name every problem that stops a plan in one run, such as each `extra-files` key they cannot find and each manifest they cannot rewrite, instead of stopping at the first and revealing the next only once it is fixed. A lone problem reads as before. A file they cannot read still stops them at once.
