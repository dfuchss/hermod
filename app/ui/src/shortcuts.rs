//! The keyboard shortcuts: one table for the `?` overlay and for what each key does, so the
//! overlay never lists a key that does nothing. Most keys press the visible button carrying
//! the same action (`data-shortcut`); the list handles j/k and selection keys itself.

use crate::dialog::Modal;
use crate::icon::Icon;
use crate::keys;
use crate::state::{Dialog, Screen, Ui};
use leptos::prelude::*;

/// What a key press does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Command {
    /// Presses the enabled button with `data-shortcut="<value>"`; one that acts on a single
    /// message (`data-message`) only while that message is the open one.
    Press(&'static str),
    /// Focuses the element.
    Focus(&'static str),
    /// Opens the shortcut overlay.
    Help,
    /// Handled elsewhere (the message list, the calendar); listed for the overlay.
    List,
}

/// A line of the overlay.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Shortcut {
    /// `KeyboardEvent.key` values, each a key of its own (so `J` is Shift+J).
    pub keys: &'static [&'static str],
    /// How the overlay writes them, spelled for [`keys::label`] (`Mod+P`: ⌘P on macOS, Ctrl+P
    /// elsewhere).
    pub shown: &'static [&'static str],
    pub description: &'static str,
    pub command: Command,
}

/// The overlay's sections.
pub(crate) const SECTIONS: [(&str, &[Shortcut]); 5] = [
    ("Move around", &NAVIGATION),
    ("Calendar", &CALENDAR),
    ("Act on mail", &TRIAGE),
    ("Write", &WRITING),
    ("Everywhere", &GENERAL),
];

/// The calendar's keys, handled by the calendar itself (`J` and `K` are the list's keys
/// elsewhere; the calendar takes them while it is open).
const CALENDAR: [Shortcut; 4] = [
    Shortcut {
        keys: &[],
        shown: &["J", "K", "←", "→"],
        description: "Next, previous week or month",
        command: Command::List,
    },
    Shortcut {
        keys: &["t"],
        shown: &["T"],
        description: "Today",
        command: Command::List,
    },
    Shortcut {
        keys: &["l", "w", "m"],
        shown: &["L", "W", "M"],
        description: "List, week or month view",
        command: Command::List,
    },
    Shortcut {
        keys: &["Enter"],
        shown: &["↵"],
        description: "Open the focused event",
        command: Command::List,
    },
];

const NAVIGATION: [Shortcut; 5] = [
    Shortcut {
        keys: &["j", "ArrowDown"],
        shown: &["J", "↓"],
        description: "Next message",
        command: Command::List,
    },
    Shortcut {
        keys: &["k", "ArrowUp"],
        shown: &["K", "↑"],
        description: "Previous message",
        command: Command::List,
    },
    Shortcut {
        keys: &["J", "K"],
        shown: &["Shift+J", "Shift+K"],
        description: "Extend the selection",
        command: Command::List,
    },
    Shortcut {
        keys: &[],
        shown: &["Mod+A"],
        description: "Select all messages, or the text of the open one",
        command: Command::List,
    },
    Shortcut {
        keys: &["Escape"],
        shown: &["Esc"],
        description: "Clear the selection",
        command: Command::List,
    },
];

