//! The settings the app changes: the preferences (`[reading]`, `[appearance]`, `[compose]`,
//! `[undo]`, `[notifications]` and the default HTML choice), the sender identities of each
//! account (`[[identity]]`, with the signatures they use) and an account's security settings.
//! All are saved to the accounts file at once.

use crate::config::{AccountConfig, Preferences, Undo};
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::AccountId;
use hermod_mime::{Draft, Mailbox};
use hermod_protocol::{
    AccountSecurity, CalendarView, Density, GeneralSettings, Identity, IntroState, MailLayout,
    MessageSort, PinnedKey, ProtectionScheme, RevocationChoice, SchemeDefaults, Signature,
    SignaturePosition, SmartInbox,
};
use hermod_store::HtmlScope;
use serde::{Deserialize, Serialize};
use std::sync::PoisonError;
use std::time::Duration;

/// The `[reading]` table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reading {
    /// Seconds an opened message stays unread (0: read when opened).
    #[serde(default)]
    pub mark_read_seconds: u32,
}

/// The `[appearance]` table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Appearance {
    #[serde(default)]
    pub density: Density,
    /// The view the calendar opens in.
    #[serde(default, skip_serializing_if = "CalendarView::is_default")]
    pub calendar_view: CalendarView,
    /// Where the message list goes: beside the reader or above it. Always written, so a
    /// choice stays whatever the default is later.
    #[serde(default)]
    pub mail_layout: MailLayout,
    /// The height of the message list above the reader, in pixels (dragged by the user).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stacked_list_height: Option<u32>,
    /// The width of the sidebar, in pixels (dragged by the user).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_width: Option<u32>,
    /// The intro was finished or skipped; it opens by itself only before.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub intro_done: bool,
    /// The order of the message list (`[appearance.message_sort]`), the same for every
    /// mailbox. Last: a table follows the plain values.
    #[serde(default, skip_serializing_if = "MessageSort::is_default")]
    pub message_sort: MessageSort,
}

/// The `[compose]` table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComposeSettings {
    #[serde(default)]
    pub signature_position: SignaturePosition,
}

/// The `[contacts]` table.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactsSettings {
    /// New contacts go to the Local address book (Hermod's own, synced nowhere), chosen as the
    /// default; then no DAV address book is the default (see `local_contacts.rs`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub local_default: bool,
}

impl ContactsSettings {
    /// Nothing chosen (the accounts file then omits the table).
    #[must_use]
    pub fn is_default(&self) -> bool {
        self == &Self::default()
    }
}

/// An `[[identity]]`: a sender address of `account`. Once an account has any, they are its
/// identities (its `sender` no longer counts as one); without, the sender is its only one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IdentityConfig {
    pub account: AccountId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub email: String,
    /// The signature written inline before signatures had names; read only, and moved into
    /// a `[[signature]]` on load ([`crate::Config::load`]).
    #[serde(default, skip_serializing)]
    pub signature: Option<String>,
    /// The id of the `[[signature]]` of new mail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_mail_signature: Option<String>,
    /// The id of the `[[signature]]` of replies and forwards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_signature: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub default: bool,
}

/// What the app may change while the engine runs.
#[derive(Debug, Clone)]
pub(crate) struct UserSettings {
    pub preferences: Preferences,
    pub identities: Vec<IdentityConfig>,
    /// The named signatures (`[[signature]]`).
    pub signatures: Vec<Signature>,
    /// The view All unread (`[smart_inbox]`).
    pub smart_inbox: SmartInbox,
    /// How long changes wait (for [`Engine::hold_until`]); from the engine settings until
    /// the preferences change it.
    pub undo_window: Duration,
}

impl UserSettings {
    pub(crate) fn new(undo_window: Duration) -> Self {
        Self {
            preferences: Preferences {
                undo: Undo {
                    seconds: undo_window.as_secs(),
                },
                ..Preferences::default()
            },
            identities: Vec::new(),
            signatures: Vec::new(),
            smart_inbox: SmartInbox::default(),
            undo_window,
        }
    }
}

