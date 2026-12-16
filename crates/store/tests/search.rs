//! Filtered search with keyset pages.

use hermod_core::{AccountId, Flags, MailboxId, MessageId, Uid};
use hermod_store::{
    Envelope, NewMessage, SearchCriteria, SearchCursor, SearchOrder, SearchScope, Store,
};
use std::time::{Duration, Instant};
use tempfile::TempDir;

struct Fixture {
    _data_dir: TempDir,
    store: Store,
    work: AccountId,
    inbox: MailboxId,
    archive: MailboxId,
    home_inbox: MailboxId,
}

fn fixture() -> Fixture {
    let data_dir = TempDir::new().expect("temp dir");
    let store = Store::open(data_dir.path()).expect("open store");
    let work = AccountId::new("work").expect("id");
    let home = AccountId::new("home").expect("id");
    store.upsert_account(&work).expect("account");
    store.upsert_account(&home).expect("account");
    let inbox = store
        .upsert_mailbox(&work, "INBOX", Some('/'))
        .expect("inbox");
    let archive = store
        .upsert_mailbox(&work, "Archive", Some('/'))
        .expect("archive");
    let home_inbox = store
        .upsert_mailbox(&home, "INBOX", Some('/'))
        .expect("inbox");
    Fixture {
        _data_dir: data_dir,
        store,
        work,
        inbox,
        archive,
        home_inbox,
    }
}

struct Mail<'a> {
    uid: u32,
    date: i64,
    from: &'a str,
    to: &'a str,
    subject: &'a str,
    body: &'a str,
    flags: &'a [&'a str],
    attachment: bool,
}

impl Default for Mail<'_> {
    fn default() -> Self {
        Self {
            uid: 1,
            date: 1_700_000_000,
            from: "Ada <ada@example.org>",
            to: "bob@example.org",
            subject: "Hello",
            body: "body",
            flags: &[],
            attachment: false,
        }
    }
}

fn insert(store: &mut Store, mailbox: MailboxId, mail: &Mail<'_>) -> MessageId {
    let message = NewMessage {
        uid: Uid(mail.uid),
        flags: mail.flags.iter().copied().collect::<Flags>(),
        internal_date: mail.date,
        envelope: Envelope {
            subject: Some(mail.subject.to_owned()),
            from: Some(mail.from.to_owned()),
            to: Some(mail.to.to_owned()),
            ..Envelope::default()
        },
        raw: mail.subject.as_bytes(),
        body_text: mail.body,
        has_attachments: mail.attachment,
    };
    store.insert_message(mailbox, &message).expect("insert")
}

fn ids(store: &Store, criteria: &SearchCriteria) -> Vec<MessageId> {
    store
        .search_messages(criteria, None, 100)
        .expect("search")
        .messages
        .into_iter()
        .map(|message| message.id)
        .collect()
}

fn words(terms: &[&str]) -> Vec<String> {
    terms.iter().map(|term| (*term).to_owned()).collect()
}

/// Three mails: an old and a new invoice in INBOX, one mentioning it in Archive.
struct Invoices {
    fixture: Fixture,
    old: MessageId,
    new: MessageId,
    middle: MessageId,
}

fn invoices() -> Invoices {
    let mut fixture = fixture();
    let (inbox, archive) = (fixture.inbox, fixture.archive);
    let store = &mut fixture.store;
    let old = insert(
        store,
        inbox,
        &Mail {
            uid: 1,
            date: 100,
            subject: "Invoice March",
            ..Mail::default()
        },
    );
    let new = insert(
        store,
        inbox,
        &Mail {
            uid: 2,
            date: 300,
            from: "Carol <carol@example.net>",
            to: "dave@example.org",
            subject: "Invoice April",
            flags: &["\\Seen", "\\Flagged"],
            attachment: true,
            ..Mail::default()
        },
    );
    let middle = insert(
        store,
        archive,
        &Mail {
            uid: 1,
            date: 200,
            subject: "Lunch",
            body: "about the invoice",
            ..Mail::default()
        },
    );
    Invoices {
        fixture,
        old,
        new,
        middle,
    }
}

fn invoice() -> SearchCriteria {
    SearchCriteria {
        terms: words(&["invoice"]),
        ..SearchCriteria::default()
    }
}

