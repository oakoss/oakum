---
oakum: major
---

### Changed

A workflow file in `.github/workflows` that is a symlink is now skipped where oakum looks for its install pin, whatever it points to, with a stderr line naming it, and `oakum release` reads it as starting no run. In a checkout without symlinks, where git writes the link as a file holding the target path, the file is skipped the same way when git's index records it as a symlink and the file still holds that link's target, whatever that text reads as. GitHub Actions parses the link's own text and never runs its target, so no pin behind it runs and no tag starts it. Before, such a link stopped every command that reads the install pin, `release` included, as unverified (exit 2), or refused it (exit 1) when it looped, left the repository or pointed at nothing; `release` also stopped as unverified on its unparseable text.
