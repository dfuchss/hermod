//! The accounts file (TOML, server settings only; passwords live in the keyring) and the
//! platform directories.

use crate::error::Error;
use hermod_core::AccountId;
use hermod_dav::collection_key;
use hermod_imap::{Security, ServerAddress};
pub use hermod_protocol::AutocryptMode;
use hermod_protocol::DavCollectionKind as CollectionKind;
use hermod_protocol::{CalendarOverride, InvitationsBy};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// Directory name under the platform config and data directories; the Tauri identifier, so
/// the app and the CLI share their files.
const APP_DIRECTORY: &str = "org.fuchss.hermod";

/// How a server connection is secured.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ConnectionSecurity {
    /// TLS from the first byte (IMAP port 993, SMTP 465).
    Tls,
    /// STARTTLS on a plain connection (IMAP port 143, SMTP 587).
    StartTls,
    /// No TLS at all (`security = "insecure-plain-loopback"`), only to a host whose every
    /// address is a loopback address; any other host is refused before a byte is sent. For
    /// local test servers (`scripts/dev-servers.sh`): only the accounts file sets it, never the
    /// app, and the app marks such accounts as insecure local test connections.
    #[serde(rename = "insecure-plain-loopback")]
    InsecurePlainLoopback,
}

/// The IMAP server of an account.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImapServer {
    pub host: String,
    pub port: u16,
    pub security: ConnectionSecurity,
    pub username: String,
}

impl ImapServer {
    pub fn address(&self) -> ServerAddress {
        ServerAddress {
            host: self.host.clone(),
            port: self.port,
            security: match self.security {
                ConnectionSecurity::Tls => Security::ImplicitTls,
                ConnectionSecurity::StartTls => Security::StartTls,
                ConnectionSecurity::InsecurePlainLoopback => Security::InsecurePlainLoopback,
            },
        }
    }
}

/// The POP3 server of an account and what happens to the mail on it. Mail is downloaded into
/// the account's local Inbox; it is only ever deleted on the server once it is stored here.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PopServer {
    pub host: String,
    pub port: u16,
    pub security: ConnectionSecurity,
    pub username: String,
    /// Keep downloaded mail on the server; off deletes it right after it is stored here.
    #[serde(default = "leave_on_server_default")]
    pub leave_on_server: bool,
    /// With `leave_on_server`: delete mail from the server this many days after it was
    /// downloaded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delete_after_days: Option<u32>,
    /// With `leave_on_server`: delete mail from the server once it is deleted here (moved to
    /// Trash or deleted for good).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub delete_when_deleted_locally: bool,
}

fn leave_on_server_default() -> bool {
    true
}

impl PopServer {
    pub fn security(&self) -> hermod_pop::Security {
        match self.security {
            ConnectionSecurity::Tls => hermod_pop::Security::Tls,
            ConnectionSecurity::StartTls => hermod_pop::Security::StartTls,
            ConnectionSecurity::InsecurePlainLoopback => {
                hermod_pop::Security::InsecurePlainLoopback
            }
        }
    }
}

/// Where an account's mail comes from: `[account.imap]` or `[account.pop3]`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Incoming {
    /// Mailboxes on an IMAP server, kept in sync.
    #[serde(rename = "imap")]
    Imap(ImapServer),
    /// Mail downloaded from a POP3 server into local mailboxes.
    #[serde(rename = "pop3")]
    Pop3(PopServer),
}

/// The SMTP submission server of an account. It logs in with the account's (IMAP or POP3)
/// password.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmtpServer {
    pub host: String,
    pub port: u16,
    pub security: ConnectionSecurity,
    pub username: String,
}

impl SmtpServer {
    pub fn address(&self) -> hermod_smtp::SmtpServer {
        hermod_smtp::SmtpServer {
            host: self.host.clone(),
            port: self.port,
            security: match self.security {
                ConnectionSecurity::Tls => hermod_smtp::Security::ImplicitTls,
                ConnectionSecurity::StartTls => hermod_smtp::Security::StartTls,
                ConnectionSecurity::InsecurePlainLoopback => {
                    hermod_smtp::Security::InsecurePlainLoopback
                }
            },
        }
    }
}

/// Who the account's mail is from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sender {
    /// Display name, e.g. `Ada Lovelace`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub email: String,
}

/// `OpenPGP` settings of an account (`[account.openpgp]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct OpenPgpSettings {
    /// Fingerprint of the own key that signs (and that encrypted mail is also encrypted to);
    /// without it, the only secret key with a user ID for the sender address is used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signing_key: Option<String>,
    /// New messages start signed.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_by_default: bool,
    /// New messages start encrypted.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub encrypt_by_default: bool,
    /// Autocrypt (`autocrypt = "off" | "on" | "mutual"`, default on).
    #[serde(default)]
    pub autocrypt: AutocryptMode,
}

/// How received mail's sending domain is checked (`[account.authentication]`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuthenticationSettings {
    /// Check DKIM signatures and DMARC of received mail (default: on). The DNS lookups tell
    /// the resolver which domains send mail here, as for every mail client that checks DKIM.
    #[serde(default = "enabled")]
    pub check_dkim: bool,
    /// The authserv-id of the account's own receiving server: only its
    /// `Authentication-Results` are shown and trusted. Without it none are (Hermod's own
    /// DKIM/DMARC check still runs): a server that adds no field of its own would pass the
    /// sender's forged one on at the top.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authserv_id: Option<String>,
}

impl Default for AuthenticationSettings {
    fn default() -> Self {
        Self {
            check_dkim: true,
            authserv_id: None,
        }
    }
}

impl AuthenticationSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

impl OpenPgpSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// S/MIME settings of an account (`[account.smime]`).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SmimeSettings {
    /// Fingerprint of the own certificate that signs (and that encrypted mail is also encrypted
    /// to); without it, the only usable certificate with a secret key for the sender address.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub certificate: Option<String>,
    /// New messages use S/MIME rather than `OpenPGP` (when the recipients do not decide it).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub preferred: bool,
    /// New messages start signed (when S/MIME is used).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sign_by_default: bool,
    /// New messages start encrypted (when S/MIME is used).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub encrypt_by_default: bool,
    /// Whether certificates are checked for revocation: `offline` (the default; verdicts say
    /// "revocation not checked") or `online` (CRLs fetched by dirmngr, which tells the CA whose
    /// mail is read and can be slow).
    #[serde(default)]
    pub revocation: hermod_gpg::RevocationChecks,
}

impl SmimeSettings {
    fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// One mail account. Without `smtp` and `sender` it can read mail but not send it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountConfig {
    pub id: AccountId,
    #[serde(flatten)]
    pub incoming: Incoming,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub smtp: Option<SmtpServer>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sender: Option<Sender>,
    #[serde(default, skip_serializing_if = "OpenPgpSettings::is_default")]
    pub openpgp: OpenPgpSettings,
    #[serde(default, skip_serializing_if = "SmimeSettings::is_default")]
    pub smime: SmimeSettings,
    #[serde(default, skip_serializing_if = "AuthenticationSettings::is_default")]
    pub authentication: AuthenticationSettings,
    /// The calendar the answers to this account's invitations go to; none: the default
    /// calendar. Keyed like the collection choices of a DAV account (by account and URL).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invitation_calendar: Option<hermod_protocol::AccountCalendar>,
}

impl AccountConfig {
    /// The POP3 server, if the account is a POP3 account (its mailboxes are all local).
    pub fn pop3(&self) -> Option<&PopServer> {
        match &self.incoming {
            Incoming::Pop3(server) => Some(server),
            Incoming::Imap(_) => None,
        }
    }

    /// Its mail is local (POP3): no server keeps it for Hermod to fetch again.
    pub fn incoming_is_local(&self) -> bool {
        self.pop3().is_some()
    }

    /// The user name on the incoming server.
    pub fn username(&self) -> &str {
        match &self.incoming {
            Incoming::Imap(server) => &server.username,
            Incoming::Pop3(server) => &server.username,
        }
    }

    /// The incoming server's host.
    pub fn host(&self) -> &str {
        match &self.incoming {
            Incoming::Imap(server) => &server.host,
            Incoming::Pop3(server) => &server.host,
        }
    }

