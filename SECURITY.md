# Security policy

## Threat model and scope

Verity runs coding agents and checkers natively with the current user's operating system permissions. Worktree isolation and guarded write or edit tools are cooperative controls, not an OS filesystem or network sandbox.

### In scope

Report bugs that break Verity's stated guarantees:

- Bypassing guarded write or edit path checks (path traversal, symlink escape, hardlink escape, or `.git` metadata modification) through Verity's dedicated file tools.
- Passing a checked delegation (`tested` or `formal`) with out-of-scope committed paths, modified baseline tests or runner configs, missing required checks, or unapproved formal admissions.
- Unauthorized branch integration through `verity merge` or race conditions that overwrite competing branch updates.
- Bypassing provider URL validation, external link restrictions, or owner-only (`0600`) secret storage for `providers.json` on Unix.
- Snapshot restore or redo bugs that overwrite untouched files, follow symlink ancestors, or modify files outside the project root.

### Out of scope

- Arbitrary shell commands executed by a worker or user through native Bash tools. Shell execution is cooperative and runs with host user permissions.
- Vulnerabilities inside third-party model providers, external test runners, or formal checker binaries.
- Issues in repositories you do not control that you intentionally open and run native build or test commands against.

## Reporting a vulnerability

Do not open a public GitHub issue for a security vulnerability. Use the repository's **Security** tab on GitHub to open a private security advisory. Include the affected component, reproduction steps, and the commit SHA or release version.
