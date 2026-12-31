use super::windows::{
    bitmap_pixels_min, dark, expand_env_vars, finish_messages, handler_icon, menu_icon_pixels,
    picture, png_dimensions, reg_enum_subkeys, reg_key_exists, reg_string, shell_display_name,
};
use super::{MenuOutcome, Picture, ShellItem, ShellMenuEvent};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Write};
use std::mem::{size_of, zeroed, ManuallyDrop};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{implement, w, Interface, IUnknown, BOOL, GUID, HSTRING, PCSTR, PCWSTR, PSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{
    CLSIDFromString, CoCreateInstance, CoFreeUnusedLibrariesEx, CoTaskMemFree, IDataObject,
    IPersist, IPersist_Impl, CLSCTX_ALL, CLSCTX_INPROC_SERVER,
};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, BHID_SFUIObject, IContextMenu, IContextMenu2, IContextMenu3,
    IExplorerCommand, IObjectWithSelection, IShellExtInit, IShellFolder, IShellItemArray,
    ILFindLastID, SHCreateDefaultContextMenu, SHCreateShellItemArrayFromIDLists,
    SHGetDesktopFolder, SHParseDisplayName, SHSetInstanceExplorer, CMF_EXPLORE, CMF_EXTENDEDVERBS,
    CMF_NORMAL, CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN, CMINVOKECOMMANDINFO,
    CMINVOKECOMMANDINFOEX, DEFCONTEXTMENU, ECF_HASSUBCOMMANDS, ECS_DISABLED, ECS_HIDDEN, GCS_VERBW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, EnumWindows, GetMenuItemCount, GetMenuItemInfoW, GetSubMenu, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, RegisterClassW, SetForegroundWindow,
    SetProcessDPIAware, SetWindowLongPtrW, TrackPopupMenuEx, GWLP_USERDATA, HMENU, MENUITEMINFOW,
    MFS_DISABLED, MFT_SEPARATOR, MIIM_BITMAP, MIIM_CHECKMARKS, MIIM_FTYPE, MIIM_ID, MIIM_STATE,
    MIIM_STRING, MIIM_SUBMENU, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM,
    WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
const ECF_ISSEPARATOR_FLAG: u32 = 0x20;
const ID_FIRST: u32 = 1;
const ID_LAST: u32 = 0x7FFF;
const MODERN_CMD_BASE: u32 = 0x8000;
const SUBMENU_BASE: u32 = 0x10000;
const MODERN_SUB_TAG: u32 = 0x10000;
const MODERN_SUB_BASE: u32 = 0x20000;
const INITIAL_TIMEOUT: Duration = Duration::from_millis(3500);
const CLOSE_GRACE: Duration = Duration::from_secs(5);
const INVOKE_HANG_LIMIT: Duration = Duration::from_secs(15);

const HIDDEN_VERBS: &[&str] = &[
    "open",
    "opennewprocess",
    "opennewtab",
    "opennewwindow",
    "explore",
    "find",
    "openas",
    "cut",
    "copy",
    "paste",
    "pastelink",
    "delete",
    "rename",
    "link",
    "properties",
    "copyaspath",
    "copyaspathmenu",
    "pintohome",
    "pintohomefile",
    "pintostartscreen",
    "taskbarpin",
    "unpinfromhome",
    "unpinfromstartscreen",
    "windows.modernshare",
    "windows.share",
    "share",
    "giveaccess",
    "includeinlibrary",
    "addtofavorites",
    "undo",
    "redo",
    "refresh",
    "view",
    "sortby",
    "groupby",
    "customize",
    "cmd",
    "powershell",
    "windowsterminal",
    "openinwindowsterminal",
    "selectall",
    "removeproperties",
    "previousversions",
    "restorepreviousversions",
];

static NATIVE_BUSY: AtomicBool = AtomicBool::new(false);

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MenuRequest {
    paths: Vec<String>,
    folder: String,
    x: i32,
    y: i32,
    extended: bool,
}

impl MenuRequest {
    fn valid(&self) -> bool {
        let clean = |text: &str| !text.is_empty() && !text.contains('\0') && !text.starts_with(':');
        if self.paths.is_empty() {
            clean(&self.folder)
        } else {
            self.paths.iter().all(|path| clean(path))
                && (self.folder.is_empty() || clean(&self.folder))
        }
    }
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct MenuCommand {
    #[serde(default)]
    command: Option<u32>,
}

#[derive(Serialize, Deserialize)]
struct WireIcon {
    w: u32,
    h: u32,
    data: String,
}

#[derive(Serialize, Deserialize)]
struct WireItem {
    id: u32,
    index: u32,
    text: String,
    icon: Option<WireIcon>,
    enabled: bool,
    submenu: bool,
    separator: bool,
    modern: bool,
    pin_id: String,
    blurry_omitted: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind")]
enum WireReply {
    Items { items: Vec<WireItem> },
    Submenu { index: u32, items: Vec<WireItem> },
    Ready,
    Invoked,
    Done,
    Closed,
}

const B64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn encode_b64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0] as u32;
        let b = *chunk.get(1).unwrap_or(&0) as u32;
        let c = *chunk.get(2).unwrap_or(&0) as u32;
        let n = (a << 16) | (b << 8) | c;
        out.push(B64[((n >> 18) & 63) as usize] as char);
        out.push(B64[((n >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 { B64[((n >> 6) & 63) as usize] as char } else { '=' });
        out.push(if chunk.len() > 2 { B64[(n & 63) as usize] as char } else { '=' });
    }
    out
}

fn b64_val(byte: u8) -> Option<u32> {
    match byte {
        b'A'..=b'Z' => Some((byte - b'A') as u32),
        b'a'..=b'z' => Some((byte - b'a' + 26) as u32),
        b'0'..=b'9' => Some((byte - b'0' + 52) as u32),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

fn decode_b64(text: &str) -> Option<Vec<u8>> {
    let bytes = text.as_bytes();
    if bytes.len() % 4 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3);
    for chunk in bytes.chunks_exact(4) {
        let a = b64_val(chunk[0])?;
        let b = b64_val(chunk[1])?;
        let c = if chunk[2] == b'=' { 0 } else { b64_val(chunk[2])? };
        let d = if chunk[3] == b'=' { 0 } else { b64_val(chunk[3])? };
        let n = (a << 18) | (b << 12) | (c << 6) | d;
        out.push((n >> 16) as u8);
        if chunk[2] != b'=' {
            out.push((n >> 8) as u8);
        }
        if chunk[3] != b'=' {
            out.push(n as u8);
        }
    }
    Some(out)
}

fn from_wire(items: Vec<WireItem>) -> Vec<ShellItem> {
    items
        .into_iter()
        .map(|item| {
            let icon = item.icon.and_then(|wire| {
                let rgba = decode_b64(&wire.data)?;
                let expected = (wire.w as usize).checked_mul(wire.h as usize)?.checked_mul(4)?;
                (rgba.len() == expected).then_some(Picture {
                    width: wire.w,
                    height: wire.h,
                    rgba,
                })
            });
            ShellItem {
                id: item.id,
                index: item.index,
                text: item.text,
                icon,
                enabled: item.enabled,
                submenu: item.submenu,
                separator: item.separator,
                modern: item.modern,
                pin_id: item.pin_id,
                blurry_omitted: item.blurry_omitted,
            }
        })
        .collect()
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return true;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = size_of::<TOKEN_ELEVATION>() as u32;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut TOKEN_ELEVATION as *mut _),
            size,
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(token);
        if !ok {
            return true;
        }
        elevation.TokenIsElevated != 0
    }
}

pub fn shift_held() -> bool {
    unsafe { GetKeyState(VK_SHIFT.0 as i32) < 0 }
}

fn process_has_visible_window(pid: u32) -> bool {
    struct Search {
        pid: u32,
        found: bool,
    }
    unsafe extern "system" fn check(hwnd: HWND, lparam: LPARAM) -> BOOL {
        let search = &mut *(lparam.0 as *mut Search);
        let mut owner_pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut owner_pid));
        if owner_pid == search.pid && IsWindowVisible(hwnd).as_bool() {
            search.found = true;
            return BOOL(0);
        }
        BOOL(1)
    }
    let mut search = Search { pid, found: false };
    unsafe {
        let _ = EnumWindows(Some(check), LPARAM(&mut search as *mut Search as isize));
    }
    search.found
}

fn write_json(stdin: &mut ChildStdin, value: &impl Serialize) -> bool {
    let Ok(mut line) = serde_json::to_string(value) else { return false };
    line.push('\n');
    stdin.write_all(line.as_bytes()).is_ok() && stdin.flush().is_ok()
}

struct SessionShared {
    stdin: Mutex<Option<ChildStdin>>,
    pid: Mutex<Option<u32>>,
    handed_off: AtomicBool,
    closed: AtomicBool,
    pending_expand: Mutex<Option<u32>>,
}

pub struct ShellMenuSession {
    shared: Arc<SessionShared>,
}

impl ShellMenuSession {
    pub fn start(
        paths: &[String],
        folder: &str,
        x: i32,
        y: i32,
        extended: bool,
        on_event: impl Fn(ShellMenuEvent) + Send + 'static,
    ) -> Option<Self> {
        if is_elevated() {
            return None;
        }
        let request = MenuRequest {
            paths: paths.to_vec(),
            folder: folder.to_string(),
            x,
            y,
            extended,
        };
        if !request.valid() {
            return None;
        }
        let shared = Arc::new(SessionShared {
            stdin: Mutex::new(None),
            pid: Mutex::new(None),
            handed_off: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            pending_expand: Mutex::new(None),
        });
        let worker = Arc::clone(&shared);
        std::thread::spawn(move || {
            run_session(request, worker, on_event);
        });
        Some(Self { shared })
    }

    pub fn expand(&self, index: u32) {
        if self.shared.closed.load(Ordering::Acquire) || self.shared.handed_off.load(Ordering::Acquire) {
            return;
        }
        if let Ok(mut guard) = self.shared.stdin.lock() {
            if let Some(stdin) = guard.as_mut() {
                let _ = write_json(
                    stdin,
                    &MenuCommand {
                        command: Some(SUBMENU_BASE + index),
                    },
                );
                return;
            }
        }
        if let Ok(mut pending) = self.shared.pending_expand.lock() {
            *pending = Some(index);
        }
    }

    pub fn invoke(self, command: u32) {
        self.shared.handed_off.store(true, Ordering::Release);
        if let Ok(pid_guard) = self.shared.pid.lock() {
            if let Some(pid) = *pid_guard {
                let _ = unsafe { AllowSetForegroundWindow(pid) };
            }
        }
        if let Ok(mut guard) = self.shared.stdin.lock() {
            if let Some(mut stdin) = guard.take() {
                let _ = write_json(&mut stdin, &MenuCommand { command: Some(command) });
            }
        }
    }