    /// Whether a server of the account is reached without TLS (an insecure local test
    /// connection, [`ConnectionSecurity::InsecurePlainLoopback`]).
    pub fn insecure_local_test(&self) -> bool {
        let incoming = match &self.incoming {
            Incoming::Imap(server) => server.security,
            Incoming::Pop3(server) => server.security,
        };
        std::iter::once(incoming)
            .chain(self.smtp.as_ref().map(|smtp| smtp.security))
            .any(|security| security == ConnectionSecurity::InsecurePlainLoopback)
    }
}

/// A DAV account (`[[dav]]`, e.g. Nextcloud): its address books (`CardDAV`) are synced for
/// recipient autocomplete, its calendars (`CalDAV`) for the agenda and invitations. One login
/// (HTTP Basic; for Nextcloud an app password) serves both. Its id is unique among all
/// accounts, mail and DAV, and names its password in the keyring.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DavAccountConfig {
    pub id: AccountId,
    /// `https://` only (a bare host name, `cloud.example.org`, is taken as `https://` plus it;
    /// an `http://` address is refused): the server (discovered through `/.well-known/carddav` and
    /// `/.well-known/caldav`), the DAV root (e.g. `https://cloud.example.org/remote.php/dav`)
    /// or a home set.
    pub url: String,
    pub username: String,
    /// Sync the address books.
    #[serde(default = "enabled")]
    pub contacts: bool,
    /// Sync the calendars.
    #[serde(default = "enabled")]
    pub calendars: bool,
    /// Also plain `http://` to this computer (`localhost`, `127.0.0.1`, `::1`): for local
    /// test servers (`scripts/dev-servers.sh`). Only the accounts file sets it, never the app,
    /// and the app marks such accounts as insecure local test connections.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub insecure_plain_loopback: bool,
    /// Which of its address books and calendars are synced, and the defaults for new contacts
    /// and events (`[dav.collections]`).
    #[serde(default, skip_serializing_if = "DavCollections::is_empty")]
    pub collections: DavCollections,
    /// Who sends the invitations and answers of its calendars (`invitations_by = "hermod"` or
    /// `"server"`); by default the server if it schedules, else Hermod.
    #[serde(default, skip_serializing_if = "InvitationsBy::is_automatic")]
    pub invitations_by: InvitationsBy,
}

impl DavAccountConfig {
    /// Whether `other` reaches the same data: the same server (host, in any case and with or
    /// without its final dot, and port) and the same user. URLs are compared as the account
    /// stores them ([`crate::normalized_url`]: a bare host name is an `https://` address);
    /// unreadable ones as written.
    ///
    /// The path does not count, on purpose: the root, the DAV root or a home set of one server
    /// find the same collections for the same user, so a path change keeps the stored contacts
    /// and events and the choice of collections. Should the new path find others, the next
    /// sync removes what is no longer listed and adds what is, like any change on the server.
    pub fn same_server(&self, other: &Self) -> bool {
        self.username == other.username && server_of(&self.url) == server_of(&other.url)
    }
}

/// The host and port of a URL, or the URL itself if it names none.
fn server_of(url: &str) -> (String, Option<u16>) {
    match url::Url::parse(&crate::normalized_url(url)) {
        Ok(parsed) if parsed.host_str().is_some() => (
            parsed
                .host_str()
                .unwrap_or_default()
                .trim_end_matches('.')
                .to_ascii_lowercase(),
            parsed.port_or_known_default(),
        ),
        _ => (url.trim().to_owned(), None),
    }
}

/// The user's choices among the address books and calendars of a DAV account, by their URL as
/// the server lists them (the href, stable while the collection exists; names change), kept
/// and compared as [`collection_key`]s: the path, percent-encoding normalised, without a
/// trailing `/`. A
/// collection not named here is synced: a new one is synced as before there was a choice.
/// The choices live with the account (not in the store, which is a copy of the server's data
/// that can be rebuilt), so they survive a new store and travel with exported settings.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DavCollections {
    /// Address books not synced: Hermod keeps nothing of them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsynced_address_books: Vec<String>,
    /// Calendars not synced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsynced_calendars: Vec<String>,
    /// The address book new contacts go to; it counts only while it is synced and writable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_address_book: Option<String>,
    /// The calendar new events go to; it counts only while it is synced and writable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_calendar: Option<String>,
    /// The user's own settings of calendars, by href (`[dav.collections.calendar_overrides.
    /// "<href>"]`): read-only in Hermod, a colour and a name instead of the server's. Kept
    /// here only, never sent to the server, and no sync changes them; none is written empty.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub calendar_overrides: BTreeMap<String, CalendarOverride>,
}

impl DavCollections {
    /// Nothing chosen: everything is synced and there are no defaults.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }

    /// The user's own settings of the calendar `href` (empty: none).
    pub fn calendar_override(&self, href: &str) -> CalendarOverride {
        self.calendar_overrides
            .get(&collection_key(href))
            .cloned()
            .unwrap_or_default()
    }

    /// Sets the user's own settings of the calendar `href`, cleaned (`cleaned_override`);
    /// empty ones are removed.
    pub fn set_calendar_override(&mut self, href: &str, settings: CalendarOverride) {
        let key = collection_key(href);
        let settings = cleaned_override(settings);
        if settings.is_empty() {
            self.calendar_overrides.remove(&key);
        } else {
            self.calendar_overrides.insert(key, settings);
        }
    }

    /// Whether Hermod writes into the collection `href` of `kind`, which the server lists as
    /// `server_read_only` or not: the server lets the user, and (a calendar) the user did not
    /// make it read-only in Hermod. The one test of what can take new or changed items (the
    /// defaults, the calendar for invitations, saving, moving).
    pub fn writable(&self, kind: CollectionKind, href: &str, server_read_only: bool) -> bool {
        !server_read_only
            && (kind != CollectionKind::Calendar || !self.calendar_override(href).read_only)
    }

    /// The choices with every href as its [`collection_key`], each once (as written by hand
    /// or by an older Hermod, or imported). Done when the file is read and before each save,
    /// so the choices compare by `==` with the key of an href.
    pub(crate) fn normalise(&mut self) {
        for unsynced in [
            &mut self.unsynced_address_books,
            &mut self.unsynced_calendars,
        ] {
            let mut keys: Vec<String> = Vec::with_capacity(unsynced.len());
            for key in unsynced.drain(..).map(|href| collection_key(&href)) {
                if !keys.contains(&key) {
                    keys.push(key);
                }
            }
            *unsynced = keys;
        }
        for default in [&mut self.default_address_book, &mut self.default_calendar] {
            *default = default.as_deref().map(collection_key);
        }
        let overrides = std::mem::take(&mut self.calendar_overrides);
        for (href, settings) in overrides {
            self.set_calendar_override(&href, settings);
        }
    }

    /// Whether the collection `href` of `kind` is synced.
    pub fn syncs(&self, kind: CollectionKind, href: &str) -> bool {
        let key = collection_key(href);
        !self.unsynced(kind).contains(&key)
    }

    /// The unsynced collections of `kind`.
    pub fn unsynced(&self, kind: CollectionKind) -> &[String] {
        match kind {
            CollectionKind::AddressBook => &self.unsynced_address_books,
            CollectionKind::Calendar => &self.unsynced_calendars,
        }
    }

    /// Switches the sync of `href` on or off.
    pub fn set_synced(&mut self, kind: CollectionKind, href: &str, synced: bool) {
        let unsynced = match kind {
            CollectionKind::AddressBook => &mut self.unsynced_address_books,
            CollectionKind::Calendar => &mut self.unsynced_calendars,
        };
        let key = collection_key(href);
        unsynced.retain(|known| *known != key);
        if !synced {
            unsynced.push(key);
        }
    }

    /// The default of `kind` as chosen (it may be off or read-only by now).
    pub fn default_of(&self, kind: CollectionKind) -> Option<&str> {
        match kind {
            CollectionKind::AddressBook => self.default_address_book.as_deref(),
            CollectionKind::Calendar => self.default_calendar.as_deref(),
        }
    }

