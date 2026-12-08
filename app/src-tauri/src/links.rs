//! Opening links from mail: only web addresses, and only after the user confirmed the full
//! address in a native dialog (the webview cannot skip it).

use crate::mail::CommandResult;
use tauri::{AppHandle, Url};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;

/// The longest address shown and opened; longer ones are refused.
const MAX_URL_LENGTH: usize = 2048;

/// Asks whether to open `url` in the default browser and does so; true if opened.
pub(crate) async fn open_url(app: &AppHandle, url: &str) -> CommandResult<bool> {
    let url = web_url(url)?;
    let (answer, answered) = tokio::sync::oneshot::channel();
    app.dialog()
        .message(format!("Open this address in your browser?\n\n{url}"))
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

/// `text` as an http(s) URL in its normalised form, else an error for the user.
fn web_url(text: &str) -> CommandResult<Url> {
    let refused = || format!("Hermod only opens web addresses (http, https): {text:.80}");
    if text.len() > MAX_URL_LENGTH {
        return Err(refused());
    }
    let url = Url::parse(text.trim()).map_err(|_| refused())?;
    match url.scheme() {
        "http" | "https" if url.host().is_some() => Ok(url),
        _ => Err(refused()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_web_addresses_are_opened() {
        assert_eq!(
            web_url(" https://example.org/a?b=1 ").unwrap().as_str(),
            "https://example.org/a?b=1"
        );
        assert!(web_url("http://example.org").is_ok());
        for refused in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "mailto:a@example.org",
            "tauri://localhost",
            "https://",
            "no url",
        ] {
            assert!(web_url(refused).is_err(), "{refused}");
        }
        let long = format!("https://example.org/{}", "a".repeat(MAX_URL_LENGTH));
        assert!(web_url(&long).is_err());
    }
}
