//! Runs the tool with the installed Cargo against a registry on a local port.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::Arc;

use color_eyre::eyre::{self, OptionExt as _};
use indoc::{formatdoc, indoc};
use parking_lot::Mutex;
use serde_json::json;
use similar_asserts::assert_eq as sim_assert_eq;
use tempfile::TempDir;

/// A crate that the registry received.
struct Upload {
    name: String,
    version: String,
}

/// A registry that accepts every upload and lists it in its index at once.
///
/// It serves no downloads, so a test that uploads a dependant passes `--no-verify`.
struct Registry {
    address: SocketAddr,
    /// The received crates, in the order they arrived.
    uploads: Arc<Mutex<Vec<Upload>>>,
    /// The Cargo home of every run against this registry.
    cargo_home: TempDir,
}

impl Registry {
    fn start() -> eyre::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let uploads = Arc::default();
        std::thread::spawn({
            let uploads = Arc::clone(&uploads);
            move || {
                for stream in listener.incoming().flatten() {
                    let uploads = Arc::clone(&uploads);
                    std::thread::spawn(move || answer(stream, address, &uploads));
                }
            }
        });
        let cargo_home = tempfile::tempdir()?;
        Ok(Self {
            address,
            uploads,
            cargo_home,
        })
    }

    /// Returns the names of the uploaded crates in the order they arrived.
    fn uploaded(&self) -> Vec<String> {
        self.uploads
            .lock()
            .iter()
            .map(|upload| upload.name.clone())
            .collect()
    }

    /// Runs the tool in `directory` with this registry, named `local`.
    fn publish(&self, directory: &Path, args: &[&str]) -> eyre::Result<Output> {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-publish-crates"))
            .args(["--publish-delay", "0s", "--max-retries", "0"])
            .args(args)
            .args(["--", "--registry", "local"])
            .current_dir(directory)
            .env("CARGO_HOME", self.cargo_home.path())
            .env(
                "CARGO_REGISTRIES_LOCAL_INDEX",
                format!("sparse+http://{}/", self.address),
            )
            .env("CARGO_REGISTRIES_LOCAL_TOKEN", "test-token")
            .output()?;
        Ok(output)
    }
}

/// Answers one request of Cargo's sparse index protocol or of its upload API.
fn answer(
    mut stream: TcpStream,
    address: SocketAddr,
    uploads: &Mutex<Vec<Upload>>,
) -> eyre::Result<()> {
    let mut reader = BufReader::new(stream.try_clone()?);
    let mut request = String::new();
    reader.read_line(&mut request)?;
    let mut content_length = 0;
    loop {
        let mut header = String::new();
        reader.read_line(&mut header)?;
        if header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            content_length = value.trim().parse()?;
        }
    }
    let mut body = vec![0; content_length];
    reader.read_exact(&mut body)?;

    let path = request.split(' ').nth(1).unwrap_or_default();
    let response = if path == "/config.json" {
        let url = format!("http://{address}");
        json!({ "dl": url, "api": url }).to_string()
    } else if request.starts_with("PUT ") {
        // The metadata follows its own length, four little-endian bytes.
        let (length, rest) = body
            .split_first_chunk::<4>()
            .ok_or_eyre("upload has no metadata")?;
        let length = usize::try_from(u32::from_le_bytes(*length))?;
        let metadata = rest.get(..length).ok_or_eyre("upload is cut off")?;
        let metadata: serde_json::Value = serde_json::from_slice(metadata)?;
        let field = |name| {
            let value = metadata.get(name).and_then(serde_json::Value::as_str);
            value.map(str::to_owned).ok_or_eyre("upload is incomplete")
        };
        uploads.lock().push(Upload {
            name: field("name")?,
            version: field("vers")?,
        });
        "{}".to_owned()
    } else {
        let name = path.rsplit('/').next();
        let uploads = uploads.lock();
        let upload = uploads
            .iter()
            .find(|upload| Some(upload.name.as_str()) == name);
        upload.map_or_else(String::new, |upload| {
            json!({
                "name": upload.name,
                "vers": upload.version,
                "deps": [],
                "features": {},
                "cksum": "0".repeat(64),
                "yanked": false,
            })
            .to_string()
        })
    };

    let status = if response.is_empty() {
        "404 Not Found"
    } else {
        "200 OK"
    };
    write!(stream, "HTTP/1.1 {status}\r\n")?;
    write!(stream, "Content-Length: {}\r\n", response.len())?;
    write!(stream, "Connection: close\r\n\r\n{response}")?;
    Ok(())
}

