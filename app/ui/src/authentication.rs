//! The sending domain in the reader, apart from the `OpenPGP`/S/MIME verdict (which is about a
//! person's key): Hermod's own DKIM/DMARC check, fetched after the message is shown, and the
//! results the user's own mail server added. A DMARC failure the domain wants rejected or
//! quarantined gets a warning.

use crate::api;
use crate::icon::Icon;
use crate::state::Ui;
use hermod_protocol::{
    DkimOutcome, DkimSignatureResult, DmarcOutcome, DmarcPolicy, DmarcSummary, DomainCheck,
    DomainVerification, MessageAuthentication, ServerAuthentication,
};
use leptos::prelude::*;

/// The domain row and its warning; asks for the check if it is still pending.
#[component]
pub(crate) fn DomainStatus(authentication: MessageAuthentication, message: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let pending = authentication.verification == DomainVerification::Pending;
    let state = RwSignal::new(authentication);
    if pending {
        leptos::task::spawn_local(async move {
            let checked = api::check_message_authentication(message).await;
            // The answer may come after the user moved on.
            if ui.message.get_untracked() != Some(message) {
                return;
            }
            state.update(|state| {
                state.verification = match checked {
                    Ok(checked) => checked.verification,
                    Err(reason) => DomainVerification::Failed { reason },
                };
            });
        });
    }
    let expanded = RwSignal::new(false);
    move || {
        let MessageAuthentication {
            verification,
            server,
            own_sender,
        } = state.get();
        let own = shows_own_check(&verification, own_sender)
            .then(|| own_chip(&verification, expanded))
            .flatten();
        let has_details = matches!(&verification, DomainVerification::Checked { check }
            if !check.signatures.is_empty() || check.dmarc.is_some());
        let warning = match &verification {
            DomainVerification::Checked { check } => check.dmarc.clone().and_then(dmarc_warning),
            _ => None,
        };
        (own.is_some() || server.is_some()).then(|| {
            view! {
                <div class="domain-status">
                    <div class="domain-chips" role="group" aria-label="Sender domain">
                        {own}
                        {server.map(|server| view! { <ServerChip server /> })}
                    </div>
                    {(has_details && expanded.get()).then(|| match verification {
                        DomainVerification::Checked { check } => view! { <CheckDetails check /> }.into_any(),
                        _ => ().into_any(),
                    })}
                    {warning}
                </div>
            }
        })
    }
}

/// Whether Hermod's own check is shown. Mail from the user's own address gets no chip while
/// it is checked or once the check verifies it: only a failing check shows, as on any mail,
/// so a forgery of the user's address does not pass unseen.
fn shows_own_check(verification: &DomainVerification, own_sender: bool) -> bool {
    !own_sender
        || match verification {
            DomainVerification::Off | DomainVerification::Pending => false,
            DomainVerification::Checked { check } => !check.verifies_sender(),
            DomainVerification::Failed { .. } => true,
        }
}

/// Hermod's own check as one chip: verified domain, failure, or what is still open.
fn own_chip(verification: &DomainVerification, expanded: RwSignal<bool>) -> Option<AnyView> {
    let (class, icon, label, tooltip) = match verification {
        DomainVerification::Off => return None,
        DomainVerification::Pending => (
            "domain-chip checking",
            icondata::LuLoaderCircle,
            "Checking sender domain…".to_owned(),
            "Looking up the DKIM keys and DMARC policy".to_owned(),
        ),
        DomainVerification::Failed { reason } => (
            "domain-chip unknown",
            icondata::LuGlobe,
            "Sender domain not checked".to_owned(),
            format!("{reason}. Hermod tries again when you open the message next time."),
        ),
        DomainVerification::Checked { check } => checked_chip(check),
    };
    let checked = matches!(verification, DomainVerification::Checked { .. });
    Some(if checked {
        view! {
            <button
                type="button"
                class=class
                title=tooltip
                aria-expanded=move || expanded.get().to_string()
                on:click=move |_| expanded.update(|open| *open = !*open)
            >
                <Icon icon />
                {label}
                <span class="chevron"><Icon icon=icondata::LuChevronDown /></span>
            </button>
        }
        .into_any()
    } else {
        view! {
            <span class=class title=tooltip>
                <Icon icon />
                {label}
            </span>
        }
        .into_any()
    })
}

