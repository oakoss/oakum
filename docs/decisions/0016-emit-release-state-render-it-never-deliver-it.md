# Emit release state as data, render it as text, never deliver it

- Status: accepted
- Date: 2026-08-18
- Deciders: Jace Babin

## Context and Problem Statement

The delivery check in [downstream handoff](../research/downstream-handoff.md) already has to know which packages released at which versions, when, whether each tag exists, whether its run succeeded, and what is still pending. That is exactly the data a release summary needs. Does it stay internal, or does it get a shape other things can consume?

The question came from wanting a release summary without writing a bespoke script for it: *"It could be useful to offer some kind of check so if you want to build a release summary or something you don't have to build your own script."*

## Decision Drivers

- The data is computed either way; the only question is whether it escapes
- The template engine already exists for tags, titles, bodies, and pull-request comments ([ADR-0006](0006-no-command-execution-in-templates.md))
- Integrations are unbounded — there is always one more destination
- A reporting command that grows mutating flags becomes a second, subtly different code path for what `check` already does

## Considered Options

- Keep it internal; consumers query the GitHub API themselves
- `status --json`, emitting the computed state
- `status --json` plus a rendered form through the template engine

## Decision Outcome

Chosen option: **`status --json` plus a rendered form**, with a hard line about where it stops.

The JSON gives programmatic consumers — a dashboard, a notifier, an agent asking what shipped — a stable schema instead of a script re-deriving it from the API. bumpy has the same command, so it is not exotic. The rendered half costs nearly nothing, because a release summary is another template against the same context:

```bash
oakum status --template summary >> "$GITHUB_STEP_SUMMARY"
```

That composes with the step-summary pattern already used throughout this repository, whose `CI Summary` job writes exactly that shape by hand today.

**The line to hold: emit data, render text, never deliver.** The moment it grows a Slack webhook or a mail sender it is acquiring integrations. Delivery is a shell command away across the process boundary settled in [ADR-0013](0013-no-plugin-runtime.md), which is what that boundary is for.

**Tier by what the data requires, so it works in both environments.** Pending change files, the computed plan, and coverage gaps are all derived from the working tree: offline, no token, usable from a git hook or a local "what is pending?" Delivery verification is inherently remote and sits behind an explicit flag. The same split applies to `check` — preconditions are local, the retroactive delivery pass is opt-in.

**Bound the retroactive check.** "Did the last N releases deliver?" needs an N, or it walks the whole tag history on every run. The API cost is irrelevant at this volume; the latency is not, and a check that takes ten seconds is a check people stop running. Last three to five, configurable, off by default in `check`, with CI turning it on.

**Three verbs, three jobs.** `status` reports, `check` decides, `release` acts. Keeping them distinct is what stops `status` from slowly growing flags that mutate. Those three are not the whole surface — [ADR-0023](0023-name-every-verb-and-what-it-owns.md) lists every verb and what each writes.

### Consequences

- Good, because the schema is a byproduct of data the tool already computes rather than a feature built for it
- Good, because the same context object feeds templates, `--json`, and the pull-request surfaces in [ADR-0015](0015-layer-the-pr-status-channels.md), so it is designed once
- Bad, because the context object becomes a public interface the moment anything parses it. It needs a version field, same as the process-boundary contract — and per [ADR-0002](0002-single-crate-until-io.md) that is one of the two triggers for splitting a schema crate out of this one
- Neutral, because nothing in v0 consumes it except the tool itself

### Wire changes before the first release

`coverage` carries three values — `ran`, `failed`, `not-asked` — rather than the boolean `coverage_checked` the field was introduced as. The boolean had one word for "absent", so "nobody asked" and "we tried and failed" were the same value, and the version pull-request body told every reader that git could not diff a tree nobody had asked it to diff.

The correction rode a refactor round whose own acceptance said "no behaviour change", which is the sort of thing that should normally wait. It did not wait because the field had never shipped: `coverage_checked` arrived in an unreleased commit and `grep -c coverage_checked crates/oakum/CHANGELOG.md` returns `0`, so no consumer could hold it. After 0.3.0 the same change is a breaking rename of a published field; before it, it is a correction to output nobody has seen.

The rule that follows, for this document and any other versioned wire format here: **a field that has never appeared in a release may be corrected in place, and `schema_version` does not move.** A field that has shipped may not — it gets a new name beside the old one, or a version bump. "Has it shipped" is answerable from `CHANGELOG.md`, which is why that is the test rather than "is it recent".

