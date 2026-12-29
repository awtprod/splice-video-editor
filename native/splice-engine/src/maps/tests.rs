use super::*;

struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Folder {
        Folder(std::env::temp_dir().join(format!("splice-maps-{}-{name}", unique())))
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn file(n: u8) -> Content {
    Content::named(&format!("{}-1700000000123456789", format!("{n:02x}").repeat(16))).unwrap()
}

fn of(kind: Kind) -> Of<'static> {
    match kind {
        Kind::Depth => Of::Depth,
        Kind::Subject => Of::Subject(&[]),
    }
}

fn about(kind: Kind) -> About {
    About::new(of(kind), "test", kind.version(), &file(1))
}

fn span(n: u64) -> Span {
    let at = |n: u64| time(n as f64 / 25.0);
    Span { from: if n == 0 { Time::MIN } else { at(n) }, to: at(n + 1) }
}

fn depth(n: u64) -> Map {
    let data = (0..70u32 * 40).map(|i| (i * 13 + 500 * (n as u32 + i / 70)) as u16).collect();
    Map { width: 70, height: 40, data: Data::Depth(data) }
}

fn subject(n: u64) -> Map {
    let data = (0..70u32 * 40).map(|i| if i % 70 > 10 + n as u32 { 255 } else { (i % 7) as u8 }).collect();
    Map { width: 70, height: 40, data: Data::Subject(data) }
}

fn time(seconds: f64) -> Time {
    Time::from_secs_f64(seconds).unwrap()
}

#[test]
fn what_is_put_there_is_read_again_by_another_program() {
    for (kind, of) in [(Kind::Depth, depth as fn(u64) -> Map), (Kind::Subject, subject)] {
        let f = Folder::new("round");
        let maps = Maps::new(&f.0);
        let id = about(kind).id();
        assert!(maps.about(&id).is_none() && maps.frame(&id, 3).is_none() && maps.state(&id).is_none());
        let mut w = maps.write(&about(kind)).unwrap();
        for n in 3..6 {
            w.put(n, span(n), &of(n)).unwrap();
            // It is there at once, also for who has asked before.
            assert_eq!(maps.frame(&id, n), Some(of(n)), "{n}");
        }
        assert_eq!((w.id(), w.written()), (id.as_str(), 3));
        drop(w);
        let other = Maps::new(&f.0);
        assert_eq!((other.about(&id), other.frames(&id, ..)), (Some(about(kind)), vec![3, 4, 5]));
        assert_eq!((3..6).map(|n| other.frame(&id, n).unwrap()).collect::<Vec<_>>(), [of(3), of(4), of(5)]);
        assert_eq!(other.frame(&id, 6), None);
    }
}

/// What was not found stands with the frame, whatever its number; the newest one of a frame counts.
#[test]
fn what_was_not_found_is_in_the_frame_s_record() {
    let f = Folder::new("lost");
    let maps = Maps::new(&f.0);
    let (id, far) = (about(Kind::Subject).id(), 100_000_000_000);
    let mut w = maps.write(&about(Kind::Subject)).unwrap();
    for (n, lost) in [(1, 0), (2, 0b1000_0001), (far, 4)] {
        w.put_found(n, span(n.min(9)), &subject(3), lost).unwrap();
    }
    let read = |maps: &Maps| (maps.frames(&id, ..), maps.lost(&id));
    let there = (vec![1, 2, far], [(2, 0b1000_0001), (far, 4)].into());
    assert_eq!((read(&maps), read(&Maps::new(&f.0))), (there.clone(), there));
    w.put(2, span(2), &subject(3)).unwrap();
    assert_eq!(maps.lost(&id), [(far, 4)].into());
    assert_eq!(maps.lost_at(&id, [(7, (time(1.5 / 25.0), false)), (8, (time(2.5 / 25.0), false))].into_iter()), []);
}