    pub fn show_native(self) {
        self.shared.handed_off.store(true, Ordering::Release);
        if let Ok(pid_guard) = self.shared.pid.lock() {
            if let Some(pid) = *pid_guard {
                let _ = unsafe { AllowSetForegroundWindow(pid) };
            }
        }
        if let Ok(mut guard) = self.shared.stdin.lock() {
            if let Some(mut stdin) = guard.take() {
                let _ = write_json(&mut stdin, &MenuCommand { command: Some(0) });
            }
        }
    }

    pub fn close(self) {
        close_shared(&self.shared);
    }
}

impl Drop for ShellMenuSession {
    fn drop(&mut self) {
        if !self.shared.handed_off.load(Ordering::Acquire) {
            close_shared(&self.shared);
        }
    }
}

fn close_shared(shared: &SessionShared) {
    if shared.closed.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Ok(mut guard) = shared.stdin.lock() {
        if let Some(mut stdin) = guard.take() {
            let _ = write_json(&mut stdin, &MenuCommand { command: None });
        }
    }
}

fn run_session(
    request: MenuRequest,
    shared: Arc<SessionShared>,
    on_event: impl Fn(ShellMenuEvent) + Send + 'static,
) {
    let Ok(exe) = std::env::current_exe() else { return };
    let Ok(mut child) = Command::new(exe)
        .arg("--menu")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return;
    };
    let pid = child.id();
    if let Ok(mut slot) = shared.pid.lock() {
        *slot = Some(pid);
    }
    let Some(mut stdin) = child.stdin.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    if !write_json(&mut stdin, &request) {
        let _ = child.kill();
        let _ = child.wait();
        return;
    }
    if shared.closed.load(Ordering::Acquire) {
        let _ = write_json(&mut stdin, &MenuCommand { command: None });
        drop(stdin);
        wait_or_kill(&mut child, CLOSE_GRACE);
        return;
    }
    if let Ok(mut guard) = shared.stdin.lock() {
        if let Ok(mut pending) = shared.pending_expand.lock() {
            if let Some(index) = pending.take() {
                let _ = write_json(
                    &mut stdin,
                    &MenuCommand {
                        command: Some(SUBMENU_BASE + index),
                    },
                );
            }
        }
        *guard = Some(stdin);
    }
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return;
    };
    let (tx, rx) = mpsc::channel::<WireReply>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
            if let Ok(reply) = serde_json::from_str::<WireReply>(line.trim()) {
                if tx.send(reply).is_err() {
                    break;
                }
            }
            line.clear();
        }
    });

    let started = Instant::now();
    let got_initial = loop {
        if shared.closed.load(Ordering::Acquire) && !shared.handed_off.load(Ordering::Acquire) {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        let left = INITIAL_TIMEOUT.saturating_sub(started.elapsed());
        if left.is_zero() {
            break false;
        }
        match rx.recv_timeout(left.min(Duration::from_millis(25))) {
            Ok(WireReply::Items { items }) => {
                if !shared.closed.load(Ordering::Acquire) {
                    on_event(ShellMenuEvent::Items(from_wire(items)));
                }
                break true;
            }
            Ok(_) => {}
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break false,
        }
    };
    if !got_initial {
        if let Ok(mut guard) = shared.stdin.lock() {
            guard.take();
        }
        let _ = child.kill();
        let _ = child.wait();
        if !shared.closed.load(Ordering::Acquire) {
            on_event(ShellMenuEvent::Items(Vec::new()));
        }
        return;
    }

    let mut stage = "open";
    let mut invoked = false;
    let mut closed_at: Option<Instant> = None;
    let mut invoked_at: Option<Instant> = None;
    let mut idle_since: Option<Instant> = None;

    loop {
        while let Ok(reply) = rx.try_recv() {
            match reply {
                WireReply::Submenu { index, items } => {
                    if !shared.closed.load(Ordering::Acquire) {
                        on_event(ShellMenuEvent::Submenu {
                            index,
                            items: from_wire(items),
                        });
                    }
                }
                WireReply::Ready => stage = "native",
                WireReply::Invoked => {
                    stage = "invoking";
                    invoked = true;
                    invoked_at = Some(Instant::now());
                }
                WireReply::Done => {
                    stage = "waiting";
                    idle_since = None;
                }
                WireReply::Closed => {
                    stage = "closed";
                    closed_at = Some(Instant::now());
                }
                WireReply::Items { .. } => {}
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if shared.handed_off.load(Ordering::Acquire) {
                    let outcome = if status.success() {
                        if invoked { MenuOutcome::Invoked } else { MenuOutcome::Closed }
                    } else {
                        MenuOutcome::Crashed
                    };
                    on_event(ShellMenuEvent::Done(outcome));
                }
                return;
            }
            Ok(None) => {}
            Err(_) => {
                if shared.handed_off.load(Ordering::Acquire) {
                    on_event(ShellMenuEvent::Done(MenuOutcome::Crashed));
                }
                return;
            }
        }
        if shared.closed.load(Ordering::Acquire) && !shared.handed_off.load(Ordering::Acquire) {
            let since = *closed_at.get_or_insert_with(Instant::now);
            if since.elapsed() > CLOSE_GRACE {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
        match stage {
            "closed" => {
                if closed_at.is_some_and(|at| at.elapsed() > CLOSE_GRACE) {
                    let _ = child.kill();
                    let _ = child.wait();
                    if shared.handed_off.load(Ordering::Acquire) {
                        on_event(ShellMenuEvent::Done(MenuOutcome::Hung));
                    }
                    return;
                }
            }
            "invoking" => {
                if process_has_visible_window(pid) {
                    invoked_at = Some(Instant::now());
                } else if invoked_at.is_some_and(|at| at.elapsed() > INVOKE_HANG_LIMIT) {
                    let _ = child.kill();
                    let _ = child.wait();
                    on_event(ShellMenuEvent::Done(MenuOutcome::Hung));
                    return;
                }
            }
            "waiting" => {
                if process_has_visible_window(pid) {
                    idle_since = None;
                } else {
                    let since = *idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > CLOSE_GRACE {
                        let _ = child.kill();
                        let _ = child.wait();
                        on_event(ShellMenuEvent::Done(MenuOutcome::Invoked));
                        return;
                    }
                }
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

fn wait_or_kill(child: &mut Child, limit: Duration) {
    let started = Instant::now();
    while started.elapsed() < limit {
        if child.try_wait().ok().flatten().is_some() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    let _ = child.kill();
    let _ = child.wait();
}

pub fn show_shell_menu(
    paths: &[String],
    folder: &str,
    x: i32,
    y: i32,
    extended: bool,
    done: impl FnOnce(MenuOutcome) + Send + 'static,
) {
    if is_elevated() {
        done(MenuOutcome::Elevated);
        return;
    }
    let request = MenuRequest {
        paths: paths.to_vec(),
        folder: folder.to_string(),
        x,
        y,
        extended,
    };
    if !request.valid() {
        done(MenuOutcome::Closed);
        return;
    }
    if NATIVE_BUSY.swap(true, Ordering::AcqRel) {
        done(MenuOutcome::Busy);
        return;
    }
    std::thread::spawn(move || {
        let outcome = run_native_child(&request);
        NATIVE_BUSY.store(false, Ordering::Release);
        done(outcome);
    });
}

fn run_native_child(request: &MenuRequest) -> MenuOutcome {
    let Ok(exe) = std::env::current_exe() else { return MenuOutcome::Crashed };
    let Ok(mut child) = Command::new(exe)
        .arg("--menu")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    else {
        return MenuOutcome::Crashed;
    };
    let pid = child.id();
    let _ = unsafe { AllowSetForegroundWindow(pid) };
    if let Some(mut stdin) = child.stdin.take() {
        let ok = write_json(&mut stdin, request)
            && write_json(&mut stdin, &MenuCommand { command: Some(0) });
        if !ok {
            let _ = child.kill();
            let _ = child.wait();
            return MenuOutcome::Crashed;
        }
    }
    let Some(stdout) = child.stdout.take() else {
        let _ = child.kill();
        let _ = child.wait();
        return MenuOutcome::Crashed;
    };
    let (tx, rx) = mpsc::channel::<WireReply>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut line = String::new();
        while reader.read_line(&mut line).is_ok_and(|n| n > 0) {
            if let Ok(reply) = serde_json::from_str::<WireReply>(line.trim()) {
                if tx.send(reply).is_err() {
                    break;
                }
            }
            line.clear();
        }
    });
    let mut stage = "opening";
    let mut invoked = false;
    let mut closed_at: Option<Instant> = None;
    let mut invoked_at: Option<Instant> = None;
    let mut idle_since: Option<Instant> = None;
    loop {
        while let Ok(reply) = rx.try_recv() {
            match reply {
                WireReply::Ready => stage = "shown",
                WireReply::Closed => {
                    stage = "closed";
                    closed_at = Some(Instant::now());
                }
                WireReply::Invoked => {
                    stage = "invoking";
                    invoked = true;
                    invoked_at = Some(Instant::now());
                }
                WireReply::Done => {
                    stage = "waiting";
                    idle_since = None;
                }
                _ => {}
            }
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                if status.success() {
                    return if invoked { MenuOutcome::Invoked } else { MenuOutcome::Closed };
                }
                return MenuOutcome::Crashed;
            }
            Ok(None) => {}
            Err(_) => return MenuOutcome::Crashed,
        }
        match stage {
            "closed" => {
                if closed_at.is_some_and(|at| at.elapsed() > CLOSE_GRACE) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return MenuOutcome::Hung;
                }
            }
            "invoking" => {
                if process_has_visible_window(pid) {
                    invoked_at = Some(Instant::now());
                } else if invoked_at.is_some_and(|at| at.elapsed() > INVOKE_HANG_LIMIT) {
                    let _ = child.kill();
                    let _ = child.wait();
                    return MenuOutcome::Hung;
                }
            }
            "waiting" => {
                if process_has_visible_window(pid) {
                    idle_since = None;
                } else {
                    let since = *idle_since.get_or_insert_with(Instant::now);
                    if since.elapsed() > CLOSE_GRACE {
                        let _ = child.kill();
                        let _ = child.wait();
                        return MenuOutcome::Invoked;
                    }
                }
            }
            _ => {}
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

struct HandlerSlot {
    cm2: Option<IContextMenu2>,
    cm3: Option<IContextMenu3>,
}

unsafe extern "system" fn menu_wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const HandlerSlot;
    if !ptr.is_null() {
        let slot = &*ptr;
        if msg == WM_MENUCHAR {
            if let Some(cm3) = &slot.cm3 {
                let mut result = LRESULT(0);
                if cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)).is_ok() {
                    return result;
                }
            }
        } else if msg == WM_INITMENUPOPUP || msg == WM_DRAWITEM || msg == WM_MEASUREITEM {
            if let Some(cm3) = &slot.cm3 {
                let mut result = LRESULT(0);
                if cm3.HandleMenuMsg2(msg, wparam, lparam, Some(&mut result)).is_ok() {
                    return if msg == WM_INITMENUPOPUP { LRESULT(0) } else { result };
                }
            } else if let Some(cm2) = &slot.cm2 {
                if cm2.HandleMenuMsg(msg, wparam, lparam).is_ok() {
                    return if msg == WM_INITMENUPOPUP { LRESULT(0) } else { LRESULT(1) };
                }
            }
        }
    }
    DefWindowProcW(hwnd, msg, wparam, lparam)
}

#[implement(IPersist)]
struct InstanceKeeper(Arc<AtomicBool>);

impl Drop for InstanceKeeper {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

impl IPersist_Impl for InstanceKeeper_Impl {
    fn GetClassID(&self) -> windows::core::Result<GUID> {
        Ok(GUID::zeroed())
    }
}

unsafe fn create_helper_window(x: i32, y: i32) -> Option<HWND> {
    let class_name = w!("LynkoShellMenuHost");
    let class = WNDCLASSW {
        lpfnWndProc: Some(menu_wndproc),
        lpszClassName: class_name,
        ..Default::default()
    };
    let _ = RegisterClassW(&class);
    CreateWindowExW(
        WS_EX_TOOLWINDOW,
        class_name,
        w!(""),
        WS_POPUP,
        x,
        y,
        0,
        0,
        None,
        None,
        None,
        None,
    )
    .ok()
}

unsafe fn parse_pidl(path: &str) -> Option<*mut ITEMIDLIST> {
    let mut pidl = std::ptr::null_mut();
    SHParseDisplayName(&HSTRING::from(path), None, &mut pidl, 0, None).ok()?;
    (!pidl.is_null()).then_some(pidl)
}

unsafe fn take_pwstr(raw: PWSTR) -> String {
    if raw.is_null() {
        return String::new();
    }
    let value = raw.to_string().unwrap_or_default();
    CoTaskMemFree(Some(raw.0 as *const _));
    value
}

unsafe fn build_shell_item_array(request: &MenuRequest) -> Option<IShellItemArray> {
    let targets: Vec<&str> = if request.paths.is_empty() {
        if request.folder.is_empty() {
            return None;
        }
        vec![request.folder.as_str()]
    } else {
        request.paths.iter().map(String::as_str).collect()
    };
    let mut owned = Vec::new();
    for path in targets {
        if let Some(pidl) = parse_pidl(path) {
            owned.push(pidl);
        }
    }
    if owned.is_empty() {
        return None;
    }
    let borrowed: Vec<*const ITEMIDLIST> = owned.iter().map(|pidl| pidl.cast_const()).collect();
    let result = SHCreateShellItemArrayFromIDLists(&borrowed).ok();
    for pidl in owned {
        CoTaskMemFree(Some(pidl as *const _));
    }
    result
}

unsafe fn bind_context_menu(request: &MenuRequest, hwnd: HWND) -> Option<IContextMenu> {
    let desktop: IShellFolder = SHGetDesktopFolder().ok()?;
    if request.paths.is_empty() {
        let folder_pidl = parse_pidl(&request.folder)?;
        let folder: windows::core::Result<IShellFolder> = desktop.BindToObject(folder_pidl, None);
        CoTaskMemFree(Some(folder_pidl as *const _));
        return folder.ok()?.CreateViewObject::<IContextMenu>(hwnd).ok();
    }
    let parents: Vec<Option<String>> = request.paths.iter().map(|path| crate::folder::outer(path)).collect();
    let shared_parent = parents
        .first()
        .and_then(|first| first.as_ref())
        .filter(|first| {
            parents
                .iter()
                .all(|parent| parent.as_ref().is_some_and(|p| p.eq_ignore_ascii_case(first)))
        })
        .cloned();
    if let Some(parent_path) = shared_parent {
        let parent_pidl = parse_pidl(&parent_path)?;
        let parent_folder: windows::core::Result<IShellFolder> = desktop.BindToObject(parent_pidl, None);
        CoTaskMemFree(Some(parent_pidl as *const _));
        let parent_folder = parent_folder.ok()?;
        let mut owned: Vec<*mut ITEMIDLIST> = Vec::new();
        for path in &request.paths {
            if let Some(pidl) = parse_pidl(path) {
                owned.push(pidl);
            }
        }
        if owned.is_empty() {
            return None;
        }
        let children: Vec<*const ITEMIDLIST> = owned
            .iter()
            .map(|pidl| ILFindLastID(*pidl).cast_const())
            .collect();
        let menu = parent_folder.GetUIObjectOf::<IContextMenu>(hwnd, &children, None).ok();
        for pidl in owned {
            CoTaskMemFree(Some(pidl as *const _));
        }
        return menu;
    }
    let mut owned: Vec<*mut ITEMIDLIST> = Vec::new();
    for path in &request.paths {
        if let Some(pidl) = parse_pidl(path) {
            owned.push(pidl);
        }
    }
    if owned.is_empty() {
        return None;
    }
    let borrowed: Vec<*const ITEMIDLIST> = owned.iter().map(|pidl| pidl.cast_const()).collect();
    let direct = SHCreateShellItemArrayFromIDLists(&borrowed)
        .and_then(|items| items.BindToHandler::<_, IContextMenu>(None, &BHID_SFUIObject))
        .ok();
    if direct.is_some() {
        for pidl in owned {
            CoTaskMemFree(Some(pidl as *const _));
        }
        return direct;
    }
    let mut keys = Vec::new();
    for name in [w!("*"), w!("AllFilesystemObjects")] {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CLASSES_ROOT, name, Some(0), KEY_READ, &mut key).is_ok() {
            keys.push(key);
        }
    }
    let dcm = DEFCONTEXTMENU {
        hwnd,
        pcmcb: ManuallyDrop::new(None),
        pidlFolder: std::ptr::null_mut(),
        psf: ManuallyDrop::new(Some(desktop)),
        cidl: owned.len() as u32,
        apidl: owned.as_mut_ptr(),
        punkAssociationInfo: ManuallyDrop::new(None),
        cKeys: keys.len() as u32,
        aKeys: if keys.is_empty() { std::ptr::null() } else { keys.as_ptr() },
    };
    let menu = SHCreateDefaultContextMenu::<IContextMenu>(&dcm).ok();
    let _ = ManuallyDrop::into_inner(dcm.psf);
    for key in keys {
        let _ = RegCloseKey(key);
    }
    for pidl in owned {
        CoTaskMemFree(Some(pidl as *const _));
    }
    menu
}

fn clean_label(raw: &str) -> String {
    let base = raw.split('\t').next().unwrap_or(raw);
    let mut out = String::with_capacity(base.len());
    let mut chars = base.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
                out.push('&');
            }
        } else {
            out.push(c);
        }
    }
    out.trim().to_string()
}

