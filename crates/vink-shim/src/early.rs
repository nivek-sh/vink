//! Makes a suspended process load a DLL before any of its own.
//!
//! Windows loads the DLLs an executable imports, and runs their start code,
//! before anything injected into the process. Mod loaders live there: the
//! game imports a `dinput8.dll` next to it, which loads the mod. For an
//! instance to have its own version of them, the shim has to come first.
//!
//! So the import table gets the shim as its first entry, and the DLLs the
//! instance has its own version of are named by their full path. The table
//! is put back once the process has loaded its imports.
//!
//! An instance may also have its own version of the program. Windows starts
//! it from the instance's store, where the rest of the app is not, so the
//! process is told that it is in the original folder before it looks at
//! anything: it finds its DLLs there, and the shim gives it the instance's.
//!
//! The agent (for the app) and the shim (for what the app starts) both
//! compile this file.

use std::ffi::c_void;

type Handle = *mut c_void;

#[repr(C)]
#[derive(Default)]
struct ProcessBasicInformation {
    exit_status: usize,
    peb: usize,
    others: [usize; 4],
}

#[repr(C)]
#[derive(Default)]
struct MemoryInformation {
    base: usize,
    allocation_base: usize,
    allocation_protect: u32,
    partition: u32,
    size: usize,
    state: u32,
    protect: u32,
    kind: u32,
    _pad: u32,
}

#[link(name = "ntdll")]
unsafe extern "system" {
    fn NtQueryInformationProcess(
        process: Handle,
        class: u32,
        info: *mut c_void,
        len: u32,
        returned: *mut u32,
    ) -> i32;
}

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ReadProcessMemory(
        process: Handle,
        address: *const c_void,
        buffer: *mut c_void,
        len: usize,
        read: *mut usize,
    ) -> i32;
    fn WriteProcessMemory(
        process: Handle,
        address: *mut c_void,
        buffer: *const c_void,
        len: usize,
        written: *mut usize,
    ) -> i32;
    fn VirtualAllocEx(
        process: Handle,
        address: *mut c_void,
        len: usize,
        kind: u32,
        protect: u32,
    ) -> *mut c_void;
    fn VirtualProtectEx(
        process: Handle,
        address: *mut c_void,
        len: usize,
        protect: u32,
        old: *mut u32,
    ) -> i32;
    fn VirtualQueryEx(
        process: Handle,
        address: *const c_void,
        info: *mut MemoryInformation,
        len: usize,
    ) -> usize;
    fn GetShortPathNameW(long: *const u16, short: *mut u16, len: u32) -> u32;
}

const PAGE_READWRITE: u32 = 0x04;

/// `IMAGE_IMPORT_DESCRIPTOR`: the name table, two unused numbers, the DLL's
/// name and the address table. All are offsets from the image's start.
type Import = [u32; 5];
const DLL_NAME: usize = 3;
const ADDRESSES: usize = 4;

/// Entries of the header's data directory.
const IMPORTS: usize = 1;
const BOUND_IMPORTS: usize = 11;
const ADDRESS_TABLE: usize = 12;
const DOTNET: usize = 14;
const DIRECTORIES: usize = 16;
type Directories = [[u32; 2]; DIRECTORIES];

struct Process(Handle);

impl Process {
    /// # Safety
    ///
    /// Any bytes must be a valid `T`.
    unsafe fn read<T: Default>(&self, address: usize) -> Result<T, &'static str> {
        let mut value = T::default();
        let len = std::mem::size_of::<T>();
        let to = (&raw mut value).cast::<c_void>();
        let ok = unsafe {
            ReadProcessMemory(
                self.0,
                address as *const c_void,
                to,
                len,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err("its memory could not be read");
        }
        Ok(value)
    }

