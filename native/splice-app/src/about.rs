//! Help → About and Help → Licences: which build this is, where settings and crash-recovery
//! files live, the FFmpeg libraries actually loaded, and the licence files the packages install
//! beside the program (`licenses/`, see `native/packaging`).

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// When this process started, as near as the program can tell: the first call (`main` makes it
/// first thing). Start-up timings are measured from it.
pub fn started() -> std::time::Instant {
    static START: OnceLock<std::time::Instant> = OnceLock::new();
    *START.get_or_init(std::time::Instant::now)
}

/// Milliseconds since [`started`].
pub fn uptime_ms() -> u128 {
    started().elapsed().as_millis()
}

/// The desktop identity: the Linux desktop file and icon name, the Wayland app id and X11 class.
pub const APP_ID: &str = "io.github.awtprod.Splice";

/// The version (the workspace's, `native/Cargo.toml`) and where the build came from. Release
/// builds in CI set `SPLICE_BUILD_COMMIT` and `SPLICE_BUILD_DATE` when compiling.
pub struct BuildInfo {
    pub version: &'static str,
    pub commit: Option<&'static str>,
    pub date: Option<&'static str>,
    pub profile: &'static str,
    pub os: &'static str,
    pub arch: &'static str,
}

pub fn build_info() -> BuildInfo {
    BuildInfo {
        version: env!("CARGO_PKG_VERSION"),
        commit: option_env!("SPLICE_BUILD_COMMIT").filter(|s| !s.is_empty()),
        date: option_env!("SPLICE_BUILD_DATE").filter(|s| !s.is_empty()),
        profile: if cfg!(debug_assertions) { "debug" } else { "release" },
        os: std::env::consts::OS,
        arch: std::env::consts::ARCH,
    }
}

impl BuildInfo {
    /// `0.2.0-alpha.1 (commit 1a2b3c4d5e6f, built 2026-12-07, release, linux-x86_64)`.
    pub fn line(&self) -> String {
        let mut parts = Vec::new();
        match self.commit {
            Some(c) => parts.push(format!("commit {}", &c[..c.len().min(12)])),
            None => parts.push("local build".to_string()),
        }
        if let Some(d) = self.date {
            parts.push(format!("built {d}"));
        }
        parts.push(self.profile.to_string());
        parts.push(format!("{}-{}", self.os, self.arch));
        format!("{} ({})", self.version, parts.join(", "))
    }
}

/// The FFmpeg libraries this process loaded, one line each (version and licence as the libraries
/// report them). Read once: they cannot change while running.
pub fn ffmpeg_lines() -> &'static [String] {
    static LINES: OnceLock<Vec<String>> = OnceLock::new();
    LINES.get_or_init(|| {
        splice_media::library_info()
            .libraries
            .iter()
            .map(|l| format!("{} {} ({})", l.name, l.version, l.license))
            .collect()
    })
}

/// The About window's text, also what "Copy details" puts on the clipboard.
pub fn details(
    config_dir: &Path,
    autosave_dir: &Path,
    log_dir: &Path,
    gpu: Option<&str>,
    renderer: &str,
) -> Vec<(String, String)> {
    let mut rows = vec![
        ("Version".to_string(), build_info().line()),
        ("System".to_string(), crate::crashlog::os_description().to_string()),
    ];
    if let Some(g) = gpu {
        rows.push(("GPU".to_string(), g.to_string()));
    }
    rows.push(("Program renderer".to_string(), renderer.to_string()));
    for (i, l) in ffmpeg_lines().iter().enumerate() {
        rows.push((if i == 0 { "FFmpeg".to_string() } else { String::new() }, l.clone()));
    }
    rows.push(("Settings".to_string(), config_dir.display().to_string()));
    rows.push(("Crash recovery".to_string(), autosave_dir.display().to_string()));
    rows.push(("Logs and crash reports".to_string(), log_dir.display().to_string()));
    rows.push((
        "Licences".to_string(),
        licenses_dir().map(|d| d.display().to_string()).unwrap_or_else(|| "not installed with this build".to_string()),
    ));
    rows
}

/// The licence files: `SPLICE_LICENSES_DIR` if set, else `licenses` beside the program (the
/// Windows installation folder, `/usr/lib/splice-video-editor` for the .deb, the tarball's folder).
pub fn licenses_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("SPLICE_LICENSES_DIR").filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(d));
    }
    let exe = std::env::current_exe().ok()?;
    let exe = exe.canonicalize().unwrap_or(exe);
    let dir = exe.parent()?.join("licenses");
    dir.is_dir().then_some(dir)
}

/// The window and taskbar icon (the packages' 256-pixel icon).
pub fn window_icon() -> egui::IconData {
    let bytes: &[u8] = include_bytes!("../../packaging/icons/splice-256.png");
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::ALPHA);
    let mut reader = decoder.read_info().expect("the bundled icon is a PNG");
    let mut rgba = vec![0; reader.output_buffer_size().expect("icon size")];
    let info = reader.next_frame(&mut rgba).expect("the bundled icon decodes");
    rgba.truncate(info.buffer_size());
    assert_eq!(info.color_type, png::ColorType::Rgba, "the bundled icon is RGBA");
    egui::IconData { rgba, width: info.width, height: info.height }
}

/// Files above this size, or with a NUL byte in their first 8 KiB, are listed but not shown
/// (the FFmpeg source tarballs, .deb inputs).
const MAX_TEXT: u64 = 2 << 20;

pub struct LicenceFile {
    /// Relative to the licences folder, `/`-separated.
    pub name: String,
    pub path: PathBuf,
    pub text: bool,
}

