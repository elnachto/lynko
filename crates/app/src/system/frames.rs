use super::windows::text;
use super::Ejected;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::mem::size_of;
use windows::core::{w, BOOL, GUID, HSTRING, PCWSTR};
use windows::Win32::Devices::DeviceAndDriverInstallation::{
    CM_Get_Parent, CM_Request_Device_EjectW, SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces,
    SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW, CR_SUCCESS, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT,
    PNP_VETO_TYPE, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W, SP_DEVINFO_DATA,
};
use windows::Win32::Foundation::{CloseHandle, GENERIC_READ, GENERIC_WRITE, HANDLE, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_CLOAKED};
use windows::Win32::Storage::FileSystem::{CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::System::Ioctl::{
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, GUID_DEVINTERFACE_DISK, IOCTL_STORAGE_EJECT_MEDIA,
    IOCTL_STORAGE_GET_DEVICE_NUMBER, STORAGE_DEVICE_NUMBER,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::IO::DeviceIoControl;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE, VK_LBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CallWindowProcW, CreateWindowExW, DefWindowProcW, EnumWindows, FindWindowExW, GetCursorPos,
    GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindowVisible, RegisterClassW,
    SendMessageTimeoutW, SMTO_ABORTIFHUNG, SM_SWAPBUTTON, WINDOW_EX_STYLE, WM_COPYDATA, WM_DEVICECHANGE,
    SetWindowLongPtrW, GWLP_WNDPROC, GWL_EXSTYLE, SWP_NOMOVE, SWP_NOSIZE, WINDOWPOS, WM_DPICHANGED, WM_NCDESTROY,
    WM_WINDOWPOSCHANGING, WNDCLASSW, WNDPROC, WS_EX_TRANSPARENT, WS_POPUP,
};

const CLASS: PCWSTR = w!("LynkoFrame");
const MARK: usize = 0x4C59_4E4B;
const LONGEST: usize = 1 << 20;
const STRIP: i32 = 44;
const ARRIVED: usize = 0x8000;
const REMOVED: usize = 0x8004;
pub const DRIVES_CHANGED: &str = "drives";

thread_local! {
    static HEARD: Cell<Option<fn(String) -> bool>> = const { Cell::new(None) };
}

unsafe extern "system" fn answer(window: HWND, message: u32, first: WPARAM, second: LPARAM) -> LRESULT {
    match message {
        WM_COPYDATA if second.0 != 0 => {
            let data = unsafe { &*(second.0 as *const COPYDATASTRUCT) };
            let length = data.cbData as usize;
            if data.dwData != MARK || data.lpData.is_null() || length > LONGEST {
                return LRESULT(0);
            }
            let bytes = unsafe { std::slice::from_raw_parts(data.lpData.cast::<u8>(), length) };
            let taken = std::str::from_utf8(bytes)
                .is_ok_and(|words| HEARD.get().is_some_and(|heard| heard(words.to_string())));
            LRESULT(isize::from(taken))
        }
        WM_DEVICECHANGE => {
            if matches!(first.0, ARRIVED | REMOVED) {
                if let Some(heard) = HEARD.get() {
                    heard(DRIVES_CHANGED.to_string());
                }
            }
            LRESULT(1)
        }
        _ => unsafe { DefWindowProcW(window, message, first, second) },
    }
}

pub fn open_frame(heard: fn(String) -> bool) {
    HEARD.set(Some(heard));
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let class = WNDCLASSW {
            lpfnWndProc: Some(answer),
            hInstance: module.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) != 0 {
            let _ = CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, CLASS, WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None);
        }
    }
}

fn owner_of(window: HWND) -> u32 {
    let mut process = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    process
}

fn frames() -> Vec<HWND> {
    let (mut found, mut last) = (Vec::new(), None);
    while let Ok(window) = unsafe { FindWindowExW(None, last, CLASS, PCWSTR::null()) } {
        if window.is_invalid() || found.len() > 200 {
            break;
        }
        found.push(window);
        last = Some(window);
    }
    found
}

pub fn tell_frame(frame: isize, words: &str) -> bool {
    let window = HWND(frame as *mut _);
    let data = COPYDATASTRUCT {
        dwData: MARK,
        cbData: words.len() as u32,
        lpData: words.as_ptr() as *mut _,
    };
    let mut taken = 0;
    unsafe {
        let _ = AllowSetForegroundWindow(owner_of(window));
        SendMessageTimeoutW(window, WM_COPYDATA, WPARAM(0), LPARAM(&raw const data as isize), SMTO_ABORTIFHUNG, 1500, Some(&mut taken));
    }
    taken == 1
}

