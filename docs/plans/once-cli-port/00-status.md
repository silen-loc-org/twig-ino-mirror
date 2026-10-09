# Status: Once CLI port

- Gate 1 — Product: APPROVED 2026-10-08
- Gate 2 — Architecture: APPROVED 2026-10-08
- Gate 3 — Program Design: APPROVED 2026-10-08
- Gate 4 — Slice plan: APPROVED 2026-10-08

## Slices

- [x] Slice 1 — CLI tracer: `ino once` help and `ino once version`.
- [x] Slice 2 — Docker-backed discovery of existing Once apps.
- [x] Slice 3 — Start, stop, and exec existing apps.
- [x] Slice 4 — Safe basic app deployment.
- [x] Slice 5 — Full deployment settings and flags.
- [x] Slice 6 — Safe app removal and namespace teardown.
- [x] Slice 7 — Once-compatible backups.
- [x] Slice 8 — Once-compatible restores.
- [x] Slice 9 — App and settings updates.
- [x] Slice 10 — Key management.
- [x] Slice 11 — Ino self-update.
- [x] Slice 12 — Background operations and service handoff.
- [x] Slice 13 — CLI parity, integration validation, docs, and licensing.

## Notes for a fresh session

- The user wants Once functionality ported natively into `ino` under `ino once`; do not delegate to or require the upstream `once` executable.
- Manage existing Once-managed applications and data without redeployment or migration.
- Defer the TUI/dashboard and interactive first-run UI; focus on non-interactive CLI workflows.
- Preserve current `ino` behavior, including the default release behavior.
- Ino self-update uses Cargo installation from the project repository by default; `INO_SELF_UPDATE_SCRIPT` overrides it. Never install the unrelated crates.io package named `ino`.
- The user has authorized completing the remaining gates and implementation without additional approval prompts; keep the gates and slice status documented.
- Once compatibility baseline for implementation is v0.3.4 (latest stable as of 2026-10-08).
- Follow the Software Factory gates in order. Do not write implementation code before Gate 4 is approved.
