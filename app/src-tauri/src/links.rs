//! Opening links from mail: web addresses only after the user confirmed the full address in a
//! native dialog (the webview cannot skip it), `mailto:` links only in Hermod's compose window.
//!
//! Links in HTML mail live in an iframe without any sandbox allowance (no scripts, no
//! popups, no navigation of the app), so the app cannot see a click there. Instead every
//! link's address is routed ([`route_message`]): it points at Hermod's own `hermod-link`
//! address with the real target and the link's text in its query. A click navigates the
//! iframe there, and that navigation is caught: by the navigation guard where it sees the
//! iframe's navigations (`WKWebView` on macOS, `WebKitGTK` on Linux; it denies the
//! navigation), and by the `hermod-link` protocol handler where it does not (`WebView2` on
//! Windows reports only the top frame's navigations to the guard; the handler answers
//! `204 No Content`, which ends the navigation without leaving the message). Either way the
//! target goes through [`open_url`]'s confirmation, with a warning when the text shows
//! another address than the target.

use crate::error::{CommandError, CommandResult};
use hermod_protocol::DisplayMessage;
use std::sync::OnceLock;
use tauri::http::{Request, Response, StatusCode};
use tauri::{AppHandle, Runtime, UriSchemeContext, UriSchemeResponder, Url};
use tauri_plugin_dialog::{MessageDialogButtons, MessageDialogKind};
use tauri_plugin_opener::OpenerExt;
use tokio::sync::mpsc;

/// The longest address shown and opened; longer ones are refused.
const MAX_URL_LENGTH: usize = 2048;

/// The URI scheme mail links are routed through.
pub(crate) const LINK_SCHEME: &str = "hermod-link";

/// The path of a routed link, below the scheme's origin.
const LINK_PATH: &str = "/open";

/// Where routed links go: `hermod-link://localhost/`, on Windows and Android
/// `http://hermod-link.localhost/` (`https` with `useHttpsScheme`), set by [`start`].
static ROUTE_BASE: OnceLock<Url> = OnceLock::new();

/// Clicked links on their way to [`open_link`], set by [`start`].
static CLICKED: OnceLock<mpsc::UnboundedSender<Clicked>> = OnceLock::new();

/// A link clicked in a message: its target and the text it showed.
#[derive(Debug, PartialEq, Eq)]
struct Clicked {
    target: String,
    text: String,
}

/// Starts following clicked links of `app` (in the main window, whose `useHttpsScheme` decides
/// how custom schemes are served on Windows).
pub(crate) fn start(app: &AppHandle) {
    let use_https_scheme = app
        .config()
        .app
        .windows
        .iter()
        .any(|window| window.label == "main" && window.use_https_scheme);
    let _ = ROUTE_BASE.set(route_base(use_https_scheme));
    let (sender, mut clicked) = mpsc::unbounded_channel::<Clicked>();
    if CLICKED.set(sender).is_err() {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        while let Some(link) = clicked.recv().await {
            let app = app.clone();
            // One dialog per click; a link waiting for an answer does not hold up the next.
            tauri::async_runtime::spawn(async move {
                if let Err(reason) = open_link(&app, &link.target, Some(&link.text)).await {
                    crate::window::message_dialog(&app, reason.to_string())
                        .title("Link not opened")
                        .kind(MessageDialogKind::Warning)
                        .show(|_| {});
                }
            });
        }
    });
}

fn route_base(use_https_scheme: bool) -> Url {
    let base = if cfg!(any(windows, target_os = "android")) {
        if use_https_scheme {
            "https://hermod-link.localhost/"
        } else {
            "http://hermod-link.localhost/"
        }
    } else {
        "hermod-link://localhost/"
    };
    Url::parse(base).unwrap_or_else(|_| unreachable!("a valid base URL"))
}

