//! Which files a call touches, and the folders the user has said yes to in this chat: a read is
//! asked about once for a folder, a new file each time unless the user said otherwise, and what
//! makes a folder of files, or changes or takes away a file that is there, always.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::tools::{Kind, Tool};
use crate::guard::resolve;

/// What a call does to files, as far as the user is asked about it.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Touches {
    /// None: it is a change like any other, or a look.
    #[default]
    Nothing,
    /// Reads in these folders.
    Reads(Vec<PathBuf>),
    /// Writes new files into this folder.
    Writes(PathBuf),
    /// Something the user says yes to every time.
    Always,
}

/// What `tool` with these arguments does; `base`: the project's folder.
pub fn touches(tool: &Tool, a: &Value, base: Option<&Path>) -> Touches {
    let given = |k: &str| a[k].as_str().map(|t| PathBuf::from(t.trim()));
    let around = |p: PathBuf| p.parent().map(Path::to_path_buf);
    let read = |p: Option<PathBuf>| p.map_or(Touches::Always, |p| Touches::Reads(vec![p]));
    let write = |p: Option<PathBuf>| p.map_or(Touches::Always, Touches::Writes);
    match tool.name {
        "find_files" => read(given("folder")),
        "import_files" => {
            let all = a["paths"].as_array().into_iter().flatten().filter_map(Value::as_str);
            Touches::Reads(all.filter_map(|p| around(p.trim().into())).collect())
        }
        "relink_media" | "load_look" | "import_captions" => read(given("path").and_then(around)),
        "export_look" | "export_captions" | "export_markers" | "export_aaf" => write(given("path").and_then(around)),
        "export_timeline" => write(given("folder")),
        // (A folder of its own each time.)
        "export_video" if a["format"].as_str().and_then(crate::export::pictures).is_some() => Touches::Always,
        "export_video" if a["path"].is_string() => write(given("path").and_then(around)),
        "export_video" => write(base.map(Path::to_path_buf)),
        "save_project" if a["path"].is_string() => write(given("path").and_then(around)),
        // (What is recorded, and where that and other files go from now on, is the user's to say.)
        "voice_over" if a["action"] == "prepare" && !a["folder"].is_string() => Touches::Nothing,
        "proxies" if a["folder"].is_string() => Touches::Always,
        _ if tool.kind == Kind::Files => Touches::Always,
        _ => Touches::Nothing,
    }
}

/// What a yes to a call that reads allows from then on, as the user is told.
pub(super) fn then_allowed(tool: &Tool, what: &Touches) -> Option<&'static str> {
    let Touches::Reads(folders) = what else { return None };
    let one = folders.windows(2).all(|f| f[0] == f[1]);
    Some(match (Yes::to(tool, folders), one) {
        (Yes::Deep, true) => "It may then go on reading in that folder in this chat.",
        (Yes::Deep, false) => "It may then go on reading in those folders in this chat.",
        (Yes::Files, true) => {
            "It may then go on reading files in that folder in this chat, but not in the folders in it."
        }
        (Yes::Files, false) => {
            "It may then go on reading files in those folders in this chat, but not in the folders in them."
        }
        (Yes::List, _) => "It may then list that folder again in this chat. The files in it are asked about.",
    })
}

/// What a yes to a folder is a yes to.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Yes {
    /// All that is in it, and in the folders in it.
    Deep,
    /// The files in it, not those in its folders.
    Files,
    /// Its list.
    List,
}

impl Yes {
    /// What a yes to a call that reads in `folders` is, for every one of them: what is said of it is
    /// said once. (A yes to one film in the home folder, or to the list of what is there, is none to
    /// all that is in it.)
    fn to(tool: &Tool, folders: &[PathBuf]) -> Yes {
        match (folders.iter().any(|f| resolve(f).is_ok_and(|f| wide(&f))), tool.name == "find_files") {
            (false, _) => Yes::Deep,
            (true, false) => Yes::Files,
            (true, true) => Yes::List,
        }
    }
}

/// The folders of this chat.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folders {
    reads: Vec<(PathBuf, Yes)>,
    writes: Vec<PathBuf>,
}

