//! The agenda in place of the message list and the reader: the coming two weeks by day, a
//! week as a time grid, or a month as a grid of days, in the calendars' colours. A click on an event opens it in the editor,
//! a click into the week grid creates one there. Keyboard: `J`/`→` next, `K`/`←` previous,
//! `T` today, `W` week, `L` list, `N` new event, Enter or Space opens the focused event,
//! Escape back to the mail (while the agenda is open). `M` shows a month: a grid of its weeks with each day's
//! events as chips; a click into a free spot of a day creates an event there, and the day's number
//! (or "+N more") opens that day in the week view.

use crate::api;
use crate::calendar_time::{
    COMPACT_MINUTES, DAY, MonthGrid, Placed, Slot, by_day, chip_room, chip_time, chips_shown,
    day_items, day_label, layout, month_label, month_start, query_for, range_label, safe_color,
    time_label, week_start,
};
use crate::conflicts::ConflictBanner;
use crate::dates::{self, Style};
use crate::event_editor::{EventEditor, EventEditorDialog, Target};
use crate::format;
use crate::icon::Icon;
use crate::keys;
use crate::settings::Settings;
use crate::state::{Screen, Ui};
use crate::today::{Today, today};
use hermod_protocol::{AgendaItem, CalendarView, EventStatus, OccurrenceRef};
use leptos::prelude::*;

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
/// Where the week grid is scrolled to at first: 07:00 ([`HOUR_HEIGHT`] pixels an hour).
const FIRST_SCROLL: i32 = 7 * 44;
/// The least height (px) of a timed event in the week grid: one readable line.
const MIN_HEIGHT: i64 = 20;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Mode {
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

/// What the agenda shows: its mode and the day it is anchored at.
#[derive(Clone, Copy)]
struct View {
    mode: RwSignal<Mode>,
    anchor: RwSignal<i64>,
    /// The user chose a view during this visit: the settings no longer decide it.
    touched: RwSignal<bool>,
    /// How far the week grid is scrolled down, in pixels: kept here because the grid is made
    /// again whenever the events are loaded (after every sync) or another period is shown.
    week_scroll: StoredValue<i32>,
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
    fn new(settings: Settings) -> Self {
        Self {
            mode: RwSignal::new(default_mode(settings)),
            anchor: RwSignal::new(today()),
            touched: RwSignal::new(false),
            week_scroll: StoredValue::new(FIRST_SCROLL),
        }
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
fn open_item(item: &AgendaItem) {
    let editor = expect_context::<EventEditor>();
    editor.target.set(Some(Target::Existing {
        event: item.event,
        occurrence: OccurrenceRef {
            start: item.start,
            floating: item.floating,
        },
    }));
}

/// A new event at `minute` of the local `day` (an hour long), or the next full hour today.
fn create_at(ui: Ui, day: i64, minute: Option<i64>) {
    let editor = expect_context::<EventEditor>();
    let start = if let Some(minute) = minute {
        day * DAY + minute * 60
    } else {
        let now = format::now_seconds();
        let local = now + i64::from(offset(now));
        (local / 3_600 + 1) * 3_600
    };
    let pattern = "%Y-%m-%dT%H:%M";
    let start_text = crate::calendar_time::format_local(start, pattern);
    let end_text = crate::calendar_time::format_local(start + 3_600, pattern);
    editor.create(ui, &start_text, &end_text);
}

#[component]
pub(crate) fn Agenda() -> impl IntoView {
    let ui = expect_context::<Ui>();
    provide_context(EventEditor::new());
    let settings = expect_context::<Settings>();
    let current_day = expect_context::<Today>();
    let view = View::new(settings);
    view.apply_default_view(settings);
    let items = LocalResource::new(move || {
        let (first, days) = view.range();
        ui.calendar_revision().track();
        async move { api::agenda(query_for(first, days, offset)).await }
    });
    let keys = window_event_listener(leptos::ev::keydown, move |event| {
        if keys::is_plain_shortcut(&event) && view.handle_key(ui, &event.key()) {
            event.prevent_default();
        }
    });
    on_cleanup(move || keys.remove());
    view! {
        <section class="agenda" aria-label="Calendar">
            <AgendaToolbar view />
            <CalendarStrip />
            <ConflictBanner />
            <Transition fallback=|| view! { <div class="agenda-body" /> }>
                {move || {
                    items
                        .get()
                        .map(|loaded| match loaded {
                            Ok(items) => {
                                let placed: Vec<Placed> = items
                                    .into_iter()
                                    .map(|item| Placed::new(item, offset))
                                    .collect();
                                let (first, days) = view.range();
                                let today = current_day.day();
                                match view.mode.get() {
                                    Mode::List => view! { <AgendaList placed first days today /> }.into_any(),
                                    Mode::Week => view! { <WeekGrid placed first today scroll=view.week_scroll /> }.into_any(),
                                    Mode::Month => view! { <MonthView placed view today /> }.into_any(),
                                }
                            }
                            Err(error) => view! { <p class="reader-error">{error}</p> }.into_any(),
                        })
                }}
            </Transition>
            <EventEditorDialog />
        </section>
    }
}

#[component]
fn AgendaToolbar(view: View) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let title = move || view.title();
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
        <header class="agenda-toolbar">
            <button on:click=move |_| view.anchor.set(today()) title="Today (T)">"Today"</button>
            <div class="agenda-steps">
                <button class="icon-button" aria-label="Previous" data-tooltip="Previous  K" on:click=move |_| view.step(false)>
                    <Icon icon=icondata::LuChevronLeft />
                </button>
                <button class="icon-button" aria-label="Next" data-tooltip="Next  J" on:click=move |_| view.step(true)>
                    <Icon icon=icondata::LuChevronRight />
                </button>
            </div>
            <h1 class="agenda-title tabular">{title}</h1>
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
                on:click=move |_| create_at(ui, today(), None)
            >
                <Icon icon=icondata::LuPlus />
                "New event"
            </button>
        </header>
    }
}

/// The calendars the agenda draws from, under the toolbar: a titled row, one chip with the
/// calendar's colour dot per calendar (its account as the tooltip). Not there without calendars.
#[component]
fn CalendarStrip() -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <Show when=move || ui.calendars().with(|calendars| !calendars.is_empty())>
            <div class="calendar-strip" role="group" aria-label="Calendars">
                <span class="calendar-strip-title" aria-hidden="true">"Calendars"</span>
                <ul>
                    {move || {
                        ui.calendars()
                            .get()
                            .into_iter()
                            .map(|calendar| {
                                let style = safe_color(calendar.color.as_deref())
                                    .map(|color| format!("--calendar-color: {color}"));
                                view! {
                                    <li style=style title=calendar.account.clone()>
                                        <span class="calendar-dot" aria-hidden="true" />
                                        <span class="ellipsis">{calendar.name}</span>
                                    </li>
                                }
                            })
                            .collect_view()
                    }}
                </ul>
            </div>
        </Show>
    }
}