#[test]
fn text_filters_narrow_the_hits_and_dates_sort_newest_first() {
    let Invoices {
        fixture,
        old,
        new,
        middle,
    } = invoices();
    let only = |criteria: SearchCriteria| ids(&fixture.store, &criteria);
    assert_eq!(only(invoice()), [new, middle, old]);
    assert_eq!(
        only(SearchCriteria {
            from: words(&["carol"]),
            ..invoice()
        }),
        [new]
    );
    assert_eq!(
        only(SearchCriteria {
            to: words(&["bob@example.org"]),
            ..invoice()
        }),
        [middle, old]
    );
    assert_eq!(
        only(SearchCriteria {
            subject: words(&["invoice"]),
            ..SearchCriteria::default()
        }),
        [new, old]
    );
    // Neither text nor a filter: nothing (the mailbox list shows everything).
    assert_eq!(only(SearchCriteria::default()), []);
}

#[test]
fn flag_date_and_folder_filters_narrow_the_hits() {
    let Invoices {
        fixture,
        old,
        new,
        middle,
    } = invoices();
    let only = |criteria: SearchCriteria| ids(&fixture.store, &criteria);
    assert_eq!(
        only(SearchCriteria {
            unread: true,
            ..SearchCriteria::default()
        }),
        [middle, old]
    );
    assert_eq!(
        only(SearchCriteria {
            flagged: true,
            has_attachment: true,
            ..SearchCriteria::default()
        }),
        [new]
    );
    assert_eq!(
        only(SearchCriteria {
            after: Some(200),
            before: Some(300),
            ..invoice()
        }),
        [middle]
    );
    assert_eq!(
        only(SearchCriteria {
            scope: SearchScope::Mailbox(fixture.archive),
            ..invoice()
        }),
        [middle]
    );
}

#[test]
fn scopes_follow_accounts_and_pending_moves() {
    let Fixture {
        mut store,
        work,
        inbox,
        archive,
        home_inbox,
        ..
    } = fixture();
    let at_work = insert(&mut store, inbox, &Mail::default());
    let at_home = insert(&mut store, home_inbox, &Mail::default());
    let hello = SearchCriteria {
        terms: words(&["hello"]),
        ..SearchCriteria::default()
    };
    assert_eq!(ids(&store, &hello).len(), 2);
    let in_work = SearchCriteria {
        scope: SearchScope::Account(work),
        ..hello.clone()
    };
    assert_eq!(ids(&store, &in_work), [at_work]);
    store
        .set_pending_mailbox(at_work, Some(archive))
        .expect("pending move");
    let in_archive = SearchCriteria {
        scope: SearchScope::Mailbox(archive),
        ..hello.clone()
    };
    assert_eq!(ids(&store, &in_archive), [at_work]);
    let in_home = SearchCriteria {
        scope: SearchScope::Mailbox(home_inbox),
        ..hello
    };
    assert_eq!(ids(&store, &in_home), [at_home]);
}

#[test]
fn keyset_pages_cover_every_hit_once_by_date() {
    let Fixture {
        mut store, inbox, ..
    } = fixture();
    let mut inserted = Vec::new();
    for uid in 1..=25 {
        let body = "report ".repeat(usize::try_from(uid % 4).expect("small") + 1);
        // Pairs of messages share an arrival time: the id breaks the tie.
        let mail = Mail {
            uid,
            date: 1_000 + i64::from(uid / 2),
            body: &body,
            ..Mail::default()
        };
        inserted.push(insert(&mut store, inbox, &mail));
    }
    let criteria = SearchCriteria {
        terms: words(&["report"]),
        ..SearchCriteria::default()
    };
    let all = store
        .search_messages(&criteria, None, 100)
        .expect("all")
        .messages;
    let mut paged = Vec::new();
    let mut cursor: Option<SearchCursor> = None;
    loop {
        let page = store
            .search_messages(&criteria, cursor.as_ref(), 7)
            .expect("page");
        assert!(page.messages.len() <= 7);
        paged.extend(page.messages);
        // The cursor survives the trip through the UI as text.
        match page.next {
            Some(next) => cursor = SearchCursor::decode(&next.encode()),
            None => break,
        }
    }
    assert_eq!(paged, all);
    assert_eq!(paged.len(), inserted.len());
    // Mail arriving meanwhile does not shift a later page.
    let criteria = SearchCriteria {
        terms: words(&["report"]),
        ..SearchCriteria::default()
    };
    let first = store.search_messages(&criteria, None, 5).expect("first");
    insert(
        &mut store,
        inbox,
        &Mail {
            uid: 99,
            date: 9_999,
            body: "report",
            ..Mail::default()
        },
    );
    let second = store
        .search_messages(&criteria, first.next.as_ref(), 5)
        .expect("second");
    assert_eq!(second.messages[0].id, inserted[24 - 5]);
}

