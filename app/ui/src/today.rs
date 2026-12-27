//! The viewer's local day as a signal, for what the views write relative to today: the time of
//! today's mail and the day of older mail in the lists, "Today" in the calendar. It is looked
//! up once a minute and when the window gets the focus (timers rest while the computer
//! sleeps), and changes only when the day does.

use crate::calendar_time::local_day;
use crate::format;
use leptos::prelude::*;
use std::time::Duration;

/// How often the day is looked up.
const CHECK: Duration = Duration::from_secs(60);

/// The local day now (see [`local_day`]).
pub(crate) fn today() -> i64 {
    local_day(format::now_seconds(), format::local_offset_seconds)
}

#[derive(Clone, Copy)]
pub(crate) struct Today(RwSignal<i64>);

impl Today {
    /// Provides the signal to the main window's views; it lives as long as the window.
    pub(crate) fn provide() {
        let shown = RwSignal::new(today());
        let check = move || {
            let now = today();
            if shown.get_untracked() != now {
                shown.set(now);
            }
        };
        let _ = set_interval_with_handle(check, CHECK);
        let _ = window_event_listener(leptos::ev::focus, move |_| check());
        provide_context(Self(shown));
    }

    /// The local day; read in a reactive context, that runs again when the day changes.
    pub(crate) fn day(self) -> i64 {
        self.0.track();
        // From the clock: around midnight the signal can be up to a minute behind.
        today()
    }

    /// Now as Unix seconds; read in a reactive context, that runs again when the day changes.
    pub(crate) fn now(self) -> i64 {
        self.0.track();
        format::now_seconds()
    }
}
