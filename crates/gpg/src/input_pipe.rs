//! The input of a gpgsm run on Windows. gpgsm reads stdin as text there (CRLF becomes LF, a
//! Ctrl-Z byte ends it), which would change what is signed, verified or decrypted, so it gets
//! its input as a file instead: a named pipe, so the plaintext of a message never touches the
//! disk. The pipe has a random name (128 bits), refuses remote clients and lets only its owner
//! and the system connect (`D:P(A;;GA;;;OW)(A;;GA;;;SY)`). The first client gets the input,
//! then the pipe is closed; whatever was not read is thrown away.

use std::ffi::{OsStr, OsString};
use std::io;
use std::num::NonZeroU8;

use interprocess::os::windows::named_pipe::tokio::{PipeListener, PipeStream};
use interprocess::os::windows::named_pipe::{PipeListenerOptions, PipeMode, pipe_mode};
use interprocess::os::windows::security_descriptor::SecurityDescriptor;
use tokio::io::AsyncWriteExt;
use widestring::U16CString;

/// Full access for the pipe's owner and the system, nothing for anyone else, nothing inherited.
const OWNER_AND_SYSTEM_ONLY: &str = "D:P(A;;GA;;;OW)(A;;GA;;;SY)";

/// A named pipe waiting for gpgsm to open it and read its input.
pub(crate) struct InputPipe {
    path: OsString,
    listener: PipeListener<pipe_mode::None, pipe_mode::Bytes>,
}

impl InputPipe {
    pub(crate) fn create() -> io::Result<Self> {
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|error| io::Error::other(error.to_string()))?;
        let path = format!(
            r"\\.\pipe\hermod-gpgsm-{:032x}",
            u128::from_be_bytes(random)
        );
        let access = U16CString::from_str(OWNER_AND_SYSTEM_ONLY).map_err(io::Error::other)?;
        let listener = PipeListenerOptions::new()
            .path(path.as_str())
            .mode(PipeMode::Bytes)
            // The client's instance and the one the listener makes for a next client, which
            // is closed as soon as the first one connected.
            .instance_limit(NonZeroU8::new(2))
            .accept_remote(false)
            .security_descriptor(Some(SecurityDescriptor::deserialize(&access)?))
            .create_tokio_send_only::<pipe_mode::Bytes>()?;
        Ok(Self {
            path: path.into(),
            listener,
        })
    }

    /// The path gpgsm opens as its input file.
    pub(crate) fn path(&self) -> &OsStr {
        &self.path
    }

    /// Waits for the first client, writes `input` to it and waits until it has read all of it.
    /// Run it alongside the reader: a large input does not fit into the pipe's buffer.
    pub(crate) async fn serve(self, input: &[u8]) -> io::Result<()> {
        let Self { listener, .. } = self;
        let stream = Discarding(listener.accept().await?);
        drop(listener);
        let mut writer = &stream.0;
        writer.write_all(input).await?;
        stream.0.flush().await
    }
}

/// Throws away what the reader did not read when dropped (after an error, or when the run
/// ended first), instead of leaving it to interprocess' background flush.
struct Discarding(PipeStream<pipe_mode::None, pipe_mode::Bytes>);

impl Drop for Discarding {
    fn drop(&mut self) {
        self.0.assume_flushed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;

    #[tokio::test]
    async fn a_reader_gets_large_binary_input_whole() {
        let input: Vec<u8> = (0..8 * 1024 * 1024_u32)
            .map(|index| u8::try_from(index % 251).unwrap())
            .collect();
        let pipe = InputPipe::create().unwrap();
        let path = pipe.path().to_owned();
        let reader = tokio::task::spawn_blocking(move || {
            let mut read = Vec::new();
            std::fs::File::open(path)
                .and_then(|mut file| file.read_to_end(&mut read))
                .map(|_| read)
        });
        pipe.serve(&input).await.unwrap();
        assert!(reader.await.unwrap().unwrap() == input);
    }

    #[tokio::test]
    async fn pipes_have_names_of_their_own_and_go_away_unread() {
        let first = InputPipe::create().unwrap();
        let second = InputPipe::create().unwrap();
        assert_ne!(first.path(), second.path());
        let path = first.path().to_owned();
        drop(first);
        // Tokio closes the handle on its next turn.
        let closed = async {
            loop {
                match std::fs::File::open(&path) {
                    Ok(_) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => break,
                    Err(error) => panic!("{error}"),
                }
            }
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), closed)
            .await
            .expect("the pipe is gone");
    }
}
