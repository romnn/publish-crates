//! Lookup and temporary editing of dependency entries in manifests.

use action_core as action;
use cargo_metadata::DependencyKind;
use cargo_metadata::camino::{Utf8Path, Utf8PathBuf};
use cargo_metadata::cargo_platform::Platform;
use color_eyre::eyre::{self, OptionExt as _, WrapErr as _};
use parking_lot::Mutex;
use std::io::Write as _;

/// The edits that this run has made to manifests, to undo when it ends.
#[derive(Default)]
pub(crate) struct ManifestEdits {
    edits: Mutex<Vec<ManifestEdit>>,
}

struct ManifestEdit {
    path: Utf8PathBuf,
    original: String,
    edited: String,
}

impl ManifestEdits {
    /// Writes `edited` to the manifest at `path` and remembers its `original` content.
    pub(crate) fn write(
        &self,
        path: Utf8PathBuf,
        original: String,
        edited: &toml_edit::DocumentMut,
    ) -> eyre::Result<()> {
        action::info!("updating {path}");
        let edited = edited.to_string();
        action::debug!("{edited}");
        replace_file(&path, &edited).wrap_err_with(|| format!("failed to update {path}"))?;
        self.edits.lock().push(ManifestEdit {
            path,
            original,
            edited,
        });
        Ok(())
    }

    /// Puts every edited manifest back as it was.
    ///
    /// Where that is not possible, the versions stay resolved, which is only worth a warning.
    pub(crate) fn restore(self) {
        // The last edit goes first, because a workspace manifest that is a package too has two.
        for edit in self.edits.into_inner().into_iter().rev() {
            if let Err(err) = edit.undo() {
                action::warning!("{} keeps the resolved versions: {err:#}", edit.path);
            }
        }
    }
}

impl ManifestEdit {
    fn undo(&self) -> eyre::Result<()> {
        // Never overwrite a change that someone made during the run.
        if std::fs::read_to_string(&self.path)? != self.edited {
            eyre::bail!("it was changed during the run");
        }
        replace_file(&self.path, &self.original)
    }
}

/// Replaces the content of a file in one step, so that a failure leaves the file as it was.
fn replace_file(path: &Utf8Path, content: &str) -> eyre::Result<()> {
    // The file behind a symbolic link is replaced, not the link.
    let path = path.canonicalize_utf8()?;
    let directory = path.parent().ok_or_eyre("the file has no directory")?;
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    file.write_all(content.as_bytes())?;
    file.as_file()
        .set_permissions(std::fs::metadata(&path)?.permissions())?;
    file.persist(&path)?;
    Ok(())
}

pub(crate) fn update_dependency_version(
    manifest: &mut toml_edit::DocumentMut,
    package_name: &str,
    dependency: &cargo_metadata::Dependency,
    version: &semver::VersionReq,
) -> eyre::Result<bool> {
    use toml_edit::value;

    let section = dependency_section(dependency);
    let Some(section) = section else {
        return Ok(false);
    };

    let dependency_key = dependency.rename.as_deref().unwrap_or(&dependency.name);
    let manifest_dependency = manifest_dependency_mut(manifest, dependency).ok_or_else(|| {
        eyre::eyre!("{package_name}: dependency {dependency_key} is missing from {section}",)
    })?;
    {
        let dependency_table = manifest_dependency.as_table_like_mut().ok_or_else(|| {
            eyre::eyre!(
                "{package_name}: dependency {dependency_key} does not use a detailed manifest entry",
            )
        })?;
        dependency_table.insert("version", value(version.to_string()));
    }
    if let Some(inline_table) = manifest_dependency.as_inline_table_mut() {
        inline_table.fmt();
    }

    Ok(true)
}

fn dependency_section(dependency: &cargo_metadata::Dependency) -> Option<&'static str> {
    match dependency.kind {
        DependencyKind::Normal => Some("dependencies"),
        DependencyKind::Development => Some("dev-dependencies"),
        DependencyKind::Build => Some("build-dependencies"),
        _ => None,
    }
}

/// Finds the `[target.'...']` key that matches a dependency's target platform.
///
/// Keys are compared as parsed platforms because Cargo accepts arbitrary spacing inside
/// `cfg(...)` expressions, so the manifest text may differ from the canonical rendering.
fn target_table_key(manifest: &toml_edit::DocumentMut, target: &Platform) -> Option<String> {
    let targets = manifest.get("target")?.as_table_like()?;
    targets
        .iter()
        .map(|(key, _)| key)
        .find(|key| key.parse::<Platform>().ok().as_ref() == Some(target))
        .map(str::to_owned)
}

fn manifest_dependency<'a>(
    manifest: &'a toml_edit::DocumentMut,
    dependency: &cargo_metadata::Dependency,
) -> Option<&'a toml_edit::Item> {
    let section = dependency_section(dependency)?;
    let dependency_key = dependency.rename.as_deref().unwrap_or(&dependency.name);
    if let Some(target) = &dependency.target {
        let target_key = target_table_key(manifest, target)?;
        return manifest
            .get("target")
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|targets| targets.get(&target_key))
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|target| target.get(section))
            .and_then(toml_edit::Item::as_table_like)
            .and_then(|dependencies| dependencies.get(dependency_key));
    }

    manifest
        .get(section)
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|dependencies| dependencies.get(dependency_key))
}

