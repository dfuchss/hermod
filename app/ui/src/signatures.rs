//! Named plain-text signatures: the Signatures section of the settings (add, rename, edit,
//! delete) and which signature a compose window's text carries (the picker, the identity's
//! default). The signature block is placed and found by [`hermod_protocol::swap_signature`],
//! the same as the backend's for replies, so either finds the other's block.

use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use crate::tauri::call;
use hermod_protocol::{AccountSummary, Identity, Signature, SignaturePosition, swap_signature};
use leptos::prelude::*;
use serde::Serialize;

/// The named signatures, from the backend.
pub(crate) async fn load() -> Result<Vec<Signature>, String> {
    call("signatures", ()).await
}

/// Saves the signatures; answers them as saved (new ones with their ids).
async fn save(signatures: &[Signature]) -> Result<Vec<Signature>, String> {
    #[derive(Serialize)]
    struct Arguments<'a> {
        signatures: &'a [Signature],
    }
    call("set_signatures", Arguments { signatures }).await
}

/// The settings section listing the signatures, each with its name and text.
#[component]
pub(crate) fn SignaturesSection() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let rows = RwSignal::new(Vec::<Signature>::new());
    let error = RwSignal::new(None::<String>);
    leptos::task::spawn_local(async move {
        match load().await {
            Ok(signatures) => rows.set(signatures),
            Err(message) => error.set(Some(message)),
        }
    });
    let save_all = move |_| {
        let signatures = rows.get_untracked();
        leptos::task::spawn_local(async move {
            match save(&signatures).await {
                Ok(saved) => {
                    error.set(None);
                    rows.set(saved);
                    // The compose windows and the identities read them with the accounts.
                    ui.load_accounts().await;
                    ui.notify(NoticeKind::Info, "Signatures saved");
                }
                Err(message) => error.set(Some(message)),
            }
        });
    };
    view! {
        <h2>"Signatures"</h2>
        <p class="hint">"Plain text, inserted under “-- ” exactly as written. Choose which one each address uses under Identities; the compose window can switch it for a single message."</p>
        <div class="identity-list">
            {move || (0..rows.with(Vec::len)).map(|index| view! { <SignatureCard rows index /> }).collect_view()}
            <Show when=move || rows.with(Vec::is_empty)>
                <p class="hint">"No signatures yet."</p>
            </Show>
        </div>
        {move || error.get().map(|message| view! { <p class="form-error" role="alert"><Icon icon=icondata::LuCircleAlert />{message}</p> })}
        <div class="settings-actions">
            <button type="button" on:click=move |_| rows.update(|rows| rows.push(Signature::default()))>
                <Icon icon=icondata::LuPlus />"Add signature"
            </button>
            <button type="button" class="primary" on:click=save_all>"Save signatures"</button>
        </div>
    }
}

#[component]
fn SignatureCard(rows: RwSignal<Vec<Signature>>, index: usize) -> impl IntoView {
    let field = move |read: fn(&Signature) -> String| {
        move || rows.with(|rows| rows.get(index).map_or_default(read))
    };
    let edit = move |write: fn(&mut Signature, String)| {
        move |event: leptos::ev::Event| {
            let value = event_target_value(&event);
            rows.update(|rows| {
                if let Some(signature) = rows.get_mut(index) {
                    write(signature, value);
                }
            });
        }
    };
    view! {
        <div class="identity-card signature-card form">
            <label>"Name" <input required placeholder="Work" prop:value=field(|s| s.name.clone()) on:input=edit(|s, v| s.name = v) /></label>
            <label>"Text"
                <textarea rows="3" placeholder="Ada Lovelace · Analytical Engines Ltd." prop:value=field(|s| s.text.clone()) on:input=edit(|s, v| s.text = v)></textarea>
            </label>
            <div class="identity-footer">
                <span></span>
                <button type="button" class="danger-text" on:click=move |_| rows.update(|rows| { if index < rows.len() { rows.remove(index); } })>"Delete"</button>
            </div>
        </div>
    }
}

/// A picker of a signature for an identity: none or one of `signatures`.
#[component]
pub(crate) fn SignatureSelect(
    label: &'static str,
    signatures: Signal<Vec<Signature>>,
    chosen: Signal<Option<String>>,
    on_choose: Callback<Option<String>>,
) -> impl IntoView {
    view! {
        <label>{label}
            <select on:change=move |event| {
                let value = event_target_value(&event);
                on_choose.run((!value.is_empty()).then_some(value));
            }>
                <option value="" selected=move || chosen.with(Option::is_none)>"No signature"</option>
                {move || signatures.get().into_iter().map(|signature| {
                    let id = signature.id.clone();
                    view! { <option value=signature.id selected=move || chosen.with(|c| c.as_deref() == Some(id.as_str()))>{signature.name}</option> }
                }).collect_view()}
            </select>
        </label>
    }
}

/// The identity of `account` with address `from` (None: its default).
fn find_identity<'a>(
    accounts: &'a [AccountSummary],
    account: &str,
    from: Option<&str>,
) -> Option<&'a Identity> {
    accounts
        .iter()
        .find(|summary| summary.id == account)?
        .identities
        .iter()
        .find(|identity| {
            from.map_or(identity.default, |from| {
                identity.email.eq_ignore_ascii_case(from)
            })
        })
}

