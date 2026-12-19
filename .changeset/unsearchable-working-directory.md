---
oakum: patch
---

### Fixed

A working directory oakum cannot read, such as one under a directory whose permissions deny searching it or one removed from under oakum, is reported as unverified (exit 2) rather than a bare `Permission denied` or `No such file or directory` (exit 1). Where oakum can resolve the working directory but not a directory above it while looking for the repository, the message names that directory.
