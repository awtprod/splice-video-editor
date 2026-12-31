//! Measure a media file on this computer the way Resolve's media-pool rows need it
//! (`resolve/facts.py`), and map its path to the one the Resolve computer sees.
//!
//! The facts are the path as Resolve sees it (after the user's path mapping), the size, the
//! modification time on this computer's wall clock (its time zone, from the system's zone data),
//! the creation time in UTC where the file system keeps one, and `ffprobe -show_format
//! -show_streams`. Nothing is written beside the file.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use serde_json::{Value as Json, json};

use super::mediapool::{Facts, MResult, civil_of, refuse};
use super::rows::civil_from_days;

pub const PROBE_SECONDS: u64 = 25;
pub const MAX_PROBE_OUTPUT: usize = 4 * 1024 * 1024;
pub const MAX_MAPPINGS: usize = 16;
pub const MAX_PATH_RULES: usize = 32;
const DAYS: [&str; 7] = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"];
const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

// --------------------------------------------------------------------------- path mapping

fn drive(path: &str) -> bool {
    let b = path.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/')
}

fn unc(path: &str) -> bool {
    let Some(rest) = path.strip_prefix("\\\\") else { return false };
    match rest.find(['\\', '/']) {
        Some(i) => i > 0,
        None => false,
    }
}

fn absolute(path: &str) -> bool {
    !path.is_empty() && (path.starts_with('/') || drive(path) || unc(path))
}

fn control(s: &str) -> bool {
    s.chars().any(|c| matches!(c as u32, 0..=8 | 0x0b | 0x0c | 0x0e..=0x1f | 0x7f))
}

/// `[(from, to)]` from the request: at most 16 rules, both sides absolute paths, no `.` or `..`
/// in a `from` folder.
pub fn check_mappings(value: Option<&Json>) -> Result<Vec<(String, String)>, String> {
    let list = match value {
        None | Some(Json::Null) => return Ok(Vec::new()),
        Some(Json::String(s)) if s.is_empty() => return Ok(Vec::new()),
        Some(Json::Array(a)) if a.is_empty() => return Ok(Vec::new()),
        Some(Json::Array(a)) => a,
        Some(_) => return Err(format!("Path mapping must be a list of up to {MAX_PATH_RULES} rules")),
    };
    if list.len() > MAX_MAPPINGS {
        return Err(format!("Path mapping must be a list of at most {MAX_MAPPINGS} rules."));
    }
    let mut rules = Vec::new();
    for rule in list {
        let Some(rule) = rule.as_object() else {
            return Err("Each path mapping rule needs a \"from\" and a \"to\" path".into());
        };
        let mut sides = Vec::new();
        for side in ["from", "to"] {
            let text = rule.get(side).and_then(Json::as_str);
            match text {
                Some(t) if !t.trim().is_empty() && t.chars().count() <= 1024 && !control(t) && !t.contains('\0') => {
                    sides.push(t.trim().to_string())
                }
                _ => return Err(format!("Path mapping \"{side}\" must be a path of up to 1024 characters")),
            }
        }
        let (source, target) = (sides[0].clone(), sides[1].clone());
        if !absolute(&source) || !absolute(&target) {
            let short = |s: &str| s.chars().take(60).collect::<String>();
            return Err(format!(
                "Path mapping '{}' -> '{}': both sides must be absolute paths (/Volumes/..., /mnt/..., X:\\... or \
                 \\\\server\\share\\...)",
                short(&source),
                short(&target)
            ));
        }
        rules.push((source, target));
    }
    for rule in list {
        if let Some(side) = rule.get("from").and_then(Json::as_str)
            && side.split(['\\', '/']).any(|p| p == "." || p == "..")
        {
            return Err("A path mapping “from” folder cannot hold “.” or “..”: give the folder itself.".into());
        }
    }
    Ok(rules)
}

fn components(path: &str) -> (&'static str, Vec<String>) {
    if drive(path) {
        let mut parts: Vec<String> = path.split(['\\', '/']).filter(|p| !p.is_empty()).map(str::to_string).collect();
        parts[0] = parts[0].to_uppercase();
        return ("drive", parts);
    }
    if unc(path) {
        return ("unc", path.split(['\\', '/']).filter(|p| !p.is_empty()).map(str::to_string).collect());
    }
    ("posix", path.split('/').filter(|p| !p.is_empty()).map(str::to_string).collect())
}

fn join(style: &str, parts: &[String]) -> String {
    match style {
        "drive" => format!("{}\\{}", parts[0], parts[1..].join("\\")),
        "unc" => format!("\\\\{}", parts.join("\\")),
        _ => format!("/{}", parts.join("/")),
    }
}

