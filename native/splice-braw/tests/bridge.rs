//! The bridge program with the stand-in library, through the pool Splice uses. Everything but the
//! library's own work is the real thing: the processes, the pipes, the interface's calls.
#![cfg(any(windows, target_os = "linux"))]

mod support;

use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use splice_braw_standin::api::Seen;
use splice_braw_standin::{ClipFile, Fault, Release};
use splice_raw::RawSettings;
use splice_raw::bridge::wire::{Look, MAX_SIDE};
use splice_raw::bridge::{Bridge, HELD_BYTES, Limits, Picture, Pool, find_in, hello, pool};
use splice_raw::settings::{RawFormat, RawSettingsInput};
use support::{Folder, alive, bands, camera, never, number, shot, soon};

fn as_filmed(c: &ClipFile) -> Seen {
    Seen {
        iso: c.iso,
        exposure: 0.0,
        kelvin: c.kelvin,
        tint: 10,
        gamut: "Blackmagic Design".into(),
        gamma: "Blackmagic Design Film".into(),
        highlights: 0,
        science: 5,
        afterwards: false,
    }
}

#[test]
fn every_frame_is_the_one_asked_for_at_every_size() {
    let f = Folder::new("frames");
    for release in [Release::Six, Release::Five, Release::Seven] {
        let bridge = f.bridge(release);
        let c = ClipFile { shuffle: true, slow_ms: 5, chatty: true, rate: 23.976, ..ClipFile::default() };
        let clip = f.clip(&bridge, "A001 día.braw", &c);
        let pool = Pool::new(Limits::default());
        let (info, library) = pool.info(&clip, &never()).unwrap();
        assert_eq!((info.width, info.height, info.frames, info.rate), (640, 360, 48, 23.976));
        assert_eq!(info.timecode.as_deref(), Some("01:00:00:00"));
        assert_eq!(info.camera.as_deref(), Some("Stand-in Camera Größe 6K"));
        assert_eq!((info.iso, info.kelvin, info.tint, info.exposure), (Some(400), Some(4300), Some(10), Some(0.0)));
        assert_eq!(
            library.version,
            if release == Release::Five {
                "5.1"
            } else if release == Release::Six {
                "6.0.1"
            } else {
                "7.0"
            }
        );
        // Forwards with frames ahead, backwards, and jumps; the answers come in another order.
        let order = (0..20u64).chain((0..20).rev()).chain([47, 3, 40, 4, 41, 0]);
        for n in order {
            let p = pool.frame(&clip, &shot(n, 2), &[n + 1, n + 2, n + 3, n + 4], false, &never()).unwrap();
            assert_eq!((p.width, p.height), (320, 180));
            assert_eq!(number(&p), Some(n), "{release:?} frame {n}");
        }
        for (scale, w, h) in [(1, 640, 360), (2, 320, 180), (4, 160, 90), (8, 80, 45)] {
            let p = pool.frame(&clip, &shot(33, scale), &[], true, &never()).unwrap();
            assert_eq!((p.width, p.height, number(&p)), (w, h, Some(33)));
            assert_eq!(bands(&p), splice_braw_standin::bands(&as_filmed(&c)), "log, as filmed, and nothing after it");
            assert!(p.unapplied.is_empty(), "{:?}", p.unapplied);
        }
        assert_eq!(pool.running().len(), 1, "one process for all of it");
        let e = pool.frame(&clip, &shot(48, 1), &[], false, &never()).unwrap_err().to_string();
        assert!(e.contains("no frame 48"), "{e}");
    }
}

