use super::install::reader_process;
use crate::engine::{answer_window, Reader, Writer};
use std::fs::{File, OpenOptions};
use std::io::{Error, Result};
use std::mem::{size_of, zeroed};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::time::Duration;
use windows::core::{w, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, LocalFree, ERROR_CANCELLED, ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, HWND, WAIT_OBJECT_0,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, SetNamedPipeHandleState,
    PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetExitCodeProcess, GetProcessId, WaitForSingleObject, INFINITE};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const IDENTIFY_ONLY: u32 = 0x0001_0000;
const BUFFER: u32 = 1 << 16;
const TALK: u32 = 0x0012_019b;
const MOST_WINDOWS: u32 = 64;
const READER: &str = r"\\.\pipe\lynko-reader";

fn address(line: &str) -> String {
    format!(r"\\.\pipe\lynko-{line}")
}

fn failure(error: windows::core::Error) -> Error {
    if error.code() == HRESULT::from_win32(ERROR_CANCELLED.0) {
        return Error::from(std::io::ErrorKind::PermissionDenied);
    }
    Error::other(error.message())
}

fn split(file: File) -> Result<(Reader, Writer)> {
    Ok((Box::new(file.try_clone()?), Box::new(file)))
}

unsafe fn launch(words: &str, owner: isize) -> Result<HANDLE> {
    let program = std::env::current_exe()?;
    let program = HSTRING::from(program.as_os_str());
    let words = HSTRING::from(words);
    let mut info: SHELLEXECUTEINFOW = zeroed();
    info.cbSize = size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.hwnd = HWND(owner as *mut _);
    info.lpVerb = w!("runas");
    info.lpFile = PCWSTR(program.as_ptr());
    info.lpParameters = PCWSTR(words.as_ptr());
    info.nShow = SW_HIDE.0;
    ShellExecuteExW(&mut info).map_err(failure)?;
    Ok(info.hProcess)
}

unsafe fn wait_for(pipe: HANDLE, process: HANDLE) -> Result<()> {
    loop {
        if let Err(error) = ConnectNamedPipe(pipe, None) {
            if error.code() == HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) {
                break;
            }
        }
        if WaitForSingleObject(process, 25) == WAIT_OBJECT_0 {
            return Err(Error::other("the engine closed too soon"));
        }
    }
    let mut client = 0;
    GetNamedPipeClientProcessId(pipe, &mut client).map_err(failure)?;
    let expected = GetProcessId(process);
    if expected != 0 && expected != client {
        return Err(Error::other("another program answered"));
    }
    let mode = PIPE_READMODE_BYTE | PIPE_WAIT;
    SetNamedPipeHandleState(pipe, Some(&mode), None, None).map_err(failure)
}

pub(super) fn run_elevated_process(words: &str, owner: isize) -> Result<u32> {
    unsafe {
        let process = launch(words, owner)?;
        WaitForSingleObject(process, INFINITE);
        let mut code = 1;
        let read = GetExitCodeProcess(process, &mut code).map_err(failure);
        let _ = CloseHandle(process);
        read.map(|()| code)
    }
}

fn join_reader() -> Option<(Reader, Writer)> {
    let expected = reader_process()?;
    for _ in 0..40 {
        let opened = OpenOptions::new()
            .access_mode(TALK)
            .security_qos_flags(IDENTIFY_ONLY)
            .open(READER);
        match opened {
            Ok(file) => {
                let mut server = 0;
                unsafe { GetNamedPipeServerProcessId(HANDLE(file.as_raw_handle()), &mut server) }.ok()?;
                return if server == expected { split(file).ok() } else { None };
            }
            Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => return None,
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
    None
}

pub fn reader_ready() -> bool {
    reader_process().is_some()
}

struct Guarded(PSECURITY_DESCRIPTOR);

impl Drop for Guarded {
    fn drop(&mut self) {
        unsafe {
            let _ = LocalFree(Some(HLOCAL(self.0 .0)));
        }
    }
}

fn only_for(user: &str) -> Result<Guarded> {
    let rules = HSTRING::from(format!("D:P(A;;GA;;;SY)(A;;0x{TALK:x};;;{user})"));
    let mut found = PSECURITY_DESCRIPTOR::default();
    unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(&rules, SDDL_REVISION_1, &mut found, None) }
        .map_err(failure)?;
    Ok(Guarded(found))
}

fn next_window(rules: &Guarded, first: bool) -> Result<File> {
    let attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: rules.0 .0,
        bInheritHandle: false.into(),
    };
    let once = if first { FILE_FLAG_FIRST_PIPE_INSTANCE } else { Default::default() };
    unsafe {
        let pipe = CreateNamedPipeW(
            &HSTRING::from(READER),
            PIPE_ACCESS_DUPLEX | once,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            MOST_WINDOWS,
            BUFFER,
            BUFFER,
            0,
            Some(&attributes),
        );
        if pipe.is_invalid() {
            return Err(Error::last_os_error());
        }
        let file = File::from_raw_handle(pipe.0);
        match ConnectNamedPipe(pipe, None) {
            Err(error) if error.code() != HRESULT::from_win32(ERROR_PIPE_CONNECTED.0) => Err(failure(error)),
            _ => Ok(file),
        }
    }
}

pub(super) fn serve_windows(user: &str) {
    let Ok(rules) = only_for(user) else { return };
    let mut first = true;
    let mut failures = 0;
    while failures < 600 {
        match next_window(&rules, first) {
            Ok(file) => {
                (first, failures) = (false, 0);
                std::thread::spawn(move || {
                    if let Ok((reader, writer)) = split(file) {
                        answer_window(reader, writer);
                    }
                });
            }
            Err(_) => {
                failures += 1;
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

pub fn start_engine(owner: isize, quiet: bool) -> Result<(Reader, Writer)> {
    if let Some(joined) = join_reader() {
        return Ok(joined);
    }
    if quiet {
        return Err(std::io::ErrorKind::NotConnected.into());
    }
    let line = format!("{:032x}", GUID::new().map_err(failure)?.to_u128());
    unsafe {
        let pipe = CreateNamedPipeW(
            &HSTRING::from(address(&line)),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            BUFFER,
            BUFFER,
            0,
            None,
        );
        if pipe.is_invalid() {
            return Err(Error::last_os_error());
        }
        let file = File::from_raw_handle(pipe.0);
        let started = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let process = launch(&format!("--engine {line}"), owner);
        if started.is_ok() {
            CoUninitialize();
        }
        let process = process?;
        let connected = wait_for(pipe, process);
        let _ = CloseHandle(process);
        connected?;
        split(file)
    }
}

pub fn join_window(line: &str) -> Result<(Reader, Writer)> {
    if line.len() != 32 || !line.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(std::io::ErrorKind::InvalidInput.into());
    }
    let mut left = 40;
    loop {
        let opened = OpenOptions::new()
            .read(true)
            .write(true)
            .security_qos_flags(IDENTIFY_ONLY)
            .open(address(line));
        match opened {
            Ok(file) => return split(file),
            Err(error) if left == 0 => return Err(error),
            Err(_) => left -= 1,
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}