impl Folders {
    /// Whether the user has said yes to this already. What a link or `..` leads to is where it
    /// is, and what cannot be told is asked.
    pub fn cover(&self, tool: &Tool, args: &Value, what: &Touches) -> bool {
        match what {
            Touches::Nothing => true,
            Touches::Always => false,
            Touches::Writes(folder) => resolve(folder).is_ok_and(|f| self.writes.contains(&f)),
            Touches::Reads(folders) => {
                let listing = tool.name == "find_files";
                // (A file may itself be a link out of its folder.)
                let mut files = Vec::new();
                files.extend(args["path"].as_str());
                files.extend(args["paths"].as_array().into_iter().flatten().filter_map(Value::as_str));
                let homes = files.iter().map(|f| Some(resolve(Path::new(f.trim())).ok()?.parent()?.to_path_buf()));
                let all = homes.chain(folders.iter().map(|f| resolve(f).ok()));
                !folders.is_empty() && all.into_iter().all(|f| f.is_some_and(|f| self.may_read(&f, listing)))
            }
        }
    }

    fn may_read(&self, folder: &Path, listing: bool) -> bool {
        self.reads.iter().any(|(f, yes)| match yes {
            Yes::Deep => folder.starts_with(f),
            Yes::Files => !listing && folder == f,
            Yes::List => listing && folder == f,
        })
    }

    /// The user's yes to a call; `writes`: to every new file in its folder too.
    pub fn allow(&mut self, tool: &Tool, what: &Touches, writes: bool) {
        match what {
            Touches::Reads(folders) => {
                let (yes, listing) = (Yes::to(tool, folders), tool.name == "find_files");
                for folder in folders.iter().filter_map(|f| resolve(f).ok()) {
                    if !self.may_read(&folder, listing) {
                        self.reads.push((folder, yes));
                    }
                }
            }
            Touches::Writes(folder) if writes => self.writes.extend(resolve(folder).ok()),
            _ => {}
        }
    }
}

/// Whether so much is below a folder that somebody who names a file in it does not mean all of it:
/// a disk (a drive letter, a share, what is mounted somewhere), the home folder and what is around
/// it, and the folders that everybody has in it.
fn wide(folder: &Path) -> bool {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from);
    let names = folder.components().filter(|c| matches!(c, std::path::Component::Normal(_))).count();
    names < 2 || home.is_some_and(|h| wide_at_home(folder, &h)) || is_disk(folder)
}

/// The folders in the home folder that hold everything of a kind.
const BIG: [&str; 7] = ["documents", "downloads", "desktop", "videos", "movies", "pictures", "music"];

fn wide_at_home(folder: &Path, home: &Path) -> bool {
    let theirs = || crate::places::home_places(home).iter().any(|p| resolve(&p.path).is_ok_and(|p| p == folder));
    let Ok(home) = resolve(home) else { return false };
    let big = |n: &std::ffi::OsStr| BIG.contains(&n.to_string_lossy().to_lowercase().as_str());
    let named = folder.parent() == Some(&home) && folder.file_name().is_some_and(big);
    // (Or by the names they have in the user's language.)
    home.starts_with(folder) || named || theirs()
}