fn is_hidden_verb(verb: &str) -> bool {
    !verb.is_empty() && HIDDEN_VERBS.contains(&verb)
}

fn looks_like_braced_guid(text: &str) -> bool {
    let bytes = text.as_bytes();
    bytes.len() == 38 && bytes[0] == b'{' && bytes[37] == b'}' && bytes[9] == b'-'
}

fn is_packaged_clsid(clsid: &str) -> bool {
    if !looks_like_braced_guid(clsid) {
        return false;
    }
    reg_key_exists(HKEY_CLASSES_ROOT, &format!("PackagedCom\\ClassIndex\\{clsid}"))
}

fn package_family_name(full_name: &str) -> String {
    let mut parts = full_name.split('_');
    let Some(name) = parts.next() else { return full_name.to_lowercase() };
    let Some(publisher) = full_name.rsplit('_').next() else { return full_name.to_lowercase() };
    if name.is_empty() || publisher.is_empty() || name == full_name {
        full_name.to_lowercase()
    } else {
        format!("{name}_{publisher}").to_lowercase()
    }
}

fn normalize_clsid(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches('{').trim_matches('}');
    if trimmed.len() == 36 && trimmed.chars().all(|c| c.is_ascii_hexdigit() || c == '-') {
        Some(format!("{{{}}}", trimmed.to_lowercase()))
    } else {
        None
    }
}

fn extract_xml_attr(tag: &str, attr_name: &str) -> Option<String> {
    let lower = tag.to_ascii_lowercase();
    let needle = attr_name.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut pos = 0;
    while let Some(found) = lower[pos..].find(&needle) {
        let start = pos + found;
        let prev_ok = start == 0 || bytes[start - 1].is_ascii_whitespace() || bytes[start - 1] == b':';
        let after = start + needle.len();
        if prev_ok {
            let mut cursor = after;
            while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                cursor += 1;
            }
            if cursor < bytes.len() && bytes[cursor] == b'=' {
                cursor += 1;
                while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
                    cursor += 1;
                }
                if cursor < bytes.len() && (bytes[cursor] == b'"' || bytes[cursor] == b'\'') {
                    let quote = bytes[cursor];
                    let val_start = cursor + 1;
                    if let Some(rel_end) = tag.as_bytes()[val_start..].iter().position(|&b| b == quote) {
                        return Some(tag[val_start..val_start + rel_end].to_string());
                    }
                }
            }
        }
        pos = after;
    }
    None
}

fn extract_xml_text(xml: &str, tag_name: &str) -> Option<String> {
    let open = format!("<{tag_name}>");
    let close = format!("</{tag_name}>");
    let lower = xml.to_ascii_lowercase();
    let start = lower.find(&open.to_ascii_lowercase())? + open.len();
    let end = lower[start..].find(&close.to_ascii_lowercase())?;
    let value = xml[start..start + end].trim();
    (!value.is_empty()).then(|| value.to_string())
}

#[derive(Clone)]
struct PackageVerb {
    item_type: String,
    verb_id: String,
    clsid: String,
}

#[derive(Clone)]
struct PackageInfo {
    full_name: String,
    family: String,
    install_dir: PathBuf,
    package_root: PathBuf,
    logos: Vec<(String, u32)>,
    executables: Vec<String>,
    verbs: Vec<PackageVerb>,
}

