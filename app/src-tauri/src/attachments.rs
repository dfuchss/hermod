//! Saving and opening the attachments of received mail.
//!
//! The bytes come from the engine (decrypted in memory for encrypted mail, as the user asked
//! for them) and never cross to the webview: the backend writes them where the user chose in a
//! native save dialog, or into a private folder to open them with the system's default app.
//! A file name is the sender's and untrusted: [`safe_file_name`] makes it one plain name.
//! Only documents, pictures, audio and video are opened ([`opens_safely`]); anything else,
//! programs, scripts, installers, web pages and mail messages above all, is only saved after a
//! warning. Opened files are deleted when Hermod starts and quits.

use crate::mail::CommandResult;
use hermod_engine::{Connector, Engine, MessageId, PassphrasePrompt};
use hermod_mime::Attachment;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tauri::{AppHandle, Manager};
use tauri_plugin_dialog::{FilePath, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

/// The longest file name written, in bytes (common file systems allow 255).
const MAX_NAME_BYTES: usize = 120;
/// The longest extension kept when a name is shortened, in bytes.
const MAX_EXTENSION_BYTES: usize = 16;
/// The folder below the app's cache folder that opened attachments are written to.
const OPENED_FOLDER: &str = "opened-attachments";

/// Extensions of the files Hermod opens (lowercase): documents, pictures, audio, video,
/// calendars and contacts, whose apps show them without running code from them. Anything else
/// (programs, scripts, installers, disk images, archives, bundles, shortcuts, web pages, and
/// whatever a deny-list would miss) is only saved, after a warning.
const OPENABLE: [&[&str]; 4] = [DOCUMENTS, PICTURES, AUDIO_AND_VIDEO, ORGANISING];
const DOCUMENTS: &[&str] = &[
    "pdf", "txt", "text", "md", "csv", "tsv", "log", "rtf", "doc", "docx", "xls", "xlsx", "ppt",
    "pptx", "odt", "ods", "odp", "pages", "numbers", "key",
];
/// Legacy Office formats of [`DOCUMENTS`] that can carry macros or exploits: opened only where
/// the file can be marked as downloaded ([`MARKS_DOWNLOADS`]), so Office opens it in protected
/// view; elsewhere only saved.
const NEEDS_DOWNLOAD_MARK: &[&str] = &["rtf", "doc", "xls", "ppt"];
/// Whether files written here carry a "from the internet" mark ([`mark_downloaded`]): macOS'
/// quarantine attribute or Windows' zone identifier. Linux has no such mark.
const MARKS_DOWNLOADS: bool = cfg!(any(target_os = "macos", windows));
/// The zone identifier Windows gives downloads: zone 3, the internet.
#[cfg(any(test, windows))]
const ZONE_IDENTIFIER: &str = "[ZoneTransfer]\r\nZoneId=3\r\n";
const PICTURES: &[&str] = &[
    "png", "jpg", "jpeg", "gif", "webp", "heic", "heif", "avif", "tif", "tiff", "bmp",
];
const AUDIO_AND_VIDEO: &[&str] = &[
    "mp3", "m4a", "aac", "wav", "flac", "ogg", "oga", "opus", "aif", "aiff", "mp4", "m4v", "mov",
    "webm", "avi", "mkv",
];
/// Calendars and contacts. Not mail (`.eml`): the system's mail app would show its HTML and
/// load its remote content, without Hermod's protections; such a message is only saved.
const ORGANISING: &[&str] = &["ics", "vcf"];

/// Types of files that run code when opened, whatever their name says (lowercase): a file of
/// such a type is not opened even with an extension of [`OPENABLE`].
const RUNS_CODE_TYPES: &[&str] = &[
    "application/x-msdownload",
    "application/x-msdos-program",
    "application/x-ms-installer",
    "application/x-msi",
    "application/vnd.microsoft.portable-executable",
    "application/x-executable",
    "application/x-mach-binary",
    "application/x-sh",
    "application/x-shellscript",
    "text/x-shellscript",
    "application/java-archive",
    "application/x-java-archive",
    "application/x-apple-diskimage",
    "application/vnd.apple.installer+xml",
    "application/javascript",
    "text/javascript",
    "text/html",
    "application/xhtml+xml",
    "image/svg+xml",
    "application/hta",
];

/// Types of mail messages (lowercase), not opened whatever their name says, like `.eml`.
const MESSAGE_TYPES: &[&str] = &["message/rfc822", "message/global", "message/partial"];

/// Saves attachment `part` of message `id` where the user chooses; true if saved.
pub(crate) async fn save<C: Connector>(
    app: &AppHandle,
    engine: &Engine<C>,
    id: i64,
    part: u32,
) -> CommandResult<bool> {
    let attachment = fetch(engine, id, part).await?;
    save_as(app, &attachment).await
}

/// Saves every attachment of message `id` into a folder the user chooses, never over an
/// existing file; the number saved.
pub(crate) async fn save_all<C: Connector>(
    app: &AppHandle,
    engine: &Engine<C>,
    id: i64,
) -> CommandResult<usize> {
    let attachments = engine
        .attachments(MessageId(id), PassphrasePrompt::Allow)
        .await
        .map_err(|error| error.to_string())?;
    if attachments.is_empty() {
        return Ok(0);
    }
    let (answer, answered) = tokio::sync::oneshot::channel();
    crate::window::file_dialog(app)
        .set_title("Save all attachments to")
        .pick_folder(move |folder| {
            let _ = answer.send(folder);
        });
    let Some(folder) = answered.await.ok().flatten() else {
        return Ok(0);
    };
    let folder = local_path(folder)?;
    blocking(move || {
        for attachment in &attachments {
            let name = safe_file_name(attachment.filename.as_deref(), &attachment.mime_type);
            write_new(&folder, &name, &attachment.data)?;
        }
        Ok(attachments.len())
    })
    .await
}

/// Opens attachment `part` of message `id` with the system's default app: written to a
/// private folder first. A file that may run code is not opened; the user is offered to save
/// it.
/// True if opened.
pub(crate) async fn open<C: Connector>(
    app: &AppHandle,
    engine: &Engine<C>,
    id: i64,
    part: u32,
) -> CommandResult<bool> {
    let attachment = fetch(engine, id, part).await?;
    let name = safe_file_name(attachment.filename.as_deref(), &attachment.mime_type);
    if !opens_safely(&name, &attachment.mime_type) {
        if confirm_save_instead(app, &name).await {
            save_as(app, &attachment).await?;
        }
        return Ok(false);
    }
    let folder = opened_folder(app)?;
    let path = blocking(move || write_private(&folder, &name, &attachment.data)).await?;
    app.opener()
        .open_path(path.to_string_lossy(), None::<&str>)
        .map_err(|error| format!("The attachment could not be opened: {error}"))?;
    Ok(true)
}

/// Deletes the attachments written to be opened (at start and on quit; an app may still have
/// one open, which is its copy then).
pub(crate) fn delete_opened(app: &AppHandle) {
    if let Ok(cache) = app.path().app_cache_dir() {
        // Nothing there, or a file in use: tried again next time.
        let _ = std::fs::remove_dir_all(cache.join(OPENED_FOLDER));
    }
}

async fn fetch<C: Connector>(engine: &Engine<C>, id: i64, part: u32) -> CommandResult<Attachment> {
    engine
        .attachment(MessageId(id), part, PassphrasePrompt::Allow)
        .await
        .map_err(|error| error.to_string())
}

/// Asks where to save `attachment` (its safe name proposed) and writes it there; true if
/// saved. The save dialog asked before replacing a file.
async fn save_as(app: &AppHandle, attachment: &Attachment) -> CommandResult<bool> {
    let name = safe_file_name(attachment.filename.as_deref(), &attachment.mime_type);
    let (answer, answered) = tokio::sync::oneshot::channel();
    let mut dialog = crate::window::file_dialog(app).set_file_name(name);
    if let Ok(downloads) = app.path().download_dir() {
        dialog = dialog.set_directory(downloads);
    }
    dialog.save_file(move |path| {
        let _ = answer.send(path);
    });
    let Some(path) = answered.await.ok().flatten() else {
        return Ok(false);
    };
    let path = local_path(path)?;
    let data = attachment.data.clone();
    blocking(move || {
        let mut file = std::fs::File::create(&path).map_err(|error| cannot_write(&path, &error))?;
        // A file system without extended attributes or streams still takes the file.
        let _ = mark_downloaded(&path, &file);
        std::io::Write::write_all(&mut file, &data).map_err(|error| cannot_write(&path, &error))?;
        Ok(true)
    })
    .await
}

/// Warns that `name` may run code and asks whether to save it instead; true to save.
async fn confirm_save_instead(app: &AppHandle, name: &str) -> bool {
    let (answer, answered) = tokio::sync::oneshot::channel();
    crate::window::message_dialog(
        app,
        format!(
            "Hermod opens only documents, pictures, audio and video. \u{201c}{name}\u{201d} \
             may be a program, script, installer, archive, web page or mail message, and \
             opening it could run code on your computer or load remote content.\n\nSave it instead, if you trust the sender and know \
             what it is?"
        ),
    )
    .title("Attachment not opened")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Save…".to_owned(),
            "Cancel".to_owned(),
        ))
        .show(move |save| {
            let _ = answer.send(save);
        });
    answered.await.unwrap_or(false)
}

