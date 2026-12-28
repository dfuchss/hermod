//! The desktop entry of Settings → General on Linux: on request, Hermod installs its launcher
//! entry and its icons for the current user, below the XDG data folder, or removes them again.
//! Nothing is written at startup. The entry starts the running program (the `AppImage` it
//! runs as, else its executable), so a copy of Hermod outside a package (the release binary,
//! the `AppImage`) shows in the app menu with its icon and opens `mailto:` links. Where there
//! is nothing to offer the state is `None`: on macOS and Windows, for a package installed
//! under `/usr` (it brings its own entry) and for a build in a Cargo target folder. The
//! commands do their file and bus work off the main thread.

use crate::error::CommandResult;
use hermod_protocol::DesktopEntryState;

/// Whether the entry is installed; `None` where Hermod offers none.
#[tauri::command]
pub(crate) async fn desktop_entry() -> CommandResult<Option<DesktopEntryState>> {
    tauri::async_runtime::spawn_blocking(platform::state).await?
}

/// Installs the entry and the icons for the running program, or rewrites them.
#[tauri::command]
pub(crate) async fn install_desktop_entry() -> CommandResult<DesktopEntryState> {
    tauri::async_runtime::spawn_blocking(platform::install).await?
}

/// Removes what [`install_desktop_entry`] wrote.
#[tauri::command]
pub(crate) async fn uninstall_desktop_entry() -> CommandResult<DesktopEntryState> {
    tauri::async_runtime::spawn_blocking(platform::uninstall).await?
}

#[cfg(not(target_os = "linux"))]
mod platform {
    use crate::error::CommandResult;
    use hermod_protocol::DesktopEntryState;

    const UNSUPPORTED: &str = "Hermod installs a desktop entry on Linux only";

    #[expect(
        clippy::unnecessary_wraps,
        reason = "the same signature as on Linux, where reading the entry can fail"
    )]
    pub(super) fn state() -> CommandResult<Option<DesktopEntryState>> {
        Ok(None)
    }

    pub(super) fn install() -> CommandResult<DesktopEntryState> {
        Err(UNSUPPORTED.into())
    }

    pub(super) fn uninstall() -> CommandResult<DesktopEntryState> {
        Err(UNSUPPORTED.into())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::linux::{self, DataHome};
    use crate::error::CommandResult;
    use hermod_protocol::DesktopEntryState;
    use std::path::PathBuf;

    const NOTHING_TO_OFFER: &str =
        "Hermod installs a desktop entry only for its AppImage or its downloaded program";

    /// The program the entry starts: the `AppImage` Hermod runs as (its runtime names it in
    /// `APPIMAGE`), else the running executable; `None` where there is nothing to offer. An
    /// `APPIMAGE` that names no file offers nothing: the executable is then the `AppImage`'s
    /// mount, which is gone after it quits.
    fn program() -> CommandResult<Option<PathBuf>> {
        if let Some(appimage) = std::env::var_os("APPIMAGE") {
            let file = PathBuf::from(appimage);
            return Ok((file.is_absolute() && file.is_file()).then_some(file));
        }
        let executable = std::env::current_exe()
            .map_err(|error| format!("Cannot find Hermod's program: {error}"))?;
        Ok(linux::offered(&executable).then_some(executable))
    }

    fn offered_program() -> CommandResult<PathBuf> {
        Ok(program()?.ok_or(NOTHING_TO_OFFER)?)
    }

    pub(super) fn state() -> CommandResult<Option<DesktopEntryState>> {
        let Some(program) = program()? else {
            return Ok(None);
        };
        Ok(Some(linux::state(&DataHome::from_env()?, &program)))
    }

    pub(super) fn install() -> CommandResult<DesktopEntryState> {
        let (home, program) = (DataHome::from_env()?, offered_program()?);
        linux::install(&home, &program)?;
        linux::announce_icons();
        Ok(linux::state(&home, &program))
    }

    pub(super) fn uninstall() -> CommandResult<DesktopEntryState> {
        let (home, program) = (DataHome::from_env()?, offered_program()?);
        linux::uninstall(&home)?;
        linux::announce_icons();
        Ok(linux::state(&home, &program))
    }
}

