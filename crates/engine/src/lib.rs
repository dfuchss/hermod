//! Headless sync engine of Hermod, shared by the Tauri app and the CLI.
//!
//! [`Engine`] is the façade: it keeps the offline store and runs one actor (tokio task) per
//! account. An actor owns a worker connection for syncs and fetches; when watching it also
//! keeps an IDLE connection on INBOX and polls every mailbox on an interval. Progress goes out
//! as [`EngineEvent`]s on a broadcast channel.
//!
//! POP3 accounts download into local mailboxes instead (see `pop.rs`): no IDLE, polling only,
//! and changes of their mail never go to a server.
//!
//! DAV accounts (`CardDAV` and `CalDAV` now, behind the backend-neutral traits of
//! `hermod-core`) have an actor of their own (see `dav_actor.rs`) that syncs their address
//! books and calendars into the store; the store's prefix search over the contacts and over
//! stored mail suggests recipients.
//!
//! IMAP and POP3 connections come from a [`Connector`]: [`TlsConnector`] for real servers,
//! the fakes in [`fake`] (feature `fake`) for tests.

mod accounts;
mod actor;
pub mod address_book;
mod agenda;
mod authentication;
mod autocrypt;
mod bodies;
mod calendar;
mod calendar_overrides;
mod changes;
mod collection_sync;
mod config;
mod connector;
mod contacts;
mod crypto;
mod dav;
mod dav_actor;
mod dav_collections;
mod dav_move;
mod dav_queue;
mod dav_replay;
mod discovery;
mod download;
mod drafts;
mod dto;
mod eml_tree;
mod engine;
mod error;
mod event_edit;
mod events;
mod export;
#[cfg(feature = "fake")]
pub mod fake;
#[cfg(feature = "fake")]
mod fake_pop;
mod folders;
mod ical;
mod imip;
mod import;
mod incoming;
mod invitation_calendar;
mod invitations;
mod last_view;
mod local_contacts;
mod located;
mod login_check;
mod manual;
mod news;
mod operations;
mod organizer;
mod outbox;
mod own_keys;
mod own_markdown;
mod pop;
mod protect;
mod reading;
mod relocation;
mod reminders;
mod remote_fetch;
mod remote_images;
mod replay;
mod rules;
mod schemes;
mod search;
pub mod secrets;
mod security;
mod server_search;
mod settings;
mod settings_transfer;
mod signatures;
mod smart_inbox;
mod storage;
mod store_handle;
mod sync;
mod too_large;
mod triage;
mod vcard;

pub use authentication::MailAuthenticator;
pub use config::{
    AccountConfig, AuthenticationSettings, AutocryptMode, Config, ConnectionSecurity,
    DavAccountConfig, DavCollections, DiscoverySettings, ImapServer, Incoming, Notifications,
    OpenPgpSettings, Paths, PopServer, Preferences, Sender, SmimeSettings, SmtpServer, Undo,
};
pub use connector::{CheckedLogin, Connector, PasswordSource, PopMaildrop, TlsConnector};
pub use crypto::Protection;
pub use discovery::Discoverer;
#[cfg(any(test, feature = "test-dns"))]
pub use discovery::PlantedDns;
pub use drafts::SavedDraft;
pub use dto::{compose_draft, draft_of, send_options};
pub use engine::{
    ActionId, DownloadLimits, Engine, EngineSettings, FailedDraft, MessagePlace, SendOptions,
    UndoneSend,
};
pub use error::Error;
pub use hermod_core::calendar::{CalendarId, EventId};
pub use hermod_core::collections::BackendError;
pub use hermod_core::contacts::{AddressBookId, ContactId};
pub use hermod_core::{AccountId, MailboxId, MessageId};
pub use hermod_dav::{collection_key, is_https, normalized_url};
#[cfg(windows)]
pub use hermod_gpg::CREATE_NO_WINDOW;
pub use hermod_gpg::{GpgBackend, GpgsmBackend, PassphrasePrompt, RevocationChecks};
pub use hermod_protocol::{
    AccountStorage, BodyDownload, DatabaseCompaction, DownloadOptions, DownloadPolicy,
    FolderDownload, FreeSpace, FreeSpaceRequest, ServerSearchRequest, ServerSearchResult,
};
pub use hermod_protocol::{
    AccountSummary, AddressBookSummary, AgendaItem, AgendaQuery, Attendee, CalendarOverride,
    CalendarSummary, CancelAction, ConflictChoice, ConnectionState, ContactCard, ContactDetails,
    ContactListEntry, DavAccountSummary, DavCollection, DavCollectionKind, DavConflict,
    DavItemKind, DavProblem, DisplayMessage, EngineEvent, EventDetails, EventDraft, EventReminder,
    EventStatus, EventTime, FailedMail, Frequency, Invitation, InvitationMethod, InvitationPlan,
    InvitationResponse, InvitationsBy, ItemCounts, LabeledValue, MailboxSummary, MessageSummary,
    OccurrenceRef, Participation, Person, PostalAddress, ProtectionScheme, RecipientSuggestion,
    Recurrence, Repeat, RepeatEnd, SchemeChoice, StoredCopy, SuggestionSource, SyncCounts,
};
pub use hermod_protocol::{
    HeaderCondition, MailRule, RuleAction, RuleCondition, RuleMatch, RuleRun, TextCondition,
    TextTest,
};
pub use hermod_store::{StoredContact, StoredEvent};
pub use import::TransferControl;
pub use manual::MAX_BY_HAND;
pub use operations::OutgoingMail;
pub use relocation::{
    LOCATION_FILE, MoveRequest, MoveTarget, RemovedCopy, SPACE_MARGIN, StorageLocation,
    inspect_target, move_data_dir, remove_previous, use_existing,
};
pub use reminders::{ReminderClock, ReminderScheduler, SystemClock, instant_in, local_in};
pub use settings::{Appearance, ComposeSettings, ContactsSettings, IdentityConfig, Reading};
pub use settings_transfer::MAX_SETTINGS_BYTES;
pub use triage::DeletePlan;
