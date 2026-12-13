//! The toast stack in the corner of the window: several at once, newest at the bottom.
//! Confirmations and hints fade out; errors stay until dismissed, and repeats of the same
//! error merge into one toast with a count. A toast may carry one action: Undo for the hold
//! window, Reconnect, or Enter password.

use crate::errors::ErrorKind;
use crate::icon::Icon;
use crate::state::{NoticeKind, Ui};
use leptos::prelude::*;

/// What the button on a toast does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ToastAction {
    /// Takes back a move, delete, archive or junk action; `ids` are selected again.
    Undo { action: i64, ids: Vec<i64> },
    /// Takes sent mail back into the compose window.
    UndoSend { action: i64 },
    /// Sets `flag` back to `set` on `ids` (flag changes are not held, they are reversed).
    UndoFlag {
        ids: Vec<i64>,
        flag: &'static str,
        set: bool,
    },
    /// Connects every account again now, ending the wait between attempts. Not "Retry": what
    /// failed (opening a message, say) is not repeated, so the button says what it does.
    Reconnect,
    /// Asks for the account's password again.
    EnterPassword(String),
    /// Asks whether to use the address a DAV account's discovery was redirected to as the
    /// account's URL (`target`, which is only shown: the backend knows the address).
    UseAddress { account: String, target: String },
}

impl ToastAction {
    fn label(&self) -> String {
        match self {
            Self::Undo { .. } | Self::UndoSend { .. } | Self::UndoFlag { .. } => "Undo".to_owned(),
            Self::Reconnect => "Reconnect".to_owned(),
            Self::EnterPassword(_) => "Enter password".to_owned(),
            Self::UseAddress { target, .. } => format!("Use {}", crate::status::origin_of(target)),
        }
    }
}

/// A toast to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NewToast {
    pub kind: NoticeKind,
    pub text: String,
    pub action: Option<ToastAction>,
    /// Errors of the same group and text merge.
    pub group: Option<ErrorKind>,
}

impl NewToast {
    pub(crate) fn new(kind: NoticeKind, text: impl Into<String>) -> Self {
        Self {
            kind,
            text: text.into(),
            action: None,
            group: None,
        }
    }