    fn write(&self, address: usize, bytes: &[u8]) -> Result<(), &'static str> {
        let address = address as *mut c_void;
        let mut old = 0;
        // SAFETY: the other process is suspended, and the length is right.
        let ok = unsafe {
            VirtualProtectEx(self.0, address, bytes.len(), PAGE_READWRITE, &mut old) != 0 && {
                let ok = WriteProcessMemory(
                    self.0,
                    address,
                    bytes.as_ptr().cast(),
                    bytes.len(),
                    std::ptr::null_mut(),
                );
                VirtualProtectEx(self.0, address, bytes.len(), old, &mut old);
                ok != 0
            }
        };
        ok.then_some(()).ok_or("its memory could not be changed")
    }

    fn text(&self, address: usize) -> Result<String, &'static str> {
        let mut text = Vec::new();
        while text.len() < 512 {
            match unsafe { self.read::<u8>(address + text.len()) }? {
                0 => break,
                byte => text.push(byte),
            }
        }
        Ok(String::from_utf8_lossy(&text).into_owned())
    }

    /// Offset and size of the section `offset` is in.
    fn section_of(&self, header: usize, offset: u32) -> Result<[u32; 2], &'static str> {
        // SAFETY: plain numbers.
        unsafe {
            let count: u16 = self.read(header - 18)?;
            let first = header + usize::from(self.read::<u16>(header - 4)?);
            for i in 0..usize::from(count) {
                let [size, start]: [u32; 2] = self.read(first + i * 40 + 8)?;
                if (start..start.saturating_add(size)).contains(&offset) {
                    return Ok([start, size]);
                }
            }
        }
        Err("its address table was not found")
    }

    /// Memory after the image, close enough for 32-bit offsets from it.
    fn allocate_after(&self, image: usize, end: usize, len: usize) -> Option<usize> {
        const FREE: u32 = 0x10000;
        const COMMIT_AND_RESERVE: u32 = 0x3000;
        const GRANULARITY: usize = 0x10000;
        let mut at = end.next_multiple_of(GRANULARITY);
        while at + len < image + 0x7FFF_0000 {
            let mut info = MemoryInformation::default();
            let size = std::mem::size_of::<MemoryInformation>();
            if unsafe { VirtualQueryEx(self.0, at as *const c_void, &mut info, size) } == 0 {
                return None;
            }
            let free_until = info.base + info.size;
            if info.state == FREE && at + len <= free_until {
                let address = unsafe {
                    VirtualAllocEx(
                        self.0,
                        at as *mut c_void,
                        len,
                        COMMIT_AND_RESERVE,
                        PAGE_READWRITE,
                    )
                };
                if !address.is_null() {
                    return Some(address as usize);
                }
                at += GRANULARITY;
            } else {
                at = free_until
                    .next_multiple_of(GRANULARITY)
                    .max(at + GRANULARITY);
            }
        }
        None
    }
}

fn bytes_of(directories: &Directories) -> Vec<u8> {
    directories
        .iter()
        .flatten()
        .flat_map(|n| n.to_le_bytes())
        .collect()
}

/// `path` in the ASCII the import table needs, shortened if that helps.
fn ascii(path: &str) -> Option<String> {
    if path.is_ascii() {
        return Some(path.to_string());
    }
    let long: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut short = [0u16; 1024];
    // SAFETY: both buffers are valid, and the length is the second's.
    let len = unsafe { GetShortPathNameW(long.as_ptr(), short.as_mut_ptr(), short.len() as u32) };
    let short = String::from_utf16_lossy(short.get(..len as usize)?);
    (len > 0 && short.is_ascii()).then_some(short)
}

/// Whether `program` is a 64-bit program: the only ones that get the shim.
pub fn is_64_bit(program: &std::path::Path) -> bool {
    use std::io::{Read, Seek, SeekFrom};
    const X64: [u8; 2] = 0x8664u16.to_le_bytes();
    let machine = || -> std::io::Result<[u8; 2]> {
        let mut file = std::fs::File::open(program)?;
        let mut header = [0u8; 4];
        file.seek(SeekFrom::Start(0x3C))?;
        file.read_exact(&mut header)?;
        file.seek(SeekFrom::Start(u32::from_le_bytes(header).into()))?;
        // `PE\0\0` and the machine.
        let mut start = [0u8; 6];
        file.read_exact(&mut start)?;
        Ok(if start.starts_with(b"PE\0\0") {
            [start[4], start[5]]
        } else {
            [0; 2]
        })
    };
    machine().is_ok_and(|m| m == X64)
}

/// Makes `process` believe that its program is `path`, which is where it will
/// look for its DLLs and what Windows will answer when it asks.
///
/// # Safety
///
/// `process` is open with full access, suspended, and has not run yet.
pub unsafe fn run_as(process: *mut c_void, path: &str) -> Result<(), &'static str> {
    const PARAMETERS: usize = 0x20;
    const IMAGE_PATH: usize = 0x60;
    let process = Process(process);
    let mut info = ProcessBasicInformation::default();
    let size = std::mem::size_of::<ProcessBasicInformation>() as u32;
    // SAFETY: the plain structures and offsets of the x64 PEB.
    let (text_at, at, capacity) = unsafe {
        let to = (&raw mut info).cast::<c_void>();
        if NtQueryInformationProcess(process.0, 0, to, size, std::ptr::null_mut()) < 0 {
            return Err("its parameters were not found");
        }
        let parameters: usize = process.read(info.peb + PARAMETERS)?;
        // A `UNICODE_STRING`: two lengths in bytes and the text's address.
        let text_at = parameters + IMAGE_PATH;
        let [length, _]: [u16; 2] = process.read(text_at)?;
        (text_at, process.read::<usize>(text_at + 8)?, length)
    };
    let text: Vec<u8> = path.encode_utf16().flat_map(u16::to_le_bytes).collect();
    // Over the old one: the loader takes it to be where the kernel put it. An
    // instance's path has the original one inside, so it is always longer.
    let length = u16::try_from(text.len())
        .ok()
        .filter(|l| *l <= capacity)
        .ok_or("the original path is longer than the instance's")?;
    process.write(at, &[text, vec![0, 0]].concat())?;
    process.write(text_at, &length.to_le_bytes())
}

