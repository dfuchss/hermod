//! The key that names an address book or calendar across servers' spellings of its href.

use libdav::encoding::normalise_percent_encoded;
use std::borrow::Cow;

/// The key of a collection's href, for comparing and keeping the user's choices: the path
/// only (an absolute URL loses its scheme and host), percent-encoding normalised (`%7E` and
/// `~` are one key, so are `%2f` and `%2F`), without a trailing `/`. Servers write the same
/// collection's href in all these ways.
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
    let normalised =
        normalise_percent_encoded(path).map_or_else(|_| path.to_owned(), Cow::into_owned);
    normalised.trim_end_matches('/').to_owned()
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
        assert_eq!(
            collection_key("/books/caf%c3%a9/"),
            collection_key("/books/caf%C3%A9")
        );
        assert_ne!(
            collection_key("/books/work/"),
            collection_key("/books/work2/")
        );
        // Not percent-encoded right: compared as written.
        assert_eq!(collection_key("/books/100%/"), "/books/100%");
        assert_eq!(collection_key("https://cloud.example.org"), "");
    }
}
