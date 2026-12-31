//! The Fairlight mixer of a timeline (`FLStudioModelBA`), as Splice's track mixer and master bus.
//!
//! The model is a run of tables. A record is `1, item, columns, one i32 a column`, little-endian; a
//! table's names are the record of item 0xBC. Each table has a first part of its own (fader, mute,
//! pan, solo) earlier in the data. The first table is the tracks, a stereo track two columns. The
//! items, their units and the scales of the dynamics' times and ratios were measured by drpkit
//! (MIT; see NOTICE) against Resolve 19 to 21.
//!
//! Splice has a track's fader before its effects and Resolve after them, so what a threshold is
//! compared with is as much louder or quieter here, and the threshold moves with it. Splice has no
//! fader on the master bus: the bus's is in every track that goes to it.

use std::collections::HashMap;

use serde_json::{Map, Value as Json, json};

use super::blobs::{BResult, BlobError};

/// The largest model read: one of hundreds of tracks is a few megabytes.
pub const MAX_MODEL: usize = 16 * 1024 * 1024;
const NAMES: u32 = 0xbc;
const MAX_COLUMNS: u32 = 4096;
const FADER: u32 = 0x1;
const MUTE: u32 = 0x2;
const PAN: u32 = 0x4;
const PAN_OFF: u32 = 0xd;
const SOLO: u32 = 0x11;
const PRE_GAIN: u32 = 0x19;
const EQ_ON: u32 = 0xdf;
/// Plus the band, 1 to 6.
const BAND_GAIN: u32 = 0xe0;
const BAND_Q: u32 = 0xe8;
const BAND_FREQUENCY: u32 = 0xf0;
const BAND_TYPE: u32 = 0xf8;
const BAND_ON: u32 = 0x100;
const MAKE_UP: u32 = 0x109;
const COMP_ON: u32 = 0x10c;
const COMP_RATIO: u32 = 0x10d;
const COMP_THRESHOLD: u32 = 0x10e;
const COMP_KNEE: u32 = 0x10f;
const COMP_ATTACK: u32 = 0x110;
const COMP_RELEASE: u32 = 0x112;
const GATE_ON: u32 = 0x114;
const GATE_RANGE: u32 = 0x115;
const GATE_THRESHOLD: u32 = 0x116;
const GATE_ATTACK: u32 = 0x118;
const GATE_RELEASE: u32 = 0x11a;
const GATE_RATIO: u32 = 0x253;
const LIMITER_ON: u32 = 0x11d;
const LIMITER_CEILING: u32 = 0x11e;
const LIMITER_RELEASE: u32 = 0x121;
const CONNECTED: u32 = 0x400;
const BUS: u32 = 0x40b;
/// The track a column is of; -1: the second column of the one before.
const STRIP: u32 = 0x458;
/// How steep a high or low pass is, of the first and the last band: 6 dB an octave each step.
const SLOPES: [(u32, u32); 2] = [(1, 0x4be), (6, 0x4c3)];
/// A plug-in that is there and switched off.
const PLUGIN_OFF: u32 = 0x10;

/// 200 %, the most a track's volume is, in dB.
const MOST_GAIN: f64 = 6.020_599_913;
/// The compressor's widest knee, dB (`splice-model`'s limit).
const MOST_KNEE: f64 = 18.061;

/// A dynamics scale: raw values up to 100 are of an older Resolve, those from 5000 a newer one's
/// hundredths, which count whole units between them.
struct Scale {
    old: &'static [(f64, f64)],
    new: &'static [(f64, f64)],
    fine: f64,
}

