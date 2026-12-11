//! Remote images in the reader: the bar above the HTML that says they are blocked and offers
//! to load them once or always for the sender or its domain, and the list of those senders
//! ([`RemoteImageList`], for the settings). The backend fetches the images and sends them
//! inside the HTML; the page itself never loads anything remote.

use crate::state::Ui;
use crate::tauri::call;
use hermod_protocol::{
    DisplayMessage, RemoteImageLoad, RemoteImageRule, RemoteImageScope, RemoteImageSettings,
    RemoteImageState, RemoteImages,
};
use leptos::prelude::*;
use leptos_icons::Icon;
use serde::Serialize;

#[derive(Serialize)]
struct LoadArguments {
    id: i64,
    load: RemoteImageLoad,
}

#[derive(Serialize)]
struct AllowArguments<'a> {
    sender: &'a str,
    scope: RemoteImageScope,
}

#[derive(Serialize)]
struct RuleArguments<'a> {
    rule: &'a RemoteImageRule,
    allow: bool,
}

#[derive(Serialize)]
struct SettingsArguments {
    settings: RemoteImageSettings,
}

async fn load(id: i64, load: RemoteImageLoad) -> Result<DisplayMessage, String> {
    call("load_remote_images", LoadArguments { id, load }).await
}

async fn allow(sender: &str, scope: RemoteImageScope) -> Result<(), String> {
    call("allow_remote_images", AllowArguments { sender, scope }).await
}

pub(crate) async fn rules() -> Result<Vec<RemoteImageRule>, String> {
    call("remote_image_rules", ()).await
}

pub(crate) async fn set_rule(rule: &RemoteImageRule, allow: bool) -> Result<(), String> {
    call("set_remote_image_rule", RuleArguments { rule, allow }).await
}

pub(crate) async fn settings() -> Result<RemoteImageSettings, String> {
    call("remote_image_settings", ()).await
}

pub(crate) async fn set_settings(settings: RemoteImageSettings) -> Result<(), String> {
    call("set_remote_image_settings", SettingsArguments { settings }).await
}

/// The HTML of the open message and its remote images, replaced when they load.
#[derive(Clone, Copy)]
pub(crate) struct RemoteView {
    message: i64,
    pub html: RwSignal<String>,
    pub images: RwSignal<RemoteImages>,
    /// Loading is under way.
    busy: RwSignal<bool>,
    /// A listed sender's images were asked for once already.
    asked: RwSignal<bool>,
}

impl RemoteView {
    pub(crate) fn new(message: i64, html: String, images: RemoteImages) -> Self {
        Self {
            message,
            html: RwSignal::new(html),
            images: RwSignal::new(images),
            busy: RwSignal::new(false),
            asked: RwSignal::new(false),
        }
    }

    /// Loads the images as `how` asks and shows the message's HTML with them.
    fn load(self, ui: Ui, how: RemoteImageLoad) {
        if self.busy.get_untracked() {
            return;
        }
        self.busy.set(true);
        leptos::task::spawn_local(async move {
            let loaded = ui.report(load(self.message, how).await);
            // The user may have moved on meanwhile.
            if let Some(loaded) =
                loaded.filter(|_| ui.message.get_untracked() == Some(self.message))
            {
                let _ = self.html.try_set(loaded.sanitized_html.unwrap_or_default());
                let _ = self.images.try_set(loaded.remote_images);
            }
            let _ = self.busy.try_set(false);
        });
    }

    /// For a listed sender, loads the images the first time the HTML is shown.
    pub(crate) fn load_if_listed(self, ui: Ui) {
        let listed = self
            .images
            .with_untracked(|images| images.state == RemoteImageState::Listed);
        if listed && !self.asked.get_untracked() {
            self.asked.set(true);
            self.load(ui, RemoteImageLoad::Listed);
        }
    }
}

