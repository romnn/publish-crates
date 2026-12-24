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
        Ok(Self { address, uploads })
    }

    /// Returns the names of the uploaded crates in the order they arrived.
    fn uploaded(&self) -> Vec<String> {
        self.uploads
            .lock()
            .iter()
            .map(|upload| upload.name.clone())
            .collect()
    }

    /// Runs the tool in `directory` with this registry, named `local`, and an empty Cargo home.
    fn publish(&self, directory: &Path, args: &[&str]) -> eyre::Result<Output> {
        let cargo_home = tempfile::tempdir()?;
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-publish-crates"))
            .args(["--publish-delay", "0s", "--max-retries", "0"])
            .args(args)
            .args(["--", "--registry", "local"])
            .current_dir(directory)
            .env("CARGO_HOME", cargo_home.path())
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

/// Publishes to a registry other than crates.io, and succeeds at once when run again.
#[test]
fn publishes_dependencies_first_to_a_private_registry() -> eyre::Result<()> {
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
    write_package(&workspace.join("crates/core"), "core", "")?;
    write_package(
        &workspace.join("crates/cli"),
        "cli",
        indoc! {r#"
            [dependencies]
            core = { path = "../core", version = "1.2.3", registry = "local" }
        "#},
    )?;
    let registry = Registry::start()?;

    // The second run finds both versions in the registry.
    for run in ["first", "second"] {
        let output = registry.publish(workspace, &["--no-verify"])?;

        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{run} run failed: {stderr}");
        sim_assert_eq!(registry.uploaded(), ["core", "cli"], "{run}");
    }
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
