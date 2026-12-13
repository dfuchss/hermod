//! Importing `.eml` folder trees (as MailStore Home exports a mailbox) into POP3 accounts and
//! exporting folders as such trees, on generated data only: a generator writes trees of the
//! same shape as a real export (deep, folders with mail and folders at once, duplicates within
//! and across folders, mail without Message-ID or Date, 8-bit and encoded headers, LF and CRLF,
//! attachments, broken files).
//!
//! The large run of the real export's size is ignored by default; run it with timing:
//! `cargo test --release -p hermod-engine --test eml_tree -- --ignored --nocapture`
//! (`HERMOD_TREE_MAILS`, `HERMOD_TREE_BODY` set the number of mails and the body size).

use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN_UIDPLUS};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, ImapServer, Incoming,
    MailboxId, PopServer, TransferControl,
};
use hermod_protocol::{ImportIssueKind, ImportReport, MailboxSummary, TransferProgress};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};
use tempfile::TempDir;

// -- the generator --

/// A small, fast pseudo-random generator (SplitMix64): the same seed, the same tree.
struct Random(u64);

impl Random {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut mixed = self.0;
        mixed = (mixed ^ (mixed >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        mixed = (mixed ^ (mixed >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        mixed ^ (mixed >> 31)
    }

    fn below(&mut self, bound: usize) -> usize {
        usize::try_from(self.next() % u64::try_from(bound.max(1)).unwrap()).unwrap()
    }

    /// True with `percent` percent.
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }
}

/// The shape of a generated tree.
#[derive(Clone, Copy)]
struct Shape {
    seed: u64,
    /// Directories, the top one included.
    folders: usize,
    /// Levels, the top one included.
    levels: usize,
    /// Directories that hold mail and directories at once.
    mixed: usize,
    /// `.eml` files.
    mails: usize,
    /// Body bytes of a mail, about.
    body: usize,
}

/// What a generated tree holds, to check an import against.
#[derive(Default)]
struct Manifest {
    /// Every directory below the top (relative, `/` between the parts), and the top as "".
    directories: BTreeSet<String>,
    /// `.eml` files written.
    files: usize,
    /// The distinct mails: their normalised bytes (CRLF), hashed.
    unique: HashSet<u64>,
    duplicates: usize,
    broken: usize,
    /// The word of the first distinct mail, which only it has.
    searchable: Option<String>,
}

/// The normalised bytes of a mail (CRLF line ends), hashed.
fn content_key(bytes: &[u8]) -> u64 {
    let crlf = hermod_mime::to_crlf(bytes);
    let mut hasher = DefaultHasher::new();
    crlf.hash(&mut hasher);
    hasher.finish()
}

const NAMES: &[&str] = &[
    "Inbox",
    "Sent Items",
    "Archive",
    "Projects",
    "Grüße",
    "Rechnungen & Belege",
    "Über uns",
    "2019",
    "Travel",
    "Family",
    "Newsletters",
    "Work",
    "Old stuff",
    "Ünïcödé ✓",
    "A.B. Smith",
    "日本語",
];

struct Folder {
    path: PathBuf,
    relative: String,
    depth: usize,
    children: usize,
    holds_mail: bool,
    names: HashSet<String>,
}

/// Writes a tree of `shape` into `root` (which must not exist).
fn generate(root: &Path, shape: Shape) -> Manifest {
    let mut random = Random(shape.seed);
    let mut folders = vec![Folder {
        path: root.to_owned(),
        relative: String::new(),
        depth: 0,
        children: 0,
        holds_mail: false,
        names: HashSet::new(),
    }];
    let add = |folders: &mut Vec<Folder>, parent: usize, random: &mut Random| {
        let base = NAMES[random.below(NAMES.len())];
        let mut name = base.to_owned();
        let mut number = 1;
        while !folders[parent].names.insert(name.to_lowercase()) {
            number += 1;
            name = format!("{base} {number}");
        }
        let relative = if folders[parent].relative.is_empty() {
            name.clone()
        } else {
            format!("{}/{name}", folders[parent].relative)
        };
        folders[parent].children += 1;
        let folder = Folder {
            path: folders[parent].path.join(&name),
            relative,
            depth: folders[parent].depth + 1,
            children: 0,
            holds_mail: false,
            names: HashSet::new(),
        };
        folders.push(folder);
    };
    // One chain to the deepest level, then folders anywhere above it.
    for level in 1..shape.levels.min(shape.folders) {
        add(&mut folders, level - 1, &mut random);
    }
    while folders.len() < shape.folders {
        let parent = loop {
            let candidate = random.below(folders.len());
            if folders[candidate].depth + 1 < shape.levels {
                break candidate;
            }
        };
        add(&mut folders, parent, &mut random);
    }
    let mut mixed = 0;
    for (index, folder) in folders.iter_mut().enumerate() {
        if folder.children == 0 {
            folder.holds_mail = true;
        } else if index > 0 && mixed < shape.mixed {
            folder.holds_mail = true;
            mixed += 1;
        }
    }
    let mut manifest = Manifest::default();
    for folder in &folders {
        std::fs::create_dir_all(&folder.path).unwrap();
        manifest.directories.insert(folder.relative.clone());
    }
    let holders: Vec<usize> = (0..folders.len())
        .filter(|index| folders[*index].holds_mail)
        .collect();
    let mut recent: Vec<Vec<u8>> = Vec::new();
    for index in 0..shape.mails {
        let folder = &folders[holders[random.below(holders.len())]];
        let roll = random.below(100);
        let (bytes, kind) = if roll < 3 {
            (broken(index, &mut random), Kind::Broken)
        } else if roll < 8 && !recent.is_empty() {
            let earlier = recent[random.below(recent.len())].clone();
            // The same mail, also with the other line ends.
            let copy = if random.chance(30) {
                swap_line_ends(&earlier)
            } else {
                earlier
            };
            (copy, Kind::Duplicate)
        } else {
            let same_id_as = (roll < 10 && !recent.is_empty())
                .then(|| index - 1 - random.below(recent.len().min(index)));
            (mail(index, shape, same_id_as, &mut random), Kind::Unique)
        };
        let file = folder
            .path
            .join(format!("{:08X}-{index:06}.eml", random.next() & 0xFFFF_FFFF));
        std::fs::write(&file, &bytes).unwrap();
        let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_400_000_000 + u64::try_from(index).unwrap());
        std::fs::File::options()
            .write(true)
            .open(&file)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        manifest.files += 1;
        match kind {
            Kind::Broken => manifest.broken += 1,
            Kind::Duplicate => manifest.duplicates += 1,
            Kind::Unique => {
                assert!(manifest.unique.insert(content_key(&bytes)));
                manifest.searchable.get_or_insert_with(|| token(index));
                recent.push(bytes);
                if recent.len() > 256 {
                    recent.remove(random.below(recent.len()));
                }
            }
        }
    }
    manifest
}

enum Kind {
    Unique,
    Duplicate,
    Broken,
}

/// A file that is not mail: empty, binary, or text without a header.
fn broken(index: usize, random: &mut Random) -> Vec<u8> {
    match random.below(3) {
        0 => Vec::new(),
        1 => (0..64)
            .map(|_| u8::try_from(random.next() & 0x7F).unwrap() | 0x80)
            .collect(),
        _ => format!("Hello, this is note {index} and not a mail.\n").into_bytes(),
    }
}

/// The bytes with the other line ends (byte by byte: 8-bit text stays as it is).
fn swap_line_ends(bytes: &[u8]) -> Vec<u8> {
    if !bytes.windows(2).any(|pair| pair == b"\r\n") {
        return hermod_mime::to_crlf(bytes).into_owned();
    }
    let mut lf = Vec::with_capacity(bytes.len());
    let mut rest = bytes;
    while let Some(at) = rest.windows(2).position(|pair| pair == b"\r\n") {
        lf.extend_from_slice(&rest[..at]);
        lf.push(b'\n');
        rest = &rest[at + 2..];
    }
    lf.extend_from_slice(rest);
    lf
}

/// The word only mail `index` has, to search for.
fn token(index: usize) -> String {
    format!("zq{index:x}tok")
}

/// Mail `index`: odd senders and subjects (8-bit, encoded), sometimes without Message-ID or
/// Date, sometimes with an attachment, LF or CRLF. `same_id_as`: the Message-ID of that
/// earlier mail, with other content.
fn mail(index: usize, shape: Shape, same_id_as: Option<usize>, random: &mut Random) -> Vec<u8> {
    let mut head: Vec<u8> = Vec::new();
    let from: &[u8] = match random.below(4) {
        0 => b"From: Ada Lovelace <ada@example.invalid>",
        1 => b"From: =?UTF-8?B?SsO8cmdlbiBNw7xsbGVy?= <juergen@example.invalid>",
        2 => b"From: Ren\xe9 Dupont <rene@example.invalid>",
        _ => "From: Zoë Ünal <zoe@example.invalid>".as_bytes(),
    };
    head.extend_from_slice(from);
    head.extend_from_slice(b"\nTo: me@example.invalid\n");
    match random.below(5) {
        0 => head.extend_from_slice(format!("Subject: Report {index}\n").as_bytes()),
        1 => head.extend_from_slice(
            format!("Subject: =?ISO-8859-1?Q?Gr=FC=DFe_{index}?=\n").as_bytes(),
        ),
        2 => head.extend_from_slice(
            format!("Subject: =?UTF-8?B?w5xiZXJzaWNodA==?= {index}\n").as_bytes(),
        ),
        3 => {
            head.extend_from_slice(b"Subject: Gr\xfc\xdfe aus K\xf6ln ");
            head.extend_from_slice(format!("{index}\n").as_bytes());
        }
        _ => head.extend_from_slice(format!("Subject: Grüße {index}\n").as_bytes()),
    }
    if !random.chance(5) {
        let minutes = index % 60;
        let day = 1 + index % 28;
        head.extend_from_slice(
            format!("Date: Tue, {day:02} Mar 2015 10:{minutes:02}:00 +0100\n").as_bytes(),
        );
    }
    let id = same_id_as.unwrap_or(index);
    if same_id_as.is_some() || !random.chance(5) {
        head.extend_from_slice(format!("Message-ID: <gen.{id}@example.invalid>\n").as_bytes());
    }
    head.extend_from_slice(b"MIME-Version: 1.0\n");
    let mut body = format!("Mail {index} with the word {} in it.\n", token(index));
    while body.len() < shape.body {
        body.push_str("The quick brown fox jumps over the lazy dog, again and again.\n");
    }
    if random.chance(10) {
        head.extend_from_slice(
            b"Content-Type: multipart/mixed; boundary=\"part\"\n\n--part\n\
              Content-Type: text/plain; charset=utf-8\n\n",
        );
        head.extend_from_slice(body.as_bytes());
        head.extend_from_slice(
            b"\n--part\nContent-Type: application/octet-stream; name=\"data.bin\"\n\
              Content-Disposition: attachment; filename=\"data.bin\"\n\
              Content-Transfer-Encoding: base64\n\nAAECAwQFBgcICQoLDA0ODw==\n--part--\n",
        );
    } else if random.chance(10) {
        head.extend_from_slice(
            b"Content-Type: text/plain; charset=iso-8859-1\n\
              Content-Transfer-Encoding: 8bit\n\n\xc4rger mit \xd6l\n",
        );
        head.extend_from_slice(body.as_bytes());
    } else {
        head.extend_from_slice(b"Content-Type: text/plain; charset=utf-8\n\n");
        head.extend_from_slice(body.as_bytes());
    }
    if random.chance(50) {
        hermod_mime::to_crlf(&head).into_owned()
    } else {
        head
    }
}

// -- the engine --

fn pop_account(id: &str) -> AccountConfig {
    AccountConfig {
        id: AccountId::new(id).unwrap(),
        incoming: Incoming::Pop3(PopServer {
            host: "pop.example.org".to_owned(),
            port: 995,
            security: ConnectionSecurity::Tls,
            username: "me".to_owned(),
            leave_on_server: true,
            delete_after_days: None,
            delete_when_deleted_locally: false,
        }),
        smtp: None,
        sender: None,
        openpgp: hermod_engine::OpenPgpSettings::default(),
        smime: hermod_engine::SmimeSettings::default(),
        authentication: hermod_engine::AuthenticationSettings::default(),
        invitation_calendar: None,
    }
}

fn imap_account() -> AccountConfig {
    AccountConfig {
        id: AccountId::new("work").unwrap(),
        incoming: Incoming::Imap(ImapServer {
            host: "imap.example.org".to_owned(),
            port: 993,
            security: ConnectionSecurity::Tls,
            username: "me@example.org".to_owned(),
        }),
        ..pop_account("work")
    }
}

struct Setup {
    directory: TempDir,
    server: FakeServer,
    engine: Engine<FakeConnector>,
}

impl Setup {
    async fn new(accounts: Vec<AccountConfig>) -> Self {
        let directory = TempDir::new().unwrap();
        let server = FakeServer::new(PLAIN_UIDPLUS);
        let ids: Vec<AccountId> = accounts.iter().map(|account| account.id.clone()).collect();
        let engine = Engine::open(
            &directory.path().join("data"),
            accounts,
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .unwrap();
        for id in &ids {
            engine.sync(id).await.unwrap();
        }
        Self {
            directory,
            server,
            engine,
        }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.directory.path().join(name)
    }

    async fn import(&self, account: &str, root: &Path) -> ImportReport {
        self.engine
            .import_eml_tree(&id(account), None, root.to_owned(), quiet())
            .await
            .unwrap()
    }

    /// The account's folders by display name, each with the subjects in it.
    async fn folders(&self, account: &str) -> BTreeMap<String, Vec<String>> {
        let mut folders = BTreeMap::new();
        for mailbox in self.engine.mailboxes(&id(account)).await.unwrap() {
            let mut subjects: Vec<String> = self
                .messages(&mailbox)
                .await
                .into_iter()
                .map(|message| message.subject.unwrap_or_default())
                .collect();
            subjects.sort();
            folders.insert(mailbox.display_name, subjects);
        }
        folders
    }

    async fn messages(&self, mailbox: &MailboxSummary) -> Vec<hermod_protocol::MessageSummary> {
        self.engine
            .messages(MailboxId(mailbox.id), 0, 100_000)
            .await
            .unwrap()
    }

    async fn total(&self, account: &str) -> usize {
        let total: u64 = self
            .engine
            .mailboxes(&id(account))
            .await
            .unwrap()
            .iter()
            .map(|mailbox| mailbox.message_count)
            .sum();
        usize::try_from(total).unwrap()
    }

    async fn mailbox(&self, account: &str, display_name: &str) -> MailboxSummary {
        self.engine
            .mailboxes(&id(account))
            .await
            .unwrap()
            .into_iter()
            .find(|mailbox| mailbox.display_name == display_name)
            .unwrap_or_else(|| panic!("no folder {display_name}"))
    }
}

fn count(number: u32) -> usize {
    usize::try_from(number).unwrap()
}

fn id(account: &str) -> AccountId {
    AccountId::new(account).unwrap()
}

fn quiet() -> TransferControl {
    TransferControl::new(|_| {})
}

fn write(path: &Path, contents: &[u8]) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn simple(subject: &str, id: Option<&str>, body: &str) -> String {
    let id = id.map_or_else(String::new, |id| format!("Message-ID: <{id}@example.org>\r\n"));
    format!(
        "From: Ada <ada@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Date: Sun, 1 Mar 2015 10:00:00 +0000\r\n{id}\r\n{body}\r\n"
    )
}

// -- the reported cases --

/// A tree with one case each: duplicates within a folder and across folders, a mail the Inbox
/// has, the same Message-ID with other content, LF and CRLF copies, a mail without Message-ID
/// twice, a mail without Date, broken files and a file that is not .eml; a folder with mail and
/// folders. A second run adds nothing.
#[tokio::test]
async fn an_eml_tree_becomes_folders_without_duplicates() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let in_inbox = simple("Already downloaded", Some("downloaded"), "from the server");
    setup.server.pop().deliver(in_inbox.as_bytes());
    setup.engine.sync(&id("home")).await.unwrap();
    assert_eq!(setup.total("home").await, 1);

