//! `mailto:` links (RFC 6068): parsed into a [`ComposeRequest`] and opened in a prefilled
//! compose window of its own, from the first account that can send.
//!
//! A link comes from outside and is not trusted. Only `to`, `cc`, `bcc`, `subject`, `body` and
//! `in-reply-to` are read; `attach` and `attachment` (which could pull in a local file), `from`
//! and every other header are dropped. Control characters (CR and LF above all) are stripped
//! from header values, so a value cannot smuggle in another header; an address that is not one
//! plain address (the rule of the recipient suggestions) is dropped, so it cannot add hidden
//! recipients. The compose window shows every field, and nothing is sent without the user.

use crate::state::AppState;
use hermod_engine::address_book::is_single_address;
use hermod_protocol::{AccountSummary, ComposeDraft, ComposeOpen, ComposeRequest};
use percent_encoding::percent_decode_str;
use tauri::{AppHandle, Manager};
use url::Url;

/// Links longer than this are ignored.
const MAX_LINK_LENGTH: usize = 64 * 1024;
/// At most this many links of one hand-over open a window; the rest are dropped.
const MAX_LINKS_AT_ONCE: usize = 3;

/// Reads a `mailto:` link; None for any other URL.
pub(crate) fn parse(link: &str) -> Option<ComposeRequest> {
    if link.len() > MAX_LINK_LENGTH {
        return None;
    }
    let url = Url::parse(link).ok()?;
    if url.scheme() != "mailto" {
        return None;
    }
    let mut request = ComposeRequest::default();
    add_addresses(&mut request.to, &decode(url.path()));
    // The query is split here and not by `Url::query_pairs`, which reads `+` as a space (form
    // encoding); in a `mailto:` link `+` is a plus sign.
    for field in url.query().unwrap_or_default().split('&') {
        let (name, value) = field.split_once('=').unwrap_or((field, ""));
        apply(
            &mut request,
            &decode(name).to_ascii_lowercase(),
            &decode(value),
        );
    }
    Some(request)
}

fn apply(request: &mut ComposeRequest, name: &str, value: &str) {
    match name {
        "to" => add_addresses(&mut request.to, value),
        "cc" => add_addresses(&mut request.cc, value),
        "bcc" => add_addresses(&mut request.bcc, value),
        "subject" if request.subject.is_empty() => request.subject = header_value(value),
        "body" if request.body.is_empty() => request.body = body_text(value),
        "in-reply-to" if request.in_reply_to.is_none() => request.in_reply_to = message_id(value),
        _ => {}
    }
}

fn decode(text: &str) -> String {
    percent_decode_str(text).decode_utf8_lossy().into_owned()
}

/// Appends the comma separated addresses of `value` to the list `list`; entries that are not
/// a single plain address are dropped.
fn add_addresses(list: &mut String, value: &str) {
    for address in header_value(value).split(',').map(str::trim) {
        if !is_single_address(address) {
            continue;
        }
        if !list.is_empty() {
            list.push_str(", ");
        }
        list.push_str(address);
    }
}

/// A Message-ID without its angle brackets; None unless it is one `left@right` without
/// spaces, brackets or commas.
fn message_id(value: &str) -> Option<String> {
    let value = header_value(value);
    let id = value
        .strip_prefix('<')
        .and_then(|id| id.strip_suffix('>'))
        .unwrap_or(&value);
    let plain = !id
        .chars()
        .any(|character| character.is_whitespace() || "<>,;\"\\".contains(character));
    let valid = plain
        && id
            .split_once('@')
            .is_some_and(|(left, right)| !left.is_empty() && !right.is_empty());
    valid.then(|| id.to_owned())
}

/// A header value on one line: control characters, CR and LF above all, are removed.
fn header_value(value: &str) -> String {
    value
        .chars()
        .filter(|character| !character.is_control())
        .collect::<String>()
        .trim()
        .to_owned()
}

/// A body keeps its line breaks (as LF) and drops other control characters.
fn body_text(value: &str) -> String {
    value
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .chars()
        .filter(|character| *character == '\n' || !character.is_control())
        .collect()
}