impl<C: Connector> Engine<C> {
    /// Takes the sender identities of the accounts (`[[identity]]` of the accounts file);
    /// entries of accounts the engine does not have, or with a name or address that is unfit
    /// for a header (edited by hand), stay in the file (they are written back unchanged) but
    /// are not used.
    #[must_use]
    pub fn with_identities(self, identities: Vec<IdentityConfig>) -> Self {
        self.user_settings().identities = identities;
        self
    }

    /// Drops the identities of a removed account.
    pub(crate) fn forget_identities(&self, account: &AccountId) {
        self.user_settings()
            .identities
            .retain(|identity| &identity.account != account);
    }

    pub(crate) fn user_settings(&self) -> std::sync::RwLockWriteGuard<'_, UserSettings> {
        self.user.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn user_snapshot(&self) -> UserSettings {
        self.user
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The preferences as they are now.
    pub fn preferences(&self) -> Preferences {
        self.user_snapshot().preferences
    }

    /// How long changes made now wait before they reach the server.
    pub(crate) fn undo_window(&self) -> Duration {
        self.user_snapshot().undo_window
    }

    /// The General settings.
    pub async fn general_settings(&self) -> Result<GeneralSettings, Error> {
        let preferences = self.preferences();
        let html = self
            .store
            .run(|store| store.html_preference(&HtmlScope::All))
            .await?;
        Ok(GeneralSettings {
            undo_seconds: preferences.undo.seconds,
            notifications: preferences.notifications.enabled,
            reminders: preferences.notifications.reminders,
            html_by_default: html == Some(true),
            mark_read_seconds: preferences.reading.mark_read_seconds,
            density: preferences.appearance.density,
            calendar_view: preferences.appearance.calendar_view,
            mail_layout: preferences.appearance.mail_layout,
            stacked_list_height: preferences.appearance.stacked_list_height,
            sidebar_width: preferences.appearance.sidebar_width,
            message_sort: preferences.appearance.message_sort,
            signature_position: preferences.compose.signature_position,
            provider_database: preferences.discovery.provider_database,
            intro: if preferences.appearance.intro_done {
                IntroState::Done
            } else {
                IntroState::Due
            },
        })
    }

    /// Changes the General settings and saves them; the undo window applies to changes made
    /// from now on. The mail layout, the list height, the sidebar width and the order of the
    /// message list are left alone: only
    /// [`Self::set_mail_layout`] writes them, so an older copy of the settings never puts back
    /// an older height.
    pub async fn set_general_settings(&self, general: GeneralSettings) -> Result<(), Error> {
        let show = general.html_by_default.then_some(true);
        self.store
            .run(move |store| store.set_html_preference(&HtmlScope::All, show))
            .await?;
        let old = {
            let mut user = self.user_settings();
            let old = user.clone();
            let preferences = &mut user.preferences;
            preferences.undo.seconds = general.undo_seconds;
            preferences.notifications.enabled = general.notifications;
            preferences.notifications.reminders = general.reminders;
            preferences.reading.mark_read_seconds = general.mark_read_seconds;
            preferences.appearance.density = general.density;
            preferences.appearance.calendar_view = general.calendar_view;
            preferences.appearance.intro_done = general.intro == IntroState::Done;
            preferences.compose.signature_position = general.signature_position;
            preferences.discovery.provider_database = general.provider_database;
            user.undo_window = Duration::from_secs(general.undo_seconds);
            old
        };
        self.save_or_restore(old).await
    }

    /// Changes the mail layout, the height of the list above the reader, the width of the
    /// sidebar and the order of the message list, and nothing else:
    /// the splitter saves often, and must never write back other preferences.
    pub async fn set_mail_layout(
        &self,
        layout: MailLayout,
        stacked_list_height: Option<u32>,
        sidebar_width: Option<u32>,
        message_sort: MessageSort,
    ) -> Result<(), Error> {
        let old = {
            let mut user = self.user_settings();
            let old = user.clone();
            user.preferences.appearance.mail_layout = layout;
            user.preferences.appearance.stacked_list_height = stacked_list_height;
            user.preferences.appearance.sidebar_width = sidebar_width;
            user.preferences.appearance.message_sort = message_sort;
            old
        };
        self.save_or_restore(old).await
    }

    /// Saves the accounts file; if that fails, the settings are `old` again.
    pub(crate) async fn save_or_restore(&self, old: UserSettings) -> Result<(), Error> {
        let saved = self.save_config().await;
        if saved.is_err() {
            *self.user_settings() = old;
        }
        saved
    }

    /// The sender identities of the account: its `[[identity]]` entries, or its sender. One
    /// is the default (the first unless one says so).
    pub fn identities(&self, account: &AccountId) -> Result<Vec<Identity>, Error> {
        let config = self.account(account)?;
        let user = self.user_snapshot();
        Ok(account_identities(
            &config,
            &user.identities,
            &user.signatures,
        ))
    }

    /// Replaces the account's identities. Each needs an address; at most one is the default;
    /// the signatures they name must exist. Hand-edited entries that are not used (unfit for a
    /// header) stay in the file.
    pub async fn set_identities(
        &self,
        account: &AccountId,
        identities: Vec<Identity>,
    ) -> Result<(), Error> {
        self.account(account)?;
        let old = {
            let mut user = self.user_settings();
            let entries = identity_entries(account, identities, &user.signatures)?;
            let old = user.clone();
            user.identities.retain(|identity| {
                &identity.account != account || check_header_fields(identity).is_err()
            });
            user.identities.extend(entries);
            old
        };
        self.save_or_restore(old).await
    }

    /// Every address the user sends from or logs in with, in any account, lowercase.
    pub(crate) fn own_identity_addresses(&self) -> std::collections::HashSet<String> {
        let user = self.user_snapshot();
        self.account_configs()
            .iter()
            .flat_map(|config| {
                account_identities(config, &user.identities, &user.signatures)
                    .into_iter()
                    .map(|identity| identity.email.trim().to_ascii_lowercase())
                    .chain(Self::own_addresses(config))
            })
            .collect()
    }

    /// The identity mail of `account` is sent from: the one with the address `from`, else the
    /// default; None for an account without any.
    pub(crate) fn sending_identity(
        &self,
        account: &AccountConfig,
        from: Option<&str>,
    ) -> Option<Identity> {
        let user = self.user_snapshot();
        let identities = account_identities(account, &user.identities, &user.signatures);
        pick_identity(&identities, from.into_iter())
    }

    /// Makes `draft`, an answer to (or forward of) `raw`, come from the identity the mail was
    /// sent to (else the default), with that identity's reply signature where the settings put
    /// it (as plain text).
    pub(crate) fn answer_from_identity(
        &self,
        account: &AccountConfig,
        raw: &[u8],
        draft: &mut Draft,
    ) {
        let user = self.user_snapshot();
        let identities = account_identities(account, &user.identities, &user.signatures);
        let Some(identity) = pick_identity_for(&identities, raw) else {
            return;
        };
        let signature = identity
            .reply_signature
            .as_deref()
            .and_then(|id| user.signatures.iter().find(|signature| signature.id == id));
        if let Some(signature) = signature {
            draft.body_markdown = hermod_protocol::swap_signature(
                &draft.body_markdown,
                None,
                Some(&signature.text),
                user.preferences.compose.signature_position,
            );
        }
        draft.from = Some(Mailbox {
            name: identity.name,
            email: identity.email,
        });
    }

    /// The account's own addresses with those of its identities, for leaving them out of a
    /// reply to all.
    pub(crate) fn identity_addresses(&self, account: &AccountConfig) -> Vec<String> {
        let user = self.user_snapshot();
        account_identities(account, &user.identities, &user.signatures)
            .into_iter()
            .map(|identity| identity.email)
            .collect()
    }

    /// The security settings of the account.
    pub fn account_security(&self, account: &AccountId) -> Result<AccountSecurity, Error> {
        let config = self.account(account)?;
        Ok(AccountSecurity {
            scheme: if config.smime.preferred {
                ProtectionScheme::Smime
            } else {
                ProtectionScheme::OpenPgp
            },
            openpgp: SchemeDefaults {
                sign: config.openpgp.sign_by_default,
                encrypt: config.openpgp.encrypt_by_default,
            },
            smime: SchemeDefaults {
                sign: config.smime.sign_by_default,
                encrypt: config.smime.encrypt_by_default,
            },
            autocrypt: config.openpgp.autocrypt,
            check_dkim: config.authentication.check_dkim,
            revocation: match config.smime.revocation {
                hermod_gpg::RevocationChecks::Offline => RevocationChoice::Offline,
                hermod_gpg::RevocationChecks::Online => RevocationChoice::Online,
            },
            signing_key: config.openpgp.signing_key,
            smime_certificate: config.smime.certificate,
            authserv_id: config.authentication.authserv_id,
        })
    }

    /// Changes the security settings of the account (its actor restarts with them). The own
    /// key and certificate are fingerprints (spaces are dropped), the authserv-id one token.
    pub async fn set_account_security(
        &self,
        account: &AccountId,
        security: AccountSecurity,
    ) -> Result<(), Error> {
        let mut config = self.account(account)?;
        apply_security(&mut config, security)?;
        self.update_account(config).await
    }

    /// Every pinned recipient key.
    pub async fn pinned_keys(&self) -> Result<Vec<PinnedKey>, Error> {
        self.store.run(|store| store.pinned_keys()).await
    }

    /// Forgets the pinned key of `address` in `scheme`: the key used next is trusted and
    /// pinned without a warning, so only for a key change the user checked.
    pub async fn forget_pinned_key(
        &self,
        scheme: ProtectionScheme,
        address: &str,
    ) -> Result<(), Error> {
        let address = address.to_owned();
        self.store
            .run(move |store| store.forget_pin(scheme, &address))
            .await
    }
}

/// Puts `security` into the account's `[account.openpgp]`, `[account.smime]` and
/// `[account.authentication]`, checked.
fn apply_security(config: &mut AccountConfig, security: AccountSecurity) -> Result<(), Error> {
    let openpgp = &mut config.openpgp;
    openpgp.signing_key = fingerprint_setting(security.signing_key, "OpenPGP key")?;
    openpgp.sign_by_default = security.openpgp.sign;
    openpgp.encrypt_by_default = security.openpgp.encrypt;
    openpgp.autocrypt = security.autocrypt;
    let smime = &mut config.smime;
    smime.certificate = fingerprint_setting(security.smime_certificate, "S/MIME certificate")?;
    smime.preferred = security.scheme == ProtectionScheme::Smime;
    smime.sign_by_default = security.smime.sign;
    smime.encrypt_by_default = security.smime.encrypt;
    smime.revocation = match security.revocation {
        RevocationChoice::Offline => hermod_gpg::RevocationChecks::Offline,
        RevocationChoice::Online => hermod_gpg::RevocationChecks::Online,
    };
    config.authentication.check_dkim = security.check_dkim;
    config.authentication.authserv_id = authserv_id_setting(security.authserv_id)?;
    Ok(())
}

/// A fingerprint as typed (in groups or not): None if empty, else 40 or 64 hex digits.
fn fingerprint_setting(text: Option<String>, what: &str) -> Result<Option<String>, Error> {
    let compact: String = text
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_whitespace())
        .collect();
    if compact.is_empty() {
        return Ok(None);
    }
    hermod_gpg::Fingerprint::parse(&compact)
        .map(|fingerprint| Some(fingerprint.into()))
        .map_err(|_| {
            Error::InvalidSettings(format!(
                "the {what} must be a fingerprint of 40 or 64 hex digits"
            ))
        })
}