/// What is kept for the next run is not there once it is damaged: neither for the run that has it, nor for
/// the next.
#[test]
fn what_is_kept_beside_and_is_damaged_is_not_there() {
    use splice_models::subject::shelf::{Kept, Shelf as _};
    let f = Folder::new("beside");
    let maps = Maps::new(&f.0);
    let id = about(Kind::Subject).id();
    maps.write(&about(Kind::Subject)).unwrap();
    let part = |frame| Kept::Part { object: 1, frame };
    let way = Kept::Way { object: 1, back: true, frame: 5 };
    let mut b = maps.beside(&id, &|_| false);
    let bytes: Vec<u8> = (0..200).map(|n| (n % 7) as u8).collect();
    for what in [part(3), part(4), way] {
        b.put(what, &bytes).unwrap();
        assert_eq!(b.get(what).as_ref(), Some(&bytes));
    }
    for path in files(&f.0.join(&id)).map(|f| f.path()).filter(|p| p.extension().is_some_and(|e| e == KEPT)) {
        let (was, mut missed) = (std::fs::read(&path).unwrap(), 0);
        // (Every byte: the head of a part as well, or it would be taken for another frame's.)
        for n in 0..was.len() {
            let mut now = was.clone();
            now[n] ^= 1;
            std::fs::write(&path, now).unwrap();
            let mut next = maps.beside(&id, &|_| false);
            let there = [part(3), part(4), way].map(|w| next.has(w).then(|| next.get(w)));
            assert!(there.contains(&None), "byte {n} of {}", path.display());
            assert!(there.iter().flatten().all(|b| b.as_ref() == Some(&bytes)));
            let now = [part(3), part(4), way].map(|w| b.get(w));
            assert!(now.iter().flatten().all(|b| *b == bytes), "byte {n} of {}, while it goes on", path.display());
            missed += usize::from(now.contains(&None));
        }
        // (The run knows itself where its parts are: their heads it does not read again.)
        assert!(missed + 2 * 17 >= was.len(), "{missed} of {}", was.len());
        std::fs::write(path, was).unwrap();
    }
}

#[test]
fn an_analysis_that_was_stopped_goes_on_where_it_was() {
    let f = Folder::new("on");
    let (one, two) = (Maps::new(&f.0), Maps::new(&f.0));
    let id = about(Kind::Depth).id();
    let mut w = one.write(&about(Kind::Depth)).unwrap();
    (0..3).for_each(|n| w.put(n, span(n), &depth(n)).unwrap());
    let state = two.state(&id);
    // Another window works on it at the same time.
    let mut x = two.write(&about(Kind::Depth)).unwrap();
    (3..5).for_each(|n| x.put(n, span(n), &depth(n)).unwrap());
    w.put(5, span(5), &depth(5)).unwrap();
    for maps in [&one, &two] {
        assert_eq!(maps.frames(&id, ..), [0, 1, 2, 3, 4, 5]);
        assert_eq!(maps.frame(&id, 4), Some(depth(4)));
    }
    assert_ne!(two.state(&id), state, "what is drawn with it is drawn again");
    // And cancelled it takes back its own only.
    x.forget().unwrap();
    assert_eq!((one.frame(&id, 1), two.frame(&id, 4)), (Some(depth(1)), None));
    assert_eq!(two.frames(&id, ..), [0, 1, 2, 5]);
    w.forget().unwrap();
    assert_eq!(two.kept(), Kept::default());
}

#[test]
fn a_cut_off_or_damaged_frame_is_not_there() {
    let f = Folder::new("torn");
    let id = about(Kind::Subject).id();
    let mut w = Maps::new(&f.0).write(&about(Kind::Subject)).unwrap();
    let mut ends = Vec::new();
    for n in 0..3 {
        w.put(n, span(n), &subject(n)).unwrap();
        ends.push(std::fs::metadata(&w.path).unwrap().len() as usize);
    }
    let whole = std::fs::read(&w.path).unwrap();
    let read = |bytes: &[u8]| {
        std::fs::write(&w.path, bytes).unwrap();
        let maps = Maps::new(&f.0);
        (0..3).map(|n| maps.frame(&id, n).map(|m| assert_eq!(m, subject(n))).is_some()).collect::<Vec<_>>()
    };
    assert_eq!(read(&whole), [true; 3]);
    for cut in [ends[1] + 1, ends[1] + HEAD - 1, ends[1] + HEAD, ends[2] - 1] {
        assert_eq!(read(&whole[..cut]), [true, true, false], "cut at {cut}");
    }
    // A damaged picture is that frame's only; behind a damaged head nothing is known.
    for (at, left) in [(ends[1] - 1, [true, false, true]), (ends[0] + 30, [true, false, false]), (0, [false; 3])] {
        let mut bad = whole.clone();
        bad[at] ^= 0x41;
        assert_eq!(read(&bad), left, "damaged at {at}");
    }
    // A picture that says it is larger than it is.
    let mut lies = whole[..ends[0]].to_vec();
    lies.splice(..HEAD, head(0, span(0), (4096, 4096), &whole[HEAD..ends[0]], 0));
    assert_eq!(read(&lies), [false; 3]);
    // And one whose description is gone.
    std::fs::write(f.0.join(&id).join(ABOUT), "{").unwrap();
    assert_eq!(read(&whole), [false; 3]);
}

fn click(x: f64) -> model::Click {
    model::Click { time: 40_000, x, y: 20.0, keep: true, object: 0, ..Default::default() }
}

