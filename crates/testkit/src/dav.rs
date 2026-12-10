//! Real CardDAV/CalDAV servers: Nextcloud (SQLite, so one container) and
//! Radicale (small and strict). Both are reached over plain HTTP on 127.0.0.1, which Hermod
//! allows with `Transport::PlainLoopback` only.
//!
//! Tests change the servers behind Hermod's back with `curl` run inside the container, as
//! another client would.

use crate::docker::Container;
use crate::wait;
use std::ops::Deref;
use testcontainers::core::WaitFor;
use testcontainers::{GenericImage, ImageExt};
use tokio::sync::{Mutex, MutexGuard, OnceCell};

/// The (fictional) user on both servers.
pub const USER: &str = "ada";
const NEXTCLOUD_PASSWORD: &str = "Fictional-Cloud-Pass-34";
const RADICALE_PASSWORD: &str = "Fictional-Dav-Pass-39";

/// Which server it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flavor {
    Nextcloud,
    Radicale,
}

/// A running DAV server with one user.
pub struct DavServer {
    container: Container,
    pub flavor: Flavor,
    /// The host port (127.0.0.1).
    pub port: u16,
    /// What Hermod logs in with: on Nextcloud an app password, as the owner would use.
    pub password: String,
    /// The port inside the container (for `curl` there).
    inner_port: u16,
    /// The user's password for `curl` in the container.
    login_password: String,
}

static NEXTCLOUD: OnceCell<DavServer> = OnceCell::const_new();
static RADICALE: OnceCell<DavServer> = OnceCell::const_new();
static NEXTCLOUD_TURN: Mutex<()> = Mutex::const_new(());
static RADICALE_TURN: Mutex<()> = Mutex::const_new(());

/// A shared server, for one test at a time: Nextcloud on SQLite answers concurrent writes
/// with "database is locked" (HTTP 500), and the tests list whole address books.
pub struct Turn {
    server: &'static DavServer,
    _turn: MutexGuard<'static, ()>,
}

impl Deref for Turn {
    type Target = DavServer;

    fn deref(&self) -> &DavServer {
        self.server
    }
}

/// The Nextcloud shared by the tests of this test binary, once it is this test's turn.
pub async fn nextcloud() -> Turn {
    let turn = NEXTCLOUD_TURN.lock().await;
    Turn {
        server: NEXTCLOUD.get_or_init(start_nextcloud).await,
        _turn: turn,
    }
}

/// The Radicale shared by the tests of this test binary, once it is this test's turn.
pub async fn radicale() -> Turn {
    let turn = RADICALE_TURN.lock().await;
    Turn {
        server: RADICALE.get_or_init(start_radicale).await,
        _turn: turn,
    }
}

async fn start_nextcloud() -> DavServer {
    let request = GenericImage::new("nextcloud", "34-apache")
        .with_wait_for(WaitFor::message_on_either_std("resuming normal operations"))
        .with_env_var("SQLITE_DATABASE", "nextcloud")
        .with_env_var("NEXTCLOUD_ADMIN_USER", USER)
        .with_env_var("NEXTCLOUD_ADMIN_PASSWORD", NEXTCLOUD_PASSWORD)
        .with_env_var("NEXTCLOUD_TRUSTED_DOMAINS", "localhost 127.0.0.1");
    let container = Container::start(request, &[80]).await;
    let port = container.port(80).await;
    wait::http_ok(port, "/status.php").await;
    let output = container
        .exec_with_env(
            &[
                "su",
                "-p",
                "-s",
                "/bin/sh",
                "www-data",
                "-c",
                "php /var/www/html/occ user:auth-tokens:add --password-from-env --name hermod-it ada",
            ],
            &[("NC_PASS", NEXTCLOUD_PASSWORD)],
        )
        .await;
    let app_password = output
        .lines()
        .map(str::trim)
        .rfind(|line| !line.is_empty())
        .expect("app password")
        .to_owned();
    let server = DavServer {
        container,
        flavor: Flavor::Nextcloud,
        port,
        password: app_password,
        inner_port: 80,
        login_password: NEXTCLOUD_PASSWORD.to_owned(),
    };
    // Nextcloud makes the default address book and calendar when the homes are first listed.
    for home in [
        "/remote.php/dav/addressbooks/users/ada/",
        "/remote.php/dav/calendars/ada/",
    ] {
        server
            .request("PROPFIND", home, &[("Depth", "1")], "")
            .await;
    }
    server
}

const RADICALE_CONFIG: &str = "[server]\nhosts = 0.0.0.0:5232\n\n[auth]\ntype = htpasswd\n\
    htpasswd_filename = /config/users\nhtpasswd_encryption = plain\n\n[storage]\n\
    filesystem_folder = /data/collections\n";

