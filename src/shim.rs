//! Injecting and initializing `vink_shim.dll` outside the target's `DllMain`.
//!
//! Injection happens in two steps while the target process is suspended:
//! 1. `CreateRemoteThread(LoadLibraryW, dll_path)` loads the DLL; its `DllMain`
//!    only stores its own handle and disables thread notifications.
//! 2. `CreateRemoteThread(remote_base + rva(VinkShimInit), flags)` installs the
//!    requested hooks outside the Windows loader lock, before `ResumeThread`.

use std::ffi::c_void;
use std::path::Path;

use anyhow::{Context, Result, bail};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HMODULE};
use windows::Win32::System::Diagnostics::Debug::WriteProcessMemory;
use windows::Win32::System::LibraryLoader::{GetModuleHandleA, GetProcAddress};
use windows::Win32::System::Memory::{
    MEM_COMMIT, MEM_RELEASE, MEM_RESERVE, PAGE_READWRITE, VirtualAllocEx, VirtualFreeEx,
};
use windows::Win32::System::ProcessStatus::{
    EnumProcessModulesEx, GetModuleBaseNameW, LIST_MODULES_64BIT,
};
use windows::Win32::System::Threading::{
    CreateRemoteThread, GetExitCodeThread, OpenProcess, PROCESS_QUERY_INFORMATION, PROCESS_VM_READ,
    WaitForSingleObject,
};
use windows::core::s;

/// Feature bitmask matching `crates/vink-shim/src/lib.rs`.
pub const FLAG_HIDE_RDP: usize = 1 << 0;
pub const FLAG_XINPUT: usize = 1 << 1;
pub const FLAG_INSTANCE: usize = 1 << 2;
pub const FLAG_INPUT: usize = 1 << 3;
pub const FLAG_OWN_PROGRAMS: usize = 1 << 4;

/// Finds the instance's own version of a DLL the app imports, by its name.
pub type OwnVersion<'a> = &'a dyn Fn(&str) -> Option<String>;

/// Read the RVA of an exported symbol from a 64-bit PE DLL on disk without
/// loading it into the current process.
pub(crate) fn pe64_export_rva(bytes: &[u8], symbol: &str) -> Result<usize> {
    let read_u16 = |off: usize| -> Result<u16> {
        let s = bytes.get(off..off + 2).context("PE truncated (u16)")?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    };
    let read_u32 = |off: usize| -> Result<u32> {
        let s = bytes.get(off..off + 4).context("PE truncated (u32)")?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    };

    if bytes.get(0..2) != Some(b"MZ") {
        bail!("Not a PE file (missing MZ header)");
    }
    let pe_off = read_u32(0x3C)? as usize;
    if bytes.get(pe_off..pe_off + 4) != Some(b"PE\0\0") {
        bail!("Not a PE file (missing PE signature)");
    }
    let coff = pe_off + 4;
    let num_sections = read_u16(coff + 2)? as usize;
    let opt_size = read_u16(coff + 16)? as usize;
    let opt = coff + 20;
    let magic = read_u16(opt)?;
    if magic != 0x20B {
        bail!("Expected PE32+ (x64) DLL, got magic 0x{magic:04x}");
    }

    // Export directory is DataDirectory[0] at offset 112 in PE32+ optional header.
    let export_rva = read_u32(opt + 112)? as usize;
    if export_rva == 0 {
        bail!("PE file has no export directory");
    }

    // Read section headers to translate RVA -> file offset.
    let sections_off = opt + opt_size;
    let mut sections = Vec::with_capacity(num_sections);
    for i in 0..num_sections {
        let sh = sections_off + i * 40;
        let virt_size = read_u32(sh + 8)? as usize;
        let virt_addr = read_u32(sh + 12)? as usize;
        let raw_size = read_u32(sh + 16)? as usize;
        let raw_ptr = read_u32(sh + 20)? as usize;
        sections.push((virt_addr, virt_size.max(raw_size), raw_ptr));
    }
    let rva_to_off = |rva: usize| -> Result<usize> {
        for &(va, size, raw) in &sections {
            if rva >= va && rva < va.saturating_add(size) {
                return Ok(raw + (rva - va));
            }
        }
        bail!("RVA 0x{rva:x} does not fall in any PE section");
    };

    let exp = rva_to_off(export_rva)?;
    let num_names = read_u32(exp + 24)? as usize;
    let funcs_rva = read_u32(exp + 28)? as usize;
    let names_rva = read_u32(exp + 32)? as usize;
    let ords_rva = read_u32(exp + 36)? as usize;

    let funcs_off = rva_to_off(funcs_rva)?;
    let names_off = rva_to_off(names_rva)?;
    let ords_off = rva_to_off(ords_rva)?;

    for i in 0..num_names {
        let name_rva = read_u32(names_off + i * 4)? as usize;
        let name_off = rva_to_off(name_rva)?;
        let tail = bytes.get(name_off..).context("Export name out of bounds")?;
        let nul = tail
            .iter()
            .position(|&b| b == 0)
            .context("Unterminated export name")?;
        if &tail[..nul] == symbol.as_bytes() {
            let ordinal = read_u16(ords_off + i * 2)? as usize;
            let fn_rva = read_u32(funcs_off + ordinal * 4)? as usize;
            return Ok(fn_rva);
        }
    }
    bail!("Export '{symbol}' not found in DLL")
}

