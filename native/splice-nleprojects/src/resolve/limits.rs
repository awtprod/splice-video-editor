//! The reading limits, overridable once per process (the `--limit NAME=VALUE` option), so the
//! reference's tests that lower a limit (`mock.patch.object(source, 'MAX_ROWS', 5)`) exercise the
//! same bound here.

use std::collections::HashMap;
use std::sync::OnceLock;

static OVERRIDES: OnceLock<HashMap<String, i64>> = OnceLock::new();

/// Names that may be overridden.
pub const NAMES: [&str; 12] = [
    "MAX_DRP_BYTES",
    "MAX_MEMBERS",
    "MAX_MEMBER_BYTES",
    "MAX_XML_BYTES",
    "MAX_ELEMENTS",
    "MAX_DB_BYTES",
    "MAX_ROWS",
    "MAX_LOAD_BYTES",
    "MAX_VALUE_BYTES",
    "MAX_LISTED",
    "MAX_SCANNED",
    "MAX_LIST_SECONDS",
];

/// Set the overrides (first call wins). Unknown names are refused.
pub fn set(overrides: HashMap<String, i64>) -> Result<(), String> {
    if let Some(bad) = overrides.keys().find(|k| !NAMES.contains(&k.as_str())) {
        return Err(format!("unknown limit {bad}"));
    }
    OVERRIDES.set(overrides).map_err(|_| "limits are already set".to_string())
}

/// A limit's value.
pub fn get(name: &str, default: i64) -> i64 {
    OVERRIDES.get().and_then(|m| m.get(name).copied()).unwrap_or(default)
}

/// As usize (negative becomes 0).
pub fn size(name: &str, default: usize) -> usize {
    get(name, default as i64).max(0) as usize
}
