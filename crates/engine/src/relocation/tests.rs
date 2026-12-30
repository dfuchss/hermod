use super::*;
use crate::config::Paths;
use crate::engine::{Engine, EngineSettings};
use crate::fake::{FakeConnector, FakeServer, PLAIN};
use hermod_core::AccountId;
use tempfile::TempDir;

/// A temp folder with an accounts file's place, a data directory with a store (one account),
/// a reminders file and a blob in its shard folder, and room for targets.
struct Setup {
    root: TempDir,
    data: PathBuf,
    config: PathBuf,
}

impl Setup {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let data = root.path().join("data");
        let store = hermod_store::Store::open(&data).unwrap();
        store
            .upsert_account(&AccountId::new("work").unwrap())
            .unwrap();
        drop(store);
        fs::write(data.join("reminders-fired.json"), "{}").unwrap();
        fs::create_dir_all(data.join("blobs/ab")).unwrap();
        fs::write(data.join(BLOB), "x".repeat(5000)).unwrap();
        let config = root.path().join("config/accounts.toml");
        Self { root, data, config }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.root.path().join(name)
    }

    fn config(&self) -> PathBuf {
        self.config.clone()
    }

    fn data(&self) -> PathBuf {
        self.data.clone()
    }

    fn request<'a>(&'a self, to: &'a Path, default: &'a Path) -> MoveRequest<'a> {
        MoveRequest {
            from: &self.data,
            to,
            config_file: &self.config,
            default_data_dir: default,
        }
    }
}

/// A blob in its shard folder, relative to the data directory.
const BLOB: &str = "blobs/ab/cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";

/// The accounts of the store at `data_dir`, without Local's (every store has it).
fn accounts_in(data_dir: &Path) -> Vec<String> {
    let connection = rusqlite::Connection::open(data_dir.join("index.sqlite")).unwrap();
    let mut statement = connection
        .prepare("SELECT id FROM accounts WHERE id != 'hermod:local' ORDER BY id")
        .unwrap();
    statement
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<Result<_, _>>()
        .unwrap()
}

/// [`remove_previous`] with a platform data folder elsewhere; returns where the copy was.
fn remove_old(config_file: &Path, running: &Path) -> Result<PathBuf, Error> {
    let elsewhere = running.with_file_name("platform-data");
    remove_previous(config_file, running, &elsewhere).map(|removed| removed.folder)
}

fn no_progress() -> impl FnMut(u64, u64) -> Result<(), Error> {
    |_, _| Ok(())
}

#[test]
fn the_variable_wins_over_the_chosen_folder_which_wins_over_the_default() {
    let setup = Setup::new();
    let config = setup.config();
    let given = setup.path("given");
    let resolved = Paths::resolve(Some(config.clone()), Some(given.clone())).unwrap();
    assert_eq!(resolved.data_dir, given);
    let platform = Paths::platform().unwrap().data_dir;
    assert_eq!(
        Paths::resolve(Some(config.clone()), None).unwrap().data_dir,
        platform
    );
    StorageLocation {
        data_dir: Some(setup.data()),
        previous: None,
    }
    .save(&config)
    .unwrap();
    assert_eq!(
        Paths::resolve(Some(config.clone()), None).unwrap().data_dir,
        setup.data()
    );
    let resolved = Paths::resolve(Some(config.clone()), Some(given.clone())).unwrap();
    assert_eq!(resolved.data_dir, given, "HERMOD_DATA_DIR still wins");
    assert_eq!(resolved.config_file, config);
}

#[test]
fn a_chosen_folder_without_data_is_refused_rather_than_started_empty() {
    let setup = Setup::new();
    let gone = setup.path("unplugged/Hermod");
    StorageLocation {
        data_dir: Some(gone),
        previous: None,
    }
    .save(&setup.config())
    .unwrap();
    let refused = Paths::resolve(Some(setup.config()), None).unwrap_err();
    let text = refused.to_string();
    assert!(text.contains("storage.toml"), "{text}");
    assert!(text.contains("drive connected"), "{text}");
    assert!(!setup.path("unplugged").exists(), "nothing made there");
}

#[test]
fn the_location_file_is_replaced_whole_and_removed_when_default() {
    let setup = Setup::new();
    let config = setup.config();
    let location = StorageLocation {
        data_dir: Some(setup.path("new")),
        previous: Some(setup.data()),
    };
    location.save(&config).unwrap();
    let changed = StorageLocation {
        data_dir: Some(setup.path("newer")),
        previous: None,
    };
    changed.save(&config).unwrap();
    assert_eq!(StorageLocation::load(&config).unwrap(), changed);
    let names: Vec<_> = fs::read_dir(setup.path("config"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, [LOCATION_FILE], "no temporary file left");
    let text = fs::read_to_string(StorageLocation::file(&config)).unwrap();
    assert!(text.starts_with(HEADER), "{text}");
    StorageLocation::default().save(&config).unwrap();
    assert!(!StorageLocation::file(&config).exists());
    assert_eq!(
        StorageLocation::load(&config).unwrap(),
        StorageLocation::default()
    );
}

#[test]
fn a_location_file_with_a_relative_path_is_refused_and_unknown_keys_are_ignored() {
    let setup = Setup::new();
    let config = setup.config();
    fs::create_dir_all(setup.path("config")).unwrap();
    fs::write(StorageLocation::file(&config), "data_dir = \"Hermod\"\n").unwrap();
    assert!(StorageLocation::load(&config).is_err());
    // Written by a newer Hermod: this one still starts.
    let absolute = setup.data();
    let text = format!(
        "data_dir = {:?}\nfolder_color = \"blue\"\n",
        absolute.display().to_string()
    );
    fs::write(StorageLocation::file(&config), text).unwrap();
    assert_eq!(
        StorageLocation::load(&config).unwrap().data_dir,
        Some(absolute)
    );
}

#[test]
fn targets_in_around_or_at_the_data_or_full_of_other_files_are_refused() {
    let setup = Setup::new();
    let data = setup.data();
    let other = setup.path("other");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("taxes.pdf"), "x").unwrap();
    let cases = [
        (data.clone(), "there already"),
        (data.join("inner"), "inside the current"),
        (
            setup.root.path().to_owned(),
            "current data folder is inside it",
        ),
        (other, "not empty"),
        (PathBuf::from("relative"), "full path"),
    ];
    for (target, told) in cases {
        let refused = inspect_target(&data, &target).unwrap_err().to_string();
        assert!(refused.contains(told), "{target:?}: {refused}");
    }
}

