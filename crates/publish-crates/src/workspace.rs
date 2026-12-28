//! Version resolution for local packages in `[workspace.dependencies]`.

use crate::Options;
use crate::manifest::{ManifestEdits, dependency_declaration};
use crate::package::Package;
use cargo_metadata::DependencyKind;
use color_eyre::eyre;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;

/// Writes the versions of local packages into `[workspace.dependencies]`.
///
/// Cargo publishes a dependency that has a `path` only with a version requirement.
/// Members that inherit the dependency with `foo.workspace = true` cannot declare one, so the
/// workspace's entry has to.
///
/// An entry without a version that only development dependencies inherit stays as it is, because
/// Cargo omits those from the published manifest.
///
/// Returns whether the workspace's manifest changed.
pub(crate) async fn update_workspace_dependencies(
    metadata: &cargo_metadata::Metadata,
    packages: &HashMap<PathBuf, Arc<Package>>,
    options: &Options,
    edits: &ManifestEdits,
) -> eyre::Result<bool> {
    use toml_edit::{DocumentMut, Item, value};

    // Fast path: nothing to do when resolve_versions is disabled.
    if !options.resolve_versions {
        return Ok(false);
    }

    let workspace_manifest_path = metadata.workspace_root.join("Cargo.toml");
    let original = tokio::fs::read_to_string(&workspace_manifest_path).await?;
    let mut manifest = original.parse::<DocumentMut>()?;
    let mut need_update = false;

    let versions: HashMap<&str, &semver::Version> = packages
        .values()
        .map(|package| (package.inner.name.as_str(), &package.inner.version))
        .collect();
    let mut needs_version = HashSet::new();
    for package in packages.values().filter(|package| package.should_publish) {
        let package_manifest = tokio::fs::read_to_string(&package.inner.manifest_path)
            .await?
            .parse::<DocumentMut>()?;
        let published_local_dependencies = package.inner.dependencies.iter().filter(|dependency| {
            dependency.kind != DependencyKind::Development && dependency.path.is_some()
        });
        for dependency in published_local_dependencies {
            let declaration = dependency_declaration(
                &package_manifest,
                &manifest,
                &package.inner.name,
                dependency,
            )?;
            if declaration.inherits_workspace {
                let dependency_key = dependency.rename.as_ref().unwrap_or(&dependency.name);
                needs_version.insert(dependency_key.as_str());
            }
        }
    }

    if let Some(dependencies) = manifest
        .get_mut("workspace")
        .and_then(|workspace| workspace.get_mut("dependencies"))
        .and_then(Item::as_table_like_mut)
    {
        for (key, item) in dependencies.iter_mut() {
            // Registry dependencies have no path, and simple ones such as `foo = "1"` are no table.
            let Some(dependency) = item
                .as_table_like_mut()
                .filter(|dependency| dependency.contains_key("path"))
            else {
                continue;
            };
            let name = dependency
                .get("package")
                .and_then(Item::as_str)
                .unwrap_or(key.get());
            let Some(version) = versions.get(name) else {
                continue;
            };
            let current = dependency.get("version").and_then(Item::as_str);
            let resolved = format!("={version}");
            if current == Some(resolved.as_str())
                || (current.is_none() && !needs_version.contains(key.get()))
            {
                continue;
            }

            dependency.insert("version", value(resolved));
            if let Some(inline_table) = item.as_inline_table_mut() {
                inline_table.fmt();
            }
            need_update = true;
        }
    }

    if need_update {
        edits.write(workspace_manifest_path, original, &manifest)?;
    }

    Ok(need_update)
}

#[cfg(test)]
mod tests {
    use indoc::indoc;
    use similar_asserts::assert_eq as sim_assert_eq;

    use crate::manifest::ManifestEdits;
    use crate::test_support::{options, package_map, write_member};