const RATIO: Scale = Scale {
    old: &[(0.0, 1.2), (10.0, 1.4), (20.0, 1.6), (30.0, 2.0), (50.0, 3.1), (59.0, 4.0), (100.0, 20.0)],
    new: &[
        (0.0, 1.2),
        (50.0, 1.2),
        (100.0, 1.3),
        (200.0, 1.5),
        (300.0, 1.8),
        (400.0, 2.3),
        (500.0, 2.9),
        (600.0, 3.7),
        (700.0, 5.0),
        (800.0, 7.0),
        (900.0, 10.0),
        (1000.0, 16.0),
    ],
    fine: 0.0,
};
const EXPANDER_RATIO: Scale = Scale {
    old: &[(0.0, 1.1), (25.0, 1.6), (55.0, 2.1), (75.0, 2.5), (100.0, 3.0)],
    new: &[(0.0, 1.1), (263.0, 1.5), (600.0, 2.1), (1000.0, 2.9)],
    fine: 0.0,
};
const ATTACK: Scale = Scale {
    old: &[(0.0, 0.7), (10.0, 0.78), (15.0, 1.0), (20.0, 1.4), (25.0, 1.9), (33.0, 3.2), (50.0, 9.4), (100.0, 100.0)],
    new: &[
        (0.0, 0.7),
        (50.0, 4.7),
        (150.0, 4.8),
        (250.0, 5.5),
        (350.0, 6.8),
        (450.0, 9.3),
        (550.0, 14.0),
        (650.0, 22.0),
        (750.0, 34.0),
        (850.0, 52.0),
        (1000.0, 90.0),
    ],
    fine: 1.0,
};
const RELEASE: Scale = Scale {
    old: &[
        (0.0, 50.0),
        (10.0, 66.0),
        (15.0, 78.0),
        (20.0, 93.0),
        (25.0, 116.0),
        (50.0, 408.0),
        (80.0, 1827.0),
        (100.0, 4000.0),
    ],
    new: &[
        (0.0, 50.0),
        (100.0, 63.0),
        (200.0, 84.0),
        (300.0, 125.0),
        (400.0, 201.0),
        (500.0, 335.0),
        (600.0, 560.0),
        (700.0, 949.0),
        (800.0, 1523.0),
        (900.0, 2374.0),
        (1000.0, 3457.0),
    ],
    fine: 1.0,
};

impl Scale {
    /// `None`: a raw value Resolve shows nothing for.
    fn value(&self, raw: i32) -> Option<f64> {
        if (0..=100).contains(&raw) {
            return Some(between(self.old, f64::from(raw)));
        }
        let hundreds = raw.checked_add(5)?.div_euclid(100);
        (raw >= 5000).then(|| between(self.new, f64::from(hundreds)) + f64::from(raw - 100 * hundreds) * self.fine)
    }
}

/// Between a table's points, as a ratio is.
fn between(table: &[(f64, f64)], x: f64) -> f64 {
    let after = table.partition_point(|p| p.0 < x);
    let (Some(b), Some(a)) = (table.get(after), table.get(after.saturating_sub(1))) else {
        return table.last().map_or(0.0, |p| p.1);
    };
    if b.0 <= a.0 { b.1 } else { a.1 * (b.1 / a.1).powf((x - a.0) / (b.0 - a.0)) }
}

/// The mixer in Splice's terms.
#[derive(Debug, Default, PartialEq)]
pub struct Mixer {
    /// A `trackMix` entry for each audio track, empty where the track is as a new one. Its mute is
    /// not here: the track's own flag has it.
    pub tracks: Vec<Map<String, Json>>,
    /// The `masterFx`.
    pub master: Map<String, Json>,
    /// What is not carried, or only nearly: the track it is about (`None`: the whole mixer) and a
    /// sentence that goes on from its name.
    pub notes: Vec<(Option<usize>, String)>,
}

struct Table {
    names: Vec<String>,
    start: usize,
    items: HashMap<u32, Vec<i32>>,
}

impl Table {
    fn get(&self, item: u32, column: usize) -> i32 {
        self.items.get(&item).and_then(|v| v.get(column)).copied().unwrap_or(0)
    }
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    b.get(at..at.checked_add(4)?).map(|b| u32::from_le_bytes(b.try_into().expect("4")))
}

/// The item, the columns and the size of the record at `at`.
fn record(b: &[u8], at: usize) -> Option<(u32, u32, usize)> {
    let (one, item, columns) = (u32_at(b, at)?, u32_at(b, at + 4)?, u32_at(b, at + 8)?);
    let size = 12 + 4 * columns as usize;
    (one == 1 && item <= 0xffff && (1..=MAX_COLUMNS).contains(&columns) && at + size <= b.len())
        .then_some((item, columns, size))
}

