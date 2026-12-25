//! Concurrent publishing of the selected packages in dependency order.

use crate::Options;
use crate::graph::build_dag;
use crate::manifest::ManifestEdits;
use crate::package::{Package, find_packages, package_list};
use crate::preflight::{check_committed, check_publishable};
use crate::workspace::update_workspace_dependencies;
use action_core as action;
use color_eyre::eyre;
use futures::Future;
use futures::stream::{FuturesUnordered, StreamExt};
use std::collections::VecDeque;
use std::sync::Arc;
use tokio::sync::watch;

/// Publishes selected workspace packages in dependency order.
///
/// Local path dependencies form the publishing graph. Independent packages run concurrently up to
/// [`Options::concurrency_limit`], while each dependant waits for its dependencies to appear in the
/// index of the registry they are published to.
///
/// Development dependencies without a version are no part of the graph, because Cargo omits them from
/// the published manifest.
///
/// Before the first upload, Cargo packages and builds all selected packages against each other, so
/// that an error in one of them is found while none is published.
///
/// When the registry's `min-publish-age` rejects the release of a local dependency as too new, the
/// package is published again with `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`.
/// Cargo applies that to the whole invocation, including registry dependencies that the workspace
/// lockfile does not pin.
/// Setting that variable in the process environment, such as to `deny`, disables the exemption.
///
/// # Errors
///
/// Returns an error when the options or Cargo metadata are invalid, an included or excluded name
/// matches no package, dependency versions cannot be resolved, a selected package depends on a
/// private one, selected packages depend on each other, or a package cannot be published.
///
/// A failed `cargo publish` is repeated only when the failure passes by itself: the registry is
/// unavailable or limits the rate, or its index does not list a local dependency yet.
/// After any other failure no further package starts and nothing is retried.
/// Calls that are already running finish, and the error names the packages that were published and
/// those that were not.
///
/// A dependency that `min-publish-age` rejects fails at once, unless the exemption above applies.
pub async fn publish(options: Options) -> eyre::Result<()> {
    options.validate()?;
    let edits = ManifestEdits::default();
    let result = publish_with_edits(options, &edits).await;
    edits.restore();
    result
}

/// Publishes the selected packages, leaving the manifests it changes in `edits`.
async fn publish_with_edits(mut options: Options, edits: &ManifestEdits) -> eyre::Result<()> {
    action::info!("searching cargo packages at {}", options.path.display());

    let manifest_path = if options.path.is_file() {
        options.path.clone()
    } else {
        options.path.join("Cargo.toml")
    };
    let mut metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(&manifest_path)
        .exec()?;

    let mut packages = find_packages(&metadata, &options)?;
    let selected: Vec<_> = packages
        .values()
        .filter(|package| package.should_publish)
        .cloned()
        .collect();
    action::info!("selected packages: {}", package_list(selected.iter()));
    // Without a package to name, Cargo would choose the packages itself.
    if selected.is_empty() {
        return Ok(());
    }

    if options.resolve_versions && !options.allows_dirty() {
        check_committed(&selected, &metadata).await?;
    }
    // For workspaces using `[workspace.dependencies]`, ensure local path
    // dependencies have explicit versions before we start publishing.
    if update_workspace_dependencies(&metadata, &packages, &options, edits).await? {
        // Cargo metadata retains the old requirements, so reload it after manifest mutation.
        metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&manifest_path)
            .exec()?;
        packages = find_packages(&metadata, &options)?;
    }
    build_dag(&metadata, &packages, &options, edits).await?;

    action::info!("checking that the packages can be published");
    check_publishable(&selected, &metadata, &options).await?;
    if options.dry_run {
        return Ok(());
    }

    options.max_retries = Some(options.max_retries.unwrap_or(2 * packages.len()));
    let options = Arc::new(options);
    let ready = packages.values().filter(|p| p.ready()).cloned().collect();
    let limit = options.concurrency_limit.unwrap_or(4);
    let failures = publish_in_dependency_order(ready, limit, |p, run_failed| {
        p.publish(Arc::clone(&options), run_failed)
    })
    .await;

    let (published, unpublished): (Vec<_>, Vec<_>) = packages
        .into_values()
        .filter(|package| package.should_publish)
        .partition(|package| package.published());
    if unpublished.is_empty() {
        return Ok(());
    }
    let mut report: Vec<_> = failures.iter().map(ToString::to_string).collect();
    report.push(format!(
        "published: {}; not published: {}",
        package_list(published.iter()),
        package_list(unpublished.iter()),
    ));
    eyre::bail!("{}", report.join("\n"));
}

