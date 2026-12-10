# Structure

A virtual root manifest with every package under `crates/`, the layout linesmith and oakterm use. `crates/oakum` is the one crate this project ships, with modules named for the crates they would become; the `src/` and `tests/` paths below are relative to it. Split only on a trigger you can observe:

- **A Rust program outside oakum depends on its JSON output.** That output is then a public interface, and its types belong in a schema crate consumers can depend on without pulling in the binary. A workflow reading `status --json` cannot depend on a crate; a JSON Schema serves it.

I/O is not a trigger. `crates/plan-no-std` keeps `plan` pure (below), and `clippy.toml` denies the I/O entry points across the rest of the library, while a module permitted to reach them opts out with `#[expect(clippy::disallowed_methods, reason = "...")]`. The binary (`src/main.rs`) is where CLI-level I/O belongs.

The `oakum` library's `pub` surface is the seam between the library and the binary that ships beside it, not a curated API — `main.rs` compiles as its own crate, so anything the CLI reads must be `pub` whether or not an outside caller was ever meant to reach it. Treat an item's presence there as "the binary needed it," and reach for a narrower visibility only when the binary does not. A genuine external interface is the JSON-output trigger above, not a `pub fn`.

Splitting for organization alone is not a trigger; modules already do that.

`crates/plan-no-std` sits beside it as a probe rather than a second shipping crate: it compiles `plan`'s own sources under ADR-0024's `#![no_std]`, a constraint the main build cannot express. `publish = false`, a `src/lib.rs` holding nothing but one `#[path]`, and only dependencies `crates/oakum` already lists are what mark it as one — so nothing reaches `plan` through it that the shipping build does not carry. It is neither a split nor a trigger for one.

See [ADR-0002](../decisions/0002-single-crate-until-io.md).

## CLI modules

- **Invocation** (`Invocation`, `src/cli/invocation.rs`): one run's reads over the repository, config and git handle its command opened. It holds the workspace, checked against the selection, and the tag history, and reads the intent and pending plan on first ask.
- **Pending plan** (`PendingPlan`, `src/cli/release_state.rs`): the pending intent aggregated and composed. `status`, `version`, and `check`'s version look and `--explain` all compose through it, and read it from the run's `Invocation`.
- **Planning** (`Planning`, `src/cli/planning.rs`): `version`'s planning over the run's pending plan, built from its `Invocation`. `version` takes its writes or its refusal, `status` reports what it would refuse, and `check`'s version look reads the same report.
- **Tag history** (`TagHistory`, `src/cli/tags.rs`): the reachable tags and the retirement pass over them, each read on first use. A run's `Invocation` holds one, and every tag reader shares it, so a run lists tags once.
- **Coverage reading** (`CoverageReading`, `src/cli/coverage.rs`): the branch's own intent, its bump files and releaseless commits, and the `generate` hint, read against one base. `check`'s coverage look and `status` both build theirs here and differ only in the answer they ask of it.
- **Run context** (`RunContext`, `src/cli/run_context.rs`): the GitHub Actions run `ci` is inside, its variables read once and its event payload parsed once with a failed read kept. Built from the environment in `ci`, or from values in tests.
- **Tag naming** (`src/cli/tag_name.rs`): the `tag-format` template, what it renders for a package version, and whether that reads back; `release` cuts these names and the other commands advise them.

## Package managers

[ADR-0044](../decisions/0044-package-managers-are-enum-dispatched.md) sets the shape. To add one:

1. A `PackageManager` variant (`src/plan/workspace/manager.rs`) with its ecosystem, manifest and lock names, and importer key; the compiler then lists every `match` that has to decide for it, and `all_lists_every_manager` asks for it in `ALL`.
2. Its root data beside `CargoRoot` and `PnpmRoot`, held by `Workspace`, which `lock`, `workspace_files` and `version_paths` answer from.
3. Its version edits on `PackageManager` in `src/manifest/version_edit.rs`; text in, text out.
4. Discovery under `src/discover/` that builds its root. `Package::manager()` derives the manager from the ecosystem, so a second manager on one ecosystem makes it a field discovery sets.

## Integration tests

`tests/it/main.rs` is the one integration test binary; each suite is a module declared there. Add a suite as a module, not as a new `tests/*.rs` file — Cargo builds every top-level file as its own binary, and each one relinks on every library change. Filter with `cargo test -p oakum --test it <module>::`; libtest matches by substring, so `cli::` also selects `add_cli::` and every other `*_cli::` suite. Narrow it with a test name, as in `cli::binary`.

## Test fixtures

Integration tests build repositories through `tests/it/support/fixture.rs`; unit tests use `src/test_fixture.rs`. Both write a marker (`.oakum-fixture` / `.oakum-unit-fixture`) into a container under Cargo's `target/tmp` and remove that container on drop. Set `OAKUM_TEST_RETAIN` to keep marked containers for debugging. `mise run test` clears stale `oakum-*` scratch under `target/tmp` before the suite (keeping `oakum-changeset-foreign`), ends with `scripts/fixture-leak-check.sh` (fails on marked leftovers and unmarked `oakum-*`), and on a green leak check clears that scratch again so CI's rust-cache does not re-ship litter.

The suites spawn the `git`, `cargo` and `pnpm` that `PATH` resolves, and the integration tests' hermetic `PATH` links those same binaries. Run them through `mise run test`, which puts mise's installs on `PATH`. A bare `cargo test` in a shell that resolves tools through mise's shims fails in any copy whose `.mise.toml` is untrusted (`mise ERROR Config files in … are not trusted`); run `mise trust` on the copy first.