#[test]
fn settings_reach_the_library_or_are_named() {
    let f = Folder::new("settings");
    let bridge = f.bridge(Release::Six);
    let pool = Pool::new(Limits::default());
    let c = ClipFile::default();
    let clip = f.clip(&bridge, "a.braw", &c);
    let input = |json: serde_json::Value| -> Look {
        let i: RawSettingsInput = serde_json::from_value(json).unwrap();
        Look::from(&RawSettings::normalize(Some(&i), RawFormat::Braw, None).unwrap())
    };
    let own = input(serde_json::json!({
        "decodeUsing": "clip", "iso": 1600, "exposure": -1.25, "kelvin": 3200, "tint": -20,
        "highlightRecovery": true, "colorSpace": "rec2020", "gamma": "linear",
    }));
    let see = |look: &Look, clip| {
        let mut s = shot(5, 4);
        s.look = look.clone();
        let p = pool.frame(clip, &s, &[], false, &never()).unwrap();
        assert_eq!(number(&p), Some(5));
        (bands(&p), p.unapplied.clone())
    };
    let want = Seen {
        iso: 1600,
        exposure: -1.25,
        kelvin: 3200,
        tint: -20,
        gamut: "Rec.2020".into(),
        gamma: "Linear".into(),
        highlights: 1,
        science: 4,
        afterwards: false,
    };
    assert_eq!(see(&own, &clip), (splice_braw_standin::bands(&want), vec![]));
    // The camera's values, unless the clip says it has its own: only the colour space and gamma count.
    let filmed = Look { clip: false, ..own.clone() };
    let as_shot = Seen { iso: 400, exposure: 0.0, kelvin: 4300, tint: 10, highlights: 0, ..want.clone() };
    assert_eq!(see(&filmed, &clip), (splice_braw_standin::bands(&as_shot), vec![]));
    // One setting changed: another picture, not the one before it.
    let brighter = Look { exposure: 1.0, ..own.clone() };
    assert_eq!(see(&brighter, &clip).0, splice_braw_standin::bands(&Seen { exposure: 1.0, ..want.clone() }));

    // What the library refuses, and what it takes and then does otherwise, is named.
    let c = ClipFile { refuses: vec!["iso", "gamma"], bends: vec!["kelvin", "highlightRecovery"], ..c };
    let odd = f.clip(&bridge, "b.braw", &c);
    assert_eq!(see(&own, &odd).1, ["iso", "kelvin", "gamma", "highlightRecovery"]);

    // The settings file beside a clip is the library's to read; Splice's own settings win over it.
    let side = f.clip(&bridge, "c.braw", &ClipFile::default());
    std::fs::write(side.path.with_extension("sidecar"), r#"{"iso": 3200, "kelvin": 7000, "exposure": 0.5}"#).unwrap();
    let (info, _) = pool.info(&side, &never()).unwrap();
    assert!(info.sidecar);
    assert_eq!((info.iso, info.kelvin, info.exposure), (Some(3200), Some(7000), Some(0.5)));
    let graded = Seen { iso: 3200, kelvin: 7000, exposure: 0.5, ..as_shot };
    assert_eq!(see(&filmed, &side), (splice_braw_standin::bands(&graded), vec![]));
    assert_eq!(see(&own, &side), (splice_braw_standin::bands(&want), vec![]));
}

#[test]
fn a_library_splice_does_not_know_is_refused_in_words() {
    let f = Folder::new("releases");
    let ok = |r| hello(&f.bridge(r));
    let six = ok(Release::Six).unwrap();
    assert_eq!((six.version.as_str(), six.interface.as_str()), ("6.0.1", "6.0"));
    assert_eq!(ok(Release::Five).unwrap().interface, "3.0 to 5.x");
    assert_eq!(ok(Release::Seven).unwrap().version, "7.0", "a new release with a known table is used");
    assert_eq!(ok(Release::Mute).unwrap().version, "7.0", "also one that says nothing to the proof");
    // Neither of its methods names a version: the codec's identifier is enough, and no number is made up.
    for (release, words) in [
        (Release::SixUnnamed, "(version unknown, interface 6.0)"),
        (Release::FiveUnnamed, "(version unknown, interface 3.0 to 5.x)"),
    ] {
        let i = ok(release).unwrap();
        assert_eq!((i.version.as_str(), i.release().as_str()), ("", words));
    }
    for (release, says) in [
        (Release::Two, "before version 3.0"),
        (Release::Moved, "(7.0) is of a version Splice does not know"),
        (Release::Unknown, "(8.0) is of a version Splice does not know"),
        (Release::Broken, "stopped working as soon as it was loaded"),
    ] {
        let e = ok(release).unwrap_err();
        assert!(e.contains(says), "{release:?}: {e}");
        assert!(!e.contains("größe"), "no path in it: {e}");
    }
    // Not a library at all, one that is another library, and one that is gone.
    let program = f.bridge(Release::Six).program;
    let not = f.0.join(splice_braw_standin::file_name());
    std::fs::write(&not, b"not a library").unwrap();
    let e = hello(&Bridge { program: program.clone(), library: not }).unwrap_err();
    assert!(e.contains("cannot be loaded") && !e.contains("größe"), "{e}");
    for gone in [f.0.join("x.so"), f.0.join("gone").join("x.so")] {
        let e = hello(&Bridge { program: program.clone(), library: gone }).unwrap_err();
        assert!(e.contains("cannot be loaded: it is not there any more.") && !e.contains("größe"), "{e}");
    }
    let e = hello(&Bridge { program: f.0.join("no program"), library: f.0.join("x.so") }).unwrap_err();
    assert!(e.contains("Could not start"), "{e}");
}

/// Every way a picture can go wrong gives words for that frame, and the frames beside it still come.
#[test]
fn a_bad_frame_says_why_and_the_next_one_plays() {
    let f = Folder::new("faults");
    let bridge = f.bridge(Release::Six);
    let faults = [
        (3, Fault::Read, "Frame 3 could not be read"),
        (5, Fault::Dropped, "The camera dropped frame 5 while it recorded."),
        (7, Fault::Develop, "Frame 7 could not be developed"),
        (9, Fault::Size, "Frame 9 came as a picture of 336×180"),
        (11, Fault::Short, "Frame 11 came in a form"),
        (13, Fault::Format, "Frame 13 came in a form"),
        (15, Fault::Index, "another frame than the one asked for (15)"),
        (17, Fault::Null, "Frame 17 could not be developed"),
        (21, Fault::Odd, "Frame 21 could not be developed"),
    ];
    let c = ClipFile {
        faults: faults.iter().map(|x| (x.0, x.1)).chain([(19, Fault::Twice)]).collect(),
        shuffle: true,
        slow_ms: 2,
        ..ClipFile::default()
    };
    let clip = f.clip(&bridge, "a.braw", &c);
    let pool = Pool::new(Limits::default());
    for n in 0..30u64 {
        let r = pool.frame(&clip, &shot(n, 2), &[n + 1, n + 2, n + 3], false, &never());
        match faults.iter().find(|x| x.0 == n) {
            Some((_, fault, says)) => {
                let e = r.unwrap_err();
                // Only the library's own word for it makes a frame a dropped one.
                assert_eq!(e == splice_raw::Error::Dropped(n), *fault == Fault::Dropped, "{n}: {e:?}");
                assert!(e.to_string().contains(says), "{n}: {e}");
            }
            None => assert_eq!(number(&r.unwrap()), Some(n)),
        }
    }
    assert_eq!(pool.running().len(), 1, "none of it needed another process");
}

/// Asked for an eighth, Blackmagic's library gives a quarter of today's cameras' clips: the picture is
/// an eighth all the same.
#[test]
fn an_eighth_is_one_where_the_library_has_none() {
    let f = Folder::new("eighth");
    let bridge = f.bridge(Release::Six);
    let pool = Pool::new(Limits::default());
    for (width, height) in [(1920, 1080), (4096, 2160), (6048, 3200), (1998, 1078)] {
        for eighth in [false, true] {
            let c = ClipFile { width, height, eighth, ..ClipFile::default() };
            let clip = f.clip(&bridge, &format!("{width} {eighth}.braw"), &c);
            let full = pool.frame(&clip, &shot(37, 1), &[], false, &never()).unwrap();
            let p = pool.frame(&clip, &shot(37, 8), &[], false, &never()).unwrap();
            let near = |got: u32, side: u32| got.abs_diff(side.div_ceil(8)) <= 1;
            assert!(near(p.width, width) && near(p.height, height), "{width}: {} × {}", p.width, p.height);
            assert_eq!(p.rgba.len(), p.width as usize * p.height as usize * 8);
            assert_eq!((number(&p), bands(&p)), (Some(37), bands(&full)), "{width}, an eighth: {eighth}");
        }
    }
}

#[test]
fn a_crash_costs_its_own_frame_and_no_other() {
    let f = Folder::new("crash");
    let bridge = f.bridge(Release::Six);
    let clip = f.clip(&bridge, "a.braw", &ClipFile { faults: vec![(6, Fault::Crash)], ..ClipFile::default() });
    let pool = Pool::new(Limits::default());
    let mut seen = std::collections::HashSet::new();
    for n in 0..20u64 {
        let ahead: Vec<u64> = (n + 1..n + 5).collect();
        let r = pool.frame(&clip, &shot(n, 2), &ahead, false, &never());
        if n == 6 {
            let e = r.unwrap_err().to_string();
            assert!(e.contains("stopped working") && e.contains("frame 6"), "{e}");
        } else {
            assert_eq!(number(&r.unwrap_or_else(|e| panic!("frame {n}: {e}"))), Some(n));
        }
        seen.extend(pool.running().iter().map(|r| r.0));
    }
    // One process went down asking for it ahead of time, two when it was wanted: no more, for it is
    // not asked for ahead of time again.
    assert!(seen.len() <= 3, "{seen:?}");
    // Killed from outside in the middle: nobody notices but the clock.
    let first = pool.running()[0].0;
    kill(first);
    soon("it is gone", || !alive(first));
    for n in 20..25 {
        assert_eq!(number(&pool.frame(&clip, &shot(n, 2), &[n + 1], false, &never()).unwrap()), Some(n));
    }
    assert_ne!(pool.running()[0].0, first);
}

fn kill(pid: u32) {
    #[cfg(unix)]
    // SAFETY: kill(2) on a process this test started.
    unsafe {
        libc::kill(pid as i32, libc::SIGKILL);
    }
    #[cfg(windows)]
    assert!(std::process::Command::new("taskkill").args(["/F", "/PID", &pid.to_string()]).status().unwrap().success());
}

#[test]
fn a_clip_that_always_crashes_is_left_alone_for_a_while() {
    let f = Folder::new("crashes");
    let bridge = f.bridge(Release::Six);
    let c = ClipFile { faults: (0..48).map(|n| (n, Fault::Crash)).collect(), ..ClipFile::default() };
    let clip = f.clip(&bridge, "a.braw", &c);
    let pool = Pool::new(Limits { pause: Duration::from_secs(3600), ..Limits::default() });
    let mut starts = std::collections::HashSet::new();
    for n in 0..48 {
        let e = pool.frame(&clip, &shot(n, 8), &[n + 1], false, &never()).unwrap_err().to_string();
        assert!(e.contains("stopped working"), "{e}");
        starts.extend(pool.running().iter().map(|r| r.0));
    }
    let t = Instant::now();
    for n in 0..48 {
        pool.frame(&clip, &shot(n, 8), &[], false, &never()).unwrap_err();
    }
    assert!(t.elapsed() < Duration::from_secs(1), "no process was started for these: {:?}", t.elapsed());
    // Another clip is none the worse, nor is an export, which tries again.
    let good = f.clip(&bridge, "b.braw", &ClipFile::default());
    assert_eq!(number(&pool.frame(&good, &shot(1, 8), &[], false, &never()).unwrap()), Some(1));
    pool.frame(&clip, &shot(1, 8), &[], true, &never()).unwrap_err();
}

#[test]
fn a_library_that_hangs_is_stopped_and_so_is_a_cancelled_wait() {
    let f = Folder::new("hang");
    let bridge = f.bridge(Release::Six);
    let limits = Limits {
        silence: Duration::from_millis(1500),
        start: Duration::from_secs(20),
        pause: Duration::ZERO,
        ..Limits::default()
    };
    let pool = Pool::new(limits);
    let clip = f.clip(&bridge, "a.braw", &ClipFile { faults: vec![(4, Fault::Hang)], ..ClipFile::default() });
    // Frame 4 is asked for ahead and never comes; the others do.
    for n in 0..4u64 {
        assert_eq!(number(&pool.frame(&clip, &shot(n, 2), &[n + 1, n + 2], false, &never()).unwrap()), Some(n));
    }
    let pid = pool.running()[0].0;
    let e = pool.frame(&clip, &shot(4, 2), &[5, 6], false, &never()).unwrap_err().to_string();
    assert!(e.contains("did not answer for 1.5 s"), "{e}");
    soon("the hung process is gone", || !alive(pid));
    for n in 5..9u64 {
        assert_eq!(number(&pool.frame(&clip, &shot(n, 2), &[n + 1], false, &never()).unwrap()), Some(n));
    }
    // A cancelled wait returns at once, whatever the library does.
    let clip = f.clip(&bridge, "b.braw", &ClipFile { open: "hang", ..ClipFile::default() });
    let stop = never();
    let t = std::thread::scope(|s| {
        let waiting = s.spawn(|| pool.frame(&clip, &shot(0, 1), &[], true, &stop));
        std::thread::sleep(Duration::from_millis(300));
        let t = Instant::now();
        stop.store(true, Ordering::Relaxed);
        assert_eq!(waiting.join().unwrap().unwrap_err(), splice_raw::Error::Cancelled);
        t.elapsed()
    });
    assert!(t < Duration::from_secs(5), "{t:?}");
}

/// The project is closed: its clips are let go of at once, and a picture on its way for its monitor
/// does not open one again; an export's does.
#[test]
fn closing_ends_everything_but_an_export() {
    let f = Folder::new("closing");
    let bridge = f.bridge(Release::Six);
    let pool = Pool::new(Limits::default());
    let clip = |n: &str| f.clip(&bridge, n, &ClipFile { slow_ms: 700, ..ClipFile::default() });
    let (a, b) = (clip("a.braw"), clip("b.braw"));
    std::thread::scope(|s| {
        let monitor = s.spawn(|| pool.frame(&a, &shot(1, 4), &[2, 3], false, &never()));
        let export = s.spawn(|| pool.frame(&b, &shot(1, 4), &[2, 3], true, &never()));
        soon("both clips are open", || pool.running().len() == 2);
        std::thread::sleep(Duration::from_millis(300));
        let before: Vec<u32> = pool.running().iter().map(|r| r.0).collect();
        pool.end_all();
        assert_eq!(monitor.join().unwrap().unwrap_err(), splice_raw::Error::Cancelled);
        assert_eq!(number(&export.join().unwrap().unwrap()), Some(1));
        soon("the processes are gone", || before.iter().all(|p| !alive(*p)));
    });
    let left = pool.running();
    assert!(left.len() == 1 && left[0].1 == b.path, "{left:?}");
}

/// Nor an export that is only opening its clips: it asks what they are before their first picture.
#[test]
fn closing_does_not_end_an_export_that_opens_its_clips() {
    let f = Folder::new("opening");
    let bridge = f.bridge(Release::Six);
    let pool = Pool::new(Limits::default());
    let clip = f.clip(&bridge, "a.braw", &ClipFile { open: "slow", ..ClipFile::default() });
    std::thread::scope(|s| {
        let export = s.spawn(|| {
            let (info, _) = pool.info(&clip, &never())?;
            pool.frame(&clip, &shot(1, 4), &[2, 3], true, &never()).map(|p| (info.frames, number(&p)))
        });
        // The project is closed, and the next one, each time while the clip is being opened.
        for n in 1..=2 {
            soon("it is being opened", || pool.started() == n && pool.running().len() == 1);
            pool.end_all();
        }
        assert_eq!(export.join().unwrap().unwrap(), (48, Some(1)));
        assert_eq!(pool.started(), 3);
    });
}

/// The time nobody asks for anything is not a library's silence.
#[test]
fn a_rest_between_two_pictures_is_no_hang() {
    let f = Folder::new("rest");
    let pool = Pool::new(Limits { silence: Duration::from_millis(700), ..Limits::default() });
    let clip = f.clip(&f.bridge(Release::Six), "a.braw", &ClipFile { slow_ms: 60, ..ClipFile::default() });
    assert_eq!(number(&pool.frame(&clip, &shot(0, 4), &[], false, &never()).unwrap()), Some(0));
    let pid = pool.running()[0].0;
    for n in 1..3 {
        std::thread::sleep(Duration::from_millis(1000));
        assert_eq!(number(&pool.frame(&clip, &shot(n, 4), &[], false, &never()).unwrap()), Some(n));
    }
    assert_eq!(pool.running()[0].0, pid, "the same process");
}

/// An export has no second chance: it waits for a slow library where the monitor has given up.
#[test]
fn an_export_waits_longer_than_the_monitor() {
    let f = Folder::new("patience");
    let pool = Pool::new(Limits {
        silence: Duration::from_millis(300),
        export_silence: Duration::from_secs(20),
        pause: Duration::ZERO,
        ..Limits::default()
    });
    let clip = f.clip(&f.bridge(Release::Six), "a.braw", &ClipFile { slow_ms: 1500, ..ClipFile::default() });
    let e = pool.frame(&clip, &shot(1, 4), &[], false, &never()).unwrap_err().to_string();
    assert!(e.contains("did not answer for 0.3 s"), "{e}");
    assert_eq!(number(&pool.frame(&clip, &shot(1, 4), &[], true, &never()).unwrap()), Some(1));
}

/// However many clips play side by side, together they hold no more than one alone may; and nothing a
/// moment after they stop, though their processes stay.
#[test]
fn the_memory_is_one_for_all_clips_and_let_go() {
    let f = Folder::alone("memory");
    let bridge = f.bridge(Release::Six);
    let pool = Pool::new(Limits::default());
    // 4096 x 2160 at full size: 71 MB a picture, 16 clips. Alone each would keep ten.
    let (width, height) = (4096, 2160);
    let clips: Vec<_> = (0..12)
        .map(|i| f.clip(&bridge, &format!("{i}.braw"), &ClipFile { width, height, ..ClipFile::default() }))
        .collect();
    let one = u64::from(width) * u64::from(height) * 8;
    let mut most = 0;
    for n in 0..4u64 {
        for c in &clips {
            let ahead: Vec<u64> = (n + 1..n + 10).collect();
            assert_eq!(number(&pool.frame(c, &shot(n, 1), &ahead, false, &never()).unwrap()), Some(n));
            most = most.max(pool.held());
        }
    }
    // (A clip keeps the one picture it was asked for next, whatever its share.)
    let limit = HELD_BYTES.max(one * clips.len() as u64) + one;
    assert!(most > one && most <= limit, "{} MB held of {} MB", most >> 20, limit >> 20);
    let there = pool.running().len();
    let t = Instant::now();
    soon("the pictures are let go", || pool.held() == 0);
    assert!(t.elapsed() < Duration::from_secs(12), "{:?}", t.elapsed());
    assert_eq!(pool.running().len(), there, "the clips stay open");
    assert_eq!(number(&pool.frame(&clips[0], &shot(4, 1), &[], false, &never()).unwrap()), Some(4));
}

#[test]
fn a_clip_that_does_not_open_says_so() {
    let f = Folder::new("open");
    let bridge = f.bridge(Release::Six);
    let pool = Pool::new(Limits { start: Duration::from_secs(3), ..Limits::default() });
    let err = |name: &str, c: &ClipFile| {
        let clip = f.clip(&bridge, name, c);
        pool.frame(&clip, &shot(0, 1), &[], false, &never()).unwrap_err().to_string()
    };
    let d = ClipFile::default;
    let e = err("a.braw", &ClipFile { open: "fail", ..d() });
    assert!(e.contains("cannot open this clip"), "{e}");
    assert!(err("b.braw", &ClipFile { open: "crash", ..d() }).contains("stopped working"));
    assert!(err("c.braw", &ClipFile { open: "hang", ..d() }).contains("did not answer"));
    // Sizes, rates and lengths nobody can use, from the library itself.
    let e = err("d.braw", &ClipFile { width: 17280, height: 12000, ..d() });
    assert!(e.contains("17280×12000") && e.contains(&MAX_SIDE.to_string()), "{e}");
    for c in [
        ClipFile { width: 0, ..d() },
        ClipFile { height: 1, ..d() },
        ClipFile { frames: 0, ..d() },
        ClipFile { frames: u64::MAX, ..d() },
        ClipFile { rate: 0.0, ..d() },
        ClipFile { rate: -24.0, ..d() },
        ClipFile { rate: 1e30, ..d() },
    ] {
        let e = err("e.braw", &c);
        assert!(e.contains("nothing usable"), "{c:?}: {e}");
        pool.end_all();
        // (The same path: what was wrong with it is not remembered against the next.)
        pool.set_limits(Limits { pause: Duration::ZERO, start: Duration::from_secs(3), ..Limits::default() });
    }
    // A file that is no clip, and none.
    std::fs::write(f.0.join("f.braw"), b"\0\0\0\x08wide").unwrap();
    let clip = splice_raw::bridge::Clip { bridge: bridge.clone(), path: f.0.join("f.braw"), identity: 1 };
    assert!(pool.info(&clip, &never()).unwrap_err().to_string().contains("cannot open this clip"));
    let clip = splice_raw::bridge::Clip { bridge, path: f.0.join("gone.braw"), identity: 1 };
    assert!(pool.info(&clip, &never()).unwrap_err().to_string().contains("cannot open this clip"));
}

/// Every picture is developed once, however many clips play and however large they are: no more is
/// asked for than is kept.
#[test]
fn a_picture_is_developed_once() {
    let f = Folder::alone("once");
    let bridge = f.bridge(Release::Six);
    for (width, height, scale, clips, frames) in [
        (1920, 1080, 1, 1, 48),
        (3840, 2160, 1, 1, 24),
        (6144, 3456, 1, 1, 8),
        (6144, 3456, 2, 1, 24),
        (3840, 2160, 1, 3, 24),
        (6144, 3456, 2, 4, 24),
        (6144, 3456, 2, 9, 12),
        (3840, 2160, 2, 9, 24),
    ] {
        let c = ClipFile { width, height, frames, slow_ms: 2, shuffle: true, ..ClipFile::default() };
        let clips: Vec<_> = (0..clips).map(|i| f.clip(&bridge, &format!("{width} {scale} {i}.braw"), &c)).collect();
        // (However slow this machine is: none is at rest.)
        let pool = Pool::new(Limits { rest: Duration::from_secs(60), ..Limits::default() });
        for n in 0..frames {
            let ahead: Vec<u64> = (n + 1..frames).take(8).collect();
            for c in &clips {
                assert_eq!(number(&pool.frame(c, &shot(n, scale), &ahead, false, &never()).unwrap()), Some(n));
            }
            // (Shown slowly: what was asked for has come. What the first clip has for itself until the
            // others play is let go.)
            std::thread::sleep(Duration::from_millis(10));
        }
        let shown = frames * clips.len() as u64;
        let each = pool.asked() as f64 / shown as f64;
        println!("{} x {width} at 1/{scale}: {each:.2} developed for each shown", clips.len());
        assert!(each <= 1.2, "{} x {width} at 1/{scale}: {each:.2} developed for each shown", clips.len());
    }
}

/// Shown slower than a clip comes to rest (a slow machine, an export with much to do for each
/// picture), what was made ready for the next pictures is still there for them.
#[test]
fn pictures_shown_slowly_are_developed_once_too() {
    let f = Folder::alone("slowly");
    let rest = Duration::from_millis(100);
    let pool = Pool::new(Limits { rest, ..Limits::default() });
    let clip = f.clip(&f.bridge(Release::Six), "a.braw", &ClipFile { frames: 20, ..ClipFile::default() });
    for n in 0..20 {
        let ahead: Vec<u64> = (n + 1..20).take(8).collect();
        assert_eq!(number(&pool.frame(&clip, &shot(n, 1), &ahead, false, &never()).unwrap()), Some(n));
        std::thread::sleep(rest * 3);
    }
    // (The first rest is a rest: nobody can know yet.)
    assert!(pool.asked() <= 20 + 2 * 8, "{} developed for 20", pool.asked());
    soon("then they are let go", || pool.held() == 0);
}

/// The share of a clip that stopped goes back to those that play, and what was asked for and shown
/// is held no longer than anything else.
#[test]
fn a_clip_has_the_memory_of_those_at_rest() {
    let f = Folder::alone("share");
    let bridge = f.bridge(Release::Six);
    // (However slow this machine is: none is at rest before it is said.)
    let pool = Pool::new(Limits { rest: Duration::from_secs(60), ..Limits::default() });
    // 42 MB a picture.
    let c = ClipFile { width: 3072, height: 1728, frames: 60, ..ClipFile::default() };
    let clips: Vec<_> = (0..4).map(|i| f.clip(&bridge, &format!("{i}.braw"), &c)).collect();
    let next = |n: u64| (n + 1..n + 12).collect::<Vec<u64>>();
    let ask = |c: &_, n: u64| {
        assert_eq!(number(&pool.frame(c, &shot(n, 1), &next(n), false, &never()).unwrap()), Some(n));
    };
    let one = 3072 * 1728 * 8;
    let fits = HELD_BYTES / one;
    // It comes to hold so much, and no more than that.
    let holds = |what: &str, bytes: u64| {
        soon(what, || pool.held() == bytes);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(pool.held(), bytes, "{what}");
    };
    // Alone: as many as fit, counted before they have come.
    ask(&clips[0], 0);
    holds("one has room for many", fits * one);
    assert_eq!(pool.asked(), 1 + fits);
    // All that was shown is wanted again afterwards.
    for n in 1..12 {
        ask(&clips[0], n);
    }
    ask(&clips[0], 0);
    holds("it has them again", fits * one);
    // Beside three others each has a quarter, though these pictures were all shown before.
    let share = 4 * (HELD_BYTES / 4 / one);
    assert!(share < fits);
    for n in 1..4 {
        clips.iter().for_each(|c| ask(c, n));
    }
    holds("each has its next ones, and no more", share * one);
    // They stop, and one goes on.
    pool.set_limits(Limits::default());
    soon("the pictures are let go", || pool.held() == 0);
    ask(&clips[0], 20);
    soon("it has room for many again", || pool.held() >= fits * one);
}

/// The memory kept for the next pictures goes too, when nobody plays.
#[test]
fn nothing_is_kept_when_nobody_plays() {
    support::alone_inside("nothing_is_kept_when_nobody_plays", Release::Six, |d| {
        let f = Folder::given(d.join("clips"));
        let clip =
            f.clip(&f.bridge(Release::Six), "a.braw", &ClipFile { width: 3840, height: 2160, ..ClipFile::default() });
        for n in 0..3 {
            Picture::done(pool().frame(&clip, &shot(n, 1), &[], false, &never()).unwrap().rgba);
        }
        assert!(Picture::spare() > 50 << 20);
        soon("it is given back", || Picture::spare() == 0);
        assert_eq!(pool().running().len(), 1, "the clip stays open");
    });
}

/// Closed while clips are being opened, by an import, by a monitor, ahead of the playhead: their
/// processes go at once, and none is started again.
#[test]
fn clips_being_opened_go_too() {
    support::alone_inside("clips_being_opened_go_too", Release::Six, |d| {
        let f = Folder::given(d.join("clips"));
        let bridge = f.bridge(Release::Six);
        let clips: Vec<_> = (0..6)
            .map(|i| f.clip(&bridge, &format!("{i}.braw"), &ClipFile { open: "hang", ..ClipFile::default() }))
            .collect();
        // (A computer that starts six processes slowly is not taken for a library that hangs.)
        let pool = Pool::new(Limits { start: Duration::from_secs(120), ..Limits::default() });
        let of_this_project = pool.until_ended();
        std::thread::scope(|s| {
            let mut waits = Vec::new();
            for (i, c) in clips.iter().enumerate() {
                let pool = &pool;
                let of_this_project = &of_this_project;
                waits.push(s.spawn(move || match i % 2 {
                    0 => pool.info(c, of_this_project).map(|_| ()),
                    _ => pool.frame(c, &shot(1, 1), &[2, 3], false, &never()).map(|_| ()),
                }));
            }
            soon("all are being opened", || pool.running().len() == 6);
            let pids: Vec<u32> = pool.running().iter().map(|r| r.0).collect();
            let t = Instant::now();
            pool.end_all();
            for w in waits {
                assert_eq!(w.join().unwrap(), Err(splice_raw::Error::Cancelled));
            }
            assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
            soon("the processes are gone", || pids.iter().all(|p| !alive(*p)));
        });
        // What was about to be opened for the project that is closed is not opened now.
        pool.prefetch(&clips[0], &shot(0, 1), &[], &of_this_project);
        assert_eq!(pool.info(&clips[1], &of_this_project).unwrap_err(), splice_raw::Error::Cancelled);
        assert_eq!((pool.running(), pool.started()), (vec![], 6));
        // For the next one it is.
        let good = f.clip(&bridge, "good.braw", &ClipFile::default());
        assert!(pool.info(&good, &pool.until_ended()).is_ok());
        // Closed at any moment while the process is being started: none is left (looked for from
        // outside), and nobody waits.
        for round in 0..25u64 {
            std::thread::scope(|s| {
                let waits = [0, 1, 2].map(|i| {
                    let (c, pool, of_this_project) = (&clips[i], &pool, pool.until_ended());
                    s.spawn(move || pool.info(c, &of_this_project).map(|_| ()))
                });
                std::thread::sleep(Duration::from_micros(400 * round));
                pool.end_all();
                // (One that had not begun yet begins after it, for the next project, however late its
                // thread comes to run.)
                soon("nobody waits", || {
                    pool.end_all();
                    waits.iter().all(|w| w.is_finished())
                });
                for w in waits {
                    assert_eq!(w.join().unwrap(), Err(splice_raw::Error::Cancelled));
                }
            });
        }
        #[cfg(target_os = "linux")]
        soon("no process is left", || support::bridges(&f.0).is_empty());
        assert!(pool.running().is_empty());
    });
}

/// A newer library that says nothing to the bridge's question is waited for once, not with every
/// clip; one that answers late, and in the wrong place, gives no picture after that.
#[test]
fn a_newer_librarys_silence_costs_a_second_once() {
    let f = Folder::new("silent");
    let bridge = f.bridge(Release::Mute);
    let pool = Pool::new(Limits::default());
    let open = |n: u32| {
        let c = f.clip(&bridge, &format!("{n}.braw"), &ClipFile::default());
        let t = Instant::now();
        pool.info(&c, &never()).unwrap();
        t.elapsed()
    };
    assert!(open(0) > Duration::from_secs(1));
    let next = (1..6).map(open).min().unwrap();
    assert!(next < Duration::from_millis(900), "{next:?}");
    // (The same for one that answers: nothing is said of it.)
    let late = f.bridge(Release::MovedLate);
    let c = f.clip(&late, "late.braw", &ClipFile::default());
    pool.info(&c, &never()).unwrap();
    std::thread::sleep(Duration::from_millis(1200));
    let e = pool.frame(&c, &shot(3, 1), &[], false, &never()).unwrap_err().to_string();
    assert!(e.contains("is of a version Splice does not know"), "{e}");
}

#[test]
fn processes_are_few_and_end_when_nobody_needs_them() {
    let f = Folder::new("pool");
    let bridge = f.bridge(Release::Six);
    let pool = Pool::new(Limits { processes: 3, idle: Duration::from_secs(3600), ..Limits::default() });
    let clips: Vec<_> = (0..6).map(|i| f.clip(&bridge, &format!("{i}.braw"), &ClipFile::default())).collect();
    let mut seen = std::collections::HashSet::new();
    for round in 0..2 {
        for (i, c) in clips.iter().enumerate() {
            let n = (round * 6 + i) as u64;
            assert_eq!(number(&pool.frame(c, &shot(n, 4), &[n + 1], false, &never()).unwrap()), Some(n));
            let r = pool.running();
            assert!(r.len() <= 3, "{r:?}");
            seen.extend(r.iter().map(|r| r.0));
        }
    }
    // The three used last stay; two clips side by side keep their processes.
    let before: std::collections::HashSet<u32> = pool.running().iter().map(|r| r.0).collect();
    for n in 0..10 {
        for c in &clips[4..] {
            assert_eq!(number(&pool.frame(c, &shot(n, 4), &[n + 1], false, &never()).unwrap()), Some(n));
        }
    }
    assert_eq!(before, pool.running().iter().map(|r| r.0).collect());
    // Several asking at once for more clips than there may be processes: all get their frames.
    std::thread::scope(|s| {
        for (i, c) in clips.iter().enumerate() {
            let pool = &pool;
            s.spawn(move || {
                for n in 0..4 {
                    let n = n * 6 + i as u64;
                    assert_eq!(number(&pool.frame(c, &shot(n, 4), &[], false, &never()).unwrap()), Some(n));
                    assert!(pool.running().len() <= 3);
                }
            });
        }
    });
    seen.extend(pool.running().iter().map(|r| r.0));
    // The file changed: the process that has the old one open goes, whatever room there is.
    let old = pool.running();
    let mut changed = clips.iter().find(|c| old.iter().any(|o| o.1 == c.path)).unwrap().clone();
    let pid = old.iter().find(|o| o.1 == changed.path).unwrap().0;
    ClipFile { iso: 6400, ..ClipFile::default() }.write(&changed.path);
    changed.identity = 2;
    let p = pool.frame(&changed, &shot(1, 4), &[], false, &never()).unwrap();
    assert_eq!(bands(&p)[0], 6400);
    soon("the process with the old file ends", || !alive(pid));
    // Nobody asks for anything: they end by themselves.
    pool.set_limits(Limits { idle: Duration::from_millis(100), ..Limits::default() });
    soon("the idle ones end", || pool.running().is_empty());
    soon("and are gone", || {
        seen.retain(|p| alive(*p));
        seen.is_empty()
    });
    // And one is started again when it is needed.
    assert_eq!(number(&pool.frame(&clips[0], &shot(1, 4), &[], false, &never()).unwrap()), Some(1));
}

/// Splice goes, killed without a chance to tidy: so do its bridges, also one that hangs.
#[test]
fn nothing_is_left_when_splice_is_killed() {
    if std::env::var_os("SPLICE_BRAW_TEST_CHILD").is_some() {
        return child();
    }
    let f = Folder::new("orphans");
    let bridge = f.bridge(Release::Six);
    f.file("a.braw", &ClipFile::default());
    f.file("b.braw", &ClipFile { faults: vec![(1, Fault::Hang)], ..ClipFile::default() });
    let mut splice = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["nothing_is_left_when_splice_is_killed", "--exact", "--nocapture", "--test-threads=1"])
        .env("SPLICE_BRAW_TEST_CHILD", &f.0)
        .env("SPLICE_BRAW_TEST_LIBRARY", &bridge.library)
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let ready = f.0.join("ready");
    soon("the other Splice has two clips open", || ready.is_file());
    let pids: Vec<u32> = std::fs::read_to_string(&ready).unwrap().lines().map(|l| l.parse().unwrap()).collect();
    assert_eq!(pids.len(), 2);
    assert!(pids.iter().all(|p| alive(*p)));
    #[cfg(target_os = "linux")]
    assert!(support::bridges(&f.0).len() >= 2);
    splice.kill().unwrap();
    splice.wait().unwrap();
    soon("both bridges are gone", || pids.iter().all(|p| !alive(*p)));
    #[cfg(target_os = "linux")]
    soon("and nothing of theirs", || support::bridges(&f.0).is_empty());
}

