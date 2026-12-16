//! The splitter on the sidebar's right edge: dragged with the pointer or moved with the arrow
//! keys, a double click gives the default width back. The width is saved when the splitter is
//! let go or the keys rest (`sidebar_width`, saved on its own with the mail layout). The
//! stylesheet keeps the width between its minimum and maximum and leaves the list and the
//! reader their room, so a smaller window never hides a pane.

use crate::settings::{Settings, save_layout};
use crate::state::Ui;
use leptos::html;
use leptos::prelude::*;
use wasm_bindgen::JsCast;

/// The least width of the sidebar (`--sidebar-min` in the stylesheet).
const MIN_WIDTH: i32 = 160;
/// The most width of the sidebar (`--sidebar-max` in the stylesheet).
const MAX_WIDTH: i32 = 480;
/// The room the list and the reader keep beside the sidebar (`--list-w` and
/// `--reader-min` in the stylesheet).
const READER_MIN: i32 = 320;
/// How far an arrow key moves the splitter; with Shift, four times as far.
const KEY_STEP: i32 = 16;
/// How long the arrow keys rest before the width is saved: holding a key saves once.
const KEY_SAVE_DELAY_MS: u32 = 400;

/// The width being dragged, shared by the app frame (which shows it) and the splitter.
#[derive(Clone, Copy)]
pub(crate) struct SidebarSplit {
    dragged: RwSignal<Option<i32>>,
}

impl SidebarSplit {
    pub(crate) fn provide() -> Self {
        let split = Self {
            dragged: RwSignal::new(None),
        };
        provide_context(split);
        split
    }

    /// The style of the app frame: the width asked for (dragged now, else the saved one);
    /// nothing for the default width.
    pub(crate) fn style(self, settings: Settings) -> String {
        self.dragged
            .get()
            .or_else(|| {
                settings
                    .general
                    .with(|general| general.sidebar_width)
                    .and_then(|width| i32::try_from(width).ok())
            })
            .map_or_else(String::new, |width| format!("--sidebar-w: {width}px"))
    }
}

/// The width of the message list column in a window of `window` pixels (`--list-w`).
fn list_column(window: i32) -> i32 {
    if window <= 1100 {
        280
    } else {
        (window * 3 / 10).clamp(300, 420)
    }
}

/// The most width the sidebar can have in panes of `panes` pixels in a window of `window`.
fn max_width(panes: i32, window: i32) -> i32 {
    MAX_WIDTH
        .min(panes - list_column(window) - READER_MIN)
        .max(MIN_WIDTH)
}

/// The sidebar width `wanted` within `max`.
fn clamp_width(wanted: i32, max: i32) -> i32 {
    wanted.min(max).max(MIN_WIDTH)
}

/// The width the key asks for, from `width` with at most `max`.
fn keyed_width(key: &str, shift: bool, width: i32, max: i32) -> Option<i32> {
    let step = if shift { 4 * KEY_STEP } else { KEY_STEP };
    let wanted = match key {
        "ArrowLeft" => width - step,
        "ArrowRight" => width + step,
        "Home" => MIN_WIDTH,
        "End" => max,
        _ => return None,
    };
    Some(clamp_width(wanted, max))
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "a window width in CSS pixels, far below i32::MAX; the cast saturates anyway"
)]
fn window_width() -> i32 {
    web_sys::window()
        .and_then(|window| window.inner_width().ok())
        .and_then(|width| width.as_f64())
        .map_or(1280, |width| width as i32)
}

/// What the splitter measures: the sidebar before it and the most width it can have.
fn measure(splitter: &web_sys::Element) -> Option<(i32, i32)> {
    let sidebar = splitter
        .previous_element_sibling()?
        .dyn_into::<web_sys::HtmlElement>()
        .ok()?;
    let panes = splitter.parent_element()?;
    Some((
        sidebar.offset_width(),
        max_width(panes.client_width(), window_width()),
    ))
}

/// The splitter's element from one of its events.
fn splitter_of(event: &web_sys::Event) -> Option<web_sys::Element> {
    event
        .current_target()
        .and_then(|target| target.dyn_into::<web_sys::Element>().ok())
}

/// Saves the width (None: back to the default); nothing when it is the saved one.
fn save(ui: Ui, settings: Settings, width: Option<i32>) {
    let width = width.and_then(|width| u32::try_from(width).ok());
    save_layout(ui, settings, |general| general.sidebar_width = width);
}

/// Where a drag started: the pointer's x and the sidebar's width then, and the most it can have.
#[derive(Clone, Copy)]
struct Drag {
    x: i32,
    width: i32,
    max: i32,
}

/// What the splitter needs in its handlers.
#[derive(Clone, Copy)]
struct Bar {
    ui: Ui,
    settings: Settings,
    split: SidebarSplit,
    drag: StoredValue<Option<Drag>>,
    /// Counts the key presses, so only the last of a run saves.
    keys: StoredValue<u32>,
    /// What assistive technology reads: the sidebar's width and the most it can have.
    value: RwSignal<(i32, i32)>,
    node: NodeRef<html::Div>,
}

impl Bar {
    /// Reads the sidebar's width and the room there is again.
    fn refresh(self) {
        let Some(Some(splitter)) = self.node.try_get_untracked() else {
            return;
        };
        if let Some(value) = measure(&splitter) {
            let _ = self.value.try_set(value);
        }
    }

