use super::{Drive, MediaMeta, MenuLocation, OpenWithApp, Picture, RecentLink, RegHive, RegistryApp, ShortcutTarget, TaskbarState};
use std::collections::HashSet;
use std::fs::Metadata;
use std::mem::{size_of, zeroed};
use std::os::windows::fs::MetadataExt;
use windows::core::{w, BOOL, Interface, HSTRING, PCWSTR, PWSTR};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Mutex, OnceLock};
use windows::Win32::Foundation::{
    CloseHandle, COLORREF, FILETIME, HANDLE, HWND, LPARAM, LRESULT, PROPERTYKEY, RECT, SIZE,
    SYSTEMTIME, WPARAM,
};
use windows::Win32::Globalization::{GetUserDefaultUILanguage, MultiByteToWideChar, CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, CreateSolidBrush, DeleteDC, DeleteObject,
    EnumDisplayMonitors, FillRect, GetDC, GetDIBits, GetDeviceCaps, GetMonitorInfoW, GetObjectW,
    MonitorFromWindow, RedrawWindow, ReleaseDC, SelectObject, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    DIB_RGB_COLORS, HBITMAP, HDC, HMONITOR, LOGPIXELSX, MONITORINFO, MONITOR_DEFAULTTONEAREST,
    RDW_ALLCHILDREN, RDW_INVALIDATE,
};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDiskFreeSpaceExW, GetDriveTypeW, GetFileAttributesW, GetLogicalDrives,
    GetVolumeInformationW, GetVolumePathNameW, SetFileAttributesW, SetFileTime,
    FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FILE_WRITE_ATTRIBUTES, OPEN_EXISTING,
};
use windows::Win32::System::Com::{
    CLSIDFromString, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IDataObject,
    IPersistFile, IStream, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    STGM_READ, STGM_SHARE_DENY_NONE,
};
use windows::Win32::System::Diagnostics::Debug::{MiniDumpNormal, MiniDumpWriteDump};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, GetCurrentProcessId, GetCurrentThreadId, SetEvent,
    WaitForMultipleObjects, INFINITE,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegEnumKeyExW, RegGetValueW, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY,
    HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_NOTIFY, KEY_READ,
    REG_NOTIFY_CHANGE_LAST_SET, REG_NOTIFY_CHANGE_NAME, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ,
};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, GetDoubleClickTime};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::PropertiesSystem::{
    IInitializeWithFile, IInitializeWithStream,
};
use windows::Win32::UI::Shell::{
    AssocQueryStringW, BHID_DataObject, FileOpenDialog, IFileOpenDialog, IInitializeWithItem,
    IPreviewHandler, IShellItem, IShellItem2, IShellItemImageFactory, IShellLinkW, ITaskbarList3,
    SHAssocEnumHandlers,
    SHCreateItemFromIDList, SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists,
    SHDefExtractIconW, SHGetFileInfoW, SHGetKnownFolderPath, SHLoadIndirectString,
    SHOpenWithDialog, SHParseDisplayName, SHSimpleIDListFromPath, ShellExecuteW, ShellLink,
    TaskbarList, ASSOCF_INIT_DEFAULTTOSTAR, ASSOCF_NONE, ASSOCSTR, ASSOCSTR_FRIENDLYAPPNAME,
    ASSOCSTR_SHELLEXTENSION, ASSOC_FILTER_RECOMMENDED, FOLDERID_LocalAppDataLow, FOLDERID_Recent, SHAddToRecentDocs, SHARD_PATHW,
    FOLDERID_ProgramData, FOLDERID_SavedGames, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST,
    FOS_PICKFOLDERS, KF_FLAG_DEFAULT, OAIF_EXEC, OAIF_HIDE_REGISTRATION, OPENASINFO, SHFILEINFOW,
    SHGFI_ATTRIBUTES, SHGFI_DISPLAYNAME, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES,
    SIGDN_FILESYSPATH, SIIGBF_BIGGERSIZEOK, SIIGBF_ICONONLY, SIIGBF_RESIZETOFIT,
    SIIGBF_THUMBNAILONLY, SLGP_RAWPATH, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS,
    TBPF_NORMAL, TBPF_PAUSED,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyIcon, DestroyWindow, DispatchMessageW, DrawIconEx,
    EnumChildWindows, GetClassNameW, GetClientRect, GetForegroundWindow, GetIconInfo, GetMessageW,
    GetParent, GetWindow, GetWindowLongPtrW, GetWindowRect, IsChild, IsWindow, IsWindowVisible,
    MoveWindow, PeekMessageW, PostThreadMessageW, PrivateExtractIconsW, RegisterClassW,
    SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, SystemParametersInfoW,
    TranslateMessage, CS_HREDRAW, CS_VREDRAW, DI_NORMAL, GWLP_HWNDPARENT, GWLP_USERDATA, GW_CHILD,
    GW_OWNER, HICON, HWND_TOP, ICONINFO, MSG, PM_NOREMOVE, PM_REMOVE, SPI_GETCLIENTAREAANIMATION,
    SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SWP_SHOWWINDOW,
    SW_HIDE, SW_SHOWNORMAL, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, WINDOW_EX_STYLE, WM_APP,
    WM_DPICHANGED_AFTERPARENT, WM_ERASEBKGND, WM_NULL, WM_SIZE, WM_WINDOWPOSCHANGED, WNDCLASSW,
    WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
};

const REMOVABLE: u32 = 2;
const FIXED: u32 = 3;
const HIDDEN: u32 = 0x2;
const SYSTEM: u32 = 0x4;
const OFFLINE: u32 = 0x1000;
const RECALL: u32 = 0x0040_0000;
const REPARSE: u32 = 0x0400;
const EPOCH_GAP: i64 = 11_644_473_600;
const SPANISH: u16 = 0x0a;

pub(super) fn text(buffer: &[u16]) -> String {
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

pub fn is_reparse_point(data: &Metadata) -> bool {
    data.file_type().is_symlink() || (data.file_attributes() & REPARSE != 0)
}

pub fn set_hidden(path: &std::path::Path, hidden: bool) {
    let wide = HSTRING::from(path.as_os_str());
    let current = unsafe { GetFileAttributesW(&wide) };
    let flags = if current == u32::MAX {
        if hidden { FILE_ATTRIBUTE_HIDDEN } else { FILE_ATTRIBUTE_NORMAL }
    } else if hidden {
        FILE_FLAGS_AND_ATTRIBUTES(current | FILE_ATTRIBUTE_HIDDEN.0)
    } else {
        let cleared = current & !FILE_ATTRIBUTE_HIDDEN.0;
        if cleared == 0 {
            FILE_ATTRIBUTE_NORMAL
        } else {
            FILE_FLAGS_AND_ATTRIBUTES(cleared)
        }
    };
    let _ = unsafe { SetFileAttributesW(&wide, flags) };
}

pub fn free_space(folder: &str) -> Option<u64> {
    let mut probe = std::path::PathBuf::from(folder);
    while !probe.exists() {
        if !probe.pop() {
            return None;
        }
    }
    let wide = HSTRING::from(probe.as_os_str());
    let mut free = 0u64;
    unsafe { GetDiskFreeSpaceExW(&wide, Some(&mut free), None, None) }
        .ok()
        .map(|_| free)
}

#[repr(C)]
struct MemoryStatusEx {
    length: u32,
    memory_load: u32,
    total_phys: u64,
    avail_phys: u64,
    total_page_file: u64,
    avail_page_file: u64,
    total_virtual: u64,
    avail_virtual: u64,
    avail_extended_virtual: u64,
}

extern "system" {
    fn GlobalMemoryStatusEx(buffer: *mut MemoryStatusEx) -> i32;
}

pub fn available_memory_bytes() -> Option<u64> {
    let mut status = MemoryStatusEx {
        length: std::mem::size_of::<MemoryStatusEx>() as u32,
        memory_load: 0,
        total_phys: 0,
        avail_phys: 0,
        total_page_file: 0,
        avail_page_file: 0,
        total_virtual: 0,
        avail_virtual: 0,
        avail_extended_virtual: 0,
    };
    let ok = unsafe { GlobalMemoryStatusEx(&mut status) };
    if ok != 0 && status.avail_phys > 0 {
        Some(status.avail_phys)
    } else {
        None
    }
}

pub fn decode_oem_bytes(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    if bytes.is_empty() {
        return String::new();
    }
    let len = unsafe {
        MultiByteToWideChar(CP_OEMCP, MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0), bytes, None)
    };
    if len > 0 {
        let mut wide = vec![0u16; len as usize];
        let written = unsafe {
            MultiByteToWideChar(
                CP_OEMCP,
                MULTI_BYTE_TO_WIDE_CHAR_FLAGS(0),
                bytes,
                Some(&mut wide),
            )
        };
        if written > 0 {
            return String::from_utf16_lossy(&wide[..written as usize]);
        }
    }
    String::from_utf8_lossy(bytes).into_owned()
}

pub fn set_modified_time(path: &std::path::Path, unix_seconds: i64) {
    if unix_seconds <= 0 {
        return;
    }
    let Some(ticks) = unix_seconds
        .checked_add(EPOCH_GAP)
        .filter(|secs| *secs >= 0)
        .map(|secs| (secs as u64).saturating_mul(10_000_000))
    else {
        return;
    };
    let ft = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let wide = HSTRING::from(path.as_os_str());
    let Ok(handle) = (unsafe {
        CreateFileW(
            &wide,
            FILE_WRITE_ATTRIBUTES.0,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS,
            None,
        )
    }) else {
        return;
    };
    unsafe {
        let _ = SetFileTime(handle, None, None, Some(&ft));
        let _ = CloseHandle(handle);
    }
}

pub fn local_to_utc(local_seconds: i64) -> i64 {
    let Some(ticks) = local_seconds
        .checked_add(EPOCH_GAP)
        .filter(|secs| *secs >= 0)
        .map(|secs| (secs as u64).saturating_mul(10_000_000))
    else {
        return local_seconds;
    };
    let local = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    let (mut local_parts, mut utc_parts) = (SYSTEMTIME::default(), SYSTEMTIME::default());
    let mut utc = FILETIME::default();
    let converted = unsafe {
        FileTimeToSystemTime(&local, &mut local_parts)
            .and_then(|_| TzSpecificLocalTimeToSystemTime(None, &local_parts, &mut utc_parts))
            .and_then(|_| SystemTimeToFileTime(&utc_parts, &mut utc))
    };
    if converted.is_err() {
        return local_seconds;
    }
    let ticks = (utc.dwHighDateTime as u64) << 32 | utc.dwLowDateTime as u64;
    (ticks / 10_000_000) as i64 - EPOCH_GAP
}

pub fn perceived_type(extension: &str) -> String {
    if extension.is_empty() {
        return String::new();
    }
    let key = format!(".{}", extension.trim_start_matches('.').to_ascii_lowercase());
    reg_string(HKEY_CLASSES_ROOT, &key, Some("PerceivedType"))
        .map(|v| v.trim().to_ascii_lowercase())
        .unwrap_or_default()
}

