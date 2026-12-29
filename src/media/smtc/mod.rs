//! Windows System Media Transport Controls (SMTC) backend.

#[cfg(target_os = "windows")]
mod backend;
#[cfg(target_os = "windows")]
mod com;
#[cfg(target_os = "windows")]
mod control;
mod util;

#[cfg(target_os = "windows")]
pub use backend::{ControlFlags, SessionDump, SmtcBackend, dump_sessions};
