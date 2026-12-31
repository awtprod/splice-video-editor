//! How file paths are written into projects and reports.

use std::path::{Path, PathBuf};

/// A Windows verbatim path (`\\?\C:\x`, `\\?\UNC\server\share\x`, which `canonicalize`
/// returns) in its ordinary form (`C:\x`, `\\server\share\x`), for anything shown or stored in a
/// file (an AAF locator, a project's media path, a report); other paths unchanged.
pub fn plain(p: &Path) -> PathBuf {
    if cfg!(windows) { PathBuf::from(plain_text(&p.to_string_lossy())) } else { p.to_path_buf() }
}

/// [`plain`] on text (on every system, so it is tested everywhere).
pub fn plain_text(p: &str) -> String {
    if let Some(rest) = p.strip_prefix(r"\\?\UNC\") {
        return format!(r"\\{rest}");
    }
    if let Some(rest) = p.strip_prefix(r"\\?\") {
        let b = rest.as_bytes();
        // Only a drive path: other verbatim forms (`\\?\Volume{..}`) have no ordinary spelling.
        if b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            return rest.to_string();
        }
    }
    p.to_string()
}
