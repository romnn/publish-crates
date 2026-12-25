//! Validation of local dependencies and construction of the publishing graph.

use crate::Options;
use crate::manifest::{ManifestEdits, dependency_declaration, update_dependency_version};
use crate::package::{Package, package_list};
use cargo_metadata::DependencyKind;
use color_eyre::{Section, eyre};
use futures::stream::{self, StreamExt};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

async fn prepare_package(
    package: &Arc<Package>,
    workspace_manifest: &toml_edit::DocumentMut,
    packages: &HashMap<PathBuf, Arc<Package>>,
    options: &Options,
    edits: &ManifestEdits,
) -> eyre::Result<()> {
    use toml_edit::DocumentMut;
    let original = tokio::fs::read_to_string(&package.inner.manifest_path).await?;
    let mut manifest = original.parse::<DocumentMut>()?;
    let mut need_update = false;

    for dependency in &package.inner.dependencies {
        let mut dependency_version = dependency.req.clone();
        if let Some(path) = dependency.path.as_ref().map(PathBuf::from) {
            let declaration = dependency_declaration(
                &manifest,
                workspace_manifest,
                &package.inner.name,
                dependency,
            )?;

            // Cargo omits versionless development dependencies from published manifests, so they
            // may point to private packages, to dependants, or to the package itself.
            if dependency.kind == DependencyKind::Development && !declaration.has_version {
                continue;
            }

            // Resolve every other local dependency, even if it already has a version requirement.
            let resolved = packages.get(&path).ok_or(eyre::eyre!(
                "{}: could not resolve local dependency {}",
                &package.inner.name,
                path.display()
            ))?;

            // No registry has a private package, so a published one cannot depend on it.
            if !resolved.publishable {
                eyre::bail!(
                    "{}: cannot publish because dependency {} will not be published",
                    &package.inner.name,
                    &dependency.name,
                );
            }

            if options.resolve_versions {
                // Use the version declared by the package at the dependency path.
                dependency_version = format!("={}", resolved.inner.version).parse()?;

                let changed = dependency_version != dependency.req;
                if changed && !declaration.inherits_workspace {
                    // Keep the manifest aligned with the graph used for publishing.
                    need_update |= update_dependency_version(
                        &mut manifest,
                        &package.inner.name,
                        dependency,
                        &dependency_version,
                    )?;
                }
            }

            // A dependency that is not selected has to be on the registry already, as Cargo checks.
            if resolved.should_publish {
                package
                    .deps
                    .write()
                    .insert(resolved.inner.name.to_string(), resolved.clone());
                resolved
                    .dependants
                    .write()
                    .insert(package.inner.name.to_string(), package.clone());
            }
        }

        let is_dev_dependency = dependency.kind == DependencyKind::Development;
        let is_non_local_dependency = !is_dev_dependency || dependency.path.is_none();
        let is_missing_exact_version = dependency_version == semver::VersionReq::STAR;

        if is_missing_exact_version && is_non_local_dependency {
            return Err(eyre::eyre!(
                "{}: dependency {} has no specific version ({})",
                &package.inner.name,
                &dependency.name,
                dependency_version
            ).suggestion("to automatically resolve versions of local workspace members, use '--resolve-versions'"));
        }
    }

    if need_update {
        edits.write(package.inner.manifest_path.clone(), original, &manifest)?;
    }

    Ok(())
}

pub(crate) async fn build_dag(
    metadata: &cargo_metadata::Metadata,
    packages: &HashMap<PathBuf, Arc<Package>>,
    options: &Options,
    edits: &ManifestEdits,
) -> eyre::Result<()> {
    let workspace_manifest = tokio::fs::read_to_string(metadata.workspace_root.join("Cargo.toml"))
        .await?
        .parse::<toml_edit::DocumentMut>()?;
    let packages_iter = packages.values().filter(|package| package.should_publish);
    let results: Vec<_> = stream::iter(packages_iter)
        .map(|package| prepare_package(package, &workspace_manifest, packages, options, edits))
        .buffer_unordered(8)
        .collect()
        .await;

    // Report any package error only after the bounded concurrent validation finishes.
    results.into_iter().collect::<eyre::Result<Vec<_>>>()?;
    refuse_cycles(packages)
}

