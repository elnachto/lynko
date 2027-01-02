use super::pipe::{self, run_elevated_process};
use crate::setup::{valid_user, Failure};
use std::io::{Error, Result};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicIsize, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant};
use windows::core::{w, Interface, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SERVICE_DOES_NOT_EXIST, HANDLE, HLOCAL, NO_ERROR};
use windows::Win32::Security::Authorization::ConvertSidToStringSidW;
use windows::Win32::Security::{GetTokenInformation, TokenUser, TOKEN_QUERY, TOKEN_USER};
use windows::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteKeyValueW, RegDeleteKeyW, RegDeleteTreeW, RegGetValueW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
    HKEY_LOCAL_MACHINE, KEY_SET_VALUE, REG_DWORD, REG_OPTION_NON_VOLATILE, REG_SZ,
    REG_VALUE_TYPE, RRF_NOEXPAND, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
};
use windows::Win32::System::Services::{
    ChangeServiceConfig2W, ChangeServiceConfigW, CloseServiceHandle, ControlService, CreateServiceW, DeleteService,
    OpenSCManagerW, OpenServiceW, QueryServiceStatusEx, RegisterServiceCtrlHandlerExW, SetServiceStatus,
    StartServiceCtrlDispatcherW, StartServiceW, SC_HANDLE, SC_MANAGER_CONNECT, SC_MANAGER_CREATE_SERVICE,
    SC_STATUS_PROCESS_INFO, SERVICE_ACCEPT_SHUTDOWN, SERVICE_ACCEPT_STOP, SERVICE_ALL_ACCESS, SERVICE_AUTO_START,
    SERVICE_CONFIG_DESCRIPTION, SERVICE_CONTROL_SHUTDOWN, SERVICE_CONTROL_STOP, SERVICE_DESCRIPTIONW,
    SERVICE_ERROR_NORMAL, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_START_PENDING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_HANDLE, SERVICE_STATUS_PROCESS, SERVICE_STOPPED,
    SERVICE_STOP_PENDING, SERVICE_TABLE_ENTRYW, SERVICE_WIN32_OWN_PROCESS,
};
use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
use windows::Win32::UI::Shell::{
    IShellLinkW, SHChangeNotify, SHGetKnownFolderPath, ShellLink, FOLDERID_CommonPrograms, FOLDERID_Desktop,
    FOLDERID_ProgramFiles, KF_FLAG_DEFAULT, SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
};

const SERVICE: &str = "LynkoReader";
const PROGRAM: &str = "Lynko.exe";
const UNINSTALL: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Lynko";
const APP_PATH: &str = "SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\App Paths\\Lynko.exe";
const OWN: &str = "Software\\Lynko\\Before";
const VERB: &str = "lynko";
const PLACES: [&str; 2] = ["Software\\Classes\\Directory\\shell", "Software\\Classes\\Drive\\shell"];
const NEW_WINDOW: &str = "Software\\Classes\\CLSID\\{52205fd8-5dfb-447d-801a-d0b52f2e83e1}\\shell\\opennewwindow";

const ADVANCED: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\Advanced";
const LET_GO: &str = "DisabledHotkeys";
const AT_START: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Run";
const KEY: char = 'E';

fn known(id: &windows::core::GUID) -> Option<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let found = raw.to_string().ok();
        CoTaskMemFree(Some(raw.0 as *const _));
        found.filter(|path| !path.is_empty()).map(PathBuf::from)
    }
}

fn home() -> Option<PathBuf> {
    known(&FOLDERID_ProgramFiles).map(|folder| folder.join("Lynko"))
}

pub fn installed() -> Option<PathBuf> {
    home().map(|home| home.join(PROGRAM)).filter(|program| program.is_file())
}

pub fn reader_data() -> Option<PathBuf> {
    let mut buffer = [0u16; 260];
    let length = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    let system = String::from_utf16(buffer.get(..length).filter(|found| !found.is_empty())?).ok()?;
    Some(PathBuf::from(system).join("config\\systemprofile\\AppData\\Local\\Lynko"))
}

