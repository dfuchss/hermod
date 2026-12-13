//! The key that names an address book or calendar across servers' spellings of its href.

/// The key of a collection's href, for comparing and keeping the user's choices: the path
/// only (an absolute `http(s)` URL loses its scheme and host), without a trailing `/`, with
/// one spelling of percent-encoding:
///
/// - `%`, white space and control characters (C0, DEL, C1) are always encoded (a key is
///   never trimmed differently from its href);
/// - `/ ? # [ ]` stay as they are written: encoded they are part of a name, plain they are
///   not;
/// - every other character is plain (`%7E` and `~` are one key, so are `caf%C3%A9` and
///   `café`); a byte that is not part of UTF-8 stays encoded;
/// - every escape is upper case, and a `%` not followed by two hex digits is a plain `%`.
///
/// A key is its own key, so stored keys compare with `==` against the key of an href.
pub fn collection_key(href: &str) -> String {
    let href = href.trim();
    let path = match href.split_once("://") {
        Some((scheme, rest))
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            rest.find('/').map_or("", |slash| &rest[slash..])
        }
        _ => href,
    };
    normalise(path).trim_end_matches('/').to_owned()
}

/// A byte of the path, and whether it was written percent-encoded.
#[derive(Clone, Copy)]
struct Byte {
    value: u8,
    encoded: bool,
}

/// Splits the path into its bytes, decoding `%XX` escapes.
fn bytes(path: &str) -> Vec<Byte> {
    let raw = path.as_bytes();
    let mut bytes = Vec::with_capacity(raw.len());
    let mut i = 0;
    while let Some(&value) = raw.get(i) {
        let escape = if value == b'%' {
            raw.get(i + 1..i + 3)
                .and_then(|hex| std::str::from_utf8(hex).ok())
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
        } else {
            None
        };
        if let Some(decoded) = escape {
            bytes.push(Byte {
                value: decoded,
                encoded: true,
            });
            i += 3;
        } else {
            bytes.push(Byte {
                value,
                encoded: false,
            });
            i += 1;
        }
    }
    bytes
}

/// The path with its percent-encoding in the key's spelling (see [`collection_key`]).
fn normalise(path: &str) -> String {
    let bytes = bytes(path);
    let mut key = String::with_capacity(path.len());
    let mut i = 0;
    while let Some(&first) = bytes.get(i) {
        let width = utf8_width(first.value);
        let character = bytes
            .get(i..i + width)
            .map(|run| run.iter().map(|byte| byte.value).collect::<Vec<u8>>())
            .and_then(|run| String::from_utf8(run).ok())
            .and_then(|text| text.chars().next());
        let Some(character) = character else {
            // Not UTF-8: the byte stays encoded.
            encode(&mut key, &[first.value]);
            i += 1;
            continue;
        };
        if character == '%' || character.is_whitespace() || character.is_control() {
            encode(&mut key, &bytes_of(character));
        } else if matches!(character, '/' | '?' | '#' | '[' | ']') && first.encoded {
            encode(&mut key, &[first.value]);
        } else {
            key.push(character);
        }
        i += width;
    }
    key
}

/// How many bytes the UTF-8 character starting with `first` has (1 for a stray byte).
fn utf8_width(first: u8) -> usize {
    match first {
        0xC2..=0xDF => 2,
        0xE0..=0xEF => 3,
        0xF0..=0xF4 => 4,
        _ => 1,
    }
}

fn bytes_of(character: char) -> Vec<u8> {
    character.to_string().into_bytes()
}

fn encode(key: &mut String, bytes: &[u8]) {
    for byte in bytes {
        key.push('%');
        key.push(hex_digit(byte >> 4));
        key.push(hex_digit(byte & 0x0F));
    }
}

fn hex_digit(nibble: u8) -> char {
    char::from_digit(u32::from(nibble), 16)
        .unwrap_or('0')
        .to_ascii_uppercase()
}

#[cfg(test)]
mod tests {
    use super::collection_key;

    #[test]
    fn spellings_of_one_href_are_one_key() {
        let key = collection_key("/remote.php/dav/calendars/ada/holidays/");
        assert_eq!(key, "/remote.php/dav/calendars/ada/holidays");
        for spelling in [
            "/remote.php/dav/calendars/ada/holidays",
            " /remote.php/dav/calendars/ada/holidays/ ",
            "https://cloud.example.org/remote.php/dav/calendars/ada/holidays/",
            "HTTP://cloud.example.org:8443/remote.php/dav/calendars/ada/holidays",
            "/remote.php/dav/calendars/%61da/holidays/",
        ] {
            assert_eq!(collection_key(spelling), key, "{spelling}");
        }
        assert_ne!(
            collection_key("/books/work/"),
            collection_key("/books/work2/")
        );
        assert_eq!(collection_key("https://cloud.example.org"), "");
    }

    #[test]
    fn escapes_have_one_spelling() {
        assert_eq!(collection_key("/books/caf%c3%a9/"), "/books/café");
        assert_eq!(collection_key("/books/caf%C3%A9"), "/books/café");
        // An encoded slash is part of the name, a plain one is not.
        assert_eq!(collection_key("/books/a%2fb/"), "/books/a%2Fb");
        assert_ne!(collection_key("/books/a%2Fb"), collection_key("/books/a/b"));
        // `%` itself, spaces and control characters stay encoded.
        assert_eq!(collection_key("/books/100%25/"), "/books/100%25");
        assert_eq!(collection_key("/books/100%/"), "/books/100%25");
        assert_eq!(collection_key("/books/%2541"), "/books/%2541");
        assert_eq!(collection_key("/books/%250A"), "/books/%250A");
        assert_eq!(collection_key("/books/a%0ab c"), "/books/a%0Ab%20c");
        assert_eq!(collection_key("/books/x%C2%A0"), "/books/x%C2%A0");
        assert_eq!(collection_key("/books/%C2%85"), "/books/%C2%85");
        // Not UTF-8: the byte stays encoded.
        assert_eq!(collection_key("/books/%ff%C3"), "/books/%FF%C3");
    }

    /// Every piece the generator below joins: escapes of every kind, partial ones, plain
    /// characters that have escapes, and characters that must stay encoded.
    const PIECES: [&str; 32] = [
        "/", "a", "%", "%2", "%25", "%2541", "%250A", "%41", "%61", "%0a", "%0A", "%7f", "%20",
        " ", "%2F", "%2f", "?", "%3F", "#", "%c3", "%A9", "%C3%A9", "é", "%C2%85", "\u{85}", "%ff",
        "%zz", "~", "%7E", "\t", "%C2%A0", "\u{a0}",
    ];

    #[test]
    fn a_key_is_its_own_key() {
        // A fixed pseudo-random walk (xorshift), so a failure is reproducible.
        let mut state: u64 = 0x2545_F491_4F6C_DD1D;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let count = u64::try_from(PIECES.len()).unwrap();
        let mut cases = vec!["/books/%2541".to_owned(), "/books/%250A".to_owned()];
        for _ in 0..5000 {
            let length = next() % 8;
            let href: String = (0..length)
                .map(|_| {
                    let pick = usize::try_from(next() % count).unwrap();
                    PIECES[pick]
                })
                .collect();
            cases.push(href);
        }
        for href in &cases {
            let key = collection_key(href);
            assert_eq!(collection_key(&key), key, "{href:?}");
            // A key with its slash back is the same collection.
            assert_eq!(collection_key(&format!("{key}/")), key, "{href:?}");
        }
    }
}
