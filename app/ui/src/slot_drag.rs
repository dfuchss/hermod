//! Dragging over free time in a day of the week view chooses when the new event starts and
//! ends. A click without a drag stays the click it is.

use crate::dates::{self, Style};
use leptos::prelude::*;
use std::time::Duration;
use wasm_bindgen::JsCast;
use web_sys::{Element, PointerEvent};

/// The minutes a dragged time snaps to.
const STEP: i64 = 15;
const DAY_MINUTES: i64 = 24 * 60;
/// How far (px) the pointer moves before a press is a drag.
const THRESHOLD: f64 = 4.0;

/// A drag in one day's column. Positions are pixels below the column's top.
#[derive(Clone, Copy)]
pub(crate) struct SlotDrag {
    /// Where the button went down, while it is held.
    pressed: StoredValue<Option<f64>>,
    /// The minutes of the day chosen so far, once the pointer moved.
    chosen: RwSignal<Option<(i64, i64)>>,
    /// The click that ends a drag is still to come.
    ending: StoredValue<bool>,
    hour_height: i64,
}

impl SlotDrag {
    pub(crate) fn new(hour_height: i64) -> Self {
        Self {
            pressed: StoredValue::new(None),
            chosen: RwSignal::new(None),
            ending: StoredValue::new(false),
            hour_height,
        }
    }

    /// The main button of a mouse or pen, on free time (a finger scrolls the week).
    pub(crate) fn pointer_down(self, event: &PointerEvent) {
        let on_event = event
            .target()
            .and_then(|target| target.dyn_into::<Element>().ok())
            .is_none_or(|target| matches!(target.closest(".week-event, button"), Ok(Some(_))));
        if event.button() != 0 || event.pointer_type() == "touch" || on_event {
            return;
        }
        if let Some((column, y)) = position(event) {
            let _ = column.set_pointer_capture(event.pointer_id());
            self.pressed.set_value(Some(y));
        }
    }

    pub(crate) fn pointer_move(self, event: &PointerEvent) {
        let (Some(from), Some((_, to))) = (self.pressed.get_value(), position(event)) else {
            return;
        };
        if self.chosen.get_untracked().is_none() && (to - from).abs() < THRESHOLD {
            return;
        }
        let span = Some(span(from, to, self.hour_height));
        if self.chosen.get_untracked() != span {
            self.chosen.set(span);
        }
    }

    /// Ends the drag: `create` gets its minutes, after the click of the release.
    pub(crate) fn pointer_up(self, create: impl FnOnce(i64, i64) + 'static) {
        self.pressed.set_value(None);
        let Some((start, end)) = self.chosen.get_untracked() else {
            return;
        };
        self.ending.set_value(true);
        set_timeout(
            move || {
                // The week may be gone by now.
                if self.ending.try_set_value(false).is_none() {
                    let _ = self.chosen.try_set(None);
                    create(start, end);
                }
            },
            Duration::ZERO,
        );
    }

    pub(crate) fn cancel(self) {
        self.pressed.set_value(None);
        if !self.ending.get_value() && self.chosen.get_untracked().is_some() {
            self.chosen.set(None);
        }
    }

    /// Whether a click is only the end of a drag.
    pub(crate) fn is_ending(self) -> bool {
        self.ending.get_value()
    }
}

/// The column of `event` and how far below its top the pointer is.
fn position(event: &PointerEvent) -> Option<(Element, f64)> {
    let column = event.current_target()?.dyn_into::<Element>().ok()?;
    let y = f64::from(event.client_y()) - column.get_bounding_client_rect().top();
    Some((column, y))
}

/// The minutes of the day between two positions, in either direction, out to whole steps.
fn span(from: f64, to: f64, hour_height: i64) -> (i64, i64) {
    #[expect(clippy::cast_possible_truncation, reason = "a position in the page")]
    let minute = |y: f64| (y as i64 * 60 / hour_height).clamp(0, DAY_MINUTES);
    let (first, last) = (minute(from.min(to)), minute(from.max(to)));
    let start = (first / STEP * STEP).min(DAY_MINUTES - STEP);
    let end = (last + STEP - 1) / STEP * STEP;
    (start, end.max(start + STEP))
}

/// The time chosen so far, drawn over the day.
#[component]
pub(crate) fn DraggedSlot(drag: SlotDrag) -> impl IntoView {
    move || {
        drag.chosen.get().map(|(start, end)| {
            let top = start * drag.hour_height / 60;
            let height = end * drag.hour_height / 60 - top;
            let time = |minute: i64| dates::format(Style::TIME, minute * 60);
            view! {
                <div class="week-selection tabular" style=format!("top: {top}px; height: {height}px")>
                    {format!("{} – {}", time(start), time(end))}
                </div>
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::span;

    #[test]
    fn a_drag_covers_whole_quarter_hours_in_either_direction() {
        // 60 px an hour: a pixel is a minute.
        assert_eq!(span(547.0, 640.0, 60), (540, 645));
        assert_eq!(span(640.0, 547.0, 60), (540, 645));
        assert_eq!(span(540.0, 600.0, 60), (540, 600));
        // At least one step, and never out of the day.
        assert_eq!(span(540.0, 545.0, 60), (540, 555));
        assert_eq!(span(100.0, -50.0, 60), (0, 105));
        assert_eq!(span(1400.0, 2000.0, 60), (1395, 1440));
        assert_eq!(span(1440.0, 1450.0, 60), (1425, 1440));
    }
}