/// Refuses packages that depend on each other, because none of them can be uploaded first.
fn refuse_cycles(packages: &HashMap<PathBuf, Arc<Package>>) -> eyre::Result<()> {
    // Drop packages without a remaining dependency or dependant until only cycles are left.
    let mut remaining: HashMap<&str, &Arc<Package>> = packages
        .values()
        .map(|package| (package.inner.name.as_str(), package))
        .collect();
    loop {
        let linked: HashMap<_, _> = remaining
            .iter()
            .filter(|(_, package)| {
                let is_remaining = |name: &String| remaining.contains_key(name.as_str());
                package.deps.read().keys().any(is_remaining)
                    && package.dependants.read().keys().any(is_remaining)
            })
            .map(|(name, package)| (*name, *package))
            .collect();
        if linked.is_empty() {
            return Ok(());
        }
        if linked.len() == remaining.len() {
            break;
        }
        remaining = linked;
    }
    Err(eyre::eyre!(
        "these packages depend on each other, so none can be published first: {}",
        package_list(remaining.into_values())
    )
    .suggestion("declare a development dependency by its path alone, and Cargo leaves it out of the published manifest"))
}

#[cfg(test)]
mod tests {
    use indoc::indoc;
    use similar_asserts::assert_eq as sim_assert_eq;

    use crate::manifest::ManifestEdits;
    use crate::test_support::{options, package_map, write_member};