const TRIAGE: [Shortcut; 9] = [
    Shortcut {
        keys: &["e"],
        shown: &["E"],
        description: "Archive",
        command: Command::Press("e"),
    },
    Shortcut {
        keys: &["!"],
        shown: &["!"],
        description: "Junk (or not junk, in Junk)",
        command: Command::Press("!"),
    },
    Shortcut {
        keys: &["Delete", "Backspace"],
        shown: &["Delete"],
        description: "Delete",
        command: Command::Press("Delete"),
    },
    Shortcut {
        keys: &["v"],
        shown: &["V"],
        description: "Move to a mailbox",
        command: Command::Press("v"),
    },
    Shortcut {
        keys: &["s"],
        shown: &["S"],
        description: "Flag or remove the flag",
        command: Command::Press("s"),
    },
    Shortcut {
        keys: &["u"],
        shown: &["U"],
        description: "Mark as unread or read",
        command: Command::Press("u"),
    },
    Shortcut {
        keys: &[],
        shown: &["Mod+P"],
        description: "Print the open message",
        command: Command::List,
    },
    Shortcut {
        keys: &[],
        shown: &["Mod+O"],
        description: "Open the message in a new window (or double-click it)",
        command: Command::List,
    },
    Shortcut {
        keys: &[],
        shown: &["Shift+F10"],
        description: "The actions of the focused message (or right-click it)",
        command: Command::List,
    },
];

const WRITING: [Shortcut; 4] = [
    Shortcut {
        keys: &["c"],
        shown: &["C"],
        description: "New message",
        command: Command::Press("c"),
    },
    Shortcut {
        keys: &["r"],
        shown: &["R"],
        description: "Reply",
        command: Command::Press("r"),
    },
    Shortcut {
        keys: &["R"],
        shown: &["Shift+R"],
        description: "Reply all",
        command: Command::Press("R"),
    },
    Shortcut {
        keys: &["f"],
        shown: &["F"],
        description: "Forward",
        command: Command::Press("f"),
    },
];

const GENERAL: [Shortcut; 6] = [
    Shortcut {
        keys: &["/"],
        shown: &["/", "Mod+F", "Mod+K"],
        description: "Search",
        command: Command::Focus("#search"),
    },
    Shortcut {
        keys: &[],
        shown: &["Mod+1"],
        description: "Mail",
        command: Command::List,
    },
    Shortcut {
        keys: &[],
        shown: &["Mod+2"],
        description: "Calendar",
        command: Command::List,
    },
    Shortcut {
        keys: &[],
        shown: &["Mod+3"],
        description: "Contacts",
        command: Command::List,
    },
    Shortcut {
        keys: &["n"],
        shown: &["N"],
        description: "New event or contact (in Calendar or Contacts)",
        command: Command::Press("n"),
    },
    Shortcut {
        keys: &["?"],
        shown: &["?"],
        description: "These shortcuts",
        command: Command::Help,
    },
];

/// The command of `key` (a `KeyboardEvent.key`), unless the list handles it.
pub(crate) fn command(key: &str) -> Option<Command> {
    SECTIONS
        .iter()
        .flat_map(|(_, shortcuts)| shortcuts.iter())
        .find(|shortcut| shortcut.keys.contains(&key))
        .map(|shortcut| shortcut.command)
        .filter(|command| *command != Command::List)
}

/// The key as the shortcut table spells it: a letter is upper case exactly when Shift is
/// held, so Caps Lock never turns `r` (Reply) into `R` (Reply all). Other keys (`!`, `?`)
/// stay as the layout produced them: `KeyboardEvent.key` is the typed character on any
/// layout, where `code` would be the US key position.
pub(crate) fn shortcut_key(key: &str, shift: bool) -> String {
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(letter), None) if letter.is_ascii_alphabetic() => {
            if shift {
                letter.to_ascii_uppercase().to_string()
            } else {
                letter.to_ascii_lowercase().to_string()
            }
        }
        _ => key.to_owned(),
    }
}

/// Whether a key press is ⌘, (Ctrl+, on Windows and Linux): the settings, as the settings
/// button says.
fn is_settings_key(key: &str, command: bool, alt: bool) -> bool {
    key == "," && command && !alt
}

/// Whether a key press is ⌘P (Ctrl+P on Windows and Linux): print the open message.
fn is_print_key(key: &str, command: bool, alt: bool) -> bool {
    key.eq_ignore_ascii_case("p") && command && !alt
}

