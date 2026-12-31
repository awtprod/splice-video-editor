//! Vendor decoders as processes (every platform): the contract's output, a cancel that ends the
//! decoder and the child holding its output pipe (a Unix process group, a Windows job object),
//! standard error kept to a bounded tail, a staging folder stopped at its budget while the tool
//! runs, the reference's free-space check before anything runs, and private staging folders.
//! `harness = false`: this binary is also the mock decoder (`support/mock_decoder.rs`).

#[path = "support/mock_decoder.rs"]
mod mock;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use splice_raw::settings::{Debayer, RawFormat, RawSettings};
use splice_raw::vendor::{self, Job, Limits};

fn job(exe: &std::path::Path, input: &std::path::Path, start: u64, count: u64) -> Job {
    Job {
        exe: exe.to_path_buf(),
        source: input.to_path_buf(),
        art_input: None,
        settings: RawSettings::normalize(None, RawFormat::Braw, None).unwrap(),
        quality: Debayer::Full,
        start,
        count,
        width: 64,
        height: 48,
    }
}

fn contract_frames_and_arguments(d: &std::path::Path) {
    let exe = mock::install(d, "plain", "braw-bridge");
    let input = d.join("A001.braw");
    std::fs::write(&input, [7u8; 16]).unwrap();
    let frames =
        vendor::decode(&job(&exe, &input, 5, 3), &d.join("stage"), 24, false, None, &[], &Limits::default()).unwrap();
    assert_eq!(frames.len(), 3);
    assert_eq!(frames[1].rgb[0], 6 * 2048 + 7 * 16);
    let a = &mock::calls(&exe)[0];
    let at = |k: &str| a[a.iter().position(|x| x == k).unwrap() + 1].clone();
    assert_eq!([at("--start-frame"), at("--frames"), at("--pix-fmt"), at("--output")], ["5", "3", "rgb48le", "-"]);
}

/// Cancels a decoder (mock role `role`) once it and its child run, and checks both have exited
/// within 2 s of the cancel returning (each pinned before the cancel, so a reused process id
/// or a zombie being reaped cannot fool the check).
fn cancel_ends_tree(d: &std::path::Path, role: &str) {
    let exe = mock::install(d, role, "braw-bridge");
    let input = d.join("A001.braw");
    std::fs::write(&input, [1u8; 16]).unwrap();
    let cancel: vendor::Cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let folder = exe.parent().unwrap().to_path_buf();
    let watcher = std::thread::spawn(move || {
        let ids = mock::wait_for_pids(&folder, Duration::from_secs(20));
        let watches: Vec<mock::Watch> = ids.into_iter().map(mock::watch).collect();
        std::thread::sleep(Duration::from_millis(200));
        assert!(watches.iter().all(mock::Watch::running), "both running before the cancel");
        flag.store(true, Ordering::Relaxed);
        (Instant::now(), watches)
    });
    let r = vendor::decode(
        &job(&exe, &input, 0, 24),
        &d.join("stage"),
        24,
        false,
        None,
        std::slice::from_ref(&cancel),
        &Limits::default(),
    );
    let (cancelled_at, watches) = watcher.join().unwrap();
    assert!(matches!(r, Err(splice_raw::Error::Cancelled)), "{r:?}");
    assert!(cancelled_at.elapsed() < Duration::from_secs(5), "returned {:?} after the cancel", cancelled_at.elapsed());
    for w in &watches {
        assert!(w.exits_within(Duration::from_secs(2)), "{role}: process {} outlived the cancel", w.pid());
    }
}

fn cancel_ends_the_decoder_and_what_it_started(d: &std::path::Path) {
    cancel_ends_tree(d, "slow");
}

/// A helper that left the decoder's process group is ended too (Linux: followed through
/// /proc; Windows: the job object; other Unix systems: not covered, skipped).
fn cancel_ends_a_descendant_that_left_the_process_group(d: &std::path::Path) {
    if !(cfg!(target_os = "linux") || cfg!(windows)) {
        return;
    }
    cancel_ends_tree(d, "escape");
}

