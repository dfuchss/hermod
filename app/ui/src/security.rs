//! The verdict in the reader, labelled `OpenPGP` or S/MIME: small badges on the sender line
//! for the encryption and the signature (green, yellow or red), whose details open under the
//! header and name the signer, the key or certificate (with its issuer, chain and revocation
//! check) and the reason; and whether the header fields were protected (RFC 9788), with a
//! warning when the outer ones differ.

use crate::format;
use crate::icon::Icon;
use crate::reader::Decryption;
use crate::state::Ui;
use hermod_protocol::{
    CertificateChain, CertificateStatus, EncryptionSummary, FromMismatch, HeaderProtectionSummary,
    MessageSecurity, ProtectionScheme, RevocationStatus, SignatureLevel, SignatureSummary,
};
use icondata::Icon as IconData;
use leptos::prelude::*;

/// The inside of a status badge in the reader's header: the icon, a short word and, if
/// given, the scheme as a tiny suffix for the eye; the `full` verdict for screen readers.
/// The short word is hidden from them, so the badge's name is the full verdict.
pub(crate) fn badge_content(
    icon: IconData,
    short: impl Into<String>,
    scheme: Option<ProtectionScheme>,
    full: String,
) -> impl IntoView {
    let short: String = short.into();
    view! {
        <Icon icon />
        <span aria-hidden="true">{short}</span>
        {scheme.map(|scheme| view! { <span class="badge-scheme" aria-hidden="true">{scheme.label()}</span> })}
        <span class="visually-hidden">{full}</span>
    }
}

/// The badges of the encryption, the signature and the protected header fields, for the
/// sender line; nothing for mail that is neither signed nor encrypted. A click on the
/// signature badge opens or closes its details (`signature_open`, shown by
/// [`SecurityNotes`]).
#[component]
pub(crate) fn SecurityBadges(
    security: MessageSecurity,
    header_protection: Option<HeaderProtectionSummary>,
    signature_open: RwSignal<bool>,
) -> impl IntoView {
    let MessageSecurity {
        encryption_scheme,
        signature,
        encryption,
        ..
    } = security;
    let shown = signature.is_some() || encryption != EncryptionSummary::None;
    shown.then(|| {
        // The scheme shows once: on the signature, or on the encryption if that differs.
        let encryption_suffix = encryption_scheme.filter(|scheme| {
            signature
                .as_ref()
                .is_none_or(|signature| signature.scheme != *scheme)
        });
        view! {
            <span class="security-badges" role="group" aria-label="Signature and encryption">
                {encryption_badge(&encryption, encryption_scheme, encryption_suffix)}
                {signature.map(|signature| signature_badge(&signature, signature_open))}
                {header_protection.as_ref().and_then(headers_badge)}
            </span>
        }
    })
}

/// What opens under the header: the signature's details while `signature_open`, a warning
/// when the protected sender differs, the header fields that differ outside, why the message
/// stays encrypted, and that decrypted content without integrity shows as text only.
#[component]
pub(crate) fn SecurityNotes(
    security: MessageSecurity,
    header_protection: Option<HeaderProtectionSummary>,
    signature_open: RwSignal<bool>,
    message: i64,
) -> impl IntoView {
    let MessageSecurity {
        encryption_scheme,
        signature,
        encryption,
        without_integrity,
    } = security;
    let (mismatch, changed) = header_protection.map_or_else(Default::default, |protection| {
        (protection.from_mismatch, protection.changed)
    });
    let details = signature.map(|signature| {
        let signature = StoredValue::new(signature);
        view! {
            <Show when=move || signature_open.get()>
                <SignatureDetails signature=signature.get_value() />
            </Show>
        }
    });
    view! {
        {details}
        {mismatch.map(|mismatch| view! { <SenderMismatch mismatch /> })}
        {(!changed.is_empty()).then(|| view! { <ChangedHeaders changed /> })}
        <EncryptionBanner encryption message />
        {without_integrity.then(|| view! { <TextOnly scheme=encryption_scheme /> })}
    }
}

/// That the subject and addresses shown are the protected ones.
fn headers_badge(protection: &HeaderProtectionSummary) -> Option<AnyView> {
    let (class, icon, label, tooltip) = if protection.encrypted {
        (
            "status-badge info",
            icondata::LuFileLock,
            "Subject encrypted",
            "The subject and addresses were encrypted with the message; others saw only [...]",
        )
    } else if protection.signed {
        (
            "status-badge muted",
            icondata::LuFileCheck,
            "Headers signed",
            "The subject and addresses shown are covered by the signature",
        )
    } else {
        return None;
    };
    Some(
        view! {
            <span class=class title=tooltip>
                {badge_content(icon, label, None, tooltip.to_owned())}
            </span>
        }
        .into_any(),
    )
}

/// The outer `From` is not the protected one: someone may have changed it on the way.
#[component]
fn SenderMismatch(mismatch: FromMismatch) -> impl IntoView {
    view! {
        <div class="banner warning" role="alert">
            <Icon icon=icondata::LuUserX />
            <div class="banner-text">
                <strong>"The sender does not match the protected sender"</strong>
                <p>
                    "The message says it is from "<b>{mismatch.outer}</b>", but its protected \
                     header names "<b>{mismatch.protected}</b>". Hermod shows the outer sender; \
                     treat the message with care."
                </p>
            </div>
        </div>
    }
}

