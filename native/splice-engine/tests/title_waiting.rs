//! Titles while the computer's fonts are still being read: the monitor shows them in DM Sans, says
//! so and draws them again once the fonts are there; an export waits, and fails rather than go on
//! in another typeface. (In a program of its own: the fonts are the whole process's.)

mod common;

use std::path::Path;
use std::sync::Arc;

use serde_json::json;
use splice_engine::fonts::{Fonts, use_fonts};
use splice_engine::plan::Strictness;
use splice_engine::{Engine, EngineOptions, ExportOptions};
use splice_model::Project;
use splice_testmedia as tm;

/// "Hello" in the test font: a title on the sequence itself or in a nested one, or a caption.
fn project(kind: &str) -> Project {
    let title = json!({"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 0.25, "in": 0,
        "title": "Hello", "titleStyle": {"fontSize": 20, "y": 50, "fontFamily": "Splice Test Sans"}});
    let of = |media: serde_json::Value, clip: serde_json::Value| json!({"name": "waiting", "width": 320, "height": 180, "fps": 24, "media": media, "clips": [clip]});
    let p = if kind == "caption" {
        let dot = json!({"id": "t", "mediaId": null, "type": "title", "track": 1, "start": 0, "duration": 0.25, "in": 0,
            "title": ".", "titleStyle": {"fontSize": 2}});
        let mut p = of(json!([]), dot);
        p["captions"] = json!([{"id": "c", "text": "Hello", "start": 0, "duration": 0.25}]);
        p["captionStyle"] = json!({"fontSize": 20, "fontFamily": "Splice Test Sans"});
        p
    } else if kind == "nested" {
        let inner = of(json!([]), title);
        let media =
            json!([{"id": "n", "name": "Nest", "src": "", "type": "video", "duration": 0.25, "nestedProject": inner}]);
        of(
            media,
            json!({"id": "c", "mediaId": "n", "type": "video", "track": 1, "start": 0, "duration": 0.25, "in": 0}),
        )
    } else {
        of(json!([]), title)
    };
    splice_model::migrate::open_any(&p.to_string()).expect("project opens").project
}

fn fonts() -> Arc<Fonts> {
    let fonts = Fonts::stuck(vec![Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fonts")]);
    use_fonts(fonts.clone());
    fonts
}

#[test]
fn a_title_waits_for_the_fonts() {
    let Some(gpu) = common::gpu() else { return };
    for kind in ["title", "nested", "caption"] {
        let p = project(kind);
        let fonts = fonts();
        let new = || {
            let mut e = Engine::new(&gpu, EngineOptions::default());
            e.set_captions(true);
            e
        };
        let mut engine = new();
        let shot = |engine: &mut Engine| {
            let (tex, _, report) = engine.render_frame(&gpu, &p, 0, 320, 180, Strictness::Monitor).expect("renders");
            let (_, _, px) = splice_render::read_texture(&gpu, &tex).expect("read back");
            (px, splice_engine::title::waiting(&report.notices), report.notices.len())
        };
        let (early, waiting, _) = shot(&mut engine);
        assert!(waiting && early.iter().any(|v| *v > 0.5 && *v < 1.5), "drawn at once, and said ({kind})");

        // An export does not go on in the wrong typeface.
        let out = tm::scratch("title-waiting").join("out.mkv");
        let options = || ExportOptions {
            burn_captions: true,
            ..ExportOptions::picture(splice_media::encode::VideoCodec::parse("ffv1_444").unwrap())
        };
        let mut other = new();
        let refused = splice_engine::export(&mut other, &gpu, &p, &out, options());
        let Err(why) = refused else { panic!("the fonts were not read in time") };
        let why = why.to_string();
        assert!(why.contains("fonts could not be read in time"), "{why}");
        assert!(!out.exists());

        // The same frame of the same engine, once they have been read.
        fonts.read_now();
        let (late, waiting, notices) = shot(&mut engine);
        assert!(!waiting && notices == 0 && late != early, "drawn again in its own font ({kind})");
        let right = shot(&mut new());
        assert!(late == right.0);
        splice_engine::export(&mut other, &gpu, &p, &out, options()).expect("exports");
        let _ = std::fs::remove_dir_all(out.parent().unwrap());
    }
}