    let root = setup.path("Mailbox");
    let twice = simple("Twice in one folder", Some("twice"), "same");
    let shared = simple("In two folders", Some("shared"), "same everywhere");
    let anonymous = simple("No Message-ID", None, "only the hash tells");
    write(&root.join("Inbox/a.eml"), twice.as_bytes());
    write(&root.join("Inbox/b.eml"), twice.as_bytes());
    write(&root.join("Inbox/c.eml"), shared.as_bytes());
    write(&root.join("Inbox/d.eml"), in_inbox.replace("\r\n", "\n").as_bytes());
    write(&root.join("Inbox/e.eml"), anonymous.as_bytes());
    write(&root.join("Inbox/f.eml"), anonymous.replace("\r\n", "\n").as_bytes());
    write(&root.join("Inbox/2015/g.eml"), shared.as_bytes());
    let first = simple("Same id", Some("same-id"), "first content");
    let second = simple("Same id", Some("same-id"), "second content");
    write(&root.join("Inbox/2015/h.eml"), first.as_bytes());
    write(&root.join("Inbox/2015/i.eml"), second.as_bytes());
    let undated = "From: Ada <ada@example.org>\nSubject: Undated\n\nno date\n";
    write(&root.join("Other/Deep/er/j.eml"), undated.as_bytes());
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_234_567_890);
    std::fs::File::options()
        .write(true)
        .open(root.join("Other/Deep/er/j.eml"))
        .unwrap()
        .set_modified(modified)
        .unwrap();
    write(&root.join("Other/empty.eml"), b"");
    write(&root.join("Other/binary.eml"), &[0xff, 0xfe, 0x00, 0x01]);
    write(&root.join("Other/notes.txt"), b"Subject: not an eml\r\n\r\nx\r\n");
    write(&root.join("Other/.DS_Store"), b"\0\0");
    std::fs::create_dir_all(root.join("Empty")).unwrap();

