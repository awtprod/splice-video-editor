//! Whole films saved to Premiere: 30 shots with their cuts at any frame, in six rates. Each is
//! saved, opened again and compared with the mix; one that is refused is changed as the message
//! says until it saves, so a message that names the wrong clip, or a way out that is none, fails.

#[path = "../../splice-audio/tests/layouts/mod.rs"]
#[allow(dead_code)]
mod layouts;

use serde_json::{Value, json};
use splice_nleprojects::cli::Roots;
use splice_nleprojects::premiere::{OpenOptions, open_project, save_project};

const RATES: [(&str, f64); 6] = [
    ("23.976", 24000.0 / 1001.0),
    ("24", 24.0),
    ("25", 25.0),
    ("29.97", 30000.0 / 1001.0),
    ("50", 50.0),
    ("59.94", 60000.0 / 1001.0),
];
/// Films of each kind in each rate.
const FILMS: u64 = 12;

/// Numbers that are the same in every run.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: i64) -> i64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        ((self.0 >> 33) % sides as u64) as i64
    }
}

/// 30 shots on V1 with dissolves between some, a title over them and music under them. `mixed`:
/// also linked and silent shots, J and L cuts, voices, wipes, dips, speeds, fades and levels, and
/// sounds told to cut.
fn film(fps: f64, seed: u64, mixed: bool) -> Value {
    let mut dice = Dice(seed * 1000 + fps as u64 + if mixed { 500 } else { 0 });
    let s = |frames: i64| frames as f64 / fps;
    let mut clips: Vec<Value> = Vec::new();
    let (mut at, mut sound): (i64, Option<usize>) = (dice.roll(3) * 7, None);
    for n in 0..30 {
        let length = 24 + dice.roll(60);
        let kind = if mixed { ["camera", "camera", "linked", "silent"][dice.roll(4) as usize] } else { "camera" };
        let speed = if mixed && dice.roll(8) == 0 { [0.5, 2.0][dice.roll(2) as usize] } else { 1.0 };
        let mut c = json!({"id": format!("v{n}"), "type": "video", "mediaId": "camera", "track": 1, "start": s(at),
            "duration": s(length), "in": s(60 + dice.roll(400)), "speed": speed, "volume": 100, "transition": "none"});
        let mut told = None;
        if n > 0 && dice.roll(4) == 0 {
            let style =
                if mixed { ["dissolve", "dissolve", "wipe", "fade"][dice.roll(4) as usize] } else { "dissolve" };
            c["transition"] = json!(style);
            c["transitionDuration"] = json!(s(12));
            c["transitionBefore"] = json!(s([0, 5, 6, 12][dice.roll(4) as usize]));
            told = (mixed && dice.roll(4) == 0).then_some("cut");
        }
        if kind != "camera" {
            c["embeddedAudio"] = json!(false);
        }
        let mut heard = if kind == "linked" {
            c["linkGroup"] = json!(format!("g{n}"));
            let mut a = c.clone();
            for (key, value) in [("id", json!(format!("a{n}"))), ("type", json!("audio")), ("track", json!(-1))] {
                a[key] = value;
            }
            a.as_object_mut().unwrap().retain(|k, _| k != "embeddedAudio" && !k.starts_with("transition"));
            Some(a)
        } else {
            None
        };
        let cuts = c["transition"] == "none";
        if kind != "silent" {
            let own = heard.as_mut().unwrap_or(&mut c);
            if let Some(told) = told {
                own["audioTransition"] = json!(told);
            }
            if mixed && dice.roll(6) == 0 {
                own["volume"] = json!(70);
            }
            if mixed && dice.roll(10) == 0 {
                own[["fadeIn", "fadeOut"][dice.roll(2) as usize]] = json!(s(8));
            }
        }
        // A J or an L cut between two linked shots, where nothing else is at the cut.
        if let (Some(a), Some(p)) = (&mut heard, sound)
            && cuts
            && clips[p]["speed"] == 1.0
            && speed == 1.0
            && dice.roll(2) == 0
        {
            let by = [-8, 8][dice.roll(2) as usize];
            clips[p]["duration"] = json!(clips[p]["duration"].as_f64().unwrap() + s(by));
            for (key, by) in [("start", by), ("in", by), ("duration", -by)] {
                a[key] = json!(a[key].as_f64().unwrap() + s(by));
            }
        }
        clips.push(c);
        sound = heard.map(|a| {
            clips.push(a);
            clips.len() - 1
        });
        at += length;
    }
    let other = |id: &str, kind: &str, track: i64, start: i64, length: i64| {
        json!({"id": id, "type": kind, "mediaId": if kind == "audio" { json!("music") } else { Value::Null },
            "title": if kind == "title" { "Opening" } else { "" }, "track": track, "start": s(start),
            "duration": s(length), "in": 0, "volume": 40, "transition": "none"})
    };
    clips.push(other("music", "audio", -3, 0, at));
    clips.push(other("title", "title", 2, 20, 90));
    if mixed {
        for (n, start) in [130, 700, 1100].into_iter().enumerate() {
            clips.push(other(&format!("voice{n}"), "audio", -2, start + dice.roll(90), 60 + dice.roll(120)));
        }
    }
    let media = [("camera", 60), ("music", 90)].map(|(id, length)| {
        json!({"id": id, "name": format!("{id}.mov"), "type": "video", "src": format!("/media/{id}.mov"),
            "duration": length, "audioChannels": 1})
    });
    json!({"name": "Film", "fps": fps, "dropFrame": false, "width": 1280, "height": 720, "media": media, "clips": clips})
}

