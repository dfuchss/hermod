//! Attributes for inputs that take technical text (addresses, hosts, user names, key fingerprints): the
//! browser would otherwise capitalise the first letter, "correct" the text and underline it as
//! misspelt.

use leptos::attr::custom::{CustomAttr, custom_attribute};

/// One attribute with a fixed name and value.
type Fixed = CustomAttr<&'static str, &'static str>;

/// The attribute set that switches autocapitalisation, autocorrection and spellcheck off. Spread
/// it into an input: `<input {..technical_text()} />`.
pub(crate) fn technical_text() -> (Fixed, Fixed, Fixed) {
    (
        custom_attribute("autocapitalize", "off"),
        custom_attribute("autocorrect", "off"),
        custom_attribute("spellcheck", "false"),
    )
}
