---
oakum: major
---

A pnpm workspace package, the root included, whose `package.json` has a `version` and an empty `name` is now refused, naming the file, instead of being planned as a nameless package whose suggested tag (`git tag /v1.0.0`) cannot work. Name the package, or remove its `version` if it is not one to release.
