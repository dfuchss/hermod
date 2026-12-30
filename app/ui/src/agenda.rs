//! The agenda in place of the message list and the reader: the coming two weeks by day, a
//! week as a time grid, or a month as a grid of days, in the calendars' colours. A click on an event opens it in the editor,
//! a click into the week grid creates one there. Keyboard: `J`/`→` next, `K`/`←` previous,
//! `T` today, `W` week, `L` list, `N` new event, Enter or Space opens the focused event,
//! Escape back to the mail (while the agenda is open). `M` shows a month: a grid of its weeks with each day's
//! events as chips; a click into a free spot of a day creates an event there, and the day's number
//! (or "+N more") opens that day in the week view.
//!
//! An event over several days is one bar over them, above the week grid (from 24 hours on) and
//! in each week of the month. The views stay in place when the events are loaded again or the
//! next period is shown: only what changed is drawn anew, so the scroll position and the
//! keyboard focus stay.

use crate::agenda_dom::{FocusMark, focus_on, on_resize, pressed_in, scroll_to};
use crate::api;
use crate::calendar_color::color_style;
use crate::calendar_layout::{
    Bar, ClockChange, DayFit, More, Viewport, bars, clock_change, fit, grid_minutes, layout_within,
    strip_fit,
};
use crate::calendar_time::{
    COMPACT_MINUTES, DAY, EventKey, MonthGrid, Placed, Slot, by_day, changed_length, chip_room,
    day_count, day_label, drawn, month_label, month_start, overlaps, place_all, query_for,
    range_label, short_range_label, time_label, time_parts, week_start, whole_range,
};
use crate::conflicts::ConflictBanner;
use crate::dates::{self, Style};
use crate::event_editor::{EventEditor, EventEditorDialog, Target};
use crate::format;
use crate::icon::Icon;
use crate::keys;
use crate::settings::Settings;
use crate::slot_drag::{DraggedSlot, SlotDrag};
use crate::state::{Screen, Ui};
use crate::today::{Today, today};
use hermod_protocol::{AgendaItem, CalendarView, EventStatus, OccurrenceRef};
use leptos::prelude::*;
use wasm_bindgen::JsCast;

/// Days the list shows.
const LIST_DAYS: i64 = 14;
/// Events a day of the month grid lists before it is measured; with more, the last place
/// says how many are left.
const MONTH_CHIPS: usize = 3;
/// Height of a chip or "+N more" line in the month grid, in pixels (`--month-chip-h`).
const MONTH_CHIP_PX: i32 = 18;
/// The hour a click into a free spot of a month day starts an event at.
const MONTH_CREATE_HOUR: i64 = 9;
/// Height of an hour in the week grid, in pixels (`--hour-h` in the stylesheet).
const HOUR_HEIGHT: i64 = 44;
/// The least width (px) of a lane in the week grid that still shows some of a title; where more
/// events overlap than fit, the rest is behind "+N".
const MIN_LANE_PX: i32 = 34;
/// Lines of the row above the week grid while it is not expanded, and in a low window.
const ALL_DAY_LINES: usize = 4;
const ALL_DAY_LINES_LOW: usize = 3;
/// Height of a line of that row with its gap, in pixels (the stylesheet's 18 + 2).
const ALL_DAY_LINE_PX: usize = 20;
/// Below this height (px) the calendar keeps its header short, as the stylesheet does.
const LOW_PX: i32 = 640;
/// Below this width (px) the toolbar leaves out words.
const NARROW_PX: i32 = 720;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Mode {
    #[default]
    List,
    Week,
    Month,
}

impl From<CalendarView> for Mode {
    fn from(view: CalendarView) -> Self {
        match view {
            CalendarView::List => Self::List,
            CalendarView::Week => Self::Week,
            CalendarView::Month => Self::Month,
        }
    }
}

fn offset(utc: i64) -> i32 {
    format::local_offset_seconds(utc)
}

fn local_now() -> i64 {
    let now = format::now_seconds();
    now + i64::from(offset(now))
}

/// What the agenda shows: its mode and the day it is anchored at.
#[derive(Clone, Copy)]
struct View {
    mode: RwSignal<Mode>,
    anchor: RwSignal<i64>,
    /// The user chose a view during this visit: the settings no longer decide it.
    touched: RwSignal<bool>,
    /// The time, in local seconds; follows the clock.
    now: RwSignal<i64>,
    current_day: Today,
    /// How far the week grid was scrolled down when it was last shown, in pixels.
    week_scroll: StoredValue<Option<i32>>,
    /// The width and height of the agenda.
    size: RwSignal<(i32, i32)>,
    /// The row above the week grid shows all its events.
    expanded: RwSignal<bool>,
}

/// The view the settings name.
fn default_mode(settings: Settings) -> Mode {
    Mode::from(
        settings
            .general
            .with_untracked(|general| general.calendar_view),
    )
}

impl View {
    /// Opens in the settings' default view, today.
    fn new(settings: Settings, current_day: Today) -> Self {
        Self {
            mode: RwSignal::new(default_mode(settings)),
            anchor: RwSignal::new(today()),
            touched: RwSignal::new(false),
            now: RwSignal::new(local_now()),
            current_day,
            week_scroll: StoredValue::new(None),
            size: RwSignal::new((0, 0)),
            expanded: RwSignal::new(false),
        }
    }

    /// Keeps the now line current.
    fn follow_clock(self) {
        let tick = move || self.now.set(local_now());
        if let Ok(timer) = set_interval_with_handle(tick, std::time::Duration::from_secs(30)) {
            on_cleanup(move || timer.clear());
        }
    }

    /// The local day; follows the clock along with the now line.
    fn today(self) -> i64 {
        self.now.track();
        self.current_day.day()
    }

    fn is_low(self) -> bool {
        (1..LOW_PX).contains(&self.size.get().1)
    }

    fn is_narrow(self) -> bool {
        (1..NARROW_PX).contains(&self.size.get().0)
    }

    /// Takes the default view once the preferences are read from the backend (before, they
    /// are the defaults), unless the user picked a view meanwhile.
    fn apply_default_view(self, settings: Settings) {
        Effect::new(move |applied: Option<bool>| {
            let loaded = applied == Some(true) || settings.loaded.get();
            if loaded && applied != Some(true) && !self.touched.get_untracked() {
                self.mode.set(default_mode(settings));
            }
            loaded
        });
    }

    /// The user's choice of a view.
    fn choose(self, mode: Mode) {
        self.touched.set(true);
        self.mode.set(mode);
    }

    /// The first day shown and the number of days.
    fn range(self) -> (i64, i64) {
        match self.mode.get() {
            Mode::List => (self.anchor.get(), LIST_DAYS),
            Mode::Week => (week_start(self.anchor.get()), 7),
            Mode::Month => {
                let grid = MonthGrid::new(self.anchor.get());
                (grid.first, grid.days())
            }
        }
    }

