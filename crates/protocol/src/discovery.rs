//! Finding the server settings of a mail address for the add-account dialog: where they came
//! from, what was tried, and what the user must look at before saving.

use serde::{Deserialize, Serialize};

/// Where found settings came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SettingsSource {
    /// The autoconfig file the address's domain (this one) publishes over HTTPS.
    Domain(String),
    /// The domain's DNS SRV records (RFC 6186, RFC 8314).
    Dns,
    /// Thunderbird's provider database, from its entry for this domain (the address's own
    /// or that of its mail exchanger).
    ProviderDatabase(String),
    /// Common server names that answered; nobody said they are the right ones.
    Guess,
}

/// A mail protocol of a found server.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MailProtocol {
    Imap,
    Pop3,
    Smtp,
}

/// A found incoming or outgoing server. Never a plaintext one: TLS from the first byte or
/// STARTTLS.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundServer {
    pub protocol: MailProtocol,
    pub host: String,
    pub port: u16,
    /// STARTTLS on a plain connection instead of TLS from the first byte.
    pub starttls: bool,
    /// The user name the server expects (placeholders filled in); empty if unknown.
    pub username: String,
}

/// How the provider lets mail clients sign in.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum SignIn {
    /// With the password.
    #[default]
    Password,
    /// The provider prefers `OAuth2` but also takes a password, usually an app password made
    /// in the provider's account settings.
    AppPassword,
    /// `OAuth2` only, which Hermod cannot do yet.
    OAuthOnly,
}

/// A CardDAV/CalDAV server found for the address, for the contacts and calendars form.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundDav {
    /// `https` only.
    pub url: String,
    pub username: String,
}

/// The settings found for an address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FoundSettings {
    pub source: SettingsSource,
    /// The provider's name, if the source gave one.
    pub provider: Option<String>,
    /// The preferred incoming server: IMAP before POP3, TLS before STARTTLS.
    pub incoming: Option<FoundServer>,
    pub smtp: Option<FoundServer>,
    pub sign_in: SignIn,
    /// Hosts of these settings outside the address's domain and outside its mail provider's
    /// (MX or provider database): the password would go there. The dialog shows them before
    /// anything is saved.
    pub foreign_hosts: Vec<String>,
    pub dav: Option<FoundDav>,
}

/// One step of the search, shown while it runs ("Checking example.com…").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum DiscoveryStep {
    /// The autoconfig file of this domain.
    Domain(String),
    /// The SRV records of this domain.
    Dns(String),
    /// Thunderbird's provider database, for this domain; sends the domain to Mozilla.
    ProviderDatabase(String),
    /// Common server names under this domain.
    Guess(String),
}

/// What one step found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StepOutcome {
    Found,
    NotFound,
    /// Something went wrong (why, for people); the search went on.
    Failed(String),
}

/// A step and its outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attempt {
    pub step: DiscoveryStep,
    pub outcome: StepOutcome,
}

/// The result of a search: the settings, if any step found some, and every step tried.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Discovery {
    /// The address searched for (trimmed).
    pub address: String,
    pub settings: Option<FoundSettings>,
    pub attempts: Vec<Attempt>,
}

/// Progress of the search `request` (payload of [`crate::event::DISCOVERY`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DiscoveryProgress {
    pub request: u64,
    pub step: DiscoveryStep,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_round_trips_through_json() {
        let discovery = Discovery {
            address: "ada@example.com".to_owned(),
            settings: Some(FoundSettings {
                source: SettingsSource::ProviderDatabase("example.com".to_owned()),
                provider: Some("Example".to_owned()),
                incoming: Some(FoundServer {
                    protocol: MailProtocol::Imap,
                    host: "imap.example.com".to_owned(),
                    port: 993,
                    starttls: false,
                    username: "ada@example.com".to_owned(),
                }),
                smtp: None,
                sign_in: SignIn::AppPassword,
                foreign_hosts: vec!["mail.example.net".to_owned()],
                dav: None,
            }),
            attempts: vec![Attempt {
                step: DiscoveryStep::Domain("example.com".to_owned()),
                outcome: StepOutcome::Failed("timed out".to_owned()),
            }],
        };
        let json = serde_json::to_string(&discovery).unwrap();
        assert!(
            json.contains(r#""source":{"provider-database":"example.com"}"#),
            "{json}"
        );
        assert_eq!(serde_json::from_str::<Discovery>(&json).unwrap(), discovery);
    }
}