/// Help → Licences: the licence files on the left, the chosen one's text on the right.
pub struct LicenceViewer {
    pub dir: Option<PathBuf>,
    pub files: Vec<LicenceFile>,
    pub selected: usize,
    lines: Vec<String>,
}

impl LicenceViewer {
    pub fn open(dir: Option<PathBuf>) -> Self {
        let mut files = Vec::new();
        if let Some(d) = &dir {
            collect(d, d, &mut files);
        }
        // The index first, then Splice's own licence, then the rest by name.
        let rank = |n: &str| match n {
            "README.txt" => 0,
            "SPLICE-LICENSE.txt" => 1,
            _ => 2,
        };
        files.sort_by(|a, b| (rank(&a.name), &a.name).cmp(&(rank(&b.name), &b.name)));
        let mut v = LicenceViewer { dir, files, selected: 0, lines: Vec::new() };
        v.select(0);
        v
    }

    pub fn select(&mut self, i: usize) {
        self.selected = i;
        self.lines = match self.files.get(i) {
            None => match &self.dir {
                None => vec![
                    "No licence files were installed with this build.".to_string(),
                    "The Windows installer and the Linux packages put them in a `licenses` folder beside".to_string(),
                    "the program; set SPLICE_LICENSES_DIR to read them from somewhere else.".to_string(),
                ],
                Some(d) => vec![format!("{} has no licence files.", d.display())],
            },
            Some(f) if !f.text => {
                vec![format!("{} is not a text file (source archive); open the folder to see it.", f.name)]
            }
            Some(f) => match std::fs::read(&f.path) {
                Ok(b) => String::from_utf8_lossy(&b).lines().map(|l| l.replace('\t', "    ")).collect(),
                Err(e) => vec![format!("{}: {e}", f.path.display())],
            },
        };
    }

    /// The text currently shown, line by line.
    pub fn lines(&self) -> &[String] {
        &self.lines
    }

    pub fn ui(&mut self, ui: &mut egui::Ui) {
        let height = ui.available_height().max(200.0);
        let mut pick = None;
        ui.horizontal_top(|ui| {
            ui.vertical(|ui| {
                ui.set_width(260.0);
                egui::ScrollArea::vertical().id_salt("licence-files").max_height(height).show(ui, |ui| {
                    for (i, f) in self.files.iter().enumerate() {
                        if ui.selectable_label(i == self.selected, &f.name).clicked() {
                            pick = Some(i);
                        }
                    }
                });
            });
            ui.separator();
            ui.vertical(|ui| {
                let font = egui::TextStyle::Monospace.resolve(ui.style());
                let row = ui.fonts_mut(|f| f.row_height(&font));
                egui::ScrollArea::both().id_salt(("licence-text", self.selected)).max_height(height).show_rows(
                    ui,
                    row,
                    self.lines.len(),
                    |ui, range| {
                        for l in &self.lines[range] {
                            ui.add(egui::Label::new(egui::RichText::new(l).monospace()).extend());
                        }
                    },
                );
            });
        });
        if let Some(i) = pick {
            self.select(i);
        }
    }
}

fn collect(root: &Path, dir: &Path, out: &mut Vec<LicenceFile>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut entries: Vec<_> = rd.flatten().collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let path = e.path();
        if path.is_dir() {
            collect(root, &path, out);
            continue;
        }
        let name = path.strip_prefix(root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        out.push(LicenceFile { text: is_text(&path), name, path });
    }
}

fn is_text(path: &Path) -> bool {
    use std::io::Read;
    let Ok(meta) = std::fs::metadata(path) else { return false };
    if meta.len() > MAX_TEXT {
        return false;
    }
    let mut head = [0u8; 8192];
    let Ok(mut f) = std::fs::File::open(path) else { return false };
    let n = f.read(&mut head).unwrap_or(0);
    !head[..n].contains(&0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_workspace_version() {
        let line = build_info().line();
        assert!(line.starts_with(env!("CARGO_PKG_VERSION")), "{line}");
    }

    #[test]
    fn viewer_lists_text_and_marks_archives() {
        let dir = std::env::temp_dir().join(format!("splice-licences-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("ffmpeg/source")).unwrap();
        std::fs::write(dir.join("README.txt"), "index").unwrap();
        std::fs::write(dir.join("SPLICE-LICENSE.txt"), "placeholder").unwrap();
        std::fs::write(dir.join("THIRD-PARTY-RUST.txt"), "MIT\tlicence\nline two").unwrap();
        std::fs::write(dir.join("ffmpeg/source/ffmpeg-8.1.3.tar.xz"), [0xfd, b'7', b'z', 0, 0]).unwrap();
        let mut v = LicenceViewer::open(Some(dir.clone()));
        let names: Vec<_> = v.files.iter().map(|f| f.name.as_str()).collect();
        assert_eq!(
            names,
            ["README.txt", "SPLICE-LICENSE.txt", "THIRD-PARTY-RUST.txt", "ffmpeg/source/ffmpeg-8.1.3.tar.xz"]
        );
        assert_eq!(v.lines(), ["index"]);
        v.select(2);
        assert_eq!(v.lines(), ["MIT    licence", "line two"]);
        v.select(3);
        assert!(v.lines()[0].contains("not a text file"), "{:?}", v.lines());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn viewer_without_licences_says_so() {
        let v = LicenceViewer::open(None);
        assert!(v.files.is_empty());
        assert!(v.lines()[0].contains("No licence files"));
    }

    #[test]
    fn window_icon_decodes() {
        let icon = window_icon();
        assert_eq!((icon.width, icon.height), (256, 256));
        assert_eq!(icon.rgba.len(), 256 * 256 * 4);
    }
}