pub fn user_id() -> Option<String> {
    unsafe {
        let mut token = HANDLE::default();
        OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).ok()?;
        let mut size = 0;
        let _ = GetTokenInformation(token, TokenUser, None, 0, &mut size);
        let mut room = vec![0u64; (size as usize).div_ceil(8).max(1)];
        let read = GetTokenInformation(token, TokenUser, Some(room.as_mut_ptr().cast()), size, &mut size);
        let _ = CloseHandle(token);
        read.ok()?;
        let user = &*room.as_ptr().cast::<TOKEN_USER>();
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text).ok()?;
        let found = text.to_string().ok();
        let _ = LocalFree(Some(HLOCAL(text.0.cast())));
        found.filter(|sid| valid_user(sid))
    }
}

pub fn run_elevated(words: &str, owner: isize) -> std::result::Result<(), u32> {
    match run_elevated_process(words, owner) {
        Ok(0) => Ok(()),
        Ok(code) => Err(code.max(1)),
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => Err(0),
        Err(_) => Err(1),
    }
}

struct Kept {
    kind: u32,
    data: Vec<u8>,
}

impl Kept {
    fn text(&self) -> String {
        let units: Vec<u16> = self.data.chunks_exact(2).map(|two| u16::from_le_bytes([two[0], two[1]])).collect();
        String::from_utf16_lossy(&units).trim_end_matches('\0').to_string()
    }
}

fn read(root: HKEY, place: &str, name: Option<&str>) -> Option<Kept> {
    let place = HSTRING::from(place);
    let name = name.map(HSTRING::from);
    let name = name.as_ref().map_or(PCWSTR::null(), |name| PCWSTR(name.as_ptr()));
    let mut kind = REG_VALUE_TYPE::default();
    let mut data = vec![0u8; 1 << 16];
    let mut length = data.len() as u32;
    let state = unsafe {
        RegGetValueW(
            root,
            &place,
            name,
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            Some(&mut kind),
            Some(data.as_mut_ptr().cast()),
            Some(&mut length),
        )
    };
    data.truncate(length as usize);
    (state.is_ok() && length > 2).then_some(Kept { kind: kind.0, data })
}

fn read_text(place: &str) -> Option<String> {
    read(HKEY_CURRENT_USER, place, None).map(|kept| kept.text())
}

fn write(root: HKEY, place: &str, name: Option<&str>, value: &str) -> Result<()> {
    let data: Vec<u8> = value.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
    write_raw(root, place, name, REG_SZ.0, &data)
}

fn write_number(root: HKEY, place: &str, name: &str, value: u32) -> Result<()> {
    write_raw(root, place, Some(name), REG_DWORD.0, &value.to_le_bytes())
}

fn write_raw(root: HKEY, place: &str, name: Option<&str>, kind: u32, data: &[u8]) -> Result<()> {
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(
            root,
            &HSTRING::from(place),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .ok()
        .map_err(Error::from)?;
        let name = name.map(HSTRING::from);
        let name = name.as_ref().map_or(PCWSTR::null(), |name| PCWSTR(name.as_ptr()));
        let written = RegSetValueExW(key, name, None, REG_VALUE_TYPE(kind), Some(data));
        let _ = RegCloseKey(key);
        written.ok().map_err(Error::from)
    }
}

fn erase_value(root: HKEY, place: &str, name: Option<&str>) {
    let name = name.map(HSTRING::from);
    let name = name.as_ref().map_or(PCWSTR::null(), |name| PCWSTR(name.as_ptr()));
    unsafe {
        let _ = RegDeleteKeyValueW(root, &HSTRING::from(place), name);
    }
}

fn erase_tree(root: HKEY, place: &str) {
    unsafe {
        let _ = RegDeleteTreeW(root, &HSTRING::from(place));
        let _ = RegDeleteKeyW(root, &HSTRING::from(place));
    }
}

fn ours(command: &str) -> bool {
    command.to_lowercase().contains("\\lynko\\lynko.exe\"")
}

pub fn has_folders() -> bool {
    read_text(PLACES[0]).is_some_and(|verb| verb == VERB)
}

fn remember(name: &str, value: Option<Kept>) {
    match value {
        Some(value) => {
            let _ = write_raw(HKEY_CURRENT_USER, OWN, Some(name), value.kind, &value.data);
        }
        None => erase_value(HKEY_CURRENT_USER, OWN, Some(name)),
    }
}

