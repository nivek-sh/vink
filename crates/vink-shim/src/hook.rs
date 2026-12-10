//! Safe x64 inline hooking with `iced-x86` and strict W^X trampolines (RW -> RX).
//!
//! Each hook allocates a dedicated 4 KiB page near the target function (within
//! +/- 2 GiB when possible) as `PAGE_READWRITE`, emits a 14-byte absolute relay
//! to the Rust detour plus a relocated trampoline built by `iced-x86`'s
//! `BlockEncoder`, and flips the page to `PAGE_EXECUTE_READ` before patching
//! the target prologue. Trampolines are never writable and executable at the
//! same time.

use std::ffi::c_void;
use std::ptr::{copy_nonoverlapping, null_mut};

use iced_x86::{
    BlockEncoder, BlockEncoderOptions, Code, Decoder, DecoderOptions, InstructionBlock,
};

type BOOL = i32;
type DWORD = u32;
type HANDLE = *mut c_void;
type LPVOID = *mut c_void;
type LPCVOID = *const c_void;

const MEM_COMMIT: DWORD = 0x1000;
const MEM_RESERVE: DWORD = 0x2000;
const MEM_FREE: DWORD = 0x10000;
const MEM_RELEASE: DWORD = 0x8000;
const PAGE_READWRITE: DWORD = 0x04;
const PAGE_EXECUTE_READ: DWORD = 0x20;
const PAGE_EXECUTE_READWRITE: DWORD = 0x40;

const PAGE_SIZE: usize = 4096;
const ALLOC_GRANULARITY: usize = 0x1_0000; // 64 KiB
const NEAR_JUMP_LEN: usize = 5;
const ABS_JUMP_LEN: usize = 14;
const TRAMPOLINE_OFFSET: usize = 16;
/// Stay comfortably within the +/- 2 GiB signed 32-bit displacement window.
const MAX_PROXIMITY: usize = 0x7000_0000;

#[repr(C)]
#[derive(Default)]
struct MEMORY_BASIC_INFORMATION {
    base_address: LPVOID,
    allocation_base: LPVOID,
    allocation_protect: DWORD,
    partition_id: u16,
    region_size: usize,
    state: DWORD,
    protect: DWORD,
    mem_type: DWORD,
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentProcess() -> HANDLE;
    fn VirtualAlloc(
        lpAddress: LPVOID,
        dwSize: usize,
        flAllocationType: DWORD,
        flProtect: DWORD,
    ) -> LPVOID;
    fn VirtualFree(lpAddress: LPVOID, dwSize: usize, dwFreeType: DWORD) -> BOOL;
    fn VirtualProtect(
        lpAddress: LPVOID,
        dwSize: usize,
        flNewProtect: DWORD,
        lpflOldProtect: *mut DWORD,
    ) -> BOOL;
    fn VirtualQuery(
        lpAddress: LPCVOID,
        lpBuffer: *mut MEMORY_BASIC_INFORMATION,
        dwLength: usize,
    ) -> usize;
    fn FlushInstructionCache(hProcess: HANDLE, lpBaseAddress: LPCVOID, dwSize: usize) -> BOOL;
}

/// Write a 14-byte x64 absolute jump (`FF 25 00 00 00 00 <addr64>`) into `dst`.
unsafe fn write_abs_jump(dst: *mut u8, target: u64) {
    unsafe {
        *dst = 0xFF;
        *dst.add(1) = 0x25;
        *dst.add(2) = 0x00;
        *dst.add(3) = 0x00;
        *dst.add(4) = 0x00;
        *dst.add(5) = 0x00;
        copy_nonoverlapping(target.to_le_bytes().as_ptr(), dst.add(6), 8);
    }
}

