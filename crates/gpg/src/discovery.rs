//! Finding the gpg binary: the configured path, then PATH, then the platform's install locations.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// The platform whose install locations are searched.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Platform {
    Windows,
    MacOs,
    Other,
}

impl Platform {
    pub fn current() -> Self {
        if cfg!(windows) {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else {
            Self::Other
        }
    }

    fn binary_name(self, program: &str) -> String {
        if self == Self::Windows {
            format!("{program}.exe")
        } else {
            program.to_owned()
        }
    }
}

/// What discovery reads from the system; tests inject a fake one.
pub trait DiscoveryEnvironment {
    fn platform(&self) -> Platform;
    /// The `PATH` variable.
    fn path_variable(&self) -> Option<OsString>;
    /// The `GnuPG` install directory from the Windows registry.
    fn registry_install_directory(&self) -> Option<PathBuf>;
    fn is_executable_file(&self, path: &Path) -> bool;
    /// The program a launcher at `path` starts in its stead, else `path`.
    fn real_program(&self, path: PathBuf) -> PathBuf {
        path
    }
}

/// The real system.
pub struct SystemEnvironment;

impl DiscoveryEnvironment for SystemEnvironment {
    fn platform(&self) -> Platform {
        Platform::current()
    }

    fn path_variable(&self) -> Option<OsString> {
        std::env::var_os("PATH")
    }

    fn registry_install_directory(&self) -> Option<PathBuf> {
        registry_install_directory()
    }

    fn is_executable_file(&self, path: &Path) -> bool {
        is_executable_file(path)
    }

    fn real_program(&self, path: PathBuf) -> PathBuf {
        real_program(path)
    }
}

/// `HKLM\SOFTWARE\GnuPG` value `Install Directory` (written by the `GnuPG` and `Gpg4win` installers),
/// in the native registry view, then the 32-bit one.
#[cfg(windows)]
fn registry_install_directory() -> Option<PathBuf> {
    use winreg::RegKey;
    use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_32KEY};
    let machine = RegKey::predef(HKEY_LOCAL_MACHINE);
    [KEY_READ, KEY_READ | KEY_WOW64_32KEY]
        .into_iter()
        .filter_map(|flags| {
            machine
                .open_subkey_with_flags(r"SOFTWARE\GnuPG", flags)
                .ok()
        })
        .find_map(|key| key.get_value::<String, _>("Install Directory").ok())
        .map(PathBuf::from)
}

#[cfg(not(windows))]
fn registry_install_directory() -> Option<PathBuf> {
    None
}

#[cfg(unix)]
fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|metadata| metadata.is_file() && metadata.permissions().mode() & 0o111 != 0)
}

/// On Windows also: not built for MSYS or Cygwin ([`is_posix_runtime_build`]), and not a
/// Chocolatey shim.
#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file() && !is_posix_runtime_build(path) && !is_chocolatey_shim(path)
}

/// Whether `path` is one of the launchers Chocolatey puts into its `bin` directory (next to
/// `choco.exe` one level up). They start the program as a child process, which gets past the
/// checks of who reads gpgsm's input, and the program itself is installed (and found) elsewhere.
/// Never on other systems.
pub fn is_chocolatey_shim(path: &Path) -> bool {
    cfg!(windows)
        && path
            .parent()
            .filter(|directory| {
                directory
                    .file_name()
                    .is_some_and(|name| name.eq_ignore_ascii_case("bin"))
            })
            .and_then(Path::parent)
            .is_some_and(|root| root.join("choco.exe").is_file())
}

/// The program a Scoop shim at `path` starts: the `path = "…"` of the `.shim` file beside it,
/// unless the shim adds arguments of its own. Like Chocolatey's, Scoop's launchers start the
/// program as a child, which would fail the check of who reads gpgsm's input, and a run's
/// timeout would end the launcher rather than the program.
#[cfg(windows)]
fn real_program(path: PathBuf) -> PathBuf {
    let Some(shim) = std::fs::read(path.with_extension("shim"))
        .ok()
        .and_then(|bytes| decode_shim(&bytes))
    else {
        return path;
    };
    let mut target = None;
    for line in shim.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim().trim_matches('"');
        match key.trim() {
            "path" => target = Some(PathBuf::from(value)),
            "args" if !value.is_empty() => return path,
            _ => {}
        }
    }
    target
        .filter(|target| target.is_absolute() && target.is_file())
        .unwrap_or(path)
}

