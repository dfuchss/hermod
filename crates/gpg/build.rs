//! With the feature `test-pinentry`, on Windows: builds the pinentry program of the test homes
//! (`pinentry/main.rs`, see `src/testing/pinentry.rs`), as a pinentry must be a program there;
//! a shell script does not run. The rustc, linker and flags of the build are used. If it
//! cannot be built, the build goes on with a warning and test homes fail when they are made.

use std::env;
use std::ffi::OsString;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    println!("cargo::rerun-if-changed=pinentry/main.rs");
    println!("cargo::rerun-if-changed=src/testing/pinentry.rs");
    let wanted = env::var_os("CARGO_FEATURE_TEST_PINENTRY").is_some()
        && env::var("CARGO_CFG_TARGET_OS").is_ok_and(|os| os == "windows");
    if wanted && let Err(error) = build_pinentry() {
        println!("cargo::warning=the test pinentry was not built: {error}");
    }
}

fn build_pinentry() -> Result<(), String> {
    let variable = |name: &str| env::var_os(name).ok_or(format!("{name} is not set"));
    let output = PathBuf::from(variable("OUT_DIR")?).join("pinentry.exe");
    let mut rustc = Command::new(variable("RUSTC")?);
    rustc
        .args([
            "--edition",
            "2024",
            "--crate-type",
            "bin",
            "-C",
            "opt-level=1",
        ])
        .arg("--target")
        .arg(variable("TARGET")?)
        .arg("-o")
        .arg(&output);
    if let Some(linker) = env::var_os("RUSTC_LINKER") {
        let mut option = OsString::from("linker=");
        option.push(linker);
        rustc.arg("-C").arg(option);
    }
    if let Ok(flags) = env::var("CARGO_ENCODED_RUSTFLAGS") {
        rustc.args(flags.split('\x1f').filter(|flag| !flag.is_empty()));
    }
    let status = rustc
        .arg("pinentry/main.rs")
        .status()
        .map_err(|error| format!("rustc did not run: {error}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("rustc failed: {status}"))
    }
}
