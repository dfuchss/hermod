//! Made-up server settings for the demo's add-account dialog; never touches the network. The
//! domain decides what is found:
//!
//! - `nowhere.example`: nothing (the form is left to the user);
//! - `oauth.example`: a provider that signs in with `OAuth2` only;
//! - `hosted.example`: settings whose servers lie outside the domain (the warning);
//! - any other: the domain's own settings, with a contacts and calendars server.

use crate::error::CommandResult;
use hermod_protocol::{
    Attempt, Discovery, DiscoveryStep, FoundDav, FoundServer, FoundSettings, MailProtocol,
    SettingsSource, SignIn, StepOutcome,
};
use std::time::Duration;

/// How long each step seems to take.
const STEP: Duration = Duration::from_millis(600);

fn server(protocol: MailProtocol, host: &str, port: u16, address: &str) -> FoundServer {
    FoundServer {
        protocol,
        host: host.to_owned(),
        port,
        starttls: port == 587,
        username: address.to_owned(),
    }
}

/// The domain's own settings, with a contacts and calendars server.
fn own(domain: &str, address: &str) -> FoundSettings {
    FoundSettings {
        source: SettingsSource::Domain(domain.to_owned()),
        provider: None,
        incoming: Some(server(
            MailProtocol::Imap,
            &format!("imap.{domain}"),
            993,
            address,
        )),
        smtp: Some(server(
            MailProtocol::Smtp,
            &format!("smtp.{domain}"),
            465,
            address,
        )),
        sign_in: SignIn::Password,
        foreign_hosts: Vec::new(),
        dav: Some(FoundDav {
            url: format!("https://dav.{domain}/"),
            username: address.to_owned(),
        }),
    }
}

/// The settings of `domain` and the step that finds them.
fn settings(domain: &str, address: &str) -> Option<(DiscoveryStep, FoundSettings)> {
    let at_domain = DiscoveryStep::Domain(domain.to_owned());
    match domain {
        "nowhere.example" => None,
        "oauth.example" => Some((
            DiscoveryStep::ProviderDatabase(domain.to_owned()),
            FoundSettings {
                source: SettingsSource::ProviderDatabase(domain.to_owned()),
                provider: Some("OAuth Mail".to_owned()),
                sign_in: SignIn::OAuthOnly,
                dav: None,
                ..own(domain, address)
            },
        )),
        "hosted.example" => {
            let host = "mail.cheap-hosting.example";
            Some((
                at_domain,
                FoundSettings {
                    incoming: Some(server(MailProtocol::Imap, host, 993, address)),
                    smtp: Some(server(MailProtocol::Smtp, host, 587, address)),
                    foreign_hosts: vec![host.to_owned()],
                    dav: None,
                    ..own(domain, address)
                },
            ))
        }
        _ => Some((at_domain, own(domain, address))),
    }
}

/// Walks the steps up to the one that "finds" the settings, announcing each.
pub(crate) async fn discover(
    address: &str,
    provider_database: bool,
    progress: &(dyn Fn(&DiscoveryStep) + Send + Sync),
) -> CommandResult<Discovery> {
    let address = address.trim().to_owned();
    let Some((_, domain)) = address
        .rsplit_once('@')
        .filter(|(local, domain)| !local.is_empty() && domain.contains('.'))
    else {
        return Err(format!("{address} is not a mail address").into());
    };
    let domain = domain.to_ascii_lowercase();
    let mut found = settings(&domain, &address);
    let mut steps = vec![
        DiscoveryStep::Domain(domain.clone()),
        DiscoveryStep::Dns(domain.clone()),
    ];
    if provider_database {
        steps.push(DiscoveryStep::ProviderDatabase(domain.clone()));
    }
    steps.push(DiscoveryStep::Guess(domain.clone()));
    let mut attempts = Vec::new();
    let mut settings = None;
    for step in steps {
        progress(&step);
        tokio::time::sleep(STEP).await;
        let hit = found.as_ref().is_some_and(|(at, _)| *at == step);
        attempts.push(Attempt {
            step,
            outcome: if hit {
                StepOutcome::Found
            } else {
                StepOutcome::NotFound
            },
        });
        if hit {
            settings = found.take().map(|(_, settings)| settings);
            break;
        }
    }
    Ok(Discovery {
        address,
        settings,
        attempts,
    })
}
