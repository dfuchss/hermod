//! The desktop entry Hermod installs for itself on Linux (Settings → General): a launcher
//! entry and its icons for the current user. The command `desktop_entry` answers `None` where
//! there is none to offer (macOS, Windows); `install_desktop_entry` (which also rewrites an
//! entry for another program) and `uninstall_desktop_entry` answer the new state.

use serde::{Deserialize, Serialize};

/// Whether Hermod's desktop entry is installed, and for which program.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "kebab-case")]
pub enum DesktopEntryState {
    /// There is no entry.
    NotInstalled,
    /// The entry starts the running program.
    Installed,
    /// The entry starts another program, e.g. a copy of Hermod that was moved or replaced.
    OtherProgram { program: String },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_state_round_trips_with_the_program() {
        let state = DesktopEntryState::OtherProgram {
            program: "/opt/Hermod.AppImage".to_owned(),
        };
        let json = serde_json::to_string(&state).unwrap();
        assert_eq!(
            json,
            r#"{"state":"other-program","program":"/opt/Hermod.AppImage"}"#
        );
        assert_eq!(
            serde_json::from_str::<DesktopEntryState>(&json).unwrap(),
            state
        );
    }
}
