---
oakum: patch
---

`check` no longer reports pnpm-lock drift for a peer dependency beside an `engines` or `devEngines` runtime of the same name that pnpm downloads (`onFail: "download"`): pnpm installs the runtime in place of the peer and records no peer entry.
