//! Autocrypt Level 1 headers (autocrypt.org/level1.html): the `Autocrypt` header of incoming
//! mail, `Autocrypt-Gossip` inside a decrypted payload, and the value of the own header.
//!
//! Own code: no maintained crate parses Autocrypt headers; the message parsing is
//! `mail-parser`'s, base64 the `base64` crate's. Keys are never looked into here: what a
//! keydata holds is gpg's to say.

use base64::Engine as _;
use mail_parser::Message;

/// One valid `Autocrypt` (or `Autocrypt-Gossip`) header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocryptHeader {
    /// The `addr` attribute ([`canonical_address`]).
    pub address: String,
    /// `prefer-encrypt=mutual`.
    pub mutual: bool,
    /// The decoded `keydata`: a binary `OpenPGP` key.
    pub keydata: Vec<u8>,
}

/// What a message says about its sender for the Autocrypt peer state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AutocryptSighting {
    /// The single `From` address ([`canonical_address`]).
    pub sender: String,
    /// The message's `Date`, Unix seconds.
    pub date: Option<i64>,
    /// The one valid `Autocrypt` header for the sender; `None` if there is none (or several).
    pub header: Option<AutocryptHeader>,
}

/// The largest keydata accepted (a minimal key is a few KiB).
const MAX_KEYDATA: usize = 64 * 1024;

/// Parses the value of one `Autocrypt` header; `None` if it is invalid: `addr` and `keydata`
/// are required, unknown attributes are only allowed with a leading `_`.
pub fn parse_autocrypt_header(value: &str) -> Option<AutocryptHeader> {
    let mut address = None;
    let mut mutual = false;
    let mut keydata = None;
    for attribute in value.split(';') {
        let attribute = attribute.trim();
        if attribute.is_empty() {
            continue;
        }
        let (name, value) = attribute.split_once('=')?;
        match name.trim() {
            "addr" if address.is_none() => address = Some(value.to_owned()),
            "prefer-encrypt" => mutual = value.trim() == "mutual",
            "keydata" if keydata.is_none() => keydata = Some(decode_keydata(value)?),
            name if name.starts_with('_') => {}
            _ => return None,
        }
    }
    let address = address
        .and_then(|address| canonical_address(&address))
        .filter(|address| is_address(address))?;
    Some(AutocryptHeader {
        address,
        mutual,
        keydata: keydata?,
    })
}

/// `address` as Autocrypt compares and keeps it: trimmed, lowercase, its domain as IDNA
/// A-labels (`bücher.example` is `xn--bcher-kva.example`), so `From` and `addr` match however
/// either spells it. `None` without a domain or with one that is no valid IDN: such an address
/// matches nothing, not even itself.
pub fn canonical_address(address: &str) -> Option<String> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    let domain = idna::domain_to_ascii(domain).ok()?;
    Some(format!("{}@{domain}", local.to_lowercase()))
}

/// `address` with its domain as the reader must show it when that domain is not plain ASCII:
/// the IDNA A-label (`service@xn--pypal-4ve.com` for a Cyrillic `а` in `pаypal.com`), as
/// links show their host, since look-alike letters can imitate another domain. A domain that
/// is no valid IDN shows its non-ASCII characters escaped. `None` for an ASCII domain or no
/// domain at all.
pub fn ascii_domain_address(address: &str) -> Option<String> {
    let (local, domain) = address.trim().rsplit_once('@')?;
    if domain.is_ascii() {
        return None;
    }
    let domain = idna::domain_to_ascii(domain).unwrap_or_else(|_| {
        domain
            .chars()
            .map(|character| {
                if character.is_ascii() {
                    character.to_string()
                } else {
                    character.escape_unicode().to_string()
                }
            })
            .collect()
    });
    Some(format!("{local}@{domain}"))
}

fn decode_keydata(value: &str) -> Option<Vec<u8>> {
    let compact: String = value
        .chars()
        .filter(|character| !character.is_whitespace())
        .collect();
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(compact)
        .ok()?;
    (!decoded.is_empty() && decoded.len() <= MAX_KEYDATA).then_some(decoded)
}

fn is_address(address: &str) -> bool {
    address
        .rsplit_once('@')
        .is_some_and(|(local, domain)| !local.is_empty() && domain.contains('.'))
        && !address.chars().any(char::is_whitespace)
}

/// What `raw` says about its sender for Autocrypt; `None` if it must not change the peer
/// state: not exactly one `From` address, a mailing list or bulk mail, or a report
/// (`multipart/report`).
pub fn autocrypt_sighting(raw: &[u8]) -> Option<AutocryptSighting> {
    let message = crate::parse(raw)?;
    let senders = crate::from_addresses(&message);
    let [sender] = senders.as_slice() else {
        return None;
    };
    let sender = canonical_address(sender)?;
    if sender.is_empty() || is_bulk(&message) {
        return None;
    }
    let mut valid = headers_named(&message, "Autocrypt")
        .filter_map(|value| parse_autocrypt_header(&value))
        .filter(|header| header.address == sender);
    let header = match (valid.next(), valid.next()) {
        (Some(only), None) => Some(only),
        _ => None,
    };
    Some(AutocryptSighting {
        sender,
        date: message.date().map(|date| date.to_timestamp()),
        header,
    })
}