#[cfg(unix)]
#[test]
fn a_folder_hermod_cannot_write_to_is_refused() {
    use std::os::unix::fs::PermissionsExt;
    let setup = Setup::new();
    let locked = setup.path("locked");
    fs::create_dir_all(&locked).unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o500)).unwrap();
    // Root may write anyway; then there is nothing to refuse.
    if tempfile::tempfile_in(&locked).is_err() {
        let refused = inspect_target(&setup.data(), &locked).unwrap_err();
        assert!(refused.to_string().contains("cannot write"), "{refused}");
    }
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o700)).unwrap();
}

#[test]
fn an_empty_or_missing_folder_takes_a_copy_and_its_size_is_told() {
    let setup = Setup::new();
    let empty = setup.path("empty");
    fs::create_dir_all(&empty).unwrap();
    fs::write(empty.join(".DS_Store"), "finder").unwrap();
    let target = inspect_target(&setup.data(), &empty).unwrap();
    assert!(!target.existing);
    assert!(target.required > 5000, "{target:?}");
    assert!(target.free > 0);
    let missing = inspect_target(&setup.data(), &setup.path("not/yet")).unwrap();
    assert!(!missing.existing);
}

#[test]
fn a_move_copies_checks_and_then_switches_keeping_the_old_copy() {
    let setup = Setup::new();
    let to = setup.path("moved/Hermod");
    let default = setup.path("default");
    move_data_dir(&setup.request(&to, &default), false, &mut no_progress()).unwrap();
    assert_eq!(accounts_in(&to), ["work"]);
    assert_eq!(fs::read_to_string(to.join(BLOB)).unwrap(), "x".repeat(5000));
    assert!(!to.join(UNFINISHED).exists());
    assert!(setup.data().join("index.sqlite").is_file(), "old copy kept");
    let location = StorageLocation::load(&setup.config()).unwrap();
    assert_eq!(location.data_dir.as_deref(), Some(to.as_path()));
    assert_eq!(location.previous, Some(setup.data()));
    let resolved = Paths::resolve(Some(setup.config()), None).unwrap();
    assert_eq!(resolved.data_dir, to);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(&to).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
    }
}

#[test]
fn a_move_runs_while_the_engine_holds_its_store() {
    let setup = Setup::new();
    let engine = Engine::open(
        &setup.data(),
        Vec::new(),
        FakeConnector(FakeServer::new(PLAIN)),
        EngineSettings::default(),
    )
    .unwrap();
    let to = setup.path("moved");
    let default = setup.path("default");
    let request = setup.request(&to, &default);
    let moved = engine
        .while_frozen(|data_dir| {
            assert_eq!(data_dir, setup.data());
            move_data_dir(&request, false, &mut no_progress())
        })
        .unwrap();
    moved.unwrap();
    assert_eq!(accounts_in(&to), ["work"]);
}

#[test]
fn a_move_that_breaks_off_leaves_the_old_location_and_starts_over_next_time() {
    let setup = Setup::new();
    let to = setup.path("moved");
    let default = setup.path("default");
    let mut files = 0;
    let mut interrupt = |_: u64, _: u64| {
        files += 1;
        if files == 2 {
            Err(refusal(Path::new("disk"), "unplugged"))
        } else {
            Ok(())
        }
    };
    let broken = move_data_dir(&setup.request(&to, &default), false, &mut interrupt);
    assert!(broken.is_err());
    assert!(!StorageLocation::file(&setup.config()).exists());
    assert_eq!(
        Paths::resolve(Some(setup.config()), None).unwrap().data_dir,
        Paths::platform().unwrap().data_dir,
        "still the old place"
    );
    assert!(to.join(UNFINISHED).exists());
    let again = inspect_target(&setup.data(), &to).unwrap();
    assert!(!again.existing, "a half copy is no Hermod data");
    move_data_dir(&setup.request(&to, &default), false, &mut no_progress()).unwrap();
    assert_eq!(accounts_in(&to), ["work"]);
    assert!(!to.join(UNFINISHED).exists());
}

#[test]
fn a_copy_with_a_missing_file_fails_the_check() {
    let setup = Setup::new();
    let to = setup.path("moved");
    let listing = list(&setup.data()).unwrap();
    let lock = prepare(&to, &listing, false, &setup.config()).unwrap();
    copy(
        &listing,
        &setup.request(&to, &setup.path("default")),
        &mut no_progress(),
    )
    .unwrap();
    verify(&listing, &to, &lock).unwrap();
    fs::remove_file(to.join(BLOB)).unwrap();
    assert!(verify(&listing, &to, &lock).is_err());
    fs::write(to.join(BLOB), "short").unwrap();
    assert!(verify(&listing, &to, &lock).is_err(), "another size");
}

