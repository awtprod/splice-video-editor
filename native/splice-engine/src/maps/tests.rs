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

fn about(kind: Kind) -> About {
    About::new(kind, "test", 1, "", &file(1))
}

const SECOND: i64 = 1_000_000;

fn span(n: u64) -> Span {
    let at = |n: u64| n as i64 * SECOND / 25;
    Span { from: if n == 0 { i64::MIN } else { at(n) }, to: at(n + 1) }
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
        assert_eq!((other.about(&id), other.frames(&id)), (Some(about(kind)), vec![3, 4, 5]));
        assert_eq!((3..6).map(|n| other.frame(&id, n).unwrap()).collect::<Vec<_>>(), [of(3), of(4), of(5)]);
        assert_eq!(other.frame(&id, 6), None);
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
        assert_eq!(maps.frames(&id), [0, 1, 2, 3, 4, 5]);
        assert_eq!(maps.frame(&id, 4), Some(depth(4)));
    }
    assert_ne!(two.state(&id), state, "what is drawn with it is drawn again");
    // And cancelled it takes back its own only.
    x.forget().unwrap();
    assert_eq!((one.frame(&id, 1), two.frame(&id, 4)), (Some(depth(1)), None));
    assert_eq!(two.frames(&id), [0, 1, 2, 5]);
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
    lies.splice(..HEAD, head(0, span(0), (4096, 4096), &whole[HEAD..ends[0]]));
    assert_eq!(read(&lies), [false; 3]);
    // And one whose description is gone.
    std::fs::write(f.0.join(&id).join(ABOUT), "{").unwrap();
    assert_eq!(read(&whole), [false; 3]);
}

#[test]
fn a_map_belongs_to_a_file_and_to_how_it_was_made() {
    let base = about(Kind::Depth);
    let others = [
        About::new(Kind::Subject, "test", 1, "", &file(1)),
        About::new(Kind::Depth, "other", 1, "", &file(1)),
        About::new(Kind::Depth, "test", 2, "", &file(1)),
        About::new(Kind::Depth, "test", 1, "large", &file(1)),
        About::new(Kind::Depth, "test", 1, "", &file(2)),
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
        w.put(n, if n == 4 { Span { to: i64::MAX, ..s } } else { s }, &depth(n)).unwrap();
    }
    let lacks = |times: &[f64]| maps.lacking(&id, times.iter().map(|t| (time(*t), false)));
    assert_eq!(lacks(&[-1.0, 0.0, 0.03, 0.04, 0.119, 0.16, 100.0]), 0);
    assert_eq!(lacks(&[0.08, 0.12, 0.13, 0.1599]), 3, "frame 3 is not there");
    // Backwards the frame before the time is the one shown.
    assert_eq!(maps.lacking(&id, [(time(0.12), true)].into_iter()), 0);
    assert_eq!(maps.lacking(&id, [(time(0.16), true)].into_iter()), 1);
    assert_eq!(maps.lacking("0123456789abcdef0123456789abcdef", [(time(0.0), false)].into_iter()), usize::MAX);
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
