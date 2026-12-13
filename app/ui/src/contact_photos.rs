//! The photos of the rows of the contacts list. The list carries none: a row asks for its
//! photo (one Tauri call) once it is about to come into view, which one observer for the whole
//! list tells. The photos are kept by contact id, one signal each, so a list built anew (a
//! search, a sync) neither fetches again nor shows initials for a moment in between, and a
//! photo that arrives redraws its row only. A contact whose version changed (a sync brought
//! another) is asked for again, by the rows that are on screen too.

use crate::dav_api;
use hermod_protocol::ContactListEntry;
use leptos::prelude::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use wasm_bindgen::JsCast;
use wasm_bindgen::closure::Closure;
use web_sys::{Element, IntersectionObserver, IntersectionObserverEntry, IntersectionObserverInit};

/// How far outside the list a row is already loaded, so its photo is there when it scrolls in.
const ROOT_MARGIN: &str = "200px 0px";

/// A row, its signal and the token of the list it is in.
type Watched = Rc<RefCell<Vec<(Element, RwSignal<bool>, u64)>>>;

thread_local! {
    /// The rows that wait to come into view, and the callback of the observers, which both
    /// last as long as the page: an observer that was disconnected may still have a call on
    /// its way, and a callback that was dropped by then would be an error in the browser.
    static WATCHED: Watched = Watched::default();
    /// Numbers the lists, to tell their rows apart in [`WATCHED`].
    static LISTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static CALLBACK: Closure<dyn FnMut(js_sys::Array, IntersectionObserver)> =
        Closure::new(rows_seen);
}

/// The observer of the list.
struct Watch {
    /// None until the list is there ([`Photos::attach`]).
    observer: Option<IntersectionObserver>,
    /// There is no observer to be had: rows load at once.
    failed: bool,
}

/// What is known of the photo of one contact.
#[derive(Clone)]
struct Slot {
    photo: ArcRwSignal<Option<Arc<str>>>,
    /// Counts the times the photo was given up: a row that is on screen asks again.
    revision: ArcRwSignal<u32>,
    state: ArcStoredValue<SlotState>,
}

#[derive(Default)]
struct SlotState {
    /// The version of the contact the photo is of; None before the first list.
    version: Option<String>,
    /// The photo is on its way or here.
    asked: bool,
    /// Counts the times the photo was given up, so an answer to an old question is dropped.
    generation: u32,
}

impl Slot {
    fn new() -> Self {
        Self {
            photo: ArcRwSignal::new(None),
            revision: ArcRwSignal::new(0),
            state: ArcStoredValue::new(SlotState::default()),
        }
    }

    /// Takes in what the list says of the contact: another version gives up the photo.
    fn update(&self, entry: &ContactListEntry) {
        let mut changed = false;
        self.state.update_value(|state| {
            if state.version.as_ref() != Some(&entry.version) {
                changed = state.version.is_some();
                state.version = Some(entry.version.clone());
            }
            if changed {
                state.asked = false;
                state.generation += 1;
            }
        });
        if changed {
            self.revision.update(|revision| *revision += 1);
        }
    }

    /// Asks for the photo of the contact `id`, unless that was done.
    fn fetch(&self, id: i64) {
        let mut generation = None;
        self.state.update_value(|state| {
            if !state.asked {
                state.asked = true;
                generation = Some(state.generation);
            }
        });
        let Some(generation) = generation else {
            return;
        };
        let slot = self.clone();
        leptos::task::spawn_local(async move {
            let photo = dav_api::contact_photo(id).await;
            if slot.state.with_value(|state| state.generation) != generation {
                return;
            }
            match photo {
                Ok(photo) => slot.photo.set(photo.map(Arc::from)),
                // Not "no photo": the next list asks again.
                Err(_) => slot.state.update_value(|state| state.asked = false),
            }
        });
    }
}

/// The photos of the contacts list, shared by its rows through the context.
#[derive(Clone, Copy)]
pub(crate) struct Photos {
    /// The list: its rows in [`WATCHED`] carry it.
    token: u64,
    slots: StoredValue<HashMap<i64, Slot>, LocalStorage>,
    watch: StoredValue<Watch, LocalStorage>,
}

impl Photos {
    /// The photos of a list: made for the owner of the caller and gone with it.
    pub(crate) fn provide() -> Self {
        let token = LISTS.with(|lists| {
            lists.set(lists.get() + 1);
            lists.get()
        });
        let photos = Self {
            token,
            slots: StoredValue::new_local(HashMap::new()),
            watch: StoredValue::new_local(Watch {
                observer: None,
                failed: false,
            }),
        };
        on_cleanup(move || {
            photos.watch.with_value(|watch| {
                if let Some(observer) = &watch.observer {
                    observer.disconnect();
                }
            });
            // Only this list's rows: another may be on its way in.
            WATCHED.with(|watched| {
                watched
                    .borrow_mut()
                    .retain(|(.., token)| *token != photos.token);
            });
        });
        provide_context(photos);
        photos
    }