/// Whatever a click says makes another map, and a mask says it: nobody has to remember to ask.
#[test]
fn a_map_is_for_the_clicks_it_was_made_from() {
    let mask = |shape: &str, clicks: &[model::Click]| Mask {
        shape: shape.into(),
        clicks: (!clicks.is_empty()).then(|| clicks.to_vec()),
        ..Default::default()
    };
    let one = mask(model::SUBJECT, &[click(50.0)]);
    let about = About::new(Of::asked(&one).unwrap(), "test", Kind::Subject.version(), &file(1));
    assert!(about.is_for(Of::asked(&one).unwrap()));
    let c = click(50.0);
    let others = [
        vec![],
        vec![click(50.001)],
        vec![model::Click { y: 21.0, ..c.clone() }],
        vec![model::Click { time: 40_001, ..c.clone() }],
        vec![model::Click { keep: false, ..c.clone() }],
        vec![model::Click { object: 1, ..c.clone() }],
        vec![c.clone(), model::Click { object: 1, ..click(70.0) }],
    ];
    for other in others {
        assert!(!about.is_for(Of::Subject(&other)), "{other:?}");
        assert_ne!(About::new(Of::Subject(&other), "test", Kind::Subject.version(), &file(1)).id(), about.id());
    }
    assert!(!about.is_for(Of::Depth) && Of::asked(&mask("ellipse", &[])).is_none());
}

#[test]
fn a_map_belongs_to_a_file_and_to_how_it_was_made() {
    let base = about(Kind::Depth);
    let others = [
        About::new(of(Kind::Subject), "test", 1, &file(1)),
        About::new(Of::Depth, "other", 1, &file(1)),
        About::new(Of::Depth, "test", 2, &file(1)),
        About::new(Of::Subject(&[click(1.0)]), "test", 1, &file(1)),
        About::new(Of::Depth, "test", 1, &file(2)),
    ];
    assert!(others.iter().all(|o| o.id() != base.id()));
    assert!(valid(&base.id()) && !valid("../../../../../../../etc/passwd0000") && !valid(""));
    assert!(base.is_of(&file(1)) && !base.is_of(&file(2)));
    // A copy on a stick that keeps whole seconds is the same file.
    let copy = Content::named(&format!("{}-1700000000000000000", "01".repeat(16))).unwrap();
    assert!(base.is_of(&copy));
    // Put in another's folder it is not believed.
    let f = Folder::new("moved");
    let maps = Maps::new(&f.0);
    maps.write(&base).unwrap().put(0, span(0), &depth(0)).unwrap();
    std::fs::rename(f.0.join(base.id()), f.0.join(others[4].id())).unwrap();
    assert!(Maps::new(&f.0).frame(&others[4].id(), 0).is_none());
}

#[test]
fn what_a_clip_lacks_is_known_by_the_times_it_shows() {
    let f = Folder::new("times");
    let maps = Maps::new(&f.0);
    let id = about(Kind::Depth).id();
    let mut w = maps.write(&about(Kind::Depth)).unwrap();
    for n in [0, 1, 2, 4] {
        let s = span(n);
        w.put(n, if n == 4 { Span { to: Time::MAX, ..s } } else { s }, &depth(n)).unwrap();
    }
    let lacks = |times: &[f64]| maps.lacking(&id, times.iter().map(|t| (time(*t), false)));
    assert_eq!(lacks(&[-1.0, 0.0, 0.03, 0.04, 0.119, 0.16, 100.0]), 0);
    assert_eq!(lacks(&[0.08, 0.12, 0.13, 0.1599]), 3, "frame 3 is not there");
    // Backwards the frame before the time is the one shown.
    assert_eq!(maps.lacking(&id, [(time(0.12), true)].into_iter()), 0);
    assert_eq!(maps.lacking(&id, [(time(0.16), true)].into_iter()), 1);
    assert_eq!(maps.lacking("0123456789abcdef0123456789abcdef", [(time(0.0), false)].into_iter()), 1);
    assert_eq!((maps.at(&id, (time(0.05), false)), maps.at(&id, (time(0.12), false))), (Some(1), None));
    assert_eq!(maps.newest(&id).unwrap().0, 4);
}