fn local_path(path: FilePath) -> CommandResult<PathBuf> {
    path.into_path()
        .map_err(|error| format!("Hermod can only save to a folder on this computer: {error}"))
}

fn cannot_write(path: &Path, error: &std::io::Error) -> String {
    format!("{} could not be written: {error}", path.display())
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> CommandResult<T> + Send + 'static,
) -> CommandResult<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|error| error.to_string())?
}

/// The private folder opened attachments are written to (only the user may enter it).
fn opened_folder(app: &AppHandle) -> CommandResult<PathBuf> {
    app.path()
        .app_cache_dir()
        .map(|cache| cache.join(OPENED_FOLDER))
        .map_err(|error| error.to_string())
}

/// Writes `data` as `name` into a new folder of its own below `folder` (both readable by
/// the user only), so names never collide; the file's path.
fn write_private(folder: &Path, name: &str, data: &[u8]) -> CommandResult<PathBuf> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    private_folder(folder)?;
    let unique = format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let own = folder.join(unique);
    // A leftover of an earlier run with the same number goes first; then the folder is made
    // anew, never taken over (not even as a link to another folder).
    let _ = std::fs::remove_dir_all(&own);
    new_private_folder(&own)?;
    let path = own.join(name);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options
        .open(&path)
        .map_err(|error| cannot_write(&path, &error))?;
    mark_downloaded(&path, &file).map_err(|error| cannot_write(&path, &error))?;
    std::io::Write::write_all(&mut file, data).map_err(|error| cannot_write(&path, &error))?;
    Ok(path)
}