/// Opens a compose window for each `mailto:` link among `urls` (at most
/// [`MAX_LINKS_AT_ONCE`]; the number of compose windows is capped too, so a page that fires
/// links in a loop cannot flood the screen).
pub(crate) fn open(app: &AppHandle, urls: impl IntoIterator<Item = impl AsRef<str>>) {
    let requests = requests(urls);
    if requests.is_empty() {
        return;
    }
    let state = app.state::<AppState>();
    if state.engine.is_relocating() {
        crate::window::message_dialog(app, crate::compose::WHILE_MOVING)
            .title("Message not started")
            .kind(tauri_plugin_dialog::MessageDialogKind::Info)
            .show(|_| {});
        return;
    }
    let accounts = state.engine.accounts();
    for request in requests {
        let draft = compose_draft(&accounts, request);
        // A window that does not open is not worth more: the link is still in the browser.
        let _ = crate::compose::open(app, ComposeOpen::New(Box::new(draft)));
    }
}

/// The `mailto:` links among `urls`, read; the first [`MAX_LINKS_AT_ONCE`] only.
fn requests(urls: impl IntoIterator<Item = impl AsRef<str>>) -> Vec<ComposeRequest> {
    urls.into_iter()
        .filter_map(|url| parse(url.as_ref()))
        .take(MAX_LINKS_AT_ONCE)
        .collect()
}

