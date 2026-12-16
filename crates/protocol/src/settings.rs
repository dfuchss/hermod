//! The settings screen: preferences of the whole app, sender identities per account and the
//! security settings of an account.

use crate::{MessageSort, ProtectionScheme};
use serde::{Deserialize, Serialize};

/// How tall the rows of the message list are.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

/// Where a reply's signature goes: under the quoted mail or above it (under the answer).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignaturePosition {
    #[default]
    BelowQuote,
    AboveQuote,
}

/// The view the calendar opens in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CalendarView {
    List,
    #[default]
    Week,
    Month,
}

impl CalendarView {
    /// Whether this is the default view (the accounts file then omits it).
    #[must_use]
    pub fn is_default(&self) -> bool {
        *self == Self::default()
    }
}

/// How the mail screen lays out the message list and the reader.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum MailLayout {
    /// The list beside the reader, rows of two lines.
    Columns,
    /// The list above the reader, rows of one line (Thunderbird's classic view).
    #[default]
    Stacked,
}

/// The first-start intro: due until it was finished or skipped once.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum IntroState {
    #[default]
    Due,
    Done,
}

/// The preferences of the General section.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "independent switches, each a toggle of its own on the settings screen"
)]
pub struct GeneralSettings {
    /// How long moves, deletes and sent mail can be undone; 0: not at all.
    pub undo_seconds: u64,
    /// Desktop notifications of new mail.
    pub notifications: bool,
    /// Desktop notifications of the reminders (alarms) of calendar events.
    #[serde(default = "reminders_by_default")]
    pub reminders: bool,
    /// Mail with an HTML part opens as HTML (unless a sender's own choice says otherwise).
    pub html_by_default: bool,
    /// How long an opened message stays unread; 0: read when opened.
    pub mark_read_seconds: u32,
    pub density: Density,
    pub signature_position: SignaturePosition,
    /// The view the calendar opens in.
    #[serde(default)]
    pub calendar_view: CalendarView,
    /// Where the message list goes: beside the reader or above it.
    #[serde(default)]
    pub mail_layout: MailLayout,
    /// The height of the message list above the reader, in pixels; None: the default share.
    #[serde(default)]
    pub stacked_list_height: Option<u32>,
    /// The width of the sidebar with the accounts and folders, in pixels; None: the default.
    #[serde(default)]
    pub sidebar_width: Option<u32>,
    /// The order of the message list, the same for every mailbox.
    #[serde(default)]
    pub message_sort: MessageSort,
    /// Adding an account may look up the domain (never the address) in Thunderbird's
    /// provider database at Mozilla.
    #[serde(default = "provider_database_by_default")]
    pub provider_database: bool,
    /// Whether the intro still opens by itself at a start without accounts.
    #[serde(default)]
    pub intro: IntroState,
}

fn provider_database_by_default() -> bool {
    true
}

fn reminders_by_default() -> bool {
    true
}

impl Default for GeneralSettings {
    fn default() -> Self {
        Self {
            undo_seconds: 10,
            notifications: true,
            reminders: reminders_by_default(),
            html_by_default: false,
            mark_read_seconds: 0,
            density: Density::default(),
            signature_position: SignaturePosition::default(),
            calendar_view: CalendarView::default(),
            mail_layout: MailLayout::default(),
            stacked_list_height: None,
            sidebar_width: None,
            message_sort: MessageSort::default(),
            provider_database: provider_database_by_default(),
            intro: IntroState::Due,
        }
    }
}

/// A sender address of an account, with its name and signatures.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub name: Option<String>,
    pub email: String,
    /// The id of the [`crate::Signature`] new mail from this address starts with; None: none.
    #[serde(default)]
    pub new_mail_signature: Option<String>,
    /// The id of the signature of replies and forwards from this address; None: none.
    #[serde(default)]
    pub reply_signature: Option<String>,
    /// New mail is from this address.
    pub default: bool,
}

impl Identity {
    /// `Name <email>`, or the bare address.
    pub fn label(&self) -> String {
        match self
            .name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            Some(name) => format!("{name} <{}>", self.email),
            None => self.email.clone(),
        }
    }
}

