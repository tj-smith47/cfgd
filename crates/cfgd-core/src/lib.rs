//! The library behind the `cfgd` CLI and daemon: config parsing, the
//! reconciler, the provider traits, the state store, the output system and
//! the daemon.
//!
//! The `test-helpers` feature is for tests only. It compiles
//! `test_helpers`, resolves the reconciler's home to a throwaway test
//! directory instead of `$HOME`, and refuses a live user-session read or write
//! whose tool seam is unset. No shipped build enables it.

pub mod backup;
pub mod compliance;
pub mod composition;
pub mod config;
pub mod daemon;
pub mod effective;
pub mod errors;
pub mod exit;
pub mod generate;
pub mod http;
pub mod modules;
pub mod oci;
pub mod output;
pub mod platform;
pub mod providers;
pub mod reconciler;
pub mod retry;
pub mod schema;
pub mod server_client;
pub mod source_judge;
pub mod sources;
pub mod state;

#[cfg(any(test, feature = "test-helpers"))]
pub mod test_helpers;
pub mod upgrade;

mod util;
pub use util::*;

// The `openssl` dependency exists only to switch on its `vendored` feature for
// git2's libgit2 build; no code here calls it. Naming it keeps cargo's
// unused-dependency lint quiet without allowing that lint for the whole crate.
#[cfg(not(windows))]
use openssl as _;

pub use daemon::resolve_default_ipc_path;
pub use modules::declared_modules_dir;
pub use sources::{
    display_source_origin, load_sources_lockfile, remove_source_lock_entry, save_sources_lockfile,
    update_source_lock_entry,
};

#[cfg(test)]
mod tests;
