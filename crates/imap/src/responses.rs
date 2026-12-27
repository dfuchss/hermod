//! Turns parsed server responses (imap-proto) into the domain types.

use crate::types::{
    FlagFetch, MailboxInfo, MailboxStatus, MessageFlags, MessageSize, ModSeq, RawMessage,
    SpecialUse, StoreOutcome, Uid, UidValidity,
};
use async_imap::imap_proto::rfc4315::UidSetMember;
use async_imap::imap_proto::{
    AttributeValue, Capability, MailboxDatum, MessageSection, NameAttribute, Response,
    ResponseCode, SectionPath, Status,
};
use async_imap::types::Name;
use std::ops::RangeInclusive;

/// Records one response of an EXAMINE into the mailbox status.
pub(crate) fn apply_to_mailbox_status(status: &mut MailboxStatus, response: &Response<'_>) {
    match response {
        Response::MailboxData(MailboxDatum::Exists(count)) => status.message_count = *count,
        Response::Data {
            status: Status::Ok,
            outcome,
        } => match outcome.code {
            Some(ResponseCode::UidValidity(validity)) => {
                status.uid_validity = Some(UidValidity(validity));
            }
            Some(ResponseCode::UidNext(next)) => status.uid_next = Some(Uid(next)),
            Some(ResponseCode::HighestModSeq(modseq)) => {
                status.highest_modseq = Some(ModSeq(modseq));
            }
            Some(ResponseCode::PermanentFlags(ref flags)) => {
                status.permanent_flags = Some(flags.iter().map(AsRef::as_ref).collect());
            }
            _ => {}
        },
        Response::Vanished { uids, .. } => status.vanished.extend(uid_ranges(uids)),
        Response::Fetch(_, attributes) => status.changed.extend(message_flags(attributes)),
        _ => {}
    }
}

/// Records one response of a flag fetch.
pub(crate) fn apply_to_flag_fetch(flag_fetch: &mut FlagFetch, response: &Response<'_>) {
    match response {
        Response::Fetch(_, attributes) => flag_fetch.messages.extend(message_flags(attributes)),
        Response::Vanished { uids, .. } => flag_fetch.vanished.extend(uid_ranges(uids)),
        _ => {}
    }
}

/// Records one response of a STORE: the new flags, or the `MODIFIED` code of a failed
/// `UNCHANGEDSINCE` with the UIDs it failed for. imap-proto does not know that code, so it
/// arrives as the text of the tagged OK (or an untagged OK).
pub(crate) fn apply_to_store_outcome(outcome: &mut StoreOutcome, response: &Response<'_>) {
    match response {
        Response::Fetch(_, attributes) => outcome.updated.extend(message_flags(attributes)),
        Response::Done {
            status: Status::Ok,
            outcome: response_outcome,
            ..
        }
        | Response::Data {
            status: Status::Ok,
            outcome: response_outcome,
        } => {
            let text = response_outcome.information.as_deref().unwrap_or_default();
            outcome.modified.extend(modified_uids(text));
        }
        _ => {}
    }
}

/// The UIDs of a `[MODIFIED <set>]` response code at the start of `text` (at most
/// [`MAX_EXPANDED`]: a STORE names far fewer, so a larger set is a broken server's).
fn modified_uids(text: &str) -> Vec<Uid> {
    let Some(rest) = text
        .get(..10)
        .filter(|code| code.eq_ignore_ascii_case("[MODIFIED "))
        .and_then(|_| text.get(10..))
    else {
        return Vec::new();
    };
    let set = rest.split(']').next().unwrap_or_default();
    set.split(',')
        .filter_map(|item| {
            let (start, end) = item.split_once(':').unwrap_or((item, item));
            let (start, end) = (
                start.trim().parse::<u32>().ok()?,
                end.trim().parse::<u32>().ok()?,
            );
            Some((start.min(end)..=start.max(end)).map(Uid))
        })
        .flatten()
        .take(MAX_EXPANDED)
        .collect()
}

/// The most UIDs a set in a response code is expanded to; Hermod's commands name at most a few
/// hundred messages.
const MAX_EXPANDED: usize = 100_000;

