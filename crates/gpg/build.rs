//! On Windows, builds the pinentry program of the test homes (`pinentry/main.rs`, see
//! `src/testing/pinentry.rs`): a pinentry must be a program there, a shell script does not run.

use std::env;
use std::path::PathBuf;
use std::process::Command;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    println!("cargo::rerun-if-changed=pinentry/main.rs");
    println!("cargo::rerun-if-changed=src/testing/pinentry.rs");
    if env::var("CARGO_CFG_TARGET_OS")? != "windows" {
        return Ok(());
    }
    let output = PathBuf::from(env::var_os("OUT_DIR").ok_or("OUT_DIR is not set")?);
    let status = Command::new(env::var_os("RUSTC").ok_or("RUSTC is not set")?)
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "bin",
            "-C",
            "opt-level=1",
        ])
        .arg("--target")
        .arg(env::var("TARGET")?)
        .arg("-o")
        .arg(output.join("pinentry.exe"))
        .arg("pinentry/main.rs")
        .status()?;
    if !status.success() {
        return Err(format!("rustc could not build the test pinentry: {status}").into());
    }
    Ok(())
}