    /// Versions normal and build dependencies, including renamed manifest keys.
    #[tokio::test]
    async fn build_dag_resolves_normal_and_build_dependencies() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/foo", "crates/build-support", "crates/consumer"]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(temp.path(), "foo", "");
        write_member(temp.path(), "build-support", "");
        write_member(
            temp.path(),
            "consumer",
            indoc! {r#"
                [dependencies]
                renamed = { package = "foo", path = "../foo" }

                [build-dependencies]
                build-support = { path = "../build-support" }
            "#},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let mut options = options(workspace_manifest_path);
        options.resolve_versions = true;
        let packages = package_map(&metadata, &options);

        super::build_dag(&metadata, &packages, &options, &ManifestEdits::default())
            .await
            .expect("dependency graph must resolve");

        let manifest = std::fs::read_to_string(
            temp.path()
                .join("crates")
                .join("consumer")
                .join("Cargo.toml"),
        )
        .expect("consumer manifest must be readable")
        .parse::<toml_edit::DocumentMut>()
        .expect("consumer manifest must remain valid TOML");
        let renamed = manifest
            .get("dependencies")
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|dependencies| dependencies.get("renamed"))
            .and_then(toml_edit::Item::as_table_like)
            .expect("renamed dependency must remain a detailed entry");
        sim_assert_eq!(
            renamed.get("version").and_then(toml_edit::Item::as_str),
            Some("=1.2.3")
        );
        sim_assert_eq!(
            renamed.get("package").and_then(toml_edit::Item::as_str),
            Some("foo")
        );
        let build_support = manifest
            .get("build-dependencies")
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|dependencies| dependencies.get("build-support"))
            .and_then(toml_edit::Item::as_table_like)
            .expect("build dependency must remain a detailed entry");
        sim_assert_eq!(
            build_support
                .get("version")
                .and_then(toml_edit::Item::as_str),
            Some("=1.2.3")
        );
    }

    /// Keeps path-only development dependencies on private packages out of the publish graph.
    #[tokio::test]
    async fn path_only_private_dev_dependency_is_omitted_from_publish_graph() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/test-support", "crates/consumer"]
                resolver = "2"

                [workspace.dependencies]
                test-support = { path = "crates/test-support" }
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(temp.path(), "test-support", "publish = false\n");
        write_member(
            temp.path(),
            "consumer",
            indoc! {"
                [dev-dependencies]
                test-support.workspace = true
            "},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let mut options = options(workspace_manifest_path.clone());
        options.resolve_versions = true;
        let packages = package_map(&metadata, &options);

        let changed = crate::workspace::update_workspace_dependencies(
            &metadata,
            &packages,
            &options,
            &ManifestEdits::default(),
        )
        .await
        .expect("private development dependencies must not require versions");
        super::build_dag(&metadata, &packages, &options, &ManifestEdits::default())
            .await
            .expect("private development dependencies must not block publication");

        sim_assert_eq!(changed, false);
        let consumer = packages
            .values()
            .find(|package| package.inner.name == "consumer")
            .expect("consumer package must be present");
        sim_assert_eq!(consumer.deps.read().len(), 0);
        let manifest = std::fs::read_to_string(workspace_manifest_path)
            .expect("workspace manifest must be readable")
            .parse::<toml_edit::DocumentMut>()
            .expect("workspace manifest must remain valid TOML");
        let test_support = manifest
            .get("workspace")
            .and_then(|workspace| workspace.get("dependencies"))
            .and_then(|dependencies| dependencies.get("test-support"))
            .expect("test support dependency must remain present");
        sim_assert_eq!(
            test_support
                .get("version")
                .and_then(toml_edit::Item::as_str),
            None
        );
    }

    /// Leaves versionless dev-dependencies alone, whatever they point to.
    #[tokio::test]
    async fn path_only_dev_dependencies_are_omitted_from_publish_graph() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/private", "crates/dependant", "crates/consumer"]
                exclude = ["crates/outside"]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(temp.path(), "private", "publish = false\n");
        write_member(temp.path(), "outside", "");
        write_member(
            temp.path(),
            "dependant",
            indoc! {r#"
                [dependencies]
                consumer = { path = "../consumer" }
            "#},
        );
        write_member(
            temp.path(),
            "consumer",
            indoc! {r#"
                [dev-dependencies]
                private = { path = "../private" }
                outside = { path = "../outside" }
                dependant = { path = "../dependant" }
                consumer = { path = "." }
            "#},
        );
        let consumer_manifest_path = temp
            .path()
            .join("crates")
            .join("consumer")
            .join("Cargo.toml");
        let original_manifest = std::fs::read_to_string(&consumer_manifest_path)
            .expect("consumer manifest must be readable");

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let mut options = options(workspace_manifest_path);
        options.resolve_versions = true;
        let packages = package_map(&metadata, &options);

        super::build_dag(&metadata, &packages, &options, &ManifestEdits::default())
            .await
            .expect("versionless development dependencies must not block publication");

        let consumer = packages
            .values()
            .find(|package| package.inner.name == "consumer")
            .expect("consumer package must be present");
        sim_assert_eq!(consumer.deps.read().len(), 0);
        sim_assert_eq!(
            std::fs::read_to_string(&consumer_manifest_path)
                .expect("consumer manifest must be readable"),
            original_manifest
        );
    }

    /// Resolves a target-specific dev-dependency that declares a version, and preserves its ordering.
    #[tokio::test]
    async fn target_dev_dependency_with_a_version_is_resolved_and_ordered() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/test-support", "crates/consumer"]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(temp.path(), "test-support", "");
        // The spacing inside `cfg(...)` deliberately differs from the canonical platform
        // rendering to cover target keys that only match after parsing.
        write_member(
            temp.path(),
            "consumer",
            indoc! {r#"
                [target.'cfg(target_os="linux")'.dev-dependencies]
                test-support = { path = "../test-support", version = "1" }
            "#},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let mut options = options(workspace_manifest_path);
        options.resolve_versions = true;
        let packages = package_map(&metadata, &options);

        super::build_dag(&metadata, &packages, &options, &ManifestEdits::default())
            .await
            .expect("publishable development dependency must resolve");

        let consumer = packages
            .values()
            .find(|package| package.inner.name == "consumer")
            .expect("consumer package must be present");
        sim_assert_eq!(consumer.deps.read().len(), 1);

        let manifest = std::fs::read_to_string(
            temp.path()
                .join("crates")
                .join("consumer")
                .join("Cargo.toml"),
        )
        .expect("consumer manifest must be readable")
        .parse::<toml_edit::DocumentMut>()
        .expect("consumer manifest must remain valid TOML");
        let test_support = manifest
            .get("target")
            .and_then(|targets| targets.get(r#"cfg(target_os="linux")"#))
            .and_then(|target| target.get("dev-dependencies"))
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|dependencies| dependencies.get("test-support"))
            .and_then(toml_edit::Item::as_table_like)
            .expect("development dependency must remain a detailed entry");
        sim_assert_eq!(
            test_support
                .get("version")
                .and_then(toml_edit::Item::as_str),
            Some("=1.2.3")
        );
    }

    /// Names the packages of a cycle, but not those that only depend on it.
    #[tokio::test]
    async fn dependency_cycle_is_rejected() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        // The entry that `consumer` and `widget-macros` share receives a version for both.
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/widget", "crates/widget-macros", "crates/consumer"]
                resolver = "2"

                [workspace.dependencies]
                widget = { path = "crates/widget", version = "=1.2.3" }
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(
            temp.path(),
            "widget",
            indoc! {r#"
                [dependencies]
                widget-macros = { path = "../widget-macros", version = "=1.2.3" }
            "#},
        );
        write_member(
            temp.path(),
            "widget-macros",
            indoc! {"
                [dev-dependencies]
                widget.workspace = true
            "},
        );
        write_member(
            temp.path(),
            "consumer",
            indoc! {"
                [dependencies]
                widget.workspace = true
            "},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let options = options(workspace_manifest_path);
        let packages = package_map(&metadata, &options);

        let error = super::build_dag(&metadata, &packages, &options, &ManifestEdits::default())
            .await
            .expect_err("packages that depend on each other cannot be published");

        sim_assert_eq!(
            error.to_string(),
            "these packages depend on each other, so none can be published first: \
             widget-macros@1.2.3, widget@1.2.3"
        );
    }

    /// Rejects explicitly versioned dev-dependencies on private packages.
    #[tokio::test]
    async fn versioned_private_dev_dependency_is_rejected() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/test-support", "crates/consumer"]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(temp.path(), "test-support", "publish = false\n");
        write_member(
            temp.path(),
            "consumer",
            indoc! {r#"
                [dev-dependencies]
                test-support = { path = "../test-support", version = "*" }
            "#},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let mut options = options(workspace_manifest_path);
        options.resolve_versions = true;
        let packages = package_map(&metadata, &options);

        let error = super::build_dag(&metadata, &packages, &options, &ManifestEdits::default())
            .await
            .expect_err("versioned private development dependency must prevent publication");

        sim_assert_eq!(
            error.to_string(),
            "consumer: cannot publish because dependency test-support will not be published"
        );
    }

    /// Publishes a package without its sibling, which the registry may have already.
    #[tokio::test]
    async fn unselected_dependency_does_not_order_packages() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/foo", "crates/consumer"]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(temp.path(), "foo", "");
        write_member(
            temp.path(),
            "consumer",
            indoc! {r#"
                [dependencies]
                foo = { path = "../foo", version = "1.2.3" }
            "#},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let mut options = options(workspace_manifest_path);
        options.include = Some(vec!["consumer".to_string()]);
        let packages = package_map(&metadata, &options);

        super::build_dag(&metadata, &packages, &options, &ManifestEdits::default())
            .await
            .expect("an unselected dependency must not block publication");

        let consumer = packages
            .values()
            .find(|package| package.inner.name == "consumer")
            .expect("consumer package must be present");
        assert!(consumer.ready(), "nothing in this run comes first");
    }

    /// Rejects private local packages used as production dependencies.
    #[tokio::test]
    async fn private_normal_dependency_is_rejected() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/private-lib", "crates/consumer"]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(temp.path(), "private-lib", "publish = false\n");
        write_member(
            temp.path(),
            "consumer",
            indoc! {r#"
                [dependencies]
                private-lib = { path = "../private-lib" }
            "#},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let options = options(workspace_manifest_path);
        let packages = package_map(&metadata, &options);

        let error = super::build_dag(&metadata, &packages, &options, &ManifestEdits::default())
            .await
            .expect_err("private production dependencies must prevent publication");

        sim_assert_eq!(
            error.to_string(),
            "consumer: cannot publish because dependency private-lib will not be published"
        );
    }
}