/// The `Autocrypt-Gossip` headers of a decrypted payload whose `addr` is one of `recipients`
/// (the message's `To` and `Cc`), at most one per address.
pub fn autocrypt_gossip(payload: &[u8], recipients: &[String]) -> Vec<AutocryptHeader> {
    let Some(message) = crate::parse(payload) else {
        return Vec::new();
    };
    let mut found: Vec<AutocryptHeader> = Vec::new();
    for header in headers_named(&message, "Autocrypt-Gossip")
        .filter_map(|value| parse_autocrypt_header(&value))
    {
        let recipient = recipients
            .iter()
            .any(|recipient| canonical_address(recipient).as_ref() == Some(&header.address));
        if recipient && !found.iter().any(|known| known.address == header.address) {
            found.push(header);
        }
    }
    found
}

/// The value of the own `Autocrypt` header: `addr`, `prefer-encrypt=mutual` if wanted, and the
/// base64 `keydata` in chunks, so the header folds into short lines.
pub fn autocrypt_header_value(address: &str, mutual: bool, keydata: &[u8]) -> String {
    let encoded = base64::engine::general_purpose::STANDARD.encode(keydata);
    let chunks: Vec<&str> = encoded
        .as_bytes()
        .chunks(64)
        .filter_map(|chunk| std::str::from_utf8(chunk).ok())
        .collect();
    let preference = if mutual {
        " prefer-encrypt=mutual;"
    } else {
        ""
    };
    format!(
        "addr={};{preference} keydata={}",
        address.trim().to_ascii_lowercase(),
        chunks.join(" ")
    )
}

/// Mailing-list, bulk and automatic mail (RFC 2369 `List-*`, `Precedence`, RFC 3834
/// `Auto-Submitted`) and reports.
fn is_bulk(message: &Message<'_>) -> bool {
    let headers = message.headers();
    let precedence = headers_named(message, "Precedence").any(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "bulk" | "list" | "junk"
        )
    });
    let automatic = headers_named(message, "Auto-Submitted")
        .any(|value| !value.trim().eq_ignore_ascii_case("no"));
    headers.contains("List-Id")
        || headers.contains("List-Post")
        || headers.contains("List-Unsubscribe")
        || precedence
        || automatic
        || message.root_part().is_content_type("multipart", "report")
}

