---
oakum: patch
---

`oakum ci pr-status` and `oakum ci post-comment` now say on stderr when the GitHub event payload cannot be read, naming the file and the error, instead of silently falling back to `GITHUB_REF`, the environment or the checkout for what it would name. The line is said once per run.
