//! Publishing state of workspace packages and their discovery from Cargo metadata.

use crate::Options;
use color_eyre::eyre;
use parking_lot::{Mutex, RwLock};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Tracks publishing state and local dependency edges for a Cargo package.
pub(crate) struct Package {
    pub(crate) inner: cargo_metadata::Package,
    pub(crate) path: PathBuf,
    pub(crate) publishable: bool,
    pub(crate) should_publish: bool,
    pub(crate) published: Mutex<bool>,
    pub(crate) deps: RwLock<HashMap<String, Arc<Package>>>,
    pub(crate) dependants: RwLock<HashMap<String, Arc<Package>>>,
}

impl std::fmt::Debug for Package {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "{self}")
    }
}

impl std::fmt::Display for Package {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.debug_struct("Package")
            .field("name", &self.inner.name)
            .field("version", &self.inner.version.to_string())
            .field("deps", &self.deps.read().keys().collect::<Vec<_>>())
            .field(
                "dependants",
                &self.dependants.read().keys().collect::<Vec<_>>(),
            )
            .finish()
    }
}

impl Package {
    /// Returns `true` if the package has been successfully published.
    pub fn published(&self) -> bool {
        *self.published.lock()
    }

    /// Checks whether the package is ready for publishing.
    ///
    /// A package can be published if all its dependencies have been published.
    pub fn ready(&self) -> bool {
        self.deps.read().values().all(|d| d.published())
    }
}

/// Lists packages alphabetically by name and version.
pub(crate) fn package_list<'a>(packages: impl Iterator<Item = &'a Arc<Package>>) -> String {
    let mut names: Vec<_> = packages
        .map(|package| format!("{}@{}", package.inner.name, package.inner.version))
        .collect();
    if names.is_empty() {
        return "none".to_string();
    }
    names.sort();
    names.join(", ")
}

/// Returns every workspace package by its directory, marked whether this run publishes it.
///
/// # Errors
///
/// Returns an error when an included name matches none of the packages at the path, or an excluded
/// name none of the workspace's packages.
pub(crate) fn find_packages(
    metadata: &cargo_metadata::Metadata,
    options: &Options,
) -> eyre::Result<HashMap<PathBuf, Arc<Package>>> {
    let packages = metadata.workspace_packages();

    // Cargo names the member whose manifest it was given, and for the workspace's own manifest the
    // root package, which stands for the whole workspace here.
    let workspace_manifest = metadata.workspace_root.join("Cargo.toml");
    let member = metadata
        .root_package()
        .filter(|package| package.manifest_path != workspace_manifest);
    let is_at_path =
        |package: &cargo_metadata::Package| member.is_none_or(|member| member.id == package.id);

    let include = options.include.as_deref().unwrap_or_default();
    let exclude = options.exclude.as_deref().unwrap_or_default();
    for name in include {
        if !packages
            .iter()
            .any(|package| package.name == *name && is_at_path(package))
        {
            eyre::bail!(
                "cannot include {name:?}: no package at {} has that name",
                options.path.display()
            );
        }
    }
    for name in exclude {
        if !packages.iter().any(|package| package.name == *name) {
            eyre::bail!("cannot exclude {name:?}: no package of the workspace has that name");
        }
    }

    Ok(packages
        .into_iter()
        .filter_map(|package| {
            let publishable = package.publish.as_ref().is_none_or(|p| !p.is_empty());
            let is_included = include.is_empty() || include.contains(&package.name);
            let is_excluded = exclude.contains(&package.name);
            let should_publish = publishable && is_at_path(package) && is_included && !is_excluded;

            let path: PathBuf = package.manifest_path.parent()?.into();
            Some((
                path.clone(),
                Arc::new(Package {
                    inner: package.clone(),
                    path,
                    publishable,
                    should_publish,
                    published: Mutex::new(false),
                    deps: RwLock::new(HashMap::new()),
                    dependants: RwLock::new(HashMap::new()),
                }),
            ))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use color_eyre::eyre;
    use indoc::indoc;
    use similar_asserts::assert_eq as sim_assert_eq;

    use crate::test_support::{options, write_member};

    /// Returns the packages that are published from a workspace of `foo` and `bar`.
    fn selected_packages(
        manifest_path: &str,
        include: &[&str],
        exclude: &[&str],
    ) -> eyre::Result<Vec<String>> {
        let temp = tempfile::tempdir().expect("temporary workspace must be created");
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/foo", "crates/bar"]
                resolver = "2"
            "#},
        )
        .expect("workspace manifest must be written");
        write_member(temp.path(), "foo", "");
        write_member(temp.path(), "bar", "");

        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(temp.path().join(manifest_path))
            .exec()
            .expect("workspace metadata must load");
        let mut options = options(Path::new(manifest_path).to_path_buf());
        options.include = Some(include.iter().map(ToString::to_string).collect());
        options.exclude = Some(exclude.iter().map(ToString::to_string).collect());

        let mut selected: Vec<_> = super::find_packages(&metadata, &options)?
            .values()
            .filter(|package| package.should_publish)
            .map(|package| package.inner.name.to_string())
            .collect();
        selected.sort();
        Ok(selected)
    }

    #[test]
    fn package_selection_applies_exclusions_after_inclusions() -> eyre::Result<()> {
        sim_assert_eq!(
            selected_packages("Cargo.toml", &["foo", "bar"], &["bar"])?,
            ["foo"]
        );
        Ok(())
    }

    /// Selects one package by its path, and the whole workspace by the workspace's path.
    #[test]
    fn a_member_path_selects_that_member() -> eyre::Result<()> {
        sim_assert_eq!(selected_packages("Cargo.toml", &[], &[])?, ["bar", "foo"]);
        sim_assert_eq!(
            selected_packages("crates/foo/Cargo.toml", &[], &["bar"])?,
            ["foo"]
        );
        Ok(())
    }

    /// Refuses misspelled and blank names, and an included one that the path leaves out.
    #[test]
    fn names_must_match_a_package_at_the_path() {
        for (manifest_path, include, exclude) in [
            ("Cargo.toml", ["missing"].as_slice(), [].as_slice()),
            ("Cargo.toml", &[""], &[]),
            ("Cargo.toml", &[], &["missing"]),
            ("crates/foo/Cargo.toml", &["bar"], &[]),
        ] {
            assert!(
                selected_packages(manifest_path, include, exclude).is_err(),
                "{manifest_path}: {include:?} {exclude:?}"
            );
        }
    }
}