/// Whether a key press is ⌘O (Ctrl+O on Windows and Linux): open the message in a window of
/// its own.
fn is_open_key(key: &str, command: bool, alt: bool) -> bool {
    key.eq_ignore_ascii_case("o") && command && !alt
}

/// Whether a key press is ⌘F or ⌘K (Ctrl+F, Ctrl+K on Windows and Linux): to the search box,
/// as `/` does, also from a text field (the webview's own find bar never opens).
fn is_search_key(key: &str, command: bool, alt: bool) -> bool {
    (key.eq_ignore_ascii_case("f") || key.eq_ignore_ascii_case("k")) && command && !alt
}

/// The screen ⌘1, ⌘2 or ⌘3 (Ctrl elsewhere) switches to. The digit is read from
/// `KeyboardEvent.code`, the key's place, because on layouts like French AZERTY the digit row
/// types symbols without Shift. Shift and Alt make it another shortcut.
fn screen_for_code(code: &str, command: bool, alt: bool, shift: bool) -> Option<Screen> {
    if !command || alt || shift {
        return None;
    }
    match code {
        "Digit1" => Some(Screen::Mail),
        "Digit2" => Some(Screen::Calendar),
        "Digit3" => Some(Screen::Contacts),
        _ => None,
    }
}

/// Handles ⌘1/2/3 (not while a dialog is open): true if the key press was one. A screen
/// without collections (no calendars, no address books: its switch is hidden) does nothing.
fn switch_screen(ui: Ui, event: &web_sys::KeyboardEvent) -> bool {
    if keys::is_composing(event) {
        return false;
    }
    let held = event.meta_key() || event.ctrl_key();
    let Some(screen) = screen_for_code(&event.code(), held, event.alt_key(), event.shift_key())
    else {
        return false;
    };
    let available = match screen {
        Screen::Calendar => ui
            .calendars()
            .with_untracked(|calendars| !calendars.is_empty()),
        Screen::Contacts => ui.address_books().with_untracked(|books| !books.is_empty()),
        _ => true,
    };
    if available && !keys::dialog_open() {
        ui.show(screen);
    }
    true
}

/// ⌘P prints, ⌘O opens the message in a window of its own, ⌘F and ⌘K go to the search box
/// (Ctrl elsewhere), not while a dialog is open: true if the key press was one of them.
fn command_letter(ui: Ui, event: &web_sys::KeyboardEvent) -> bool {
    let held = event.meta_key() || event.ctrl_key();
    let (key, alt) = (event.key(), event.alt_key());
    let button = if is_print_key(&key, held, alt) {
        Some("print")
    } else if is_open_key(&key, held, alt) {
        Some("open-window")
    } else {
        None
    };
    if let Some(button) = button {
        event.prevent_default();
        if !keys::dialog_open() {
            keys::click_shortcut_for(button, ui.message.get_untracked());
        }
        return true;
    }
    if !is_search_key(&key, held, alt) {
        return false;
    }
    event.prevent_default();
    if !keys::dialog_open() {
        keys::focus("#search");
    }
    true
}

/// ⌘A (Ctrl+A elsewhere) outside a text field and the message list, which selects its rows:
/// the text of the open message or of the source dialog, never the whole window. True if the
/// key press was one.
fn select_message_text(event: &web_sys::KeyboardEvent) -> bool {
    let held = event.meta_key() || event.ctrl_key();
    if !held || event.alt_key() || !event.key().eq_ignore_ascii_case("a") || keys::is_typing(event)
    {
        return false;
    }
    event.prevent_default();
    if keys::dialog_open() {
        keys::select_text("dialog[open] .source-view");
    } else if !keys::select_text(".reader pre.body") {
        // The text in the sandboxed frame is out of reach: there, the next press selects it.
        keys::focus(".reader iframe.html-body");
    }
    true
}