/// Publishes `ready` packages and the dependants they unblock, at most `limit` at a time.
///
/// A package that should not be published is skipped without unblocking its dependants.
///
/// After a failure no further package is started, but the running ones finish: an upload that is cut
/// off may still reach the registry.
/// The receiver that `publish_package` gets turns true then, so that it does not wait for a retry.
/// Returns every failure.
async fn publish_in_dependency_order<F, Fut>(
    mut ready: VecDeque<Arc<Package>>,
    limit: usize,
    mut publish_package: F,
) -> Vec<eyre::Report>
where
    F: FnMut(Arc<Package>, watch::Receiver<bool>) -> Fut,
    Fut: Future<Output = eyre::Result<Arc<Package>>>,
{
    let mut tasks = FuturesUnordered::new();
    let mut failures = Vec::new();
    let run_failed = watch::Sender::new(false);
    loop {
        while failures.is_empty() && tasks.len() < limit {
            match ready.pop_front() {
                Some(p) if !p.should_publish => {
                    action::info!(
                        "[{}@{}] skipping (not selected for publishing)",
                        p.inner.name,
                        p.inner.version
                    );
                }
                Some(p) => tasks.push(publish_package(p, run_failed.subscribe())),
                None => break,
            }
        }

        match tasks.next().await {
            Some(Err(err)) => {
                failures.push(err);
                run_failed.send_replace(true);
            }
            Some(Ok(completed)) => {
                // Newly unblocked dependants
                ready.extend(
                    completed
                        .dependants
                        .read()
                        .values()
                        .filter(|d| d.ready() && !d.published())
                        .cloned(),
                );
            }
            // Nothing is running, and nothing is ready or may still start.
            None => return failures,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::path::Path;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use color_eyre::eyre;
    use indoc::indoc;
    use parking_lot::Mutex;
    use similar_asserts::assert_eq as sim_assert_eq;

    use crate::package::Package;
    use crate::test_support::{options, package_map, write_member};

    /// Creates packages without dependencies and returns them in the order of `names`.
    fn independent_packages(workspace: &Path, names: &[&str]) -> VecDeque<Arc<Package>> {
        let workspace_manifest_path = workspace.join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/*"]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        for name in names {
            write_member(workspace, name, "");
        }
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let packages = package_map(&metadata, &options(workspace_manifest_path));
        names
            .iter()
            .filter_map(|name| {
                packages
                    .values()
                    .find(|package| package.inner.name == *name)
                    .cloned()
            })
            .collect()
    }

    /// Publishes five independent packages under `limit` and returns the most that ran at once.
    async fn most_concurrent_publishes(limit: usize) -> usize {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let packages = independent_packages(temp.path(), &["a", "b", "c", "d", "e"]);
        let count = packages.len();

        let running = AtomicUsize::new(0);
        let most = AtomicUsize::new(0);
        let published = AtomicUsize::new(0);
        let failures = super::publish_in_dependency_order(packages, limit, async |package, _| {
            let now = running.fetch_add(1, Ordering::SeqCst) + 1;
            most.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            running.fetch_sub(1, Ordering::SeqCst);
            published.fetch_add(1, Ordering::SeqCst);
            Ok(package)
        })
        .await;

        assert!(failures.is_empty(), "every publish succeeds: {failures:?}");
        sim_assert_eq!(published.load(Ordering::SeqCst), count);
        most.load(Ordering::SeqCst)
    }

    #[tokio::test]
    async fn never_publishes_more_packages_at_once_than_the_limit() {
        sim_assert_eq!(most_concurrent_publishes(2).await, 2);
    }

    #[tokio::test]
    async fn publishes_every_ready_package_at_once_under_an_unbounded_limit() {
        sim_assert_eq!(most_concurrent_publishes(usize::MAX).await, 5);
    }

    /// Lets the running package finish after another one failed, tells it so, and starts no third one.
    #[tokio::test]
    async fn a_failure_stops_only_what_has_not_started() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let packages = independent_packages(temp.path(), &["rejected", "running", "waiting"]);

        let finished = Mutex::new(Vec::new());
        let failures =
            super::publish_in_dependency_order(packages, 2, async |package, mut failed| {
                if package.inner.name == "rejected" {
                    return Err(eyre::eyre!("rejected"));
                }
                failed.wait_for(|failed| *failed).await?;
                finished.lock().push(package.inner.name.to_string());
                Ok(package)
            })
            .await;

        sim_assert_eq!(finished.into_inner(), ["running"]);
        sim_assert_eq!(
            failures.iter().map(ToString::to_string).collect::<Vec<_>>(),
            ["rejected"]
        );
    }
}