fn child() {
    let folder = std::path::PathBuf::from(std::env::var_os("SPLICE_BRAW_TEST_CHILD").unwrap());
    let library = std::env::var_os("SPLICE_BRAW_TEST_LIBRARY").unwrap().into();
    let bridge = Bridge { program: env!("CARGO_BIN_EXE_splice-braw").into(), library };
    let pool = Pool::new(Limits::default());
    let clip = |n: &str| splice_raw::bridge::Clip { bridge: bridge.clone(), path: folder.join(n), identity: 1 };
    pool.frame(&clip("a.braw"), &shot(0, 1), &[1, 2, 3], false, &never()).unwrap();
    pool.frame(&clip("b.braw"), &shot(0, 1), &[1, 2, 3], false, &never()).unwrap();
    let pids: Vec<String> = pool.running().iter().map(|r| r.0.to_string()).collect();
    std::fs::write(folder.join("part"), pids.join("\n")).unwrap();
    std::fs::rename(folder.join("part"), folder.join("ready")).unwrap();
    std::thread::sleep(Duration::from_secs(600));
}

#[test]
fn the_camera_look_is_log_with_the_fifth_colour_science() {
    let l = camera();
    assert_eq!((l.clip, l.color_space.as_str(), l.gamma.as_str()), (false, "bmd_wide_gamut_gen5", "bmd_film_gen5"));
    // And that is what the library develops, though the clip has an older science, another curve, a
    // squeezed gamut and a table of its own.
    let f = Folder::new("camera look");
    let c = ClipFile::default();
    let clip = f.clip(&f.bridge(Release::Six), "a.braw", &c);
    let p = Pool::new(Limits::default()).frame(&clip, &shot(5, 4), &[], false, &never()).unwrap();
    let want = Seen {
        iso: 400,
        exposure: 0.0,
        kelvin: 4300,
        tint: 10,
        gamut: "Blackmagic Design".into(),
        gamma: "Blackmagic Design Film".into(),
        highlights: 0,
        science: 5,
        afterwards: false,
    };
    assert_eq!((bands(&p), p.unapplied), (splice_braw_standin::bands(&want), vec![]));
}