    /// The title: the range, or for a month its name.
    fn title(self) -> String {
        match self.mode.get() {
            Mode::Month => month_label(self.anchor.get()),
            Mode::List | Mode::Week => {
                let (first, days) = self.range();
                range_label(first, days)
            }
        }
    }

    /// [`Self::title`] for the width there is.
    fn fitting_title(self) -> String {
        if self.is_narrow() && self.mode.get() != Mode::Month {
            let (first, days) = self.range();
            short_range_label(first, days)
        } else {
            self.title()
        }
    }

    /// Lists the events from `day` on.
    fn list_day(self, day: i64) {
        self.anchor.set(day);
        self.choose(Mode::List);
    }

    /// Shows `day` in the week view.
    fn open_day(self, day: i64) {
        self.anchor.set(day);
        self.choose(Mode::Week);
    }

    fn step(self, forward: bool) {
        let days = match self.mode.get_untracked() {
            Mode::List => LIST_DAYS,
            Mode::Week => 7,
            Mode::Month => {
                let months = if forward { 1 } else { -1 };
                self.anchor
                    .update(|anchor| *anchor = month_start(*anchor, months));
                return;
            }
        };
        self.anchor
            .update(|anchor| *anchor += if forward { days } else { -days });
    }

    /// The agenda's keys; true if the key was one.
    fn handle_key(self, ui: Ui, key: &str) -> bool {
        match key {
            "Escape" => ui.show(Screen::Mail),
            "j" | "ArrowRight" => self.step(true),
            "k" | "ArrowLeft" => self.step(false),
            "t" => self.anchor.set(today()),
            "w" => self.choose(Mode::Week),
            "l" => self.choose(Mode::List),
            "m" => self.choose(Mode::Month),
            _ => return false,
        }
        true
    }
}

/// Opens the occurrence in the event editor.
fn open_item(editor: EventEditor, item: &AgendaItem) {
    editor.target.set(Some(Target::Existing {
        event: item.event,
        occurrence: OccurrenceRef {
            start: item.start,
            floating: item.floating,
        },
    }));
}

/// A new event at `minute` of the local `day` (an hour long), or the next full hour today.
fn create_at(ui: Ui, editor: EventEditor, day: i64, minute: Option<i64>) {
    let start = if let Some(minute) = minute {
        day * DAY + minute * 60
    } else {
        (local_now() / 3_600 + 1) * 3_600
    };
    create_between(ui, editor, start, start + 3_600);
}

/// Opens the editor for a new event from `start` to `end`.
fn create_between(ui: Ui, editor: EventEditor, start: i64, end: i64) {
    let pattern = "%Y-%m-%dT%H:%M";
    let start_text = crate::calendar_time::format_local(start, pattern);
    let end_text = crate::calendar_time::format_local(end, pattern);
    editor.create(ui, &start_text, &end_text);
}

/// What was loaded last: the events of a range, with the view they were loaded for, so both
/// change at once.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Shown {
    /// None before the first load.
    mode: Option<Mode>,
    anchor: i64,
    first: i64,
    days: i64,
    items: Vec<Placed>,
}

/// Loads the events of the range in view, and again when a calendar changes. The error, if the
/// last load failed.
fn follow_events(ui: Ui, view: View, shown: RwSignal<Shown>) -> RwSignal<Option<String>> {
    let error = RwSignal::new(None);
    let loaded = LocalResource::new(move || {
        let (mode, anchor) = (view.mode.get(), view.anchor.get());
        let (first, days) = view.range();
        ui.calendar_revision().track();
        async move {
            let items = api::agenda(query_for(first, days, offset)).await?;
            Ok::<Shown, String>(Shown {
                mode: Some(mode),
                anchor,
                first,
                days,
                items: place_all(items, offset),
            })
        }
    });
    // Not between press and release: an event drawn elsewhere meanwhile would miss its click.
    let pressed = pressed_in(".agenda-body");
    Effect::new(move |_| match loaded.get().filter(|_| !pressed.get()) {
        Some(Ok(next)) => {
            // Only a change: setting it draws the whole view anew.
            if error.with_untracked(Option::is_some) {
                error.set(None);
            }
            if shown.with_untracked(|shown| *shown == next) {
                return;
            }
            let focus = FocusMark::read();
            shown.set(next);
            if let Some(focus) = focus {
                // Once the changes are drawn, before they are painted.
                request_animation_frame(move || focus.restore());
            }
        }
        Some(Err(message)) => error.set(Some(message)),
        None => {}
    });
    error
}

#[component]
pub(crate) fn Agenda() -> impl IntoView {
    let ui = expect_context::<Ui>();
    provide_context(EventEditor::new());
    let settings = expect_context::<Settings>();
    let view = View::new(settings, expect_context::<Today>());
    view.apply_default_view(settings);
    view.follow_clock();
    let shown = RwSignal::new(Shown::default());
    let error = follow_events(ui, view, shown);
    let mode = Memo::new(move |_| shown.with(|shown| shown.mode));
    let keys = window_event_listener(leptos::ev::keydown, move |event| {
        if keys::is_plain_shortcut(&event) && view.handle_key(ui, &event.key()) {
            event.prevent_default();
        }
    });
    on_cleanup(move || keys.remove());
    let section = NodeRef::<leptos::html::Section>::new();
    on_resize(
        move || section.get().map(Into::into),
        move |element| {
            view.size
                .set((element.client_width(), element.client_height()));
        },
    );
    view! {
        <section class="agenda" aria-label="Calendar" node_ref=section>
            <AgendaToolbar view />
            <CalendarStrip view />
            <ConflictBanner />
            {move || match (error.get(), mode.get()) {
                (Some(error), _) => view! { <p class="reader-error">{error}</p> }.into_any(),
                (None, None) => view! { <div class="agenda-body" /> }.into_any(),
                (None, Some(Mode::List)) => view! { <AgendaList shown view /> }.into_any(),
                (None, Some(Mode::Week)) => view! { <WeekGrid shown view /> }.into_any(),
                (None, Some(Mode::Month)) => view! { <MonthView shown view /> }.into_any(),
            }}
            <EventEditorDialog />
        </section>
    }
}

