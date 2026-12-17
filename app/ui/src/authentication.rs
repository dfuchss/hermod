//! The sending domain in the reader, apart from the `OpenPGP`/S/MIME verdict (which is about a
//! person's key): Hermod's own DKIM/DMARC check, fetched after the message is shown, and the
//! results the user's own mail server added, as small badges on the sender line. The check's
//! details open under the header, where a DMARC failure the domain wants rejected or
//! quarantined gets a warning.

use crate::api;
use crate::format;
use crate::icon::Icon;
use crate::security::badge_content;
use crate::state::Ui;
use hermod_protocol::{
    DkimOutcome, DkimSignatureResult, DmarcOutcome, DmarcPolicy, DmarcSummary, DomainCheck,
    DomainVerification, MessageAuthentication, ServerAuthentication,
};
use leptos::prelude::*;

/// The sender domain of the open message: the checks as they are known, and whether the
/// details of Hermod's own check are open. Its badges and its details share it.
#[derive(Clone, Copy)]
pub(crate) struct SenderDomain {
    state: RwSignal<MessageAuthentication>,
    expanded: RwSignal<bool>,
}

impl SenderDomain {
    /// The checks of `message`; asks for Hermod's own check if it is still pending.
    pub(crate) fn load(authentication: MessageAuthentication, message: i64) -> Self {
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
        Self {
            state,
            expanded: RwSignal::new(false),
        }
    }
}

/// The domain's badges for the sender line, in a group named "Sender domain": Hermod's own
/// check (a click opens its details) and the mail server's results.
#[component]
pub(crate) fn DomainBadges(domain: SenderDomain) -> impl IntoView {
    move || {
        let MessageAuthentication {
            verification,
            server,
            own_sender,
        } = domain.state.get();
        let own = shows_own_check(&verification, own_sender)
            .then(|| own_badge(&verification, domain.expanded))
            .flatten();
        (own.is_some() || server.is_some()).then(|| {
            view! {
                <span class="domain-badges" role="group" aria-label="Sender domain">
                    {own}
                    {server.map(|server| view! { <ServerBadge server /> })}
                </span>
            }
        })
    }
}

/// What opens under the header: the details of Hermod's own check while its badge is open,
/// and the warning for a DMARC failure the domain wants rejected or quarantined.
#[component]
pub(crate) fn DomainNotes(domain: SenderDomain) -> impl IntoView {
    move || {
        let DomainVerification::Checked { check } =
            domain.state.with(|state| state.verification.clone())
        else {
            return None;
        };
        let warning = check.dmarc.clone().and_then(dmarc_warning);
        let details = (domain.expanded.get() && has_details(&check))
            .then(|| view! { <CheckDetails check /> });
        Some(view! { {details}{warning} })
    }
}

/// Whether the check has details to open: signatures or a DMARC verdict.
fn has_details(check: &DomainCheck) -> bool {
    !check.signatures.is_empty() || check.dmarc.is_some()
}

/// Whether Hermod's own check is shown. Mail from the user's own address gets no badge while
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

/// Hermod's own check as one badge: verified domain, failure, or what is still open. A
/// check with details is a button that opens them.
fn own_badge(verification: &DomainVerification, expanded: RwSignal<bool>) -> Option<AnyView> {
    let BadgeParts {
        class,
        icon,
        label,
        full,
        tooltip,
    } = match verification {
        DomainVerification::Off => return None,
        DomainVerification::Pending => BadgeParts {
            class: "status-badge muted checking",
            icon: icondata::LuLoaderCircle,
            label: "DKIM",
            full: "Checking sender domain…".to_owned(),
            tooltip: "Looking up the DKIM keys and DMARC policy".to_owned(),
        },
        DomainVerification::Failed { reason } => BadgeParts {
            class: "status-badge muted",
            icon: icondata::LuGlobe,
            label: "DKIM",
            full: "Sender domain not checked".to_owned(),
            tooltip: format!("{reason}. Hermod tries again when you open the message next time."),
        },
        DomainVerification::Checked { check } => checked_badge(check),
    };
    let expandable = matches!(verification, DomainVerification::Checked { check }
        if has_details(check));
    Some(if expandable {
        view! {
            <button
                type="button"
                class=class
                title=tooltip
                aria-expanded=move || expanded.get().to_string()
                on:click=move |_| expanded.update(|open| *open = !*open)
            >
                {badge_content(icon, label, None, full)}
            </button>
        }
        .into_any()
    } else {
        view! {
            <span class=class title=tooltip>
                {badge_content(icon, label, None, full)}
            </span>
        }
        .into_any()
    })
}