/// The text of a `.shim` file: UTF-8 (with or without a byte order mark), or UTF-16LE with its
/// byte order mark (as PowerShell writes it).
#[cfg(windows)]
fn decode_shim(bytes: &[u8]) -> Option<String> {
    if let Some(utf16) = bytes.strip_prefix(&[0xFF, 0xFE]) {
        let (pairs, rest) = utf16.as_chunks::<2>();
        if !rest.is_empty() {
            return None;
        }
        let units: Vec<u16> = pairs.iter().map(|&pair| u16::from_le_bytes(pair)).collect();
        return String::from_utf16(&units).ok();
    }
    let utf8 = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    String::from_utf8(utf8.to_vec()).ok()
}

#[cfg(not(windows))]
fn real_program(path: PathBuf) -> PathBuf {
    path
}

/// Whether the program at `path` is built for MSYS or Cygwin, such as the `GnuPG` of Git for
/// Windows, whose `usr\bin` may be on `PATH`: such a gpg takes `C:\...` for a relative path
/// and has a home of its own, not the user's Gpg4win keyring. Never on other systems.
pub fn is_posix_runtime_build(path: &Path) -> bool {
    const POSIX_RUNTIMES: [&str; 2] = ["msys-2.0.dll", "cygwin1.dll"];
    cfg!(windows)
        && POSIX_RUNTIMES
            .iter()
            .any(|runtime| path.with_file_name(runtime).exists())
}

/// Every place gpg is looked for, in order.
pub fn candidate_paths(
    configured: Option<&Path>,
    environment: &dyn DiscoveryEnvironment,
) -> Vec<PathBuf> {
    program_candidates("gpg", configured, environment)
}

/// Every place `program` (gpg, gpgsm) is looked for, in order.
fn program_candidates(
    program: &str,
    configured: Option<&Path>,
    environment: &dyn DiscoveryEnvironment,
) -> Vec<PathBuf> {
    let platform = environment.platform();
    let binary = platform.binary_name(program);
    let binary = binary.as_str();
    let mut candidates: Vec<PathBuf> = configured.map(Path::to_path_buf).into_iter().collect();
    if let Some(path_variable) = environment.path_variable() {
        // Empty and relative entries name the current directory, which an attacker may control.
        let directories =
            std::env::split_paths(&path_variable).filter(|directory| directory.is_absolute());
        candidates.extend(directories.map(|directory| directory.join(binary)));
    }
    let install_directories: Vec<PathBuf> = match platform {
        Platform::Windows => environment
            .registry_install_directory()
            .map(|directory| directory.join("bin"))
            .into_iter()
            .chain([
                PathBuf::from(r"C:\Program Files\GnuPG\bin"),
                PathBuf::from(r"C:\Program Files (x86)\GnuPG\bin"),
            ])
            .collect(),
        Platform::MacOs => [
            "/opt/homebrew/bin",
            "/usr/local/bin",
            "/usr/local/MacGPG2/bin",
        ]
        .map(PathBuf::from)
        .to_vec(),
        Platform::Other => Vec::new(),
    };
    candidates.extend(
        install_directories
            .into_iter()
            .map(|directory| directory.join(binary)),
    );
    candidates
}

/// The first existing gpg among the candidates.
pub fn find_gpg(
    configured: Option<&Path>,
    environment: &dyn DiscoveryEnvironment,
) -> Option<PathBuf> {
    candidate_paths(configured, environment)
        .into_iter()
        .map(|candidate| environment.real_program(candidate))
        .find(|candidate| environment.is_executable_file(candidate))
}

