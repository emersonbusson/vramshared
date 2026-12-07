<!--
Author: Emerson Busson
Email: emersonbusson@gmail.com
GitHub: https://github.com/emersonbusson
LinkedIn: https://www.linkedin.com/in/emersonbusson
Source: https://github.com/emersonbusson/vramshared
File: .github/PULL_REQUEST_TEMPLATE.md
-->

## Summary

Describe what changed and why.

## Verification

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace -- --test-threads=1`
- [ ] Anti-hardcode & anti-spaghetti audit (cohesive functions `<= 50–80` lines, named/canonical constants instead of magic numbers or duplicated paths, zero copy-pasted logic)
- [ ] Static security / CodeQL zero-alert hygiene (OS CSPRNG via `MaybeUninit` + `random_nonce()` in tests, no cleartext logging of sensitive identifiers, ISO C `(void)` in kernel/WDK C, no dynamic `actions/checkout` `ref:` from `workflow_run`/outputs)
- [ ] Kernel style/ABI gates (when touching `drivers/block/ramshared/`)

## Rollback Trigger

State the observable condition that warrants reverting this change (required for
changes to locking, DMA, memory management, swap teardown, or release trust).