#[component]
fn AgendaToolbar(view: View) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let mode_button = move |mode: Mode, label: &'static str, key: &'static str| {
        view! {
            <button
                aria-pressed=move || (view.mode.get() == mode).to_string()
                title=format!("{label} ({})", key.to_uppercase())
                on:click=move |_| view.choose(mode)
            >
                {label}
            </button>
        }
    };
    view! {
        <header class="agenda-toolbar" class:narrow=move || view.is_narrow()>
            <button on:click=move |_| view.anchor.set(today()) title="Today (T)">"Today"</button>
            <div class="agenda-steps">
                <button class="icon-button" aria-label="Previous" data-tooltip="Previous  K" on:click=move |_| view.step(false)>
                    <Icon icon=icondata::LuChevronLeft />
                </button>
                <button class="icon-button" aria-label="Next" data-tooltip="Next  J" on:click=move |_| view.step(true)>
                    <Icon icon=icondata::LuChevronRight />
                </button>
            </div>
            <h1 class="agenda-title tabular" title=move || view.title()>{move || view.fitting_title()}</h1>
            <span class="spacer" />
            <div class="segmented" role="group" aria-label="View">
                {mode_button(Mode::List, "List", "l")}
                {mode_button(Mode::Week, "Week", "w")}
                {mode_button(Mode::Month, "Month", "m")}
            </div>
            <button
                class="primary"
                data-shortcut="n"
                title="New event (N)"
                disabled=move || ui.calendars().with(|calendars| calendars.iter().all(|calendar| calendar.read_only))
                on:click=move |_| create_at(ui, editor, today(), None)
            >
                <Icon icon=icondata::LuPlus />
                <span class:visually-hidden=move || view.is_narrow()>"New event"</span>
            </button>
        </header>
    }
}

/// The calendars the agenda draws from, under the toolbar: a titled row, one chip with the
/// calendar's colour dot per calendar (its full name and account as the tooltip). Those beyond
/// two lines (one in a low window) are behind "+N". Not there without calendars.
#[component]
fn CalendarStrip(view: View) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let list = NodeRef::<leptos::html::Ul>::new();
    let fitting = RwSignal::new(usize::MAX);
    let open = RwSignal::new(false);
    let count = Memo::new(move |_| ui.calendars().with(Vec::len));
    Effect::new(move |_| {
        let lines = if view.is_low() { 1 } else { 2 };
        view.size.track();
        ui.calendars().track();
        if let Some(list) = list.get() {
            // Once the calendars are drawn; those left out keep their width.
            request_animation_frame(move || {
                let _ = fitting.try_set(measure_strip(&list, lines));
            });
        }
    });
    let left_out = move |index: usize| !open.get() && index >= fitting.get();
    let hidden = move || count.get().saturating_sub(fitting.get());
    let toggle = move || {
        if open.get() {
            "Show fewer".to_owned()
        } else {
            format!("+{}", hidden())
        }
    };
    view! {
        <Show when=move || { count.get() > 0 }>
            <div class="calendar-strip" role="group" aria-label="Calendars">
                <span class="calendar-strip-title" aria-hidden="true">"Calendars"</span>
                <ul node_ref=list class:open=move || open.get()>
                    {move || {
                        ui.calendars()
                            .get()
                            .into_iter()
                            .enumerate()
                            .map(|(index, calendar)| {
                                let title = format!("{}\n{}", calendar.name, calendar.account);
                                view! {
                                    <li class="calendar-strip-item" class:left-out=move || left_out(index)
                                        style=color_style(calendar.color.as_deref()) title=title>
                                        <span class="calendar-dot" aria-hidden="true" />
                                        <span class="ellipsis" dir="auto">{calendar.name}</span>
                                    </li>
                                }
                            })
                            .collect_view()
                    }}
                    <Show when=move || { hidden() > 0 }>
                        <li class="calendar-strip-more">
                            <button aria-expanded=move || open.get().to_string()
                                aria-label=move || (!open.get()).then(|| format!("+{} more calendars", hidden()))
                                on:click=move |_| open.update(|open| *open = !*open)>
                                {toggle}
                            </button>
                        </li>
                    </Show>
                </ul>
            </div>
        </Show>
    }
}

/// How many calendars of the strip fit `lines` lines.
fn measure_strip(list: &web_sys::HtmlElement, lines: usize) -> usize {
    /// The gap between two calendars, and the width of "+N", in pixels.
    const GAP: i32 = 8;
    const MORE: i32 = 44;
    let Ok(items) = list.query_selector_all(".calendar-strip-item") else {
        return usize::MAX;
    };
    let widths: Vec<i32> = (0..items.length())
        .filter_map(|index| items.item(index)?.dyn_into::<web_sys::HtmlElement>().ok())
        // Rounded up: a width in fractions of a pixel must not break the line early.
        .map(|item| item.offset_width() + 1)
        .collect();
    strip_fit(&widths, list.client_width(), GAP, MORE, lines)
}

fn status_class(item: &AgendaItem) -> &'static str {
    match item.status {
        EventStatus::Confirmed => "",
        EventStatus::Tentative => " tentative",
        EventStatus::Cancelled => " cancelled",
    }
}

fn status_name(item: &AgendaItem) -> Option<&'static str> {
    match item.status {
        EventStatus::Confirmed => None,
        EventStatus::Tentative => Some("Tentative"),
        EventStatus::Cancelled => Some("Cancelled"),
    }
}

/// A tooltip with everything about the item.
fn details(placed: &Placed) -> String {
    let item = &placed.item;
    let mut lines = vec![placed.title(), whole_range(placed)];
    lines.extend(changed_length(placed));
    lines.extend(item.location.clone());
    lines.push(item.calendar_name.clone());
    lines.extend(status_name(item).map(str::to_owned));
    lines.join("\n")
}

/// What the accessible name of an event adds to the text it shows: the dates and times in
/// full, and the calendar and whether it is not certain unless `shown` too (in the list).
fn spoken(placed: &Placed, shown: bool) -> String {
    let mut parts = vec![whole_range(placed)];
    if !shown {
        parts.push(placed.item.calendar_name.clone());
        parts.extend(status_name(&placed.item).map(str::to_owned));
    }
    parts.join(", ")
}

/// The current state of an entry of `list` that is drawn once and kept (`<For>` makes it from
/// its `first` state); the last one while the entry is being removed.
fn kept<T, L>(
    list: Memo<L>,
    first: T,
    find: impl Fn(&L) -> Option<T> + Send + Sync + 'static,
) -> Memo<T>
where
    T: Clone + PartialEq + Send + Sync + 'static,
    L: Send + Sync + 'static,
{
    Memo::new(move |last: Option<&T>| {
        list.with(&find)
            .unwrap_or_else(|| last.unwrap_or(&first).clone())
    })
}

