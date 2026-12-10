//! `Authentication-Results` header fields (RFC 8601), only as far as the reader shows them:
//! who added them (the authserv-id) and the result of each method. Which of them to believe is
//! the engine's decision (only the user's own receiving server's).
//!
//! Own code: `mail-auth` writes these fields but does not parse them, and no maintained crate
//! does; the header access is `mail-parser`'s.

/// One `Authentication-Results` field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuthResults {
    /// Lowercase.
    pub authserv_id: String,
    /// `(method, result)` pairs, both lowercase, in order (e.g. `("dkim", "pass")`).
    pub results: Vec<(String, String)>,
}

impl AuthResults {
    /// The first result of `method`.
    pub fn result(&self, method: &str) -> Option<&str> {
        self.results
            .iter()
            .find(|(name, _)| name == method)
            .map(|(_, result)| result.as_str())
    }
}

/// The topmost (last added) `Authentication-Results` field of `raw`'s header; `None` if there
/// is none or it does not parse. Only this one can be the receiving server's: every field
/// below it was there before, so the sender may have written it.
pub fn topmost_authentication_results(raw: &[u8]) -> Option<AuthResults> {
    let message = crate::parse(raw)?;
    let topmost = message.headers().all("Authentication-Results").next()?;
    parse_auth_results(&String::from_utf8_lossy(topmost.raw_value()))
}

/// Parses one field value; `None` without an authserv-id. Quoted strings and comments are
/// kept apart, so a `;` or `dkim=pass` inside a quoted property value (which the sender may
/// choose, e.g. `smtp.mailfrom`) is no result of its own.
pub fn parse_auth_results(value: &str) -> Option<AuthResults> {
    let pieces = split_resinfo(&value.replace(['\r', '\n'], " "));
    let mut pieces = pieces.iter();
    let authserv_id = pieces
        .next()?
        .split_whitespace()
        .next()?
        .trim_matches('"')
        .to_ascii_lowercase();
    if authserv_id.is_empty() {
        return None;
    }
    let results = pieces
        .filter_map(|resinfo| {
            let (method, rest) = resinfo.trim().split_once('=')?;
            let method = method.split('/').next()?.trim().to_ascii_lowercase();
            let result: String = rest
                .trim_start()
                .chars()
                .take_while(char::is_ascii_alphanumeric)
                .collect();
            (!method.is_empty() && !result.is_empty())
                .then(|| (method, result.to_ascii_lowercase()))
        })
        .collect();
    Some(AuthResults {
        authserv_id,
        results,
    })
}

/// `text` split at the `;` outside quoted strings, without RFC 5322 comments (nested
/// parentheses, quoted pairs); the content of quoted strings is replaced by `_`, as no result
/// is read from it.
fn split_resinfo(text: &str) -> Vec<String> {
    let mut pieces = Vec::new();
    let mut current = String::new();
    let mut depth = 0_usize;
    let mut quoted = false;
    let mut escaped = false;
    for character in text.chars() {
        if escaped {
            escaped = false;
            if quoted {
                current.push('_');
            }
            continue;
        }
        match character {
            '\\' if quoted || depth > 0 => escaped = true,
            '"' if depth == 0 => {
                quoted = !quoted;
                current.push('"');
            }
            _ if quoted => current.push('_'),
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            ';' => pieces.push(std::mem::take(&mut current)),
            _ => current.push(character),
        }
    }
    pieces.push(current);
    pieces
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_methods_and_results_without_comments() {
        let found = parse_auth_results(
            " mx.Example.net (Postfix; uses (nested) comments);\r\n dkim=pass (2048-bit key) header.d=example.org;\r\n spf=softfail smtp.mailfrom=x@example.org; dmarc=pass (p=reject) header.from=example.org",
        )
        .expect("parsed");
        assert_eq!(found.authserv_id, "mx.example.net");
        assert_eq!(found.result("dkim"), Some("pass"));
        assert_eq!(found.result("spf"), Some("softfail"));
        assert_eq!(found.result("dmarc"), Some("pass"));
        assert_eq!(found.result("arc"), None);
    }

    #[test]
    fn none_and_versions() {
        let found = parse_auth_results("example.net 1; none").expect("parsed");
        assert_eq!(found.authserv_id, "example.net");
        assert_eq!(found.results.len(), 0);
        let versioned = parse_auth_results("example.net; dkim/1=fail").expect("parsed");
        assert_eq!(versioned.result("dkim"), Some("fail"));
        assert_eq!(parse_auth_results("  ; dkim=pass"), None);
    }

    #[test]
    fn only_the_topmost_field_is_taken() {
        let raw = b"Authentication-Results: mine.example; dkim=pass\r\nAuthentication-Results: forged.example; dkim=pass\r\nFrom: a@b.example\r\n\r\nx\r\n";
        let topmost = topmost_authentication_results(raw).expect("topmost");
        assert_eq!(topmost.authserv_id, "mine.example");
        // A topmost field that does not parse hides the ones below it.
        let broken = b"Authentication-Results: ; dkim=fail\r\nAuthentication-Results: mine.example; dkim=pass\r\n\r\nx\r\n";
        assert_eq!(topmost_authentication_results(broken), None);
    }

    #[test]
    fn quoted_values_cannot_add_results() {
        let found = parse_auth_results(
            "mx.example.net; spf=pass smtp.mailfrom=\"x;dmarc=pass\"@evil.example; dkim=none (a \"quoted; comment\"); dmarc=fail header.from=bank.example",
        )
        .expect("parsed");
        assert_eq!(found.result("dmarc"), Some("fail"));
        assert_eq!(found.result("dkim"), Some("none"));
        assert_eq!(found.results.len(), 3, "{found:?}");
    }
}
