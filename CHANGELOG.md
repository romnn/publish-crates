# Changelog

## Unreleased

- **The Linux release binaries use mimalloc as Rust's global allocator.** In the musl builds of
  `cargo-publish-crates` and `publish-crates-action`, Rust allocations no longer go through musl's
  own allocator, which serializes every allocation.
- **Publish errors name the package instead of the command.** A failed `cargo publish` is reported
  with the package, its version and Cargo's own message, and `--help` no longer shows the current
  value of `PUBLISH_CRATES_REGISTRY_TOKEN`. In earlier versions, these errors and the help contain a
  registry token that was passed to the tool. GitHub Actions masks it when it comes from a secret;
  replace a token that is readable in any other log.
- **Publishing to a private registry works.** The tool relies on Cargo, which waits until the registry
  it published to lists the new version, instead of asking crates.io. A version that the registry
  already has counts as published on every registry.
- **A failure that cannot pass by itself ends the run at once.** Only rate limits, server errors,
  network failures and a local dependency that the index does not list yet are retried. A compile
  error, an uncommitted change or a missing token no longer waits five minutes per attempt. The
  library no longer exports `PublishError`, which no function returned.
- **After a failure, uploads that are already running finish.** Nothing new starts, also no retry, and
  the error lists the packages that were published and those that were not.