/// The files of the entry, below a data folder: `applications/org.fuchss.hermod.desktop` and
/// `icons/hicolor/<size>/apps/org.fuchss.hermod.png`. The entry is named after the app's
/// identifier, which is also the window's app id (see `APP_ID` in `lib.rs`): `KWin` finds the
/// title bar's icon only through the entry named after it.
#[cfg(target_os = "linux")]
mod linux {
    use hermod_protocol::DesktopEntryState;
    use std::io::{self, Write as _};
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::{Path, PathBuf};

    /// The entry's file name: the identifier of `tauri.conf.json`.
    pub(super) const ENTRY_FILE: &str = "org.fuchss.hermod.desktop";
    /// The icons' name, the identifier too.
    const ICON_NAME: &str = "org.fuchss.hermod";
    /// The icons built into the program, as (hicolor size folder, PNG of that size).
    const ICONS: [(&str, &[u8]); 5] = [
        ("32x32", include_bytes!("../icons/32x32.png")),
        ("64x64", include_bytes!("../icons/64x64.png")),
        ("128x128", include_bytes!("../icons/128x128.png")),
        ("256x256", include_bytes!("../icons/128x128@2x.png")),
        ("512x512", include_bytes!("../icons/icon.png")),
    ];
    /// Entry and icons are for everyone to read, as the desktop's own are.
    const FILE_MODE: u32 = 0o644;

    /// The user's data folder, where desktop entries and icons of the user go.
    pub(super) struct DataHome(PathBuf);

    impl DataHome {
        /// `$XDG_DATA_HOME` if it is an absolute path (the specification ignores any other),
        /// else `~/.local/share`.
        pub(super) fn from_env() -> Result<Self, String> {
            let absolute = |name: &str| {
                std::env::var_os(name)
                    .map(PathBuf::from)
                    .filter(|path| path.is_absolute())
            };
            absolute("XDG_DATA_HOME")
                .or_else(|| absolute("HOME").map(|home| home.join(".local/share")))
                .map(Self)
                .ok_or_else(|| "Cannot find your data folder (XDG_DATA_HOME, HOME)".to_owned())
        }

        fn entry(&self) -> PathBuf {
            self.0.join("applications").join(ENTRY_FILE)
        }

        fn icon(&self, size: &str) -> PathBuf {
            self.0
                .join("icons/hicolor")
                .join(size)
                .join("apps")
                .join(format!("{ICON_NAME}.png"))
        }
    }

    /// `program` quoted for `Exec` as the Desktop Entry specification wants: in double quotes,
    /// with `"`, `` ` ``, `$` and `\` escaped by a backslash and `%` doubled; then, as `Exec` is
    /// a string value, every backslash doubled again.
    pub(super) fn quote_program(program: &str) -> String {
        let mut quoted = String::from("\"");
        for character in program.chars() {
            match character {
                '"' | '`' | '$' | '\\' => {
                    quoted.push('\\');
                    quoted.push(character);
                }
                '%' => quoted.push_str("%%"),
                _ => quoted.push(character),
            }
        }
        quoted.push('"');
        escape_value(&quoted)
    }

    /// A string value: backslashes doubled (no other character the entry writes needs one).
    fn escape_value(value: &str) -> String {
        value.replace('\\', "\\\\")
    }

    /// A string value as it reads: its escapes `\s`, `\n`, `\t`, `\r` and `\\` resolved.
    fn unescape_value(value: &str) -> String {
        let mut text = String::with_capacity(value.len());
        let mut characters = value.chars();
        while let Some(character) = characters.next() {
            if character != '\\' {
                text.push(character);
                continue;
            }
            match characters.next() {
                Some('s') => text.push(' '),
                Some('n') => text.push('\n'),
                Some('t') => text.push('\t'),
                Some('r') => text.push('\r'),
                Some(other) => text.push(other),
                None => text.push('\\'),
            }
        }
        text
    }

