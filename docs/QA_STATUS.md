# PakScope v0.3.1 · QA gates

- Unit tests cover multi-source discovery, persisted incremental cache & stat fingerprints, targeted source/directory scans, JSON/CSV/TSV exports, all-source file listing, identifier rejection, APT simulation & critical-package lock, option-verified execution, sandbox cleanup guards, settings defaults, history formatting, and SHA-256 release verification.
- Compiler and test checks: `cargo test --all-targets` and `cargo check --all-targets` with zero compiler warnings.
- Safety: no shell execution, strict source validation, APT simulation + second plan/option check before Polkit elevation, explicit user opt-in for sandbox/user-data removal.
- Automated tests deliberately do not execute destructive package removals; Polkit elevation and desktop UI workflows require manual verification.