#[test]
fn a_folder_with_hermod_data_is_used_as_it_is_not_copied_into() {
    let setup = Setup::new();
    let synced = setup.path("synced");
    drop(hermod_store::Store::open(&synced).unwrap());
    let default = setup.path("default");
    let target = inspect_target(&setup.data(), &synced).unwrap();
    assert!(target.existing);
    let request = setup.request(&synced, &default);
    assert!(move_data_dir(&request, false, &mut no_progress()).is_err());
    use_existing(&request).unwrap();
    assert_eq!(accounts_in(&synced), Vec::<String>::new(), "left as it was");
    let location = StorageLocation::load(&setup.config()).unwrap();
    assert_eq!(location.data_dir, Some(synced));
    let empty = setup.path("empty");
    assert!(use_existing(&setup.request(&empty, &default)).is_err());
}

#[test]
fn moving_to_the_default_folder_forgets_the_choice() {
    let setup = Setup::new();
    let default = setup.path("default");
    move_data_dir(
        &setup.request(&default, &default),
        false,
        &mut no_progress(),
    )
    .unwrap();
    let location = StorageLocation::load(&setup.config()).unwrap();
    assert_eq!(location.data_dir, None);
    assert_eq!(location.previous, Some(setup.data()));
}

#[test]
fn the_old_copy_is_removed_only_when_asked_and_never_the_one_in_use() {
    let setup = Setup::new();
    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    // Before the restart, the old copy is still in use.
    let refused = remove_old(&setup.config(), &setup.data()).unwrap_err();
    assert!(
        refused.to_string().contains("uses this folder now"),
        "{refused}"
    );
    assert!(setup.data().exists());
    let removed = remove_old(&setup.config(), &to).unwrap();
    assert_eq!(removed, setup.data());
    assert!(!setup.data().exists());
    assert_eq!(
        StorageLocation::load(&setup.config()).unwrap().previous,
        None
    );
    assert!(remove_old(&setup.config(), &to).is_err(), "nothing left");
}

#[test]
fn an_old_copy_another_process_uses_or_without_data_is_kept() {
    let setup = Setup::new();
    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    let held = hermod_store::Store::open(&setup.data()).unwrap();
    let refused = remove_old(&setup.config(), &to).unwrap_err();
    assert!(
        refused.to_string().contains("another Hermod process"),
        "{refused}"
    );
    drop(held);
    fs::remove_file(setup.data().join("index.sqlite")).unwrap();
    let refused = remove_old(&setup.config(), &to).unwrap_err();
    assert!(refused.to_string().contains("no Hermod data"), "{refused}");
    assert!(setup.data().exists());
}

/// A file another program keeps open (Windows' indexer, a virus scanner) stops the removal
/// of the old copy; what is left still counts as Hermod data and goes on the next try.
#[cfg(windows)]
#[test]
fn a_removal_that_a_held_file_stops_can_be_tried_again() {
    use std::os::windows::fs::OpenOptionsExt;
    let setup = Setup::new();
    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    // No sharing at all: not even a removal may happen while it is open.
    let held = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(setup.data().join("reminders-fired.json"))
        .unwrap();
    assert!(remove_old(&setup.config(), &to).is_err());
    assert!(setup.data().join("index.sqlite").exists(), "removed last");
    drop(held);
    assert_eq!(remove_old(&setup.config(), &to).unwrap(), setup.data());
    assert!(!setup.data().exists());
}

/// A removal that broke off with only the lock file left is finished on the next try.
#[test]
fn an_old_copy_with_only_its_lock_file_left_is_removed() {
    let setup = Setup::new();
    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    for name in names(&setup.data()).unwrap() {
        if name != LOCK_FILE {
            remove_path(&setup.data().join(name)).unwrap();
        }
    }
    assert_eq!(remove_old(&setup.config(), &to).unwrap(), setup.data());
    assert!(!setup.data().exists());
}

/// Moved D → B, worked in B, then back to D where the stale old copy is: using D as it is
/// must never offer B (the newer data) for removal; replacing D copies B there instead.
#[test]
fn going_back_to_a_stale_old_copy_never_offers_the_newer_data_for_removal() {
    let setup = Setup::new();
    let default = setup.data();
    let moved = setup.path("moved");
    let to_b = MoveRequest {
        from: &default,
        to: &moved,
        config_file: &setup.config,
        default_data_dir: &default,
    };
    move_data_dir(&to_b, false, &mut no_progress()).unwrap();
    // After the restart: new mail in B only.
    let store = hermod_store::Store::open(&moved).unwrap();
    store
        .upsert_account(&AccountId::new("new").unwrap())
        .unwrap();
    drop(store);
    let back = MoveRequest {
        from: &moved,
        to: &default,
        config_file: &setup.config,
        default_data_dir: &default,
    };
    assert!(inspect_target(&moved, &default).unwrap().existing);
    use_existing(&back).unwrap();
    let location = StorageLocation::load(&setup.config()).unwrap();
    assert_eq!(location.data_dir, None);
    assert_eq!(location.previous, None, "B is not an old copy");
    assert!(remove_old(&setup.config(), &default).is_err());
    assert_eq!(accounts_in(&moved), ["new", "work"]);

    // Replacing D instead: D gets B's data, and B is the old copy then.
    StorageLocation {
        data_dir: Some(moved.clone()),
        previous: Some(default.clone()),
    }
    .save(&setup.config())
    .unwrap();
    move_data_dir(&back, true, &mut no_progress()).unwrap();
    assert_eq!(accounts_in(&default), ["new", "work"]);
    let location = StorageLocation::load(&setup.config()).unwrap();
    assert_eq!(location.data_dir, None);
    assert_eq!(location.previous.as_deref(), Some(moved.as_path()));
    remove_old(&setup.config(), &default).unwrap();
    assert!(!moved.exists());
    assert_eq!(accounts_in(&default), ["new", "work"]);
}

