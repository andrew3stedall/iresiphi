//! What a manifest says of how a run held a source, for the tests of streaming and spilling.
//!
//! A run reads most sources by column, and those are neither streamed nor spilled. With
//! `IRESIPHI_COLUMNS=never` it reads none that way, so that all tests cover the other one.
#![allow(dead_code)]
use serde_json::Value;

/// Whether the tests may read sources by column.
pub fn by_column() -> bool {
    std::env::var("IRESIPHI_COLUMNS").map_or(true, |mode| mode != "never")
}

/// The entry `name`, `streamed` or `spilled`, that the read record `source` has to have.
/// None when the source was read by column instead.
#[track_caller]
pub fn entry<'a>(source: &'a Value, name: &str) -> Option<&'a Value> {
    let entry = source.get(name);
    if source.get("by_column").is_some() {
        assert!(by_column(), "read by column: {source}");
        assert!(entry.is_none(), "{name} and read by column: {source}");
        return None;
    }
    assert!(entry.is_some(), "not {name}: {source}");
    entry
}
