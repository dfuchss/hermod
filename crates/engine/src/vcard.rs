//! What Hermod reads from a vCard (RFC 6350, also 3.0 and 2.1) with `calcard`: the name to
//! show, the email addresses and the UID; and the fields the contact editor shows
//! ([`ContactCard`]), written back into the parsed vCard so that only what the user changed is
//! touched: every other property (and the parameters of changed ones) stays as it was.

use crate::address_book::is_single_address;
use base64::Engine as _;
use calcard::common::{Data, PartialDateTime};
use calcard::vcard::{
    VCard, VCardEntry, VCardParameter, VCardParameterName, VCardParameterValue, VCardProperty,
    VCardType, VCardValue, VCardVersion,
};
use hermod_protocol::{ContactCard, LabeledValue, PostalAddress};
use hermod_store::ContactFields;
use std::fmt::Write as _;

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
        has_photo: has_photo(&card),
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

/// The editable fields of the vCard and its inline photo (a `data:` URL); None if `text` is
/// no vCard.
pub(crate) fn card(text: &str) -> Option<(ContactCard, Option<String>)> {
    let card = VCard::parse(text).ok()?;
    Some((card_of(&card), photo(&card)))
}

fn card_of(card: &VCard) -> ContactCard {
    let name = card.property(&VCardProperty::N);
    let part = |index: usize| {
        name.and_then(|entry| entry.values.get(index))
            .map_or_else(String::new, value_text)
    };
    let labeled = |property: VCardProperty| -> Vec<LabeledValue> {
        card.properties(&property)
            .map(|entry| LabeledValue {
                label: label(entry),
                value: entry
                    .values
                    .first()
                    .map_or_else(String::new, value_text)
                    .trim_start_matches("mailto:")
                    .trim_start_matches("tel:")
                    .to_owned(),
            })
            .collect()
    };
    ContactCard {
        formatted_name: first_value(card, &VCardProperty::Fn),
        given_name: part(1),
        family_name: part(0),
        organization: first_value(card, &VCardProperty::Org),
        emails: labeled(VCardProperty::Email),
        phones: labeled(VCardProperty::Tel),
        addresses: card
            .properties(&VCardProperty::Adr)
            .map(address_of)
            .collect(),
        birthday: card
            .property(&VCardProperty::Bday)
            .and_then(|entry| entry.values.first())
            .and_then(birthday_of),
        note: first_value(card, &VCardProperty::Note),
    }
}

fn first_value(card: &VCard, property: &VCardProperty) -> String {
    card.property(property)
        .and_then(|entry| entry.values.first())
        .map_or_else(String::new, value_text)
}

/// The components of a structured value (N, ADR), however the parser gave them: one list
/// value, or one value per component.
fn components(entry: &VCardEntry) -> Vec<String> {
    match entry.values.as_slice() {
        [VCardValue::Component(parts)] => parts.clone(),
        values => values.iter().map(value_text).collect(),
    }
}

/// The values of a structured property (N, ADR) to edit, one per component and at least
/// `count`: a single list value (written comma-joined before) is split into its components.
fn component_slots(entry: Option<&VCardEntry>, count: usize) -> Vec<VCardValue> {
    let mut values = match entry.map(|entry| entry.values.as_slice()) {
        Some([VCardValue::Component(parts)]) => {
            parts.iter().cloned().map(VCardValue::Text).collect()
        }
        Some(values) => values.to_vec(),
        None => Vec::new(),
    };
    values.resize(count.max(values.len()), VCardValue::Text(String::new()));
    values
}

/// Sets component `index` to `text`, one value per component as the parser reads N and ADR
/// (a single list value would be written with commas, which separate the values of one
/// component); a component that already reads as `text` keeps its values.
fn set_component(values: &mut [VCardValue], index: usize, text: &str) {
    if value_text(&values[index]) != text.trim() {
        values[index] = VCardValue::Text(text.trim().to_owned());
    }
}

/// ADR: post office box; extended address; street; locality; region; postal code; country.
fn address_of(entry: &VCardEntry) -> PostalAddress {
    let parts = components(entry);
    let part = |index: usize| parts.get(index).cloned().unwrap_or_default();
    PostalAddress {
        label: label(entry),
        street: part(2),
        locality: part(3),
        region: part(4),
        postal_code: part(5),
        country: part(6),
    }
}

fn birthday_of(value: &VCardValue) -> Option<String> {
    match value {
        VCardValue::PartialDateTime(date) => {
            let (month, day) = (date.month?, date.day?);
            Some(date.year.map_or_else(
                || format!("--{month:02}-{day:02}"),
                |year| format!("{year:04}-{month:02}-{day:02}"),
            ))
        }
        other => other
            .as_text()
            .map(str::trim)
            .filter(|text| !text.is_empty())
            .map(str::to_owned),
    }
}

/// The first TYPE that says what kind of address or number it is (not `pref` or `internet`).
fn label(entry: &VCardEntry) -> Option<String> {
    entry
        .parameters(&VCardParameterName::Type)
        .find_map(|value| match value {
            VCardParameterValue::Type(kind) => type_label(kind).map(str::to_owned),
            VCardParameterValue::Text(text) => {
                let text = text.trim().to_ascii_lowercase();
                (!matches!(text.as_str(), "" | "pref" | "internet" | "x400")).then_some(text)
            }
            _ => None,
        })
}

