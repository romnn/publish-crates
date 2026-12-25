//! Starts the tool directly and the way Cargo starts a subcommand.

use color_eyre::eyre;
use std::process::Command;

#[test]
fn runs_directly_and_as_a_cargo_subcommand() -> eyre::Result<()> {
    for arguments in [["--help"].as_slice(), &["publish-crates", "--help"]] {
        let output = Command::new(env!("CARGO_BIN_EXE_cargo-publish-crates"))
            .args(arguments)
            .output()?;
        assert!(
            output.status.success(),
            "{arguments:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
    Ok(())
}
