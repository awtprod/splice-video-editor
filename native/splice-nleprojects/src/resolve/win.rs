//! The two Windows system calls a Resolve save needs and the standard library does not offer:
//! a rename that never replaces (`MoveFileExW` without `MOVEFILE_REPLACE_EXISTING`, what the
//! reference's `os.rename` calls on Windows; `std::fs::rename` asks to replace), and the local
//! time-zone offset at a given time (`SystemTimeToTzSpecificLocalTimeEx` with the system's
//! dynamic time-zone data, the historical rules Windows applies to a file's time). This is the
//! crate's only `unsafe` code.
#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::SYSTEMTIME;
use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
use windows_sys::Win32::System::Time::{
    DYNAMIC_TIME_ZONE_INFORMATION, GetDynamicTimeZoneInformation, SystemTimeToTzSpecificLocalTimeEx,
};

fn wide(p: &OsStr) -> Vec<u16> {
    p.encode_wide().chain(std::iter::once(0)).collect()
}

/// Rename `from` to `to`; fails (ERROR_ALREADY_EXISTS, ERROR_FILE_EXISTS, or for a folder onto a
/// folder ERROR_ACCESS_DENIED) when `to` exists, never replacing it.
pub fn move_no_replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let (a, b) = (wide(from.as_os_str()), wide(to.as_os_str()));
    // SAFETY: both arguments are NUL-terminated UTF-16 strings that outlive the call; flags 0
    // means no replacing, no copying across volumes.
    let ok = unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 0) };
    if ok != 0 { Ok(()) } else { Err(std::io::Error::last_os_error()) }
}

/// Seconds east of UTC of this computer's wall clock at `t` (seconds since 1970), or None when
/// Windows does not know its time zone.
pub fn local_offset(t: i64) -> Option<i64> {
    let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
    // SAFETY: `zone` is a properly sized, writable structure for the call to fill.
    if unsafe { GetDynamicTimeZoneInformation(&mut zone) } == u32::MAX {
        return None;
    }
    offset_in(&zone, t)
}

/// The offset at `t` in the Windows time zone whose key is `key` (`Eastern Standard Time`).
#[cfg(test)]
pub fn zone_offset(key: &str, t: i64) -> Option<i64> {
    for index in 0..1000u32 {
        let mut zone = DYNAMIC_TIME_ZONE_INFORMATION::default();
        // SAFETY: `zone` is a properly sized, writable structure for the call to fill.
        if unsafe { windows_sys::Win32::System::Time::EnumDynamicTimeZoneInformation(index, &mut zone) } != 0 {
            return None;
        }
        let name: Vec<u16> = zone.TimeZoneKeyName.iter().copied().take_while(|c| *c != 0).collect();
        if String::from_utf16_lossy(&name) == key {
            return offset_in(&zone, t);
        }
    }
    None
}

fn offset_in(zone: &DYNAMIC_TIME_ZONE_INFORMATION, t: i64) -> Option<i64> {
    let days = t.div_euclid(86400);
    let (y, m, d) = super::rows::civil_from_days(days);
    if !(1601..=30827).contains(&y) {
        return None;
    }
    let s = t.rem_euclid(86400);
    let utc = SYSTEMTIME {
        wYear: y as u16,
        wMonth: m as u16,
        wDayOfWeek: 0,
        wDay: d as u16,
        wHour: (s / 3600) as u16,
        wMinute: (s / 60 % 60) as u16,
        wSecond: (s % 60) as u16,
        wMilliseconds: 0,
    };
    let mut local = utc;
    // SAFETY: all three pointers are to live, properly sized structures; `local` is written.
    if unsafe { SystemTimeToTzSpecificLocalTimeEx(zone, &utc, &mut local) } == 0 {
        return None;
    }
    let seconds = |st: &SYSTEMTIME| {
        super::rows::days_from_civil(st.wYear as i64, st.wMonth as i64, st.wDay as i64) * 86400
            + st.wHour as i64 * 3600
            + st.wMinute as i64 * 60
            + st.wSecond as i64
    };
    Some(seconds(&local) - seconds(&utc))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_daylight_saving_zone_has_its_winter_and_summer_offsets() {
        let day = |y, m, d| super::super::rows::days_from_civil(y, m, d) * 86400 + 12 * 3600;
        assert_eq!(super::zone_offset("Eastern Standard Time", day(2026, 1, 15)), Some(-5 * 3600));
        assert_eq!(super::zone_offset("Eastern Standard Time", day(2026, 7, 1)), Some(-4 * 3600));
        assert_eq!(super::zone_offset("W. Europe Standard Time", day(2026, 7, 1)), Some(2 * 3600));
        assert!(super::local_offset(day(2026, 7, 1)).is_some());
    }

    #[test]
    fn a_folder_is_never_moved_onto_an_existing_one() {
        let dir = std::env::temp_dir().join(format!("splice-win-{}", super::super::uuid4()));
        let (from, to) = (dir.join("mine"), dir.join("theirs"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("Project.db"), b"mine").unwrap();
        std::fs::create_dir_all(&to).unwrap();
        std::fs::write(to.join("Project.db"), b"theirs").unwrap();
        let error = super::move_no_replace(&from, &to).unwrap_err();
        eprintln!("MoveFileExW onto a project folder: {error} ({:?})", error.raw_os_error());
        assert_eq!(std::fs::read(to.join("Project.db")).unwrap(), b"theirs");
        assert_eq!(std::fs::read(from.join("Project.db")).unwrap(), b"mine");
        std::fs::remove_file(to.join("Project.db")).unwrap();
        let error = super::move_no_replace(&from, &to).unwrap_err();
        eprintln!("MoveFileExW onto an empty folder: {error} ({:?})", error.raw_os_error());
        assert!(std::fs::read_dir(&to).unwrap().next().is_none());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
