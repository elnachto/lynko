use super::windows::{long, text};
use super::Holder;
use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use windows::core::{w, BOOL, HSTRING, PCWSTR, PWSTR};
use windows::Wdk::Storage::FileSystem::{
    FileProcessIdsUsingFileInformation, NtQueryInformationFile,
};
use windows::Win32::Foundation::{CloseHandle, ERROR_MORE_DATA, ERROR_SHARING_VIOLATION, FILETIME, GENERIC_WRITE, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, GetDriveTypeW, GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW, DELETE,
    FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows::Win32::System::RestartManager::{
    RmCritical, RmEndSession, RmGetList, RmRegisterResources, RmService, RmStartSession, CCH_RM_SESSION_KEY,
    RM_PROCESS_INFO,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, GetProcessTimes, IsProcessCritical, OpenProcess, QueryFullProcessImageNameW,
    TerminateProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows::Win32::System::IO::IO_STATUS_BLOCK;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, GW_OWNER, WM_CLOSE,
};

const REMOTE: u32 = 4;
const SHELL: [&str; 3] = ["explorer.exe", "dwm.exe", "sihost.exe"];

struct Handle(HANDLE);

impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn open(path: &str, access: u32) -> windows::core::Result<Handle> {
    unsafe {
        CreateFileW(
            &long(path),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            None,
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            None,
        )
    }
    .map(Handle)
}

fn program(path: &str) -> bool {
    let end = path.rsplit('.').next().unwrap_or_default().to_ascii_lowercase();
    matches!(end.as_str(), "exe" | "dll" | "sys" | "ocx" | "scr")
}

pub fn near(path: &str) -> bool {
    path.as_bytes().get(1) == Some(&b':') && unsafe { GetDriveTypeW(&HSTRING::from(&path[..3.min(path.len())])) } != REMOTE
}

pub fn held(path: &str, erasing: bool) -> bool {
    let busy = |access: u32| open(path, access).is_err_and(|error| error.code() == ERROR_SHARING_VIOLATION.to_hresult());
    busy(DELETE.0) || erasing && program(path) && busy(GENERIC_WRITE.0)
}

pub fn ours_alone(path: &str) -> bool {
    let own = unsafe { GetCurrentProcessId() };
    let openers = openers(path);
    openers.contains(&own) && openers.iter().all(|process| *process == own || *process <= 4)
}

pub fn holders(paths: &[String], spanish: bool) -> Vec<Holder> {
    let mut found: HashMap<u32, (String, bool)> = named(paths).unwrap_or_default();
    for path in paths.iter().take(50) {
        for process in openers(path) {
            found.entry(process).or_default();
        }
    }
    let own = unsafe { GetCurrentProcessId() };
    let mut holders: Vec<Holder> =
        found.into_iter().filter(|(process, _)| *process != own && *process > 4).map(|(process, (name, guarded))| describe(process, name, guarded, spanish)).collect();
    holders.sort_by_key(|holder| (holder.name.to_lowercase(), holder.process));
    holders
}

fn named(paths: &[String]) -> Option<HashMap<u32, (String, bool)>> {
    let mut session = 0;
    let mut code = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    unsafe { RmStartSession(&mut session, None, PWSTR(code.as_mut_ptr())) }.ok().ok()?;
    let list = || {
        let wide: Vec<HSTRING> = paths.iter().map(HSTRING::from).collect();
        let files: Vec<PCWSTR> = wide.iter().map(|path| PCWSTR(path.as_ptr())).collect();
        unsafe { RmRegisterResources(session, Some(&files), None, None) }.ok().ok()?;
        let mut room: Vec<RM_PROCESS_INFO> = Vec::new();
        for _ in 0..4 {
            let (mut needed, mut count, mut why) = (0, room.len() as u32, 0);
            let list = (!room.is_empty()).then_some(room.as_mut_ptr());
            let result = unsafe { RmGetList(session, &mut needed, &mut count, list, &mut why) };
            if result == ERROR_MORE_DATA {
                room.resize(needed as usize + 4, unsafe { zeroed() });
                continue;
            }
            result.ok().ok()?;
            room.truncate(count as usize);
            return Some(
                room.iter()
                    .map(|one| {
                        let guarded = one.ApplicationType == RmCritical || one.ApplicationType == RmService;
                        (one.Process.dwProcessId, (text(&one.strAppName), guarded))
                    })
                    .collect(),
            );
        }
        None
    };
    let found = list();
    let _ = unsafe { RmEndSession(session) };
    found
}

fn openers(path: &str) -> Vec<u32> {
    let Ok(file) = open(path, FILE_READ_ATTRIBUTES.0) else { return Vec::new() };
    let mut room = vec![0usize; 2048];
    let mut status = IO_STATUS_BLOCK::default();
    let answer = unsafe {
        NtQueryInformationFile(
            file.0,
            &mut status,
            room.as_mut_ptr().cast(),
            (room.len() * size_of::<usize>()) as u32,
            FileProcessIdsUsingFileInformation,
        )
    };
    if answer.is_err() {
        return Vec::new();
    }
    let count = unsafe { *room.as_ptr().cast::<u32>() } as usize;
    room.iter().skip(1).take(count).map(|process| *process as u32).collect()
}

fn started(process: &Handle) -> u64 {
    let (mut start, mut rest) = (FILETIME::default(), [FILETIME::default(); 3]);
    let [end, kernel, user] = &mut rest;
    match unsafe { GetProcessTimes(process.0, &mut start, end, kernel, user) } {
        Ok(()) => u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime),
        Err(_) => 0,
    }
}

