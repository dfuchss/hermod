//! The verdict in the reader, labelled `OpenPGP` or S/MIME: a chip for the encryption and one
//! for the signature (green, yellow or red) whose details name the signer, the key or
//! certificate (with its issuer, chain and revocation check) and the reason; and whether the
//! header fields were protected (RFC 9788), with a warning when the outer ones differ.

use crate::format;
use crate::icon::Icon;
use crate::reader::Decryption;
use crate::state::Ui;
use hermod_protocol::{
    CertificateChain, CertificateStatus, EncryptionSummary, FromMismatch, HeaderProtectionSummary,
    MessageSecurity, ProtectionScheme, RevocationStatus, SignatureLevel, SignatureSummary,
};
use leptos::prelude::*;

/// The chips and, for mail that stays (partly) encrypted, a banner saying why.
#[component]
pub(crate) fn SecurityStatus(
    security: MessageSecurity,
    header_protection: Option<HeaderProtectionSummary>,
    message: i64,
) -> impl IntoView {
    let MessageSecurity {
        encryption_scheme,
        signature,
        encryption,
        without_integrity,
    } = security;
    let shown = signature.is_some() || encryption != EncryptionSummary::None;
    shown.then(|| {
        let headers_chip = header_protection.as_ref().and_then(headers_chip);
        let (mismatch, changed) = header_protection.map_or_else(Default::default, |protection| {
            (protection.from_mismatch, protection.changed)
        });
        view! {
            <div class="security">
                <div class="security-chips">
                    {encryption_chip(&encryption, encryption_scheme)}
                    {signature.map(|signature| view! { <SignatureChip signature /> })}
                    {headers_chip}
                </div>
                {mismatch.map(|mismatch| view! { <SenderMismatch mismatch /> })}
                {(!changed.is_empty()).then(|| view! { <ChangedHeaders changed /> })}
                <EncryptionBanner encryption message />
                {without_integrity.then(|| view! { <TextOnly scheme=encryption_scheme /> })}
            </div>
        }
    })
}

/// That the subject and addresses shown are the protected ones.
fn headers_chip(protection: &HeaderProtectionSummary) -> Option<AnyView> {
    let (class, icon, label, tooltip) = if protection.encrypted {
        (
            "security-chip encrypted",
            icondata::LuFileLock,
            "Subject encrypted",
            "The subject and addresses were encrypted with the message; others saw only [...]",
        )
    } else if protection.signed {
        (
            "security-chip headers",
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
                <Icon icon />
                {label}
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

fn encryption_chip(
    encryption: &EncryptionSummary,
    scheme: Option<ProtectionScheme>,
) -> Option<AnyView> {
    let (class, icon, label, tooltip) = match encryption {
        EncryptionSummary::None => return None,
        EncryptionSummary::Decrypted => (
            "security-chip encrypted",
            icondata::LuLock,
            "Encrypted",
            "Decrypted for this view only; the text is never stored",
        ),
        EncryptionSummary::Locked { .. } => (
            "security-chip locked",
            icondata::LuLockKeyhole,
            "Encrypted · not decrypted",
            "See below why",
        ),
        EncryptionSummary::NotAutomatic => (
            "security-chip locked",
            icondata::LuShieldEllipsis,
            "Contains encrypted parts",
            "Not decrypted automatically",
        ),
    };
    Some(
        view! {
            <span class=class title=tooltip>
                <Icon icon />
                {label}
                {scheme.map(scheme_tag)}
            </span>
        }
        .into_any(),
    )
}

/// The small `OpenPGP` / `S/MIME` label inside a chip.
fn scheme_tag(scheme: ProtectionScheme) -> impl IntoView {
    view! { <span class="scheme-tag">{scheme.label()}</span> }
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

/// The signature chip; a click shows its details.
#[component]
fn SignatureChip(signature: SignatureSummary) -> impl IntoView {
    let expanded = RwSignal::new(false);
    let (class, icon, label) = match signature.level {
        SignatureLevel::Verified => (
            "security-chip verified",
            icondata::LuShieldCheck,
            "Verified signature",
        ),
        SignatureLevel::Warning => (
            "security-chip warning",
            icondata::LuShieldAlert,
            "Unverified signature",
        ),
        SignatureLevel::Invalid => (
            "security-chip invalid",
            icondata::LuShieldX,
            "Invalid signature",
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
    let details = StoredValue::new(signature.clone());
    view! {
        <button
            type="button"
            class=class
            aria-expanded=move || expanded.get().to_string()
            on:click=move |_| expanded.update(|open| *open = !*open)
        >
            <Icon icon />
            {label}
            {signer.map(|signer| view! { <span class="chip-detail">{format!("· {signer}")}</span> })}
            {scheme_tag(signature.scheme)}
            <span class="chevron"><Icon icon=icondata::LuChevronDown /></span>
        </button>
        <Show when=move || expanded.get()>
            <SignatureDetails signature=details.get_value() />
        </Show>
    }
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
    let (revocation_class, revocation, revocation_detail) = match certificate.revocation {
        RevocationStatus::Checked => ("", "Checked against the CA's revocation list", None),
        RevocationStatus::Off => (
            "",
            "Not checked (off unless turned on in the account's S/MIME settings, or no CRL to \
             check)",
            None,
        ),
        RevocationStatus::Unavailable { reason } => (
            "fact-warning",
            "Could not be checked (dirmngr unavailable)",
            Some(reason),
        ),
    };
    view! {
        {certificate.issuer.map(|issuer| view! { <dt>"Issuer"</dt><dd>{issuer}</dd> })}
        <dt>"Chain"</dt>
        <dd class=chain_class>{chain}</dd>
        <dt>"Revocation"</dt>
        <dd class=revocation_class title=revocation_detail>{revocation}</dd>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