fn values(b: &[u8], at: usize, columns: u32) -> Vec<i32> {
    (0..columns as usize).filter_map(|c| u32_at(b, at + 12 + 4 * c)).map(|v| v as i32).collect()
}

/// The names record at `at`, and where it ends.
fn names(b: &[u8], at: usize) -> Option<(Vec<String>, usize)> {
    let columns = u32_at(b, at + 8).filter(|n| (1..=MAX_COLUMNS).contains(n))?;
    let mut p = at + 12;
    let mut out = Vec::new();
    for _ in 0..columns {
        let length = u32_at(b, p).filter(|n| *n <= 1000)? as usize;
        out.push(std::str::from_utf8(b.get(p + 4..p + 4 + length)?).ok()?.to_string());
        p += 4 + length;
    }
    Some((out, p))
}

/// Every table with names, in order.
fn tables(b: &[u8]) -> Vec<Table> {
    let mark = [1u32.to_le_bytes(), NAMES.to_le_bytes()].concat();
    let mut out = Vec::new();
    let mut from = 0;
    // (Records before one table's names may be after another's: each is kept for few of them.)
    let mut left = 4 * b.len();
    // (A model has a few dozen marks at most.)
    for _ in 0..512 {
        let Some(at) = b[from..].windows(8).position(|w| w == mark).map(|p| p + from) else { break };
        from = at + 4;
        let Some((names, end)) = names(b, at) else { continue };
        let columns = names.len() as u32;
        let size = 12 + 4 * names.len();
        let mut start = at;
        while start >= size && record(b, start - size).is_some_and(|r| r.1 == columns) {
            start -= size;
        }
        let mut items = HashMap::new();
        let mut p = start;
        loop {
            if p == at {
                p = end;
            }
            let Some((item, n, size)) = record(b, p).filter(|r| r.0 != NAMES) else { break };
            if n == columns && left >= size {
                left -= size;
                items.entry(item).or_insert_with(|| values(b, p, n));
            }
            p += size;
        }
        from = p.max(from);
        out.push(Table { names, start, items });
        if out.len() == 64 {
            break;
        }
    }
    out
}

/// Adds a table's first part: the last run of ten records or more of its columns before it that
/// begins with the fader (a bus's after `0, 7`).
fn first_part(b: &[u8], table: &mut Table, bus: bool) {
    let mut mark: Vec<u8> = if bus { [0u32.to_le_bytes(), 7u32.to_le_bytes()].concat() } else { vec![] };
    let skip = mark.len();
    mark.extend([1u32, FADER, table.names.len() as u32].iter().flat_map(|v| v.to_le_bytes()));
    let mut end = table.start;
    while let Some(at) = b[..end].windows(mark.len()).rposition(|w| w == mark) {
        let (mut p, mut found) = (at + skip, Vec::new());
        while let Some((item, n, size)) = record(b, p).filter(|r| r.1 as usize == table.names.len()) {
            found.push((item, values(b, p, n)));
            p += size;
        }
        if found.len() >= 10 {
            for (item, v) in found {
                table.items.entry(item).or_insert(v);
            }
            return;
        }
        end = at + mark.len() - 1;
    }
}

/// The plug-ins in use: whether it is a bus's, the column and the name.
fn plugins(b: &[u8]) -> Vec<(bool, usize, String)> {
    let mut out = Vec::new();
    let mut from = 12;
    while let Some(at) = b.get(from..).and_then(|r| r.windows(4).position(|w| w == b"bmd:")).map(|p| p + from) {
        from = at + 4;
        let name: Vec<u8> =
            b[from..].iter().take(64).copied().take_while(|c| c.is_ascii_alphanumeric() || b" -".contains(c)).collect();
        if name.is_empty() || b.get(from + name.len()) != Some(&b':') {
            continue;
        }
        let (kind, column, slot) = (b[at - 12], b[at - 11], b[at - 9]);
        // (Those of a channel's own list, and the strip's built-in ones; the rest are templates.)
        let placed = u32_at(b, at - 4) == Some(2) || (kind == 0 && slot >= 6);
        let on = u32_at(b, at + 272).is_some_and(|state| state & PLUGIN_OFF == 0);
        if placed && on && (kind == 0 || kind == 7) {
            out.push((kind == 7, column as usize, String::from_utf8_lossy(&name).into_owned()));
        }
        if out.len() == 512 {
            break;
        }
    }
    out
}