fn describe(id: u32, name: String, guarded: bool, spanish: bool) -> Holder {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id) }.map(Handle).ok();
    let program = process.as_ref().map(image).unwrap_or_default();
    let file = program.rsplit('\\').next().unwrap_or_default().to_string();
    let critical = process.as_ref().is_none_or(|process| {
        let mut critical = BOOL(0);
        unsafe { IsProcessCritical(process.0, &mut critical) }.is_err() || critical.as_bool()
    });
    let session = |process: u32| {
        let mut session = u32::MAX;
        let _ = unsafe { ProcessIdToSessionId(process, &mut session) };
        session
    };
    let foreign = session(id) != session(unsafe { GetCurrentProcessId() });
    let shell = SHELL.iter().any(|known| file.eq_ignore_ascii_case(known));
    let name = [description(&program).unwrap_or_default(), name, file]
        .into_iter()
        .find(|name| !name.trim().is_empty())
        .unwrap_or_else(|| if spanish { format!("Programa {id}") } else { format!("Program {id}") });
    Holder {
        process: id,
        started: process.as_ref().map_or(0, started),
        name: name.trim().to_string(),
        program,
        closes: !guarded && !critical && !foreign && !shell,
    }
}

fn image(process: &Handle) -> String {
    let mut room = [0u16; 1024];
    let mut length = room.len() as u32;
    let _ = unsafe { QueryFullProcessImageNameW(process.0, PROCESS_NAME_WIN32, PWSTR(room.as_mut_ptr()), &mut length) };
    text(&room)
}

fn description(program: &str) -> Option<String> {
    if program.is_empty() {
        return None;
    }
    let path = HSTRING::from(program);
    let size = unsafe { GetFileVersionInfoSizeW(&path, None) };
    if size == 0 {
        return None;
    }
    let mut room = vec![0u8; size as usize];
    unsafe { GetFileVersionInfoW(&path, None, size, room.as_mut_ptr().cast()) }.ok()?;
    let ask = |what: PCWSTR| {
        let (mut value, mut length) = (std::ptr::null_mut(), 0);
        let found = unsafe { VerQueryValueW(room.as_ptr().cast(), what, &mut value, &mut length) };
        (found.as_bool() && length > 0 && !value.is_null()).then_some((value, length as usize))
    };
    let (tongue, length) = ask(w!("\\VarFileInfo\\Translation"))?;
    if length < 4 {
        return None;
    }
    let tongue = unsafe { std::slice::from_raw_parts(tongue.cast::<u16>(), 2) };
    let what = HSTRING::from(format!("\\StringFileInfo\\{:04x}{:04x}\\FileDescription", tongue[0], tongue[1]));
    let (words, length) = ask(PCWSTR(what.as_ptr()))?;
    Some(text(unsafe { std::slice::from_raw_parts(words.cast::<u16>(), length) }))
}

fn same(holder: &Holder, access: windows::Win32::System::Threading::PROCESS_ACCESS_RIGHTS) -> Option<Handle> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | access, false, holder.process) }.map(Handle).ok()?;
    (holder.started != 0 && started(&process) == holder.started).then_some(process)
}

pub fn ask_to_close(holder: &Holder) -> bool {
    struct Search {
        process: u32,
        windows: Vec<HWND>,
    }
    unsafe extern "system" fn look(window: HWND, data: LPARAM) -> BOOL {
        let search = unsafe { &mut *(data.0 as *mut Search) };
        let mut process = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
        let owned = unsafe { GetWindow(window, GW_OWNER) }.is_ok_and(|owner| !owner.is_invalid());
        if process == search.process && !owned && unsafe { IsWindowVisible(window) }.as_bool() {
            search.windows.push(window);
        }
        BOOL(1)
    }
    if !holder.closes || same(holder, Default::default()).is_none() {
        return false;
    }
    let mut search = Search {
        process: holder.process,
        windows: Vec::new(),
    };
    let _ = unsafe { EnumWindows(Some(look), LPARAM(&raw mut search as isize)) };
    search
        .windows
        .iter()
        .filter(|window| unsafe { PostMessageW(Some(**window), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok())
        .count()
        > 0
}

pub fn force_close(holder: &Holder) -> bool {
    holder.closes
        && same(holder, PROCESS_TERMINATE).is_some_and(|process| unsafe { TerminateProcess(process.0, 1) }.is_ok())
}