/// App-wide keys, outside text fields, dialogs and the compose window. ⌘, opens the settings
/// and ⌘P prints the open message from text fields too, as in other apps; the webview's own
/// printing (`WebView2` has one) never runs, it would print without the print view.
pub(crate) fn handle(ui: Ui) {
    let _keys = window_event_listener(leptos::ev::keydown, move |event| {
        if keys::in_compose(&event) || event.default_prevented() {
            return;
        }
        let held = event.meta_key() || event.ctrl_key();
        if is_settings_key(&event.key(), held, event.alt_key()) {
            if !keys::dialog_open() {
                ui.show(Screen::Settings);
                event.prevent_default();
            }
            return;
        }
        if switch_screen(ui, &event) {
            event.prevent_default();
            return;
        }
        if command_letter(ui, &event) || select_message_text(&event) {
            return;
        }
        if !keys::is_plain_shortcut(&event) {
            return;
        }
        let handled = match command(&shortcut_key(&event.key(), event.shift_key())) {
            _ if event.key() == "Escape" && ui.screen().get_untracked() == Screen::Settings => {
                ui.close_settings();
                true
            }
            Some(Command::Press(name)) => {
                keys::click_shortcut_for(name, ui.message.get_untracked())
            }
            Some(Command::Focus(selector)) => keys::focus(selector),
            Some(Command::Help) => {
                ui.dialog().set(Some(Dialog::Shortcuts));
                true
            }
            Some(Command::List) | None => false,
        };
        if handled {
            event.prevent_default();
        }
    });
}

/// How several messages are selected with the mouse, with this platform's command key.
fn click_hint() -> String {
    let command = if keys::is_mac() { "⌘" } else { "Ctrl" };
    format!(
        "They work outside text fields; {command}-click and Shift-click select several messages."
    )
}