/// An event, a button in whatever shape: a click, Enter or Space opens it. Its accessible name
/// is its content, so that it has every word that shows, in that order.
#[component]
fn EventBox(
    #[prop(into)] placed: Signal<Placed>,
    /// The (first) day it is drawn on.
    #[prop(into)]
    day: Signal<i64>,
    #[prop(into)] class: Signal<String>,
    /// Its place, if the script sets it.
    #[prop(into, default = Signal::stored(String::new()))]
    style: Signal<String>,
    /// Its text names the calendar and the status.
    #[prop(optional)]
    detailed: bool,
    children: Children,
) -> impl IntoView {
    let editor = expect_context::<EventEditor>();
    let open = move || placed.with_untracked(|placed| open_item(editor, &placed.item));
    // Memos, not closures: an effect that reads a memo and also another one derived from it
    // misses a change of the first that leaves the second as it was (reactive_graph 0.2).
    let class = Memo::new(move |_| {
        let status = placed.with(|placed| status_class(&placed.item));
        format!("{}{status}", class.get())
    });
    let style = Memo::new(move |_| {
        let color = placed.with(|placed| color_style(placed.item.color.as_deref()));
        format!("{} {}", style.get(), color.unwrap_or_default())
    });
    view! {
        <div class=move || class.get() style=move || style.get() title=move || placed.with(details)
            data-event=move || placed.with(|placed| placed.key().to_string())
            data-day=move || day.get().to_string()
            tabindex="0" role="button"
            on:click=move |event| { event.stop_propagation(); open(); }
            on:keydown=move |event| keys::press_button(&event, open)>
            {children()}
            " "<span class="visually-hidden">{move || placed.with(|placed| spoken(placed, detailed))}</span>
        </div>
    }
}

#[component]
fn AgendaList(shown: RwSignal<Shown>, view: View) -> impl IntoView {
    let days =
        Memo::new(move |_| shown.with(|shown| by_day(&shown.items, shown.first, shown.days)));
    let body = NodeRef::<leptos::html::Div>::new();
    let first = Memo::new(move |_| shown.with(|shown| shown.first));
    // Another period starts at its first day.
    Effect::new(move |last: Option<i64>| {
        let first = first.get();
        if let Some(body) = body
            .get_untracked()
            .filter(|_| last.is_some_and(|last| last != first))
        {
            body.set_scroll_top(0);
        }
        first
    });
    view! {
        <div class="agenda-body" tabindex="-1" node_ref=body>
            <Show
                when=move || days.with(|days| !days.is_empty())
                fallback=|| view! {
                    <div class="empty-state">
                        <Icon icon=icondata::LuCalendarCheck />
                        <h2>"Nothing planned"</h2>
                        <p>"No events in these days. Use J and K to look further."</p>
                    </div>
                }
            >
                <div class="agenda-list">
                    <For each=move || days.get() key=|(day, _)| *day let:entry>
                        <AgendaDay entry days view />
                    </For>
                </div>
            </Show>
        </div>
    }
}

/// A day of the list with its events.
#[component]
fn AgendaDay(
    entry: (i64, Vec<Placed>),
    days: Memo<Vec<(i64, Vec<Placed>)>>,
    view: View,
) -> impl IntoView {
    let day = entry.0;
    let items = kept(days, entry.1, move |days| {
        let entry = days.iter().find(|(other, _)| *other == day)?;
        Some(entry.1.clone())
    });
    let label = Memo::new(move |_| day_label(day, view.today()));
    view! {
        <section class="agenda-day" class:today=move || day == view.today()>
            <h2 class="agenda-day-head" tabindex="-1" data-focus-day=day.to_string()>
                <span class="agenda-day-name">{move || label.get().0}</span>
                <span class="agenda-day-date">{move || label.get().1}</span>
            </h2>
            <ul class="agenda-items">
                <For each=move || items.get() key=Placed::key let:first>
                    <AgendaRow first items day />
                </For>
            </ul>
        </section>
    }
}

/// The entry of `key` in a list of events.
fn by_key(items: &[Placed], key: EventKey) -> Option<Placed> {
    items.iter().find(|placed| placed.key() == key).cloned()
}

#[component]
fn AgendaRow(first: Placed, items: Memo<Vec<Placed>>, day: i64) -> impl IntoView {
    let key = first.key();
    let placed = kept(items, first, move |items| by_key(items, key));
    let meta = move || {
        let item = placed.get().item;
        view! {
            {item.location.map(|location| view! {
                <span class="agenda-location">
                    <Icon icon=icondata::LuMapPin /><span class="ellipsis" dir="auto">{location}</span>
                </span>" "
            })}
            <span class="agenda-calendar ellipsis" dir="auto">{item.calendar_name}</span>
        }
    };
    view! {
        // The item, a button, in its list item: a list may only hold list items.
        <li><EventBox placed day=Signal::stored(day) class=Signal::stored("agenda-item".to_owned()) detailed=true>
            <span class="agenda-time tabular">
                <span>{move || placed.with(|placed| time_label(placed, day))}</span>" "
                {move || placed.with(|placed| day_count(placed, day)).map(|count| view! {
                    <span class="agenda-day-count">{count}</span>
                })}
            </span>" "
            <span class="calendar-bar" aria-hidden="true" />
            <span class="agenda-text">
                <span class="agenda-summary ellipsis" dir="auto">{move || placed.with(Placed::title)}</span>" "
                <span class="agenda-meta">{meta}</span>
            </span>" "
            {move || placed.with(|placed| status_name(&placed.item)).map(|status| view! {
                <span class="agenda-tag">{status}</span>
            })}
        </EventBox></li>
    }
}

/// An event's bar in a row of days.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RowBar {
    placed: Placed,
    bar: Bar,
    /// The first day of the row it covers.
    day: i64,
}

/// A day of such a row: how it is filled, and the events of that day alone it lists.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct RowDay {
    fit: DayFit,
    chips: Vec<Placed>,
}

/// Seven days with the bars and chips that fit them.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct Row {
    bars: Vec<RowBar>,
    days: Vec<RowDay>,
}

impl Row {
    /// The week from `first` on in `room` lines: events `as_bar`, the rest as chips by start
    /// if `chips` are wanted.
    fn new(
        items: &[Placed],
        first: i64,
        room: usize,
        as_bar: fn(&Placed) -> bool,
        chips: bool,
    ) -> Self {
        let bars = bars(items, first, 7, as_bar);
        let mut days: Vec<Vec<Placed>> = (first..first + 7)
            .map(|day| {
                let on_day = items
                    .iter()
                    .filter(|item| chips && !as_bar(item) && item.on(day));
                on_day.cloned().collect()
            })
            .collect();
        for chips in &mut days {
            chips.sort_by_key(|chip| chip.start);
        }
        let counts: Vec<usize> = days.iter().map(Vec::len).collect();
        let fitted = fit(&bars, &counts, room);
        let shown = bars
            .into_iter()
            .zip(fitted.shown)
            .filter(|(_, shown)| *shown);
        Self {
            bars: shown
                .map(|(bar, _)| RowBar {
                    placed: items[bar.index].clone(),
                    // The index says nothing about the bar, and would have it drawn anew.
                    bar: Bar { index: 0, ..bar },
                    day: items[bar.index].first_day().max(first),
                })
                .collect(),
            days: fitted
                .days
                .into_iter()
                .zip(days)
                .map(|(fit, mut chips)| {
                    chips.truncate(fit.chips);
                    RowDay { fit, chips }
                })
                .collect(),
        }
    }

