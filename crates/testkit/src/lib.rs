//! Real servers in Docker containers for Hermod's integration tests (feature `it`): a mail
//! server (Dovecot and Postfix through docker-mailserver), Nextcloud and Radicale, a throwaway
//! certificate authority the servers' certificates come from, and a throwaway `GNUPGHOME`.
//!
//! The tests live in `tests/`; they need Docker and run with `scripts/integration.sh`, never
//! in `scripts/check.sh`. Without the feature this crate is empty.
//!
//! Feature `dev` builds `hermod-dev` instead, which seeds the persistent local test servers of
//! `scripts/dev-servers.sh` and the throwaway `GnuPG` home of `scripts/dev-app.sh` (manual
//! click-through tests, `docs/manual-test-checklist.md`). It does not enable `test-roots`:
//! Hermod reaches those servers without TLS, on this computer only.
//!
//! Hermod keeps checking certificates: the test CA is trusted through the test-only feature
//! `test-roots` of the TLS crates (see `hermod_core::test_roots`), which only this crate
//! enables. DAV servers are reached over plain HTTP on 127.0.0.1 with the existing
//! `Transport::PlainLoopback`.

#[cfg(feature = "it")]
pub mod accounts;
#[cfg(any(feature = "it", feature = "dev"))]
pub mod ca;
#[cfg(feature = "it")]
pub mod dav;
#[cfg(feature = "it")]
pub mod docker;
#[cfg(feature = "it")]
pub mod gate;
#[cfg(any(feature = "it", feature = "dev"))]
pub mod gnupg;
#[cfg(feature = "it")]
pub mod mail;
#[cfg(feature = "it")]
mod wait;