fn type_label(kind: &VCardType) -> Option<&'static str> {
    Some(match kind {
        VCardType::Home => "home",
        VCardType::Work => "work",
        VCardType::Cell => "cell",
        VCardType::Fax => "fax",
        VCardType::Pager => "pager",
        VCardType::Voice => "voice",
        VCardType::Text => "text",
        VCardType::Video => "video",
        _ => return None,
    })
}

fn type_of(label: &str) -> VCardParameterValue {
    match label.trim().to_ascii_lowercase().as_str() {
        "home" => VCardParameterValue::Type(VCardType::Home),
        "work" => VCardParameterValue::Type(VCardType::Work),
        "cell" | "mobile" => VCardParameterValue::Type(VCardType::Cell),
        "fax" => VCardParameterValue::Type(VCardType::Fax),
        "pager" => VCardParameterValue::Type(VCardType::Pager),
        "voice" => VCardParameterValue::Type(VCardType::Voice),
        other => VCardParameterValue::Text(other.to_owned()),
    }
}

/// What the contacts list shows of a vCard's photo.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum ListPhoto {
    /// No usable inline photo (or no vCard).
    Missing,
    /// An inline photo above the list's limit.
    TooLarge,
    /// The photo as a `data:` URL.
    Shown(String),
}

/// The inline photo of the vCard `text` for the list: an image above `max` bytes is
/// [`ListPhoto::TooLarge`], found before anything is encoded.
pub(crate) fn list_photo(text: &str, max: usize) -> ListPhoto {
    let Ok(card) = VCard::parse(text) else {
        return ListPhoto::Missing;
    };
    match inline_photo(&card) {
        None => ListPhoto::Missing,
        Some(Inline::Bytes(kind, data)) if data.len() <= max => {
            ListPhoto::Shown(data_url(&kind, data))
        }
        Some(Inline::Url(kind, url, size)) if size <= max => {
            ListPhoto::Shown(with_type(url, &kind))
        }
        Some(_) => ListPhoto::TooLarge,
    }
}

/// Whether the vCard has a photo [`photo`] would show.
pub(crate) fn has_photo(card: &VCard) -> bool {
    inline_photo(card).is_some()
}

/// An inline photo as a `data:` URL; a photo given as a link is never fetched.
fn photo(card: &VCard) -> Option<String> {
    match inline_photo(card)? {
        Inline::Bytes(kind, data) => Some(data_url(&kind, data)),
        Inline::Url(kind, url, _) => Some(with_type(url, &kind)),
    }
}

/// Where the bytes of an inline photo are.
enum Inline<'a> {
    /// A binary value: its (lower case) type and the bytes.
    Bytes(String, &'a [u8]),
    /// A `data:` URL in base64: its type, the text and the size of the image in it.
    Url(String, &'a str, usize),
}

/// The photo of the card if it is inline, a raster image by its type and by its first bytes
/// (a label alone proves nothing); never a link.
fn inline_photo(card: &VCard) -> Option<Inline<'_>> {
    let entry = card.property(&VCardProperty::Photo)?;
    match entry.values.first()? {
        VCardValue::Binary(Data { content_type, data }) => {
            let kind = content_type.as_deref().unwrap_or("image/jpeg");
            (image_type(kind) && is_raster(data))
                .then(|| Inline::Bytes(kind.to_ascii_lowercase(), data))
        }
        other => {
            let text = other.as_text()?.trim();
            let (head, payload) = text.strip_prefix("data:")?.split_once(',')?;
            let mut parts = head.split(';');
            let kind = parts.next()?;
            if !image_type(kind) || !parts.any(|part| part.eq_ignore_ascii_case("base64")) {
                return None;
            }
            let start = payload.get(..payload.len().min(16))?;
            let first = base64::engine::general_purpose::STANDARD
                .decode(start)
                .ok()?;
            let size = payload.trim_end_matches('=').len() * 3 / 4;
            is_raster(&first).then(|| Inline::Url(kind.to_ascii_lowercase(), text, size))
        }
    }
}

/// `url` (a `data:` URL) with its type in lower case.
fn with_type(url: &str, kind: &str) -> String {
    let rest = url.split_once(',').map_or("", |(_, payload)| payload);
    let head = url
        .strip_prefix("data:")
        .and_then(|rest| rest.split_once(','))
        .map_or("", |(head, _)| head);
    let parameters = head
        .split_once(';')
        .map_or("", |(_, parameters)| parameters);
    format!("data:{kind};{parameters},{rest}")
}

/// Whether `data` starts like a PNG, JPEG, GIF or WebP image.
fn is_raster(data: &[u8]) -> bool {
    data.starts_with(b"\x89PNG\r\n\x1a\n")
        || data.starts_with(&[0xFF, 0xD8, 0xFF])
        || data.starts_with(b"GIF87a")
        || data.starts_with(b"GIF89a")
        || (data.len() >= 12 && &data[..4] == b"RIFF" && &data[8..12] == b"WEBP")
}

/// Only raster images the reader can show inline (no SVG, which may carry scripts).
fn image_type(kind: &str) -> bool {
    matches!(
        kind.to_ascii_lowercase().as_str(),
        "image/jpeg" | "image/png" | "image/gif" | "image/webp"
    )
}

fn data_url(kind: &str, data: &[u8]) -> String {
    format!(
        "data:{};base64,{}",
        kind.to_ascii_lowercase(),
        base64::engine::general_purpose::STANDARD.encode(data)
    )
}

