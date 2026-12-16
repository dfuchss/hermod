//! Search as the app asks for it: a typed query with filters, a scope and an order, one keyset
//! page at a time (see `hermod_store::search`).
//!
//! The engine resolves what the store cannot know: `in:` folder names and roles become
//! mailbox ids, `account:` an account, `newer_than:` a time before now. A folder or account
//! that does not exist is an error the search box shows (`no folder named "x"`), not an empty
//! list that would look like a search that found nothing. Trash and Junk are left out of a
//! search beyond one folder unless `in:` names them.

use crate::connector::Connector;
use crate::dto;
use crate::engine::Engine;
use crate::error::Error;
use crate::operations::MailboxRole;
use chrono::{DateTime, Days, Local, Months, NaiveDate, TimeZone, Utc};
use hermod_core::{AccountId, MailboxId};
use hermod_protocol::{
    AgeUnit, ParsedQuery, SearchAge, SearchDate, SearchFilter, SearchPage, SearchRequest,
    SearchScope, SearchSort,
};
use hermod_store::{SearchCriteria, SearchCursor, SearchOrder, Store};

/// Hits per page at most, whatever the UI asks for.
const MAX_PAGE: usize = 500;

/// The words `in:` takes for a folder's role, and the role (Inbox is the INBOX by name).
const ROLES: [(&str, MailboxRole); 6] = [
    ("sent", MailboxRole::Sent),
    ("drafts", MailboxRole::Drafts),
    ("trash", MailboxRole::Trash),
    ("junk", MailboxRole::Junk),
    ("spam", MailboxRole::Junk),
    ("archive", MailboxRole::Archive),
];

/// A folder as `in:` can name it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    pub(crate) id: MailboxId,
    /// In lower case: the server name, the decoded path, its last segment and its role words.
    pub(crate) names: Vec<String>,
    /// Trash or Junk: left out unless named.
    pub(crate) skipped: bool,
}

/// What `in:` and `account:` resolve against: every folder of every account.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct Places {
    pub(crate) accounts: Vec<AccountId>,
    pub(crate) folders: Vec<Place>,
}

impl Places {
    /// The folders `name` names (in any account; the scope narrows them); an error if none.
    fn folders(&self, name: &str) -> Result<Vec<MailboxId>, Error> {
        let wanted = name.to_lowercase();
        let found: Vec<MailboxId> = self
            .folders
            .iter()
            .filter(|place| place.names.contains(&wanted))
            .map(|place| place.id)
            .collect();
        if found.is_empty() {
            return Err(Error::InvalidSearch(format!("no folder named \"{name}\"")));
        }
        Ok(found)
    }

    /// The account with id `id` (in any case); an error if there is none.
    fn account(&self, id: &str) -> Result<AccountId, Error> {
        self.accounts
            .iter()
            .find(|account| account.as_str().eq_ignore_ascii_case(id))
            .cloned()
            .ok_or_else(|| Error::InvalidSearch(format!("no account \"{id}\"")))
    }

    /// Trash and Junk of every account.
    fn skipped(&self) -> Vec<MailboxId> {
        self.folders
            .iter()
            .filter(|place| place.skipped)
            .map(|place| place.id)
            .collect()
    }
}

/// What a query's filters are resolved with: the folders and accounts, the time now, and the
/// first moment of a day (in the local time zone, outside tests).
pub(crate) struct Resolver<'a> {
    pub(crate) places: &'a Places,
    pub(crate) now: DateTime<Utc>,
    pub(crate) day_start: fn(SearchDate) -> Option<i64>,
}

