# Changelog

## Unreleased

- **The Linux release binaries use mimalloc as Rust's global allocator.** In the musl builds of
  `cargo-publish-crates` and `publish-crates-action`, Rust allocations no longer go through musl's
  own allocator, which serializes every allocation.
- **Publish errors name the package instead of the command.** A failed `cargo publish` is reported
  with the package, its version and Cargo's own message, and `--help` no longer shows the current
  value of `PUBLISH_CRATES_REGISTRY_TOKEN`. Errors of earlier versions contain the registry token.
  GitHub Actions masks it when it comes from a secret; replace a token that is readable in any other
  log.
