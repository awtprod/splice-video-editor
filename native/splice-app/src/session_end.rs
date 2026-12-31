//! The Windows session ending, or an installer's Restart Manager closing Splice to replace it:
//! the editor answers as its own quit does, and loses nothing.
//!
//! - **Asked** (`WM_QUERYENDSESSION`): with no unsaved work the editor agrees; with it, it says no
//!   (the installer shows "Close Splice, then click Retry"; Windows lists the reason "Splice has
//!   unsaved changes") and shows its save prompt, which quits once the work is saved or
//!   discarded and stays if cancelled.
//! - **Ending** (`WM_ENDSESSION`, ending): a committed end, never prompted. The unsaved work is
//!   written to its recovery file before the window procedure returns (Windows may end the
//!   process at any moment after), and the editor quits on its next frame, any save prompt
//!   closed. The next start offers the work back.
//! - The reason is withdrawn as soon as the work is saved or discarded, when the prompt the
//!   question opened is dismissed, and when Windows says the session is not ending after all.
//!
//! A plain close (`WM_CLOSE`, which the Restart Manager may also send) is the window's own close.
//! The window procedure answers at once from what the editor keeps here every frame.

use std::sync::Mutex;
use std::sync::OnceLock;
#[cfg(windows)]
use std::sync::atomic::AtomicIsize;
use std::sync::atomic::{AtomicBool, Ordering};

use crate::writer::WriteJob;

/// What the window procedure and the editor tell each other.
#[derive(Default)]
pub struct SessionEnd {
    /// The editor has unsaved work (kept up to date every frame).
    pub dirty: AtomicBool,
    /// Windows asked to end the session while there was unsaved work: show the save prompt.
    pub prompt: AtomicBool,
    /// The session is ending (committed): quit without asking.
    pub committed: AtomicBool,
    /// A reason not to end the session is registered with Windows.
    blocked: AtomicBool,
    /// The editor's window (Windows).
    #[cfg(windows)]
    hwnd: AtomicIsize,
    /// The recovery write of the current unsaved state (kept up to date by the editor).
    recovery: Mutex<Vec<WriteJob>>,
    repaint: Mutex<Option<egui::Context>>,
}

impl SessionEnd {
    /// The editor's one (the window procedure has no other way to reach it).
    pub fn get() -> &'static SessionEnd {
        static ONE: OnceLock<SessionEnd> = OnceLock::new();
        ONE.get_or_init(SessionEnd::default)
    }

    pub fn set_repaint(&self, ctx: &egui::Context) {
        if let Ok(mut r) = self.repaint.lock() {
            *r = Some(ctx.clone());
        }
    }

    fn wake(&self) {
        if let Ok(r) = self.repaint.lock()
            && let Some(ctx) = r.as_ref()
        {
            ctx.request_repaint();
        }
    }

    /// The recovery writes of the current unsaved state (none: nothing unsaved; several: one per
    /// open nested sequence that could not be written back).
    pub fn set_recovery(&self, job: Vec<WriteJob>) {
        if let Ok(mut r) = self.recovery.lock() {
            *r = job;
        }
    }

    /// Windows asks whether the session may end (`WM_QUERYENDSESSION`): yes with no unsaved
    /// work; no with it (a reason registered), and the save prompt is shown.
    pub fn may_end(&self) -> bool {
        if self.dirty.load(Ordering::Acquire) {
            self.blocked.store(true, Ordering::Release);
            self.prompt.store(true, Ordering::Release);
            self.wake();
            false
        } else {
            self.release();
            true
        }
    }

    /// The session is ending (`WM_ENDSESSION`, ending): the unsaved work is written to its
    /// recovery file now, then the editor quits without asking.
    pub fn ending(&self) {
        let jobs = self.recovery.lock().map(|mut r| std::mem::take(&mut *r)).unwrap_or_default();
        for job in &jobs {
            if let Err(e) = crate::writer::write_now(job) {
                log::error!("the session ended before the unsaved work could be kept: {e}");
            }
        }
        self.committed.store(true, Ordering::Release);
        self.wake();
    }

    /// Whether a reason not to end the session is registered.
    pub fn blocked(&self) -> bool {
        self.blocked.load(Ordering::Acquire)
    }

    /// Withdraws the reason not to end the session, if one is registered.
    pub fn release(&self) {
        if self.blocked.swap(false, Ordering::AcqRel) {
            #[cfg(windows)]
            {
                let hwnd = self.hwnd.load(Ordering::Acquire);
                // SAFETY: the editor's window (or none: the call then fails harmlessly).
                unsafe { windows_sys::Win32::System::Shutdown::ShutdownBlockReasonDestroy(hwnd as _) };
            }
        }
    }
}

/// Listens for the session's end on the editor's window.
#[cfg(windows)]
pub fn install(hwnd: isize) {
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;
    SessionEnd::get().hwnd.store(hwnd, Ordering::Release);
    // SAFETY: `hwnd` is the editor's live top-level window; the subclass lives as long as it.
    unsafe {
        SetWindowSubclass(hwnd as _, Some(window_proc), 0x5350_4c43, 0);
    }
}

#[cfg(windows)]
unsafe extern "system" fn window_proc(
    hwnd: windows_sys::Win32::Foundation::HWND,
    msg: u32,
    wparam: windows_sys::Win32::Foundation::WPARAM,
    lparam: windows_sys::Win32::Foundation::LPARAM,
    _id: usize,
    _data: usize,
) -> windows_sys::Win32::Foundation::LRESULT {
    use windows_sys::Win32::System::Shutdown::ShutdownBlockReasonCreate;
    use windows_sys::Win32::UI::Shell::DefSubclassProc;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_ENDSESSION, WM_QUERYENDSESSION};
    let end = SessionEnd::get();
    match msg {
        WM_QUERYENDSESSION => {
            if end.may_end() {
                1
            } else {
                let reason: Vec<u16> = "Splice has unsaved changes".encode_utf16().chain(Some(0)).collect();
                // SAFETY: the editor's window and a terminated wide string that outlives the call.
                unsafe { ShutdownBlockReasonCreate(hwnd, reason.as_ptr()) };
                0
            }
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                end.ending();
            } else {
                // The session is not ending after all: the veto is over.
                end.release();
            }
            0
        }
        // SAFETY: the rest goes on to the window's own procedure.
        _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
    }
}
