//! Help: the `?` button in the sidebar footer with its menu (the keyboard shortcuts, the
//! documentation, the intro, About Hermod) and the About dialog.

use crate::api;
use crate::dialog::Modal;
use crate::folders::{focus_first, keep_in_window, menu_key};
use crate::icon::Icon;
use crate::state::{Dialog, Ui};
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;
use web_sys::HtmlElement;

/// The documentation, opened in the browser (after the usual confirmation of the address).
pub(crate) const DOCUMENTATION: &str = "https://github.com/dfuchss/hermod/blob/main/docs/Home.md";

/// The license Hermod is under.
const LICENSE: &str = "GPL-3.0-or-later";

/// The open help menu and the About dialog; provided by the app.
#[derive(Clone, Copy)]
pub(crate) struct Help {
    /// Where the open menu sits: its left edge and its distance from the window's bottom.
    menu: RwSignal<Option<(f64, f64)>>,
    about: RwSignal<bool>,
    /// The `?` button, which gets the focus back when the menu closes from the keyboard.
    opener: StoredValue<Option<HtmlElement>, LocalStorage>,
}

impl Help {
    pub(crate) fn provide() -> Self {
        let help = Self {
            menu: RwSignal::new(None),
            about: RwSignal::new(false),
            opener: StoredValue::new_local(None),
        };
        provide_context(help);
        help
    }

    /// Opens the menu above `button`.
    fn open_menu(self, button: HtmlElement) {
        let rect = button.get_bounding_client_rect();
        let height = web_sys::window()
            .and_then(|window| window.inner_height().ok())
            .and_then(|height| height.as_f64())
            .unwrap_or_default();
        self.menu
            .set(Some((rect.left(), height - rect.top() + 6.0)));
        self.opener.set_value(Some(button));
    }

    fn close_menu(self, restore_focus: bool) {
        self.menu.set(None);
        if restore_focus && let Some(opener) = self.opener.get_value() {
            let _ = opener.focus();
        }
    }
}

/// Opens the documentation in the browser.
pub(crate) fn open_documentation(ui: Ui) {
    leptos::task::spawn_local(async move {
        ui.report(api::open_url(DOCUMENTATION).await);
    });
}

/// The `?` button of the sidebar footer and its menu.
#[component]
pub(crate) fn HelpButton() -> impl IntoView {
    let help = expect_context::<Help>();
    let toggle = move |event: web_sys::MouseEvent| {
        if help.menu.with_untracked(Option::is_some) {
            help.close_menu(false);
        } else if let Some(button) = event
            .current_target()
            .and_then(|target| target.dyn_into::<HtmlElement>().ok())
        {
            help.open_menu(button);
        }
    };
    view! {
        <button
            class="icon-button tooltip-above help-button"
            class:active=move || help.menu.with(Option::is_some)
            aria-label="Help"
            data-tooltip="Help"
            aria-haspopup="menu"
            aria-expanded=move || help.menu.with(Option::is_some).to_string()
            on:click=toggle
        >
            <Icon icon=icondata::LuCircleHelp />
        </button>
        <Show when=move || help.menu.with(Option::is_some)>
            <div class="menu-backdrop" on:click=move |_| help.close_menu(false)></div>
            <HelpMenu />
        </Show>
    }
}

#[component]
fn HelpMenu() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let help = expect_context::<Help>();
    let intro = expect_context::<crate::intro::Intro>();
    let (left, bottom) = help.menu.get_untracked().unwrap_or_default();
    let node = NodeRef::<html::Div>::new();
    Effect::new(move |_| {
        if let Some(menu) = node.get() {
            keep_in_window(&menu);
            focus_first(&menu);
        }
    });
    let then = move |action: fn(Ui, Help, crate::intro::Intro)| {
        move |_: web_sys::MouseEvent| {
            help.close_menu(false);
            action(ui, help, intro);
        }
    };
    view! {
        <div class="context-menu help-menu" role="menu" aria-label="Help" node_ref=node
            style=format!("left: {left}px; bottom: {bottom}px")
            on:keydown=move |event| if menu_key(&event) { help.close_menu(true) }>
            <button role="menuitem" on:click=then(|ui, _, _| ui.dialog().set(Some(Dialog::Shortcuts)))>
                <Icon icon=icondata::LuKeyboard />"Keyboard shortcuts"<span class="menu-shortcut">"?"</span>
            </button>
            <button role="menuitem" on:click=then(|ui, _, _| open_documentation(ui))>
                <Icon icon=icondata::LuBookOpen />"Documentation"
                <span class="menu-shortcut"><Icon icon=icondata::LuExternalLink /></span>
            </button>
            <button role="menuitem" on:click=then(|_, _, intro| intro.start())>
                <Icon icon=icondata::LuSparkles />"Intro tour"
            </button>
            <hr class="menu-separator" />
            <button role="menuitem" on:click=then(|_, help, _| help.about.set(true))>
                <Icon icon=icondata::LuInfo />"About Hermod"
            </button>
        </div>
    }
}

/// Name, version and license of the app.
#[component]
pub(crate) fn AboutDialog() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let help = expect_context::<Help>();
    let info = LocalResource::new(api::app_info);
    let name = move || {
        info.get()
            .and_then(Result::ok)
            .map_or_else(|| "Hermod".to_owned(), |info| info.name)
    };
    let version = move || {
        info.get()
            .and_then(Result::ok)
            .map_or_default(|info| format!("Version {}", info.version))
    };
    let close = move || help.about.set(false);
    view! {
        <Modal open=help.about on_close=close class="about-dialog">
            <div class="dialog-body about">
                <img src=crate::sidebar::LOGO alt="" />
                <h3>{name}</h3>
                <p class="about-version tabular">{version}</p>
                <p class="about-text">"A personal mail client: offline first, private, with OpenPGP and S/MIME."</p>
                <p class="about-license">"Free software under the " <strong>{LICENSE}</strong> " license."</p>
                <div class="dialog-actions">
                    <button type="button" class="ghost" on:click=move |_| open_documentation(ui)>
                        <Icon icon=icondata::LuBookOpen />"Documentation"
                    </button>
                    <button type="button" class="primary" autofocus on:click=move |_| close()>"Close"</button>
                </div>
            </div>
        </Modal>
    }
}
