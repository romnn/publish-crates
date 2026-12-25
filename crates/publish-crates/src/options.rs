//! Options that select workspace packages and configure publishing.

use color_eyre::eyre;
use std::path::PathBuf;
use tokio::time::Duration;

/// Configures workspace package selection and publishing behavior.
#[derive(Debug)]
pub struct Options {
    /// Path to a package or workspace directory, or directly to its `Cargo.toml`.
    ///
    /// The path of a workspace member selects that package alone.
    /// The path of the workspace root selects every member, also when the root is a package itself.
    pub path: PathBuf,

    /// Registry token passed to Cargo as `CARGO_REGISTRY_TOKEN`.
    ///
    /// A value of [`None`] leaves Cargo's existing credentials and environment unchanged.
    pub registry_token: Option<String>,

    /// Stops after the checks that precede the first upload.
    ///
    /// Cargo packages every selected package and, unless [`Self::no_verify`] is set, builds it
    /// against the others.
    /// For crates.io, a missing description or license is an error too.
    pub dry_run: bool,

    /// Delay after a package becomes available before publishing its dependants.
    ///
    /// A value of [`None`] uses 30 seconds. The delay is not applied during a dry-run.
    pub publish_delay: Option<Duration>,

    /// Passes `--no-verify` to `cargo publish`.
    pub no_verify: bool,

    /// Replaces local path dependency requirements with exact workspace package versions.
    ///
    /// A local dependency such as `{ path = "../some/path" }` receives the version of the package
    /// at that path. Existing version requirements are also replaced.
    ///
    /// Development dependencies without a version remain path-only, so Cargo omits them from the
    /// published manifest.
    /// Any other dependency on a private local package, one with `publish = false`, is an error.
    ///
    /// The versions are written into the affected manifests while the run lasts.
    /// Because Cargo then has to accept changed manifests, uncommitted changes are refused before,
    /// unless `--allow-dirty` is among [`Self::extra_args`].
    pub resolve_versions: bool,

    /// Names of the packages to publish.
    ///
    /// [`None`] or an empty list includes every publishable package at [`Self::path`].
    /// A name that matches none of them is an error.
    pub include: Option<Vec<String>>,

    /// Names of the packages not to publish.
    ///
    /// Exclusion takes precedence over [`Self::include`].
    /// A name that matches no package of the workspace is an error.
    pub exclude: Option<Vec<String>>,

    /// Maximum retries after the initial attempt for a failure that passes by itself.
    ///
    /// Such a failure is a registry that is unavailable or limits the rate, or an index that does not
    /// list a local dependency yet.
    ///
    /// [`None`] uses twice the number of discovered workspace packages.
    pub max_retries: Option<usize>,

    /// Maximum number of packages to publish concurrently.
    ///
    /// [`None`] uses four. A value of zero is invalid.
    pub concurrency_limit: Option<usize>,

    /// Additional arguments passed to every `cargo publish` invocation.
    ///
    /// Each element is passed as one argument, without shell interpretation.
    /// Arguments that select packages or a manifest, such as `--package` or `--workspace`, are an
    /// error, because [`Self::path`], [`Self::include`] and [`Self::exclude`] decide that.
    pub extra_args: Vec<String>,
}

impl Options {
    /// Returns whether the caller lets Cargo publish uncommitted changes.
    pub(crate) fn allows_dirty(&self) -> bool {
        self.extra_args
            .iter()
            .any(|argument| argument == "--allow-dirty")
    }

    pub(crate) fn validate(&self) -> eyre::Result<()> {
        if self.concurrency_limit == Some(0) {
            eyre::bail!("concurrency limit must be greater than zero");
        }
        // Cargo would publish what these select in addition to the package that each call names.
        if let Some(argument) = self.extra_args.iter().find(|argument| {
            let (name, _) = argument.split_once('=').unwrap_or((argument, ""));
            let selects_packages = [
                "--package",
                "--workspace",
                "--all",
                "--exclude",
                "--manifest-path",
            ];
            selects_packages.contains(&name) || name.starts_with("-p")
        }) {
            eyre::bail!(
                "cannot forward {argument} to cargo publish: select packages by path, include and \
                 exclude"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use similar_asserts::assert_eq as sim_assert_eq;

    use crate::test_support::options;

    /// Refuses forwarded arguments that would publish more than the selected packages.
    #[test]
    fn rejects_forwarded_package_selection() {
        for (argument, is_rejected) in [
            ("-p", true),
            ("-pinternal", true),
            ("--package=internal", true),
            ("--workspace", true),
            ("--manifest-path", true),
            ("--registry", false),
        ] {
            let mut options = options(PathBuf::from("Cargo.toml"));
            options.extra_args = vec![argument.to_string()];
            sim_assert_eq!(options.validate().is_err(), is_rejected, "{argument}");
        }
    }

    #[test]
    fn rejects_zero_concurrency_limit() {
        let mut options = options(PathBuf::from("Cargo.toml"));
        options.concurrency_limit = Some(0);

        let error = options
            .validate()
            .expect_err("zero concurrency must be rejected");

        sim_assert_eq!(
            error.to_string(),
            "concurrency limit must be greater than zero"
        );
    }
}
