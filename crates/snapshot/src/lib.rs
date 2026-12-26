//! Process-local encrypted snapshots. No durability across restart.
#![cfg(target_os = "linux")]
use json_vault::store as facade;
mod write;
pub use write::SnapshotStore;
