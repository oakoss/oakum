# The agent skill

oakum ships an [Agent Skill](https://agentskills.io) that teaches a coding agent to drive it: record a change with `oakum generate`, judge the release note and the bump level, and verify with `oakum check`. The skill leaves to oakum everything oakum derives (which packages a change releases, their versions, what cascades), so the agent never guesses at it ([ADR-0017](../decisions/0017-ship-a-thin-agent-skill.md)).

Every copy is the one written for the oakum you installed: the binary carries it, and the npm package carries the same file.

## Load it

**Any install.** `oakum skill` prints the skill on stdout and writes nothing. Put it where your agent reads skills, for example:

```sh
mkdir -p .claude/skills/oakum
oakum skill > .claude/skills/oakum/SKILL.md
```

Run it again after upgrading oakum, so the copy matches the binary.

**npm installs.** The `@oakoss/oakum` package carries the skill at `skills/oakum/SKILL.md` and lists `tanstack-intent` in its keywords, so [TanStack Intent](https://tanstack.com/intent/latest/docs/overview) finds it in `node_modules`: `intent list` names it, and `intent load @oakoss/oakum#oakum` prints it. `intent install` adds guidance to your agent's config file that loads it when it applies. Intent's notices say a later version will load only the packages a project lists under `intent.skills` in its `package.json`; add `@oakoss/oakum` there when it does.

**From the repository.** The source is [`crates/oakum/skills/oakum/SKILL.md`](../../crates/oakum/skills/oakum/SKILL.md), which GitHub skill installers such as `gh skill add` can install. Pin the release tag you run (for example `v0.20.0`), since the default branch can describe flags your binary does not have.