/// A helper the decoder double-forked (a daemon: started in a new session by a middle process
/// that exits at once, so it is no longer the decoder's descendant) is ended too (Linux: it is
/// re-parented to the decoder's supervisor, a child subreaper; Windows: the job object; other
/// Unix systems: not covered, skipped).
fn cancel_ends_a_double_forked_helper(d: &std::path::Path) {
    if !(cfg!(target_os = "linux") || cfg!(windows)) {
        return;
    }
    cancel_ends_tree(d, "daemon");
}

/// The same with a helper that starts with an empty environment: nothing it carries ties it to
/// the decoder, only where it sits in the process tree.
fn cancel_ends_a_double_forked_helper_with_a_clean_environment(d: &std::path::Path) {
    if !(cfg!(target_os = "linux") || cfg!(windows)) {
        return;
    }
    cancel_ends_tree(d, "cleandaemon");
}

/// A helper the decoder double-forked that exits while the decoder runs is reaped at once
/// (Linux: by the supervisor it was re-parented to), not left a zombie until the decoder ends.
fn an_exited_helper_is_reaped_while_the_decoder_runs(d: &std::path::Path) {
    #[cfg(target_os = "linux")]
    {
        let exe = mock::install(d, "brief", "braw-bridge");
        let input = d.join("A001.braw");
        std::fs::write(&input, [1u8; 16]).unwrap();
        let cancel: vendor::Cancel = Arc::new(AtomicBool::new(false));
        let flag = cancel.clone();
        let folder = exe.parent().unwrap().to_path_buf();
        let watcher = std::thread::spawn(move || {
            let ids = mock::wait_for_pids(&folder, Duration::from_secs(20));
            let decoder = mock::watch(ids[0]);
            let stat = std::path::PathBuf::from(format!("/proc/{}/stat", ids[1]));
            // The helper lives 100 ms; reaped, its entry is gone well within a second.
            let until = Instant::now() + Duration::from_secs(1);
            let state = |s: &std::path::Path| {
                std::fs::read_to_string(s).ok().and_then(|t| t.rsplit_once(')').map(|(_, r)| r.trim().to_string()))
            };
            let mut last = state(&stat);
            while last.is_some() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(10));
                last = state(&stat);
            }
            let running = decoder.running();
            flag.store(true, Ordering::Relaxed);
            (last, running)
        });
        let r = vendor::decode(
            &job(&exe, &input, 0, 24),
            &d.join("stage"),
            24,
            false,
            None,
            std::slice::from_ref(&cancel),
            &Limits::default(),
        );
        let (last, running) = watcher.join().unwrap();
        assert!(matches!(r, Err(splice_raw::Error::Cancelled)), "{r:?}");
        assert!(running, "the decoder was still running");
        assert!(last.is_none(), "the exited helper was left as {last:?} while the decoder ran");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = d;
}

/// A process the decoder did not start, given an exact copy of the decoder's environment, is
/// not the decoder's: a cancel ends the decoder and leaves it running.
fn cancel_spares_an_unrelated_process_with_a_copied_environment(d: &std::path::Path) {
    let exe = mock::install(d, "copied", "braw-bridge");
    let input = d.join("A001.braw");
    std::fs::write(&input, [1u8; 16]).unwrap();
    let cancel: vendor::Cancel = Arc::new(AtomicBool::new(false));
    let flag = cancel.clone();
    let folder = exe.parent().unwrap().to_path_buf();
    let me = std::env::current_exe().unwrap();
    let watcher = std::thread::spawn(move || {
        let ids = mock::wait_for_pids(&folder, Duration::from_secs(20));
        let env = std::fs::read_to_string(folder.join("env")).unwrap();
        let mut cmd = std::process::Command::new(me);
        cmd.arg("--hold").env_clear().stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null());
        for line in env.lines() {
            if let Some((k, v)) = line.split_once('=') {
                cmd.env(k, v);
            }
        }
        let bystander = cmd.spawn().unwrap();
        let decoder = mock::watch(ids[0]);
        std::thread::sleep(Duration::from_millis(200));
        flag.store(true, Ordering::Relaxed);
        (decoder, bystander)
    });
    let r = vendor::decode(
        &job(&exe, &input, 0, 24),
        &d.join("stage"),
        24,
        false,
        None,
        std::slice::from_ref(&cancel),
        &Limits::default(),
    );
    let (decoder, mut bystander) = watcher.join().unwrap();
    assert!(matches!(r, Err(splice_raw::Error::Cancelled)), "{r:?}");
    assert!(decoder.exits_within(Duration::from_secs(2)), "the decoder outlived the cancel");
    std::thread::sleep(Duration::from_millis(500));
    let alive = bystander.try_wait().unwrap().is_none();
    let _ = bystander.kill();
    let _ = bystander.wait();
    assert!(alive, "an unrelated process with the decoder's environment was ended by the cancel");
}

