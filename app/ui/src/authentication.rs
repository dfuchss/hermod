//! The sending domain in the reader, apart from the `OpenPGP`/S/MIME verdict (which is about a
//! person's key): Hermod's own DKIM/DMARC check, fetched after the message is shown, and the
//! results the user's own mail server added. A DMARC failure the domain wants rejected or
//! quarantined gets a warning.

use crate::api;
use crate::format;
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
    let expiry_failure = check.dmarc_fails_on_expiry();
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
                    let note = signature_note(&signature);
                    view! {
                        <dt>{domain}</dt>
                        <dd class=class>
                            {outcome}
                            {note.map(|note| view! { <span class="fact-note">{note}</span> })}
                        </dd>
                    }
                }).collect_view()}
                {check.dmarc.map(|dmarc| {
                    let (class, outcome) = dmarc_outcome(&dmarc);
                    view! {
                        <dt>{format!("DMARC · {}", dmarc.domain)}</dt>
                        <dd class=class>
                            {outcome}
                            {expiry_failure.then(|| view! { <span class="fact-note">{EXPIRED_DMARC_NOTE}</span> })}
                        </dd>
                    }
                })}
            </dl>
            <p class="hint">"SPF needs the address the mail came from, which only your mail server knows."</p>
        </div>
    }
}

/// Added to a DMARC failure whose only aligned signatures expired
/// ([`DomainCheck::dmarc_fails_on_expiry`]). The failure stays: an expired signature was never
/// checked, so it may be forged.
const EXPIRED_DMARC_NOTE: &str = " · No signature could be checked because it has expired.";

/// What follows a signature's outcome: why it did not pass. An expired one is explained
/// without vouching for it: mail-auth judges the expiry before anything else, so it was never
/// verified (anyone can add one with a past expiry).
fn signature_note(signature: &DkimSignatureResult) -> Option<String> {
    if signature.expired {
        // A date beyond the calendar spells out as nothing: then without it.
        let expired = signature
            .expired_on
            .map(format::day)
            .filter(|day| !day.is_empty())
            .map_or_else(|| "Expired".to_owned(), |day| format!("Expired on {day}"));
        return Some(format!(
            " · {expired}; Hermod checks signatures against today's date, so it could not \
             verify this one. Older mail often shows this."
        ));
    }
    signature
        .reason
        .as_ref()
        .map(|reason| format!(" ({reason})"))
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
            expired: false,
            expired_on: None,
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

    /// An expired signature is explained with its date, without calling it valid; other
    /// reasons are shown as they are.
    #[test]
    fn an_expired_signature_is_explained() {
        let mut expired = signature("example.com", DkimOutcome::Neutral);
        expired.reason = Some("Signature expired".to_owned());
        expired.expired = true;
        expired.expired_on = Some(1_600_000_000);
        let note = signature_note(&expired).expect("note");
        assert!(note.starts_with(" · Expired on "), "{note}");
        assert!(note.contains("2020"), "{note}");
        assert!(note.contains("could not verify this one"), "{note}");
        assert!(!note.to_lowercase().contains("valid"), "{note}");
        // A date no calendar can spell is left out.
        expired.expired_on = Some(i64::MAX);
        let note = signature_note(&expired).expect("note");
        assert!(note.starts_with(" · Expired; Hermod checks"), "{note}");
        // Stored before the date was kept.
        expired.expired_on = None;
        let note = signature_note(&expired).expect("note");
        assert!(note.starts_with(" · Expired; Hermod checks"), "{note}");

        let mut other = signature("example.com", DkimOutcome::Neutral);
        other.reason = Some("Body length tag".to_owned());
        assert_eq!(
            signature_note(&other).as_deref(),
            Some(" (Body length tag)")
        );
        assert_eq!(
            signature_note(&signature("example.com", DkimOutcome::Pass)),
            None
        );
        // The verdict and its colour stay.
        assert_eq!(dkim_outcome(DkimOutcome::Neutral).0, "fact-warning");
    }

    /// The DMARC note shows only when every aligned signature expired; the chip stays a
    /// failure either way.
    #[test]
    fn a_dmarc_failure_on_expired_signatures_gets_a_note_but_stays_a_failure() {
        let expired = |domain: &str| DkimSignatureResult {
            expired: true,
            ..signature(domain, DkimOutcome::Neutral)
        };
        let failing = Some(dmarc(DmarcOutcome::Fail, DmarcPolicy::Reject));
        let only_expired = DomainCheck {
            signatures: vec![
                expired("example.com"),
                signature("mailer.net", DkimOutcome::Pass),
            ],
            dmarc: failing.clone(),
        };
        assert!(only_expired.dmarc_fails_on_expiry());
        assert_eq!(checked_chip(&only_expired).0, "domain-chip fail");

        let with_broken = DomainCheck {
            signatures: vec![
                expired("example.com"),
                signature("example.com", DkimOutcome::Fail),
            ],
            dmarc: failing.clone(),
        };
        assert!(!with_broken.dmarc_fails_on_expiry());
        let unsigned = DomainCheck {
            signatures: vec![expired("mailer.net")],
            dmarc: failing,
        };
        assert!(!unsigned.dmarc_fails_on_expiry());
        let passing = DomainCheck {
            signatures: vec![
                expired("example.com"),
                signature("example.com", DkimOutcome::Pass),
            ],
            dmarc: Some(dmarc(DmarcOutcome::Pass, DmarcPolicy::Reject)),
        };
        assert!(!passing.dmarc_fails_on_expiry());
        assert!(EXPIRED_DMARC_NOTE.contains("has expired"));
    }

    #[test]
    fn only_a_strict_policy_warns() {
        assert!(dmarc_warning(dmarc(DmarcOutcome::Fail, DmarcPolicy::None)).is_none());
        assert!(dmarc_warning(dmarc(DmarcOutcome::Pass, DmarcPolicy::Reject)).is_none());
    }
}
