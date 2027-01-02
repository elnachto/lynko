use std::ffi::c_void;
use std::os::windows::process::CommandExt;
use std::path::Path;
use windows::core::{w, IUnknown, Interface, HRESULT, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{HANDLE, HINSTANCE};
use windows::Win32::Storage::IndexServer::{
    IFilter, CHUNK_NO_BREAK, CHUNK_TEXT, STAT_CHUNK,
};

type FromPath = unsafe extern "system" fn(PCWSTR, *mut c_void, *mut *mut c_void) -> HRESULT;

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryExW(name: PCWSTR, file: HANDLE, flags: u32) -> HINSTANCE;
    fn GetProcAddress(module: isize, name: *const u8) -> isize;
}

const SYSTEM_ONLY: u32 = 0x800;
const BELOW_NORMAL: u32 = 0x4000;
const NO_WINDOW: u32 = 0x0800_0000;
const INIT: i32 = 1 | 2 | 4 | 8 | 16;
const END_OF_CHUNKS: i32 = 0x8004_1700_u32 as i32;
const LAST_TEXT: i32 = 0x0004_1709;
const MOST_TROUBLES: usize = 64;

pub fn in_background(command: &mut std::process::Command) {
    command.creation_flags(BELOW_NORMAL | NO_WINDOW);
}

unsafe fn function(name: &[u8]) -> Option<isize> {
    let module = LoadLibraryExW(w!("query.dll"), HANDLE::default(), SYSTEM_ONLY).0 as isize;
    let found = if module == 0 { 0 } else { GetProcAddress(module, name.as_ptr()) };
    (found != 0).then_some(found)
}

unsafe fn taken(state: HRESULT, found: *mut c_void) -> Option<IFilter> {
    (state.is_ok() && !found.is_null()).then(|| IUnknown::from_raw(found))?.cast().ok()
}

unsafe fn from_path(path: &HSTRING) -> Option<IFilter> {
    let load = std::mem::transmute::<isize, FromPath>(function(b"LoadIFilter\0")?);
    let mut found = std::ptr::null_mut();
    let state = load(PCWSTR(path.as_ptr()), std::ptr::null_mut(), &mut found);
    taken(state, found)
}

unsafe fn words(filter: &IFilter, most: usize) -> Option<String> {
    let mut flags = 0;
    if filter.Init(INIT as u32, &[], &mut flags) < 0 {
        return None;
    }
    let mut output = String::new();
    let mut buffer = vec![0u16; 8192];
    let mut troubles = 0;
    while output.len() < most && troubles < MOST_TROUBLES {
        let mut chunk = STAT_CHUNK::default();
        let state = filter.GetChunk(&mut chunk);
        if state == END_OF_CHUNKS {
            break;
        }
        if state < 0 {
            troubles += 1;
            continue;
        }
        if chunk.breakType != CHUNK_NO_BREAK {
            output.push(' ');
        }
        if chunk.flags.0 & CHUNK_TEXT.0 == 0 {
            continue;
        }
        while output.len() < most {
            let mut length = buffer.len() as u32 - 1;
            let state = filter.GetText(&mut length, PWSTR(buffer.as_mut_ptr()));
            if state < 0 {
                break;
            }
            let length = (length as usize).min(buffer.len());
            output.push_str(&String::from_utf16_lossy(&buffer[..length]).replace('\0', " "));
            if state == LAST_TEXT {
                break;
            }
        }
    }
    Some(output)
}

pub fn document_text(path: &Path, most: usize) -> Option<String> {
    let path = HSTRING::from(path.as_os_str());
    unsafe { from_path(&path).and_then(|filter| words(&filter, most)) }
}