/// `(path Resolve sees, index of the rule that applied)`: the rule whose `from` folder is the
/// longest whole-folder prefix wins (on a tie, the earlier rule).
pub fn mapped(path: &str, rules: &[(String, String)]) -> (String, Option<usize>) {
    let (style, parts) = components(path);
    let mut best: Option<(usize, usize, &str)> = None;
    for (index, (source, target)) in rules.iter().enumerate() {
        let (source_style, head) = components(source);
        if source_style != style || head.len() > parts.len() {
            continue;
        }
        let same =
            |a: &String, b: &String| if style != "posix" { a.to_lowercase() == b.to_lowercase() } else { a == b };
        if head.iter().zip(&parts).all(|(a, b)| same(a, b)) && best.is_none_or(|b| head.len() > b.0) {
            best = Some((head.len(), index, target));
        }
    }
    let Some((length, index, target)) = best else { return (path.to_string(), None) };
    let (target_style, mut base) = components(target);
    base.extend(parts[length..].iter().cloned());
    (join(target_style, &base), Some(index))
}

// --------------------------------------------------------------------------- local time

/// The offset (seconds east of UTC) of this computer's wall clock at `t` (seconds since 1970).
pub fn local_offset(t: i64) -> Result<i64, String> {
    let tz = std::env::var("TZ").ok();
    #[cfg(windows)]
    {
        // A POSIX `TZ` rule the user set wins, as it does for the C runtime; otherwise the
        // system's dynamic time-zone data.
        if let Some(rule) = tz.as_deref().map(|v| v.strip_prefix(':').unwrap_or(v)).filter(|v| !v.is_empty())
            && let Some(offset) = posix_offset(rule, t)
        {
            return Ok(offset);
        }
        super::win::local_offset(t).ok_or_else(|| "the time zone of this computer is not known".to_string())
    }
    #[cfg(not(windows))]
    unix_offset(t, tz)
}

#[cfg(not(windows))]
fn unix_offset(t: i64, tz: Option<String>) -> Result<i64, String> {
    let (file, rule) = match tz.as_deref() {
        None => (Some("/etc/localtime".to_string()), None),
        Some("") => return Ok(0),
        Some(v) => {
            let name = v.strip_prefix(':').unwrap_or(v);
            let path = if name.starts_with('/') { name.to_string() } else { format!("/usr/share/zoneinfo/{name}") };
            (Some(path), Some(name.to_string()))
        }
    };
    if let Some(f) = file
        && !f.contains("..")
        && let Ok(data) = std::fs::read(&f)
        && let Some(offset) = tzif_offset(&data, t)
    {
        return Ok(offset);
    }
    if let Some(rule) = rule
        && let Some(offset) = posix_offset(&rule, t)
    {
        return Ok(offset);
    }
    if cfg!(unix) && tz.is_none() && !Path::new("/etc/localtime").exists() {
        return Ok(0);
    }
    Err("the time zone of this computer is not known".into())
}

#[cfg(not(windows))]
fn be32(d: &[u8], i: usize) -> Option<i64> {
    Some(i32::from_be_bytes(d.get(i..i + 4)?.try_into().ok()?) as i64)
}

#[cfg(not(windows))]
fn be64(d: &[u8], i: usize) -> Option<i64> {
    Some(i64::from_be_bytes(d.get(i..i + 8)?.try_into().ok()?))
}

