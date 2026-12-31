use super::{Drive, Picture, ShortcutTarget};
use std::fs::Metadata;
use std::mem::{size_of, zeroed};
use std::os::windows::fs::MetadataExt;
use windows::core::{w, Interface, HSTRING, PCWSTR, PWSTR};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{FILETIME, HANDLE, HWND, LPARAM, SIZE, SYSTEMTIME, WPARAM};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP,
};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    FILE_ATTRIBUTE_NORMAL,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile,
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, STGM_READ,
};
use windows::Win32::System::Diagnostics::Debug::{MiniDumpNormal, MiniDumpWriteDump};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetDoubleClickTime};
use windows::Win32::UI::Shell::{
    AssocQueryStringW, IShellItemImageFactory, IShellLinkW, SHCreateItemFromIDList,
    SHCreateItemFromParsingName, SHGetFileInfoW, SHSimpleIDListFromPath, ShellExecuteW, ShellLink,
    ASSOCF_NONE, ASSOCSTR, ASSOCSTR_FRIENDLYAPPNAME, SHFILEINFOW, SHGFI_TYPENAME,
    SHGFI_USEFILEATTRIBUTES, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
    SLGP_RAWPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, PeekMessageW, PostThreadMessageW, SystemParametersInfoW,
    TranslateMessage, MSG, PM_NOREMOVE, PM_REMOVE, SPI_GETCLIENTAREAANIMATION, SW_SHOWNORMAL,
    SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WM_NULL,
};

const REMOVABLE: u32 = 2;
const FIXED: u32 = 3;
const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;
const OFFLINE: u32 = 0x1000;
const RECALL: u32 = 0x0040_0000;
const EPOCH_GAP: i64 = 11_644_473_600;
const SPANISH: u16 = 0x0a;

fn text(buffer: &[u16]) -> String {
    let length = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..length])
}

pub fn drives() -> Vec<Drive> {
    let present = unsafe { GetLogicalDrives() };
    let system_root = std::env::var("SystemDrive").unwrap_or_else(|_| "C:".to_string());
    ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| present & (1 << i) != 0)
        .filter_map(|(_, letter)| {
            let path = format!("{letter}:\\");
            let root = HSTRING::from(&path);
            let kind = unsafe { GetDriveTypeW(&root) };
            if kind != FIXED && kind != REMOVABLE {
                return None;
            }
            let (mut label, mut format) = ([0u16; 261], [0u16; 64]);
            unsafe {
                GetVolumeInformationW(
                    &root,
                    Some(&mut label),
                    None,
                    None,
                    None,
                    Some(&mut format),
                )
            }
            .ok()?;
            let (mut total, mut free) = (0u64, 0u64);
            let _ = unsafe { GetDiskFreeSpaceExW(&root, Some(&mut free), Some(&mut total), None) };
            let removable = kind == REMOVABLE;
            let label = match (text(&label), removable) {
                (label, _) if !label.is_empty() => label,
                (_, true) => "USB".to_string(),
                (_, false) if spanish() => "Disco local".to_string(),
                _ => "Local disk".to_string(),
            };
            Some(Drive {
                label: format!("{label} ({letter}:)"),
                path,
                removable,
                system: system_root.starts_with(letter),
                format: text(&format),
                total,
                free,
            })
        })
        .collect()
}

pub fn hidden(data: &Metadata) -> bool {
    data.file_attributes() & HIDDEN != 0
}

pub fn system_file(data: &Metadata) -> bool {
    data.file_attributes() & SYSTEM != 0
}

pub fn online_only(data: &Metadata) -> bool {
    data.file_attributes() & (OFFLINE | RECALL) != 0
}

pub fn local_time(seconds: i64) -> i64 {
    let ticks = ((seconds + EPOCH_GAP) * 10_000_000) as u64;
    let utc = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut parts, mut local_parts) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let mut local = FILETIME::default();
    let converted = unsafe {
        FileTimeToSystemTime(&utc, &mut parts)
            .and_then(|_| SystemTimeToTzSpecificLocalTime(None, &parts, &mut local_parts))
            .and_then(|_| SystemTimeToFileTime(&local_parts, &mut local))
    };
    if converted.is_err() {
        return seconds;
    }
    let ticks = (local.dwHighDateTime as u64) << 32 | local.dwLowDateTime as u64;
    (ticks / 10_000_000) as i64 - EPOCH_GAP
}

