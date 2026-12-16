//! Search on the IMAP servers themselves (`UID SEARCH`), for what the local index cannot
//! find: the bodies of mail stored by its header only. The typed query becomes server search
//! keys (free text searches header and body there); the hits are the stored messages the
//! servers name, newest first. A mailbox that was never synced has nothing stored to show.

use crate::actor::Command;
use crate::connector::Connector;
use crate::engine::Engine;
use crate::error::Error;
use crate::store_handle::StoreHandle;
use chrono::NaiveDate;
use hermod_core::{AccountId, MailboxId, MessageId};
use hermod_imap::{ImapSession, SearchKey};
use hermod_protocol::{
    MessageSummary, ParsedQuery, SearchDate, SearchFilter, SearchScope, ServerSearchRequest,
    ServerSearchResult,
};
use tokio::sync::oneshot;

/// The most hits one mailbox gives (the newest by UID); the most hits shown.
const MAX_HITS: usize = 500;

/// The longest query sent to the servers, in characters, and the most search keys it may
/// become: what is typed goes into one command to every server searched.
const MAX_QUERY_CHARS: usize = 1000;
const MAX_KEYS: usize = 20;

impl<C: Connector> Engine<C> {
    /// Searches the servers of the IMAP accounts in the request's scope (POP3 mail is all
    /// stored: the local search finds it) and returns the stored messages they found.
    /// Accounts that cannot be searched now are listed in [`ServerSearchResult::failed`].
    pub async fn search_on_server(
        &self,
        request: &ServerSearchRequest,
    ) -> Result<ServerSearchResult, Error> {
        if request.query.chars().count() > MAX_QUERY_CHARS {
            return Err(Error::InvalidSearch(format!(
                "a search on the server takes at most {MAX_QUERY_CHARS} characters"
            )));
        }
        let parsed = ParsedQuery::parse(&request.query);
        let keys = search_keys(&parsed)?;
        let attachments = parsed.filters.contains(&SearchFilter::HasAttachment);
        let mut result = ServerSearchResult::default();
        let mut found = Vec::new();
        for (account, mailboxes) in self.server_search_scope(&request.scope).await? {
            if self.account(&account)?.incoming_is_local() {
                continue;
            }
            match self.search_account(&account, mailboxes, keys.clone()).await {
                Ok(ids) => found.extend(ids),
                Err(error) => result.failed.push(format!("{account}: {error}")),
            }
        }
        let mut messages = self
            .store
            .read(move |store| {
                found
                    .into_iter()
                    .map(|id| store.message_summary(id))
                    .collect::<Result<Vec<_>, _>>()
            })
            .await?;
        messages.retain(|message| !attachments || message.has_attachments);
        messages.sort_by_key(|message| std::cmp::Reverse((message.internal_date, message.id.0)));
        messages.dedup_by_key(|message| message.id);
        messages.truncate(MAX_HITS);
        result.messages = messages
            .into_iter()
            .map(crate::dto::message_summary)
            .collect::<Vec<MessageSummary>>();
        Ok(result)
    }

    /// The accounts and their mailboxes (id and server name) `scope` covers; only mailboxes
    /// with stored mail (hits elsewhere have no row to show).
    async fn server_search_scope(
        &self,
        scope: &SearchScope,
    ) -> Result<Vec<(AccountId, Vec<(MailboxId, String)>)>, Error> {
        let accounts: Vec<AccountId> = match scope {
            SearchScope::Everywhere => self
                .account_configs()
                .into_iter()
                .map(|account| account.id)
                .collect(),
            SearchScope::Account(id) => vec![self.account(&account_id(id)?)?.id],
            SearchScope::Mailbox(id) => {
                let mailbox = MailboxId(*id);
                let (account, name) = self
                    .store
                    .read(move |store| store.mailbox(mailbox))
                    .await?
                    .ok_or_else(|| Error::InvalidSearch(format!("no folder {id}")))?;
                return Ok(vec![(account, vec![(mailbox, name)])]);
            }
        };
        let mut scoped = Vec::new();
        for account in accounts {
            let mailboxes = self
                .visible_mailboxes(&account)
                .await?
                .into_iter()
                .filter(|mailbox| mailbox.message_count > 0)
                .map(|mailbox| (mailbox.id, mailbox.name))
                .collect();
            scoped.push((account, mailboxes));
        }
        Ok(scoped)
    }

    /// Asks the account's actor to search `mailboxes`.
    async fn search_account(
        &self,
        account: &AccountId,
        mailboxes: Vec<(MailboxId, String)>,
        keys: Vec<SearchKey>,
    ) -> Result<Vec<MessageId>, Error> {
        let (reply, response) = oneshot::channel();
        let command = Command::ServerSearch {
            mailboxes,
            keys,
            reply,
        };
        self.send_command(account, command).await?;
        response
            .await
            .map_err(|_| Error::ActorStopped(account.to_string()))?
    }
}

fn account_id(id: &str) -> Result<AccountId, Error> {
    AccountId::new(id).map_err(|_| Error::InvalidSearch(format!("no account {id}")))
}