/// `splice raw check`: right with a library that does as documented, and a problem for every way it
/// does not; never a path, a name or a timecode in it.
#[test]
fn the_check_of_a_clip_finds_what_is_wrong_and_names_nobody() {
    support::inside("the_check_of_a_clip_finds_what_is_wrong_and_names_nobody", Release::Six, |d| {
        let run = |name: &str, c: &ClipFile| {
            let p = d.join(name);
            c.write(&p);
            let mut out = Vec::new();
            let good = splice_raw::bridge::check::run(&p, &mut |l| out.push(l.to_owned()));
            let text = out.join("\n");
            assert!(!text.contains("größe") && !text.contains("Secret") && !text.contains("01:00:00"), "{text}");
            soon("the check leaves no process", || pool().running().is_empty());
            (good, text)
        };
        let good = ClipFile { iso: 12000, kelvin: 9000, ..ClipFile::default() };
        let (ok, text) = run("A001_Secret_Client.braw", &good);
        assert!(ok, "{text}");
        assert!(text.contains("library 6.0.1") && text.contains("640×360") && text.contains("48 frames"), "{text}");
        for (c, says) in [
            (ClipFile { refuses: vec!["tint"], ..good.clone() }, "PROBLEM  tint: the library did not take it"),
            (ClipFile { bends: vec!["gamma"], ..good.clone() }, "PROBLEM  gamma Rec.709"),
            (ClipFile { faults: vec![(47, Fault::Develop)], ..good.clone() }, "PROBLEM  frame 47 at 1/1"),
            (ClipFile { faults: vec![(5, Fault::Crash)], ..good.clone() }, "PROBLEM  frame 5:"),
            (ClipFile { open: "fail", ..good.clone() }, "PROBLEM  the clip does not open"),
        ] {
            let (ok, text) = run("B002_Secret_Client.braw", &c);
            assert!(!ok && text.contains(says), "{says}: {text}");
        }
        // (The camera's own name has this file's in it.)
        assert!(!run("Größe.braw", &good).1.contains("Größe"));
        let (ok, text) = run("Secret.mov", &good);
        assert!(!ok && text.contains("not a .braw"), "{text}");
    });
}