fn parse_manifest_verbs(xml: &str) -> (Vec<PackageVerb>, Vec<(String, u32)>, Vec<String>) {
    let mut verbs = Vec::new();
    let mut logos = Vec::new();
    let mut executables = Vec::new();
    let bytes = xml.as_bytes();
    let mut i = 0;
    let mut in_context_ext = false;
    let mut current_item_type: Option<String> = None;

    while i < bytes.len() {
        if bytes[i] != b'<' {
            i += 1;
            continue;
        }
        if xml[i..].starts_with("<!--") {
            if let Some(end) = xml[i + 4..].find("-->") {
                i += 4 + end + 3;
                continue;
            }
            break;
        }
        let Some(rel_end) = xml[i + 1..].find('>') else { break };
        let tag = &xml[i + 1..i + 1 + rel_end];
        i += rel_end + 2;
        let trimmed = tag.trim();
        if trimmed.is_empty() || trimmed.starts_with('?') || trimmed.starts_with('!') {
            continue;
        }
        let closing = trimmed.starts_with('/');
        let self_closing = trimmed.ends_with('/');
        let name_part = trimmed
            .trim_start_matches('/')
            .split(|c: char| c.is_ascii_whitespace() || c == '/')
            .next()
            .unwrap_or("");
        let local = name_part.rsplit(':').next().unwrap_or(name_part);

        if closing {
            if local.eq_ignore_ascii_case("Extension") {
                in_context_ext = false;
                current_item_type = None;
            } else if local.eq_ignore_ascii_case("ItemType") {
                current_item_type = None;
            }
            continue;
        }

        if local.eq_ignore_ascii_case("VisualElements") {
            if let Some(s44) = extract_xml_attr(trimmed, "Square44x44Logo") {
                logos.push((s44, 44));
            }
            if let Some(s150) = extract_xml_attr(trimmed, "Square150x150Logo") {
                logos.push((s150, 150));
            }
        } else if local.eq_ignore_ascii_case("Application") {
            if let Some(exe) = extract_xml_attr(trimmed, "Executable") {
                executables.push(exe);
            }
        } else if local.eq_ignore_ascii_case("Extension") {
            if let Some(cat) = extract_xml_attr(trimmed, "Category") {
                if cat.eq_ignore_ascii_case("windows.fileExplorerContextMenus") && !self_closing {
                    in_context_ext = true;
                }
            }
        } else if in_context_ext && local.eq_ignore_ascii_case("ItemType") {
            if let Some(kind) = extract_xml_attr(trimmed, "Type") {
                if !self_closing {
                    current_item_type = Some(kind.trim().to_ascii_lowercase());
                }
            }
        } else if in_context_ext && local.eq_ignore_ascii_case("Verb") {
            if let (Some(kind), Some(verb_id), Some(raw_clsid)) = (
                current_item_type.as_ref(),
                extract_xml_attr(trimmed, "Id"),
                extract_xml_attr(trimmed, "Clsid"),
            ) {
                if let Some(clsid) = normalize_clsid(&raw_clsid) {
                    verbs.push(PackageVerb {
                        item_type: kind.clone(),
                        verb_id: verb_id.trim().to_string(),
                        clsid,
                    });
                }
            }
        }
    }
    if let Some(prop_logo) = extract_xml_text(xml, "Logo") {
        logos.push((prop_logo, 50));
    }
    (verbs, logos, executables)
}

fn discover_modern_packages() -> (Vec<PackageInfo>, HashSet<String>) {
    let pcom_packages: HashSet<String> = reg_enum_subkeys(HKEY_CLASSES_ROOT, "PackagedCom\\Package")
        .into_iter()
        .map(|name| name.to_ascii_lowercase())
        .collect();
    let repo_key = "Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppModel\\Repository\\Packages";
    let user_packages = reg_enum_subkeys(HKEY_CURRENT_USER, repo_key);
    let windows_apps = std::env::var_os("ProgramW6432")
        .or_else(|| std::env::var_os("ProgramFiles"))
        .map(|base| PathBuf::from(base).join("WindowsApps"));

    let mut packages = Vec::new();
    let mut modern_clsids = HashSet::new();
    for full_name in user_packages {
        if !pcom_packages.contains(&full_name.to_ascii_lowercase()) {
            continue;
        }
        let pkg_key = format!("{repo_key}\\{full_name}");
        let package_root = reg_string(HKEY_CURRENT_USER, &pkg_key, Some("PackageRootFolder"))
            .map(PathBuf::from)
            .unwrap_or_default();
        let manifest_from_apps = windows_apps
            .as_ref()
            .map(|dir| dir.join(&full_name).join("AppxManifest.xml"))
            .filter(|path| path.is_file());
        let manifest_from_root = (!package_root.as_os_str().is_empty())
            .then(|| package_root.join("AppxManifest.xml"))
            .filter(|path| path.is_file());
        let Some(manifest_path) = manifest_from_apps.or(manifest_from_root) else { continue };
        let Ok(xml) = std::fs::read_to_string(&manifest_path) else { continue };
        if !xml.contains("fileExplorerContextMenus") {
            continue;
        }
        let (verbs, logos, executables) = parse_manifest_verbs(&xml);
        if verbs.is_empty() {
            continue;
        }
        for verb in &verbs {
            modern_clsids.insert(verb.clsid.clone());
        }
        let install_dir = manifest_path.parent().map(Path::to_path_buf).unwrap_or_default();
        let root_dir = if package_root.as_os_str().is_empty() {
            install_dir.clone()
        } else {
            package_root
        };
        packages.push(PackageInfo {
            family: package_family_name(&full_name),
            full_name,
            install_dir,
            package_root: root_dir,
            logos,
            executables,
            verbs,
        });
    }
    (packages, modern_clsids)
}

enum SelectionKind {
    Background,
    Directories,
    Files(Option<String>),
    Mixed,
}

fn classify_selection(request: &MenuRequest) -> SelectionKind {
    if request.paths.is_empty() {
        return SelectionKind::Background;
    }
    let mut dirs = 0usize;
    let mut files = 0usize;
    let mut shared_ext: Option<Option<String>> = None;
    for path in &request.paths {
        if Path::new(path).is_dir() {
            dirs += 1;
        } else {
            files += 1;
            let ext = crate::folder::extension(path);
            let dot = (!ext.is_empty()).then(|| format!(".{}", ext.to_ascii_lowercase()));
            shared_ext = match shared_ext {
                None => Some(dot),
                Some(prev) if prev == dot => Some(prev),
                Some(_) => Some(None),
            };
        }
    }
    if dirs > 0 && files == 0 {
        SelectionKind::Directories
    } else if files > 0 && dirs == 0 {
        SelectionKind::Files(shared_ext.flatten())
    } else {
        SelectionKind::Mixed
    }
}

fn matching_package_verbs<'a>(
    pkg: &'a PackageInfo,
    selection: &SelectionKind,
) -> Vec<&'a PackageVerb> {
    let mut out: Vec<&'a PackageVerb> = Vec::new();
    let mut seen_clsids: HashSet<&str> = HashSet::new();
    match selection {
        SelectionKind::Background => {
            for verb in &pkg.verbs {
                if verb.item_type == "directory\\background" && seen_clsids.insert(&verb.clsid) {
                    out.push(verb);
                }
            }
        }
        SelectionKind::Directories => {
            for verb in &pkg.verbs {
                if (verb.item_type == "directory" || verb.item_type == "folder")
                    && seen_clsids.insert(&verb.clsid)
                {
                    out.push(verb);
                }
            }
        }
        SelectionKind::Files(ext) => {
            if let Some(dot_ext) = ext {
                for verb in &pkg.verbs {
                    if verb.item_type == *dot_ext && seen_clsids.insert(&verb.clsid) {
                        out.push(verb);
                    }
                }
            }
            for verb in &pkg.verbs {
                if verb.item_type == "*" && seen_clsids.insert(&verb.clsid) {
                    out.push(verb);
                }
            }
        }
        SelectionKind::Mixed => {
            let dir_clsids: HashSet<&str> = pkg
                .verbs
                .iter()
                .filter(|v| v.item_type == "directory" || v.item_type == "folder")
                .map(|v| v.clsid.as_str())
                .collect();
            for verb in &pkg.verbs {
                if verb.item_type == "*"
                    && dir_clsids.contains(verb.clsid.as_str())
                    && seen_clsids.insert(&verb.clsid)
                {
                    out.push(verb);
                }
            }
        }
    }
    out
}

fn parse_qualifier_number(qualifiers: &str, prefix: &str) -> Option<u32> {
    let lower = qualifiers.to_ascii_lowercase();
    let pos = lower.find(prefix)?;
    let digits: String = lower[pos + prefix.len()..]
        .chars()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    digits.parse::<u32>().ok()
}

unsafe fn find_logo_variant(base: &Path, rel: &str, nominal: u32, icon_size: u32, is_dark: bool) -> Option<Picture> {
    let normalized = rel.replace('/', "\\");
    let full = base.join(&normalized);
    let parent = full.parent()?;
    let stem = full.file_stem()?.to_str()?.to_ascii_lowercase();
    let ext = full.extension()?.to_str()?.to_ascii_lowercase();
    let Ok(entries) = std::fs::read_dir(parent) else { return None };

    let mut best: Option<(u8, u8, u32, PathBuf)> = None;
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else { continue };
        let low = name.to_ascii_lowercase();
        if !low.ends_with(&format!(".{ext}")) {
            continue;
        }
        let body = &low[..low.len() - ext.len() - 1];
        let qualifiers = if body == stem {
            ""
        } else if let Some(rest) = body.strip_prefix(&format!("{stem}.")) {
            rest
        } else {
            continue;
        };
        let contrast_penalty = if qualifiers.contains("contrast-") { 1u8 } else { 0u8 };
        let plate_rank = if !is_dark && qualifiers.contains("lightunplated") {
            0u8
        } else if qualifiers.contains("altform-unplated") || qualifiers.contains("unplated") {
            1u8
        } else if qualifiers.is_empty() {
            2u8
        } else {
            3u8
        };
        let actual_px = if ext == "png" {
            match png_dimensions(&path) {
                Some((w, h)) => w.min(h),
                None => continue,
            }
        } else if let Some(ts) = parse_qualifier_number(qualifiers, "targetsize-") {
            ts
        } else if let Some(sc) = parse_qualifier_number(qualifiers, "scale-") {
            (nominal * sc + 50) / 100
        } else {
            nominal
        };
        if actual_px < icon_size {
            continue;
        }
        let key = (contrast_penalty, plate_rank, actual_px);
        if best.as_ref().is_none_or(|b| key < (b.0, b.1, b.2)) {
            best = Some((key.0, key.1, key.2, path));
        }
    }
    let (_, _, _, chosen) = best?;
    handler_icon(&chosen.to_string_lossy(), 0, icon_size)
}