pub struct MenuRegistryWatch {
    stop: isize,
    gen: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

impl MenuRegistryWatch {
    pub fn start(on_change: impl Fn() + Send + 'static) -> Option<Self> {
        let stop_handle = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let stop_raw = stop_handle.0 as isize;
        let gen = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(0));
        let gen_bg = std::sync::Arc::clone(&gen);
        std::thread::spawn(move || {
            let stop = HANDLE(stop_raw as *mut _);
            let places = ["*", "AllFilesystemObjects", "Directory", "Drive", "Folder", "PackagedCom\\Package"];
            let mut specs: Vec<(HKEY, String)> = places
                .iter()
                .flat_map(|place| [HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE].map(|root| (root, format!("Software\\Classes\\{place}"))))
                .collect();
            specs.push((
                HKEY_CURRENT_USER,
                "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository\\Packages".to_string(),
            ));
            let mut keys: Vec<HKEY> = Vec::new();
            let mut events: Vec<HANDLE> = vec![stop];
            let flags = REG_NOTIFY_CHANGE_NAME | REG_NOTIFY_CHANGE_LAST_SET;
            for (root, sub) in specs {
                let mut hkey = HKEY::default();
                let open = unsafe {
                    RegOpenKeyExW(root, &HSTRING::from(sub.as_str()), Some(0), KEY_NOTIFY, &mut hkey)
                };
                if open.is_err() {
                    continue;
                }
                let Ok(ev) = (unsafe { CreateEventW(None, false, false, None) }) else {
                    let _ = unsafe { RegCloseKey(hkey) };
                    continue;
                };
                if unsafe { RegNotifyChangeKeyValue(hkey, true, flags, Some(ev), true) }.is_err() {
                    let _ = unsafe { CloseHandle(ev) };
                    let _ = unsafe { RegCloseKey(hkey) };
                    continue;
                }
                keys.push(hkey);
                events.push(ev);
            }
            if keys.is_empty() {
                let _ = unsafe { CloseHandle(stop) };
                return;
            }
            loop {
                let res = unsafe { WaitForMultipleObjects(&events, false, INFINITE) };
                let idx = res.0 as usize;
                if idx == 0 || idx >= events.len() {
                    break;
                }
                let key_idx = idx - 1;
                let _ = unsafe {
                    RegNotifyChangeKeyValue(keys[key_idx], true, flags, Some(events[idx]), true)
                };
                gen_bg.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                on_change();
            }
            for ev in events {
                let _ = unsafe { CloseHandle(ev) };
            }
            for k in keys {
                let _ = unsafe { RegCloseKey(k) };
            }
        });
        Some(Self { stop: stop_raw, gen })
    }

    pub fn generation(&self) -> u64 {
        self.gen.load(std::sync::atomic::Ordering::Acquire)
    }
}

impl Drop for MenuRegistryWatch {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(HANDLE(self.stop as *mut _)) };
    }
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

pub fn picture_detailed(path: &str, size: u32, thumbnail: bool) -> Option<(Picture, u32, u32)> {
    let target = size.clamp(16, 512);
    let fetch = if thumbnail {
        target
    } else if target <= 48 {
        48
    } else {
        256
    };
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
        let mut raw = {
            let side = fetch as i32;
            let bitmap = factory.GetImage(SIZE { cx: side, cy: side }, flags).ok()?;
            let pic = pixels(bitmap);
            let _ = DeleteObject(bitmap.into());
            pic?
        };
        if !thumbnail && (raw.width < target || raw.height < target) && fetch < 256 {
            if let Ok(bitmap) = factory.GetImage(SIZE { cx: 256, cy: 256 }, flags) {
                let larger = pixels(bitmap);
                let _ = DeleteObject(bitmap.into());
                if let Some(larger) = larger {
                    if larger.width >= raw.width && larger.height >= raw.height {
                        raw = larger;
                    }
                }
            }
        }
        let (win_w, win_h) = (raw.width, raw.height);
        let final_pic = if raw.width > target || raw.height > target {
            downscale_lanczos3_fit(&raw, target).unwrap_or(raw)
        } else {
            raw
        };
        Some((final_pic, win_w, win_h))
    }
}

pub fn picture(path: &str, size: u32, thumbnail: bool) -> Option<Picture> {
    picture_detailed(path, size, thumbnail).map(|(pic, _, _)| pic)
}

pub(super) unsafe fn pixels(bitmap: HBITMAP) -> Option<Picture> {
    pixels_limited(bitmap, 1024)
}

unsafe fn pixels_limited(bitmap: HBITMAP, max_side: i32) -> Option<Picture> {
    let mut shape: BITMAP = zeroed();
    let read = GetObjectW(
        bitmap.into(),
        size_of::<BITMAP>() as i32,
        Some(&mut shape as *mut BITMAP as *mut _),
    );
    let (width, height) = (shape.bmWidth, shape.bmHeight.abs());
    if read == 0 || width <= 0 || height <= 0 || width > max_side || height > max_side {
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

pub fn thumbnail(path: &str, max_dim: u32) -> Option<Picture> {
    let side = max_dim.clamp(64, 2048) as i32;
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let bitmap = factory
            .GetImage(SIZE { cx: side, cy: side }, SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY)
            .ok()?;
        let picture = pixels_limited(bitmap, 4096);
        let _ = DeleteObject(bitmap.into());
        picture
    }
}

pub fn preview_image(path: &str, max_dim: u32) -> Option<Picture> {
    let side = max_dim.clamp(64, 2048) as i32;
    unsafe {
        let name = HSTRING::from(path);
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&name, None).ok()?;
        let bitmap = factory
            .GetImage(SIZE { cx: side, cy: side }, SIIGBF_RESIZETOFIT | SIIGBF_THUMBNAILONLY)
            .or_else(|_| factory.GetImage(SIZE { cx: side, cy: side }, SIIGBF_RESIZETOFIT))
            .ok()?;
        let pic = pixels_limited(bitmap, 4096);
        let _ = DeleteObject(bitmap.into());
        pic
    }
}

#[link(name = "shlwapi")]
extern "system" {
    fn SHCreateStreamOnFileEx(
        file: *const u16,
        mode: u32,
        attributes: u32,
        create: i32,
        template: *mut core::ffi::c_void,
        stream: *mut *mut core::ffi::c_void,
    ) -> i32;
}

pub fn preview_handler_clsid(path: &str) -> Option<String> {
    let ext = std::path::Path::new(path)
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{}", e.to_ascii_lowercase()))?;
    const PREV_IID: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";
    let ext_h = HSTRING::from(&ext);
    let iid_h = HSTRING::from(PREV_IID);
    let mut len = 0u32;
    let _ = unsafe {
        AssocQueryStringW(
            ASSOCF_INIT_DEFAULTTOSTAR,
            ASSOCSTR_SHELLEXTENSION,
            &ext_h,
            &iid_h,
            None,
            &mut len,
        )
    };
    if len > 1 && len < 128 {
        let mut buf = vec![0u16; len as usize];
        let hr = unsafe {
            AssocQueryStringW(
                ASSOCF_INIT_DEFAULTTOSTAR,
                ASSOCSTR_SHELLEXTENSION,
                &ext_h,
                &iid_h,
                Some(PWSTR(buf.as_mut_ptr())),
                &mut len,
            )
        };
        if hr.is_ok() {
            let s = text(&buf).trim().to_string();
            if s.starts_with('{') && s.ends_with('}') {
                return Some(s);
            }
        }
    }
    let direct = format!("{ext}\\ShellEx\\{PREV_IID}");
    if let Some(s) = reg_string(HKEY_CLASSES_ROOT, &direct, None) {
        let t = s.trim().to_string();
        if t.starts_with('{') && t.ends_with('}') {
            return Some(t);
        }
    }
    if let Some(prog_id) = reg_string(HKEY_CLASSES_ROOT, &ext, None) {
        let sub = format!("{}\\ShellEx\\{PREV_IID}", prog_id.trim());
        if let Some(s) = reg_string(HKEY_CLASSES_ROOT, &sub, None) {
            let t = s.trim().to_string();
            if t.starts_with('{') && t.ends_with('}') {
                return Some(t);
            }
        }
    }
    None
}

struct PreviewGateState {
    busy: bool,
    active_id: u64,
    active_cancel: Option<std::sync::Arc<std::sync::atomic::AtomicBool>>,
    active_tid: Option<std::sync::Arc<std::sync::atomic::AtomicU32>>,
}

struct PreviewGate {
    state: std::sync::Mutex<PreviewGateState>,
    done: std::sync::Condvar,
}

static PREVIEW_GATE: std::sync::OnceLock<PreviewGate> = std::sync::OnceLock::new();

fn preview_gate() -> &'static PreviewGate {
    PREVIEW_GATE.get_or_init(|| PreviewGate {
        state: std::sync::Mutex::new(PreviewGateState {
            busy: false,
            active_id: 0,
            active_cancel: None,
            active_tid: None,
        }),
        done: std::sync::Condvar::new(),
    })
}

fn pack_size(w: i32, h: i32) -> u64 {
    ((w.max(1) as u32 as u64) << 32) | (h.max(1) as u32 as u64)
}

fn unpack_size(packed: u64) -> (i32, i32) {
    let w = ((packed >> 32) as u32).max(1) as i32;
    let h = (packed as u32).max(1) as i32;
    (w, h)
}

fn live_host_size(host_hwnd: isize, latest: &std::sync::atomic::AtomicU64) -> (i32, i32) {
    let mut rc = RECT::default();
    if host_hwnd != 0
        && unsafe { IsWindow(Some(HWND(host_hwnd as *mut _))) }.as_bool()
        && unsafe { GetClientRect(HWND(host_hwnd as *mut _), &mut rc) }.is_ok()
    {
        let cw = rc.right - rc.left;
        let ch = rc.bottom - rc.top;
        if cw > 0 && ch > 0 {
            return (cw, ch);
        }
    }
    unpack_size(latest.load(std::sync::atomic::Ordering::Acquire))
}

pub struct PreviewHost {
    id: u64,
    host_hwnd: isize,
    thread_id: std::sync::Arc<std::sync::atomic::AtomicU32>,
    cancelled: std::sync::Arc<std::sync::atomic::AtomicBool>,
    latest_size: std::sync::Arc<std::sync::atomic::AtomicU64>,
}

const PREVIEW_RESIZE_MSG: u32 = WM_APP + 11;
const PREVIEW_QUIT_MSG: u32 = WM_APP + 12;
const PREVIEW_SYNC_MSG: u32 = WM_APP + 13;

const EVENT_OBJECT_CREATE: u32 = 0x8000;
const EVENT_OBJECT_SHOW: u32 = 0x8002;
const EVENT_OBJECT_LOCATIONCHANGE: u32 = 0x800B;
const WINEVENT_OUTOFCONTEXT: u32 = 0x0000;
const WINEVENT_SKIPOWNPROCESS: u32 = 0x0002;
const OBJID_WINDOW: i32 = 0;

type WinEventProc = unsafe extern "system" fn(
    isize,
    u32,
    HWND,
    i32,
    i32,
    u32,
    u32,
);

#[link(name = "user32")]
extern "system" {
    fn SetWinEventHook(
        event_min: u32,
        event_max: u32,
        hmod: isize,
        cb: WinEventProc,
        id_process: u32,
        id_thread: u32,
        flags: u32,
    ) -> isize;
    fn UnhookWinEvent(hook: isize) -> i32;
}

static PREVIEW_HOST_CLASS: OnceLock<()> = OnceLock::new();
static PREVIEW_HOST_THREADS: OnceLock<Mutex<std::collections::HashMap<isize, u32>>> = OnceLock::new();

fn preview_host_threads() -> &'static Mutex<std::collections::HashMap<isize, u32>> {
    PREVIEW_HOST_THREADS.get_or_init(|| Mutex::new(std::collections::HashMap::new()))
}

struct PreviewEventState {
    host: isize,
    tid: u32,
    last_post: Option<std::time::Instant>,
    syncing: bool,
}

thread_local! {
    static PREVIEW_EVENT_STATE: std::cell::RefCell<Option<PreviewEventState>> = const { std::cell::RefCell::new(None) };
}

unsafe fn window_class_name(hwnd: HWND) -> String {
    let mut buf = [0u16; 128];
    let n = GetClassNameW(hwnd, &mut buf);
    if n > 0 {
        String::from_utf16_lossy(&buf[..n as usize])
    } else {
        String::new()
    }
}

