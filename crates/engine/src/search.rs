//! Search as the app asks for it: a typed query with filters, a scope and an order, one keyset
//! page at a time (see `hermod_store::search`).

use crate::connector::Connector;
use crate::dto;
use crate::engine::Engine;
use crate::error::Error;
use chrono::{Local, NaiveDate, TimeZone};
use hermod_core::{AccountId, MailboxId};
use hermod_protocol::{
    ParsedQuery, SearchDate, SearchFilter, SearchPage, SearchRequest, SearchScope, SearchSort,
};
use hermod_store::{SearchCriteria, SearchCursor, SearchOrder};

/// Hits per page at most, whatever the UI asks for.
const MAX_PAGE: usize = 500;

impl<C: Connector> Engine<C> {
    /// One page of the messages matching the request's query (filters as in
    /// [`ParsedQuery::parse`], dates in the local time zone) in its scope and order. Decrypted
    /// content is never searchable: the index only knows what mail shows unencrypted.
    pub async fn search_page(&self, request: &SearchRequest) -> Result<SearchPage, Error> {
        let parsed = ParsedQuery::parse(&request.query);
        let mut criteria = criteria(&parsed, request.sort, local_midnight)?;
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
}

/// The store's criteria for a parsed query; `seconds` turns a date into the Unix seconds of
/// its first moment.
pub(crate) fn criteria(
    parsed: &ParsedQuery,
    sort: SearchSort,
    seconds: impl Fn(SearchDate) -> Option<i64>,
) -> Result<SearchCriteria, Error> {
    let mut criteria = SearchCriteria {
        terms: parsed.terms.clone(),
        order: match sort {
            SearchSort::Date => SearchOrder::Date,
            SearchSort::Relevance => SearchOrder::Relevance,
        },
        ..SearchCriteria::default()
    };
    let day = |date: SearchDate| {
        seconds(date).ok_or_else(|| Error::InvalidSearch(format!("no such day: {date}")))
    };
    for filter in &parsed.filters {
        match filter {
            SearchFilter::From(words) => criteria.from.push(words.clone()),
            SearchFilter::To(words) => criteria.to.push(words.clone()),
            SearchFilter::Subject(words) => criteria.subject.push(words.clone()),
            SearchFilter::HasAttachment => criteria.has_attachment = true,
            SearchFilter::Unread => criteria.unread = true,
            SearchFilter::Flagged => criteria.flagged = true,
            SearchFilter::After(date) => {
                let start = day(*date)?;
                criteria.after = Some(criteria.after.map_or(start, |known| known.max(start)));
            }
            SearchFilter::Before(date) => {
                let end = day(*date)?;
                criteria.before = Some(criteria.before.map_or(end, |known| known.min(end)));
            }
        }
    }
    Ok(criteria)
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

    #[test]
    fn filters_map_onto_the_store_criteria() {
        let parsed = ParsedQuery::parse(
            "from:ada to:bob subject:\"q3 report\" has:attachment is:unread is:flagged \
             after:2026-01-01 after:2026-02-01 before:2026-03-01 budget",
        );
        let criteria = criteria(&parsed, SearchSort::Relevance, utc).unwrap();
        assert_eq!(criteria.terms, ["budget"]);
        assert_eq!(criteria.from, ["ada"]);
        assert_eq!(criteria.to, ["bob"]);
        assert_eq!(criteria.subject, ["q3 report"]);
        assert!(criteria.has_attachment && criteria.unread && criteria.flagged);
        // The later of two `after:` and the earlier `before:` hold.
        assert_eq!(criteria.after, Some(1_769_904_000));
        assert_eq!(criteria.before, Some(1_772_323_200));
        assert_eq!(criteria.order, SearchOrder::Relevance);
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