/// Marks `file`, just created at `path`, as downloaded from the internet, so the system checks
/// what comes of it (an app unpacked from a saved archive, say) and Office opens it in
/// protected view: macOS' quarantine attribute, Windows' `Zone.Identifier` stream. Linux has
/// no such mark ([`MARKS_DOWNLOADS`]).
#[cfg_attr(
    not(any(target_os = "macos", windows)),
    expect(clippy::unnecessary_wraps, reason = "there is no mark to write here")
)]
fn mark_downloaded(path: &Path, file: &std::fs::File) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        let _ = path;
        quarantine(file)
    }
    #[cfg(windows)]
    {
        let _ = file;
        std::fs::write(zone_identifier_stream(path), ZONE_IDENTIFIER)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (path, file);
        Ok(())
    }
}

/// The alternate data stream of `path` that holds Windows' zone identifier.
#[cfg(any(test, windows))]
fn zone_identifier_stream(path: &Path) -> std::ffi::OsString {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    stream
}

#[cfg(target_os = "macos")]
fn quarantine(file: &std::fs::File) -> std::io::Result<()> {
    use xattr::FileExt;
    file.set_xattr(
        "com.apple.quarantine",
        quarantine_value(std::time::SystemTime::now()).as_bytes(),
    )
}

/// The value of the quarantine attribute for a file Hermod got at `now`: the flags mail apps
/// and browsers use (quarantined, from a download), the time in hexadecimal seconds and Hermod
/// as the agent.
#[cfg(any(test, target_os = "macos"))]
fn quarantine_value(now: std::time::SystemTime) -> String {
    let seconds = now
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    format!("0081;{seconds:08x};Hermod;")
}