#[cfg(not(windows))]
/// The UTC offset at `t` from a TZif file (RFC 8536), its footer rule past the last transition.
fn tzif_offset(d: &[u8], t: i64) -> Option<i64> {
    if d.get(..4)? != b"TZif" {
        return None;
    }
    let version = *d.get(4)?;
    let counts = |base: usize| -> Option<[usize; 6]> {
        let mut c = [0usize; 6];
        for (k, item) in c.iter_mut().enumerate() {
            *item = be32(d, base + 20 + 4 * k)? as usize;
        }
        Some(c)
    };
    let [isut, isstd, leap, timecnt, typecnt, charcnt] = counts(0)?;
    let v1_len = timecnt * 5 + typecnt * 6 + charcnt + leap * 8 + isstd + isut;
    let (base, size) = if version >= b'2' { (44 + v1_len, 8usize) } else { (0, 4usize) };
    let [isut, isstd, leap, timecnt, typecnt, charcnt] =
        if version >= b'2' { counts(base)? } else { [isut, isstd, leap, timecnt, typecnt, charcnt] };
    let data = base + 44;
    let times: Vec<i64> = (0..timecnt)
        .map(|k| if size == 8 { be64(d, data + 8 * k) } else { be32(d, data + 4 * k) })
        .collect::<Option<_>>()?;
    let idx_at = data + size * timecnt;
    let types_at = idx_at + timecnt;
    let offset_of = |k: usize| be32(d, types_at + 6 * k);
    let end = types_at + typecnt * 6 + charcnt + leap * (size + 4) + isstd + isut;
    let footer = if version >= b'2' {
        let rest = d.get(end..)?;
        let text = std::str::from_utf8(rest).ok()?.trim_start_matches('\n');
        text.split('\n').next().map(str::to_string)
    } else {
        None
    };
    if typecnt == 0 {
        return None;
    }
    if (timecnt == 0 || t < times[0]) && (timecnt > 0 || footer.as_deref().is_none_or(str::is_empty)) {
        return offset_of(0);
    }
    if timecnt > 0 && t < *times.last()? {
        let k = times.iter().rposition(|&x| x <= t)?;
        return offset_of(*d.get(idx_at + k)? as usize);
    }
    if let Some(rule) = footer.filter(|f| !f.is_empty())
        && let Some(o) = posix_offset(&rule, t)
    {
        return Some(o);
    }
    if timecnt > 0 {
        return offset_of(*d.get(idx_at + timecnt - 1)? as usize);
    }
    offset_of(0)
}

struct Cursor<'a> {
    s: &'a [u8],
    i: usize,
}

impl Cursor<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn name(&mut self) -> Option<()> {
        if self.peek()? == b'<' {
            let close = self.s[self.i..].iter().position(|&c| c == b'>')?;
            self.i += close + 1;
            return Some(());
        }
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        (self.i - start >= 3).then_some(())
    }

    /// Past the mark that must be here.
    fn after(&mut self, mark: u8) -> Option<&mut Self> {
        (self.peek()? == mark).then(|| {
            self.i += 1;
            self
        })
    }

    fn number(&mut self) -> Option<i64> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.i += 1;
        }
        // (No hour, day or month is larger: what is worked out from it cannot overflow.)
        std::str::from_utf8(&self.s[start..self.i]).ok()?.parse().ok().filter(|n| *n < 100_000)
    }

    /// `[+-]hh[:mm[:ss]]` in seconds.
    fn offset(&mut self) -> Option<i64> {
        let sign = match self.peek()? {
            b'-' => {
                self.i += 1;
                -1
            }
            b'+' => {
                self.i += 1;
                1
            }
            _ => 1,
        };
        let mut v = self.number()? * 3600;
        for scale in [60, 1] {
            if self.peek() == Some(b':') {
                self.i += 1;
                v += self.number()? * scale;
            }
        }
        Some(sign * v)
    }
}

/// Seconds from the year's start (local standard time) of a POSIX TZ rule date.
fn rule_day(c: &mut Cursor, year: i64) -> Option<i64> {
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let day = match c.peek()? {
        b'M' => {
            c.i += 1;
            let m = c.number()?;
            let w = c.after(b'.')?.number()?;
            let wd = c.after(b'.')?.number()?;
            // A rule that names no real month, week or weekday is no rule at all.
            if !(1..=12).contains(&m) || !(1..=5).contains(&w) || !(0..=6).contains(&wd) {
                return None;
            }
            let first = super::rows::days_from_civil(year, m, 1);
            let first_wd = (first + 4).rem_euclid(7);
            let mut day = 1 + (wd - first_wd).rem_euclid(7) + 7 * (w - 1);
            let mdays = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31][(m - 1) as usize];
            while day > mdays {
                day -= 7;
            }
            super::rows::days_from_civil(year, m, day) - super::rows::days_from_civil(year, 1, 1)
        }
        b'J' => {
            c.i += 1;
            let n = c.number()?;
            n - 1 + if leap && n >= 60 { 1 } else { 0 }
        }
        _ => c.number()?,
    };
    let time = if c.peek() == Some(b'/') {
        c.i += 1;
        c.offset()?
    } else {
        7200
    };
    Some(day * 86400 + time)
}