    /// Whether `href` is the chosen default of `kind` (whatever state it is in).
    pub fn is_chosen_default(&self, kind: CollectionKind, href: &str) -> bool {
        self.default_of(kind)
            .is_some_and(|chosen| chosen == collection_key(href))
    }

    /// Chooses the default of `kind` (None: no default).
    pub fn set_default(&mut self, kind: CollectionKind, href: Option<&str>) {
        let slot = match kind {
            CollectionKind::AddressBook => &mut self.default_address_book,
            CollectionKind::Calendar => &mut self.default_calendar,
        };
        *slot = href.map(collection_key);
    }
}

/// The user's settings of a calendar as kept: the name trimmed (blank: none), the colour as
/// `#rrggbb` (from `#RRGGBB` or `#RRGGBBAA`; anything else is dropped, as it ends up in the
/// UI's styles).
pub(crate) fn cleaned_override(settings: CalendarOverride) -> CalendarOverride {
    CalendarOverride {
        read_only: settings.read_only,
        color: crate::ical::calendar_color(settings.color.as_deref()),
        name: settings
            .name
            .map(|name| name.trim().to_owned())
            .filter(|name| !name.is_empty()),
    }
}

fn enabled() -> bool {
    true
}

/// Contents of the accounts file: `[[account]]` (mail) and `[[dav]]` tables.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    #[serde(default, rename = "account")]
    pub accounts: Vec<AccountConfig>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dav: Vec<DavAccountConfig>,
    #[serde(default)]
    pub notifications: Notifications,
    #[serde(default)]
    pub undo: Undo,
    #[serde(default)]
    pub reading: crate::settings::Reading,
    #[serde(default)]
    pub appearance: crate::settings::Appearance,
    #[serde(default)]
    pub compose: crate::settings::ComposeSettings,
    #[serde(default)]
    pub discovery: DiscoverySettings,
    #[serde(
        default,
        skip_serializing_if = "crate::settings::ContactsSettings::is_default"
    )]
    pub contacts: crate::settings::ContactsSettings,
    /// The view All unread over several accounts (`[smart_inbox]`).
    #[serde(
        default,
        skip_serializing_if = "hermod_protocol::SmartInbox::is_default"
    )]
    pub smart_inbox: hermod_protocol::SmartInbox,
    /// Named signatures (`[[signature]]`), which the identities choose.
    #[serde(default, rename = "signature", skip_serializing_if = "Vec::is_empty")]
    pub signatures: Vec<hermod_protocol::Signature>,
    /// Sender identities of the accounts (`[[identity]]`).
    #[serde(default, rename = "identity", skip_serializing_if = "Vec::is_empty")]
    pub identities: Vec<crate::settings::IdentityConfig>,
    /// The mail rules, in the order they run (`[[rule]]`).
    #[serde(default, rename = "rule", skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<hermod_protocol::MailRule>,
    /// What the IMAP accounts download (`[[download]]`), for those that differ from the
    /// defaults (every folder, every body).
    #[serde(default, rename = "download", skip_serializing_if = "Vec::is_empty")]
    pub downloads: Vec<hermod_protocol::DownloadOptions>,
}

/// The settings of the accounts file that are neither accounts nor identities; the settings
/// screen changes them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Preferences {
    pub notifications: Notifications,
    pub undo: Undo,
    pub reading: crate::settings::Reading,
    pub appearance: crate::settings::Appearance,
    pub compose: crate::settings::ComposeSettings,
    pub discovery: DiscoverySettings,
    pub contacts: crate::settings::ContactsSettings,
}

/// The `[discovery]` table: how the add-account dialog finds server settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoverySettings {
    /// Look the domain up in Thunderbird's provider database at Mozilla (default: yes).
    #[serde(default = "enabled_by_default")]
    pub provider_database: bool,
}

impl Default for DiscoverySettings {
    fn default() -> Self {
        Self {
            provider_database: enabled_by_default(),
        }
    }
}

/// The `[undo]` table: how long moves, deletes and sent mail wait before they reach the server,
/// so they can be undone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Undo {
    /// Seconds (default 10; 0 sends changes at once and leaves nothing to undo).
    #[serde(default = "undo_seconds_by_default")]
    pub seconds: u64,
}

impl Undo {
    /// The window for [`crate::EngineSettings::undo_window`].
    pub fn window(self) -> std::time::Duration {
        std::time::Duration::from_secs(self.seconds)
    }
}

impl Default for Undo {
    fn default() -> Self {
        Self {
            seconds: undo_seconds_by_default(),
        }
    }
}

fn undo_seconds_by_default() -> u64 {
    10
}

/// The `[notifications]` table: desktop notifications of new mail and of event reminders.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Notifications {
    /// Show a notification for new mail in an INBOX (default: yes).
    #[serde(default = "enabled_by_default")]
    pub enabled: bool,
    /// Show a notification when an alarm of a calendar event is due (default: yes).
    #[serde(default = "enabled_by_default")]
    pub reminders: bool,
}

impl Default for Notifications {
    fn default() -> Self {
        Self {
            enabled: enabled_by_default(),
            reminders: enabled_by_default(),
        }
    }
}

fn enabled_by_default() -> bool {
    true
}

impl Config {
    /// Everything but the accounts.
    pub fn preferences(&self) -> Preferences {
        Preferences {
            notifications: self.notifications,
            undo: self.undo,
            reading: self.reading,
            appearance: self.appearance,
            compose: self.compose,
            discovery: self.discovery,
            contacts: self.contacts,
        }
    }

    /// Reads the file; a missing file is an empty configuration. An identity's inline
    /// signature (from before signatures had names) becomes a named signature, and the file is
    /// written back that way at once; if that fails, the next save writes it.
    pub fn load(path: &Path) -> Result<Self, Error> {
        let text = match fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => return Err(config_error(path, &error)),
        };
        let mut config: Self = toml::from_str(&text).map_err(|error| config_error(path, &error))?;
        let ids = config.accounts.iter().map(|account| &account.id);
        for id in ids.chain(config.dav.iter().map(|account| &account.id)) {
            crate::local_contacts::refuse_reserved(id)
                .map_err(|error| config_error(path, &error))?;
        }
        for account in &mut config.dav {
            account.collections.normalise();
        }
        if crate::signatures::adopt_inline_signatures(&mut config) {
            // The signatures are moved in memory; the next save writes them if this fails.
            let _ = config.save(path);
        }
        Ok(config)
    }

    /// Writes the file atomically, creating its directory: a temporary file next to it, synced,
    /// then renamed over it, and the directory synced, so a crash or power loss leaves the old
    /// or the new file, never a torn or a vanished one.
    pub fn save(&self, path: &Path) -> Result<(), Error> {
        let text = toml::to_string(self).map_err(|error| config_error(path, &error))?;
        write_atomically(path, text.as_bytes())
    }

    /// Replaces the mail account with the same id (ids never change).
    pub fn update_account(&mut self, account: AccountConfig) -> Result<(), Error> {
        let slot = self
            .accounts
            .iter_mut()
            .find(|known| known.id == account.id)
            .ok_or_else(|| Error::UnknownAccount(account.id.to_string()))?;
        *slot = account;
        Ok(())
    }

    /// Replaces the DAV account with the same id (ids never change).
    pub fn update_dav_account(&mut self, account: DavAccountConfig) -> Result<(), Error> {
        let slot = self
            .dav
            .iter_mut()
            .find(|known| known.id == account.id)
            .ok_or_else(|| Error::UnknownAccount(account.id.to_string()))?;
        *slot = account;
        Ok(())
    }

    /// Removes the mail or DAV account `id`; false if there is none.
    pub fn remove_account(&mut self, id: &AccountId) -> bool {
        let before = self.accounts.len() + self.dav.len();
        self.accounts.retain(|account| &account.id != id);
        self.dav.retain(|account| &account.id != id);
        self.accounts.len() + self.dav.len() < before
    }

    pub fn add_account(&mut self, account: AccountConfig) -> Result<(), Error> {
        self.check_new_id(&account.id)?;
        self.accounts.push(account);
        Ok(())
    }

    pub fn add_dav_account(&mut self, account: DavAccountConfig) -> Result<(), Error> {
        self.check_new_id(&account.id)?;
        self.dav.push(account);
        Ok(())
    }

    /// Mail and DAV accounts share the id space: an id names one keyring entry. The Local
    /// address book's account id is reserved.
    fn check_new_id(&self, id: &AccountId) -> Result<(), Error> {
        if id.as_str() == hermod_protocol::LOCAL_ACCOUNT
            || self.account(id).is_some()
            || self.dav_account(id).is_some()
        {
            return Err(Error::DuplicateAccount(id.to_string()));
        }
        Ok(())
    }

    pub fn dav_account(&self, id: &AccountId) -> Option<&DavAccountConfig> {
        self.dav.iter().find(|account| &account.id == id)
    }

    pub fn account(&self, id: &AccountId) -> Option<&AccountConfig> {
        self.accounts.iter().find(|account| &account.id == id)
    }
}

