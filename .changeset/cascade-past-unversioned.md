---
oakum: major
---

A release now cascades past a dependent oakum does not version (left out by `include`/`exclude`, private with `private-packages.version` unset, or a pnpm project with no `version`) to the first versioned package above it, which releases as cascaded from the package that released: a bin that takes a library through an internal package now releases with the library, where the cascade stopped at the internal package. `check --explain` reads such an edge as `carry on (not version-managed)` instead of `skip (not version-managed)`, and shows each hop past it. In a workspace with a `package.json5` or `package.yaml` project, which oakum does not read, a cascade that would cross an npm package oakum does not version is unverified (exit 2), naming the manifest.
