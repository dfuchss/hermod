//! The user's own settings of calendars (read-only in Hermod, a colour and a name of their
//! own), kept in the accounts file with the account's choice of collections
//! ([`DavCollections::calendar_overrides`]) and never sent to the server. The store keeps the
//! calendars as the server lists them, so no sync changes these settings: they are laid over
//! each calendar read from the store ([`Overrides::apply`]) before it is shown or written to,
//! and one test decides what Hermod writes into ([`DavCollections::writable`]).

use crate::config::{DavAccountConfig, DavCollections};
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::AccountId;
use hermod_core::calendar::CalendarId;
use hermod_protocol::{CalendarOverride, DavCollectionKind};
use hermod_store::{AgendaEntry, Store, StoredCalendar};
use std::collections::HashMap;
use std::sync::PoisonError;

/// The choices of each DAV account, to see a stored calendar as the user set it up here.
#[derive(Debug, Clone, Default)]
pub(crate) struct Overrides(Vec<(AccountId, DavCollections)>);

impl Overrides {
    pub(crate) fn new(accounts: &[DavAccountConfig]) -> Self {
        Self(
            accounts
                .iter()
                .map(|account| (account.id.clone(), account.collections.clone()))
                .collect(),
        )
    }

    /// Whether `account` is one of the DAV accounts.
    pub(crate) fn has_account(&self, account: &AccountId) -> bool {
        self.choices(account).is_some()
    }

    fn choices(&self, account: &AccountId) -> Option<&DavCollections> {
        self.0
            .iter()
            .find(|(id, _)| id == account)
            .map(|(_, choices)| choices)
    }

    /// The calendar as Hermod shows and uses it: read-only also if the user made it so here,
    /// with the user's name and colour if set.
    pub(crate) fn apply(&self, calendar: StoredCalendar) -> StoredCalendar {
        match self.choices(&calendar.account) {
            Some(choices) => effective(choices, calendar),
            None => calendar,
        }
    }

    /// Whether the user made the calendar read-only in Hermod.
    pub(crate) fn read_only_here(&self, calendar: &StoredCalendar) -> bool {
        self.choices(&calendar.account)
            .is_some_and(|choices| choices.calendar_override(&calendar.remote_id).read_only)
    }

    /// The agenda's entries with the user's names and colours of their calendars.
    pub(crate) fn restyle(
        &self,
        store: &Store,
        entries: Vec<AgendaEntry>,
    ) -> Result<Vec<AgendaEntry>, hermod_store::Error> {
        let mut looks: HashMap<CalendarId, (Option<String>, Option<String>)> = HashMap::new();
        for (account, choices) in &self.0 {
            if choices.calendar_overrides.is_empty() {
                continue;
            }
            for calendar in store.calendars(account)? {
                let calendar = effective(choices, calendar);
                looks.insert(calendar.id, (calendar.display_name, calendar.color));
            }
        }
        if looks.is_empty() {
            return Ok(entries);
        }
        Ok(entries
            .into_iter()
            .map(|mut entry| {
                if let Some((name, color)) = looks.get(&entry.calendar) {
                    entry.calendar_name.clone_from(name);
                    entry.color.clone_from(color);
                }
                entry
            })
            .collect())
    }
}

/// `calendar` (as the server lists it) with the user's settings of it in `choices`.
pub(crate) fn effective(choices: &DavCollections, mut calendar: StoredCalendar) -> StoredCalendar {
    let settings = choices.calendar_override(&calendar.remote_id);
    calendar.read_only = !choices.writable(
        DavCollectionKind::Calendar,
        &calendar.remote_id,
        calendar.read_only,
    );
    if settings.name.is_some() {
        calendar.display_name = settings.name;
    }
    if settings.color.is_some() {
        calendar.color = settings.color;
    }
    calendar
}

/// Where a read-only calendar is read-only, for a sentence: `in Hermod` (the user's setting)
/// or `on the server`.
pub(crate) fn read_only_where(here: bool) -> &'static str {
    if here { "in Hermod" } else { "on the server" }
}

impl<C: Connector> Engine<C> {
    /// The user's settings of the calendars of every DAV account, as they are now.
    pub(crate) fn calendar_overrides(&self) -> Overrides {
        Overrides::new(
            &self
                .dav_accounts
                .read()
                .unwrap_or_else(PoisonError::into_inner),
        )
    }