#[test]
fn replacing_keeps_files_hermod_did_not_write() {
    let setup = Setup::new();
    let synced = setup.path("synced");
    drop(hermod_store::Store::open(&synced).unwrap());
    fs::write(synced.join("taxes.pdf"), "mine").unwrap();
    let default = setup.path("default");
    let request = setup.request(&synced, &default);
    let refused = move_data_dir(&request, true, &mut no_progress()).unwrap_err();
    assert!(refused.to_string().contains("taxes.pdf"), "{refused}");
    assert_eq!(
        fs::read_to_string(synced.join("taxes.pdf")).unwrap(),
        "mine"
    );
    assert!(synced.join("index.sqlite").exists(), "nothing removed");
    assert!(!synced.join(UNFINISHED).exists());
}

#[test]
fn a_broken_copy_is_cleared_but_files_added_since_are_kept() {
    let setup = Setup::new();
    let to = setup.path("moved");
    let default = setup.path("default");
    let mut stop = |_: u64, _: u64| Err(refusal(Path::new("disk"), "unplugged"));
    assert!(move_data_dir(&setup.request(&to, &default), false, &mut stop).is_err());
    fs::write(to.join("notes.txt"), "mine").unwrap();
    let refused =
        move_data_dir(&setup.request(&to, &default), false, &mut no_progress()).unwrap_err();
    assert!(refused.to_string().contains("notes.txt"), "{refused}");
    assert!(to.join("notes.txt").exists());
    fs::remove_file(to.join("notes.txt")).unwrap();
    move_data_dir(&setup.request(&to, &default), false, &mut no_progress()).unwrap();
    assert_eq!(accounts_in(&to), ["work"]);
}

#[cfg(unix)]
#[test]
fn only_the_data_folder_is_private_not_the_folders_made_above_it() {
    use std::os::unix::fs::PermissionsExt;
    let setup = Setup::new();
    let to = setup.path("new/place/Hermod");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
    fs::create_dir(setup.path("plain")).unwrap();
    assert_eq!(mode(&setup.path("new/place")), mode(&setup.path("plain")));
    assert_eq!(mode(&to), 0o700);
}

#[test]
fn a_panic_on_the_held_store_does_not_wedge_it() {
    let setup = Setup::new();
    let engine = Engine::open(
        &setup.data(),
        Vec::new(),
        FakeConnector(FakeServer::new(PLAIN)),
        EngineSettings::default(),
    )
    .unwrap();
    let panicked = engine.while_frozen(|_| -> () { panic!("broken move") });
    assert!(panicked.is_err());
    assert_eq!(
        engine.while_frozen(|_| 7).unwrap(),
        7,
        "the store still works"
    );
}

#[tokio::test]
async fn while_relocating_no_account_starts() {
    let setup = Setup::new();
    let engine = imap_engine(&setup);
    let work = AccountId::new("work").unwrap();
    engine.begin_relocation();
    assert!(engine.is_relocating());
    assert!(matches!(engine.watch(&work).await, Err(Error::Relocating)));
    engine.end_relocation();
    assert!(engine.watch(&work).await.is_ok());
    engine.shutdown().await;
}

/// A draft of a server account saved as the move starts is saved: its upload waits for the
/// restart.
#[tokio::test]
async fn a_server_draft_saved_while_relocating_is_saved() {
    let setup = Setup::new();
    let engine = imap_engine(&setup);
    let work = AccountId::new("work").unwrap();
    engine.begin_relocation();
    let draft = hermod_mime::Draft {
        subject: "Before the move".to_owned(),
        body_markdown: "Hello".to_owned(),
        ..hermod_mime::Draft::default()
    };
    let id = engine
        .save_draft(&work, None, draft, crate::SendOptions::default())
        .await
        .unwrap();
    assert_eq!(
        engine.draft(id).await.unwrap().draft.subject,
        "Before the move"
    );
    engine.end_relocation();
    engine.shutdown().await;
}

/// An engine on the setup's data with one IMAP account, `work`, that can send.
fn imap_engine(setup: &Setup) -> Engine<FakeConnector> {
    let account = crate::config::AccountConfig {
        id: AccountId::new("work").unwrap(),
        incoming: crate::config::Incoming::Imap(crate::config::ImapServer {
            host: "imap.example.org".to_owned(),
            port: 993,
            security: crate::config::ConnectionSecurity::Tls,
            username: "me".to_owned(),
        }),
        openpgp: crate::config::OpenPgpSettings::default(),
        smime: crate::config::SmimeSettings::default(),
        authentication: crate::config::AuthenticationSettings::default(),
        invitation_calendar: None,
        smtp: None,
        sender: Some(crate::config::Sender {
            name: None,
            email: "me@example.org".to_owned(),
        }),
    };
    Engine::open(
        &setup.data(),
        vec![account],
        FakeConnector(FakeServer::new(PLAIN)),
        EngineSettings::default(),
    )
    .unwrap()
}

/// Another Hermod (the CLI on that folder) keeps its store: replacing or using it is refused
/// and nothing there is removed.
#[test]
fn a_hermod_folder_another_process_uses_is_neither_replaced_nor_taken() {
    let setup = Setup::new();
    let busy = setup.path("busy");
    // Closed once, so its header is on disk; then held as the other process would.
    drop(hermod_store::Store::open(&busy).unwrap());
    let held = hermod_store::Store::open(&busy).unwrap();
    let default = setup.path("default");
    let request = setup.request(&busy, &default);
    let replaced = move_data_dir(&request, true, &mut no_progress()).unwrap_err();
    assert!(
        replaced.to_string().contains("another Hermod process"),
        "{replaced}"
    );
    let taken = use_existing(&request).unwrap_err();
    assert!(
        taken.to_string().contains("another Hermod process"),
        "{taken}"
    );
    assert!(busy.join("index.sqlite").exists());
    assert!(!busy.join(UNFINISHED).exists());
    assert!(!StorageLocation::file(&setup.config()).exists());
    drop(held);
}