/// Input full of FTS5 syntax.
const HOSTILE: &[&str] = &[
    "\"",
    "\"draft",
    "c++",
    "*",
    "-report",
    "report OR",
    "AND",
    "NOT hello",
    "NEAR(a b)",
    "subject:report",
    "body : x",
    "{subject body}:x",
    "^report",
    "a'b",
    "(",
    ")",
    "{x}",
    "",
    "   ",
    "über-straße",
    "\0",
    "x\" OR \"y",
];

#[test]
fn fts_syntax_in_any_field_is_taken_literally() {
    let Fixture {
        mut store, inbox, ..
    } = fixture();
    let id = insert(
        &mut store,
        inbox,
        &Mail {
            subject: "c++ \"draft\" NEAR end",
            ..Mail::default()
        },
    );
    for input in HOSTILE {
        let text = words(&[input]);
        for criteria in [
            SearchCriteria {
                terms: text.clone(),
                ..SearchCriteria::default()
            },
            SearchCriteria {
                from: text.clone(),
                ..SearchCriteria::default()
            },
            SearchCriteria {
                to: text.clone(),
                order: SearchOrder::Relevance,
                ..SearchCriteria::default()
            },
            SearchCriteria {
                subject: text,
                ..SearchCriteria::default()
            },
        ] {
            assert!(
                store.search_messages(&criteria, None, 10).is_ok(),
                "{criteria:?} failed"
            );
        }
    }
    // An operator is only a word: "OR" does not widen the search.
    let or = SearchCriteria {
        terms: words(&["hello", "OR", "nothing"]),
        ..SearchCriteria::default()
    };
    assert_eq!(ids(&store, &or), []);
    let phrase = SearchCriteria {
        subject: words(&["\"draft\" NEAR"]),
        ..SearchCriteria::default()
    };
    assert_eq!(ids(&store, &phrase), [id]);
}

/// 10k messages on seven topics from 50 senders; every third read, every fifth with a file.
fn insert_10k(store: &mut Store, inbox: MailboxId) {
    let topics = [
        "invoice", "meeting", "holiday", "project", "release", "budget", "travel",
    ];
    let bodies: Vec<String> = (0..10_000)
        .map(|n| format!("{} notes {n}", topics[n % 7]))
        .collect();
    let subjects: Vec<String> = (0..10_000)
        .map(|n| format!("{} update {n}", topics[(n / 3) % 7]))
        .collect();
    let senders: Vec<String> = (0..10_000)
        .map(|n| format!("Person {} <p{}@example.org>", n % 50, n % 50))
        .collect();
    for n in 0..10_000_u32 {
        let index = n as usize;
        let flags: &[&str] = if n % 3 == 0 { &["\\Seen"] } else { &[] };
        insert(
            store,
            inbox,
            &Mail {
                uid: n + 1,
                date: 1_700_000_000 + i64::from(n),
                from: &senders[index],
                subject: &subjects[index],
                body: &bodies[index],
                flags,
                attachment: n % 5 == 0,
                ..Mail::default()
            },
        );
    }
}

// Slow (one synced blob file per message): run with `cargo test --release -- --ignored`.
#[test]
#[ignore = "inserts 10k messages, takes ~40 s"]
fn filtered_pages_in_10k_messages_are_fast() {
    let Fixture {
        mut store,
        work,
        inbox,
        ..
    } = fixture();
    insert_10k(&mut store, inbox);
    let queries = [
        SearchCriteria {
            terms: words(&["invoice"]),
            ..SearchCriteria::default()
        },
        SearchCriteria {
            terms: words(&["invoice"]),
            order: SearchOrder::Relevance,
            ..SearchCriteria::default()
        },
        SearchCriteria {
            from: words(&["person"]),
            unread: true,
            has_attachment: true,
            scope: SearchScope::Account(work),
            ..SearchCriteria::default()
        },
        SearchCriteria {
            unread: true,
            after: Some(1_700_005_000),
            scope: SearchScope::Mailbox(inbox),
            ..SearchCriteria::default()
        },
    ];
    for criteria in &queries {
        let started = Instant::now();
        let first = store.search_messages(criteria, None, 200).expect("first");
        let deep = store
            .search_messages(criteria, first.next.as_ref(), 200)
            .expect("second");
        let elapsed = started.elapsed();
        println!("two pages of {criteria:?} in {elapsed:?}");
        assert_eq!(first.messages.len(), 200);
        assert_ne!(deep.messages.len(), 0);
        assert!(
            elapsed < Duration::from_millis(100),
            "{criteria:?} took {elapsed:?}"
        );
    }
}