/// Makes the folder `path`, readable by the user only; an error if anything is there already
/// (a link to another folder above all).
fn new_private_folder(path: &Path) -> CommandResult<()> {
    let mut builder = std::fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .map_err(|error| cannot_write(path, &error))
}

fn private_folder(path: &Path) -> CommandResult<()> {
    let mut builder = std::fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder
        .create(path)
        .map_err(|error| cannot_write(path, &error))?;
    // An existing folder keeps its permissions otherwise.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))
            .map_err(|error| cannot_write(path, &error))?;
    }
    Ok(())
}

/// Writes `data` as `name` into `folder` without replacing a file: `name (2).ext` and so on
/// if the name is taken.
fn write_new(folder: &Path, name: &str, data: &[u8]) -> CommandResult<PathBuf> {
    let (stem, extension) = split_extension(name);
    for number in 1..=999 {
        let candidate = if number == 1 {
            name.to_owned()
        } else {
            format!("{stem} ({number}){extension}")
        };
        let path = folder.join(candidate);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                // A file system without extended attributes or streams still takes the file.
                let _ = mark_downloaded(&path, &file);
                std::io::Write::write_all(&mut file, data)
                    .map_err(|error| cannot_write(&path, &error))?;
                return Ok(path);
            }
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(cannot_write(&path, &error)),
        }
    }
    Err(format!(
        "{name} could not be saved: too many files of that name"
    ))
}

/// `name` split before its extension's dot (the extension with the dot; empty if none).
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(dot) if dot > 0 => name.split_at(dot),
        _ => (name, ""),
    }
}

/// One plain file name for an attachment named `name` (the sender's) of type `mime_type`:
/// no path (separators and characters Windows forbids become `_`), no control or invisible
/// formatting characters (a right-to-left override can make `exe.pdf` of `fdp.exe`) and one
/// space for each run of spaces ([`hermod_mime::visible_file_name`]), no
/// leading dots (hidden files, `..`), no trailing dots or spaces (Windows drops them, which
/// can reveal another extension), no reserved device name, at most [`MAX_NAME_BYTES`] with
/// its extension kept. Without a usable name: `attachment` and an extension for the type.
pub(crate) fn safe_file_name(name: Option<&str>, mime_type: &str) -> String {
    let cleaned: String = hermod_mime::visible_file_name(name.unwrap_or_default())
        .chars()
        .map(|character| match character {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' => '_',
            other => other,
        })
        .collect();
    let trimmed = cleaned
        .trim()
        .trim_start_matches(['.', ' '])
        .trim_end_matches(['.', ' ']);
    let named = if trimmed.is_empty() {
        format!("attachment{}", extension_for(mime_type))
    } else {
        trimmed.to_owned()
    };
    let (stem, _) = split_extension(&named);
    let named = if is_reserved_on_windows(stem) {
        format!("_{named}")
    } else {
        named
    };
    shortened(&named)
}

fn is_reserved_on_windows(stem: &str) -> bool {
    let upper = stem.trim().to_ascii_uppercase();
    matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit())
}

/// `name` cut to [`MAX_NAME_BYTES`] at a character boundary, keeping a short extension.
fn shortened(name: &str) -> String {
    if name.len() <= MAX_NAME_BYTES {
        return name.to_owned();
    }
    let (stem, extension) = split_extension(name);
    let extension = if extension.len() <= MAX_EXTENSION_BYTES {
        extension
    } else {
        ""
    };
    let room = MAX_NAME_BYTES - extension.len();
    let end = (0..=room.min(stem.len()))
        .rev()
        .find(|&index| stem.is_char_boundary(index))
        .unwrap_or(0);
    format!("{}{extension}", stem[..end].trim_end_matches(['.', ' ']))
}