/// Whether another disk is mounted there, or it is where disks are.
fn is_disk(folder: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let on = |p: &Path| p.metadata().ok().map(|m| m.dev());
        if on(folder).is_some_and(|d| folder.parent().and_then(on).is_some_and(|up| up != d)) {
            return true;
        }
    }
    // (Also one that is not there just now.)
    let below = |root: &str, most: usize| folder.strip_prefix(root).is_ok_and(|rest| rest.components().count() <= most);
    below("/media", 2) || below("/run/media", 2) || below("/mnt", 1) || below("/Volumes", 1)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::tools::named;
    use serde_json::json;

    fn is(f: &Folders, name: &str, args: Value) -> bool {
        let tool = named(name).expect(name);
        f.cover(tool, &args, &touches(tool, &args, None))
    }

    fn yes(f: &mut Folders, name: &str, args: Value, writes: bool) {
        let tool = named(name).expect(name);
        f.allow(tool, &touches(tool, &args, None), writes);
    }

    #[test]
    fn a_folder_is_asked_about_once_and_a_way_out_of_it_again() {
        let dir = splice_testmedia::scratch("agent-folders");
        let _ = std::fs::remove_dir_all(&dir);
        for d in ["films/day 1", "private"] {
            std::fs::create_dir_all(dir.join(d)).expect("folders");
        }
        for f in ["films/a.mov", "films/b.mov", "films/day 1/c.mov", "private/d.mov"] {
            std::fs::write(dir.join(f), b"").expect("a file");
        }
        let import = |f: &str| json!({ "paths": [dir.join(f)] });
        let mut f = Folders::default();
        assert!(!is(&f, "import_files", import("films/a.mov")));
        yes(&mut f, "import_files", import("films/a.mov"), false);
        for more in ["films/b.mov", "films/day 1/c.mov"] {
            assert!(is(&f, "import_files", import(more)), "{more}");
        }
        assert!(is(&f, "find_files", json!({ "folder": dir.join("films") })));
        assert!(is(&f, "relink_media", json!({ "media": "x", "path": dir.join("films/b.mov") })));
        assert!(is(&f, "load_look", json!({ "clips": ["x"], "path": dir.join("films/look.cube") })));
        for out in ["private/d.mov", "films/../private/d.mov", "films/nowhere/../../private/d.mov"] {
            assert!(!is(&f, "import_files", import(out)), "{out}");
        }
        assert!(!is(&f, "import_files", json!({ "paths": [dir.join("films/a.mov"), dir.join("private/d.mov")] })));
        assert!(!is(&f, "find_files", json!({ "folder": dir })));
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(dir.join("private"), dir.join("films/link")).expect("a link");
            std::os::unix::fs::symlink(dir.join("private/d.mov"), dir.join("films/e.mov")).expect("a link");
            assert!(!is(&f, "import_files", import("films/link/d.mov")));
            assert!(!is(&f, "import_files", import("films/e.mov")));
            assert!(!is(&f, "find_files", json!({ "folder": dir.join("films/link") })));
        }
        // To read is not to write, and the text of any file is no film.
        assert!(!is(&f, "export_markers", json!({ "path": dir.join("films/m.csv") })));
        assert!(!is(&f, "load_title_text", json!({ "clip": "x", "path": dir.join("films/a.txt") })));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn new_files_are_asked_about_each_time_unless_the_user_said_otherwise() {
        let dir = splice_testmedia::scratch("agent-folders-new");
        std::fs::create_dir_all(dir.join("in it")).expect("a folder");
        let write = |f: &str| json!({ "path": dir.join(f) });
        let mut f = Folders::default();
        yes(&mut f, "export_markers", write("a.csv"), false);
        assert!(!is(&f, "export_markers", write("b.csv")));
        yes(&mut f, "export_markers", write("a.csv"), true);
        assert!(is(&f, "export_captions", write("b.srt")));
        assert!(is(&f, "export_video", write("c.mp4")));
        assert!(!is(&f, "export_markers", write("in it/a.csv")), "that is another folder");
        assert!(!is(&f, "export_markers", write("in it/../../a.csv")));
        assert!(!is(&f, "import_files", json!({ "paths": [dir.join("a.mov")] })), "to write is not to read");
        // What changes a file that is there, or makes a folder of files, is asked about every time.
        let stills = json!({ "format": "png", "path": dir.join("stills") });
        for (name, a) in [
            ("save_project", json!({})),
            ("save_to_premiere", json!({})),
            ("open_project", write("a.splice")),
            ("export_video", stills),
        ] {
            yes(&mut f, name, a.clone(), true);
            assert!(!is(&f, name, a), "{name}");
        }
        assert!(!is(&f, "voice_over", json!({ "action": "start" })));
        assert!(is(&f, "voice_over", json!({ "action": "prepare" })));
        assert!(!is(&f, "proxies", json!({ "action": "status", "folder": dir })));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_yes_to_one_file_is_none_to_a_whole_disk() {
        let root = if cfg!(windows) { "C:\\" } else { "/" };
        let at = |f: &str| PathBuf::from(root).join(f);
        let mut f = Folders::default();
        yes(&mut f, "import_files", json!({ "paths": [at("a.mov")] }), false);
        assert!(is(&f, "import_files", json!({ "paths": [at("b.mov")] })));
        assert!(!is(&f, "import_files", json!({ "paths": [at("not there").join("deep").join("b.mov")] })));
        assert!(!is(&f, "find_files", json!({ "folder": root })));
        // Nor is one to the list of what is there one to read it.
        yes(&mut f, "find_files", json!({ "folder": root }), false);
        assert!(is(&f, "find_files", json!({ "folder": root })));
        for deep in [at("etc").join("private"), at("etc")] {
            assert!(!is(&f, "find_files", json!({ "folder": deep })), "{deep:?}");
            assert!(!is(&f, "import_captions", json!({ "path": deep.join("x.srt") })), "{deep:?}");
        }
    }

    /// Where so much is that a yes is only to the folder named itself.
    #[test]
    fn the_home_folder_the_big_ones_in_it_and_disks_are_wide() {
        let home = splice_testmedia::scratch("agent-folders-home").join("me");
        std::fs::create_dir_all(home.join("Videos/film")).expect("folders");
        std::fs::create_dir_all(home.join("films")).expect("folders");
        let real = resolve(&home).expect("there");
        for f in ["", "..", "Documents", "Downloads", "Desktop", "Videos", "Movies", "Pictures", "Music", "music"] {
            let f = resolve(&real.join(f)).unwrap_or_else(|_| real.join(f));
            assert!(wide_at_home(&f, &home), "{f:?}");
        }
        for f in ["Videos/film", "films", "films/Music"] {
            assert!(!wide_at_home(&real.join(f), &home), "{f}");
        }
        let _ = std::fs::remove_dir_all(home.parent().expect("the scratch folder"));
        #[cfg(unix)]
        {
            for f in ["/", "/media/me", "/media/me/DRIVE", "/run/media/me/DRIVE", "/mnt/nas", "/Volumes/Films", "/x"] {
                assert!(wide(Path::new(f)), "{f}");
            }
            for f in ["/media/me/DRIVE/film", "/mnt/nas/film", "/Volumes/Films/day 1"] {
                assert!(!is_disk(Path::new(f)), "{f}");
            }
            // Wherever it is mounted.
            if cfg!(target_os = "linux") {
                assert!(is_disk(Path::new("/dev/shm")) && is_disk(Path::new("/proc")));
            }
        }
        #[cfg(windows)]
        for f in [r"D:\", r"D:\films", r"\\nas\films", r"\\nas\films\day 1", r"\\?\UNC\nas\films", r"\\?\D:\films"] {
            assert!(wide(Path::new(f)), "{f}");
        }
    }

    /// A yes to one film in a wide folder is one to the films beside it, not to its folders.
    #[test]
    fn in_a_wide_folder_a_yes_is_to_that_folder_alone() {
        let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from) else {
            return;
        };
        let import = |f: &str| json!({ "paths": [home.join(f)] });
        let mut f = Folders::default();
        yes(&mut f, "find_files", json!({ "folder": home }), false);
        for not in ["a.mov", "a/b/c/private.mov"] {
            assert!(!is(&f, "import_files", import(not)), "{not}");
        }
        yes(&mut f, "import_files", import("a.mov"), false);
        assert!(is(&f, "import_files", import("b.mov")));
        assert!(!is(&f, "import_files", import("a/b/c/private.mov")));
        // What is said below the question is that.
        let tool = |n: &str| named(n).expect(n);
        let said = |n: &str, a: Value| then_allowed(tool(n), &touches(tool(n), &a, None)).expect("something");
        assert!(said("find_files", json!({ "folder": home })).contains("The files in it are asked about"));
        assert!(said("import_files", import("a.mov")).contains("not in the folders in it"));
        let small = splice_testmedia::scratch("agent-folders-small");
        assert!(said("find_files", json!({ "folder": small })).contains("go on reading in that folder"));
    }
}
