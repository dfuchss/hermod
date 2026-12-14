//! The error of a command: a plain message, which the UI gets as the rejected value of its
//! `invoke`, a string (`app/ui/src/tauri.rs`).

use std::fmt;

/// A command's error message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CommandError(String);

pub(crate) type CommandResult<T> = Result<T, CommandError>;

impl fmt::Display for CommandError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// As a JSON string, like the `String` errors the commands had before.
impl serde::Serialize for CommandError {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl From<String> for CommandError {
    fn from(message: String) -> Self {
        Self(message)
    }
}

impl From<&str> for CommandError {
    fn from(message: &str) -> Self {
        Self(message.to_owned())
    }
}

/// The errors commands pass on with `?`, as their messages.
macro_rules! from_error {
    ($($error:ty),+ $(,)?) => {
        $(impl From<$error> for CommandError {
            fn from(error: $error) -> Self {
                Self(error.to_string())
            }
        })+
    };
}

from_error!(
    hermod_engine::Error,
    tauri::Error,
    tauri_plugin_opener::Error,
    std::io::Error,
);

#[cfg(test)]
impl PartialEq<&str> for CommandError {
    fn eq(&self, other: &&str) -> bool {
        self.0 == *other
    }
}

impl CommandError {
    /// Whether the message contains `text`.
    #[cfg(test)]
    pub(crate) fn contains(&self, text: &str) -> bool {
        self.0.contains(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_error_reaches_the_ui_as_its_message() {
        let error = CommandError::from("server and user name are required");
        assert_eq!(
            serde_json::to_string(&error).unwrap(),
            serde_json::to_string("server and user name are required").unwrap()
        );
        let engine = hermod_engine::Error::UnknownAccount("work".to_owned());
        let text = engine.to_string();
        assert_eq!(
            serde_json::to_value(CommandError::from(engine)).unwrap(),
            serde_json::Value::String(text)
        );
    }
}