/// The id of the signature mail from the identity starts with: its reply signature for an
/// answer, else its signature for new mail.
pub(crate) fn default_signature(
    accounts: &[AccountSummary],
    account: &str,
    from: Option<&str>,
    answering: bool,
) -> Option<String> {
    let identity = find_identity(accounts, account, from)?;
    if answering {
        identity.reply_signature.clone()
    } else {
        identity.new_mail_signature.clone()
    }
}

/// The signatures the compose window offers, and where one goes in an answer.
pub(crate) fn offered(accounts: &[AccountSummary]) -> (Vec<Signature>, SignaturePosition) {
    accounts
        .iter()
        .find(|account| !account.signatures.is_empty())
        .map_or_default(|account| (account.signatures.clone(), account.signature_position))
}

fn text_of<'a>(signatures: &'a [Signature], id: Option<&str>) -> Option<&'a str> {
    let id = id?;
    signatures
        .iter()
        .find(|signature| signature.id == id)
        .map(|signature| signature.text.as_str())
}

/// The signature whose block `body` carries: `expected` if it does, else the first that does.
pub(crate) fn signature_in(
    signatures: &[Signature],
    body: &str,
    expected: Option<&str>,
) -> Option<String> {
    let carried =
        |signature: &&Signature| hermod_protocol::carries_signature(body, &signature.text);
    let expected = signatures
        .iter()
        .find(|signature| Some(signature.id.as_str()) == expected);
    expected
        .filter(carried)
        .or_else(|| signatures.iter().find(carried))
        .map(|signature| signature.id.clone())
}

/// `body` with the block of signature `old` replaced by that of `new` (ids; None: none).
pub(crate) fn switch(
    body: &str,
    signatures: &[Signature],
    old: Option<&str>,
    new: Option<&str>,
    position: SignaturePosition,
) -> String {
    swap_signature(
        body,
        text_of(signatures, old),
        text_of(signatures, new),
        position,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn signature(id: &str, text: &str) -> Signature {
        Signature {
            id: id.to_owned(),
            name: id.to_uppercase(),
            text: text.to_owned(),
        }
    }

    fn account(identities: Vec<Identity>) -> AccountSummary {
        AccountSummary {
            id: "work".to_owned(),
            username: "robin".to_owned(),
            host: "imap.example.org".to_owned(),
            sender: Some("robin@example.org".to_owned()),
            sender_name: None,
            pop3: false,
            insecure_local_test: false,
            identities,
            signatures: vec![signature("s1", "Ada")],
            signature_position: SignaturePosition::AboveQuote,
        }
    }

    #[test]
    fn the_identity_decides_the_default_for_new_mail_and_answers() {
        let identities = vec![
            Identity {
                email: "robin@example.org".to_owned(),
                new_mail_signature: Some("s1".to_owned()),
                default: true,
                ..Identity::default()
            },
            Identity {
                email: "sales@example.org".to_owned(),
                reply_signature: Some("s2".to_owned()),
                ..Identity::default()
            },
        ];
        let accounts = [account(identities)];
        let pick = |from, answering| default_signature(&accounts, "work", from, answering);
        assert_eq!(pick(None, false).as_deref(), Some("s1"));
        assert_eq!(pick(None, true), None);
        assert_eq!(pick(Some("Sales@example.org"), true).as_deref(), Some("s2"));
        assert_eq!(pick(Some("sales@example.org"), false), None);
        assert_eq!(default_signature(&accounts, "other", None, false), None);
        let (signatures, position) = offered(&accounts);
        assert_eq!(signatures.len(), 1);
        assert_eq!(position, SignaturePosition::AboveQuote);
    }

    #[test]
    fn switching_replaces_the_block_and_keeps_the_text() {
        let signatures = [signature("s1", "Ada\n*Lovelace*"), signature("s2", "Bo")];
        let below = SignaturePosition::BelowQuote;
        let body = switch("", &signatures, None, Some("s1"), below);
        assert_eq!(body, "\n\n-- \nAda  \n\\*Lovelace\\*\n");
        assert_eq!(
            signature_in(&signatures, &body, None).as_deref(),
            Some("s1")
        );
        let typed = format!("Hi Bob{body}");
        let swapped = switch(&typed, &signatures, Some("s1"), Some("s2"), below);
        assert_eq!(swapped, "Hi Bob\n\n-- \nBo\n");
        assert_eq!(
            switch(&swapped, &signatures, Some("s2"), None, below),
            "Hi Bob\n"
        );
        assert_eq!(signature_in(&signatures, "Hi Bob\n", Some("s2")), None);
        // Only a whole block counts: "Ada" is not "Adam".
        let signatures = [signature("s1", "Ada"), signature("s2", "Adam")];
        assert_eq!(
            signature_in(&signatures, "Hi\n\n-- \nAdam\n", Some("s1")).as_deref(),
            Some("s2")
        );
        assert_eq!(
            signature_in(&signatures[..1], "Hi\n\n-- \nAdam\n", None),
            None
        );
        // An unknown id is no signature.
        assert_eq!(switch("Hi", &signatures, None, Some("gone"), below), "Hi");
    }
}