/// A domain badge: its classes and icon, its short word, its full verdict (its name for
/// screen readers) and its tooltip.
struct BadgeParts {
    class: &'static str,
    icon: icondata::Icon,
    label: &'static str,
    full: String,
    tooltip: String,
}

fn checked_badge(check: &DomainCheck) -> BadgeParts {
    let passing = |aligned: bool| {
        check.signatures.iter().find(|signature| {
            signature.outcome == DkimOutcome::Pass && signature.aligned == aligned
        })
    };
    match (&check.dmarc, passing(true)) {
        (Some(dmarc), _) if dmarc.outcome == DmarcOutcome::Pass => BadgeParts {
            class: "status-badge good",
            icon: icondata::LuBadgeCheck,
            label: "DKIM",
            full: format!("From {}: sender domain verified", dmarc.domain),
            tooltip: format!(
                "A DKIM signature of {} covers this message and matches the sender's address \
                 (DMARC pass). This vouches for the domain, not for the person.",
                dmarc.domain
            ),
        },
        (Some(dmarc), _) if dmarc.outcome == DmarcOutcome::Fail => BadgeParts {
            class: "status-badge bad",
            icon: icondata::LuBadgeX,
            label: "DKIM",
            full: format!("Not verified for {}", dmarc.domain),
            tooltip: format!(
                "No valid DKIM signature of {} covers this message (DMARC fail).",
                dmarc.domain
            ),
        },
        // No DMARC policy to apply, but the sender's own domain signed it.
        (_, Some(signature)) => BadgeParts {
            class: "status-badge neutral",
            icon: icondata::LuBadgeCheck,
            label: "DKIM",
            full: format!("Signed by {}", signature.domain),
            tooltip: format!(
                "A valid DKIM signature of the sender's domain {} covers this message. This \
                 vouches for the domain, not for the person.",
                signature.domain
            ),
        },
        (_, None) => other_badge(check, passing(false)),
    }
}

/// The badge without DMARC verdict and without a valid signature of the sender's domain.
fn other_badge(check: &DomainCheck, foreign: Option<&DkimSignatureResult>) -> BadgeParts {
    match foreign {
        Some(signature) => BadgeParts {
            class: "status-badge neutral",
            icon: icondata::LuBadge,
            label: "DKIM",
            full: format!("Signed by {}, not the sender's domain", signature.domain),
            tooltip: "A valid DKIM signature of another domain than the sender's: it vouches \
                      for that domain only, not for the sender."
                .to_owned(),
        },
        // Ordinary for much mail: a quiet badge, no alarm.
        None if check.signatures.is_empty() => BadgeParts {
            class: "status-badge muted",
            icon: icondata::LuBadge,
            label: "No DKIM",
            full: "No domain signature".to_owned(),
            tooltip: "The message carries no DKIM signature.".to_owned(),
        },
        None => BadgeParts {
            class: "status-badge bad",
            icon: icondata::LuBadgeX,
            label: "DKIM",
            full: "Broken domain signature".to_owned(),
            tooltip: "The DKIM signature does not match: the message was changed after it was \
                      sent, or the signature is forged."
                .to_owned(),
        },
    }
}

