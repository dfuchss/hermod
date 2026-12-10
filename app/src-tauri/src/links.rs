//! Opening links from mail: web addresses only after the user confirmed the full address in a
//! native dialog (the webview cannot skip it), `mailto:` links only in Hermod's compose window.

use crate::mail::CommandResult;
use tauri::{AppHandle, Url};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

/// The longest address shown and opened; longer ones are refused.
const MAX_URL_LENGTH: usize = 2048;

/// Opens a link the user clicked: a web address in the default browser after a native
/// confirmation, a `mailto:` link in Hermod's own compose window (never in another mail
/// program, which might honour headers such as `attach`); true if opened.
pub(crate) async fn open_url(app: &AppHandle, url: &str) -> CommandResult<bool> {
    match allowed_url(url)? {
        Target::Compose(link) => {
            crate::mailto::open(app, [link]);
            Ok(true)
        }
        Target::Web(url) => open_web_url(app, &url).await,
    }
}

/// Asks whether to open `url` in the default browser and does so; true if opened.
async fn open_web_url(app: &AppHandle, url: &Url) -> CommandResult<bool> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(confirmation(url))
        .title("Open link")
        .kind(MessageDialogKind::Warning)
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Open".to_owned(),
            "Cancel".to_owned(),
        ))
        .show(move |open| {
            // The command may be gone already; then nothing is opened.
            let _ = answer.send(open);
        });
    let open = answered.await.unwrap_or(false);
    if open {
        app.opener()
            .open_url(url.as_str(), None::<&str>)
            .map_err(|error| error.to_string())?;
    }
    Ok(open)
}

/// The question of the confirmation: the host on its own line (in punycode, so a look-alike
/// name shows), then the whole address as it will be opened.
fn confirmation(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    format!("Open this address in your browser?\n\n{host}\n\n{url}")
}

/// Where a link goes.
#[derive(Debug, PartialEq, Eq)]
enum Target {
    /// An http(s) address, normalised (punycode host, control and non-ASCII characters
    /// percent-encoded).
    Web(Url),
    /// A `mailto:` link for the compose window.
    Compose(String),
}

/// `text` as a web address or a `mailto:` link, else an error for the user. A web address with
/// a user name or password (`https://bank.example@evil.example/`) is refused: it only serves to
/// hide the real host.
fn allowed_url(text: &str) -> CommandResult<Target> {
    let refused = || format!("Hermod only opens http, https and mailto addresses: {text:.80}");
    if text.len() > MAX_URL_LENGTH {
        return Err(refused());
    }
    let url = Url::parse(text.trim()).map_err(|_| refused())?;
    match url.scheme() {
        "http" | "https"
            if url.host().is_some()
                && url.username().is_empty()
                && url.password().is_none()
                && url.as_str().len() <= MAX_URL_LENGTH =>
        {
            Ok(Target::Web(url))
        }
        "mailto" if !url.path().is_empty() && crate::mailto::parse(url.as_str()).is_some() => {
            Ok(Target::Compose(url.into()))
        }
        _ => Err(refused()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn web(text: &str) -> Url {
        match allowed_url(text) {
            Ok(Target::Web(url)) => url,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn only_http_https_and_mailto_are_opened() {
        assert_eq!(
            web(" https://example.org/a?b=1 ").as_str(),
            "https://example.org/a?b=1"
        );
        web("http://example.org");
        for refused in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:",
            "ftp://example.org",
            "data:text/html,x",
            "blob:https://example.org/x",
            "tauri://localhost",
            "https://",
            "no url",
        ] {
            assert!(allowed_url(refused).is_err(), "{refused}");
        }
        let long = format!("https://example.org/{}", "a".repeat(MAX_URL_LENGTH));
        assert!(allowed_url(&long).is_err());
        // Short as typed, too long once the non-ASCII characters are percent-encoded.
        let grows = format!(
            "https://example.org/{}",
            "\u{e4}".repeat(MAX_URL_LENGTH / 3)
        );
        assert!(allowed_url(&grows).is_err());
    }

    #[test]
    fn mail_links_go_to_the_compose_window() {
        assert_eq!(
            allowed_url("mailto:a@example.org?subject=Hi").unwrap(),
            Target::Compose("mailto:a@example.org?subject=Hi".to_owned())
        );
        // An injected header is the mailto parser's job; the link itself is still opened.
        assert!(allowed_url("mailto:a@example.org?attach=/etc/passwd").is_ok());
    }

    #[test]
    fn the_confirmation_shows_the_real_host() {
        for hidden in [
            "https://bank.example@evil.example/",
            "https://bank.example:secret@evil.example/",
        ] {
            assert!(allowed_url(hidden).is_err(), "{hidden}");
        }
        // A Cyrillic "a" in the host shows as punycode.
        let lookalike = web("https://ex\u{430}mple.org/login");
        assert!(confirmation(&lookalike).contains("\n\nxn--"));
        // A right-to-left override in the path cannot reorder the address.
        let reordered = web("https://example.org/\u{202e}gpj.exe");
        assert!(confirmation(&reordered).ends_with("/%E2%80%AEgpj.exe"));
        let text = confirmation(&web("HTTPS://Example.ORG/Path"));
        assert_eq!(
            text,
            "Open this address in your browser?\n\nexample.org\n\nhttps://example.org/Path"
        );
    }
}
