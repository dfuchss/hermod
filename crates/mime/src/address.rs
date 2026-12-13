use hermod_protocol::HeaderMailbox;
use mail_parser::AddressList;

/// The entries of the list, split (groups are flattened), as [`format_list`] joins them.
pub(crate) fn mailboxes(list: Option<AddressList<'_>>) -> Vec<HeaderMailbox> {
    let Some(list) = list else {
        return Vec::new();
    };
    list.mailboxes()
        .filter_map(|mailbox| {
            let name = mailbox
                .name()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_owned);
            let address = mailbox.address().map(str::to_owned);
            (name.is_some() || address.is_some()).then_some(HeaderMailbox { name, address })
        })
        .collect()
}

/// `Name <address>` entries (or just the address), comma-separated; groups are flattened.
pub(crate) fn format_list(list: Option<AddressList<'_>>) -> Option<String> {
    let entries: Vec<String> = list?
        .mailboxes()
        .filter_map(|mailbox| format_mailbox(mailbox.name(), mailbox.address()))
        .collect();
    (!entries.is_empty()).then(|| entries.join(", "))
}

fn format_mailbox(name: Option<&str>, address: Option<&str>) -> Option<String> {
    match (name.map(str::trim).filter(|name| !name.is_empty()), address) {
        (Some(name), Some(address)) if name.contains(',') => {
            Some(format!("\"{}\" <{address}>", name.replace('"', "'")))
        }
        (Some(name), Some(address)) => Some(format!("{name} <{address}>")),
        (None, Some(address)) => Some(address.to_owned()),
        (Some(name), None) => Some(name.to_owned()),
        (None, None) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quote_in_an_encoded_name_keeps_the_entries_apart() {
        let raw =
            b"To: =?utf-8?q?a=22b?= <x@y.org>, Eve <eve@evil.org>\r\nSubject: s\r\n\r\nbody\r\n";
        let message = mail_parser::MessageParser::new().parse(&raw[..]).unwrap();
        let entry = |name: &str, address: &str| HeaderMailbox {
            name: Some(name.to_owned()),
            address: Some(address.to_owned()),
        };
        assert_eq!(
            mailboxes(message.to()),
            [entry("a\"b", "x@y.org"), entry("Eve", "eve@evil.org")]
        );
        assert_eq!(mailboxes(None), Vec::new());
    }
}