/// The first existing gpgsm (S/MIME): the configured path, then the one next to the gpg that
/// [`find_gpg`] finds (one `GnuPG` installation), then the same places as gpg.
pub fn find_gpgsm(
    configured: Option<&Path>,
    environment: &dyn DiscoveryEnvironment,
) -> Option<PathBuf> {
    let beside_gpg = find_gpg(None, environment)
        .map(|gpg| gpg.with_file_name(environment.platform().binary_name("gpgsm")));
    configured
        .map(Path::to_path_buf)
        .into_iter()
        .chain(beside_gpg)
        .chain(program_candidates("gpgsm", None, environment))
        .map(|candidate| environment.real_program(candidate))
        .find(|candidate| environment.is_executable_file(candidate))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeEnvironment {
        platform: Platform,
        path_variable: Option<&'static str>,
        registry: Option<&'static str>,
        existing: Vec<&'static str>,
    }

    impl DiscoveryEnvironment for FakeEnvironment {
        fn platform(&self) -> Platform {
            self.platform
        }
        fn path_variable(&self) -> Option<OsString> {
            self.path_variable.map(OsString::from)
        }
        fn registry_install_directory(&self) -> Option<PathBuf> {
            self.registry.map(PathBuf::from)
        }
        fn is_executable_file(&self, path: &Path) -> bool {
            self.existing
                .iter()
                .any(|existing| Path::new(existing) == path)
        }
    }

    fn mac(existing: Vec<&'static str>) -> FakeEnvironment {
        FakeEnvironment {
            platform: Platform::MacOs,
            path_variable: Some("/usr/bin:/bin"),
            registry: None,
            existing,
        }
    }

    #[test]
    fn the_configured_path_wins() {
        let environment = mac(vec!["/custom/gpg", "/usr/bin/gpg"]);
        let found = find_gpg(Some(Path::new("/custom/gpg")), &environment);
        assert_eq!(found, Some(PathBuf::from("/custom/gpg")));
    }

    // PATH is split, and its entries judged absolute, by the rules of the system running the
    // tests: the scenarios with Unix syntax run on Unix only.
    #[cfg(unix)]
    #[test]
    fn a_missing_configured_path_falls_back_to_path_then_install_locations() {
        let environment = mac(vec!["/bin/gpg", "/opt/homebrew/bin/gpg"]);
        let found = find_gpg(Some(Path::new("/gone/gpg")), &environment);
        assert_eq!(found, Some(PathBuf::from("/bin/gpg")));
        let environment = mac(vec!["/usr/local/MacGPG2/bin/gpg", "/usr/local/bin/gpg"]);
        assert_eq!(
            find_gpg(None, &environment),
            Some(PathBuf::from("/usr/local/bin/gpg"))
        );
    }

    #[test]
    fn macos_install_locations_are_searched_in_order() {
        let environment = FakeEnvironment {
            path_variable: None,
            ..mac(Vec::new())
        };
        assert_eq!(
            candidate_paths(None, &environment),
            [
                "/opt/homebrew/bin",
                "/usr/local/bin",
                "/usr/local/MacGPG2/bin"
            ]
            .map(|directory| Path::new(directory).join("gpg"))
        );
    }

    #[test]
    fn windows_uses_the_registry_before_the_default_directories() {
        let environment = FakeEnvironment {
            platform: Platform::Windows,
            path_variable: None,
            registry: Some("D:/GnuPG"),
            existing: Vec::new(),
        };
        let candidates = candidate_paths(None, &environment);
        assert_eq!(
            candidates,
            [
                Path::new("D:/GnuPG").join("bin").join("gpg.exe"),
                Path::new(r"C:\Program Files\GnuPG\bin").join("gpg.exe"),
                Path::new(r"C:\Program Files (x86)\GnuPG\bin").join("gpg.exe"),
            ]
        );
    }

    #[cfg(unix)]
    #[test]
    fn empty_and_relative_path_entries_are_skipped() {
        let environment = FakeEnvironment {
            platform: Platform::Other,
            path_variable: Some("::.:bin:/usr/bin"),
            registry: None,
            existing: vec!["gpg", "./gpg", "bin/gpg", "/usr/bin/gpg"],
        };
        assert_eq!(
            candidate_paths(None, &environment),
            [PathBuf::from("/usr/bin/gpg")]
        );
        assert_eq!(
            find_gpg(None, &environment),
            Some(PathBuf::from("/usr/bin/gpg"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn empty_relative_and_drive_relative_path_entries_are_skipped_on_windows() {
        let environment = FakeEnvironment {
            platform: Platform::Windows,
            path_variable: Some(r";;.;bin;\gpg;C:\GnuPG\bin"),
            registry: None,
            existing: vec![
                "gpg.exe",
                r".\gpg.exe",
                r"bin\gpg.exe",
                r"\gpg\gpg.exe",
                r"C:\GnuPG\bin\gpg.exe",
            ],
        };
        assert_eq!(
            candidate_paths(None, &environment).first(),
            Some(&PathBuf::from(r"C:\GnuPG\bin\gpg.exe"))
        );
        assert_eq!(
            find_gpg(None, &environment),
            Some(PathBuf::from(r"C:\GnuPG\bin\gpg.exe"))
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_gpg_built_for_msys_is_not_taken() {
        let directory = tempfile::TempDir::new().unwrap();
        let gpg = directory.path().join("gpg.exe");
        std::fs::write(&gpg, b"").unwrap();
        assert!(SystemEnvironment.is_executable_file(&gpg));
        std::fs::write(directory.path().join("msys-2.0.dll"), b"").unwrap();
        assert!(!SystemEnvironment.is_executable_file(&gpg));
        // Configured, it is an error rather than passed over.
        assert_eq!(
            crate::GpgBackend::discover(Some(&gpg), None).err(),
            Some(crate::GpgError::PosixRuntimeBuild(gpg.clone()))
        );
    }

    #[cfg(windows)]
    #[test]
    fn a_scoop_shim_gives_the_program_it_starts() {
        let directory = tempfile::TempDir::new().unwrap();
        let program = directory.path().join("app").join("gpgsm.exe");
        std::fs::create_dir(directory.path().join("app")).unwrap();
        std::fs::write(&program, b"").unwrap();
        let shims = directory.path().join("shims");
        std::fs::create_dir(&shims).unwrap();
        let shim = shims.join("gpgsm.exe");
        std::fs::write(&shim, b"").unwrap();
        std::fs::write(
            shims.join("gpgsm.shim"),
            format!("path = \"{}\"\r\n", program.display()),
        )
        .unwrap();
        assert_eq!(SystemEnvironment.real_program(shim.clone()), program);
        assert_eq!(
            find_gpgsm(Some(&shim), &SystemEnvironment),
            Some(program.clone())
        );
        // Written with a byte order mark, in UTF-8 or UTF-16LE.
        let line = format!("path = \"{}\"\r\n", program.display());
        std::fs::write(
            shims.join("gpgsm.shim"),
            [&[0xEF_u8, 0xBB, 0xBF][..], line.as_bytes()].concat(),
        )
        .unwrap();
        assert_eq!(SystemEnvironment.real_program(shim.clone()), program);
        let utf16: Vec<u8> = [0xFF, 0xFE]
            .into_iter()
            .chain(line.encode_utf16().flat_map(u16::to_le_bytes))
            .collect();
        std::fs::write(shims.join("gpgsm.shim"), &utf16).unwrap();
        assert_eq!(SystemEnvironment.real_program(shim.clone()), program);
        // Broken UTF-16 (an odd length, an unpaired surrogate) is no shim file.
        std::fs::write(
            shims.join("gpgsm.shim"),
            [&utf16[..], &[0x41_u8][..]].concat(),
        )
        .unwrap();
        assert_eq!(SystemEnvironment.real_program(shim.clone()), shim);
        std::fs::write(shims.join("gpgsm.shim"), [0xFF, 0xFE, 0x00, 0xD8]).unwrap();
        assert_eq!(SystemEnvironment.real_program(shim.clone()), shim);
        // A shim that adds arguments of its own stays.
        std::fs::write(
            shims.join("gpgsm.shim"),
            format!("path = {}\nargs = --x\n", directory.path().display()),
        )
        .unwrap();
        assert_eq!(SystemEnvironment.real_program(shim.clone()), shim);
    }

    #[cfg(windows)]
    #[test]
    fn a_chocolatey_shim_is_not_taken() {
        let directory = tempfile::TempDir::new().unwrap();
        let bin = directory.path().join("bin");
        std::fs::create_dir(&bin).unwrap();
        let shim = bin.join("gpg.exe");
        std::fs::write(&shim, b"").unwrap();
        assert!(SystemEnvironment.is_executable_file(&shim));
        std::fs::write(directory.path().join("choco.exe"), b"").unwrap();
        assert!(!SystemEnvironment.is_executable_file(&shim));
        // Whatever the case of `bin`, and configured, it is an error rather than passed over.
        let upper = directory.path().join("BIN").join("gpg.exe");
        assert!(is_chocolatey_shim(&upper));
        assert_eq!(
            crate::GpgBackend::discover(Some(&shim), None).err(),
            Some(crate::GpgError::ChocolateyShim(shim.clone()))
        );
    }

    #[test]
    fn nothing_found_gives_none() {
        let environment = FakeEnvironment {
            platform: Platform::Other,
            path_variable: None,
            registry: None,
            existing: Vec::new(),
        };
        assert_eq!(find_gpg(None, &environment), None);
    }

    #[test]
    fn gpgsm_is_taken_from_the_gpg_installation_first() {
        let environment = mac(vec![
            "/bin/gpgsm",
            "/usr/local/MacGPG2/bin/gpg",
            "/usr/local/MacGPG2/bin/gpgsm",
        ]);
        assert_eq!(
            find_gpgsm(None, &environment),
            Some(PathBuf::from("/usr/local/MacGPG2/bin/gpgsm"))
        );
        assert_eq!(
            find_gpgsm(Some(Path::new("/bin/gpgsm")), &environment),
            Some(PathBuf::from("/bin/gpgsm"))
        );
        assert_eq!(find_gpgsm(None, &mac(vec!["/usr/bin/gpg"])), None);
    }
}