/// What a clip says about itself reaches the import.
#[test]
fn a_probed_clip_has_its_size_rate_length_and_values() {
    support::inside("a_probed_clip_has_its_size_rate_length_and_values", Release::Five, |d| {
        let p = d.join("A001.braw");
        ClipFile { rate: 29.97, ..ClipFile::default() }.write(&p);
        let i = splice_raw::probe::probe(&p, None).unwrap();
        assert_eq!((i.width, i.height, i.frame_count), (Some(640), Some(360), Some(48)));
        assert_eq!((i.rate.as_deref(), i.timecode.as_deref()), (Some("30000/1001"), Some("01:00:00:00")));
        assert_eq!(i.raw_defaults, serde_json::json!({"iso": 400, "kelvin": 4300, "tint": 10, "exposure": 0.0}));
        assert_eq!((i.raw_decoder_available, i.raw_decoder.as_deref()), (true, Some("Blackmagic RAW library 5.1")));
        let r = splice_raw::vendor::resolve("braw");
        assert_eq!((r.available, r.version.as_deref(), r.guidance), (true, Some("5.1"), None));
        // A clip it cannot open comes in all the same, with the reason.
        ClipFile { open: "fail", ..ClipFile::default() }.write(&p);
        let i = splice_raw::probe::probe(&p, None).unwrap();
        assert!(!i.raw_decoder_available && i.raw_decoder_message.unwrap().contains("cannot open this clip"));
    });
}