/// Whatever the file's clock and pace, how long the clip is, and how fast and which way it plays: what
/// the engine shows, what a worker makes for it and what is found to be lacking are the same frames.
#[test]
fn what_is_drawn_made_and_lacking_are_the_same_frames() {
    let mut seed = 0x2545_f491_4f6c_dd1du64;
    let mut lot = |n: usize| {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 20) as usize % n
    };
    let f = Folder::new("lot");
    let maps = Maps::new(&f.0);
    let map = Map { width: 1, height: 1, data: Data::Depth(vec![7]) };
    let base = serde_json::json!({"name": "t", "width": 64, "height": 64, "fps": 24,
        "media": [{"id": "m", "name": "m", "src": "/m.mov", "type": "video", "duration": 4}],
        "clips": [{"id": "c", "type": "video", "mediaId": "m", "track": 1, "start": 0, "duration": 1, "in": 0}]});
    let base = splice_model::migrate::open_any(&base.to_string()).unwrap().project;
    let mut odd = 0;
    for round in 0..400 {
        let rates = [(24000, 1001), (24, 1), (25, 1), (30000, 1001), (30, 1), (50, 1), (60000, 1001), (15, 1)];
        let clocks = [90_000, 90_000, 90_000, 24_000, 30_000, 1_000, 600, 12_800, 15_360, 48_000, 1_000_000, 90_001];
        let (film, sequence, clock) = (rates[lot(8)], rates[lot(8)], clocks[lot(12)]);
        // (The first: what was found by hand.)
        let by_hand = ((24000, 1001), (24000, 1001), 90_000);
        let (film, sequence, clock) = if round < 99 { by_hand } else { (film, sequence, clock) };
        let count = 240;
        let first = [0, 0, 3003, -1200, 7][lot(5)];
        let pts = |n: i64| {
            let exact = i128::from(n) * film.1 as i128 * i128::from(clock);
            // (Up and down as files have it.)
            first + ((exact + film.0 as i128 / 2) / film.0 as i128) as i64
        };
        let mut index = frames::tests::index(clock, (0..count).map(pts).collect());
        if lot(6) == 0 {
            let mut late = 0;
            index.pts.iter_mut().for_each(|p| {
                late += lot(3) as i64 * clock / 100;
                *p += late;
            });
        }
        let start = [Time::ZERO, time(0.0234), Time::from_ticks(1_234_567)][lot(3)];
        let rate = splice_model::FrameRate::new(sequence.0, sequence.1).unwrap();
        let long = if round < 99 { round + 1 } else { 1 + lot(150) as i64 };
        let trim = if round < 99 { 0 } else { lot(40) as i64 };
        let (speed, back) = if round < 99 { (1.0, false) } else { ([1.0, 1.0, 0.5, 1.37, 0.31][lot(5)], lot(3) == 0) };
        let mut p = base.clone();
        p.frame_rate = rate;
        let mut clip = p.clips.make_mut(0);
        (clip.start, clip.source_in, clip.duration) =
            (rate.frames(lot(30) as i64), start + rate.frames(trim), rate.frames(long));
        (clip.speed, clip.reverse) = ((speed != 1.0).then_some(speed), back.then_some(true));
        let from = rate.frame_ceil(clip.start);
        drop(clip);
        let (shows, _) = Shows::of(&p, "c").unwrap();
        // What is drawn, by the plan of each frame.
        let drawn = |t: i64| {
            let plan = plan::plan_frame(&p, t, plan::Strictness::Monitor).unwrap();
            let l = plan.layers().next().expect("a layer");
            let plan::Content::Video { time, pick, .. } = &l.content else { panic!("{:?}", l.content) };
            plan::frame_shown(&index, start, *time, *pick).min(index.len() - 1)
        };
        let drawn: Vec<usize> = (from..from + long).map(drawn).collect();
        // What a worker makes: from the first to the last.
        let all: Vec<usize> = shows.times(None).map(|t| number(&index, start, t)).collect();
        let what = format!("{film:?} on {clock} in {sequence:?}, {long} long from {trim}, speed {speed}, back {back}");
        assert_eq!(all, drawn, "{what}");
        // Nothing but those is asked for, and no other does for one.
        let id = {
            let mut w = maps.write(&About::new(Of::Depth, "lot", round as u32, &file(1))).unwrap();
            let numbers: BTreeSet<usize> = all.iter().copied().collect();
            numbers.iter().for_each(|n| w.put(*n as u64, super::span(&index, start, *n), &map).unwrap());
            w.id().to_string()
        };
        assert_eq!(maps.lacking(&id, shows.times(None)), 0, "{what}");
        for (t, n) in shows.times(None).zip(&all) {
            assert_eq!(maps.at(&id, t), Some(*n as u64), "{what}");
            let c = click_time(t);
            assert_eq!(number(&index, start, (splice_model::track::time_of(c), false)), *n, "{what}: a click at {c}");
        }
        let without = all[lot(all.len())];
        let mut w = maps.write(&About::new(Of::Depth, "less", round as u32, &file(1))).unwrap();
        let others = (0..index.len()).filter(|n| *n != without);
        others.for_each(|n| w.put(n as u64, super::span(&index, start, n), &map).unwrap());
        let times = all.iter().filter(|n| **n == without).count();
        assert_eq!(maps.lacking(w.id(), shows.times(None)), times, "{what}, without {without}");
        // (That the lot has what the rounding to microseconds got wrong.)
        odd += usize::from(shows.times(None).any(|(t, _)| {
            let near = |by: i64| number(&index, start, (t + Time::from_micros_approx(by), false));
            near(0) != near(2)
        }));
    }
    assert!(odd > 20, "{odd} of the clips have a frame that begins just after a time that is asked for");
}