fn take_key(program: &str) -> Result<()> {
    let user = HKEY_CURRENT_USER;
    let before = read(user, ADVANCED, Some(LET_GO));
    let (kind, letters) = before.map_or((REG_SZ.0, String::new()), |kept| (kept.kind, kept.text()));
    if !letters.to_uppercase().contains(KEY) {
        let data: Vec<u8> = letters.encode_utf16().chain([KEY as u16, 0]).flat_map(u16::to_le_bytes).collect();
        write_raw(user, ADVANCED, Some(LET_GO), kind, &data)?;
        write(user, OWN, Some(LET_GO), "1")?;
    }
    write(user, AT_START, Some("Lynko"), &format!("\"{program}\" --keys"))
}

fn release_key() {
    let user = HKEY_CURRENT_USER;
    erase_value(user, AT_START, Some("Lynko"));
    if read(user, OWN, Some(LET_GO)).is_none() {
        return;
    }
    let Some(now) = read(user, ADVANCED, Some(LET_GO)) else { return };
    let letters = now.text();
    let left = letters.strip_suffix(KEY).map_or_else(|| letters.replacen(KEY, "", 1), str::to_string);
    if left.is_empty() {
        erase_value(user, ADVANCED, Some(LET_GO));
    } else {
        let data: Vec<u8> = left.encode_utf16().chain([0]).flat_map(u16::to_le_bytes).collect();
        let _ = write_raw(user, ADVANCED, Some(LET_GO), now.kind, &data);
    }
}

pub fn take_folders() -> bool {
    let Some(program) = installed() else { return false };
    let program = program.to_string_lossy().into_owned();
    let user = HKEY_CURRENT_USER;
    let set = || -> Result<()> {
        for place in PLACES {
            let before = read(user, place, None);
            if before.as_ref().map(Kept::text).as_deref() != Some(VERB) {
                remember(place, before);
            }
            write(user, &format!("{place}\\{VERB}"), None, "Lynko")?;
            write(user, &format!("{place}\\{VERB}"), Some("Icon"), &program)?;
            write(user, &format!("{place}\\{VERB}\\command"), None, &format!("\"{program}\" \"%1\""))?;
            write(user, place, None, VERB)?;
        }
        let command = format!("{NEW_WINDOW}\\command");
        let before = read(user, &command, None);
        if !before.as_ref().is_some_and(|before| ours(&before.text())) {
            remember(NEW_WINDOW, before);
        }
        write(user, &command, None, &format!("\"{program}\""))?;
        write(user, &command, Some("DelegateExecute"), "")?;
        take_key(&program)
    };
    let done = set().is_ok();
    if done {
        super::start_keys(true);
    } else {
        release_folders();
    }
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    done
}

pub fn release_folders() {
    let user = HKEY_CURRENT_USER;
    for place in PLACES {
        if read_text(place).as_deref() == Some(VERB) {
            match read(user, OWN, Some(place)) {
                Some(before) => {
                    let _ = write_raw(user, place, None, before.kind, &before.data);
                }
                None => erase_value(user, place, None),
            }
        }
        erase_tree(user, &format!("{place}\\{VERB}"));
    }
    let command = format!("{NEW_WINDOW}\\command");
    if read_text(&command).as_deref().is_some_and(ours) {
        match read(user, OWN, Some(NEW_WINDOW)) {
            Some(before) => {
                let _ = write_raw(user, &command, None, before.kind, &before.data);
            }
            None => erase_tree(user, NEW_WINDOW),
        }
    }
    release_key();
    erase_tree(user, OWN);
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

fn put_link(place: &Path, program: &Path) -> Result<()> {
    let started = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let made = unsafe {
        (|| -> windows::core::Result<()> {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(program.as_os_str()))?;
            link.SetIconLocation(&HSTRING::from(program.as_os_str()), 0)?;
            let file: IPersistFile = link.cast()?;
            file.Save(&HSTRING::from(place.as_os_str()), true)
        })()
    };
    if started.is_ok() {
        unsafe { CoUninitialize() };
    }
    made.map_err(Error::from)
}

fn desktop_link() -> Option<PathBuf> {
    known(&FOLDERID_Desktop).map(|desktop| desktop.join("Lynko.lnk"))
}

pub fn put_on_desktop() {
    if let (Some(link), Some(program)) = (desktop_link(), installed()) {
        let _ = put_link(&link, &program);
    }
}