/// The UTC offset at `t` under a POSIX TZ rule (`EST5EDT,M3.2.0,M11.1.0`).
fn posix_offset(rule: &str, t: i64) -> Option<i64> {
    let mut c = Cursor { s: rule.as_bytes(), i: 0 };
    c.name()?;
    let std_offset = -c.offset()?;
    if c.peek().is_none() {
        return Some(std_offset);
    }
    c.name()?;
    let dst_offset = if matches!(c.peek(), Some(b',') | None) { std_offset + 3600 } else { -c.offset()? };
    if c.peek() != Some(b',') {
        return Some(std_offset);
    }
    c.i += 1;
    let year = civil_from_days((t + std_offset).div_euclid(86400)).0;
    let year_start = super::rows::days_from_civil(year, 1, 1) * 86400;
    let start = rule_day(&mut c, year)?;
    if c.peek() != Some(b',') {
        return None;
    }
    c.i += 1;
    let end = rule_day(&mut c, year)?;
    let start_utc = year_start + start - std_offset;
    let end_utc = year_start + end - dst_offset;
    let in_dst = if start_utc < end_utc { t >= start_utc && t < end_utc } else { !(t >= end_utc && t < start_utc) };
    Some(if in_dst { dst_offset } else { std_offset })
}

fn ctime_text(seconds: i64) -> Result<String, String> {
    let v = civil_of(seconds, local_offset(seconds)?);
    let wd = super::rows::weekday(super::rows::days_from_civil(v.0, v.1, v.2));
    Ok(format!("{} {} {:2} {:02}:{:02}:{:02} {:04}", DAYS[wd], MONTHS[(v.1 - 1) as usize], v.2, v.3, v.4, v.5, v.0))
}

fn utc_text(ns: i128) -> String {
    let secs = ns.div_euclid(1_000_000_000) as i64;
    let v = civil_of(secs, 0);
    let frac = format!(".{:09}", ns.rem_euclid(1_000_000_000));
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{}Z", v.0, v.1, v.2, v.3, v.4, v.5, &frac[..8])
}

// --------------------------------------------------------------------------- measuring

/// `ffprobe -show_format -show_streams` of a file, bounded in time and output.
pub fn probe(local: &Path) -> MResult<Json> {
    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let cannot = || refuse("cannot_derive", format!("FFprobe cannot read {name}"), "measure the file again");
    let mut arg = std::ffi::OsString::from("file:");
    arg.push(local.as_os_str());
    let mut child = Command::new("ffprobe")
        .args(["-v", "error", "-protocol_whitelist", "file", "-show_format", "-show_streams", "-of", "json"])
        .arg(arg)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| refuse("cannot_derive", format!("FFprobe cannot be run ({e})"), "install FFmpeg"))?;
    let mut stdout = child.stdout.take().expect("piped");
    let reader = std::thread::spawn(move || {
        let mut out = Vec::new();
        let _ = (&mut stdout).take(MAX_PROBE_OUTPUT as u64 + 1).read_to_end(&mut out);
        out
    });
    let deadline = Instant::now() + Duration::from_secs(PROBE_SECONDS);
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break Some(s),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(20)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
        }
    };
    let out = reader.join().unwrap_or_default();
    let Some(status) = status else { return Err(cannot()) };
    if !status.success() || out.len() > MAX_PROBE_OUTPUT {
        return Err(cannot());
    }
    match serde_json::from_slice::<Json>(&out) {
        Ok(v) if v.is_object() => Ok(v),
        _ => Err(cannot()),
    }
}

fn ns_of(t: std::io::Result<SystemTime>) -> Option<i128> {
    let t = t.ok()?;
    match t.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => Some(d.as_nanos() as i128),
        Err(e) => Some(-(e.duration().as_nanos() as i128)),
    }
}

#[cfg(unix)]
fn identity(m: &std::fs::Metadata) -> (u64, Option<i128>, u64) {
    use std::os::unix::fs::MetadataExt;
    (m.len(), Some(m.mtime() as i128 * 1_000_000_000 + m.mtime_nsec() as i128), m.ino())
}

#[cfg(not(unix))]
fn identity(m: &std::fs::Metadata) -> (u64, Option<i128>, u64) {
    (m.len(), ns_of(m.modified()), 0)
}

