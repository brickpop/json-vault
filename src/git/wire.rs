//! Shared protocol v1 commands. The transport adds packet lengths and flushes.
use super::*;

pub(super) const REPLY: usize = 1 << 20;
pub(super) fn want(head: ObjectId) -> String {
    format!("want {head} side-band-64k ofs-delta no-progress")
}
pub(super) fn update(old: ObjectId, head: ObjectId) -> String {
    format!(
        "{old} {head} {MAIN}\0report-status object-format={}",
        head.kind()
    )
}

// Only an explicit refusal is conclusive. An incomplete report can still
// mean the update arrived. Never use the host's prose as a reason code.
pub(super) fn report(unpack: &str, status: &str) -> Option<bool> {
    if unpack.trim_end() != "unpack ok" {
        return None;
    }
    if status.trim_end() == format!("ok {MAIN}") {
        Some(true)
    } else if status.starts_with(&format!("ng {MAIN} ")) {
        Some(false)
    } else {
        None
    }
}