    /// The program an `Exec` value starts: its first argument, quoted or not, with `%%`
    /// read as `%`. `None` for an empty or unterminated one.
    pub(super) fn exec_program(value: &str) -> Option<String> {
        let command = unescape_value(value);
        let command = command.trim_start();
        let program = if let Some(quoted) = command.strip_prefix('"') {
            let mut program = String::new();
            let mut characters = quoted.chars();
            loop {
                match characters.next()? {
                    '"' => break,
                    '\\' => program.push(characters.next()?),
                    other => program.push(other),
                }
            }
            program
        } else {
            command.split_whitespace().next()?.to_owned()
        };
        Some(program.replace("%%", "%"))
    }

    /// The entry that starts `program`. Its `TryExec` hides it once the program is gone.
    pub(super) fn render(program: &Path) -> Result<String, String> {
        let program = program
            .to_str()
            .filter(|program| !program.chars().any(char::is_control))
            .ok_or_else(|| {
                format!(
                    "Hermod's path cannot go into a desktop entry: {}",
                    program.display()
                )
            })?;
        Ok(format!(
            "[Desktop Entry]\n\
             Type=Application\n\
             Name=Hermod\n\
             GenericName=Mail Client\n\
             Comment=A personal mail client\n\
             Exec={exec} %u\n\
             TryExec={try_exec}\n\
             Icon={ICON_NAME}\n\
             StartupWMClass={wm_class}\n\
             Categories=Network;Email;Office;\n\
             MimeType=x-scheme-handler/mailto;\n\
             Terminal=false\n",
            exec = quote_program(program),
            try_exec = escape_value(program),
            wm_class = crate::APP_ID,
        ))
    }

    /// Whether two paths name the same file: equal, or equal once links are resolved.
    fn same_file(left: &Path, right: &Path) -> bool {
        left == right
            || matches!(
                (left.canonicalize(), right.canonicalize()),
                (Ok(left), Ok(right)) if left == right
            )
    }

    /// Whether a Cargo target folder holds `executable` (Cargo marks it with this file): a
    /// build from source, not the downloaded program.
    const CARGO_TARGET_MARKER: &str = "CACHEDIR.TAG";

    /// Whether Hermod offers an entry for `executable`: not for a package installed under
    /// `/usr`, which brings its own, nor for a build in a Cargo target folder.
    pub(super) fn offered(executable: &Path) -> bool {
        !executable.starts_with("/usr")
            && !executable
                .ancestors()
                .skip(1)
                .any(|folder| folder.join(CARGO_TARGET_MARKER).is_file())
    }

    /// The program the `Exec` key of the entry's `[Desktop Entry]` group starts.
    fn started_program(text: &str) -> Option<String> {
        text.lines()
            .skip_while(|line| line.trim() != "[Desktop Entry]")
            .take_while(|line| line.trim() == "[Desktop Entry]" || !line.starts_with('['))
            .find_map(|line| {
                line.strip_prefix("Exec")
                    .map(str::trim_start)
                    .and_then(|rest| rest.strip_prefix('='))
            })
            .and_then(exec_program)
    }

    /// Whether the entry exists and starts `program`, as its `Exec` says. An entry written by
    /// hand counts as well when it starts the same file; one that is no text is read as far
    /// as it goes. One that cannot be read at all (a folder, say) starts no known program,
    /// so it is offered to update and to remove.
    pub(super) fn state(home: &DataHome, program: &Path) -> DesktopEntryState {
        let started = match std::fs::read(home.entry()) {
            Ok(bytes) => started_program(&String::from_utf8_lossy(&bytes)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return DesktopEntryState::NotInstalled;
            }
            Err(_) => None,
        };
        match started {
            Some(started) if same_file(Path::new(&started), program) => {
                DesktopEntryState::Installed
            }
            started => DesktopEntryState::OtherProgram {
                program: started.unwrap_or_default(),
            },
        }
    }

