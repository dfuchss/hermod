//! Minimal bridge to `window.__TAURI__` (withGlobalTauri).

use js_sys::{Array, Function, Object, Promise, Reflect};
use serde::Serialize;
use serde::de::DeserializeOwned;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

#[wasm_bindgen]
extern "C" {
    #[wasm_bindgen(js_namespace = ["__TAURI__", "core"], js_name = invoke, catch)]
    fn invoke_raw(command: &str, args: JsValue) -> Result<Promise, JsValue>;
    #[wasm_bindgen(js_namespace = ["__TAURI__", "event"], js_name = listen, catch)]
    fn listen_raw(event: &str, handler: &Function) -> Result<Promise, JsValue>;
}

/// Whether the page runs inside Tauri (and not in a plain browser).
pub(crate) fn available() -> bool {
    web_sys::window()
        .and_then(|window| Reflect::get(&window, &JsValue::from_str("__TAURI__")).ok())
        .is_some_and(|tauri| !tauri.is_undefined() && !tauri.is_null())
}

async fn invoke(command: &str, args: JsValue) -> Result<JsValue, JsValue> {
    JsFuture::from(invoke_raw(command, args)?).await
}

/// Calls a request/response command of the backend. `Err` carries the backend's message or a
/// description of the transport failure.
pub(crate) async fn call<R: DeserializeOwned>(
    command: &str,
    arguments: impl Serialize,
) -> Result<R, String> {
    let serializer = serde_wasm_bindgen::Serializer::json_compatible();
    let arguments = arguments
        .serialize(&serializer)
        .map_err(|error| error.to_string())?;
    call_with(command, arguments).await
}

/// The arguments of a command: an object with each one under its camelCase name, as Tauri
/// names the command's `snake_case` parameters.
pub(crate) struct Arguments(Object);

impl Arguments {
    pub(crate) fn new() -> Self {
        Self(Object::new())
    }

    /// Adds the argument `name` (`snake_case`, as the parameter is called).
    pub(crate) fn with(self, name: &str, value: impl Serialize) -> Result<Self, String> {
        let serializer = serde_wasm_bindgen::Serializer::json_compatible();
        let value = value
            .serialize(&serializer)
            .map_err(|error| error.to_string())?;
        Reflect::set(&self.0, &JsValue::from_str(&camel_case(name)), &value)
            .map_err(|error| format!("{name}: {error:?}"))?;
        Ok(self)
    }
}

/// `name` in camelCase, as serde's `rename_all = "camelCase"` writes a `snake_case` field.
fn camel_case(name: &str) -> String {
    let mut camel = String::with_capacity(name.len());
    let mut upper = false;
    for character in name.chars() {
        if character == '_' {
            upper = true;
        } else if upper {
            camel.push(character.to_ascii_uppercase());
            upper = false;
        } else {
            camel.push(character);
        }
    }
    camel
}

/// Calls a request/response command with `arguments`.
pub(crate) async fn call_with_arguments<R: DeserializeOwned>(
    command: &str,
    arguments: Arguments,
) -> Result<R, String> {
    call_with(command, arguments.0.into()).await
}

