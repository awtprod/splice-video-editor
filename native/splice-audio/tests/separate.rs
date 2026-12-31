//! A clip's sound taken apart: the parts kept beside the file, and the mix of them at their levels. In
//! place of a net there is one whose parts are known shares of the sound.
#![cfg(feature = "media")]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde_json::{Value, json};
use splice_audio::mixer::{Mixer, MixerOptions};
use splice_audio::parts::{self, Kept, Store};
use splice_audio::plan::Plan;
use splice_audio::source::{MediaProvider, SourceProvider};
use splice_audio::wav::{SampleFormat, WavWriter};
use splice_model::separate::SeparateInto;
use splice_models::sound::{Grid, Planar, Read, Separate};

const RATE: usize = 48_000;

/// Part `p` is `1 / (4 + 2p)` of the sound: a quarter, a sixth, an eighth.
struct Shares(SeparateInto, usize);

fn share(p: usize) -> f32 {
    1.0 / (4 + 2 * p) as f32
}

impl Separate for Shares {
    fn grid(&self) -> Grid {
        parts::grid(self.0)
    }
    fn window(&mut self, n: i64, channels: usize, read: &mut Read) -> Result<Vec<Planar>, splice_models::Error> {
        self.1 += 1;
        let Grid { step, overlap, parts, .. } = self.grid();
        let mut sound = vec![vec![0f32; step + overlap]; channels];
        read(n * step as i64, &mut sound)?;
        let of = |p: usize| sound.iter().map(|c| c.iter().map(|s| s * share(p)).collect()).collect();
        Ok((0..parts).map(of).collect())
    }
}

/// 25 s in `channels` channels at `rate`, each a tone of its own that grows and shrinks.
fn file(dir: &Path, name: &str, rate: u32, channels: usize) -> PathBuf {
    let path = dir.join(name);
    let tone = |c: usize| {
        let one = move |i: usize| {
            let t = i as f32 / rate as f32;
            (t * (220.0 + 110.0 * c as f32) * std::f32::consts::TAU).sin() * (0.3 + 0.2 * (t * 1.7).sin())
        };
        (0..rate as usize * 25).map(one).collect::<Vec<f32>>()
    };
    let mut w = WavWriter::create(&path, rate, channels, SampleFormat::Float32).unwrap();
    w.write_planar(&(0..channels).map(tone).collect::<Vec<_>>(), rate as usize * 25).unwrap();
    w.finish().unwrap();
    path
}

fn provider(store: Option<&Store>) -> Arc<MediaProvider> {
    let p = MediaProvider::new(|m| Some(PathBuf::from(&m.src)));
    Arc::new(match store {
        Some(s) => p.with_parts(s.clone()),
        None => p,
    })
}

/// The parts of `path` in blocks `blocks`, by [`Shares`]; how many windows that took.
fn separate(store: &Store, path: &Path, into: SeparateInto, blocks: impl IntoIterator<Item = i64>) -> usize {
    let kept = store.of_file(path, false, into).unwrap();
    let media = project(path, json!({})).media[0].clone();
    let mut sound = provider(None).open(&media, None, kept.grid().rate).unwrap().unwrap();
    let mut net = Shares(into, 0);
    let stop = AtomicBool::new(false);
    parts::work_out(&kept, blocks, &mut *sound, &mut net, &stop, &|| true, &mut |_, _| ()).unwrap();
    net.1
}

fn project(path: &Path, clip: Value) -> splice_model::Project {
    let mut c = json!({"id": "a", "type": "audio", "mediaId": "m", "track": -1, "start": 0, "duration": 6, "in": 7});
    c.as_object_mut().unwrap().extend(clip.as_object().unwrap().clone());
    let p = json!({
        "name": "t", "width": 32, "height": 18, "fps": 25,
        "media": [{"id": "m", "name": "m", "type": "audio", "duration": 25, "src": path}],
        "clips": [c],
    });
    let options = splice_model::migrate::ImportOptions { validate: true, rate: None };
    splice_model::migrate::import_reference(&p, options).expect("imports").project
}

/// A sequence of these media and clips.
fn sequence(media: Value, clips: Value) -> splice_model::Project {
    let p = json!({"name": "t", "width": 32, "height": 18, "fps": 25, "media": media, "clips": clips});
    let options = splice_model::migrate::ImportOptions { validate: true, rate: None };
    splice_model::migrate::import_reference(&p, options).expect("imports").project
}

fn mixer(store: Option<&Store>, p: &splice_model::Project) -> Mixer {
    let plan = Arc::new(Plan::new(p, &Default::default()).unwrap());
    Mixer::new(plan, provider(store), MixerOptions { strict: true, ..Default::default() })
}

/// The first `frames` samples.
fn heard(store: Option<&Store>, p: &splice_model::Project, frames: usize) -> Vec<Vec<f32>> {
    let mut out = vec![vec![0f32; frames]; 2];
    mixer(store, p).render(0, &mut out, frames).unwrap();
    out
}