/// bm25 ranks depend on the whole index: a message arriving anywhere changes every rank, so a
/// rank cursor would skip or repeat hits. The best matches therefore come as one page.
#[test]
fn best_matches_come_as_one_page() {
    let Fixture {
        mut store, inbox, ..
    } = fixture();
    for uid in 1..=12 {
        let body = format!(
            "{} filler",
            "report ".repeat(usize::try_from(uid).expect("small"))
        );
        let mail = Mail {
            uid,
            body: &body,
            ..Mail::default()
        };
        insert(&mut store, inbox, &mail);
    }
    let criteria = SearchCriteria {
        terms: words(&["report"]),
        order: SearchOrder::Relevance,
        ..SearchCriteria::default()
    };
    let best = store.search_messages(&criteria, None, 5).expect("best");
    assert_eq!(best.messages.len(), 5);
    assert_eq!(best.next, None);
    let all = store.search_messages(&criteria, None, 100).expect("all");
    assert_eq!(all.messages[..5], best.messages[..]);
    // A cursor from elsewhere finds nothing further.
    let cursor = SearchCursor {
        date: i64::MAX,
        id: i64::MAX,
    };
    let further = store
        .search_messages(&criteria, Some(&cursor), 5)
        .expect("further");
    assert_eq!(further.messages, []);
}

#[test]
fn oversized_searches_fail_with_an_error_instead_of_running() {
    let fixture = fixture();
    let long = SearchCriteria {
        subject: vec!["x".repeat(600)],
        ..SearchCriteria::default()
    };
    let error = fixture.store.search_messages(&long, None, 10).unwrap_err();
    assert!(error.to_string().contains("too long"), "{error}");
    let many = SearchCriteria {
        terms: (0..40).map(|number| format!("w{number}")).collect(),
        ..SearchCriteria::default()
    };
    let error = fixture.store.search_messages(&many, None, 10).unwrap_err();
    assert!(error.to_string().contains("too many words"), "{error}");
    assert!(fixture.store.search(&"a ".repeat(40), 10).is_err());
}

#[test]
fn folders_sizes_and_accounts_narrow_the_hits() {
    let Invoices {
        fixture,
        old,
        new,
        middle,
    } = invoices();
    let only = |criteria: SearchCriteria| ids(&fixture.store, &criteria);
    let (inbox, archive) = (fixture.inbox, fixture.archive);
    let in_folders = |mailboxes: Vec<MailboxId>| SearchCriteria {
        mailboxes: Some(mailboxes),
        ..invoice()
    };
    assert_eq!(only(in_folders(vec![archive])), [middle]);
    assert_eq!(only(in_folders(vec![archive, inbox])), [new, middle, old]);
    assert_eq!(only(in_folders(Vec::new())), []);
    // The raw messages are their subjects: 13 bytes the invoices, 5 the lunch.
    assert_eq!(
        only(SearchCriteria {
            larger: Some(5),
            ..invoice()
        }),
        [new, old]
    );
    assert_eq!(
        only(SearchCriteria {
            smaller: Some(13),
            ..invoice()
        }),
        [middle]
    );
    assert_eq!(
        only(SearchCriteria {
            read: true,
            ..invoice()
        }),
        [new]
    );
    let home = AccountId::new("home").expect("id");
    let in_account = |accounts: Vec<AccountId>| SearchCriteria {
        accounts,
        ..invoice()
    };
    assert_eq!(
        only(in_account(vec![fixture.work.clone()])),
        [new, middle, old]
    );
    assert_eq!(only(in_account(vec![home])), []);
}