impl Resolver<'_> {
    fn day(&self, date: SearchDate) -> Result<i64, Error> {
        (self.day_start)(date).ok_or_else(|| Error::InvalidSearch(format!("no such day: {date}")))
    }

    /// The moment `age` before now.
    fn ago(&self, age: SearchAge) -> Result<i64, Error> {
        let count = age.count;
        let then = match age.unit {
            AgeUnit::Day => self.now.checked_sub_days(Days::new(u64::from(count))),
            AgeUnit::Week => self.now.checked_sub_days(Days::new(u64::from(count) * 7)),
            AgeUnit::Month => self.now.checked_sub_months(Months::new(count)),
            AgeUnit::Year => count
                .checked_mul(12)
                .and_then(|months| self.now.checked_sub_months(Months::new(months))),
        };
        then.map(|time| time.timestamp())
            .ok_or_else(|| Error::InvalidSearch(format!("{age} reaches too far back")))
    }
}

impl<C: Connector> Engine<C> {
    /// One page of the messages matching the request's query (filters as in
    /// [`ParsedQuery::parse`], dates in the local time zone) in its scope and order. Decrypted
    /// content is never searchable: the index only knows what mail shows unencrypted.
    pub async fn search_page(&self, request: &SearchRequest) -> Result<SearchPage, Error> {
        let parsed = ParsedQuery::parse(&request.query);
        let places = self.search_places().await?;
        let resolver = Resolver {
            places: &places,
            now: Utc::now(),
            day_start: local_midnight,
        };
        let mut criteria = criteria(&parsed, request.sort, &resolver)?;
        criteria.scope = self.store_scope(&request.scope)?;
        let cursor = request
            .after
            .as_deref()
            .map(|text| {
                SearchCursor::decode(text)
                    .ok_or_else(|| Error::InvalidSearch("unknown page cursor".to_owned()))
            })
            .transpose()?;
        let limit = request.limit.min(MAX_PAGE);
        let hits = self
            .store
            .run(move |store| store.search_messages(&criteria, cursor.as_ref(), limit))
            .await?;
        Ok(SearchPage {
            messages: hits
                .messages
                .into_iter()
                .map(dto::message_summary)
                .collect(),
            next: hits.next.map(|cursor| cursor.encode()),
        })
    }

    fn store_scope(&self, scope: &SearchScope) -> Result<hermod_store::SearchScope, Error> {
        Ok(match scope {
            SearchScope::Everywhere => hermod_store::SearchScope::All,
            SearchScope::Account(id) => {
                let id = AccountId::new(id.as_str())
                    .map_err(|_| Error::InvalidSearch(format!("no account {id}")))?;
                hermod_store::SearchScope::Account(self.account(&id)?.id)
            }
            SearchScope::Mailbox(id) => hermod_store::SearchScope::Mailbox(MailboxId(*id)),
        })
    }

    /// The accounts and the folders of each, as `in:` and `account:` name them.
    async fn search_places(&self) -> Result<Places, Error> {
        let accounts: Vec<AccountId> = self
            .account_configs()
            .into_iter()
            .map(|account| account.id)
            .collect();
        let listed = accounts.clone();
        let folders = self
            .store
            .try_read(move |store| {
                let mut folders = Vec::new();
                for account in &listed {
                    folders.extend(account_places(store, account)?);
                }
                Ok(folders)
            })
            .await?;
        Ok(Places { accounts, folders })
    }
}

/// The folders of `account` as `in:` names them.
fn account_places(store: &Store, account: &AccountId) -> Result<Vec<Place>, Error> {
    let mut roles: Vec<(MailboxId, &str)> = Vec::new();
    for (word, role) in ROLES {
        if let Some(mailbox) = role.find(store, account)? {
            roles.push((mailbox.id, word));
        }
    }
    let places = store
        .mailboxes(account)?
        .into_iter()
        .map(|mailbox| {
            let words: Vec<&str> = roles
                .iter()
                .filter(|(id, _)| *id == mailbox.id)
                .map(|(_, word)| *word)
                .collect();
            let mut names = folder_names(&mailbox.name, mailbox.delimiter.as_deref());
            names.extend(words.iter().map(|word| (*word).to_owned()));
            Place {
                id: mailbox.id,
                names,
                skipped: words.iter().any(|word| matches!(*word, "trash" | "junk")),
            }
        })
        .collect();
    Ok(places)
}