#[test]
fn a_mark_names_only_plain_names_in_its_folder() {
    let setup = Setup::new();
    let mark = setup.path("mark");
    fs::write(
        &mark,
        "blobs\n..\n.\n../outside\nsub/dir\nC:\\\\x\n\nindex.sqlite\n",
    )
    .unwrap();
    assert_eq!(marked(&mark).unwrap(), ["blobs", "index.sqlite"]);
}

#[test]
fn a_hermod_folder_tells_when_its_data_last_changed() {
    let setup = Setup::new();
    let synced = setup.path("synced");
    drop(hermod_store::Store::open(&synced).unwrap());
    let target = inspect_target(&setup.data(), &synced).unwrap();
    assert!(target.target_modified.is_some());
    assert!(target.current_modified.is_some());
    let empty = inspect_target(&setup.data(), &setup.path("empty")).unwrap();
    assert_eq!(empty.target_modified, None);
}

/// Setting the pause waits for a write under way, and no write runs while it is set.
#[test]
fn the_pause_waits_for_a_write_under_way() {
    let pause = Pause::default();
    let (started, wait_started) = std::sync::mpsc::channel();
    let writer = {
        let pause = pause.clone();
        std::thread::spawn(move || {
            pause.unless_paused(|| {
                started.send(()).unwrap();
                std::thread::sleep(std::time::Duration::from_millis(200));
                "written"
            })
        })
    };
    wait_started.recv().unwrap();
    let before = std::time::Instant::now();
    pause.set(true);
    assert!(
        before.elapsed() >= std::time::Duration::from_millis(100),
        "waited"
    );
    assert_eq!(writer.join().unwrap(), Some("written"));
    assert_eq!(pause.unless_paused(|| "late"), None);
}

/// While the copy runs, the target is locked: no other Hermod starts a store there.
#[test]
fn no_other_hermod_opens_the_target_while_it_is_copied() {
    let setup = Setup::new();
    let to = setup.path("moved");
    let default = setup.path("default");
    let mut tried = None;
    let mut open_meanwhile = |_: u64, _: u64| {
        if tried.is_none() {
            tried = Some(hermod_store::Store::open(&to).map(drop));
        }
        Ok(())
    };
    move_data_dir(&setup.request(&to, &default), false, &mut open_meanwhile).unwrap();
    assert!(
        matches!(tried, Some(Err(hermod_store::Error::InUse(_)))),
        "{tried:?}"
    );
    // Free once the location file names it.
    drop(hermod_store::Store::open(&to).unwrap());
}

/// A half copy another process holds is not cleared.
#[test]
fn a_broken_copy_another_process_holds_is_left_alone() {
    let setup = Setup::new();
    let to = setup.path("moved");
    let default = setup.path("default");
    let mut stop = |_: u64, _: u64| Err(refusal(Path::new("disk"), "unplugged"));
    assert!(move_data_dir(&setup.request(&to, &default), false, &mut stop).is_err());
    let before = names(&to).unwrap();
    let held = hermod_store::DataDirLock::take(&to).unwrap();
    let refused =
        move_data_dir(&setup.request(&to, &default), false, &mut no_progress()).unwrap_err();
    assert!(
        refused.to_string().contains("another Hermod process"),
        "{refused}"
    );
    assert_eq!(names(&to).unwrap(), before);
    drop(held);
}

/// Writes the settings files that share the platform's folder with the data on Windows and
/// macOS (the accounts file, the updater's state) and a file Hermod does not know.
fn write_settings(folder: &Path, tag: &str) {
    fs::write(folder.join("accounts.toml"), format!("# {tag}")).unwrap();
    fs::write(folder.join("updater.json"), format!("{{\"{tag}\":1}}")).unwrap();
    fs::create_dir_all(folder.join("updates")).unwrap();
    fs::write(folder.join("updates/x"), tag).unwrap();
    fs::write(folder.join("notes.txt"), tag).unwrap();
}

fn assert_settings(folder: &Path, tag: &str) {
    assert_eq!(
        fs::read_to_string(folder.join("accounts.toml")).unwrap(),
        format!("# {tag}")
    );
    assert_eq!(
        fs::read_to_string(folder.join("updater.json")).unwrap(),
        format!("{{\"{tag}\":1}}")
    );
    assert_eq!(fs::read_to_string(folder.join("updates/x")).unwrap(), tag);
    assert_eq!(fs::read_to_string(folder.join("notes.txt")).unwrap(), tag);
}

#[test]
fn hermod_data_and_settings_files_never_overlap() {
    for name in SETTINGS_NAMES {
        assert!(!HERMOD_NAMES.contains(&name), "{name}");
    }
    for name in NOT_COPIED {
        assert!(HERMOD_NAMES.contains(&name), "{name}");
    }
}

