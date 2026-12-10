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

/// The `Authentication-Results` fields of `raw`'s header, topmost (added last) first.
pub fn authentication_results(raw: &[u8]) -> Vec<AuthResults> {
    let Some(message) = crate::parse(raw) else {
        return Vec::new();
    };
    message
        .headers()
        .all("Authentication-Results")
        .filter_map(|header| parse_auth_results(&String::from_utf8_lossy(header.raw_value())))
        .collect()
}

/// Parses one field value; `None` without an authserv-id.
pub fn parse_auth_results(value: &str) -> Option<AuthResults> {
    let text = without_comments(&value.replace(['\r', '\n'], " "));
    let mut pieces = text.split(';');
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

/// `text` without RFC 5322 comments (nested parentheses, quoted pairs).
fn without_comments(text: &str) -> String {
    let mut kept = String::with_capacity(text.len());
    let mut depth = 0_usize;
    let mut escaped = false;
    for character in text.chars() {
        if escaped {
            escaped = false;
            if depth == 0 {
                kept.push(character);
            }
            continue;
        }
        match character {
            '\\' => escaped = true,
            '(' => depth += 1,
            ')' if depth > 0 => depth -= 1,
            _ if depth == 0 => kept.push(character),
            _ => {}
        }
    }
    kept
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
    fn every_field_is_listed_topmost_first() {
        let raw = b"Authentication-Results: mine.example; dkim=pass\r\nAuthentication-Results: forged.example; dkim=pass\r\nFrom: a@b.example\r\n\r\nx\r\n";
        let all = authentication_results(raw);
        let ids: Vec<&str> = all.iter().map(|found| found.authserv_id.as_str()).collect();
        assert_eq!(ids, ["mine.example", "forged.example"]);
    }
}
