//! Preferences, recent projects, the saved panel layout and the keymap file, kept in the
//! user's configuration folder (`SPLICE_CONFIG_DIR` overrides it, as the tests do).

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// How many recent projects are remembered.
pub const RECENT_LIMIT: usize = 12;

/// The preferences file.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct Prefs {
    /// Recent projects, newest first.
    pub recent: Vec<PathBuf>,
    /// Seconds between autosaves of a changed project (0: off).
    pub autosave_seconds: u32,
    /// Snap to edits, marks and the playhead while dragging.
    pub snapping: bool,
    /// Trims and deletes ripple.
    pub ripple: bool,
    /// Linked selection.
    pub linked_selection: bool,
    /// Bin view: thumbnails instead of a list.
    pub bin_thumbnails: bool,
    /// Frame cache budget for playback, MiB.
    pub cache_mib: usize,
    /// Play the program's sound.
    pub audio: bool,
    /// The sound output device by name (`None`: the default).
    pub audio_device: Option<String>,
    /// The folder the file browser opens in.
    pub last_folder: Option<PathBuf>,
    /// The folder each kind of file browser was last in (by [`crate::dialogs::Purpose::key`]).
    pub last_folders: std::collections::BTreeMap<String, PathBuf>,
    /// Folders files were last chosen in, newest first (the browser's Recent folders).
    pub recent_folders: Vec<PathBuf>,
    /// The FFmpeg program for H.264 and HEVC when no other encoder opens (`None`: the one on
    /// `PATH`).
    pub ffmpeg: Option<PathBuf>,
    /// The last export's format or preset.
    pub last_export: crate::recipe::Last,
    /// How much of the program picture is drawn, playing and paused.
    pub playback_resolution: crate::resolution::Resolution,
    pub paused_resolution: crate::resolution::Resolution,
    /// Say how many frames were dropped while playing.
    pub show_dropped: bool,
    /// The screen the full-screen picture was last put on, by name.
    pub full_screen_on: Option<String>,
    /// The monitors show proxies where there are some.
    pub use_proxies: bool,
    /// Where proxies go (`None`: beside these preferences).
    pub proxy_folder: Option<PathBuf>,
    /// The input voice-overs are recorded from, by name (`None`: the default), and where to
    /// (`None`: beside the project).
    pub voice_input: Option<String>,
    pub voice_folder: Option<PathBuf>,
    /// How often a proxy's width and height are halved.
    pub proxy_halvings: u8,
    pub proxies_on_import: crate::proxies::OnImport,
    /// Looks saved for titles.
    #[serde(deserialize_with = "crate::title_looks::read")]
    pub title_looks: Vec<crate::title_looks::Look>,
    /// The transition the default key adds.
    #[serde(deserialize_with = "crate::transition_gallery::read")]
    pub default_transition: crate::transition_gallery::Chosen,
    /// The panels are laid out without a column for the assistant.
    pub classic: bool,
    /// Which model the assistant talks to, and what it may do.
    #[serde(deserialize_with = "crate::agent::service::read")]
    pub assistant: crate::agent::service::Settings,
    /// The speech model and the language spoken.
    #[serde(deserialize_with = "crate::speech::read")]
    pub speech: crate::speech::Settings,
    /// Working on one project with others.
    #[serde(deserialize_with = "crate::together::read")]
    pub together: crate::together::Settings,
}

impl Default for Prefs {
    fn default() -> Prefs {
        Prefs {
            recent: Vec::new(),
            autosave_seconds: 30,
            snapping: true,
            ripple: false,
            linked_selection: true,
            bin_thumbnails: false,
            cache_mib: 1024,
            audio: true,
            audio_device: None,
            last_folder: None,
            last_folders: std::collections::BTreeMap::new(),
            recent_folders: Vec::new(),
            ffmpeg: None,
            last_export: crate::recipe::Last::default(),
            playback_resolution: crate::resolution::Resolution::Automatic,
            paused_resolution: crate::resolution::Resolution::Full,
            show_dropped: true,
            full_screen_on: None,
            use_proxies: false,
            proxy_folder: None,
            voice_input: None,
            voice_folder: None,
            proxy_halvings: 1,
            proxies_on_import: Default::default(),
            title_looks: Vec::new(),
            default_transition: Default::default(),
            classic: false,
            assistant: Default::default(),
            speech: Default::default(),
            together: Default::default(),
        }
    }
}