/// The overlay listing every shortcut (`?`).
#[component]
pub(crate) fn ShortcutsOverlay() -> impl IntoView {
    let ui = expect_context::<Ui>();
    let close = move || ui.close_dialog(|dialog| *dialog == Dialog::Shortcuts);
    let open = move || {
        ui.dialog()
            .with(|dialog| *dialog == Some(Dialog::Shortcuts))
    };
    view! {
        <Modal open=Signal::derive(open) on_close=close class="shortcuts-dialog">
            <div class="dialog-body">
                <div class="dialog-header">
                    <div class="dialog-icon"><Icon icon=icondata::LuKeyboard /></div>
                    <div>
                        <h3>"Keyboard shortcuts"</h3>
                        <p>{click_hint()}</p>
                    </div>
                </div>
                <div class="shortcut-sections">
                    {SECTIONS
                        .iter()
                        .map(|(title, shortcuts)| {
                            view! {
                                <section class="shortcut-section">
                                    <h4>{*title}</h4>
                                    <dl class="shortcuts">
                                        {shortcuts
                                            .iter()
                                            .map(|shortcut| {
                                                view! {
                                                    <dt>{shortcut.shown.iter().map(|key| view! { <kbd>{keys::label(key)}</kbd> }).collect_view()}</dt>
                                                    <dd>{shortcut.description}</dd>
                                                }
                                            })
                                            .collect_view()}
                                    </dl>
                                </section>
                            }
                        })
                        .collect_view()}
                </div>
                <div class="dialog-actions">
                    <button type="button" class="primary" autofocus on:click=move |_| close()>"Done"</button>
                </div>
            </div>
        </Modal>
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[test]
    fn command_comma_opens_the_settings() {
        assert!(is_settings_key(",", true, false));
        assert!(
            !is_settings_key(",", false, false),
            "a plain comma is typing"
        );
        assert!(!is_settings_key(",", true, true));
        assert!(!is_settings_key(".", true, false));
    }

    #[test]
    fn command_p_prints() {
        assert!(is_print_key("p", true, false));
        assert!(is_print_key("P", true, false), "with Shift or Caps Lock");
        assert!(!is_print_key("p", false, false), "a plain p is typing");
        assert!(!is_print_key("p", true, true));
        assert_eq!(command("p"), None, "a plain p does nothing");
        assert_eq!(command("a"), None, "a plain a does nothing");
    }

    #[test]
    fn command_o_opens_a_message_window() {
        assert!(is_open_key("o", true, false));
        assert!(is_open_key("O", true, false), "with Shift or Caps Lock");
        assert!(!is_open_key("o", false, false), "a plain o is typing");
        assert!(!is_open_key("o", true, true));
        assert_eq!(command("o"), None, "a plain o does nothing");
    }

    #[test]
    fn command_f_and_command_k_go_to_the_search_box() {
        assert!(is_search_key("f", true, false));
        assert!(is_search_key("K", true, false), "with Shift or Caps Lock");
        assert!(!is_search_key("f", false, false), "a plain f forwards");
        assert!(!is_search_key("k", false, false), "a plain k moves up");
        assert!(!is_search_key("f", true, true));
        assert_eq!(command("f"), Some(Command::Press("f")));
    }

    #[test]
    fn command_digits_switch_the_screen() {
        assert_eq!(
            screen_for_code("Digit1", true, false, false),
            Some(Screen::Mail)
        );
        assert_eq!(
            screen_for_code("Digit2", true, false, false),
            Some(Screen::Calendar)
        );
        assert_eq!(
            screen_for_code("Digit3", true, false, false),
            Some(Screen::Contacts)
        );
        assert_eq!(screen_for_code("Digit4", true, false, false), None);
        assert_eq!(
            screen_for_code("Digit2", false, false, false),
            None,
            "a plain digit is typing"
        );
        assert_eq!(screen_for_code("Digit2", true, true, false), None);
        assert_eq!(screen_for_code("Digit2", true, false, true), None);
        assert_eq!(screen_for_code("Numpad2", true, false, false), None);
    }

    #[test]
    fn every_key_has_one_meaning() {
        let mut seen = HashSet::new();
        for (_, shortcuts) in SECTIONS {
            for shortcut in shortcuts {
                assert!(!shortcut.shown.is_empty(), "{}", shortcut.description);
                for key in shortcut.keys {
                    assert!(seen.insert(*key), "{key} is listed twice");
                }
            }
        }
    }

    #[test]
    fn the_calendar_keys_are_the_calendars_own() {
        for key in ["t", "w", "l", "m", "Enter"] {
            assert_eq!(command(key), None, "{key} is handled by the calendar");
        }
    }

    #[test]
    fn caps_lock_does_not_change_the_meaning_of_a_letter() {
        assert_eq!(
            command(&shortcut_key("R", false)),
            Some(Command::Press("r"))
        );
        assert_eq!(command(&shortcut_key("R", true)), Some(Command::Press("R")));
        assert_eq!(
            command(&shortcut_key("E", false)),
            Some(Command::Press("e"))
        );
        assert_eq!(shortcut_key("!", true), "!");
        assert_eq!(shortcut_key("Delete", false), "Delete");
    }

    #[test]
    fn the_triage_keys_press_their_buttons() {
        assert_eq!(command("e"), Some(Command::Press("e")));
        assert_eq!(command("!"), Some(Command::Press("!")));
        assert_eq!(command("R"), Some(Command::Press("R")));
        assert_eq!(command("r"), Some(Command::Press("r")));
        assert_eq!(command("f"), Some(Command::Press("f")));
        assert_eq!(command("s"), Some(Command::Press("s")));
        assert_eq!(command("u"), Some(Command::Press("u")));
        assert_eq!(command("Backspace"), Some(Command::Press("Delete")));
        assert_eq!(command("?"), Some(Command::Help));
        assert_eq!(command("/"), Some(Command::Focus("#search")));
        assert_eq!(command("j"), None, "the list moves the selection");
        assert_eq!(command("x"), None);
    }
}