/// `message` with the links of its HTML routed through Hermod (see the module docs).
pub(crate) fn route_message(mut message: DisplayMessage) -> DisplayMessage {
    let base = ROUTE_BASE.get_or_init(|| route_base(false));
    message.sanitized_html = message.sanitized_html.map(|html| {
        hermod_mime::route_links(&html, |target, text| Some(routed(base, target, text)))
    });
    message
}

/// The routed address of a link to `target` showing `text`.
fn routed(base: &Url, target: &str, text: &str) -> String {
    let mut url = base.clone();
    url.set_path(LINK_PATH);
    url.query_pairs_mut()
        .append_pair("u", target)
        .append_pair("t", text);
    url.into()
}

/// Where the `hermod-link` protocol handler sees routed links: wry hands it
/// `hermod-link://localhost/` on every platform, also where the page used
/// `http://hermod-link.localhost/` (Windows, Android).
fn served_base() -> Url {
    Url::parse("hermod-link://localhost/").unwrap_or_else(|_| unreachable!("a valid base URL"))
}

/// The link a routed address stands for, as the page or the protocol handler sees it; None
/// for any other address.
fn clicked_link(url: &Url) -> Option<Clicked> {
    let below = |base: &Url| {
        url.scheme() == base.scheme()
            && url.host_str() == base.host_str()
            && url.port_or_known_default() == base.port_or_known_default()
            && url.path() == LINK_PATH
    };
    if !below(ROUTE_BASE.get_or_init(|| route_base(false))) && !below(&served_base()) {
        return None;
    }
    let value = |name: &str| {
        url.query_pairs()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.into_owned())
    };
    Some(Clicked {
        target: value("u")?,
        text: value("t").unwrap_or_default(),
    })
}

/// For the navigation guard: whether `url` is a routed mail link. It is then handed on to
/// be confirmed and opened, and the navigation itself must be denied.
pub(crate) fn intercept(url: &Url) -> bool {
    let Some(link) = clicked_link(url) else {
        return false;
    };
    if let Some(clicked) = CLICKED.get() {
        // Gone only while the app quits.
        let _ = clicked.send(link);
    }
    true
}

/// The `hermod-link` protocol: catches a routed link where the navigation guard does not see
/// the iframe navigate (see the module docs) and answers `204 No Content`, so the iframe stays
/// on the message. Only the main window and the message windows show mail.
pub(crate) fn protocol<R: Runtime>(
    context: &UriSchemeContext<'_, R>,
    request: &Request<Vec<u8>>,
    responder: UriSchemeResponder,
) {
    if shows_mail(context.webview_label())
        && let Ok(url) = Url::parse(&request.uri().to_string())
    {
        intercept(&url);
    }
    let mut response = Response::new(Vec::new());
    *response.status_mut() = StatusCode::NO_CONTENT;
    responder.respond(response);
}

/// Whether the webview `label` shows mail, whose routed links are to be followed.
fn shows_mail(label: &str) -> bool {
    label == "main" || label.starts_with(crate::message_window::LABEL_PREFIX)
}

/// Opens a link the user clicked: a web address in the default browser after a native
/// confirmation, a `mailto:` link in Hermod's own compose window (never in another mail
/// program, which might honour headers such as `attach`); true if opened.
pub(crate) async fn open_url(app: &AppHandle, url: &str) -> CommandResult<bool> {
    open_link(app, url, None).await
}

/// [`open_url`] for a link that showed `text`: the confirmation warns when the text reads as
/// a web address on another host than the target's.
async fn open_link(app: &AppHandle, url: &str, text: Option<&str>) -> CommandResult<bool> {
    match allowed_url(url)? {
        Target::Compose(link) => {
            crate::mailto::open(app, [link]);
            Ok(true)
        }
        Target::Web(url) => {
            let shown = text.and_then(|text| shown_host_differs(text, &url));
            open_web_url(app, &url, shown.as_deref()).await
        }
    }
}