/// The bar above the HTML of a message with remote images: what is blocked and why, and the
/// ways to load them. Quiet once they are loaded.
#[component]
pub(crate) fn RemoteImagesBar(remote: RemoteView, sender: Option<String>) -> impl IntoView {
    let sender = StoredValue::new(sender.filter(|sender| sender.contains('@')));
    move || {
        let images = remote.images.get();
        let busy = remote.busy.get();
        let (tone, title, detail) = describe(images, busy)?;
        Some(view! {
            <div class=format!("remote-images {tone}") role="status" aria-busy=busy.to_string()>
                <span class="remote-images-icon">
                    <Icon icon=if images.state == RemoteImageState::Loaded {
                        icondata::LuImage
                    } else {
                        icondata::LuImageOff
                    } />
                </span>
                <div class="remote-images-text">
                    <strong>{title}</strong>
                    <span>{detail}</span>
                </div>
                <BarActions remote state=images.state busy sender=sender.get_value() />
            </div>
        })
    }
}

/// The bar's buttons: load once, put the sender or its domain on the list, see the list.
#[component]
fn BarActions(
    remote: RemoteView,
    state: RemoteImageState,
    busy: bool,
    sender: Option<String>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let offers_list = state == RemoteImageState::Blocked;
    let offers_load = !matches!(
        state,
        RemoteImageState::Loaded | RemoteImageState::Listed | RemoteImageState::Decrypted
    );
    let domain = sender
        .as_deref()
        .and_then(|address| address.rsplit_once('@'))
        .map(|(_, domain)| domain.to_owned())
        .filter(|_| offers_list);
    let sender = StoredValue::new(sender.filter(|_| offers_list));
    let always = move |scope: RemoteImageScope| {
        let Some(address) = sender.get_value() else {
            return;
        };
        remote.busy.set(true);
        leptos::task::spawn_local(async move {
            let allowed = ui.report(allow(&address, scope).await).is_some();
            let _ = remote.busy.try_set(false);
            if allowed {
                remote.load(ui, RemoteImageLoad::Listed);
            }
        });
    };
    view! {
        <div class="remote-images-actions">
            {offers_load.then(|| view! {
                <button
                    class="small"
                    disabled=busy
                    on:click=move |_| remote.load(ui, RemoteImageLoad::Once)
                >
                    "Load once"
                </button>
            })}
            {sender.with_value(Option::is_some).then(|| view! {
                <button
                    class="ghost small"
                    disabled=busy
                    on:click=move |_| always(RemoteImageScope::Sender)
                >
                    "Always for this sender"
                </button>
            })}
            {domain.map(|domain| view! {
                <button
                    class="ghost small"
                    disabled=busy
                    title=format!("Mail from anyone at {domain}")
                    on:click=move |_| always(RemoteImageScope::Domain)
                >
                    "Always for this domain"
                </button>
            })}
            <ManageList />
        </div>
    }
}

/// A button that opens the list of senders that load remote images (loaded when first
/// opened).
#[component]
fn ManageList() -> impl IntoView {
    let open = RwSignal::new(false);
    view! {
        <details class="html-choice remote-images-manage">
            <summary
                class="icon-button"
                aria-label="Senders that load remote images"
                data-tooltip="Senders…"
                on:click=move |_| open.set(true)
            >
                <Icon icon=icondata::LuSlidersHorizontal />
            </summary>
            <div class="html-choice-menu remote-images-menu" role="group" aria-label="Senders that load remote images">
                <p class="html-choice-title">"Load remote images for"</p>
                <Show when=move || open.get()>
                    <RemoteImageList />
                </Show>
            </div>
        </details>
    }
}

/// The bar's tone, title and detail; None when there is nothing to say.
fn describe(images: RemoteImages, busy: bool) -> Option<(&'static str, String, String)> {
    let count = images.count;
    let plural = if count == 1 { "image" } else { "images" };
    if busy {
        return Some((
            "quiet",
            "Loading remote images…".to_owned(),
            format!("{count} {plural}, fetched by Hermod without cookies or referrer"),
        ));
    }
    let tell = "Loading them tells the sender that you opened this message.";
    Some(match images.state {
        RemoteImageState::None => return None,
        RemoteImageState::Loaded if images.shown >= count => return None,
        RemoteImageState::Loaded => (
            "quiet",
            format!("{} of {count} remote {plural} shown", images.shown),
            "The others could not be fetched or are not plain pictures.".to_owned(),
        ),
        RemoteImageState::Blocked | RemoteImageState::Listed => (
            "",
            "Remote images blocked".to_owned(),
            format!("{count} {plural} from the web. {tell}"),
        ),
        RemoteImageState::Unverified => (
            "warning",
            "Remote images blocked: sender not verified".to_owned(),
            "You allowed this sender, but this message has no valid signature of its domain \
             (DKIM), so it may be forged."
                .to_owned(),
        ),
        RemoteImageState::Encrypted => (
            "",
            "Remote images blocked in encrypted mail".to_owned(),
            format!("Encrypted mail never loads them on its own. {tell}"),
        ),
        RemoteImageState::Decrypted => (
            "",
            "Remote images are never loaded in decrypted mail".to_owned(),
            "They could carry the decrypted text out to someone who changed the message on \
             the way, and would tell the sender you decrypted it."
                .to_owned(),
        ),
    })
}

