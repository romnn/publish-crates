# Changelog

## Unreleased

- **The Linux release binaries use mimalloc as Rust's global allocator.** In the musl builds of
  `cargo-publish-crates` and `publish-crates-action`, Rust allocations no longer go through musl's
  own allocator, which serializes every allocation.
- **`cargo publish-crates` works.** The installed subcommand rejected its own name as an unexpected
  argument, and only the direct call `cargo-publish-crates` worked.
- **Publish errors name the package instead of the command.** A failed `cargo publish` is reported
  with the package, its version and Cargo's own message, and `--help` no longer shows the current
  value of `PUBLISH_CRATES_REGISTRY_TOKEN`. In earlier versions, these errors and the help contain a
  registry token that was passed to the tool. GitHub Actions masks it when it comes from a secret;
  replace a token that is readable in any other log.
- **A pinned action runs the tool of the same release.** An action that is pinned to a tag or commit
  no longer runs whatever release is newest. `@main` still runs the latest release, and the `version`
  input still chooses another one.
- **Publishing to a private registry works.** The tool relies on Cargo, which waits until the registry
  it published to lists the new version, instead of asking crates.io. A version that the registry
  already has counts as published on every registry.
- **A failure that cannot pass by itself ends the run at once.** Only rate limits, server errors,
  network failures and a local dependency that the index does not list yet are retried. A compile
  error, an uncommitted change or a missing token no longer waits five minutes per attempt. The
  library no longer exports `PublishError`, which no function returned.
- **After a failure, uploads that are already running finish.** No other package starts and nothing is
  retried, and the error lists the packages that were published and those that were not.
- **Only the selected packages are published.** A root package no longer publishes the workspace's
  default members with it, and the path of a workspace member selects that package alone. A name to
  include or exclude that matches no package stops the run before anything is published, and so does a
  forwarded argument that selects packages, such as `--package` or `--workspace`. A selected package
  may depend on one that is not selected, as long as the registry has it already.
- **The command line splits package names at commas.** `--include core,cli` and
  `PUBLISH_CRATES_INCLUDE_PACKAGES=core,cli` name two packages, as in the action.
- **All packages are checked before the first upload.** A dry run packages every selected package and
  builds it against the others, also packages with local dependencies, which it skipped before. A real
  run makes the same check first, so an error in a dependant is found while nothing is published. A
  missing description or license, which crates.io requires, is an error too. All packages of one run
  have to go to the same registry. Dry runs and releases take longer, because the check builds
  everything from scratch, and they need Cargo 1.93 or newer.
- **`resolve-versions` refuses uncommitted changes.** A run stops at the start when a package has
  uncommitted changes, unless `--allow-dirty` is forwarded. The versions that the run writes itself
  are put back when it ends.
- **Development dependencies without a version no longer block publishing.** They stay as they are,
  also with `resolve-versions`, and do not order the packages. A crate can use itself or one of its
  dependants in its tests. An entry in `[workspace.dependencies]` that only development dependencies
  inherit stays as it is too, even when another crate depends on the same package through a different
  entry or a path. Packages that still depend on each other are named before the first upload.