/// The style of an item: its calendar colour.
fn color_style(item: &AgendaItem) -> Option<String> {
    safe_color(item.color.as_deref()).map(|color| format!("--calendar-color: {color}"))
}

fn status_class(item: &AgendaItem) -> &'static str {
    match item.status {
        EventStatus::Confirmed => "",
        EventStatus::Tentative => " tentative",
        EventStatus::Cancelled => " cancelled",
    }
}

/// A tooltip with everything about the item.
fn details(placed: &Placed, day: i64) -> String {
    let item = &placed.item;
    let mut lines = vec![
        item.summary
            .clone()
            .unwrap_or_else(|| "(no title)".to_owned()),
        time_label(placed, day),
    ];
    lines.extend(item.location.clone());
    lines.push(item.calendar_name.clone());
    match item.status {
        EventStatus::Confirmed => {}
        EventStatus::Tentative => lines.push("Tentative".to_owned()),
        EventStatus::Cancelled => lines.push("Cancelled".to_owned()),
    }
    lines.join("\n")
}

#[component]
fn AgendaList(placed: Vec<Placed>, first: i64, days: i64, today: i64) -> impl IntoView {
    let grouped = by_day(&placed, first, days);
    if grouped.is_empty() {
        return view! {
            <div class="agenda-body">
                <div class="empty-state">
                    <Icon icon=icondata::LuCalendarCheck />
                    <h2>"Nothing planned"</h2>
                    <p>"No events in these days. Use J and K to look further."</p>
                </div>
            </div>
        }
        .into_any();
    }
    view! {
        <div class="agenda-body agenda-list">
            {grouped
                .into_iter()
                .map(|(day, items)| {
                    let (name, date) = day_label(day, today);
                    view! {
                        <section class="agenda-day" class:today=day == today>
                            <h2 class="agenda-day-head">
                                <span class="agenda-day-name">{name}</span>
                                <span class="agenda-day-date">{date}</span>
                            </h2>
                            <ul class="agenda-items">
                                {items.into_iter().map(|placed| view! { <AgendaRow placed day /> }).collect_view()}
                            </ul>
                        </section>
                    }
                })
                .collect_view()}
        </div>
    }
    .into_any()
}