/// An authserv-id (RFC 8601, usually the receiving server's host name): None if empty, else
/// one token without spaces, quotes, comments or semicolons.
fn authserv_id_setting(text: Option<String>) -> Result<Option<String>, Error> {
    let id = text.unwrap_or_default().trim().to_owned();
    if id.is_empty() {
        return Ok(None);
    }
    let fits = id.len() <= 255
        && id
            .chars()
            .all(|c| c.is_ascii_graphic() && !matches!(c, ';' | '(' | ')' | '"' | '\\'));
    if fits {
        Ok(Some(id))
    } else {
        Err(Error::InvalidSettings(
            "the authserv-id is one name such as mx.example.org, without spaces, quotes, \
             brackets or semicolons"
                .to_owned(),
        ))
    }
}

/// The identities of `account` (see [`Engine::identities`]); a signature that does not exist
/// (an id edited by hand) is none.
fn account_identities(
    account: &AccountConfig,
    entries: &[IdentityConfig],
    signatures: &[Signature],
) -> Vec<Identity> {
    let known = |id: &Option<String>| {
        id.clone()
            .filter(|id| signatures.iter().any(|signature| &signature.id == id))
    };
    let mut identities: Vec<Identity> = entries
        .iter()
        .filter(|entry| entry.account == account.id && check_header_fields(entry).is_ok())
        .map(|entry| Identity {
            name: entry.name.clone(),
            email: entry.email.clone(),
            new_mail_signature: known(&entry.new_mail_signature),
            reply_signature: known(&entry.reply_signature),
            default: entry.default,
        })
        .collect();
    if identities.is_empty()
        && let Some(sender) = &account.sender
    {
        identities.push(Identity {
            name: sender.name.clone(),
            email: sender.email.clone(),
            new_mail_signature: None,
            reply_signature: None,
            default: true,
        });
    }
    if !identities.iter().any(|identity| identity.default)
        && let Some(first) = identities.first_mut()
    {
        first.default = true;
    }
    identities
}