/// Where the accounts file and the offline store live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    pub config_file: PathBuf,
    pub data_dir: PathBuf,
}

impl Paths {
    /// The platform directories, e.g. `~/.config/org.fuchss.hermod/accounts.toml` and
    /// `~/.local/share/org.fuchss.hermod` on Linux, `~/Library/Application Support/...` on macOS.
    pub fn platform() -> Result<Self, Error> {
        let config_dir = dirs::config_dir().ok_or(Error::NoPlatformDirectories)?;
        let data_dir = dirs::data_dir().ok_or(Error::NoPlatformDirectories)?;
        Ok(Self {
            config_file: config_dir.join(APP_DIRECTORY).join("accounts.toml"),
            data_dir: data_dir.join(APP_DIRECTORY),
        })
    }
}

impl Paths {
    /// [`Paths::resolve`] with `HERMOD_CONFIG` (the accounts file) and `HERMOD_DATA_DIR` (the
    /// offline store), as the CLI's flags of the same names do: e.g. the separate directories
    /// of `scripts/dev-app.sh` for local test servers.
    pub fn from_environment() -> Result<Self, Error> {
        let variable = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        };
        Self::resolve(variable("HERMOD_CONFIG"), variable("HERMOD_DATA_DIR"))
    }

    /// The accounts file and data directory to use: `config_file` if given, else the
    /// platform's; for the data, first `data_dir` if given (`HERMOD_DATA_DIR`, `--data-dir`),
    /// then the folder chosen in Settings > Storage (the location file next to the accounts
    /// file, see [`crate::StorageLocation`]), then the platform's.
    pub fn resolve(config_file: Option<PathBuf>, data_dir: Option<PathBuf>) -> Result<Self, Error> {
        let config_file = match config_file {
            Some(config_file) => config_file,
            None => Self::platform()?.config_file,
        };
        let data_dir = match data_dir {
            Some(data_dir) => data_dir,
            None => match crate::StorageLocation::chosen_data_dir(&config_file)? {
                Some(chosen) => chosen,
                None => Self::platform()?.data_dir,
            },
        };
        Ok(Self {
            config_file,
            data_dir,
        })
    }
}

/// The one spelling of the accounts file `path`, which need not exist yet: absolute, with the
/// links of its folder resolved as far as the folder exists. A link in place of the file itself
/// is not followed, as saving replaces it ([`write_atomically`]).
pub(crate) fn resolved_location(path: &Path) -> PathBuf {
    let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
    let (Some(folder), Some(name)) = (path.parent(), path.file_name()) else {
        return path;
    };
    let existing = folder
        .ancestors()
        .find_map(|ancestor| Some((ancestor, fs::canonicalize(ancestor).ok()?)));
    let Some((existing, mut resolved)) = existing else {
        return path;
    };
    let missing = folder.strip_prefix(existing).unwrap_or(Path::new(""));
    for component in missing.components() {
        if component == Component::ParentDir {
            resolved.pop();
        } else {
            resolved.push(component);
        }
    }
    resolved.join(name)
}

/// Writes `bytes` to `path` atomically, creating its directory: a temporary file next to it
/// (readable by the user alone), synced, then renamed over it, and the directory synced, so a
/// crash or power loss leaves the old or the new file, never a torn or a vanished one.
pub(crate) fn write_atomically(path: &Path, bytes: &[u8]) -> Result<(), Error> {
    let directory = match path.parent() {
        Some(directory) if !directory.as_os_str().is_empty() => directory,
        _ => Path::new("."),
    };
    fs::create_dir_all(directory).map_err(|error| config_error(directory, &error))?;
    let mut file =
        tempfile::NamedTempFile::new_in(directory).map_err(|error| config_error(path, &error))?;
    file.write_all(bytes)
        .and_then(|()| file.as_file().sync_all())
        .map_err(|error| config_error(path, &error))?;
    file.persist(path)
        .map_err(|error| config_error(path, &error.error))?;
    // The rename is only durable once the directory entry is on disk too. Windows has no
    // directory handles to sync; NTFS journals the rename itself.
    #[cfg(unix)]
    fs::File::open(directory)
        .and_then(|directory| directory.sync_all())
        .map_err(|error| config_error(directory, &error))?;
    Ok(())
}

