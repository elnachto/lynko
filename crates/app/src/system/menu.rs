use super::windows::{finish_messages, handler_icon, pixels, reg_string, vscode_path};
use super::{MenuOutcome, Picture, ShellItem, ShellMenuEvent};
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Write};
use std::mem::{size_of, zeroed, ManuallyDrop};
use std::os::windows::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use windows::core::{implement, w, Interface, IUnknown, BOOL, GUID, HSTRING, PCSTR, PCWSTR, PSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{CoFreeUnusedLibrariesEx, CoTaskMemFree, IPersist, IPersist_Impl};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Registry::{
    RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, KEY_READ,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, IContextMenu, IContextMenu2, IContextMenu3, IShellFolder, ILFindLastID,
    SHCreateDefaultContextMenu, SHCreateShellItemArrayFromIDLists, SHGetDesktopFolder,
    SHParseDisplayName, SHSetInstanceExplorer, CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL,
    CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    DEFCONTEXTMENU, GCS_VERBW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, EnumWindows, GetMenuItemCount, GetMenuItemInfoW, GetSubMenu, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsWindowVisible, PostMessageW, RegisterClassW, SetForegroundWindow,
    SetWindowLongPtrW, TrackPopupMenuEx, GWLP_USERDATA, HMENU, MENUITEMINFOW, MFS_DISABLED,
    MFT_SEPARATOR, MIIM_BITMAP, MIIM_CHECKMARKS, MIIM_FTYPE, MIIM_ID, MIIM_STATE, MIIM_STRING,
    MIIM_SUBMENU, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP,
    WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
const ID_FIRST: u32 = 1;
const ID_LAST: u32 = 0x7FFF;
const SUBMENU_BASE: u32 = 0x10000;
const MAX_ROOT_ITEMS: usize = 14;
const INITIAL_TIMEOUT: Duration = Duration::from_millis(2500);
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
    verb: String,
    icon: Option<WireIcon>,
    enabled: bool,
    submenu: bool,
    separator: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "kind")]