/// A new vCard (3.0, the version every server and client reads) with a random UID and the
/// fields of `card`.
pub(crate) fn new_card(card: &ContactCard) -> Result<String, String> {
    let uid = format!("urn:uuid:{}", uuid::Uuid::new_v4());
    let mut text =
        String::from("BEGIN:VCARD\r\nVERSION:3.0\r\nPRODID:-//Hermod//Hermod Mail//EN\r\n");
    let _ = write!(text, "UID:{uid}\r\nEND:VCARD\r\n");
    edit_card(&text, card)
}

/// `text` with the fields of `card` written into it: a field the user did not change keeps its
/// property as it was, and every property the editor does not show stays.
pub(crate) fn edit_card(text: &str, card: &ContactCard) -> Result<String, String> {
    let original = VCard::parse(text).map_err(|_| "the contact is no valid vCard".to_owned())?;
    let mut parsed = original.clone();
    let before = card_of(&parsed);
    let mut card = card.clone();
    card.formatted_name = shown_name(&card);
    if card.formatted_name.is_empty() {
        return Err("a contact needs a name, an organization or an email address".to_owned());
    }
    if card.formatted_name != before.formatted_name {
        set_single(
            &mut parsed,
            VCardProperty::Fn,
            Some(text_value(&card.formatted_name)),
        );
    }
    if (&card.given_name, &card.family_name) != (&before.given_name, &before.family_name) {
        set_name(&mut parsed, &card.given_name, &card.family_name);
    }
    if card.organization != before.organization {
        let value = (!card.organization.trim().is_empty())
            .then(|| VCardValue::Component(vec![card.organization.trim().to_owned()]));
        set_single(&mut parsed, VCardProperty::Org, value);
    }
    set_labeled(
        &mut parsed,
        &VCardProperty::Email,
        &before.emails,
        &card.emails,
    );
    set_labeled(
        &mut parsed,
        &VCardProperty::Tel,
        &before.phones,
        &card.phones,
    );
    set_addresses(&mut parsed, &before.addresses, &card.addresses);
    if card.birthday != before.birthday {
        let value = match card.birthday.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(text) => Some(
                birthday_value(text)
                    .ok_or_else(|| format!("{text:?} is no birthday (YYYY-MM-DD)"))?,
            ),
        };
        set_single(&mut parsed, VCardProperty::Bday, value);
    }
    if card.note != before.note {
        let value = (!card.note.trim().is_empty()).then(|| text_value(card.note.trim()));
        set_single(&mut parsed, VCardProperty::Note, value);
    }
    Ok(write_card(text, &original, &parsed))
}

/// The user's change of a contact (from `base` to `mine`) made again on the server's newer
/// version `theirs`, field by field of the editor: a field the user changed takes their value,
/// every other field (and everything the editor does not show) stays as the server has it.
/// None if one of the texts is no vCard.
pub(crate) fn merge(base: &str, mine: &str, theirs: &str) -> Option<String> {
    let (base, _) = card(base)?;
    let (mine, _) = card(mine)?;
    let (mut merged, _) = card(theirs)?;
    // FN and N name the same person: both come from my side if I changed either, else both
    // stay as the server has them.
    if (&mine.formatted_name, &mine.given_name, &mine.family_name)
        != (&base.formatted_name, &base.given_name, &base.family_name)
    {
        merged.formatted_name.clone_from(&mine.formatted_name);
        merged.given_name.clone_from(&mine.given_name);
        merged.family_name.clone_from(&mine.family_name);
    }
    take(
        &mut merged.organization,
        &base.organization,
        &mine.organization,
    );
    merge_items(&mut merged.emails, &base.emails, &mine.emails);
    merge_items(&mut merged.phones, &base.phones, &mine.phones);
    merge_items(&mut merged.addresses, &base.addresses, &mine.addresses);
    take(&mut merged.birthday, &base.birthday, &mine.birthday);
    take(&mut merged.note, &base.note, &mine.note);
    edit_card(theirs, &merged).ok()
}

/// My changes to a list (the items I removed from `base`, the ones I added) on `merged`, the
/// server's list, which keeps the items they added or removed.
fn merge_items<T: Clone + PartialEq>(merged: &mut Vec<T>, base: &[T], mine: &[T]) {
    merged.retain(|item| !base.contains(item) || mine.contains(item));
    for item in mine {
        if !base.contains(item) && !merged.contains(item) {
            merged.push(item.clone());
        }
    }
}

/// `mine` into `merged` if it differs from `base`.
fn take<T: Clone + PartialEq>(merged: &mut T, base: &T, mine: &T) {
    if mine != base {
        merged.clone_from(mine);
    }
}

/// The edited card as text: a property left as it was keeps its original lines (folding,
/// escaping and parameter spelling), and only changed or new ones are written by calcard,
/// which would otherwise rewrite every line (it escapes the comma of a vCard 4 photo `data:`
/// URI and adds CHARSET to vCard 3 lines with non-ASCII text). If the lines of `text` cannot
/// be matched with the parsed entries one to one, calcard writes the whole card.
fn write_card(text: &str, original: &VCard, edited: &VCard) -> String {
    let frame = |entry: &&VCardEntry| {
        matches!(
            entry.name,
            VCardProperty::Begin | VCardProperty::End | VCardProperty::Version
        )
    };
    let known: Vec<&VCardEntry> = original.entries.iter().filter(|e| !frame(e)).collect();
    let lines = content_lines(text);
    let matched = lines.len() == known.len()
        && lines
            .iter()
            .zip(&known)
            .all(|(line, entry)| line_name(line).eq_ignore_ascii_case(entry.name.as_str()));
    if !matched {
        return edited.to_string();
    }
    let version = edited.version().unwrap_or_default();
    let is_v4 = matches!(version, VCardVersion::V4_0);
    let mut used = vec![false; known.len()];
    let mut out = format!("BEGIN:VCARD\r\nVERSION:{version}\r\n");
    for entry in edited.entries.iter().filter(|entry| !frame(entry)) {
        match (0..known.len()).find(|&index| !used[index] && known[index] == entry) {
            Some(index) => {
                used[index] = true;
                out.push_str(&lines[index]);
            }
            None => {
                let _ = entry.write_to(&mut out, is_v4);
            }
        }
    }
    out.push_str("END:VCARD\r\n");
    out
}