    /// Sets the user's own settings of the calendar `href` of the DAV account (see
    /// [`CalendarOverride`]; empty: as the server has it): read-only in Hermod, a colour
    /// (`#rrggbb`) and a name shown instead of the server's. Kept in the accounts file only,
    /// never sent to the server, and kept by every sync. A colour that is no `#rrggbb` is
    /// refused.
    ///
    /// Made read-only, the calendar is no longer the default for new events: the default is
    /// cleared in the same save (new events then go to the first writable calendar, as with
    /// no default), rather than refused, so the switch never needs another step first; made
    /// writable again, it does not become the default again by itself.
    pub async fn set_calendar_override(
        &self,
        account: &AccountId,
        href: &str,
        settings: CalendarOverride,
    ) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        self.dav_account(account)?;
        let listed = self
            .listed_collection(account, DavCollectionKind::Calendar, href)
            .await?;
        let color = settings.color.as_deref();
        if color.is_some() && crate::ical::calendar_color(color).is_none() {
            return Err(Error::InvalidSettings(
                "A calendar colour is written #rrggbb.".to_owned(),
            ));
        }
        let read_only = settings.read_only;
        let href = listed.remote_id;
        self.commit_dav_accounts(|accounts| {
            for known in accounts.iter_mut().filter(|known| known.id == *account) {
                let choices = &mut known.collections;
                if read_only && choices.is_chosen_default(DavCollectionKind::Calendar, &href) {
                    choices.set_default(DavCollectionKind::Calendar, None);
                }
                choices.set_calendar_override(&href, settings.clone());
            }
            Ok(())
        })
        .await?;
        // The reminders read the calendars again; nothing changes on the server.
        self.reminders.calendars_changed();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stored(remote_id: &str, read_only: bool) -> StoredCalendar {
        StoredCalendar {
            id: CalendarId(1),
            account: AccountId::new("cloud").expect("account id"),
            remote_id: remote_id.to_owned(),
            display_name: Some("Team".to_owned()),
            color: Some("#112233".to_owned()),
            sync_token: None,
            event_count: 0,
            read_only,
        }
    }

    #[test]
    fn a_calendar_shows_the_users_name_and_colour_else_the_servers() {
        let mut choices = DavCollections::default();
        let plain = effective(&choices, stored("/cal/team/", false));
        assert_eq!(plain, stored("/cal/team/", false), "nothing set");
        choices.set_calendar_override(
            "/cal/team",
            CalendarOverride {
                read_only: false,
                color: Some("#AABBCC".to_owned()),
                name: Some("Our team".to_owned()),
            },
        );
        let shown = effective(&choices, stored("/cal/team/", false));
        assert_eq!(shown.display_name.as_deref(), Some("Our team"));
        assert_eq!(shown.color.as_deref(), Some("#aabbcc"));
        assert!(!shown.read_only);
        // Only a colour: the server's name stays, and the other way round.
        choices.set_calendar_override(
            "/cal/team",
            CalendarOverride {
                color: Some("#000000".to_owned()),
                ..CalendarOverride::default()
            },
        );
        let shown = effective(&choices, stored("/cal/team/", false));
        assert_eq!(shown.display_name.as_deref(), Some("Team"));
        assert_eq!(shown.color.as_deref(), Some("#000000"));
        // Another calendar is untouched.
        assert_eq!(
            effective(&choices, stored("/cal/home/", false)),
            stored("/cal/home/", false)
        );
    }

    #[test]
    fn read_only_here_makes_the_calendar_read_only_wherever_it_is_used() {
        let account = DavAccountConfig {
            id: AccountId::new("cloud").unwrap(),
            url: "https://cloud.example.org".to_owned(),
            username: "ada".to_owned(),
            contacts: true,
            calendars: true,
            insecure_plain_loopback: false,
            invitations_by: hermod_protocol::InvitationsBy::default(),
            collections: DavCollections::default(),
        };
        let mut set = account.clone();
        set.collections.set_calendar_override(
            "/cal/team/",
            CalendarOverride {
                read_only: true,
                ..CalendarOverride::default()
            },
        );
        let none = Overrides::new(std::slice::from_ref(&account));
        let here = Overrides::new(std::slice::from_ref(&set));
        assert!(!none.apply(stored("/cal/team/", false)).read_only);
        assert!(!none.read_only_here(&stored("/cal/team/", false)));
        assert!(here.apply(stored("/cal/team/", false)).read_only);
        assert!(here.read_only_here(&stored("/cal/team/", false)));
        assert!(here.apply(stored("/cal/team/", true)).read_only, "both");
        assert!(!here.apply(stored("/cal/home/", false)).read_only);
        assert!(here.has_account(&account.id));
        assert!(!Overrides::default().has_account(&account.id));
        // An unknown account's calendar is as stored.
        assert!(
            !Overrides::default()
                .apply(stored("/cal/team/", false))
                .read_only
        );
    }
}
