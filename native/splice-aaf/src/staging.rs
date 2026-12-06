//! A turnover written beside its destination and published as one step.
//!
//! The media and the AAF are written into a staging folder inside the destination folder (same
//! file system), as new files only. Publishing moves each one into place; a file already there (an
//! earlier turnover's) is first moved aside into the staging folder, so that if any move fails the
//! files published so far are taken back out and every earlier file is restored. A failure at any
//! point, before or during publishing, leaves the destination exactly as it was; only the staging
//! folder this attempt made is removed. (A crash of the machine mid-publish can leave the staging
//! folder, named `.splice-aaf-staging-*`, with the earlier files in it.)

use std::path::{Path, PathBuf};

fn io(path: &Path, e: std::io::Error) -> String {
    format!("{}: {e}", path.display())
}

pub struct Staging {
    root: PathBuf,
    media: PathBuf,
    folder: PathBuf,
    media_folder: String,
    created_folder: bool,
    published: bool,
    /// Test hook: the `n`th move into place (1-based) fails.
    pub fail_publish_at: Option<usize>,
}

impl Staging {
    /// A staging folder in `folder` (made if missing) for media going to `folder/media_folder`.
    pub fn new(folder: &Path, media_folder: &str) -> Result<Staging, String> {
        let created_folder = !folder.exists();
        std::fs::create_dir_all(folder).map_err(|e| io(folder, e))?;
        let seed = crate::ids::text(&crate::ids::random_seed());
        let root = folder.join(format!(".splice-aaf-staging-{}", &seed[..13]));
        std::fs::create_dir(&root).map_err(|e| io(&root, e))?;
        let media = root.join("media");
        std::fs::create_dir(&media).map_err(|e| io(&media, e))?;
        std::fs::create_dir(root.join("previous")).map_err(|e| io(&root, e))?;
        Ok(Staging {
            root,
            media,
            folder: folder.to_path_buf(),
            media_folder: media_folder.to_string(),
            created_folder,
            published: false,
            fail_publish_at: None,
        })
    }

    /// Where a consolidated file is written while staged.
    pub fn media_file(&self, name: &str) -> PathBuf {
        self.media.join(name)
    }

    /// Where a consolidated file is published.
    pub fn published_media(&self, name: &str) -> PathBuf {
        self.folder.join(&self.media_folder).join(name)
    }

    /// Writes `data` as a new staged file (the AAF) and returns its path.
    pub fn stage_bytes(&self, name: &str, data: &[u8]) -> Result<PathBuf, String> {
        use std::io::Write;
        let path = self.root.join(name);
        let mut f = std::fs::OpenOptions::new().write(true).create_new(true).open(&path).map_err(|e| io(&path, e))?;
        f.write_all(data).and_then(|_| f.sync_all()).map_err(|e| io(&path, e))?;
        Ok(path)
    }

    /// Moves every `(staged, destination)` into place, all or none.
    pub fn publish(mut self, files: &[(PathBuf, PathBuf)]) -> Result<(), String> {
        // (destination, the earlier file moved aside, the folder made for it)
        let mut done: Vec<(PathBuf, Option<PathBuf>)> = Vec::new();
        let mut made_dirs: Vec<PathBuf> = Vec::new();
        let result = (|| -> Result<(), String> {
            for (n, (staged, destination)) in files.iter().enumerate() {
                if let Some(parent) = destination.parent()
                    && !parent.exists()
                {
                    std::fs::create_dir_all(parent).map_err(|e| io(parent, e))?;
                    made_dirs.push(parent.to_path_buf());
                }
                let existing = std::fs::symlink_metadata(destination).ok();
                if existing.as_ref().is_some_and(|m| !m.is_file()) {
                    return Err(format!("{} is in the way: it is not a file", destination.display()));
                }
                let previous = if existing.is_some() {
                    let aside = self.root.join("previous").join(n.to_string());
                    std::fs::rename(destination, &aside).map_err(|e| io(destination, e))?;
                    Some(aside)
                } else {
                    None
                };
                done.push((destination.clone(), previous));
                if self.fail_publish_at == Some(n + 1) {
                    return Err(format!("simulated failure publishing {}", destination.display()));
                }
                place(staged, destination)?;
            }
            Ok(())
        })();
        if let Err(e) = result {
            for (destination, previous) in done.iter().rev() {
                let _ = std::fs::remove_file(destination);
                if let Some(p) = previous {
                    let _ = std::fs::rename(p, destination);
                }
            }
            for d in made_dirs.iter().rev() {
                let _ = std::fs::remove_dir(d);
            }
            return Err(e);
        }
        self.published = true;
        Ok(())
    }
}

/// Moves `staged` to `destination`; across file systems, copies beside it and renames.
fn place(staged: &Path, destination: &Path) -> Result<(), String> {
    if std::fs::rename(staged, destination).is_ok() {
        return Ok(());
    }
    let name = destination.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let beside = destination.with_file_name(format!(".{name}.splice-aaf-partial"));
    let copied = std::fs::copy(staged, &beside).and_then(|_| std::fs::rename(&beside, destination));
    if let Err(e) = copied {
        let _ = std::fs::remove_file(&beside);
        return Err(io(destination, e));
    }
    Ok(())
}

impl Drop for Staging {
    fn drop(&mut self) {
        // Published or not, the staging folder goes: it holds only this attempt's files and,
        // after a successful publish, the earlier files that were replaced.
        let _ = std::fs::remove_dir_all(&self.root);
        if !self.published && self.created_folder {
            let _ = std::fs::remove_dir(&self.folder);
        }
    }
}
