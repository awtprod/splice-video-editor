//! A clip disabled in Resolve opens in the editor as a disabled clip with its own opacity (the
//! editor has the switch; Resolve's own opacity is untouched by a save).

mod common;

use std::path::Path;
use std::process::Command;

/// Mark the sample library's first picture disabled in Resolve (its flag), with Python's sqlite3.
fn disable_first_picture(db: &Path) -> bool {
    let code = "import sqlite3, sys; c = sqlite3.connect(sys.argv[1]); \
                c.execute(\"UPDATE Sm2TiItem SET Flags = 2 WHERE Sm2TiItem_id = 'i-v1'\"); c.commit()";
    Command::new(if cfg!(windows) { "python" } else { "python3" })
        .args(["-c", code])
        .arg(db)
        .status()
        .is_ok_and(|s| s.success())
}

#[test]
fn a_clip_disabled_in_resolve_opens_disabled_with_its_own_opacity() {
    let dir = common::scratch("resolve-disabled");
    let db = dir.join("Project.db");
    std::fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../splice-nleprojects/tests/data/sample-library.db"),
        &db,
    )
    .unwrap();
    if !disable_first_picture(&db) {
        assert!(std::env::var_os("SPLICE_REQUIRE_FIXTURES").is_none(), "Python 3 is needed");
        eprintln!("skipped: needs Python 3");
        return;
    }
    let opened = splice_app::interchange::open(&db, 0, None).unwrap();
    let disabled: Vec<_> = opened.project.clips.iter().filter(|c| c.enabled == Some(false)).collect();
    assert_eq!(disabled.len(), 1, "{:?}", opened.notes);
    // Its own opacity (80 % in the sample), not transparent; enabled again it shows at that.
    assert_eq!(disabled[0].opacity, Some(80.0));
    assert!(!opened.notes.iter().any(|n| n.contains("disabled in Resolve")), "{:?}", opened.notes);
}
