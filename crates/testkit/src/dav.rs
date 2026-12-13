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
/// The (fictional) Nextcloud user who shares with [`USER`].
const SHARING_USER: &str = "bea";
const SHARING_PASSWORD: &str = "Fictional-Share-Pass-52";

/// A request from inside the container.
struct Request<'a> {
    /// User and password.
    login: (&'a str, &'a str),
    method: &'a str,
    path: &'a str,
    headers: &'a [(&'a str, &'a str)],
    body: &'a str,
}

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

/// Where the configuration goes: not the image's `/config`, a volume, which shadows files
/// copied into a created container under Podman (Radicale then runs with its default
/// `[auth] type = none` and takes any password).
const RADICALE_CONFIG_DIR: &str = "/etc/hermod-testkit";

const RADICALE_CONFIG: &str = "[server]\nhosts = 0.0.0.0:5232\n\n[auth]\ntype = htpasswd\n\
    htpasswd_filename = /etc/hermod-testkit/users\nhtpasswd_encryption = plain\n\n[storage]\n\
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
        .with_copy_to(
            format!("{RADICALE_CONFIG_DIR}/config"),
            RADICALE_CONFIG.as_bytes().to_vec(),
        )
        .with_copy_to(
            format!("{RADICALE_CONFIG_DIR}/users"),
            format!("{USER}:{RADICALE_PASSWORD}\n").into_bytes(),
        )
        .with_cmd([
            "/venv/bin/radicale".to_owned(),
            "--config".to_owned(),
            format!("{RADICALE_CONFIG_DIR}/config"),
        ]);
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
        self.exchange(&Request {
            login: (USER, &self.login_password),
            method,
            path,
            headers,
            body,
        })
        .await
        .0
    }

    /// Sends `request` from inside the container; returns the HTTP status and the body.
    async fn exchange(&self, request: &Request<'_>) -> (u16, String) {
        let url = format!("http://localhost:{}{}", self.inner_port, request.path);
        let login = format!("{}:{}", request.login.0, request.login.1);
        let header_lines: Vec<String> = request
            .headers
            .iter()
            .map(|(name, value)| format!("{name}: {value}"))
            .collect();
        let mut argv = vec![
            "curl",
            "-s",
            "-w",
            "\\n%{http_code}",
            "-u",
            &login,
            "-X",
            request.method,
        ];
        for line in &header_lines {
            argv.extend_from_slice(&["-H", line]);
        }
        if !request.body.is_empty() {
            argv.extend_from_slice(&["--data-binary", request.body]);
        }
        argv.push(&url);
        let output = self.container.exec(&argv).await;
        let (body, status) = output.rsplit_once('\n').unwrap_or(("", &output));
        let status = status.trim().parse().unwrap_or_else(|_| {
            panic!(
                "{} {}: no status in {output:?}",
                request.method, request.path
            )
        });
        (status, body.to_owned())
    }

    /// The body of `path` as the server has it now (it must be there).
    pub async fn get(&self, path: &str) -> String {
        let (status, body) = self
            .exchange(&Request {
                login: (USER, &self.login_password),
                method: "GET",
                path,
                headers: &[],
                body: "",
            })
            .await;
        assert_eq!(status, 200, "GET {path}: {body}");
        body
    }

    /// The status and body of a GET of `path` with `headers` (e.g. `Accept`).
    pub async fn get_with(&self, path: &str, headers: &[(&str, &str)]) -> (u16, String) {
        self.exchange(&Request {
            login: (USER, &self.login_password),
            method: "GET",
            path,
            headers,
            body: "",
        })
        .await
    }

    /// Whether `path` is there.
    pub async fn exists(&self, path: &str) -> bool {
        let status = self.request("GET", path, &[], "").await;
        assert!(matches!(status, 200 | 404), "GET {path}: {status}");
        status == 200
    }

    /// Path of `<name>.vcf` in the default address book.
    pub fn contact_path(&self, name: &str) -> String {
        format!("{}{name}.vcf", self.address_book_path())
    }

    /// Path of `<name>.ics` in the default calendar.
    pub fn event_path(&self, name: &str) -> String {
        format!("{}{name}.ics", self.calendar_path())
    }

    /// Stores `calendar` as `<name>.ics` in the default calendar, overwriting what is there.
    pub async fn put_event(&self, name: &str, calendar: &str) {
        let path = self.event_path(name);
        let status = self
            .request(
                "PUT",
                &path,
                &[("Content-Type", "text/calendar; charset=utf-8")],
                calendar,
            )
            .await;
        assert!(matches!(status, 201 | 204), "PUT {path}: {status}");
    }

    /// Nextcloud only: turns the maintenance mode on or off (on, every DAV request gets a
    /// 503, as from a server that is down for an upgrade).
    pub async fn set_maintenance(&self, on: bool) {
        assert_eq!(self.flavor, Flavor::Nextcloud, "only Nextcloud has occ");
        let switch = if on { "--on" } else { "--off" };
        self.occ(&format!("maintenance:mode {switch}"), &[]).await;
    }

    /// Nextcloud only: sets the user's email address, which Nextcloud's scheduling takes as
    /// the user's calendar address (the ORGANIZER it schedules for).
    pub async fn set_email(&self, email: &str) {
        assert_eq!(self.flavor, Flavor::Nextcloud, "only Nextcloud has occ");
        self.occ(&format!("user:setting {USER} settings email {email}"), &[])
            .await;
    }

    async fn occ(&self, command: &str, env: &[(&str, &str)]) -> String {
        let script = format!("php /var/www/html/occ {command}");
        self.container
            .exec_with_env(
                &["su", "-p", "-s", "/bin/sh", "www-data", "-c", &script],
                env,
            )
            .await
    }

    /// Nextcloud only: another user, `bea`, shares her address book and calendar with the
    /// user read-only, with `vcard` as `shared.vcf` and `calendar` as `shared.ics` in them.
    pub async fn share_read_only(&self, vcard: &str, calendar: &str) {
        assert_eq!(self.flavor, Flavor::Nextcloud, "only Nextcloud shares");
        self.occ(
            &format!("user:add --password-from-env {SHARING_USER}"),
            &[("OC_PASS", SHARING_PASSWORD)],
        )
        .await;
        let book = format!("/remote.php/dav/addressbooks/users/{SHARING_USER}/contacts/");
        let personal = format!("/remote.php/dav/calendars/{SHARING_USER}/personal/");
        let share = format!(
            "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<o:share xmlns:d=\"DAV:\" \
             xmlns:o=\"http://owncloud.org/ns\"><o:set><d:href>principal:principals/users/\
             {USER}</d:href></o:set></o:share>"
        );
        // Nextcloud makes her default address book and calendar when her homes are listed.
        let homes = [
            format!("/remote.php/dav/addressbooks/users/{SHARING_USER}/"),
            format!("/remote.php/dav/calendars/{SHARING_USER}/"),
        ];
        let xml = "application/xml";
        let steps = [
            ("PROPFIND", homes[0].clone(), xml, String::new()),
            ("PROPFIND", homes[1].clone(), xml, String::new()),
            (
                "PUT",
                format!("{book}shared.vcf"),
                "text/vcard",
                vcard.to_owned(),
            ),
            (
                "PUT",
                format!("{personal}shared.ics"),
                "text/calendar",
                calendar.to_owned(),
            ),
            ("POST", book, xml, share.clone()),
            ("POST", personal, xml, share),
        ];
        for (method, path, content, body) in &steps {
            let (status, answer) = self
                .exchange(&Request {
                    login: (SHARING_USER, SHARING_PASSWORD),
                    method,
                    path,
                    headers: &[("Content-Type", content), ("Depth", "1")],
                    body,
                })
                .await;
            assert!(
                (200..300).contains(&status),
                "{method} {path}: {status} {answer}"
            );
        }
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