fn config_error(path: &Path, error: &impl std::fmt::Display) -> Error {
    Error::Config {
        path: path.to_owned(),
        reason: error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn account(id: &str) -> AccountConfig {
        AccountConfig {
            id: AccountId::new(id).unwrap(),
            incoming: Incoming::Imap(ImapServer {
                host: "imap.example.org".to_owned(),
                port: 993,
                security: ConnectionSecurity::Tls,
                username: "me@example.org".to_owned(),
            }),
            openpgp: OpenPgpSettings::default(),
            smime: SmimeSettings::default(),
            authentication: AuthenticationSettings::default(),
            invitation_calendar: None,
            smtp: None,
            sender: None,
        }
    }

    #[test]
    fn smtp_settings_round_trip_and_stay_optional() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut sending = account("private");
        sending.smtp = Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 587,
            security: ConnectionSecurity::StartTls,
            username: "me@example.org".to_owned(),
        });
        sending.sender = Some(Sender {
            name: Some("Me".to_owned()),
            email: "me@example.org".to_owned(),
        });
        let config = Config {
            accounts: vec![account("work"), sending],
            ..Config::default()
        };
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[account.smtp]"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), config);
    }

    #[test]
    fn the_calendar_for_invitations_and_the_order_of_accounts_round_trip() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut chosen = account("private");
        chosen.invitation_calendar = Some(hermod_protocol::AccountCalendar {
            account: "cloud".to_owned(),
            href: "/dav/calendars/me/work".to_owned(),
        });
        let config = Config {
            accounts: vec![account("work"), chosen, account("club")],
            ..Config::default()
        };
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[account.invitation_calendar]"), "{text}");
        assert_eq!(
            text.matches("invitation_calendar").count(),
            1,
            "only where chosen"
        );
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded, config);
        let order: Vec<_> = loaded.accounts.iter().map(|a| a.id.to_string()).collect();
        assert_eq!(
            order,
            ["work", "private", "club"],
            "the order of the entries"
        );
    }

    #[test]
    fn accounts_round_trip_through_the_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("nested").join("accounts.toml");
        assert_eq!(Config::load(&path).unwrap(), Config::default());

        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        config.save(&path).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[account]]"), "{text}");
        assert!(text.contains(r#"security = "tls""#), "{text}");
        assert!(!text.contains("password"));
        assert_eq!(Config::load(&path).unwrap(), config);
    }

    #[test]
    fn pop3_accounts_round_trip_with_their_options() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut pop = account("home");
        pop.incoming = Incoming::Pop3(PopServer {
            host: "pop.example.org".to_owned(),
            port: 995,
            security: ConnectionSecurity::Tls,
            username: "me".to_owned(),
            leave_on_server: true,
            delete_after_days: Some(14),
            delete_when_deleted_locally: true,
        });
        let config = Config {
            accounts: vec![account("work"), pop],
            ..Config::default()
        };
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[account.pop3]"), "{text}");
        assert!(text.contains("[account.imap]"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), config);
        assert_eq!(config.accounts[1].host(), "pop.example.org");
    }

    /// An account with every setting away from its default.
    fn full_account() -> AccountConfig {
        let mut full = account("full");
        full.incoming = Incoming::Pop3(PopServer {
            host: "pop.example.org".to_owned(),
            port: 110,
            security: ConnectionSecurity::StartTls,
            username: "me".to_owned(),
            leave_on_server: true,
            delete_after_days: Some(30),
            delete_when_deleted_locally: true,
        });
        full.smtp = Some(SmtpServer {
            host: "smtp.example.org".to_owned(),
            port: 465,
            security: ConnectionSecurity::Tls,
            username: "sender@example.org".to_owned(),
        });
        full.sender = Some(Sender {
            name: Some("Ada".to_owned()),
            email: "ada@example.org".to_owned(),
        });
        full.openpgp = OpenPgpSettings {
            signing_key: Some("ABCD1234ABCD1234ABCD1234ABCD1234ABCD1234".to_owned()),
            sign_by_default: true,
            encrypt_by_default: true,
            autocrypt: AutocryptMode::Mutual,
        };
        full.smime = SmimeSettings {
            certificate: Some("0123456789ABCDEF0123456789ABCDEF01234567".to_owned()),
            preferred: true,
            sign_by_default: true,
            encrypt_by_default: false,
            revocation: hermod_gpg::RevocationChecks::Online,
        };
        full.authentication = AuthenticationSettings {
            check_dkim: false,
            authserv_id: Some("mx.example.org".to_owned()),
        };
        full
    }

    fn calendars_only_dav_account() -> DavAccountConfig {
        DavAccountConfig {
            id: AccountId::new("cloud").unwrap(),
            url: "https://cloud.example.org/remote.php/dav".to_owned(),
            username: "ada".to_owned(),
            contacts: false,
            calendars: true,
            insecure_plain_loopback: false,
            invitations_by: InvitationsBy::default(),
            collections: DavCollections::default(),
        }
    }

    /// An accounts file as Hermod wrote it (Autocrypt off, on by default and mutual) is read
    /// and written again to the byte.
    #[test]
    fn an_existing_accounts_file_is_written_back_unchanged() {
        let text = include_str!("../tests/fixtures/accounts.toml");
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        fs::write(&path, text).unwrap();
        let config = Config::load(&path).unwrap();
        let modes: Vec<AutocryptMode> = config
            .accounts
            .iter()
            .map(|account| account.openpgp.autocrypt)
            .collect();
        assert_eq!(
            modes,
            [AutocryptMode::Off, AutocryptMode::On, AutocryptMode::Mutual]
        );
        config.save(&path).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), text);
    }

    fn chosen_smart_inbox() -> hermod_protocol::SmartInbox {
        hermod_protocol::SmartInbox {
            all_unread: true,
            folders: hermod_protocol::SmartFolders::Inboxes,
            leave_out: vec!["full".to_owned()],
        }
    }

    #[test]
    fn every_account_and_app_setting_round_trips_through_the_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let config = Config {
            accounts: vec![full_account()],
            dav: vec![calendars_only_dav_account()],
            notifications: Notifications {
                enabled: false,
                reminders: false,
            },
            undo: Undo { seconds: 25 },
            reading: crate::settings::Reading {
                mark_read_seconds: 7,
            },
            appearance: crate::settings::Appearance {
                density: hermod_protocol::Density::Compact,
                calendar_view: hermod_protocol::CalendarView::Month,
                mail_layout: hermod_protocol::MailLayout::Columns,
                stacked_list_height: Some(320),
                sidebar_width: Some(280),
                intro_done: true,
                message_sort: hermod_protocol::MessageSort {
                    key: hermod_protocol::SortKey::From,
                    descending: false,
                },
            },
            compose: crate::settings::ComposeSettings {
                signature_position: hermod_protocol::SignaturePosition::AboveQuote,
            },
            discovery: DiscoverySettings {
                provider_database: false,
            },
            contacts: crate::settings::ContactsSettings {
                local_default: true,
            },
            smart_inbox: chosen_smart_inbox(),
            signatures: vec![hermod_protocol::Signature {
                id: "s1".to_owned(),
                name: "Sales".to_owned(),
                text: "The sales team\n*Example* Ltd".to_owned(),
            }],
            identities: vec![crate::settings::IdentityConfig {
                account: AccountId::new("full").unwrap(),
                name: Some("Sales".to_owned()),
                email: "sales@example.org".to_owned(),
                signature: None,
                new_mail_signature: Some("s1".to_owned()),
                reply_signature: None,
                default: true,
            }],
            rules: vec![full_rule()],
            downloads: vec![full_download()],
        };
        config.save(&path).unwrap();
        assert_eq!(Config::load(&path).unwrap(), config);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the accounts file is the user's alone");
        }
    }

    /// The calendar opens in the week view unless the file says otherwise; the default is not
    /// written back, a choice is.
    #[test]
    fn the_calendar_view_defaults_to_the_week_and_round_trips() {
        use hermod_protocol::CalendarView;
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        fs::write(&path, "[appearance]\ndensity = \"compact\"\n").unwrap();
        let old = Config::load(&path).unwrap();
        assert_eq!(old.appearance.calendar_view, CalendarView::Week);
        old.save(&path).unwrap();
        assert!(!fs::read_to_string(&path).unwrap().contains("calendar_view"));
        for view in [CalendarView::List, CalendarView::Month] {
            let mut config = Config::default();
            config.appearance.calendar_view = view;
            config.save(&path).unwrap();
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.contains("calendar_view"), "{text}");
            assert_eq!(Config::load(&path).unwrap().appearance.calendar_view, view);
        }
    }

    /// A file without a layout opens the stacked mail screen with the default list height;
    /// the layout is always written, so a chosen Columns survives, and a dragged height is
    /// written too.
    #[test]
    fn the_mail_layout_defaults_to_stacked() {
        use hermod_protocol::{MailLayout, MessageSort};
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        fs::write(&path, "[appearance]\ndensity = \"compact\"\n").unwrap();
        let old = Config::load(&path).unwrap();
        assert_eq!(old.appearance.mail_layout, MailLayout::Stacked);
        assert_eq!(old.appearance.stacked_list_height, None);
        old.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("stacked_list_height"), "{text}");
        assert_eq!(old.appearance.sidebar_width, None);
        assert!(!text.contains("sidebar_width"), "{text}");
        assert!(text.contains("mail_layout = \"stacked\""), "{text}");
        assert_eq!(old.appearance.message_sort, MessageSort::default());
        assert!(!text.contains("message_sort"), "{text}");
    }

    /// A chosen layout, list height, sidebar width and sort are written and read back.
    #[test]
    fn a_chosen_mail_layout_round_trips() {
        use hermod_protocol::{MailLayout, MessageSort, SortKey};
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut config = Config::default();
        config.appearance.mail_layout = MailLayout::Columns;
        config.appearance.stacked_list_height = Some(288);
        config.appearance.sidebar_width = Some(300);
        config.appearance.message_sort = MessageSort {
            key: SortKey::Subject,
            descending: true,
        };
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("mail_layout = \"columns\""), "{text}");
        assert!(text.contains("stacked_list_height = 288"), "{text}");
        assert!(text.contains("key = \"subject\""), "{text}");
        let loaded = Config::load(&path).unwrap();
        assert_eq!(loaded.appearance.mail_layout, MailLayout::Columns);
        assert_eq!(loaded.appearance.stacked_list_height, Some(288));
        assert_eq!(loaded.appearance.sidebar_width, Some(300));
        assert_eq!(
            loaded.appearance.message_sort,
            config.appearance.message_sort
        );
    }

    /// A sort with only its key read (written by hand) sorts in descending order.
    #[test]
    fn a_message_sort_without_its_direction_is_descending() {
        use hermod_protocol::{MessageSort, SortKey};
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        fs::write(
            &path,
            "[appearance]\ndensity = \"compact\"\n\n[appearance.message_sort]\nkey = \"from\"\n",
        )
        .unwrap();
        let config = Config::load(&path).unwrap();
        assert_eq!(
            config.appearance.message_sort,
            MessageSort {
                key: SortKey::From,
                descending: true,
            }
        );
    }

    /// An order by unread or flagged, which earlier versions saved, loads as newest first.
    #[test]
    fn a_message_sort_by_unread_or_flagged_of_old_loads_as_newest_first() {
        use hermod_protocol::MessageSort;
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        for key in ["unread", "flagged"] {
            fs::write(
                &path,
                format!("[appearance.message_sort]\nkey = \"{key}\"\ndescending = false\n"),
            )
            .unwrap();
            let config = Config::load(&path).unwrap();
            assert_eq!(
                config.appearance.message_sort,
                MessageSort::default(),
                "{key}"
            );
        }
    }

    /// A file from before signatures had names: the inline signature becomes a named one,
    /// written back at once, and nothing else changes.
    #[test]
    fn an_inline_signature_is_moved_into_a_named_one_on_load() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let old = "[[identity]]\naccount = \"work\"\nname = \"Ada\"\n\
                   email = \"ada@example.org\"\nsignature = \"Ada Lovelace\\n**Engines**\"\n\
                   default = true\n";
        fs::write(&path, old).unwrap();
        let config = Config::load(&path).unwrap();
        let expected = hermod_protocol::Signature {
            id: "s1".to_owned(),
            name: "ada@example.org".to_owned(),
            text: "Ada Lovelace\n**Engines**".to_owned(),
        };
        assert_eq!(config.signatures, [expected]);
        let identity = &config.identities[0];
        assert_eq!(identity.new_mail_signature.as_deref(), Some("s1"));
        assert_eq!(identity.reply_signature.as_deref(), Some("s1"));
        assert!(identity.default && identity.name.as_deref() == Some("Ada"));
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[signature]]"), "{text}");
        assert!(!text.contains("signature = \"Ada"), "{text}");
        assert!(text.contains("new_mail_signature = \"s1\""), "{text}");
        assert_eq!(Config::load(&path).unwrap(), config);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
    }

    /// A rule with every kind of condition and action.
    fn full_rule() -> hermod_protocol::MailRule {
        use hermod_protocol::{
            HeaderCondition, MailRule, RuleAction, RuleCondition, RuleMatch, TextCondition,
            TextTest,
        };
        let text = |test, value: &str| TextCondition {
            test,
            value: value.to_owned(),
        };
        MailRule {
            id: "rule-1".to_owned(),
            name: "Everything".to_owned(),
            enabled: false,
            accounts: Some(vec!["full".to_owned()]),
            mode: RuleMatch::Any,
            conditions: vec![
                RuleCondition::From(text(TextTest::Contains, "ada")),
                RuleCondition::Recipient(text(TextTest::NotContains, "bob")),
                RuleCondition::Subject(text(TextTest::Equals, "hi")),
                RuleCondition::Header(HeaderCondition {
                    name: "List-Id".to_owned(),
                    test: TextTest::Wildcard,
                    value: "*.example.org".to_owned(),
                }),
                RuleCondition::From(text(TextTest::StartsWith, "news")),
                RuleCondition::LargerThan { kilobytes: 100 },
                RuleCondition::SmallerThan { kilobytes: 5 },
                RuleCondition::HasAttachment,
            ],
            actions: vec![
                RuleAction::MarkRead,
                RuleAction::Flag,
                RuleAction::Copy { folder: 4 },
                RuleAction::Move { folder: 7 },
                RuleAction::Delete,
                RuleAction::Junk,
            ],
            stop: true,
            problem: Some("Its folder was deleted.".to_owned()),
        }
    }

    /// Download options with every setting away from its default.
    fn full_download() -> hermod_protocol::DownloadOptions {
        use hermod_protocol::{BodyDownload, DownloadOptions, DownloadPolicy, FolderDownload};
        DownloadOptions {
            account: "full".to_owned(),
            policy: DownloadPolicy {
                bodies: BodyDownload::Full,
                max_age_days: Some(90),
                max_size_kb: Some(2048),
            },
            folders: vec![
                FolderDownload {
                    name: "Archive".to_owned(),
                    sync: false,
                    policy: None,
                },
                FolderDownload {
                    name: "Lists".to_owned(),
                    sync: true,
                    policy: Some(DownloadPolicy {
                        bodies: BodyDownload::Headers,
                        ..DownloadPolicy::default()
                    }),
                },
            ],
        }
    }

    #[test]
    fn download_options_round_trip_as_tables_per_account_and_folder() {
        let config = Config {
            downloads: vec![
                full_download(),
                hermod_protocol::DownloadOptions {
                    account: "plain".to_owned(),
                    ..hermod_protocol::DownloadOptions::default()
                },
            ],
            ..Config::default()
        };
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("[[download]]"), "{text}");
        assert!(text.contains("[download.policy]"), "{text}");
        assert!(text.contains("[[download.folder]]"), "{text}");
        assert!(text.contains("[download.folder.policy]"), "{text}");
        assert!(text.contains("bodies = \"headers\""), "{text}");
        assert!(text.contains("max_age_days = 90"), "{text}");
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
        let written = "[[download]]\naccount = \"work\"\n[[download.folder]]\nname = \"Spam\"\n";
        let read: Config = toml::from_str(written).unwrap();
        let options = &read.downloads[0];
        assert!(options.policy.is_full(), "everything unless set");
        assert!(options.folders[0].sync, "synced unless set");
    }

    #[test]
    fn rules_are_written_as_an_ordered_list_of_tables() {
        let config = Config {
            rules: vec![
                full_rule(),
                hermod_protocol::MailRule {
                    id: "rule-2".to_owned(),
                    name: "Second".to_owned(),
                    enabled: true,
                    ..full_rule()
                },
            ],
            ..Config::default()
        };
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("[[rule]]"), "{text}");
        assert!(text.contains("[[rule.condition]]"), "{text}");
        assert!(text.contains("field = \"header\""), "{text}");
        assert!(text.contains("action = \"move\""), "{text}");
        let read: Config = toml::from_str(&text).unwrap();
        assert_eq!(read, config);
        assert_eq!(read.rules[1].name, "Second");
    }

    #[test]
    fn undo_waits_ten_seconds_unless_set() {
        assert_eq!(
            Config::default().undo.window(),
            std::time::Duration::from_secs(10)
        );
        let config: Config = toml::from_str("[undo]\nseconds = 0\n").unwrap();
        assert!(config.undo.window().is_zero());
    }

    #[test]
    fn notifications_are_on_unless_switched_off() {
        assert!(Config::default().notifications.enabled);
        let config: Config = toml::from_str("[notifications]\nenabled = false\n").unwrap();
        assert!(!config.notifications.enabled);
        let text = toml::to_string(&config).unwrap();
        assert_eq!(toml::from_str::<Config>(&text).unwrap(), config);
    }

    #[test]
    fn pop3_leaves_mail_on_the_server_unless_told_otherwise() {
        let config: Config = toml::from_str(
            "[[account]]\nid = \"home\"\n[account.pop3]\nhost = \"pop.example.org\"\n\
             port = 995\nsecurity = \"tls\"\nusername = \"me\"\n",
        )
        .unwrap();
        let server = config.accounts[0].pop3().unwrap();
        assert!(server.leave_on_server);
        assert_eq!(server.delete_after_days, None);
        assert!(!server.delete_when_deleted_locally);
    }

    #[test]
    fn dav_accounts_round_trip_and_share_the_id_space() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        let cloud = DavAccountConfig {
            id: AccountId::new("cloud").unwrap(),
            url: "https://cloud.example.org/remote.php/dav".to_owned(),
            username: "ada".to_owned(),
            contacts: true,
            calendars: false,
            insecure_plain_loopback: false,
            invitations_by: InvitationsBy::default(),
            collections: DavCollections::default(),
        };
        config.add_dav_account(cloud.clone()).unwrap();
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("[[dav]]"), "{text}");
        assert!(text.contains("calendars = false"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), config);

        let mut clash = cloud;
        clash.id = AccountId::new("work").unwrap();
        assert!(matches!(
            config.add_dav_account(clash),
            Err(Error::DuplicateAccount(id)) if id == "work"
        ));
        assert!(config.add_account(account("cloud")).is_err());
    }

    #[test]
    fn a_dav_account_syncs_contacts_and_calendars_unless_told_otherwise() {
        let config: Config = toml::from_str(
            "[[dav]]\nid = \"cloud\"\nurl = \"https://cloud.example.org\"\nusername = \"ada\"\n",
        )
        .unwrap();
        assert!(config.dav[0].contacts);
        assert!(config.dav[0].calendars);
        assert_eq!(config.dav[0].collections, DavCollections::default());
    }

    #[test]
    fn who_sends_invitations_is_automatic_unless_chosen_and_round_trips() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut config: Config = toml::from_str(
            "[[dav]]\nid = \"cloud\"\nurl = \"https://cloud.example.org\"\nusername = \"ada\"\n",
        )
        .unwrap();
        assert_eq!(config.dav[0].invitations_by, InvitationsBy::Automatic);
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("invitations_by"), "{text}");
        for (choice, written) in [
            (InvitationsBy::Hermod, "invitations_by = \"hermod\""),
            (InvitationsBy::Server, "invitations_by = \"server\""),
        ] {
            config.dav[0].invitations_by = choice;
            config.save(&path).unwrap();
            let text = fs::read_to_string(&path).unwrap();
            assert!(text.contains(written), "{text}");
            assert_eq!(Config::load(&path).unwrap(), config);
        }
    }

    #[test]
    fn the_same_server_is_its_host_port_and_user() {
        let account = |url: &str, username: &str| DavAccountConfig {
            id: AccountId::new("cloud").unwrap(),
            url: url.to_owned(),
            username: username.to_owned(),
            contacts: true,
            calendars: true,
            insecure_plain_loopback: false,
            invitations_by: InvitationsBy::default(),
            collections: DavCollections::default(),
        };
        let cloud = account("https://cloud.example.org", "ada");
        for same in [
            "https://cloud.example.org/remote.php/dav",
            "https://CLOUD.example.org./",
            "https://cloud.example.org:443/remote.php/dav/calendars/ada/",
            "cloud.example.org",
            " HTTPS://Cloud.example.org/dav ",
        ] {
            assert!(cloud.same_server(&account(same, "ada")), "{same}");
        }
        for other in [
            account("https://cloud.example.org", "grace"),
            account("https://other.example.org", "ada"),
            account("https://cloud.example.org:8443", "ada"),
            account("http://cloud.example.org", "ada"),
            account("cloud.example.org:8443", "ada"),
        ] {
            assert!(!cloud.same_server(&other), "{other:?}");
        }
    }

    #[test]
    fn hrefs_are_kept_and_compared_as_keys() {
        let mut choices = DavCollections::default();
        choices.set_synced(
            CollectionKind::Calendar,
            "https://cloud.example.org/dav/calendars/ada/caf%c3%a9/",
            false,
        );
        assert_eq!(choices.unsynced_calendars, ["/dav/calendars/ada/café"]);
        assert!(!choices.syncs(CollectionKind::Calendar, "/dav/calendars/ada/caf%C3%A9/"));
        choices.set_synced(
            CollectionKind::Calendar,
            "/dav/calendars/ada/caf%c3%a9",
            true,
        );
        assert_eq!(choices, DavCollections::default());
        choices.set_default(CollectionKind::AddressBook, Some("/dav/books/ada/work/"));
        assert_eq!(
            choices.default_address_book.as_deref(),
            Some("/dav/books/ada/work")
        );
        assert!(choices.is_chosen_default(CollectionKind::AddressBook, "/dav/books/ada/work/"));
        assert!(!choices.is_chosen_default(CollectionKind::Calendar, "/dav/books/ada/work/"));

        // `%25` stays encoded: the stored key is the key of the same href again.
        choices.set_synced(CollectionKind::AddressBook, "/dav/books/ada/%2541/", false);
        assert_eq!(choices.unsynced_address_books, ["/dav/books/ada/%2541"]);
        assert!(!choices.syncs(CollectionKind::AddressBook, "/dav/books/ada/%2541"));
        assert!(choices.syncs(CollectionKind::AddressBook, "/dav/books/ada/%41"));
        choices.set_synced(CollectionKind::AddressBook, "/dav/books/ada/%2541", true);

        // Written by hand or imported: kept as keys, each once.
        let mut written = DavCollections {
            unsynced_address_books: vec![
                "/dav/books/ada/club/".to_owned(),
                "https://cloud.example.org/dav/books/ada/club".to_owned(),
            ],
            default_calendar: Some("/dav/calendars/ada/%7Eteam/".to_owned()),
            ..DavCollections::default()
        };
        written.normalise();
        assert_eq!(written.unsynced_address_books, ["/dav/books/ada/club"]);
        assert_eq!(
            written.default_calendar.as_deref(),
            Some("/dav/calendars/ada/~team")
        );
    }

    #[test]
    fn the_choice_of_collections_is_kept_by_url_with_the_account() {
        let mut config = Config::default();
        let mut cloud: Config = toml::from_str(
            "[[dav]]\nid = \"cloud\"\nurl = \"https://cloud.example.org\"\nusername = \"ada\"\n",
        )
        .unwrap();
        let mut account = cloud.dav.remove(0);
        account.collections.set_synced(
            CollectionKind::Calendar,
            "/dav/calendars/ada/holidays/",
            false,
        );
        account.collections.set_default(
            CollectionKind::AddressBook,
            Some("/dav/addressbooks/ada/work/"),
        );
        config.add_dav_account(account).unwrap();
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("[dav.collections]"), "{text}");
        assert!(
            text.contains("unsynced_calendars = [\"/dav/calendars/ada/holidays\"]"),
            "{text}"
        );
        assert!(
            text.contains("default_address_book = \"/dav/addressbooks/ada/work\""),
            "{text}"
        );
        assert!(!text.contains("unsynced_address_books"), "{text}");
        let read: Config = toml::from_str(&text).unwrap();
        assert_eq!(read, config);
        let choices = &read.dav[0].collections;
        assert!(!choices.syncs(CollectionKind::Calendar, "/dav/calendars/ada/holidays/"));
        assert!(choices.syncs(CollectionKind::Calendar, "/dav/calendars/ada/work/"));
        assert_eq!(
            choices.default_of(CollectionKind::AddressBook),
            Some("/dav/addressbooks/ada/work")
        );
    }

    /// A DAV account `cloud` with only `[dav.collections]` as written by an older Hermod.
    const OLD_COLLECTIONS: &str = "[[dav]]\nid = \"cloud\"\nurl = \"https://cloud.example.org\"\n\
         username = \"ada\"\n\n[dav.collections]\n\
         unsynced_address_books = [\"/dav/books/ada/club\"]\n\
         default_calendar = \"/dav/calendars/ada/work\"\n";

    #[test]
    fn a_file_without_calendar_overrides_loads_and_round_trips_unchanged() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let config: Config = toml::from_str(OLD_COLLECTIONS).unwrap();
        let choices = &config.dav[0].collections;
        assert_eq!(choices.calendar_overrides, BTreeMap::new());
        assert_eq!(
            choices.calendar_override("/dav/calendars/ada/work/"),
            CalendarOverride::default()
        );
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("calendar_overrides"), "{text}");
        assert!(text.contains("default_calendar"), "{text}");
        assert_eq!(Config::load(&path).unwrap(), config);
    }

    #[test]
    fn calendar_overrides_round_trip_and_empty_ones_are_not_written() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut config: Config = toml::from_str(OLD_COLLECTIONS).unwrap();
        let team = "https://cloud.example.org/dav/calendars/ada/team/";
        config.dav[0].collections.set_calendar_override(
            team,
            CalendarOverride {
                read_only: true,
                color: Some("#3366CCFF".to_owned()),
                name: Some("  Team  ".to_owned()),
            },
        );
        // Nothing set: no entry.
        config.dav[0]
            .collections
            .set_calendar_override("/dav/calendars/ada/work/", CalendarOverride::default());
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("calendar_overrides"), "{text}");
        assert!(text.contains("\"/dav/calendars/ada/team\""), "{text}");
        assert!(!text.contains("/dav/calendars/ada/work\"]"), "{text}");
        assert!(text.contains("read_only = true"), "{text}");
        assert!(text.contains("color = \"#3366cc\""), "{text}");
        assert!(text.contains("name = \"Team\""), "{text}");
        let read = Config::load(&path).unwrap();
        assert_eq!(read, config);
        assert_eq!(
            read.dav[0].collections.calendar_override(team),
            CalendarOverride {
                read_only: true,
                color: Some("#3366cc".to_owned()),
                name: Some("Team".to_owned()),
            }
        );

        // Cleared again: the file is as before.
        config.dav[0]
            .collections
            .set_calendar_override(team, CalendarOverride::default());
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(!text.contains("calendar_overrides"), "{text}");
        assert_eq!(config, toml::from_str::<Config>(OLD_COLLECTIONS).unwrap());
    }

    #[test]
    fn hand_written_calendar_overrides_are_cleaned() {
        let mut config: Config = toml::from_str(&format!(
            "{OLD_COLLECTIONS}\n\
             [dav.collections.calendar_overrides.\"/dav/calendars/ada/team/\"]\n\
             color = \"red; background: url(x)\"\nname = \"  \"\n\
             [dav.collections.calendar_overrides.\"/dav/calendars/ada/home\"]\n\
             name = \" Home \"\ncolor = \"#A0B1C2\"\n"
        ))
        .unwrap();
        config.dav[0].collections.normalise();
        let choices = &config.dav[0].collections;
        // Nothing usable is left of the first one.
        assert_eq!(choices.calendar_overrides.len(), 1);
        assert_eq!(
            choices.calendar_override("/dav/calendars/ada/home/"),
            CalendarOverride {
                read_only: false,
                color: Some("#a0b1c2".to_owned()),
                name: Some("Home".to_owned()),
            }
        );
    }

    #[test]
    fn a_calendar_read_only_in_hermod_is_not_writable() {
        let mut choices = DavCollections::default();
        let calendar = CollectionKind::Calendar;
        let team = "/dav/calendars/ada/team/";
        assert!(choices.writable(calendar, team, false));
        assert!(
            !choices.writable(calendar, team, true),
            "read-only on the server"
        );
        choices.set_calendar_override(
            team,
            CalendarOverride {
                name: Some("Team".to_owned()),
                ..CalendarOverride::default()
            },
        );
        assert!(choices.writable(calendar, team, false), "a name only");
        choices.set_calendar_override(
            team,
            CalendarOverride {
                read_only: true,
                ..CalendarOverride::default()
            },
        );
        assert!(!choices.writable(calendar, team, false));
        assert!(!choices.writable(calendar, "/dav/calendars/ada/team", true));
        assert!(choices.writable(calendar, "/dav/calendars/ada/home/", false));
        // Address books have no such setting.
        assert!(choices.writable(CollectionKind::AddressBook, team, false));
    }

    #[test]
    fn plain_connections_need_the_explicit_key() {
        let config: Config = toml::from_str(
            "[[account]]\nid = \"local\"\n[account.imap]\nhost = \"127.0.0.1\"\nport = 10143\n\
             security = \"insecure-plain-loopback\"\nusername = \"me\"\n\
             [[dav]]\nid = \"cloud\"\nurl = \"http://127.0.0.1:10080\"\nusername = \"ada\"\n\
             insecure_plain_loopback = true\n",
        )
        .unwrap();
        let local = &config.accounts[0];
        assert!(local.insecure_local_test());
        let Incoming::Imap(imap) = &local.incoming else {
            panic!("an IMAP account");
        };
        assert_eq!(imap.address().security, Security::InsecurePlainLoopback);
        assert!(config.dav[0].insecure_plain_loopback);
        assert!(!account("work").insecure_local_test());
        // The key is written back as read, and never appears unless set.
        let text = toml::to_string(&config).unwrap();
        assert!(text.contains("\"insecure-plain-loopback\""), "{text}");
        let mut secure = Config::default();
        secure.add_account(account("work")).unwrap();
        assert!(!toml::to_string(&secure).unwrap().contains("insecure"));
        assert!(
            toml::from_str::<Config>(
                "[[account]]\nid = \"x\"\n[account.imap]\n\
             host = \"h\"\nport = 1\nsecurity = \"plain\"\nusername = \"u\"\n"
            )
            .is_err()
        );
    }

    #[test]
    fn duplicate_accounts_are_rejected() {
        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        assert!(matches!(
            config.add_account(account("work")),
            Err(Error::DuplicateAccount(id)) if id == "work"
        ));
    }

    #[test]
    fn the_local_account_id_is_refused_in_the_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        config.save(&path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("\"work\"", "\"hermod:local\"")).unwrap();
        let error = Config::load(&path).unwrap_err().to_string();
        assert!(
            error.contains("reserved for the Local address book"),
            "{error}"
        );
    }

    #[test]
    fn broken_file_names_its_path() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        fs::write(&path, "[[account]]\nid = 3").unwrap();
        let error = Config::load(&path).unwrap_err().to_string();
        assert!(error.contains("accounts.toml"), "{error}");
    }

    #[test]
    fn saving_replaces_the_file_atomically_and_leaves_no_temporary_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("nested/accounts.toml");
        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        config.save(&path).unwrap();
        config.add_account(account("home")).unwrap();
        config.save(&path).unwrap();

        assert_eq!(Config::load(&path).unwrap(), config);
        let files: Vec<_> = fs::read_dir(path.parent().unwrap())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(files, ["accounts.toml"]);
    }

    #[test]
    fn a_failed_save_keeps_the_old_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("accounts.toml");
        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        config.save(&path).unwrap();
        // The target is a directory now: the rename fails, the old content stays readable
        // elsewhere, and no temporary file is left behind.
        let blocked = directory.path().join("blocked");
        fs::create_dir_all(blocked.join("accounts.toml")).unwrap();
        assert!(config.save(&blocked.join("accounts.toml")).is_err());
        assert_eq!(fs::read_dir(&blocked).unwrap().count(), 1);
        assert_eq!(Config::load(&path).unwrap(), config);
    }

    #[test]
    fn accounts_are_updated_and_removed_by_id() {
        let mut config = Config::default();
        config.add_account(account("work")).unwrap();
        let mut changed = account("work");
        changed.sender = Some(Sender {
            name: None,
            email: "new@example.org".to_owned(),
        });
        config.update_account(changed.clone()).unwrap();
        assert_eq!(config.accounts, [changed]);
        assert!(matches!(
            config.update_account(account("other")),
            Err(Error::UnknownAccount(_))
        ));
        assert!(config.remove_account(&AccountId::new("work").unwrap()));
        assert!(!config.remove_account(&AccountId::new("work").unwrap()));
        assert_eq!(config.accounts.len(), 0);
    }

    #[test]
    fn an_accounts_file_has_one_location_however_it_is_named() {
        let relative = Path::new("no-such-folder/accounts.toml");
        let absolute = std::env::current_dir().unwrap().join(relative);
        assert_eq!(resolved_location(relative), resolved_location(&absolute));
        assert_eq!(
            resolved_location(Path::new("./no-such-folder/x/../accounts.toml")),
            resolved_location(&absolute)
        );
        assert_ne!(
            resolved_location(Path::new("accounts.toml")),
            resolved_location(&absolute)
        );
    }

    #[test]
    fn the_location_stays_the_same_once_the_file_exists() {
        let directory = tempfile::TempDir::new().unwrap();
        let path = directory.path().join("nested/accounts.toml");
        let before = resolved_location(&path);
        Config::default().save(&path).unwrap();
        assert_eq!(resolved_location(&path), before);
    }

    #[cfg(unix)]
    #[test]
    fn the_location_follows_links_of_the_folder_but_not_of_the_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let real = directory.path().join("real");
        fs::create_dir(&real).unwrap();
        let link = directory.path().join("link");
        std::os::unix::fs::symlink(&real, &link).unwrap();
        assert_eq!(
            resolved_location(&link.join("new/accounts.toml")),
            resolved_location(&real.join("new/accounts.toml"))
        );

        let linked_file = real.join("linked.toml");
        std::os::unix::fs::symlink(real.join("accounts.toml"), &linked_file).unwrap();
        assert_ne!(
            resolved_location(&linked_file),
            resolved_location(&real.join("accounts.toml"))
        );
    }
}