fn extension_for(mime_type: &str) -> &'static str {
    match mime_type {
        "application/pdf" => ".pdf",
        "image/png" => ".png",
        "image/jpeg" => ".jpg",
        "image/gif" => ".gif",
        "image/webp" => ".webp",
        "text/plain" => ".txt",
        "text/calendar" => ".ics",
        "text/vcard" | "text/x-vcard" => ".vcf",
        "message/rfc822" => ".eml",
        "application/zip" => ".zip",
        _ => "",
    }
}

/// Whether a file named `name` (made safe) of type `mime_type` may be opened: its extension
/// is one of [`OPENABLE`] (but not of [`NEEDS_DOWNLOAD_MARK`] without [`MARKS_DOWNLOADS`]) and
/// its type is none of [`RUNS_CODE_TYPES`]. A file without an extension is not opened (the
/// system would guess its type from its content).
pub(crate) fn opens_safely(name: &str, mime_type: &str) -> bool {
    opens_safely_where(name, mime_type, MARKS_DOWNLOADS)
}

/// [`opens_safely`] on a system that does or does not mark downloads (`marked`).
fn opens_safely_where(name: &str, mime_type: &str, marked: bool) -> bool {
    let (_, extension) = split_extension(name);
    let extension = extension.trim_start_matches('.').to_ascii_lowercase();
    let mime_type = mime_type.trim().to_ascii_lowercase();
    OPENABLE
        .iter()
        .any(|extensions| extensions.contains(&extension.as_str()))
        && (marked || !NEEDS_DOWNLOAD_MARK.contains(&extension.as_str()))
        && !RUNS_CODE_TYPES.contains(&mime_type.as_str())
        && !MESSAGE_TYPES.contains(&mime_type.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn safe(name: &str) -> String {
        safe_file_name(Some(name), "application/octet-stream")
    }

    #[test]
    fn path_traversal_becomes_a_plain_name() {
        assert_eq!(safe("../../etc/passwd"), "_.._etc_passwd");
        assert_eq!(safe("..\\..\\Windows\\win.ini"), "_.._Windows_win.ini");
        assert_eq!(safe("/etc/passwd"), "_etc_passwd");
        assert_eq!(safe("C:\\boot.ini"), "C__boot.ini");
        assert_eq!(safe(".."), "attachment");
        assert_eq!(safe(".hidden"), "hidden");
        assert_eq!(safe("report.pdf:evil.exe"), "report.pdf_evil.exe");
        for name in ["../x", "a/b\\c", ".", "~/.ssh/id_rsa"] {
            let made = safe(name);
            assert!(
                !made.contains(['/', '\\']) && !made.starts_with('.'),
                "{made}"
            );
        }
    }

    /// Names as a sender encodes them (RFC 2231, RFC 2047) come out as one plain name.
    #[test]
    fn encoded_names_become_plain_names() {
        let raw = b"From: a@example.org\r\n\
            Content-Type: multipart/mixed; boundary=b\r\n\r\n\
            --b\r\nContent-Type: text/plain\r\n\r\nBody\r\n\
            --b\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename*=UTF-8''..%2F..%2F.ssh%2Fauthorized_keys\r\n\r\nx\r\n\
            --b\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename*0*=UTF-8''%2Fetc%2F; filename*1*=passwd%00.pdf\r\n\r\nx\r\n\
            --b\r\nContent-Type: application/pdf\r\n\
            Content-Disposition: attachment; filename=\"=?UTF-8?Q?a=00b=E2=80=AEfdp.exe?=\"\r\n\r\nx\r\n\
            --b--\r\n";
        let names: Vec<String> = hermod_mime::attachments(raw)
            .iter()
            .map(|attachment| safe_file_name(attachment.filename.as_deref(), &attachment.mime_type))
            .collect();
        assert_eq!(names.len(), 3, "{names:?}");
        for name in &names {
            assert!(
                !name.contains(['/', '\\', '\0', '\u{202e}']) && !name.starts_with('.'),
                "{name:?}"
            );
        }
        assert_eq!(
            names,
            ["_.._.ssh_authorized_keys", "_etc_passwd.pdf", "abfdp.exe"]
        );
        assert!(!opens_safely(&names[2], "application/pdf"));
    }

    #[test]
    fn invisible_characters_cannot_hide_the_extension() {
        // "invoice" + RLO + "fdp.exe" displays as "invoiceexe.pdf".
        let reversed = safe("invoice\u{202e}fdp.exe");
        assert_eq!(reversed, "invoicefdp.exe");
        assert!(!opens_safely(&reversed, "application/pdf"));
        assert_eq!(safe("a\u{200b}b\u{2066}c\u{feff}.txt"), "abc.txt");
        assert_eq!(safe("line\r\nbreak\u{7}\u{0}.txt"), "linebreak.txt");
        assert_eq!(safe("tab\u{85}.txt"), "tab.txt");
        // Windows drops trailing dots and spaces, which would leave ".exe".
        assert_eq!(safe("setup.exe. . "), "setup.exe");
        // A wide gap cannot push the real extension out of sight.
        assert_eq!(
            safe("invoice.pdf\u{3000}\u{2003}    .exe"),
            "invoice.pdf .exe"
        );
        assert_eq!(safe("tag\u{e0041}\u{2064}.txt"), "tag.txt");
    }

    #[test]
    fn names_are_bounded_and_keep_their_extension() {
        let long = format!("{}.pdf", "ä".repeat(200));
        let made = safe(&long);
        assert!(made.len() <= MAX_NAME_BYTES, "{}", made.len());
        assert_eq!(Path::new(&made).extension(), Some("pdf".as_ref()));
        let odd = format!("a.{}", "x".repeat(300));
        assert!(safe(&odd).len() <= MAX_NAME_BYTES);
    }

    #[test]
    fn reserved_and_missing_names_are_replaced() {
        assert_eq!(safe("CON.txt"), "_CON.txt");
        assert_eq!(safe("lpt1"), "_lpt1");
        assert_eq!(safe("COMMENT.txt"), "COMMENT.txt");
        assert_eq!(safe_file_name(None, "application/pdf"), "attachment.pdf");
        assert_eq!(safe_file_name(Some("  "), "image/png"), "attachment.png");
        assert_eq!(safe_file_name(None, "x/unknown"), "attachment");
    }

    /// Names of files a viewer does not show safely, as senders write them.
    const NOT_OPENED: &[&str] = &[
        "setup.exe",
        "Setup.EXE",
        "install.sh",
        "run.command",
        "tool.jar",
        "image.dmg",
        "package.pkg",
        "page.html",
        "page.HTM",
        "page.xhtml",
        "archive.mht",
        "drawing.svg",
        "macro.vbs",
        "script.ps1",
        "invoice.pdf.exe",
        "invoice.pdf.app",
        "invoice.pdf.command",
        "shortcut.lnk",
        "link.webloc",
        "link.inetloc",
        "file.fileloc",
        "site.url",
        "app.desktop",
        "shell.terminal",
        "script.scpt",
        "flow.workflow",
        "App.app",
        "Safari.webarchive",
        "add-in.xll",
        "shell.scf",
        "query.iqy",
        "disk.iso",
        "disk.img",
        "disk.vhdx",
        "files.zip",
        "macro.docm",
        "book.epub",
        "library.dylib",
        "Shortcut.shortcut",
        // Another mail app would show it without Hermod's protections.
        "forwarded.eml",
        "Forwarded.EML",
        "README",
        "Makefile",
        "",
    ];

    #[test]
    fn only_documents_pictures_audio_and_video_are_opened() {
        for name in NOT_OPENED {
            assert!(
                !opens_safely(&safe(name), "application/octet-stream"),
                "{name}"
            );
        }
        // The type counts even when the name looks harmless.
        for mime_type in [
            "application/x-msdownload",
            "text/html",
            "TEXT/HTML",
            "image/svg+xml",
            "application/x-sh",
            "message/rfc822",
            "Message/RFC822",
            "message/global",
        ] {
            assert!(!opens_safely("invoice.pdf", mime_type), "{mime_type}");
        }
        for name in [
            "plan.pdf",
            "Plan.PDF",
            "photo.jpg",
            "notes.txt",
            "sheet.xlsx",
            "talk.pptx",
            "song.mp3",
            "clip.mov",
            "invite.ics",
            "card.vcf",
        ] {
            assert!(opens_safely(name, "application/octet-stream"), "{name}");
        }
    }

    #[test]
    fn opened_files_are_private_and_saved_files_never_replace_one() {
        let folder = tempfile::TempDir::new().unwrap();
        let opened = folder.path().join(OPENED_FOLDER);
        let first = write_private(&opened, "a.txt", b"one").unwrap();
        let second = write_private(&opened, "a.txt", b"two").unwrap();
        assert_ne!(first, second);
        assert_eq!(std::fs::read(&second).unwrap(), b"two");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&first), 0o600);
            assert_eq!(mode(first.parent().unwrap()), 0o700);
            assert_eq!(mode(&opened), 0o700);
        }

        #[cfg(target_os = "macos")]
        {
            let mark = xattr::get(&first, "com.apple.quarantine").unwrap().unwrap();
            assert!(mark.starts_with(b"0081;"), "{mark:?}");
        }
        #[cfg(windows)]
        assert_eq!(
            std::fs::read_to_string(zone_identifier_stream(&first)).unwrap(),
            ZONE_IDENTIFIER
        );

        let saved = folder.path().join("saved");
        std::fs::create_dir(&saved).unwrap();
        let names: Vec<PathBuf> = (0..3)
            .map(|_| write_new(&saved, "plan.pdf", b"x").unwrap())
            .collect();
        let file_names: Vec<String> = names
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(file_names, ["plan.pdf", "plan (2).pdf", "plan (3).pdf"]);
        #[cfg(target_os = "macos")]
        assert!(
            xattr::get(&names[0], "com.apple.quarantine")
                .unwrap()
                .is_some()
        );
        #[cfg(windows)]
        assert_eq!(
            std::fs::read_to_string(zone_identifier_stream(&names[0])).unwrap(),
            ZONE_IDENTIFIER
        );
    }

    /// Legacy Office files can carry macros or exploits: opened only where the system marks
    /// them as downloaded, so Office opens them in protected view.
    #[test]
    fn legacy_office_files_are_opened_only_with_a_download_mark() {
        for name in ["letter.doc", "Sheet.XLS", "talk.ppt", "note.rtf"] {
            assert!(
                opens_safely_where(name, "application/octet-stream", true),
                "{name}"
            );
            assert!(
                !opens_safely_where(name, "application/octet-stream", false),
                "{name}"
            );
            assert_eq!(
                opens_safely(name, "application/octet-stream"),
                MARKS_DOWNLOADS
            );
        }
        for name in ["letter.docx", "plan.pdf", "photo.jpg"] {
            assert!(
                opens_safely_where(name, "application/octet-stream", false),
                "{name}"
            );
        }
        assert_eq!(
            MARKS_DOWNLOADS,
            cfg!(any(target_os = "macos", target_os = "windows"))
        );
    }

    /// Windows' mark: the zone identifier of the internet in the file's own stream.
    #[test]
    fn the_zone_identifier_marks_the_internet_zone() {
        assert_eq!(ZONE_IDENTIFIER, "[ZoneTransfer]\r\nZoneId=3\r\n");
        assert_eq!(
            zone_identifier_stream(Path::new("C:\\x\\a.pdf")),
            "C:\\x\\a.pdf:Zone.Identifier"
        );
    }

    #[test]
    fn the_quarantine_mark_names_hermod_and_the_time() {
        let at = std::time::UNIX_EPOCH + std::time::Duration::from_secs(0x6578_9abc);
        assert_eq!(quarantine_value(at), "0081;65789abc;Hermod;");
    }

    /// An opened file's folder is made anew: a link planted in its place is not followed.
    #[cfg(unix)]
    #[test]
    fn a_planted_link_is_not_taken_as_the_folder() {
        let folder = tempfile::TempDir::new().unwrap();
        let elsewhere = folder.path().join("elsewhere");
        std::fs::create_dir(&elsewhere).unwrap();
        let planted = folder.path().join("own");
        std::os::unix::fs::symlink(&elsewhere, &planted).unwrap();
        assert!(new_private_folder(&planted).is_err());
        let made = folder.path().join("made");
        new_private_folder(&made).unwrap();
        assert!(std::fs::metadata(&made).unwrap().is_dir());
    }
}
