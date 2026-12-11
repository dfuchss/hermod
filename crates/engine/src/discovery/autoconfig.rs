//! Thunderbird's autoconfig format (`config-v1.1.xml`), read from untrusted sources: the
//! address's domain, a redirect target, Thunderbird's provider database.
//!
//! The parser (`quick-xml`) never reads a DTD; a document that has one is refused, and so is
//! any entity other than the five predefined ones and character references. Unknown elements
//! are skipped; a server entry with a missing or wrong field (no host, a port that is not a
//! number, an unknown socket type) is dropped, not guessed. Only `%EMAILADDRESS%`,
//! `%EMAILLOCALPART%` and `%EMAILDOMAIN%` are filled in.

use super::address::MailAddress;
use hermod_protocol::MailProtocol;
use quick_xml::Reader;
use quick_xml::XmlVersion;
use quick_xml::events::{BytesStart, Event};

/// The deepest nesting read; real files have four levels.
const MAX_DEPTH: usize = 16;
/// The most server entries kept per kind.
const MAX_SERVERS: usize = 16;
/// The longest text of one field.
const MAX_FIELD: usize = 1024;

/// Why a document is not a usable autoconfig file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub(crate) enum AutoconfigError {
    #[error("the file has a DTD")]
    Dtd,
    #[error("the file uses the entity &{0};")]
    Entity(String),
    #[error("the file is not UTF-8")]
    Encoding,
    #[error("the file is not an autoconfig file")]
    NotAutoconfig,
    #[error("the file nests too deeply")]
    TooDeep,
    #[error("the file is not valid XML: {0}")]
    Xml(String),
}

/// How a server's connection is secured, as the file says.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Socket {
    Tls,
    StartTls,
    Plain,
}

/// The sign-in methods of a server that matter here.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Authentication {
    /// `password-cleartext` (over TLS), or no `<authentication>` at all.
    pub password: bool,
    pub oauth2: bool,
}

/// A server entry, its fields as the file wrote them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ServerEntry {
    pub protocol: MailProtocol,
    pub host: String,
    pub port: u16,
    pub socket: Socket,
    /// With placeholders; None if the file has none.
    pub username: Option<String>,
    pub authentication: Authentication,
}

/// A CardDAV or CalDAV server of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct DavEntry {
    pub url: String,
    pub username: Option<String>,
}

/// What an autoconfig file says.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ProviderConfig {
    pub name: Option<String>,
    /// The `<domain>`s the provider serves.
    pub domains: Vec<String>,
    pub incoming: Vec<ServerEntry>,
    pub outgoing: Vec<ServerEntry>,
    pub dav: Vec<DavEntry>,
}

/// A server entry while it is read.
#[derive(Default)]
struct Draft {
    protocol: Option<MailProtocol>,
    host: Option<String>,
    port: Option<String>,
    socket: Option<String>,
    username: Option<String>,
    methods: Vec<String>,
    url: Option<String>,
}

impl Draft {
    fn new(protocol: Option<MailProtocol>) -> Self {
        Self {
            protocol,
            ..Self::default()
        }
    }

    fn server(self) -> Option<ServerEntry> {
        let protocol = self.protocol?;
        let host = self.host.filter(|host| !host.is_empty())?;
        let port = self.port?.parse::<u16>().ok().filter(|port| *port != 0)?;
        let socket = match self.socket?.to_ascii_lowercase().as_str() {
            "ssl" | "tls" => Socket::Tls,
            "starttls" => Socket::StartTls,
            "plain" => Socket::Plain,
            _ => return None,
        };
        let authentication = if self.methods.is_empty() {
            Authentication {
                password: true,
                oauth2: false,
            }
        } else {
            let has = |name: &str| {
                self.methods
                    .iter()
                    .any(|method| method.eq_ignore_ascii_case(name))
            };
            Authentication {
                password: has("password-cleartext") || has("plain"),
                oauth2: has("OAuth2"),
            }
        };
        Some(ServerEntry {
            protocol,
            host,
            port,
            socket,
            username: self.username,
            authentication,
        })
    }

