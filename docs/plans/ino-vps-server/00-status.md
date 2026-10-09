# Status: ino VPS server

- Gate 1 — Product: APPROVED 2026-10-09
- Gate 2 — Architecture: in progress
- Gate 3 — Program Design: pending
- Gate 4 — Slice plan: pending

## Slices

- [ ] Slice 1 — tracer bullet: deploy a minimal app to a VPS through the ino workflow and verify it is reachable
- [ ] Slice 2 — build and push the real app image, then start it remotely
- [ ] Slice 3 — add the agreed remote app-management capabilities and operational safeguards

## Notes for a fresh session

- The user wants a server-side ino that remotely controls apps on their VPS through JSON-over-HTTP endpoints.
- They also want an optional extension to the existing ino image-building command to push the image to the VPS.
- Product direction: run the server on the VPS as the management layer and reuse the existing Once abstractions. The user updated `01-product.md` with these clarifications after the initial Gate 1 approval.
- The scope of "remote control" beyond deploying/pushing and starting apps has not yet been agreed.
- These slice entries are provisional until Gate 4 approval.
