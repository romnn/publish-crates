# Changelog

## Unreleased

- **The Linux binaries use mimalloc.** The musl builds of `cargo-publish-crates` and
  `publish-crates-action` no longer use musl's own allocator, which serializes every allocation.