/// The review's two reproductions, 50 times each (Linux): a cancel while frames stream (the
/// decoder may die of its closed pipe before the walk) and a cancel while an escaped helper is
/// starting workers (a fork under way when the stop is sent). After each cancel nothing the
/// decoder started may still run within 2 s; survivors are killed and counted.
fn cancel_races_leave_nothing_running(d: &std::path::Path) {
    #[cfg(target_os = "linux")]
    for role in ["stream", "churn"] {
        let mut survivors = Vec::new();
        for i in 0..50u64 {
            let run = d.join(format!("{role}-{i}"));
            let exe = mock::install(&run, &format!("{role}{i}"), "braw-bridge");
            let input = run.join("A001.braw");
            std::fs::write(&input, [1u8; 16]).unwrap();
            let cancel: vendor::Cancel = Arc::new(AtomicBool::new(false));
            let (flag, ready) = (cancel.clone(), exe.parent().unwrap().join("ready"));
            let watcher = std::thread::spawn(move || {
                let until = Instant::now() + Duration::from_secs(20);
                while !ready.is_file() && Instant::now() < until {
                    std::thread::sleep(Duration::from_millis(1));
                }
                // Vary where in the stream or the fork loop the cancel lands.
                std::thread::sleep(Duration::from_millis(1 + (i % 10) * 3));
                flag.store(true, Ordering::Relaxed);
            });
            let mut j = job(&exe, &input, 0, 100_000);
            (j.width, j.height) = (640, 360);
            let r = vendor::decode(
                &j,
                &run.join("stage"),
                24,
                false,
                None,
                std::slice::from_ref(&cancel),
                &Limits::default(),
            );
            watcher.join().unwrap();
            assert!(matches!(r, Err(splice_raw::Error::Cancelled)), "{role} {i}: {r:?}");
            let until = Instant::now() + Duration::from_secs(2);
            let mut left = mock::running_under(&run);
            while !left.is_empty() && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(20));
                left = mock::running_under(&run);
            }
            for pid in &left {
                // SAFETY: a mock this test started (its command line names the run's folder).
                unsafe { libc::kill(*pid, libc::SIGKILL) };
            }
            if !left.is_empty() {
                survivors.push((i, left.len()));
            }
        }
        assert!(survivors.is_empty(), "{role}: runs with processes left after the cancel: {survivors:?}");
    }
    #[cfg(not(target_os = "linux"))]
    let _ = d;
}

fn standard_error_is_a_bounded_tail(d: &std::path::Path) {
    let exe = mock::install(d, "chatty", "braw-bridge");
    let input = d.join("A001.braw");
    std::fs::write(&input, [1u8; 16]).unwrap();
    let e = vendor::decode(&job(&exe, &input, 0, 2), &d.join("stage"), 24, false, None, &[], &Limits::default())
        .unwrap_err()
        .to_string();
    assert!(e.contains("licence expired"), "{e}");
    assert!(e.len() < 1000, "the message carries the tail only ({} bytes)", e.len());
}

fn staging_is_stopped_at_its_budget(d: &std::path::Path) {
    let exe = mock::install(d, "flood", "REDline");
    let input = d.join("A001.R3D");
    std::fs::write(&input, [0u8; 64]).unwrap();
    let stage = d.join("stage-flood");
    let limits = Limits { staging_bytes: Some(24 << 20), free_bytes: None };
    let started = Instant::now();
    let e = vendor::decode(&job(&exe, &input, 0, 4), &stage, 4, false, None, &[], &limits).unwrap_err().to_string();
    assert!(e.contains("into its staging folder") && e.contains("it was stopped"), "{e}");
    assert!(started.elapsed() < Duration::from_secs(30));
    // The private folder is gone, with what the tool wrote.
    assert_eq!(std::fs::read_dir(&stage).unwrap().count(), 0);
}