/// Windows and macOS: the accounts file, the location file and the updater's state live in
/// the platform's data folder (the setup's data directory here). Moves the data away from it
/// and checks that only the mail data was copied; returns the accounts file and the new folder.
fn move_away_from_shared_folder(setup: &Setup) -> (PathBuf, PathBuf) {
    let default = setup.data();
    let config = default.join("accounts.toml");
    write_settings(&default, "settings");
    let moved = setup.path("moved");
    let away = MoveRequest {
        from: &default,
        to: &moved,
        config_file: &config,
        default_data_dir: &default,
    };
    move_data_dir(&away, false, &mut no_progress()).unwrap();
    assert_eq!(accounts_in(&moved), ["work"]);
    assert!(moved.join(BLOB).is_file());
    assert!(moved.join("reminders-fired.json").is_file());
    let copied: Vec<_> = [
        "accounts.toml",
        LOCATION_FILE,
        "updater.json",
        "updates",
        "notes.txt",
    ]
    .into_iter()
    .filter(|name| moved.join(name).exists())
    .collect();
    assert!(copied.is_empty(), "{copied:?} copied");
    assert!(default.join(LOCATION_FILE).is_file());
    (config, moved)
}

/// Removing the old copy in the shared folder deletes only the mail data and keeps the folder.
#[test]
fn with_settings_and_data_in_one_folder_only_the_mail_data_goes() {
    let setup = Setup::new();
    let (config, moved) = move_away_from_shared_folder(&setup);
    let default = setup.data();
    assert_eq!(remove_old(&config, &moved).unwrap(), default);
    assert_settings(&default, "settings");
    let location = StorageLocation::load(&config).unwrap();
    assert_eq!(location.data_dir.as_deref(), Some(moved.as_path()));
    assert_eq!(location.previous, None);
    let kept: Vec<_> = HERMOD_NAMES
        .into_iter()
        .filter(|name| default.join(name).exists())
        .collect();
    assert!(kept.is_empty(), "{kept:?} kept");
}

/// Back to the shared folder once it holds only the settings: they stay, and the folder moved
/// away from, which had only mail data, goes whole.
#[test]
fn with_settings_and_data_in_one_folder_the_data_moves_back() {
    let setup = Setup::new();
    let (config, moved) = move_away_from_shared_folder(&setup);
    let default = setup.data();
    remove_old(&config, &moved).unwrap();
    // A file Hermod does not know still stops a move there.
    assert!(inspect_target(&moved, &default).is_err());
    fs::remove_file(default.join("notes.txt")).unwrap();
    let back = MoveRequest {
        from: &moved,
        to: &default,
        config_file: &config,
        default_data_dir: &default,
    };
    assert!(!inspect_target(&moved, &default).unwrap().existing);
    move_data_dir(&back, false, &mut no_progress()).unwrap();
    fs::write(default.join("notes.txt"), "settings").unwrap();
    assert_eq!(accounts_in(&default), ["work"]);
    assert_settings(&default, "settings");
    let location = StorageLocation::load(&config).unwrap();
    assert_eq!(location.data_dir, None);
    assert_eq!(location.previous.as_deref(), Some(moved.as_path()));
    remove_old(&config, &default).unwrap();
    assert!(!moved.exists());
    assert_settings(&default, "settings");
}

/// A removal that broke off in the shared folder (only the lock file and the settings left)
/// is finished on the next try, and the settings stay.
#[test]
fn a_broken_off_removal_beside_the_settings_is_finished() {
    let setup = Setup::new();
    let (config, moved) = move_away_from_shared_folder(&setup);
    let default = setup.data();
    for name in HERMOD_NAMES {
        if name != LOCK_FILE && default.join(name).exists() {
            remove_path(&default.join(name)).unwrap();
        }
    }
    fs::write(default.join(LOCK_FILE), "").unwrap();
    assert_eq!(remove_old(&config, &moved).unwrap(), default);
    assert!(!default.join(LOCK_FILE).exists());
    assert_settings(&default, "settings");
}

/// The accounts file by another name (`HERMOD_CONFIG`) is never removed either.
#[test]
fn the_accounts_file_in_use_is_kept_whatever_its_name() {
    let setup = Setup::new();
    let config = setup.data().join("reminders-fired.json");
    assert!(!removable(OsStr::new("reminders-fired.json"), &config));
    assert!(!removable(OsStr::new(LOCATION_FILE), &config));
    assert!(removable(OsStr::new("blobs"), &config));
}

/// Replacing Hermod data in a folder that holds settings files (the platform's folder on
/// Windows and macOS) replaces only the mail data.
#[test]
fn replacing_keeps_the_settings_files_in_the_target() {
    let setup = Setup::new();
    write_settings(&setup.data(), "source");
    let target = setup.path("target");
    let store = hermod_store::Store::open(&target).unwrap();
    store
        .upsert_account(&AccountId::new("stale").unwrap())
        .unwrap();
    drop(store);
    write_settings(&target, "target");
    let config = target.join("accounts.toml");
    StorageLocation {
        data_dir: Some(setup.data()),
        previous: None,
    }
    .save(&config)
    .unwrap();
    let request = MoveRequest {
        from: &setup.data,
        to: &target,
        config_file: &config,
        default_data_dir: &target,
    };
    let refused = move_data_dir(&request, true, &mut no_progress()).unwrap_err();
    assert!(refused.to_string().contains("notes.txt"), "{refused}");
    assert_eq!(accounts_in(&target), ["stale"], "nothing replaced");
    // A file Hermod does not know stops it: away while replacing, back for the check below.
    fs::remove_file(target.join("notes.txt")).unwrap();
    move_data_dir(&request, true, &mut no_progress()).unwrap();
    fs::write(target.join("notes.txt"), "target").unwrap();
    assert_eq!(accounts_in(&target), ["work"]);
    assert_settings(&target, "target");
    let location = StorageLocation::load(&config).unwrap();
    assert_eq!(location.data_dir, None);
    assert_eq!(location.previous, Some(setup.data()));
}

