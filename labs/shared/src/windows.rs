use crate::{Picture, Place};
use std::fs::Metadata;
use std::mem::{size_of, zeroed};
use std::os::windows::fs::MetadataExt;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO,
    BITMAPINFOHEADER, DIB_RGB_COLORS,
};
use windows_sys::Win32::Storage::FileSystem::{
    GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW, FILE_ATTRIBUTE_NORMAL,
};
use windows_sys::Win32::System::Com::{CoInitializeEx, COINIT_APARTMENTTHREADED};
use windows_sys::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
};
use windows_sys::Win32::UI::Shell::{
    SHGetFileInfoW, ShellExecuteW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON,
    SHGFI_USEFILEATTRIBUTES,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyIcon, GetIconInfo, SystemParametersInfoW, ICONINFO, SPI_GETCLIENTAREAANIMATION,
    SW_SHOWNORMAL,
};

pub const BIG_FOLDER: &str = r"C:\Windows\System32";

const REMOVABLE: u32 = 2;
const FIXED: u32 = 3;
const EPOCH_GAP: i64 = 11_644_473_600;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

pub fn drives() -> Vec<Place> {
    let present = unsafe { GetLogicalDrives() };
    ('A'..='Z')
        .enumerate()
        .filter(|(i, _)| present & (1 << i) != 0)
        .filter_map(|(_, letter)| {
            let root = format!("{letter}:\\");
            let root_wide = wide(&root);
            let drive_type = unsafe { GetDriveTypeW(root_wide.as_ptr()) };
            if drive_type != FIXED && drive_type != REMOVABLE {
                return None;
            }
            let mut label = [0u16; 261];
            let ready = unsafe {
                GetVolumeInformationW(
                    root_wide.as_ptr(),
                    label.as_mut_ptr(),
                    label.len() as u32,
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    null_mut(),
                    0,
                )
            };
            if ready == 0 {
                return None;
            }
            let length = label.iter().position(|c| *c == 0).unwrap_or(0);
            let label = String::from_utf16_lossy(&label[..length]);
            let removable = drive_type == REMOVABLE;
            let name = match (label.is_empty(), removable) {
                (false, _) => label,
                (true, true) => "USB drive".to_string(),
                (true, false) => "Local disk".to_string(),
            };
            Some(Place {
                name: format!("{name} ({letter}:)"),
                path: root,
                icon: if removable { "usb" } else { "drive" },
                drive: true,
            })
        })
        .collect()
}

pub fn hidden(data: &Metadata) -> bool {
    data.file_attributes() & 0x6 != 0
}

pub fn local_time(seconds: i64) -> i64 {
    unsafe {
        let ticks = ((seconds + EPOCH_GAP) * 10_000_000) as u64;
        let utc = FILETIME {
            dwLowDateTime: ticks as u32,
            dwHighDateTime: (ticks >> 32) as u32,
        };
        let mut parts: SYSTEMTIME = zeroed();
        let mut local_parts: SYSTEMTIME = zeroed();
        let mut local: FILETIME = zeroed();
        if FileTimeToSystemTime(&utc, &mut parts) == 0
            || SystemTimeToTzSpecificLocalTime(null(), &parts, &mut local_parts) == 0
            || SystemTimeToFileTime(&local_parts, &mut local) == 0
        {
            return seconds;
        }
        let ticks = (local.dwHighDateTime as u64) << 32 | local.dwLowDateTime as u64;
        (ticks / 10_000_000) as i64 - EPOCH_GAP
    }
}

pub fn program_icon(extension: &str) -> Option<Picture> {
    thread_local! {
        static COM: i32 = unsafe { CoInitializeEx(null(), COINIT_APARTMENTTHREADED as u32) };
    }
    COM.with(|_| ());
    let sample = if extension.is_empty() {
        wide("file")
    } else {
        wide(&format!("file.{extension}"))
    };
    unsafe {
        let mut info: SHFILEINFOW = zeroed();
        let found = SHGetFileInfoW(
            sample.as_ptr(),
            FILE_ATTRIBUTE_NORMAL,
            &mut info,
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON | SHGFI_USEFILEATTRIBUTES,
        );
        if found == 0 || info.hIcon.is_null() {
            return None;
        }
        let mut parts: ICONINFO = zeroed();
        let read = GetIconInfo(info.hIcon, &mut parts);
        DestroyIcon(info.hIcon);
        if read == 0 {
            return None;
        }
        let picture = pixels(&parts);
        DeleteObject(parts.hbmColor as _);
        DeleteObject(parts.hbmMask as _);
        picture
    }
}

unsafe fn pixels(parts: &ICONINFO) -> Option<Picture> {
    let mut shape: BITMAP = zeroed();
    if parts.hbmColor.is_null()
        || GetObjectW(
            parts.hbmColor as _,
            size_of::<BITMAP>() as i32,
            &mut shape as *mut BITMAP as *mut _,
        ) == 0
    {
        return None;
    }
    let (width, height) = (shape.bmWidth, shape.bmHeight);
    let read = |bitmap| {
        let mut header: BITMAPINFO = zeroed();
        header.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
        header.bmiHeader.biWidth = width;
        header.bmiHeader.biHeight = -height;
        header.bmiHeader.biPlanes = 1;
        header.bmiHeader.biBitCount = 32;
        let mut bytes = vec![0u8; (width * height * 4) as usize];
        let context = CreateCompatibleDC(null_mut());
        let lines = GetDIBits(
            context,
            bitmap,
            0,
            height as u32,
            bytes.as_mut_ptr() as *mut _,
            &mut header,
            DIB_RGB_COLORS,
        );
        DeleteDC(context);
        (lines != 0).then_some(bytes)
    };
    let mut bytes = read(parts.hbmColor)?;
    if bytes.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        let mask = read(parts.hbmMask)?;
        for (pixel, cover) in bytes.chunks_exact_mut(4).zip(mask.chunks_exact(4)) {
            pixel[3] = if cover[0] == 0 { 255 } else { 0 };
        }
    }
    for pixel in bytes.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    Some(Picture {
        width: width as u32,
        height: height as u32,
        rgba: bytes,
    })
}

pub fn open_file(path: &str) {
    let (verb, path) = (wide("open"), wide(path));
    unsafe {
        ShellExecuteW(
            null_mut(),
            verb.as_ptr(),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        );
    }
}

pub fn animations_enabled() -> bool {
    let mut enabled = 1i32;
    unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            &mut enabled as *mut i32 as *mut _,
            0,
        );
    }
    enabled != 0
}