/// A frame whose picture is damaged is not there for anybody, is made again, and the good one is read
/// from then on, in whatever order the files are found.
#[test]
fn a_damaged_frame_is_made_again() {
    for later in [false, true] {
        let f = Folder::new("again");
        let maps = Maps::new(&f.0);
        let about = about(Kind::Depth);
        let id = about.id();
        let mut w = maps.write(&about).unwrap();
        (0..5).for_each(|n| w.put(n, span(n), &depth(n)).unwrap());
        let times = || (0..5).map(|n| (time(n as f64 / 25.0), false));
        assert_eq!((maps.frames(&id, ..).len(), maps.lacking(&id, times())), (5, 0));
        let before = maps.state(&id);
        let bytes = std::fs::read(&w.path).unwrap();
        let at = maps.look(&id, false, |k| k.frames[&2][0].at as usize + HEAD + 30).unwrap();
        let mut bad = bytes.clone();
        bad[at] ^= 0x10;
        std::fs::write(&w.path, &bad).unwrap();
        // (A clock that counts coarsely has not moved.)
        let changed = SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options().append(true).open(&w.path).unwrap().set_modified(changed).unwrap();
        // Whoever comes to know of it first: the drawing, or who asks what there is to do.
        for (who, maps) in [("the one that knew it", maps.clone()), ("another", Maps::new(&f.0))] {
            if later {
                assert!(maps.frame(&id, 2).is_none(), "{who}");
            }
            assert_eq!(maps.frames(&id, ..), [0, 1, 3, 4], "{who}");
            assert_eq!((maps.lacking(&id, times()), maps.at(&id, (time(0.08), false))), (1, None), "{who}");
        }
        assert_ne!(maps.state(&id), before, "a row that shows how it stands looks again");
        let mut again = maps.write(&about).unwrap();
        again.put(2, span(2), &depth(2)).unwrap();
        if later {
            // Its file comes before the damaged one's by its name: by any order one of the two is read last.
            let to = f.0.join(&id).join(format!("0.{FRAMES}"));
            std::fs::rename(&again.path, to).unwrap();
        }
        for maps in [maps.clone(), Maps::new(&f.0)] {
            assert_eq!(maps.frame(&id, 2), Some(depth(2)));
            assert_eq!((maps.frames(&id, ..), maps.lacking(&id, times())), (vec![0, 1, 2, 3, 4], 0));
            assert_eq!(maps.frames(&id, 1..=2), [1, 2]);
        }
    }
}

/// A frame was made twice, and differently: the one made last is given, and when that is damaged the
/// one before it.
#[test]
fn the_newest_good_one_of_a_frame_is_given() {
    let f = Folder::new("twice");
    let maps = Maps::new(&f.0);
    let about = about(Kind::Depth);
    let id = about.id();
    let mut runs = Vec::new();
    for made in [1, 9] {
        let mut w = maps.write(&about).unwrap();
        // (Within one file too: the later one.)
        (made..made + 2).for_each(|k| w.put(0, span(0), &depth(k)).unwrap());
        runs.push(w.path.clone());
    }
    // (By the name, which begins with the time, and not by the order they are found in.)
    let names = ["2.frames", "10.frames"].map(|n| f.0.join(&id).join(n));
    assert!(names[1] < names[0]);
    runs.iter().zip(&names).for_each(|(from, to)| std::fs::rename(from, to).unwrap());
    for maps in [maps, Maps::new(&f.0)] {
        assert_eq!(maps.frame(&id, 0), Some(depth(2)), "the last of the file whose name is the last");
    }
    // The damage is met when it is drawn: then the one before it is there.
    for left in [1, 10, 9] {
        let at = {
            let maps = Maps::new(&f.0);
            assert!(maps.frame(&id, 0).is_some());
            maps.look(&id, false, |k| k.newest(0).cloned()).unwrap().unwrap()
        };
        let path = f.0.join(&id).join(&*at.run);
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[at.at as usize + HEAD + 20] ^= 0x10;
        std::fs::write(&path, bytes).unwrap();
        assert_eq!(Maps::new(&f.0).frame(&id, 0), Some(depth(left)));
    }
}