unsafe fn child_drifted_from_host(host: HWND, child: HWND) -> bool {
    if !IsWindowVisible(child).as_bool() {
        return false;
    }
    let mut host_wr = RECT::default();
    let mut host_cr = RECT::default();
    let mut ch_wr = RECT::default();
    if GetWindowRect(host, &mut host_wr).is_err()
        || GetClientRect(host, &mut host_cr).is_err()
        || GetWindowRect(child, &mut ch_wr).is_err()
    {
        return false;
    }
    let cw = host_cr.right - host_cr.left;
    let ch = host_cr.bottom - host_cr.top;
    if cw <= 4 || ch <= 4 {
        return false;
    }
    let cls = window_class_name(child);
    if cls == "Intermediate D3D Window" {
        return (ch_wr.left - host_wr.left).abs() > 2 || (ch_wr.top - host_wr.top).abs() > 2;
    }
    let is_direct = GetParent(child).ok() == Some(host);
    let is_webview = matches!(
        cls.as_str(),
        "PdfWebviewPreview"
            | "Chrome_WidgetWin_0"
            | "Chrome_WidgetWin_1"
            | "Chrome_RenderWidgetHostHWND"
    );
    if !is_direct && !is_webview {
        return false;
    }
    let ch_w = ch_wr.right - ch_wr.left;
    let ch_h = ch_wr.bottom - ch_wr.top;
    (ch_wr.left - host_wr.left).abs() > 2
        || (ch_wr.top - host_wr.top).abs() > 2
        || (ch_w - cw).abs() > 2
        || (ch_h - ch).abs() > 2
}

unsafe extern "system" fn preview_win_event_proc(
    _hook: isize,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW || hwnd.0.is_null() {
        return;
    }
    if event != EVENT_OBJECT_CREATE
        && event != EVENT_OBJECT_SHOW
        && event != EVENT_OBJECT_LOCATIONCHANGE
    {
        return;
    }
    PREVIEW_EVENT_STATE.with(|slot| {
        let Ok(mut guard) = slot.try_borrow_mut() else { return };
        let Some(state) = guard.as_mut() else { return };
        if state.syncing || state.host == 0 {
            return;
        }
        let host = HWND(state.host as *mut _);
        if !IsWindow(Some(host)).as_bool() || !IsChild(host, hwnd).as_bool() {
            return;
        }
        let should_sync = event != EVENT_OBJECT_LOCATIONCHANGE || child_drifted_from_host(host, hwnd);
        if !should_sync {
            return;
        }
        let now = std::time::Instant::now();
        if let Some(prev) = state.last_post {
            if now.duration_since(prev) < std::time::Duration::from_millis(60) {
                return;
            }
        }
        state.last_post = Some(now);
        let _ = PostThreadMessageW(state.tid, PREVIEW_SYNC_MSG, WPARAM(0), LPARAM(0));
    });
}

struct ChildFixCtx {
    host: HWND,
    host_wr: RECT,
    cw: i32,
    ch: i32,
}

unsafe extern "system" fn fix_preview_child_proc(child: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &*(lparam.0 as *const ChildFixCtx);
    if !IsWindowVisible(child).as_bool() {
        return BOOL(1);
    }
    let cls = window_class_name(child);
    if cls == "Intermediate D3D Window" {
        return BOOL(1);
    }
    let is_direct = GetParent(child).ok() == Some(ctx.host);
    let is_webview = matches!(
        cls.as_str(),
        "PdfWebviewPreview"
            | "Chrome_WidgetWin_0"
            | "Chrome_WidgetWin_1"
            | "Chrome_RenderWidgetHostHWND"
    );
    if !is_direct && !is_webview {
        return BOOL(1);
    }
    let mut wr = RECT::default();
    if GetWindowRect(child, &mut wr).is_ok() {
        let w = wr.right - wr.left;
        let h = wr.bottom - wr.top;
        if (wr.left - ctx.host_wr.left).abs() > 2
            || (wr.top - ctx.host_wr.top).abs() > 2
            || (w - ctx.cw).abs() > 2
            || (h - ctx.ch).abs() > 2
        {
            let _ = SetWindowPos(
                child,
                None,
                0,
                0,
                ctx.cw.max(1),
                ctx.ch.max(1),
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
            );
        }
    }
    BOOL(1)
}

unsafe fn sync_preview_children(host: HWND, cw: i32, ch: i32) {
    let mut host_wr = RECT::default();
    if GetWindowRect(host, &mut host_wr).is_err() {
        return;
    }
    let ctx = ChildFixCtx {
        host,
        host_wr,
        cw,
        ch,
    };
    let _ = EnumChildWindows(
        Some(host),
        Some(fix_preview_child_proc),
        LPARAM(&ctx as *const ChildFixCtx as isize),
    );
}

unsafe fn host_covered_by_child(host: HWND, rc: &RECT) -> bool {
    let cw = rc.right - rc.left;
    let ch = rc.bottom - rc.top;
    if cw <= 0 || ch <= 0 {
        return false;
    }
    let Ok(child) = GetWindow(host, GW_CHILD) else {
        return false;
    };
    if child.0.is_null() || !IsWindowVisible(child).as_bool() {
        return false;
    }
    let mut cr = RECT::default();
    if GetClientRect(child, &mut cr).is_err() {
        return false;
    }
    (cr.right - cr.left) >= cw - 2 && (cr.bottom - cr.top) >= ch - 2
}

unsafe extern "system" fn preview_host_wndproc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if msg == WM_ERASEBKGND {
        let mut rc = RECT::default();
        if GetClientRect(hwnd, &mut rc).is_ok() {
            if host_covered_by_child(hwnd, &rc) {
                return LRESULT(1);
            }
            let hdc = HDC(wparam.0 as *mut _);
            let color = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as u32;
            let brush = CreateSolidBrush(COLORREF(color));
            let _ = FillRect(hdc, &rc, brush);
            let _ = DeleteObject(brush.into());
            return LRESULT(1);
        }
    }
    if msg == WM_SIZE || msg == WM_WINDOWPOSCHANGED || msg == WM_DPICHANGED_AFTERPARENT {
        if let Ok(map) = preview_host_threads().lock() {
            if let Some(&tid) = map.get(&(hwnd.0 as isize)) {
                if tid != 0 {
                    let _ = PostThreadMessageW(tid, PREVIEW_RESIZE_MSG, WPARAM(0), LPARAM(0));
                }
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

fn ensure_preview_host_class() {
    PREVIEW_HOST_CLASS.get_or_init(|| unsafe {
        let wc = WNDCLASSW {
            style: CS_HREDRAW | CS_VREDRAW,
            lpfnWndProc: Some(preview_host_wndproc),
            lpszClassName: w!("LynkoPreviewHost"),
            ..zeroed()
        };
        let _ = RegisterClassW(&wc);
    });
}

impl PreviewHost {
    pub fn start(
        parent_hwnd: isize,
        rect: (i32, i32, i32, i32),
        bg_rgb: [u8; 3],
        path: &str,
        on_result: impl FnOnce(bool) + Send + 'static,
        on_cleanup: impl FnOnce(isize) + Send + 'static,
    ) -> Option<Self> {
        if parent_hwnd == 0 {
            return None;
        }
        let clsid_str = preview_handler_clsid(path)?;
        ensure_preview_host_class();
        let (x, y, w, h) = rect;
        let host = unsafe {
            CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("LynkoPreviewHost"),
                w!(""),
                WS_CHILD | WS_CLIPCHILDREN | WS_CLIPSIBLINGS,
                x,
                y,
                w.max(1),
                h.max(1),
                Some(HWND(parent_hwnd as *mut _)),
                None,
                None,
                None,
            )
            .ok()?
        };
        let colorref = (bg_rgb[0] as u32) | ((bg_rgb[1] as u32) << 8) | ((bg_rgb[2] as u32) << 16);
        unsafe {
            SetWindowLongPtrW(host, GWLP_USERDATA, colorref as isize);
        }
        let host_raw = host.0 as isize;
        let thread_id = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let cancelled = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let latest_size = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(pack_size(w, h)));

        let id = {
            let gate = preview_gate();
            if let Ok(mut guard) = gate.state.lock() {
                if let Some(prev_cancel) = guard.active_cancel.take() {
                    prev_cancel.store(true, std::sync::atomic::Ordering::Release);
                }
                if let Some(prev_tid) = guard.active_tid.take() {
                    let tid = prev_tid.load(std::sync::atomic::Ordering::Acquire);
                    if tid != 0 {
                        unsafe {
                            let _ = PostThreadMessageW(tid, PREVIEW_QUIT_MSG, WPARAM(0), LPARAM(0));
                        }
                    }
                }
                guard.active_id = guard.active_id.wrapping_add(1).max(1);
                guard.active_cancel = Some(std::sync::Arc::clone(&cancelled));
                guard.active_tid = Some(std::sync::Arc::clone(&thread_id));
                guard.active_id
            } else {
                1
            }
        };

        let tid_clone = std::sync::Arc::clone(&thread_id);
        let cancel_clone = std::sync::Arc::clone(&cancelled);
        let size_clone = std::sync::Arc::clone(&latest_size);
        let file_path = path.to_string();
        std::thread::spawn(move || {
            let tid = unsafe { GetCurrentThreadId() };
            tid_clone.store(tid, std::sync::atomic::Ordering::Release);
            if let Ok(mut map) = preview_host_threads().lock() {
                map.insert(host_raw, tid);
            }
            unsafe {
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
            }

            let gate = preview_gate();
            let mut acquired = false;
            if let Ok(mut guard) = gate.state.lock() {
                let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1500);
                while guard.busy && !cancel_clone.load(std::sync::atomic::Ordering::Acquire) {
                    let now = std::time::Instant::now();
                    if now >= deadline {
                        guard.busy = false;
                        break;
                    }
                    let wait = deadline.saturating_duration_since(now);
                    match gate.done.wait_timeout(guard, wait) {
                        Ok((g, _)) => guard = g,
                        Err(e) => {
                            guard = e.into_inner().0;
                            break;
                        }
                    }
                }
                if !cancel_clone.load(std::sync::atomic::Ordering::Acquire) && guard.active_id == id {
                    guard.busy = true;
                    acquired = true;
                }
            }

            if !acquired || cancel_clone.load(std::sync::atomic::Ordering::Acquire) {
                on_result(false);
                on_cleanup(host_raw);
                return;
            }

            let com_ok = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok();
            let handler: Option<IPreviewHandler> = (|| unsafe {
                let clsid_h = HSTRING::from(&clsid_str);
                let clsid = CLSIDFromString(&clsid_h).ok()?;
                let ph: IPreviewHandler = CoCreateInstance(&clsid, None, CLSCTX_LOCAL_SERVER)
                    .or_else(|_| CoCreateInstance(&clsid, None, CLSCTX_INPROC_SERVER))
                    .ok()?;
                if cancel_clone.load(std::sync::atomic::Ordering::Acquire) {
                    let _ = ph.Unload();
                    return None;
                }
                let initialized = init_preview_handler(&ph, &file_path);
                if !initialized || cancel_clone.load(std::sync::atomic::Ordering::Acquire) {
                    let _ = ph.Unload();
                    return None;
                }
                let (cw, ch) = live_host_size(host_raw, &size_clone);
                let rc = RECT {
                    left: 0,
                    top: 0,
                    right: cw.max(1),
                    bottom: ch.max(1),
                };
                if ph.SetWindow(HWND(host_raw as *mut _), &rc).is_err() {
                    let _ = ph.Unload();
                    return None;
                }
                if cancel_clone.load(std::sync::atomic::Ordering::Acquire) {
                    let _ = ph.Unload();
                    return None;
                }
                if ph.DoPreview().is_err() {
                    let _ = ph.Unload();
                    return None;
                }
                let (nw, nh) = live_host_size(host_raw, &size_clone);
                let rc2 = RECT {
                    left: 0,
                    top: 0,
                    right: nw.max(1),
                    bottom: nh.max(1),
                };
                let _ = ph.SetRect(&rc2);
                Some(ph)
            })();

            if let Some(handler) = handler {
                if !cancel_clone.load(std::sync::atomic::Ordering::Acquire) {
                    on_result(true);
                    let mut last_rect = live_host_size(host_raw, &size_clone);
                    PREVIEW_EVENT_STATE.with(|slot| {
                        *slot.borrow_mut() = Some(PreviewEventState {
                            host: host_raw,
                            tid,
                            last_post: None,
                            syncing: false,
                        });
                    });
                    let hook = unsafe {
                        SetWinEventHook(
                            EVENT_OBJECT_CREATE,
                            EVENT_OBJECT_LOCATIONCHANGE,
                            0,
                            preview_win_event_proc,
                            0,
                            0,
                            WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                        )
                    };
                    let mut msg = MSG::default();
                    unsafe {
                        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                            if msg.message == PREVIEW_QUIT_MSG
                                || cancel_clone.load(std::sync::atomic::Ordering::Acquire)
                            {
                                break;
                            }
                            if msg.message == PREVIEW_RESIZE_MSG || msg.message == PREVIEW_SYNC_MSG {
                                let (nw, nh) = live_host_size(host_raw, &size_clone);
                                let nudge = msg.message == PREVIEW_SYNC_MSG || (nw, nh) == last_rect;
                                PREVIEW_EVENT_STATE.with(|slot| {
                                    if let Ok(mut g) = slot.try_borrow_mut() {
                                        if let Some(st) = g.as_mut() {
                                            st.syncing = true;
                                        }
                                    }
                                });
                                if nudge && nw > 2 {
                                    let rc_nudge = RECT {
                                        left: 0,
                                        top: 0,
                                        right: (nw - 1).max(1),
                                        bottom: nh.max(1),
                                    };
                                    let _ = handler.SetRect(&rc_nudge);
                                }
                                let rc = RECT {
                                    left: 0,
                                    top: 0,
                                    right: nw.max(1),
                                    bottom: nh.max(1),
                                };
                                let _ = handler.SetRect(&rc);
                                last_rect = (nw, nh);
                                let host = HWND(host_raw as *mut _);
                                if IsWindow(Some(host)).as_bool() {
                                    sync_preview_children(host, nw, nh);
                                    let _ = RedrawWindow(
                                        Some(host),
                                        None,
                                        None,
                                        RDW_INVALIDATE | RDW_ALLCHILDREN,
                                    );
                                }
                                PREVIEW_EVENT_STATE.with(|slot| {
                                    if let Ok(mut g) = slot.try_borrow_mut() {
                                        if let Some(st) = g.as_mut() {
                                            st.syncing = false;
                                            st.last_post = Some(std::time::Instant::now());
                                        }
                                    }
                                });
                                continue;
                            }
                            let _ = TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                    if hook != 0 {
                        unsafe {
                            let _ = UnhookWinEvent(hook);
                        }
                    }
                    PREVIEW_EVENT_STATE.with(|slot| {
                        *slot.borrow_mut() = None;
                    });
                } else {
                    on_result(false);
                }
                unsafe {
                    let _ = handler.Unload();
                    drop(handler);
                }
            } else {
                on_result(false);
            }

            if let Ok(mut map) = preview_host_threads().lock() {
                map.remove(&host_raw);
            }

            if com_ok {
                unsafe { CoUninitialize() };
            }

            if let Ok(mut guard) = gate.state.lock() {
                if guard.active_id == id {
                    guard.active_cancel = None;
                    guard.active_tid = None;
                }
                guard.busy = false;
                gate.done.notify_all();
            }
            on_cleanup(host_raw);
        });

        Some(Self {
            id,
            host_hwnd: host_raw,
            thread_id,
            cancelled,
            latest_size,
        })
    }

    pub fn resize(&self, rect: (i32, i32, i32, i32)) {
        let (x, y, w, h) = rect;
        let w = w.max(1);
        let h = h.max(1);
        self.latest_size
            .store(pack_size(w, h), std::sync::atomic::Ordering::Release);
        unsafe {
            let hwnd = HWND(self.host_hwnd as *mut _);
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = MoveWindow(hwnd, x, y, w, h, true);
            }
            let tid = self.thread_id.load(std::sync::atomic::Ordering::Acquire);
            if tid != 0 {
                let _ = PostThreadMessageW(
                    tid,
                    PREVIEW_RESIZE_MSG,
                    WPARAM(w as usize),
                    LPARAM(h as isize),
                );
            }
        }
    }

    pub fn set_visible(&self, visible: bool) {
        unsafe {
            let hwnd = HWND(self.host_hwnd as *mut _);
            if !IsWindow(Some(hwnd)).as_bool() {
                return;
            }
            if visible {
                let _ = SetWindowPos(
                    hwnd,
                    None,
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_SHOWWINDOW,
                );
                let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
            } else {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }

    pub fn force_sync(&self) {
        let tid = self.thread_id.load(std::sync::atomic::Ordering::Acquire);
        if tid != 0 {
            unsafe {
                let _ = PostThreadMessageW(tid, PREVIEW_SYNC_MSG, WPARAM(0), LPARAM(0));
            }
        }
    }

    pub fn stop(self) {
        self.cancelled.store(true, std::sync::atomic::Ordering::Release);
        unsafe {
            let hwnd = HWND(self.host_hwnd as *mut _);
            if IsWindow(Some(hwnd)).as_bool() {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
            let tid = self.thread_id.load(std::sync::atomic::Ordering::Acquire);
            if tid != 0 {
                let _ = PostThreadMessageW(tid, PREVIEW_QUIT_MSG, WPARAM(0), LPARAM(0));
            }
        }
        let gate = preview_gate();
        if let Ok(mut guard) = gate.state.lock() {
            if guard.active_id == self.id {
                guard.active_cancel = None;
                guard.active_tid = None;
            }
            gate.done.notify_all();
        }
    }
}

pub fn destroy_child_window(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let h = HWND(hwnd as *mut _);
        if IsWindow(Some(h)).as_bool() {
            let _ = ShowWindow(h, SW_HIDE);
            let _ = DestroyWindow(h);
        }
    }
}

pub fn window_client_size(hwnd: isize) -> Option<(i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    let mut rc = RECT::default();
    unsafe { GetClientRect(HWND(hwnd as *mut _), &mut rc) }.ok()?;
    Some((rc.right - rc.left, rc.bottom - rc.top))
}

#[link(name = "user32")]
extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
}

pub fn window_dpi(hwnd: isize) -> u32 {
    if hwnd == 0 {
        return 96;
    }
    let dpi = unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) };
    if dpi == 0 { 96 } else { dpi }
}

