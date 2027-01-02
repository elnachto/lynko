use super::install::{has_folders, installed};
use std::cell::Cell;
use std::os::windows::process::CommandExt;
use std::path::PathBuf;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcess, SetProcessWorkingSetSize};
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, MOD_NOREPEAT, MOD_WIN};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, FindWindowW,
    GetMessageW, KillTimer, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SendMessageTimeoutW, SetTimer,
    ASFW_ANY, MSG, SMTO_ABORTIFHUNG, WINDOW_EX_STYLE, WM_APP, WM_CLOSE, WM_DESTROY, WM_HOTKEY, WM_TIMER, WNDCLASSW,
    WS_POPUP,
};

const CLASS: PCWSTR = w!("LynkoKeys");
const HOTKEY: i32 = 1;
const RETRY: usize = 1;
const EVERY: u32 = 1000;
const TRIES: u32 = 20;
const ASK_READY: u32 = WM_APP + 1;
const DETACHED: u32 = 0x0000_0008;

thread_local! {
    static READY: Cell<bool> = const { Cell::new(false) };
    static TRIED: Cell<u32> = const { Cell::new(0) };
    static RETURNED: Cell<u32> = const { Cell::new(0) };
}

fn explorer() -> Option<PathBuf> {
    std::env::var_os("SystemRoot").map(|windows| PathBuf::from(windows).join("explorer.exe"))
}

fn open() {
    let program = installed().filter(|_| has_folders()).or_else(explorer);
    unsafe {
        let _ = AllowSetForegroundWindow(ASFW_ANY);
    }
    if let Some(program) = program {
        let _ = std::process::Command::new(program).spawn();
    }
}

unsafe fn claim(window: HWND) {
    if !READY.get() {
        READY.set(RegisterHotKey(Some(window), HOTKEY, MOD_WIN | MOD_NOREPEAT, u32::from(b'E')).is_ok());
    }
    TRIED.set(TRIED.get() + 1);
    if READY.get() || TRIED.get() >= TRIES {
        let _ = KillTimer(Some(window), RETRY);
    } else {
        SetTimer(Some(window), RETRY, EVERY, None);
    }
}

unsafe extern "system" fn answer(window: HWND, message: u32, first: WPARAM, second: LPARAM) -> LRESULT {
    match message {
        WM_HOTKEY => open(),
        WM_TIMER => claim(window),
        ASK_READY => return LRESULT(if READY.get() { 2 } else { 1 }),
        WM_CLOSE => {
            let _ = UnregisterHotKey(Some(window), HOTKEY);
            let _ = DestroyWindow(window);
        }
        WM_DESTROY => PostQuitMessage(0),
        message if message == RETURNED.get() && message != 0 => {
            TRIED.set(0);
            claim(window);
        }
        _ => return DefWindowProcW(window, message, first, second),
    }
    LRESULT(0)
}

fn resident() -> Option<HWND> {
    unsafe { FindWindowW(CLASS, PCWSTR::null()) }.ok().filter(|window| !window.is_invalid())
}

fn tell(message: u32) -> Option<usize> {
    let window = resident()?;
    let mut result = 0;
    unsafe {
        SendMessageTimeoutW(window, message, WPARAM(0), LPARAM(0), SMTO_ABORTIFHUNG, 1500, Some(&mut result));
    }
    Some(result)
}

pub fn run_keys() {
    if resident().is_some() {
        return;
    }
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let class = WNDCLASSW {
            lpfnWndProc: Some(answer),
            hInstance: module.into(),
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return;
        }
        RETURNED.set(RegisterWindowMessageW(w!("TaskbarCreated")));
        let made =
            CreateWindowExW(WINDOW_EX_STYLE(0), CLASS, CLASS, WS_POPUP, 0, 0, 0, 0, None, None, Some(module.into()), None);
        let Ok(window) = made else { return };
        claim(window);
        let _ = SetProcessWorkingSetSize(GetCurrentProcess(), usize::MAX, usize::MAX);
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
    }
}

pub fn keys_ready() -> bool {
    tell(ASK_READY) == Some(2)
}

pub fn start_keys(renew: bool) {
    if renew {
        tell(WM_CLOSE);
    } else if !has_folders() || resident().is_some() {
        return;
    }
    if let Some(program) = installed() {
        let _ = std::process::Command::new(program).arg("--keys").creation_flags(DETACHED).spawn();
    }
}
