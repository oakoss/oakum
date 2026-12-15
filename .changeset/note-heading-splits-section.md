---
oakum: major
---

A `#`, `##` or `###` heading inside a bump file note that is not one of Keep a Changelog's six sections, or a line underlined with `===` or `---`, is now refused by `oakum add` and reported by `oakum check`, refusing under `--strict`, naming the heading and the fix (`####` or bold text). It rendered verbatim at the changelog section's level, so the notes after it read as part of it. A section heading written with a tab after `###` or with closing `#`s, such as `### Fixed ###`, now names its section, where it rendered as a second heading.