/// The content lines of the card between BEGIN and END (without VERSION), each with its
/// folded continuation lines and CRLF line ends.
fn content_lines(text: &str) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    for line in text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
    {
        if line.starts_with([' ', '\t']) {
            if let Some(last) = lines.last_mut() {
                last.push_str(line);
                last.push_str("\r\n");
            }
        } else if !line.is_empty() {
            lines.push(format!("{line}\r\n"));
        }
    }
    lines.retain(|line| {
        let name = line_name(line);
        !["BEGIN", "END", "VERSION"]
            .iter()
            .any(|frame| name.eq_ignore_ascii_case(frame))
    });
    lines
}

/// The property name of a content line, without its group.
fn line_name(line: &str) -> &str {
    let name = line.split([';', ':']).next().unwrap_or_default();
    name.rsplit_once('.').map_or(name, |(_, name)| name)
}

/// FN as given; else the given and family names, the organization or the first address.
fn shown_name(card: &ContactCard) -> String {
    let given = [card.given_name.trim(), card.family_name.trim()]
        .into_iter()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    [
        card.formatted_name.trim().to_owned(),
        given,
        card.organization.trim().to_owned(),
        card.emails
            .first()
            .map_or_else(String::new, |email| email.value.trim().to_owned()),
    ]
    .into_iter()
    .find(|name| !name.is_empty())
    .unwrap_or_default()
}

fn text_value(text: &str) -> VCardValue {
    VCardValue::Text(text.to_owned())
}

/// The BDAY value of `YYYY-MM-DD` or `--MM-DD`. A birthday without a year is written as
/// `--MMDD` (RFC 6350, 4.3.1): calcard writes `--MM-DD`, which it then reads as a month only.
fn birthday_value(text: &str) -> Option<VCardValue> {
    let (year, rest) = if let Some(rest) = text.strip_prefix("--") {
        (None, rest)
    } else {
        let (year, rest) = text.split_once('-')?;
        (Some(year.parse::<u16>().ok()?), rest)
    };
    let (month, day) = rest.split_once('-')?;
    let (month, day) = (month.parse::<u8>().ok()?, day.parse::<u8>().ok()?);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    Some(match year {
        None => VCardValue::Text(format!("--{month:02}{day:02}")),
        Some(year) => VCardValue::PartialDateTime(PartialDateTime {
            year: Some(year),
            month: Some(month),
            day: Some(day),
            ..PartialDateTime::default()
        }),
    })
}

/// Sets the value of the first `property` (keeping its parameters), adds it, or (None)
/// removes every one.
fn set_single(card: &mut VCard, property: VCardProperty, value: Option<VCardValue>) {
    let position = card.entries.iter().position(|entry| entry.name == property);
    match (position, value) {
        (Some(index), Some(value)) => card.entries[index].values = vec![value],
        (None, Some(value)) => insert(card, VCardEntry::new(property).with_value(value)),
        (_, None) => card.entries.retain(|entry| entry.name != property),
    }
}

/// Adds an entry before END (calcard keeps END as the last entry of a parsed card).
fn insert(card: &mut VCard, entry: VCardEntry) {
    let end = card
        .entries
        .iter()
        .position(|known| known.name == VCardProperty::End)
        .unwrap_or(card.entries.len());
    card.entries.insert(end, entry);
}

/// N with new given and family names; additional names, prefixes and suffixes stay.
fn set_name(card: &mut VCard, given: &str, family: &str) {
    let position = card
        .entries
        .iter()
        .position(|entry| entry.name == VCardProperty::N);
    let mut values = component_slots(position.map(|index| &card.entries[index]), 5);
    set_component(&mut values, 0, family);
    set_component(&mut values, 1, given);
    if let Some(index) = position {
        card.entries[index].values = values;
    } else {
        let mut entry = VCardEntry::new(VCardProperty::N);
        entry.values = values;
        insert(card, entry);
    }
}

/// The emails or phones: an unchanged one keeps its property (wherever it is in the list),
/// a changed one gets the new value (and, if the label changed, the new TYPE), removed ones go,
/// new ones are added.
fn set_labeled(
    card: &mut VCard,
    property: &VCardProperty,
    before: &[LabeledValue],
    after: &[LabeledValue],
) {
    let after: Vec<&LabeledValue> = after
        .iter()
        .filter(|item| !item.value.trim().is_empty())
        .collect();
    let positions = positions_of(card, property);
    let (slots, gone) = slots(before, &after, &positions);
    let mut added = Vec::new();
    for (item, slot) in after.into_iter().zip(slots) {
        let Some((old, position)) = slot else {
            added.push(item);
            continue;
        };
        let old = &before[old];
        if old == item {
            continue;
        }
        let entry = &mut card.entries[position];
        entry.values = vec![text_value(item.value.trim())];
        if old.label != item.label {
            set_label(entry, item.label.as_deref());
        }
    }
    remove_positions(card, &gone);
    for item in added {
        let mut entry = VCardEntry::new(property.clone()).with_value(text_value(item.value.trim()));
        set_label(&mut entry, item.label.as_deref());
        insert(card, entry);
    }
}

