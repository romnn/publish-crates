//! Command-line interface for publishing interdependent Cargo workspace packages.

use clap::Parser;
use color_eyre::eyre::{self, eyre};
use publish_crates as publish;
use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

// musl's own allocator serializes every allocation and holds on to freed memory.
#[cfg(target_env = "musl")]
#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

fn parse_duration_string(duration: &str) -> eyre::Result<Duration> {
    duration_string::DurationString::from_string(duration.into())
        .map(Into::into)
        .map_err(|_| eyre!("{} is not a valid duration", duration))
}

const ENV_PREFIX: &str = "PUBLISH_CRATES";

#[derive(Parser, Debug, Clone)]
#[clap(
    name = "publish-crates",
    version = option_env!("CARGO_PKG_VERSION").unwrap_or("unknown"),
    about = "publish crates to crates.io",
    author = "romnn <contact@romnn.com>",
)]
struct Options {
    #[clap(short = 'p', long = "path", env = format!("{ENV_PREFIX}_CRATE_PATH"))]
    path: Option<PathBuf>,
    #[clap(
        long = "registry-token",
        env = format!("{ENV_PREFIX}_REGISTRY_TOKEN"),
        hide_env_values = true,
    )]
    registry_token: Option<String>,
    #[clap(long = "dry-run", env = format!("{ENV_PREFIX}_DRY_RUN"))]
    dry_run: bool,
    #[clap(
        long = "publish-delay",
        env = format!("{ENV_PREFIX}_PUBLISH_DELAY"),
        value_parser = parse_duration_string,
    )]
    publish_delay: Option<Duration>,
    #[clap(long = "max-retries", env = format!("{ENV_PREFIX}_MAX_RETRIES"))]
    max_retries: Option<usize>,
    #[clap(long = "concurrency-limit", env = format!("{ENV_PREFIX}_CONCURRENCY_LIMIT"))]
    concurrency_limit: Option<usize>,
    #[clap(long = "no-verify", env = format!("{ENV_PREFIX}_NO_VERIFY"))]
    no_verify: bool,
    #[clap(long = "resolve-versions", env = format!("{ENV_PREFIX}_RESOLVE_VERSIONS"))]
    resolve_versions: bool,
    #[clap(
        long = "include",
        env = format!("{ENV_PREFIX}_INCLUDE_PACKAGES"),
        value_delimiter = ',',
    )]
    include: Option<Vec<String>>,
    #[clap(
        long = "exclude",
        env = format!("{ENV_PREFIX}_EXCLUDE_PACKAGES"),
        value_delimiter = ',',
    )]
    exclude: Option<Vec<String>>,
    #[clap(last = true, value_name = "CARGO_PUBLISH_ARGS")]
    extra_args: Vec<String>,
}

impl TryFrom<Options> for publish::Options {
    type Error = std::io::Error;

    fn try_from(options: Options) -> Result<Self, Self::Error> {
        let working_dir = std::env::current_dir()?;
        let path = options.path.as_ref().map_or_else(
            || working_dir.join("Cargo.toml"),
            |p| {
                if p.is_file() {
                    p.clone()
                } else {
                    p.join("Cargo.toml")
                }
            },
        );

        Ok(publish::Options {
            path,
            registry_token: options.registry_token,
            dry_run: options.dry_run,
            publish_delay: options.publish_delay,
            max_retries: options.max_retries,
            concurrency_limit: options.concurrency_limit,
            no_verify: options.no_verify,
            resolve_versions: options.resolve_versions,
            include: options.include,
            exclude: options.exclude,
            extra_args: options.extra_args,
        })
    }
}

/// Returns the command line without the subcommand name that Cargo adds as the first argument.
///
/// Cargo starts `cargo publish-crates --dry-run` as `cargo-publish-crates publish-crates --dry-run`.
fn command_line() -> impl Iterator<Item = OsString> {
    std::env::args_os()
        .enumerate()
        .filter(|(index, argument)| *index != 1 || argument != "publish-crates")
        .map(|(_, argument)| argument)
}

#[tokio::main]
async fn main() -> eyre::Result<()> {
    color_eyre::install()?;

    let options: publish::Options = Options::parse_from(command_line()).try_into()?;
    publish::publish(options).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::Options;
    use clap::{CommandFactory, Parser};
    use similar_asserts::assert_eq as sim_assert_eq;

    #[test]
    fn parses_selection_and_cargo_arguments() {
        let options = Options::try_parse_from([
            "cargo-publish-crates",
            "--dry-run",
            "--include",
            "core",
            "--exclude",
            "internal",
            "--",
            "--registry",
            "private",
        ])
        .expect("arguments must parse");

        sim_assert_eq!(options.include, Some(vec!["core".to_string()]));
        sim_assert_eq!(options.exclude, Some(vec!["internal".to_string()]));
        sim_assert_eq!(
            options.extra_args,
            vec!["--registry".to_string(), "private".to_string()]
        );
        assert!(options.dry_run);
    }

    /// Keeps a blank name, which matches no package, because an empty list would select them all.
    #[test]
    fn splits_package_names_at_commas() {
        for (value, expected) in [("core,cli", ["core", "cli"].as_slice()), ("", &[""])] {
            let options = Options::try_parse_from(["cargo-publish-crates", "--include", value])
                .expect("arguments must parse");
            let expected = expected.iter().map(ToString::to_string).collect();
            sim_assert_eq!(options.include, Some(expected));
        }
    }

    #[test]
    fn help_hides_the_registry_token() {
        let command = Options::command();
        let registry_token = command
            .get_arguments()
            .find(|argument| argument.get_id() == "registry_token")
            .expect("the registry token must be an argument");

        // Clap prints the current value of an environment variable in the help by default.
        assert!(registry_token.is_hide_env_values_set());
    }

    #[test]
    fn converts_directory_and_manifest_paths() {
        let temp = tempfile::tempdir().expect("temporary directory must be created");
        let manifest = temp.path().join("Cargo.toml");
        std::fs::write(&manifest, "[workspace]\n").expect("temporary manifest must be writable");

        let directory_options = Options::try_parse_from([
            "cargo-publish-crates",
            "--path",
            temp.path().to_str().expect("temporary path must be UTF-8"),
        ])
        .expect("directory arguments must parse");
        let directory_options =
            publish_crates::Options::try_from(directory_options).expect("current directory exists");

        let manifest_options = Options::try_parse_from([
            "cargo-publish-crates",
            "--path",
            manifest.to_str().expect("manifest path must be UTF-8"),
        ])
        .expect("manifest arguments must parse");
        let manifest_options =
            publish_crates::Options::try_from(manifest_options).expect("current directory exists");

        sim_assert_eq!(directory_options.path, manifest);
        sim_assert_eq!(manifest_options.path, manifest);
    }
}