/// The results the user's own mail server added, each as its name and a check or a cross
/// (other results spelled out); green when all pass, red when one fails.
#[component]
fn ServerBadge(server: ServerAuthentication) -> impl IntoView {
    let results: Vec<(&str, &String)> = [
        ("SPF", &server.spf),
        ("DKIM", &server.dkim),
        ("DMARC", &server.dmarc),
    ]
    .into_iter()
    .filter_map(|(name, result)| result.as_ref().map(|result| (name, result)))
    .collect();
    let values: Vec<&str> = results.iter().map(|(_, result)| result.as_str()).collect();
    let class = server_class(&values);
    let label = results
        .iter()
        .map(|(name, result)| format!("{name} {}", result_mark(result)))
        .collect::<Vec<_>>()
        .join(" ");
    // Without a result, the badge still says what it is about.
    let label = if label.is_empty() {
        "Server".to_owned()
    } else {
        label
    };
    let listed = results
        .iter()
        .map(|(name, result)| format!("{name} {result}"))
        .collect::<Vec<_>>()
        .join(", ");
    let full = format!("Your mail server {}: {listed}", server.authserv_id);
    let tooltip = format!(
        "Checked by your mail server {} when the message arrived: {listed}",
        server.authserv_id
    );
    view! {
        <span class=class title=tooltip>
            {badge_content(icondata::LuServer, label, None, full)}
        </span>
    }
}

/// The badge class for the server's results: red if one fails, green if there are some and
/// all pass.
fn server_class(results: &[&str]) -> &'static str {
    if results.contains(&"fail") {
        "status-badge bad"
    } else if !results.is_empty() && results.iter().all(|result| *result == "pass") {
        "status-badge good"
    } else {
        "status-badge neutral"
    }
}

/// A server result in a badge: a check for "pass", a cross for "fail", else the word.
fn result_mark(result: &str) -> &str {
    match result {
        "pass" => "✓",
        "fail" => "✗",
        other => other,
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
    fn the_badge_names_the_domain_dmarc_vouches_for() {
        let check = DomainCheck {
            signatures: vec![signature("example.com", DkimOutcome::Pass)],
            dmarc: Some(dmarc(DmarcOutcome::Pass, DmarcPolicy::Reject)),
        };
        let badge = checked_badge(&check);
        assert_eq!(badge.class, "status-badge good");
        assert!(badge.full.starts_with("From example.com"), "{}", badge.full);

        let foreign = DomainCheck {
            signatures: vec![signature("mailer.net", DkimOutcome::Pass)],
            dmarc: Some(dmarc(DmarcOutcome::None, DmarcPolicy::None)),
        };
        let badge = checked_badge(&foreign);
        assert!(
            badge.full.starts_with("Signed by mailer.net"),
            "{}",
            badge.full
        );
        assert!(
            badge.full.contains("not the sender's domain"),
            "{}",
            badge.full
        );

        // Without a DMARC policy, the sender's own signature is named, not a foreign one.
        let both = DomainCheck {
            signatures: vec![
                signature("mailer.net", DkimOutcome::Pass),
                signature("example.com", DkimOutcome::Pass),
            ],
            dmarc: Some(dmarc(DmarcOutcome::None, DmarcPolicy::None)),
        };
        let badge = checked_badge(&both);
        assert_eq!(badge.full, "Signed by example.com");
        assert!(
            badge.tooltip.contains("sender's domain example.com"),
            "{}",
            badge.tooltip
        );

        let broken = DomainCheck {
            signatures: vec![signature("example.com", DkimOutcome::Fail)],
            dmarc: None,
        };
        assert_eq!(checked_badge(&broken).class, "status-badge bad");

        // No signature at all is ordinary: a quiet badge.
        let unsigned = DomainCheck {
            signatures: Vec::new(),
            dmarc: None,
        };
        let badge = checked_badge(&unsigned);
        assert_eq!(
            (badge.class, badge.label),
            ("status-badge muted", "No DKIM")
        );
    }

    /// The server's results: red as soon as one fails, green only when all pass.
    #[test]
    fn the_server_badge_is_coloured_by_its_results() {
        assert_eq!(server_class(&["pass", "pass"]), "status-badge good");
        assert_eq!(server_class(&["pass", "fail"]), "status-badge bad");
        assert_eq!(server_class(&["pass", "softfail"]), "status-badge neutral");
        assert_eq!(server_class(&[]), "status-badge neutral");
        assert_eq!(result_mark("pass"), "✓");
        assert_eq!(result_mark("fail"), "✗");
        assert_eq!(result_mark("none"), "none");
    }

    /// Mail from the user's own address shows the check only when it fails: a forgery of
    /// that address must not pass unseen, genuine own mail needs no badge.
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

    /// The DMARC note shows only when every aligned signature expired; the badge stays a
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
        assert_eq!(checked_badge(&only_expired).class, "status-badge bad");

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
