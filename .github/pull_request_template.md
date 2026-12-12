<!-- One unit of work: one fix, one feature, one theme. CONTRIBUTING.md has the checks. -->

What it changes, and why:

- [ ] `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings` and `cargo test --workspace` pass
- [ ] `./run-tests.sh` lanes run where possible (the Linux lane needs only Docker)
- [ ] A visible change: only the goldens it was meant to change are made again (`LOADOUT_BLESS=1`)