pub fn foreground_window() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}

pub fn is_window_or_descendant_foreground(hwnd: isize) -> bool {
    if hwnd == 0 {
        return false;
    }
    unsafe {
        let target = HWND(hwnd as *mut _);
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        if fg == target || IsChild(target, fg).as_bool() {
            return true;
        }
        if let Ok(owner) = GetWindow(fg, GW_OWNER) {
            if owner == target {
                return true;
            }
        }
        false
    }
}

pub fn media_meta(path: &str) -> MediaMeta {
    let mut out = MediaMeta::default();
    let hpath = HSTRING::from(path);
    unsafe {
        let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem2>(&hpath, None) else {
            return out;
        };
        let pkey_duration = PROPERTYKEY {
            fmtid: windows_core::GUID::from_u128(0x64440490_4C8B_11D1_8B70_080036B11A03),
            pid: 3,
        };
        let pkey_vid_w = PROPERTYKEY {
            fmtid: windows_core::GUID::from_u128(0x64440491_4C8B_11D1_8B70_080036B11A03),
            pid: 3,
        };
        let pkey_vid_h = PROPERTYKEY {
            fmtid: windows_core::GUID::from_u128(0x64440491_4C8B_11D1_8B70_080036B11A03),
            pid: 4,
        };
        let pkey_img_w = PROPERTYKEY {
            fmtid: windows_core::GUID::from_u128(0x6444048F_4C8B_11D1_8B70_080036B11A03),
            pid: 3,
        };
        let pkey_img_h = PROPERTYKEY {
            fmtid: windows_core::GUID::from_u128(0x6444048F_4C8B_11D1_8B70_080036B11A03),
            pid: 4,
        };
        if let Ok(ticks) = item.GetUInt64(&pkey_duration) {
            if ticks > 0 {
                out.duration_secs = Some(ticks as f64 / 10_000_000.0);
            }
        }
        if let Ok(w) = item.GetUInt32(&pkey_vid_w) {
            if w > 0 {
                out.width = Some(w);
            }
        }
        if let Ok(h) = item.GetUInt32(&pkey_vid_h) {
            if h > 0 {
                out.height = Some(h);
            }
        }
        if out.width.is_none() {
            if let Ok(w) = item.GetUInt32(&pkey_img_w) {
                if w > 0 {
                    out.width = Some(w);
                }
            }
        }
        if out.height.is_none() {
            if let Ok(h) = item.GetUInt32(&pkey_img_h) {
                if h > 0 {
                    out.height = Some(h);
                }
            }
        }
    }
    out
}

unsafe fn init_preview_handler(handler: &IPreviewHandler, path: &str) -> bool {
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    if let Ok(with_stream) = handler.cast::<IInitializeWithStream>() {
        let mut raw_stream: *mut core::ffi::c_void = std::ptr::null_mut();
        let hr = SHCreateStreamOnFileEx(
            wide.as_ptr(),
            (STGM_READ | STGM_SHARE_DENY_NONE).0,
            0,
            0,
            std::ptr::null_mut(),
            &mut raw_stream,
        );
        if hr >= 0 && !raw_stream.is_null() {
            let stream = IStream::from_raw(raw_stream);
            if with_stream.Initialize(&stream, STGM_READ.0).is_ok() {
                return true;
            }
        }
    }
    if let Ok(with_file) = handler.cast::<IInitializeWithFile>() {
        let hpath = HSTRING::from(path);
        if with_file.Initialize(&hpath, STGM_READ.0).is_ok() {
            return true;
        }
    }
    if let Ok(with_item) = handler.cast::<IInitializeWithItem>() {
        let hpath = HSTRING::from(path);
        if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(&hpath, None) {
            if with_item.Initialize(&item, STGM_READ.0).is_ok() {
                return true;
            }
        }
    }
    false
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

pub fn recent_links(most: usize) -> Vec<RecentLink> {
    let Some(folder) = known_folder_path(&FOLDERID_Recent) else { return Vec::new() };
    let Ok(items) = std::fs::read_dir(folder) else { return Vec::new() };
    let mut links: Vec<(i64, String)> = items
        .flatten()
        .map(|item| (item.path().to_string_lossy().into_owned(), item))
        .filter(|(path, _)| path.to_ascii_lowercase().ends_with(".lnk"))
        .filter_map(|(path, item)| {
            let opened = item.metadata().ok()?.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
            Some((opened.as_secs() as i64, path))
        })
        .collect();
    links.sort_by(|one, other| other.cmp(one));
    let started = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let found = links
        .into_iter()
        .take(most)
        .filter_map(|(opened, link)| read_shortcut(&link).map(|target| RecentLink { link, target, opened }))
        .collect();
    if started.is_ok() {
        finish_thread();
    }
    found
}

fn remembers_recents() -> bool {
    const PLACE: PCWSTR = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced");
    let (mut value, mut size) = (1u32, size_of::<u32>() as u32);
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PLACE,
            w!("Start_TrackDocs"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
    };
    read.is_err() || value != 0
}

fn remember_recent(path: &str) {
    let end = crate::folder::extension(path);
    let plain = !matches!(end.as_str(), "" | "exe" | "com" | "bat" | "cmd" | "msi" | "lnk" | "url" | "scr" | "ps1");
    if plain && remembers_recents() && std::path::Path::new(path).is_file() {
        let wide = HSTRING::from(path);
        unsafe { SHAddToRecentDocs(SHARD_PATHW.0 as u32, Some(wide.as_ptr().cast())) };
    }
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
            &HSTRING::from(path.as_str()),
            None,
            &HSTRING::from(folder),
            SW_SHOWNORMAL,
        );
        remember_recent(&path);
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

unsafe fn take_pwstr(raw: PWSTR) -> String {
    if raw.is_null() {
        return String::new();
    }
    let value = raw.to_string().unwrap_or_default();
    CoTaskMemFree(Some(raw.0 as *const _));
    value
}

unsafe fn icon_pixels(icon: HICON, size: u32) -> Option<Picture> {
    let side = size.clamp(16, 256) as i32;
    let mut info: BITMAPINFO = zeroed();
    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = side;
    info.bmiHeader.biHeight = -side;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    let dc = CreateCompatibleDC(None);
    if dc.is_invalid() {
        return None;
    }
    let mut bits = std::ptr::null_mut();
    let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) else {
        let _ = DeleteDC(dc);
        return None;
    };
    if bits.is_null() {
        let _ = DeleteObject(bitmap.into());
        let _ = DeleteDC(dc);
        return None;
    }
    let byte_len = (side * side * 4) as usize;
    std::ptr::write_bytes(bits as *mut u8, 0, byte_len);
    let previous = SelectObject(dc, bitmap.into());
    let drawn = DrawIconEx(dc, 0, 0, icon, side, side, 0, None, DI_NORMAL).is_ok();
    let mut rgba = if drawn {
        std::slice::from_raw_parts(bits as *const u8, byte_len).to_vec()
    } else {
        Vec::new()
    };
    let _ = SelectObject(dc, previous);
    let _ = DeleteObject(bitmap.into());
    let _ = DeleteDC(dc);
    if !drawn || rgba.is_empty() {
        return None;
    }
    let has_alpha = rgba.chunks_exact(4).any(|pixel| pixel[3] != 0);
    let has_color = rgba.chunks_exact(4).any(|pixel| pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0);
    if !has_alpha && !has_color {
        return None;
    }
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
        if !has_alpha && (pixel[0] != 0 || pixel[1] != 0 || pixel[2] != 0) {
            pixel[3] = 255;
        }
        for i in 0..3 {
            pixel[i] = pixel[i].min(pixel[3]);
        }
    }
    Some(Picture {
        width: side as u32,
        height: side as u32,
        rgba,
    })
}