    let report = setup.import("home", &root).await;
    assert_eq!(report.imported, 6, "{report:#?}");
    assert_eq!(report.duplicates, 4, "{report:#?}");
    assert_eq!(report.failed, 2);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.folders, 7);
    assert!(!report.cancelled);
    let failed: BTreeSet<&str> = report
        .issues
        .iter()
        .filter(|issue| issue.kind == ImportIssueKind::Failed)
        .map(|issue| issue.file.as_str())
        .collect();
    assert_eq!(failed, BTreeSet::from(["Other/binary.eml", "Other/empty.eml"]));

    let folders = setup.folders("home").await;
    let subjects = |name: &str| folders.get(name).cloned().unwrap_or_default();
    assert_eq!(
        subjects("Mailbox/Inbox"),
        ["In two folders", "No Message-ID", "Twice in one folder"]
    );
    assert_eq!(subjects("Mailbox/Inbox/2015"), ["Same id", "Same id"]);
    assert_eq!(subjects("Mailbox/Other/Deep/er"), ["Undated"]);
    assert!(folders.contains_key("Mailbox"));
    assert!(folders.contains_key("Mailbox/Other/Deep"));
    assert!(folders.contains_key("Mailbox/Empty"));
    assert_eq!(subjects("INBOX"), ["Already downloaded"]);

    // Read, dated by the file without a Date, and found by a search.
    let undated = setup.mailbox("home", "Mailbox/Other/Deep/er").await;
    let message = &setup.messages(&undated).await[0];
    assert!(message.flags.iter().any(|flag| flag == "\\Seen"));
    assert_eq!(message.date, 1_234_567_890);
    let found = setup.engine.search("tells", 10).await.unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].subject.as_deref(), Some("No Message-ID"));

    // Again: nothing new, no folder created.
    let again = setup.import("home", &root).await;
    assert_eq!((again.imported, again.folders), (0, 0));
    assert_eq!(again.duplicates, 10);
    assert_eq!(setup.total("home").await, 7);
    setup.engine.shutdown().await;
}