/// The 64-bit modules loaded in `h_process`: file name and base address.
unsafe fn remote_modules(h_process: HANDLE) -> Result<Vec<(String, usize)>> {
    let mut modules = vec![HMODULE::default(); 1024];
    let mut needed = 0u32;
    unsafe {
        EnumProcessModulesEx(
            h_process,
            modules.as_mut_ptr(),
            (modules.len() * std::mem::size_of::<HMODULE>()) as u32,
            &mut needed,
            LIST_MODULES_64BIT,
        )
        .context("EnumProcessModulesEx failed")?;
    }
    let count = (needed as usize / std::mem::size_of::<HMODULE>()).min(modules.len());
    let mut buf = [0u16; 260];
    Ok(modules[..count]
        .iter()
        .filter(|module| !module.0.is_null())
        .filter_map(|&module| {
            let len = unsafe { GetModuleBaseNameW(h_process, Some(module), &mut buf) } as usize;
            (len > 0).then(|| (String::from_utf16_lossy(&buf[..len]), module.0 as usize))
        })
        .collect())
}

/// Find the 64-bit base address of `file_name` inside `h_process`.
unsafe fn find_remote_module_base(h_process: HANDLE, file_name: &str) -> Result<usize> {
    unsafe { remote_modules(h_process) }?
        .into_iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(file_name))
        .map(|(_, base)| base)
        .with_context(|| {
            format!("Module {file_name} not found in target process after LoadLibraryW")
        })
}

/// File names of the modules loaded in a process; none when it cannot be read.
pub fn modules_of(pid: u32) -> Vec<String> {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_INFORMATION | PROCESS_VM_READ, false, pid)
        else {
            return Vec::new();
        };
        let modules = remote_modules(process).unwrap_or_default();
        let _ = CloseHandle(process);
        modules.into_iter().map(|(name, _)| name).collect()
    }
}