/// Where each of the `after` items goes, as (index in `before`, position in the card): the
/// entry of an equal `before` item (it stays as it is), else the next entry whose item is gone
/// (changed in place), else None (a new entry). Then the positions of the entries left over,
/// which go. Matching items rather than places keeps the parameters and group lines of an
/// entry with its own value when an item before it is removed.
fn slots<T: PartialEq>(
    before: &[T],
    after: &[&T],
    positions: &[usize],
) -> (Vec<Option<(usize, usize)>>, Vec<usize>) {
    let count = before.len().min(positions.len());
    let mut used = vec![false; count];
    let mut slots: Vec<Option<usize>> = after
        .iter()
        .map(|item| {
            let found = (0..count).find(|&index| !used[index] && before[index] == **item);
            if let Some(index) = found {
                used[index] = true;
            }
            found
        })
        .collect();
    let mut spare = (0..count)
        .filter(|&index| !used[index])
        .collect::<Vec<_>>()
        .into_iter();
    for slot in slots.iter_mut().filter(|slot| slot.is_none()) {
        *slot = spare.next();
    }
    let slots = slots
        .into_iter()
        .map(|slot| slot.map(|index| (index, positions[index])))
        .collect();
    (slots, spare.map(|index| positions[index]).collect())
}

fn set_addresses(card: &mut VCard, before: &[PostalAddress], after: &[PostalAddress]) {
    let empty = |address: &&PostalAddress| {
        [
            &address.street,
            &address.locality,
            &address.region,
            &address.postal_code,
            &address.country,
        ]
        .iter()
        .all(|part| part.trim().is_empty())
    };
    let after: Vec<&PostalAddress> = after.iter().filter(|address| !empty(address)).collect();
    let positions = positions_of(card, &VCardProperty::Adr);
    let (slots, gone) = slots(before, &after, &positions);
    let mut added = Vec::new();
    for (address, slot) in after.into_iter().zip(slots) {
        let Some((old, position)) = slot else {
            added.push(address);
            continue;
        };
        let old = &before[old];
        if old == address {
            continue;
        }
        let entry = &mut card.entries[position];
        let mut values = component_slots(Some(entry), 7);
        write_address(&mut values, address);
        entry.values = values;
        if old.label != address.label {
            set_label(entry, address.label.as_deref());
        }
    }
    remove_positions(card, &gone);
    for address in added {
        let mut entry = VCardEntry::new(VCardProperty::Adr);
        let mut values = component_slots(None, 7);
        write_address(&mut values, address);
        entry.values = values;
        set_label(&mut entry, address.label.as_deref());
        insert(card, entry);
    }
}

fn write_address(values: &mut [VCardValue], address: &PostalAddress) {
    for (index, part) in [
        &address.street,
        &address.locality,
        &address.region,
        &address.postal_code,
        &address.country,
    ]
    .into_iter()
    .enumerate()
    {
        set_component(values, index + 2, part);
    }
}

fn positions_of(card: &VCard, property: &VCardProperty) -> Vec<usize> {
    card.entries
        .iter()
        .enumerate()
        .filter(|(_, entry)| &entry.name == property)
        .map(|(index, _)| index)
        .collect()
}

fn remove_positions(card: &mut VCard, positions: &[usize]) {
    for &position in positions.iter().rev() {
        card.entries.remove(position);
    }
}