#[tokio::test]
async fn only_pop3_accounts_take_a_tree() {
    let setup = Setup::new(vec![imap_account()]).await;
    let root = setup.path("Tree");
    write(&root.join("a.eml"), simple("x", None, "y").as_bytes());
    let refused = setup
        .engine
        .import_eml_tree(&id("work"), None, root, quiet())
        .await;
    assert!(refused.is_err());
    setup.engine.shutdown().await;
}

/// A tree imported inside a folder goes below it; an `Inbox` at the top is the Inbox.
#[tokio::test]
async fn a_tree_goes_inside_the_chosen_folder_or_into_the_inbox() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let archive = setup
        .engine
        .create_mailbox(&id("home"), None, "Archive 2015")
        .await
        .unwrap();
    let root = setup.path("Old");
    write(&root.join("Sub/a.eml"), simple("Inside", Some("inside"), "x").as_bytes());
    setup
        .engine
        .import_eml_tree(&id("home"), Some(archive), root, quiet())
        .await
        .unwrap();
    let inbox = setup.path("inbox");
    write(&inbox.join("b.eml"), simple("To the Inbox", Some("in"), "x").as_bytes());
    setup.import("home", &inbox).await;
    let folders = setup.folders("home").await;
    assert_eq!(folders["Archive 2015/Old/Sub"], ["Inside"]);
    assert_eq!(folders["INBOX"], ["To the Inbox"]);
    setup.engine.shutdown().await;
}