/// Decrypted content without integrity protection is shown as plain text only.
#[component]
fn TextOnly(scheme: Option<ProtectionScheme>) -> impl IntoView {
    view! {
        <p class="security-note">
            <Icon icon=icondata::LuInfo />
            {text_only_note(scheme)}
        </p>
    }
}

/// Why the content is plain text, calmly: for S/MIME this is the usual case, because the
/// encryption almost every client (gpgsm too) sends cannot detect changes.
fn text_only_note(scheme: Option<ProtectionScheme>) -> &'static str {
    match scheme {
        Some(ProtectionScheme::Smime) => {
            "Shown as plain text, as usual for S/MIME: its common encryption cannot detect \
             changes on the way, so Hermod leaves out formatting, images and attachments, which \
             could leak the content (EFAIL). This does not mean the message was changed."
        }
        _ => {
            "Shown as plain text: this encryption cannot detect changes on the way, so Hermod \
             leaves out formatting, images and attachments, which could leak the content \
             (EFAIL). This does not mean the message was changed."
        }
    }
}

/// Header fields that differ outside; the protected version is shown.
#[component]
fn ChangedHeaders(changed: Vec<String>) -> impl IntoView {
    let fields = changed.join(", ");
    view! {
        <p class="security-note">
            <Icon icon=icondata::LuInfo />
            {format!(
                "{fields} outside the protected part differ; Hermod shows the protected version."
            )}
        </p>
    }
}

/// The encryption badge; `suffix` is the scheme shown on it (none when the signature badge
/// already shows it). The full verdict names the scheme either way.
fn encryption_badge(
    encryption: &EncryptionSummary,
    scheme: Option<ProtectionScheme>,
    suffix: Option<ProtectionScheme>,
) -> Option<AnyView> {
    let (class, icon, label, state, tooltip) = match encryption {
        EncryptionSummary::None => return None,
        EncryptionSummary::Decrypted => (
            "status-badge info",
            icondata::LuLock,
            "Encrypted",
            "decrypted for this view only",
            "Decrypted for this view only; the text is never stored",
        ),
        EncryptionSummary::Locked { .. } => (
            "status-badge muted",
            icondata::LuLockKeyhole,
            "Not decrypted",
            "not decrypted",
            "See below why",
        ),
        EncryptionSummary::NotAutomatic => (
            "status-badge muted",
            icondata::LuShieldEllipsis,
            "Partly encrypted",
            "parts not decrypted automatically",
            "Contains encrypted parts; they are not decrypted automatically",
        ),
    };
    let full = match scheme {
        Some(scheme) => format!("Encrypted with {}, {state}", scheme.label()),
        None => format!("Encrypted, {state}"),
    };
    Some(
        view! {
            <span class=class title=tooltip>
                {badge_content(icon, label, suffix, full)}
            </span>
        }
        .into_any(),
    )
}

/// Why the message is (partly) not shown; with only the passphrase missing, the Decrypt
/// button lets gpg ask for it.
#[component]
fn EncryptionBanner(encryption: EncryptionSummary, message: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let decryption = expect_context::<Decryption>();
    let (title, text, can_decrypt) = match encryption {
        EncryptionSummary::Locked {
            reason,
            needs_passphrase,
        } => ("This message is encrypted", reason, needs_passphrase),
        EncryptionSummary::NotAutomatic => (
            "Parts of this message are encrypted",
            "Hermod only decrypts messages that are encrypted as a whole, so no unencrypted \
             content can be smuggled into what you read. Open the encrypted part in another \
             client if you trust the sender."
                .to_owned(),
            false,
        ),
        EncryptionSummary::None | EncryptionSummary::Decrypted => return None,
    };
    Some(
        view! {
            <div class="banner" role="note">
                <Icon icon=icondata::LuLockKeyhole />
                <div class="banner-text">
                    <strong>{title}</strong>
                    <p>{text}</p>
                    {can_decrypt.then(|| view! {
                        <div class="banner-actions">
                            <button
                                type="button"
                                class="primary small"
                                disabled=decryption.busy
                                on:click=move |_| decryption.request(ui, message)
                            >
                                <Icon icon=icondata::LuKeyRound />
                                {move || if decryption.busy.get() {
                                    "Waiting for your passphrase…"
                                } else {
                                    "Decrypt"
                                }}
                            </button>
                        </div>
                    })}
                </div>
            </div>
        }
        .into_any(),
    )
}

