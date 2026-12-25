//! Classification of `cargo publish` failures from Cargo's diagnostics.

use tokio::time::Duration;

/// Environment variable that overrides Cargo's `resolver.incompatible-publish-age` setting.
pub(crate) const INCOMPATIBLE_PUBLISH_AGE_ENV: &str = "CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE";

/// A dependency whose releases Cargo rejected as newer than the registry's `min-publish-age`.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct TooNewDependency<'a> {
    pub(crate) package: &'a str,
    /// Every release that matched the requirement but was rejected for its age.
    pub(crate) versions: Vec<&'a str>,
}

/// Returns the dependency whose releases Cargo rejected under the registry's `min-publish-age`.
///
/// Waiting does not help here, unlike for a version or feature the registry index does not list yet.
pub(crate) fn too_new_dependency(stderr: &str) -> Option<TooNewDependency<'_>> {
    const REQUIREMENT: &str = "failed to select a version for the requirement `";

    // Cargo names the requirement, then lists each rejected candidate on a line of its own.
    let (_, requirement) = stderr.split_once(REQUIREMENT)?;
    let (package, candidates) = requirement.split_once(" = ")?;
    let versions: Vec<&str> = candidates
        .lines()
        .filter_map(|line| {
            let candidate = line.trim_start().strip_prefix("version ")?;
            let (version, _) = candidate.split_once(" is too new (published ")?;
            Some(version)
        })
        .collect();
    if versions.is_empty() {
        return None;
    }
    Some(TooNewDependency { package, versions })
}

/// Returns whether `cargo publish` failed because the package version is already published.
///
/// A dry run reports an existing version only as a warning and goes on, so a later failure in the
/// same output is real.
/// The error is not anchored to the line start, because stripped progress output can precede it.
pub(crate) fn is_already_published(stderr: &str) -> bool {
    stderr
        .lines()
        .any(|line| line.contains("error: crate ") && line.contains(" already exists on "))
}

/// Returns the dependency for which Cargo found no matching version in the registry's index.
pub(crate) fn unresolved_dependency(stderr: &str) -> Option<&str> {
    // The package is not listed at all, or no listed version matches, or one lacks a feature.
    [
        "no matching package named `",
        "failed to select a version for the requirement `",
        "failed to select a version for `",
    ]
    .iter()
    .find_map(|message| {
        let (_, dependency) = stderr.split_once(message)?;
        // The closing quote ends a bare name, and a space ends the name in a requirement.
        dependency.split(['`', ' ']).next()
    })
}

/// Returns how long to wait for a registry failure to pass, or `None` when it is no such failure.
///
/// These are a rate limit, a server error, and a connection that broke or timed out.
/// Cargo itself repeats only downloads after them, never an upload.
pub(crate) fn registry_backoff(stderr: &str) -> Option<Duration> {
    // Cargo's warnings also name failures that a later try of its own got past.
    let (_, error) = stderr.split_once("error: ")?;

    // An upload's answer reads `(status 503 Service Unavailable)` or `got 503`, a download's `got 503`.
    let status = ["(status ", ", got "].iter().find_map(|label| {
        let (_, status) = error.split_once(label)?;
        status.get(..3)?.parse::<u16>().ok()
    });
    match status {
        // crates.io admits one new crate every ten minutes once its burst is used up.
        Some(429) => return Some(Duration::from_mins(10)),
        Some(500..=599) => return Some(Duration::from_mins(5)),
        _ => {}
    }

    // curl numbers a failed lookup, connection or transfer, as in `[7] Could not connect to server`.
    let is_broken_connection = error.lines().map(str::trim_start).any(|line| {
        // Cargo words a `503` that crates.io sends after 30 seconds as a timeout.
        line.starts_with("Request timed out after 30 seconds")
            || line.starts_with("transfer too slow: ")
            || [5, 6, 7, 16, 18, 28, 35, 52, 55, 56, 92]
                .iter()
                .any(|code| line.starts_with(&format!("[{code}] ")))
    });
    is_broken_connection.then_some(Duration::from_mins(5))
}

#[cfg(test)]
mod tests {
    use indoc::{formatdoc, indoc};
    use similar_asserts::assert_eq as sim_assert_eq;
    use tokio::time::Duration;