/// The host the link text `text` shows if it reads as a web address (`https://bank.example`,
/// `www.bank.example/login`, `bank.example`) on another host than `target`'s (a leading
/// `www.` aside); None for any other text.
fn shown_host_differs(text: &str, target: &Url) -> Option<String> {
    let text = text
        .trim()
        .trim_end_matches(['.', ',', ';', ':', ')', '!', '?']);
    if text.is_empty() || text.contains(char::is_whitespace) {
        return None;
    }
    let has_scheme = ["http://", "https://"].iter().any(|scheme| {
        text.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    });
    let shown = if has_scheme {
        Url::parse(text).ok()?
    } else if text.contains('@') {
        // An address like `support@bank.example` is not a web address.
        return None;
    } else {
        let url = Url::parse(&format!("https://{text}")).ok()?;
        // A bare name needs a dot and a domain (no number such as `1.5`).
        match url.host() {
            Some(url::Host::Domain(domain)) if domain.contains('.') => url,
            _ => return None,
        }
    };
    let without_www = |host: &str| host.strip_prefix("www.").unwrap_or(host).to_owned();
    let shown_host = shown.host_str()?;
    (without_www(shown_host) != without_www(target.host_str()?)).then(|| shown_host.to_owned())
}

/// Asks whether to open `url` in the default browser and does so; true if opened. `shown` is
/// another host the link's text showed.
async fn open_web_url(app: &AppHandle, url: &Url, shown: Option<&str>) -> CommandResult<bool> {
    let (answer, answered) = tokio::sync::oneshot::channel();
    crate::window::message_dialog(app, confirmation(url, shown))
        .title(if shown.is_some() {
            "Link goes elsewhere"
        } else {
            "Open link"
        })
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
        app.opener().open_url(url.as_str(), None::<&str>)?;
    }
    Ok(open)
}

