---
oakum: major
---

A change to the files of a pnpm workspace project with no `version` now reaches the packages that take it, as a change to a versioned project left out by `exclude` does. It reached nothing: with `cli` taking `glue`, which has no version, a fix to `packages/glue/index.js` left `check --strict` at "no version-managed package changed", exit 0, and `generate` wrote no bump. `check --strict` now names `cli (npm): changed (via glue)`, exit 1 without a bump file or a covering commit, and `generate` writes `cli`'s bump from the commit. The project's `package.json` is read as a package's is: a devDependency edit asks nothing, an edit outside its dependencies asks for intent, and a dependency it adds or drops counts as a dependency update.