/// A look through a long map ends when it is told to, and the next one goes on from there.
#[test]
fn a_long_look_is_ended_and_gone_on_with() {
    let f = Folder::new("long");
    let id = about(Kind::Depth).id();
    let mut w = Maps::new(&f.0).write(&about(Kind::Depth)).unwrap();
    let count = 8 * ASK as u64;
    let map = Map { width: 1, height: 1, data: Data::Depth(vec![7]) };
    (0..count).for_each(|n| w.put(n, span(n), &map).unwrap());
    let maps = Maps::new(&f.0);
    let known = || maps.lock().get(&id).map_or(0, |k| k.frames.len());
    let asked = std::cell::Cell::new(0);
    let twice = || asked.replace(asked.get() + 1) < 1;
    let mut before = 0;
    for _ in 0..3 {
        asked.set(0);
        assert_eq!(maps.refresh(&id, &twice), Some(false));
        assert!(known() > before && known() < count as usize, "{} of {count}", known());
        before = known();
    }
    assert_eq!(maps.refresh(&id, &|| true), Some(true));
    assert_eq!(maps.frames(&id, ..), (0..count).collect::<Vec<u64>>());
}

/// Another window deletes what this one works on: it hears of it, and does not say it was done.
#[test]
fn what_was_deleted_meanwhile_is_not_made_in_silence() {
    let f = Folder::new("gone");
    let (one, two) = (Maps::new(&f.0), Maps::new(&f.0));
    let about = about(Kind::Depth);
    let id = about.id();
    let mut w = one.write(&about).unwrap();
    w.put(0, span(0), &depth(0)).unwrap();
    assert_eq!(one.frames(&id, ..), [0]);
    let before = one.state(&id);
    two.delete_all().unwrap();
    assert!(w.put(1, span(1), &depth(1)).unwrap_err().contains("deleted"));
    assert_eq!((w.written(), one.state(&id), one.frame(&id, 0)), (1, None, None));
    // Made again with as many frames it is another one: what was drawn with the first is not shown.
    one.write(&about).unwrap().put(0, span(0), &depth(5)).unwrap();
    assert!(one.state(&id).is_some() && one.state(&id) != before);
    assert_eq!(one.frame(&id, 0), Some(depth(5)));
    w.forget().unwrap();
    assert_eq!(one.frames(&id, ..), [0], "it takes back its own only");

    // Cancelled before it had anything, one does not take away what the other has just begun.
    two.delete_all().unwrap();
    let (a, mut b) = (one.write(&about).unwrap(), two.write(&about).unwrap());
    a.forget().unwrap();
    b.put(0, span(0), &depth(0)).unwrap();
    assert_eq!(one.frames(&id, ..), [0]);
}

/// While one looks through a long map, whoever draws does not wait for it.
#[test]
fn many_look_and_write_at_the_same_time() {
    let f = Folder::new("many");
    let maps = Maps::new(&f.0);
    let about = about(Kind::Subject);
    let id = about.id();
    std::thread::scope(|s| {
        for k in 0..3u64 {
            let (maps, about) = (&maps, &about);
            s.spawn(move || {
                let mut w = maps.write(about).unwrap();
                (0..40).for_each(|n| w.put(3 * n + k, span(3 * n + k), &subject(n)).unwrap());
            });
            let id = &id;
            s.spawn(move || {
                while maps.state(id).is_none() || maps.lacking(id, (0..120).map(|n| (time(n as f64 / 25.0), false))) > 0
                {
                    std::thread::yield_now();
                }
            });
        }
    });
    assert_eq!(maps.frames(&id, ..), (0..120).collect::<Vec<u64>>());
    assert!((0..120).all(|n| maps.frame(&id, n) == Some(subject(n / 3))));
}

#[test]
fn what_is_kept_is_counted_and_deleted_and_nothing_else() {
    let f = Folder::new("kept");
    let maps = Maps::new(&f.0);
    assert_eq!(maps.kept(), Kept::default());
    for k in [Kind::Depth, Kind::Subject] {
        let w = maps.write(&about(k)).unwrap();
        drop(w);
    }
    let mine = f.0.join("notes");
    std::fs::create_dir_all(&mine).unwrap();
    std::fs::write(mine.join("mine.txt"), "x").unwrap();
    let theirs = f.0.join(about(Kind::Depth).id()).join("mine.txt");
    std::fs::write(&theirs, "x").unwrap();
    assert_eq!(maps.kept().maps, 2);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(f.0.join(about(Kind::Subject).id())).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }
    assert!(maps.delete_all().is_err(), "somebody has put a file of their own there");
    assert!(theirs.exists() && mine.join("mine.txt").exists());
    std::fs::remove_file(&theirs).unwrap();
    maps.delete_all().unwrap();
    assert_eq!(maps.kept(), Kept::default());
    assert!(mine.join("mine.txt").exists());
}