type Task = Box<dyn FnOnce() + Send>;

static HOST: OnceLock<(Mutex<Sender<Task>>, u32)> = OnceLock::new();

pub fn start_host() {
    let (tasks, waiting) = channel::<Task>();
    let (ready, started) = channel();
    std::thread::spawn(move || {
        prepare_thread();
        let mut message = MSG::default();
        unsafe {
            let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
            let _ = ready.send(GetCurrentThreadId());
            while GetMessageW(&mut message, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&message);
                DispatchMessageW(&message);
                while let Ok(task) = waiting.try_recv() {
                    task();
                }
            }
        }
    });
    if let Ok(thread) = started.recv() {
        let _ = HOST.set((Mutex::new(tasks), thread));
    }
}

pub fn on_host(task: impl FnOnce() + Send + 'static) {
    let Some((tasks, thread)) = HOST.get() else { return };
    if tasks.lock().is_ok_and(|tasks| tasks.send(Box::new(task)).is_ok()) {
        let _ = unsafe { PostThreadMessageW(*thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

pub fn wake_window(owner: isize) {
    let _ = unsafe { EnableWindow(HWND(owner as *mut _), true) };
}

pub fn finish_messages() {
    let mut message = MSG::default();
    unsafe {
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

pub fn finish_thread() {
    finish_messages();
    unsafe { CoUninitialize() };
}

pub fn photograph(path: &std::path::Path) {
    use std::os::windows::io::AsRawHandle;
    let Ok(file) = std::fs::File::create(path) else { return };
    unsafe {
        let _ = MiniDumpWriteDump(
            GetCurrentProcess(),
            GetCurrentProcessId(),
            HANDLE(file.as_raw_handle()),
            MiniDumpNormal,
            None,
            None,
            None,
        );
    }
}

pub fn prepare_thread() {
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
}

pub fn picture(path: &str, size: u32, thumbnail: bool) -> Option<Picture> {
    let flags = if thumbnail {
        SIIGBF_RESIZETOFIT
    } else {
        SIIGBF_ICONONLY | SIIGBF_BIGGERSIZEOK
    };
    unsafe {
        let name = HSTRING::from(path);
        let factory: IShellItemImageFactory = match SHCreateItemFromParsingName(&name, None) {
            Ok(factory) => factory,
            Err(_) => {
                let list = SHSimpleIDListFromPath(&name);
                if list.is_null() {
                    return None;
                }
                let made = SHCreateItemFromIDList(list);
                CoTaskMemFree(Some(list as *const _));
                made.ok()?
            }
        };
        let side = size as i32;
        let bitmap = factory.GetImage(SIZE { cx: side, cy: side }, flags).ok()?;
        let picture = pixels(bitmap);
        let _ = DeleteObject(bitmap.into());
        picture
    }
}

unsafe fn pixels(bitmap: HBITMAP) -> Option<Picture> {
    let mut shape: BITMAP = zeroed();
    let read = GetObjectW(
        bitmap.into(),
        size_of::<BITMAP>() as i32,
        Some(&mut shape as *mut BITMAP as *mut _),
    );
    let (width, height) = (shape.bmWidth, shape.bmHeight.abs());
    if read == 0 || width <= 0 || height <= 0 || width > 1024 || height > 1024 {
        return None;
    }
    let mut header: BITMAPINFO = zeroed();
    header.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    header.bmiHeader.biWidth = width;
    header.bmiHeader.biHeight = -height;
    header.bmiHeader.biPlanes = 1;
    header.bmiHeader.biBitCount = 32;
    let mut rgba = vec![0u8; (width * height * 4) as usize];
    let context = CreateCompatibleDC(None);
    let lines = GetDIBits(
        context,
        bitmap,
        0,
        height as u32,
        Some(rgba.as_mut_ptr() as *mut _),
        &mut header,
        DIB_RGB_COLORS,
    );
    let _ = DeleteDC(context);
    if lines == 0 {
        return None;
    }
    let opaque = rgba.chunks_exact(4).all(|pixel| pixel[3] == 0);
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        if opaque {
            pixel[3] = 255;
        }
        for i in 0..3 {
            pixel[i] = pixel[i].min(pixel[3]);
        }
    }
    Some(Picture {
        width: width as u32,
        height: height as u32,
        rgba,
    })
}

fn association(extension: &str, wanted: ASSOCSTR) -> Option<String> {
    if extension.is_empty() {
        return None;
    }
    let mut buffer = [0u16; 260];
    let mut length = buffer.len() as u32;
    let found = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            wanted,
            &HSTRING::from(format!(".{extension}")),
            PCWSTR::null(),
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut length,
        )
    };
    found.is_ok().then(|| text(&buffer)).filter(|name| !name.is_empty())
}

pub fn kind(extension: &str) -> Option<String> {
    let sample = match extension {
        "" => HSTRING::from("file"),
        extension => HSTRING::from(format!("file.{extension}")),
    };
    unsafe {
        let mut info: SHFILEINFOW = zeroed();
        let found = SHGetFileInfoW(
            &sample,
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES,
        );
        let name = info.szTypeName;
        (found != 0).then(|| text(&name)).filter(|name| !name.is_empty())
    }
}

pub fn opens_with(extension: &str) -> Option<String> {
    association(extension, ASSOCSTR_FRIENDLYAPPNAME)
}

pub fn shortcut_target(path: &str) -> Option<ShortcutTarget> {
    let started = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let target = read_shortcut(path);
    if started.is_ok() {
        finish_thread();
    }
    let path = target?;
    let (exists, folder) = match std::fs::metadata(&path) {
        Ok(data) => (true, data.is_dir()),
        Err(error) => (error.kind() == std::io::ErrorKind::PermissionDenied, false),
    };
    Some(ShortcutTarget { path, exists, folder })
}

fn read_shortcut(path: &str) -> Option<String> {
    unsafe {
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path), STGM_READ).ok()?;
        let mut buffer = [0u16; 4096];
        let _ = link.GetPath(&mut buffer, std::ptr::null_mut(), 0);
        let found = text(&buffer);
        if !found.is_empty() {
            return Some(found);
        }
        buffer.fill(0);
        let _ = link.GetPath(&mut buffer, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32);
        let raw = text(&buffer);
        (!raw.is_empty()).then(|| crate::address::clean(&raw))
    }
}

pub fn open(path: &str) {
    let folder = crate::folder::parent(path).unwrap_or_default();
    let path = path.to_string();
    on_host(move || unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(path),
            None,
            &HSTRING::from(folder),
            SW_SHOWNORMAL,
        );
    });
}

