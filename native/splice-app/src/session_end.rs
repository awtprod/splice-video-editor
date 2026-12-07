//! The Windows session ending, or an installer's Restart Manager closing Splice to replace it:
//! the editor answers as its own quit does. Windows asks first (`WM_QUERYENDSESSION`): with no
//! unsaved work it agrees, and when told the session is ending (`WM_ENDSESSION`) the editor quits
//! at once. With unsaved work it says no (the installer shows "Close Splice, then click Retry";
//! Windows lists the reason "Splice has unsaved changes") and the editor shows its save prompt,
//! which quits once the work is saved or discarded, and stays (the answer still no) if cancelled.
//! A plain close (`WM_CLOSE`, which the Restart Manager may also send) is the window's own close
//! and already takes that path.
//!
//! The answer is given in the window procedure, at once: the editor keeps [`SessionEnd`] up to
//! date every frame and reads what was asked on the next one.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// What the window procedure and the editor tell each other.
#[derive(Default)]
pub struct SessionEnd {
    /// The editor has unsaved work (kept up to date every frame).
    pub dirty: AtomicBool,
    /// Windows asked to end the session while there was unsaved work: show the save prompt.
    pub prompt: AtomicBool,
    /// The session is ending: quit.
    pub quit: AtomicBool,
    repaint: Mutex<Option<egui::Context>>,
}

impl SessionEnd {
    /// The editor's one (the window procedure has no other way to reach it).
    pub fn get() -> &'static SessionEnd {
        static ONE: OnceLock<SessionEnd> = OnceLock::new();
        ONE.get_or_init(SessionEnd::default)
    }

    pub fn set_repaint(&self, ctx: &egui::Context) {
        if let Ok(mut r) = self.repaint.lock()
            && r.is_none()
        {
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

    /// Windows asks whether the session may end (`WM_QUERYENDSESSION`): yes with no unsaved
    /// work; no with it, and the save prompt is shown.
    pub fn may_end(&self) -> bool {
        if self.dirty.load(Ordering::Acquire) {
            self.prompt.store(true, Ordering::Release);
            self.wake();
            false
        } else {
            true
        }
    }

    /// The session is ending (`WM_ENDSESSION`, ending): the editor quits.
    pub fn ending(&self) {
        self.quit.store(true, Ordering::Release);
        self.wake();
    }
}

/// Listens for the session's end on the editor's window.
#[cfg(windows)]
pub fn install(hwnd: isize) {
    use windows_sys::Win32::UI::Shell::SetWindowSubclass;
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
    use windows_sys::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
    use windows_sys::Win32::UI::Shell::DefSubclassProc;
    use windows_sys::Win32::UI::WindowsAndMessaging::{WM_ENDSESSION, WM_QUERYENDSESSION};
    let end = SessionEnd::get();
    match msg {
        WM_QUERYENDSESSION => {
            if end.may_end() {
                // SAFETY: the editor's window.
                unsafe { ShutdownBlockReasonDestroy(hwnd) };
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
            }
            0
        }
        // SAFETY: the rest goes on to the window's own procedure.
        _ => unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) },
    }
}
