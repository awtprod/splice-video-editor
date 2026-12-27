//! A library row that many rows refer to is copied into the tree once for each of them; the copies
//! are charged to a budget, so a small database cannot make a large tree. The budget is lowered
//! here (it can be set once per process, so this test has a file of its own).

use std::path::{Path, PathBuf};
use std::process::Command;

use rusqlite::Connection;
use splice_nleprojects::resolve::{Pick, limits, open_library_project};

fn seed() -> Option<(PathBuf, PathBuf)> {
    let dir = std::env::temp_dir().join(format!("splice-budget-{}", splice_nleprojects::resolve::uuid4()));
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

/// The sound's audio info gets a large value, and `copies` rows of the sound refer to it.
fn refer_often(db: &Path, copies: i64) {
    let conn = Connection::open(db).unwrap();
    conn.execute("UPDATE BtAudioInfo SET MediaMetadata = zeroblob(131072)", []).unwrap();
    let (owner, associate): (String, String) = conn
        .query_row("SELECT DbOwner, DbAssociate FROM BtAudioInfo_Sm2MpMedia LIMIT 1", [], |r| {
            Ok((r.get(0)?, r.get(1)?))
        })
        .unwrap();
    for n in 1..copies {
        conn.execute(
            "INSERT INTO BtAudioInfo_Sm2MpMedia (DbOwner, DbAssociate, DbPropertyName, DbIndex) VALUES (?, ?, 'EmbeddedAudioVec', ?)",
            rusqlite::params![owner, associate, n],
        )
        .unwrap();
    }
}

#[test]
fn a_value_many_rows_refer_to_is_charged_for_each_copy() {
    let Some((dir, db)) = seed() else { return };
    // One value of 128 KiB fits; 128 references to it would be 16 MiB of tree.
    limits::set([("MAX_LOAD_BYTES".to_string(), 4 * 1024 * 1024)].into()).unwrap();
    let one = dir.join("one.db");
    std::fs::copy(&db, &one).unwrap();
    refer_often(&one, 1);
    if let Err(e) = open_library_project(&one, Pick::Index(0), None, Some(&dir)) {
        assert!(!e.message.contains("so often"), "{}", e.message);
    }
    let many = dir.join("many.db");
    std::fs::copy(&db, &many).unwrap();
    refer_often(&many, 128);
    let e = open_library_project(&many, Pick::Index(0), None, Some(&dir)).unwrap_err();
    assert!(e.message.contains("so often"), "{}", e.message);
    let _ = std::fs::remove_dir_all(dir);
}