    /// The lines its fullest day takes.
    fn lines(&self) -> usize {
        let lines = |day: &RowDay| day.fit.lines + day.fit.chips + usize::from(day.fit.hidden > 0);
        self.days.iter().map(lines).max().unwrap_or(0)
    }

    fn keys(&self) -> Vec<EventKey> {
        self.bars.iter().map(|bar| bar.placed.key()).collect()
    }

    /// The uppermost bar over the day `index` that is not among `known`.
    fn first_new(&self, index: usize, known: &[EventKey]) -> Option<EventKey> {
        let here = self.bars.iter().filter(|bar| bar.bar.covers(index));
        here.filter(|bar| !known.contains(&bar.placed.key()))
            .min_by_key(|bar| bar.bar.lane)
            .map(|bar| bar.placed.key())
    }

    fn hidden(&self, index: usize) -> usize {
        self.days.get(index).map_or(0, |day| day.fit.hidden)
    }
}

/// An event's bar over its days in a row: the start time and the title at the left, the end
/// time at the right if there is room, and a mark where it goes on beyond the row.
#[component]
fn EventBar(first: RowBar, row: Memo<Row>, class: &'static str) -> impl IntoView {
    let key = first.placed.key();
    let bar = kept(row, first, move |row: &Row| {
        row.bars.iter().find(|bar| bar.placed.key() == key).cloned()
    });
    let placed = Memo::new(move |_| bar.with(|bar| bar.placed.clone()));
    let place = Memo::new(move |_| bar.with(|bar| bar.bar));
    let class = move || {
        let Bar { before, after, .. } = place.get();
        let before = if before { " before" } else { "" };
        let after = if after { " after" } else { "" };
        format!("{class} event-bar{before}{after}")
    };
    let style = move || {
        let Bar {
            column, span, lane, ..
        } = place.get();
        format!("--column: {column}; --days: {span}; --lane: {lane};")
    };
    let time = move |local: fn(&Placed) -> i64| {
        placed.with(|placed| {
            (!placed.whole_days()).then(|| dates::format(Style::TIME, local(placed)))
        })
    };
    let start = move || {
        (!place.get().before)
            .then(|| time(|placed| placed.start))
            .flatten()
    };
    let end = move || {
        (!place.get().after)
            .then(|| time(|placed| placed.clock_end))
            .flatten()
    };
    view! {
        <EventBox placed day=Signal::derive(move || bar.with(|bar| bar.day)) class=Signal::derive(class)
            style=Signal::derive(style)>
            {move || place.get().before.then(|| view! {
                <span class="bar-mark"><Icon icon=icondata::LuChevronLeft /></span>
            })}
            <span class="bar-text">
                <ChipText placed start=Signal::derive(start) />" "
                {move || end().map(|end| view! { <span class="bar-end tabular">{end}</span> })}
            </span>
            {move || place.get().after.then(|| view! {
                <span class="bar-mark"><Icon icon=icondata::LuChevronRight /></span>
            })}
        </EventBox>
    }
}

/// The text of a bar or chip. The time stands before the title but comes after it here: the
/// line breaks where both do not fit, which leaves the title (see `.chip-text`).
#[component]
fn ChipText(placed: Memo<Placed>, start: Signal<Option<String>>) -> impl IntoView {
    view! {
        <span class="chip-text">
            <span class="chip-title ellipsis" dir="auto">{move || placed.with(Placed::title)}</span>" "
            {move || start.get().map(|start| view! {
                <span class="month-chip-time tabular">{start}</span>
            })}
        </span>
    }
}

/// The week's scrolled part, measured.
#[derive(Clone, Copy)]
struct Scroll {
    element: NodeRef<leptos::html::Div>,
    top: RwSignal<i32>,
    height: RwSignal<i32>,
    /// The width of a day.
    column: RwSignal<i32>,
    /// The width a scroll bar takes from the days (none where it lies over them).
    bar: RwSignal<i32>,
}

impl Scroll {
    fn new() -> Self {
        Self {
            element: NodeRef::new(),
            top: RwSignal::new(0),
            height: RwSignal::new(0),
            column: RwSignal::new(0),
            bar: RwSignal::new(0),
        }
    }

    fn measure(self, element: &web_sys::Element) {
        /// The width of the hours beside the days (`--gutter-w`).
        const GUTTER: i32 = 56;
        let width = element.client_width();
        let outer = element
            .dyn_ref::<web_sys::HtmlElement>()
            .map_or(width, web_sys::HtmlElement::offset_width);
        self.height.set(element.client_height());
        self.column.set((width - GUTTER) / 7);
        self.bar.set(outer - width);
    }

    fn viewport(self) -> Viewport {
        Viewport {
            height: i64::from(self.height.get()),
            hour: HOUR_HEIGHT,
        }
    }

    fn to(self, top: i64) {
        if let Some(element) = self.element.get_untracked() {
            element.set_scroll_top(i32::try_from(top).unwrap_or_default());
            self.top.set(element.scroll_top());
        }
    }

    /// How many events fit side by side.
    fn lanes(self) -> usize {
        usize::try_from(self.column.get() / MIN_LANE_PX)
            .unwrap_or(0)
            .max(2)
    }
}

/// A timed event in its day's column.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Block {
    placed: Placed,
    /// The minutes it takes there.
    span: (i64, i64),
    slot: Slot,
}

/// A day of the week grid.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
struct DayColumn {
    day: i64,
    blocks: Vec<Block>,
    /// "+N" where more events overlap than fit side by side.
    more: Vec<More>,
    /// All its timed events with their minutes, also those behind "+N".
    spans: Vec<(i64, i64)>,
    keys: Vec<EventKey>,
    change: Option<ClockChange>,
}

impl DayColumn {
    fn new(items: &[Placed], day: i64, lanes: usize) -> Self {
        let change = clock_change(day, offset);
        let timed: Vec<&Placed> = items
            .iter()
            .filter(|item| item.on(day) && !item.above_grid())
            .collect();
        let spans: Vec<(i64, i64)> = timed
            .iter()
            .map(|item| grid_minutes(item, day, change))
            .collect();
        let (slots, more) = layout_within(&spans, lanes);
        let blocks = timed
            .iter()
            .zip(&spans)
            .zip(slots)
            .filter_map(|((item, &span), slot)| {
                slot.map(|slot| Block {
                    placed: (*item).clone(),
                    span,
                    slot,
                })
            });
        Self {
            day,
            blocks: blocks.collect(),
            more,
            keys: timed.iter().map(|item| item.key()).collect(),
            spans,
            change,
        }
    }
}

