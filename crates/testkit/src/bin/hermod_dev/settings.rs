//! What `scripts/dev-common.sh` passes in the environment.

use crate::Result;
use std::path::PathBuf;

/// The mail domain of the test users.
pub(crate) const DOMAIN: &str = "example.test";

/// The servers and the (fictional) passwords of the test users.
pub(crate) struct Settings {
    /// Where the test keys go (`HERMOD_DEV_STATE`).
    pub state: PathBuf,
    /// Host port of plain IMAP (container port 143).
    pub imap_port: u16,
    /// Host port of SMTP submission (container port 587).
    pub submission_port: u16,
    /// Container names, for DAV requests made inside them (as another client would).
    pub nextcloud: String,
    pub radicale: String,
    pub alice: String,
    pub bob: String,
    pub cloud: String,
    pub radicale_password: String,
}

fn variable(name: &str) -> Result<String> {
    std::env::var(name)
        .ok()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            format!("{name} is not set (run this through scripts/dev-servers.sh)").into()
        })
}

fn port(name: &str) -> Result<u16> {
    Ok(variable(name)?.parse()?)
}

impl Settings {
    pub(crate) fn from_environment() -> Result<Self> {
        Ok(Self {
            state: PathBuf::from(variable("HERMOD_DEV_STATE")?),
            imap_port: port("HERMOD_DEV_IMAP_PORT")?,
            submission_port: port("HERMOD_DEV_SUBMISSION_PORT")?,
            nextcloud: variable("HERMOD_DEV_NEXTCLOUD_CONTAINER")?,
            radicale: variable("HERMOD_DEV_RADICALE_CONTAINER")?,
            alice: variable("HERMOD_DEV_ALICE_PASSWORD")?,
            bob: variable("HERMOD_DEV_BOB_PASSWORD")?,
            cloud: variable("HERMOD_DEV_CLOUD_PASSWORD")?,
            radicale_password: variable("HERMOD_DEV_RADICALE_PASSWORD")?,
        })
    }
}

/// `user@example.test`.
pub(crate) fn address(user: &str) -> String {
    format!("{user}@{DOMAIN}")
}
