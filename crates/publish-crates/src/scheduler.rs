//! Concurrent publishing of the selected packages in dependency order.

use crate::Options;
use crate::graph::build_dag;
use crate::package::{Package, find_packages};
use crate::workspace::update_workspace_dependencies;
use action_core as action;
use color_eyre::eyre;
use futures::Future;
use futures::stream::{FuturesUnordered, StreamExt};
use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;

/// Publishes selected workspace packages to crates.io in dependency order.
///
/// Local path dependencies form the publishing graph. Independent packages run concurrently up to
/// [`Options::concurrency_limit`], while each dependant waits for its dependencies to appear on the
/// registry.
///
/// Versionless development dependencies on private packages are excluded because Cargo omits them
/// from the published manifest.
///
/// When the registry's `min-publish-age` rejects the release of a local dependency as too new, the
/// package is published again with `CARGO_RESOLVER_INCOMPATIBLE_PUBLISH_AGE=allow`.
/// Cargo applies that to the whole invocation, including registry dependencies that the workspace
/// lockfile does not pin.
/// Setting that variable in the process environment, such as to `deny`, disables the exemption.
///
/// # Errors
///
/// Returns an error when the options or Cargo metadata are invalid, dependency versions cannot be
/// resolved, a selected package depends on an excluded package, `cargo publish` fails permanently,
/// or a published package does not become available before the registry timeout.
/// A dependency that `min-publish-age` rejects fails at once, unless the exemption above applies.
pub async fn publish(mut options: Options) -> eyre::Result<()> {
    options.validate()?;
    action::info!("searching cargo packages at {}", options.path.display());

    let manifest_path = if options.path.is_file() {
        options.path.clone()
    } else {
        options.path.join("Cargo.toml")
    };
    let mut metadata = cargo_metadata::MetadataCommand::new()
        .manifest_path(&manifest_path)
        .exec()?;

    let mut packages: HashMap<PathBuf, Arc<Package>> = find_packages(&metadata, &options).collect();
    // For workspaces using `[workspace.dependencies]`, ensure local path
    // dependencies have explicit versions before we start publishing.
    let workspace_changed = update_workspace_dependencies(&metadata, &packages, &options).await?;
    if workspace_changed && !options.dry_run {
        // Cargo metadata retains the old requirements, so reload it after manifest mutation.
        metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&manifest_path)
            .exec()?;
        packages = find_packages(&metadata, &options).collect();
    }
    build_dag(&metadata, &packages, &options).await?;

    action::info!(
        "found packages: {:?}",
        packages
            .values()
            .map(|p| p.inner.name.clone())
            .collect::<Vec<_>>()
    );

    options.max_retries = Some(options.max_retries.unwrap_or(2 * packages.len()));
    let options = Arc::new(options);

    if packages.is_empty() {
        // Fast path: nothing to publish.
        return Ok(());
    }
    let ready = packages.values().filter(|p| p.ready()).cloned().collect();
    let limit = options.concurrency_limit.unwrap_or(4);
    publish_in_dependency_order(ready, limit, |p| p.publish(Arc::clone(&options))).await?;

    if !packages
        .values()
        .all(|p| !p.should_publish || p.published())
    {
        eyre::bail!("not all published");
    }

    Ok(())
}

/// Publishes `ready` packages and the dependants they unblock, at most `limit` at a time.
///
/// A package that should not be published is skipped without unblocking its dependants.
///
/// # Errors
///
/// Returns the first error of `publish_package`, without waiting for the other packages.
async fn publish_in_dependency_order<F, Fut>(
    mut ready: VecDeque<Arc<Package>>,
    limit: usize,
    mut publish_package: F,
) -> eyre::Result<()>
where
    F: FnMut(Arc<Package>) -> Fut,
    Fut: Future<Output = eyre::Result<Arc<Package>>>,
{
    let mut tasks = FuturesUnordered::new();
    loop {
        while tasks.len() < limit {
            match ready.pop_front() {
                Some(p) if !p.should_publish => {
                    action::info!(
                        "[{}@{}] skipping (publish=false)",
                        p.inner.name,
                        p.inner.version
                    );
                }
                Some(p) => tasks.push(publish_package(p)),
                None => break,
            }
        }

        match tasks.next().await {
            Some(Err(err)) => {
                eyre::bail!("a task failed: {err}");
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
            // Nothing is running and nothing is ready.
            None => return Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use indoc::formatdoc;
    use similar_asserts::assert_eq as sim_assert_eq;

    use crate::test_support::{options, package_map, write_member};

    /// Publishes five independent packages under `limit` and returns the most that ran at once.
    async fn most_concurrent_publishes(limit: usize) -> usize {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let names = ["a", "b", "c", "d", "e"];
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        let members = names.map(|name| format!(r#""crates/{name}""#)).join(", ");
        std::fs::write(
            &workspace_manifest_path,
            formatdoc! {r#"
                [workspace]
                members = [{members}]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        for name in names {
            write_member(temp.path(), name, "");
        }
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let packages = package_map(&metadata, &options(workspace_manifest_path));

        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let published = Arc::new(AtomicUsize::new(0));
        super::publish_in_dependency_order(packages.into_values().collect(), limit, |package| {
            let (running, most, published) = (
                Arc::clone(&running),
                Arc::clone(&most),
                Arc::clone(&published),
            );
            async move {
                let now = running.fetch_add(1, Ordering::SeqCst) + 1;
                most.fetch_max(now, Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                running.fetch_sub(1, Ordering::SeqCst);
                published.fetch_add(1, Ordering::SeqCst);
                Ok(package)
            }
        })
        .await
        .expect("every publish succeeds");

        sim_assert_eq!(published.load(Ordering::SeqCst), names.len());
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
}