/// When the first event of a week starts, in minutes of its day (without those that began the
/// day before).
fn first_start(columns: &[Memo<DayColumn>]) -> Option<i64> {
    columns
        .iter()
        .filter_map(|column| {
            column.with_untracked(|column| {
                let started = column.blocks.iter();
                started
                    .filter(|block| block.placed.first_day() == column.day)
                    .map(|block| block.span.0)
                    .min()
            })
        })
        .min()
}

#[component]
fn WeekGrid(shown: RwSignal<Shown>, view: View) -> impl IntoView {
    let scroll = Scroll::new();
    let first = Memo::new(move |_| shown.with(|shown| shown.first));
    let lanes = Memo::new(move |_| scroll.lanes());
    let columns: Vec<Memo<DayColumn>> = (0..7)
        .map(|index| {
            Memo::new(move |_| {
                shown.with(|shown| DayColumn::new(&shown.items, shown.first + index, lanes.get()))
            })
        })
        .collect();
    let opened = StoredValue::new(false);
    let opening = columns.clone();
    on_resize(
        move || scroll.element.get().map(Into::into),
        move |element| {
            scroll.measure(element);
            if !opened.get_value() && element.client_height() > 0 {
                opened.set_value(true);
                if let Some(top) = view.week_scroll.get_value() {
                    scroll.to(top.into());
                    return;
                }
                let now = view.now.get_untracked() - first.get_untracked() * DAY;
                let now = (0..7 * DAY).contains(&now).then_some(now % DAY / 60);
                scroll.to(untrack(|| scroll.viewport()).opening(first_start(&opening), now));
            }
        },
    );
    // A scroll event can still arrive after the grid went.
    let scrolled = move |event| {
        let top = event_target::<web_sys::Element>(&event).scroll_top();
        if scroll.top.try_set(top).is_none() {
            let _ = view.week_scroll.try_set_value(Some(top));
        }
    };
    let hints = StoredValue::new(columns.clone());
    view! {
        <div class="agenda-body week" tabindex="-1"
            style=move || format!("--scroll-bar-w: {}px", scroll.bar.get())>
            <div class="week-head">
                <span class="week-gutter" />
                {(0..7).map(|index| view! { <WeekDayHead day=Signal::derive(move || first.get() + index) view /> }).collect_view()}
            </div>
            <WeekAllDay shown view />
            <div class="week-body">
                <div class="week-scroll" node_ref=scroll.element
                    on:scroll=scrolled>
                    <div class="week-grid">
                        <div class="week-hours">
                            {dates::hour_labels(1..24).into_iter().map(|(hour, label)| view! {
                                <span class="week-hour tabular" style=format!("top: {}px", hour * HOUR_HEIGHT)>
                                    {label}
                                </span>
                            }).collect_view()}
                        </div>
                        {columns.into_iter().map(|column| view! { <WeekColumn column view /> }).collect_view()}
                    </div>
                </div>
                {[false, true].map(|below| view! {
                    <div class="week-edge" class:below=below>
                        <span />
                        {hints.get_value().into_iter().map(|column| view! {
                            <div><EdgeHint column scroll below /></div>
                        }).collect_view()}
                    </div>
                }).collect_view()}
            </div>
        </div>
    }
}

#[component]
fn WeekDayHead(day: Signal<i64>, view: View) -> impl IntoView {
    view! {
        <div class="week-day-head" class:today=move || day.get() == view.today()>
            <span>{move || dates::format(Style::WEEKDAY_SHORT, day.get() * DAY)}</span>
            <span class="week-day-number tabular">{move || dates::format(Style::DAY, day.get() * DAY)}</span>
        </div>
    }
}

/// The row above the grid: all-day events and those of 24 hours or more, a bar each. With more
/// than a few lines the rest is behind "+N more", which expands the row.
#[component]
fn WeekAllDay(shown: RwSignal<Shown>, view: View) -> impl IntoView {
    let low = Memo::new(move |_| view.is_low());
    let row = Memo::new(move |_| {
        let room = match (view.expanded.get(), low.get()) {
            (true, _) => usize::MAX,
            (false, true) => ALL_DAY_LINES_LOW,
            (false, false) => ALL_DAY_LINES,
        };
        shown.with(|shown| Row::new(&shown.items, shown.first, room, Placed::above_grid, false))
    });
    let lines = Memo::new(move |_| row.with(Row::lines));
    // Expanded, the row can be made small again as long as it would not fit that way.
    let expandable = Memo::new(move |_| {
        let room = if low.get() {
            ALL_DAY_LINES_LOW
        } else {
            ALL_DAY_LINES
        };
        lines.get() > room || row.with(|row| row.days.iter().any(|day| day.fit.hidden > 0))
    });
    let toggle = move |_| view.expanded.update(|expanded| *expanded = !*expanded);
    // "+N more" is gone then: the focus goes to the first event it stood for.
    let expand = move |index: usize| {
        let known = row.with_untracked(Row::keys);
        view.expanded.set(true);
        request_animation_frame(move || {
            let first = row.try_with_untracked(|row| row.first_new(index, &known));
            let _ = first
                .flatten()
                .is_some_and(|key| scroll_to(&format!(".week-bars [data-event=\"{key}\"]")))
                || focus_on(".week-all-day-toggle");
        });
    };
    let label = move || {
        if view.expanded.get() {
            "All day: show fewer events"
        } else {
            "All day: show all events"
        }
    };
    view! {
        <div class="week-all-day" class:expanded=move || view.expanded.get() && expandable.get()>
            <span class="week-gutter muted">
                <Show when=move || expandable.get() fallback=|| "all day">
                    <button class="week-all-day-toggle" aria-label=label title=label
                        aria-expanded=move || view.expanded.get().to_string() on:click=toggle>
                        "all day"
                        <Icon icon=Signal::derive(move || if view.expanded.get() {
                            icondata::LuChevronUp
                        } else {
                            icondata::LuChevronDown
                        }) />
                    </button>
                </Show>
            </span>
            <div class="week-bars" style=move || format!("height: {}px", lines.get().max(1) * ALL_DAY_LINE_PX + 6)>
                {(0..7).map(|index| view! {
                    <div class="week-all-day-cell">
                        <For each=move || bars_from(row, index) key=|bar| bar.placed.key() let:first>
                            <EventBar first row class="week-chip" />
                        </For>
                        <MoreEvents count=Signal::derive(move || row.with(|row| row.hidden(index)))
                            day=Signal::derive(move || shown.with(|shown| shown.first) + i64::try_from(index).unwrap_or(0))
                            open=move |_| expand(index) />
                    </div>
                }).collect_view()}
            </div>
        </div>
    }
}

/// The bars of a row that begin in its column `index`.
fn bars_from(row: Memo<Row>, index: usize) -> Vec<RowBar> {
    row.with(|row| {
        let here = row.bars.iter().filter(|bar| bar.bar.column == index);
        here.cloned().collect()
    })
}