/// Which decoder is used: a saved path, then the variable, a program or a library; a library that was
/// named and cannot be used is said, not replaced.
#[test]
fn what_the_user_chose_wins() {
    support::inside("what_the_user_chose_wins", Release::Six, |d| {
        use splice_raw::vendor::{resolve, save_decoder_path};
        // The variable names 6.0.1.
        assert_eq!(resolve("braw").version.as_deref(), Some("6.0.1"));
        let five = splice_braw_standin::install(&d.join("five"), Release::Five);
        save_decoder_path("braw", five.to_str().unwrap()).unwrap();
        let r = resolve("braw");
        assert_eq!((r.version.as_deref(), r.active_backend.as_deref()), (Some("5.1"), Some("bridge")));
        assert!(r.configured_path.is_some() && r.sdk_path.unwrap().ends_with(splice_braw_standin::file_name()));
        let two = splice_braw_standin::install(&d.join("two"), Release::Two);
        save_decoder_path("braw", two.to_str().unwrap()).unwrap();
        let r = resolve("braw");
        assert!(!r.available && r.path.is_none(), "the variable's is not taken in its place: {r:?}");
        let g = r.guidance.unwrap();
        assert!(g.contains("before version 3.0") && g.contains("blackmagicdesign.com"), "{g}");
        // One that is no library: the system's words for it end before the advice begins.
        let not = d.join("not").join(splice_braw_standin::file_name());
        std::fs::create_dir_all(not.parent().unwrap()).unwrap();
        std::fs::write(&not, b"not a library").unwrap();
        save_decoder_path("braw", not.to_str().unwrap()).unwrap();
        let g = resolve("braw").guidance.unwrap();
        assert!(g.contains("cannot be loaded") && g.contains(". Install Blackmagic RAW") && !g.contains(".."), "{g}");
        // One that is too new: installing it again would change nothing.
        let new = splice_braw_standin::install(&d.join("new"), Release::Unknown);
        save_decoder_path("braw", new.to_str().unwrap()).unwrap();
        let r = resolve("braw");
        let g = r.guidance.unwrap();
        assert!(!r.available && r.sdk_path.is_some() && !r.chosen_gone);
        assert!(g.ends_with("Look for a newer Splice.") && !g.contains("Install Blackmagic RAW"), "{g}");
        // The chosen one is gone: said, and what is found by itself is used.
        std::fs::remove_dir_all(new.parent().unwrap()).unwrap();
        let r = resolve("braw");
        assert!(r.chosen_gone && r.available && r.configured_path.is_some(), "{r:?}");
        assert_eq!(r.version.as_deref(), Some("6.0.1"));
        // A program that speaks the contract, as before this bridge.
        let program = env!("CARGO_BIN_EXE_splice-braw");
        save_decoder_path("braw", program).unwrap();
        let r = resolve("braw");
        assert_eq!((r.available, r.active_backend.as_deref(), r.version), (true, Some("cli"), None));
        // The library's folder names the library; a folder without it is refused.
        save_decoder_path("braw", five.parent().unwrap().to_str().unwrap()).unwrap();
        let r = resolve("braw");
        assert_eq!((r.version.as_deref(), r.chosen_gone), (Some("5.1"), false), "{r:?}");
        let e = save_decoder_path("braw", d.to_str().unwrap()).unwrap_err().to_string();
        assert!(e.contains(splice_braw_standin::file_name()) && e.contains("not in this folder"), "{e}");
        // Relative names, and a library in the current folder, are not taken.
        assert!(save_decoder_path("braw", splice_braw_standin::file_name()).is_err());
        save_decoder_path("braw", "").unwrap();
        assert_eq!(resolve("braw").version.as_deref(), Some("6.0.1"));
        assert!(!std::fs::read_to_string(d.join("data").join("raw-decoders.json")).unwrap().contains("braw"));
    });
}