fn lanczos3(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1e-6 {
        return 1.0;
    }
    if ax >= 3.0 {
        return 0.0;
    }
    let px = std::f32::consts::PI * ax;
    let p3 = px / 3.0;
    (px.sin() / px) * (p3.sin() / p3)
}

pub(super) fn downscale_lanczos3(src: &Picture, dst_size: u32) -> Option<Picture> {
    downscale_lanczos3_to(src, dst_size, dst_size)
}

pub(super) fn downscale_lanczos3_fit(src: &Picture, max_side: u32) -> Option<Picture> {
    if src.width == 0 || src.height == 0 || max_side == 0 {
        return None;
    }
    if src.width <= max_side && src.height <= max_side {
        return Some(src.clone());
    }
    let (dst_w, dst_h) = if src.width >= src.height {
        let h = ((src.height as f64 * max_side as f64) / src.width as f64)
            .round()
            .clamp(1.0, max_side as f64) as u32;
        (max_side, h)
    } else {
        let w = ((src.width as f64 * max_side as f64) / src.height as f64)
            .round()
            .clamp(1.0, max_side as f64) as u32;
        (w, max_side)
    };
    downscale_lanczos3_to(src, dst_w, dst_h)
}

fn downscale_lanczos3_to(src: &Picture, dst_w: u32, dst_h: u32) -> Option<Picture> {
    if src.width < dst_w || src.height < dst_h || dst_w == 0 || dst_h == 0 {
        return None;
    }
    if src.width == dst_w && src.height == dst_h {
        return Some(src.clone());
    }
    let sw = src.width as usize;
    let sh = src.height as usize;
    let dw = dst_w as usize;
    let dh = dst_h as usize;
    if src.rgba.len() != sw * sh * 4 {
        return None;
    }
    let scale_x = sw as f32 / dw as f32;
    let scale_y = sh as f32 / dh as f32;
    let rad_x = 3.0 * scale_x.max(1.0);
    let rad_y = 3.0 * scale_y.max(1.0);

    let mut tmp = vec![0f32; dw * sh * 4];
    for dx in 0..dw {
        let center = (dx as f32 + 0.5) * scale_x - 0.5;
        let left = (center - rad_x).floor().max(0.0) as usize;
        let right = (center + rad_x).ceil().min((sw - 1) as f32) as usize;
        let mut weights = Vec::with_capacity(right - left + 1);
        let mut sum = 0.0f32;
        for sx in left..=right {
            let w = lanczos3((sx as f32 - center) / scale_x.max(1.0));
            weights.push(w);
            sum += w;
        }
        let inv = if sum.abs() > 1e-6 { 1.0 / sum } else { 1.0 };
        for y in 0..sh {
            let mut acc = [0.0f32; 4];
            for (k, sx) in (left..=right).enumerate() {
                let w = weights[k] * inv;
                let off = (y * sw + sx) * 4;
                acc[0] += src.rgba[off] as f32 * w;
                acc[1] += src.rgba[off + 1] as f32 * w;
                acc[2] += src.rgba[off + 2] as f32 * w;
                acc[3] += src.rgba[off + 3] as f32 * w;
            }
            let out = (y * dw + dx) * 4;
            tmp[out..out + 4].copy_from_slice(&acc);
        }
    }

    let mut rgba = vec![0u8; dw * dh * 4];
    for dy in 0..dh {
        let center = (dy as f32 + 0.5) * scale_y - 0.5;
        let top = (center - rad_y).floor().max(0.0) as usize;
        let bottom = (center + rad_y).ceil().min((sh - 1) as f32) as usize;
        let mut weights = Vec::with_capacity(bottom - top + 1);
        let mut sum = 0.0f32;
        for sy in top..=bottom {
            let w = lanczos3((sy as f32 - center) / scale_y.max(1.0));
            weights.push(w);
            sum += w;
        }
        let inv = if sum.abs() > 1e-6 { 1.0 / sum } else { 1.0 };
        for dx in 0..dw {
            let mut acc = [0.0f32; 4];
            for (k, sy) in (top..=bottom).enumerate() {
                let w = weights[k] * inv;
                let off = (sy * dw + dx) * 4;
                acc[0] += tmp[off] * w;
                acc[1] += tmp[off + 1] * w;
                acc[2] += tmp[off + 2] * w;
                acc[3] += tmp[off + 3] * w;
            }
            let a = acc[3].round().clamp(0.0, 255.0) as u8;
            let r = acc[0].round().clamp(0.0, a as f32) as u8;
            let g = acc[1].round().clamp(0.0, a as f32) as u8;
            let b = acc[2].round().clamp(0.0, a as f32) as u8;
            let out = (dy * dw + dx) * 4;
            rgba[out] = r;
            rgba[out + 1] = g;
            rgba[out + 2] = b;
            rgba[out + 3] = a;
        }
    }
    Some(Picture {
        width: dst_w,
        height: dst_h,
        rgba,
    })
}

pub(super) unsafe fn bitmap_pixels_scaled(bitmap: HBITMAP, target_size: u32) -> Option<(Picture, u32, u32)> {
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
    let (w, h) = (width as u32, height as u32);
    if w < target_size || h < target_size {
        return None;
    }
    let raw = pixels(bitmap)?;
    let scaled = downscale_lanczos3(&raw, target_size)?;
    Some((scaled, w, h))
}

pub(super) fn menu_icon_pixels() -> u32 {
    let dpi = unsafe {
        let dc = GetDC(None);
        if dc.is_invalid() {
            96
        } else {
            let value = GetDeviceCaps(Some(dc), LOGPIXELSX);
            let _ = ReleaseDC(None, dc);
            if value > 0 { value } else { 96 }
        }
    };
    let logical = (18.0 * text_scale()).round();
    (logical * (dpi as f32 / 96.0)).round().clamp(18.0, 96.0) as u32
}

pub(super) fn shell_display_name(path: &str) -> Option<String> {
    unsafe {
        let mut info: SHFILEINFOW = zeroed();
        let found = SHGetFileInfoW(
            &HSTRING::from(path),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut info),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_DISPLAYNAME,
        );
        let name = info.szDisplayName;
        (found != 0).then(|| text(&name)).filter(|name| !name.is_empty())
    }
}

pub(super) fn png_dimensions(path: &std::path::Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 24];
    file.read_exact(&mut header).ok()?;
    if &header[..8] != b"\x89PNG\r\n\x1a\n" || &header[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes([header[16], header[17], header[18], header[19]]);
    let height = u32::from_be_bytes([header[20], header[21], header[22], header[23]]);
    Some((width, height))
}

pub(super) fn expand_env_vars(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(end) = raw[i + 1..].find('%') {
                let name = &raw[i + 1..i + 1 + end];
                if !name.is_empty() {
                    if let Ok(value) = std::env::var(name) {
                        out.push_str(&value);
                        i += end + 2;
                        continue;
                    }
                }
            }
        }
        if let Some(ch) = raw[i..].chars().next() {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    out
}

unsafe fn icon_native_size(icon: HICON) -> Option<(u32, u32)> {
    let mut info: ICONINFO = zeroed();
    GetIconInfo(icon, &mut info).ok()?;
    let mut dims = None;
    if !info.hbmColor.is_invalid() {
        let mut bm: BITMAP = zeroed();
        if GetObjectW(
            info.hbmColor.into(),
            size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut _),
        ) != 0
            && bm.bmWidth > 0
            && bm.bmHeight != 0
        {
            dims = Some((bm.bmWidth as u32, bm.bmHeight.unsigned_abs()));
        }
        let _ = DeleteObject(info.hbmColor.into());
    }
    if !info.hbmMask.is_invalid() {
        if dims.is_none() {
            let mut bm: BITMAP = zeroed();
            if GetObjectW(
                info.hbmMask.into(),
                size_of::<BITMAP>() as i32,
                Some(&mut bm as *mut BITMAP as *mut _),
            ) != 0
                && bm.bmWidth > 0
                && bm.bmHeight != 0
            {
                dims = Some((bm.bmWidth as u32, (bm.bmHeight.unsigned_abs() / 2).max(1)));
            }
        }
        let _ = DeleteObject(info.hbmMask.into());
    }
    dims
}

pub(super) unsafe fn shell_item_icon_scaled(path: &str, target_size: u32) -> Option<(Picture, u32, u32)> {
    let fetch = target_size.max(48);
    let raw = picture(path, fetch, false)?;
    let (w, h) = (raw.width, raw.height);
    if w < target_size || h < target_size {
        return None;
    }
    let scaled = downscale_lanczos3(&raw, target_size)?;
    Some((scaled, w, h))
}

pub(super) fn crop_transparent_margin(src: &Picture, min_side: u32) -> Option<Picture> {
    let w = src.width as usize;
    let h = src.height as usize;
    if w == 0 || h == 0 || src.rgba.len() != w * h * 4 {
        return None;
    }
    let mut min_x = w;
    let mut min_y = h;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut found = false;
    for y in 0..h {
        for x in 0..w {
            if src.rgba[(y * w + x) * 4 + 3] >= 16 {
                if !found {
                    min_x = x;
                    max_x = x;
                    min_y = y;
                    max_y = y;
                    found = true;
                } else {
                    if x < min_x { min_x = x; }
                    if x > max_x { max_x = x; }
                    if y < min_y { min_y = y; }
                    if y > max_y { max_y = y; }
                }
            }
        }
    }
    if !found {
        return None;
    }
    let vis_w = (max_x - min_x + 1) as u32;
    let vis_h = (max_y - min_y + 1) as u32;
    let vis = vis_w.max(vis_h);
    let canvas = src.width.min(src.height);
    if vis * 100 >= canvas * 88 {
        return None;
    }
    let pad = (vis + 15) / 16;
    let side = (vis + pad * 2).min(src.width.max(src.height));
    if side < min_side {
        return None;
    }
    let cx = (min_x + max_x + 1) as i32;
    let cy = (min_y + max_y + 1) as i32;
    let x0 = (cx - side as i32) / 2;
    let y0 = (cy - side as i32) / 2;
    let s = side as usize;
    let mut rgba = vec![0u8; s * s * 4];
    for dy in 0..s {
        let sy = y0 + dy as i32;
        if sy < 0 || sy >= h as i32 {
            continue;
        }
        for dx in 0..s {
            let sx = x0 + dx as i32;
            if sx < 0 || sx >= w as i32 {
                continue;
            }
            let src_i = (sy as usize * w + sx as usize) * 4;
            let dst_i = (dy * s + dx) * 4;
            rgba[dst_i..dst_i + 4].copy_from_slice(&src.rgba[src_i..src_i + 4]);
        }
    }
    Some(Picture {
        width: side,
        height: side,
        rgba,
    })
}

