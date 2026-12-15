---
oakum: patch
---

`check --remote` and `release` read a git remote whose name starts or ends in whitespace git accepts, such as a no-break space, by its own name. They trimmed it, asked git for a remote that does not exist or could not find its URL, and `check --remote` exited 2. A command oakum suggests now spells a value the terminal would show escaped through `printf`, so pasted into a POSIX shell it still names that value, and the `git fetch` that a filtered clone or a remote-only tag is told to run puts `--` before the remote, so one whose name starts with `-` is not read as an option.
