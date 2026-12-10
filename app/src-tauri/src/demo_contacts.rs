//! The demo's contacts account: a fake CardDAV server on 127.0.0.1 with fictional people at
//! `example.invalid`, synced through the real CardDAV backend. Its password lives in the
//! demo's mock keyring like a real account's in the OS keyring.

use hermod_dav::fake::FakeDavServer;
use hermod_engine::{AccountId, CardDavServer, ContactsAccountConfig, ContactsServer, Error};

const USERNAME: &str = "robin";
/// Not a secret: the fake server runs in this process and only knows the demo's contacts.
const PASSWORD: &str = "demo-app-password";

/// Name and address of each demo contact.
const PEOPLE: [(&str, &str); 10] = [
    ("Amara Okafor", "amara.okafor@larkspur.example.invalid"),
    ("Bastian Lindqvist", "bastian@fjordline.example.invalid"),
    (
        "Chiara Bellandi",
        "chiara.bellandi@studio-ombra.example.invalid",
    ),
    ("Dmitri Volkov", "d.volkov@northwind-labs.example.invalid"),
    ("Élodie Marchand", "elodie@atelier-marchand.example.invalid"),
    ("Farah Haddad", "farah.haddad@larkspur.example.invalid"),
    ("Gustav Brandt", "gustav.brandt@kiel-rowing.example.invalid"),
    ("Hana Sato", "hana.sato@quietpine.example.invalid"),
    ("Ines Duarte", "ines.duarte@larkspur.example.invalid"),
    ("Jonah Whitfield", "jonah@whitfield-bakery.example.invalid"),
];

/// The running fake server and the account that syncs it.
pub(crate) struct DemoContacts {
    /// Kept so the server lives as long as the app.
    pub server: FakeDavServer,
    pub account: ContactsAccountConfig,
}

/// Starts the server with the demo address books and stores the password in the (mock)
/// keyring.
pub(crate) fn start() -> Result<DemoContacts, Error> {
    let server = tauri::async_runtime::block_on(FakeDavServer::start(USERNAME, PASSWORD));
    let book = format!("/remote.php/dav/addressbooks/users/{USERNAME}/contacts/");
    for (index, (name, email)) in PEOPLE.iter().enumerate() {
        server.put(
            &book,
            &format!("person-{index}.vcf"),
            &vcard(index, name, email),
        );
    }
    let club = server.add_address_book("rowing-club", "Rowing club");
    server.put(
        &club,
        "coach.vcf",
        &vcard(
            PEOPLE.len(),
            "Kirsten Holm",
            "coach@kiel-rowing.example.invalid",
        ),
    );
    let id = AccountId::new("Contacts").unwrap_or_else(|_| unreachable!("demo ids are not empty"));
    hermod_engine::secrets::save_password(&id, PASSWORD)?;
    let account = ContactsAccountConfig {
        id,
        server: ContactsServer::CardDav(CardDavServer {
            url: server.url(),
            username: USERNAME.to_owned(),
        }),
    };
    Ok(DemoContacts { server, account })
}

fn vcard(index: usize, name: &str, email: &str) -> String {
    format!(
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:urn:uuid:00000000-0000-4000-8000-{index:012}\r\n\
         FN:{name}\r\nEMAIL;TYPE=work:{email}\r\nEND:VCARD\r\n"
    )
}