/// Where copied or moved messages went (UIDPLUS `COPYUID`, in the tagged OK of COPY or an
/// untagged OK before the expunges of MOVE): (source UID, target UID) in the server's order.
/// Sets of different sizes pair nothing: a wrong pairing would give stored messages the UIDs
/// of others, while no pairing only makes the target download them.
pub(crate) fn copied_uids(response: &Response<'_>) -> Vec<(Uid, Uid)> {
    match response_code(response) {
        Some(ResponseCode::CopyUid(_, sources, targets)) => {
            match (expand(sources), expand(targets)) {
                (Some(sources), Some(targets)) if sources.len() == targets.len() => {
                    sources.into_iter().zip(targets).collect()
                }
                _ => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

/// The UID an appended message got (UIDPLUS `APPENDUID`).
pub(crate) fn appended_uid(response: &Response<'_>) -> Option<Uid> {
    match response_code(response)? {
        ResponseCode::AppendUid(_, uids) => first_uid(uids),
        _ => None,
    }
}

fn response_code<'response>(
    response: &'response Response<'_>,
) -> Option<&'response ResponseCode<'response>> {
    match response {
        Response::Done {
            status: Status::Ok,
            outcome,
            ..
        }
        | Response::Data {
            status: Status::Ok,
            outcome,
        } => outcome.code.as_ref(),
        _ => None,
    }
}

/// Every UID of a UIDPLUS set, in its order; None if there are more than [`MAX_EXPANDED`].
fn expand(members: &[UidSetMember]) -> Option<Vec<Uid>> {
    let count: u64 = members
        .iter()
        .map(|member| match member {
            UidSetMember::Uid(_) => 1,
            UidSetMember::UidRange(range) => {
                u64::from(range.end().saturating_sub(*range.start())) + 1
            }
        })
        .sum();
    if count > MAX_EXPANDED as u64 {
        return None;
    }
    Some(
        members
            .iter()
            .flat_map(|member| match member {
                UidSetMember::Uid(uid) => *uid..=*uid,
                UidSetMember::UidRange(range) => range.clone(),
            })
            .map(Uid)
            .collect(),
    )
}

fn first_uid(members: &[UidSetMember]) -> Option<Uid> {
    members.first().map(|member| match member {
        UidSetMember::Uid(uid) => Uid(*uid),
        UidSetMember::UidRange(range) => Uid(*range.start()),
    })
}

/// The raw message in a `FETCH (UID BODY[])` response; None for other responses.
pub(crate) fn raw_message(response: &Response<'_>) -> Option<RawMessage> {
    fetched_section(response, |attribute| match attribute {
        AttributeValue::BodySection {
            section: None,
            data: Some(data),
            ..
        }
        | AttributeValue::Rfc822(Some(data)) => Some(data.to_vec()),
        _ => None,
    })
}

/// The header in a `FETCH (UID BODY[HEADER])` response (as the bytes of a [`RawMessage`]);
/// None for other responses.
pub(crate) fn header_message(response: &Response<'_>) -> Option<RawMessage> {
    fetched_section(response, |attribute| match attribute {
        AttributeValue::BodySection {
            section: Some(SectionPath::Full(MessageSection::Header)),
            data: Some(data),
            ..
        }
        | AttributeValue::Rfc822Header(Some(data)) => Some(data.to_vec()),
        _ => None,
    })
}

/// The UID, INTERNALDATE and the bytes `section` picks of a FETCH response.
fn fetched_section(
    response: &Response<'_>,
    section: impl Fn(&AttributeValue<'_>) -> Option<Vec<u8>>,
) -> Option<RawMessage> {
    let Response::Fetch(_, attributes) = response else {
        return None;
    };
    let uid = fetched_uid(attributes)?;
    let bytes = attributes.iter().find_map(section)?;
    let internal_date = attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::InternalDate(date_time) => parse_internal_date(date_time),
        _ => None,
    });
    Some(RawMessage {
        uid,
        internal_date,
        bytes,
    })
}

/// The size in a `FETCH (UID RFC822.SIZE)` response; None for other responses.
pub(crate) fn message_size(response: &Response<'_>) -> Option<MessageSize> {
    let Response::Fetch(_, attributes) = response else {
        return None;
    };
    let uid = fetched_uid(attributes)?;
    let size = attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::Rfc822Size(size) => Some(*size),
        _ => None,
    })?;
    let internal_date = attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::InternalDate(date_time) => parse_internal_date(date_time),
        _ => None,
    });
    Some(MessageSize {
        uid,
        size,
        internal_date,
    })
}

/// Parses an IMAP `date-time` such as `17-Jul-1996 02:44:25 -0700` (the day may be
/// space-padded) into Unix seconds.
fn parse_internal_date(date_time: &str) -> Option<i64> {
    jiff::fmt::strtime::parse("%d-%b-%Y %H:%M:%S %z", date_time.trim())
        .and_then(|parsed| parsed.to_timestamp())
        .ok()
        .map(jiff::Timestamp::as_second)
}