fn round(v: f64) -> f64 {
    (v * 1e3).round() / 1e3 + 0.0
}

fn tenths(v: i32) -> f64 {
    f64::from(v) / 10.0
}

/// A channel's EQ and dynamics as Splice's effects. `after`: the gain Resolve has after them and
/// Splice before, dB.
fn effects(t: &Table, c: usize, after: f64) -> Map<String, Json> {
    let mut out = Map::new();
    if t.get(EQ_ON, c) != 0 {
        let mut bands = Vec::new();
        for band in 1..=6 {
            if t.get(BAND_ON + band, c) == 0 {
                continue;
            }
            let frequency = f64::from(t.get(BAND_FREQUENCY + band, c)).clamp(20.0, 20000.0);
            let gain = tenths(t.get(BAND_GAIN + band, c)).clamp(-24.0, 24.0);
            let q = round((-0.615 + 0.06567 * f64::from(t.get(BAND_Q + band, c))).clamp(0.3, 10.3));
            let steep = SLOPES.iter().any(|(b, item)| *b == band && t.get(*item, c) >= 2);
            let (kind, gain, q, times) = match t.get(BAND_TYPE + band, c) {
                1 => ("lowshelf", gain, 0.707, 1),
                2 => ("peak", gain, q, 1),
                3 => ("highshelf", gain, 0.707, 1),
                // (A notch is the deepest peak.)
                4 => ("peak", -24.0, q, 1),
                5 => ("lowpass", 0.0, 0.707, 1 + usize::from(steep)),
                6 => ("highpass", 0.0, 0.707, 1 + usize::from(steep)),
                _ => continue,
            };
            if gain == 0.0 && !kind.ends_with("pass") {
                continue;
            }
            for _ in 0..times {
                bands.push(json!({"type": kind, "freq": frequency, "q": q, "gain": round(gain)}));
            }
        }
        if !bands.is_empty() {
            out.insert("eq".into(), json!({"bands": bands}));
        }
    }
    let threshold = |item: u32, least: f64| round((tenths(t.get(item, c)) + after).clamp(least, 0.0));
    let timed = |stage: &mut Map<String, Json>, field: &str, scale: &Scale, item: u32, range: (f64, f64)| {
        if let Some(v) = scale.value(t.get(item, c)) {
            stage.insert(field.into(), Json::from(round(v.clamp(range.0, range.1))));
        }
    };
    if t.get(COMP_ON, c) != 0 {
        let mut comp = Map::new();
        comp.insert("threshold".into(), Json::from(threshold(COMP_THRESHOLD, -60.0)));
        timed(&mut comp, "ratio", &RATIO, COMP_RATIO, (1.0, 20.0));
        timed(&mut comp, "attack", &ATTACK, COMP_ATTACK, (0.01, 2000.0));
        timed(&mut comp, "release", &RELEASE, COMP_RELEASE, (0.01, 9000.0));
        let knee = f64::from(t.get(COMP_KNEE, c).clamp(0, 100)) / 100.0 * MOST_KNEE;
        comp.insert("knee".into(), Json::from(round(knee)));
        comp.insert("makeup".into(), Json::from(round(tenths(t.get(MAKE_UP, c)).clamp(0.0, 36.0))));
        out.insert("comp".into(), Json::Object(comp));
    }
    if t.get(GATE_ON, c) != 0 {
        let mut gate = Map::new();
        gate.insert("threshold".into(), Json::from(threshold(GATE_THRESHOLD, -80.0)));
        gate.insert("range".into(), Json::from(round((-0.6 * f64::from(t.get(GATE_RANGE, c))).clamp(-90.0, 0.0))));
        timed(&mut gate, "ratio", &EXPANDER_RATIO, GATE_RATIO, (1.0, 9000.0));
        timed(&mut gate, "attack", &ATTACK, GATE_ATTACK, (0.01, 9000.0));
        timed(&mut gate, "release", &RELEASE, GATE_RELEASE, (0.01, 9000.0));
        out.insert("gate".into(), Json::Object(gate));
    }
    if t.get(LIMITER_ON, c) != 0 {
        let mut limiter = Map::new();
        limiter.insert("ceiling".into(), Json::from(threshold(LIMITER_CEILING, -24.0)));
        timed(&mut limiter, "release", &RELEASE, LIMITER_RELEASE, (1.0, 2000.0));
        out.insert("limiter".into(), Json::Object(limiter));
    }
    out
}

