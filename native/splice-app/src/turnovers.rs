//! Which sound files the AAF turnovers have made, so that the next one of the same name replaces
//! those and nothing else. The list is kept with the settings, for nothing but the deliverables
//! belongs beside them. A file is known by its place, its length and when it was written: one that
//! has been changed since, or that came from somewhere else, is not ours any more, and with any such
//! file in it a folder is left as it is.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use serde::{Deserialize, Serialize};

/// The most turnovers remembered, and what their list may weigh.
const TURNOVERS: usize = 200;
const BYTES: u64 = 8_000_000;
/// The most files looked at in a folder.
const FILES: usize = 20_000;
/// What a system leaves in any folder that was looked at.
const LITTER: [&str; 3] = [".DS_Store", "Thumbs.db", "desktop.ini"];

/// A folder with what one or more turnovers of its name have put there.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Made {
    folder: PathBuf,
    files: Vec<Known>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct Known {
    name: String,
    length: u64,
    /// Seconds since 1970, and the rest of them.
    written: (u64, u32),
}

/// Where the sound of a turnover goes.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    /// The folder's name, beside the .aaf.
    pub folder: String,
    /// It is there already, with nothing in it but these, which earlier turnovers made.
    pub earlier: Option<Vec<PathBuf>>,
    /// How these were then.
    made: Vec<Known>,
    /// What the user is to agree to first.
    pub asks: Option<String>,
}

impl Place {
    /// Looks again before anything is replaced: a file that somebody has changed since is not the
    /// earlier turnover's any more.
    pub fn check(&self) -> Result<(), String> {
        let files = self.earlier.iter().flatten().zip(&self.made);
        for (file, made) in files.filter(|(f, _)| f.symlink_metadata().is_ok()) {
            if known(file).as_ref() != Some(made) {
                return Err(format!(
                    "{} was changed while the turnover was being made, so nothing was replaced and nothing was \
                     written. Write it again: its sound then goes into another folder.",
                    file.display()
                ));
            }
        }
        Ok(())
    }
}

/// The folder beside a new .aaf for its sound: its own, so that it can be nobody else's.
pub fn sound_folder(aaf: &Path) -> String {
    format!("{} Audio Files", aaf.file_stem().unwrap_or_default().to_string_lossy())
}