pub(super) unsafe fn package_logo_file_detailed(path: &str, size: u32) -> Option<(Picture, u32, u32)> {
    let file_path = std::path::Path::new(path);
    if !file_path.is_file() {
        return None;
    }
    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp") {
        let native = if ext == "png" {
            let (w, h) = png_dimensions(file_path)?;
            if w < size || h < size {
                return None;
            }
            w.max(h).min(256)
        } else {
            size.max(64)
        };
        let raw = picture(path, native, true)?;
        let (w, h) = (raw.width, raw.height);
        if w < size || h < size {
            return None;
        }
        let prepared = crop_transparent_margin(&raw, size).unwrap_or(raw);
        let scaled = downscale_lanczos3(&prepared, size)?;
        return Some((scaled, w, h));
    }
    handler_icon_detailed(path, 0, size)
}

pub(super) unsafe fn handler_icon_detailed(path: &str, index: i32, size: u32) -> Option<(Picture, u32, u32)> {
    if path.is_empty() {
        return None;
    }
    let expanded = expand_env_vars(path);
    let path = expanded.trim().trim_matches('"');
    if path.starts_with('@') {
        let mut buffer = [0u16; 1024];
        if SHLoadIndirectString(&HSTRING::from(path), &mut buffer, None).is_ok() {
            let resolved = text(&buffer);
            if !resolved.is_empty() {
                if let Some(found) = handler_icon_detailed(&resolved, 0, size) {
                    return Some(found);
                }
            }
        }
        return None;
    }
    let file_path = std::path::Path::new(path);
    let ext = file_path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp") {
        if !file_path.is_file() {
            return None;
        }
        let native = if ext == "png" {
            let (w, h) = png_dimensions(file_path)?;
            if w < size || h < size {
                return None;
            }
            w.max(h).min(256)
        } else {
            size.max(64)
        };
        let raw = picture(path, native, true)?;
        let (w, h) = (raw.width, raw.height);
        if w < size || h < size {
            return None;
        }
        let scaled = downscale_lanczos3(&raw, size)?;
        return Some((scaled, w, h));
    }
    let wide: Vec<u16> = path.encode_utf16().collect();
    if wide.len() < 260 {
        let mut fixed = [0u16; 260];
        fixed[..wide.len()].copy_from_slice(&wide);
        for req in [48u32, 64, 32, 256] {
            if req < size {
                continue;
            }
            let mut icons = [HICON::default()];
            let extracted = PrivateExtractIconsW(
                &fixed,
                index,
                req as i32,
                req as i32,
                Some(&mut icons),
                None,
                0,
            );
            if extracted > 0 && extracted != u32::MAX && !icons[0].is_invalid() {
                let dims = icon_native_size(icons[0]).unwrap_or((req, req));
                let rendered = if dims.0 >= size && dims.1 >= size {
                    icon_pixels(icons[0], dims.0.min(dims.1))
                        .and_then(|raw| downscale_lanczos3(&raw, size).map(|p| (p, dims.0, dims.1)))
                } else {
                    None
                };
                let _ = DestroyIcon(icons[0]);
                if rendered.is_some() {
                    return rendered;
                }
            }
        }
    }
    let fetch = size.max(48);
    let mut icon = HICON::default();
    let status = SHDefExtractIconW(&HSTRING::from(path), index, 0, Some(&mut icon), None, fetch);
    if status.is_ok() && !icon.is_invalid() {
        let dims = icon_native_size(icon).unwrap_or((fetch, fetch));
        let rendered = if dims.0 >= size && dims.1 >= size {
            icon_pixels(icon, dims.0.min(dims.1))
                .and_then(|raw| downscale_lanczos3(&raw, size).map(|p| (p, dims.0, dims.1)))
        } else {
            None
        };
        let _ = DestroyIcon(icon);
        if rendered.is_some() {
            return rendered;
        }
    }
    if index == 0 && ext != "dll" && file_path.exists() {
        return shell_item_icon_scaled(path, size);
    }
    None
}

pub(super) unsafe fn handler_icon(path: &str, index: i32, size: u32) -> Option<Picture> {
    handler_icon_detailed(path, index, size).map(|(pic, _, _)| pic)
}

unsafe fn data_object(paths: &[String]) -> Option<IDataObject> {
    let mut lists: Vec<*mut ITEMIDLIST> = Vec::new();
    for path in paths {
        let mut list = std::ptr::null_mut();
        if SHParseDisplayName(&HSTRING::from(path), None, &mut list, 0, None).is_ok() {
            lists.push(list);
        }
    }
    if lists.is_empty() {
        return None;
    }
    let borrowed: Vec<*const ITEMIDLIST> = lists.iter().map(|list| list.cast_const()).collect();
    let items = SHCreateShellItemArrayFromIDLists(&borrowed);
    for list in lists {
        CoTaskMemFree(Some(list as *const _));
    }
    items.ok()?.BindToHandler::<_, IDataObject>(None, &BHID_DataObject).ok()
}

pub fn open_with_apps(extension: &str, size: u32) -> Vec<OpenWithApp> {
    let started = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let mut apps = Vec::new();
    let mut seen = HashSet::new();
    unsafe {
        let query = HSTRING::from(format!(".{extension}"));
        if let Ok(handlers) = SHAssocEnumHandlers(&query, ASSOC_FILTER_RECOMMENDED) {
            while apps.len() < 24 {
                let mut next = [None];
                let mut fetched = 0;
                if handlers.Next(&mut next, Some(&mut fetched)).is_err() || fetched == 0 {
                    break;
                }
                let [Some(handler)] = next else { break };
                let id = handler.GetName().ok().map(|raw| take_pwstr(raw)).unwrap_or_default();
                let name = handler.GetUIName().ok().map(|raw| take_pwstr(raw)).unwrap_or_default();
                if id.is_empty() || name.is_empty() {
                    continue;
                }
                let key = (name.to_lowercase(), id.to_lowercase());
                if !seen.insert(key) {
                    continue;
                }
                let mut raw_icon = PWSTR::null();
                let mut index = 0i32;
                let icon = if handler.GetIconLocation(&mut raw_icon, &mut index).is_ok() {
                    let icon_path = take_pwstr(raw_icon);
                    handler_icon(&icon_path, index, size)
                } else {
                    None
                };
                apps.push(OpenWithApp { id, name, icon });
            }
        }
    }
    if started.is_ok() {
        finish_thread();
    }
    apps
}

pub fn open_with(paths: &[String], extension: &str, app_id: &str) {
    if paths.is_empty() || app_id.is_empty() {
        return;
    }
    let paths = paths.to_vec();
    let extension = extension.to_string();
    let app_id = app_id.to_string();
    on_host(move || unsafe {
        let query = HSTRING::from(format!(".{extension}"));
        let Ok(handlers) = SHAssocEnumHandlers(&query, ASSOC_FILTER_RECOMMENDED) else { return };
        let mut chosen = None;
        loop {
            let mut next = [None];
            let mut fetched = 0;
            if handlers.Next(&mut next, Some(&mut fetched)).is_err() || fetched == 0 {
                break;
            }
            let [Some(handler)] = next else { break };
            let id = handler.GetName().ok().map(|raw| take_pwstr(raw)).unwrap_or_default();
            if id.eq_ignore_ascii_case(&app_id) {
                chosen = Some(handler);
                break;
            }
        }
        let Some(handler) = chosen else { return };
        if let Some(data) = data_object(&paths) {
            if handler.Invoke(&data).is_ok() || paths.len() == 1 {
                return;
            }
        }
        for path in &paths {
            if let Some(data) = data_object(std::slice::from_ref(path)) {
                let _ = handler.Invoke(&data);
            }
        }
    });
}

pub fn choose_app(path: &str, owner: isize) {
    if path.is_empty() {
        return;
    }
    let path = path.to_string();
    on_host(move || unsafe {
        let file = HSTRING::from(path);
        let info = OPENASINFO {
            pcszFile: PCWSTR(file.as_ptr()),
            pcszClass: PCWSTR::null(),
            oaifInFlags: OAIF_EXEC | OAIF_HIDE_REGISTRATION,
        };
        let _ = SHOpenWithDialog(Some(HWND(owner as *mut _)), &info);
    });
}

pub fn pick_folder(initial: &str, owner: isize, done: impl FnOnce(Option<String>) + Send + 'static) {
    let initial = initial.to_string();
    on_host(move || {
        let chosen = unsafe {
            let dialog: Result<IFileOpenDialog, _> =
                CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER);
            dialog.ok().and_then(|dialog| {
                let flags = dialog.GetOptions().ok()?;
                dialog
                    .SetOptions(flags | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
                    .ok()?;
                if !initial.is_empty() {
                    if let Ok(folder) =
                        SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(&initial), None)
                    {
                        let _ = dialog.SetFolder(&folder);
                    }
                }
                dialog.Show(Some(HWND(owner as *mut _))).ok()?;
                let item = dialog.GetResult().ok()?;
                let raw = item.GetDisplayName(SIGDN_FILESYSPATH).ok()?;
                let path = take_pwstr(raw);
                (!path.is_empty()).then_some(path)
            })
        };
        done(chosen);
    });
}

pub fn set_window_owner(child: isize, owner: isize) {
    if child == 0 || owner == 0 || child == owner {
        return;
    }
    unsafe {
        let _ = SetWindowLongPtrW(HWND(child as *mut _), GWLP_HWNDPARENT, owner);
    }
}

pub(super) fn reg_string(root: HKEY, subkey: &str, value: Option<&str>) -> Option<String> {
    let subkey = HSTRING::from(subkey);
    let value_h = value.map(HSTRING::from);
    let value_ptr = value_h.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr()));
    let mut buffer = [0u16; 1024];
    let mut bytes = (buffer.len() * 2) as u32;
    let status = unsafe {
        RegGetValueW(
            root,
            &subkey,
            value_ptr,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(buffer.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        )
    };
    if status.is_err() || bytes < 2 {
        return None;
    }
    let found = text(&buffer[..(bytes as usize / 2).min(buffer.len())]);
    (!found.is_empty()).then_some(found)
}

pub(super) fn reg_enum_subkeys(root: HKEY, subkey: &str) -> Vec<String> {
    let mut names = Vec::new();
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(subkey), Some(0), KEY_READ, &mut key).is_err() {
            return names;
        }
        let mut index = 0u32;
        loop {
            let mut name_buf = [0u16; 260];
            let mut name_len = name_buf.len() as u32;
            let status = RegEnumKeyExW(
                key,
                index,
                Some(PWSTR(name_buf.as_mut_ptr())),
                &mut name_len,
                None,
                None,
                None,
                None,
            );
            if status.is_err() {
                break;
            }
            index += 1;
            names.push(String::from_utf16_lossy(&name_buf[..name_len as usize]));
        }
        let _ = RegCloseKey(key);
    }
    names
}

