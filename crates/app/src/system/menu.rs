use super::windows::finish_messages;
use super::MenuOutcome;
use serde::{Deserialize, Serialize};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::mem::{size_of, zeroed, ManuallyDrop};
use std::os::windows::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use windows::core::{implement, w, Interface, IUnknown, BOOL, GUID, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Com::{CoFreeUnusedLibrariesEx, CoTaskMemFree, IPersist, IPersist_Impl};
use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
use windows::Win32::System::Registry::{RegCloseKey, RegOpenKeyExW, HKEY, HKEY_CLASSES_ROOT, KEY_READ};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_SFUIObject, IContextMenu, IContextMenu2, IContextMenu3, IShellFolder, ILFindLastID,
    SHCreateDefaultContextMenu, SHCreateShellItemArrayFromIDLists, SHGetDesktopFolder,
    SHParseDisplayName, SHSetInstanceExplorer, CMF_EXPLORE, CMF_EXTENDEDVERBS, CMF_NORMAL,
    CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX,
    DEFCONTEXTMENU,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
    DestroyWindow, EnumWindows, GetWindowLongPtrW, GetWindowThreadProcessId, IsWindowVisible,
    PostMessageW, RegisterClassW, SetForegroundWindow, SetWindowLongPtrW, TrackPopupMenuEx,
    GWLP_USERDATA, SW_SHOWNORMAL, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP,
    WM_MEASUREITEM, WM_MENUCHAR, WM_NULL, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
};

const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;
const ID_FIRST: u32 = 1;
const ID_LAST: u32 = 0x7FFF;
const MAX_REQUEST_BYTES: u64 = 1024 * 1024;
const CLOSE_GRACE: Duration = Duration::from_secs(5);
const INVOKE_HANG_LIMIT: Duration = Duration::from_secs(15);

static MENU_BUSY: AtomicBool = AtomicBool::new(false);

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
    if MENU_BUSY.swap(true, Ordering::AcqRel) {
        done(MenuOutcome::Busy);
        return;
    }
    std::thread::spawn(move || {
        let outcome = run_child(&request);
        MENU_BUSY.store(false, Ordering::Release);
        done(outcome);
    });
}

