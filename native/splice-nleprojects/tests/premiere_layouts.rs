//! Every way two sounds can meet at a cut, saved to Premiere, opened again and compared with the
//! mix. Premiere crossfades whatever meets at a cut with a transition, and Splice puts a camera
//! clip's sound on whichever sound track is free.

#[path = "../../splice-audio/tests/layouts/mod.rs"]
mod layouts;

use layouts::{Table, cases, differ, heard};
use serde_json::{Value, json};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::{OpenOptions, open_project, save_project};

const FPS: f64 = 30000.0 / 1001.0;

/// What a refusal says, and its name in the table.
const WHY: [(&str, &str); 4] = [
    ("dips out and in again", "a dip"),
    ("no sound ends there on its track", "nothing to cross with"),
    ("fades out with the transition of the next picture", "no way out"),
    ("no other audio track is free", "no track apart"),
];

/// The clips as Premiere plays them: a sound without a transition of its own cuts.
fn as_premiere(mut p: Value) -> Value {
    for c in p["clips"].as_array_mut().unwrap() {
        if c["type"] == "audio" && c["transition"] != "dissolve" {
            c["audioTransition"] = json!("cut");
        }
    }
    p
}

#[test]
fn every_layout_saves_as_it_is_heard_or_is_refused() {
    let dir = splice_testmedia::scratch("premiere-layouts");
    for name in ["lead.mov", "next.mov"] {
        let file = dir.join(name);
        let (picture, sound) =
            ("color=c=blue:s=64x36:r=30000/1001:d=20", "sine=frequency=440:sample_rate=48000:duration=20");
        let codec = ["-c:v", "prores_ks", "-profile:v", "0", "-c:a", "pcm_s16le", file.to_str().unwrap()];
        splice_testmedia::ffmpeg(&[&["-f", "lavfi", "-i", picture, "-f", "lavfi", "-i", sound][..], &codec].concat());
    }
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let media = ["lead", "next"].map(|id| {
        json!({"id": id, "name": format!("{id}.mov"), "type": "video", "src": format!("/media/{id}.mov"),
            "duration": 20, "audioChannels": 1})
    });
    let mut table = Table::default();
    let mut wrong = Vec::new();
    for case in cases(FPS, &json!(media)) {
        match save_project(&case.project, &roots) {
            Ok(bytes) => {
                let opened = as_premiere(open_project(&bytes, 0, &OpenOptions::default()).expect("opens"));
                let differ = differ(&heard(&case.project, FPS), &heard(&opened, FPS), true);
                table.add(&case, if differ.is_empty() { "same" } else { "WRONG" });
                if !differ.is_empty() {
                    wrong.push(format!("{case}: {differ:?}"));
                }
            }
            Err(e) => {
                let why = WHY.iter().find(|(words, _)| e.message.contains(words));
                let (_, why) = why.unwrap_or_else(|| panic!("{case}: refused for another reason: {e}"));
                table.add(&case, &format!("refused: {why}"));
            }
        }
    }
    table.print("Premiere");
    std::fs::remove_dir_all(dir).unwrap();
    assert!(wrong.is_empty(), "{} saved another sound without a word:\n{}", wrong.len(), wrong.join("\n"));
    let totals =
        [("refused: a dip", 211), ("refused: no way out", 17), ("refused: nothing to cross with", 147), ("same", 798)];
    assert_eq!(table.totals(), totals);
}