    fn dav(self) -> Option<DavEntry> {
        Some(DavEntry {
            url: self.url.filter(|url| !url.is_empty())?,
            username: self.username,
        })
    }
}

/// Which entry an element starts.
enum Opened {
    Incoming,
    Outgoing,
    Dav,
}

/// The reader's state: the open elements, the entry being read and the text of the current
/// element.
struct Parser {
    path: Vec<String>,
    draft: Option<(Opened, Draft)>,
    text: String,
    config: ProviderConfig,
}

/// Reads an autoconfig file.
pub(crate) fn parse(bytes: &[u8]) -> Result<ProviderConfig, AutoconfigError> {
    let text = std::str::from_utf8(bytes).map_err(|_| AutoconfigError::Encoding)?;
    let mut reader = Reader::from_str(text);
    let mut parser = Parser {
        path: Vec::new(),
        draft: None,
        text: String::new(),
        config: ProviderConfig::default(),
    };
    let mut seen_root = false;
    loop {
        let event = reader
            .read_event()
            .map_err(|error| AutoconfigError::Xml(error.to_string()))?;
        match event {
            Event::DocType(_) => return Err(AutoconfigError::Dtd),
            Event::Start(start) => {
                seen_root |= parser.open(&start)?;
            }
            Event::Empty(start) => {
                seen_root |= parser.open(&start)?;
                parser.close();
            }
            Event::End(_) => parser.close(),
            Event::Text(text) => parser.push(&text.xml10_content()),
            Event::CData(data) => parser.push(&data.xml10_content()),
            Event::GeneralRef(reference) => {
                let character = match reference.resolve_char_ref() {
                    Ok(Some(character)) => character.to_string(),
                    Ok(None) => predefined(&reference.xml10_content())?.to_owned(),
                    Err(error) => return Err(AutoconfigError::Xml(error.to_string())),
                };
                parser.push(&character);
            }
            Event::Eof => break,
            Event::Decl(_) | Event::Comment(_) | Event::PI(_) => {}
        }
    }
    if seen_root {
        Ok(parser.config)
    } else {
        Err(AutoconfigError::NotAutoconfig)
    }
}

/// The five entities XML predefines; every other one is refused (there is no DTD to define
/// it, and none is read).
fn predefined(name: &str) -> Result<&'static str, AutoconfigError> {
    match name {
        "amp" => Ok("&"),
        "lt" => Ok("<"),
        "gt" => Ok(">"),
        "quot" => Ok("\""),
        "apos" => Ok("'"),
        other => Err(AutoconfigError::Entity(other.chars().take(64).collect())),
    }
}

fn attribute(start: &BytesStart<'_>, name: &str) -> Option<String> {
    start
        .attributes()
        .flatten()
        .find(|attribute| attribute.key.local_name().as_ref() == name)
        .and_then(|attribute| attribute.normalized_value(XmlVersion::Implicit1_0).ok())
        .map(|value| value.trim().to_ascii_lowercase())
}

