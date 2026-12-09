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

    fn binary_name(self) -> &'static str {
        if self == Self::Windows {
            "gpg.exe"
        } else {
            "gpg"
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

#[cfg(not(unix))]
fn is_executable_file(path: &Path) -> bool {
    path.is_file()
}

/// Every place gpg is looked for, in order.
pub fn candidate_paths(
    configured: Option<&Path>,
    environment: &dyn DiscoveryEnvironment,
) -> Vec<PathBuf> {
    let platform = environment.platform();
    let binary = platform.binary_name();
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
        let candidates = candidate_paths(None, &mac(Vec::new()));
        let tail: Vec<_> = candidates
            .iter()
            .skip(2)
            .map(|path| path.to_string_lossy())
            .collect();
        assert_eq!(
            tail,
            [
                "/opt/homebrew/bin/gpg",
                "/usr/local/bin/gpg",
                "/usr/local/MacGPG2/bin/gpg"
            ]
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
}
