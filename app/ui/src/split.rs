//! The mail panes: the message list beside the reader (the columns layout), or above it with
//! a splitter between them (the stacked layout, Thunderbird's classic view). The splitter is
//! dragged with the pointer or moved with the arrow keys; the height is saved when it is let
//! go or the keys rest (`stacked_list_height`, saved on its own with the layout). The
//! stylesheet keeps the height between the minimums of both panes, so a smaller window never
//! hides either.

use crate::settings::{Settings, save_layout};
use crate::state::Ui;
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

/// The least height of the list above the reader (`--stack-list-min` in the stylesheet).
const MIN_LIST: i32 = 200;
/// The least height of the reader below the list (`--stack-reader-min` in the stylesheet).
const MIN_READER: i32 = 200;
/// How far an arrow key moves the splitter; with Shift, four times as far.
const KEY_STEP: i32 = 16;

/// The height being dragged, shared by the panes (which show it) and the message list (which
/// lays out its rows again).
#[derive(Clone, Copy)]
pub(crate) struct Split {
    dragged: RwSignal<Option<i32>>,
}

impl Split {
    /// The list height asked for above the reader: dragged now, else the saved one; None for
    /// the default share. Tracks the layout too, so a reader sees every change of the list's
    /// size that is not a window resize.
    pub(crate) fn list_height(self, settings: Settings) -> Option<i32> {
        if !settings.stacked() {
            return None;
        }
        self.dragged.get().or_else(|| {
            settings
                .general
                .with(|general| general.stacked_list_height)
                .and_then(|height| i32::try_from(height).ok())
        })
    }
}

/// The list height `wanted` within panes of `available` pixels: at least [`MIN_LIST`], and
/// leaving the reader [`MIN_READER`] where there is room for both.
fn clamp_height(wanted: i32, available: i32) -> i32 {
    wanted.min(available - MIN_READER).max(MIN_LIST)
}

/// The list and the reader, laid out by the mail layout setting. In the columns layout the
/// wrapper takes no box of its own: the panes stay columns of the app's grid.
#[component]
pub(crate) fn MailPanes(children: Children) -> impl IntoView {
    let settings = expect_context::<Settings>();
    let split = Split {
        dragged: RwSignal::new(None),
    };
    provide_context(split);
    let class = move || {
        if settings.stacked() {
            "mail-panes stacked"
        } else {
            "mail-panes"
        }
    };
    let style = move || {
        split
            .list_height(settings)
            .map_or_else(String::new, |height| format!("--stack-list-h: {height}px"))
    };
    view! { <div class=class style=style>{children()}</div> }
}

/// What the splitter measures: the list pane before it and the panes around it.
fn measure(splitter: &web_sys::Element) -> Option<(i32, i32)> {
    let list = splitter.previous_element_sibling()?;
    let panes = splitter.parent_element()?;
    let list = list.dyn_into::<web_sys::HtmlElement>().ok()?;
    let splitter = splitter.clone().dyn_into::<web_sys::HtmlElement>().ok()?;
    Some((
        list.offset_height(),
        panes.client_height() - splitter.offset_height(),
    ))
}

/// The splitter's element from one of its events.
fn splitter_of(event: &web_sys::Event) -> Option<web_sys::Element> {
    event
        .current_target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
}

/// Where a drag started: the pointer's y and the list's height then, and the room there is.
#[derive(Clone, Copy)]
struct Drag {
    y: i32,
    height: i32,
    available: i32,
}

/// The height the key asks for, from `height` in panes of `available` pixels.
fn keyed_height(key: &str, shift: bool, height: i32, available: i32) -> Option<i32> {
    let step = if shift { 4 * KEY_STEP } else { KEY_STEP };
    let wanted = match key {
        "ArrowUp" => height - step,
        "ArrowDown" => height + step,
        "Home" => MIN_LIST,
        "End" => available,
        _ => return None,
    };
    Some(clamp_height(wanted, available))
}

/// How long the arrow keys rest before their height is saved: holding a key saves once.
const KEY_SAVE_DELAY_MS: u32 = 400;

/// Saves the list height (None: back to the default share); nothing when it is the saved one.
fn save(ui: Ui, settings: Settings, height: Option<i32>) {
    let height = height.and_then(|height| u32::try_from(height).ok());
    save_layout(ui, settings, |general| {
        general.stacked_list_height = height;
    });
}

/// What the splitter needs in its handlers.
#[derive(Clone, Copy)]
struct Bar {
    ui: Ui,
    settings: Settings,
    split: Split,
    drag: StoredValue<Option<Drag>>,
    /// Counts the key presses, so only the last of a run saves.
    keys: StoredValue<u32>,
    /// What assistive technology reads: the list's height and the most it can have.
    value: RwSignal<(i32, i32)>,
    node: NodeRef<html::Div>,
}

impl Bar {
    /// Reads the list's height and the room there is again.
    fn refresh(self) {
        let Some(Some(splitter)) = self.node.try_get_untracked() else {
            return;
        };
        if let Some((height, available)) = measure(&splitter) {
            let _ = self
                .value
                .try_set((height, (available - MIN_READER).max(MIN_LIST)));
        }
    }

    /// Measures again once the panes have their new size.
    fn refresh_later(self) {
        request_animation_frame(move || self.refresh());
    }

    fn pointer_down(self, event: &web_sys::PointerEvent) {
        let Some(splitter) = splitter_of(event) else {
            return;
        };
        if event.button() != 0 {
            return;
        }
        let Some((height, available)) = measure(&splitter) else {
            return;
        };
        event.prevent_default();
        let _ = splitter.set_pointer_capture(event.pointer_id());
        if let Ok(element) = splitter.dyn_into::<web_sys::HtmlElement>() {
            let _ = element.focus();
        }
        self.drag.set_value(Some(Drag {
            y: event.client_y(),
            height,
            available,
        }));
    }