fn frame(c: &Value, fps: f64, key: &str) -> i64 {
    (c[key].as_f64().unwrap() * fps).round() as i64
}

/// Whether `text` names `c`, by its file, track and timecode.
fn named(text: &str, c: &Value, fps: f64) -> bool {
    let (at, rate) = (frame(c, fps, "start"), fps.round() as i64);
    let track = c["track"].as_i64().unwrap();
    let side = if track < 0 { 'A' } else { 'V' };
    let seconds = at / rate;
    let time = format!("{:02}:{:02}:{:02}:{:02}", seconds / 3600, seconds / 60 % 60, seconds % 60, at % rate);
    text.contains(&format!("({side}{} at {time})", track.abs()))
}

/// Changes `p` as a refusal says, one line for each reason; how many clips it named. `other`: by the
/// second of two ways out.
fn follow(p: &mut Value, refusal: &str, fps: f64, other: bool) -> usize {
    let mut count = 0;
    for line in refusal.lines() {
        let clips = p["clips"].as_array_mut().unwrap();
        // (A way out may be on another clip, which is named with it.)
        let (line, next) = line.split_once("et the Sound transition of “").unwrap_or((line, ""));
        for c in clips.iter_mut().filter(|c| !other && named(next, c, fps)) {
            assert_ne!(c["audioTransition"], "cut", "it is cut: {next}");
            c["audioTransition"] = json!("cut");
            count += 1;
        }
        let who: Vec<usize> = (0..clips.len()).filter(|&n| named(line, &clips[n], fps)).collect();
        for &n in &who {
            let end = frame(&clips[n], fps, "start") + frame(&clips[n], fps, "duration");
            let after = clips.iter().position(|c| c["type"] == "video" && frame(c, fps, "start") == end);
            if line.contains("Sound transition") && line.contains("to Cut") {
                assert_ne!(clips[n]["audioTransition"], "cut", "it is cut: {line}");
                clips[n]["audioTransition"] = json!("cut");
            } else if (line.contains("take its own fade out") || line.contains("take their own fade outs")) && !other {
                assert!(clips[n]["fadeOut"].as_f64().unwrap() > 0.0, "{line}");
                clips[n]["fadeOut"] = json!(0);
            } else if line.contains("remove the transition") || next.contains("remove the transition") && other {
                let after = &mut clips[after.expect("a shot after it")];
                assert_ne!(after["transition"], "none", "{line}");
                after["transition"] = json!("none");
            } else if next.is_empty() {
                return 0;
            }
        }
        count += who.len();
    }
    count
}

/// The clips as Premiere plays them: a sound without a transition of its own cuts.
fn as_premiere(mut p: Value) -> Value {
    for c in p["clips"].as_array_mut().unwrap() {
        if c["type"] == "audio" && c["transition"] != "dissolve" {
            c["audioTransition"] = json!("cut");
        }
    }
    p
}

