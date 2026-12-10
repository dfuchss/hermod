//! Fills the running test servers through their own protocols: IMAP APPEND for mail as other
//! clients left it, SMTP submission (Postfix delivers it) and DAV PUT for contacts and events.

use crate::Result;
use crate::calendar;
use crate::mails::{self, FILLER_WORD};
use crate::pgp::Keys;
use crate::say;
use crate::settings::{Settings, address};
use hermod_imap::{Credentials, ImapSession, Security, ServerAddress, TlsImapSession};
use hermod_smtp::{SmtpCredentials, SmtpServer};
use std::path::Path;

/// How many filler messages go to Alice's Bulk mailbox (over 1000 search hits).
const FILLERS: usize = 1500;

pub(crate) async fn run(settings: &Settings) -> Result<()> {
    std::fs::create_dir_all(&settings.state)?;
    say("making the test keys (throwaway GnuPG home)");
    let keys = Keys::generate()?;
    write_private(
        &settings.state.join("alice-secret.asc"),
        &keys.alice_secret(),
    )?;
    std::fs::write(settings.state.join("bob-public.asc"), keys.bob_public())?;
    say("alice: mailboxes and mail (IMAP APPEND)");
    seed_alice(settings, &keys).await?;
    say(&format!(
        "alice: {FILLERS} filler messages in Bulk (search for \"{FILLER_WORD}\")"
    ));
    seed_bulk(settings).await?;
    say("mail through Postfix (SMTP submission): to alice, bob and carol (POP3)");
    submit_all(settings).await?;
    say("contacts and calendars on Nextcloud, a calendar on Radicale (DAV PUT)");
    calendar::seed_nextcloud(settings)?;
    calendar::seed_radicale(settings)?;
    Ok(())
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    std::fs::write(path, bytes)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

async fn login(settings: &Settings, user: &str, password: &str) -> Result<TlsImapSession> {
    let server = ServerAddress {
        host: "127.0.0.1".to_owned(),
        port: settings.imap_port,
        security: Security::InsecurePlainLoopback,
    };
    let credentials = Credentials {
        username: address(user),
        password: password.to_owned(),
    };
    Ok(hermod_imap::connect(&server, &credentials).await?)
}

async fn append(
    session: &mut TlsImapSession,
    mailbox: &str,
    flags: &[&str],
    raw: &str,
) -> Result<()> {
    let flags: Vec<String> = flags.iter().map(ToString::to_string).collect();
    session.append(mailbox, &flags, raw.as_bytes()).await?;
    Ok(())
}

/// A message for a mailbox, with its flags.
type Seeded = (&'static str, &'static [&'static str], Vec<u8>);

async fn seed_alice(settings: &Settings, keys: &Keys) -> Result<()> {
    let mut session = login(settings, "alice", &settings.alice).await?;
    for mailbox in ["Archive", "Bulk"] {
        // Already there after an interrupted seed: fine.
        let _ = session.create_mailbox(mailbox).await;
    }
    for (mailbox, flags, raw) in alice_mails(keys)? {
        let flags: Vec<String> = flags.iter().map(ToString::to_string).collect();
        session.append(mailbox, &flags, &raw).await?;
    }
    session.logout().await?;
    Ok(())
}

/// Everything Alice has before the app first syncs.
fn alice_mails(keys: &Keys) -> Result<Vec<Seeded>> {
    let to = "Alice Example <alice@example.test>";
    let mut everyday = mails::everyday(to);
    let archived = everyday.split_off(35);
    let mut inbox = mails::thread(to);
    inbox.extend([
        mails::report(to),
        mails::odd_attachments(to),
        mails::newsletter(to),
        mails::long_body(to),
        mails::autocrypt(to, &keys.frank_autocrypt()),
    ]);
    inbox.extend(mails::invitations()?);
    inbox.extend(protected(keys));
    let mut seeded: Vec<Seeded> = Vec::new();
    seeded.extend(
        archived
            .into_iter()
            .map(|(raw, flags)| ("Archive", flags, raw.into_bytes())),
    );
    seeded.extend(
        everyday
            .into_iter()
            .map(|(raw, flags)| ("INBOX", flags, raw.into_bytes())),
    );
    seeded.extend(
        inbox
            .into_iter()
            .map(|raw| ("INBOX", &[][..], raw.into_bytes())),
    );
    seeded.extend(
        mails::smime()
            .into_iter()
            .map(|raw| ("INBOX", &[][..], raw.to_vec())),
    );
    let drafts: &'static [&'static str] = &["\\Draft", "\\Seen"];
    seeded.extend(
        mails::other_clients_drafts()
            .into_iter()
            .chain([sealed_draft(keys)])
            .map(|raw| ("Drafts", drafts, raw.into_bytes())),
    );
    seeded.extend(
        mails::sent()
            .into_iter()
            .map(|raw| ("Sent", &["\\Seen"][..], raw.into_bytes())),
    );
    seeded.push(("Junk", &[], mails::spam(to).into_bytes()));
    Ok(seeded)
}

/// Bob's PGP-signed and PGP-encrypted (and signed) messages to Alice.
/// Thunderbird's encrypted draft: only the body is encrypted (to Alice herself).
fn sealed_draft(keys: &Keys) -> String {
    let body = "Content-Type: text/plain; charset=utf-8\r\n\r\n\
                The secret plan, still unfinished.\r\n";
    format!(
        "{}{}",
        mails::sealed_draft_head(),
        keys.sealed_for_alice(body)
    )
}

fn protected(keys: &Keys) -> Vec<String> {
    let signed = "Content-Type: text/plain; charset=utf-8\r\n\r\n\
                  Hi Alice,\r\n\r\nthis message is signed with my OpenPGP key.\r\n\r\nBob\r\n";
    let secret = "Content-Type: text/plain; charset=utf-8\r\n\r\n\
                  Hi Alice,\r\n\r\nonly you can read this: the meeting room code is 4711.\r\n\r\nBob\r\n";
    vec![
        mails::from_bob("Signed with OpenPGP", 20, &keys.signed_by_bob(signed)),
        mails::from_bob(
            "Encrypted with OpenPGP",
            15,
            &keys.encrypted_for_alice(secret),
        ),
    ]
}

async fn seed_bulk(settings: &Settings) -> Result<()> {
    let mut session = login(settings, "alice", &settings.alice).await?;
    let to = "Alice Example <alice@example.test>";
    for number in 1..=FILLERS {
        append(
            &mut session,
            "Bulk",
            &["\\Seen"],
            &mails::filler(to, number),
        )
        .await?;
    }
    session.logout().await?;
    Ok(())
}

/// Sends `raw` as `user` (Bob or Alice) through Postfix to `to` (an address).
pub(crate) async fn submit(settings: &Settings, user: &str, to: &str, raw: &str) -> Result<()> {
    let password = if user == "alice" {
        &settings.alice
    } else {
        &settings.bob
    };
    let server = SmtpServer {
        host: "127.0.0.1".to_owned(),
        port: settings.submission_port,
        security: hermod_smtp::Security::InsecurePlainLoopback,
    };
    let credentials = SmtpCredentials {
        username: address(user),
        password: password.clone(),
    };
    hermod_smtp::send(
        &server,
        &credentials,
        &address(user),
        &[to.to_owned()],
        raw.as_bytes(),
    )
    .await?;
    Ok(())
}

async fn submit_all(settings: &Settings) -> Result<()> {
    let bob = "Bob Example <bob@example.test>";
    let alice = "Alice Example <alice@example.test>";
    let carol = "Carol Pop <carol@example.test>";
    let to_alice = mails::submitted(bob, alice, "Sent through Postfix (DKIM-signed)");
    submit(settings, "bob", &address("alice"), &to_alice).await?;
    let to_bob = mails::submitted(alice, bob, "Hello Bob, from Alice");
    submit(settings, "alice", &address("bob"), &to_bob).await?;
    for number in 1..=4 {
        let subject = format!("POP3 message {number} for Carol");
        submit(
            settings,
            "bob",
            &address("carol"),
            &mails::submitted(bob, carol, &subject),
        )
        .await?;
    }
    Ok(())
}