/// A mark an older Hermod wrote may name the settings files it copied; clearing that half
/// copy keeps them.
#[test]
fn a_broken_copy_by_an_older_hermod_keeps_the_settings_files() {
    let setup = Setup::new();
    let target = setup.path("target");
    fs::create_dir_all(&target).unwrap();
    fs::write(
        target.join(UNFINISHED),
        "accounts.toml\nstorage.toml\nupdater.json\nupdates\nindex.sqlite\nold.bin",
    )
    .unwrap();
    fs::write(target.join("old.bin"), "half").unwrap();
    write_settings(&target, "target");
    let config = target.join("accounts.toml");
    let request = MoveRequest {
        from: &setup.data,
        to: &target,
        config_file: &config,
        default_data_dir: &target,
    };
    let refused = move_data_dir(&request, false, &mut no_progress()).unwrap_err();
    assert!(refused.to_string().contains("notes.txt"), "{refused}");
    fs::remove_file(target.join("notes.txt")).unwrap();
    move_data_dir(&request, false, &mut no_progress()).unwrap();
    fs::write(target.join("notes.txt"), "target").unwrap();
    assert!(!target.join("old.bin").exists());
    assert_eq!(accounts_in(&target), ["work"]);
    assert_settings(&target, "target");
}

/// A save of the updater or of Hermod's settings that broke off leaves a temporary file; the
/// platform's folder still takes the data.
#[test]
fn temporary_settings_files_do_not_stop_a_move_into_the_folder() {
    let setup = Setup::new();
    let target = setup.path("platform");
    fs::create_dir_all(&target).unwrap();
    fs::write(target.join("accounts.toml"), "# settings").unwrap();
    fs::write(target.join(".updater.json.tmp"), "{").unwrap();
    fs::write(target.join(".tmpAbC123"), "half").unwrap();
    let config = target.join("accounts.toml");
    let request = MoveRequest {
        from: &setup.data,
        to: &target,
        config_file: &config,
        default_data_dir: &target,
    };
    assert!(!inspect_target(&setup.data(), &target).unwrap().existing);
    move_data_dir(&request, false, &mut no_progress()).unwrap();
    assert_eq!(accounts_in(&target), ["work"]);
    assert!(target.join(".updater.json.tmp").exists());
    assert!(target.join(".tmpAbC123").exists());
}

/// A move by an older Hermod copied the settings files along. Removing such an old copy,
/// which is neither the accounts file's folder nor the platform's, removes those stale
/// copies too, so the folder goes; a file of the user's keeps it and is named.
#[test]
fn stale_settings_copies_in_an_old_copy_elsewhere_go_with_it() {
    for with_own_file in [false, true] {
        let setup = Setup::new();
        let to = setup.path("moved");
        move_data_dir(
            &setup.request(&to, &setup.path("default")),
            false,
            &mut no_progress(),
        )
        .unwrap();
        write_settings(&setup.data(), "stale");
        // The settings in use are unchanged since that move.
        fs::write(setup.config(), "# stale").unwrap();
        fs::copy(
            StorageLocation::file(&setup.config()),
            setup.data().join(LOCATION_FILE),
        )
        .unwrap();
        fs::write(setup.data().join(".updater.json.tmp"), "{").unwrap();
        fs::write(setup.data().join(".tmpQ7x9Zk"), "half").unwrap();
        if !with_own_file {
            fs::remove_file(setup.data().join("notes.txt")).unwrap();
        }
        let removed = remove_previous(&setup.config(), &to, &setup.path("default")).unwrap();
        assert!(removed.data_removed);
        if with_own_file {
            assert_eq!(removed.kept_for.as_deref(), Some("notes.txt"));
            let left = names(&setup.data()).unwrap();
            assert_eq!(left, [OsString::from("notes.txt")]);
        } else {
            assert_eq!(removed.kept_for, None);
            assert!(!setup.data().exists());
        }
    }
}

/// Writes a location file into `folder` that names `data_dir`.
fn stale_location(folder: &Path, data_dir: &Path) {
    let text = toml::to_string(&StorageLocation {
        data_dir: Some(data_dir.to_owned()),
        previous: None,
    })
    .unwrap();
    fs::write(folder.join(LOCATION_FILE), text).unwrap();
}

/// The old copy's folder also holds the settings of another setup (a portable one started
/// with `HERMOD_CONFIG` there, whose data is that folder too): an accounts file unlike the
/// one in use and a location file naming that folder stay, and the folder stays for them.
#[test]
fn the_settings_of_another_setup_in_an_old_copy_stay() {
    let setup = Setup::new();
    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    fs::write(setup.config(), "# in use").unwrap();
    fs::write(setup.data().join("accounts.toml"), "# portable").unwrap();
    stale_location(&setup.data(), &setup.data());
    fs::write(setup.data().join("updater.json"), "{}").unwrap();
    let removed = remove_previous(&setup.config(), &to, &setup.path("default")).unwrap();
    assert!(removed.data_removed);
    assert!(removed.kept_for.is_some());
    let mut left = names(&setup.data()).unwrap();
    left.sort();
    assert_eq!(
        left,
        [
            OsString::from("accounts.toml"),
            OsString::from(LOCATION_FILE)
        ]
    );
    assert_eq!(
        fs::read_to_string(setup.data().join("accounts.toml")).unwrap(),
        "# portable"
    );
    assert_eq!(
        StorageLocation::load(&setup.data().join("accounts.toml"))
            .unwrap()
            .data_dir,
        Some(setup.data())
    );
}

/// Another setup (`HERMOD_CONFIG` in the old copy's folder) keeps its data elsewhere: its
/// location file, which names that other folder, stays and keeps the folder.
#[test]
fn another_setups_location_file_naming_another_folder_stays() {
    let setup = Setup::new();
    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    stale_location(&setup.data(), &setup.path("elsewhere"));
    let removed = remove_previous(&setup.config(), &to, &setup.path("default")).unwrap();
    assert_eq!(removed.kept_for.as_deref(), Some(LOCATION_FILE));
    assert_eq!(
        StorageLocation::load(&setup.data().join("accounts.toml"))
            .unwrap()
            .data_dir,
        Some(setup.path("elsewhere"))
    );
}

