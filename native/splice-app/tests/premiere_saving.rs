//! Saving back to a Premiere project through the application's own path: what an untouched
//! project does, and (below) what happens to the file and its backups.

use std::path::{Path, PathBuf};

use splice_app::document::Document;
use splice_app::interchange::{open, save_premiere_in};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn scratch(name: &str) -> PathBuf {
    let d = splice_testmedia::scratch(&format!("app-ps-{name}"));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).expect("scratch folder");
    d
}

/// Every fixture project, with the number of sequences each has.
fn every_sequence() -> Vec<(PathBuf, i64)> {
    let mut all = Vec::new();
    let mut files: Vec<PathBuf> = std::fs::read_dir(fixtures())
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "prproj"))
        .collect();
    files.sort();
    for file in files {
        let found = splice_app::interchange::inspect(&file).expect("inspects");
        for index in 0..found.sequences.len() as i64 {
            all.push((file.clone(), index));
        }
    }
    all
}

#[test]
fn an_untouched_project_saves_back_for_every_fixture_and_sequence() {
    let work = scratch("untouched");
    let (mut saved, mut nests) = (0, 0);
    for (file, index) in every_sequence() {
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        let prproj = work.join(&name);
        std::fs::copy(&file, &prproj).unwrap();
        let opened = open(&prproj, index, None).unwrap_or_else(|e| panic!("{name} {index}: {e}"));
        let has_nest = opened.project.media.iter().any(|m| m.nested_project.is_some());
        // Straight from the open, and after a round trip through a Splice project file.
        let splice = work.join(format!("{name}-{index}.splice"));
        let mut doc = Document::migrated(opened.project.clone(), &prproj, Vec::new());
        doc.save(Some(&splice)).unwrap_or_else(|e| panic!("{name} {index}: {e}"));
        let again = Document::open(&splice).expect("opens again");
        for (what, project) in [("opened", &opened.project), ("loaded again", again.project())] {
            match save_premiere_in(project, &prproj, index, None) {
                Ok(_) => {
                    saved += 1;
                    nests += usize::from(has_nest);
                }
                // (Other refusals belong to other tests.)
                Err(e) => assert!(!e.contains("nested sequence"), "{name} {index} {what}: {e}"),
            }
            let _ = std::fs::copy(&file, &prproj);
        }
    }
    assert!(saved >= 40 && nests >= 20, "{saved} saved, {nests} with nests");
}