/// The raw, unfolded values of the top-level header fields `name`.
fn headers_named<'m>(
    message: &'m Message<'m>,
    name: &'static str,
) -> impl Iterator<Item = String> + 'm {
    message
        .headers()
        .all(name)
        .map(|header| String::from_utf8_lossy(header.raw_value()).replace(['\r', '\n'], ""))
        .collect::<Vec<_>>()
        .into_iter()
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str = "mDMEZQ==";

    #[test]
    fn a_non_ascii_sender_domain_shows_as_its_a_label() {
        // A Cyrillic "а" in place of the Latin "a".
        let shown = ascii_domain_address("service@p\u{430}ypal.com").expect("look-alike");
        assert!(shown.starts_with("service@xn--"), "{shown}");
        assert!(shown.is_ascii(), "{shown}");
        assert_eq!(
            ascii_domain_address("Ann@b\u{fc}cher.example").as_deref(),
            Some("Ann@xn--bcher-kva.example")
        );
        assert_eq!(ascii_domain_address("ann@example.org"), None);
        assert_eq!(ascii_domain_address("no address"), None);
        // No valid IDN: escaped, never shown as it looks.
        let invalid = ascii_domain_address("a@\u{200b}x\u{2024}.example").expect("escaped");
        assert!(invalid.is_ascii(), "{invalid}");
    }

    fn message(headers: &str) -> Vec<u8> {
        format!("From: Bob <Bob@Example.org>\r\nTo: a@example.org\r\nDate: Tue, 14 Nov 2023 22:13:20 +0000\r\n{headers}\r\nbody\r\n")
            .into_bytes()
    }

    #[test]
    fn parses_valid_headers() {
        let header = parse_autocrypt_header(&format!(
            "addr=Bob@Example.org; prefer-encrypt=mutual; _x=1; keydata= {KEY}"
        ))
        .expect("valid");
        assert_eq!(header.address, "bob@example.org");
        assert!(header.mutual);
        assert_eq!(header.keydata, [0x98, 0x33, 0x04, 0x65]);
        let plain =
            parse_autocrypt_header(&format!("addr=bob@example.org; keydata={KEY}")).expect("valid");
        assert!(!plain.mutual);
    }

    #[test]
    fn refuses_invalid_headers() {
        for value in [
            format!("keydata={KEY}"),
            "addr=bob@example.org".to_owned(),
            format!("addr=bob@example.org; unknown=1; keydata={KEY}"),
            "addr=bob@example.org; keydata=!!!".to_owned(),
            format!("addr=bob; keydata={KEY}"),
            "addr=bob@example.org; keydata".to_owned(),
        ] {
            assert_eq!(parse_autocrypt_header(&value), None, "{value}");
        }
    }

    #[test]
    fn a_header_for_another_address_is_ignored() {
        let raw = message(&format!(
            "Autocrypt: addr=eve@example.org; keydata={KEY}\r\n"
        ));
        let sighting = autocrypt_sighting(&raw).expect("sighting");
        assert_eq!(sighting.sender, "bob@example.org");
        assert_eq!(sighting.header, None);
        assert_eq!(sighting.date, Some(1_700_000_000));
    }

    #[test]
    fn the_matching_header_counts_and_two_count_as_none() {
        let one = message(&format!(
            "Autocrypt: addr=bob@example.org;\r\n keydata={KEY}\r\n"
        ));
        assert!(autocrypt_sighting(&one).expect("sighting").header.is_some());
        let two = message(&format!(
            "Autocrypt: addr=bob@example.org; keydata={KEY}\r\nAutocrypt: addr=bob@example.org; keydata={KEY}\r\n"
        ));
        assert_eq!(autocrypt_sighting(&two).expect("sighting").header, None);
    }

    #[test]
    fn addresses_match_whatever_their_case_and_domain_spelling() {
        let raw = format!(
            "From: Bob <Bob@B\u{fc}cher.Example>\r\nTo: a@example.org\r\nAutocrypt: addr=bob@xn--bcher-kva.example; keydata={KEY}\r\n\r\nbody\r\n"
        );
        let sighting = autocrypt_sighting(raw.as_bytes()).expect("sighting");
        assert_eq!(sighting.sender, "bob@xn--bcher-kva.example");
        assert!(sighting.header.is_some(), "{sighting:?}");
        let unicode =
            parse_autocrypt_header(&format!("addr=BOB@B\u{fc}cher.example; keydata={KEY}"))
                .expect("valid");
        assert_eq!(unicode.address, "bob@xn--bcher-kva.example");
        let payload = format!(
            "Autocrypt-Gossip: addr=carol@xn--bcher-kva.example; keydata={KEY}\r\n\r\nhi\r\n"
        );
        let gossip = autocrypt_gossip(
            payload.as_bytes(),
            &["Carol@b\u{fc}cher.example".to_owned()],
        );
        assert_eq!(gossip.len(), 1);
    }

    #[test]
    fn a_malformed_domain_matches_nothing() {
        // Bad punycode: no canonical form, so not even the same spelling matches.
        assert_eq!(canonical_address("bob@xn--a.example"), None);
        let raw = format!(
            "From: <bob@xn--a.example>\r\nAutocrypt: addr=bob@xn--a.example; keydata={KEY}\r\n\r\nbody\r\n"
        );
        assert_eq!(autocrypt_sighting(raw.as_bytes()), None);
        assert_eq!(
            parse_autocrypt_header(&format!("addr=bob@xn--a.example; keydata={KEY}")),
            None
        );
        let payload =
            format!("Autocrypt-Gossip: addr=carol@xn--a.example; keydata={KEY}\r\n\r\nhi\r\n");
        let gossip = autocrypt_gossip(payload.as_bytes(), &["carol@xn--a.example".to_owned()]);
        assert_eq!(gossip, []);
    }

    #[test]
    fn list_and_bulk_mail_is_not_a_sighting() {
        for header in [
            "List-Id: <list.example.org>\r\n",
            "Precedence: bulk\r\n",
            "Auto-Submitted: auto-replied\r\n",
        ] {
            let raw = message(&format!(
                "{header}Autocrypt: addr=bob@example.org; keydata={KEY}\r\n"
            ));
            assert_eq!(autocrypt_sighting(&raw), None, "{header}");
        }
    }

    #[test]
    fn gossip_is_taken_for_recipients_only() {
        let payload = format!(
            "Autocrypt-Gossip: addr=carol@example.org; keydata={KEY}\r\nAutocrypt-Gossip: addr=eve@example.org; keydata={KEY}\r\nContent-Type: text/plain\r\n\r\nhi\r\n"
        );
        let gossip = autocrypt_gossip(payload.as_bytes(), &["Carol@example.org".to_owned()]);
        assert_eq!(gossip.len(), 1);
        assert_eq!(gossip[0].address, "carol@example.org");
    }

    #[test]
    fn the_own_header_round_trips_and_folds() {
        let keydata = vec![7_u8; 500];
        let value = autocrypt_header_value("Ada@Example.org", true, &keydata);
        assert!(value.starts_with("addr=ada@example.org; prefer-encrypt=mutual; keydata="));
        assert!(value.split(' ').all(|word| word.len() < 80));
        let parsed = parse_autocrypt_header(&value).expect("valid");
        assert_eq!(parsed.keydata, keydata);
    }
}