/// Typed wrappers of request/response commands. Each item
/// `fn name(argument: Type, ...) -> Output;` becomes an `async fn` with these parameters that
/// calls the command `name` (or the one named after `=`) with each argument under its
/// camelCase name, and returns `Result<Output, String>`.
macro_rules! commands {
    (@command $name:ident) => {
        stringify!($name)
    };
    (@command $name:ident $command:literal) => {
        $command
    };
    (@call $command:expr;) => {
        $crate::tauri::call($command, ()).await
    };
    (@call $command:expr; $($argument:ident)+) => {
        $crate::tauri::call_with_arguments(
            $command,
            $crate::tauri::Arguments::new()
                $(.with(stringify!($argument), $argument)?)+,
        )
        .await
    };
    ($(
        $(#[$attribute:meta])*
        $visibility:vis fn $name:ident($($argument:ident: $type:ty),* $(,)?) -> $output:ty
            $(= $command:literal)?;
    )*) => {$(
        $(#[$attribute])*
        $visibility async fn $name($($argument: $type),*) -> Result<$output, String> {
            $crate::tauri::commands!(
                @call $crate::tauri::commands!(@command $name $($command)?); $($argument)*
            )
        }
    )*};
}

pub(crate) use commands;

/// Calls `command` with a channel ([`channel`]) as its only argument, named `name`.
pub(crate) async fn call_with_channel<R: DeserializeOwned>(
    command: &str,
    name: &str,
    channel: &JsValue,
) -> Result<R, String> {
    let arguments = Object::new();
    Reflect::set(&arguments, &JsValue::from_str(name), channel)
        .map_err(|error| format!("{command} failed: {error:?}"))?;
    call_with(command, arguments.into()).await
}

/// A Tauri `Channel` that calls `handler` for each message, to hand to a command: the backend
/// sends through it to this page alone (an event reaches every page that listens to any
/// target). The handler is leaked on purpose, like [`listen`]'s.
pub(crate) fn channel(handler: impl Fn() + 'static) -> Result<JsValue, String> {
    new_channel(Closure::<dyn FnMut(JsValue)>::new(move |_: JsValue| {
        handler();
    }))
}

/// [`channel`] for messages that carry a value: `handler` gets each one, a message that does
/// not deserialize is logged.
pub(crate) fn channel_of<T: DeserializeOwned + 'static>(
    handler: impl Fn(T) + 'static,
) -> Result<JsValue, String> {
    new_channel(Closure::<dyn FnMut(JsValue)>::new(
        move |message: JsValue| match serde_wasm_bindgen::from_value(message) {
            Ok(value) => handler(value),
            Err(error) => {
                web_sys::console::error_1(&format!("bad channel message: {error}").into());
            }
        },
    ))
}

fn new_channel(closure: Closure<dyn FnMut(JsValue)>) -> Result<JsValue, String> {
    let describe = |error: JsValue| format!("no Tauri channel: {error:?}");
    let page: JsValue = web_sys::window()
        .ok_or_else(|| "no Tauri channel: no window".to_owned())?
        .into();
    let core = Reflect::get(&page, &JsValue::from_str("__TAURI__"))
        .and_then(|tauri| Reflect::get(&tauri, &JsValue::from_str("core")))
        .map_err(describe)?;
    let class: Function = Reflect::get(&core, &JsValue::from_str("Channel"))
        .map_err(describe)?
        .dyn_into()
        .map_err(describe)?;
    let callback: Function = closure.as_ref().unchecked_ref::<Function>().clone();
    closure.forget();
    Reflect::construct(&class, &Array::of1(&callback)).map_err(describe)
}

async fn call_with<R: DeserializeOwned>(command: &str, arguments: JsValue) -> Result<R, String> {
    let payload = invoke(command, arguments).await.map_err(|error| {
        error
            .as_string()
            .unwrap_or_else(|| format!("{command} failed: {error:?}"))
    })?;
    serde_wasm_bindgen::from_value(payload).map_err(|error| error.to_string())
}

/// Subscribes to the backend event `event` for the lifetime of the page; returns once the
/// backend registered the listener, so no event sent afterwards is missed. The handler is
/// leaked on purpose (`forget`): the listeners live on the app root and are never removed.
pub(crate) async fn listen<T: DeserializeOwned>(
    event: &'static str,
    handler: impl Fn(T) + 'static,
) -> Result<(), String> {
    let closure = Closure::<dyn FnMut(JsValue)>::new(move |message: JsValue| {
        match Reflect::get(&message, &JsValue::from_str("payload"))
            .and_then(|payload| serde_wasm_bindgen::from_value(payload).map_err(JsValue::from))
        {
            Ok(payload) => handler(payload),
            Err(error) => web_sys::console::error_2(
                &JsValue::from_str(&format!("bad {event} payload")),
                &error,
            ),
        }
    });
    let callback: Function = closure.as_ref().unchecked_ref::<Function>().clone();
    closure.forget();
    let promise = listen_raw(event, &callback).map_err(|error| describe(event, &error))?;
    JsFuture::from(promise)
        .await
        .map(drop)
        .map_err(|error| describe(event, &error))
}

fn describe(event: &str, error: &JsValue) -> String {
    format!("listening to {event} failed: {error:?}")
}

/// The label of this page's window (`main`, `compose-1`, ...), from the global Tauri API.
pub(crate) fn window_label() -> Option<String> {
    let page: JsValue = web_sys::window()?.into();
    let tauri = Reflect::get(&page, &JsValue::from_str("__TAURI__")).ok()?;
    let window = Reflect::get(&tauri, &JsValue::from_str("window")).ok()?;
    let current: Function = Reflect::get(&window, &JsValue::from_str("getCurrentWindow"))
        .ok()?
        .dyn_into()
        .ok()?;
    let handle = current.call0(&window).ok()?;
    Reflect::get(&handle, &JsValue::from_str("label"))
        .ok()?
        .as_string()
}

#[cfg(test)]
mod tests {
    use super::camel_case;

    #[test]
    fn arguments_are_named_as_tauri_expects() {
        assert_eq!(camel_case("id"), "id");
        assert_eq!(camel_case("utc_offset"), "utcOffset");
        assert_eq!(camel_case("allow_unverified"), "allowUnverified");
        assert_eq!(camel_case("discard_waiting"), "discardWaiting");
    }
}
