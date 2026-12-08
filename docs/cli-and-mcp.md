# CLI, MCP, and adapter reference

## Building and locating the CLI

Build the release binary from the repository root:

```sh
cargo build --release -p verity-cli
```

Cargo writes `./target/release/verity` without adding it to `PATH`. Run `./target/release/verity` directly, or install it onto `PATH` with `cargo install --path crates/verity-cli`.

### Desktop sidecar discovery and overrides

Desktop dev and release builds automatically compile and bundle `verity` beside the desktop binary.

- **Prepare sidecar manually.** Before running standalone desktop Cargo commands, run `npm run sidecar:prepare` from the repository root. Pass `-- --release` for a release CLI or `-- --target <triple>` for a cross build. The script honors Tauri's target and debug settings plus `CARGO_BUILD_TARGET` and `CARGO_TARGET_DIR`.
- **Override binary path.** Set `VERITY_MCP_BIN` to an absolute executable path. An invalid explicit path disables delegation tools without falling back to another binary.
- **Disable delegation tools.** Set `VERITY_DISABLE_SUBAGENT_TOOLS=1` to disable Verity delegation tools in Pi sessions without startup warnings. Built-in Pi chat tools remain available.

## CLI subcommands

| Command | Behavior |
| --- | --- |
| `verity delegate <request-json\|@request-file\|->` | Runs one explicitly configured delegation. Use `@request-file` or `-` (stdin) to avoid shell quoting limits. |
| `verity results <repo>` | Lists persisted mode-specific delegation results. |
| `verity review <repo> <task-id>` | Reads a delegation result or historical formal handoff. |
| `verity cancel <repo> <task-id>` | Requests cancellation. Stops the worker or checker process tree and preserves the result and worker worktree. |
| `verity cleanup <repo> <task-id> <expected-candidate>` | Removes a matching clean, inactive worker worktree and candidate ref while retaining evidence and a cleanup record. |
| `verity capabilities` | Lists supported adapter types and test-runner requirements without probing installed checker binaries. |
| `verity schema` | Prints the delegation request JSON schema. |
| `verity merge <repo> <task-id> <target-ref> <approved-digest>` | Applies the historical formal approval gate. Mode-specific delegation results do not authorize this command. |
| `verity log <repo>` | Reads the historical run log. |
| `verity mcp` | Starts the local newline-delimited JSON-RPC 2.0 STDIO MCP server. |

## Delegation request shape

A request names `repo_path`, `task_id`, `goal`, `execution`, and a tagged `mode`. Retries use a new `task_id` and may reference the previous task in `retry_of`.

```json
{
	"repo_path": "/path/to/repo",
	"task_id": "audit-validation",
	"goal": "Summarize request validation without changing files.",
	"execution": {
		"provider": "your-configured-provider",
		"model": "your-configured-model",
		"thinking": "off",
		"timeout_secs": 120,
		"max_tool_calls": 20
	},
	"mode": { "kind": "audit" }
}
```

Save the JSON as `request.json` and run `verity delegate @request.json`. The runtime confirms the selected worker provider, model, and thinking level before prompting; an unavailable selection fails instead of substituting another model.

Mode-specific fields:

- **Writable modes (`tested`, `formal`, `unchecked`)** require `base_ref`, `write_scope`, and `forbidden`.
- **`tested`** requires `acceptance` and explicit `checks` naming language, adapter, project directory, targets, and optional `protected_paths`. Multi-language repositories supply multiple check entries.
- **`formal`** requires a fixed contract with named obligations and authoritative `artifacts`.
- **`unchecked`** requires a nonempty `exception_reason`.

## Failure classification

`DelegationResult` includes an optional `failure_kind` field (omitted when absent):

| Value | Meaning |
| --- | --- |
| `upstream_unavailable` | Transient upstream provider or auth failure (`503`, `429`, `auth_unavailable`, `overloaded`, `service unavailable`). |
| `worker_error` | Worker spawn, I/O, or non-transient protocol error. |
| `budget_exceeded` | Worker exceeded `max_tool_calls` (observed `tool_calls` is preserved on the result). |
| `controller_rejected` | Pre-launch or post-worker controller validation rejected the request or candidate. |
| `checker_failed` | Required test or formal checks failed. |
| `timeout` | Wall-clock or inactivity watchdog timeout. |