fn run_child(request: &MenuRequest) -> MenuOutcome {
    let Ok(exe) = std::env::current_exe() else {
        return MenuOutcome::Crashed;
    };
    let Ok(mut line) = serde_json::to_string(request) else {
        return MenuOutcome::Closed;
    };
    line.push('\n');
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
        if stdin.write_all(line.as_bytes()).is_err() || stdin.flush().is_err() {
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
    let (tx, rx) = std::sync::mpsc::channel::<String>();
    std::thread::spawn(move || {
        let mut reader = BufReader::new(stdout);
        let mut buf = String::new();
        while reader.read_line(&mut buf).is_ok_and(|n| n > 0) {
            let trimmed = buf.trim().to_string();
            buf.clear();
            if tx.send(trimmed).is_err() {
                break;
            }
        }
    });

    let mut stage = "opening";
    let mut invoked = false;
    let mut closed_at: Option<Instant> = None;
    let mut invoked_at: Option<Instant> = None;
    let mut idle_since: Option<Instant> = None;

    loop {
        while let Ok(msg) = rx.try_recv() {
            match msg.as_str() {
                "ready" => stage = "shown",
                "closed" => {
                    stage = "closed";
                    closed_at = Some(Instant::now());
                }
                "invoked" => {
                    stage = "invoking";
                    invoked = true;
                    invoked_at = Some(Instant::now());
                }
                "done" => {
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

fn send_line(text: &str) {
    let mut stdout = io::stdout().lock();
    let _ = stdout.write_all(text.as_bytes());
    let _ = stdout.write_all(b"\n");
    let _ = stdout.flush();
}

pub fn run_menu() -> io::Result<()> {
    if is_elevated() {
        return Ok(());
    }
    let mut raw = String::new();
    io::stdin().take(MAX_REQUEST_BYTES).read_to_string(&mut raw)?;
    let Ok(request) = serde_json::from_str::<MenuRequest>(raw.trim()) else {
        return Ok(());
    };
    if !request.valid() {
        return Ok(());
    }
    let ole_ready = unsafe { OleInitialize(None) }.is_ok();
    let released = Arc::new(AtomicBool::new(false));
    let (invoked, kept_hwnd) = unsafe { execute_menu(&request, &released) };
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

unsafe fn execute_menu(request: &MenuRequest, released: &Arc<AtomicBool>) -> (bool, Option<HWND>) {
    let Some(hwnd) = create_helper_window(request.x, request.y) else {
        send_line("closed");
        return (false, None);
    };
    let Some(menu) = bind_context_menu(request, hwnd) else {
        let _ = DestroyWindow(hwnd);
        send_line("closed");
        return (false, None);
    };
    let Ok(popup) = CreatePopupMenu() else {
        let _ = DestroyWindow(hwnd);
        send_line("closed");
        return (false, None);
    };
    let mut flags = CMF_NORMAL | CMF_EXPLORE;
    if request.extended {
        flags |= CMF_EXTENDEDVERBS;
    }
    if menu.QueryContextMenu(popup, 0, ID_FIRST, ID_LAST, flags).is_err() {
        let _ = DestroyMenu(popup);
        let _ = DestroyWindow(hwnd);
        send_line("closed");
        return (false, None);
    }
    let slot = Box::new(HandlerSlot {
        cm2: menu.cast::<IContextMenu2>().ok(),
        cm3: menu.cast::<IContextMenu3>().ok(),
    });
    SetWindowLongPtrW(hwnd, GWLP_USERDATA, &*slot as *const HandlerSlot as isize);
    let _ = SetForegroundWindow(hwnd);
    send_line("ready");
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
    let _ = DestroyMenu(popup);
    let cmd = chosen.0 as u32;
    if cmd < ID_FIRST {
        let _ = DestroyWindow(hwnd);
        send_line("closed");
        return (false, None);
    }
    send_line("invoked");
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
    info.fMask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE | if request.extended { CMIC_MASK_SHIFT_DOWN } else { 0 };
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
    info.ptInvoke = POINT { x: request.x, y: request.y };
    let _ = menu.InvokeCommand(&info as *const CMINVOKECOMMANDINFOEX as *const CMINVOKECOMMANDINFO);
    SHSetInstanceExplorer(None);
    drop(keeper_unk);
    drop(menu);
    send_line("done");
    (true, Some(hwnd))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn menu_request_rejects_unknown_fields_and_invalid_inputs() {
        let ok: Result<MenuRequest, _> = serde_json::from_str(
            r#"{"paths":["C:\\a.txt"],"folder":"C:\\","x":10,"y":20,"extended":false}"#,
        );
        assert!(ok.as_ref().is_ok_and(MenuRequest::valid));
        let extra: Result<MenuRequest, _> = serde_json::from_str(
            r#"{"paths":["C:\\a.txt"],"folder":"C:\\","x":10,"y":20,"extended":false,"cmd":"calc"}"#,
        );
        assert!(extra.is_err());
        let empty = MenuRequest {
            paths: Vec::new(),
            folder: String::new(),
            x: 0,
            y: 0,
            extended: false,
        };
        assert!(!empty.valid());
        let virtual_req = MenuRequest {
            paths: Vec::new(),
            folder: ":search:test".to_string(),
            x: 0,
            y: 0,
            extended: false,
        };
        assert!(!virtual_req.valid());
    }

    #[test]
    fn populates_real_file_and_background_menus() {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetMenuItemCount, GetMenuStringW, GetSubMenu, MF_BYPOSITION,
        };
        assert!(!is_elevated());
        let dir = std::env::temp_dir().join(format!("lynko-menu-test-{}", std::process::id()));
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
        let inspect = |req: &MenuRequest| -> Vec<(String, usize)> {
            unsafe {
                let ole = OleInitialize(None).is_ok();
                let hwnd = create_helper_window(0, 0);
                let mut out = Vec::new();
                if let Some(hwnd) = hwnd {
                    if let Some(menu) = bind_context_menu(req, hwnd) {
                        if let Ok(popup) = CreatePopupMenu() {
                            if menu
                                .QueryContextMenu(popup, 0, ID_FIRST, ID_LAST, CMF_NORMAL | CMF_EXPLORE)
                                .is_ok()
                            {
                                let cm2 = menu.cast::<IContextMenu2>().ok();
                                let cm3 = menu.cast::<IContextMenu3>().ok();
                                let count = GetMenuItemCount(Some(popup));
                                for i in 0..count {
                                    let mut buf = [0u16; 256];
                                    let len = GetMenuStringW(popup, i as u32, Some(&mut buf), MF_BYPOSITION);
                                    if len > 0 {
                                        let label = String::from_utf16_lossy(&buf[..len as usize]).replace('&', "");
                                        let sub_menu = GetSubMenu(popup, i);
                                        let mut sub_count = 0usize;
                                        if !sub_menu.is_invalid() {
                                            let wparam = WPARAM(sub_menu.0 as usize);
                                            let lparam = LPARAM(i as isize);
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
                                            sub_count = GetMenuItemCount(Some(sub_menu)).max(0) as usize;
                                        }
                                        out.push((label, sub_count));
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
                out
            }
        };
        let file_items = inspect(&MenuRequest {
            paths: vec![file1_str.clone()],
            folder: dir_str.clone(),
            x: 0,
            y: 0,
            extended: false,
        });
        let multi_items = inspect(&MenuRequest {
            paths: vec![file1_str, file2_str],
            folder: dir_str.clone(),
            x: 0,
            y: 0,
            extended: false,
        });
        let bg_items = inspect(&MenuRequest {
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
        let send_to = file_items.iter().find(|(s, _)| {
            let low = s.to_lowercase();
            low.contains("send to") || low.contains("enviar a")
        });
        let new_sub = bg_items.iter().find(|(s, _)| {
            let low = s.to_lowercase();
            low == "new" || low == "nuevo" || low.starts_with("new") || low.starts_with("nuevo")
        });
        assert!(send_to.is_some_and(|(_, count)| *count > 0), "file: {file_items:?}");
        assert!(new_sub.is_some_and(|(_, count)| *count > 0), "bg: {bg_items:?}");
    }
}