unsafe fn package_logo_icon(pkg: &PackageInfo, icon_size: u32, is_dark: bool) -> Option<Picture> {
    let mut bases: Vec<&Path> = Vec::new();
    if !pkg.install_dir.as_os_str().is_empty() {
        bases.push(&pkg.install_dir);
    }
    if !pkg.package_root.as_os_str().is_empty() && pkg.package_root != pkg.install_dir {
        bases.push(&pkg.package_root);
    }
    if let Some(parent) = pkg.package_root.parent() {
        if parent != pkg.install_dir && parent != pkg.package_root {
            bases.push(parent);
        }
    }
    for (logo, nominal) in &pkg.logos {
        for base in &bases {
            if let Some(pic) = find_logo_variant(base, logo, *nominal, icon_size, is_dark) {
                return Some(pic);
            }
        }
    }
    None
}

unsafe fn resolve_package_icon_spec(pkg: &PackageInfo, raw: &str, icon_size: u32) -> Option<Picture> {
    let (spec_path, index) = parse_icon_spec(raw);
    if spec_path.is_empty() {
        return None;
    }
    let expanded = expand_env_vars(&spec_path);
    let trimmed = expanded.trim().trim_matches('"');
    if trimmed.starts_with('@') || Path::new(trimmed).is_absolute() {
        if let Some(pic) = handler_icon(trimmed, index, icon_size) {
            return Some(pic);
        }
    }
    for base in [&pkg.package_root, &pkg.install_dir] {
        if !base.as_os_str().is_empty() {
            let candidate = base.join(trimmed.replace('/', "\\"));
            if candidate.exists() {
                if let Some(pic) = handler_icon(&candidate.to_string_lossy(), index, icon_size) {
                    return Some(pic);
                }
            }
        }
    }
    None
}

unsafe fn package_binary_icon(pkg: &PackageInfo, clsid: &str, icon_size: u32) -> Option<Picture> {
    let class_key = format!("PackagedCom\\Package\\{}\\Class\\{}", pkg.full_name, clsid);
    if let Some(dll) = reg_string(HKEY_CLASSES_ROOT, &class_key, Some("DllPath")) {
        if let Some(pic) = resolve_package_icon_spec(pkg, &dll, icon_size) {
            return Some(pic);
        }
        let resolved = if Path::new(&dll).is_absolute() {
            PathBuf::from(&dll)
        } else {
            pkg.package_root.join(dll.replace('/', "\\"))
        };
        if let Some(pic) = sibling_exe_icon(&resolved, icon_size) {
            return Some(pic);
        }
    }
    for exe in &pkg.executables {
        if let Some(pic) = resolve_package_icon_spec(pkg, exe, icon_size) {
            return Some(pic);
        }
    }
    sibling_exe_icon(&pkg.package_root.join("_"), icon_size)
}

fn is_system_directory(dir: &Path) -> bool {
    let low = dir.to_string_lossy().to_ascii_lowercase();
    if let Ok(win) = std::env::var("SystemRoot").or_else(|_| std::env::var("WINDIR")) {
        let win_low = win.to_ascii_lowercase();
        if low == win_low || low.starts_with(&format!("{win_low}\\")) {
            return true;
        }
    }
    false
}

unsafe fn sibling_exe_icon(path: &Path, icon_size: u32) -> Option<Picture> {
    let dir = path.parent()?;
    if is_system_directory(dir) {
        return None;
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return None };
    let mut candidates: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let candidate = entry.path();
        if !candidate.is_file() {
            continue;
        }
        let Some(name) = candidate.file_name().and_then(|n| n.to_str()) else { continue };
        let low = name.to_ascii_lowercase();
        if !low.ends_with(".exe") {
            continue;
        }
        if low.starts_with("unins") || low.contains("uninstall") || low.contains("setup") {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        candidates.push((size, candidate));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, exe) in candidates {
        if let Some(pic) = handler_icon(&exe.to_string_lossy(), 0, icon_size) {
            return Some(pic);
        }
    }
    None
}

struct ModernEntry {
    cmd: IExplorerCommand,
    pkg: PackageInfo,
    clsid: String,
}

unsafe fn query_modern_commands(
    packages: &[PackageInfo],
    selection: &SelectionKind,
    shell_items: Option<&IShellItemArray>,
    classic_order: &HashMap<String, usize>,
    icon_size: u32,
    is_dark: bool,
    store: &mut Vec<ModernEntry>,
) -> Vec<WireItem> {
    let mut collected: Vec<(usize, usize, WireItem)> = Vec::new();
    let mut discovery_idx = 0usize;
    for pkg in packages {
        for verb in matching_package_verbs(pkg, selection) {
            if verb.verb_id.eq_ignore_ascii_case("openterminalhere") {
                continue;
            }
            let Ok(guid) = CLSIDFromString(&HSTRING::from(&verb.clsid)) else { continue };
            let Ok(cmd) = CoCreateInstance::<_, IExplorerCommand>(&guid, None, CLSCTX_ALL) else {
                continue;
            };
            if let Some(items) = shell_items {
                if let Ok(sel) = cmd.cast::<IObjectWithSelection>() {
                    let _ = sel.SetSelection(items);
                }
            }
            let is_bg = matches!(selection, SelectionKind::Background);
            let state_res = match shell_items {
                Some(items) => cmd
                    .GetState(items, true)
                    .or_else(|_| cmd.GetState(items, false))
                    .or_else(|err| if is_bg { cmd.GetState(None, true) } else { Err(err) }),
                None => cmd.GetState(None, true).or_else(|_| cmd.GetState(None, false)),
            };
            let state = match state_res {
                Ok(value) => value,
                Err(err) if err.code().0 as u32 == 0x8000_4001 => 0,
                Err(_) => continue,
            };
            if (state & ECS_HIDDEN.0 as u32) != 0 {
                continue;
            }
            let flags = cmd.GetFlags().unwrap_or(0);
            if (flags & ECF_ISSEPARATOR_FLAG) != 0 {
                continue;
            }
            let raw_title = match shell_items {
                Some(items) => cmd
                    .GetTitle(items)
                    .or_else(|err| if is_bg { cmd.GetTitle(None) } else { Err(err) }),
                None => cmd.GetTitle(None),
            };
            let title = raw_title.ok().map(|raw| clean_label(&take_pwstr(raw))).unwrap_or_default();
            if title.is_empty() {
                continue;
            }
            let has_sub = (flags & ECF_HASSUBCOMMANDS.0 as u32) != 0;
            let enabled = (state & ECS_DISABLED.0 as u32) == 0;
            let declared_icon = match shell_items {
                Some(items) => cmd
                    .GetIcon(items)
                    .or_else(|err| if is_bg { cmd.GetIcon(None) } else { Err(err) }),
                None => cmd.GetIcon(None),
            }
            .ok()
            .map(|raw| take_pwstr(raw))
            .unwrap_or_default();
            let icon = package_logo_icon(pkg, icon_size, is_dark)
                .or_else(|| resolve_package_icon_spec(pkg, &declared_icon, icon_size))
                .or_else(|| package_binary_icon(pkg, &verb.clsid, icon_size))
                .map(to_wire_icon);
            let slot = store.len() as u32;
            store.push(ModernEntry {
                cmd,
                pkg: pkg.clone(),
                clsid: verb.clsid.clone(),
            });
            let pin_id = format!("pkg:{}:{}", pkg.family, verb.verb_id.to_ascii_lowercase());
            let order_key = classic_order.get(&verb.clsid).copied().unwrap_or(usize::MAX);
            collected.push((
                order_key,
                discovery_idx,
                WireItem {
                    id: MODERN_CMD_BASE + slot,
                    index: if has_sub { MODERN_SUB_TAG + slot } else { 0 },
                    text: title,
                    icon,
                    enabled,
                    submenu: has_sub,
                    separator: false,
                    modern: true,
                    pin_id,
                    blurry_omitted: false,
                },
            ));
            discovery_idx += 1;
        }
    }
    collected.sort_by_key(|(order, disc, _)| (*order, *disc));
    collected.into_iter().map(|(_, _, item)| item).collect()
}

unsafe fn expand_modern_submenu(
    slot: u32,
    shell_items: Option<&IShellItemArray>,
    icon_size: u32,
    is_dark: bool,
    store: &mut Vec<ModernEntry>,
) -> Vec<WireItem> {
    let Some(parent) = store.get(slot as usize) else { return Vec::new() };
    let pkg = parent.pkg.clone();
    let clsid = parent.clsid.clone();
    let Ok(enumerator) = parent.cmd.EnumSubCommands() else { return Vec::new() };
    let mut items = Vec::new();
    let mut fetched = 0u32;
    loop {
        let mut next = [None];
        if enumerator.Next(&mut next, Some(&mut fetched)).is_err() || fetched == 0 {
            break;
        }
        let [Some(sub)] = next else { break };
        if let Some(sel_items) = shell_items {
            if let Ok(sel) = sub.cast::<IObjectWithSelection>() {
                let _ = sel.SetSelection(sel_items);
            }
        }
        let flags = sub.GetFlags().unwrap_or(0);
        if (flags & ECF_ISSEPARATOR_FLAG) != 0 {
            items.push(WireItem {
                id: 0,
                index: 0,
                text: String::new(),
                icon: None,
                enabled: false,
                submenu: false,
                separator: true,
                modern: true,
                pin_id: String::new(),
                blurry_omitted: false,
            });
            continue;
        }
        let state = match shell_items {
            Some(sel_items) => sub.GetState(sel_items, true),
            None => sub.GetState(None, true),
        };
        let Ok(state) = state else { continue };
        if (state & ECS_HIDDEN.0 as u32) != 0 {
            continue;
        }
        let raw_title = match shell_items {
            Some(sel_items) => sub.GetTitle(sel_items),
            None => sub.GetTitle(None),
        };
        let title = raw_title.ok().map(|raw| clean_label(&take_pwstr(raw))).unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let enabled = (state & ECS_DISABLED.0 as u32) == 0;
        let declared_icon = match shell_items {
            Some(sel_items) => sub.GetIcon(sel_items),
            None => sub.GetIcon(None),
        }
        .ok()
        .map(|raw| take_pwstr(raw))
        .unwrap_or_default();
        let icon = resolve_package_icon_spec(&pkg, &declared_icon, icon_size)
            .or_else(|| package_logo_icon(&pkg, icon_size, is_dark))
            .or_else(|| package_binary_icon(&pkg, &clsid, icon_size))
            .map(to_wire_icon);
        let new_slot = store.len() as u32;
        store.push(ModernEntry {
            cmd: sub,
            pkg: pkg.clone(),
            clsid: clsid.clone(),
        });
        items.push(WireItem {
            id: MODERN_CMD_BASE + new_slot,
            index: 0,
            text: title,
            icon,
            enabled,
            submenu: false,
            separator: false,
            modern: true,
            pin_id: String::new(),
            blurry_omitted: false,
        });
        if items.len() >= 64 {
            break;
        }
    }
    clean_separators(items)
}