    #[must_use]
    pub(crate) fn with_action(mut self, action: ToastAction) -> Self {
        self.action = Some(action);
        self
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Toast {
    pub id: u64,
    pub kind: NoticeKind,
    pub text: String,
    pub action: Option<ToastAction>,
    /// How often this error happened since it was shown.
    pub count: u32,
    group: Option<ErrorKind>,
}

/// At most this many toasts show; older confirmations make room first, then older errors.
const MAX_TOASTS: usize = 4;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct ToastStack {
    toasts: Vec<Toast>,
    next_id: u64,
}

impl ToastStack {
    pub(crate) fn toasts(&self) -> &[Toast] {
        &self.toasts
    }

    /// Shows `toast`; returns its id (an error that repeats one shown returns that one's id,
    /// with its count raised).
    pub(crate) fn push(&mut self, toast: NewToast) -> u64 {
        if toast.kind == NoticeKind::Error
            && let Some(existing) = self.toasts.iter_mut().find(|shown| {
                shown.kind == NoticeKind::Error
                    && shown.group == toast.group
                    && shown.text == toast.text
            })
        {
            existing.count += 1;
            if toast.action.is_some() {
                existing.action = toast.action;
            }
            return existing.id;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.toasts.push(Toast {
            id,
            kind: toast.kind,
            text: toast.text,
            action: toast.action,
            count: 1,
            group: toast.group,
        });
        while self.toasts.len() > MAX_TOASTS {
            // Never the new one: a stack full of errors must not swallow an Undo.
            let older = &self.toasts[..self.toasts.len() - 1];
            let oldest = older
                .iter()
                .position(|shown| shown.kind != NoticeKind::Error)
                .unwrap_or(0);
            self.toasts.remove(oldest);
        }
        id
    }

    pub(crate) fn dismiss(&mut self, id: u64) {
        self.toasts.retain(|toast| toast.id != id);
    }

    /// Takes away the toast asking about a redirect of DAV account `account` (whatever
    /// address it named): it was settled, or a newer one replaces it.
    pub(crate) fn dismiss_redirect(&mut self, account: &str) {
        self.toasts.retain(|toast| {
            !matches!(&toast.action, Some(ToastAction::UseAddress { account: waiting, .. })
                if waiting == account)
        });
    }

    /// Takes away the error toast of `group` that says `text`, once it no longer applies.
    pub(crate) fn dismiss_error(&mut self, group: ErrorKind, text: &str) {
        self.toasts.retain(|toast| {
            !(toast.kind == NoticeKind::Error && toast.group == Some(group) && toast.text == text)
        });
    }
}

/// The error toast about the change to `title` (of `account`) the server did not take; the
/// conflict banner takes it away once the user chose a version.
pub(crate) fn conflict_notice(account: &str, title: &str) -> NewToast {
    NewToast {
        group: Some(ErrorKind::Conflict),
        ..NewToast::new(
            NoticeKind::Error,
            format!(
                "“{title}” ({account}) was not saved: it changed on the server, or the server \
                 refused it. Choose which version to keep in Contacts or Calendar."
            ),
        )
    }
}

/// The error toast about a DAV account whose discovery leads to another host: it names the
/// host and offers to use that address (the confirmation the mail account form asks for as
/// "I trust ...").
pub(crate) fn redirect_notice(account: &str, from: &str, to: &str) -> NewToast {
    NewToast {
        group: Some(ErrorKind::Other),
        ..NewToast::new(
            NoticeKind::Error,
            format!("{account}: {}", crate::status::redirect_text(from, to)),
        )
        .with_action(ToastAction::UseAddress {
            account: account.to_owned(),
            target: to.to_owned(),
        })
    }
}

/// The stack, bottom right; each toast has its action and a close button.
#[component]
pub(crate) fn Toasts() -> impl IntoView {
    let ui = expect_context::<Ui>();
    view! {
        <div class="toasts" role="status" aria-live="polite">
            <For
                each=move || ui.toasts().with(|stack| stack.toasts().to_vec())
                key=|toast| (toast.id, toast.count)
                children=move |toast| view! { <ToastView toast /> }
            />
        </div>
    }
}

#[component]
fn ToastView(toast: Toast) -> impl IntoView {
    let ui = expect_context::<Ui>();
    let (class, icon) = match toast.kind {
        NoticeKind::Error => ("toast error", icondata::LuCircleAlert),
        NoticeKind::Success => ("toast success", icondata::LuCircleCheck),
        NoticeKind::Info => ("toast info", icondata::LuInfo),
    };
    let id = toast.id;
    let role = (toast.kind == NoticeKind::Error).then_some("alert");
    view! {
        <div class=class role=role>
            <Icon icon />
            <span class="toast-text">{toast.text}</span>
            {(toast.count > 1)
                .then(|| {
                    view! {
                        <span class="toast-count tabular" aria-label=format!("{} times", toast.count)>
                            "×"{toast.count}
                        </span>
                    }
                })}
            {toast
                .action
                .map(|action| {
                    let label = action.label();
                    view! {
                        <button
                            class="toast-action"
                            on:click=move |_| {
                                ui.toasts().update(|stack| stack.dismiss(id));
                                crate::triage::run_toast_action(ui, action.clone());
                            }
                        >
                            {label}
                        </button>
                    }
                })}
            <button
                class="icon-button"
                aria-label="Dismiss"
                on:click=move |_| ui.toasts().update(|stack| stack.dismiss(id))
            >
                <Icon icon=icondata::LuX />
            </button>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn error(text: &str) -> NewToast {
        NewToast {
            group: Some(ErrorKind::Other),
            ..NewToast::new(NoticeKind::Error, text)
        }
    }

    #[test]
    fn a_resolved_conflict_takes_its_toast_away() {
        let mut stack = ToastStack::default();
        stack.push(conflict_notice("cloud", "Eve"));
        stack.push(conflict_notice("cloud", "Kickoff"));
        stack.push(error("Offline."));
        let eve = conflict_notice("cloud", "Eve").text;
        stack.dismiss_error(ErrorKind::Conflict, &eve);
        let left: Vec<_> = stack
            .toasts()
            .iter()
            .map(|toast| toast.text.as_str())
            .collect();
        assert_eq!(left.len(), 2);
        assert!(left[0].starts_with("“Kickoff”"), "{left:?}");
        assert_eq!(left[1], "Offline.");
        // Text alone is not enough: another group's toast saying the same stays.
        stack.push(error(&eve));
        stack.dismiss_error(ErrorKind::Conflict, &eve);
        assert_eq!(stack.toasts().len(), 3);
    }

    #[test]
    fn redirect_toasts_merge_by_account_and_go_when_settled() {
        let mut stack = ToastStack::default();
        let show = |stack: &mut ToastStack, account: &str, to: &str| {
            stack.dismiss_redirect(account);
            stack.push(redirect_notice(account, "cloud.example.org", to));
        };
        // The address varies (nonces): still one toast per account.
        show(&mut stack, "cloud", "https://dav.other.example/a1/");
        show(&mut stack, "cloud", "https://dav.other.example/b2/");
        show(&mut stack, "cloud", "https://dav.other.example:8443/c3/");
        show(&mut stack, "work", "https://dav.other.example/a1/");
        stack.push(error("Offline."));
        assert_eq!(stack.toasts().len(), 3);
        assert!(
            stack.toasts()[0]
                .text
                .contains("https://dav.other.example:8443")
        );
        stack.dismiss_redirect("cloud");
        let left: Vec<_> = stack
            .toasts()
            .iter()
            .map(|toast| toast.text.as_str())
            .collect();
        assert_eq!(left.len(), 2);
        assert!(left[0].starts_with("work:"), "{left:?}");
        assert_eq!(left[1], "Offline.");
    }

    #[test]
    fn the_offline_button_says_it_reconnects() {
        assert_eq!(ToastAction::Reconnect.label(), "Reconnect");
    }

    #[test]
    fn a_redirect_to_another_host_offers_to_use_its_address() {
        let toast = redirect_notice(
            "cloud",
            "cloud.example.org",
            "https://dav.other.example/dav/",
        );
        assert_eq!(toast.kind, NoticeKind::Error);
        assert!(
            toast.text.starts_with("cloud: cloud.example.org sends"),
            "{}",
            toast.text
        );
        assert!(
            toast.text.contains("https://dav.other.example;"),
            "{}",
            toast.text
        );
        let action = toast.action.expect("action");
        assert_eq!(action.label(), "Use https://dav.other.example");
        assert_eq!(
            action,
            ToastAction::UseAddress {
                account: "cloud".to_owned(),
                target: "https://dav.other.example/dav/".to_owned(),
            }
        );
    }

    #[test]
    fn repeated_errors_merge_and_count() {
        let mut stack = ToastStack::default();
        let first = stack.push(error("Offline."));
        let again = stack.push(error("Offline."));
        assert_eq!(first, again);
        assert_eq!(stack.toasts().len(), 1);
        assert_eq!(stack.toasts()[0].count, 2);
        stack.push(error("Another."));
        assert_eq!(stack.toasts().len(), 2);
    }

    #[test]
    fn confirmations_stack_and_never_merge() {
        let mut stack = ToastStack::default();
        let undo = ToastAction::Undo {
            action: 3,
            ids: vec![1],
        };
        let first = stack.push(NewToast::new(NoticeKind::Success, "Archived").with_action(undo));
        let second = stack.push(NewToast::new(NoticeKind::Success, "Archived"));
        assert_ne!(first, second);
        assert_eq!(stack.toasts().len(), 2);
        stack.dismiss(first);
        assert_eq!(stack.toasts().len(), 1);
        assert_eq!(stack.toasts()[0].id, second);
    }

    #[test]
    fn a_full_stack_drops_the_oldest_confirmation_before_any_error() {
        let mut stack = ToastStack::default();
        stack.push(error("Kept."));
        for text in ["one", "two", "three", "four"] {
            stack.push(NewToast::new(NoticeKind::Info, text));
        }
        let texts: Vec<&str> = stack
            .toasts()
            .iter()
            .map(|toast| toast.text.as_str())
            .collect();
        assert_eq!(texts, ["Kept.", "two", "three", "four"]);
    }

    #[test]
    fn a_stack_full_of_errors_still_shows_a_new_undo() {
        let mut stack = ToastStack::default();
        for text in ["a", "b", "c", "d"] {
            stack.push(error(text));
        }
        let undo = ToastAction::Undo {
            action: 1,
            ids: vec![1],
        };
        let archived = stack.push(NewToast::new(NoticeKind::Success, "Archived").with_action(undo));
        let ids: Vec<u64> = stack.toasts().iter().map(|toast| toast.id).collect();
        assert_eq!(ids.len(), MAX_TOASTS);
        assert!(ids.contains(&archived));
        assert_eq!(stack.toasts()[0].text, "b", "the oldest error made room");
    }
}