/// The names `in:` finds a folder by, in lower case: as on the server, as shown (decoded), the
/// last segment of its path, and `inbox` for the INBOX.
fn folder_names(name: &str, delimiter: Option<&str>) -> Vec<String> {
    let shown = hermod_imap::display_mailbox_name(name);
    let last = delimiter
        .filter(|delimiter| !delimiter.is_empty())
        .and_then(|delimiter| shown.rsplit(delimiter).next())
        .unwrap_or(&shown);
    let mut names = vec![
        name.to_lowercase(),
        shown.to_lowercase(),
        last.to_lowercase(),
    ];
    if name.eq_ignore_ascii_case("INBOX") {
        names.push("inbox".to_owned());
    }
    names.dedup();
    names
}

/// The store's criteria for a parsed query.
pub(crate) fn criteria(
    parsed: &ParsedQuery,
    sort: SearchSort,
    resolver: &Resolver<'_>,
) -> Result<SearchCriteria, Error> {
    let mut criteria = SearchCriteria {
        terms: parsed.terms.clone(),
        any_of: parsed.alternatives.clone(),
        not: parsed
            .excluded
            .iter()
            .map(|text| SearchCriteria {
                terms: vec![text.clone()],
                ..SearchCriteria::default()
            })
            .collect(),
        skipped: resolver.places.skipped(),
        order: match sort {
            SearchSort::Date => SearchOrder::Date,
            SearchSort::Relevance => SearchOrder::Relevance,
        },
        ..SearchCriteria::default()
    };
    for filter in &parsed.filters {
        apply(filter, &mut criteria, resolver)?;
    }
    Ok(criteria)
}

/// Adds `filter` to `criteria`; a negated one as an entry of [`SearchCriteria::not`].
fn apply(
    filter: &SearchFilter,
    criteria: &mut SearchCriteria,
    resolver: &Resolver<'_>,
) -> Result<(), Error> {
    match filter {
        SearchFilter::Not(inner) => {
            let mut excluded = SearchCriteria::default();
            apply(inner, &mut excluded, resolver)?;
            criteria.not.push(excluded);
        }
        SearchFilter::From(words) => criteria.from.push(words.clone()),
        SearchFilter::To(words) => criteria.to.push(words.clone()),
        SearchFilter::Cc(words) => criteria.cc.push(words.clone()),
        SearchFilter::Subject(words) => criteria.subject.push(words.clone()),
        SearchFilter::Body(words) => criteria.body.push(words.clone()),
        SearchFilter::HasAttachment => criteria.has_attachment = true,
        SearchFilter::Unread => criteria.unread = true,
        SearchFilter::Read => criteria.read = true,
        SearchFilter::Flagged => criteria.flagged = true,
        SearchFilter::Answered => criteria.answered = true,
        SearchFilter::In(name) => {
            let found = resolver.places.folders(name)?;
            // Several `in:` filters: only the folders all of them name.
            criteria.mailboxes = Some(match criteria.mailboxes.take() {
                Some(known) => known.into_iter().filter(|id| found.contains(id)).collect(),
                None => found,
            });
        }
        SearchFilter::Account(id) => criteria.accounts.push(resolver.places.account(id)?),
        measured => apply_measure(measured, criteria, resolver)?,
    }
    Ok(())
}