unsafe fn canonical_verb(menu: &IContextMenu, id: u32) -> String {
    if !(ID_FIRST..=ID_LAST).contains(&id) {
        return String::new();
    }
    let mut buf = [0u16; 128];
    let ok = menu
        .GetCommandString(
            (id - ID_FIRST) as usize,
            GCS_VERBW,
            None,
            PSTR(buf.as_mut_ptr() as *mut u8),
            buf.len() as u32,
        )
        .is_ok();
    if !ok {
        return String::new();
    }
    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len]).trim().to_lowercase()
}

fn parse_icon_spec(raw: &str) -> (String, i32) {
    let trimmed = raw.trim();
    if let Some((left, right)) = trimmed.rsplit_once(',') {
        if let Ok(index) = right.trim().parse::<i32>() {
            return (left.trim().trim_matches('"').to_string(), index);
        }
    }
    (trimmed.trim_matches('"').to_string(), 0)
}

fn parse_command_exe(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let candidate = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        trimmed.split_whitespace().next()?
    };
    (!candidate.is_empty()).then(|| candidate.to_string())
}

fn registry_scopes(request: &MenuRequest) -> Vec<String> {
    let mut scopes = Vec::new();
    if request.paths.is_empty() {
        scopes.push("Directory\\Background".to_string());
    } else {
        let first = &request.paths[0];
        if Path::new(first).is_dir() {
            scopes.push("Directory".to_string());
            scopes.push("Folder".to_string());
        } else {
            let ext = crate::folder::extension(first);
            if !ext.is_empty() {
                let dot = format!(".{ext}");
                if let Some(prog) = reg_string(HKEY_CLASSES_ROOT, &dot, None) {
                    scopes.push(prog);
                }
                scopes.push(dot);
            }
            scopes.push("*".to_string());
        }
        scopes.push("AllFilesystemObjects".to_string());
    }
    scopes
}

fn collect_static_verbs(scopes: &[String]) -> HashSet<String> {
    let mut verbs = HashSet::new();
    for scope in scopes {
        for sub in reg_enum_subkeys(HKEY_CURRENT_USER, &format!("Software\\Classes\\{scope}\\shell")) {
            verbs.insert(sub.to_ascii_lowercase());
        }
        for sub in reg_enum_subkeys(HKEY_CLASSES_ROOT, &format!("{scope}\\shell")) {
            verbs.insert(sub.to_ascii_lowercase());
        }
    }
    verbs
}

fn collect_shellex_handlers(scopes: &[String], modern_clsids: &HashSet<String>) -> Vec<(String, String)> {
    let mut seen = HashSet::new();
    let mut list = Vec::new();
    for scope in scopes {
        let roots = [
            (HKEY_CURRENT_USER, format!("Software\\Classes\\{scope}\\shellex\\ContextMenuHandlers")),
            (HKEY_CLASSES_ROOT, format!("{scope}\\shellex\\ContextMenuHandlers")),
        ];
        for (root, base) in roots {
            for name in reg_enum_subkeys(root, &base) {
                let key = format!("{base}\\{name}");
                let raw = reg_string(root, &key, None).unwrap_or_default();
                let clsid = normalize_clsid(&raw).or_else(|| normalize_clsid(&name));
                let Some(clsid) = clsid else { continue };
                if modern_clsids.contains(&clsid) || is_packaged_clsid(&clsid) {
                    continue;
                }
                if !seen.insert(clsid.clone()) {
                    continue;
                }
                let dll = reg_string(HKEY_CLASSES_ROOT, &format!("CLSID\\{clsid}\\InprocServer32"), None)
                    .map(|raw| expand_env_vars(&raw).trim().trim_matches('"').to_string())
                    .unwrap_or_default();
                list.push((clsid, dll));
            }
        }
    }
    list
}

#[derive(Clone)]
struct ShellexMatch {
    clsid: String,
    ordinal: usize,
    total: usize,
    dll: String,
}

unsafe fn probe_shellex_handlers(
    request: &MenuRequest,
    shell_items: Option<&IShellItemArray>,
    handlers: &[(String, String)],
    flags: u32,
) -> HashMap<String, ShellexMatch> {
    let mut by_label: HashMap<String, ShellexMatch> = HashMap::new();
    let data_obj: Option<IDataObject> = if request.paths.is_empty() {
        None
    } else {
        shell_items.and_then(|items| items.BindToHandler::<_, IDataObject>(None, &BHID_DataObject).ok())
    };
    let folder_pidl = if request.paths.is_empty() {
        parse_pidl(&request.folder)
    } else if !request.folder.is_empty() {
        parse_pidl(&request.folder)
    } else {
        request
            .paths
            .first()
            .and_then(|path| crate::folder::outer(path))
            .and_then(|dir| parse_pidl(&dir))
    };
    if request.paths.is_empty() && folder_pidl.is_none() {
        return by_label;
    }
    if !request.paths.is_empty() && data_obj.is_none() {
        return by_label;
    }
    let scope_key_name = if request.paths.is_empty() {
        w!("Directory\\Background")
    } else if Path::new(&request.paths[0]).is_dir() {
        w!("Directory")
    } else {
        w!("*")
    };
    let mut hkey = HKEY::default();
    let has_key = RegOpenKeyExW(HKEY_CLASSES_ROOT, scope_key_name, Some(0), KEY_READ, &mut hkey).is_ok();

    for (clsid, dll) in handlers {
        let Ok(guid) = CLSIDFromString(&HSTRING::from(clsid)) else { continue };
        let Ok(init) = CoCreateInstance::<_, IShellExtInit>(&guid, None, CLSCTX_INPROC_SERVER) else {
            continue;
        };
        let pidl_arg = folder_pidl.map(|p| p.cast_const());
        let init_ok = init
            .Initialize(pidl_arg, data_obj.as_ref(), has_key.then_some(hkey))
            .is_ok();
        if !init_ok {
            continue;
        }
        let Ok(cm) = init.cast::<IContextMenu>() else { continue };
        let Ok(scratch) = CreatePopupMenu() else { continue };
        if cm.QueryContextMenu(scratch, 0, ID_FIRST, ID_LAST, flags).is_ok() {
            let count = GetMenuItemCount(Some(scratch)).max(0) as u32;
            let mut found_labels = Vec::new();
            for i in 0..count {
                let mut mii: MENUITEMINFOW = zeroed();
                mii.cbSize = size_of::<MENUITEMINFOW>() as u32;
                mii.fMask = MIIM_FTYPE | MIIM_STRING | MIIM_ID;
                if GetMenuItemInfoW(scratch, i, true, &mut mii).is_err() {
                    continue;
                }
                if (mii.fType & MFT_SEPARATOR) == MFT_SEPARATOR || mii.cch == 0 || mii.cch >= 512 {
                    continue;
                }
                let mut buf = vec![0u16; mii.cch as usize + 1];
                let mut str_info: MENUITEMINFOW = zeroed();
                str_info.cbSize = size_of::<MENUITEMINFOW>() as u32;
                str_info.fMask = MIIM_STRING;
                str_info.dwTypeData = PWSTR(buf.as_mut_ptr());
                str_info.cch = buf.len() as u32;
                if GetMenuItemInfoW(scratch, i, true, &mut str_info).is_ok() {
                    let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                    let label = clean_label(&String::from_utf16_lossy(&buf[..len]));
                    if !label.is_empty() {
                        found_labels.push(label.to_lowercase());
                    }
                }
            }
            let total = found_labels.len();
            for (ordinal, label) in found_labels.into_iter().enumerate() {
                by_label.entry(label).or_insert_with(|| ShellexMatch {
                    clsid: clsid.clone(),
                    ordinal,
                    total,
                    dll: dll.clone(),
                });
            }
        }
        let _ = DestroyMenu(scratch);
    }

    if has_key {
        let _ = RegCloseKey(hkey);
    }
    if let Some(pidl) = folder_pidl {
        CoTaskMemFree(Some(pidl as *const _));
    }
    by_label
}

unsafe fn verb_declared_icon(scopes: &[String], verb: &str, icon_size: u32) -> Option<Picture> {
    if verb.is_empty() {
        return None;
    }
    for scope in scopes {
        let hkcu_key = format!("Software\\Classes\\{scope}\\shell\\{verb}");
        let hkcr_key = format!("{scope}\\shell\\{verb}");
        let icon_spec = reg_string(HKEY_CURRENT_USER, &hkcu_key, Some("Icon"))
            .or_else(|| reg_string(HKEY_CLASSES_ROOT, &hkcr_key, Some("Icon")));
        if let Some(spec) = icon_spec {
            let (path, index) = parse_icon_spec(&spec);
            if let Some(pic) = handler_icon(&path, index, icon_size) {
                return Some(pic);
            }
        }
    }
    None
}

unsafe fn verb_command_icon(scopes: &[String], verb: &str, icon_size: u32) -> Option<Picture> {
    if verb.is_empty() {
        return None;
    }
    for scope in scopes {
        let hkcu_cmd = format!("Software\\Classes\\{scope}\\shell\\{verb}\\command");
        let hkcr_cmd = format!("{scope}\\shell\\{verb}\\command");
        let cmd_spec = reg_string(HKEY_CURRENT_USER, &hkcu_cmd, None)
            .or_else(|| reg_string(HKEY_CLASSES_ROOT, &hkcr_cmd, None));
        if let Some(cmd) = cmd_spec {
            if let Some(exe) = parse_command_exe(&cmd) {
                if let Some(pic) = handler_icon(&exe, 0, icon_size) {
                    return Some(pic);
                }
            }
        }
    }
    None
}

unsafe fn shellex_handler_icon(matched: &ShellexMatch, icon_size: u32) -> Option<Picture> {
    if let Some(def_icon) = reg_string(HKEY_CLASSES_ROOT, &format!("CLSID\\{}\\DefaultIcon", matched.clsid), None) {
        let (path, index) = parse_icon_spec(&def_icon);
        if let Some(pic) = handler_icon(&path, index, icon_size) {
            return Some(pic);
        }
    }
    if matched.dll.is_empty() {
        return None;
    }
    let dll_path = Path::new(&matched.dll);
    if is_system_directory(dll_path.parent().unwrap_or(dll_path)) {
        return None;
    }
    handler_icon(&matched.dll, 0, icon_size).or_else(|| sibling_exe_icon(dll_path, icon_size))
}

fn build_sendto_icon_map() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(base) = dirs::config_dir() else { return map };
    let sendto = base.join("Microsoft").join("Windows").join("SendTo");
    let Ok(entries) = std::fs::read_dir(sendto) else { return map };
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let path_str = path.to_string_lossy().into_owned();
        if let Some(display) = shell_display_name(&path_str) {
            map.insert(display.to_lowercase(), path_str);
        }
    }
    map
}

fn to_wire_icon(pic: Picture) -> WireIcon {
    WireIcon {
        w: pic.width,
        h: pic.height,
        data: encode_b64(&pic.rgba),
    }
}

