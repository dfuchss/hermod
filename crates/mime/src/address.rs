use mail_parser::AddressList;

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