type ChipParts = (&'static str, icondata::Icon, String, String);

fn checked_chip(check: &DomainCheck) -> ChipParts {
    let passing = |aligned: bool| {
        check.signatures.iter().find(|signature| {
            signature.outcome == DkimOutcome::Pass && signature.aligned == aligned
        })
    };
    match (&check.dmarc, passing(true)) {
        (Some(dmarc), _) if dmarc.outcome == DmarcOutcome::Pass => (
            "domain-chip pass",
            icondata::LuBadgeCheck,
            format!("From {}", dmarc.domain),
            format!(
                "A DKIM signature of {} covers this message and matches the sender's address \
                 (DMARC pass). This vouches for the domain, not for the person.",
                dmarc.domain
            ),
        ),
        (Some(dmarc), _) if dmarc.outcome == DmarcOutcome::Fail => (
            "domain-chip fail",
            icondata::LuBadgeX,
            format!("Not verified for {}", dmarc.domain),
            format!(
                "No valid DKIM signature of {} covers this message (DMARC fail).",
                dmarc.domain
            ),
        ),
        // No DMARC policy to apply, but the sender's own domain signed it.
        (_, Some(signature)) => (
            "domain-chip neutral",
            icondata::LuBadge,
            format!("Signed by {}", signature.domain),
            format!(
                "A valid DKIM signature of the sender's domain {} covers this message. This \
                 vouches for the domain, not for the person.",
                signature.domain
            ),
        ),
        (_, None) => other_chip(check, passing(false)),
    }
}

/// The chip without DMARC verdict and without a valid signature of the sender's domain.
fn other_chip(check: &DomainCheck, foreign: Option<&DkimSignatureResult>) -> ChipParts {
    match foreign {
        Some(signature) => (
            "domain-chip neutral",
            icondata::LuBadge,
            format!("Signed by {}", signature.domain),
            "A valid DKIM signature of another domain than the sender's: it vouches for that \
             domain only, not for the sender."
                .to_owned(),
        ),
        None if check.signatures.is_empty() => (
            "domain-chip neutral",
            icondata::LuBadge,
            "No domain signature".to_owned(),
            "The message carries no DKIM signature.".to_owned(),
        ),
        None => (
            "domain-chip fail",
            icondata::LuBadgeX,
            "Broken domain signature".to_owned(),
            "The DKIM signature does not match: the message was changed after it was sent, \
             or the signature is forged."
                .to_owned(),
        ),
    }
}

/// The results the user's own mail server added (shown with its name).
#[component]
fn ServerChip(server: ServerAuthentication) -> impl IntoView {
    let results: Vec<String> = [
        ("SPF", &server.spf),
        ("DKIM", &server.dkim),
        ("DMARC", &server.dmarc),
    ]
    .into_iter()
    .filter_map(|(name, result)| result.as_ref().map(|result| format!("{name} {result}")))
    .collect();
    let failing = [&server.spf, &server.dkim, &server.dmarc]
        .into_iter()
        .flatten()
        .any(|result| result == "fail");
    let class = if failing {
        "domain-chip server failing"
    } else {
        "domain-chip server"
    };
    let tooltip = format!(
        "Checked by your mail server {} when the message arrived",
        server.authserv_id
    );
    view! {
        <span class=class title=tooltip>
            <Icon icon=icondata::LuServer />
            <span class="chip-detail">{server.authserv_id.clone()}</span>
            {results.join(" · ")}
        </span>
    }
}

/// Each DKIM signature and the DMARC verdict.
#[component]
fn CheckDetails(check: DomainCheck) -> impl IntoView {
    view! {
        <div class="domain-details" role="region" aria-label="Sender domain details">
            <dl class="key-facts">
                {check.signatures.into_iter().map(|signature| {
                    let (class, outcome) = dkim_outcome(signature.outcome);
                    let domain = if signature.domain.is_empty() {
                        "DKIM".to_owned()
                    } else {
                        format!("DKIM · {}", signature.domain)
                    };
                    view! {
                        <dt>{domain}</dt>
                        <dd class=class>
                            {outcome}
                            {signature.reason.map(|reason| view! { <span class="fact-note">{format!(" ({reason})")}</span> })}
                        </dd>
                    }
                }).collect_view()}
                {check.dmarc.map(|dmarc| {
                    let (class, outcome) = dmarc_outcome(&dmarc);
                    view! {
                        <dt>{format!("DMARC · {}", dmarc.domain)}</dt>
                        <dd class=class>{outcome}</dd>
                    }
                })}
            </dl>
            <p class="hint">"SPF needs the address the mail came from, which only your mail server knows."</p>
        </div>
    }
}

fn dkim_outcome(outcome: DkimOutcome) -> (&'static str, &'static str) {
    match outcome {
        DkimOutcome::Pass => ("fact-good", "Valid signature"),
        DkimOutcome::Fail => ("fact-bad", "Signature does not match"),
        DkimOutcome::Neutral => ("fact-warning", "Signature not usable"),
        DkimOutcome::TempError => ("fact-warning", "Key not reachable"),
        DkimOutcome::PermError => ("fact-warning", "Key missing or unusable"),
    }
}

fn dmarc_outcome(dmarc: &DmarcSummary) -> (&'static str, String) {
    let policy = match dmarc.policy {
        DmarcPolicy::Reject => " · the domain asks to reject failing mail",
        DmarcPolicy::Quarantine => " · the domain asks to quarantine failing mail",
        DmarcPolicy::None => "",
    };
    match dmarc.outcome {
        DmarcOutcome::Pass => (
            "fact-good",
            "Pass: signed by the sender's domain".to_owned(),
        ),
        DmarcOutcome::Fail => ("fact-bad", format!("Fail{policy}")),
        DmarcOutcome::None => ("", "The domain publishes no policy".to_owned()),
        DmarcOutcome::TempError | DmarcOutcome::PermError => {
            ("fact-warning", "Policy could not be read".to_owned())
        }
    }
}

/// The warning for mail failing DMARC whose domain wants such mail rejected or quarantined.
fn dmarc_warning(dmarc: DmarcSummary) -> Option<AnyView> {
    let wish = match (dmarc.outcome, dmarc.policy) {
        (DmarcOutcome::Fail, DmarcPolicy::Reject) => "rejected",
        (DmarcOutcome::Fail, DmarcPolicy::Quarantine) => "treated as suspicious",
        _ => return None,
    };
    Some(
        view! {
            <div class="banner warning" role="alert">
                <Icon icon=icondata::LuTriangleAlert />
                <div class="banner-text">
                    <strong>{format!("This message may not be from {}", dmarc.domain)}</strong>
                    <p>{format!(
                        "{} wants mail that fails its checks {wish}, and this message fails \
                         them. Be careful with its links, attachments and requests.",
                        dmarc.domain
                    )}</p>
                </div>
            </div>
        }
        .into_any(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature(domain: &str, outcome: DkimOutcome) -> DkimSignatureResult {
        DkimSignatureResult {
            aligned: domain == "example.com",
            domain: domain.to_owned(),
            outcome,
            reason: None,
        }
    }

    fn dmarc(outcome: DmarcOutcome, policy: DmarcPolicy) -> DmarcSummary {
        DmarcSummary {
            domain: "example.com".to_owned(),
            outcome,
            policy,
        }
    }

    #[test]
    fn the_chip_names_the_domain_dmarc_vouches_for() {
        let check = DomainCheck {
            signatures: vec![signature("example.com", DkimOutcome::Pass)],
            dmarc: Some(dmarc(DmarcOutcome::Pass, DmarcPolicy::Reject)),
        };
        let (class, _, label, _) = checked_chip(&check);
        assert_eq!(
            (class, label.as_str()),
            ("domain-chip pass", "From example.com")
        );

        let foreign = DomainCheck {
            signatures: vec![signature("mailer.net", DkimOutcome::Pass)],
            dmarc: Some(dmarc(DmarcOutcome::None, DmarcPolicy::None)),
        };
        assert_eq!(checked_chip(&foreign).2, "Signed by mailer.net");

        // Without a DMARC policy, the sender's own signature is named, not a foreign one.
        let both = DomainCheck {
            signatures: vec![
                signature("mailer.net", DkimOutcome::Pass),
                signature("example.com", DkimOutcome::Pass),
            ],
            dmarc: Some(dmarc(DmarcOutcome::None, DmarcPolicy::None)),
        };
        let (_, _, label, tooltip) = checked_chip(&both);
        assert_eq!(label, "Signed by example.com");
        assert!(tooltip.contains("sender's domain example.com"), "{tooltip}");

        let broken = DomainCheck {
            signatures: vec![signature("example.com", DkimOutcome::Fail)],
            dmarc: None,
        };
        assert_eq!(checked_chip(&broken).0, "domain-chip fail");
    }

    /// Mail from the user's own address shows the check only when it fails: a forgery of
    /// that address must not pass unseen, genuine own mail needs no chip.
    #[test]
    fn own_mail_shows_only_a_failing_check() {
        let checked = |check: DomainCheck| DomainVerification::Checked { check };
        let verified = checked(DomainCheck {
            signatures: vec![signature("example.com", DkimOutcome::Pass)],
            dmarc: Some(dmarc(DmarcOutcome::Pass, DmarcPolicy::Reject)),
        });
        let forged = checked(DomainCheck {
            signatures: Vec::new(),
            dmarc: Some(dmarc(DmarcOutcome::Fail, DmarcPolicy::Reject)),
        });
        let unaligned = checked(DomainCheck {
            signatures: vec![signature("mailer.net", DkimOutcome::Pass)],
            dmarc: Some(dmarc(DmarcOutcome::None, DmarcPolicy::None)),
        });
        let unknown = DomainVerification::Failed {
            reason: "DNS timed out".to_owned(),
        };
        assert!(!shows_own_check(&verified, true));
        assert!(!shows_own_check(&DomainVerification::Pending, true));
        assert!(shows_own_check(&forged, true));
        assert!(shows_own_check(&unaligned, true));
        assert!(shows_own_check(&unknown, true));
        // Anyone else's mail shows every state.
        for verification in [verified, DomainVerification::Pending, forged] {
            assert!(shows_own_check(&verification, false));
        }
    }

    #[test]
    fn only_a_strict_policy_warns() {
        assert!(dmarc_warning(dmarc(DmarcOutcome::Fail, DmarcPolicy::None)).is_none());
        assert!(dmarc_warning(dmarc(DmarcOutcome::Pass, DmarcPolicy::Reject)).is_none());
    }
}
