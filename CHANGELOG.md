# Changelog

## Unreleased

## v0.2.0

- **Breaking: dry runs and releases need Cargo 1.93 or newer.** They check all packages before the
  first upload, so an error in a dependant is found while nothing is published. Every selected
  package is packaged and built against the others, also one with local dependencies, which a dry
  run with `resolve-versions` used to skip. Runs take longer, because the check builds everything
  from scratch.
- **The registry token no longer appears in errors or in `--help`.** In earlier versions, the error
  of a failed publish and the help contain a token that was passed to the tool. GitHub Actions masks
  it when it comes from a secret; replace a token that is readable in any other log. A failed
  publish is now reported with the package, its version and Cargo's own message.
- **Breaking: only the selected packages are published.** A root package no longer publishes the
  workspace's default members with it, and the path of a workspace member selects that package
  alone.
- **Breaking: a selection that cannot be right stops the run before anything is published.** This is
  a name to include or exclude that matches no package, and a forwarded argument that selects
  packages, such as `--package` or `--workspace`.
- **Breaking: a missing description or license is an error when publishing to crates.io**, which
  requires both.
- **Breaking: all packages of one run have to go to the same registry.**
- **Breaking: `resolve-versions` refuses uncommitted changes.** A run stops at the start when a
  package has any, unless `--allow-dirty` is forwarded. The versions that the run writes are put
  back when it ends. They used to stay in the manifests.
- **Breaking: the library no longer exports `PublishError`**, which no function returned.
- **`cargo publish-crates` works.** The installed subcommand rejected its own name as an unexpected
  argument, and only the direct call `cargo-publish-crates` worked.
- **A pinned action runs the tool of the same release.** An action that is pinned to a tag or commit
  no longer runs whatever release is newest. `@main` still runs the latest release, and the
  `version` input still chooses another one.
- **Publishing to a private registry works.** The tool relies on Cargo, which waits until the
  registry it published to lists the new version, instead of asking crates.io. A version that the
  registry already has counts as published on every registry.
- **A failure that cannot pass by itself ends the run at once.** Only rate limits, server errors,
  network failures and a local dependency that the index does not list yet are retried. A compile
  error, an uncommitted change or a missing token no longer waits five minutes per attempt.
- **After a failure, uploads that are already running finish.** No other package starts and nothing
  is retried, and the error lists the packages that were published and those that were not.
- **A selected package may depend on one that is not selected**, as long as the registry has it
  already.
- **The command line splits package names at commas.** `--include core,cli` and
  `PUBLISH_CRATES_INCLUDE_PACKAGES=core,cli` name two packages, as in the action.
- **Development dependencies without a version no longer block publishing.** They stay as they are,
  also with `resolve-versions`, and do not order the packages. A crate can use itself or one of its
  dependants in its tests. Packages that still depend on each other are named before the first
  upload.
- **An entry in `[workspace.dependencies]` that only development dependencies inherit stays without
  a version too**, even when another crate depends on the same package through a different entry or
  a path.
- **The Linux release binaries use mimalloc as Rust's global allocator.** Rust allocations no longer
  go through musl's own allocator, which serializes every allocation.

## v0.1.2

- **A release no longer fails between two packages because of an unrelated dependency.** After each
  upload, only the workspace's own entries in `Cargo.lock` are refreshed. Refreshing all of them
  failed when `min-publish-age` allowed no matching release of a dependency.

## v0.1.1

- **Workspaces can be published under Cargo's `min-publish-age`.** When Cargo rejects a local
  dependency because it was published moments ago, the package is published again with
  `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`. Set that variable to `deny` to keep the policy
  for every dependency.
- **Any other dependency that is too new fails at once**, instead of after all retries.
- **Failures are recognized in colored output**, such as with `--color always`.
- **A dry run no longer hides a failure of a package whose version is already published.**
- **The Homebrew cask clears the macOS quarantine without the stanza that Homebrew deprecated.**

## v0.1.0

- **Breaking: there is no container image any more.** `ghcr.io/romnn/publish-crates` stays at
  v0.0.29.
- **Breaking: in the library, `Options` has the new field `extra_args`.**
- **The action follows `include`, `exclude`, `extra-args`, `concurrency-limit` and `max-retries`.**
  They used to be ignored, so the action published every package. Names are separated by commas or
  whitespace.
- **Arguments after `--` are passed on to `cargo publish`**, as in
  `cargo-publish-crates -- --registry private`.
- **`resolve-versions` handles renamed dependencies, dependencies under `[target]` and pre-release
  versions.** It also replaces an outdated version in `[workspace.dependencies]`, which used to
  stay.
- **A development dependency on a package with `publish = false` no longer blocks publishing**, if
  it has no version. Cargo leaves it out of the published manifest.
- **`max-retries` counts the retries after the first attempt.** It used to include that attempt.
- **A concurrency limit of zero is an error.** Such a run used to hang.

## v0.0.29

- **The Homebrew cask declares support for Linux next to macOS.**