    /// Waits for a registry that is busy, down or unreachable, in the words of cargo 1.100.
    #[test]
    fn waits_only_for_registry_failures_that_pass() {
        let rate_limit = indoc! {"
            error: failed to publish micromux v0.4.6 to registry at https://crates.io

            Caused by:
              the remote server responded with an error (status 429 Too Many Requests): try again later
        "};
        let upload_without_message = indoc! {"
            error: failed to publish micromux v0.4.6 to registry at https://crates.io

            Caused by:
              failed to get a 200 OK response, got 503
              body:
              <html>down</html>
        "};
        let index = indoc! {"
            error: failed to get successful HTTP response from `https://index.crates.io/mi/cr/micromux` (127.0.0.1), got 500
            body:
            <html>index trouble</html>
        "};
        let connection = indoc! {"
            error: failed to update registry `private`

            Caused by:
              [7] Could not connect to server (Failed to connect to 127.0.0.1:1)
        "};
        let timeout = indoc! {"
            error: failed to publish micromux v0.4.6 to registry at https://crates.io

            Caused by:
              Request timed out after 30 seconds. If you're trying to upload a crate it may be too large.
        "};
        let forbidden = indoc! {"
            error: failed to publish micromux v0.4.6 to registry at https://crates.io

            Caused by:
              the remote server responded with an error (status 403 Forbidden): not an owner
        "};
        // Cargo got past the network error, so only the compile error counts.
        let compile_error = indoc! {"
            warning: spurious network error (3 tries remaining): [6] Could not resolve hostname
            error[E0308]: mismatched types
            error: could not compile `micromux` (lib) due to 1 previous error
            error: failed to verify package tarball
        "};
        let no_token = "error: no token found, please run `cargo login`\n";

        for (stderr, minutes) in [
            (rate_limit, Some(10)),
            (upload_without_message, Some(5)),
            (index, Some(5)),
            (connection, Some(5)),
            (timeout, Some(5)),
            (forbidden, None),
            (compile_error, None),
            (no_token, None),
        ] {
            sim_assert_eq!(
                super::registry_backoff(stderr),
                minutes.map(Duration::from_mins),
                "{stderr}"
            );
        }
    }

    /// Recognizes only Cargo's min-publish-age rejection, quoted from cargo 1.100.
    #[test]
    fn detects_dependencies_rejected_by_min_publish_age() {
        let too_new = indoc! {r#"
            error: failed to prepare local package for uploading

            Caused by:
              failed to select a version for the requirement `micromux = "=0.4.6"`
                version 0.4.6 is too new (published 35 seconds ago, minimum age 1 week)
              location searched: crates.io index
              required by package `micromux-control v0.4.6 (/repo/crates/micromux-control)`
              help: to preserve the min-publish-age, downgrade the requirement to "0.4.2"
              help: to use too-new packages anyways, re-resolve with `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`
        "#};
        // A dry run warns about an existing version before the resolution error that fails it.
        let dry_run = formatdoc! {"
            warning: crate micromux-control@0.4.6 already exists on crates.io index
            {too_new}"};
        // A version the index does not list yet can appear while waiting.
        let missing_version = indoc! {r#"
            error: failed to select a version for the requirement `micromux = "=0.4.7"`
            candidate versions found which didn't match: 0.4.6, 0.4.5, 0.4.4, ...
            location searched: crates.io index
            required by package `micromux-control v0.4.7 (/repo/crates/micromux-control)`
        "#};
        // So can a feature, when the index still ends at an older version.
        let feature_conflict = indoc! {"
            error: failed to select a version for `micromux`.
                ... required by package `micromux-control v0.4.7 (/repo/crates/micromux-control)`
            versions that meet the requirements `^0.4` are: 0.4.6
            the package `micromux-control` depends on `micromux`, with features: `control` but `micromux` does not have these features.
            failed to select a version for `micromux` which could resolve this conflict
        "};

        // A caret requirement can match several releases that are all too new.
        let several = indoc! {r#"
            error: failed to select a version for the requirement `micromux = "^0.4"`
              version 0.4.5 is too new (published 2 days ago, minimum age 1 week)
              version 0.4.6 is too new (published 35 seconds ago, minimum age 1 week)
            location searched: crates.io index
        "#};

        // Rejection names the package and every rejected release
        let micromux = Some(super::TooNewDependency {
            package: "micromux",
            versions: vec!["0.4.6"],
        });
        sim_assert_eq!(super::too_new_dependency(too_new), micromux);
        sim_assert_eq!(super::too_new_dependency(&dry_run), micromux);
        sim_assert_eq!(
            super::too_new_dependency(several),
            Some(super::TooNewDependency {
                package: "micromux",
                versions: vec!["0.4.5", "0.4.6"],
            })
        );

        // Index lag is no age rejection, and names the dependency to wait for
        let missing_package = "error: no matching package named `micromux` found\n";
        for stderr in [missing_version, feature_conflict, missing_package] {
            sim_assert_eq!(super::too_new_dependency(stderr), None);
            sim_assert_eq!(super::unresolved_dependency(stderr), Some("micromux"));
        }
    }

    /// Treats only Cargo's duplicate error as published, not the warning a dry run prints.
    #[test]
    fn detects_already_published_versions() {
        let error = indoc! {"
                Updating crates.io index
            error: crate micromux@0.4.6 already exists on crates.io index
        "};
        let dry_run_warning = indoc! {"
            warning: crate micromux@0.4.6 already exists on crates.io index
            error: could not compile `micromux` (lib) due to 1 previous error
        "};

        let private_registry = "error: crate micromux@0.4.6 already exists on `private` index\n";

        // Forced progress output loses its carriage return when terminal escapes are stripped.
        let after_progress = "    Updating crates.io index    error: crate micromux@0.4.6 \
                              already exists on crates.io index\n";

        assert!(super::is_already_published(error));
        assert!(super::is_already_published(private_registry));
        assert!(super::is_already_published(after_progress));
        assert!(!super::is_already_published(dry_run_warning));
    }
}
