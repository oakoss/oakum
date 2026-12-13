---
oakum: major
---

A symlink whose target does not exist, at a file `oakum version` needs, is now a problem to fix rather than a look that could not finish. A released package's `CHANGELOG.md` or a declared extra file that is a dangling link makes `version` and `check` exit 1 and `status` list it as blocked (exit 0); they exited 2, except `version` on an extra file. Each names the link and its target, as a dangling bump file now does instead of saying it disappeared. A dangling `CHANGELOG.md` of a package the plan does not release is no finding, where `check` exited 2, and `migrate` still lists it as a remaining step. A released pnpm package whose `package.json` became a dangling link is refused (`check` exit 1, and `version` and `status` when a bump file names it), where it read as removed and `check` passed. At a changelog or extra file, a symlink loop, a link out of the repository, or a permission error still exits 2, except `version` on an extra file, which exits 1.