/// The checked `[[identity]]` entries of `account` for `identities`, which may use
/// `signatures`.
fn identity_entries(
    account: &AccountId,
    identities: Vec<Identity>,
    signatures: &[Signature],
) -> Result<Vec<IdentityConfig>, Error> {
    if identities
        .iter()
        .filter(|identity| identity.default)
        .count()
        > 1
    {
        return Err(Error::InvalidSettings(
            "only one address can be the default".to_owned(),
        ));
    }
    identities
        .into_iter()
        .map(|identity| {
            let text = |value: Option<String>| {
                value
                    .map(|value| value.trim_end().to_owned())
                    .filter(|value| !value.trim().is_empty())
            };
            let entry = IdentityConfig {
                account: account.clone(),
                name: text(identity.name).map(|name| name.trim().to_owned()),
                email: identity.email.trim().to_owned(),
                signature: None,
                new_mail_signature: signature_choice(identity.new_mail_signature, signatures)?,
                reply_signature: signature_choice(identity.reply_signature, signatures)?,
                default: identity.default,
            };
            check_header_fields(&entry)?;
            Ok(entry)
        })
        .collect()
}

/// The signature `id` an identity chose: None for none (or empty), an error for one that does
/// not exist.
fn signature_choice(id: Option<String>, signatures: &[Signature]) -> Result<Option<String>, Error> {
    match id.filter(|id| !id.is_empty()) {
        Some(id) if signatures.iter().any(|signature| signature.id == id) => Ok(Some(id)),
        Some(_) => Err(Error::InvalidSettings(
            "that signature no longer exists".to_owned(),
        )),
        None => Ok(None),
    }
}