pub(super) fn reg_key_exists(root: HKEY, subkey: &str) -> bool {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(root, &HSTRING::from(subkey), Some(0), KEY_READ, &mut key).is_ok() {
            let _ = RegCloseKey(key);
            true
        } else {
            false
        }
    }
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
    if let Ok(raw) = std::env::var("LYNKO_TEXT") {
        if let Ok(scale) = raw.parse::<f32>() {
            return scale.clamp(1.0, 2.25);
        }
    }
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

#[link(name = "kernel32")]
extern "system" {
    fn LoadLibraryW(name: PCWSTR) -> isize;
    fn GetProcAddress(module: isize, name: *const u8) -> isize;
}

type CfGetSyncRootInfoByPathFn = unsafe extern "system" fn(
    file_path: PCWSTR,
    info_class: u32,
    info_buffer: *mut std::ffi::c_void,
    info_buffer_length: u32,
    returned_length: *mut u32,
) -> i32;

fn sync_root_id_for_path(path: &str) -> Option<i64> {
    static FN_PTR: OnceLock<Option<CfGetSyncRootInfoByPathFn>> = OnceLock::new();
    let func = *FN_PTR.get_or_init(|| unsafe {
        let module = LoadLibraryW(w!("cldapi.dll"));
        if module == 0 {
            return None;
        }
        let addr = GetProcAddress(module, b"CfGetSyncRootInfoByPath\0".as_ptr());
        if addr == 0 {
            None
        } else {
            Some(std::mem::transmute::<isize, CfGetSyncRootInfoByPathFn>(addr))
        }
    });
    let func = func?;
    let wide = HSTRING::from(path);
    let mut root_id: i64 = 0;
    let mut returned: u32 = 0;
    let hr = unsafe {
        func(
            PCWSTR(wide.as_ptr()),
            0,
            (&mut root_id as *mut i64).cast(),
            size_of::<i64>() as u32,
            &mut returned,
        )
    };
    (hr == 0 && returned >= size_of::<i64>() as u32).then_some(root_id)
}

const CLOUD_ATTR_MASK: u32 = 0x005C_1400;
const SFGAO_LOCATION_MASK: u32 = 0x060D_2000;

pub fn menu_location(paths: &[String], folder: &str) -> MenuLocation {
    let probe = paths.first().map(String::as_str).filter(|p| !p.is_empty()).unwrap_or(folder);
    let parent = if let Some(first) = paths.first().filter(|p| !p.is_empty()) {
        if std::path::Path::new(first).is_dir() {
            first.trim_end_matches('\\').to_ascii_lowercase()
        } else {
            crate::folder::outer(first)
                .unwrap_or_else(|| folder.to_string())
                .trim_end_matches('\\')
                .to_ascii_lowercase()
        }
    } else {
        folder.trim_end_matches('\\').to_ascii_lowercase()
    };
    if probe.is_empty() {
        return MenuLocation {
            parent,
            ..Default::default()
        };
    }
    let wide_probe = HSTRING::from(probe);
    let mut vol_buf = [0u16; 260];
    let volume = if unsafe { GetVolumePathNameW(&wide_probe, &mut vol_buf) }.is_ok() {
        let len = vol_buf.iter().position(|&c| c == 0).unwrap_or(vol_buf.len());
        String::from_utf16_lossy(&vol_buf[..len]).to_ascii_lowercase()
    } else {
        String::new()
    };
    let drive_type = if !volume.is_empty() {
        unsafe { GetDriveTypeW(&HSTRING::from(volume.as_str())) }
    } else {
        0
    };
    let raw_attrs = unsafe { GetFileAttributesW(&wide_probe) };
    let cloud_attrs = if raw_attrs != u32::MAX {
        raw_attrs & CLOUD_ATTR_MASK
    } else {
        0
    };
    let mut shfi: SHFILEINFOW = unsafe { zeroed() };
    let sfgao = if unsafe {
        SHGetFileInfoW(
            &wide_probe,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ATTRIBUTES,
        )
    } != 0
    {
        shfi.dwAttributes & SFGAO_LOCATION_MASK
    } else {
        0
    };
    let sync_root_id = sync_root_id_for_path(probe).or_else(|| {
        (!parent.is_empty() && !parent.eq_ignore_ascii_case(probe))
            .then(|| sync_root_id_for_path(&parent))
            .flatten()
    });
    MenuLocation {
        parent,
        volume,
        drive_type,
        sfgao,
        cloud_attrs,
        sync_root_id,
    }
}

pub fn window_rect(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    let mut rect = RECT::default();
    unsafe { GetWindowRect(HWND(hwnd as *mut _), &mut rect) }.ok()?;
    Some((rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top))
}

pub fn set_window_position(hwnd: isize, x: i32, y: i32) {
    if hwnd == 0 {
        return;
    }
    let _ = unsafe {
        SetWindowPos(
            HWND(hwnd as *mut _),
            None,
            x,
            y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        )
    };
}

pub fn monitor_work_areas() -> Vec<(i32, i32, i32, i32)> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _hdc: HDC,
        _clip: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        let out = &mut *(data.0 as *mut Vec<(i32, i32, i32, i32)>);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let r = info.rcWork;
            out.push((r.left, r.top, r.right, r.bottom));
        }
        BOOL(1)
    }
    let mut areas: Vec<(i32, i32, i32, i32)> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut areas as *mut Vec<(i32, i32, i32, i32)> as isize),
        );
    }
    areas
}

pub fn monitor_work_area_for_window(hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    if hwnd == 0 {
        return None;
    }
    unsafe {
        let monitor = MonitorFromWindow(HWND(hwnd as *mut _), MONITOR_DEFAULTTONEAREST);
        if monitor.is_invalid() {
            return None;
        }
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let r = info.rcWork;
            return Some((r.left, r.top, r.right, r.bottom));
        }
    }
    None
}

pub fn bring_to_front(hwnd: isize) {
    if hwnd == 0 {
        return;
    }
    unsafe {
        let h = HWND(hwnd as *mut _);
        let _ = SetWindowPos(
            h,
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        let _ = SetForegroundWindow(h);
    }
}

thread_local! {
    static TASKBAR: std::cell::RefCell<Option<ITaskbarList3>> = const { std::cell::RefCell::new(None) };
}

pub fn set_taskbar_progress(hwnd: isize, state: TaskbarState, done: u64, total: u64) {
    if hwnd == 0 {
        return;
    }
    TASKBAR.with(|slot| {
        let mut guard = slot.borrow_mut();
        if guard.is_none() {
            let created = unsafe {
                CoCreateInstance::<_, ITaskbarList3>(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()
            };
            if let Some(tb) = created {
                if unsafe { tb.HrInit() }.is_ok() {
                    *guard = Some(tb);
                }
            }
        }
        let Some(tb) = guard.as_ref() else { return };
        let handle = HWND(hwnd as *mut _);
        let flags = match state {
            TaskbarState::None => TBPF_NOPROGRESS,
            TaskbarState::Indeterminate => TBPF_INDETERMINATE,
            TaskbarState::Normal => TBPF_NORMAL,
            TaskbarState::Paused => TBPF_PAUSED,
            TaskbarState::Error => TBPF_ERROR,
        };
        if matches!(state, TaskbarState::Normal | TaskbarState::Paused | TaskbarState::Error) && total > 0 {
            let _ = unsafe { tb.SetProgressValue(handle, done.min(total), total) };
        }
        let _ = unsafe { tb.SetProgressState(handle, flags) };
    });
}

fn hive_key(hive: RegHive) -> HKEY {
    match hive {
        RegHive::CurrentUser => HKEY_CURRENT_USER,
        RegHive::LocalMachine => HKEY_LOCAL_MACHINE,
    }
}

pub fn program_data_dir() -> Option<std::path::PathBuf> {
    known_folder_path(&FOLDERID_ProgramData)
        .or_else(|| std::env::var_os("ProgramData").map(std::path::PathBuf::from))
}

pub fn saved_games_dir() -> Option<std::path::PathBuf> {
    known_folder_path(&FOLDERID_SavedGames)
}

pub fn local_low_dir() -> Option<std::path::PathBuf> {
    known_folder_path(&FOLDERID_LocalAppDataLow)
}

fn known_folder_path(id: &windows::core::GUID) -> Option<std::path::PathBuf> {
    unsafe {
        if let Ok(raw) = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None) {
            let text = raw.to_string().ok();
            CoTaskMemFree(Some(raw.0 as *const _));
            if let Some(path) = text.filter(|s| !s.is_empty()) {
                return Some(std::path::PathBuf::from(path));
            }
        }
    }
    None
}

#[link(name = "version")]
extern "system" {
    fn GetFileVersionInfoSizeW(filename: *const u16, handle: *mut u32) -> u32;
    fn GetFileVersionInfoW(filename: *const u16, handle: u32, len: u32, data: *mut core::ffi::c_void) -> i32;
    fn VerQueryValueW(
        block: *const core::ffi::c_void,
        sub_block: *const u16,
        buffer: *mut *mut core::ffi::c_void,
        len: *mut u32,
    ) -> i32;
}

pub fn exe_version_info(path: &str) -> (Option<String>, Option<String>) {
    if path.trim().is_empty() {
        return (None, None);
    }
    let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
    let mut handle = 0u32;
    let size = unsafe { GetFileVersionInfoSizeW(wide.as_ptr(), &mut handle) };
    if size == 0 || size > 4 * 1024 * 1024 {
        return (None, None);
    }
    let mut buf = vec![0u8; size as usize];
    let ok = unsafe {
        GetFileVersionInfoW(
            wide.as_ptr(),
            0,
            size,
            buf.as_mut_ptr() as *mut core::ffi::c_void,
        )
    };
    if ok == 0 {
        return (None, None);
    }
    let query_str = |sub: &str| -> Option<String> {
        let sub_w: Vec<u16> = sub.encode_utf16().chain(std::iter::once(0)).collect();
        let mut ptr: *mut core::ffi::c_void = std::ptr::null_mut();
        let mut len = 0u32;
        let found = unsafe {
            VerQueryValueW(
                buf.as_ptr() as *const core::ffi::c_void,
                sub_w.as_ptr(),
                &mut ptr,
                &mut len,
            )
        };
        if found == 0 || ptr.is_null() || len == 0 {
            return None;
        }
        let slice = unsafe { std::slice::from_raw_parts(ptr as *const u16, len as usize) };
        let s = text(slice).trim().to_string();
        (!s.is_empty()).then_some(s)
    };
    let mut langs: Vec<(u16, u16)> = Vec::new();
    let trans_w: Vec<u16> = "\\VarFileInfo\\Translation"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let mut trans_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
    let mut trans_len = 0u32;
    let got_trans = unsafe {
        VerQueryValueW(
            buf.as_ptr() as *const core::ffi::c_void,
            trans_w.as_ptr(),
            &mut trans_ptr,
            &mut trans_len,
        )
    };
    if got_trans != 0 && !trans_ptr.is_null() && trans_len >= 4 {
        let count = (trans_len as usize) / 4;
        let pairs = unsafe { std::slice::from_raw_parts(trans_ptr as *const [u16; 2], count) };
        for pair in pairs {
            langs.push((pair[0], pair[1]));
        }
    }
    langs.push((0x0409, 0x04B0));
    langs.push((0x0409, 0x04E4));
    langs.push((0x0000, 0x04B0));
    let mut company = None;
    let mut product = None;
    for (lang, cp) in langs {
        if company.is_none() {
            company = query_str(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\CompanyName"));
        }
        if product.is_none() {
            product = query_str(&format!("\\StringFileInfo\\{lang:04x}{cp:04x}\\ProductName"));
        }
        if company.is_some() && product.is_some() {
            break;
        }
    }
    (company, product)
}

pub fn reg_read_string(hive: RegHive, subkey: &str, value: &str) -> Option<String> {
    let val = if value.is_empty() { None } else { Some(value) };
    reg_string(hive_key(hive), subkey, val)
}

pub fn reg_list_subkeys(hive: RegHive, subkey: &str) -> Vec<String> {
    reg_enum_subkeys(hive_key(hive), subkey)
}

pub fn uninstall_entries() -> Vec<RegistryApp> {
    let roots = [
        (HKEY_LOCAL_MACHINE, "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall"),
        (HKEY_LOCAL_MACHINE, "SOFTWARE\\WOW6432Node\\Microsoft\\Windows\\CurrentVersion\\Uninstall"),
        (HKEY_CURRENT_USER, "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall"),
    ];
    let mut entries = Vec::new();
    for (hive, base) in roots {
        for sub in reg_enum_subkeys(hive, base) {
            let path = format!("{base}\\{sub}");
            let display_name = reg_string(hive, &path, Some("DisplayName")).unwrap_or_default();
            let install_location = reg_string(hive, &path, Some("InstallLocation")).unwrap_or_default();
            let uninstall_string = reg_string(hive, &path, Some("UninstallString")).unwrap_or_default();
            if display_name.is_empty() && install_location.is_empty() && uninstall_string.is_empty() {
                continue;
            }
            let display_icon = reg_string(hive, &path, Some("DisplayIcon")).unwrap_or_default();
            let publisher = reg_string(hive, &path, Some("Publisher")).unwrap_or_default();
            let url_info_about = reg_string(hive, &path, Some("URLInfoAbout")).unwrap_or_default();
            entries.push(RegistryApp {
                key: sub,
                display_name,
                install_location,
                display_icon,
                uninstall_string,
                publisher,
                url_info_about,
            });
        }
    }
    entries
}

pub fn volume_available(path: &str) -> bool {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return false;
    }
    let bytes = trimmed.as_bytes();
    if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
        let drive = (bytes[0] as char).to_ascii_uppercase();
        let root = format!("{drive}:\\");
        let kind = unsafe { GetDriveTypeW(&HSTRING::from(root.as_str())) };
        return kind != 0 && kind != 1;
    }
    if trimmed.starts_with("\\\\") {
        let mut parts = trimmed[2..].split(['\\', '/']).filter(|s| !s.is_empty());
        if let (Some(host), Some(share)) = (parts.next(), parts.next()) {
            let unc_root = format!("\\\\{host}\\{share}");
            return std::path::Path::new(&unc_root).exists();
        }
    }
    std::path::Path::new(trimmed).exists()
}

