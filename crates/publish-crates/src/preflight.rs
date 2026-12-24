//! Checks of all selected packages together, before the first one is uploaded.

use crate::Options;
use crate::cargo_publish::publish_command;
use crate::package::{Package, package_list};
use action_core as action;
use async_process::Command;
use cargo_metadata::Metadata;
use color_eyre::eyre;
use std::sync::Arc;

/// Refuses uncommitted changes in the packages, as `cargo publish` does.
///
/// This has to run before versions are written into the manifests.
/// After that, only `--allow-dirty` gets the packages past Cargo, and it covers every change.
pub(crate) async fn check_committed(
    packages: &[Arc<Package>],
    metadata: &Metadata,
) -> eyre::Result<()> {
    // Listing the files of a package includes the check, but builds nothing.
    let mut cmd = Command::new("cargo");
    cmd.args(["package", "--list"]);
    run(cmd, packages, metadata).await?;
    Ok(())
}

/// Packages and builds the packages against each other without uploading them.
///
/// Cargo takes a dependency among them from its fresh package instead of the registry, so this works
/// before any of them is published.
pub(crate) async fn check_publishable(
    packages: &[Arc<Package>],
    metadata: &Metadata,
    options: &Options,
) -> eyre::Result<()> {
    // Cargo takes such a dependency for a release that never changes, and would reuse what an earlier
    // check in the same build directory unpacked and built for this version.
    tokio::fs::create_dir_all(&metadata.target_directory).await?;
    let build_dir = tempfile::tempdir_in(&metadata.target_directory)?;

    let mut cmd = publish_command(options);
    cmd.arg("--dry-run");
    cmd.env("CARGO_BUILD_BUILD_DIR", build_dir.path());
    let stderr = run(cmd, packages, metadata).await?;

    let refused = without_required_fields(packages, &stderr);
    if !refused.is_empty() {
        eyre::bail!(
            "crates.io requires a description and a license, which are missing in {}",
            package_list(refused.into_iter())
        );
    }
    Ok(())
}

/// Returns the packages that crates.io refuses for a missing field, after a check with `stderr`.
fn without_required_fields<'a>(
    packages: &'a [Arc<Package>],
    stderr: &str,
) -> Vec<&'a Arc<Package>> {
    // Cargo only warns about these fields, and since 1.93 only when it publishes to crates.io.
    if !stderr.contains("manifest has no ") {
        return Vec::new();
    }
    let is_missing = |field: Option<&str>| field.is_none_or(str::is_empty);
    packages
        .iter()
        .filter(|package| {
            let package = &package.inner;
            is_missing(package.description.as_deref())
                || (is_missing(package.license.as_deref()) && package.license_file.is_none())
        })
        .collect()
}

/// Runs `cmd` for the packages and returns what Cargo printed about them.
async fn run(
    mut cmd: Command,
    packages: &[Arc<Package>],
    metadata: &Metadata,
) -> eyre::Result<String> {
    for package in packages {
        cmd.args(["--package", &package.inner.name]);
    }
    let output = cmd.current_dir(&metadata.workspace_root).output().await?;
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    action::debug!("{stderr}");
    if !output.status.success() {
        eyre::bail!("the packages cannot be published: {stderr}");
    }
    Ok(stderr)
}

#[cfg(test)]
mod tests {
    use color_eyre::eyre;
    use indoc::indoc;
    use similar_asserts::assert_eq as sim_assert_eq;

    use crate::test_support::{options, package_map, write_member};

    /// Names packages without a description or license, but only where Cargo publishes to crates.io.
    #[test]
    fn finds_packages_that_crates_io_refuses() -> eyre::Result<()> {
        let temp = tempfile::tempdir()?;
        let workspace_manifest_path = temp.path().join("Cargo.toml");
        std::fs::write(
            &workspace_manifest_path,
            indoc! {r#"
                [workspace]
                members = ["crates/*"]
                resolver = "2"
            "#},
        )?;
        write_member(temp.path(), "neither", "");
        write_member(temp.path(), "unlicensed", "description = \"x\"\n");
        write_member(
            temp.path(),
            "complete",
            indoc! {r#"
                description = "x"
                license-file = "LICENSE"
            "#},
        );
        let metadata = cargo_metadata::MetadataCommand::new()
            .manifest_path(&workspace_manifest_path)
            .exec()?;
        let packages: Vec<_> = package_map(&metadata, &options(workspace_manifest_path))
            .into_values()
            .collect();

        let warning = "warning: manifest has no license, license-file, documentation, homepage \
                       or repository";
        for (stderr, expected) in [(warning, ["neither", "unlicensed"].as_slice()), ("", &[])] {
            let mut refused: Vec<_> = super::without_required_fields(&packages, stderr)
                .into_iter()
                .map(|package| package.inner.name.as_str())
                .collect();
            refused.sort_unstable();
            sim_assert_eq!(refused, expected);
        }
        Ok(())
    }
}
