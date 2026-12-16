//! Importing `.eml` folder trees (as `MailStore` Home exports a mailbox) into POP3 accounts and
//! exporting folders as such trees, on generated data only: a generator writes trees of the
//! same shape as a real export (deep, folders with mail and folders at once, duplicates within
//! and across folders, mail without Message-ID or Date, 8-bit and encoded headers, LF and CRLF,
//! attachments, broken files).

use hermod_engine::fake::{FakeConnector, FakeServer, PLAIN_UIDPLUS};
use hermod_engine::{
    AccountConfig, AccountId, ConnectionSecurity, Engine, EngineSettings, ImapServer, Incoming,
    MailboxId, PopServer, TransferControl,
};
use hermod_protocol::{ImportIssueKind, ImportReport, MailboxSummary};
use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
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
        usize::try_from(self.next() % u64::try_from(bound.max(1)).expect("a test step"))
            .expect("a test step")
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

/// The directories of a tree of `shape` below `root`: one chain to the deepest level, then
/// folders anywhere above it; leaves and `shape.mixed` others hold mail.
fn folders_of(root: &Path, shape: Shape, random: &mut Random) -> Vec<Folder> {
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
        // An Inbox at the top would make the tree a whole mailbox, merged into the account.
        let base = if parent == 0 && base == "Inbox" {
            "Old Inbox"
        } else {
            base
        };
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
    for level in 1..shape.levels.min(shape.folders) {
        add(&mut folders, level - 1, random);
    }
    while folders.len() < shape.folders {
        let candidate = random.below(folders.len());
        if folders[candidate].depth + 1 < shape.levels {
            add(&mut folders, candidate, random);
        }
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
    folders
}

/// Writes a tree of `shape` into `root` (which must not exist).
fn generate(root: &Path, shape: Shape) -> Manifest {
    let mut random = Random(shape.seed);
    let folders = folders_of(root, shape, &mut random);
    let mut manifest = Manifest::default();
    for folder in &folders {
        std::fs::create_dir_all(&folder.path).expect("a directory of the tree");
        manifest.directories.insert(folder.relative.clone());
    }
    let holders: Vec<&Folder> = folders.iter().filter(|folder| folder.holds_mail).collect();
    let mut recent: Vec<Vec<u8>> = Vec::new();
    for index in 0..shape.mails {
        let folder = holders[random.below(holders.len())];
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
        let name = format!("{:08X}-{index:06}.eml", random.next() & 0xFFFF_FFFF);
        write_dated(&folder.path.join(name), &bytes, index);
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

/// Writes a generated file, modified at a time of its own.
fn write_dated(file: &Path, bytes: &[u8], index: usize) {
    std::fs::write(file, bytes).expect("a generated file");
    let seconds = 1_400_000_000 + u64::try_from(index).expect("a small index");
    std::fs::File::options()
        .write(true)
        .open(file)
        .and_then(|file| file.set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)))
        .expect("the file's time");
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
            .map(|_| u8::try_from(random.next() & 0x7F).expect("a test step") | 0x80)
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

/// The header of mail `index`: odd senders and subjects (8-bit, encoded), sometimes without
/// Message-ID or Date. `same_id_as`: the Message-ID of that earlier mail.
fn header(index: usize, same_id_as: Option<usize>, random: &mut Random) -> Vec<u8> {
    let mut head: Vec<u8> = Vec::new();
    let from: &[u8] = match random.below(4) {
        0 => b"From: Ada Lovelace <ada@example.invalid>",
        1 => b"From: =?UTF-8?B?SsO8cmdlbiBNw7xsbGVy?= <juergen@example.invalid>",
        2 => b"From: Ren\xe9 Dupont <rene@example.invalid>",
        _ => "From: Zoë Ünal <zoe@example.invalid>".as_bytes(),
    };
    head.extend_from_slice(from);
    head.extend_from_slice(b"\nTo: me@example.invalid\nSubject: ");
    let subject: &[u8] = match random.below(5) {
        0 => b"Report",
        1 => b"=?ISO-8859-1?Q?Gr=FC=DFe?=",
        2 => b"=?UTF-8?B?w5xiZXJzaWNodA==?=",
        3 => b"Gr\xfc\xdfe aus K\xf6ln",
        _ => "Grüße".as_bytes(),
    };
    head.extend_from_slice(subject);
    head.extend_from_slice(format!(" {index}\n").as_bytes());
    if !random.chance(5) {
        let (day, minutes) = (1 + index % 28, index % 60);
        head.extend_from_slice(
            format!("Date: Tue, {day:02} Mar 2015 10:{minutes:02}:00 +0100\n").as_bytes(),
        );
    }
    if same_id_as.is_some() || !random.chance(5) {
        let id = same_id_as.unwrap_or(index);
        head.extend_from_slice(format!("Message-ID: <gen.{id}@example.invalid>\n").as_bytes());
    }
    head.extend_from_slice(b"MIME-Version: 1.0\n");
    head
}

/// Mail `index` ([`header`]), sometimes with an attachment or an 8-bit body, LF or CRLF.
fn mail(index: usize, shape: Shape, same_id_as: Option<usize>, random: &mut Random) -> Vec<u8> {
    let mut mail = header(index, same_id_as, random);
    let mut body = format!("Mail {index} with the word {} in it.\n", token(index));
    while body.len() < shape.body {
        body.push_str("The quick brown fox jumps over the lazy dog, again and again.\n");
    }
    let (before, after): (&[u8], &[u8]) = match random.below(10) {
        0 => (
            b"Content-Type: multipart/mixed; boundary=\"part\"\n\n--part\n\
              Content-Type: text/plain; charset=utf-8\n\n",
            b"\n--part\nContent-Type: application/octet-stream; name=\"data.bin\"\n\
              Content-Disposition: attachment; filename=\"data.bin\"\n\
              Content-Transfer-Encoding: base64\n\nAAECAwQFBgcICQoLDA0ODw==\n--part--\n",
        ),
        1 => (
            b"Content-Type: text/plain; charset=iso-8859-1\n\
              Content-Transfer-Encoding: 8bit\n\n\xc4rger mit \xd6l\n",
            b"",
        ),
        _ => (b"Content-Type: text/plain; charset=utf-8\n\n", b""),
    };
    mail.extend_from_slice(before);
    mail.extend_from_slice(body.as_bytes());
    mail.extend_from_slice(after);
    if random.chance(50) {
        mail = hermod_mime::to_crlf(&mail).into_owned();
    }
    mail
}

// -- the engine --

fn pop_account(id: &str) -> AccountConfig {
    AccountConfig {
        id: AccountId::new(id).expect("a test step"),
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
        id: AccountId::new("work").expect("a test step"),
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
        let directory = TempDir::new().expect("a test step");
        let server = FakeServer::new(PLAIN_UIDPLUS);
        let ids: Vec<AccountId> = accounts.iter().map(|account| account.id.clone()).collect();
        let engine = Engine::open(
            &directory.path().join("data"),
            accounts,
            FakeConnector(server.clone()),
            EngineSettings::default(),
        )
        .expect("a test step");
        for id in &ids {
            engine.sync(id).await.expect("a test step");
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
            .expect("a test step")
    }

    /// The account's folders by display name, each with the subjects in it.
    async fn folders(&self, account: &str) -> BTreeMap<String, Vec<String>> {
        let mut folders = BTreeMap::new();
        for mailbox in self
            .engine
            .mailboxes(&id(account))
            .await
            .expect("a test step")
        {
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
            .expect("a test step")
    }

    async fn total(&self, account: &str) -> usize {
        let total: u64 = self
            .engine
            .mailboxes(&id(account))
            .await
            .expect("a test step")
            .iter()
            .map(|mailbox| mailbox.message_count)
            .sum();
        usize::try_from(total).expect("a test step")
    }

    async fn mailbox(&self, account: &str, display_name: &str) -> MailboxSummary {
        self.engine
            .mailboxes(&id(account))
            .await
            .expect("a test step")
            .into_iter()
            .find(|mailbox| mailbox.display_name == display_name)
            .unwrap_or_else(|| panic!("no folder {display_name}"))
    }
}

fn count(number: u32) -> usize {
    usize::try_from(number).expect("a test step")
}

fn id(account: &str) -> AccountId {
    AccountId::new(account).expect("a test step")
}

fn quiet() -> TransferControl {
    TransferControl::new(|_| {})
}

fn write(path: &Path, contents: &[u8]) {
    std::fs::create_dir_all(path.parent().expect("a test step")).expect("a test step");
    std::fs::write(path, contents).expect("a test step");
}

fn simple(subject: &str, id: Option<&str>, body: &str) -> String {
    let id = id.map_or_else(String::new, |id| {
        format!("Message-ID: <{id}@example.org>\r\n")
    });
    format!(
        "From: Ada <ada@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Date: Sun, 1 Mar 2015 10:00:00 +0000\r\n{id}\r\n{body}\r\n"
    )
}

// -- the reported cases --

/// The tree of `an_eml_tree_becomes_folders_without_duplicates` in `root`; `in_inbox` is
/// the mail the Inbox has.
fn write_cases(root: &Path, in_inbox: &str) {
    let twice = simple("Twice in one folder", Some("twice"), "same");
    let shared = simple("In two folders", Some("shared"), "same everywhere");
    let anonymous = simple("No Message-ID", None, "only the hash tells");
    write(&root.join("Mail/a.eml"), twice.as_bytes());
    write(&root.join("Mail/b.eml"), twice.as_bytes());
    write(&root.join("Mail/c.eml"), shared.as_bytes());
    write(
        &root.join("Mail/d.eml"),
        in_inbox.replace("\r\n", "\n").as_bytes(),
    );
    write(&root.join("Mail/e.eml"), anonymous.as_bytes());
    write(
        &root.join("Mail/f.eml"),
        anonymous.replace("\r\n", "\n").as_bytes(),
    );
    write(&root.join("Mail/2015/g.eml"), shared.as_bytes());
    let first = simple("Same id", Some("same-id"), "first content");
    let second = simple("Same id", Some("same-id"), "second content");
    write(&root.join("Mail/2015/h.eml"), first.as_bytes());
    write(&root.join("Mail/2015/i.eml"), second.as_bytes());
    let undated = "From: Ada <ada@example.org>\nSubject: Undated\n\nno date\n";
    write(&root.join("Other/Deep/er/j.eml"), undated.as_bytes());
    let modified = SystemTime::UNIX_EPOCH + Duration::from_secs(1_234_567_890);
    std::fs::File::options()
        .write(true)
        .open(root.join("Other/Deep/er/j.eml"))
        .expect("a test step")
        .set_modified(modified)
        .expect("a test step");
    write(&root.join("Other/empty.eml"), b"");
    write(&root.join("Other/binary.eml"), &[0xff, 0xfe, 0x00, 0x01]);
    write(
        &root.join("Other/notes.txt"),
        b"Subject: not an eml\r\n\r\nx\r\n",
    );
    write(&root.join("Other/.DS_Store"), b"\0\0");
    std::fs::create_dir_all(root.join("Empty")).expect("a test step");
}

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
    write_cases(&root, &in_inbox);

    let report = setup.import("home", &root).await;
    assert_eq!(report.imported, 6, "{report:#?}");
    assert_eq!(report.duplicates, 4, "{report:#?}");
    assert_eq!(report.failed, 2);
    assert_eq!(report.skipped, 1);
    assert_eq!(report.folders, 7);
    assert!(!report.cancelled);
    assert!(!report.merged, "no Inbox directory: not a whole mailbox");
    let failed: BTreeSet<&str> = report
        .issues
        .iter()
        .filter(|issue| issue.kind == ImportIssueKind::Failed)
        .map(|issue| issue.file.as_str())
        .collect();
    assert_eq!(
        failed,
        BTreeSet::from(["Other/binary.eml", "Other/empty.eml"])
    );

    let folders = setup.folders("home").await;
    let subjects = |name: &str| folders.get(name).cloned().unwrap_or_default();
    assert_eq!(
        subjects("Mailbox/Mail"),
        ["In two folders", "No Message-ID", "Twice in one folder"]
    );
    assert_eq!(subjects("Mailbox/Mail/2015"), ["Same id", "Same id"]);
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
    write(
        &root.join("Sub/a.eml"),
        simple("Inside", Some("inside"), "x").as_bytes(),
    );
    setup
        .engine
        .import_eml_tree(&id("home"), Some(archive), root, quiet())
        .await
        .unwrap();
    let inbox = setup.path("inbox");
    write(
        &inbox.join("b.eml"),
        simple("To the Inbox", Some("in"), "x").as_bytes(),
    );
    setup.import("home", &inbox).await;
    let folders = setup.folders("home").await;
    assert_eq!(folders["Archive 2015/Old/Sub"], ["Inside"]);
    assert_eq!(folders["INBOX"], ["To the Inbox"]);
    setup.engine.shutdown().await;
}

/// A whole mailbox as Thunderbird exports one (`Thunderbird <address>` holding `Inbox`, `Sent`,
/// ...) in `root`; `downloaded` is a mail the account fetched from the server.
fn write_thunderbird(root: &Path, downloaded: &str) {
    // Thunderbird's copy: an envelope line, its own fields, `>From ` escaped, LF line ends.
    let kept = format!(
        "From - Sun Mar 01 10:00:00 2015\r\nX-Mozilla-Status: 0001\r\n\
         X-Mozilla-Status2: 00000000\r\nX-Mozilla-Keys:                 \r\n{}",
        downloaded.replace("\r\nFrom the", "\r\n>From the")
    );
    write(
        &root.join("Inbox/kept.eml"),
        kept.replace("\r\n", "\n").as_bytes(),
    );
    // The same Message-ID, another Date: other mail.
    let other_date = simple("Downloaded", Some("downloaded"), "another text")
        .replace("Sun, 1 Mar 2015", "Mon, 2 Mar 2015");
    write(&root.join("Inbox/other.eml"), other_date.as_bytes());
    let inbox = simple("In the Inbox", Some("inbox"), "x");
    write(&root.join("Inbox/inbox.eml"), inbox.as_bytes());
    let project = simple("A project", Some("project"), "x");
    write(&root.join("Inbox/Projects/p.eml"), project.as_bytes());
    let at_top = simple("At the top", Some("top"), "x");
    write(&root.join("top.eml"), at_top.as_bytes());
    for (directory, subject) in [
        ("Sent", "Sent away"),
        ("Drafts", "Half written"),
        ("Trash", "Thrown away"),
        ("Archives", "Kept for later"),
        ("Spam", "Buy now"),
        ("Templates", "A template"),
        ("Clubs", "Club news"),
        ("Clubs.sbd/2015", "Club news 2015"),
    ] {
        let mail = simple(subject, Some(&subject.replace(' ', "-")), "x");
        write(&root.join(directory).join("m.eml"), mail.as_bytes());
    }
}

/// A tree that is a whole mailbox merges into the account: its Inbox into the Inbox (folders
/// inside below it), Sent, Drafts, Trash, Archives and Spam into the account's folders of
/// those roles, others at the top, and no folder for the tree. Thunderbird's copy of mail
/// downloaded before is left out, other mail of the same Message-ID (another Date) is not;
/// again adds nothing.
#[tokio::test]
async fn a_whole_mailbox_goes_into_the_accounts_folders() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let downloaded = format!(
        "{}From the server, with love\r\n",
        simple("Downloaded", Some("downloaded"), "the text")
    );
    setup.server.pop().deliver(downloaded.as_bytes());
    setup.engine.sync(&id("home")).await.unwrap();
    let before: BTreeSet<String> = setup.folders("home").await.into_keys().collect();

    let root = setup.path("Thunderbird test@example.org");
    write_thunderbird(&root, &downloaded);
    let report = setup.import("home", &root).await;
    assert!(report.merged);
    assert_eq!(report.imported, 12, "{report:#?}");
    assert_eq!(report.duplicates, 1, "{report:#?}");
    assert_eq!((report.failed, report.skipped), (0, 0), "{report:#?}");
    // INBOX/Projects, Templates, Clubs and Clubs/2015.
    assert_eq!(report.folders, 4, "{report:#?}");

    let folders = setup.folders("home").await;
    let subjects = |name: &str| folders.get(name).cloned().unwrap_or_default();
    assert_eq!(
        subjects("INBOX"),
        ["At the top", "Downloaded", "Downloaded", "In the Inbox"],
        "{folders:#?}"
    );
    assert_eq!(subjects("INBOX/Projects"), ["A project"], "{folders:#?}");
    assert_eq!(subjects("Sent"), ["Sent away"]);
    assert_eq!(subjects("Drafts"), ["Half written"]);
    assert_eq!(subjects("Trash"), ["Thrown away"]);
    assert_eq!(subjects("Archive"), ["Kept for later"]);
    assert_eq!(subjects("Junk"), ["Buy now"]);
    assert_eq!(subjects("Templates"), ["A template"]);
    assert_eq!(subjects("Clubs"), ["Club news"]);
    assert_eq!(subjects("Clubs/2015"), ["Club news 2015"]);
    let added: BTreeSet<String> = folders
        .keys()
        .cloned()
        .collect::<BTreeSet<_>>()
        .difference(&before)
        .cloned()
        .collect();
    assert_eq!(
        added,
        BTreeSet::from(["INBOX/Projects", "Templates", "Clubs", "Clubs/2015"].map(str::to_owned)),
        "no folder of the tree's own"
    );

    let again = setup.import("home", &root).await;
    assert_eq!((again.imported, again.folders), (0, 0), "{again:#?}");
    assert_eq!(again.duplicates, 13);
    assert_eq!(setup.total("home").await, 13);
    setup.engine.shutdown().await;
}

/// A whole mailbox imported into a chosen folder stays a folder of its own there.
#[tokio::test]
async fn a_whole_mailbox_inside_a_folder_is_not_merged() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let old = setup
        .engine
        .create_mailbox(&id("home"), None, "Old")
        .await
        .unwrap();
    let root = setup.path("Thunderbird");
    write(
        &root.join("Inbox/a.eml"),
        simple("Old inbox", Some("old"), "x").as_bytes(),
    );
    let report = setup
        .engine
        .import_eml_tree(&id("home"), Some(old), root, quiet())
        .await
        .unwrap();
    assert!(!report.merged);
    let folders = setup.folders("home").await;
    assert_eq!(folders["Old/Thunderbird/Inbox"], ["Old inbox"]);
    assert_eq!(folders["INBOX"], Vec::<String>::new());
    setup.engine.shutdown().await;
}

// -- generated trees --

/// A generated tree of a few hundred mails: every directory a folder, every distinct mail
/// once, every broken file listed; a second run adds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_generated_tree_imports_every_mail_once() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let root = setup.path("Export");
    let shape = Shape {
        seed: 7,
        folders: 60,
        levels: 7,
        mixed: 8,
        mails: 500,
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

/// An import cancelled before it started (while it sizes the tree) stores nothing.
#[tokio::test]
async fn a_cancelled_import_stops_while_it_sizes_the_tree() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let root = setup.path("Export");
    write(
        &root.join("a/b.eml"),
        simple("One", Some("one"), "x").as_bytes(),
    );
    let control = quiet();
    control.cancel();
    let report = setup
        .engine
        .import_eml_tree(&id("home"), None, root, control)
        .await
        .unwrap();
    assert!(report.cancelled);
    assert_eq!((report.imported, report.folders), (0, 0));
    assert_eq!(setup.total("home").await, 0);
    setup.engine.shutdown().await;
}

/// The files of a tree by directory: their contents, sorted.
fn tree_files(root: &Path) -> BTreeMap<String, Vec<Vec<u8>>> {
    let mut files: BTreeMap<String, Vec<Vec<u8>>> = BTreeMap::new();
    let mut stack = vec![root.to_owned()];
    while let Some(directory) = stack.pop() {
        let relative = directory
            .strip_prefix(root)
            .expect("a test step")
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let entry = files.entry(relative).or_default();
        for item in std::fs::read_dir(&directory).expect("a test step") {
            let path = item.expect("a test step").path();
            if path.is_dir() {
                stack.push(path);
            } else {
                entry.push(std::fs::read(&path).expect("a test step"));
            }
        }
        entry.sort();
    }
    files
}

/// A folder exported as a tree reads back into another account as the same folders with the
/// same mail, which exports as the same tree; importing the export where it came from adds
/// nothing. Dates survive (a mail without Date by its file's time).
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_exported_tree_reads_back_the_same() {
    let setup = Setup::new(vec![
        pop_account("home"),
        pop_account("copy"),
        imap_account(),
    ])
    .await;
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

    setup.engine.shutdown().await;
}

/// A folder of an IMAP account exports as a tree too, which imports into a POP3 account.
#[tokio::test]
async fn an_imap_folder_exports_into_a_pop3_account() {
    let setup = Setup::new(vec![pop_account("copy"), imap_account()]).await;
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
    for mailbox in setup
        .engine
        .mailboxes(&id(account))
        .await
        .expect("a test step")
    {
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
    write(
        &root.join("a.eml"),
        simple("One", Some("one"), "x").as_bytes(),
    );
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

// -- MailStore exports of mail Thunderbird downloaded --

/// A mail as a POP3 server delivers it, its body in quoted-printable.
fn downloaded(subject: &str, id: &str) -> String {
    format!(
        "Received: from mx.example.org by pop.example.org;\r\n\tSun, 1 Mar 2015 10:00:05 +0100\r\n\
         From: Ada <ada@example.org>\r\nTo: me@example.org\r\nSubject: {subject}\r\n\
         Date: Sun, 1 Mar 2015 10:00:00 +0100\r\nMessage-ID: <{id}@example.org>\r\n\
         MIME-Version: 1.0\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Transfer-Encoding: quoted-printable\r\n\r\n\
         Gr=C3=BC=C3=9Fe aus K=C3=B6ln, a line long enough to be wrapped by an encoder =\r\n\
         that wraps.\r\n"
    )
}

/// The copy of `downloaded` that Thunderbird kept and `MailStore` exported from `folder`: their
/// fields added, the header refolded, the body encoded anew, LF line ends.
fn mailstore_copy(downloaded: &str, folder: &str) -> String {
    let (header, _) = downloaded.split_once("\r\n\r\n").expect("a test step");
    let header = header.replace(";\r\n\tSun", "; Sun");
    format!(
        "X-MailStore-Folder-UTF7: {folder}\r\nX-MailStore-Message-ID: 4711\r\n\
         X-MailStore-Header-Hash: 0123abcd\r\nX-MailStore-Date: 20150301090010\r\n\
         X-MailStore-ArcDate: 20261201100000\r\nX-MailStore-Flags: 2\r\n\
         X-Account-Key: account1\r\nX-UIDL: 0001\r\nX-Mozilla-Keys:\r\n{header}\r\n\r\n\
         Gr=C3=BC=C3=9Fe aus K=C3=B6ln, a line long enough to be wrapped by an =\r\n\
         encoder that wraps.\r\n"
    )
    .replace("\r\n", "\n")
}

/// `MailStore`'s copy of a downloaded mail (more fields, the body encoded anew) is left out;
/// one of the same Message-ID with another Subject is not. Within one run, the same mail
/// exported from two folders is imported once. Again adds nothing.
#[tokio::test]
async fn mailstore_copies_of_downloaded_mail_are_left_out() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let kept = downloaded("Greetings", "kept");
    let changed = downloaded("Report", "changed");
    for mail in [&kept, &changed] {
        setup.server.pop().deliver(mail.as_bytes());
    }
    setup.engine.sync(&id("home")).await.unwrap();
    assert_eq!(setup.total("home").await, 2);

    let root = setup.path("MailStore");
    write(
        &root.join("Mail/kept.eml"),
        mailstore_copy(&kept, "Mail").as_bytes(),
    );
    let other_subject =
        mailstore_copy(&changed, "Mail").replace("Subject: Report", "Subject: Report (2)");
    write(&root.join("Mail/changed.eml"), other_subject.as_bytes());
    let only_here = downloaded("Only here", "here");
    for folder in ["Mail", "Archive"] {
        write(
            &root.join(folder).join("here.eml"),
            mailstore_copy(&only_here, folder).as_bytes(),
        );
    }

    let report = setup.import("home", &root).await;
    assert_eq!(report.imported, 2, "{report:#?}");
    assert_eq!(report.duplicates, 2, "{report:#?}");
    let duplicates: BTreeSet<&str> = report
        .issues
        .iter()
        .filter(|issue| issue.kind == ImportIssueKind::Duplicate)
        .map(|issue| issue.file.as_str())
        .collect();
    assert_eq!(
        duplicates,
        BTreeSet::from(["Mail/kept.eml", "Mail/here.eml"])
    );
    let folders = setup.folders("home").await;
    assert_eq!(folders["INBOX"], ["Greetings", "Report"]);
    assert_eq!(folders["MailStore/Archive"], ["Only here"]);
    assert_eq!(folders["MailStore/Mail"], ["Report (2)"]);

    let again = setup.import("home", &root).await;
    assert_eq!((again.imported, again.duplicates), (0, 4), "{again:#?}");
    assert_eq!(setup.total("home").await, 4);
    setup.engine.shutdown().await;
}

/// Mail without a Date is listed by `MailStore`'s date of it, not by the export's file.
#[tokio::test]
async fn undated_mail_is_dated_by_mailstore() {
    let setup = Setup::new(vec![pop_account("home")]).await;
    let root = setup.path("Undated");
    write(
        &root.join("a.eml"),
        b"X-MailStore-Date: 20150301090010\nFrom: a@example.org\nSubject: Undated\n\nx\n",
    );
    setup.import("home", &root).await;
    let folder = setup.mailbox("home", "Undated").await;
    assert_eq!(setup.messages(&folder).await[0].date, 1_425_200_410);
    setup.engine.shutdown().await;
}