/// The capability names in a `CAPABILITY` response.
pub(crate) fn capability_names(response: &Response<'_>) -> Vec<String> {
    let Response::Capabilities(capabilities) = response else {
        return Vec::new();
    };
    capabilities
        .iter()
        .map(|capability| match capability {
            Capability::Imap4rev1 => "IMAP4REV1".to_owned(),
            Capability::Auth(mechanism) => format!("AUTH={mechanism}"),
            Capability::Atom(name) => name.to_string(),
        })
        .collect()
}

/// A LIST entry as mailbox info.
pub(crate) fn mailbox_info(name: &Name) -> MailboxInfo {
    mailbox_info_from_parts(name.name(), name.delimiter(), name.attributes())
}

fn mailbox_info_from_parts(
    name: &str,
    delimiter: Option<&str>,
    attributes: &[NameAttribute<'_>],
) -> MailboxInfo {
    let selectable = !attributes.iter().any(|attribute| match attribute {
        NameAttribute::NoSelect => true,
        NameAttribute::Extension(extension) => extension.eq_ignore_ascii_case("\\NonExistent"),
        _ => false,
    });
    let special_use = attributes.iter().find_map(|attribute| match attribute {
        NameAttribute::All => Some(SpecialUse::All),
        NameAttribute::Archive => Some(SpecialUse::Archive),
        NameAttribute::Drafts => Some(SpecialUse::Drafts),
        NameAttribute::Flagged => Some(SpecialUse::Flagged),
        NameAttribute::Junk => Some(SpecialUse::Junk),
        NameAttribute::Sent => Some(SpecialUse::Sent),
        NameAttribute::Trash => Some(SpecialUse::Trash),
        NameAttribute::Extension(extension) if extension.eq_ignore_ascii_case("\\Important") => {
            Some(SpecialUse::Important)
        }
        _ => None,
    });
    MailboxInfo {
        name: name.to_owned(),
        display_name: crate::display_mailbox_name(name),
        delimiter: delimiter.map(ToOwned::to_owned),
        selectable,
        special_use,
    }
}

/// UID, flags and modseq of a FETCH response; None if it carries no UID or no flags
/// (e.g. an unsolicited FETCH of something else).
/// The most flags kept of one message; a server sending more is broken or hostile (a message
/// has a few, and keywords are rare).
pub(crate) const MAX_FLAGS: usize = 100;

fn message_flags(attributes: &[AttributeValue<'_>]) -> Option<MessageFlags> {
    let uid = fetched_uid(attributes)?;
    let flags = attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::Flags(flags) => Some(
            flags
                .iter()
                .take(MAX_FLAGS)
                .map(ToString::to_string)
                .collect(),
        ),
        _ => None,
    })?;
    let modseq = attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::ModSeq(modseq) => Some(ModSeq(*modseq)),
        _ => None,
    });
    Some(MessageFlags { uid, flags, modseq })
}