// -- generated trees --

/// A generated tree of a few thousand mails: every directory a folder, every distinct mail
/// once, every broken file listed; a second run adds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generated_tree_imports_every_mail_once() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let root = setup.path("Export");
    let shape = Shape {
        seed: 7,
        folders: 120,
        levels: 7,
        mixed: 15,
        mails: 3_000,
        body: 1_500,
    };
    let manifest = generate(&root, shape);
    let started = Instant::now();
    let report = setup.import("home", &root).await;
    let took = started.elapsed();
    eprintln!(
        "imported {} of {} files in {took:?} ({:.0} mails/s)",
        report.imported,
        manifest.files,
        f64::from(report.imported) / took.as_secs_f64()
    );
    assert_eq!(count(report.imported), manifest.unique.len(), "{report:#?}");
    assert_eq!(count(report.duplicates), manifest.duplicates);
    assert_eq!(count(report.failed), manifest.broken);
    assert_eq!(report.skipped, 0);
    assert_eq!(count(report.folders), shape.folders);
    let folders: BTreeSet<String> = setup
        .folders("home")
        .await
        .into_keys()
        .filter_map(|name| {
            name.strip_prefix("Export")
                .map(|rest| rest.trim_start_matches('/').to_owned())
        })
        .collect();
    assert_eq!(folders, manifest.directories);
    let searchable = manifest.searchable.clone().unwrap();
    assert_eq!(setup.engine.search(&searchable, 5).await.unwrap().len(), 1);

    let again = setup.import("home", &root).await;
    assert_eq!(again.imported, 0);
    assert_eq!(
        count(again.duplicates),
        manifest.unique.len() + manifest.duplicates
    );
    assert_eq!(setup.total("home").await, manifest.unique.len());
    setup.engine.shutdown().await;
}