/// Writes a package named `name` to `directory`, with `manifest_suffix` after its `[package]`.
fn write_package(directory: &Path, name: &str, manifest_suffix: &str) -> eyre::Result<()> {
    std::fs::create_dir_all(directory.join("src"))?;
    std::fs::write(
        directory.join("Cargo.toml"),
        formatdoc! {r#"
            [package]
            name = "{name}"
            version = "1.2.3"
            edition = "2024"
            license = "MIT"
            description = "{name}"

            {manifest_suffix}"#},
    )?;
    std::fs::write(directory.join("src/lib.rs"), "")?;
    Ok(())
}

/// Writes a workspace in which `cli` depends on its sibling `engine`.
fn write_workspace(directory: &Path) -> eyre::Result<()> {
    std::fs::write(
        directory.join("Cargo.toml"),
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
            resolver = "3"
        "#},
    )?;
    write_package(&directory.join("crates/engine"), "engine", "")?;
    write_package(
        &directory.join("crates/cli"),
        "cli",
        indoc! {r#"
            [dependencies]
            engine = { path = "../engine", version = "1.2.3", registry = "local" }
        "#},
    )
}

/// Runs Git in `directory` without the configuration of the machine.
fn git(directory: &Path, args: &[&str]) -> eyre::Result<()> {
    let status = Command::new("git")
        .args(["-c", "user.name=test", "-c", "user.email=test@example.com"])
        .args(args)
        .current_dir(directory)
        .env("GIT_CONFIG_GLOBAL", "")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .status()?;
    assert!(status.success(), "git {args:?} failed");
    Ok(())
}

/// Publishes to a registry other than crates.io, and succeeds at once when run again.
#[test]
fn publishes_dependencies_first_to_a_private_registry() -> eyre::Result<()> {
    let workspace = tempfile::tempdir()?;
    write_workspace(workspace.path())?;
    let registry = Registry::start()?;

    // The second run finds both versions in the registry.
    for run in ["first", "second"] {
        let output = registry.publish(workspace.path(), &["--no-verify"])?;

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{run} run failed: {stderr}");
        sim_assert_eq!(registry.uploaded(), ["engine", "cli"], "{run}");
    }
    Ok(())
}

/// Finds an error in a dependant while its dependency is still unpublished.
#[test]
fn an_error_in_a_dependant_stops_the_run_before_the_first_upload() -> eyre::Result<()> {
    let workspace = tempfile::tempdir()?;
    write_workspace(workspace.path())?;
    let cli = workspace.path().join("crates/cli");
    std::fs::write(cli.join("src/lib.rs"), "pub fn broken() -> u8 { \"\" }\n")?;
    let manifest = std::fs::read_to_string(cli.join("Cargo.toml"))?;
    let registry = Registry::start()?;

    for args in [
        ["--dry-run"].as_slice(),
        &["--dry-run", "--resolve-versions"],
        &["--resolve-versions"],
    ] {
        let output = registry.publish(workspace.path(), args)?;

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("could not compile `cli`"),
            "{args:?}: {stderr}"
        );
        assert!(!output.status.success(), "{args:?}");
        sim_assert_eq!(registry.uploaded(), Vec::<String>::new(), "{args:?}");
        // The versions written for the check are gone again.
        sim_assert_eq!(std::fs::read_to_string(cli.join("Cargo.toml"))?, manifest);
    }
    Ok(())
}

/// Checks a changed sibling again, although its version has been checked before.
#[test]
fn a_repeated_check_sees_a_changed_sibling() -> eyre::Result<()> {
    let workspace = tempfile::tempdir()?;
    write_workspace(workspace.path())?;
    let engine = workspace.path().join("crates/engine/src/lib.rs");
    let cli = workspace.path().join("crates/cli/src/lib.rs");
    std::fs::write(&engine, "pub fn start() {}\n")?;
    std::fs::write(&cli, "pub fn run() { engine::start() }\n")?;
    let registry = Registry::start()?;

    let output = registry.publish(workspace.path(), &["--dry-run"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");

    std::fs::write(&engine, "pub fn begin() {}\n")?;
    let output = registry.publish(workspace.path(), &["--dry-run"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("could not compile `cli`"), "{stderr}");
    assert!(!output.status.success());
    Ok(())
}

/// Publishes a crate whose macros use it in their tests, and which enables its own test feature.
#[test]
fn path_only_dev_dependencies_do_not_order_packages() -> eyre::Result<()> {
    let workspace = tempfile::tempdir()?;
    let workspace = workspace.path();
    std::fs::write(
        workspace.join("Cargo.toml"),
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
            resolver = "3"
        "#},
    )?;
    write_package(
        &workspace.join("crates/widget"),
        "widget",
        indoc! {r#"
            [features]
            testing = []

            [dependencies]
            widget-macros = { path = "../widget-macros", registry = "local" }

            [dev-dependencies]
            widget = { path = ".", features = ["testing"] }
        "#},
    )?;
    write_package(
        &workspace.join("crates/widget-macros"),
        "widget-macros",
        indoc! {r#"
            [dev-dependencies]
            widget = { path = "../widget" }
        "#},
    )?;
    let registry = Registry::start()?;

    let output = registry.publish(workspace, &["--resolve-versions", "--no-verify"])?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    sim_assert_eq!(registry.uploaded(), ["widget-macros", "widget"]);
    Ok(())
}

/// Exempts only the resolved versions from Cargo's check for uncommitted changes.
#[test]
fn resolving_versions_does_not_publish_uncommitted_files() -> eyre::Result<()> {
    let workspace = tempfile::tempdir()?;
    let workspace = workspace.path();
    write_workspace(workspace)?;
    std::fs::write(
        workspace.join(".gitignore"),
        indoc! {"
            /target
            /Cargo.lock
        "},
    )?;
    git(workspace, &["init", "--quiet"])?;
    git(workspace, &["add", "."])?;
    git(workspace, &["commit", "--quiet", "--message", "initial"])?;
    let notes = workspace.join("crates/engine/notes.txt");
    let registry = Registry::start()?;

    // An untracked file in one of the packages
    std::fs::write(&notes, "")?;
    let output = registry.publish(workspace, &["--resolve-versions", "--no-verify"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("notes.txt"), "{stderr}");
    assert!(!output.status.success());
    sim_assert_eq!(registry.uploaded(), Vec::<String>::new());

    // A committed tree, of which the run changes only versions
    std::fs::remove_file(&notes)?;
    let output = registry.publish(workspace, &["--resolve-versions", "--no-verify"])?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    sim_assert_eq!(registry.uploaded(), ["engine", "cli"]);
    Ok(())
}

/// Leaves an excluded member out, although the workspace publishes it by default with its root package.
#[test]
fn a_root_package_is_published_without_the_default_members() -> eyre::Result<()> {
    let workspace = tempfile::tempdir()?;
    let workspace = workspace.path();
    write_package(
        workspace,
        "app",
        indoc! {r#"
            [workspace]
            members = ["crates/*"]
            default-members = [".", "crates/*"]
        "#},
    )?;
    write_package(&workspace.join("crates/internal"), "internal", "")?;
    let registry = Registry::start()?;

    let output = registry.publish(workspace, &["--exclude", "internal"])?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{stderr}");
    sim_assert_eq!(registry.uploaded(), ["app"]);
    Ok(())
}
