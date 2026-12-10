//! A real mail server: docker-mailserver, i.e. Dovecot (IMAP, POP3; mail stored as Maildir)
//! and Postfix (SMTP submission with authentication, delivering to Dovecot over LMTP), with the
//! certificate of the test CA. One image covers every mail protocol with the servers most
//! mail hosts run, and it starts in seconds.

use crate::ca::{self, HOST};
use crate::docker::Container;
use crate::wait;
use std::fmt::Write as _;
use testcontainers::core::WaitFor;
use testcontainers::{GenericImage, ImageExt};
use tokio::sync::OnceCell;

const IMAGE: &str = "mailserver/docker-mailserver";
const TAG: &str = "17.0";

/// The mail domain of the test users.
pub const DOMAIN: &str = "example.test";
/// The (fictional) password of every test user.
pub const PASSWORD: &str = "Fictional-Mail-Pass-17";

/// The users that exist on the server (`<name>@example.test`). Tests sharing a server each
/// use their own user, so they cannot see each other's mail.
pub const USERS: &[&str] = &[
    "ada", "bob", "carol", "dave", "erin", "frank", "grace", "heidi", "ivan", "judy", "ken", "leo",
    "mia", "nina", "oscar", "pat", "quinn", "rita", "sam", "tom",
];

const CERT: &str = "/tmp/testkit-tls/cert.pem";
const KEY: &str = "/tmp/testkit-tls/key.pem";

/// A running mail server and its host ports (all on 127.0.0.1, reached as `localhost`).
pub struct MailServer {
    container: Container,
    /// IMAP with TLS from the first byte (993).
    pub imaps: u16,
    /// IMAP with STARTTLS (143).
    pub imap: u16,
    /// POP3 with TLS from the first byte (995).
    pub pop3s: u16,
    /// POP3 with STARTTLS (110).
    pub pop3: u16,
    /// SMTP submission with STARTTLS (587).
    pub submission: u16,
    /// SMTP submission with TLS from the first byte (465).
    pub submissions: u16,
}

static SHARED: OnceCell<MailServer> = OnceCell::const_new();

/// The mail server shared by the tests of this test binary.
pub async fn shared() -> &'static MailServer {
    SHARED.get_or_init(MailServer::start).await
}

/// `user@example.test`.
pub fn address(user: &str) -> String {
    assert!(USERS.contains(&user), "{user} is not a test user");
    format!("{user}@{DOMAIN}")
}

fn accounts_file() -> String {
    USERS.iter().fold(String::new(), |mut file, user| {
        let _ = writeln!(file, "{user}@{DOMAIN}|{{PLAIN}}{PASSWORD}");
        file
    })
}

impl MailServer {
    /// Starts a server of its own (e.g. for a test that restarts it).
    pub async fn start() -> Self {
        let certificate = ca::server_certificate();
        let request = GenericImage::new(IMAGE, TAG)
            .with_wait_for(WaitFor::message_on_either_std("is up and running"))
            .with_hostname(format!("mail.{DOMAIN}"))
            .with_env_var("ENABLE_POP3", "1")
            .with_env_var("ENABLE_AMAVIS", "0")
            .with_env_var("ENABLE_OPENDKIM", "0")
            .with_env_var("ENABLE_OPENDMARC", "0")
            .with_env_var("ENABLE_POLICYD_SPF", "0")
            .with_env_var("ENABLE_UPDATE_CHECK", "0")
            // 50 MiB (the default is 10 MB) for the large-message test.
            .with_env_var("POSTFIX_MESSAGE_SIZE_LIMIT", "52428800")
            .with_env_var("SSL_TYPE", "manual")
            .with_env_var("SSL_CERT_PATH", CERT)
            .with_env_var("SSL_KEY_PATH", KEY)
            .with_copy_to(CERT, certificate.chain_pem.clone().into_bytes())
            .with_copy_to(KEY, certificate.key_pem.clone().into_bytes())
            .with_copy_to(
                "/tmp/docker-mailserver/postfix-accounts.cf",
                accounts_file().into_bytes(),
            );
        let container = Container::start(request, &[993, 143, 995, 110, 587, 465]).await;
        let server = Self {
            imaps: container.port(993).await,
            imap: container.port(143).await,
            pop3s: container.port(995).await,
            pop3: container.port(110).await,
            submission: container.port(587).await,
            submissions: container.port(465).await,
            container,
        };
        for port in [server.imaps, server.pop3s, server.submissions] {
            wait::tls_greeting(HOST, port).await;
        }
        server
    }

    /// Stops and removes a server from [`Self::start`].
    pub async fn remove(self) {
        self.container.remove().await;
    }

    /// Runs `doveadm` with `arguments` for `user`'s mail, e.g. `["flags", "add", ...]` becomes
    /// `doveadm flags add -u <user> ...`; returns its output.
    pub async fn doveadm(&self, user: &str, command: &[&str], arguments: &[&str]) -> String {
        let address = address(user);
        let mut argv = vec!["doveadm"];
        argv.extend_from_slice(command);
        argv.extend_from_slice(&["-u", &address]);
        argv.extend_from_slice(arguments);
        self.container.exec(&argv).await
    }

    /// Stores `raw` in `user`'s `mailbox` as if it had been delivered.
    pub async fn deliver(&self, user: &str, mailbox: &str, raw: &str) {
        self.container
            .shell(
                r#"printf '%s' "$1" | doveadm save -u "$2" -m "$3""#,
                &[raw, &address(user), mailbox],
            )
            .await;
    }

    /// Stores a message of about `megabytes` MiB (a random attachment, made in the container)
    /// with `subject` in `user`'s INBOX.
    pub async fn deliver_large(&self, user: &str, subject: &str, megabytes: u32) {
        let script = r#"{
  printf 'From: Big <big@example.test>\r\nTo: %s\r\nSubject: %s\r\nMIME-Version: 1.0\r\n' "$1" "$2"
  printf 'Content-Type: multipart/mixed; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nSee the attachment.\r\n'
  printf -- '--b\r\nContent-Type: application/octet-stream\r\nContent-Transfer-Encoding: base64\r\nContent-Disposition: attachment; filename=big.bin\r\n\r\n'
  head -c "$(($3 * 1048576))" /dev/urandom | base64 -w 76 | sed 's/$/\r/'
  printf -- '--b--\r\n'
} | doveadm save -u "$1" -m INBOX"#;
        self.container
            .shell(script, &[&address(user), subject, &megabytes.to_string()])
            .await;
    }

    /// Restarts Dovecot (IMAP and POP3): every open connection is cut, the mail stays.
    pub async fn restart_dovecot(&self) {
        self.container
            .exec(&["supervisorctl", "restart", "dovecot"])
            .await;
        for port in [self.imaps, self.pop3s] {
            wait::tls_greeting(HOST, port).await;
        }
    }

    /// Runs `script` in the container (see [`Container::shell`]).
    pub async fn shell(&self, script: &str, arguments: &[&str]) -> String {
        self.container.shell(script, arguments).await
    }
}