/// A cancelled import keeps what it stored; running it again adds the rest, nothing twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_cancelled_import_is_resumed_by_running_it_again() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let root = setup.path("Export");
    let shape = Shape {
        seed: 11,
        folders: 40,
        levels: 5,
        mixed: 6,
        mails: 1_200,
        body: 800,
    };
    let manifest = generate(&root, shape);
    let holder: Arc<Mutex<Option<TransferControl>>> = Arc::default();
    let seen = Arc::clone(&holder);
    let control = TransferControl::new(move |progress: TransferProgress| {
        if progress.messages >= 100
            && let Some(control) = seen.lock().unwrap().as_ref()
        {
            control.cancel();
        }
    });
    *holder.lock().unwrap() = Some(control.clone());
    let first = setup
        .engine
        .import_eml_tree(&id("home"), None, root.clone(), control)
        .await
        .unwrap();
    assert!(first.cancelled);
    assert!(first.imported > 0 && (count(first.imported)) < manifest.unique.len());
    let second = setup.import("home", &root).await;
    assert!(!second.cancelled);
    assert_eq!(
        count(first.imported + second.imported),
        manifest.unique.len()
    );
    assert_eq!(setup.total("home").await, manifest.unique.len());
    setup.engine.shutdown().await;
}

/// The files of a tree by directory: their contents, sorted.
fn tree_files(root: &Path) -> BTreeMap<String, Vec<Vec<u8>>> {
    let mut files: BTreeMap<String, Vec<Vec<u8>>> = BTreeMap::new();
    let mut stack = vec![root.to_owned()];
    while let Some(directory) = stack.pop() {
        let relative = directory
            .strip_prefix(root)
            .unwrap()
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let entry = files.entry(relative).or_default();
        for item in std::fs::read_dir(&directory).unwrap() {
            let path = item.unwrap().path();
            if path.is_dir() {
                stack.push(path);
            } else {
                entry.push(std::fs::read(&path).unwrap());
            }
        }
        entry.sort();
    }
    files
}

