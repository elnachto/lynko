use crate::engine::{Reader, Writer};
use std::fs::{File, OpenOptions};
use std::io::{Error, Result};
use std::mem::{size_of, zeroed};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::FromRawHandle;
use std::time::Duration;
use windows::core::{w, GUID, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_CANCELLED, ERROR_PIPE_CONNECTED, HANDLE, HWND, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, SetNamedPipeHandleState,
    PIPE_NOWAIT, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT,
};
use windows::Win32::System::Threading::{GetProcessId, WaitForSingleObject};
use windows::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_HIDE;

const IDENTIFY_ONLY: u32 = 0x0001_0000;
const BUFFER: u32 = 1 << 16;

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

unsafe fn launch(line: &str, owner: isize) -> Result<HANDLE> {
    let program = std::env::current_exe()?;
    let program = HSTRING::from(program.as_os_str());
    let words = HSTRING::from(format!("--engine {line}"));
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

pub fn start_engine(owner: isize) -> Result<(Reader, Writer)> {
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
        let process = launch(&line, owner);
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