/// How the films of a kind went: (saved at once, saved after what the messages said, the messages).
#[derive(Default, Debug)]
struct Went {
    at_once: u64,
    followed: u64,
    refusals: Vec<String>,
    wrong: Vec<String>,
}

fn films(name: &str, mixed: bool) -> Vec<Went> {
    let dir = splice_testmedia::scratch(name);
    for (name, length) in [("camera.mov", 60), ("music.mov", 90)] {
        let picture = format!("color=c=blue:s=64x36:r=25:d={length}");
        let sound = format!("sine=frequency=440:sample_rate=48000:duration={length}");
        let file = dir.join(name);
        let codec = ["-c:v", "prores_ks", "-profile:v", "0", "-c:a", "pcm_s16le", file.to_str().unwrap()];
        splice_testmedia::ffmpeg(&[&["-f", "lavfi", "-i", &picture, "-f", "lavfi", "-i", &sound][..], &codec].concat());
    }
    let roots = Roots { media: Some(dir.clone()), assets: None };
    let went = std::thread::scope(|scope| {
        let roots = &roots;
        let running: Vec<_> = RATES
            .map(|(rate, fps)| {
                scope.spawn(move || {
                    let mut went = Went::default();
                    for seed in 0..FILMS {
                        let mut p = film(fps, seed, mixed);
                        let mut rounds = 0;
                        let saved = loop {
                            match save_project(&p, roots) {
                                Ok(bytes) => break Some(bytes),
                                Err(e) if rounds == 4 => {
                                    went.wrong.push(format!("{rate} film {seed}: refused still: {e}"));
                                    break None;
                                }
                                Err(e) => {
                                    went.refusals.push(format!("{rate} film {seed}: {e}"));
                                    if follow(&mut p, &e.message, fps, seed % 2 == 1) == 0 {
                                        went.wrong
                                            .push(format!("{rate} film {seed}: names no clip or no way out: {e}"));
                                        break None;
                                    }
                                }
                            }
                            rounds += 1;
                        };
                        let Some(bytes) = saved else { continue };
                        let count = if rounds == 0 { &mut went.at_once } else { &mut went.followed };
                        *count += 1;
                        let opened = as_premiere(open_project(&bytes, 0, &OpenOptions::default()).expect("opens"));
                        let clips = p["clips"].as_array().unwrap();
                        let end =
                            clips.iter().map(|c| frame(c, fps, "start") + frame(c, fps, "duration")).max().unwrap();
                        let heard = |p: &Value| layouts::heard_of(&["camera", "music"], p, fps, 0, end + 2);
                        let (a, b) = (heard(&p), heard(&opened));
                        for name in ["camera", "music"] {
                            let pairs = a[name].iter().zip(&b[name]);
                            if let Some(n) = pairs.into_iter().position(|(a, b)| !layouts::alike(*a, *b, true)) {
                                let at = (n / 4, a[name][n], b[name][n]);
                                went.wrong.push(format!("{rate} film {seed}: {name} differs at {at:?}"));
                            }
                        }
                    }
                    went
                })
            })
            .into_iter()
            .collect();
        running.into_iter().map(|r| r.join().unwrap()).collect::<Vec<_>>()
    });
    std::fs::remove_dir_all(dir).unwrap();
    for ((rate, _), w) in RATES.iter().zip(&went) {
        println!("{name}, {rate}: {} of {FILMS} saved at once, {} as the messages say", w.at_once, w.followed);
        w.refusals.iter().for_each(|r| println!("  {r}"));
    }
    let wrong: Vec<_> = went.iter().flat_map(|w| &w.wrong).collect();
    assert!(wrong.is_empty(), "{}: {wrong:#?}", wrong.len());
    went
}

#[test]
fn films_of_camera_shots_with_dissolves_save() {
    let went = films("premiere-films-camera", false);
    assert!(went.iter().all(|w| w.at_once == FILMS), "a film with free tracks and footage is refused");
}

#[test]
fn films_of_all_kinds_of_shots_save_or_say_what_to_change() {
    films("premiere-films-mixed", true);
}