impl Parser {
    /// Opens an element; true if it is the root `clientConfig`.
    fn open(&mut self, start: &BytesStart<'_>) -> Result<bool, AutoconfigError> {
        let name = start.local_name().as_ref().to_owned();
        if self.path.is_empty() && name != "clientConfig" {
            return Err(AutoconfigError::NotAutoconfig);
        }
        if self.path.len() >= MAX_DEPTH {
            return Err(AutoconfigError::TooDeep);
        }
        let parent = self.path.last().map(String::as_str);
        let in_provider = matches!(parent, Some("emailProvider" | "clientConfig"));
        if self.draft.is_none() && in_provider {
            let kind = attribute(start, "type");
            self.draft = match (name.as_str(), kind.as_deref()) {
                ("incomingServer", Some("imap")) => {
                    Some((Opened::Incoming, Draft::new(Some(MailProtocol::Imap))))
                }
                ("incomingServer", Some("pop3")) => {
                    Some((Opened::Incoming, Draft::new(Some(MailProtocol::Pop3))))
                }
                // Other kinds (Exchange, JMAP) are read and dropped.
                ("incomingServer", _) => Some((Opened::Incoming, Draft::new(None))),
                ("outgoingServer", Some("smtp")) => {
                    Some((Opened::Outgoing, Draft::new(Some(MailProtocol::Smtp))))
                }
                ("outgoingServer", _) => Some((Opened::Outgoing, Draft::new(None))),
                ("addressBook" | "calendar", _) => Some((Opened::Dav, Draft::new(None))),
                _ => None,
            };
        }
        self.path.push(name);
        self.text.clear();
        Ok(self.path.len() == 1)
    }

    fn push(&mut self, text: &str) {
        if self.text.len() + text.len() <= MAX_FIELD {
            self.text.push_str(text);
        }
    }

    fn close(&mut self) {
        let Some(name) = self.path.pop() else {
            return;
        };
        let text = std::mem::take(&mut self.text).trim().to_owned();
        let parent = self.path.last().map(String::as_str);
        if let Some((_, draft)) = &mut self.draft
            && matches!(
                parent,
                Some("incomingServer" | "outgoingServer" | "addressBook" | "calendar")
            )
        {
            match name.as_str() {
                "hostname" => draft.host = Some(text.to_ascii_lowercase()),
                "port" => draft.port = Some(text),
                "socketType" => draft.socket = Some(text),
                "username" => draft.username = Some(text),
                "authentication" => draft.methods.push(text),
                "serverURL" => draft.url = Some(text),
                _ => {}
            }
            return;
        }
        match (name.as_str(), parent) {
            ("domain", Some("emailProvider")) if !text.is_empty() => {
                self.config.domains.push(text.to_ascii_lowercase());
            }
            ("displayName", Some("emailProvider")) if !text.is_empty() => {
                self.config.name = Some(text);
            }
            ("incomingServer" | "outgoingServer" | "addressBook" | "calendar", _) => {
                self.finish_entry();
            }
            _ => {}
        }
    }

    fn finish_entry(&mut self) {
        let Some((opened, draft)) = self.draft.take() else {
            return;
        };
        let config = &mut self.config;
        match opened {
            Opened::Incoming if config.incoming.len() < MAX_SERVERS => {
                config.incoming.extend(draft.server());
            }
            Opened::Outgoing if config.outgoing.len() < MAX_SERVERS => {
                config.outgoing.extend(draft.server());
            }
            Opened::Dav if config.dav.len() < MAX_SERVERS => config.dav.extend(draft.dav()),
            _ => {}
        }
    }
}

/// `template` with the three placeholders filled in, in one pass (values are never read as
/// placeholders); None if another `%NAME%` placeholder is in it (its value is unknown, so the
/// field is left to the user).
pub(crate) fn substitute(template: &str, address: &MailAddress) -> Option<String> {
    let mut filled = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('%') {
        filled.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let name = after.find('%').map(|end| &after[..end]).filter(|name| {
            !name.is_empty()
                && name
                    .chars()
                    .all(|character| character.is_ascii_uppercase() || character == '_')
        });
        let Some(name) = name else {
            filled.push('%');
            rest = after;
            continue;
        };
        match name {
            "EMAILADDRESS" => filled.push_str(&address.address()),
            "EMAILLOCALPART" => filled.push_str(&address.local),
            "EMAILDOMAIN" => filled.push_str(&address.domain),
            _ => return None,
        }
        rest = &after[name.len() + 1..];
    }
    filled.push_str(rest);
    Some(filled)
}

#[cfg(test)]
mod tests;