#[test]
fn trash_and_junk_stay_out_unless_searched_in() {
    let Invoices {
        fixture,
        old,
        new,
        middle,
    } = invoices();
    let only = |criteria: SearchCriteria| ids(&fixture.store, &criteria);
    let archive = fixture.archive;
    let skipping = SearchCriteria {
        skipped: vec![archive],
        ..invoice()
    };
    assert_eq!(only(skipping.clone()), [new, old]);
    assert_eq!(
        only(SearchCriteria {
            scope: SearchScope::Account(fixture.work.clone()),
            ..skipping.clone()
        }),
        [new, old]
    );
    assert_eq!(
        only(SearchCriteria {
            scope: SearchScope::Mailbox(archive),
            ..skipping.clone()
        }),
        [middle]
    );
    assert_eq!(
        only(SearchCriteria {
            mailboxes: Some(vec![archive]),
            ..skipping
        }),
        [middle]
    );
}

#[test]
fn excluded_text_and_filters_drop_hits_and_or_widens() {
    let Invoices {
        fixture,
        old,
        new,
        middle,
    } = invoices();
    let only = |criteria: SearchCriteria| ids(&fixture.store, &criteria);
    let without = |not: SearchCriteria| SearchCriteria {
        not: vec![not],
        ..invoice()
    };
    assert_eq!(
        only(without(SearchCriteria {
            terms: words(&["march"]),
            ..SearchCriteria::default()
        })),
        [new, middle]
    );
    assert_eq!(
        only(without(SearchCriteria {
            from: words(&["carol"]),
            ..SearchCriteria::default()
        })),
        [middle, old]
    );
    assert_eq!(
        only(without(SearchCriteria {
            unread: true,
            ..SearchCriteria::default()
        })),
        [new]
    );
    // Only an exclusion: everything else.
    let all_but_lunch = SearchCriteria {
        not: vec![SearchCriteria {
            subject: words(&["lunch"]),
            ..SearchCriteria::default()
        }],
        ..SearchCriteria::default()
    };
    assert_eq!(only(all_but_lunch), [new, old]);
    let either = SearchCriteria {
        any_of: vec![words(&["march", "april"])],
        ..SearchCriteria::default()
    };
    assert_eq!(only(either), [new, old]);
}

#[test]
fn german_spellings_answered_text_and_the_listed_folder() {
    let Fixture {
        mut store,
        inbox,
        archive,
        ..
    } = fixture();
    let street = insert(
        &mut store,
        inbox,
        &Mail {
            uid: 1,
            subject: "Neue Straße",
            body: "Grüße von Herrn Mueller",
            flags: &["\\Answered"],
            ..Mail::default()
        },
    );
    insert(
        &mut store,
        inbox,
        &Mail {
            uid: 2,
            ..Mail::default()
        },
    );
    store
        .set_pending_mailbox(street, Some(archive))
        .expect("pending move");
    for (field, text) in [
        ("terms", "strasse"),
        ("terms", "Müller"),
        ("body", "gruesse"),
    ] {
        let criteria = if field == "body" {
            SearchCriteria {
                body: words(&[text]),
                ..SearchCriteria::default()
            }
        } else {
            SearchCriteria {
                terms: words(&[text]),
                ..SearchCriteria::default()
            }
        };
        assert_eq!(ids(&store, &criteria), [street], "{text}");
    }
    let answered = SearchCriteria {
        answered: true,
        ..SearchCriteria::default()
    };
    let found = store
        .search_messages(&answered, None, 10)
        .expect("search")
        .messages;
    assert_eq!(found.len(), 1);
    assert_eq!((found[0].id, found[0].mailbox), (street, archive));
}

#[test]
fn a_word_in_the_subject_ranks_above_one_in_the_text() {
    let Fixture {
        mut store, inbox, ..
    } = fixture();
    let in_text = insert(
        &mut store,
        inbox,
        &Mail {
            uid: 1,
            subject: "Other things",
            body: "zebra crossing and more words",
            ..Mail::default()
        },
    );
    let in_subject = insert(
        &mut store,
        inbox,
        &Mail {
            uid: 2,
            date: 1,
            subject: "Zebra things",
            body: "crossing and more words here",
            ..Mail::default()
        },
    );
    let criteria = SearchCriteria {
        terms: words(&["zebra"]),
        order: SearchOrder::Relevance,
        ..SearchCriteria::default()
    };
    assert_eq!(ids(&store, &criteria), [in_subject, in_text]);
}