fn clean_separators(raw_items: Vec<WireItem>) -> Vec<WireItem> {
    let mut cleaned: Vec<WireItem> = Vec::new();
    for item in raw_items {
        if item.separator {
            if !cleaned.is_empty() && !cleaned.last().is_some_and(|last| last.separator) {
                cleaned.push(item);
            }
        } else {
            cleaned.push(item);
        }
    }
    while cleaned.last().is_some_and(|last| last.separator) {
        cleaned.pop();
    }
    cleaned
}

unsafe fn is_open_with_submenu(menu: &IContextMenu, sub: HMENU) -> bool {
    let count = GetMenuItemCount(Some(sub));
    for i in 0..count.min(4) {
        let mut mii: MENUITEMINFOW = zeroed();
        mii.cbSize = size_of::<MENUITEMINFOW>() as u32;
        mii.fMask = MIIM_ID;
        if GetMenuItemInfoW(sub, i as u32, true, &mut mii).is_ok() {
            if canonical_verb(menu, mii.wID) == "openas" {
                return true;
            }
        }
    }
    false
}

unsafe fn read_classic_items(
    popup: HMENU,
    menu: &IContextMenu,
    scopes: &[String],
    static_verbs: &HashSet<String>,
    shellex_map: &HashMap<String, ShellexMatch>,
    modern_clsids: &HashSet<String>,
    sendto_map: Option<&HashMap<String, String>>,
    fallback_icon: Option<&Picture>,
    icon_size: u32,
    root: bool,
) -> (Vec<WireItem>, HashMap<String, usize>, HashMap<u32, Picture>) {
    let count = GetMenuItemCount(Some(popup)).max(0) as u32;
    let mut raw_items = Vec::new();
    let mut modern_order: HashMap<String, usize> = HashMap::new();
    let mut sub_icons: HashMap<u32, Picture> = HashMap::new();
    for i in 0..count {
        let mut mii: MENUITEMINFOW = zeroed();
        mii.cbSize = size_of::<MENUITEMINFOW>() as u32;
        mii.fMask = MIIM_ID
            | MIIM_FTYPE
            | MIIM_STATE
            | MIIM_STRING
            | MIIM_SUBMENU
            | MIIM_BITMAP
            | MIIM_CHECKMARKS;
        if GetMenuItemInfoW(popup, i, true, &mut mii).is_err() {
            continue;
        }
        if (mii.fType & MFT_SEPARATOR) == MFT_SEPARATOR {
            raw_items.push(WireItem {
                id: 0,
                index: i,
                text: String::new(),
                icon: None,
                enabled: false,
                submenu: false,
                separator: true,
                modern: false,
                pin_id: String::new(),
                blurry_omitted: false,
            });
            continue;
        }
        let has_sub = !mii.hSubMenu.is_invalid();
        if !root && has_sub {
            continue;
        }
        let mut text = String::new();
        if mii.cch > 0 && mii.cch < 512 {
            let mut buf = vec![0u16; mii.cch as usize + 1];
            let mut str_info: MENUITEMINFOW = zeroed();
            str_info.cbSize = size_of::<MENUITEMINFOW>() as u32;
            str_info.fMask = MIIM_STRING;
            str_info.dwTypeData = PWSTR(buf.as_mut_ptr());
            str_info.cch = buf.len() as u32;
            if GetMenuItemInfoW(popup, i, true, &mut str_info).is_ok() {
                let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
                text = clean_label(&String::from_utf16_lossy(&buf[..len]));
            }
        }
        if text.is_empty() {
            continue;
        }
        let verb = canonical_verb(menu, mii.wID);
        if root {
            if is_hidden_verb(&verb) {
                continue;
            }
            if looks_like_braced_guid(&verb)
                && (modern_clsids.contains(&verb) || is_packaged_clsid(&verb))
            {
                modern_order.entry(verb).or_insert(i as usize);
                continue;
            }
            if has_sub && is_open_with_submenu(menu, mii.hSubMenu) {
                continue;
            }
            if !has_sub && !(ID_FIRST..=ID_LAST).contains(&mii.wID) {
                continue;
            }
        } else if !(ID_FIRST..=ID_LAST).contains(&mii.wID) {
            continue;
        }

        let label_low = text.to_lowercase();
        let matched = if root { shellex_map.get(&label_low) } else { None };
        let pin_id = if !root {
            String::new()
        } else if let Some(entry) = matched {
            if !verb.is_empty() {
                format!("shellex:{}:{verb}", entry.clsid)
            } else if entry.total <= 1 {
                format!("shellex:{}", entry.clsid)
            } else {
                format!("shellex:{}#{}", entry.clsid, entry.ordinal)
            }
        } else if !verb.is_empty() && (static_verbs.contains(&verb) || !looks_like_braced_guid(&verb)) {
            format!("verb:{verb}")
        } else {
            String::new()
        };

        let mut had_small_bmp = false;
        let bmp_val = mii.hbmpItem.0 as isize;
        let unchecked_val = mii.hbmpUnchecked.0 as isize;
        let bmp_icon = if bmp_val > 11 {
            let (pic, small) = bitmap_pixels_min(mii.hbmpItem, icon_size);
            had_small_bmp |= small;
            pic
        } else {
            None
        }
        .or_else(|| {
            if unchecked_val > 11 {
                let (pic, small) = bitmap_pixels_min(mii.hbmpUnchecked, icon_size);
                had_small_bmp |= small;
                pic
            } else {
                None
            }
        });

        let resolved = verb_declared_icon(scopes, &verb, icon_size)
            .or(bmp_icon)
            .or_else(|| verb_command_icon(scopes, &verb, icon_size))
            .or_else(|| matched.and_then(|entry| shellex_handler_icon(entry, icon_size)))
            .or_else(|| {
                sendto_map
                    .and_then(|map| map.get(&label_low))
                    .and_then(|path| picture(path, icon_size, false))
            })
            .or_else(|| (!had_small_bmp).then(|| fallback_icon.cloned()).flatten());
        let blurry_omitted = resolved.is_none() && had_small_bmp;
        if root && has_sub {
            if let Some(pic) = &resolved {
                sub_icons.insert(i, pic.clone());
            }
        }
        let icon = resolved.map(to_wire_icon);
        let enabled = (mii.fState & MFS_DISABLED) != MFS_DISABLED;
        raw_items.push(WireItem {
            id: mii.wID,
            index: i,
            text,
            icon,
            enabled,
            submenu: has_sub,
            separator: false,
            modern: false,
            pin_id,
            blurry_omitted,
        });
    }
    (clean_separators(raw_items), modern_order, sub_icons)
}

fn send_reply(reply: &WireReply) {
    let Ok(mut line) = serde_json::to_string(reply) else { return };
    line.push('\n');
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(line.as_bytes());
    let _ = stdout.flush();
}

unsafe fn invoke_classic_command(
    menu: &IContextMenu,
    hwnd: HWND,
    request: &MenuRequest,
    cmd: u32,
    released: &Arc<AtomicBool>,
) {
    send_reply(&WireReply::Invoked);
    let keeper_persist: IPersist = InstanceKeeper(Arc::clone(released)).into();
    let keeper_unk: IUnknown = keeper_persist.into();
    SHSetInstanceExplorer(&keeper_unk);
    let dir_str = if !request.folder.is_empty() {
        Some(request.folder.clone())
    } else {
        request.paths.first().and_then(|path| crate::folder::outer(path))
    };
    let dir_wide = dir_str.as_deref().map(HSTRING::from);
    let dir_ansi = dir_str.as_deref().and_then(|text| std::ffi::CString::new(text).ok());
    let verb_id = (cmd - ID_FIRST) as usize;
    let mut info: CMINVOKECOMMANDINFOEX = zeroed();
    info.cbSize = size_of::<CMINVOKECOMMANDINFOEX>() as u32;
    info.fMask = CMIC_MASK_UNICODE
        | CMIC_MASK_PTINVOKE
        | if request.extended { CMIC_MASK_SHIFT_DOWN } else { 0 };
    info.hwnd = hwnd;
    info.lpVerb = PCSTR(verb_id as *const u8);
    info.lpVerbW = PCWSTR(verb_id as *const u16);
    if let Some(dir) = &dir_ansi {
        info.lpDirectory = PCSTR(dir.as_ptr() as *const u8);
    }
    if let Some(dir) = &dir_wide {
        info.lpDirectoryW = PCWSTR(dir.as_ptr());
    }
    info.nShow = SW_SHOWNORMAL.0;
    info.ptInvoke = POINT {
        x: request.x,
        y: request.y,
    };
    let _ = menu.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO);
    SHSetInstanceExplorer(None);
    drop(keeper_unk);
    send_reply(&WireReply::Done);
}

unsafe fn invoke_modern_command(
    cmd: &IExplorerCommand,
    shell_items: Option<&IShellItemArray>,
    released: &Arc<AtomicBool>,
) {
    send_reply(&WireReply::Invoked);
    let keeper_persist: IPersist = InstanceKeeper(Arc::clone(released)).into();
    let keeper_unk: IUnknown = keeper_persist.into();
    SHSetInstanceExplorer(&keeper_unk);
    match shell_items {
        Some(items) => {
            let _ = cmd.Invoke(items, None);
        }
        None => {
            let _ = cmd.Invoke(None, None);
        }
    }
    SHSetInstanceExplorer(None);
    drop(keeper_unk);
    send_reply(&WireReply::Done);
}

pub fn run_menu() -> io::Result<()> {
    if is_elevated() {
        return Ok(());
    }
    let _ = unsafe { SetProcessDPIAware() };
    let stdin = io::stdin();
    let mut reader = BufReader::new(stdin.lock());
    let mut first = String::new();
    if reader.read_line(&mut first)? == 0 {
        return Ok(());
    }
    let Ok(request) = serde_json::from_str::<MenuRequest>(first.trim().trim_start_matches('\u{feff}')) else {
        return Ok(());
    };
    if !request.valid() {
        return Ok(());
    }
    let ole_ready = unsafe { OleInitialize(None) }.is_ok();
    let released = Arc::new(AtomicBool::new(false));
    let (invoked, kept_hwnd) = unsafe { execute_session(&request, &mut reader, &released) };
    if invoked {
        let my_pid = unsafe { GetCurrentProcessId() };
        let settle = Instant::now();
        loop {
            finish_messages();
            let done_refs = released.load(Ordering::Acquire);
            let visible = process_has_visible_window(my_pid);
            if done_refs && !visible && settle.elapsed() >= Duration::from_millis(250) {
                break;
            }
            std::thread::sleep(Duration::from_millis(30));
        }
    }
    if let Some(hwnd) = kept_hwnd {
        let _ = unsafe { DestroyWindow(hwnd) };
    }
    finish_messages();
    unsafe {
        CoFreeUnusedLibrariesEx(0, None);
        if ole_ready {
            OleUninitialize();
        }
    }
    Ok(())
}

