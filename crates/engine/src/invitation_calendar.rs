//! The calendar a mail account's invitations are answered into: chosen per mail account in
//! its settings, kept in the accounts file by the DAV account and the calendar's URL
//! ([`collection_key`], like the collection choices), so it survives a renamed calendar. The
//! choice only counts while the calendar exists, is synced and can be written (also not made
//! read-only in Hermod, see `calendar_overrides.rs`); otherwise answers go to the default
//! calendar as if none were chosen.

use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use hermod_core::AccountId;
use hermod_core::calendar::CalendarId;
use hermod_dav::collection_key;
use hermod_protocol::{AccountCalendar, DavCollectionKind};

impl<C: Connector> Engine<C> {
    /// The calendar chosen for the invitations of the mail account, as saved (it may no
    /// longer exist or be synced: answers then go to the default calendar). Its `href` is
    /// the one the server lists the calendar with, if it still does.
    pub async fn invitation_calendar(
        &self,
        account: &AccountId,
    ) -> Result<Option<AccountCalendar>, Error> {
        let Some(mut choice) = self.account(account)?.invitation_calendar else {
            return Ok(None);
        };
        if let Ok(dav) = AccountId::new(&choice.account)
            && let Ok(listed) = self
                .listed_collection(&dav, DavCollectionKind::Calendar, &choice.href)
                .await
        {
            choice.href = listed.remote_id;
        }
        Ok(Some(choice))
    }

    /// Chooses the calendar the invitations that arrive in the mail account are answered
    /// into (None: the default calendar). It must be a synced, writable calendar of a DAV
    /// account. Only this setting is saved: the account's actor does not restart.
    pub async fn set_invitation_calendar(
        &self,
        account: &AccountId,
        calendar: Option<AccountCalendar>,
    ) -> Result<(), Error> {
        let _lifecycle = self.lifecycle.lock().await;
        let old = self.account(account)?;
        let choice = match calendar {
            None => None,
            Some(calendar) => {
                let dav = AccountId::new(&calendar.account)
                    .map_err(|_| Error::UnknownAccount(calendar.account.clone()))?;
                let config = self.dav_account(&dav)?;
                let listed = self
                    .listed_collection(&dav, DavCollectionKind::Calendar, &calendar.href)
                    .await?;
                let name = listed.display_name.as_deref().unwrap_or(&listed.remote_id);
                if !config.calendars
                    || !config
                        .collections
                        .syncs(DavCollectionKind::Calendar, &listed.remote_id)
                {
                    return Err(Error::NoDefault(format!(
                        "“{name}” is not synced: switch it on before choosing it"
                    )));
                }
                if !config.collections.writable(
                    DavCollectionKind::Calendar,
                    &listed.remote_id,
                    listed.read_only,
                ) {
                    return Err(Error::NoDefault(format!(
                        "“{name}” is read-only: no event can be added to it"
                    )));
                }
                Some(AccountCalendar {
                    account: dav.to_string(),
                    href: collection_key(&listed.remote_id),
                })
            }
        };
        if old.invitation_calendar == choice {
            return Ok(());
        }
        let mut new = old.clone();
        new.invitation_calendar = choice;
        self.replace_account(new);
        if let Err(error) = self.save_config().await {
            self.replace_account(old);
            return Err(error);
        }
        Ok(())
    }

    /// The calendar chosen for the mail account's invitations, if it can take an answer now:
    /// its DAV account and the calendar exist, the calendar is synced and writable.
    pub(crate) async fn invitation_calendar_id(
        &self,
        mail: &AccountId,
    ) -> Result<Option<CalendarId>, Error> {
        let Some(choice) = self
            .account(mail)
            .ok()
            .and_then(|account| account.invitation_calendar)
        else {
            return Ok(None);
        };
        let Ok(dav) = AccountId::new(&choice.account) else {
            return Ok(None);
        };
        let Ok(config) = self.dav_account(&dav) else {
            return Ok(None);
        };
        let key = collection_key(&choice.href);
        if !config.calendars || !config.collections.syncs(DavCollectionKind::Calendar, &key) {
            return Ok(None);
        }
        let choices = config.collections;
        self.store
            .run(move |store| {
                Ok(store
                    .calendars(&dav)?
                    .into_iter()
                    .find(|calendar| {
                        collection_key(&calendar.remote_id) == key
                            && choices.writable(
                                DavCollectionKind::Calendar,
                                &calendar.remote_id,
                                calendar.read_only,
                            )
                    })
                    .map(|calendar| calendar.id))
            })
            .await
    }
}