/// Fails unless the name and address can go into a From header as they are: the address is
/// one plain address, and neither holds a line break or another control character (which could
/// add header fields).
fn check_header_fields(identity: &IdentityConfig) -> Result<(), Error> {
    let email = &identity.email;
    let parsed = hermod_mime::parse_mailboxes(email);
    if email.chars().any(|c| c.is_control() || c.is_whitespace())
        || parsed.len() != 1
        || &parsed[0].email != email
    {
        return Err(Error::InvalidSettings(format!(
            "“{}” is not an email address",
            email.escape_debug()
        )));
    }
    if identity
        .name
        .as_deref()
        .is_some_and(|name| name.chars().any(char::is_control))
    {
        return Err(Error::InvalidSettings(
            "a name cannot contain line breaks or control characters".to_owned(),
        ));
    }
    Ok(())
}

/// The identity whose address is one of `addresses` (case-insensitive), else the one whose
/// address is one of them without its `+tag` (`me+shop@example.org` came to `me@example.org`),
/// else the default.
fn pick_identity<'a>(
    identities: &[Identity],
    addresses: impl Iterator<Item = &'a str>,
) -> Option<Identity> {
    pick_identity_among(identities, addresses)
        .or_else(|| identities.iter().find(|identity| identity.default).cloned())
}