/// Checked facts of the file at `local`, as Resolve will see it at `resolve_path`.
pub fn measure(local: &Path, resolve_path: &str) -> MResult<Facts> {
    let name = local.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let os = |e: std::io::Error| refuse("bad_facts", super::writer::strerror(&e), "");
    let before = std::fs::metadata(local).map_err(os)?;
    if !before.is_file() {
        return Err(refuse("bad_facts", format!("{name} is not a regular file"), ""));
    }
    let data = probe(local)?;
    let after = std::fs::metadata(local).map_err(os)?;
    if identity(&before) != identity(&after) {
        return Err(refuse("bad_facts", format!("{name} changed while it was measured"), ""));
    }
    let mtime_ns = identity(&after).1.or_else(|| ns_of(after.modified())).unwrap_or(0);
    let mtime_local = ctime_text(mtime_ns.div_euclid(1_000_000_000) as i64).map_err(|e| refuse("bad_facts", e, ""))?;
    let mut raw = json!({
        "path": resolve_path, "size": after.len(), "mtime_local": mtime_local, "mtime_utc": utc_text(mtime_ns),
        "ffprobe": data,
    });
    if let Some(birth) = ns_of(after.created()).filter(|ns| *ns >= 1_000_000_000) {
        raw["ctime_utc"] = Json::from(utc_text(birth));
    }
    Facts::parse(&raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_time_zone_rule_with_no_such_month_week_or_day_is_not_a_rule() {
        let t = 1_780_000_000;
        assert!(posix_offset("EST5EDT,M3.2.0,M11.1.0", t).is_some());
        for rule in [
            "EST5EDT,M0.1.0,M11.1.0",
            "EST5EDT,M13.1.0,M11.1.0",
            "EST5EDT,M3.2.0,M0.1.0",
            "EST5EDT,M3.0.0,M11.1.0",
            "EST5EDT,M3.6.0,M11.1.0",
            "EST5EDT,M3.2.7,M11.1.0",
            "EST5EDT,M99999999999.1.0,M11.1.0",
            "EST5EDT,M",
            "EST5EDT,M3",
            "EST5EDT,M3.",
            "EST5EDT,M3.2",
            "EST5EDT,M3.2.",
            "EST5EDT,M3x2y0,M11x1y0",
            "EST5EDT,M3.2.0,M11",
            "EST5EDT,M3.2.0,J",
            "EST5EDT,M3.2.0/,M11.1.0/",
        ] {
            assert_eq!(posix_offset(rule, t), None, "{rule}");
        }
    }

    #[test]
    fn the_longest_rule_wins_whatever_the_order() {
        let rules =
            check_mappings(Some(&json!([{"from": "/mnt", "to": "E:\\"}, {"from": "/mnt/media", "to": "F:\\Footage"}])))
                .unwrap();
        assert_eq!(mapped("/mnt/media/x.mov", &rules).0, "F:\\Footage\\x.mov");
        let rev: Vec<_> = rules.iter().rev().cloned().collect();
        assert_eq!(mapped("/mnt/media/x.mov", &rev).0, "F:\\Footage\\x.mov");
        assert_eq!(mapped("/mnt/mediax/y.mov", &rules).0, "E:\\mediax\\y.mov");
        assert_eq!(mapped("/srv/z.wav", &rules), ("/srv/z.wav".to_string(), None));
        assert_eq!(mapped("/mnt/media/a/b.mov", &rules), ("F:\\Footage\\a\\b.mov".to_string(), Some(1)));
        let share = check_mappings(Some(&json!([{"from": "/mnt/media", "to": "\\\\nas\\share"}]))).unwrap();
        assert_eq!(mapped("/mnt/media/x.mov", &share).0, "\\\\nas\\share\\x.mov");
        for bad in ["/a/../b", "/a/./b", "E:\\x\\..\\y", "/a/.."] {
            assert!(check_mappings(Some(&json!([{"from": bad, "to": "E:\\"}]))).unwrap_err().contains("“..”"));
        }
        assert!(check_mappings(Some(&json!([{"from": "/mnt", "to": "E:"}]))).is_err());
    }

    #[test]
    fn posix_rules() {
        // 2026-07-01 12:00 UTC is daylight time in New York; 2026-01-15 is not.
        let summer = super::super::rows::days_from_civil(2026, 7, 1) * 86400 + 12 * 3600;
        let winter = super::super::rows::days_from_civil(2026, 1, 15) * 86400 + 12 * 3600;
        assert_eq!(posix_offset("EST5EDT,M3.2.0,M11.1.0", summer), Some(-4 * 3600));
        assert_eq!(posix_offset("EST5EDT,M3.2.0,M11.1.0", winter), Some(-5 * 3600));
        assert_eq!(posix_offset("UTC0", winter), Some(0));
        assert_eq!(posix_offset("<+0530>-5:30", winter), Some(5 * 3600 + 1800));
    }

    #[test]
    fn this_computer_has_a_local_time() {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64;
        let offset = local_offset(now).unwrap();
        assert!(offset.abs() <= 14 * 3600, "{offset}");
        assert!(ctime_text(now).unwrap().len() == 24);
    }
}