pub fn take_off_desktop() {
    let Some(link) = desktop_link().filter(|link| link.is_file()) else { return };
    let target = super::shortcut_target(&link.to_string_lossy()).map(|target| target.path.to_lowercase());
    if target.is_some_and(|target| target.ends_with("\\lynko\\lynko.exe")) {
        let _ = std::fs::remove_file(link);
    }
}

fn stamp() -> u128 {
    std::time::UNIX_EPOCH.elapsed().map_or(0, |time| time.as_nanos())
}

fn set_aside(home: &Path) -> Result<Option<PathBuf>> {
    let program = home.join(PROGRAM);
    if !program.exists() {
        return Ok(None);
    }
    let old = home.join(format!("old-{}.exe", stamp()));
    std::fs::rename(&program, &old)?;
    Ok(Some(old))
}

fn replace(own: &Path, home: &Path) -> Result<()> {
    let program = home.join(PROGRAM);
    let fresh = home.join(format!("old-{}-new.exe", stamp()));
    std::io::copy(&mut std::fs::File::open(own)?, &mut std::fs::File::create_new(&fresh)?)?;
    let old = set_aside(home)?;
    if let Err(error) = std::fs::rename(&fresh, &program) {
        if let Some(old) = old {
            let _ = std::fs::rename(old, &program);
        }
        return Err(error);
    }
    Ok(())
}

fn wake_reader() {
    if let Ok(Some(service)) = manager(SC_MANAGER_CONNECT).and_then(|manager| open_service(&manager)) {
        unsafe {
            let _ = StartServiceW(service.0, None);
        }
    }
}