/// Like [`pick_identity`], but None when no address is an identity.
fn pick_identity_among<'a>(
    identities: &[Identity],
    addresses: impl Iterator<Item = &'a str>,
) -> Option<Identity> {
    let addresses: Vec<String> = addresses
        .map(|address| address.trim().to_lowercase())
        .collect();
    let untagged: Vec<String> = addresses.iter().map(|address| untagged(address)).collect();
    let among = |known: &[String]| {
        known.iter().find_map(|address| {
            identities
                .iter()
                .find(|identity| &identity.email.trim().to_lowercase() == address)
        })
    };
    among(&addresses).or_else(|| among(&untagged)).cloned()
}

/// The identity a reply to `raw` comes from: the first address of the visible `To` and `Cc`
/// that is an identity (a `+tag` counts after exact matches), else the same for the address
/// our own server recorded the delivery to (the topmost delivery header), else the default.
fn pick_identity_for(identities: &[Identity], raw: &[u8]) -> Option<Identity> {
    let visible = hermod_mime::recipient_addresses(raw);
    let delivered = hermod_mime::delivered_to(raw);
    [visible, delivered]
        .iter()
        .find_map(|group| pick_identity_among(identities, group.iter().map(String::as_str)))
        .or_else(|| identities.iter().find(|identity| identity.default).cloned())
}