enum WireReply {
    Items { items: Vec<WireItem>, has_vscode: bool },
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
            Ok(WireReply::Items { items, has_vscode }) => {
                if !shared.closed.load(Ordering::Acquire) {
                    on_event(ShellMenuEvent::Items {
                        items: from_wire(items),
                        has_vscode,
                    });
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
            on_event(ShellMenuEvent::Items {
                items: Vec::new(),
                has_vscode: false,
            });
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

fn is_vscode_entry(verb: &str, text: &str) -> bool {
    let low = text.to_lowercase();
    verb == "vscode" || low.contains("visual studio code") || low.contains("with code") || low.contains("con code")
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

unsafe fn verb_icon(request: &MenuRequest, verb: &str) -> Option<Picture> {
    if verb.is_empty() {
        return None;
    }
    let mut scopes: Vec<String> = Vec::new();
    if request.paths.is_empty() {
        scopes.push("Directory\\Background".to_string());
    } else {
        let first = &request.paths[0];
        if std::path::Path::new(first).is_dir() {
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
    for scope in scopes {
        let hkcu_key = format!("Software\\Classes\\{scope}\\shell\\{verb}");
        let hkcr_key = format!("{scope}\\shell\\{verb}");
        let icon_spec = reg_string(HKEY_CURRENT_USER, &hkcu_key, Some("Icon"))
            .or_else(|| reg_string(HKEY_CLASSES_ROOT, &hkcr_key, Some("Icon")));
        if let Some(spec) = icon_spec {
            let (path, index) = parse_icon_spec(&spec);
            if let Some(pic) = handler_icon(&path, index, 32) {
                return Some(pic);
            }
        }
        let hkcu_cmd = format!("{hkcu_key}\\command");
        let hkcr_cmd = format!("{hkcr_key}\\command");
        let cmd_spec = reg_string(HKEY_CURRENT_USER, &hkcu_cmd, None)
            .or_else(|| reg_string(HKEY_CLASSES_ROOT, &hkcr_cmd, None));
        if let Some(cmd) = cmd_spec {
            if let Some(exe) = parse_command_exe(&cmd) {
                if let Some(pic) = handler_icon(&exe, 0, 32) {
                    return Some(pic);
                }
            }
        }
    }
    None
}

fn to_wire_icon(pic: Picture) -> WireIcon {
    WireIcon {
        w: pic.width,
        h: pic.height,
        data: encode_b64(&pic.rgba),
    }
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

unsafe fn read_menu_items(
    popup: HMENU,
    menu: &IContextMenu,
    request: &MenuRequest,
    root: bool,
) -> (Vec<WireItem>, bool) {
    let count = GetMenuItemCount(Some(popup)).max(0) as u32;
    let mut raw_items = Vec::new();
    let mut has_vscode = false;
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
                verb: String::new(),
                icon: None,
                enabled: false,
                submenu: false,
                separator: true,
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
        if is_vscode_entry(&verb, &text) {
            has_vscode = true;
        }
        if root {
            if is_hidden_verb(&verb) {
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
        let bmp_val = mii.hbmpItem.0 as isize;
        let unchecked_val = mii.hbmpUnchecked.0 as isize;
        let icon = if bmp_val > 11 {
            pixels(mii.hbmpItem)
        } else {
            None
        }
        .or_else(|| (unchecked_val > 11).then(|| pixels(mii.hbmpUnchecked)).flatten())
        .or_else(|| verb_icon(request, &verb))
        .or_else(|| {
            is_vscode_entry(&verb, &text)
                .then(vscode_path)
                .flatten()
                .and_then(|exe| handler_icon(&exe, 0, 32))
        })
        .map(to_wire_icon);
        let enabled = (mii.fState & MFS_DISABLED) != MFS_DISABLED;
        raw_items.push(WireItem {
            id: mii.wID,
            index: i,
            text,
            verb,
            icon,
            enabled,
            submenu: has_sub,
            separator: false,
        });
    }
    let mut cleaned: Vec<WireItem> = Vec::new();
    let mut real_count = 0usize;
    for item in raw_items {
        if item.separator {
            if !cleaned.is_empty() && !cleaned.last().is_some_and(|last| last.separator) {
                cleaned.push(item);
            }
        } else {
            if root && real_count >= MAX_ROOT_ITEMS {
                break;
            }
            real_count += 1;
            cleaned.push(item);
        }
    }
    while cleaned.last().is_some_and(|last| last.separator) {
        cleaned.pop();
    }
    (cleaned, has_vscode)
}

fn send_reply(reply: &WireReply) {
    let Ok(mut line) = serde_json::to_string(reply) else { return };
    line.push('\n');
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(line.as_bytes());
    let _ = stdout.flush();
}

unsafe fn invoke_command(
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

pub fn run_menu() -> io::Result<()> {
    if is_elevated() {
        return Ok(());
    }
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
            if done_refs && !visible && settle.elapsed() >= Duration::from_millis(200) {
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
    let Some(menu) = bind_context_menu(request, hwnd) else {
        let _ = DestroyWindow(hwnd);
        send_reply(&WireReply::Closed);
        return (false, None);
    };
    let Ok(popup) = CreatePopupMenu() else {
        let _ = DestroyWindow(hwnd);
        send_reply(&WireReply::Closed);
        return (false, None);
    };
    let mut flags = CMF_NORMAL | CMF_EXPLORE;
    if request.extended {
        flags |= CMF_EXTENDEDVERBS;
    }
    if menu.QueryContextMenu(popup, 0, ID_FIRST, ID_LAST, flags).is_err() {
        let _ = DestroyMenu(popup);
        let _ = DestroyWindow(hwnd);
        send_reply(&WireReply::Closed);
        return (false, None);
    }
    let cm2 = menu.cast::<IContextMenu2>().ok();
    let cm3 = menu.cast::<IContextMenu3>().ok();
    let (items, has_vscode) = read_menu_items(popup, &menu, request, true);
    send_reply(&WireReply::Items { items, has_vscode });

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
                let slot = Box::new(HandlerSlot {
                    cm2: cm2.clone(),
                    cm3: cm3.clone(),
                });
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*slot as *const HandlerSlot as isize);
                let _ = SetForegroundWindow(hwnd);
                send_reply(&WireReply::Ready);
                let chosen = TrackPopupMenuEx(
                    popup,
                    (TPM_RETURNCMD | TPM_RIGHTBUTTON).0,
                    request.x,
                    request.y,
                    hwnd,
                    None,
                );
                let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                drop(slot);
                let picked = chosen.0 as u32;
                if picked >= ID_FIRST {
                    invoke_command(&menu, hwnd, request, picked, released);
                    invoked = true;
                } else {
                    send_reply(&WireReply::Closed);
                }
                break;
            }
            Some(value) if value >= SUBMENU_BASE => {
                let index = value - SUBMENU_BASE;
                let sub = GetSubMenu(popup, index as i32);
                let sub_items = if !sub.is_invalid() {
                    let wparam = WPARAM(sub.0 as usize);
                    let lparam = LPARAM(index as isize);
                    if let Some(cm3) = &cm3 {
                        let mut res = LRESULT(0);
                        let _ = cm3.HandleMenuMsg2(WM_INITMENUPOPUP, wparam, lparam, Some(&mut res));
                    } else if let Some(cm2) = &cm2 {
                        let _ = cm2.HandleMenuMsg(WM_INITMENUPOPUP, wparam, lparam);
                    }
                    read_menu_items(sub, &menu, request, false).0
                } else {
                    Vec::new()
                };
                send_reply(&WireReply::Submenu {
                    index,
                    items: sub_items,
                });
            }
            Some(id) if (ID_FIRST..=ID_LAST).contains(&id) => {
                invoke_command(&menu, hwnd, request, id, released);
                invoked = true;
                break;
            }
            Some(_) => break,
        }
    }
    let _ = DestroyMenu(popup);
    drop(cm3);
    drop(cm2);
    drop(menu);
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
    fn cleans_labels_filters_verbs_and_roundtrips_base64() {
        assert_eq!(clean_label("&Open\tCtrl+O"), "Open");
        assert_eq!(clean_label("Cut && &Paste"), "Cut & Paste");
        assert!(is_hidden_verb("open"));
        assert!(is_hidden_verb("openas"));
        assert!(is_hidden_verb("copyaspath"));
        assert!(is_hidden_verb("properties"));
        assert!(is_hidden_verb("pintohome"));
        assert!(!is_hidden_verb("sendto"));
        assert!(!is_hidden_verb("7-zip"));
        assert!(!is_hidden_verb("wiztree"));
        let sample: Vec<u8> = (0u8..=255).collect();
        assert_eq!(decode_b64(&encode_b64(&sample)).as_deref(), Some(sample.as_slice()));
    }

    #[test]
    fn filters_duplicates_and_expands_real_submenus() {
        assert!(!is_elevated());
        let dir = std::env::temp_dir().join(format!("lynko-menu-inline-{}", std::process::id()));
        let sub = dir.join("other");
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::create_dir_all(&sub);
        let file1 = dir.join("sample.txt");
        let file2 = sub.join("second.txt");
        let _ = std::fs::write(&file1, b"hello");
        let _ = std::fs::write(&file2, b"world");
        let dir_str = dir.to_string_lossy().into_owned();
        let file1_str = file1.to_string_lossy().into_owned();
        let file2_str = file2.to_string_lossy().into_owned();
        let query = |req: &MenuRequest| -> (Vec<WireItem>, Vec<(String, usize)>) {
            unsafe {
                let ole = OleInitialize(None).is_ok();
                let hwnd = create_helper_window(0, 0);
                let mut items = Vec::new();
                let mut subs = Vec::new();
                if let Some(hwnd) = hwnd {
                    if let Some(menu) = bind_context_menu(req, hwnd) {
                        if let Ok(popup) = CreatePopupMenu() {
                            if menu
                                .QueryContextMenu(popup, 0, ID_FIRST, ID_LAST, CMF_NORMAL | CMF_EXPLORE)
                                .is_ok()
                            {
                                let cm2 = menu.cast::<IContextMenu2>().ok();
                                let cm3 = menu.cast::<IContextMenu3>().ok();
                                items = read_menu_items(popup, &menu, req, true).0;
                                for item in &items {
                                    if item.submenu {
                                        let sub_h = GetSubMenu(popup, item.index as i32);
                                        if !sub_h.is_invalid() {
                                            let wparam = WPARAM(sub_h.0 as usize);
                                            let lparam = LPARAM(item.index as isize);
                                            if let Some(cm3) = &cm3 {
                                                let mut res = LRESULT(0);
                                                let _ = cm3.HandleMenuMsg2(
                                                    WM_INITMENUPOPUP,
                                                    wparam,
                                                    lparam,
                                                    Some(&mut res),
                                                );
                                            } else if let Some(cm2) = &cm2 {
                                                let _ = cm2.HandleMenuMsg(WM_INITMENUPOPUP, wparam, lparam);
                                            }
                                            let children = read_menu_items(sub_h, &menu, req, false).0;
                                            subs.push((item.text.clone(), children.len()));
                                        }
                                    }
                                }
                            }
                            let _ = DestroyMenu(popup);
                        }
                    }
                    let _ = DestroyWindow(hwnd);
                }
                if ole {
                    OleUninitialize();
                }
                (items, subs)
            }
        };
        let (file_items, file_subs) = query(&MenuRequest {
            paths: vec![file1_str.clone()],
            folder: dir_str.clone(),
            x: 0,
            y: 0,
            extended: false,
        });
        let (multi_items, _) = query(&MenuRequest {
            paths: vec![file1_str, file2_str],
            folder: dir_str.clone(),
            x: 0,
            y: 0,
            extended: false,
        });
        let (bg_items, bg_subs) = query(&MenuRequest {
            paths: Vec::new(),
            folder: dir_str,
            x: 0,
            y: 0,
            extended: false,
        });
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!file_items.is_empty());
        assert!(!multi_items.is_empty());
        assert!(!bg_items.is_empty());
        assert!(file_items.iter().all(|item| !is_hidden_verb(&item.verb)));
        assert!(bg_items.iter().all(|item| !is_hidden_verb(&item.verb)));
        assert!(file_subs.iter().any(|(_, n)| *n > 0), "file_subs: {file_subs:?}");
        assert!(bg_subs.iter().any(|(_, n)| *n > 0), "bg_subs: {bg_subs:?}");
    }
}