fn sweep(home: &Path) {
    for entry in std::fs::read_dir(home).into_iter().flatten().flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with("old-") && name.ends_with(".exe") && std::fs::remove_file(entry.path()).is_err() {
            unsafe {
                let _ = MoveFileExW(&HSTRING::from(entry.path().as_os_str()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
            }
        }
    }
}

struct Handle(SC_HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

fn manager(access: u32) -> Result<Handle> {
    Ok(Handle(unsafe { OpenSCManagerW(None, None, access) }.map_err(Error::from)?))
}

fn status(service: &Handle) -> Result<SERVICE_STATUS_PROCESS> {
    let mut found = SERVICE_STATUS_PROCESS::default();
    let mut needed = 0;
    let room = unsafe {
        std::slice::from_raw_parts_mut((&raw mut found).cast::<u8>(), std::mem::size_of::<SERVICE_STATUS_PROCESS>())
    };
    unsafe { QueryServiceStatusEx(service.0, SC_STATUS_PROCESS_INFO, Some(room), &mut needed) }.map_err(Error::from)?;
    Ok(found)
}

fn wait_until(service: &Handle, state: SERVICE_STATUS_CURRENT_STATE, patience: Duration) -> bool {
    let started = Instant::now();
    loop {
        if status(service).is_ok_and(|status| status.dwCurrentState == state) {
            return true;
        }
        if started.elapsed() > patience {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn halt(service: &Handle) {
    let mut last = SERVICE_STATUS::default();
    unsafe {
        let _ = ControlService(service.0, SERVICE_CONTROL_STOP, &mut last);
    }
    wait_until(service, SERVICE_STOPPED, Duration::from_secs(20));
}

pub fn reader_process() -> Option<u32> {
    let manager = manager(SC_MANAGER_CONNECT).ok()?;
    let service = Handle(unsafe { OpenServiceW(manager.0, &HSTRING::from(SERVICE), SERVICE_QUERY_STATUS) }.ok()?);
    let status = status(&service).ok()?;
    (status.dwCurrentState == SERVICE_RUNNING && status.dwProcessId != 0).then_some(status.dwProcessId)
}

fn open_service(manager: &Handle) -> Result<Option<Handle>> {
    match unsafe { OpenServiceW(manager.0, &HSTRING::from(SERVICE), SERVICE_ALL_ACCESS) } {
        Ok(service) => Ok(Some(Handle(service))),
        Err(error) if error.code() == ERROR_SERVICE_DOES_NOT_EXIST.to_hresult() => Ok(None),
        Err(error) => Err(error.into()),
    }
}

fn start_reader(program: &Path, user: &str) -> Result<()> {
    let manager = manager(SC_MANAGER_CONNECT | SC_MANAGER_CREATE_SERVICE)?;
    let command = HSTRING::from(format!("\"{}\" --service {user}", program.to_string_lossy()));
    let title = w!("Lynko drive reader");
    let service = match open_service(&manager)? {
        Some(service) => {
            unsafe {
                ChangeServiceConfigW(
                    service.0,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    &command,
                    None,
                    None,
                    None,
                    None,
                    None,
                    title,
                )
            }
            .map_err(Error::from)?;
            service
        }
        None => Handle(
            unsafe {
                CreateServiceW(
                    manager.0,
                    &HSTRING::from(SERVICE),
                    title,
                    SERVICE_ALL_ACCESS,
                    SERVICE_WIN32_OWN_PROCESS,
                    SERVICE_AUTO_START,
                    SERVICE_ERROR_NORMAL,
                    &command,
                    None,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .map_err(Error::from)?,
        ),
    };
    let mut about = HSTRING::from("Reads file names and sizes so Lynko can search and remember what was deleted.")
        .encode_wide_with_end();
    let description = SERVICE_DESCRIPTIONW {
        lpDescription: PWSTR(about.as_mut_ptr()),
    };
    unsafe {
        let _ = ChangeServiceConfig2W(service.0, SERVICE_CONFIG_DESCRIPTION, Some((&raw const description).cast()));
        StartServiceW(service.0, None).map_err(Error::from)?;
    }
    if wait_until(&service, SERVICE_RUNNING, Duration::from_secs(20)) {
        Ok(())
    } else {
        Err(std::io::ErrorKind::TimedOut.into())
    }
}

trait WideEnd {
    fn encode_wide_with_end(&self) -> Vec<u16>;
}

impl WideEnd for HSTRING {
    fn encode_wide_with_end(&self) -> Vec<u16> {
        self.iter().copied().chain([0]).collect()
    }
}

fn bring_memory(from: &Path) {
    let Some(data) = reader_data() else { return };
    if std::fs::create_dir_all(&data).is_err() {
        return;
    }
    for letter in 'A'..='Z' {
        let name = format!("{letter}.deleted");
        let (old, new) = (from.join(&name), data.join(&name));
        if new.exists() || !std::fs::symlink_metadata(&old).is_ok_and(|found| found.is_file()) {
            continue;
        }
        let _ = std::fs::copy(old, new);
    }
}

fn start_menu_link() -> Option<PathBuf> {
    known(&FOLDERID_CommonPrograms).map(|programs| programs.join("Lynko.lnk"))
}

fn register(program: &Path) -> Result<()> {
    let machine = HKEY_LOCAL_MACHINE;
    let text = program.to_string_lossy().into_owned();
    let home = program.parent().unwrap_or(program).to_string_lossy().into_owned();
    for (name, value) in [
        ("DisplayName", "Lynko".to_string()),
        ("DisplayVersion", env!("CARGO_PKG_VERSION").to_string()),
        ("Publisher", "Lynko".to_string()),
        ("DisplayIcon", text.clone()),
        ("InstallLocation", home.clone()),
        ("UninstallString", format!("\"{text}\" --uninstall")),
    ] {
        write(machine, UNINSTALL, Some(name), &value)?;
    }
    write_number(machine, UNINSTALL, "NoModify", 1)?;
    write_number(machine, UNINSTALL, "NoRepair", 1)?;
    let kilobytes = std::fs::metadata(program).map_or(0, |data| data.len() / 1024);
    write_number(machine, UNINSTALL, "EstimatedSize", kilobytes as u32)?;
    write(machine, APP_PATH, None, &text)?;
    write(machine, APP_PATH, Some("Path"), &home)?;
    match start_menu_link() {
        Some(link) => put_link(&link, program),
        None => Ok(()),
    }
}

pub fn install_machine(user: &str, data: &str) -> u32 {
    if !valid_user(user) {
        return Failure::Input as u32;
    }
    let (Some(home), Ok(own)) = (home(), std::env::current_exe()) else {
        return Failure::Files as u32;
    };
    let program = home.join(PROGRAM);
    let copied = || -> Result<()> {
        std::fs::create_dir_all(&home)?;
        if let Some(service) = open_service(&manager(SC_MANAGER_CONNECT)?)? {
            halt(&service);
        }
        if own != program {
            replace(&own, &home)?;
        }
        Ok(())
    };
    if copied().is_err() {
        wake_reader();
        return Failure::Files as u32;
    }
    sweep(&home);
    bring_memory(Path::new(data));
    if register(&program).is_err() {
        wake_reader();
        return Failure::Entries as u32;
    }
    if start_reader(&program, user).is_err() {
        return Failure::Reader as u32;
    }
    0
}

pub fn remove_machine(forget: bool) -> u32 {
    let removed = || -> Result<()> {
        if let Some(service) = open_service(&manager(SC_MANAGER_CONNECT)?)? {
            halt(&service);
            unsafe { DeleteService(service.0) }.map_err(Error::from)?;
        }
        Ok(())
    };
    if removed().is_err() {
        return Failure::Reader as u32;
    }
    erase_tree(HKEY_LOCAL_MACHINE, UNINSTALL);
    erase_tree(HKEY_LOCAL_MACHINE, APP_PATH);
    if let Some(link) = start_menu_link() {
        let _ = std::fs::remove_file(link);
    }
    if forget {
        if let Some(data) = reader_data() {
            let _ = std::fs::remove_dir_all(data);
        }
    }
    let Some(home) = home().filter(|home| home.is_dir()) else { return 0 };
    if set_aside(&home).is_err() {
        return Failure::Files as u32;
    }
    sweep(&home);
    if std::fs::remove_dir(&home).is_err() {
        unsafe {
            let _ = MoveFileExW(&HSTRING::from(home.as_os_str()), PCWSTR::null(), MOVEFILE_DELAY_UNTIL_REBOOT);
        }
    }
    0
}

static USER: OnceLock<String> = OnceLock::new();
static STATUS: AtomicIsize = AtomicIsize::new(0);

fn tell_state(state: SERVICE_STATUS_CURRENT_STATE) {
    let handle = SERVICE_STATUS_HANDLE(STATUS.load(Ordering::Acquire) as *mut _);
    let status = SERVICE_STATUS {
        dwServiceType: SERVICE_WIN32_OWN_PROCESS,
        dwCurrentState: state,
        dwControlsAccepted: if state == SERVICE_RUNNING { SERVICE_ACCEPT_STOP | SERVICE_ACCEPT_SHUTDOWN } else { 0 },
        dwWaitHint: if state == SERVICE_STOP_PENDING || state == SERVICE_START_PENDING { 20_000 } else { 0 },
        ..Default::default()
    };
    unsafe {
        let _ = SetServiceStatus(handle, &status);
    }
}

unsafe extern "system" fn control(code: u32, _: u32, _: *mut core::ffi::c_void, _: *mut core::ffi::c_void) -> u32 {
    if code == SERVICE_CONTROL_STOP || code == SERVICE_CONTROL_SHUTDOWN {
        tell_state(SERVICE_STOP_PENDING);
        std::thread::spawn(|| {
            crate::engine::close_reader();
            tell_state(SERVICE_STOPPED);
            std::process::exit(0);
        });
    }
    NO_ERROR.0
}

unsafe extern "system" fn service_main(_: u32, _: *mut PWSTR) {
    let Ok(handle) = RegisterServiceCtrlHandlerExW(&HSTRING::from(SERVICE), Some(control), None) else { return };
    STATUS.store(handle.0 as isize, Ordering::Release);
    tell_state(SERVICE_RUNNING);
    if let (Some(user), Some(data)) = (USER.get(), reader_data()) {
        crate::engine::open_reader(data);
        pipe::serve_windows(user);
    }
    tell_state(SERVICE_STOPPED);
}

pub fn run_service(user: &str) -> Result<()> {
    if !valid_user(user) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let _ = USER.set(user.to_string());
    let mut name = HSTRING::from(SERVICE).encode_wide_with_end();
    let table = [
        SERVICE_TABLE_ENTRYW {
            lpServiceName: PWSTR(name.as_mut_ptr()),
            lpServiceProc: Some(service_main),
        },
        SERVICE_TABLE_ENTRYW::default(),
    ];
    unsafe { StartServiceCtrlDispatcherW(table.as_ptr()) }.map_err(Error::from)
}

