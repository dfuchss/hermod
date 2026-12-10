//! The `OpenPGP` verdict in the reader: a chip for the encryption and one for the signature
//! (green, yellow or red) whose details name the signer, the key and the reason.

use crate::format;
use crate::reader::Decryption;
use crate::state::Ui;
use hermod_protocol::{EncryptionSummary, MessageSecurity, SignatureLevel, SignatureSummary};
use leptos::prelude::*;
use leptos_icons::Icon;

/// The chips and, for mail that stays (partly) encrypted, a banner saying why.
#[component]
pub(crate) fn SecurityStatus(security: MessageSecurity, message: i64) -> impl IntoView {
    let MessageSecurity {
        signature,
        encryption,
    } = security;
    let shown = signature.is_some() || encryption != EncryptionSummary::None;
    shown.then(|| {
        view! {
            <div class="security">
                <div class="security-chips">
                    {encryption_chip(&encryption)}
                    {signature.map(|signature| view! { <SignatureChip signature /> })}
                </div>
                <EncryptionBanner encryption message />
            </div>
        }
    })
}

fn encryption_chip(encryption: &EncryptionSummary) -> Option<AnyView> {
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
    view! {
        <div class=level_class role="region" aria-label="Signature details">
            <p class="signature-reason">{signature.reason}</p>
            <dl class="key-facts">
                {signature.signer.map(|signer| view! { <dt>"Signer"</dt><dd>{signer}</dd> })}
                {signature.sender.map(|sender| view! { <dt>"Sender"</dt><dd>{sender}</dd> })}
                {signature.fingerprint.map(|fingerprint| view! {
                    <dt>"Key"</dt>
                    <dd class="fingerprint">{format::fingerprint(&fingerprint)}</dd>
                })}
                {signature.created.map(|created| view! {
                    <dt>"Signed"</dt>
                    <dd>{format::full_date(created, format::local_offset_seconds(created))}</dd>
                })}
            </dl>
        </div>
    }
}