/// The signature badge: green, yellow or red with its scheme; a click opens or closes the
/// details under the header. Its tooltip is the reason for the verdict, its name the full
/// verdict with the signer.
fn signature_badge(signature: &SignatureSummary, open: RwSignal<bool>) -> impl IntoView + use<> {
    let (class, icon, label, verdict) = match signature.level {
        SignatureLevel::Verified => (
            "status-badge good",
            icondata::LuShieldCheck,
            "Signed",
            "Verified",
        ),
        SignatureLevel::Warning => (
            "status-badge warning",
            icondata::LuShieldAlert,
            "Unverified",
            "Unverified",
        ),
        SignatureLevel::Invalid => (
            "status-badge bad",
            icondata::LuShieldX,
            "Bad signature",
            "Invalid",
        ),
    };
    // The address the verdict vouches for; else who signed.
    let signer = signature.sender.clone().or_else(|| {
        signature
            .signer
            .as_deref()
            .map(format::sender_name)
            .filter(|name| !name.is_empty())
    });
    let full = signature_name(verdict, signature.scheme, signer.as_deref());
    view! {
        <button
            type="button"
            class=class
            title=signature.reason.clone()
            aria-expanded=move || open.get().to_string()
            on:click=move |_| open.update(|open| *open = !*open)
        >
            {badge_content(icon, label, Some(signature.scheme), full)}
        </button>
    }
}

/// The signature badge's name for screen readers: the verdict, the scheme and the signer, as
/// in `Verified OpenPGP signature from ann@example.org`.
fn signature_name(verdict: &str, scheme: ProtectionScheme, signer: Option<&str>) -> String {
    let from = signer.map_or_else(String::new, |signer| format!(" from {signer}"));
    format!("{verdict} {} signature{from}", scheme.label())
}

#[component]
fn SignatureDetails(signature: SignatureSummary) -> impl IntoView {
    let level_class = match signature.level {
        SignatureLevel::Verified => "signature-details verified",
        SignatureLevel::Warning => "signature-details warning",
        SignatureLevel::Invalid => "signature-details invalid",
    };
    let key_label = match signature.scheme {
        ProtectionScheme::OpenPgp => "Key",
        ProtectionScheme::Smime => "Certificate",
    };
    view! {
        <div class=level_class role="region" aria-label="Signature details">
            <p class="signature-reason">{signature.reason}</p>
            <dl class="key-facts">
                <dt>"Scheme"</dt>
                <dd>{signature.scheme.label()}</dd>
                {signature.signer.map(|signer| view! { <dt>"Signer"</dt><dd>{signer}</dd> })}
                {signature.sender.map(|sender| view! { <dt>"Sender"</dt><dd>{sender}</dd> })}
                {signature.fingerprint.map(|fingerprint| view! {
                    <dt>{key_label}</dt>
                    <dd class="fingerprint">{format::fingerprint(&fingerprint)}</dd>
                })}
                {signature.certificate.map(|certificate| view! { <CertificateFacts certificate /> })}
                {signature.created.map(|created| view! {
                    <dt>"Signed"</dt>
                    <dd>{format::full_date(created, format::local_offset_seconds(created))}</dd>
                })}
            </dl>
        </div>
    }
}

/// Issuer, chain and revocation check of an S/MIME signer's certificate.
#[component]
fn CertificateFacts(certificate: CertificateStatus) -> impl IntoView {
    let (chain_class, chain) = match certificate.chain {
        CertificateChain::Trusted => ("fact-good", "Issued by a CA you trust"),
        CertificateChain::Untrusted => ("fact-warning", "Not issued by a CA you trust"),
        CertificateChain::Expired => ("fact-warning", "Expired"),
        CertificateChain::Revoked => ("fact-bad", "Revoked"),
        CertificateChain::Unchecked => ("fact-warning", "Not checked"),
    };
    let (revocation_class, revocation) = match certificate.revocation {
        RevocationStatus::Checked => ("", "Checked against the CA's revocation list".to_owned()),
        RevocationStatus::Off => (
            "",
            "Not checked (off unless turned on in the account's S/MIME settings, or no CRL to \
             check)"
                .to_owned(),
        ),
        RevocationStatus::Unavailable { reason } => {
            ("fact-warning", format!("Could not be checked: {reason}"))
        }
    };
    view! {
        {certificate.issuer.map(|issuer| view! { <dt>"Issuer"</dt><dd>{issuer}</dd> })}
        <dt>"Chain"</dt>
        <dd class=chain_class>{chain}</dd>
        <dt>"Revocation"</dt>
        <dd class=revocation_class>{revocation}</dd>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_signature_badge_names_the_verdict_scheme_and_signer() {
        assert_eq!(
            signature_name("Verified", ProtectionScheme::OpenPgp, Some("ann@b.org")),
            "Verified OpenPGP signature from ann@b.org"
        );
        assert_eq!(
            signature_name("Invalid", ProtectionScheme::Smime, None),
            "Invalid S/MIME signature"
        );
    }

    #[test]
    fn the_text_only_note_explains_calmly() {
        let smime = text_only_note(Some(ProtectionScheme::Smime));
        assert!(smime.contains("as usual for S/MIME"), "{smime}");
        for note in [smime, text_only_note(Some(ProtectionScheme::OpenPgp))] {
            assert!(note.starts_with("Shown as plain text"), "{note}");
            assert!(note.contains("attachments"), "{note}");
            assert!(
                note.contains("does not mean the message was changed"),
                "{note}"
            );
        }
    }
}