/// What the variable names is there and cannot be used: said, and no other is taken in its place.
#[test]
fn what_the_variable_names_is_not_replaced() {
    support::inside("what_the_variable_names_is_not_replaced", Release::Six, |d| {
        use splice_raw::vendor::resolve;
        // SAFETY: this process runs this one test, and no other of its threads reads the environment.
        let set = |p: &std::path::Path| unsafe { std::env::set_var("SPLICE_BRAW_SDK", p) };
        let six = std::path::PathBuf::from(std::env::var_os("SPLICE_BRAW_SDK").unwrap());
        // A program on the PATH that would be found by itself.
        let bin = d.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let cli = bin.join(format!("braw-decode{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(env!("CARGO_BIN_EXE_splice-braw"), &cli).unwrap();
        let path = std::env::var_os("PATH").unwrap_or_default();
        let all = std::iter::once(bin).chain(std::env::split_paths(&path));
        // SAFETY: as above.
        unsafe { std::env::set_var("PATH", std::env::join_paths(all).unwrap()) };
        set(six.parent().unwrap());
        assert_eq!(resolve("braw").version.as_deref(), Some("6.0.1"), "the library's folder");
        let empty = d.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let text = d.join("notes.txt");
        std::fs::write(&text, b"no decoder").unwrap();
        for p in [&empty, &text] {
            set(p);
            let r = resolve("braw");
            assert!(!r.available && r.path.is_none(), "{r:?}");
            let g = r.guidance.unwrap();
            assert!(g.contains("cannot be used") && g.contains(p.to_str().unwrap()), "{g}");
        }
        // Nothing there: what is found by itself.
        set(&d.join("gone"));
        assert_eq!(resolve("braw").active_backend.as_deref(), Some("cli"));
    });
}

/// Of several that work the newest is taken, wherever it lies; one that does not work, or is there
/// twice, changes nothing.
#[test]
fn the_newest_library_found_is_used() {
    support::inside("the_newest_library_found_is_used", Release::Broken, |d| {
        let put = |n: &str, r| splice_braw_standin::install(&d.join(n), r);
        let (two, five, six) = (put("a", Release::Two), put("b", Release::Five), put("c", Release::Six));
        let (unnamed, moved) = (put("d", Release::SixUnnamed), put("e", Release::Moved));
        let gone = d.join("nothing").join(splice_braw_standin::file_name());
        let version = |f: &splice_raw::bridge::Found| f.info.as_ref().map(|i| i.version.clone());
        // (Each is asked alone first: beside one that works, a slow machine's would not be waited for.)
        for one in [&five, &six, &unnamed] {
            assert_eq!(find_in(vec![one.clone()]).library.as_ref(), Some(one));
        }
        for all in [[&two, &five, &six, &gone, &moved], [&moved, &six, &gone, &five, &two]] {
            let f = find_in(all.into_iter().cloned().collect());
            assert_eq!((f.library.as_ref(), version(&f).as_deref()), (Some(&six), Some("6.0.1")));
            assert_eq!((f.bridge.unwrap().library, f.why), (six.clone(), None));
        }
        // No number, but the later interface.
        assert_eq!(find_in(vec![five.clone(), unnamed.clone()]).library, Some(unnamed));
        // None works: the first one's reason.
        let f = find_in(vec![gone.clone(), two.clone(), moved]);
        assert!(f.bridge.is_none() && f.library == Some(two) && f.why.unwrap().contains("before version 3.0"));
        assert_eq!(find_in(vec![gone]), splice_raw::bridge::Found::default());
    });
}

/// One whose loading never ends holds up one that works for a moment, once; alone it is waited for.
#[test]
fn a_library_that_hangs_does_not_hold_up_one_that_works() {
    support::inside("a_library_that_hangs_does_not_hold_up_one_that_works", Release::Hanging, |d| {
        let hangs = std::path::PathBuf::from(std::env::var_os("SPLICE_BRAW_SDK").unwrap());
        let six = splice_braw_standin::install(&d.join("six"), Release::Six);
        for (places, most) in [([&hangs, &six], 10), ([&six, &hangs], 1), ([&hangs, &six], 1)] {
            let t = Instant::now();
            let f = find_in(places.into_iter().cloned().collect());
            assert_eq!((f.library.as_ref(), f.why), (Some(&six), None));
            assert!(t.elapsed() < Duration::from_secs(most), "{:?}", t.elapsed());
        }
    });
}

/// A library lying where Splice, the clip or the program is started is never loaded.
#[test]
fn a_library_beside_the_clip_or_in_the_current_folder_is_not_loaded() {
    support::inside("a_library_beside_the_clip_or_in_the_current_folder_is_not_loaded", Release::Broken, |d| {
        // (Without the variable: only the places of the installers count. This machine has none of
        // them, or a real one, which then is what is found.)
        let planted = splice_braw_standin::install(d, Release::Six);
        let mut c = std::process::Command::new(std::env::current_exe().unwrap());
        c.args(["the_places_looked_in", "--exact", "--nocapture", "--test-threads=1", "--ignored"])
            .current_dir(d)
            .env_remove("SPLICE_BRAW_SDK")
            .env("PATH", d)
            .env("LD_LIBRARY_PATH", d)
            .env("SPLICE_BRAW_PLANTED", &planted);
        assert!(c.status().unwrap().success());
    });
}

/// (Run by the test above, in a folder with a planted library.)
#[test]
#[ignore = "run by another test"]
fn the_places_looked_in() {
    let Some(planted) = std::env::var_os("SPLICE_BRAW_PLANTED") else { return };
    assert!(std::path::Path::new(&planted).is_file());
    let r = splice_raw::vendor::resolve("braw");
    assert_ne!(r.sdk_path.map(std::path::PathBuf::into_os_string), Some(planted));
    // The same version would give it away wherever it was found.
    assert_ne!(r.version.as_deref(), Some("6.0.1"));
}

/// Splice's watcher of a bridge is killed while the library hangs in opening a clip: the bridge, which
/// cannot notice anything then, goes with it.
#[cfg(target_os = "linux")]
#[test]
fn a_hanging_bridge_goes_with_its_watcher() {
    let f = Folder::new("watcher");
    let clip = f.clip(&f.bridge(Release::Six), "a.braw", &ClipFile { open: "hang", ..ClipFile::default() });
    let pool = Pool::new(Limits::default());
    pool.prefetch(&clip, &shot(0, 4), &[], &never());
    soon("the library hangs", || support::bridges(&f.0).len() == 1 && pool.running().len() == 1);
    std::thread::sleep(Duration::from_millis(200));
    kill(pool.running()[0].0);
    soon("nothing is left", || support::bridges(&f.0).is_empty());
}