/// "+N more" for what a day has no room for; nothing if that is nothing.
#[component]
fn MoreEvents(
    count: Signal<usize>,
    day: Signal<i64>,
    open: impl Fn(i64) + Copy + Send + Sync + 'static,
) -> impl IntoView {
    let label = move || {
        let date = dates::format(Style::WEEKDAY_DATE, day.get() * DAY);
        format!("+{} more, {date}", count.get())
    };
    view! {
        <Show when=move || { count.get() > 0 }>
            <button class="month-more" aria-label=label
                on:click=move |event| { event.stop_propagation(); open(day.get_untracked()); }>
                {move || format!("+{}", count.get())}<span class="month-more-word">" more"</span>
            </button>
        </Show>
    }
}

/// The geometry of a timed event in its column: exact start and end (but at least a readable
/// line), as wide as its lanes in the overlap cluster, with a gap to the right neighbour.
fn slot_style(span: (i64, i64), slot: Slot) -> String {
    let (start, end) = drawn(span);
    let lanes = f64::from(u32::try_from(slot.lanes).unwrap_or(1));
    let lane_width = 100.0 / lanes;
    let left = lane_width * f64::from(u32::try_from(slot.lane).unwrap_or(0));
    let width = lane_width * f64::from(u32::try_from(slot.span).unwrap_or(1));
    let top = start * HOUR_HEIGHT / 60;
    let height = end * HOUR_HEIGHT / 60 - top;
    format!("top: {top}px; height: {height}px; left: {left}%; width: calc({width}% - 2px);")
}

#[component]
fn WeekColumn(column: Memo<DayColumn>, view: View) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let day = Memo::new(move |_| column.with(|column| column.day));
    // A click into the free grid: a new event at that half hour.
    let drag = SlotDrag::new(HOUR_HEIGHT);
    let quick_create = move |event: leptos::ev::MouseEvent| {
        if drag.is_ending() {
            return;
        }
        let minute = i64::from(event.offset_y()) * 60 / HOUR_HEIGHT;
        let minute = (minute / 30 * 30).clamp(0, 23 * 60);
        create_at(ui, editor, day.get_untracked(), Some(minute));
    };
    // A drag over it: a new event for that time.
    let create_dragged = move |_| {
        drag.pointer_up(move |start, end| {
            let midnight = day.get_untracked() * DAY;
            create_between(ui, editor, midnight + start * 60, midnight + end * 60);
        });
    };
    let is_today = Memo::new(move |_| day.get() == view.today());
    let now = move || {
        format!(
            "top: {}px",
            view.now.get().rem_euclid(DAY) / 60 * HOUR_HEIGHT / 60
        )
    };
    let change = move || {
        let (change, free) = column.with(|column| {
            // The words only where no event lies over them.
            let free = column.change.is_none_or(|change| {
                let change = (change.start, change.end);
                !column
                    .spans
                    .iter()
                    .any(|&span| overlaps(drawn(span), change))
            });
            (column.change, free)
        });
        change.map(|change| {
            let (top, end) = (change.start * HOUR_HEIGHT / 60, change.end * HOUR_HEIGHT / 60);
            let text = if change.twice { "Twice: clocks go back" } else { "Skipped: clocks go forward" };
            view! {
                <div class="week-clock-change" style=format!("top: {top}px; height: {}px", end - top)>
                    {free.then(|| view! { <span class="ellipsis">{text}</span> })}
                </div>
            }
        })
    };
    view! {
        <div class="week-column" class:today=move || is_today.get() on:click=quick_create
            on:pointerdown=move |event| drag.pointer_down(&event)
            on:pointermove=move |event| drag.pointer_move(&event)
            on:pointerup=create_dragged on:pointercancel=move |_| drag.cancel()
            title="Click or drag to add an event"
            tabindex="-1" data-day=move || day.get().to_string() data-focus-day=move || day.get().to_string()>
            {change}
            <DraggedSlot drag />
            <Show when=move || is_today.get()>
                <div class="week-now" style=now aria-hidden="true" />
            </Show>
            <For each=move || column.with(|column| column.blocks.clone()) key=|block| block.placed.key() let:first>
                <WeekEvent first column />
            </For>
            {move || column.with(|column| {
                let more = column.more.iter();
                more.map(|&more| view! { <WeekMore more day=column.day view /> }).collect_view()
            })}
        </div>
    }
}

/// "+N" in place of the events that have no lane of their own; lists the day.
#[component]
fn WeekMore(more: More, day: i64, view: View) -> impl IntoView {
    let count = more.count;
    let date = dates::format(Style::WEEKDAY_DATE, day * DAY);
    let label = format!("+{count} more events at the same time, {date}");
    view! {
        <button class="week-more tabular" style=slot_style((more.start, more.end), more.slot)
            title=label.clone() aria-label=label
            on:click=move |event| { event.stop_propagation(); view.list_day(day); }>
            <span>{format!("+{count}")}</span>
        </button>
    }
}

#[component]
fn WeekEvent(first: Block, column: Memo<DayColumn>) -> impl IntoView {
    let key = first.placed.key();
    let block = kept(column, first, move |column: &DayColumn| {
        column
            .blocks
            .iter()
            .find(|block| block.placed.key() == key)
            .cloned()
    });
    let placed = Memo::new(move |_| block.with(|block| block.placed.clone()));
    let day = Memo::new(move |_| column.with(|column| column.day));
    let class = move || {
        let (start, end) = block.with(|block| block.span);
        let mut class = "week-event".to_owned();
        let (first_day, last_day) = placed.with(|placed| (placed.first_day(), placed.last_day()));
        for (name, on) in [
            (" compact", end - start < COMPACT_MINUTES),
            (" before", first_day < day.get()),
            (" after", last_day > day.get()),
        ] {
            class.push_str(if on { name } else { "" });
        }
        class
    };
    let time = move || {
        let (start, end) = placed.with(|placed| time_parts(placed, day.get()));
        view! { <span>{start}</span>" "{end.map(|end| view! { <span>{end}</span> })} }
    };
    view! {
        <EventBox placed day class=Signal::derive(class)
            style=Signal::derive(move || block.with(|block| slot_style(block.span, block.slot)))>
            <span class="week-event-text">
                <span class="week-event-title" dir="auto">{move || placed.with(Placed::title)}</span>" "
                <span class="week-event-time tabular">{time}</span>
            </span>
        </EventBox>
    }
}