fn fetched_uid(attributes: &[AttributeValue<'_>]) -> Option<Uid> {
    attributes.iter().find_map(|attribute| match attribute {
        AttributeValue::Uid(uid) => Some(Uid(*uid)),
        _ => None,
    })
}

fn uid_ranges(ranges: &[RangeInclusive<u32>]) -> impl Iterator<Item = RangeInclusive<Uid>> + '_ {
    ranges
        .iter()
        .map(|range| Uid(*range.start())..=Uid(*range.end()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Flags;

    fn parse(line: &[u8]) -> Response<'_> {
        Response::parse(line).unwrap().1
    }

    #[test]
    fn internal_dates_become_unix_seconds() {
        assert_eq!(
            parse_internal_date("17-Jul-1996 02:44:25 -0700"),
            Some(837_596_665)
        );
        // The day may be space-padded.
        assert_eq!(
            parse_internal_date(" 7-Jul-1996 02:44:25 +0000"),
            Some(836_707_465)
        );
        assert_eq!(parse_internal_date("not a date"), None);
    }

    #[test]
    fn mailbox_status_from_qresync_examine() {
        let lines: [&[u8]; 7] = [
            b"* 3 EXISTS\r\n",
            b"* OK [PERMANENTFLAGS (\\Seen \\Answered \\*)] Limited\r\n",
            b"* OK [UIDVALIDITY 67890007] UIDs valid\r\n",
            b"* OK [UIDNEXT 600] Predicted next UID\r\n",
            b"* OK [HIGHESTMODSEQ 90060115205545359] Highest\r\n",
            b"* VANISHED (EARLIER) 41,43:116\r\n",
            b"* 2 FETCH (UID 50 FLAGS (\\Seen $Forwarded) MODSEQ (90060115194045000))\r\n",
        ];
        let mut status = MailboxStatus::default();
        for line in lines {
            apply_to_mailbox_status(&mut status, &parse(line));
        }
        assert_eq!(
            status,
            MailboxStatus {
                uid_validity: Some(UidValidity(67_890_007)),
                uid_next: Some(Uid(600)),
                highest_modseq: Some(ModSeq(90_060_115_205_545_359)),
                message_count: 3,
                vanished: vec![Uid(41)..=Uid(41), Uid(43)..=Uid(116)],
                changed: vec![MessageFlags {
                    uid: Uid(50),
                    flags: ["\\Seen", "$Forwarded"].into_iter().collect(),
                    modseq: Some(ModSeq(90_060_115_194_045_000)),
                }],
                permanent_flags: Some(["\\Seen", "\\Answered", "\\*"].into_iter().collect()),
            }
        );
        assert!(status.keeps_flag("\\Answered"));
        assert!(status.keeps_flag("$Forwarded"));
        assert!(!status.keeps_flag("\\Flagged"));
        let without_keywords = MailboxStatus {
            permanent_flags: Some(["\\Seen"].into_iter().collect()),
            ..MailboxStatus::default()
        };
        assert!(!without_keywords.keeps_flag("$Forwarded"));
        assert!(MailboxStatus::default().keeps_flag("$Forwarded"));
    }

    #[test]
    fn flag_fetch_without_modseq() {
        let mut flag_fetch = FlagFetch::default();
        apply_to_flag_fetch(&mut flag_fetch, &parse(b"* 1 FETCH (UID 7 FLAGS ())\r\n"));
        apply_to_flag_fetch(&mut flag_fetch, &parse(b"* 4 EXISTS\r\n"));
        assert_eq!(
            flag_fetch.messages,
            [MessageFlags {
                uid: Uid(7),
                flags: Flags::default(),
                modseq: None,
            }]
        );
        assert_eq!(flag_fetch.vanished, Vec::new());
    }

    #[test]
    fn fetch_without_uid_is_ignored() {
        let mut flag_fetch = FlagFetch::default();
        apply_to_flag_fetch(&mut flag_fetch, &parse(b"* 1 FETCH (FLAGS (\\Seen))\r\n"));
        assert_eq!(flag_fetch.messages, Vec::new());
    }

    #[test]
    fn copy_and_append_uids_from_uidplus_codes() {
        let copied = parse(b"A3 OK [COPYUID 38505 304,319:320 3956:3958] Done\r\n");
        assert_eq!(
            copied_uids(&copied),
            [
                (Uid(304), Uid(3956)),
                (Uid(319), Uid(3957)),
                (Uid(320), Uid(3958))
            ]
        );
        let moved = parse(b"* OK [COPYUID 432432 42 7] Moved\r\n");
        assert_eq!(copied_uids(&moved), [(Uid(42), Uid(7))]);
        let appended = parse(b"A4 OK [APPENDUID 38505 3955] APPEND completed\r\n");
        assert_eq!(appended_uid(&appended), Some(Uid(3955)));
        assert_eq!(copied_uids(&appended), []);
        // A broken server: sets of different sizes, or absurdly large ones, pair nothing.
        let uneven = parse(b"A6 OK [COPYUID 38505 304,319 3956:3958] Done\r\n");
        assert_eq!(copied_uids(&uneven), []);
        let huge = parse(b"A7 OK [COPYUID 38505 1:4294967295 1:4294967295] Done\r\n");
        assert_eq!(copied_uids(&huge), []);
        assert_eq!(appended_uid(&parse(b"A5 OK done\r\n")), None);
    }

    #[test]
    fn store_outcome_records_flags_and_conflicts() {
        let mut outcome = StoreOutcome::default();
        apply_to_store_outcome(
            &mut outcome,
            &parse(b"* 4 FETCH (UID 9 FLAGS (\\Seen) MODSEQ (320))\r\n"),
        );
        apply_to_store_outcome(&mut outcome, &parse(b"A6 OK Store completed\r\n"));
        assert_eq!(outcome.modified, []);
        assert_eq!(outcome.updated[0].modseq, Some(ModSeq(320)));
        apply_to_store_outcome(
            &mut outcome,
            &parse(b"A7 OK [MODIFIED 9,12:13] Conditional STORE failed\r\n"),
        );
        assert_eq!(outcome.modified, [Uid(9), Uid(12), Uid(13)]);
        let mut huge = StoreOutcome::default();
        apply_to_store_outcome(
            &mut huge,
            &parse(b"A8 OK [MODIFIED 1:4294967295] Conditional STORE failed\r\n"),
        );
        assert_eq!(huge.modified.len(), MAX_EXPANDED);
    }

    #[test]
    fn message_size_from_size_fetch() {
        let response = parse(b"* 3 FETCH (UID 12 RFC822.SIZE 4711)\r\n");
        assert_eq!(
            message_size(&response),
            Some(MessageSize {
                uid: Uid(12),
                size: 4711,
                internal_date: None,
            })
        );
        let dated = parse(
            b"* 3 FETCH (UID 12 RFC822.SIZE 4711 INTERNALDATE \"17-Jul-1996 02:44:25 -0700\")\r\n",
        );
        assert_eq!(
            message_size(&dated).and_then(|size| size.internal_date),
            Some(837_596_665)
        );
        let flags = parse(b"* 3 FETCH (UID 12 FLAGS (\\Seen))\r\n");
        assert_eq!(message_size(&flags), None);
    }

    #[test]
    fn raw_message_from_body_fetch() {
        let response = parse(
            b"* 1 FETCH (UID 9 INTERNALDATE \" 7-Jul-1996 02:44:25 -0700\" BODY[] {11}\r\n\
              Subject: x\n)\r\n",
        );
        assert_eq!(
            raw_message(&response),
            Some(RawMessage {
                uid: Uid(9),
                internal_date: Some(836_732_665),
                bytes: b"Subject: x\n".to_vec(),
            })
        );
    }

    /// A message's flags are capped: a hostile server cannot fill memory with keywords.
    #[test]
    fn flags_of_a_message_are_capped() {
        let keywords: Vec<String> = (0..MAX_FLAGS + 50).map(|n| format!("k{n}")).collect();
        let line = format!("* 1 FETCH (UID 9 FLAGS ({}))\r\n", keywords.join(" "));
        let mut flag_fetch = FlagFetch::default();
        apply_to_flag_fetch(&mut flag_fetch, &parse(line.as_bytes()));
        assert_eq!(flag_fetch.messages[0].flags.iter().count(), MAX_FLAGS);
    }

    #[test]
    fn header_from_header_fetch() {
        let response = parse(b"* 1 FETCH (UID 9 BODY[HEADER] {14}\r\nSubject: x\r\n\r\n)\r\n");
        assert_eq!(
            header_message(&response).map(|message| message.bytes),
            Some(b"Subject: x\r\n\r\n".to_vec())
        );
        assert_eq!(raw_message(&response), None);
    }

    #[test]
    fn raw_message_without_internal_date() {
        let response = parse(b"* 1 FETCH (UID 9 BODY[] {11}\r\nSubject: x\n)\r\n");
        let message = raw_message(&response).unwrap();
        assert_eq!(message.internal_date, None);
    }

    #[test]
    fn mailbox_info_decodes_name_and_attributes() {
        let attributes = [
            NameAttribute::Drafts,
            NameAttribute::Extension("\\HasNoChildren".into()),
        ];
        let info = mailbox_info_from_parts("Entw&APw-rfe", Some("/"), &attributes);
        assert_eq!(
            info,
            MailboxInfo {
                name: "Entw&APw-rfe".to_owned(),
                display_name: "Entwürfe".to_owned(),
                delimiter: Some("/".to_owned()),
                selectable: true,
                special_use: Some(SpecialUse::Drafts),
            }
        );
    }

    /// Gmail's view of mail that is in other folders too, whatever language names it.
    #[test]
    fn important_is_known_by_its_attribute() {
        let attributes = [
            NameAttribute::Extension("\\HasNoChildren".into()),
            NameAttribute::Extension("\\Important".into()),
        ];
        let info = mailbox_info_from_parts("[Gmail]/Wichtig", Some("/"), &attributes);
        assert_eq!(info.special_use, Some(SpecialUse::Important));
    }

    #[test]
    fn noselect_and_nonexistent_are_not_selectable() {
        let noselect = mailbox_info_from_parts("a", None, &[NameAttribute::NoSelect]);
        let nonexistent = mailbox_info_from_parts(
            "b",
            None,
            &[NameAttribute::Extension("\\NonExistent".into())],
        );
        assert!(!noselect.selectable);
        assert!(!nonexistent.selectable);
    }

    #[test]
    fn capability_names_are_listed() {
        let response = parse(b"* CAPABILITY IMAP4rev1 AUTH=PLAIN IDLE QRESYNC\r\n");
        let capabilities = crate::ServerCapabilities::new(capability_names(&response));
        assert!(capabilities.has("imap4rev1"));
        assert!(capabilities.has("AUTH=PLAIN"));
        assert!(capabilities.has("QRESYNC"));
    }
}
