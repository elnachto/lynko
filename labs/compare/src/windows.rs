use std::collections::HashMap;
use std::mem::{size_of, zeroed};
use windows_sys::Win32::Foundation::{CloseHandle, FILETIME, INVALID_HANDLE_VALUE};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, Thread32First, Thread32Next,
    PROCESSENTRY32W, TH32CS_SNAPPROCESS, TH32CS_SNAPTHREAD, THREADENTRY32,
};
use windows_sys::Win32::System::ProcessStatus::{
    K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS_EX, PROCESS_MEMORY_COUNTERS_EX2,
};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, GetThreadDescription, GetThreadTimes, OpenProcess, OpenThread,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ, THREAD_QUERY_LIMITED_INFORMATION,
};

pub const MEMORY_KIND: &str = "private working set as in Task Manager, including child processes";

pub fn usage(root: u32) -> (f64, f64, usize) {
    let family = super::family(root, &parents());
    let (mut memory, mut time) = (0.0, 0.0);
    for id in &family {
        let (bytes, seconds) = measure(*id);
        memory += bytes;
        time += seconds;
    }
    (memory / 1_048_576.0, time, family.len())
}

fn parents() -> HashMap<u32, u32> {
    let mut parents = HashMap::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return parents;
        }
        let mut entry: PROCESSENTRY32W = zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(snapshot, &mut entry);
        while more != 0 {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            more = Process32NextW(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    parents
}

pub fn threads(root: u32) -> Vec<(String, f64)> {
    let seconds = |time: FILETIME| {
        ((time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64) as f64 / 10_000_000.0
    };
    let mut found = Vec::new();
    unsafe {
        let snapshot = CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0);
        if snapshot == INVALID_HANDLE_VALUE {
            return Vec::new();
        }
        let mut entry: THREADENTRY32 = zeroed();
        entry.dwSize = size_of::<THREADENTRY32>() as u32;
        let mut more = Thread32First(snapshot, &mut entry);
        while more != 0 {
            if entry.th32OwnerProcessID == root {
                let thread = OpenThread(THREAD_QUERY_LIMITED_INFORMATION, 0, entry.th32ThreadID);
                if !thread.is_null() {
                    let mut times: [FILETIME; 4] = zeroed();
                    let [created, ended, kernel, user] = &mut times;
                    GetThreadTimes(thread, created, ended, kernel, user);
                    let mut text = std::ptr::null_mut();
                    let mut name = String::new();
                    if GetThreadDescription(thread, &mut text) >= 0 && !text.is_null() {
                        let length = (0..200).take_while(|i| *text.add(*i) != 0).count();
                        name = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
                    }
                    CloseHandle(thread);
                    found.push((
                        seconds(times[0]),
                        format!("{} {name}", entry.th32ThreadID),
                        seconds(times[2]) + seconds(times[3]),
                    ));
                }
            }
            more = Thread32Next(snapshot, &mut entry);
        }
        CloseHandle(snapshot);
    }
    found.sort_by(|a, b| a.0.total_cmp(&b.0));
    found
        .into_iter()
        .enumerate()
        .map(|(i, (_, name, time))| {
            let role = if i == 0 { "main " } else { "" };
            (format!("{role}{name}").trim().to_string(), time)
        })
        .collect()
}

fn measure(id: u32) -> (f64, f64) {
    let seconds = |time: FILETIME| {
        ((time.dwHighDateTime as u64) << 32 | time.dwLowDateTime as u64) as f64 / 10_000_000.0
    };
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, 0, id);
        if process.is_null() {
            return (0.0, 0.0);
        }
        let mut full: PROCESS_MEMORY_COUNTERS_EX2 = zeroed();
        full.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX2>() as u32;
        let size = full.cb;
        let bytes = if K32GetProcessMemoryInfo(process, &mut full as *mut _ as *mut _, size) != 0 {
            full.PrivateWorkingSetSize as f64
        } else {
            let mut basic: PROCESS_MEMORY_COUNTERS_EX = zeroed();
            basic.cb = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
            let size = basic.cb;
            K32GetProcessMemoryInfo(process, &mut basic as *mut _ as *mut _, size);
            basic.PrivateUsage as f64
        };
        let mut times: [FILETIME; 4] = zeroed();
        let [created, ended, kernel, user] = &mut times;
        GetProcessTimes(process, created, ended, kernel, user);
        CloseHandle(process);
        (bytes, seconds(times[2]) + seconds(times[3]))
    }
}