## MCP and desktop Pi extension tools

`verity mcp` reads newline-delimited JSON-RPC 2.0 requests on standard input and exposes `verity_delegate`, `verity_results`, `verity_review`, `verity_cancel`, `verity_cleanup`, `verity_capabilities`, and `verity_merge_approved`. Call `tools/list` for full schemas. Requests use the same schema as the CLI and reject arbitrary worker executables or checker commands.

The desktop Pi extension exposes `verity_delegate`, `verity_list_results`, `verity_cancel`, and `verity_cleanup`. It inherits the active provider, model, and thinking setting from the main Pi session and delegates to the same runtime controller. Subagent delegation tools are disabled inside worker sessions.

## Test adapters

Supported runners are Node's built-in `node:test` runner (JavaScript), Vitest (JavaScript and TypeScript), Python `unittest` and `pytest`, and Cargo standard unit and integration tests (Rust). Custom Cargo harnesses and doctests are not qualified adapters.

- **Baseline freeze.** `freeze_baseline` respects `write_scope` and scopes baseline file seeding and external dependency scanning to each check's adapter language. Whole baseline test files and runner configs are frozen before launch, so tested mode rejects edits to production files that also contain baseline tests (such as Rust modules with embedded tests). An imported production module inside `write_scope` is not frozen unless it is an explicit target, `protected_paths` entry, runner config, or baseline test file.
- **No weakening.** Candidates may add tests, but cannot delete required baseline tests, replace them with empty suites, skip required targets, or add runner configs or hooks.
- **Node case identity.** `test-node.mjs` tracks files that emit only synthetic file-level events. Files without named `node:test` cases fail with `no named node:test cases found in <target>; wrap assertions in test('name', () => { ... })`.

## Formal adapters

Formal checks declare the adapter, project directory, targets, obligations, authoritative artifact contents, claim scope, assumptions, bounds, and allowed axioms.

- **Pre-launch validation.** `DelegationRequest::validate()` rejects non-empty `assumptions`, non-empty `bounds` for non-TLC adapters, non-`model` scope or invalid target extensions for TLC, and `.lean` artifacts violating Lean hygiene or elaboration boundaries. Before spawning a worker, the controller verifies that every `check.artifacts` entry already exists in `base_ref` with matching content.
- **Kani.** Checks bounded Rust properties and requires at least one passing assertion check rather than implicit safety or `cover!` checks alone. Set `VERITY_KANI` to the checker executable; for Cargo targets, also set `VERITY_CARGO_KANI` to the absolute `cargo-kani` path (or point `VERITY_KANI` at `cargo-kani`).
- **Lean.** Checks requested statements and allowed axioms. Provide trusted `lake` and `lean` on `PATH`. Paths are normalized for native Windows invocation, `ELAN_HOME`, `LAKE_HOME`, and `LEAN_PATH` are preserved in cleaned environments, compiled `VerityTrustedCheck.olean` is cached per Lean version and source digest in the system temp directory, and each subprocess logs structured phase records to `<stem>.phase.jsonl`. The adapter supports declarations importing only `Init`, `Lean`, or `Std`; custom syntax, elaborator hooks, attributes, precompiled candidate modules, and local-module imports return unavailable.
- **Verus.** Checks named proof obligations. Set `VERITY_VERUS` to the executable, or provide `verus` on `PATH`.
- **TLC.** Checks named operators in the frozen model configuration (`model` claim scope only). Set `VERITY_TLC_JAR` to the TLA+ tools JAR and provide `java` on `PATH`. TLAPS returns unavailable until its acceptance policy is qualified.
- **Hygiene scanners.** Reject recognized admissions and bypasses (including `kani::assume` unauthorized by contract and Lean admissions or unauthorized axioms). Hygiene checks supplement the checker and fixed contract; they do not establish security against hostile native processes.