    /// Watches the rows inside `list`, the element that scrolls them: they load a little before
    /// they come into view.
    pub(crate) fn attach(self, list: &Element) {
        let observer = observe(list);
        self.watch.update_value(|watch| {
            watch.failed = observer.is_none();
            watch.observer = observer;
        });
        // The rows that were there first.
        let waiting: Vec<_> = WATCHED.with(|watched| {
            let watched = watched.borrow();
            watched
                .iter()
                .filter(|(.., token)| *token == self.token)
                .cloned()
                .collect()
        });
        for (element, seen, _) in waiting {
            self.watch(&element, seen);
        }
    }

    /// The photo of the contact of `entry`, loaded when `row` comes into view; None at once for
    /// a contact without one.
    pub(crate) fn of(
        self,
        entry: &ContactListEntry,
        row: NodeRef<leptos::html::Button>,
    ) -> impl Fn() -> Option<Arc<str>> + use<> {
        let id = entry.id;
        // A contact without a photo has no slot, and one that lost its photo loses it.
        if !entry.has_photo {
            self.slots.update_value(|slots| {
                slots.remove(&id);
            });
        }
        let slot = entry.has_photo.then(|| self.slot(id));
        if let Some(slot) = &slot {
            slot.update(entry);
            let seen = RwSignal::new(false);
            Effect::new(move |_| {
                if let Some(row) = row.get() {
                    self.watch(&row, seen);
                }
            });
            let wanted = slot.clone();
            Effect::new(move |_| {
                wanted.revision.track();
                if seen.get() {
                    wanted.fetch(id);
                }
            });
            on_cleanup(move || {
                if let Some(row) = row.get_untracked() {
                    self.unwatch(&row);
                }
            });
        }
        move || slot.as_ref().and_then(|slot| slot.photo.get())
    }

    /// Forgets the photos of the contacts not in `list`, the whole list of contacts.
    pub(crate) fn keep_only(self, list: &[ContactListEntry]) {
        let kept: HashSet<i64> = list.iter().map(|entry| entry.id).collect();
        self.slots
            .update_value(|slots| slots.retain(|id, _| kept.contains(id)));
    }

    fn slot(self, id: i64) -> Slot {
        if let Some(slot) = self.slots.with_value(|slots| slots.get(&id).cloned()) {
            return slot;
        }
        let slot = Slot::new();
        self.slots.update_value(|slots| {
            slots.insert(id, slot.clone());
        });
        slot
    }

    /// Sets `seen` once `element` comes into view.
    fn watch(self, element: &Element, seen: RwSignal<bool>) {
        WATCHED.with(|watched| {
            let mut watched = watched.borrow_mut();
            if !watched.iter().any(|(known, ..)| known == element) {
                watched.push((element.clone(), seen, self.token));
            }
        });
        let (observer, failed) = self
            .watch
            .with_value(|watch| (watch.observer.clone(), watch.failed));
        match observer {
            Some(observer) => observer.observe(element),
            // Without an observer every row loads at once; before the list is there they wait.
            None if failed => seen.set(true),
            None => {}
        }
    }

    fn unwatch(self, element: &Element) {
        self.watch.with_value(|watch| {
            if let Some(observer) = &watch.observer {
                observer.unobserve(element);
            }
        });
        WATCHED.with(|watched| watched.borrow_mut().retain(|(known, ..)| known != element));
    }
}

/// The observer of the rows in `list`, which sees a row `ROOT_MARGIN` before it is in view.
fn observe(list: &Element) -> Option<IntersectionObserver> {
    let options = IntersectionObserverInit::new();
    options.set_root(Some(list));
    options.set_root_margin(ROOT_MARGIN);
    CALLBACK.with(|callback| {
        IntersectionObserver::new_with_options(callback.as_ref().unchecked_ref(), &options).ok()
    })
}

/// A row came into view: its signal is set and the observer stops watching it.
fn rows_seen(entries: js_sys::Array, observer: IntersectionObserver) {
    for entry in entries.iter() {
        let Ok(entry) = entry.dyn_into::<IntersectionObserverEntry>() else {
            continue;
        };
        if !entry.is_intersecting() {
            continue;
        }
        let target = entry.target();
        observer.unobserve(&target);
        let seen = WATCHED.with(|watched| {
            let mut watched = watched.borrow_mut();
            let at = watched.iter().position(|(element, ..)| *element == target);
            at.map(|at| watched.swap_remove(at).1)
        });
        if let Some(seen) = seen {
            seen.set(true);
        }
    }
}