pub fn resolve_package_family_name(identity_name: &str) -> Option<String> {
    let prefix = format!("{identity_name}_").to_ascii_lowercase();
    let base = "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository\\Packages";
    for full in reg_enum_subkeys(HKEY_CURRENT_USER, base) {
        let lower = full.to_ascii_lowercase();
        if lower.starts_with(&prefix) {
            if let Some((_, pub_id)) = full.rsplit_once("__") {
                if !pub_id.is_empty() {
                    return Some(format!("{identity_name}_{pub_id}"));
                }
            }
        }
    }
    None
}

pub fn resolve_package_root(identity_name: &str) -> Option<std::path::PathBuf> {
    let prefix = format!("{identity_name}_").to_ascii_lowercase();
    let base = "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository\\Packages";
    for full in reg_enum_subkeys(HKEY_CURRENT_USER, base) {
        if full.to_ascii_lowercase().starts_with(&prefix) {
            let sub = format!("{base}\\{full}");
            if let Some(root) = reg_string(HKEY_CURRENT_USER, &sub, Some("PackageRootFolder")) {
                let p = std::path::PathBuf::from(root);
                if p.is_dir() {
                    return Some(p);
                }
            }
        }
    }
    None
}

pub fn launch_target(target: &str, args: &[String]) {
    let trimmed = target.trim();
    if trimmed.is_empty() {
        return;
    }
    let params = if args.is_empty() {
        None
    } else {
        let joined: Vec<String> = args
            .iter()
            .map(|a| {
                if a.contains(' ') && !a.starts_with('"') {
                    format!("\"{a}\"")
                } else {
                    a.clone()
                }
            })
            .collect();
        Some(HSTRING::from(joined.join(" ")))
    };
    let target_h = HSTRING::from(trimmed);
    let param_ref = params.as_ref().map(|p| PCWSTR(p.as_ptr()));
    unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &target_h,
            param_ref.unwrap_or(PCWSTR::null()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
    }
}

fn crop_center_square(src: &Picture) -> Picture {
    let side = src.width.min(src.height);
    if side == 0 || (src.width == side && src.height == side) {
        return src.clone();
    }
    let ox = (src.width - side) / 2;
    let oy = (src.height - side) / 2;
    let sw = src.width as usize;
    let side_u = side as usize;
    let mut rgba = vec![0u8; side_u * side_u * 4];
    for y in 0..side_u {
        let src_start = ((oy as usize + y) * sw + ox as usize) * 4;
        let dst_start = y * side_u * 4;
        rgba[dst_start..dst_start + side_u * 4]
            .copy_from_slice(&src.rgba[src_start..src_start + side_u * 4]);
    }
    Picture {
        width: side,
        height: side,
        rgba,
    }
}

fn split_icon_spec(spec: &str) -> (&str, i32) {
    let trimmed = spec.trim().trim_matches('"');
    if let Some((path, idx)) = trimmed.rsplit_once(',') {
        if let Ok(parsed) = idx.trim().parse::<i32>() {
            return (path.trim().trim_matches('"'), parsed);
        }
    }
    (trimmed, 0)
}

pub fn game_art(art_path: Option<&str>, exe_path: Option<&str>, size: u32) -> Option<Picture> {
    let target = size.clamp(16, 512);
    if let Some(raw_art) = art_path.filter(|s| !s.trim().is_empty()) {
        let (clean, idx) = split_icon_spec(raw_art);
        let p = std::path::Path::new(clean);
        if p.is_file() {
            let ext = p
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default();
            if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "bmp" | "webp") {
                let req = target.max(256).min(512);
                if let Some((raw, _, _)) = picture_detailed(clean, req, true) {
                    let sq = crop_center_square(&raw);
                    if sq.width >= target {
                        if sq.width == target {
                            return Some(sq);
                        }
                        if let Some(scaled) = downscale_lanczos3(&sq, target) {
                            return Some(scaled);
                        }
                    }
                }
            } else if let Some((pic, _, _)) = unsafe { handler_icon_detailed(clean, idx, target) } {
                return Some(pic);
            }
        }
    }
    if let Some(exe) = exe_path.filter(|s| !s.trim().is_empty()) {
        let (clean, _) = split_icon_spec(exe);
        if std::path::Path::new(clean).is_file() {
            if let Some((pic, _, _)) = picture_detailed(clean, target, false) {
                return Some(pic);
            }
        }
    }
    None
}

pub(super) fn long(path: &str) -> HSTRING {
    if path.len() < 240 || path.starts_with("\\\\?\\") {
        return HSTRING::from(path);
    }
    match path.strip_prefix("\\\\") {
        Some(share) => HSTRING::from(format!("\\\\?\\UNC\\{share}")),
        None if path.as_bytes().get(1) == Some(&b':') => HSTRING::from(format!("\\\\?\\{path}")),
        None => HSTRING::from(path),
    }
}

pub fn copy_file(from: &std::path::Path, to: &std::path::Path, going: &mut dyn FnMut(u64) -> bool) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{
        CopyFileExW, COPYFILE_FLAGS, COPY_FILE_ALLOW_DECRYPTED_DESTINATION, COPY_FILE_FAIL_IF_EXISTS,
        COPY_FILE_NO_BUFFERING, COPYPROGRESSROUTINE_PROGRESS, LPPROGRESS_ROUTINE_CALLBACK_REASON, PROGRESS_CANCEL,
        PROGRESS_CONTINUE,
    };
    const LARGE: u64 = 256 << 20;
    struct Watcher<'a>(&'a mut dyn FnMut(u64) -> bool);
    unsafe extern "system" fn moved(
        _total: i64,
        done: i64,
        _stream: i64,
        _stream_done: i64,
        _number: u32,
        _reason: LPPROGRESS_ROUTINE_CALLBACK_REASON,
        _source: HANDLE,
        _target: HANDLE,
        data: *const std::ffi::c_void,
    ) -> COPYPROGRESSROUTINE_PROGRESS {
        let watcher = unsafe { &mut *(data as *mut Watcher) };
        if (watcher.0)(done.max(0) as u64) { PROGRESS_CONTINUE } else { PROGRESS_CANCEL }
    }
    let large = std::fs::metadata(from).is_ok_and(|data| data.len() >= LARGE);
    let mut flags = COPY_FILE_FAIL_IF_EXISTS.0 | COPY_FILE_ALLOW_DECRYPTED_DESTINATION.0;
    if large {
        flags |= COPY_FILE_NO_BUFFERING.0;
    }
    let mut watcher = Watcher(going);
    unsafe {
        CopyFileExW(
            &long(&from.to_string_lossy()),
            &long(&to.to_string_lossy()),
            Some(moved),
            Some((&raw mut watcher).cast()),
            None,
            COPYFILE_FLAGS(flags),
        )
    }
    .map_err(io_error)
}

fn io_error(error: windows::core::Error) -> std::io::Error {
    let code = error.code().0 as u32;
    if code & 0xFFFF_0000 == 0x8007_0000 {
        std::io::Error::from_raw_os_error((code & 0xFFFF) as i32)
    } else {
        std::io::Error::from(error)
    }
}

pub fn remove_part(path: &std::path::Path) -> std::io::Result<()> {
    let wide = long(&path.to_string_lossy());
    let _ = unsafe { SetFileAttributesW(&wide, FILE_ATTRIBUTE_NORMAL) };
    std::fs::remove_file(path)
}

pub fn dress_folder(from: &std::path::Path, to: &std::path::Path) {
    const KEPT: u32 = 0x7;
    const NONE: u32 = u32::MAX;
    let (source, target) = (long(&from.to_string_lossy()), long(&to.to_string_lossy()));
    let (wanted, there) = unsafe { (GetFileAttributesW(&source), GetFileAttributesW(&target)) };
    if wanted != NONE && there != NONE && wanted & KEPT & !there != 0 {
        let _ = unsafe { SetFileAttributesW(&target, FILE_FLAGS_AND_ATTRIBUTES(there & 0x27 | wanted & KEPT)) };
    }
}

pub struct Fresh {
    file: std::fs::File,
    room: Vec<u8>,
    start: usize,
    from: usize,
    length: usize,
    ended: bool,
}

pub fn open_fresh(path: &std::path::Path) -> std::io::Result<Fresh> {
    use std::os::windows::fs::OpenOptionsExt;
    const NO_BUFFERING: u32 = 0x2000_0000;
    const PAGE: usize = 4096;
    let file = std::fs::OpenOptions::new().read(true).custom_flags(NO_BUFFERING).open(path)?;
    let room = vec![0u8; Fresh::CHUNK + PAGE];
    let start = room.as_ptr().align_offset(PAGE);
    Ok(Fresh {
        file,
        room,
        start,
        from: 0,
        length: 0,
        ended: false,
    })
}

impl Fresh {
    const CHUNK: usize = 1 << 20;
}

impl std::io::Read for Fresh {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.from == self.length && !self.ended {
            self.length = self.file.read(&mut self.room[self.start..self.start + Self::CHUNK])?;
            self.from = 0;
            self.ended = self.length < Self::CHUNK;
        }
        let length = out.len().min(self.length - self.from);
        let at = self.start + self.from;
        out[..length].copy_from_slice(&self.room[at..at + length]);
        self.from += length;
        Ok(length)
    }
}

pub fn rename_new(from: &str, to: &str) -> std::io::Result<()> {
    use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVE_FILE_FLAGS};
    unsafe { MoveFileExW(&long(from), &long(to), MOVE_FILE_FLAGS(0)) }.map_err(std::io::Error::from)
}