/// Adds a filter on the arrival time or the size; the narrowest bound of each kind holds.
fn apply_measure(
    filter: &SearchFilter,
    criteria: &mut SearchCriteria,
    resolver: &Resolver<'_>,
) -> Result<(), Error> {
    let later =
        |known: Option<i64>, start: i64| Some(known.map_or(start, |known| known.max(start)));
    let earlier = |known: Option<i64>, end: i64| Some(known.map_or(end, |known| known.min(end)));
    match filter {
        SearchFilter::After(date) => criteria.after = later(criteria.after, resolver.day(*date)?),
        SearchFilter::Before(date) => {
            criteria.before = earlier(criteria.before, resolver.day(*date)?);
        }
        SearchFilter::NewerThan(age) => {
            criteria.after = later(criteria.after, resolver.ago(*age)?);
        }
        SearchFilter::OlderThan(age) => {
            criteria.before = earlier(criteria.before, resolver.ago(*age)?);
        }
        SearchFilter::Larger(bytes) => {
            criteria.larger = Some(criteria.larger.map_or(*bytes, |known| known.max(*bytes)));
        }
        SearchFilter::Smaller(bytes) => {
            criteria.smaller = Some(criteria.smaller.map_or(*bytes, |known| known.min(*bytes)));
        }
        _ => {}
    }
    Ok(())
}