fn free_space_is_checked_before_the_tool_runs(d: &std::path::Path) {
    let exe = mock::install(d, "tight", "REDline");
    let input = d.join("A001.R3D");
    std::fs::write(&input, [0u8; 64]).unwrap();
    let limits = Limits { staging_bytes: None, free_bytes: Some(1 << 20) };
    let e = vendor::decode(&job(&exe, &input, 0, 4), &d.join("stage"), 24, false, None, &[], &limits)
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("Not enough free disk space for REDline's 16-bit TIFF frames"), "{e}");
    assert!(mock::calls(&exe).is_empty(), "nothing was decoded");
    // With room, the whole-clip output is trimmed to the window.
    let ok =
        vendor::decode(&job(&exe, &input, 12, 6), &d.join("stage"), 24, false, None, &[], &Limits::default()).unwrap();
    assert_eq!(ok.iter().map(|f| f.rgb[0] / 2048).collect::<Vec<_>>(), [12, 13, 14, 15, 16, 17]);
}

fn staging_folders_are_private(d: &std::path::Path) {
    let parent = d.join("stage-private");
    let a = vendor::staging_dir(&parent).unwrap();
    let b = vendor::staging_dir(&parent).unwrap();
    assert_ne!(a, b);
    assert!(a.is_dir() && b.is_dir());
}

fn windows_runs_exe_programs_only(d: &std::path::Path) {
    if !cfg!(windows) {
        return;
    }
    let bat = d.join("braw-decode.bat");
    std::fs::write(&bat, "@echo off\r\n").unwrap();
    let e = vendor::validate_decoder_path("braw", &bat.to_string_lossy()).unwrap_err().to_string();
    assert!(e.contains(".exe"), "{e}");
}

type Test = (&'static str, fn(&std::path::Path));

fn main() {
    mock::run_if_mock();
    let d = mock::scratch("splice-raw-vendor-process");
    let tests: [Test; 13] = [
        ("contract_frames_and_arguments", contract_frames_and_arguments),
        ("cancel_ends_the_decoder_and_what_it_started", cancel_ends_the_decoder_and_what_it_started),
        ("cancel_ends_a_descendant_that_left_the_process_group", cancel_ends_a_descendant_that_left_the_process_group),
        ("cancel_ends_a_double_forked_helper", cancel_ends_a_double_forked_helper),
        (
            "cancel_ends_a_double_forked_helper_with_a_clean_environment",
            cancel_ends_a_double_forked_helper_with_a_clean_environment,
        ),
        (
            "cancel_spares_an_unrelated_process_with_a_copied_environment",
            cancel_spares_an_unrelated_process_with_a_copied_environment,
        ),
        ("an_exited_helper_is_reaped_while_the_decoder_runs", an_exited_helper_is_reaped_while_the_decoder_runs),
        ("cancel_races_leave_nothing_running", cancel_races_leave_nothing_running),
        ("standard_error_is_a_bounded_tail", standard_error_is_a_bounded_tail),
        ("staging_is_stopped_at_its_budget", staging_is_stopped_at_its_budget),
        ("free_space_is_checked_before_the_tool_runs", free_space_is_checked_before_the_tool_runs),
        ("staging_folders_are_private", staging_folders_are_private),
        ("windows_runs_exe_programs_only", windows_runs_exe_programs_only),
    ];
    let filter: Vec<String> = std::env::args().skip(1).filter(|a| !a.starts_with('-')).collect();
    let mut failed = 0;
    for (name, f) in tests {
        if !filter.is_empty() && !filter.iter().any(|p| name.contains(p.as_str())) {
            continue;
        }
        let sub = d.join(name);
        std::fs::create_dir_all(&sub).unwrap();
        match std::panic::catch_unwind(|| f(&sub)) {
            Ok(()) => println!("test {name} ... ok"),
            Err(_) => {
                println!("test {name} ... FAILED");
                failed += 1;
            }
        }
    }
    let _ = std::fs::remove_dir_all(&d);
    if failed > 0 {
        println!("test result: FAILED. {failed} failed");
        std::process::exit(1);
    }
    println!("test result: ok.");
}