/// The question of the confirmation: the host on its own line (in punycode, so a look-alike
/// name shows), then the whole address as it will be opened; first a warning if the link's
/// text showed another host (`shown`).
fn confirmation(url: &Url, shown: Option<&str>) -> String {
    let host = url.host_str().unwrap_or_default();
    let question = format!("Open this address in your browser?\n\n{host}\n\n{url}");
    match shown {
        Some(shown) => format!(
            "The link shows {shown}, but it goes to {host}. It may pretend to be a site it is \
             not.\n\n{question}"
        ),
        None => question,
    }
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
    let refused = || {
        CommandError::from(format!(
            "Hermod only opens http, https and mailto addresses: {text:.80}"
        ))
    };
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
    fn links_are_followed_in_the_windows_that_show_mail() {
        assert!(shows_mail("main"));
        assert!(shows_mail("message-1"));
        assert!(!shows_mail("compose-1"));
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
        assert!(confirmation(&lookalike, None).contains("\n\nxn--"));
        // A right-to-left override in the path cannot reorder the address.
        let reordered = web("https://example.org/\u{202e}gpj.exe");
        assert!(confirmation(&reordered, None).ends_with("/%E2%80%AEgpj.exe"));
        let text = confirmation(&web("HTTPS://Example.ORG/Path"), None);
        assert_eq!(
            text,
            "Open this address in your browser?\n\nexample.org\n\nhttps://example.org/Path"
        );
    }

    #[test]
    fn a_link_text_showing_another_host_is_flagged() {
        let target = web("https://login.evil.example/bank");
        for (text, shown) in [
            ("https://bank.example/login", Some("bank.example")),
            ("www.bank.example", Some("www.bank.example")),
            ("bank.example.", Some("bank.example")),
            ("HTTP://BANK.example", Some("bank.example")),
            // The same host, with or without www.
            ("https://login.evil.example/other", None),
            ("www.login.evil.example", None),
            // No web address.
            ("Log in now", None),
            ("here", None),
            ("1.5", None),
            ("support@bank.example", None),
            ("", None),
        ] {
            assert_eq!(
                shown_host_differs(text, &target).as_deref(),
                shown,
                "{text}"
            );
        }
        // A look-alike host shows as punycode.
        assert_eq!(
            shown_host_differs("b\u{430}nk.example", &target).as_deref(),
            Some("xn--bnk-6cd.example")
        );
        let warning = confirmation(&target, Some("bank.example"));
        assert!(
            warning.starts_with("The link shows bank.example, but it goes to login.evil.example."),
            "{warning}"
        );
        assert!(warning.ends_with("\n\nlogin.evil.example\n\nhttps://login.evil.example/bank"));
    }

    #[test]
    fn mail_links_are_routed_and_only_routed_addresses_are_caught() {
        let base = route_base(false);
        let address = routed(&base, "https://a.example/?x=1&y=2", "the A&B site");
        let url = Url::parse(&address).unwrap();
        assert_eq!(url.scheme(), base.scheme());
        assert_eq!(
            clicked_link(&url),
            Some(Clicked {
                target: "https://a.example/?x=1&y=2".to_owned(),
                text: "the A&B site".to_owned(),
            })
        );
        for other in [
            "https://a.example/open?u=https://evil.example/",
            "tauri://localhost/open?u=https://evil.example/",
            "about:srcdoc",
        ] {
            assert_eq!(clicked_link(&Url::parse(other).unwrap()), None, "{other}");
        }
        // Neither the target nor the text can add a parameter of their own.
        for (target, text) in [
            ("https://good.example/?a=1&u=https://evil.example/", "x"),
            ("https://good.example/#&u=https://evil.example/", "x"),
            ("https://good.example/", "x&u=https://evil.example/&t=y"),
            ("https://good.example/", "x#&u=https://evil.example/"),
        ] {
            let link = clicked_link(&Url::parse(&routed(&base, target, text)).unwrap()).unwrap();
            assert_eq!((link.target.as_str(), link.text.as_str()), (target, text));
        }
        // The protocol handler is given the address in the scheme's own form (wry reverts
        // Windows' `http://hermod-link.localhost/`).
        let served = routed(&served_base(), "https://a.example/", "A");
        assert_eq!(
            clicked_link(&Url::parse(&served).unwrap()).map(|link| link.target),
            Some("https://a.example/".to_owned())
        );
        let elsewhere = format!("{base}other?u=https://evil.example/");
        assert_eq!(clicked_link(&Url::parse(&elsewhere).unwrap()), None);
        // A routed link carries no target the reader would not open: it is checked again.
        for refused in [
            "javascript:alert(1)",
            "data:text/html,x",
            "file:///etc/passwd",
        ] {
            let link = clicked_link(&Url::parse(&routed(&base, refused, "x")).unwrap()).unwrap();
            assert!(allowed_url(&link.target).is_err(), "{refused}");
        }
    }

    #[test]
    fn the_html_of_a_message_gets_routed_links() {
        let message =
            message_with_html(r#"<a href="https://a.example/" rel="noopener noreferrer">A</a>"#);
        let html = route_message(message).sanitized_html.unwrap();
        assert!(
            html.starts_with(
                r#"<a href="hermod-link://localhost/open?u=https%3A%2F%2Fa.example%2F&amp;t=A""#
            ) || cfg!(windows),
            "{html}"
        );
    }

    fn message_with_html(html: &str) -> DisplayMessage {
        DisplayMessage {
            id: 1,
            account: "a".to_owned(),
            mailbox: "INBOX".to_owned(),
            flags: Vec::new(),
            subject: None,
            from: None,
            to: None,
            cc: None,
            from_mailboxes: Vec::new(),
            to_mailboxes: Vec::new(),
            cc_mailboxes: Vec::new(),
            date: None,
            body_text: String::new(),
            sanitized_html: Some(html.to_owned()),
            attachments: Vec::new(),
            security: hermod_protocol::MessageSecurity::default(),
            header_protection: None,
            authentication: hermod_protocol::MessageAuthentication::default(),
            remote_images: hermod_protocol::RemoteImages::default(),
            idn_sender: None,
            download_size: None,
            own_markdown: false,
        }
    }
}