    /// Writes `bytes` to `path` atomically (a file beside it, renamed over it), readable by
    /// everyone, creating its folder.
    fn write_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
        let cannot = |error: io::Error| format!("Cannot write {}: {error}", path.display());
        let folder = path.parent().unwrap_or(Path::new("."));
        std::fs::create_dir_all(folder).map_err(cannot)?;
        let mut file = tempfile::Builder::new()
            .prefix(".hermod-")
            .permissions(std::fs::Permissions::from_mode(FILE_MODE))
            .tempfile_in(folder)
            .map_err(cannot)?;
        file.write_all(bytes)
            .and_then(|()| file.as_file().sync_all())
            .map_err(cannot)?;
        file.persist(path).map_err(|error| cannot(error.error))?;
        Ok(())
    }

    /// Writes the icons, then the entry that starts `program` (over any entry of that name,
    /// one written by hand too).
    pub(super) fn install(home: &DataHome, program: &Path) -> Result<(), String> {
        let entry = render(program)?;
        for (size, png) in ICONS {
            write_file(&home.icon(size), png)?;
        }
        write_file(&home.entry(), entry.as_bytes())
    }

    /// Removes the entry and the icons [`install`] writes, and nothing else: files only, so a
    /// folder in their place stays and is reported.
    pub(super) fn uninstall(home: &DataHome) -> Result<(), String> {
        let paths = ICONS.iter().map(|(size, _)| home.icon(size));
        for path in std::iter::once(home.entry()).chain(paths) {
            match std::fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(format!("Cannot remove {}: {error}", path.display())),
            }
        }
        Ok(())
    }

    /// Tells KDE Plasma and `KWin` that icons came or went: they read the hicolor folders once
    /// and miss a size folder created later, so the new entry would show without its icon.
    /// GTK desktops notice by themselves. Without a session bus nobody would listen, so a
    /// failure changes nothing.
    pub(super) fn announce_icons() {
        let _ = emit_icon_changed();
    }

    fn emit_icon_changed() -> Result<(), glib::Error> {
        use glib::prelude::ToVariant as _;
        let connection = gio::bus_get_sync(gio::BusType::Session, None::<&gio::Cancellable>)?;
        connection.emit_signal(
            None,
            "/KIconLoader",
            "org.kde.KIconLoader",
            "iconChanged",
            // The icon group; every group reloads.
            Some(&(0_i32,).to_variant()),
        )?;
        connection.flush_sync(None::<&gio::Cancellable>)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn home_in(root: &Path) -> DataHome {
            DataHome(root.join("data"))
        }

        fn exec_line(entry: &str) -> &str {
            entry
                .lines()
                .find_map(|line| line.strip_prefix("Exec="))
                .unwrap()
        }

        #[test]
        fn the_entry_starts_the_program_with_its_icon_and_window() {
            let entry = render(Path::new("/home/u/My Apps/Hermod.AppImage")).unwrap();
            assert_eq!(exec_line(&entry), "\"/home/u/My Apps/Hermod.AppImage\" %u");
            for line in [
                "[Desktop Entry]",
                "Type=Application",
                "Name=Hermod",
                "Icon=org.fuchss.hermod",
                "StartupWMClass=org.fuchss.hermod",
                "TryExec=/home/u/My Apps/Hermod.AppImage",
                "MimeType=x-scheme-handler/mailto;",
                "Categories=Network;Email;Office;",
            ] {
                assert!(entry.lines().any(|found| found == line), "{line}");
            }
            assert!(entry.ends_with('\n'));
            assert!(render(Path::new("/a\nb")).is_err());
        }

        /// `KWin` shows the title bar's icon only from the entry named after the window's app id.
        #[test]
        fn the_entry_is_named_after_the_app_id() {
            assert_eq!(ENTRY_FILE, format!("{}.desktop", crate::APP_ID));
            assert_eq!(ICON_NAME, crate::APP_ID);
        }

        /// The bundles' entry (the template of the deb and the rpm) and this one agree.
        #[test]
        fn the_entry_matches_the_bundles_template() {
            let template = include_str!("../linux/Hermod.desktop");
            let entry = render(Path::new("/opt/hermod")).unwrap();
            for key in ["Categories=", "StartupWMClass=", "Terminal=", "Type="] {
                let line = |text: &str| {
                    text.lines()
                        .find(|line| line.starts_with(key))
                        .map(str::to_owned)
                };
                assert_eq!(line(template), line(&entry), "{key}");
            }
            assert!(template.contains("Exec={{exec}} %u"));
        }

        #[test]
        fn quoting_survives_special_characters() {
            let program = "/a b/\"q\"/`t`/$v/back\\slash/50%/hermod";
            let entry = render(Path::new(program)).unwrap();
            assert_eq!(
                exec_line(&entry),
                r#""/a b/\\"q\\"/\\`t\\`/\\$v/back\\\\slash/50%%/hermod" %u"#
            );
            assert_eq!(exec_program(exec_line(&entry)).unwrap(), program);
        }

        #[test]
        fn the_program_is_the_first_argument_of_exec() {
            assert_eq!(
                exec_program("/home/u/.local/bin/hermod %u").unwrap(),
                "/home/u/.local/bin/hermod"
            );
            assert_eq!(exec_program("  hermod").unwrap(), "hermod");
            // `\s` is a space, which separates arguments unless quoted.
            assert_eq!(exec_program(r"/my\sapps/hermod %u").unwrap(), "/my");
            assert_eq!(
                exec_program(r#""/my\sapps/hermod" %u"#).unwrap(),
                "/my apps/hermod"
            );
            assert_eq!(exec_program(r#""/a \\"b" %u"#).unwrap(), "/a \"b");
            assert_eq!(exec_program(""), None);
            assert_eq!(exec_program("\"/unterminated"), None);
        }

        #[test]
        fn the_state_follows_the_entry() {
            let root = tempfile::tempdir().unwrap();
            let home = home_in(root.path());
            let program = root.path().join("hermod");
            std::fs::write(&program, "program").unwrap();
            assert_eq!(state(&home, &program), DesktopEntryState::NotInstalled);
            install(&home, &program).unwrap();
            assert_eq!(state(&home, &program), DesktopEntryState::Installed);
            let moved = root.path().join("Hermod.AppImage");
            assert_eq!(
                state(&home, &moved),
                DesktopEntryState::OtherProgram {
                    program: program.display().to_string()
                }
            );
            install(&home, &moved).unwrap();
            assert_eq!(state(&home, &moved), DesktopEntryState::Installed);
        }

        /// An entry written by hand under the same name counts as installed when it starts the
        /// running program (through a link too), and install replaces it.
        #[test]
        fn an_entry_written_by_hand_is_recognised_and_replaced() {
            let root = tempfile::tempdir().unwrap();
            let home = home_in(root.path());
            let program = root.path().join("bin/hermod");
            std::fs::create_dir_all(program.parent().unwrap()).unwrap();
            std::fs::write(&program, "program").unwrap();
            let link = root.path().join("hermod-link");
            std::os::unix::fs::symlink(&program, &link).unwrap();
            let by_hand = format!(
                "[Desktop Entry]\nType=Application\nName=Hermod\nGenericName=Mail Client\n\
                 Exec={} %u\nIcon=org.fuchss.hermod\nCategories=Network;Email;\n\
                 MimeType=x-scheme-handler/mailto;\nStartupWMClass=hermod\nTerminal=false\n\n\
                 [Desktop Action new]\nExec=/elsewhere --compose\n",
                link.display()
            );
            write_file(&home.entry(), by_hand.as_bytes()).unwrap();
            assert_eq!(state(&home, &program), DesktopEntryState::Installed);

            install(&home, &program).unwrap();
            let entry = std::fs::read_to_string(home.entry()).unwrap();
            assert_eq!(entry, render(&program).unwrap());
            assert_eq!(state(&home, &program), DesktopEntryState::Installed);
        }

        #[test]
        fn an_entry_without_exec_starts_another_program() {
            let root = tempfile::tempdir().unwrap();
            let home = home_in(root.path());
            write_file(&home.entry(), b"[Desktop Entry]\nName=Hermod\n").unwrap();
            assert_eq!(
                state(&home, Path::new("/opt/hermod")),
                DesktopEntryState::OtherProgram {
                    program: String::new()
                }
            );
        }

        #[test]
        fn only_the_exec_key_names_the_program() {
            let text = "[Desktop Entry]\nExecX=/wrong\nExec[de]=/wrong\nExec = /opt/hermod %u\n\
                        [Desktop Action new]\nExec=/other\n";
            assert_eq!(started_program(text).unwrap(), "/opt/hermod");
            assert_eq!(started_program("[Desktop Entry]\nExecX=/wrong\n"), None);
        }

        #[test]
        fn an_entry_that_is_no_text_is_read_as_far_as_it_goes() {
            let root = tempfile::tempdir().unwrap();
            let home = home_in(root.path());
            write_file(
                &home.entry(),
                b"[Desktop Entry]\nName=\xff\xfe\nExec=/opt/hermod %u\n",
            )
            .unwrap();
            assert_eq!(
                state(&home, Path::new("/opt/hermod")),
                DesktopEntryState::Installed
            );
        }

        /// A folder in the entry's place: the row offers Update and Uninstall, and neither
        /// removes the folder.
        #[test]
        fn an_unreadable_entry_starts_no_known_program() {
            let root = tempfile::tempdir().unwrap();
            let home = home_in(root.path());
            let inside = home.entry().join("keep");
            std::fs::create_dir_all(home.entry()).unwrap();
            std::fs::write(&inside, "theirs").unwrap();
            assert_eq!(
                state(&home, Path::new("/opt/hermod")),
                DesktopEntryState::OtherProgram {
                    program: String::new()
                }
            );
            assert!(uninstall(&home).is_err());
            assert!(install(&home, Path::new("/opt/hermod")).is_err());
            assert!(inside.exists());
        }

        #[test]
        fn packages_and_builds_from_source_are_not_offered() {
            assert!(!offered(Path::new("/usr/bin/hermod")));
            let root = tempfile::tempdir().unwrap();
            let target = root.path().join("target");
            std::fs::create_dir_all(target.join("release")).unwrap();
            std::fs::write(target.join(CARGO_TARGET_MARKER), "Signature").unwrap();
            assert!(!offered(&target.join("release/hermod")));
            assert!(offered(&root.path().join("bin/hermod")));
        }

        #[test]
        fn install_writes_readable_files_and_uninstall_removes_exactly_them() {
            let root = tempfile::tempdir().unwrap();
            let home = home_in(root.path());
            let other_icon = home
                .0
                .join("icons/hicolor/48x48/apps/org.fuchss.hermod.png");
            let other_entry = home.0.join("applications/other.desktop");
            write_file(&other_icon, b"theirs").unwrap();
            write_file(&other_entry, b"theirs").unwrap();

            install(&home, Path::new("/opt/hermod")).unwrap();
            for (size, png) in ICONS {
                assert_eq!(std::fs::read(home.icon(size)).unwrap(), png, "{size}");
            }
            let mode = std::fs::metadata(home.entry()).unwrap().permissions();
            assert_eq!(mode.mode() & 0o777, FILE_MODE);
            let applications = std::fs::read_dir(home.0.join("applications")).unwrap();
            assert_eq!(applications.count(), 2, "no temporary file is left");

            uninstall(&home).unwrap();
            assert!(!home.entry().exists());
            for (size, _) in ICONS {
                assert!(!home.icon(size).exists(), "{size}");
            }
            assert!(other_icon.exists() && other_entry.exists());
            uninstall(&home).unwrap();
        }

        #[test]
        fn the_icons_have_the_size_of_their_folder() {
            for (size, png) in ICONS {
                let width = u32::from_be_bytes(png[16..20].try_into().unwrap());
                let height = u32::from_be_bytes(png[20..24].try_into().unwrap());
                assert_eq!(size, format!("{width}x{height}"));
            }
        }
    }
}