#[component]
fn AgendaRow(placed: Placed, day: i64) -> impl IntoView {
    let class = format!("agenda-item{}", status_class(&placed.item));
    let title = details(&placed, day);
    let time = time_label(&placed, day);
    let item = placed.item;
    let style = color_style(&item);
    let opened = item.clone();
    let pressed = item.clone();
    view! {
        // The item, a button, in its list item: a list may only hold list items.
        <li><div class=class style=style title=title tabindex="0" role="button"
            on:click=move |_| open_item(&opened)
            on:keydown=move |event| keys::press_button(&event, || open_item(&pressed))>
            <span class="agenda-time tabular">{time}</span>
            <span class="calendar-bar" aria-hidden="true" />
            <span class="agenda-text">
                <span class="agenda-summary ellipsis">
                    {item.summary.unwrap_or_else(|| "(no title)".to_owned())}
                </span>
                <span class="agenda-meta ellipsis">
                    {item.location.map(|location| view! {
                        <span class="agenda-location"><Icon icon=icondata::LuMapPin />{location}</span>
                    })}
                    <span class="agenda-calendar">{item.calendar_name}</span>
                </span>
            </span>
            {match item.status {
                EventStatus::Confirmed => None,
                EventStatus::Tentative => Some(view! { <span class="agenda-tag">"Tentative"</span> }),
                EventStatus::Cancelled => Some(view! { <span class="agenda-tag">"Cancelled"</span> }),
            }}
        </div></li>
    }
}

#[component]
fn WeekGrid(
    placed: Vec<Placed>,
    first: i64,
    today: i64,
    /// [`View::week_scroll`].
    scroll: StoredValue<i32>,
) -> impl IntoView {
    let scroller = NodeRef::<leptos::html::Div>::new();
    Effect::new(move |_| {
        if let Some(element) = scroller.get() {
            element.set_scroll_top(scroll.get_value());
        }
    });
    // A scroll event can still arrive after the grid went: then there is nothing to read.
    let scrolled = move |_| {
        if let Some(Some(element)) = scroller.try_get_untracked() {
            let _ = scroll.try_set_value(element.scroll_top());
        }
    };
    let days: Vec<i64> = (first..first + 7).collect();
    let columns = days.clone();
    let all_day = days.clone();
    let placed_all_day = placed.clone();
    view! {
        <div class="agenda-body week">
            <div class="week-head">
                <span class="week-gutter" />
                {days.into_iter().map(|day| {
                    view! {
                        <div class="week-day-head" class:today=day == today>
                            <span>{dates::format(Style::WEEKDAY_SHORT, day * DAY)}</span>
                            <span class="week-day-number tabular">{dates::format(Style::DAY, day * DAY)}</span>
                        </div>
                    }
                }).collect_view()}
            </div>
            <div class="week-all-day">
                <span class="week-gutter muted">"all day"</span>
                {all_day.into_iter().map(|day| {
                    let chips: Vec<Placed> = placed_all_day
                        .iter()
                        .filter(|item| item.on(day) && (item.item.all_day || item.end - item.start >= DAY))
                        .cloned()
                        .collect();
                    view! {
                        <div class="week-all-day-cell">
                            {chips.into_iter().map(|placed| {
                                let class = format!("week-chip{}", status_class(&placed.item));
                                let opened = placed.item.clone();
                                let pressed = placed.item.clone();
                                view! {
                                    <div class=class style=color_style(&placed.item) title=details(&placed, day)
                                        tabindex="0" role="button"
                                        on:click=move |event| { event.stop_propagation(); open_item(&opened); }
                                        on:keydown=move |event| keys::press_button(&event, || open_item(&pressed))>
                                        <span class="ellipsis">{placed.item.summary.clone().unwrap_or_default()}</span>
                                    </div>
                                }
                            }).collect_view()}
                        </div>
                    }
                }).collect_view()}
            </div>
            <div class="week-scroll" node_ref=scroller on:scroll=scrolled>
                <div class="week-grid">
                    <div class="week-hours">
                        {dates::hour_labels(1..24).into_iter().map(|(hour, label)| view! {
                            <span class="week-hour tabular" style=format!("top: {}px", hour * HOUR_HEIGHT)>
                                {label}
                            </span>
                        }).collect_view()}
                    </div>
                    {columns.into_iter().map(|day| view! { <WeekColumn placed=placed.clone() day today /> }).collect_view()}
                </div>
            </div>
        </div>
    }
}

