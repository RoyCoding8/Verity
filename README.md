<div align="center">
  <img src="desktop/src-tauri/icons/128x128.png" alt="Verity logo" width="84" height="84" />
  <h1>Verity</h1>
  <p>
    <strong>Local-first desktop app and CLI for delegating coding tasks to Pi agents</strong><br />
    Isolated Git worktrees, fail-closed verification gates, native MCP management, and per-turn workspace rollback.
  </p>
  <p>
    <a href="LICENSE"><img src="https://img.shields.io/badge/license-Apache--2.0-1558b0?style=flat-square" alt="Apache-2.0 License" /></a>
    <img src="https://img.shields.io/badge/platforms-macOS%20%7C%20Linux%20%7C%20Windows-2f363d?style=flat-square" alt="Platforms: macOS, Linux, Windows" />
    <img src="https://img.shields.io/badge/stack-Rust%20%2B%20Tauri%20v2%20%2B%20React-1558b0?style=flat-square" alt="Rust + Tauri v2 + React" />
    <a href="#verification"><img src="https://img.shields.io/badge/verified-Verus%20%C2%B7%20Kani%20%C2%B7%20TLA%2B-0e7490?style=flat-square" alt="Verified with Verus, Kani, and TLA+" /></a>
  </p>
  <p>
    <a href="#quick-start">Quick start</a> ·
    <a href="#delegation-modes">Delegation modes</a> ·
    <a href="#verification">Verification</a> ·
    <a href="docs/cli-and-mcp.md">CLI &amp; MCP</a> ·
    <a href="SECURITY.md">Security</a>
  </p>
</div>

---

## How it works

```mermaid
flowchart LR
  U["Desktop App / CLI / MCP"] --> C["Verity Controller"]
  C --> W["Isolated Git Worktree<br/>(Pi Subagent)"]
  W --> G["Fresh Candidate Checkout<br/>(Tests · Kani · Lean · Verus · TLC)"]
  G -->|Pass| H["Spec Handoff<br/>(Explicit User Merge)"]
  G -->|Fail| R["Structured Failure Receipt"]
```

## Why Verity

| Capability | What it guarantees |
| --- | --- |
| **Isolated Git worktrees** | Writable tasks run in a dedicated worktree off your chosen base commit. Your main checkout stays untouched, and completed tasks never merge automatically. |
| **Controller-run verification gates** | `tested` and `formal` tasks run declared test runners or formal checkers in a fresh checkout of the submitted commit. Baseline tests and runner configs are frozen before the worker starts, and missing checkers fail closed. |
| **Multi-project desktop workspace** | The Tauri v2 app isolates Pi chat sessions per repository, tracks live subagents and transcripts in a dedicated rail, includes a Git status inspector, and supports auto-backgrounding for long-running tasks. |
| **Built-in Providers & MCP settings** | Manage custom model providers (**Settings > Providers**) and User or Workspace `mcp.json` servers (**Settings > MCP**) directly in the Settings sidebar, supporting both local `stdio` commands and remote streamable HTTP servers. |
| **Per-turn snapshot rollback & redo** | Shadow-Git checkpoints rewind a chat turn and restore only changed files while preserving untouched timestamps. File-only redo reverses the last revert when affected paths have not changed since. |

## Delegation modes

| Mode | Workspace | Verification gate |
| --- | --- | --- |
| `audit` | Existing checkout, no worktree | Read, grep, find, and ls tools only. |
| `tested` | Dedicated Git worktree | Required test runners execute in a fresh candidate checkout (Node, Vitest, Python unittest, pytest, Cargo). |
| `formal` | Dedicated Git worktree | Candidate evidence checked against a fixed contract (Kani, Lean, Verus, TLC). |
| `unchecked` | Dedicated Git worktree | No automated checks. Requires a nonempty `exception_reason`. |

> [!NOTE]
> Guarded write and edit tools reject paths outside the assigned worktree, symlinks, hardlinks, and `.git` metadata. Shell commands remain cooperative and run with host user permissions. See [SECURITY.md](SECURITY.md) for the full threat model.

## Quick start

### Prerequisites

- **Rust** stable toolchain and **Node.js 22+**
- **Git 2.38+** (required for `git merge-tree --write-tree`)
- **Pi CLI** (`@earendil-works/pi-coding-agent`, providing `pi` on `PATH` or `%APPDATA%\npm\pi.cmd` on Windows)
- **Linux desktop deps** (Ubuntu/Debian): `libwebkit2gtk-4.1-dev`, `libappindicator3-dev`, `librsvg2-dev`, `patchelf`
- Any test runner or formal checker required by the tasks you delegate

### Run the desktop app

```sh
npm run setup
npm run tauri:dev
```

Build a native desktop installer with `npm run tauri:build`, or preview only the React frontend in a browser with `npm run dev`.

- **Providers:** Configure model providers in **Settings > Providers** or export API keys in your shell. Use **Scan for models** to discover endpoint catalogs (Google Generative AI uses manual model IDs).
  - Select a model to set its context window, maximum output tokens, reasoning support, and image-input support. Settings apply to both chat and delegated workers.
  - Existing providers retain defaults of 128,000 context tokens, 16,384 output tokens, and reasoning/image support enabled. Blank limits use those defaults; default output is capped at the configured context window. Explicit output must not exceed context. **Reset model defaults** clears that model's overrides.
  - Scanning discovers IDs, not capabilities. Enter limits documented by your provider: declaring a larger window does not increase the backend's actual capacity.
  - Saved changes reload before the next chat prompt after the session becomes idle. Already-running workers keep their launch configuration.
- **MCP servers:** Add, toggle, edit, or remove User (`~/.pi/agent/mcp.json`) and Workspace (`.pi/mcp.json`) MCP servers in **Settings > MCP** using either the form editor or `mcpServers` JSON paste.

### Build the CLI and MCP server

```sh
cargo build --release -p verity-cli
./target/release/verity capabilities
```

Install `verity` onto your `PATH` with `cargo install --path crates/verity-cli`. See [docs/cli-and-mcp.md](docs/cli-and-mcp.md) for subcommands, JSON request schemas, `verity mcp`, sidecar overrides, and adapter configuration.

## Verification

Verity verifies its own core decisions and protocols across four layers:

| Layer | Scope | Source |
| --- | --- | --- |
| **Verus** | Unbounded `no_unwind` proofs for write scope, session transitions, delegation outcomes, approval gates, merge decisions, and restore policy | `crates/verity-core/src/` |
| **Kani** | 22 bounded harnesses for path validation, JSON parsing, provider URLs, Kani export gating, background handoff, wake queues, and watchdogs | `formal/src/` |
| **TLA+** | Reachability, induction, liveness, and native trace replay for approval, delegation cleanup, restore journals, and the desktop session protocol | `formal/tla/` |
| **Native & UI suites** | Real Git worktrees, process-tree cancellation, shadow-Git restore, Tauri IPC, React store laws, Chromium isolation, and offline Pi extension tests | `crates/verity-runtime/tests/`, `desktop/` |

## Documentation

| Guide | Contents |
| --- | --- |
| [docs/cli-and-mcp.md](docs/cli-and-mcp.md) | CLI subcommands, `verity mcp`, `FailureKind` values, and test or formal adapters |
| [SECURITY.md](SECURITY.md) | Threat model and vulnerability reporting process |

## License

Licensed under [Apache-2.0](LICENSE).