fn furthest(a: &[Vec<f32>], b: &[Vec<f32>], times: f32) -> f32 {
    let one = |(a, b): (&Vec<f32>, &Vec<f32>)| a.iter().zip(b).fold(0f32, |m, (a, b)| m.max((a - b * times).abs()));
    a.iter().zip(b).map(one).fold(0.0, f32::max)
}

const VOICE: SeparateInto = SeparateInto::Voice;
const MUSIC: SeparateInto = SeparateInto::Music;

/// However a clip is played, its parts are on the samples they came from, and with all of them at 0 dB
/// it sounds as it did, to the bit.
#[test]
fn the_parts_of_a_clip_are_heard_at_their_levels() {
    let dir = splice_testmedia::scratch("separate-levels");
    let store = Store::new(dir.join("separated"));
    let ways = [
        json!({}),
        json!({"reverse": true}),
        json!({"speed": 1.5}),
        json!({"channelMap": "swap"}),
        json!({"effects": {"speedAudio": "varispeed"}, "keyframes": {"speed": [{"time": 0, "value": 50}, {"time": 3, "value": 150}]}}),
    ];
    let all = |f: &Path, way: &Value| {
        let with = |separate: Option<Value>| {
            let mut c = way.clone();
            // Over a seam of both nets' blocks.
            (c["in"], c["duration"]) = (json!(9), json!(3));
            c["separate"] = separate.unwrap_or_default();
            heard(Some(&store), &project(f, c), RATE * 3)
        };
        let what = format!("{} {way}", f.display());
        let plain = with(None);
        assert!(plain[0].iter().any(|s| s.abs() > 0.1), "{what}");
        assert_eq!(with(Some(json!({"into": "voice"}))), plain, "{what}");
        assert_eq!(with(Some(json!({"into": "music", "voice": 0, "rest": 0}))), plain, "{what}");
        let near = |separate: Value, times: f32| {
            let got = with(Some(separate));
            if way["speed"].is_number() {
                // (It takes its pieces from where they fit best, which a small noise moves.)
                let sum = |s: &[Vec<f32>]| s[0].iter().map(|x| x * x).sum::<f32>().sqrt();
                let is = sum(&got) / sum(&plain);
                assert!((is / times - 1.0).abs() < 5e-3, "{what}: {is}, not {times} of it");
                return;
            }
            let off = furthest(&got, &plain, times);
            assert!(off < 2e-3, "{what}: {off} from {times} of it");
        };
        near(json!({"into": "voice", "rest": -60}), share(0));
        near(json!({"into": "voice", "voice": -60}), 1.0 - share(0));
        near(json!({"into": "music", "voice": -60, "drums": -60, "rest": -60}), share(2));
        // (6.0206 dB is twice as loud.)
        near(json!({"into": "music", "drums": 6.0206, "bass": -60}), 1.0 + share(1) - share(2));
    };
    std::thread::scope(|s| {
        for (rate, channels, name) in
            [(48_000, 2, "a.wav"), (44_100, 2, "b.wav"), (48_000, 1, "c.wav"), (44_100, 6, "d.wav")]
        {
            let (dir, store, ways, all) = (&dir, &store, &ways, &all);
            s.spawn(move || {
                let f = file(dir, name, rate, channels);
                separate(store, &f, VOICE, 0..2);
                separate(store, &f, MUSIC, 1..3);
                let ways = if name == "a.wav" { &ways[..] } else { &ways[..2] };
                ways.iter().for_each(|w| all(&f, w));
            });
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// A level that is moved while the sound plays runs to where it goes, in a straight line over 10 ms, and
/// the mix goes on as one that had it from the start.
#[test]
fn a_level_moved_while_it_plays_is_heard_at_once_and_without_a_click() {
    let dir = splice_testmedia::scratch("separate-moved");
    let store = Store::new(dir.join("separated"));
    let f = file(&dir, "a.wav", 48_000, 2);
    separate(&store, &f, VOICE, 0..3);
    for way in [json!({}), json!({"reverse": true})] {
        let with = |rest: f64| {
            let mut c = way.clone();
            c["separate"] = json!({"into": "voice", "rest": rest});
            project(&f, c)
        };
        let (from, to) =
            (heard(Some(&store), &with(0.0), RATE * 7 / 2), heard(Some(&store), &with(-60.0), RATE * 7 / 2));
        let mut m = mixer(Some(&store), &with(0.0));
        let at = RATE * 3 / 2;
        let mut out = vec![vec![0f32; at]; 2];
        m.render(0, &mut out, at).unwrap();
        assert_eq!(out[0], from[0][..at]);
        assert!(m.retune(Arc::new(Plan::new(&with(-60.0), &Default::default()).unwrap()), |_| (1.0, 1.0)));
        m.render(at as i64, &mut out, at).unwrap();
        for (i, got) in out[0].iter().enumerate() {
            let part = ((i as f32) / 480.0).min(1.0);
            let want = from[0][at + i] * (1.0 - part) + to[0][at + i] * part;
            assert!((got - want).abs() < 2e-3, "{way}, {i} samples after it: {got}, not {want}");
        }
        assert_eq!(out[0][480..], to[0][at + 480..2 * at], "{way}");
        // Not separated at all, it is another sound: a mixer of its own.
        assert!(
            !m.retune(Arc::new(Plan::new(&project(&f, way.clone()), &Default::default()).unwrap()), |_| (1.0, 1.0))
        );
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Where a part of the file is not worked out the clip is heard as it is, and it runs from one into the
/// other. What is damaged is as if it were not there.
#[test]
fn where_the_parts_are_not_there_the_clip_is_heard_as_it_is() {
    let dir = splice_testmedia::scratch("separate-gaps");
    let store = Store::new(dir.join("separated"));
    let f = file(&dir, "a.wav", 48_000, 2);
    let voice = project(&f, json!({"separate": {"into": "voice", "rest": -60}}));
    let plain = heard(None, &voice, RATE * 7 / 2);
    assert_eq!(heard(Some(&store), &voice, RATE * 7 / 2), plain, "nothing there yet");
    // The clip begins at 7 s: the first block ends 3 s into it.
    separate(&store, &f, VOICE, 0..1);
    let kept = store.of_file(&f, false, VOICE).unwrap();
    assert_eq!(kept.missing(parts::blocks(kept.grid(), 7.0, 13.0)), [1]);
    assert_eq!(parts::blocks(kept.grid(), 0.0, 9.95), 0..2, "with what a change of rate hears around it");
    let got = heard(Some(&store), &voice, RATE * 7 / 2);
    let edge = RATE * 3;
    assert_eq!(got[0][edge..], plain[0][edge..]);
    for i in 0..edge {
        let part = share(0) + (1.0 - share(0)) * (1.0 - ((edge - 1 - i) as f32 / 480.0).min(1.0));
        assert!((got[0][i] - plain[0][i] * part).abs() < 1e-3, "sample {i}");
    }
    // The rest of it; and then a byte of the first block changes.
    assert_eq!(separate(&store, &f, VOICE, 0..2), 2, "the missing one, after what comes before it");
    let whole = heard(Some(&store), &voice, RATE * 7 / 2);
    assert!(furthest(&whole, &plain, share(0)) < 1e-4);
    let folder = std::fs::read_dir(dir.join("separated")).unwrap().next().unwrap().unwrap().path();
    let first = folder.join("0.part");
    let mut data = std::fs::read(&first).unwrap();
    let middle = data.len() / 2;
    data[middle] ^= 1;
    std::fs::write(&first, data).unwrap();
    let got = heard(Some(&store), &voice, RATE * 7 / 2);
    assert_eq!(got[0][..edge - 480], plain[0][..edge - 480]);
    assert_eq!(got[0][edge + 480..], whole[0][edge + 480..]);
    assert_eq!(kept.missing(0..2), [0], "it is worked out again");
    // A file that is written again is another one.
    // (Windows sets a file's time only for who may write it.)
    let written = std::fs::OpenOptions::new().write(true).open(&f).unwrap();
    written.set_modified(std::time::SystemTime::UNIX_EPOCH).unwrap();
    drop(written);
    assert_eq!(heard(Some(&store), &voice, RATE * 7 / 2), plain);
    let _ = std::fs::remove_dir_all(&dir);
}

/// The largest step between two samples of how much of `plain` is heard in `got`.
fn step(got: &[f32], plain: &[f32]) -> f32 {
    let loud = got.iter().zip(plain).filter(|(_, p)| p.abs() > 0.01).map(|(g, p)| g / p);
    loud.collect::<Vec<_>>().windows(2).map(|w| (w[1] - w[0]).abs()).fold(0.0, f32::max)
}

/// Nothing clicks where parts begin or end to be there: not in a clip that is played backwards either, and
/// not before a block that turns out to be damaged.
#[test]
fn parts_come_and_go_without_a_click() {
    let dir = splice_testmedia::scratch("separate-clicks");
    let f = file(&dir, "a.wav", 48_000, 2);
    for reverse in [false, true] {
        let store = Store::new(dir.join(format!("separated-{reverse}")));
        let silent = json!({"reverse": reverse, "separate": {"into": "voice", "voice": -60, "rest": -60}});
        let silent = project(&f, silent);
        let plain = &heard(None, &silent, RATE * 5)[0];
        let mut m = mixer(Some(&store), &silent);
        let mut out = vec![vec![0f32; RATE]; 2];
        m.render(0, &mut out, RATE).unwrap();
        let mut got = out[0].clone();
        separate(&store, &f, VOICE, 0..3);
        for s in 1..5 {
            m.render((s * RATE) as i64, &mut out, RATE).unwrap();
            got.extend(&out[0]);
        }
        assert!(got[RATE * 4..].iter().all(|s| s.abs() < 1e-4), "{reverse}: they are heard");
        assert!(step(&got, plain) < 0.02, "{reverse}, as they come: {}", step(&got, plain));
        // (The clip hears 7 to 13 s: one block's end and the next one's beginning.)
        for damaged in 0..2 {
            let folder = std::fs::read_dir(dir.join(format!("separated-{reverse}"))).unwrap().next().unwrap().unwrap();
            let block = folder.path().join(format!("{damaged}.part"));
            let mut data = std::fs::read(&block).unwrap();
            let middle = data.len() / 2;
            data[middle] ^= 1;
            std::fs::write(&block, data).unwrap();
            let got = &heard(Some(&store), &silent, RATE * 5)[0];
            assert!(got.iter().any(|s| s.abs() > 0.1) && got.iter().any(|s| s.abs() < 1e-6));
            assert!(step(got, plain) < 0.02, "{reverse}, block {damaged} damaged: {}", step(got, plain));
            separate(&store, &f, VOICE, 0..3);
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// Parts that are worked out while the clip plays are heard from the next second on, without a click.
#[test]
fn parts_are_heard_as_soon_as_they_are_there() {
    let dir = splice_testmedia::scratch("separate-live");
    let store = Store::new(dir.join("separated"));
    let f = file(&dir, "a.wav", 48_000, 2);
    let voice = project(&f, json!({"separate": {"into": "voice", "rest": -60}}));
    let mut m = mixer(Some(&store), &voice);
    let mut out = vec![vec![0f32; RATE]; 2];
    m.render(0, &mut out, RATE).unwrap();
    let mut got = out[0].clone();
    separate(&store, &f, VOICE, 0..3);
    for s in 1..5 {
        m.render((s * RATE) as i64, &mut out, RATE).unwrap();
        got.extend(&out[0]);
    }
    let plain = heard(None, &voice, RATE * 5);
    // How much of the parts is heard: none, then all, and in between over 10 ms.
    let mut part: Option<usize> = None;
    for (i, (got, plain)) in got.iter().zip(&plain[0]).enumerate() {
        if plain.abs() < 0.02 {
            continue;
        }
        let there = (1.0 - got / plain) / (1.0 - share(0));
        if there > 0.01 {
            part.get_or_insert(i);
        }
        let want = part.map_or(0.0, |p| ((i - p) as f32 / 480.0).min(1.0));
        assert!((there - want).abs() < 0.06, "sample {i}: {there} of it, not {want}");
    }
    assert!((RATE..RATE * 3).contains(&part.expect("heard")), "{part:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is worked out is what the clips hear: past a cut into a subclip, at their speeds, in nested
/// sequences and of the angles of a multicam clip.
#[test]
fn what_the_clips_hear_is_what_is_worked_out() {
    let voice = json!({"into": "voice", "rest": -60});
    let file = |id: &str| json!({"id": id, "name": id, "type": "video", "duration": 60, "src": format!("/{id}.mov"), "audioChannels": 2});
    let clip = |id: &str, media: &str, start: u32, separate: bool, more: Value| {
        let mut c =
            json!({"id": id, "type": "video", "mediaId": media, "track": 1, "start": start, "duration": 4, "in": 10});
        if separate {
            c["separate"] = voice.clone();
        }
        c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        c
    };
    let nested = json!({"name": "in", "width": 32, "height": 18, "fps": 25, "media": [file("n")],
        "clips": [clip("in", "n", 0, true, json!({}))]});
    let p = json!({
        "name": "t", "width": 32, "height": 18, "fps": 25,
        "media": [file("a"), file("b"),
            {"id": "sub", "name": "sub", "type": "video", "duration": 30, "src": "/a.mov", "audioChannels": 2,
                "parentMediaId": "a", "subclipIn": 20, "subclipOut": 50},
            {"id": "nest", "name": "nest", "type": "video", "duration": 4, "src": "", "nestedProject": nested},
            {"id": "multi", "name": "multi", "type": "video", "duration": 60, "src": "", "audioChannels": 2, "multicam": {"angles": [
                {"mediaId": "a", "name": "A", "offset": 0}, {"mediaId": "b", "name": "B", "offset": 3}]}}],
        "clips": [
            clip("plain", "a", 0, false, json!({})),
            clip("fast", "a", 4, true, json!({"speed": 2.0})),
            clip("sub", "sub", 8, true, json!({"in": 5})),
            clip("nest", "nest", 12, false, json!({"in": 0})),
            clip("angle", "multi", 16, true, json!({"multicamAngle": 1, "multicamAudioAngle": 1})),
            clip("off", "a", 20, true, json!({"enabled": false})),
            clip("mute", "a", 24, true, json!({"embeddedAudio": false})),
            clip("end", "b", 28, true, json!({"in": 55})),
        ],
    });
    let options = splice_model::migrate::ImportOptions { validate: true, rate: None };
    let p = splice_model::migrate::import_reference(&p, options).expect("imports").project;
    let heard = |range| {
        let all = parts::heard(&p, range).unwrap();
        all.iter().map(|h| format!("{} {} {:.0}-{:.0}", h.clips[0], h.media.id, h.from, h.to)).collect::<Vec<_>>()
    };
    let all = ["fast a 10-18", "sub a 25-29", "in n 10-14", "angle b 7-11", "end b 55-59"];
    assert_eq!(heard(None), all);
    // (What is before a range runs in: a changed speed has to settle.)
    let s = splice_model::Time::from_secs;
    assert_eq!(heard(Some((s(8), s(13)))), ["fast a 14-18", "sub a 25-29", "in n 10-11"]);
    // One clip as it would be if it were on.
    let by = |id: &str| {
        let all = parts::heard_by(&p, &[(**p.clip(id).unwrap()).clone()]).unwrap();
        all.iter().map(|h| format!("{} {:.0}-{:.0}", h.media.id, h.from, h.to)).collect::<Vec<_>>()
    };
    assert_eq!((by("off"), by("angle"), by("plain")), (vec!["a 10-14".into()], vec!["b 7-11".into()], vec![]));
    // What an export says: nothing of a clip that is heard as it is, or whose file is not there.
    let dir = splice_testmedia::scratch("separate-said");
    let store = Store::new(dir.join("separated"));
    let f = file_of(&dir);
    let names = parts::not_ready(&store, &p, None, &|m| (&*m.id != "n").then(|| f.clone()));
    assert_eq!(names, ["a", "b"]);
    let said = parts::said_not_ready(&names).unwrap();
    assert_eq!(
        said,
        "The separated sound of “a”, “b” is not all worked out yet: where it is not, it is heard as it was recorded."
    );
    assert_eq!(parts::said_not_ready(&[]), None);
    let _ = std::fs::remove_dir_all(&dir);
}

/// What is worked out for a sequence is all that its mix hears of the parts, and no more is asked for: with
/// every part silent nothing is heard, and with any block away it is said.
#[test]
fn what_is_worked_out_is_all_that_the_mix_hears() {
    let dir = splice_testmedia::scratch("separate-all");
    let f = file(&dir, "a.wav", 48_000, 1);
    let silent = json!({"into": "voice", "voice": -60, "rest": -60});
    let media = json!({"id": "m", "name": "m", "type": "audio", "duration": 25, "src": f});
    // Clips on one track: how long, from where, and what else (`a` is not separated and not heard).
    let clips = |all: &[(&str, f64, f64, Value)]| {
        let mut start = 0.0;
        let one = |(id, long, from, more): &(&str, f64, f64, Value)| {
            let mut c = json!({"id": id, "type": "audio", "mediaId": "m", "track": -1, "start": start, "duration": long, "in": from});
            if id.starts_with('a') {
                c["volume"] = json!(0)
            } else {
                c["separate"] = silent.clone()
            }
            c.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
            start += long;
            c
        };
        json!(all.iter().map(one).collect::<Vec<_>>())
    };
    let fade = |before: f64, long: f64| json!({"transition": "dissolve", "transitionDuration": long, "transitionBefore": before});
    let mut back = fade(2.0, 4.0);
    back["reverse"] = json!(true);
    let ramp = json!({"effects": {"speedAudio": "varispeed"}, "keyframes": {"speed": [{"time": 0, "value": 50}, {"time": 4, "value": 150}]}});
    let ways: [(&str, Value, &[i64]); 12] = [
        ("plain", clips(&[("b", 9.6, 10.2, json!({}))]), &[1]),
        (
            "a long crossfade into it",
            clips(&[("a", 14.0, 0.0, json!({})), ("b", 2.0, 21.0, fade(12.0, 12.0))]),
            &[0, 1, 2],
        ),
        ("a long one out of it", clips(&[("b", 4.0, 1.0, json!({})), ("a", 14.0, 5.0, fade(0.0, 12.0))]), &[0, 1]),
        (
            "backwards",
            clips(&[("a", 4.0, 0.0, json!({})), ("b", 4.0, 15.0, back), ("a2", 4.0, 5.0, fade(1.0, 3.0))]),
            &[1, 2],
        ),
        ("twice as fast", clips(&[("b", 4.8, 10.2, json!({"speed": 2}))]), &[1]),
        ("sixteen times", clips(&[("b", 0.6, 10.2, json!({"speed": 16}))]), &[1]),
        ("slow", clips(&[("b", 8.0, 10.2, json!({"speed": 0.25}))]), &[1]),
        (
            "a fade at speed",
            clips(&[
                ("a", 4.0, 0.0, json!({})),
                ("b", 2.0, 16.0, {
                    let mut c = fade(3.0, 3.0);
                    c["speed"] = json!(3);
                    c
                }),
            ]),
            &[0, 1, 2],
        ),
        ("a ramp", clips(&[("b", 4.0, 10.2, ramp.clone())]), &[1]),
        ("over a cut", clips(&[("b", 2.0, 10.2, json!({"speed": 2})), ("c", 2.0, 14.2, json!({"speed": 2}))]), &[1]),
        (
            "an echo",
            clips(&[("b", 4.0, 10.2, json!({"audioFx": {"echo": {"time": 300, "feedback": 50, "amount": 50}}}))]),
            &[1],
        ),
        ("a pitch", clips(&[("b", 9.6, 10.2, json!({"audioFx": {"pitch": {"semitones": 5}}}))]), &[1]),
    ];
    std::thread::scope(|s| {
        for (i, (what, clips, blocks)) in ways.iter().enumerate() {
            let (dir, f, media) = (&dir, &f, &media);
            s.spawn(move || {
                let p = sequence(json!([media]), clips.clone());
                let store = Store::new(dir.join(format!("separated-{i}")));
                let find = |_: &splice_model::schema::Media| Some(f.clone());
                let said = || parts::not_ready(&store, &p, None, &find);
                let all: std::collections::BTreeSet<i64> =
                    parts::heard(&p, None).unwrap().iter().flat_map(|h| h.blocks()).collect();
                assert_eq!(all.iter().copied().collect::<Vec<_>>(), *blocks, "{what}");
                assert_eq!(said(), ["m"], "{what}");
                separate(&store, f, VOICE, all.clone());
                assert!(said().is_empty(), "{what}");
                let long = p.clips.end().as_secs_f64() * RATE as f64;
                let peak = |store| heard(store, &p, long as usize)[0].iter().fold(0f32, |m, x| m.max(x.abs()));
                assert!(peak(None) > 0.1 && peak(Some(&store)) < 1e-4, "{what}: {}", peak(Some(&store)));
                let folder = std::fs::read_dir(dir.join(format!("separated-{i}"))).unwrap().next().unwrap().unwrap();
                for n in all {
                    let (part, away) = (folder.path().join(format!("{n}.part")), folder.path().join("away"));
                    std::fs::rename(&part, &away).unwrap();
                    assert!(said() == ["m"] && peak(Some(&store)) > 1e-3, "{what}: block {n} is heard");
                    std::fs::rename(&away, &part).unwrap();
                }
            });
        }
    });
    let _ = std::fs::remove_dir_all(&dir);
}

/// Clips of a nested sequence are looked at however it is reached.
#[test]
fn a_nested_sequence_is_looked_into_through_a_subclip_and_an_angle() {
    let dir = splice_testmedia::scratch("separate-nests");
    let f = file(&dir, "a.wav", 48_000, 1);
    let (none, store) = (Store::new(dir.join("none")), Store::new(dir.join("separated")));
    separate(&store, &f, VOICE, 0..2);
    let nested = json!({"name": "in", "width": 32, "height": 18, "fps": 25,
        "media": [{"id": "n", "name": "n", "type": "audio", "duration": 25, "src": f}],
        "clips": [{"id": "in", "type": "audio", "mediaId": "n", "track": -1, "start": 0, "duration": 8, "in": 5,
            "separate": {"into": "voice", "voice": -60, "rest": -60}}]});
    let item = |id: &str, more: Value| {
        let mut m = json!({"id": id, "name": id, "type": "video", "duration": 4, "src": "", "audioChannels": 2});
        m.as_object_mut().unwrap().extend(more.as_object().unwrap().clone());
        m
    };
    let media = json!([
        item("nest", json!({"duration": 8, "nestedProject": nested})),
        item("sub", json!({"parentMediaId": "nest", "subclipIn": 1, "subclipOut": 5})),
        item("multi", json!({"duration": 8, "multicam": {"angles": [{"mediaId": "nest", "name": "A", "offset": 0}]}})),
    ]);
    for id in ["nest", "sub", "multi"] {
        let clip = json!({"id": "c", "type": "video", "mediaId": id, "track": 1, "start": 0, "duration": 4, "in": 0});
        let p = sequence(media.clone(), json!([clip]));
        assert!(splice_model::editorial::plays_sequence(&p, p.clip("c").unwrap()), "{id}");
        let said = |s: &Store| parts::not_ready(s, &p, None, &|_| Some(f.clone()));
        let peak = |s: &Store| heard(Some(s), &p, RATE * 3)[0].iter().fold(0f32, |m, x| m.max(x.abs()));
        assert!(said(&none) == ["n"] && peak(&none) > 0.1, "{id}");
        assert!(said(&store).is_empty() && peak(&store) < 1e-4, "{id}: {}", peak(&store));
    }
    let _ = std::fs::remove_dir_all(&dir);
}

/// A nested sequence that is played backwards is read a second at a time: what rings in it begins before what
/// is heard of it, and that is worked out as well.
#[test]
fn what_rings_in_a_nested_sequence_played_backwards_is_worked_out() {
    let dir = splice_testmedia::scratch("separate-back");
    let f = file(&dir, "a.wav", 48_000, 1);
    let store = Store::new(dir.join("separated"));
    let nested = json!({"name": "in", "width": 32, "height": 18, "fps": 25,
        "media": [{"id": "n", "name": "n", "type": "audio", "duration": 25, "src": f}],
        "clips": [{"id": "in", "type": "audio", "mediaId": "n", "track": -1, "start": 0, "duration": 20, "in": 0,
            "audioFx": {"echo": {"time": 300, "feedback": 50, "amount": 50}},
            "separate": {"into": "voice", "voice": -60, "rest": -60}}]});
    let media = json!([{"id": "nest", "name": "nest", "type": "video", "duration": 20, "src": "", "audioChannels": 2,
        "nestedProject": nested}]);
    // (Its last second begins at 9.72 s, in the first block.)
    let clip = json!({"id": "c", "type": "video", "mediaId": "nest", "track": 1, "start": 0, "duration": 3.12,
        "in": 10.6, "reverse": true});
    let p = sequence(media, json!([clip]));
    let blocks: std::collections::BTreeSet<i64> =
        parts::heard(&p, None).unwrap().iter().flat_map(|h| h.blocks()).collect();
    separate(&store, &f, VOICE, blocks);
    let peak = |s| heard(s, &p, RATE * 312 / 100)[0].iter().fold(0f32, |m, x| m.max(x.abs()));
    assert!(peak(None) > 0.1 && peak(Some(&store)) < 1e-4, "{}", peak(Some(&store)));
    let _ = std::fs::remove_dir_all(&dir);
}

/// A block that is there and cannot be used is only found out when it is read: asked again after that, it is
/// said, until it is worked out again.
#[test]
fn a_block_that_cannot_be_used_is_said_afterwards() {
    let dir = splice_testmedia::scratch("separate-damaged");
    let f = file(&dir, "a.wav", 48_000, 1);
    let store = Store::new(dir.join("separated"));
    let p = project(&f, json!({"in": 2, "separate": {"into": "voice", "voice": -60, "rest": -60}}));
    separate(&store, &f, VOICE, 0..1);
    let said = || parts::not_ready(&store, &p, None, &|_| Some(f.clone()));
    let export = |ceiling: Option<f64>| {
        let finishing = splice_audio::deliver::Finishing { ceiling, loudness: None, ..Default::default() };
        let never = AtomicBool::new(false);
        let mut d =
            splice_audio::deliver::program(&p, (0, 150), finishing, provider(Some(&store)), &never, || ()).unwrap();
        let mut x = vec![0f32; RATE * 6 * 2];
        d.source.read(0, &mut x).unwrap();
        x.iter().fold(0f32, |m, s| m.max(s.abs()))
    };
    assert!(export(None) < 1e-4 && said().is_empty());
    let block = std::fs::read_dir(dir.join("separated")).unwrap().flatten().map(|e| e.path().join("0.part"));
    let block = block.into_iter().find(|b| b.is_file()).unwrap();
    // One byte is another; and one that cannot be opened and stays where it is. (A folder stands for that.)
    for (opens, ceiling) in [(true, None), (true, Some(-1.0)), (false, Some(-1.0))] {
        let mut data = std::fs::read(&block).unwrap();
        if opens {
            let middle = data.len() / 2;
            data[middle] ^= 1;
            std::fs::write(&block, data).unwrap();
        } else {
            std::fs::remove_file(&block).unwrap();
            std::fs::create_dir(&block).unwrap();
        }
        let kept = store.of_file(&f, false, VOICE).unwrap();
        assert!(!opens || said().is_empty(), "nobody knows it yet");
        assert!(export(ceiling) > 0.1 && said() == ["m"] && kept.missing(0..1) == [0], "{opens}");
        if !opens {
            std::fs::remove_dir(&block).unwrap();
        }
        assert_eq!(separate(&store, &f, VOICE, 0..1), 1);
        assert!(said().is_empty() && export(ceiling) < 1e-4, "{opens}");
    }
    let twice = ["m".to_string(), "m".to_string()];
    assert_eq!(parts::said_not_ready(&twice), parts::said_not_ready(&twice[..1]));
    let _ = std::fs::remove_dir_all(&dir);
}

/// How many bytes this thread has read.
#[cfg(target_os = "linux")]
fn read_here() -> u64 {
    let all = std::fs::read_to_string("/proc/thread-self/io").unwrap();
    all.lines().find_map(|l| l.strip_prefix("rchar: ")).unwrap().parse().unwrap()
}

/// Which file a clip plays is found out once, and never by what makes the sound that is being heard: until it
/// is known the clip is heard as it is.
#[cfg(target_os = "linux")]
#[test]
fn a_file_is_told_from_others_once_and_beside_the_sound() {
    let dir = splice_testmedia::scratch("separate-who");
    let f = file(&dir, "a.wav", 48_000, 2);
    let store = Store::new(dir.join("separated"));
    let voice = project(&f, json!({"separate": {"into": "voice", "rest": -60}}));
    let live = MediaProvider::new(|m| Some(PathBuf::from(&m.src))).with_parts(store.clone()).live();
    let opens = |p: &MediaProvider| {
        let before = read_here();
        let reader = p.open_parts(&voice.media[0], None, VOICE, 2, 48_000).unwrap().unwrap();
        (reader, read_here() - before)
    };
    assert!(opens(&live).1 < 100_000);
    separate(&store, &f, VOICE, 0..3);
    let mut data = vec![0f32; RATE * 3];
    let mut there = |r: &mut dyn splice_audio::source::SourceReader| {
        r.read(&mut data).unwrap();
        data[data.len() - 1]
    };
    // (It is told soon, or after the first block.)
    let mut reader = opens(&live).0;
    assert!((0..5).any(|_| there(&mut *reader) == 1.0), "it is heard");
    // Another file, asked for as an export asks: it is read once.
    let g = file(&dir, "b.wav", 48_000, 2);
    let strict = MediaProvider::new(move |_| Some(g.clone())).with_parts(store);
    let first = opens(&strict).1;
    assert!(first > 1_000_000 && opens(&strict).1 < 100_000, "{first}");
    // While nobody knows which file it is.
    let (tell, told) = std::sync::mpsc::channel();
    let which = parts::Which::Soon(told, std::time::Duration::from_millis(50));
    let mut reader = parts::open(which, parts::grid(VOICE), 2, 48_000).unwrap();
    let begun = std::time::Instant::now();
    assert!((0..9).all(|_| there(&mut *reader) == 0.0));
    assert!(begun.elapsed() < std::time::Duration::from_millis(300), "{:?}", begun.elapsed());
    drop(tell);
    let _ = std::fs::remove_dir_all(&dir);
}

/// Parts are found again where the file's time was kept less exactly, those of an earlier net are counted and
/// deleted, and none are deleted while a window works some out.
#[test]
fn parts_are_found_counted_and_deleted_as_they_should() {
    let dir = splice_testmedia::scratch("separate-found");
    let f = file(&dir, "a.wav", 48_000, 1);
    let folder = dir.join("separated");
    let store = Store::new(&folder);
    let time = |ms: u64| {
        let t = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_millis(ms);
        std::fs::File::options().write(true).open(&f).unwrap().set_modified(t).unwrap();
    };
    time(1_000_000_500);
    separate(&store, &f, VOICE, 0..1);
    let there = |picture: bool| store.of_file(&f, picture, VOICE).unwrap().there().len();
    assert_eq!((there(false), there(true)), (1, 0));
    // As exFAT keeps it; and a second later, which is another file.
    time(1_000_002_000);
    assert_eq!((there(false), there(true)), (1, 0));
    time(1_000_002_500);
    assert_eq!(there(false), 0);
    let bytes = store.bytes();
    std::fs::create_dir(folder.join("x.voice-0")).unwrap();
    std::fs::write(folder.join("x.voice-0/0.part"), "12345").unwrap();
    assert_eq!(store.bytes(), bytes + 5);
    let working = store.working().unwrap();
    assert!(store.clear().unwrap_err().to_string().contains("Another window") && store.bytes() == bytes + 5);
    // (Stopped, also while a program that is being started still has the file.)
    let copy = working.0.try_clone().unwrap();
    drop(working);
    store.clear().unwrap();
    drop(copy);
    assert!(store.bytes() == 0 && !folder.join("x.voice-0").exists());
    let _ = std::fs::remove_dir_all(&dir);
}

fn file_of(dir: &Path) -> PathBuf {
    let f = dir.join("any");
    std::fs::write(&f, "x").unwrap();
    f
}

/// Work that is stopped keeps what is done and goes on from there; what is made of a file that changes
/// meanwhile is not kept. Deleting takes only what is Splice's.
#[test]
fn separating_goes_on_where_it_stopped_and_can_be_deleted() {
    let dir = splice_testmedia::scratch("separate-work");
    let store = Store::new(dir.join("separated"));
    let f = file(&dir, "a.wav", 48_000, 2);
    let kept = store.of_file(&f, false, VOICE).unwrap();
    let media = project(&f, json!({})).media[0].clone();
    let run = |kept: &Kept, stop_after: usize, same: bool| {
        let mut sound = provider(None).open(&media, None, 48_000).unwrap().unwrap();
        let (mut net, stop, mut told) = (Shares(VOICE, 0), AtomicBool::new(false), Vec::new());
        let r = parts::work_out(kept, 0..3, &mut *sound, &mut net, &stop, &|| same, &mut |n, of| {
            told.push((n, of));
            stop.store(n == stop_after, Ordering::Relaxed);
        });
        (r.map_err(|e| e.to_string()), told)
    };
    let (r, told) = run(&kept, 2, true);
    assert!(r.unwrap_err().contains("stopped") && told == [(0, 3), (1, 3), (2, 3)]);
    assert_eq!(kept.missing(0..3), [2]);
    let (r, told) = run(&kept, 9, false);
    assert!(r.unwrap_err().contains("changed") && told == [(0, 1)] && kept.missing(0..3) == [2]);
    assert!(run(&kept, 9, true).0.is_ok() && kept.missing(0..3).is_empty());
    // 10 s of two channels in 16 bits, three times.
    let size = 3 * 480_000 * 2 * 2;
    assert!((size..size + 300).contains(&store.bytes()), "{}", store.bytes());
    let folder = std::fs::read_dir(dir.join("separated")).unwrap().next().unwrap().unwrap().path();
    std::fs::write(folder.join("mine.txt"), "x").unwrap();
    std::fs::create_dir(dir.join("separated/other")).unwrap();
    std::fs::write(dir.join("separated/other/0.part"), "x").unwrap();
    assert!(store.clear().is_err(), "a folder with something else in it stays");
    assert_eq!(store.bytes(), 0);
    assert!(folder.join("mine.txt").exists() && dir.join("separated/other/0.part").exists());
    let _ = std::fs::remove_dir_all(&dir);
}