pub fn tell_frames(words: &str) {
    let own = std::process::id();
    for frame in frames() {
        if owner_of(frame) != own {
            tell_frame(frame.0 as isize, words);
        }
    }
}

fn in_strip(window: HWND, point: POINT) -> bool {
    let mut area = RECT::default();
    if unsafe { GetWindowRect(window, &mut area) }.is_err() {
        return false;
    }
    let dots = unsafe { GetDpiForWindow(window) }.max(96) as i32;
    (area.left..area.right).contains(&point.x) && (area.top..area.top + STRIP * dots / 96).contains(&point.y)
}

fn pointer() -> Option<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok().map(|()| point)
}

thread_local! {
    static STEADY: RefCell<HashMap<isize, isize>> = RefCell::default();
    static SUGGESTED: Cell<Option<(isize, RECT)>> = const { Cell::new(None) };
}

unsafe extern "system" fn steady(window: HWND, message: u32, first: WPARAM, second: LPARAM) -> LRESULT {
    let id = window.0 as isize;
    let Some(before) = STEADY.with_borrow(|known| known.get(&id).copied()) else {
        return unsafe { DefWindowProcW(window, message, first, second) };
    };
    let pass = || unsafe {
        let before = std::mem::transmute::<isize, WNDPROC>(before);
        CallWindowProcW(before, window, message, first, second)
    };
    match message {
        WM_DPICHANGED if second.0 != 0 => {
            let outer = SUGGESTED.replace(Some((id, unsafe { *(second.0 as *const RECT) })));
            let result = pass();
            SUGGESTED.set(outer);
            result
        }
        WM_WINDOWPOSCHANGING if second.0 != 0 => {
            if let Some((_, area)) = SUGGESTED.get().filter(|(wanted, _)| *wanted == id) {
                let place = unsafe { &mut *(second.0 as *mut WINDOWPOS) };
                if place.flags & SWP_NOMOVE != SWP_NOMOVE {
                    (place.x, place.y) = (area.left, area.top);
                }
                if place.flags & SWP_NOSIZE != SWP_NOSIZE {
                    (place.cx, place.cy) = (area.right - area.left, area.bottom - area.top);
                }
            }
            pass()
        }
        WM_NCDESTROY => {
            let result = pass();
            STEADY.with_borrow_mut(|known| known.remove(&id));
            result
        }
        _ => pass(),
    }
}

pub fn steady_window(window: isize) {
    if window == 0 || STEADY.with_borrow(|known| known.contains_key(&window)) {
        return;
    }
    let handle = HWND(window as *mut _);
    let before = unsafe { GetWindowLongPtrW(handle, GWLP_WNDPROC) };
    if before == 0 {
        return;
    }
    STEADY.with_borrow_mut(|known| known.insert(window, before));
    unsafe { SetWindowLongPtrW(handle, GWLP_WNDPROC, steady as *const () as isize) };
}

