# Changelog

## Unreleased

- **The Linux release binaries use mimalloc as Rust's global allocator.** In the musl builds of
  `cargo-publish-crates` and `publish-crates-action`, Rust allocations no longer go through musl's
  own allocator, which serializes every allocation.