pub fn open_terminal(folder: &str) {
    let folder = folder.to_string();
    on_host(move || unsafe {
        let folder = HSTRING::from(folder);
        let started = ShellExecuteW(None, w!("open"), w!("wt.exe"), w!("-d ."), &folder, SW_SHOWNORMAL);
        if started.0 as isize <= 32 {
            ShellExecuteW(None, w!("open"), w!("cmd.exe"), None, &folder, SW_SHOWNORMAL);
        }
    });
}

pub fn double_click() -> i64 {
    unsafe { GetDoubleClickTime() as i64 }
}

pub fn animations() -> bool {
    let mut enabled = 1i32;
    let _ = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut enabled as *mut i32 as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    enabled != 0
}

pub fn spanish() -> bool {
    unsafe { GetUserDefaultUILanguage() & 0x3ff == SPANISH }
}

fn setting(folder: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut length = size_of::<u32>() as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            folder,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as *mut _),
            Some(&mut length),
        )
    };
    read.is_ok().then_some(value)
}

pub fn text_scale() -> f32 {
    let percent = setting(w!("Software\\Microsoft\\Accessibility"), w!("TextScaleFactor"));
    percent.unwrap_or(100).clamp(100, 225) as f32 / 100.0
}

pub fn dark() -> Option<bool> {
    let light = setting(
        w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
        w!("AppsUseLightTheme"),
    );
    Some(light == Some(0))
}
