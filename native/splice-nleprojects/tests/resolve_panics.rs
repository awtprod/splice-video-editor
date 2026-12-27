//! Hostile or odd Resolve input that used to panic: warning groups past the detail budget, frame
//! numbers at the ends of i64, and timecode text that is not ASCII.

use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use splice_nleprojects::resolve::mediapool::{timecode_frames, timecode_tag_ok};
use splice_nleprojects::resolve::rows::Frac;
use splice_nleprojects::resolve::{Pick, open_library_project};

/// The reference's synthetic seed library (`tests/resolve_fixtures.py show`); None without Python.
fn seed() -> Option<(PathBuf, PathBuf)> {
    let dir = std::env::temp_dir().join(format!("splice-panics-{}", splice_nleprojects::resolve::uuid4()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = Command::new(if cfg!(windows) { "python" } else { "python3" })
        .arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/resolve_fixtures.py"))
        .arg("show")
        .arg(dir.join("library"))
        .arg(dir.join("media"))
        .output();
    let Some(out) = out.ok().filter(|o| o.status.success()) else {
        assert!(std::env::var_os("SPLICE_REQUIRE_FIXTURES").is_none(), "the seed fixture could not be made");
        let _ = std::fs::remove_dir_all(&dir);
        return None;
    };
    let made: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    Some((dir, PathBuf::from(made["db"].as_str().unwrap())))
}

const V1: &str = "0000000a-5eed-4000-8000-00000000000a";
const PICTURE: &str = "0000001b-5eed-4000-8000-00000000001b";

/// Add items of a made-up kind to the first picture track: `(kind, start, duration)` each.
fn add_items(db: &Path, items: &[(&str, String, i64)]) {
    let mut conn = Connection::open(db).unwrap();
    let tx = conn.transaction().unwrap();
    tx.execute_batch(&format!("CREATE TEMP TABLE one AS SELECT * FROM Sm2TiItem WHERE Sm2TiItem_id = '{PICTURE}';"))
        .unwrap();
    for (n, (kind, start, duration)) in items.iter().enumerate() {
        let id = format!("ee{n:06x}-5eed-4000-8000-{n:012x}");
        tx.execute(
            "UPDATE one SET Sm2TiItem_id = ?, DbType = ?, Start = ?, Duration = ?",
            rusqlite::params![id, kind, start, duration.to_string()],
        )
        .unwrap();
        tx.execute_batch("INSERT INTO Sm2TiItem SELECT * FROM one;").unwrap();
        tx.execute(
            "INSERT INTO Sm2TiItem_Sm2TiTrack VALUES (?, ?, 'Items', ?)",
            rusqlite::params![V1, id, 100 + n as i64],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

/// Every group of warnings keeps an example, however many lines came before it.
#[test]
fn a_new_warning_past_the_detail_budget_still_has_its_example() {
    let Some((dir, db)) = seed() else { return };
    let mut items: Vec<(&str, String, i64)> = (0..8_100).map(|n| ("Sm2TiFoo", (200_000 + n).to_string(), 1)).collect();
    items.push(("Sm2TiBar", "300000".into(), 1));
    add_items(&db, &items);
    let project = open_library_project(&db, Pick::Index(0), None, Some(&dir)).unwrap();
    let warnings: Vec<&str> =
        project["compatibilityWarnings"].as_array().unwrap().iter().filter_map(|w| w.as_str()).collect();
    assert!(warnings.iter().any(|w| w.contains("Sm2TiBar")), "{warnings:?}");
    let _ = std::fs::remove_dir_all(dir);
}

/// Frame numbers at the ends of i64 are read or refused, never a panic.
#[test]
fn frame_numbers_at_the_ends_of_i64_do_not_panic() {
    let Some((dir, db)) = seed() else { return };
    for (n, start) in [i64::MIN, i64::MAX, i64::MIN + 1, i64::MAX - 1].into_iter().enumerate() {
        let copy = dir.join(format!("ends-{n}.db"));
        std::fs::copy(&db, &copy).unwrap();
        add_items(&copy, &[("Sm2TiVideoClip", start.to_string(), 1), ("Sm2TiVideoClip", "108000".into(), i64::MAX)]);
        let _ = open_library_project(&copy, Pick::Index(0), None, Some(&dir));
    }
    let _ = std::fs::remove_dir_all(dir);
}

/// Timecode text that is not ASCII is refused where it is read, not cut through a character.
#[test]
fn timecode_text_that_is_not_ascii_is_refused() {
    for text in ["日00:00:00", "日00:00:00:00", "00:00:00:0日", "0日:00:00:00", "00:00:00:日"] {
        assert!(!timecode_tag_ok(text), "{text}");
        assert!(timecode_frames(text, Frac::new(25, 1)).is_err(), "{text}");
    }
    assert!(timecode_tag_ok("01:02:03:04"));
}