/// A folder exported as a tree reads back into another account as the same folders with the
/// same mail, which exports as the same tree; importing the export where it came from adds
/// nothing. Dates survive (a mail without Date by its file's time). Folders of an IMAP account
/// export too.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exported_tree_reads_back_the_same() {
    let setup = Setup::new(vec![pop_account("home"), pop_account("copy"), imap_account()]).await;
    let root = setup.path("Export");
    let shape = Shape {
        seed: 3,
        folders: 30,
        levels: 7,
        mixed: 5,
        mails: 400,
        body: 600,
    };
    let manifest = generate(&root, shape);
    setup.import("home", &root).await;
    let top = setup.mailbox("home", "Export").await;
    let out = setup.path("out");
    std::fs::create_dir(&out).unwrap();
    let exported = setup
        .engine
        .export_eml_tree(MailboxId(top.id), out.clone(), quiet())
        .await
        .unwrap();
    assert_eq!(count(exported.messages), manifest.unique.len());
    let first = out.join("Export");
    let written = tree_files(&first);
    let directories: BTreeSet<String> = written.keys().cloned().collect();
    assert_eq!(directories, manifest.directories);
    // Every distinct mail once, as imported (Hermod's import field on top).
    let mails: HashSet<u64> = written
        .values()
        .flatten()
        .map(|file| content_key(strip_imported(file)))
        .collect();
    assert_eq!(mails, manifest.unique);
    assert_eq!(written.values().map(Vec::len).sum::<usize>(), mails.len());

    let report = setup.import("copy", &first).await;
    assert_eq!(count(report.imported), manifest.unique.len());
    let copy_top = setup.mailbox("copy", "Export").await;
    let again_out = setup.path("again");
    std::fs::create_dir(&again_out).unwrap();
    setup
        .engine
        .export_eml_tree(MailboxId(copy_top.id), again_out.clone(), quiet())
        .await
        .unwrap();
    assert_eq!(tree_files(&again_out.join("Export")), written);
    assert_eq!(dates(&setup, "home").await, dates(&setup, "copy").await);

    let back = setup.import("home", &first).await;
    assert_eq!(back.imported, 0);
    assert_eq!(count(back.duplicates), manifest.unique.len());

    // A second export next to the first gets a name of its own.
    setup
        .engine
        .export_eml_tree(MailboxId(top.id), out.clone(), quiet())
        .await
        .unwrap();
    assert!(out.join("Export (2)").is_dir());

    // An IMAP folder exports too, and imports into a POP3 account.
    setup.server.deliver(
        "INBOX",
        simple("From the server", Some("imap"), "synced").as_bytes(),
    );
    setup.engine.sync(&id("work")).await.unwrap();
    let inbox = setup.mailbox("work", "INBOX").await;
    let imap_out = setup.path("imap");
    std::fs::create_dir(&imap_out).unwrap();
    let report = setup
        .engine
        .export_eml_tree(MailboxId(inbox.id), imap_out.clone(), quiet())
        .await
        .unwrap();
    assert_eq!(report.messages, 1);
    let report = setup.import("copy", &imap_out.join("Inbox")).await;
    assert_eq!(report.imported, 1);
    setup.engine.shutdown().await;
}