/// Try to allocate a `PAGE_READWRITE` page within `MAX_PROXIMITY` of `origin`
/// so a 5-byte `E9 rel32` jump can reach the relay and RIP-relative prologue
/// instructions remain in range when relocated.
unsafe fn alloc_rw_near(origin: usize) -> Option<*mut u8> {
    let min_addr = origin.saturating_sub(MAX_PROXIMITY).max(ALLOC_GRANULARITY);
    let max_addr = origin.saturating_add(MAX_PROXIMITY);

    // Search upward from origin.
    let mut addr = (origin + ALLOC_GRANULARITY) & !(ALLOC_GRANULARITY - 1);
    while addr < max_addr {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let queried = unsafe {
            VirtualQuery(
                addr as LPCVOID,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 {
            break;
        }
        if mbi.state == MEM_FREE {
            let aligned =
                ((mbi.base_address as usize) + ALLOC_GRANULARITY - 1) & !(ALLOC_GRANULARITY - 1);
            let region_end = (mbi.base_address as usize).saturating_add(mbi.region_size);
            if aligned >= min_addr && aligned < max_addr && aligned + PAGE_SIZE <= region_end {
                let ptr = unsafe {
                    VirtualAlloc(
                        aligned as LPVOID,
                        PAGE_SIZE,
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_READWRITE,
                    )
                };
                if !ptr.is_null() {
                    return Some(ptr as *mut u8);
                }
            }
        }
        let next = (mbi.base_address as usize).saturating_add(mbi.region_size);
        if next <= addr {
            break;
        }
        addr = (next + ALLOC_GRANULARITY - 1) & !(ALLOC_GRANULARITY - 1);
    }

    // Search downward from origin.
    let mut addr = origin.saturating_sub(ALLOC_GRANULARITY) & !(ALLOC_GRANULARITY - 1);
    while addr >= min_addr {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let queried = unsafe {
            VirtualQuery(
                addr as LPCVOID,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 {
            break;
        }
        if mbi.state == MEM_FREE {
            let region_base = mbi.base_address as usize;
            let region_end = region_base.saturating_add(mbi.region_size);
            let candidate = region_end
                .min(addr + ALLOC_GRANULARITY)
                .saturating_sub(ALLOC_GRANULARITY)
                & !(ALLOC_GRANULARITY - 1);
            if candidate >= region_base
                && candidate >= min_addr
                && candidate + PAGE_SIZE <= region_end
            {
                let ptr = unsafe {
                    VirtualAlloc(
                        candidate as LPVOID,
                        PAGE_SIZE,
                        MEM_COMMIT | MEM_RESERVE,
                        PAGE_READWRITE,
                    )
                };
                if !ptr.is_null() {
                    return Some(ptr as *mut u8);
                }
            }
        }
        let base = mbi.base_address as usize;
        if base <= min_addr || base < ALLOC_GRANULARITY {
            break;
        }
        addr = (base - ALLOC_GRANULARITY) & !(ALLOC_GRANULARITY - 1);
    }

    None
}

/// Allocate a `PAGE_READWRITE` page anywhere as a fallback when no address
/// within +/- 2 GiB is free.
unsafe fn alloc_rw_any() -> Option<*mut u8> {
    let ptr = unsafe {
        VirtualAlloc(
            null_mut(),
            PAGE_SIZE,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if ptr.is_null() {
        None
    } else {
        Some(ptr as *mut u8)
    }
}

/// Compute a 32-bit signed relative jump displacement from `from + 5` to `to`.
fn rel32(from: usize, to: usize) -> Option<i32> {
    let next_ip = (from as i128) + (NEAR_JUMP_LEN as i128);
    let diff = (to as i128) - next_ip;
    i32::try_from(diff).ok()
}

/// Install an x64 inline hook on `target`, redirecting execution to `detour`.
///
/// Returns the executable trampoline address (calling it runs the original
/// function), or `None` if the prologue cannot be decoded/relocated safely.
///
/// # Safety
///
/// `target` must point to a valid x64 function entry point and `detour` must be
/// a compatible function pointer with matching ABI and signature.
pub unsafe fn install_inline_hook(target: LPVOID, detour: usize) -> Option<usize> {
    if target.is_null() || detour == 0 {
        return None;
    }
    let target_addr = target as usize;

    // 1) Allocate a RW page near the target (for a 5-byte near jump + relay),
    //    or anywhere as a fallback (for a 14-byte absolute jump).
    let (page, near_rel) = match unsafe { alloc_rw_near(target_addr) } {
        Some(p) => match rel32(target_addr, p as usize) {
            Some(disp) => (p, Some(disp)),
            None => (p, None),
        },
        None => (unsafe { alloc_rw_any() }?, None),
    };
    let patch_len = if near_rel.is_some() {
        NEAR_JUMP_LEN
    } else {
        ABS_JUMP_LEN
    };

    // 2) Decode enough complete instructions at `target` to cover `patch_len`.
    //    Read up to 64 bytes (plenty for up to 14+15 bytes of x64 prologue).
    let raw = unsafe { std::slice::from_raw_parts(target as *const u8, 64) };
    let mut decoder = Decoder::with_ip(64, raw, target_addr as u64, DecoderOptions::NONE);
    let mut insns = Vec::new();
    let mut stolen_len = 0usize;
    while stolen_len < patch_len {
        if !decoder.can_decode() {
            unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
            return None;
        }
        let insn = decoder.decode();
        if insn.code() == Code::INVALID {
            unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
            return None;
        }
        stolen_len += insn.len();
        insns.push(insn);
        // Never steal past an int3 padding byte or return if we haven't covered
        // the patch yet, as the function itself is shorter than patch_len.
        if stolen_len < patch_len
            && matches!(insn.code(), Code::Int3 | Code::Retnq | Code::Retnq_imm16)
        {
            unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
            return None;
        }
    }

    // 3) Relocate the stolen prologue into the trampoline at `page + TRAMPOLINE_OFFSET`.
    let tramp_ptr = unsafe { page.add(TRAMPOLINE_OFFSET) };
    let tramp_ip = tramp_ptr as u64;
    let block = InstructionBlock::new(&insns, tramp_ip);
    let Ok(encoded) = BlockEncoder::encode(64, block, BlockEncoderOptions::NONE) else {
        unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
        return None;
    };
    if TRAMPOLINE_OFFSET + encoded.code_buffer.len() + ABS_JUMP_LEN > PAGE_SIZE {
        unsafe { VirtualFree(page.cast(), 0, MEM_RELEASE) };
        return None;
    }

    unsafe {
        // Relay at offset 0: absolute jump to our Rust detour.
        write_abs_jump(page, detour as u64);

        // Relocated prologue at offset TRAMPOLINE_OFFSET.
        copy_nonoverlapping(
            encoded.code_buffer.as_ptr(),
            tramp_ptr,
            encoded.code_buffer.len(),
        );

        // Jump back to `target + stolen_len`.
        let back_addr = (target_addr + stolen_len) as u64;
        write_abs_jump(tramp_ptr.add(encoded.code_buffer.len()), back_addr);

        // 4) Flip trampoline page strictly RW -> RX (never RWX).
        let mut old_tramp_prot: DWORD = 0;
        if VirtualProtect(
            page.cast(),
            PAGE_SIZE,
            PAGE_EXECUTE_READ,
            &mut old_tramp_prot,
        ) == 0
        {
            VirtualFree(page.cast(), 0, MEM_RELEASE);
            return None;
        }
        FlushInstructionCache(GetCurrentProcess(), page.cast(), PAGE_SIZE);

        // 5) Patch target prologue. Target lives in a live RX code page, so we
        //    must keep EXECUTE during the brief write to avoid faulting other
        //    threads executing nearby code in the same 4 KiB page, then restore.
        let mut old_prot: DWORD = 0;
        if VirtualProtect(target, stolen_len, PAGE_EXECUTE_READWRITE, &mut old_prot) == 0 {
            VirtualFree(page.cast(), 0, MEM_RELEASE);
            return None;
        }

        let dst = target as *mut u8;
        if let Some(disp) = near_rel {
            // 5-byte relative jump (`E9 rel32`) to the relay at `page`.
            let mut patch = [0x90u8; 8];
            patch[0] = 0xE9;
            patch[1..5].copy_from_slice(&disp.to_le_bytes());
            if stolen_len <= 8 {
                // Keep untouched bytes beyond stolen_len intact for a single
                // 8-byte aligned/atomic write.
                for (i, slot) in patch.iter_mut().enumerate().skip(stolen_len) {
                    *slot = *dst.add(i);
                }
                let word = u64::from_le_bytes(patch);
                std::ptr::write_volatile(dst as *mut u64, word);
            } else {
                copy_nonoverlapping(patch.as_ptr(), dst, NEAR_JUMP_LEN);
                for i in NEAR_JUMP_LEN..stolen_len {
                    *dst.add(i) = 0x90;
                }
            }
        } else {
            write_abs_jump(dst, detour as u64);
            for i in ABS_JUMP_LEN..stolen_len {
                *dst.add(i) = 0x90;
            }
        }

        let mut _tmp: DWORD = 0;
        VirtualProtect(target, stolen_len, old_prot, &mut _tmp);
        FlushInstructionCache(GetCurrentProcess(), target, stolen_len);
    }

    Some(tramp_ptr as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    static ORIG_ADD: AtomicUsize = AtomicUsize::new(0);
    static GLOBAL_BIAS: AtomicUsize = AtomicUsize::new(100);

    #[inline(never)]
    extern "system" fn sample_target(a: i32, b: i32) -> i32 {
        // Touch a static so MSVC emits a RIP-relative instruction in the prologue.
        let bias = GLOBAL_BIAS.load(Ordering::Relaxed) as i32;
        std::hint::black_box(a + b + bias)
    }

    unsafe extern "system" fn hooked_sample_target(a: i32, b: i32) -> i32 {
        let orig: extern "system" fn(i32, i32) -> i32 =
            unsafe { std::mem::transmute(ORIG_ADD.load(Ordering::Acquire)) };
        orig(a, b) * 2
    }

    #[test]
    fn hooks_function_with_rx_trampoline_never_rwx() {
        assert_eq!(sample_target(3, 4), 107);

        let target = sample_target as *const () as LPVOID;
        let detour = hooked_sample_target as *const () as usize;
        let tramp = unsafe { install_inline_hook(target, detour) }
            .expect("inline hook should succeed on sample_target");
        ORIG_ADD.store(tramp, Ordering::Release);

        // Verify the trampoline page is strictly PAGE_EXECUTE_READ (RX), never RWX.
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let queried = unsafe {
            VirtualQuery(
                tramp as LPCVOID,
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        assert!(queried > 0);
        assert_eq!(
            mbi.protect, PAGE_EXECUTE_READ,
            "trampoline must be PAGE_EXECUTE_READ (0x20), got 0x{:X}",
            mbi.protect
        );

        // Calling the hooked target runs the detour, which calls the relocated trampoline.
        assert_eq!(sample_target(3, 4), 214);
    }

    #[test]
    fn rel32_checks_signed_32bit_bounds() {
        assert_eq!(rel32(0x1000, 0x2005), Some(0x1000));
        assert_eq!(rel32(0x2000, 0x1005), Some(-0x1000));
        assert_eq!(rel32(0x1000, 0x1_0000_0000), None);
    }
}