**Amended 2026-09-17:** that rule is suspended until oakum releases 1.0.0. Below 1.0.0 a wire document's shape may be corrected in place and its `schema_version` does not move, because no promise it could break has been made — this ADR's own consequence records that *nothing in v0 consumes it except the tool itself*, and that is still true. The shipped-field rule resumes at 1.0.0, where the version number starts carrying a compatibility promise. Until then `schema_version` distinguishes shapes for the tool's own readers, not for absent consumers.

A document says what produced it separately. `schema_version` answers *can I parse this*; a `tool_version` field answers *what wrote this*, and merging them would make the parse gate move on every release that did not touch the shape.

### Machine-readable schemas for the output documents

**Amended 2026-12-04 (`okm-1xzn`, decided 2026-11-05):** the release-state document and the `check --json` report ([ADR-0036](0036-report-the-whole-check-run-as-data.md)) each get a JSON Schema file in the repository. There is no new verb to print one.

- **Derived, not hand-written.** Each schema is generated from the Rust types with `schemars`, a dev-dependency only, so the binary gains nothing. A golden test keeps the committed file equal to the generated one. A second test validates real `status --json` and `check --json` output against it, since `#[serde(flatten)]` and custom (de)serializers are where a derived schema and the wire can disagree. The config schema stays hand-written beside its parser (`config/schema.rs`): it describes what oakum accepts, these describe what it emits.
- **Every version stays published.** A file per `schema_version`, each with a versioned `$id`, kept after the next version ships, because a consumer holding an older document needs its schema. Draft 2020-12, as `schemars` emits.
- **The documents do not name their schema.** No `$schema` field: `schema_version` already says which file applies, and adding one would change every document's bytes.
- **Shipped beside the config schema** ([ADR-0038](0038-the-install-pin-is-the-version.md)), in the npm package and the release archives.
- **Built when a consumer exists.** Nothing outside oakum reads either document today (the templates render inside oakum; pr-kit's `release-check` reads git and `gh`, checked 2026-12-04). The build (`okm-fvau`) waits for the first consumer that would read one, such as a GitHub Action wrapper or the agent skill ([ADR-0017](0017-ship-a-thin-agent-skill.md)), so the schemas arrive with a reader rather than ahead of one.
- **Strictness is separate.** Whether a reader refuses unknown fields (`okm-43bg`) sets the schema's `additionalProperties`, not how it ships.

**Amended 2026-12-08 (`okm-fvau.1`):** built now that the agent skill reads `status --json` ([ADR-0017](0017-ship-a-thin-agent-skill.md)). Three details changed or were settled in the build:

- **An optional feature, not a dev-dependency.** The `check --json` report's types live in the binary and embed library types, and a derive the library gates on its own tests does not reach the binary's. `schemars` is therefore an optional dependency behind a `schema` feature, which the crate turns on for its own test builds by a dev-dependency on itself. A release build still does not compile it.
- **Where they live.** `crates/oakum/schemas/release-state.v<N>.json` and `check-report.v<N>.json`, where `<N>` is the document's `schema_version`. Each `$id` is that file's raw GitHub URL on `main`. The archives and the npm package carry the directory as `schemas/`.
- **What they say.** Each describes what oakum writes (schemars' serialize contract) and pins `schema_version` to its own number. Doc comments are left out, because they are written for maintainers and would rewrite a published file whenever one is edited. The test that holds real output to a schema uses a copy that refuses unknown properties, since the published files leave them open until `okm-43bg` decides.

## More Information

**Borrow output names where the concept genuinely lines up.** `changesets/action` exposes `published` and `publishedPackages`; release-please exposes `releases_created` and `paths_released`. Matching those for GitHub Actions outputs means someone migrating reads the workflow without a translation step, and it costs nothing.

**bumpy's `status` is the interface reference**, verified 2026-08-18: `--json`, `--packages` (names only, one per line, for scripting), `--filter <names>` with glob support, `--bump <types>`, `--verbose`, `--channel <name>`. Its changelog formatters receive a context of `release`, `bumpFiles`, `date`, and `target` — where `target` is `changelog` or `github-release`, letting one formatter drop the date from a release body that already displays one. That `target` discriminator is worth copying; it is the same problem [ADR-0015](0015-layer-the-pr-status-channels.md) has across comment and summary.

- [ADR-0006](0006-no-command-execution-in-templates.md) — the template engine this reuses
- [ADR-0013](0013-no-plugin-runtime.md) — the process boundary that keeps delivery out
- [idea 0005](../ideas/0005-structured-release-state.md) — the exploratory note this promotes