/// The server search keys of a parsed query. `has:attachment` has none (the hits are
/// filtered by what is stored); `cc:` asks for To or Cc and `body:` for the whole text (the
/// keys the servers are asked with). `OR`, `-` and the filters the local index adds (`in:`,
/// sizes, `is:read` and the like) are refused, as is a query without any key.
fn search_keys(parsed: &ParsedQuery) -> Result<Vec<SearchKey>, Error> {
    if !parsed.alternatives.is_empty() || !parsed.excluded.is_empty() {
        return Err(Error::InvalidSearch(
            "OR and -word work in the search here, not on the server".to_owned(),
        ));
    }
    let mut keys: Vec<SearchKey> = parsed.terms.iter().cloned().map(SearchKey::Text).collect();
    for filter in &parsed.filters {
        keys.push(match filter {
            SearchFilter::From(words) => SearchKey::From(words.clone()),
            SearchFilter::To(words) | SearchFilter::Cc(words) => SearchKey::To(words.clone()),
            SearchFilter::Subject(words) => SearchKey::Subject(words.clone()),
            SearchFilter::Body(words) => SearchKey::Text(words.clone()),
            SearchFilter::Unread => SearchKey::Unseen,
            SearchFilter::Flagged => SearchKey::Flagged,
            SearchFilter::After(date) => SearchKey::Since(utc_midnight(*date)?),
            SearchFilter::Before(date) => SearchKey::Before(utc_midnight(*date)?),
            SearchFilter::HasAttachment => continue,
            other => {
                return Err(Error::InvalidSearch(format!(
                    "{} works in the search here, not on the server",
                    other.to_query()
                )));
            }
        });
    }
    if keys.is_empty() {
        return Err(Error::InvalidSearch(
            "type what to search for on the server".to_owned(),
        ));
    }
    if keys.len() > MAX_KEYS {
        return Err(Error::InvalidSearch(format!(
            "a search on the server takes at most {MAX_KEYS} words and filters"
        )));
    }
    Ok(keys)
}

/// The start of `date` in UTC (servers compare arrival days, not times).
fn utc_midnight(date: SearchDate) -> Result<i64, Error> {
    NaiveDate::from_ymd_opt(
        i32::from(date.year),
        u32::try_from(date.month).unwrap_or(0),
        u32::try_from(date.day).unwrap_or(0),
    )
    .and_then(|day| day.and_hms_opt(0, 0, 0))
    .map(|time| time.and_utc().timestamp())
    .ok_or_else(|| Error::InvalidSearch(format!("no such day: {date}")))
}

/// Searches each of `mailboxes` on the server and returns the stored messages found (the
/// newest [`MAX_HITS`] of each). A mailbox renumbered since its last sync, or one the server
/// refuses (deleted meanwhile), is passed over.
pub(crate) async fn search_mailboxes(
    session: &mut impl ImapSession,
    store: &StoreHandle,
    mailboxes: &[(MailboxId, String)],
    keys: &[SearchKey],
) -> Result<Vec<MessageId>, Error> {
    let mut found = Vec::new();
    for (mailbox, name) in mailboxes {
        let mailbox = *mailbox;
        let known = store.read(move |store| store.sync_state(mailbox)).await?;
        let Some(uid_validity) = known.uid_validity else {
            continue;
        };
        let searched = match session.examine(name, None).await {
            Ok(status) if status.uid_validity == Some(uid_validity) => session.search(keys).await,
            Ok(_) => continue,
            Err(error) => Err(error),
        };
        let mut uids = match searched.map_err(Error::from) {
            Ok(uids) => uids,
            Err(error) if error.is_transient() => return Err(error),
            Err(_) => continue,
        };
        uids.sort_unstable_by_key(|uid| std::cmp::Reverse(*uid));
        uids.truncate(MAX_HITS);
        let ids = store
            .read(move |store| {
                let mut ids = Vec::new();
                for uid in uids {
                    ids.extend(store.message_id_of(mailbox, uid)?);
                }
                Ok(ids)
            })
            .await?;
        found.extend(ids);
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_query_becomes_server_search_keys() {
        let parsed = ParsedQuery::parse(
            "from:ann to:bob subject:\"q3 report\" is:unread is:flagged has:attachment \
             after:2023-11-14 before:2023-11-15 figures",
        );
        assert_eq!(
            search_keys(&parsed).unwrap(),
            [
                SearchKey::Text("figures".to_owned()),
                SearchKey::From("ann".to_owned()),
                SearchKey::To("bob".to_owned()),
                SearchKey::Subject("q3 report".to_owned()),
                SearchKey::Unseen,
                SearchKey::Flagged,
                SearchKey::Since(1_699_920_000),
                SearchKey::Before(1_700_006_400),
            ]
        );
        assert!(search_keys(&ParsedQuery::parse("has:attachment")).is_err());
        assert!(search_keys(&ParsedQuery::parse("")).is_err());
        assert_eq!(
            search_keys(&ParsedQuery::parse("cc:carol body:figures")).unwrap(),
            [
                SearchKey::To("carol".to_owned()),
                SearchKey::Text("figures".to_owned()),
            ]
        );
        for local_only in ["a OR b", "x -y", "x in:inbox", "x larger:1M", "x -from:ada"] {
            let error = search_keys(&ParsedQuery::parse(local_only)).unwrap_err();
            assert!(error.to_string().contains("not on the server"), "{error}");
        }
    }

    #[test]
    fn a_query_becomes_at_most_max_keys() {
        let words = |count: usize| vec!["word"; count].join(" ");
        assert_eq!(
            search_keys(&ParsedQuery::parse(&words(MAX_KEYS)))
                .unwrap()
                .len(),
            MAX_KEYS
        );
        assert!(search_keys(&ParsedQuery::parse(&words(MAX_KEYS + 1))).is_err());
    }
}