/// The compose fields of `request`, from the first account that can send (none: the compose
/// window says so).
fn compose_draft(accounts: &[AccountSummary], request: ComposeRequest) -> ComposeDraft {
    let account = accounts
        .iter()
        .find(|account| account.sender.is_some())
        .map_or_else(String::new, |account| account.id.clone());
    ComposeDraft {
        account,
        to: request.to,
        cc: request.cc,
        bcc: request.bcc,
        subject: request.subject,
        // The link's text is a stranger's: shown as it is, never as a link of the user's.
        body_markdown: hermod_mime::literal_markdown(&request.body),
        in_reply_to: request.in_reply_to,
        ..ComposeDraft::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(link: &str) -> ComposeRequest {
        parse(link).expect("a mailto link")
    }

    fn account(id: &str, sender: Option<&str>) -> AccountSummary {
        AccountSummary {
            id: id.to_owned(),
            username: id.to_owned(),
            host: "imap.example.org".to_owned(),
            sender: sender.map(str::to_owned),
            sender_name: None,
            pop3: false,
            insecure_local_test: false,
            identities: Vec::new(),
            signatures: Vec::new(),
            signature_position: hermod_protocol::SignaturePosition::default(),
        }
    }

    /// Many links at once (a page firing them in a loop) open a few windows, not hundreds;
    /// other URLs do not count.
    #[test]
    fn a_burst_of_links_opens_a_few_windows_only() {
        let mut urls = vec!["https://example.org/".to_owned()];
        urls.extend((0..100).map(|n| format!("mailto:user{n}@example.org")));
        let opened = requests(&urls);
        assert_eq!(opened.len(), MAX_LINKS_AT_ONCE);
        assert_eq!(opened[0].to, "user0@example.org");
    }

    /// A link opens compose with its fields, from the first account that can send.
    #[test]
    fn a_link_opens_compose_from_the_first_sending_account() {
        let accounts = [
            account("news", None),
            account("work", Some("me@example.org")),
            account("home", Some("me@example.net")),
        ];
        let link = "mailto:ann@example.org?cc=bob@example.org&subject=Hi&body=Line%0Atwo\
                    &in-reply-to=%3Cq@example.org%3E";
        let draft = compose_draft(&accounts, request(link));
        assert_eq!(
            draft,
            ComposeDraft {
                account: "work".to_owned(),
                to: "ann@example.org".to_owned(),
                cc: "bob@example.org".to_owned(),
                subject: "Hi".to_owned(),
                body_markdown: "Line\ntwo".to_owned(),
                in_reply_to: Some("q@example.org".to_owned()),
                ..ComposeDraft::default()
            }
        );
        assert_eq!(compose_draft(&accounts[..1], request(link)).account, "");
    }

    /// A page's link cannot put a disguised link into the user's mail.
    #[test]
    fn the_body_is_shown_as_text_not_markdown() {
        let link = "mailto:ann@example.org?body=%5Bhttps%3A%2F%2Fbank.example%5D(https%3A%2F%2Fevil.example)";
        let draft = compose_draft(&[], request(link));
        assert_eq!(
            draft.body_markdown,
            "\\[https://bank.example](https://evil.example)"
        );
    }

    #[test]
    fn a_plain_address_is_the_recipient() {
        let parsed = request("mailto:ann@example.org");
        assert_eq!(parsed.to, "ann@example.org");
        assert_eq!(parsed.subject, "");
    }

    #[test]
    fn percent_encoded_characters_are_decoded() {
        let parsed = request(
            "mailto:j%C3%BCrgen@example.org?subject=Gr%C3%BC%C3%9Fe%20%26%20mehr&body=100%25%0D%0Asecond%20line",
        );
        assert_eq!(parsed.to, "jürgen@example.org");
        assert_eq!(parsed.subject, "Grüße & mehr");
        assert_eq!(parsed.body, "100%\nsecond line");
    }

    #[test]
    fn a_plus_stays_a_plus() {
        let parsed = request("mailto:ann+news@example.org?subject=1+1");
        assert_eq!(parsed.to, "ann+news@example.org");
        assert_eq!(parsed.subject, "1+1");
    }

    #[test]
    fn several_addresses_come_from_the_path_and_from_repeated_fields() {
        let parsed = request(
            "mailto:ann@example.org,bob@example.org?to=cy@example.org&CC=dee@example.org,eve@example.org&Bcc=fay@example.org&cc=gus@example.org",
        );
        assert_eq!(
            parsed.to,
            "ann@example.org, bob@example.org, cy@example.org"
        );
        assert_eq!(
            parsed.cc,
            "dee@example.org, eve@example.org, gus@example.org"
        );
        assert_eq!(parsed.bcc, "fay@example.org");
    }

    #[test]
    fn an_address_may_live_in_the_query_only() {
        let parsed = request("mailto:?to=ann@example.org&subject=Hi");
        assert_eq!(parsed.to, "ann@example.org");
        assert_eq!(parsed.subject, "Hi");
    }

    #[test]
    fn attachments_and_other_headers_are_dropped() {
        let parsed = request(
            "mailto:ann@example.org?attach=/etc/passwd&Attachment=%7E/.ssh/id_ed25519&from=boss@example.org&\
             x-custom=1&reply-to=evil@example.org&subject=Hi&body=text",
        );
        assert_eq!(
            parsed,
            ComposeRequest {
                to: "ann@example.org".to_owned(),
                subject: "Hi".to_owned(),
                body: "text".to_owned(),
                ..ComposeRequest::default()
            }
        );
    }

    #[test]
    fn line_breaks_cannot_inject_headers() {
        let parsed = request(
            "mailto:ann@example.org%0D%0ABcc:%20evil@example.org?subject=Hi%0D%0ABcc:%20evil@example.org\
             &cc=bob@example.org%0ABcc:%20evil@example.org&in-reply-to=%3Cid@example.org%3E%0D%0AX:%20y",
        );
        assert_eq!(parsed.subject, "HiBcc: evil@example.org");
        assert_eq!(parsed.to, "");
        assert_eq!(parsed.cc, "");
        assert_eq!(parsed.bcc, "");
        assert_eq!(parsed.in_reply_to, None);
    }

    #[test]
    fn only_single_plain_addresses_are_kept() {
        let parsed = request(
            "mailto:ann@example.org,%22Eve%22%20%3Ceve@example.org%3E?to=bob@example.org%3E,%20cy@example.org\
             &cc=dee@example.org;fay@example.org&bcc=%28x%29gus@example.org,,%20",
        );
        assert_eq!(parsed.to, "ann@example.org, cy@example.org");
        assert_eq!(parsed.cc, "");
        assert_eq!(parsed.bcc, "");
    }

    #[test]
    fn a_body_keeps_its_line_breaks_and_loses_control_characters() {
        let parsed = request("mailto:ann@example.org?body=a%0D%0Ab%0Dc%00d%07e");
        assert_eq!(parsed.body, "a\nb\ncde");
    }

    #[test]
    fn the_reply_id_loses_its_angle_brackets_and_must_be_one_id() {
        let parsed = request("mailto:ann@example.org?in-reply-to=%3Cabc%40example.org%3E");
        assert_eq!(parsed.in_reply_to.as_deref(), Some("abc@example.org"));
        for bad in ["abc", "%3Ca@b%3E%20%3Cc@d%3E", "a@b%3E", "@b"] {
            let parsed = request(&format!("mailto:ann@example.org?in-reply-to={bad}"));
            assert_eq!(parsed.in_reply_to, None, "{bad}");
        }
    }

    #[test]
    fn the_scheme_is_case_insensitive_and_others_are_refused() {
        assert!(parse("MAILTO:ann@example.org").is_some());
        assert!(parse("https://example.org/?to=ann@example.org").is_none());
        assert!(parse("not a url").is_none());
        assert!(parse(&format!("mailto:{}", "a".repeat(MAX_LINK_LENGTH))).is_none());
    }
}