/// The geometry of a timed event in its column: exact start, at least `MIN_HEIGHT` tall, as
/// wide as its lanes in the overlap cluster, with a gap to the right neighbour.
fn slot_style(start: i64, end: i64, slot: Slot) -> String {
    let height = ((end - start) * HOUR_HEIGHT / 60).max(MIN_HEIGHT);
    let lanes = f64::from(u32::try_from(slot.lanes).unwrap_or(1));
    let lane_width = 100.0 / lanes;
    let left = lane_width * f64::from(u32::try_from(slot.lane).unwrap_or(0));
    let width = lane_width * f64::from(u32::try_from(slot.span).unwrap_or(1));
    format!(
        "top: {}px; height: {height}px; left: {left}%; width: calc({width}% - 2px);",
        start * HOUR_HEIGHT / 60
    )
}

#[component]
fn WeekColumn(placed: Vec<Placed>, day: i64, today: i64) -> impl IntoView {
    let ui = expect_context::<Ui>();
    // A click into the free grid: a new event at that half hour.
    let quick_create = move |event: leptos::ev::MouseEvent| {
        let minute = i64::from(event.offset_y()) * 60 / HOUR_HEIGHT;
        create_at(ui, day, Some((minute / 30 * 30).clamp(0, 23 * 60)));
    };
    let timed: Vec<Placed> = placed
        .into_iter()
        .filter(|item| item.on(day) && !item.item.all_day && item.end - item.start < DAY)
        .collect();
    let spans: Vec<(i64, i64)> = timed.iter().map(|item| item.minutes_on(day)).collect();
    let slots = layout(&spans);
    let now_line = (day == today).then(|| {
        let now = format::now_seconds();
        let minutes = (now + i64::from(offset(now)) - day * DAY) / 60;
        format!("top: {}px", minutes * HOUR_HEIGHT / 60)
    });
    view! {
        <div class="week-column" class:today=day == today on:click=quick_create title="Click to add an event">
            {now_line.map(|style| view! { <div class="week-now" style=style aria-hidden="true" /> })}
            {timed
                .into_iter()
                .zip(spans)
                .zip(slots)
                .map(|((placed, (start, end)), slot)| {
                    let style = format!(
                        "{}{}",
                        slot_style(start, end, slot),
                        color_style(&placed.item).map_or_default(|style| format!(" {style}")),
                    );
                    let compact = if end - start < COMPACT_MINUTES { " compact" } else { "" };
                    let narrow = if slot.lanes >= 3 && slot.span < 2 { " narrow" } else { "" };
                    let class = format!("week-event{}{compact}{narrow}", status_class(&placed.item));
                    let opened = placed.item.clone();
                    let pressed = placed.item.clone();
                    view! {
                        <div class=class style=style title=details(&placed, day) tabindex="0" role="button"
                            on:click=move |event| { event.stop_propagation(); open_item(&opened); }
                            on:keydown=move |event| keys::press_button(&event, || open_item(&pressed))>
                            <span class="week-event-title">{placed.item.summary.clone().unwrap_or_else(|| "(no title)".to_owned())}</span>
                            <span class="week-event-time tabular">{time_label(&placed, day)}</span>
                        </div>
                    }
                })
                .collect_view()}
        </div>
    }
}

/// A month as a grid of weeks: each day lists its events as chips.
#[component]
fn MonthView(placed: Vec<Placed>, view: View, today: i64) -> impl IntoView {
    let grid = MonthGrid::new(view.anchor.get_untracked());
    let heads = (grid.first..grid.first + 7).map(|day| {
        let (name, _) = day_label(day, i64::MIN);
        view! {
            <div class="month-day-head" role="columnheader" aria-label=name.clone()>
                {name.chars().take(3).collect::<String>()}
            </div>
        }
    });
    let grid_ref = NodeRef::<leptos::html::Div>::new();
    let room = RwSignal::new(MONTH_CHIPS);
    follow_room(grid_ref, room);
    view! {
        <div class="agenda-body month" role="table" aria-label="Month">
            <div class="month-head" role="row">{heads.collect_view()}</div>
            <div class="month-grid" role="rowgroup" node_ref=grid_ref
                style=format!("--weeks: {}; --month-chip-h: {MONTH_CHIP_PX}px", grid.weeks)>
                {(0..grid.weeks).map(|week| {
                    let first = grid.first + week * 7;
                    view! { <MonthWeek placed=placed.clone() first grid today view room /> }
                }).collect_view()}
            </div>
        </div>
    }
}