/// Whether an account takes part in Autocrypt (`autocrypt = "off" | "on" | "mutual"` in the
/// accounts file, default on).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum AutocryptMode {
    /// No `Autocrypt` header in outgoing mail.
    Off,
    /// Outgoing mail carries the own key in an `Autocrypt` header, and the keys in other
    /// people's headers are used (opportunistically, never verified) for addresses without a
    /// key in the keyring.
    #[default]
    On,
    /// As `On`, and tells others to encrypt to this account by default
    /// (`prefer-encrypt=mutual`); the compose window then suggests encryption when every
    /// recipient says so too.
    Mutual,
}

impl AutocryptMode {
    /// Autocrypt is on.
    pub fn enabled(self) -> bool {
        self != Self::Off
    }

    /// The account prefers encrypted mail (`prefer-encrypt=mutual`).
    pub fn mutual(self) -> bool {
        self == Self::Mutual
    }
}

/// Whether S/MIME certificates are checked for revocation online.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RevocationChoice {
    #[default]
    Offline,
    Online,
}

/// Whether new mail of one protection scheme starts signed and encrypted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SchemeDefaults {
    pub sign: bool,
    pub encrypt: bool,
}

/// The security settings of a mail account: `[account.openpgp]`, `[account.smime]` and
/// `[account.authentication]`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSecurity {
    /// The scheme new mail is protected with when the recipients do not decide it.
    pub scheme: ProtectionScheme,
    /// How new `OpenPGP` mail starts.
    pub openpgp: SchemeDefaults,
    /// How new S/MIME mail starts.
    pub smime: SchemeDefaults,
    pub autocrypt: AutocryptMode,
    pub check_dkim: bool,
    pub revocation: RevocationChoice,
    /// Fingerprint of the own `OpenPGP` key; None: the only secret key for the sender address.
    #[serde(default)]
    pub signing_key: Option<String>,
    /// Fingerprint of the own S/MIME certificate; None: the only one for the sender address.
    #[serde(default)]
    pub smime_certificate: Option<String>,
    /// The authserv-id of the account's own receiving server, whose `Authentication-Results`
    /// are shown; None: none are.
    #[serde(default)]
    pub authserv_id: Option<String>,
}

/// A recipient key pinned on first use (or confirmed): a different key for the address is
/// flagged instead of used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinnedKey {
    pub address: String,
    pub scheme: ProtectionScheme,
    pub fingerprint: String,
    /// Unix seconds.
    pub pinned_at: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Settings from a backend before the mail layout existed read as the stacked layout
    /// with the default list height; the layout is written in kebab case.
    #[test]
    fn the_mail_layout_defaults_to_stacked() {
        let mut value = serde_json::to_value(GeneralSettings::default()).unwrap();
        let fields = value.as_object_mut().unwrap();
        fields.remove("mail_layout");
        fields.remove("stacked_list_height");
        fields.remove("sidebar_width");
        fields.remove("message_sort");
        let old: GeneralSettings = serde_json::from_value(value).unwrap();
        assert_eq!(old.mail_layout, MailLayout::Stacked);
        assert_eq!(old.stacked_list_height, None);
        assert_eq!(old.sidebar_width, None);
        assert_eq!(old.message_sort, MessageSort::default());
        let columns = GeneralSettings {
            mail_layout: MailLayout::Columns,
            stacked_list_height: Some(300),
            sidebar_width: Some(280),
            message_sort: MessageSort {
                key: crate::SortKey::Subject,
                descending: false,
            },
            ..GeneralSettings::default()
        };
        let json = serde_json::to_value(columns).unwrap();
        assert_eq!(json["mail_layout"], "columns");
        assert_eq!(json["stacked_list_height"], 300);
        assert_eq!(json["sidebar_width"], 280);
        assert_eq!(json["message_sort"]["key"], "subject");
        assert_eq!(json["message_sort"]["descending"], false);
        assert_eq!(
            serde_json::from_value::<GeneralSettings>(json).unwrap(),
            columns
        );
    }
}