/// Replaces the kind-of TYPEs of an entry (`pref` and `internet` stay) with `label`.
fn set_label(entry: &mut VCardEntry, label: Option<&str>) {
    entry.params.retain(|parameter| {
        parameter.name != VCardParameterName::Type
            || matches!(&parameter.value, VCardParameterValue::Text(text)
                if matches!(text.to_ascii_lowercase().as_str(), "pref" | "internet"))
    });
    if let Some(label) = label.map(str::trim).filter(|label| !label.is_empty()) {
        entry.params.push(VCardParameter::new(
            VCardParameterName::Type,
            type_of(label),
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_an_item_keeps_the_group_of_the_next_one_with_it() {
        let vcard = |emails: &str| {
            format!(
                "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:1\r\nFN:Ada\r\n{emails}END:VCARD\r\n"
            )
        };
        let both = "item1.EMAIL;type=INTERNET:old@example.invalid\r\n\
                    item1.X-ABLabel:Old\r\n\
                    item2.EMAIL;type=INTERNET;type=pref:ada@example.invalid\r\n\
                    item2.X-ABLabel:Private\r\n";
        let base = vcard(both);
        let theirs = vcard(&format!("{both}NOTE:Met at the Royal Society\r\n"));
        let mine = vcard(
            "item2.EMAIL;type=INTERNET;type=pref:ada@example.invalid\r\n\
             item2.X-ABLabel:Private\r\n",
        );
        let merged = merge(&base, &mine, &theirs).unwrap();
        assert!(!merged.contains("old@example.invalid"), "{merged}");
        assert!(
            merged.contains("item2.EMAIL;type=INTERNET;type=pref:ada@example.invalid\r\n"),
            "{merged}"
        );
        assert!(!merged.contains("item1.EMAIL"), "{merged}");
        assert!(merged.contains("NOTE:Met at the Royal Society"), "{merged}");
    }

    #[test]
    fn a_merge_takes_fn_and_n_from_one_side() {
        let vcard = |name: &str, n: &str| {
            format!(
                "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:urn:uuid:1\r\nFN:{name}\r\nN:{n}\r\nEND:VCARD\r\n"
            )
        };
        let base = vcard("Ada Byron", "Byron;Ada;;;");
        // I changed N only; they changed FN only: FN and N stay a pair, mine.
        let merged = merge(
            &base,
            &vcard("Ada Byron", "Lovelace;Ada;;;"),
            &vcard("Ada B.", "Byron;Ada;;;"),
        )
        .unwrap();
        let (card, _) = super::card(&merged).unwrap();
        assert_eq!(card.formatted_name, "Ada Byron");
        let mine = super::card(&vcard("Ada Byron", "Lovelace;Ada;;;"))
            .unwrap()
            .0;
        assert_eq!(card.family_name, mine.family_name);
        assert_ne!(card.family_name, super::card(&base).unwrap().0.family_name);
    }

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

#[cfg(test)]
mod editing {
    use super::*;

    const CARD: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:card-1\r\nFN:Ada Lovelace\r\n\
        N:Lovelace;Ada;Augusta;Countess;\r\nORG:Analytical Engines\r\n\
        EMAIL;TYPE=INTERNET;TYPE=WORK:ada@example.invalid\r\nEMAIL:countess@example.invalid\r\n\
        TEL;TYPE=CELL:+44 20 7946 0000\r\n\
        ADR;TYPE=HOME:;;12 St James's Square;London;;SW1Y 4JH;United Kingdom\r\n\
        BDAY:1815-12-10\r\nNOTE:Wrote the first program\r\n\
        X-SOCIALPROFILE;TYPE=mastodon:https://social.example.invalid/@ada\r\n\
        item1.X-ABLABEL:Poet\r\nCATEGORIES:Friends,Science\r\nEND:VCARD\r\n";

    #[test]
    fn the_editor_fields_are_read() {
        let (card, photo) = card(CARD).expect("card");
        assert_eq!(card.formatted_name, "Ada Lovelace");
        assert_eq!(
            (card.given_name.as_str(), card.family_name.as_str()),
            ("Ada", "Lovelace")
        );
        assert_eq!(card.organization, "Analytical Engines");
        assert_eq!(
            card.emails,
            vec![
                LabeledValue {
                    label: Some("work".to_owned()),
                    value: "ada@example.invalid".to_owned()
                },
                LabeledValue {
                    label: None,
                    value: "countess@example.invalid".to_owned()
                },
            ]
        );
        assert_eq!(card.phones[0].label.as_deref(), Some("cell"));
        assert_eq!(card.addresses[0].locality, "London");
        assert_eq!(card.addresses[0].postal_code, "SW1Y 4JH");
        assert_eq!(card.birthday.as_deref(), Some("1815-12-10"));
        assert_eq!(card.note, "Wrote the first program");
        assert_eq!(photo, None);
    }

    #[test]
    fn an_edit_changes_only_what_changed_and_keeps_unknown_properties() {
        let (mut edited, _) = card(CARD).expect("card");
        edited.phones[0].value = "+44 20 7946 0001".to_owned();
        edited.emails.remove(1);
        edited.emails.push(LabeledValue {
            label: Some("home".to_owned()),
            value: "ada@home.example.invalid".to_owned(),
        });
        edited.note = String::new();
        let text = edit_card(CARD, &edited).expect("edited");
        for kept in [
            "X-SOCIALPROFILE;TYPE=mastodon:https://social.example.invalid/@ada",
            "item1.X-ABLABEL:Poet",
            "CATEGORIES:Friends,Science",
            "N:Lovelace;Ada;Augusta;Countess;",
            "UID:card-1",
            "VERSION:3.0",
        ] {
            assert!(text.contains(kept), "{kept} lost:\n{text}");
        }
        assert!(!text.contains("NOTE"), "{text}");
        assert!(!text.contains("countess@"), "{text}");
        let (read, _) = card(&text).expect("re-read");
        assert_eq!(read.phones[0].value, "+44 20 7946 0001");
        assert_eq!(read.phones[0].label.as_deref(), Some("cell"));
        assert_eq!(read.emails.len(), 2);
        assert_eq!(read.emails[1].label.as_deref(), Some("home"));
        assert_eq!(read.birthday.as_deref(), Some("1815-12-10"));
        // Nothing changed: the same text comes back (as calcard writes it).
        let unchanged = edit_card(&text, &read).expect("unchanged");
        assert_eq!(card(&unchanged).map(|(card, _)| card), Some(read));
    }

    #[test]
    fn addresses_are_written_one_component_per_value() {
        let text = "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:card-2\r\nFN:Jürgen\r\n\
            ADR;TYPE=HOME:Postfach 7;Hinterhaus;Alte Gasse 1;Köln;NRW;50667;Deutschland\r\n\
            END:VCARD\r\n";
        let (mut edited, _) = card(text).expect("card");
        "Neue Gasse 2".clone_into(&mut edited.addresses[0].street);
        edited.addresses.push(PostalAddress {
            label: Some("work".to_owned()),
            street: "Hauptstraße 5".to_owned(),
            locality: "Köln".to_owned(),
            region: String::new(),
            postal_code: "50667".to_owned(),
            country: "Deutschland".to_owned(),
        });
        let written = edit_card(text, &edited).expect("edited");
        let unfolded = written.replace("\r\n ", "");
        for expected in [
            ":Postfach 7;Hinterhaus;Neue Gasse 2;Köln;NRW;50667;Deutschland\r\n",
            ":;;Hauptstraße 5;Köln;;50667;Deutschland\r\n",
        ] {
            assert!(
                unfolded.contains(expected),
                "{expected} missing:\n{written}"
            );
        }
        assert_eq!(card(&written).map(|(card, _)| card), Some(edited));
    }

    #[test]
    fn components_with_several_values_or_escapes_survive_an_edit() {
        let text = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:card-3\r\nFN:Ann Lee\r\n\
            N:Lee;Ann;Mary,Jo;Dr.,Prof.;\r\n\
            ADR:;Hof 2,Aufgang B;Alte Gasse 1;Köln;;50667;\r\nEND:VCARD\r\n";
        let (mut edited, _) = card(text).expect("card");
        "Anne".clone_into(&mut edited.given_name);
        "Weg 3, Haus; hinten".clone_into(&mut edited.addresses[0].street);
        let written = edit_card(text, &edited).expect("edited");
        let unfolded = written.replace("\r\n ", "");
        for expected in [
            "N:Lee;Anne;Mary,Jo;Dr.,Prof.;\r\n",
            "ADR:;Hof 2,Aufgang B;Weg 3\\, Haus\\; hinten;Köln;;50667;\r\n",
        ] {
            assert!(
                unfolded.contains(expected),
                "{expected} missing:\n{written}"
            );
        }
        assert_eq!(card(&written).map(|(card, _)| card), Some(edited));
    }

    #[test]
    fn an_edit_keeps_the_lines_of_untouched_properties_as_they_were() {
        let v4 = "BEGIN:VCARD\r\nVERSION:4.0\r\nUID:urn:uuid:y\r\nFN:Ann\r\n\
            EMAIL;PREF=1;TYPE=work:a@example.invalid\r\n\
            PHOTO:data:image/png;base64,iVBORw0KGgo=\r\n\
            TEL;VALUE=uri;TYPE=\"voice,cell\":tel:+1-555\r\nEND:VCARD\r\n";
        let (mut edited, _) = card(v4).expect("card");
        edited.note = "Met at the boathouse".to_owned();
        let text = edit_card(v4, &edited).expect("edited");
        for kept in [
            "PHOTO:data:image/png;base64,iVBORw0KGgo=\r\n",
            "TEL;VALUE=uri;TYPE=\"voice,cell\":tel:+1-555\r\n",
            "EMAIL;PREF=1;TYPE=work:a@example.invalid\r\n",
            "VERSION:4.0\r\n",
        ] {
            assert!(text.contains(kept), "{kept} changed:\n{text}");
        }
        assert!(text.contains("NOTE:Met at the boathouse\r\n"), "{text}");
        assert!(card(&text).and_then(|(_, photo)| photo).is_some(), "{text}");

        let v3 = "BEGIN:VCARD\nVERSION:3.0\nUID:x\nFN:Jürgen Müller\nN:Müller;Jürgen;;;\n\
            item1.EMAIL;type=INTERNET;type=pref:a@example.invalid\nitem1.X-ABLabel:Other\n\
            PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgK\n \
            DBQNDAsLDBkSEx8hIiMkJSYnKCkqNDU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3\n\
            NOTE:Grüße\\, ünïcödé\nREV:2024-01-01T00:00:00Z\nEND:VCARD\n";
        let (mut edited, _) = card(v3).expect("card");
        edited.emails[0].value = "b@example.invalid".to_owned();
        let text = edit_card(v3, &edited).expect("edited");
        for kept in [
            "FN:Jürgen Müller\r\n",
            "N:Müller;Jürgen;;;\r\n",
            "item1.X-ABLabel:Other\r\n",
            "PHOTO;ENCODING=b;TYPE=JPEG:/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgK\r\n \
             DBQNDAsLDBkSEx8hIiMkJSYnKCkqNDU2Nzg5OkNERUZHSElKU1RVVldYWVpjZGVmZ2hpanN0dXZ3\r\n",
            "NOTE:Grüße\\, ünïcödé\r\n",
            "REV:2024-01-01T00:00:00Z\r\n",
            "VERSION:3.0\r\n",
        ] {
            assert!(text.contains(kept), "{kept} changed:\n{text}");
        }
        assert!(text.contains("item1.EMAIL;"), "{text}");
        assert!(text.contains(":b@example.invalid\r\n"), "{text}");
        assert!(!text.contains("a@example.invalid"), "{text}");
    }

    #[test]
    fn a_new_card_gets_a_uid_and_a_name_from_what_is_there() {
        let text = new_card(&ContactCard {
            organization: "Larkspur Ltd".to_owned(),
            emails: vec![LabeledValue {
                label: None,
                value: "info@larkspur.example.invalid".to_owned(),
            }],
            birthday: Some("--04-01".to_owned()),
            ..ContactCard::default()
        })
        .expect("new");
        assert!(uid(&text).is_some_and(|uid| uid.starts_with("urn:uuid:")));
        let fields = fields(&text).expect("fields");
        assert_eq!(fields.display_name.as_deref(), Some("Larkspur Ltd"));
        assert_eq!(
            card(&text).expect("card").0.birthday.as_deref(),
            Some("--04-01"),
            "{text}"
        );
        assert!(new_card(&ContactCard::default()).is_err());
        assert!(
            new_card(&ContactCard {
                formatted_name: "X".to_owned(),
                birthday: Some("tomorrow".to_owned()),
                ..ContactCard::default()
            })
            .is_err()
        );
    }

    #[test]
    fn only_inline_raster_photos_are_shown() {
        let inline = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:A\r\n\
            PHOTO:data:image/png;base64,iVBORw0KGgo=\r\nEND:VCARD\r\n";
        assert_eq!(
            card(inline).and_then(|(_, photo)| photo).as_deref(),
            Some("data:image/png;base64,iVBORw0KGgo=")
        );
        let linked = "BEGIN:VCARD\r\nVERSION:4.0\r\nFN:A\r\n\
            PHOTO:https://tracker.example.invalid/a.png\r\nEND:VCARD\r\n";
        assert_eq!(card(linked).and_then(|(_, photo)| photo), None);
        assert_eq!(
            data_url("image/png", b"abcd"),
            "data:image/png;base64,YWJjZA=="
        );
    }

    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n";

    /// A PNG-looking image of `size` bytes.
    fn image(size: usize) -> Vec<u8> {
        let mut data = PNG.to_vec();
        data.resize(size, 7);
        data
    }

    fn base64(data: &[u8]) -> String {
        base64::engine::general_purpose::STANDARD.encode(data)
    }

    /// The photo the list shows, if any.
    fn photo_of(text: &str, max: usize) -> Option<String> {
        match list_photo(text, max) {
            ListPhoto::Shown(photo) => Some(photo),
            _ => None,
        }
    }

    #[test]
    fn the_list_tells_a_missing_photo_from_one_too_large() {
        let card = with_photo(&format!(
            "PHOTO;ENCODING=b;TYPE=PNG:{}",
            base64(&image(300))
        ));
        assert_eq!(list_photo(&card, 299), ListPhoto::TooLarge);
        assert!(matches!(list_photo(&card, 300), ListPhoto::Shown(_)));
        assert_eq!(list_photo(&with_photo("NOTE:x"), 300), ListPhoto::Missing);
        assert_eq!(list_photo("no vcard", 300), ListPhoto::Missing);
    }

    fn with_photo(line: &str) -> String {
        format!("BEGIN:VCARD\r\nVERSION:3.0\r\nFN:A\r\n{line}\r\nEND:VCARD\r\n")
    }

    fn flagged(text: &str) -> bool {
        fields(text).is_some_and(|fields| fields.has_photo)
    }

    #[test]
    fn a_photo_is_found_grouped_in_lower_case_and_on_lf_only_lines() {
        let line = format!("PHOTO;ENCODING=b;TYPE=PNG:{}", base64(PNG));
        assert!(flagged(&with_photo(&line)));
        assert!(flagged(&with_photo(&format!("item1.{line}"))));
        assert!(flagged(&with_photo(&line.replacen("PHOTO", "photo", 1))));
        // A card with bare CR line ends is no vCard to the parser at all: nothing of it is read.
        assert!(fields(&with_photo(&line).replace("\r\n", "\r")).is_none());
        assert!(flagged(&with_photo(&line).replace("\r\n", "\n")));
        assert!(!flagged(&with_photo("NOTE:PHOTO of the boat")));
        assert!(!flagged(&with_photo(
            "PHOTO:https://tracker.example.invalid/a.png"
        )));
        assert!(!flagged(&with_photo("EMAIL:a@example.org")));
    }

    #[test]
    fn the_size_cap_counts_the_bytes_of_the_image() {
        for size in [300, 301, 302] {
            let encoded = base64(&image(size));
            for line in [
                format!("PHOTO;ENCODING=b;TYPE=PNG:{encoded}"),
                format!("PHOTO:data:image/png;base64,{encoded}"),
            ] {
                let card = with_photo(&line);
                assert!(photo_of(&card, size).is_some(), "{size} at the cap: {line}");
                assert!(photo_of(&card, size - 1).is_none(), "{size} over: {line}");
            }
        }
    }

    #[test]
    fn only_a_raster_image_by_type_and_bytes_is_handed_out() {
        let png = base64(PNG);
        let html = base64(b"<html><script>alert(1)</script>");
        let svg = base64(b"<svg xmlns='http://www.w3.org/2000/svg'/>");
        let shown = |line: String| photo_of(&with_photo(&line), usize::MAX);
        assert_eq!(
            shown(format!("PHOTO:data:IMAGE/PNG;base64,{png}")),
            Some(format!("data:image/png;base64,{png}"))
        );
        // A raster image under another raster label is harmless: the browser sniffs it.
        assert!(shown(format!("PHOTO:data:image/jpeg;base64,{png}")).is_some());
        assert_eq!(
            shown(format!("PHOTO:data:image/svg+xml;base64,{svg}")),
            None
        );
        assert_eq!(shown(format!("PHOTO:data:image/png;base64,{svg}")), None);
        assert_eq!(shown(format!("PHOTO:data:image/png;base64,{html}")), None);
        assert_eq!(shown(format!("PHOTO;ENCODING=b;TYPE=PNG:{html}")), None);
        assert_eq!(shown(format!("PHOTO;ENCODING=b;TYPE=SVG:{svg}")), None);
        assert_eq!(shown("PHOTO:data:text/html,<b>".to_owned()), None);
        assert_eq!(shown(format!("PHOTO:data:image/png,{png}")), None);
    }
}