unsafe fn execute_session(
    request: &MenuRequest,
    reader: &mut impl BufRead,
    released: &Arc<AtomicBool>,
) -> (bool, Option<HWND>) {
    let Some(hwnd) = create_helper_window(request.x, request.y) else {
        send_reply(&WireReply::Closed);
        return (false, None);
    };
    let icon_size = menu_icon_pixels();
    let is_dark = dark().unwrap_or(false);
    let selection = classify_selection(request);
    let shell_items = build_shell_item_array(request);
    let (packages, modern_clsids) = discover_modern_packages();

    let scopes = registry_scopes(request);
    let static_verbs = collect_static_verbs(&scopes);
    let shellex_handlers = collect_shellex_handlers(&scopes, &modern_clsids);

    let classic_menu = bind_context_menu(request, hwnd);
    let popup = CreatePopupMenu().ok();
    let mut flags = CMF_NORMAL | CMF_EXPLORE;
    if request.extended {
        flags |= CMF_EXTENDEDVERBS;
    }

    let mut cm2: Option<IContextMenu2> = None;
    let mut cm3: Option<IContextMenu3> = None;
    let mut classic_items = Vec::new();
    let mut modern_order = HashMap::new();
    let mut classic_sub_icons: HashMap<u32, Picture> = HashMap::new();
    let mut popup_ready = false;

    if let (Some(menu), Some(popup_handle)) = (&classic_menu, popup) {
        if menu.QueryContextMenu(popup_handle, 0, ID_FIRST, ID_LAST, flags).is_ok() {
            popup_ready = true;
            cm2 = menu.cast::<IContextMenu2>().ok();
            cm3 = menu.cast::<IContextMenu3>().ok();
            let shellex_map = probe_shellex_handlers(request, shell_items.as_ref(), &shellex_handlers, flags);
            let (read_items, order, sub_icons) = read_classic_items(
                popup_handle,
                menu,
                &scopes,
                &static_verbs,
                &shellex_map,
                &modern_clsids,
                None,
                None,
                icon_size,
                true,
            );
            classic_items = read_items;
            modern_order = order;
            classic_sub_icons = sub_icons;
        }
    }

    let mut modern_store: Vec<ModernEntry> = Vec::new();
    let modern_items = query_modern_commands(
        &packages,
        &selection,
        shell_items.as_ref(),
        &modern_order,
        icon_size,
        is_dark,
        &mut modern_store,
    );

    let mut all_items = Vec::with_capacity(modern_items.len() + classic_items.len());
    all_items.extend(modern_items);
    all_items.extend(classic_items);
    send_reply(&WireReply::Items { items: all_items });

    let slot = Box::new(HandlerSlot {
        cm2: cm2.clone(),
        cm3: cm3.clone(),
    });
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*slot as *const HandlerSlot as isize);

    let mut sendto_cache: Option<HashMap<String, String>> = None;
    let mut line = String::new();
    let mut invoked = false;
    loop {
        line.clear();
        let Ok(read) = reader.read_line(&mut line) else { break };
        if read == 0 {
            break;
        }
        let Ok(cmd) = serde_json::from_str::<MenuCommand>(line.trim()) else {
            break;
        };
        match cmd.command {
            None => {
                send_reply(&WireReply::Closed);
                break;
            }
            Some(0) => {
                if let (Some(menu), Some(popup_handle)) = (&classic_menu, popup.filter(|_| popup_ready)) {
                    let _ = SetForegroundWindow(hwnd);
                    send_reply(&WireReply::Ready);
                    let chosen = TrackPopupMenuEx(
                        popup_handle,
                        (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
                        request.x,
                        request.y,
                        hwnd,
                        None,
                    );
                    let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                    let picked = chosen.0 as u32;
                    if picked >= ID_FIRST {
                        invoke_classic_command(menu, hwnd, request, picked, released);
                        invoked = true;
                    } else {
                        send_reply(&WireReply::Closed);
                    }
                } else {
                    send_reply(&WireReply::Closed);
                }
                break;
            }
            Some(value) if value >= MODERN_SUB_BASE => {
                let slot_idx = value - MODERN_SUB_BASE;
                let sub_items = expand_modern_submenu(
                    slot_idx,
                    shell_items.as_ref(),
                    icon_size,
                    is_dark,
                    &mut modern_store,
                );
                send_reply(&WireReply::Submenu {
                    index: MODERN_SUB_TAG + slot_idx,
                    items: sub_items,
                });
            }
            Some(value) if value >= SUBMENU_BASE => {
                let index = value - SUBMENU_BASE;
                let sub_items = if let (Some(menu), Some(popup_handle)) =
                    (&classic_menu, popup.filter(|_| popup_ready))
                {
                    let sub = GetSubMenu(popup_handle, index as i32);
                    if !sub.is_invalid() {
                        let wparam = WPARAM(sub.0 as usize);
                        let lparam = LPARAM(index as isize);
                        if let Some(cm3) = &cm3 {
                            let mut res = LRESULT(0);
                            let _ = cm3.HandleMenuMsg2(WM_INITMENUPOPUP, wparam, lparam, Some(&mut res));
                        } else if let Some(cm2) = &cm2 {
                            let _ = cm2.HandleMenuMsg(WM_INITMENUPOPUP, wparam, lparam);
                        }
                        finish_messages();
                        let sendto = sendto_cache.get_or_insert_with(build_sendto_icon_map);
                        read_classic_items(
                            sub,
                            menu,
                            &scopes,
                            &static_verbs,
                            &HashMap::new(),
                            &modern_clsids,
                            Some(sendto),
                            classic_sub_icons.get(&index),
                            icon_size,
                            false,
                        )
                        .0
                    } else {
                        Vec::new()
                    }
                } else {
                    Vec::new()
                };
                send_reply(&WireReply::Submenu {
                    index,
                    items: sub_items,
                });
            }
            Some(id) if (MODERN_CMD_BASE..SUBMENU_BASE).contains(&id) => {
                let idx = (id - MODERN_CMD_BASE) as usize;
                if let Some(entry) = modern_store.get(idx) {
                    invoke_modern_command(&entry.cmd, shell_items.as_ref(), released);
                    invoked = true;
                } else {
                    send_reply(&WireReply::Closed);
                }
                break;
            }
            Some(id) if (ID_FIRST..=ID_LAST).contains(&id) => {
                if let Some(menu) = &classic_menu {
                    invoke_classic_command(menu, hwnd, request, id, released);
                    invoked = true;
                } else {
                    send_reply(&WireReply::Closed);
                }
                break;
            }
            Some(_) => break,
        }
    }

    SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
    drop(slot);
    if let Some(popup_handle) = popup {
        let _ = DestroyMenu(popup_handle);
    }
    drop(modern_store);
    drop(shell_items);
    drop(cm3);
    drop(cm2);
    drop(classic_menu);
    if invoked {
        (true, Some(hwnd))
    } else {
        let _ = DestroyWindow(hwnd);
        (false, None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_request_and_command_reject_unknown_fields() {
        let ok: Result<MenuRequest, _> = serde_json::from_str(
            r#"{"paths":["C:\\a.txt"],"folder":"C:\\","x":10,"y":20,"extended":false}"#,
        );
        assert!(ok.as_ref().is_ok_and(MenuRequest::valid));
        let extra: Result<MenuRequest, _> = serde_json::from_str(
            r#"{"paths":["C:\\a.txt"],"folder":"C:\\","x":10,"y":20,"extended":false,"cmd":"calc"}"#,
        );
        assert!(extra.is_err());
        let bad_cmd: Result<MenuCommand, _> = serde_json::from_str(r#"{"command":1,"extra":true}"#);
        assert!(bad_cmd.is_err());
        let ok_cmd: Result<MenuCommand, _> = serde_json::from_str(r#"{"command":5}"#);
        assert_eq!(ok_cmd.ok().and_then(|c| c.command), Some(5));
        let close_cmd: Result<MenuCommand, _> = serde_json::from_str(r#"{}"#);
        assert_eq!(close_cmd.ok().and_then(|c| c.command), None);
    }

    #[test]
    fn parses_manifest_verbs_and_derives_family_names() {
        let xml = r#"
        <Package>
          <Properties><Logo>Assets\StoreLogo.png</Logo></Properties>
          <Applications>
            <Application Id="App" Executable="app\tool.exe">
              <uap:VisualElements Square44x44Logo="Assets\Logo44.png" Square150x150Logo="Assets\Logo150.png" />
              <Extensions>
                <desktop4:Extension Category="windows.fileExplorerContextMenus">
                  <desktop4:FileExplorerContextMenus>
                    <desktop5:ItemType Type="*">
                      <desktop5:Verb Id="ActionOne" Clsid="11111111-2222-3333-4444-555555555555" />
                    </desktop5:ItemType>
                    <desktop5:ItemType Type="Directory">
                      <desktop5:Verb Clsid="11111111-2222-3333-4444-555555555555" Id="ActionDir" />
                    </desktop5:ItemType>
                  </desktop4:FileExplorerContextMenus>
                </desktop4:Extension>
              </Extensions>
            </Application>
          </Applications>
        </Package>"#;
        let (verbs, logos, exes) = parse_manifest_verbs(xml);
        assert_eq!(verbs.len(), 2);
        assert_eq!(verbs[0].item_type, "*");
        assert_eq!(verbs[0].verb_id, "ActionOne");
        assert_eq!(verbs[0].clsid, "{11111111-2222-3333-4444-555555555555}");
        assert_eq!(verbs[1].item_type, "directory");
        assert_eq!(verbs[1].verb_id, "ActionDir");
        assert_eq!(logos.len(), 3);
        assert_eq!(exes, vec!["app\\tool.exe"]);
        assert_eq!(
            package_family_name("Example.Vendor.Tool_1.2.3.4_x64__abc123def456"),
            "example.vendor.tool_abc123def456"
        );
    }

    #[test]
    fn cleans_labels_filters_verbs_and_roundtrips_base64() {
        assert_eq!(clean_label("&Open\tCtrl+O"), "Open");
        assert_eq!(clean_label("Cut && &Paste"), "Cut & Paste");
        assert!(is_hidden_verb("open"));
        assert!(is_hidden_verb("openas"));
        assert!(is_hidden_verb("copyaspath"));
        assert!(is_hidden_verb("properties"));
        assert!(is_hidden_verb("pintohome"));
        assert!(!is_hidden_verb("sendto"));
        assert!(!is_hidden_verb("archive"));
        let sample: Vec<u8> = (0u8..=255).collect();
        assert_eq!(decode_b64(&encode_b64(&sample)).as_deref(), Some(sample.as_slice()));
    }
}