/// Where Splice keeps its settings.
pub fn config_dir() -> PathBuf {
    if let Some(d) = std::env::var_os("SPLICE_CONFIG_DIR").filter(|d| !d.is_empty()) {
        return PathBuf::from(d);
    }
    #[cfg(windows)]
    if let Some(d) = std::env::var_os("APPDATA") {
        return PathBuf::from(d).join("Splice");
    }
    if let Some(d) = std::env::var_os("XDG_CONFIG_HOME").filter(|d| !d.is_empty()) {
        return PathBuf::from(d).join("splice");
    }
    if let Some(h) = std::env::var_os("HOME") {
        return PathBuf::from(h).join(".config").join("splice");
    }
    std::env::temp_dir().join("splice")
}

impl Prefs {
    fn path(dir: &Path) -> PathBuf {
        dir.join("preferences.json")
    }

    /// Reads the preferences (defaults when missing or unreadable).
    pub fn load(dir: &Path) -> Prefs {
        std::fs::read_to_string(Self::path(dir)).ok().and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
    }

    /// Writes the preferences (atomically).
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        let text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        write_atomic(&Self::path(dir), text.as_bytes())
    }

    /// Puts a project at the top of the recent list.
    pub fn add_recent(&mut self, path: &Path) {
        let path = std::fs::canonicalize(path).map(|c| crate::guard::plain(&c)).unwrap_or_else(|_| path.to_path_buf());
        self.recent.retain(|p| p != &path);
        self.recent.insert(0, path);
        self.recent.truncate(RECENT_LIMIT);
    }
}

/// Writes a file through a temporary file in the same folder and a rename, so a crash never
/// leaves half a file.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_atomic_hooked(path, bytes, None)
}

/// [`write_atomic`] for a file only the user is to read.
pub fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    write_through(path, bytes, None, true)
}

/// How a new file is made that only the user can read (elsewhere than on Unix: as the folder has it).
pub fn private(options: &mut std::fs::OpenOptions) -> &mut std::fs::OpenOptions {
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(options, 0o600);
    options
}

/// Where a project write is (for tests that hold a write at a chosen point).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteStage {
    /// The temporary file is open, nothing written yet.
    Write,
    /// The temporary file is written and synced; the rename is next.
    Rename,
}

/// Called at each [`WriteStage`] of a project or autosave write with the destination (tests
/// block in it to force an ordering; the application installs none).
pub type WriteHook = std::sync::Arc<dyn Fn(WriteStage, &Path) + Send + Sync>;

/// [`write_atomic`] with a hook.
pub fn write_atomic_hooked(path: &Path, bytes: &[u8], hook: Option<&WriteHook>) -> std::io::Result<()> {
    write_through(path, bytes, hook, false)
}

fn write_through(path: &Path, bytes: &[u8], hook: Option<&WriteHook>, only_user: bool) -> std::io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "file".into());
    let tmp = path.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    {
        use std::io::Write;
        let mut options = std::fs::File::options();
        options.write(true).create(true).truncate(true);
        let mut f = if only_user {
            let _ = std::fs::remove_file(&tmp);
            private(&mut options).open(&tmp)?
        } else {
            options.open(&tmp)?
        };
        if let Some(h) = hook {
            h(WriteStage::Write, path);
        }
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    if let Some(h) = hook {
        h(WriteStage::Rename, path);
    }
    std::fs::rename(&tmp, path).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefs_round_trip_and_recent_list_is_bounded() {
        let dir = std::env::temp_dir().join(format!("splice-prefs-{}", std::process::id()));
        let mut p = Prefs::default();
        for i in 0..20 {
            p.add_recent(Path::new(&format!("/nowhere/p{i}.splice")));
        }
        p.add_recent(Path::new("/nowhere/p5.splice"));
        assert_eq!(p.recent.len(), RECENT_LIMIT);
        assert_eq!(p.recent[0], Path::new("/nowhere/p5.splice"));
        p.save(&dir).unwrap();
        assert_eq!(Prefs::load(&dir), p);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