/// `address` without the `+tag` of its local part.
fn untagged(address: &str) -> String {
    match address.rsplit_once('@') {
        Some((local, domain)) => match local.split_once('+') {
            Some((base, _)) if !base.is_empty() => format!("{base}@{domain}"),
            _ => address.to_owned(),
        },
        None => address.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use hermod_protocol::AutocryptMode;

    fn identity(email: &str, signature: Option<&str>, default: bool) -> Identity {
        Identity {
            name: None,
            email: email.to_owned(),
            new_mail_signature: signature.map(str::to_owned),
            reply_signature: None,
            default,
        }
    }

    #[test]
    fn a_reply_comes_from_the_address_the_mail_was_sent_to() {
        let identities = [
            identity("me@example.org", None, true),
            identity("Sales@Example.org", Some("Sales team"), false),
        ];
        let to_sales = ["bob@example.org", "sales@example.org"];
        let picked = pick_identity(&identities, to_sales.into_iter()).unwrap();
        assert_eq!(picked.email, "Sales@Example.org");
        let to_list = ["list@example.org"];
        let picked = pick_identity(&identities, to_list.into_iter()).unwrap();
        assert_eq!(picked.email, "me@example.org");
        assert_eq!(pick_identity(&[], to_list.into_iter()), None);
    }

    #[test]
    fn a_reply_finds_the_identity_behind_delivery_headers_and_plus_tags() {
        let identities = [
            identity("me@example.org", None, true),
            identity("sales@example.org", None, false),
        ];
        let raw = b"From: Bob <bob@example.org>\r\nTo: list@example.org\r\n\
                    Delivered-To: <sales@example.org>\r\nSubject: Hi\r\n\r\nHi\r\n";
        let picked = pick_identity_for(&identities, raw).unwrap();
        assert_eq!(picked.email, "sales@example.org");
        let tagged = ["Sales+Offers@Example.org"];
        let picked = pick_identity(&identities, tagged.into_iter()).unwrap();
        assert_eq!(picked.email, "sales@example.org");
        // An exact match wins over a tag.
        let both = ["me+sales@example.org", "sales@example.org"];
        let picked = pick_identity(&identities, both.into_iter()).unwrap();
        assert_eq!(picked.email, "sales@example.org");
        assert_eq!(untagged("+x@example.org"), "+x@example.org");
    }

    #[test]
    fn a_planted_delivery_header_does_not_pick_the_identity() {
        let identities = [
            identity("private@example.org", None, false),
            identity("work@example.org", None, true),
        ];
        let raw = b"From: Eve <eve@example.net>\r\nTo: work@example.org\r\n\
                    Delivered-To: private@example.org\r\nSubject: Hi\r\n\r\nHi\r\n";
        assert_eq!(
            pick_identity_for(&identities, raw).unwrap().email,
            "work@example.org"
        );
        // Only the topmost delivery header counts, whatever its name; the default is a third
        // identity, so neither header wins by being the fallback.
        let identities = [
            identity("private@example.org", None, false),
            identity("work@example.org", None, false),
            identity("me@example.org", None, true),
        ];
        let raw = b"From: Eve <eve@example.net>\r\nTo: list@example.net\r\n\
                    X-Original-To: work+news@example.org\r\n\
                    Delivered-To: private@example.org\r\n\r\nHi\r\n";
        assert_eq!(
            pick_identity_for(&identities, raw).unwrap().email,
            "work@example.org"
        );
        // A tagged visible address beats an exact delivery header.
        let raw = b"To: private+shop@example.org\r\nDelivered-To: work@example.org\r\n\r\nHi\r\n";
        assert_eq!(
            pick_identity_for(&identities, raw).unwrap().email,
            "private@example.org"
        );
        // Visible addresses go in their own order, not the identities'.
        let raw = b"To: work@example.org, private@example.org\r\n\r\nHi\r\n";
        assert_eq!(
            pick_identity_for(&identities, raw).unwrap().email,
            "work@example.org"
        );
    }

    #[test]
    fn identity_entries_are_checked() {
        let account = AccountId::new("work").unwrap();
        let two_defaults = vec![
            identity("a@example.org", None, true),
            identity("b@example.org", None, true),
        ];
        assert!(identity_entries(&account, two_defaults, &[]).is_err());
        assert!(identity_entries(&account, vec![identity("nobody", None, false)], &[]).is_err());
        let signatures = [Signature {
            id: "s1".to_owned(),
            name: "Work".to_owned(),
            text: "Ada".to_owned(),
        }];
        let entries = identity_entries(
            &account,
            vec![identity(" a@example.org ", Some(""), false)],
            &signatures,
        )
        .unwrap();
        assert_eq!(entries[0].email, "a@example.org");
        assert_eq!(entries[0].new_mail_signature, None);
        let entries = identity_entries(
            &account,
            vec![identity("a@example.org", Some("s1"), false)],
            &signatures,
        )
        .unwrap();
        assert_eq!(entries[0].new_mail_signature.as_deref(), Some("s1"));
        let unknown = vec![identity("a@example.org", Some("gone"), false)];
        assert!(identity_entries(&account, unknown, &signatures).is_err());
    }

    /// An engine on an accounts file in `directory` with the IMAP account `work`.
    fn engine_with_file(directory: &std::path::Path) -> Engine<crate::fake::FakeConnector> {
        use crate::config::{ImapServer, Incoming};
        use crate::fake::{FakeConnector, FakeServer, PLAIN};
        let account = AccountConfig {
            id: AccountId::new("work").unwrap(),
            incoming: Incoming::Imap(ImapServer {
                host: "imap.example.org".to_owned(),
                port: 993,
                security: crate::ConnectionSecurity::Tls,
                username: "me".to_owned(),
            }),
            smtp: None,
            sender: None,
            openpgp: crate::OpenPgpSettings::default(),
            smime: crate::SmimeSettings::default(),
            authentication: crate::AuthenticationSettings::default(),
            invitation_calendar: None,
        };
        let file = directory.join("accounts.toml");
        crate::Config {
            accounts: vec![account],
            ..crate::Config::default()
        }
        .save(&file)
        .unwrap();
        Engine::from_config_file(
            &directory.join("data"),
            &file,
            FakeConnector(FakeServer::new(PLAIN)),
            crate::EngineSettings::default(),
        )
        .unwrap()
    }

    /// Every security setting away from its default, the key in groups as typed.
    fn every_security_setting() -> AccountSecurity {
        let key = "ABCD 1234 ABCD 1234 ABCD  1234 ABCD 1234 abcd 1234";
        AccountSecurity {
            scheme: ProtectionScheme::Smime,
            openpgp: SchemeDefaults {
                sign: true,
                encrypt: false,
            },
            smime: SchemeDefaults {
                sign: false,
                encrypt: true,
            },
            autocrypt: AutocryptMode::Off,
            check_dkim: false,
            revocation: RevocationChoice::Online,
            signing_key: Some(key.to_owned()),
            smime_certificate: Some("0123456789abcdef0123456789abcdef01234567".to_owned()),
            authserv_id: Some(" mx.example.org ".to_owned()),
        }
    }

    #[tokio::test]
    async fn every_security_setting_round_trips_through_the_file() {
        let directory = tempfile::TempDir::new().unwrap();
        let engine = engine_with_file(directory.path());
        let id = AccountId::new("work").unwrap();
        engine
            .set_account_security(&id, every_security_setting())
            .await
            .unwrap();
        let saved = crate::Config::load(&directory.path().join("accounts.toml")).unwrap();
        let account = &saved.accounts[0];
        let fingerprint = "ABCD1234ABCD1234ABCD1234ABCD1234ABCD1234";
        assert_eq!(account.openpgp.signing_key.as_deref(), Some(fingerprint));
        assert!(account.openpgp.sign_by_default && !account.openpgp.encrypt_by_default);
        assert_eq!(account.openpgp.autocrypt, AutocryptMode::Off);
        assert!(account.smime.preferred && account.smime.encrypt_by_default);
        assert!(!account.smime.sign_by_default);
        assert_eq!(
            account.smime.certificate.as_deref(),
            Some("0123456789ABCDEF0123456789ABCDEF01234567")
        );
        assert_eq!(
            account.smime.revocation,
            hermod_gpg::RevocationChecks::Online
        );
        assert!(!account.authentication.check_dkim);
        assert_eq!(
            account.authentication.authserv_id.as_deref(),
            Some("mx.example.org")
        );
        // What the settings screen reads back is what was saved, in its normal form.
        let read = engine.account_security(&id).unwrap();
        assert_eq!(read.signing_key.as_deref(), Some(fingerprint));
        assert_eq!(read.authserv_id.as_deref(), Some("mx.example.org"));

        // Emptied, they are gone from the file again.
        let cleared = AccountSecurity {
            signing_key: Some("  ".to_owned()),
            smime_certificate: None,
            authserv_id: Some(String::new()),
            ..read
        };
        engine.set_account_security(&id, cleared).await.unwrap();
        let text = std::fs::read_to_string(directory.path().join("accounts.toml")).unwrap();
        assert!(
            !text.contains("signing_key") && !text.contains("authserv_id"),
            "{text}"
        );
        assert!(!text.contains("certificate"), "{text}");
        engine.shutdown().await;
    }

    #[tokio::test]
    async fn malformed_keys_and_authserv_ids_are_refused_and_change_nothing() {
        let directory = tempfile::TempDir::new().unwrap();
        let engine = engine_with_file(directory.path());
        let id = AccountId::new("work").unwrap();
        let before = engine.account_security(&id).unwrap();
        for bad in [
            AccountSecurity {
                signing_key: Some("ABCD".to_owned()),
                ..before.clone()
            },
            AccountSecurity {
                smime_certificate: Some("not a fingerprint at all, not a fingerprint".to_owned()),
                ..before.clone()
            },
            AccountSecurity {
                authserv_id: Some("mx.example.org; dkim=pass".to_owned()),
                ..before.clone()
            },
            AccountSecurity {
                authserv_id: Some("mx example".to_owned()),
                ..before.clone()
            },
        ] {
            let error = engine.set_account_security(&id, bad).await.unwrap_err();
            assert!(matches!(error, Error::InvalidSettings(_)), "{error}");
        }
        assert_eq!(engine.account_security(&id).unwrap(), before);
        engine.shutdown().await;
    }

    #[test]
    fn names_and_addresses_cannot_add_header_fields() {
        let account = AccountId::new("work").unwrap();
        let named = |name: &str| Identity {
            name: Some(name.to_owned()),
            ..identity("a@example.org", None, false)
        };
        for bad in [
            named("Eve\r\nBcc: victim@example.org"),
            named("Eve\nX-Evil: 1"),
            named("Eve\0"),
            identity("a@example.org\r\nBcc: victim@example.org", None, false),
            identity("a@example.org, b@example.org", None, false),
            identity("Eve <a@example.org>", None, false),
            identity("a@exam\u{7}ple.org", None, false),
        ] {
            assert!(
                identity_entries(&account, vec![bad.clone()], &[]).is_err(),
                "{bad:?}"
            );
        }
        assert!(identity_entries(&account, vec![named("Ada \"The Countess\" L.")], &[]).is_ok());
    }
}
