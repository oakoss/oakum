---
oakum: patch
---

When a child oakum waits on (git, pnpm, cargo) is still running after 30 seconds, oakum notes on stderr what it is waiting on and what runs under it, since it may be prompting for input, and that `OAKUM_REMOTE_DEADLINE` bounds the wait.