    /// Follows the pointer; a click that does not move fixes no height.
    fn pointer_move(self, event: &web_sys::PointerEvent) {
        let Some(start) = self.drag.get_value() else {
            return;
        };
        let height = clamp_height(start.height + event.client_y() - start.y, start.available);
        if height != start.height || self.split.dragged.get_untracked().is_some() {
            self.split.dragged.set(Some(height));
        }
    }

    fn pointer_up(self) {
        if self.drag.get_value().is_none() {
            return;
        }
        self.drag.set_value(None);
        if let Some(height) = self.split.dragged.get_untracked() {
            save(self.ui, self.settings, Some(height));
            self.split.dragged.set(None);
        }
        self.refresh_later();
    }

    /// Moves the splitter at once and saves after the keys rest.
    fn key_down(self, event: &web_sys::KeyboardEvent) {
        let Some(splitter) = splitter_of(event) else {
            return;
        };
        let Some((measured, available)) = measure(&splitter) else {
            return;
        };
        // Keys pressed in a quick run go on from the last one's height, laid out or not.
        let height = self.split.dragged.get_untracked().unwrap_or(measured);
        let Some(height) = keyed_height(&event.key(), event.shift_key(), height, available) else {
            return;
        };
        // Handled: the list's own arrow keys must not move the selection as well.
        event.prevent_default();
        self.split.dragged.set(Some(height));
        self.keys.update_value(|keys| *keys += 1);
        let press = self.keys.get_value();
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(KEY_SAVE_DELAY_MS).await;
            if self.keys.try_get_value() != Some(press) {
                return;
            }
            if let Some(Some(height)) = self.split.dragged.try_get_untracked() {
                save(self.ui, self.settings, Some(height));
                let _ = self.split.dragged.try_set(None);
            }
            self.refresh_later();
        });
        self.refresh_later();
    }

    /// The splitter goes (another screen, the columns layout): a height still moving or
    /// waiting for the keys to rest is saved now, and the panes show the saved one.
    fn flush(self) {
        let _ = self.keys.try_update_value(|keys| *keys += 1);
        let _ = self.drag.try_set_value(None);
        if let Some(Some(height)) = self.split.dragged.try_get_untracked() {
            save(self.ui, self.settings, Some(height));
            let _ = self.split.dragged.try_set(None);
        }
    }

    fn reset(self) {
        // A key save still waiting would fix a height again.
        self.keys.update_value(|keys| *keys += 1);
        self.split.dragged.set(None);
        save(self.ui, self.settings, None);
        self.refresh_later();
    }
}

/// The bar between the list and the reader in the stacked layout; nothing in the columns
/// layout. A double click gives the list its default share again.
#[component]
pub(crate) fn Splitter() -> impl IntoView {
    let settings = expect_context::<Settings>();
    let bar = Bar {
        ui: expect_context::<Ui>(),
        settings,
        split: expect_context::<Split>(),
        drag: StoredValue::new(None),
        keys: StoredValue::new(0),
        value: RwSignal::new((MIN_LIST, MIN_LIST)),
        node: NodeRef::new(),
    };
    // The values follow the list's size: a new height, layout or window size.
    Effect::new(move |_| {
        let _height = bar.split.list_height(settings);
        bar.refresh_later();
    });
    let resize = window_event_listener(leptos::ev::resize, move |_| bar.refresh());
    on_cleanup(move || {
        resize.remove();
        bar.flush();
    });
    let dragged = bar.split.dragged;
    let value = bar.value;
    move || {
        settings.stacked().then(|| {
            view! {
                <div
                    class="splitter"
                    node_ref=bar.node
                    role="separator"
                    tabindex="0"
                    aria-orientation="horizontal"
                    aria-label="Message list height"
                    aria-valuemin=MIN_LIST
                    aria-valuemax=move || value.get().1
                    aria-valuenow=move || dragged.get().unwrap_or_else(|| value.get().0)
                    title="Drag to resize; double-click for the default height"
                    on:pointerdown=move |event| bar.pointer_down(&event)
                    on:pointermove=move |event| bar.pointer_move(&event)
                    on:pointerup=move |_| bar.pointer_up()
                    on:pointercancel=move |_| bar.pointer_up()
                    on:keydown=move |event| bar.key_down(&event)
                    on:dblclick=move |_| bar.reset()
                ></div>
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_keeps_its_minimum_and_leaves_the_reader_room() {
        assert_eq!(clamp_height(300, 800), 300);
        assert_eq!(clamp_height(50, 800), MIN_LIST);
        assert_eq!(clamp_height(700, 800), 800 - MIN_READER);
        // Too little room for both: the list keeps its minimum.
        assert_eq!(clamp_height(300, 300), MIN_LIST);
    }

    #[test]
    fn keys_move_the_splitter_in_steps_and_to_the_ends() {
        assert_eq!(
            keyed_height("ArrowUp", false, 300, 800),
            Some(300 - KEY_STEP)
        );
        assert_eq!(
            keyed_height("ArrowDown", true, 300, 800),
            Some(300 + 4 * KEY_STEP)
        );
        assert_eq!(keyed_height("Home", false, 300, 800), Some(MIN_LIST));
        assert_eq!(keyed_height("End", false, 300, 800), Some(800 - MIN_READER));
        assert_eq!(keyed_height("j", false, 300, 800), None);
    }
}