/// Measures how many chips a day cell holds at the first frame and whenever the window is
/// resized (the grid itself is rebuilt when the month changes).
fn follow_room(grid: NodeRef<leptos::html::Div>, room: RwSignal<usize>) {
    let measure = move || {
        let Some(Some(grid)) = grid.try_get_untracked() else {
            return;
        };
        let Ok(Some(day)) = grid.query_selector(".month-day") else {
            return;
        };
        let header = match day.query_selector(".month-day-number") {
            Ok(Some(number)) => number.client_height(),
            _ => 0,
        };
        let _ = room.try_set(chip_room(
            day.client_height(),
            header,
            MONTH_CHIP_PX,
            MONTH_CHIPS,
        ));
    };
    let first_frame = request_animation_frame_with_handle(measure).ok();
    let resize = window_event_listener(leptos::ev::resize, move |_| measure());
    on_cleanup(move || {
        resize.remove();
        if let Some(frame) = first_frame {
            frame.cancel();
        }
    });
}

/// A week of the month grid: a row of seven days.
#[component]
fn MonthWeek(
    placed: Vec<Placed>,
    first: i64,
    grid: MonthGrid,
    today: i64,
    view: View,
    room: RwSignal<usize>,
) -> impl IntoView {
    view! {
        <div class="month-week" role="row">
            {(first..first + 7).map(|day| {
                let items = day_items(&placed, day);
                let state = DayState { today: day == today, outside: !grid.in_month(day) };
                view! { <MonthDay day items state view room /> }
            }).collect_view()}
        </div>
    }
}

/// How a day of the month grid is marked.
#[derive(Clone, Copy)]
struct DayState {
    today: bool,
    /// A day of the month before or after.
    outside: bool,
}

#[component]
fn MonthDay(
    day: i64,
    items: Vec<Placed>,
    state: DayState,
    view: View,
    room: RwSignal<usize>,
) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let number = dates::format(Style::DAY, day * DAY);
    let name = dates::format(Style::WEEKDAY_DATE, day * DAY);
    let more_name = name.clone();
    let lines = move || {
        let (shown, hidden) = chips_shown(items.len(), room.get());
        let chips = items
            .iter()
            .take(shown)
            .cloned()
            .map(|placed| view! { <MonthChip placed day /> })
            .collect_view();
        let more = (hidden > 0).then(|| {
            let label = format!("+{hidden} more, {more_name}");
            view! {
                <button class="month-more" aria-label=label
                    on:click=move |event| { event.stop_propagation(); view.open_day(day); }>
                    {format!("+{hidden} more")}
                </button>
            }
        });
        (chips, more)
    };
    view! {
        <div class="month-day" role="cell" class:today=state.today class:outside=state.outside
            aria-current=state.today.then_some("date")
            on:click=move |_| create_at(ui, day, Some(MONTH_CREATE_HOUR * 60))>
            <button class="month-day-number tabular" aria-label=name
                on:click=move |event| { event.stop_propagation(); view.open_day(day); }>
                {number}
            </button>
            {lines}
        </div>
    }
}

#[component]
fn MonthChip(placed: Placed, day: i64) -> impl IntoView {
    let class = format!("month-chip{}", status_class(&placed.item));
    let time = chip_time(&placed, day);
    let title = details(&placed, day);
    let item = placed.item;
    let style = color_style(&item);
    let opened = item.clone();
    let pressed = item.clone();
    view! {
        <div class=class style=style title=title tabindex="0" role="button"
            on:click=move |event| { event.stop_propagation(); open_item(&opened); }
            on:keydown=move |event| keys::press_button(&event, || open_item(&pressed))>
            {time.map(|time| view! { <span class="month-chip-time tabular">{time}</span> })}
            <span class="ellipsis">{item.summary.unwrap_or_else(|| "(no title)".to_owned())}</span>
        </div>
    }
}