fn strip_imported(file: &[u8]) -> &[u8] {
    let marker = b"Authentication-Results: import.hermod.invalid; none\r\n";
    file.strip_prefix(marker).unwrap_or(file)
}

/// The dates of an account's messages by subject, sorted.
async fn dates(setup: &Setup, account: &str) -> Vec<(String, i64)> {
    let mut dates = Vec::new();
    for mailbox in setup.engine.mailboxes(&id(account)).await.unwrap() {
        for message in setup.messages(&mailbox).await {
            dates.push((message.subject.unwrap_or_default(), message.date));
        }
    }
    dates.sort();
    dates
}

#[tokio::test]
async fn a_cancelled_export_leaves_nothing() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let root = setup.path("Export");
    write(&root.join("a.eml"), simple("One", Some("one"), "x").as_bytes());
    setup.import("home", &root).await;
    let top = setup.mailbox("home", "Export").await;
    let out = setup.path("out");
    std::fs::create_dir(&out).unwrap();
    let control = quiet();
    control.cancel();
    let report = setup
        .engine
        .export_eml_tree(MailboxId(top.id), out.clone(), control)
        .await
        .unwrap();
    assert!(report.cancelled);
    assert_eq!(std::fs::read_dir(&out).unwrap().count(), 0);
    setup.engine.shutdown().await;
}

/// The size of the real export (about 60,700 mails in 319 folders, 7 levels, 38 folders with
/// mail and folders), with timing. Ignored: minutes and gigabytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[ignore = "large: run with --ignored --nocapture, best with --release"]
async fn the_size_of_a_real_export_imports_in_reasonable_time() {
    let number = |name: &str, default: usize| {
        std::env::var(name)
            .ok()
            .and_then(|value| value.parse().ok())
            .unwrap_or(default)
    };
    let setup = Setup::new(vec![pop_account("home")]).await;
    let root = setup.path("Export");
    let shape = Shape {
        seed: 60_700,
        folders: 319,
        levels: 7,
        mixed: 38,
        mails: number("HERMOD_TREE_MAILS", 60_700),
        body: number("HERMOD_TREE_BODY", 4_000),
    };
    let started = Instant::now();
    let manifest = generate(&root, shape);
    eprintln!("generated {} files in {:?}", manifest.files, started.elapsed());
    let started = Instant::now();
    let report = setup.import("home", &root).await;
    let took = started.elapsed();
    eprintln!(
        "imported {} mails ({} duplicates, {} failed) into {} folders in {took:?}: {:.0} mails/s",
        report.imported,
        report.duplicates,
        report.failed,
        report.folders,
        f64::from(report.imported) / took.as_secs_f64()
    );
    assert_eq!(count(report.imported), manifest.unique.len());
    let started = Instant::now();
    let again = setup.import("home", &root).await;
    eprintln!("the second run found {} duplicates in {:?}", again.duplicates, started.elapsed());
    assert_eq!(again.imported, 0);
    setup.engine.shutdown().await;
}
