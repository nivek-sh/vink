//! Test DLL for `dx11-spin` used to verify vink's crash forensics (`module+0xoffset`)
//! and performance benchmarking (FPS delta before/after a slow mod hook).

use std::time::Duration;

/// Writes to `addr` (0 by default) so Windows raises `EXCEPTION_ACCESS_VIOLATION`
/// (`0xC0000005`) with the faulting instruction address inside `crash_mod.dll`.
///
/// # Safety
/// Deliberately dereferences `addr` to trigger an unhandled access violation
/// for crash-forensics testing.
#[unsafe(no_mangle)]
#[inline(never)]
pub unsafe extern "C" fn trigger_access_violation(addr: usize) -> u32 {
    let target = addr as *mut u32;
    unsafe {
        std::ptr::write_volatile(target, 0xDEAD_BEEF);
        std::ptr::read_volatile(target)
    }
}

/// Simulates per-frame work in a mod so benchmarks can measure FPS deltas.
#[unsafe(no_mangle)]
#[inline(never)]
pub extern "C" fn mod_frame_work(delay_ms: u32) {
    if delay_ms > 0 {
        std::thread::sleep(Duration::from_millis(u64::from(delay_ms)));
    }
}