/// What of these effects Splice does its own way.
fn nearly(fx: &Map<String, Json>) -> Option<String> {
    let names: Vec<&str> = [("comp", "compressor"), ("gate", "expander or gate"), ("limiter", "limiter"), ("eq", "EQ")]
        .into_iter()
        .filter(|(k, _)| fx.contains_key(*k))
        .map(|(_, n)| n)
        .collect();
    (!names.is_empty()).then(|| names.join(", "))
}

/// The first column of each track, in order.
fn strips(t: &Table) -> Option<Vec<usize>> {
    let ids = t.items.get(&STRIP)?;
    let first: Vec<usize> = (0..ids.len()).filter(|c| ids[*c] >= 0).collect();
    let mut known: Vec<i32> = first.iter().map(|c| ids[*c]).collect();
    known.sort_unstable();
    known.dedup();
    (first.first() == Some(&0) && known.len() == first.len() && ids.iter().all(|v| *v >= -1)).then_some(first)
}

/// Reads the mixer of a timeline with `tracks` audio tracks.
pub fn read(b: &[u8], tracks: usize) -> BResult<Mixer> {
    let odd = |m: &str| Err(BlobError(m.into()));
    let mut all = tables(b);
    let Some(at) = all.iter().position(|t| t.items.contains_key(&STRIP) && t.items.contains_key(&EQ_ON)) else {
        return odd("it has no table of tracks");
    };
    let mut channels = all.remove(at);
    let Some(first) = strips(&channels).filter(|s| s.len() == tracks) else {
        return odd("its channels are not the timeline’s tracks");
    };
    first_part(b, &mut channels, false);
    if !channels.items.contains_key(&FADER) {
        return odd("its faders were not found");
    }
    let mut buses = all.into_iter().skip(at).find(|t| t.names[0].starts_with("Bus") && t.items.contains_key(&EQ_ON));
    if let Some(t) = &mut buses {
        first_part(b, t, true);
    }

    let mut out = Mixer::default();
    // A bus's faders on its way out, and whether it is muted.
    let way_out = |mut bus: i32| {
        let (mut gain, mut muted) = (0.0, false);
        for _ in 0..8 {
            let Some(t) = &buses else { break };
            let Some(c) = usize::try_from(bus).ok().filter(|c| *c < t.names.len()) else { break };
            gain += tenths(t.get(PRE_GAIN, c)) + tenths(t.get(FADER, c));
            muted |= t.get(MUTE, c) != 0;
            bus = if t.items.contains_key(&BUS) { t.get(BUS, c) } else { -1 };
        }
        (gain, muted)
    };
    let mut used: Vec<i32> = Vec::new();
    for (track, &c) in first.iter().enumerate() {
        let mut mix = Map::new();
        let mut fx = Map::new();
        let bus = channels.get(BUS, c);
        if !used.contains(&bus) {
            used.push(bus);
        }
        let (bus_gain, bus_muted) = way_out(bus);
        let after = tenths(channels.get(FADER, c)) + bus_gain;
        let gain = tenths(channels.get(PRE_GAIN, c)) + after;
        if gain.abs() >= 0.05 {
            let shown = gain.min(MOST_GAIN);
            mix.insert("gain".into(), Json::from(round(100.0 * 10f64.powf(shown.max(-200.0) / 20.0)).min(200.0)));
            if gain > MOST_GAIN + 0.05 {
                fx.insert("boost".into(), Json::from(round((gain - MOST_GAIN).min(36.0))));
            }
        }
        let next = first.get(track + 1).copied().unwrap_or(channels.names.len());
        if channels.get(PAN_OFF, c) == 0 {
            // (A stereo track's sides are at -100 and 100.)
            let pan = (c..next).map(|c| tenths(channels.get(PAN, c))).sum::<f64>() / (next - c) as f64;
            if pan.abs() >= 0.5 {
                mix.insert("pan".into(), Json::from(round(pan.clamp(-100.0, 100.0))));
            }
        }
        if channels.get(SOLO, c) != 0 {
            mix.insert("solo".into(), Json::Bool(true));
        }
        fx.extend(effects(&channels, c, after));
        if let Some(what) = nearly(&fx) {
            out.notes.push((
                Some(track),
                format!("its Fairlight settings ({what}) open as Splice’s own, which are close, not exact."),
            ));
        }
        if !fx.is_empty() {
            mix.insert("fx".into(), Json::Object(fx));
        }
        if bus_muted {
            out.notes.push((
                Some(track),
                "its Fairlight bus is muted, which Splice does not show: the track is heard.".into(),
            ));
        }
        if channels.items.contains_key(&CONNECTED) && channels.get(CONNECTED, c) == 0 {
            out.notes.push((
                Some(track),
                "it goes to no Fairlight bus and is silent in Resolve. It is heard in Splice.".into(),
            ));
        }
        out.tracks.push(mix);
    }
    if let Some(t) = &buses {
        for (c, name) in t.names.iter().enumerate() {
            let fx = effects(t, c, way_out(c as i32).0 - tenths(t.get(PRE_GAIN, c)));
            if fx.is_empty() {
                continue;
            }
            if used == [c as i32] {
                if let Some(what) = nearly(&fx) {
                    out.notes.push((None, format!("the settings ({what}) of the Fairlight bus {name} open on Splice’s master, close, not exact.")));
                }
                out.master = fx;
                if out.master.remove("gate").is_some() {
                    out.notes
                        .push((None, format!("the expander or gate of the Fairlight bus {name} is not imported.")));
                }
            } else {
                out.notes.push((
                    None,
                    format!("the EQ and dynamics of the Fairlight bus {name} are not imported: Splice has one bus."),
                ));
            }
        }
    }
    let mut named: Vec<(Option<usize>, Vec<String>)> = Vec::new();
    for (bus, column, name) in plugins(b) {
        // (A track's column, or the second one of a stereo track.)
        let track = first.iter().rposition(|c| *c <= column).filter(|_| !bus && column < channels.names.len());
        if !bus && track.is_none() {
            continue;
        }
        match named.iter_mut().find(|(t, _)| *t == track) {
            Some((_, names)) if names.contains(&name) => {}
            Some((_, names)) => names.push(name),
            None => named.push((track, vec![name])),
        }
    }
    for (track, names) in named {
        let (whose, s, are) = (
            if track.is_none() { "a bus’s" } else { "its" },
            if names.len() == 1 { "" } else { "s" },
            if names.len() == 1 { "is" } else { "are" },
        );
        out.notes.push((track, format!("{whose} Fairlight plugin{s} {} {are} not imported.", names.join(", "))));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(item: u32, v: &[i32]) -> Vec<u8> {
        let head = [1, item, v.len() as u32];
        head.iter().flat_map(|n| n.to_le_bytes()).chain(v.iter().flat_map(|n| n.to_le_bytes())).collect()
    }

    /// A table: its first part some way before it, then its records with the names among them.
    fn table(names: &[&str], bus: bool, first: &[(u32, &[i32])], items: &[(u32, &[i32])]) -> Vec<u8> {
        let mut out = if bus { [0u32, 7].iter().flat_map(|n| n.to_le_bytes()).collect() } else { vec![0; 9] };
        let zeros = vec![0; names.len()];
        let mut ids = vec![FADER];
        ids.extend((2..14).chain([SOLO, PRE_GAIN]));
        for id in ids {
            let set = first.iter().find(|(i, _)| *i == id).map_or(&zeros[..], |(_, v)| v);
            out.extend(record(id, set));
        }
        out.extend([0xee; 40]);
        // (An item before the names, of the table too.)
        out.extend(record(0xba, &zeros));
        out.extend([1u32, NAMES, names.len() as u32].iter().flat_map(|n| n.to_le_bytes()));
        for n in names {
            out.extend((n.len() as u32).to_le_bytes());
            out.extend(n.as_bytes());
        }
        out.extend(record(EQ_ON, &zeros));
        // (Records of another width stand among a table's own.)
        out.extend(record(0x700, &[5]));
        for (item, v) in items {
            out.extend(record(*item, v));
        }
        out.extend([0xff; 16]);
        out
    }

    fn plugin(kind: u8, column: u8, name: &str, placed: u32, state: u32) -> Vec<u8> {
        let mut out = vec![kind, column, 0, 0, 0, 0, 0, 0];
        out.extend(placed.to_le_bytes());
        out.extend(format!("bmd:{name}:").as_bytes());
        out.resize(12 + 272, 0);
        out.extend(state.to_le_bytes());
        out
    }

    /// Two tracks, the second stereo, into one bus.
    fn mixer(
        first: &[(u32, &[i32])],
        items: &[(u32, &[i32])],
        bus: &[(u32, &[i32])],
        bus_items: &[(u32, &[i32])],
    ) -> Vec<u8> {
        let mut all = vec![(STRIP, &[1, 2, -1][..]), (CONNECTED, &[1, 1, 1]), (BUS, &[0, 0, 0])];
        all.extend_from_slice(items);
        let mut out = table(&["Audio 1", "Audio 2 L", "Audio 2 R"], false, first, &all);
        let mut all = vec![(BUS, &[-1][..])];
        all.extend_from_slice(bus_items);
        out.extend(table(&["Bus 1"], true, bus, &all));
        out
    }

    /// As it is read, and as the model takes it.
    fn shown(b: &[u8]) -> Mixer {
        let mixer = read(b, 2).unwrap();
        let mut project = json!({"trackMix": {}, "masterFx": mixer.master});
        for (i, t) in mixer.tracks.iter().enumerate() {
            project["trackMix"][format!("-{}", i + 1)] = Json::Object(t.clone());
        }
        let base = json!({"name": "a", "width": 1920, "height": 1080, "fps": 24, "media": [], "clips": []});
        let mut whole = base.as_object().unwrap().clone();
        whole.extend(project.as_object().unwrap().clone());
        let read = splice_model::migrate::import_reference(&Json::Object(whole), Default::default()).unwrap();
        read.valid().unwrap();
        mixer
    }

    #[test]
    fn a_new_mixer_says_nothing() {
        // (A stereo track's sides are panned apart.)
        let m = shown(&mixer(&[(PAN, &[0, -1000, 1000])], &[], &[], &[]));
        assert_eq!(m.tracks, [Map::new(), Map::new()]);
        assert!(m.master.is_empty() && m.notes.is_empty(), "{m:?}");
    }

    #[test]
    fn faders_pans_and_solo() {
        let m = shown(&mixer(
            &[(FADER, &[-60, 100, 100]), (PAN, &[-500, -1000, 1000]), (SOLO, &[0, 1, 1])],
            &[],
            &[(FADER, &[-20])],
            &[],
        ));
        // -6 dB and the bus's -2; 10 dB and -2, of which a track's volume holds 6.
        assert_eq!(Json::Object(m.tracks[0].clone()), json!({"gain": 39.811, "pan": -50.0}));
        assert_eq!(Json::Object(m.tracks[1].clone()), json!({"gain": 200.0, "solo": true, "fx": {"boost": 1.979}}));
        assert!(m.notes.is_empty(), "{:?}", m.notes);
    }

    #[test]
    fn dynamics_and_eq() {
        let m = shown(&mixer(
            &[(FADER, &[-60, 0, 0]), (PAN, &[0, -1000, 1000])],
            &[
                (EQ_ON, &[1, 0, 0]),
                (COMP_ON, &[1, 0, 0]),
                (COMP_THRESHOLD, &[-200, 0, 0]),
                (COMP_RATIO, &[30, 0, 0]),
                (COMP_KNEE, &[50, 0, 0]),
            ],
            &[],
            &[(LIMITER_ON, &[1]), (LIMITER_CEILING, &[-10])],
        ));
        let comp = &m.tracks[0]["fx"]["comp"];
        // (The table's own EQ switch, its first, is off: a record is read once.)
        assert!(m.tracks[0]["fx"].get("eq").is_none());
        // Resolve compares before the fader, Splice after it.
        assert_eq!((comp["threshold"].as_f64(), comp["ratio"].as_f64()), (Some(-26.0), Some(2.0)));
        assert_eq!(m.master["limiter"]["ceiling"], -1.0);
        let said: Vec<&str> = m.notes.iter().map(|n| n.1.as_str()).collect();
        assert_eq!(m.notes[0].0, Some(0));
        assert!(said[0].starts_with("its Fairlight settings (compressor) open as"), "{said:?}");
        assert!(said[1].starts_with("the settings (limiter) of the Fairlight bus Bus 1 open on"), "{said:?}");
    }

    #[test]
    fn plugins_in_use_are_named_once_for_a_track() {
        let mut b = mixer(&[(PAN, &[0, -1000, 1000])], &[], &[], &[]);
        for (kind, column, name, placed, state) in [
            (0, 2, "De-Esser", 2, 0),
            (0, 1, "De-Esser", 2, 0),
            (0, 1, "Voice Isolation", 2, 0),
            (7, 0, "Limiter", 2, 0),
            (0, 0, "Chorus", 2, PLUGIN_OFF),
            (0, 0, "Reverb", 0, 0),
        ] {
            b.extend(plugin(kind, column, name, placed, state));
        }
        let m = shown(&b);
        assert_eq!(
            m.notes,
            [
                (Some(1), "its Fairlight plugins De-Esser, Voice Isolation are not imported.".to_string()),
                (None, "a bus’s Fairlight plugin Limiter is not imported.".to_string()),
            ]
        );
    }

    #[test]
    fn a_track_without_a_way_out_is_named() {
        let m = shown(&mixer(&[(PAN, &[0, -1000, 1000])], &[], &[(MUTE, &[1])], &[]));
        assert_eq!(m.notes.iter().filter(|n| n.1.contains("bus is muted")).count(), 2);
    }

    #[test]
    fn a_mixer_that_is_not_the_timelines_is_refused() {
        let b = mixer(&[], &[], &[], &[]);
        for tracks in [0, 1, 3] {
            assert!(read(&b, tracks).is_err());
        }
        assert!(read(b"", 0).is_err());
    }

    #[test]
    fn damaged_mixers_do_no_harm() {
        let mut b = mixer(&[(FADER, &[-60, 0, 0])], &[(COMP_ON, &[1, 1, 1])], &[], &[(LIMITER_ON, &[1])]);
        b.extend(plugin(0, 1, "De-Esser", 2, 0));
        for end in 0..b.len() {
            let _ = read(&b[..end], 2);
            let mut bent = b.clone();
            bent[end] ^= 0xff;
            if let Ok(m) = read(&bent, 2) {
                assert_eq!(m.tracks.len(), 2);
            }
        }
        // Many tables that begin and never end.
        let hostile: Vec<u8> =
            [1u32, NAMES, MAX_COLUMNS].iter().flat_map(|n| n.to_le_bytes()).cycle().take(4 << 20).collect();
        let began = std::time::Instant::now();
        assert!(read(&hostile, 2).is_err());
        assert!(began.elapsed().as_secs() < 20);
        // Many tables whose records stand before all of them.
        let mut hostile: Vec<u8> = (0..60_000).flat_map(|i| record(0x500 + i % 0x5000, &[1])).collect();
        for _ in 0..64 {
            hostile.extend([1u32, NAMES, 1, 1].iter().flat_map(|n| n.to_le_bytes()));
            hostile.push(b'A');
        }
        let kept: usize = tables(&hostile).iter().map(|t| t.items.len()).sum();
        assert!(kept <= 5 * hostile.len() / 16, "{kept}");
    }

    /// The main bus into another one: the threshold moves with every fader after it.
    #[test]
    fn a_buss_threshold_counts_the_faders_after_it() {
        let mut b = table(&["Audio 1"], false, &[], &[(STRIP, &[1]), (CONNECTED, &[1]), (BUS, &[0])]);
        b.extend(table(
            &["Bus 1", "Bus 2"],
            true,
            &[(FADER, &[-30, -50])],
            &[(BUS, &[1, -1]), (LIMITER_ON, &[1, 0]), (LIMITER_CEILING, &[-10, 0])],
        ));
        let m = read(&b, 1).unwrap();
        assert_eq!(m.master["limiter"]["ceiling"], -9.0);
        assert_eq!(m.tracks[0]["gain"], 39.811);
    }
}