/// Inject `dll_path` into `h_process` and call its exported `VinkShimInit(flags)`
/// on a separate remote thread outside the loader lock.
///
/// With `own_version`, for an instance with its own folders, the process loads
/// the shim before the DLLs it imports. Returns a note when that was not
/// possible: those DLLs then use the original folders while they start.
pub unsafe fn inject_into_process(
    h_process: HANDLE,
    dll_path: &Path,
    flags: usize,
    own_version: Option<OwnVersion>,
) -> Result<Option<String>> {
    let dll_bytes = std::fs::read(dll_path)
        .with_context(|| format!("Failed reading shim DLL {}", dll_path.display()))?;
    let init_rva = pe64_export_rva(&dll_bytes, "VinkShimInit").with_context(|| {
        format!(
            "Shim DLL {} missing VinkShimInit export",
            dll_path.display()
        )
    })?;
    let file_name = dll_path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .context("Shim DLL path has no file name")?;

    let first = own_version.map(|own| unsafe {
        let dll = dll_path.to_string_lossy();
        crate::early::load_first(h_process.0, &dll, "VinkShimInit", own)
    });

    // 1) Load the DLL via LoadLibraryW (DllMain does minimal loader-safe work).
    let dll_wide: Vec<u16> = dll_path
        .to_string_lossy()
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let bytes_len = dll_wide.len() * std::mem::size_of::<u16>();

    let remote_mem = unsafe {
        VirtualAllocEx(
            h_process,
            None,
            bytes_len,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        )
    };
    if remote_mem.is_null() {
        bail!(
            "VirtualAllocEx failed: {}",
            windows::core::Error::from_thread()
        );
    }

    let write_res = unsafe {
        WriteProcessMemory(
            h_process,
            remote_mem,
            dll_wide.as_ptr().cast::<c_void>(),
            bytes_len,
            None,
        )
    };
    if let Err(e) = write_res {
        unsafe {
            let _ = VirtualFreeEx(h_process, remote_mem, 0, MEM_RELEASE);
        }
        bail!("WriteProcessMemory failed: {e}");
    }

    let k32 = unsafe { GetModuleHandleA(s!("kernel32.dll")) }
        .context("GetModuleHandleA(kernel32.dll) failed")?;
    let load_lib = unsafe { GetProcAddress(k32, s!("LoadLibraryW")) }
        .context("GetProcAddress(LoadLibraryW) failed")?;
    let start_routine: unsafe extern "system" fn(*mut c_void) -> u32 =
        unsafe { std::mem::transmute(load_lib) };

    let h_thread = unsafe {
        CreateRemoteThread(
            h_process,
            None,
            0,
            Some(start_routine),
            Some(remote_mem),
            0,
            None,
        )
    };
    let h_thread = match h_thread {
        Ok(t) => t,
        Err(e) => {
            unsafe {
                let _ = VirtualFreeEx(h_process, remote_mem, 0, MEM_RELEASE);
            }
            bail!("CreateRemoteThread(LoadLibraryW) failed: {e}");
        }
    };

    unsafe {
        WaitForSingleObject(h_thread, 5_000);
        let mut exit_code = 0u32;
        let _ = GetExitCodeThread(h_thread, &mut exit_code);
        let _ = CloseHandle(h_thread);
        let _ = VirtualFreeEx(h_process, remote_mem, 0, MEM_RELEASE);
        if exit_code == 0 {
            bail!(
                "LoadLibraryW returned NULL in target process for {}",
                dll_path.display()
            );
        }
    }

    // The process has loaded its imports by now.
    let note = match first {
        Some(Ok(changed)) => {
            changed.restore();
            None
        }
        Some(Err(e)) => Some(format!(
            "The DLLs the app imports start in the original folders, not in the instance's: {e}"
        )),
        None => None,
    };

    // 2) Locate the 64-bit module base and run VinkShimInit(flags) outside DllMain.
    let remote_base = unsafe { find_remote_module_base(h_process, &file_name) }?;
    let remote_init: unsafe extern "system" fn(*mut c_void) -> u32 =
        unsafe { std::mem::transmute(remote_base + init_rva) };
    let h_init = unsafe {
        CreateRemoteThread(
            h_process,
            None,
            0,
            Some(remote_init),
            Some(flags as *mut c_void),
            0,
            None,
        )
    }
    .context("CreateRemoteThread(VinkShimInit) failed")?;

    unsafe {
        WaitForSingleObject(h_init, 5_000);
        let mut init_code = 0u32;
        let _ = GetExitCodeThread(h_init, &mut init_code);
        let _ = CloseHandle(h_init);
        if init_code == 0 {
            bail!("VinkShimInit returned 0 in target process");
        }
    }
    Ok(note)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_export_rva_in_system_pe64_dll() {
        let k32 = std::fs::read(r"C:\Windows\System32\kernel32.dll").unwrap();
        let rva = pe64_export_rva(&k32, "LoadLibraryW").unwrap();
        assert!(rva > 0);
        assert!(pe64_export_rva(&k32, "VinkDefinitelyNotAnExport").is_err());
    }

    #[test]
    fn rejects_non_pe_bytes() {
        assert!(pe64_export_rva(b"not a pe", "VinkShimInit").is_err());
    }
}