/// Midnight at the start of `date` in the local time zone (the earliest, if a clock change
/// repeats it; the next valid time, if one skips it).
fn local_midnight(date: SearchDate) -> Option<i64> {
    let day = NaiveDate::from_ymd_opt(
        i32::from(date.year),
        u32::try_from(date.month).ok()?,
        u32::try_from(date.day).ok()?,
    )?;
    (0..3).find_map(|hour| {
        Local
            .from_local_datetime(&day.and_hms_opt(hour, 0, 0)?)
            .earliest()
            .map(|time| time.timestamp())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utc(date: SearchDate) -> Option<i64> {
        NaiveDate::from_ymd_opt(
            i32::from(date.year),
            u32::try_from(date.month).ok()?,
            u32::try_from(date.day).ok()?,
        )?
        .and_hms_opt(0, 0, 0)
        .map(|time| time.and_utc().timestamp())
    }

    /// Work's INBOX (1), Archive/2026 (2) and Trash (3); Home's INBOX (4).
    fn places() -> Places {
        let place = |id: i64, names: &[&str], skipped: bool| Place {
            id: MailboxId(id),
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            skipped,
        };
        Places {
            accounts: vec![
                AccountId::new("work").expect("id"),
                AccountId::new("home").expect("id"),
            ],
            folders: vec![
                place(1, &["inbox"], false),
                place(2, &["archive/2026", "2026", "archive"], false),
                place(3, &["trash"], true),
                place(4, &["inbox"], false),
            ],
        }
    }

    fn resolve(query: &str) -> Result<SearchCriteria, Error> {
        let places = places();
        let resolver = Resolver {
            places: &places,
            now: DateTime::from_timestamp(1_800_000_000, 0).expect("a time"),
            day_start: utc,
        };
        criteria(&ParsedQuery::parse(query), SearchSort::Date, &resolver)
    }

    #[test]
    fn filters_map_onto_the_store_criteria() {
        let parsed = ParsedQuery::parse(
            "from:ada to:bob subject:\"q3 report\" has:attachment is:unread is:flagged \
             after:2026-01-01 after:2026-02-01 before:2026-03-01 budget",
        );
        let places = places();
        let resolver = Resolver {
            places: &places,
            now: Utc::now(),
            day_start: utc,
        };
        let criteria = criteria(&parsed, SearchSort::Relevance, &resolver).unwrap();
        assert_eq!(criteria.terms, ["budget"]);
        assert_eq!(criteria.from, ["ada"]);
        assert_eq!(criteria.to, ["bob"]);
        assert_eq!(criteria.subject, ["q3 report"]);
        assert!(criteria.has_attachment && criteria.unread && criteria.flagged);
        // The later of two `after:` and the earlier `before:` hold.
        assert_eq!(criteria.after, Some(1_769_904_000));
        assert_eq!(criteria.before, Some(1_772_323_200));
        assert_eq!(criteria.order, SearchOrder::Relevance);
        // Trash is left out unless named.
        assert_eq!(criteria.skipped, [MailboxId(3)]);
    }

    #[test]
    fn new_operators_map_onto_the_store_criteria() {
        let criteria = resolve(
            "cc:carol body:figures is:read is:answered larger:1k larger:2k smaller:5M \
             a OR b -spam account:WORK newer_than:1d older_than:1w",
        )
        .unwrap();
        assert_eq!((criteria.cc.len(), criteria.body.len()), (1, 1));
        assert!(criteria.read && criteria.answered);
        assert_eq!(criteria.larger, Some(2048));
        assert_eq!(criteria.smaller, Some(5 * 1024 * 1024));
        assert_eq!(criteria.any_of, [vec!["a", "b"]]);
        assert_eq!(criteria.not.len(), 1);
        assert_eq!(criteria.not[0].terms, ["spam"]);
        assert_eq!(criteria.accounts, [AccountId::new("work").unwrap()]);
        assert_eq!(criteria.after, Some(1_800_000_000 - 86_400));
        assert_eq!(criteria.before, Some(1_800_000_000 - 7 * 86_400));
    }

    #[test]
    fn negated_filters_become_exclusions() {
        let criteria = resolve("-from:ada -is:unread -in:archive").unwrap();
        assert_eq!(criteria.from, Vec::<String>::new());
        assert_eq!(criteria.not.len(), 3);
        assert_eq!(criteria.not[0].from, ["ada"]);
        assert!(criteria.not[1].unread);
        assert_eq!(criteria.not[2].mailboxes, Some(vec![MailboxId(2)]));
        assert_eq!(criteria.mailboxes, None);
    }

    #[test]
    fn folders_resolve_by_name_role_and_path() {
        let inboxes = resolve("in:INBOX").unwrap();
        assert_eq!(inboxes.mailboxes, Some(vec![MailboxId(1), MailboxId(4)]));
        assert_eq!(
            resolve("in:Archive/2026").unwrap().mailboxes,
            Some(vec![MailboxId(2)])
        );
        assert_eq!(
            resolve("in:trash").unwrap().mailboxes,
            Some(vec![MailboxId(3)])
        );
        // Two folders: only what both name, here nothing.
        assert_eq!(
            resolve("in:inbox in:trash").unwrap().mailboxes,
            Some(Vec::new())
        );
        let unknown = resolve("in:nowhere").unwrap_err();
        assert!(unknown.to_string().contains("no folder named"), "{unknown}");
        let account = resolve("account:club").unwrap_err();
        assert!(account.to_string().contains("no account"), "{account}");
    }

    #[test]
    fn folder_names_include_the_shown_path_and_its_last_segment() {
        assert_eq!(
            folder_names("Archive/2026", Some("/")),
            ["archive/2026", "2026"]
        );
        assert_eq!(folder_names("INBOX", Some("/")), ["inbox"]);
        assert_eq!(
            folder_names("Entw&APw-rfe", None),
            ["entw&apw-rfe", "entwürfe"]
        );
    }

    #[test]
    fn ages_count_back_from_now() {
        let places = Places::default();
        let resolver = Resolver {
            places: &places,
            now: DateTime::from_timestamp(1_800_000_000, 0).unwrap(),
            day_start: utc,
        };
        let age = |count, unit| SearchAge { count, unit };
        assert_eq!(
            resolver.ago(age(2, AgeUnit::Week)).unwrap(),
            1_800_000_000 - 14 * 86_400
        );
        let year = resolver.ago(age(1, AgeUnit::Year)).unwrap();
        assert_eq!(year, resolver.ago(age(12, AgeUnit::Month)).unwrap());
    }

    #[test]
    fn local_midnight_is_a_day_start() {
        let date = SearchDate::parse("2026-06-15").unwrap();
        let seconds = local_midnight(date).unwrap();
        let utc_midnight = utc(date).unwrap();
        // Within a day of UTC midnight, whatever the zone.
        assert!((seconds - utc_midnight).abs() <= 14 * 3600);
    }
}