fn list(config: &Path) -> Vec<Made> {
    let file = config.join("turnovers.json");
    let small = file.metadata().is_ok_and(|m| m.len() <= BYTES);
    let bytes = small.then(|| std::fs::read(file).ok()).flatten();
    bytes.and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

/// The file as it is now; none if it is no file of its own (a link, a folder).
fn known(path: &Path) -> Option<Known> {
    let m = path.symlink_metadata().ok().filter(std::fs::Metadata::is_file)?;
    let written = m.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(Known {
        name: path.file_name()?.to_str()?.into(),
        length: m.len(),
        written: (written.as_secs(), written.subsec_nanos()),
    })
}

/// The files in `folder`, if every one is an earlier turnover's.
fn earlier(all: &[Made], folder: &Path) -> Option<(Vec<PathBuf>, Vec<Known>)> {
    folder.symlink_metadata().ok().filter(std::fs::Metadata::is_dir)?;
    let made = all.iter().find(|m| m.folder == folder)?;
    let (mut ours, mut were) = (Vec::new(), Vec::new());
    for entry in std::fs::read_dir(folder).ok()? {
        let entry = entry.ok()?;
        if LITTER.iter().any(|l| entry.file_name() == *l) {
            continue;
        }
        let file = known(&entry.path())?;
        if ours.len() >= FILES || !made.files.contains(&file) {
            return None;
        }
        ours.push(entry.path());
        were.push(file);
    }
    Some((ours, were))
}

/// The folder in `beside` for the sound: `name`, or that with a number where something in there is
/// not an earlier turnover's, or cannot be told to be.
pub fn place(config: &Path, beside: &Path, name: &str) -> Result<Place, String> {
    let all = list(config);
    let there = format!("The folder “{name}” is there already");
    for n in 1..1000 {
        let folder = if n == 1 { name.to_string() } else { format!("{name} {n}") };
        let at = beside.join(&folder);
        let free = at.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
        let earlier = if free { None } else { earlier(&all, &at) };
        let asks = match (n, free, &earlier) {
            (1, true, _) => None,
            (_, false, None) => continue,
            // (Emptied, or made anew: there is nothing to replace.)
            (1, _, Some((files, _))) if files.is_empty() => None,
            (1, ..) => Some(format!(
                "{there}, with the sound of an earlier turnover: files of the same name in it are replaced."
            )),
            _ => Some(format!(
                "{there}, with files that no earlier turnover is known to have made. It stays as it is, and the \
                 sound goes into {} “{folder}”.",
                if free { "the new folder" } else { "the earlier turnover's folder" }
            )),
        };
        let (earlier, made) = earlier.unzip();
        return Ok(Place { folder, earlier, made: made.unwrap_or_default(), asks });
    }
    Err(format!("{there}, and so are too many with a number: take another name."))
}

/// Remembers what a turnover has made.
pub fn remember(config: &Path, files: &[PathBuf]) {
    let Some(folder) = files.first().and_then(|f| f.parent()) else { return };
    let mut new: Vec<Known> = files.iter().filter_map(|f| known(f)).collect();
    let mut all = list(config);
    if let Some(i) = all.iter().position(|m| m.folder == folder) {
        // (Those of the last time that this one did not make are ours as well.)
        let last = all.remove(i).files.into_iter();
        let last: Vec<Known> = last.filter(|f| new.iter().all(|n| n.name != f.name)).collect();
        new.extend(last);
    }
    new.truncate(FILES);
    all.push(Made { folder: folder.into(), files: new });
    let drop = all.len().saturating_sub(TURNOVERS);
    let made = serde_json::to_vec(&all[drop..]).map_err(std::io::Error::other);
    // (Without it the next turnover takes a folder with a number.)
    if let Err(e) = made.and_then(|b| crate::prefs::write_private(&config.join("turnovers.json"), &b)) {
        log::warn!("the turnover is not remembered: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a folder with nothing in it but what turnovers made, as they made it, is used again.
    #[test]
    fn a_folder_is_used_again_only_as_long_as_all_in_it_is_ours() {
        let dir = splice_testmedia::scratch("turnovers");
        let _ = std::fs::remove_dir_all(&dir);
        let (config, name) = (dir.join("config"), "Mix Audio Files");
        let write = |folder: &str, file: &str, text: &str| {
            std::fs::create_dir_all(dir.join(folder)).unwrap();
            std::fs::write(dir.join(folder).join(file), text).unwrap();
            dir.join(folder).join(file)
        };
        std::fs::create_dir_all(&config).unwrap();
        let at = || place(&config, &dir, name).unwrap();
        assert_eq!(at(), Place { folder: name.into(), ..Place::default() });

        // Nobody knows where a folder that was there came from, not even an empty one.
        std::fs::create_dir_all(dir.join(name)).unwrap();
        let p = at();
        assert_eq!((p.folder.as_str(), &p.earlier), ("Mix Audio Files 2", &None));
        assert!(p.asks.unwrap().contains("“Mix Audio Files 2”"));

        let (a, b) = (write(name, "a.wav", "one"), write(name, "b.wav", "two"));
        remember(&config, &[a.clone(), b.clone()]);
        // (A turnover of another name is of no account, and a second one here made only one file.)
        remember(&config, &[write("Other", "a.wav", "else")]);
        remember(&config, std::slice::from_ref(&a));
        write(name, ".DS_Store", "");
        let p = at();
        let mut ours = p.earlier.clone().unwrap();
        ours.sort();
        assert_eq!((p.folder.as_str(), ours), (name, vec![a.clone(), b.clone()]));
        assert!(p.asks.as_ref().unwrap().contains("replaced"));

        // One that is changed after the yes is not replaced; one that is gone is no loss.
        assert_eq!(p.check(), Ok(()));
        let was = std::fs::metadata(&a).unwrap().modified().unwrap();
        std::fs::write(&a, "cleaned up meanwhile").unwrap();
        assert!(p.check().unwrap_err().contains("a.wav was changed"));
        std::fs::remove_file(&a).unwrap();
        assert_eq!(p.check(), Ok(()));
        std::fs::write(&a, "one").unwrap();
        std::fs::File::options().write(true).open(&a).unwrap().set_modified(was).unwrap();

        // The user's own beside them; one of them changed; and as it was.
        let theirs = write(name, "c.wav", "mine");
        assert_eq!(at().folder, "Mix Audio Files 2");
        std::fs::remove_file(theirs).unwrap();
        assert_eq!(at().folder, name);
        std::fs::write(&a, "cleaned up").unwrap();
        assert_eq!(at().folder, "Mix Audio Files 2");
        // The one with the number is used again in its turn.
        remember(&config, &[write("Mix Audio Files 2", "a.wav", "three")]);
        assert_eq!((at().folder.as_str(), at().earlier.unwrap().len()), ("Mix Audio Files 2", 1));
        #[cfg(unix)]
        {
            std::fs::remove_dir_all(dir.join("Mix Audio Files 2")).unwrap();
            std::os::unix::fs::symlink(dir.join("Other"), dir.join("Mix Audio Files 2")).unwrap();
            assert_eq!(at().folder, "Mix Audio Files 3", "a link leads elsewhere");
        }
        // Emptied by the user: there is nothing to ask about.
        std::fs::remove_file(&a).unwrap();
        std::fs::remove_file(&b).unwrap();
        std::fs::remove_file(dir.join(name).join(".DS_Store")).unwrap();
        assert_eq!((at().folder.as_str(), at().earlier, at().asks), (name, Some(Vec::new()), None));
        std::fs::write(config.join("turnovers.json"), "broken").unwrap();
        assert_ne!(at().folder, name);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