    /// Measures again once the frame has its new size.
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
        let Some((width, max)) = measure(&splitter) else {
            return;
        };
        event.prevent_default();
        let _ = splitter.set_pointer_capture(event.pointer_id());
        if let Ok(element) = splitter.dyn_into::<web_sys::HtmlElement>() {
            let _ = element.focus();
        }
        self.drag.set_value(Some(Drag {
            x: event.client_x(),
            width,
            max,
        }));
    }

    /// Follows the pointer; a click that does not move fixes no width.
    fn pointer_move(self, event: &web_sys::PointerEvent) {
        let Some(start) = self.drag.get_value() else {
            return;
        };
        let width = clamp_width(start.width + event.client_x() - start.x, start.max);
        if width != start.width || self.split.dragged.get_untracked().is_some() {
            self.split.dragged.set(Some(width));
        }
    }

    fn pointer_up(self) {
        if self.drag.get_value().is_none() {
            return;
        }
        self.drag.set_value(None);
        if let Some(width) = self.split.dragged.get_untracked() {
            save(self.ui, self.settings, Some(width));
            self.split.dragged.set(None);
        }
        self.refresh_later();
    }

    /// Moves the splitter at once and saves after the keys rest.
    fn key_down(self, event: &web_sys::KeyboardEvent) {
        let Some(splitter) = splitter_of(event) else {
            return;
        };
        let Some((measured, max)) = measure(&splitter) else {
            return;
        };
        // Keys pressed in a quick run go on from the last one's width, laid out or not.
        let width = self.split.dragged.get_untracked().unwrap_or(measured);
        let Some(width) = keyed_width(&event.key(), event.shift_key(), width, max) else {
            return;
        };
        event.prevent_default();
        self.split.dragged.set(Some(width));
        self.keys.update_value(|keys| *keys += 1);
        let press = self.keys.get_value();
        leptos::task::spawn_local(async move {
            gloo_timers::future::TimeoutFuture::new(KEY_SAVE_DELAY_MS).await;
            if self.keys.try_get_value() != Some(press) {
                return;
            }
            if let Some(Some(width)) = self.split.dragged.try_get_untracked() {
                save(self.ui, self.settings, Some(width));
                let _ = self.split.dragged.try_set(None);
            }
            self.refresh_later();
        });
        self.refresh_later();
    }

    /// The splitter goes (the welcome screen): a width still moving or waiting for the keys
    /// to rest is saved now.
    fn flush(self) {
        let _ = self.keys.try_update_value(|keys| *keys += 1);
        let _ = self.drag.try_set_value(None);
        if let Some(Some(width)) = self.split.dragged.try_get_untracked() {
            save(self.ui, self.settings, Some(width));
            let _ = self.split.dragged.try_set(None);
        }
    }

    fn reset(self) {
        // A key save still waiting would fix a width again.
        self.keys.update_value(|keys| *keys += 1);
        self.split.dragged.set(None);
        save(self.ui, self.settings, None);
        self.refresh_later();
    }
}

/// The grip on the sidebar's right edge. A double click gives the sidebar its default width.
#[component]
pub(crate) fn SidebarSplitter() -> impl IntoView {
    let settings = expect_context::<Settings>();
    let bar = Bar {
        ui: expect_context::<Ui>(),
        settings,
        split: expect_context::<SidebarSplit>(),
        drag: StoredValue::new(None),
        keys: StoredValue::new(0),
        value: RwSignal::new((MIN_WIDTH, MAX_WIDTH)),
        node: NodeRef::new(),
    };
    // The values follow the sidebar's size: a new width, or a window size.
    Effect::new(move |_| {
        let _style = bar.split.style(settings);
        bar.refresh_later();
    });
    let resize = window_event_listener(leptos::ev::resize, move |_| bar.refresh());
    on_cleanup(move || {
        resize.remove();
        bar.flush();
    });
    let dragged = bar.split.dragged;
    let value = bar.value;
    view! {
        <div
            class="sidebar-splitter"
            node_ref=bar.node
            role="separator"
            tabindex="0"
            aria-orientation="vertical"
            aria-label="Sidebar width"
            aria-valuemin=MIN_WIDTH
            aria-valuemax=move || value.get().1
            aria-valuenow=move || dragged.get().unwrap_or_else(|| value.get().0)
            title="Drag to resize; double-click for the default width"
            on:pointerdown=move |event| bar.pointer_down(&event)
            on:pointermove=move |event| bar.pointer_move(&event)
            on:pointerup=move |_| bar.pointer_up()
            on:pointercancel=move |_| bar.pointer_up()
            on:keydown=move |event| bar.key_down(&event)
            on:dblclick=move |_| bar.reset()
        ></div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sidebar_keeps_its_limits_and_leaves_the_list_and_reader_room() {
        assert_eq!(clamp_width(300, 480), 300);
        assert_eq!(clamp_width(50, 480), MIN_WIDTH);
        assert_eq!(clamp_width(900, 480), 480);
        // A wide window: the fixed maximum; a small one: what the others leave.
        assert_eq!(max_width(1920, 1920), MAX_WIDTH);
        assert_eq!(max_width(800, 800), 800 - 280 - READER_MIN);
        // No room at all: the minimum stays.
        assert_eq!(max_width(600, 600), MIN_WIDTH);
    }

    #[test]
    fn keys_move_the_splitter_in_steps_and_to_the_ends() {
        assert_eq!(
            keyed_width("ArrowLeft", false, 236, 480),
            Some(236 - KEY_STEP)
        );
        assert_eq!(
            keyed_width("ArrowRight", true, 236, 480),
            Some(236 + 4 * KEY_STEP)
        );
        assert_eq!(keyed_width("Home", false, 236, 480), Some(MIN_WIDTH));
        assert_eq!(keyed_width("End", false, 236, 400), Some(400));
        assert_eq!(keyed_width("ArrowRight", true, 460, 480), Some(480));
        assert_eq!(keyed_width("j", false, 236, 480), None);
    }
}