fn manifest_dependency_mut<'a>(
    manifest: &'a mut toml_edit::DocumentMut,
    dependency: &cargo_metadata::Dependency,
) -> Option<&'a mut toml_edit::Item> {
    let section = dependency_section(dependency)?;
    let dependency_key = dependency.rename.as_deref().unwrap_or(&dependency.name);
    if let Some(target) = &dependency.target {
        let target_key = target_table_key(manifest, target)?;
        return manifest
            .get_mut("target")
            .and_then(toml_edit::Item::as_table_like_mut)
            .and_then(|targets| targets.get_mut(&target_key))
            .and_then(toml_edit::Item::as_table_like_mut)
            .and_then(|target| target.get_mut(section))
            .and_then(toml_edit::Item::as_table_like_mut)
            .and_then(|dependencies| dependencies.get_mut(dependency_key));
    }

    manifest
        .get_mut(section)
        .and_then(toml_edit::Item::as_table_like_mut)
        .and_then(|dependencies| dependencies.get_mut(dependency_key))
}

pub(crate) struct DependencyDeclaration {
    pub(crate) has_version: bool,
    pub(crate) inherits_workspace: bool,
}

pub(crate) fn dependency_declaration(
    manifest: &toml_edit::DocumentMut,
    workspace_manifest: &toml_edit::DocumentMut,
    package_name: &str,
    dependency: &cargo_metadata::Dependency,
) -> eyre::Result<DependencyDeclaration> {
    let dependency_key = dependency.rename.as_deref().unwrap_or(&dependency.name);
    let item = manifest_dependency(manifest, dependency).ok_or_else(|| {
        eyre::eyre!("{package_name}: dependency {dependency_key} is missing from its manifest")
    })?;

    let inherits_workspace = item
        .as_table_like()
        .and_then(|dependency| dependency.get("workspace"))
        .and_then(toml_edit::Item::as_bool)
        == Some(true);
    if !inherits_workspace {
        let has_version = item.is_str()
            || item
                .as_table_like()
                .is_some_and(|dependency| dependency.contains_key("version"));
        return Ok(DependencyDeclaration {
            has_version,
            inherits_workspace,
        });
    }

    let workspace_dependency = workspace_manifest
        .get("workspace")
        .and_then(|workspace| workspace.get("dependencies"))
        .and_then(toml_edit::Item::as_table_like)
        .and_then(|dependencies| dependencies.get(dependency_key))
        .ok_or_else(|| {
            eyre::eyre!(
                "{package_name}: workspace dependency {dependency_key} is missing from the workspace manifest"
            )
        })?;

    let has_version = workspace_dependency.is_str()
        || workspace_dependency
            .as_table_like()
            .is_some_and(|dependency| dependency.contains_key("version"));
    Ok(DependencyDeclaration {
        has_version,
        inherits_workspace,
    })
}

#[cfg(test)]
mod tests {
    use super::ManifestEdits;
    use cargo_metadata::camino::Utf8PathBuf;
    use color_eyre::eyre;
    use similar_asserts::assert_eq as sim_assert_eq;

    /// Undoes two edits of one file, but never a change that someone else made to it.
    #[test]
    fn restores_only_what_the_run_has_written() -> eyre::Result<()> {
        let temp = tempfile::tempdir()?;
        let path = Utf8PathBuf::try_from(temp.path().join("Cargo.toml"))?;

        for (change, expected) in [(None, "a = 1\n"), (Some("b = 1\n"), "b = 1\n")] {
            std::fs::write(&path, "a = 1\n")?;
            let edits = ManifestEdits::default();
            for (original, edited) in [("a = 1\n", "a = 2\n"), ("a = 2\n", "a = 3\n")] {
                edits.write(path.clone(), original.to_string(), &edited.parse()?)?;
            }
            if let Some(change) = change {
                std::fs::write(&path, change)?;
            }

            edits.restore();
            sim_assert_eq!(std::fs::read_to_string(&path)?, expected);
        }
        Ok(())
    }

    /// Keeps a symbolic link and the permissions of the file behind it.
    #[cfg(unix)]
    #[test]
    fn replaces_the_content_and_nothing_else() -> eyre::Result<()> {
        use std::os::unix::fs::PermissionsExt as _;

        let temp = tempfile::tempdir()?;
        let file = temp.path().join("shared.toml");
        std::fs::write(&file, "a = 1\n")?;
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644))?;
        let link = Utf8PathBuf::try_from(temp.path().join("Cargo.toml"))?;
        std::os::unix::fs::symlink(&file, &link)?;

        super::replace_file(&link, "a = 2\n")?;

        assert!(link.is_symlink(), "the link must stay");
        sim_assert_eq!(std::fs::read_to_string(&file)?, "a = 2\n");
        sim_assert_eq!(
            std::fs::metadata(&file)?.permissions().mode() & 0o777,
            0o644
        );
        Ok(())
    }
}
