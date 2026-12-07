use std::collections::HashSet;

use ammonia::Builder;

/// Cleans HTML for display in a sandboxed iframe.
///
/// ammonia's defaults already drop `script`/`style` (with content), `on*` handlers, `style`
/// attributes (so CSS `url()` cannot load) and `iframe`/`object`/`link`. On top of that no
/// `<img>` is kept and only `mailto:` URLs survive, so nothing http(s) can load or be followed;
/// link text stays as text.
pub(crate) fn sanitize_html(html: &str) -> String {
    Builder::default()
        .rm_tags(["img"])
        .url_schemes(HashSet::from(["mailto"]))
        .clean(html)
        .to_string()
}