pub fn frame_under_pointer() -> Option<isize> {
    struct Search {
        point: POINT,
        own: u32,
        hit: Option<HWND>,
    }
    unsafe extern "system" fn look(window: HWND, data: LPARAM) -> BOOL {
        let search = unsafe { &mut *(data.0 as *mut Search) };
        let (mut area, mut cloaked) = (RECT::default(), 0u32);
        unsafe {
            let passes = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT.0 != 0;
            if passes || !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() || owner_of(window) == search.own {
                return BOOL(1);
            }
            let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32);
            if cloaked != 0 || GetWindowRect(window, &mut area).is_err() {
                return BOOL(1);
            }
        }
        let POINT { x, y } = search.point;
        if (area.left..area.right).contains(&x) && (area.top..area.bottom).contains(&y) {
            search.hit = Some(window);
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search {
        point: pointer()?,
        own: std::process::id(),
        hit: None,
    };
    let _ = unsafe { EnumWindows(Some(look), LPARAM(&raw mut search as isize)) };
    let hit = search.hit.filter(|window| in_strip(*window, search.point))?;
    let process = owner_of(hit);
    frames().into_iter().find(|frame| owner_of(*frame) == process).map(|frame| frame.0 as isize)
}

pub fn holds_own_strip(window: isize) -> bool {
    pointer().is_some_and(|point| in_strip(HWND(window as *mut _), point))
}

pub fn window_shape(window: isize) -> Option<(i32, i32)> {
    let window = HWND(window as *mut _);
    let mut area = RECT::default();
    unsafe { GetWindowRect(window, &mut area) }.ok()?;
    let dots = unsafe { GetDpiForWindow(window) }.max(96) as i32;
    Some(((area.right - area.left) * 96 / dots, (area.bottom - area.top) * 96 / dots))
}

pub fn pointer_held() -> bool {
    let button = if unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 { VK_RBUTTON } else { VK_LBUTTON };
    (unsafe { GetAsyncKeyState(i32::from(button.0)) }) < 0
}

pub fn escape_held() -> bool {
    (unsafe { GetAsyncKeyState(i32::from(VK_ESCAPE.0)) }) < 0
}

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn device(path: &str, access: u32) -> Option<Handle> {
    unsafe {
        CreateFileW(
            &HSTRING::from(path),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            None,
            OPEN_EXISTING,
            FILE_FLAGS_AND_ATTRIBUTES(0),
            None,
        )
    }
    .ok()
    .map(Handle)
}

fn control(device: &Handle, code: u32) -> bool {
    let mut length = 0;
    unsafe { DeviceIoControl(device.0, code, None, 0, None, 0, Some(&mut length), None) }.is_ok()
}

fn number(device: &Handle) -> Option<(u32, u32)> {
    let (mut number, mut length) = (STORAGE_DEVICE_NUMBER::default(), 0);
    unsafe {
        DeviceIoControl(
            device.0,
            IOCTL_STORAGE_GET_DEVICE_NUMBER,
            None,
            0,
            Some((&raw mut number).cast()),
            size_of::<STORAGE_DEVICE_NUMBER>() as u32,
            Some(&mut length),
            None,
        )
    }
    .ok()?;
    Some((number.DeviceType, number.DeviceNumber))
}

fn disk(wanted: (u32, u32)) -> Option<u32> {
    let class: *const GUID = &GUID_DEVINTERFACE_DISK;
    let list = unsafe { SetupDiGetClassDevsW(Some(class), None, None, DIGCF_PRESENT | DIGCF_DEVICEINTERFACE) }.ok()?;
    let mut found = None;
    for place in 0..256 {
        let mut face = SP_DEVICE_INTERFACE_DATA {
            cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
            ..Default::default()
        };
        if unsafe { SetupDiEnumDeviceInterfaces(list, None, class, place, &mut face) }.is_err() {
            break;
        }
        let mut room = vec![0u64; 512];
        let detail = room.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
        let mut info = SP_DEVINFO_DATA {
            cbSize: size_of::<SP_DEVINFO_DATA>() as u32,
            ..Default::default()
        };
        let path = unsafe {
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(list, &face, Some(detail), 4096, None, Some(&mut info)).is_err() {
                continue;
            }
            let start = (&raw const (*detail).DevicePath).cast::<u16>();
            text(std::slice::from_raw_parts(start, 2000))
        };
        if device(&path, 0).and_then(|device| number(&device)) == Some(wanted) {
            found = Some(info.DevInst);
            break;
        }
    }
    let _ = unsafe { SetupDiDestroyDeviceInfoList(list) };
    found
}

fn pull(device: u32) -> bool {
    let (mut veto, mut words) = (PNP_VETO_TYPE::default(), [0u16; 260]);
    let result = unsafe { CM_Request_Device_EjectW(device, Some(&mut veto), Some(&mut words), 0) };
    result == CR_SUCCESS && veto.0 == 0
}

fn release_media(letter: char) -> bool {
    let Some(volume) = device(&format!("\\\\.\\{letter}:"), GENERIC_READ.0 | GENERIC_WRITE.0) else { return false };
    control(&volume, FSCTL_LOCK_VOLUME) && control(&volume, FSCTL_DISMOUNT_VOLUME) && control(&volume, IOCTL_STORAGE_EJECT_MEDIA)
}

pub fn eject(root: &str) -> Ejected {
    let Some(letter) = root.chars().next().filter(char::is_ascii_alphabetic) else { return Ejected::Failed };
    let Some(wanted) = device(&format!("\\\\.\\{letter}:"), 0).and_then(|volume| number(&volume)) else {
        return Ejected::Failed;
    };
    let parent = disk(wanted).and_then(|disk| {
        let mut parent = 0;
        (unsafe { CM_Get_Parent(&mut parent, disk, 0) } == CR_SUCCESS).then_some(parent)
    });
    for turn in 0..3 {
        if turn > 0 {
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        if parent.is_some_and(pull) {
            return Ejected::Done;
        }
    }
    if release_media(letter) {
        return Ejected::Done;
    }
    Ejected::Busy
}
