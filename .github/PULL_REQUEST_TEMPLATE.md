## Summary

<!-- Briefly describe what this pull request changes and why. -->

## Scope & Architecture

- [ ] Preserves module boundaries (`cli`, `audio`, `metadata`, `library`, `tui`, `config`, `logging`)
- [ ] Keeps local playback, tag extraction, and library indexing 100% offline-capable
- [ ] Keeps audio callbacks free of blocking I/O, locks, and steady-state heap allocations
- [ ] Redacts sensitive URLs, headers, and filesystem home paths in logs

## Verification

- [ ] `cargo fmt --all -- --check`
- [ ] `cargo clippy --locked --all-targets -- -D warnings`
- [ ] `cargo test --locked`
- [ ] `cargo doc --locked --no-deps`
- [ ] `cargo build --locked --release`