/// At the upper or lower edge of a day's visible part: how many events lie beyond it. A click
/// scrolls to the nearest one and focuses it.
#[component]
fn EdgeHint(column: Memo<DayColumn>, scroll: Scroll, below: bool) -> impl IntoView {
    let beyond = Memo::new(move |_| {
        let top = i64::from(scroll.top.get());
        let view = scroll.viewport();
        let (above, under) = column.with(|column| view.outside(&column.spans, top));
        let found = if below { under } else { above };
        if scroll.height.get() > 0 {
            found
        } else {
            Vec::new()
        }
    });
    let label = Memo::new(move |_| {
        let count = beyond.with(Vec::len);
        let date = dates::format(Style::WEEKDAY_DATE, column.with(|column| column.day) * DAY);
        let when = if below { "later" } else { "earlier" };
        let events = if count == 1 { "event" } else { "events" };
        format!("{count} {when} {events}, {date}")
    });
    let go = move |_| {
        let Some(nearest) = beyond.with_untracked(|beyond| beyond.first().copied()) else {
            return;
        };
        let (span, key, day) = column
            .with_untracked(|column| (column.spans[nearest], column.keys[nearest], column.day));
        scroll.to(untrack(|| scroll.viewport()).reveal(drawn(span), below));
        let _ = focus_on(&format!("[data-event=\"{key}\"][data-day=\"{day}\"]"))
            || focus_on(&format!("[data-focus-day=\"{day}\"]"));
    };
    let icon = if below {
        icondata::LuChevronDown
    } else {
        icondata::LuChevronUp
    };
    view! {
        <Show when=move || beyond.with(|beyond| !beyond.is_empty())>
            <button class="week-edge-hint tabular" aria-label=move || label.get() title=move || label.get() on:click=go>
                <Icon icon />
                {move || beyond.with(Vec::len)}
            </button>
        </Show>
    }
}

/// A month as a grid of weeks: a bar for each event over several days, chips for the others.
#[component]
fn MonthView(shown: RwSignal<Shown>, view: View) -> impl IntoView {
    let grid = Memo::new(move |_| MonthGrid::new(shown.with(|shown| shown.anchor)));
    let weekday = |day: i64| dates::format(Style::WEEKDAY, day * DAY);
    let heads = (0..7).map(|index| {
        // Day 4 was a Monday.
        let name = weekday(4 + index);
        view! {
            <div class="month-day-head" role="columnheader" aria-label=name.clone()>
                {name.chars().take(3).collect::<String>()}
            </div>
        }
    });
    let grid_ref = NodeRef::<leptos::html::Div>::new();
    let room = RwSignal::new(MONTH_CHIPS);
    on_resize(
        move || grid_ref.get().map(Into::into),
        move |element| measure_room(element, room),
    );
    // A month with more weeks has lower ones.
    Effect::new(move |_| {
        grid.track();
        if let Some(element) = grid_ref.get() {
            request_animation_frame(move || measure_room(&element, room));
        }
    });
    let style = move || {
        format!(
            "--weeks: {}; --month-chip-h: {MONTH_CHIP_PX}px",
            grid.get().weeks
        )
    };
    view! {
        <div class="agenda-body month" role="table" aria-label="Month" tabindex="-1">
            <div class="month-head" role="row">{heads.collect_view()}</div>
            <div class="month-grid" role="rowgroup" node_ref=grid_ref style=style>
                <For each=move || 0..grid.get().weeks key=|week| *week let:week>
                    <MonthWeek shown week grid view room />
                </For>
            </div>
        </div>
    }
}

/// Measures how many lines a day cell holds.
fn measure_room(grid: &web_sys::Element, room: RwSignal<usize>) {
    let Ok(Some(day)) = grid.query_selector(".month-day") else {
        return;
    };
    let header = match day.query_selector(".month-day-number") {
        Ok(Some(number)) => number.client_height(),
        _ => 0,
    };
    let lines = chip_room(day.client_height(), header, MONTH_CHIP_PX, MONTH_CHIPS);
    let _ = room.try_set(lines);
}

/// A week of the month grid: a row of seven days.
#[component]
fn MonthWeek(
    shown: RwSignal<Shown>,
    week: i64,
    grid: Memo<MonthGrid>,
    view: View,
    room: RwSignal<usize>,
) -> impl IntoView {
    let as_bar = |placed: &Placed| placed.spans_days() || placed.whole_days();
    let first = Memo::new(move |_| grid.get().first + week * 7);
    let row = Memo::new(move |_| {
        shown.with(|shown| Row::new(&shown.items, first.get(), room.get(), as_bar, true))
    });
    view! {
        <div class="month-week" role="row">
            {(0..7).map(|index| {
                let day = Memo::new(move |_| first.get() + i64::try_from(index).unwrap_or(0));
                view! { <MonthDay day index row grid view /> }
            }).collect_view()}
        </div>
    }
}

/// A day of the month: its number, the bars that begin on it (or go on from the week before),
/// free lines for those of other days, its chips and "+N more".
#[component]
fn MonthDay(
    day: Memo<i64>,
    index: usize,
    row: Memo<Row>,
    grid: Memo<MonthGrid>,
    view: View,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let editor = expect_context::<EventEditor>();
    let here = Memo::new(move |_| row.with(|row| row.days.get(index).cloned().unwrap_or_default()));
    let chips = Memo::new(move |_| here.with(|here| here.chips.clone()));
    let is_today = Memo::new(move |_| day.get() == view.today());
    let is_outside = Memo::new(move |_| !grid.get().in_month(day.get()));
    view! {
        <div class="month-day" role="cell" class:today=move || is_today.get()
            class:outside=move || is_outside.get()
            aria-current=move || is_today.get().then_some("date")
            data-day=move || day.get().to_string()
            on:click=move |_| create_at(ui, editor, day.get_untracked(), Some(MONTH_CREATE_HOUR * 60))>
            <button class="month-day-number tabular" data-focus-day=move || day.get().to_string()
                aria-label=move || dates::format(Style::WEEKDAY_DATE, day.get() * DAY)
                on:click=move |event| { event.stop_propagation(); view.open_day(day.get_untracked()); }>
                {move || dates::format(Style::DAY, day.get() * DAY)}
            </button>
            <For each=move || bars_from(row, index) key=|bar| bar.placed.key() let:first>
                <EventBar first row class="month-chip" />
            </For>
            <div class="month-lines" aria-hidden="true"
                style=move || format!("--lines: {}", here.with(|here| here.fit.lines)) />
            <For each=move || chips.get() key=Placed::key let:first>
                <MonthChip first chips day />
            </For>
            <MoreEvents count=Signal::derive(move || here.with(|here| here.fit.hidden))
                day=day.into() open=move |day| view.open_day(day) />
        </div>
    }
}

#[component]
fn MonthChip(first: Placed, chips: Memo<Vec<Placed>>, day: Memo<i64>) -> impl IntoView {
    let key = first.key();
    let placed = kept(chips, first, move |chips: &Vec<Placed>| by_key(chips, key));
    let start = move || {
        Some(dates::format(
            Style::TIME,
            placed.with(|placed| placed.start),
        ))
    };
    view! {
        <EventBox placed day class=Signal::stored("month-chip".to_owned())>
            <ChipText placed start=Signal::derive(start) />
        </EventBox>
    }
}
