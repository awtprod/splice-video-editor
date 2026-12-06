//! Shared by the GPU test binaries.

use std::sync::{Mutex, MutexGuard};

use splice_render::{Gpu, GpuOptions};

/// One GPU device at a time per test binary. With several Vulkan devices alive at once in one
/// process, lavapipe (Mesa 26.0.8) crashed with SIGSEGV in about 1 run in 12 of the compositor
/// suite at four test threads, never at one, and also with only the tests that predate the
/// crash. The cause is not identified; Splice itself opens one device per process.
static SERIAL: Mutex<()> = Mutex::new(());

/// A test's GPU, holding this binary's device lock until it is dropped (after the device).
pub struct TestGpu {
    gpu: Gpu,
    _serial: MutexGuard<'static, ()>,
}

impl std::ops::Deref for TestGpu {
    type Target = Gpu;
    fn deref(&self) -> &Gpu {
        &self.gpu
    }
}

/// lavapipe/WARP unless `SPLICE_TEST_GPU=hardware`; `None` (skip) only with
/// `SPLICE_ALLOW_NO_GPU` set.
pub fn gpu() -> Option<TestGpu> {
    // A test that failed while holding the lock leaves nothing behind that another test needs.
    let serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let software = std::env::var("SPLICE_TEST_GPU").map(|v| v != "hardware").unwrap_or(true);
    match Gpu::new(&GpuOptions { software, ..Default::default() }) {
        Ok(gpu) => {
            eprintln!("GPU: {:?}", gpu.summary);
            Some(TestGpu { gpu, _serial: serial })
        }
        Err(e) if std::env::var_os("SPLICE_ALLOW_NO_GPU").is_some() => {
            eprintln!("SKIP: {e}");
            None
        }
        Err(e) => panic!("{e} (set SPLICE_ALLOW_NO_GPU=1 to skip GPU tests)"),
    }
}
