//! The pinentry program of test homes on Windows (`src/testing/pinentry.rs`), built by
//! `build.rs`. A GUI program without a window: it never opens a console either.
#![windows_subsystem = "windows"]

#[path = "../src/testing/pinentry.rs"]
mod pinentry;

fn main() -> std::io::Result<()> {
    let program = std::env::current_exe()?;
    let home = program
        .parent()
        .ok_or_else(|| std::io::Error::other("the pinentry has no directory"))?;
    pinentry::serve(std::io::stdin().lock(), std::io::stdout().lock(), home)
}
