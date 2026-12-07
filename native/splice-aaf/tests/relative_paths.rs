//! Publishing to destinations given relative to the current folder, as the command line passes
//! them (`--out new-output/mix.aaf`). One test in this binary: it changes the process's current
//! folder, which tests running beside it would see.

use splice_aaf::staging::Staging;
use std::path::{Path, PathBuf};

#[test]
fn relative_destinations_publish_with_and_without_missing_folders() {
    let base = std::env::temp_dir().join(format!("splice-aaf-relative-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(base.join("existing")).unwrap();
    std::fs::create_dir_all(base.join("deep/er/still")).unwrap();
    std::fs::create_dir_all(base.join("dotted")).unwrap();
    std::env::set_current_dir(&base).unwrap();
    // (destination, whether its folder is missing before the publish)
    let cases = [
        ("new-output/mix.aaf", true),
        ("existing/mix.aaf", false),
        ("nested/new/folders/mix.aaf", true),
        ("deep/er/still/mix.aaf", false),
        ("deep/er/new/mix.aaf", true),
        ("./dot-new/mix.aaf", true),
        ("./dotted/mix.aaf", false),
        ("./here.aaf", false),
        ("bare.aaf", false),
        ("existing/./inner-new/../again.aaf", false),
    ];
    for (n, (destination, missing)) in cases.iter().enumerate() {
        let destination = PathBuf::from(destination);
        let folder = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
        if !destination.to_string_lossy().contains("..") {
            assert_eq!(!folder.exists(), *missing, "{}: the case is set up as described", destination.display());
        } else {
            std::fs::create_dir_all("existing/inner-new").unwrap();
        }
        let staging = Staging::new(Path::new("stage"), "media").unwrap();
        let body = format!("export {n}");
        let staged = staging.stage_bytes("mix", body.as_bytes()).unwrap();
        let published = staging.publish(&[(staged, destination.clone())]);
        assert!(published.is_ok(), "{}: {published:?}", destination.display());
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), body, "{}", destination.display());
        // Published again over the file now there: the earlier one is replaced.
        let staging = Staging::new(Path::new("stage"), "media").unwrap();
        let staged = staging.stage_bytes("mix", b"again").unwrap();
        staging.publish(&[(staged, destination.clone())]).unwrap();
        assert_eq!(std::fs::read_to_string(&destination).unwrap(), "again", "{}", destination.display());
    }
    std::env::set_current_dir(std::env::temp_dir()).unwrap();
    let _ = std::fs::remove_dir_all(&base);
}
