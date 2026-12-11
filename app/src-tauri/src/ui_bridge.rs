//! The UI test bridge (cargo feature `ui-bridge`, which implies `demo`; debug builds only): the
//! browser tests in `app/ui-tests` run the UI in a browser and send its commands here, where
//! they go through the real Tauri IPC (capabilities included) to the real command handlers of
//! the demo app. Its windows stay hidden and blank; the browser shows the pages instead.
//!
//! The protocol is one JSON object per line, with no network socket at all. On stdin:
//! - `{"id": 1, "window": "main", "cmd": "list_accounts", "args": {...}}` calls a command,
//! - `{"id": 2, "window": "main", "listen": "hermod://engine"}` forwards an event.
//!
//! On stdout, each line starting with [`PREFIX`]:
//! - `{"id": 1, "ok": ...}` or `{"id": 1, "error": ...}` answers a call or a listen,
//! - `{"event": "...", "window": "main", "payload": ...}` is an event for that window,
//! - `{"windows": ["main", "compose-1"]}` whenever the set of windows changed.
//!
//! The app quits when stdin closes.

#[cfg(not(debug_assertions))]
compile_error!("the UI test bridge (feature ui-bridge) is for debug builds only");

use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::time::Duration;
use tauri::ipc::{CallbackFn, InvokeBody, InvokeError, InvokeResponse, InvokeResponseBody};
use tauri::webview::InvokeRequest;
use tauri::{AppHandle, Listener, Manager, Url};

/// What starts every line of the bridge on stdout (other output may share the stream).
const PREFIX: &str = "@hermod-bridge ";

/// How often the window list is checked for opened and closed windows.
const WINDOW_POLL: Duration = Duration::from_millis(100);

/// Commands that would show native UI on the test machine (dialogs, other apps); refused.
const REFUSED: &[&str] = &[
    "open_url",
    "open_attachment",
    "save_attachment",
    "save_all_attachments",
];

/// One request line.
#[derive(Debug, PartialEq)]
struct Request {
    id: u64,
    window: String,
    cmd: Option<String>,
    args: Value,
    listen: Option<String>,
}

impl Request {
    fn parse(line: &str) -> Result<Self, String> {
        let mut value: Value = serde_json::from_str(line).map_err(|error| error.to_string())?;
        let text =
            |value: &Value, key: &str| value.get(key).and_then(Value::as_str).map(str::to_owned);
        Ok(Self {
            id: value.get("id").and_then(Value::as_u64).ok_or("no id")?,
            window: text(&value, "window").ok_or("no window")?,
            cmd: text(&value, "cmd"),
            listen: text(&value, "listen"),
            args: value.get_mut("args").map_or(Value::Null, Value::take),
        })
    }
}

/// Starts answering requests from stdin and reporting the windows.
pub(crate) fn start(app: &AppHandle) {
    let requests = app.clone();
    std::thread::spawn(move || {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            match Request::parse(&line) {
                Ok(request) => handle(&requests, request),
                Err(error) => send(&json!({ "error": error })),
            }
        }
        requests.exit(0);
    });
    let windows = app.clone();
    std::thread::spawn(move || {
        let mut known = BTreeSet::new();
        loop {
            let labels: BTreeSet<String> = windows.webview_windows().into_keys().collect();
            if labels != known {
                send(&json!({ "windows": labels }));
                known = labels;
            }
            std::thread::sleep(WINDOW_POLL);
        }
    });
}

fn handle(app: &AppHandle, request: Request) {
    let id = request.id;
    let Some(window) = app.get_webview_window(&request.window) else {
        send(&json!({ "id": id, "error": format!("no window {}", request.window) }));
        return;
    };
    if let Some(event) = request.listen {
        let label = request.window.clone();
        let name = event.clone();
        window.listen(event, move |message| {
            let payload = serde_json::from_str::<Value>(message.payload()).unwrap_or(Value::Null);
            send(&json!({ "event": name, "window": label, "payload": payload }));
        });
        send(&json!({ "id": id, "ok": null }));
        return;
    }
    let Some(cmd) = request.cmd else {
        send(&json!({ "id": id, "error": "neither cmd nor listen" }));
        return;
    };
    if REFUSED.contains(&cmd.as_str()) {
        send(&json!({ "id": id, "error": format!("{cmd} is not available in UI tests") }));
        return;
    }
    let Ok(url) = Url::parse("tauri://localhost/index.html") else {
        return;
    };
    let invoke = InvokeRequest {
        cmd,
        callback: CallbackFn(0),
        error: CallbackFn(1),
        url,
        body: InvokeBody::Json(request.args),
        headers: tauri::http::HeaderMap::default(),
        invoke_key: app.invoke_key().to_owned(),
    };
    // On the main thread, like the webview's own IPC: synchronous commands run there.
    let dispatched = app.run_on_main_thread(move || {
        window.on_message(
            invoke,
            Box::new(move |_webview, _cmd, response, _callback, _error| {
                send(&answer(id, response));
            }),
        );
    });
    if let Err(error) = dispatched {
        send(&json!({ "id": id, "error": error.to_string() }));
    }
}

/// The line answering request `id` with `response`.
fn answer(id: u64, response: InvokeResponse) -> Value {
    match response {
        InvokeResponse::Ok(InvokeResponseBody::Json(text)) => {
            json!({ "id": id, "ok": serde_json::from_str::<Value>(&text).unwrap_or(Value::Null) })
        }
        InvokeResponse::Ok(InvokeResponseBody::Raw(bytes)) => json!({ "id": id, "ok": bytes }),
        InvokeResponse::Err(InvokeError(error)) => json!({ "id": id, "error": error }),
    }
}

fn send(line: &Value) {
    let mut stdout = std::io::stdout().lock();
    // The test runner reading the other end is gone if this fails; nothing to tell.
    let _ = writeln!(stdout, "{PREFIX}{line}");
    let _ = stdout.flush();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_carry_the_id_and_the_json_value() {
        let ok = answer(
            3,
            InvokeResponse::Ok(InvokeResponseBody::Json("[1,2]".to_owned())),
        );
        assert_eq!(ok, json!({ "id": 3, "ok": [1, 2] }));
        let error = answer(4, InvokeResponse::Err(InvokeError(json!("no such mail"))));
        assert_eq!(error, json!({ "id": 4, "error": "no such mail" }));
    }

    #[test]
    fn requests_name_a_command_or_an_event() {
        let call = Request::parse(r#"{"id":1,"window":"main","cmd":"app_info"}"#).expect("call");
        assert_eq!(call.cmd.as_deref(), Some("app_info"));
        assert_eq!(call.args, Value::Null);
        let listen = Request::parse(r#"{"id":2,"window":"main","listen":"hermod://engine"}"#)
            .expect("listen");
        assert_eq!(listen.listen.as_deref(), Some("hermod://engine"));
        assert!(Request::parse(r#"{"window":"main"}"#).is_err());
    }
}