const MKCOL_ADDRESS_BOOK: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<mkcol xmlns="DAV:" xmlns:CR="urn:ietf:params:xml:ns:carddav"><set><prop>
<resourcetype><collection/><CR:addressbook/></resourcetype><displayname>Contacts</displayname>
</prop></set></mkcol>"#;

const MKCALENDAR: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<C:mkcalendar xmlns="DAV:" xmlns:C="urn:ietf:params:xml:ns:caldav"><set><prop>
<displayname>Personal</displayname></prop></set></C:mkcalendar>"#;

async fn start_radicale() -> DavServer {
    let request = GenericImage::new("tomsquest/docker-radicale", "3.9.3.1")
        .with_wait_for(WaitFor::message_on_either_std("Radicale server ready"))
        .with_copy_to("/config/config", RADICALE_CONFIG.as_bytes().to_vec())
        .with_copy_to(
            "/config/users",
            format!("{USER}:{RADICALE_PASSWORD}\n").into_bytes(),
        );
    let container = Container::start(request, &[5232]).await;
    let port = container.port(5232).await;
    wait::http_ok(port, "/.web/").await;
    let server = DavServer {
        container,
        flavor: Flavor::Radicale,
        port,
        password: RADICALE_PASSWORD.to_owned(),
        inner_port: 5232,
        login_password: RADICALE_PASSWORD.to_owned(),
    };
    // Radicale has no collections until a client makes them.
    let book = server.address_book_path();
    let status = server
        .request(
            "MKCOL",
            &book,
            &[("Content-Type", "application/xml")],
            MKCOL_ADDRESS_BOOK,
        )
        .await;
    assert_eq!(status, 201, "MKCOL {book}");
    let calendar = server.calendar_path();
    let status = server
        .request(
            "MKCALENDAR",
            &calendar,
            &[("Content-Type", "application/xml")],
            MKCALENDAR,
        )
        .await;
    assert_eq!(status, 201, "MKCALENDAR {calendar}");
    server
}

impl DavServer {
    /// The server's root, which Hermod discovers the rest from.
    pub fn url(&self) -> String {
        format!("http://localhost:{}/", self.port)
    }

    /// Path of the user's default address book.
    pub fn address_book_path(&self) -> String {
        match self.flavor {
            Flavor::Nextcloud => format!("/remote.php/dav/addressbooks/users/{USER}/contacts/"),
            Flavor::Radicale => format!("/{USER}/contacts/"),
        }
    }

    /// Path of the user's default calendar.
    pub fn calendar_path(&self) -> String {
        match self.flavor {
            Flavor::Nextcloud => format!("/remote.php/dav/calendars/{USER}/personal/"),
            Flavor::Radicale => format!("/{USER}/calendar/"),
        }
    }

    /// Sends a request as the user from inside the container (as another client would);
    /// returns the HTTP status.
    pub async fn request(
        &self,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> u16 {
        let url = format!("http://localhost:{}{path}", self.inner_port);
        let login = format!("{USER}:{}", self.login_password);
        let header_lines: Vec<String> = headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        let mut argv = vec![
            "curl",
            "-s",
            "-o",
            "/dev/null",
            "-w",
            "%{http_code}",
            "-u",
            &login,
            "-X",
            method,
        ];
        for line in &header_lines {
            argv.extend_from_slice(&["-H", line]);
        }
        if !body.is_empty() {
            argv.extend_from_slice(&["--data-binary", body]);
        }
        argv.push(&url);
        let status = self.container.exec(&argv).await;
        status
            .trim()
            .parse()
            .unwrap_or_else(|_| panic!("{method} {path}: no status in {status:?}"))
    }

    /// Stores `vcard` as `<name>.vcf` in the default address book, overwriting what is there.
    pub async fn put_contact(&self, name: &str, vcard: &str) {
        let path = format!("{}{name}.vcf", self.address_book_path());
        let status = self
            .request(
                "PUT",
                &path,
                &[("Content-Type", "text/vcard; charset=utf-8")],
                vcard,
            )
            .await;
        assert!(matches!(status, 201 | 204), "PUT {path}: {status}");
    }

    /// Deletes `<name>.vcf` from the default address book.
    pub async fn delete_contact(&self, name: &str) {
        let path = format!("{}{name}.vcf", self.address_book_path());
        let status = self.request("DELETE", &path, &[], "").await;
        assert!(matches!(status, 200 | 204), "DELETE {path}: {status}");
    }
}