/// A folder of the user's named like a temporary file is no temporary file: it makes a folder
/// count as taken, and an old copy keeps it (and the folder) and names it.
#[test]
fn a_tmp_folder_of_the_users_is_not_taken_for_a_temporary_file() {
    let setup = Setup::new();
    let target = setup.path("target");
    fs::create_dir_all(target.join(".tmp")).unwrap();
    assert!(inspect_target(&setup.data(), &target).is_err());

    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    fs::create_dir_all(setup.data().join(".tmp")).unwrap();
    fs::write(setup.data().join(".tmp/mine.txt"), "mine").unwrap();
    fs::create_dir_all(setup.data().join(".tmpAbCdEf")).unwrap();
    let removed = remove_previous(&setup.config(), &to, &setup.path("default")).unwrap();
    assert!(removed.kept_for.is_some());
    assert_eq!(
        fs::read_to_string(setup.data().join(".tmp/mine.txt")).unwrap(),
        "mine"
    );
    assert!(setup.data().join(".tmpAbCdEf").is_dir());
}

/// A removal that broke off with only the lock file left removes no more mail data.
#[test]
fn only_a_lock_file_left_is_no_data_removed() {
    let setup = Setup::new();
    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    for name in names(&setup.data()).unwrap() {
        remove_path(&setup.data().join(name)).unwrap();
    }
    fs::write(setup.data().join(LOCK_FILE), "").unwrap();
    let removed = remove_previous(&setup.config(), &to, &setup.path("default")).unwrap();
    assert!(!removed.data_removed);
    assert_eq!(removed.kept_for, None);
    assert!(!setup.data().exists());
}

/// Linux: the updater keeps its state in the platform's data folder, apart from the accounts
/// file. Removing that folder as the old copy keeps the state; the folder stays, silently.
#[test]
fn the_updater_state_in_the_platform_data_folder_stays() {
    let setup = Setup::new();
    let default = setup.data();
    fs::write(default.join("updater.json"), "{}").unwrap();
    fs::create_dir_all(default.join("updates")).unwrap();
    fs::write(default.join("updates/x"), "release").unwrap();
    let to = setup.path("moved");
    move_data_dir(&setup.request(&to, &default), false, &mut no_progress()).unwrap();
    assert!(!to.join("updater.json").exists());
    let removed = remove_previous(&setup.config(), &to, &default).unwrap();
    assert!(removed.data_removed);
    assert_eq!(removed.kept_for, None);
    assert_eq!(
        fs::read_to_string(default.join("updater.json")).unwrap(),
        "{}"
    );
    assert_eq!(
        fs::read_to_string(default.join("updates/x")).unwrap(),
        "release"
    );
    assert!(!default.join("index.sqlite").exists());
}

/// Linux: the web view keeps its data in the platform's data folder. Removing the old copy
/// there leaves it alone and does not name it; elsewhere a folder of that name is the user's.
#[test]
fn the_web_views_data_in_the_platform_data_folder_stays_silently() {
    for in_platform_folder in [true, false] {
        let setup = Setup::new();
        let default = if in_platform_folder {
            setup.data()
        } else {
            setup.path("default")
        };
        fs::create_dir_all(setup.data().join("CacheStorage")).unwrap();
        fs::write(setup.data().join("CacheStorage/salt"), "salt").unwrap();
        let to = setup.path("moved");
        move_data_dir(&setup.request(&to, &default), false, &mut no_progress()).unwrap();
        let removed = remove_previous(&setup.config(), &to, &default).unwrap();
        assert!(removed.data_removed);
        assert_eq!(
            removed.kept_for.as_deref(),
            (!in_platform_folder).then_some("CacheStorage")
        );
        assert_eq!(
            fs::read_to_string(setup.data().join("CacheStorage/salt")).unwrap(),
            "salt"
        );
    }
}

/// In the accounts file's folder the settings stay silently; another file is named.
#[test]
fn the_shared_folder_is_kept_and_another_file_there_named() {
    let setup = Setup::new();
    let (config, moved) = move_away_from_shared_folder(&setup);
    let removed = remove_previous(&config, &moved, &setup.path("elsewhere")).unwrap();
    assert!(removed.data_removed);
    assert_eq!(removed.kept_for.as_deref(), Some("notes.txt"));
    assert_settings(&setup.data(), "settings");
}

/// An old copy with no Hermod data left, only files of others, is forgotten; the folder and
/// its files stay, and the result names one of them.
#[test]
fn an_old_copy_with_only_files_of_others_is_forgotten_and_kept() {
    let setup = Setup::new();
    let to = setup.path("moved");
    move_data_dir(
        &setup.request(&to, &setup.path("default")),
        false,
        &mut no_progress(),
    )
    .unwrap();
    for name in names(&setup.data()).unwrap() {
        remove_path(&setup.data().join(name)).unwrap();
    }
    fs::write(setup.data().join("taxes.pdf"), "mine").unwrap();
    let removed = remove_previous(&setup.config(), &to, &setup.path("default")).unwrap();
    assert!(!removed.data_removed);
    assert_eq!(removed.kept_for.as_deref(), Some("taxes.pdf"));
    assert_eq!(names(&setup.data()).unwrap(), [OsString::from("taxes.pdf")]);
    assert_eq!(
        StorageLocation::load(&setup.config()).unwrap().previous,
        None
    );
}
