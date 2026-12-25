<h1 align="center">publish-crates</h1>

<p align="center">
    <a href="https://github.com/romnn/publish-crates/actions/workflows/build.yaml"
        ><img
            alt="build status"
            src="https://img.shields.io/github/actions/workflow/status/romnn/publish-crates/build.yaml?branch=main&label=build"
    /></a>
    <a href="https://github.com/romnn/publish-crates/actions/workflows/test.yaml"
        ><img
            alt="test status"
            src="https://img.shields.io/github/actions/workflow/status/romnn/publish-crates/test.yaml?branch=main&label=test"
    /></a>
    <a href="https://deps.rs/repo/github/romnn/publish-crates"
        ><img alt="dependency status" src="https://deps.rs/repo/github/romnn/publish-crates/status.svg"
    /></a>
    <a href="https://docs.rs/publish-crates"
        ><img alt="docs.rs" src="https://img.shields.io/docsrs/publish-crates/latest?label=docs.rs"
    /></a>
    <a href="https://crates.io/crates/publish-crates"
        ><img alt="crates.io" src="https://img.shields.io/crates/v/publish-crates"
    /></a>
</p>

`publish-crates` publishes Cargo workspace packages in dependency order. Independent packages can
publish concurrently; a package with local path dependencies waits until those dependencies are
in the registry's index.

The repository provides:

- `cargo-publish-crates`, a Cargo subcommand;
- `publish-crates`, the reusable Rust library;
- a composite GitHub Action.

## Installation

Pick one:

```bash
# With Homebrew
brew install --cask romnn/tap/cargo-publish-crates

# From source, which compiles it and takes a few minutes
cargo install --locked cargo-publish-crates
```

## Command-line usage

Run against the current workspace:

```bash
cargo publish-crates --dry-run
```

A dry run packages every package and builds it against the others, without uploading anything. A real
run makes the same check before its first upload, so that an error in one package is found while none
is published. The check builds from scratch, and needs Cargo 1.93 or newer. Give every changed package
a new version: one whose version the registry already has is checked as it is now, but not uploaded
again.

Select packages by Cargo package name. Exclusions take precedence over inclusions, and a name that
matches no package is an error:

```bash
cargo publish-crates \
  --path ./my-workspace \
  --include core,cli \
  --exclude internal-tools
```

The path of a workspace member selects that package alone. The registry must already have the
packages that a selected one depends on, unless they are selected too.

Arguments after `--` are forwarded to every `cargo publish` invocation, except those that select
packages, such as `--package` or `--workspace`:

```bash
cargo publish-crates -- --registry private
```

All packages of one run go to the same registry.

The corresponding environment variables use the `PUBLISH_CRATES_` prefix, such as
`PUBLISH_CRATES_DRY_RUN`, `PUBLISH_CRATES_REGISTRY_TOKEN`, and
`PUBLISH_CRATES_CONCURRENCY_LIMIT`.

## Resolving workspace versions

Cargo requires published path dependencies to carry a version requirement. Pass
`--resolve-versions` to replace local path dependency requirements with exact versions from their
workspace packages:

```toml
# Before
publish-crates = { path = "../publish-crates" }

# After
publish-crates = { path = "../publish-crates", version = "=0.0.29" }
```

The versions are written into package manifests and `[workspace.dependencies]` while the run lasts,
and the manifests are put back when it ends. After an interrupted run the versions are still there.
Cargo has to accept those edits, so the run first stops at any other uncommitted change in the
packages. Forward `--allow-dirty` to publish such changes.

A development dependency without a version stays as it is: Cargo omits it from the published
manifest, so it may point to a private package, to a dependant, or to the package itself. An entry in
`[workspace.dependencies]` that a normal or build dependency uses receives a version for every member
that inherits it, so declare such a development dependency by its `path` when two packages would
otherwise depend on each other. Any other dependency on a private local package is rejected.

## Minimum publish age

Cargo's `min-publish-age` registry setting rejects versions published too recently, including a
local dependency this tool published moments earlier.
When Cargo rejects the release of a local dependency for its age, the package is published again
with `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`.
Cargo applies that to the whole invocation, so registry dependencies that the workspace's
`Cargo.lock` does not pin, such as ones replaced through `[patch]`, may then resolve to versions
newer than the policy.
Any other age rejection that Cargo reports fails publishing without retries.
Set `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=deny` to keep the policy for every dependency.

## GitHub Action

```yaml
- uses: romnn/publish-crates@v0.1.2
  with:
    registry-token: ${{ secrets.CARGO_REGISTRY_TOKEN }}
    resolve-versions: true
    include: core,cli
    exclude: internal-tools
    concurrency-limit: 4
    max-retries: 5
```

An action that is pinned to a tag or commit after v0.1.2 runs the tool of the same release, while
`@main` runs the latest one. Set `version` to run another release.

`include` and `exclude` accept comma- or whitespace-separated package names. `extra-args` accepts a
shell-quoted argument string and forwards each parsed argument to `cargo publish`.

## Library

The [`publish-crates` API documentation](https://docs.rs/publish-crates) describes the option
semantics, manifest mutation behavior, defaults, and failure conditions.

## Development

Run the cargo plugin locally:

```bash
cargo run -p cargo-publish-crates -- --path ./path/to/crate
```

Run the same checks used by CI:

```bash
task lint:fc
task test:fc
task test:doc
task spellcheck
task cooldown:check
```