## v0.0.28

- **The first published version with the changes of v0.0.27**, whose release failed.

## v0.0.27

This version was tagged but never published.

- **Breaking: Homebrew installs a cask instead of a formula.** Use
  `brew install --cask romnn/tap/cargo-publish-crates`.
- **`resolve-versions` adds versions to `[workspace.dependencies]`**, so members can inherit a local
  dependency with `workspace = true`.
- **A dependency without a version fails at once**, instead of after all retries.

## v0.0.26

- **The action's `version` input chooses the release of the tool.** It used to be ignored.

## v0.0.25

- **The log shows the time of the next attempt as hours, minutes and seconds.**

## v0.0.24

- **The first binaries with the changes of v0.0.23**, which is only on crates.io.
- **A first attempt to publish is no longer logged as a warning.**

## v0.0.23

- **Breaking: in the library, `publish` takes `Options` instead of `Arc<Options>`.**
- **By default, a package is attempted up to twice as many times as the workspace has packages.**
  The default used to be 10, and 5 in the action.

## v0.0.22

- **There are binaries for Windows on ARM.**
- **There is a container image**, `ghcr.io/romnn/publish-crates`.

## v0.0.21

- **The first binaries with the changes of v0.0.19.** The Linux ones are statically linked and no
  longer need glibc.

## v0.0.20

No user-facing changes. This version is only on crates.io.

## v0.0.19

This version is only on crates.io.

- **Breaking: the environment variables start with `PUBLISH_CRATES_`**, such as
  `PUBLISH_CRATES_REGISTRY_TOKEN` instead of `REGISTRY_TOKEN`.
- **Breaking: in the library, `Options` has the new fields `max_retries` and `concurrency_limit`.**
- **A failed upload is retried**, after ten minutes when crates.io limits the rate and after five
  otherwise. `--max-retries` sets how often.
- **`--concurrency-limit` sets how many packages are published at the same time.** The default is 4
  instead of 5.
- **A version that is already on crates.io counts as published**, so a release that stopped halfway
  can be run again.
- **The action works again.** In v0.0.18, it did not run the tool.

## v0.0.18

- **Breaking: the release archives have new names**, such as
  `cargo-publish-crates_0.0.18_linux_amd64.tar.gz`, and there are none for 32-bit systems any more.
- **Homebrew installs the command line tool** with `brew install romnn/tap/cargo-publish-crates`.
- **The action no longer needs Node.js.** It runs the latest release of the tool instead of its own.

## v0.0.17

- **The action runs on Node.js 20** instead of 16.

## v0.0.16

- **The first binaries with the changes of v0.0.14**, now for macOS as well.

## v0.0.15

No user-facing changes. This version is only on crates.io.

## v0.0.14

This version is only on crates.io.

- **A dry run with `--resolve-versions` leaves the manifests unchanged.**
- **A package with a local dependency that will not be published is an error that names both.**
- **The error about a dependency without a version suggests `--resolve-versions`.**

## v0.0.13

- **The library and the command line tool are on crates.io.** `cargo install cargo-publish-crates`
  installs the tool.

## v0.0.12

No user-facing changes.

## v0.0.11

No user-facing changes. This version was tagged but never published.

## v0.0.10

- **The first published version with the changes of v0.0.9**, whose release failed.
- **There are binaries of the command line tool**, next to those of the action.

## v0.0.9

This version was tagged but never published.

- **Every option can be set through an environment variable**, such as `DRY_RUN` or
  `REGISTRY_TOKEN`.
- **A dry run with `--resolve-versions` skips Cargo's check for packages with local dependencies.**
  It failed for all of them, because the versions they need are not published yet.
- **Errors about a dependency name the package that declares it.**

## v0.0.8

- **The action fails when publishing fails.** The step used to succeed.
- **At most five packages are published at the same time.** There used to be no limit.
- **Progress is logged as information** instead of as warnings.

## v0.0.7

- **A package waits 30 seconds after its dependencies are published**, unless `publish-delay` sets
  another time.
- **The action accepts durations in upper case**, such as `30S`.

## v0.0.6

- **The action runs the tool of its own release.** It used to look for the version in the
  `Cargo.toml` of the project that it publishes, and in v0.0.4 and v0.0.5 it did not start.

## v0.0.5

- **A dry run passes `--offline` for packages with local dependencies**, which are not on crates.io
  yet.

## v0.0.4

No user-facing changes that work: the action does not start in this version.

## v0.0.3

- **`--resolve-versions` writes the versions into the manifests.** They used to be left out.

## v0.0.2

The first version that publishes anything.

- **There is a GitHub action**, `romnn/publish-crates`.
- **Breaking: `--token`, `--check-repo` and `--ignore-unpublished` are gone.** They had no effect.
- **Breaking: `--publish-delay` takes a duration** such as `30s`, not a number of seconds.

## v0.0.1

The first tagged version. It finds the packages of a workspace and their order, but does not publish
them yet.