#[test]
fn a_wrong_picture_is_not_put_there() {
    let f = Folder::new("wrong");
    let maps = Maps::new(&f.0);
    let mut w = maps.write(&about(Kind::Depth)).unwrap();
    assert!(w.put(0, span(0), &subject(0)).is_err());
    assert!(w.put(0, span(0), &Map { width: 71, ..depth(0) }).is_err());
    assert_eq!(w.written(), 0);
}

fn wait<T>(what: impl Fn() -> Option<T>) -> T {
    for _ in 0..2000 {
        if let Some(t) = what() {
            return t;
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    panic!("it does not end");
}

fn endless(c: &Control) -> Result<Made, String> {
    let mut n = 0;
    loop {
        match c.step(n, 100) {
            Go::On => n += 1,
            Go::Stop => return Ok(Made { id: String::new(), source: [0.0; 2], frames: n, stopped: true }),
            Go::Cancel => return Err(CANCELLED.into()),
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
    }
}

#[test]
fn a_making_is_stopped_cancelled_and_waits_for_an_export() {
    let m = Making::start(endless).unwrap();
    wait(|| (m.progress().0 > 3).then_some(()));
    let export = Exporting::begin();
    wait(|| m.waits().then_some(()));
    let there = m.progress();
    std::thread::sleep(std::time::Duration::from_millis(120));
    assert_eq!(m.progress(), there, "it waits");
    drop(export);
    wait(|| (m.progress().0 > there.0).then_some(()));
    m.stop();
    assert!(wait(|| m.take()).unwrap().stopped);

    let m = Making::start(endless).unwrap();
    let _export = Exporting::begin();
    m.cancel();
    assert_eq!(wait(|| m.take()), Err(CANCELLED.into()));
    let m = Making::start(|_| panic!("on purpose")).unwrap();
    assert!(wait(|| m.take()).unwrap_err().contains("unexpectedly"));
}

/// What was made by a Splice that made it otherwise is out of date: shown, and not exported.
#[test]
fn a_map_of_another_version_is_out_of_date() {
    for kind in [Kind::Depth, Kind::Subject] {
        let folder = Folder::new(&format!("maps-version-{}", kind.name()));
        let maps = Maps::new(&folder.0);
        for (version, want) in [(kind.version(), Ok(())), (kind.version() + 1, Err(State::OutOfDate))] {
            let about = About::new(of(kind), "test", version, &file(1));
            maps.write(&about)
                .unwrap()
                .put(0, span(0), &if kind == Kind::Depth { depth(0) } else { subject(0) })
                .unwrap();
            assert_eq!(whose(&maps, Some(&about.id()), of(kind), Some(&file(1))), want, "{kind:?} {version}");
        }
    }
    let said = |kind| State::OutOfDate.says(kind).unwrap();
    assert!(said(Kind::Depth).contains("before this version of Splice: press Analyze"), "{}", said(Kind::Depth));
}

/// Frames that belong together are there all at once or not at all, and go with the run they are of.
#[test]
fn frames_are_joined_all_at_once() {
    let folder = Folder::new("maps-apart");
    let maps = Maps::new(&folder.0);
    let about = about(Kind::Depth);
    let id = about.id();
    let files = || std::fs::read_dir(folder.0.join(&id)).unwrap().count();
    let mut first = maps.write(&about).unwrap();
    (0..6).for_each(|n| first.put(n, span(n), &depth(n)).unwrap());
    let mut to = maps.write(&about).unwrap();
    to.put(8, span(8), &depth(8)).unwrap();
    let before = files();
    let part = |to: &Writer| {
        let mut part = to.apart().unwrap();
        (4..8).for_each(|n| part.put(n, span(n), &depth(n + 20)).unwrap());
        assert!(part.put(9, span(9), &subject(9)).is_err());
        part
    };
    let left = part(&to);
    assert_eq!(
        (maps.frames(&id, ..), maps.frame(&id, 4)),
        (vec![0, 1, 2, 3, 4, 5, 8], Some(depth(4))),
        "not there yet"
    );
    drop(left);
    assert_eq!(files(), before, "nothing is left of it");
    let all = part(&to);
    let old = [3, 4].map(|n| maps.recorded(&id, n).unwrap().0);
    to.join(all).unwrap();
    // (Without a look into the folder: a run that goes on from what it has fitted needs the new one.)
    assert_eq!(maps.look(&id, false, |k| k.newest(4).map(Place::record)), Some(maps.record(&id, 4)));
    let new = [3, 4].map(|n| maps.recorded(&id, n).unwrap());
    assert!(new[0].0 == old[0] && new[1].0 != old[1], "only what was fitted is another one");
    assert_eq!((maps.record(&id, 4).as_ref(), &new[1].1), (Some(&new[1].0), &depth(24)));
    assert_eq!(maps.frames(&id, ..), (0..9).collect::<Vec<_>>());
    for n in 0..9 {
        assert_eq!(maps.frame(&id, n), Some(depth(if (4..8).contains(&n) { n + 20 } else { n })), "{n}");
    }
    to.forget().unwrap();
    assert_eq!((maps.frames(&id, ..), maps.frame(&id, 4)), ((0..6).collect(), Some(depth(4))));
}

/// Another window of Splice makes a frame again: that is known a second later, though nobody asks for more
/// than which one is read.
#[test]
fn what_another_window_makes_is_found() {
    let folder = Folder::new("maps-another-window");
    let (maps, other) = (Maps::new(&folder.0), Maps::new(&folder.0));
    let about = about(Kind::Depth);
    let id = about.id();
    maps.write(&about).unwrap().put(1, span(1), &depth(1)).unwrap();
    let (old, _) = maps.recorded(&id, 1).unwrap();
    other.write(&about).unwrap().put(1, span(1), &depth(5)).unwrap();
    std::thread::sleep(LOOKED + Duration::from_millis(20));
    assert_ne!(maps.record(&id, 1), Some(old));
    assert_eq!(maps.recorded(&id, 1).unwrap().1, depth(5));
}

#[test]
fn a_map_is_claimed_by_one_and_what_was_half_done_goes() {
    let folder = Folder::new("maps-claim");
    let maps = Maps::new(&folder.0);
    let about = about(Kind::Depth);
    let id = about.id();
    let part = folder.0.join(&id).join("1.frames.part");
    maps.write(&about).unwrap().put(0, span(0), &depth(0)).unwrap();
    std::fs::write(&part, "half").unwrap();
    let other = "1".repeat(32);

    let mine = maps.claim(&id).unwrap();
    assert!(!part.exists() && maps.frame(&id, 0).is_some());
    assert_eq!(Maps::new(&folder.0).claim(&id).err(), Some(Other::Here), "by whatever store");
    assert!(maps.claim(&other).is_ok(), "another map");
    std::fs::write(&part, "half").unwrap();
    drop(mine);

    // As another process holds it.
    let lock = std::fs::File::options().write(true).open(maps.lock_file(&id)).unwrap();
    lock.try_lock().unwrap();
    assert_eq!(maps.claim(&id).err(), Some(Other::Elsewhere));
    assert_eq!(maps.claim(&id).err(), Some(Other::Elsewhere), "and not by this one after that");
    assert!(part.exists(), "it is the other's");
    // (Deleted all the same: whoever works on it finds out.)
    maps.delete(&id).unwrap();
    assert!(maps.lock_file(&id).exists() && !folder.0.join(&id).exists());
    drop(lock);
    assert!(maps.claim(&id).is_ok());

    maps.write(&about).unwrap().put(0, span(0), &depth(0)).unwrap();
    maps.delete_all().unwrap();
    assert!(!maps.lock_file(&id).exists() && maps.kept() == Kept::default());
}

#[test]
fn what_does_not_hang_together_is_known() {
    let folder = Folder::new("maps-rows");
    let maps = Maps::new(&folder.0);
    let about = about(Kind::Depth);
    let id = about.id();
    let mut to = maps.write(&about).unwrap();
    for n in [2, 3, 4, 5, 9, 10] {
        to.put(n, span(n), &depth(n)).unwrap();
    }
    assert_eq!([0, 2, 4, 6, 9].map(|n| maps.row(&id, n)), [0, 4, 2, 0, 2]);
    let shown = |of: &[u64]| of.iter().map(|n| (span(*n).from, false)).collect::<Vec<_>>();
    let others = |of: &[u64]| maps.others(&id, shown(of).into_iter());
    assert!(others(&[3, 4]) && others(&[4, 5, 6]) && others(&[9]));
    assert!(!others(&[3, 9]) && !others(&[7]) && !maps.others(&"0".repeat(32), shown(&[1]).into_iter()));
    (6..9).for_each(|n| to.put(n, span(n), &depth(n)).unwrap());
    assert!(!others(&[3, 4]) && !others(&[9]), "they hang together now");
}
