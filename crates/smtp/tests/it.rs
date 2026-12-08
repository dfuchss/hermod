//! Sends one message through a real SMTP server. Needs the `it` feature and the environment
//! variables `HERMOD_IT_SMTP_HOST`, `HERMOD_IT_SMTP_PORT`, `HERMOD_IT_SMTP_SECURITY`
//! (`starttls` or `tls`), `HERMOD_IT_SMTP_USER`, `HERMOD_IT_SMTP_PASSWORD`,
//! `HERMOD_IT_SMTP_FROM` and `HERMOD_IT_SMTP_TO`:
//! `cargo test -p hermod-smtp --features it -- --ignored`.
#![cfg(feature = "it")]

use hermod_smtp::{Security, SmtpCredentials, SmtpServer, send};

fn env(name: &str) -> String {
    std::env::var(format!("HERMOD_IT_SMTP_{name}"))
        .unwrap_or_else(|_| panic!("HERMOD_IT_SMTP_{name} is not set"))
}

#[tokio::test]
#[ignore = "needs a real SMTP server (HERMOD_IT_SMTP_*)"]
async fn sends_through_a_real_server() {
    let server = SmtpServer {
        host: env("HOST"),
        port: env("PORT").parse().expect("HERMOD_IT_SMTP_PORT is a port"),
        security: match env("SECURITY").as_str() {
            "tls" => Security::ImplicitTls,
            _ => Security::StartTls,
        },
    };
    let credentials = SmtpCredentials {
        username: env("USER"),
        password: env("PASSWORD"),
    };
    let from = env("FROM");
    let to = env("TO");
    let raw = format!(
        "From: <{from}>\r\nTo: <{to}>\r\nSubject: Hermod SMTP integration test\r\n\r\nHello.\r\n"
    );
    send(&server, &credentials, &from, &[to], raw.as_bytes())
        .await
        .expect("message sent");
}