/// The senders and domains whose mail loads remote images, each with a button to take it
/// off, and whether plain `http` is allowed. For the settings.
#[component]
pub(crate) fn RemoteImageList() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let listed = RwSignal::new(Vec::<RemoteImageRule>::new());
    let allow_http = RwSignal::new(false);
    leptos::task::spawn_local(async move {
        if let Some(found) = ui.report(rules().await) {
            let _ = listed.try_set(found);
        }
        if let Some(found) = ui.report(settings().await) {
            let _ = allow_http.try_set(found.allow_http);
        }
    });
    let toggle_http = move |checked: bool| {
        allow_http.set(checked);
        leptos::task::spawn_local(async move {
            ui.report(
                set_settings(RemoteImageSettings {
                    allow_http: checked,
                })
                .await,
            );
        });
    };
    view! {
        <section class="remote-image-list" aria-label="Remote images">
            <p class="hint">
                "Mail from these senders loads remote images on its own, if its domain is verified \
                 (DKIM). Encrypted mail never does."
            </p>
            <Show
                when=move || listed.with(|rules| !rules.is_empty())
                fallback=|| view! { <p class="remote-image-empty">"No senders yet."</p> }
            >
                <ul class="remote-image-rules">
                    <For
                        each=move || listed.get()
                        key=|rule| (rule.scope == RemoteImageScope::Domain, rule.value.clone())
                        children=move |rule| view! { <RuleRow rule listed /> }
                    />
                </ul>
            </Show>
            <label class="remote-image-http">
                <input
                    type="checkbox"
                    prop:checked=move || allow_http.get()
                    on:change=move |event| toggle_http(event_target_checked(&event))
                />
                <span>"Also load images over unencrypted http"</span>
            </label>
        </section>
    }
}

/// One sender or domain of the list, with a button that takes it off.
#[component]
fn RuleRow(rule: RemoteImageRule, listed: RwSignal<Vec<RemoteImageRule>>) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let label = match rule.scope {
        RemoteImageScope::Sender => rule.value.clone(),
        RemoteImageScope::Domain => format!("Anyone at {}", rule.value),
    };
    let remove_label = format!("Remove {label}");
    let rule = StoredValue::new(rule);
    let remove = move |_| {
        let rule = rule.get_value();
        leptos::task::spawn_local(async move {
            if ui.report(set_rule(&rule, false).await).is_some() {
                listed.update(|rules| rules.retain(|kept| *kept != rule));
            }
        });
    };
    view! {
        <li>
            <span class="ellipsis">{label}</span>
            <button class="icon-button" aria-label=remove_label data-tooltip="Remove" on:click=remove>
                <Icon icon=icondata::LuX />
            </button>
        </li>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn images(count: u32, shown: u32, state: RemoteImageState) -> RemoteImages {
        RemoteImages {
            count,
            shown,
            state,
        }
    }

    #[test]
    fn the_bar_says_why_images_are_blocked_and_stays_quiet_when_all_loaded() {
        assert!(describe(images(0, 0, RemoteImageState::None), false).is_none());
        assert!(describe(images(3, 3, RemoteImageState::Loaded), false).is_none());
        let (_, title, detail) = describe(images(1, 0, RemoteImageState::Blocked), false).unwrap();
        assert_eq!(title, "Remote images blocked");
        assert!(detail.starts_with("1 image from the web."), "{detail}");
        let (tone, title, _) = describe(images(2, 0, RemoteImageState::Unverified), false).unwrap();
        assert_eq!(tone, "warning");
        assert!(title.contains("not verified"));
        let (_, title, _) = describe(images(3, 2, RemoteImageState::Loaded), false).unwrap();
        assert_eq!(title, "2 of 3 remote images shown");
    }
}
