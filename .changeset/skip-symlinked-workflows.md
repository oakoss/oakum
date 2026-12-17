---
oakum: major
---

### Changed

A workflow file in `.github/workflows` that is a symlink is now skipped where oakum looks for its install pin, whatever it points to, with a stderr line naming it, and `oakum release` reads it as starting no run. GitHub Actions parses the link's own text and never runs its target, so no pin behind it runs and no tag starts it. Before, such a link stopped every command that reads the install pin, `release` included, as unverified (exit 2), or refused it (exit 1) when it looped, left the repository or pointed at nothing; `release` also stopped as unverified on its unparseable text.