/// A process whose import table was changed.
#[must_use]
pub struct Changed {
    process: Process,
    at: usize,
    original: Directories,
}

impl Changed {
    /// Puts the header back, once the process has loaded its imports.
    pub fn restore(self) {
        let _ = self.process.write(self.at, &bytes_of(&self.original));
    }
}

/// Makes the executable of `process` import `export` from `dll` before its
/// other DLLs, and those for which `own_version` has a path from there.
///
/// # Safety
///
/// `process` is open with full access, suspended, and has not run yet.
pub unsafe fn load_first(
    process: *mut c_void,
    dll: &str,
    export: &str,
    own_version: impl Fn(&str) -> Option<String>,
) -> Result<Changed, &'static str> {
    const NO_ASCII: &str = "the path of a DLL has characters the import table cannot hold";
    let process = Process(process);
    let mut info = ProcessBasicInformation::default();
    let size = std::mem::size_of::<ProcessBasicInformation>() as u32;
    // SAFETY: the plain structures and offsets of the x64 PEB and PE header.
    let (image, header, magic, image_size, directories) = unsafe {
        let info = (&raw mut info).cast::<c_void>();
        if NtQueryInformationProcess(process.0, 0, info, size, std::ptr::null_mut()) < 0 {
            return Err("its image was not found");
        }
        let peb = (*info.cast::<ProcessBasicInformation>()).peb;
        let image: usize = process.read(peb + 0x10)?;
        let header = image + process.read::<u32>(image + 0x3C)? as usize + 24;
        let magic: u16 = process.read(header)?;
        let image_size: u32 = process.read(header + 56)?;
        let directories: Directories = process.read(header + 112)?;
        (image, header, magic, image_size as usize, directories)
    };
    if magic != 0x20B || directories[DOTNET][0] != 0 {
        return Err("it is a 32-bit or .NET program");
    }
    if directories[IMPORTS][0] == 0 {
        return Err("it imports nothing");
    }

    let mut imports: Vec<Import> = Vec::new();
    loop {
        let at = image + directories[IMPORTS][0] as usize + imports.len() * 20;
        let import: Import = unsafe { process.read(at) }?;
        if import[DLL_NAME] == 0 || import[ADDRESSES] == 0 {
            break;
        }
        imports.push(import);
        if imports.len() > 4096 {
            return Err("its import table is damaged");
        }
    }

    // The new table, then the shim's name and address tables (one function
    // each), and then the texts.
    let tables = ((imports.len() + 2) * 20).next_multiple_of(8);
    let mut texts: Vec<u8> = vec![0, 0]; // the function's hint
    texts.extend(export.bytes().chain([0]));
    let mut add_text = |text: &str| {
        let at = texts.len();
        texts.extend(text.bytes().chain([0]));
        at
    };
    let shim_name = add_text(&ascii(dll).ok_or(NO_ASCII)?);
    let mut renamed = Vec::new();
    for (i, import) in imports.iter().enumerate() {
        let name = process.text(image + import[DLL_NAME] as usize)?;
        if let Some(path) = own_version(&name) {
            renamed.push((i, add_text(&ascii(&path).ok_or(NO_ASCII)?)));
        }
    }
    let text_at = tables + 32;
    let len = text_at + texts.len();
    let block = process
        .allocate_after(image, image + image_size, len)
        .ok_or("there is no memory near its image")?;
    let offset = |at: usize| (block - image + at) as u32;

    let mut table = vec![[
        offset(tables),
        0,
        0,
        offset(text_at + shim_name),
        offset(tables + 16),
    ]];
    table.extend(&imports);
    table.push([0; 5]);
    for (i, text) in renamed {
        table[i + 1][DLL_NAME] = offset(text_at + text);
    }
    let mut bytes: Vec<u8> = table
        .iter()
        .flatten()
        .flat_map(|n| n.to_le_bytes())
        .collect();
    bytes.resize(tables, 0);
    let function = u64::from(offset(text_at));
    for thunk in [function, 0, function, 0] {
        bytes.extend(thunk.to_le_bytes());
    }
    bytes.extend(texts);
    process.write(block, &bytes)?;

    let mut changed = directories;
    changed[IMPORTS] = [offset(0), (table.len() * 20) as u32];
    changed[BOUND_IMPORTS] = [0, 0];
    if changed[ADDRESS_TABLE][0] == 0 {
        // The loader would look for it through the first import, which is
        // not in the image now.
        let addresses = imports.first().ok_or("it imports nothing")?[ADDRESSES];
        changed[ADDRESS_TABLE] = process.section_of(header, addresses)?;
    }
    let at = header + 112;
    process.write(at, &bytes_of(&changed))?;
    Ok(Changed {
        process,
        at,
        original: directories,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsRawHandle;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const APP: &str = "VINK_TEST_IMPORTS";

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetModuleHandleW(name: *const u16) -> Handle;
        fn GetModuleFileNameW(module: Handle, path: *mut u16, len: u32) -> u32;
    }
    #[link(name = "ntdll")]
    unsafe extern "system" {
        fn NtResumeProcess(process: Handle) -> i32;
    }

    fn loaded_from(dll: &str) -> Option<String> {
        let name: Vec<u16> = dll.encode_utf16().chain([0]).collect();
        let mut path = [0u16; 1024];
        unsafe {
            let module = GetModuleHandleW(name.as_ptr());
            if module.is_null() {
                return None;
            }
            let len = GetModuleFileNameW(module, path.as_mut_ptr(), path.len() as u32);
            Some(String::from_utf16_lossy(&path[..len as usize]))
        }
    }

    /// Not a test on its own: the app the test below starts.
    #[test]
    fn app_with_changed_imports() {
        if std::env::var(APP).is_ok() {
            println!("first={}", loaded_from("avrt.dll").unwrap_or_default());
            println!(
                "own={}",
                loaded_from("vcruntime140.dll").unwrap_or_default()
            );
            println!("me={}", std::env::current_exe().unwrap().display());
        }
    }

    #[test]
    fn a_program_believes_to_be_where_it_is_told() {
        const CREATE_SUSPENDED: u32 = 0x4;
        let me = std::env::current_exe().unwrap();
        assert!(is_64_bit(&me));
        assert!(!is_64_bit(std::path::Path::new(file!())));
        let root = std::env::temp_dir().join(format!("vink_run_as_{}", std::process::id()));
        // As a store does, it repeats the original path.
        let text = me.display().to_string().replace(':', "");
        let copy = root.join(text);
        std::fs::create_dir_all(copy.parent().unwrap()).unwrap();
        std::fs::copy(&me, &copy).unwrap();

        let tests = module_path!().split_once("::").unwrap().1;
        let app = Command::new(&copy)
            .args(["--exact", &format!("{tests}::app_with_changed_imports")])
            .arg("--nocapture")
            .env(APP, "1")
            .stdout(Stdio::piped())
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        let process = app.as_raw_handle();
        let done = unsafe { run_as(process, &me.display().to_string()) };
        let longer = format!("{}{}", copy.display(), "x".repeat(20));
        let too_long = unsafe { run_as(process, &longer) };
        unsafe { NtResumeProcess(process) };
        let out = app.wait_with_output().unwrap();
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(done, Ok(()));
        assert!(too_long.is_err());
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        assert!(out.contains(&format!("me={}", me.display())), "{out}");
    }

    #[test]
    fn an_app_loads_the_shim_and_its_own_dlls() {
        const CREATE_SUSPENDED: u32 = 0x4;
        let system = format!(r"{}\System32", std::env::var("SystemRoot").unwrap());
        let root = std::env::temp_dir().join(format!("vink_imports_{}", std::process::id()));
        std::fs::create_dir_all(&root).unwrap();
        let own = root.join("vcruntime140.dll");
        std::fs::copy(format!(r"{system}\vcruntime140.dll"), &own).unwrap();

        let tests = module_path!().split_once("::").unwrap().1;
        let app = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("{tests}::app_with_changed_imports")])
            .arg("--nocapture")
            .env(APP, "1")
            .stdout(Stdio::piped())
            .creation_flags(CREATE_SUSPENDED)
            .spawn()
            .unwrap();
        let process = app.as_raw_handle();
        let path = own.display().to_string();
        // Any DLL the app does not import stands in for the shim.
        let changed = unsafe {
            load_first(
                process,
                &format!(r"{system}\avrt.dll"),
                "AvSetMmThreadCharacteristicsW",
                |dll| {
                    dll.eq_ignore_ascii_case("vcruntime140.dll")
                        .then(|| path.clone())
                },
            )
        };
        let changed = changed.map(|_| ());
        unsafe { NtResumeProcess(process) };
        let out = app.wait_with_output().unwrap();
        // A scanner can still hold the copied DLL; that is not a failure.
        let _ = std::fs::remove_dir_all(&root);
        assert_eq!(changed, Ok(()));
        assert!(out.status.success(), "{out:?}");
        let out = String::from_utf8_lossy(&out.stdout).to_lowercase();
        assert!(out.contains(r"system32\avrt.dll"), "{out}");
        assert!(
            out.contains(&format!("own={}", path.to_lowercase())),
            "{out}"
        );
    }
}
