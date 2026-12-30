use std::fs::File;
use std::io;

pub fn drive_letter(text: &str) -> Option<char> {
    let clean = text.trim_end_matches(['\\', '/']).trim_end_matches(':');
    let mut letters = clean.chars();
    match (letters.next(), letters.next()) {
        (Some(c), None) if c.is_ascii_alphabetic() => Some(c.to_ascii_uppercase()),
        _ => None,
    }
}

#[cfg(windows)]
pub fn fixed_drives() -> Vec<String> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLogicalDrives() -> u32;
        fn GetDriveTypeW(root: *const u16) -> u32;
    }
    const FIXED_DISK: u32 = 3;
    let bitmap = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| bitmap & (1 << i) != 0)
        .filter(|(_, letter)| {
            let root = [*letter as u16, b':' as u16, b'\\' as u16, 0];
            unsafe { GetDriveTypeW(root.as_ptr()) == FIXED_DISK }
        })
        .map(|(_, letter)| format!("{letter}:"))
        .collect()
}

#[cfg(not(windows))]
pub fn fixed_drives() -> Vec<String> {
    Vec::new()
}

#[cfg(windows)]
pub fn open(origin: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    let path = match drive_letter(origin) {
        Some(letter) => format!(r"\\.\{letter}:"),
        None => origin.to_string(),
    };
    std::fs::OpenOptions::new()
        .read(true)
        .share_mode(0x7)
        .open(path)
}

#[cfg(not(windows))]
pub fn open(origin: &str) -> io::Result<File> {
    File::open(origin)
}

#[cfg(windows)]
pub(crate) fn control(
    volume: &File,
    code: u32,
    input: &[u64],
    output: &mut [u64],
) -> io::Result<usize> {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    #[link(name = "kernel32")]
    extern "system" {
        fn DeviceIoControl(
            device: *mut c_void,
            code: u32,
            input: *const c_void,
            input_size: u32,
            output: *mut c_void,
            output_size: u32,
            read_count: *mut u32,
            overlapped: *mut c_void,
        ) -> i32;
    }
    let mut read_count = 0u32;
    let succeeded = unsafe {
        DeviceIoControl(
            volume.as_raw_handle() as *mut c_void,
            code,
            if input.is_empty() {
                std::ptr::null()
            } else {
                input.as_ptr() as *const c_void
            },
            std::mem::size_of_val(input) as u32,
            output.as_mut_ptr() as *mut c_void,
            std::mem::size_of_val(output) as u32,
            &mut read_count,
            std::ptr::null_mut(),
        )
    };
    if succeeded == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok((read_count as usize).min(std::mem::size_of_val(output)))
}

#[cfg(windows)]
pub(crate) fn free_space(origin: &str) -> Option<u64> {
    #[link(name = "kernel32")]
    extern "system" {
        fn GetDiskFreeSpaceExW(
            folder: *const u16,
            available: *mut u64,
            total: *mut u64,
            free: *mut u64,
        ) -> i32;
    }
    let root = [drive_letter(origin)? as u16, b':' as u16, b'\\' as u16, 0];
    let (mut available, mut total, mut free) = (0, 0, 0);
    let succeeded =
        unsafe { GetDiskFreeSpaceExW(root.as_ptr(), &mut available, &mut total, &mut free) };
    (succeeded != 0).then_some(free)
}

#[cfg(windows)]
pub(crate) fn live_record(volume: &File, number: u64, length: usize) -> Option<Vec<u8>> {
    const READ_RECORD: u32 = 0x0009_0068;
    let mut output = vec![0u64; length / 8 + 2];
    let read_count = control(volume, READ_RECORD, &[number], &mut output).ok()?;
    if output[0] & 0xFFFF_FFFF_FFFF != number {
        return None;
    }
    let bytes: Vec<u8> = output.iter().flat_map(|n| n.to_le_bytes()).collect();
    let announced = u32::from_le_bytes(bytes[8..12].try_into().ok()?) as usize;
    let end = 12 + announced;
    if announced < 48 || end > read_count.max(12 + length) {
        return None;
    }
    bytes.get(12..end).map(<[u8]>::to_vec)
}

#[cfg(windows)]
pub fn local_time(seconds: i64) -> i64 {
    #[link(name = "kernel32")]
    extern "system" {
        fn FileTimeToLocalFileTime(utc: *const [u32; 2], local: *mut [u32; 2]) -> i32;
    }
    let ticks = ((seconds + 11_644_473_600) * 10_000_000) as u64;
    let utc = [ticks as u32, (ticks >> 32) as u32];
    let mut local = [0u32; 2];
    if unsafe { FileTimeToLocalFileTime(&utc, &mut local) } == 0 {
        return seconds;
    }
    let ticks = ((local[1] as u64) << 32) | local[0] as u64;
    (ticks / 10_000_000) as i64 - 11_644_473_600
}

#[cfg(not(windows))]
pub fn local_time(seconds: i64) -> i64 {
    seconds
}
