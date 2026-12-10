//! What Hermod reads from a vCard (RFC 6350, also 3.0 and 2.1) with `calcard`: the name to
//! show, the email addresses and the UID.

use crate::address_book::is_single_address;
use calcard::vcard::{VCard, VCardEntry, VCardProperty, VCardValue};
use hermod_store::ContactFields;

/// The searchable fields of the vCard; None if `text` is no vCard.
pub(crate) fn fields(text: &str) -> Option<ContactFields> {
    let card = VCard::parse(text).ok()?;
    let emails = card
        .properties(&VCardProperty::Email)
        .filter_map(first_text)
        .map(|email| email.trim().trim_start_matches("mailto:").to_owned())
        .filter(|email| email.contains('@') && is_single_address(email))
        .collect();
    Some(ContactFields {
        display_name: display_name(&card),
        emails,
    })
}

/// The vCard's UID; None if it has none or `text` is no vCard.
pub(crate) fn uid(text: &str) -> Option<String> {
    let card = VCard::parse(text).ok()?;
    card.uid()
        .map(str::trim)
        .filter(|uid| !uid.is_empty())
        .map(str::to_owned)
}

/// FN; else the given and family names from N; else the organisation.
fn display_name(card: &VCard) -> Option<String> {
    let formatted = card
        .property(&VCardProperty::Fn)
        .and_then(first_text)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .map(str::to_owned);
    formatted
        .or_else(|| card.property(&VCardProperty::N).and_then(structured_name))
        .or_else(|| {
            card.property(&VCardProperty::Org)
                .and_then(first_text)
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned)
        })
}

/// `Given Family` from N (family; given; additional; prefixes; suffixes).
fn structured_name(entry: &VCardEntry) -> Option<String> {
    let part = |index: usize| entry.values.get(index).map_or_else(String::new, value_text);
    let name = [part(1), part(0)]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    (!name.is_empty()).then_some(name)
}

fn value_text(value: &VCardValue) -> String {
    match value {
        VCardValue::Component(parts) => parts.join(" ").trim().to_owned(),
        other => other.as_text().unwrap_or_default().trim().to_owned(),
    }
}

fn first_text(entry: &VCardEntry) -> Option<&str> {
    entry.values.first().and_then(VCardValue::as_text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_and_addresses_come_from_fn_and_email() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:urn:uuid:1\r\nFN:Ada Lovelace\r\n\
                    N:Lovelace;Ada;;;\r\nEMAIL;TYPE=work:ada@example.invalid\r\n\
                    EMAIL:mailto:countess@example.invalid\r\nEMAIL:no address\r\nEND:VCARD\r\n";
        let fields = fields(card).unwrap();
        assert_eq!(fields.display_name.as_deref(), Some("Ada Lovelace"));
        assert_eq!(
            fields.emails,
            vec!["ada@example.invalid", "countess@example.invalid"]
        );
        assert_eq!(uid(card).as_deref(), Some("urn:uuid:1"));
    }

    #[test]
    fn addresses_that_would_add_recipients_are_dropped() {
        let card = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:Eve\r\n\
                    EMAIL:eve@example.invalid>\\, boss@example.invalid\r\n\
                    EMAIL:eve@example.invalid\r\nEND:VCARD\r\n";
        assert_eq!(fields(card).unwrap().emails, vec!["eve@example.invalid"]);
    }

    #[test]
    fn without_fn_the_structured_name_or_the_organisation_is_shown() {
        let named = "BEGIN:VCARD\r\nVERSION:3.0\r\nN:Hopper;Grace;Brewster;;\r\nEND:VCARD\r\n";
        assert_eq!(
            fields(named).unwrap().display_name.as_deref(),
            Some("Grace Hopper")
        );
        let company = "BEGIN:VCARD\r\nVERSION:3.0\r\nORG:Analytical Engines Ltd\r\nEND:VCARD\r\n";
        assert_eq!(
            fields(company).unwrap().display_name.as_deref(),
            Some("Analytical Engines Ltd")
        );
        assert_eq!(uid(company), None);
    }

    #[test]
    fn text_that_is_no_vcard_has_no_fields() {
        assert_eq!(fields("this is not a vCard"), None);
        assert_eq!(fields(""), None);
        assert_eq!(fields("BEGIN:VCALENDAR\r\nEND:VCALENDAR\r\n"), None);
    }
}