    /// Verifies workspace-level path dependencies are resolved without changing unrelated entries.
    #[tokio::test]
    async fn update_workspace_dependencies_adds_versions_for_local_path_deps() {
        // Synthetic workspace manifest with a path-only workspace dependency
        // and a normal crates.io dependency that should be left untouched.
        let workspace_manifest = indoc! {r#"
            [workspace]
            members = ["crates/foo", "crates/bar", "crates/consumer"]

            [workspace.package]
            version = "1.2.3"

            [workspace.dependencies]
            foo-alias = { package = "foo", path = "crates/foo", version = "*" }
            serde = "1"

            [workspace.dependencies.bar]
            path = "crates/bar"
        "#};

        // Create a temporary workspace directory with Cargo.toml.
        let tmp = tempfile::tempdir().unwrap();
        let workspace_manifest_path = tmp.path().join("Cargo.toml");
        std::fs::write(&workspace_manifest_path, workspace_manifest).unwrap();

        // Minimal dummy member manifests so that cargo_metadata can see the packages.
        // Member `foo` for the inline table workspace dependency.
        write_member(tmp.path(), "foo", "");

        // Member `bar` for the table-style workspace dependency.
        write_member(tmp.path(), "bar", "");
        write_member(
            tmp.path(),
            "consumer",
            indoc! {"
                [dependencies]
                foo-alias.workspace = true
                bar.workspace = true
            "},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .unwrap();

        // Build a packages map compatible with update_workspace_dependencies.
        let packages = package_map(&metadata, &options(workspace_manifest_path.clone()));

        let mut options = options(workspace_manifest_path.clone());
        options.resolve_versions = true;

        let original_manifest = std::fs::read_to_string(&workspace_manifest_path).unwrap();
        let edits = ManifestEdits::default();
        let changed = super::update_workspace_dependencies(&metadata, &packages, &options, &edits)
            .await
            .unwrap();
        sim_assert_eq!(changed, true);

        let updated_manifest = std::fs::read_to_string(&workspace_manifest_path)
            .unwrap()
            .parse::<toml_edit::DocumentMut>()
            .unwrap();
        let dependencies = updated_manifest
            .get("workspace")
            .and_then(|workspace| workspace.get("dependencies"))
            .expect("workspace dependencies must remain present");
        let foo_alias = dependencies
            .get("foo-alias")
            .expect("foo alias must remain a detailed entry");
        sim_assert_eq!(
            foo_alias.get("version").and_then(toml_edit::Item::as_str),
            Some("=1.2.3")
        );
        sim_assert_eq!(
            foo_alias.get("package").and_then(toml_edit::Item::as_str),
            Some("foo")
        );
        sim_assert_eq!(
            dependencies
                .get("bar")
                .and_then(|bar| bar.get("version"))
                .and_then(toml_edit::Item::as_str),
            Some("=1.2.3")
        );
        sim_assert_eq!(
            dependencies.get("serde").and_then(toml_edit::Item::as_str),
            Some("1")
        );

        // Resolved versions are not written again, and nothing is resolved without the option.
        for resolve_versions in [true, false] {
            options.resolve_versions = resolve_versions;
            let changed =
                super::update_workspace_dependencies(&metadata, &packages, &options, &edits)
                    .await
                    .unwrap();
            sim_assert_eq!(changed, false);
        }

        // The manifest ends as it was.
        edits.restore();
        sim_assert_eq!(
            std::fs::read_to_string(&workspace_manifest_path).unwrap(),
            original_manifest
        );
    }

    /// Keeps an entry without a version that only development dependencies inherit.
    #[tokio::test]
    async fn workspace_dev_dependency_without_a_version_stays_path_only() {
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
        write_member(temp.path(), "test-support", "");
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

        let changed = super::update_workspace_dependencies(
            &metadata,
            &packages,
            &options,
            &ManifestEdits::default(),
        )
        .await
        .expect("versionless development dependency must be accepted");

        sim_assert_eq!(changed, false);
    }

    /// Keeps a dev-only workspace entry versionless even when another crate has a non-dev
    /// dependency on the same package (via a separate workspace entry or a direct path).
    #[tokio::test]
    async fn dev_only_workspace_entry_stays_path_only_when_package_used_elsewhere() {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/widget", "crates/widget-macros", "crates/consumer"]
                resolver = "2"

                [workspace.dependencies]
                widget = { path = "crates/widget" }
                widget-dev = { package = "widget", path = "crates/widget" }
                widget-macros = { path = "crates/widget-macros" }
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(
            temp.path(),
            "widget",
            indoc! {r#"
                [dependencies]
                widget-macros = { path = "../widget-macros" }
            "#},
        );
        write_member(
            temp.path(),
            "widget-macros",
            indoc! {"
                [dev-dependencies]
                widget-dev.workspace = true
            "},
        );
        write_member(
            temp.path(),
            "consumer",
            indoc! {"
                [dependencies]
                widget.workspace = true

                [dev-dependencies]
                widget-macros.workspace = true
            "},
        );

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("workspace metadata must load");
        let mut options = options(workspace_manifest_path.clone());
        options.resolve_versions = true;
        let packages = package_map(&metadata, &options);
        let edits = ManifestEdits::default();

        let changed = super::update_workspace_dependencies(&metadata, &packages, &options, &edits)
            .await
            .expect("workspace dependencies must update");
        sim_assert_eq!(changed, true);

        let updated_manifest = std::fs::read_to_string(&workspace_manifest_path)
            .expect("workspace manifest must be readable")
            .parse::<toml_edit::DocumentMut>()
            .expect("workspace manifest must remain valid TOML");
        let dependencies = updated_manifest
            .get("workspace")
            .and_then(|workspace| workspace.get("dependencies"))
            .expect("workspace dependencies must remain present");
        sim_assert_eq!(
            dependencies
                .get("widget")
                .and_then(|dep| dep.get("version"))
                .and_then(toml_edit::Item::as_str),
            Some("=1.2.3")
        );
        // `widget` is also inherited under another key, and `widget-macros` is also used by path.
        for dev_only in ["widget-dev", "widget-macros"] {
            sim_assert_eq!(
                dependencies
                    .get(dev_only)
                    .and_then(|dep| dep.get("version"))
                    .and_then(toml_edit::Item::as_str),
                None
            );
        }

        // Reload metadata and verify build_dag sees no false cycle.
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()
            .expect("updated workspace metadata must load");
        let packages = package_map(&metadata, &options);
        crate::graph::build_dag(&metadata, &packages, &options, &edits)
            .await
            .expect("dev-only workspace alias must not create a publish cycle");

        edits.restore();
    }
}
