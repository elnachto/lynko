use super::windows::{finish_thread, on_host};
use crate::folder::parent;
use crate::work::{bin_record, name_of, Binned, Change, Job, Outcome};
use std::cell::RefCell;
use std::mem::{size_of, zeroed};
use std::rc::Rc;
use std::sync::Mutex;
use windows::core::{implement, w, Ref, Result, GUID, HRESULT, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GlobalFree, HANDLE, HGLOBAL, HWND, WAIT_OBJECT_0,
};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    GetDriveTypeW, FILE_ATTRIBUTE_DIRECTORY, FILE_NOTIFY_CHANGE_ATTRIBUTES,
    FILE_NOTIFY_CHANGE_DIR_NAME, FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_SIZE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, IDataObject, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED,
};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, GetClipboardSequenceNumber,
    IsClipboardFormatAvailable, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForMultipleObjects, INFINITE};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, BHID_EnumItems, BHID_SFUIObject, DragQueryFileW, FOLDERID_RecycleBinFolder,
    FileOperation, IContextMenu, IEnumShellItems, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, ILGetSize, IShellItem, SHCreateItemFromIDList,
    SHCreateItemFromParsingName, SHCreateShellItemArrayFromIDLists, SHEmptyRecycleBinW,
    SHGetIDListFromObject, SHGetKnownFolderItem, SHMultiFileProperties, SHObjectProperties,
    SHParseDisplayName, SHQueryRecycleBinW, CMINVOKECOMMANDINFO, DROPFILES, FILEOPERATION_FLAGS,
    FOFX_RECYCLEONDELETE, FOFX_SHOWELEVATIONPROMPT, FOF_ALLOWUNDO, FOF_NOCONFIRMMKDIR,
    FOF_RENAMEONCOLLISION, FOF_WANTNUKEWARNING, HDROP, KF_FLAG_DEFAULT, SHOP_FILEPATH,
    SHQUERYRBINFO, SIGDN_FILESYSPATH,
};
use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};

const FILES: u32 = 15;
const COPY_OR_LINK: u32 = 5;
const MOVE: u32 = 2;
const CANCELLED: HRESULT = HRESULT(0x8027_0000_u32 as i32);
const CANCELLED_BY_USER: HRESULT = HRESULT(0x8007_04C7_u32 as i32);
const NO_ASYNC: u32 = 0x100;
const FIXED: u32 = 3;

#[implement(IFileOperationProgressSink)]
struct Sink {
    changes: Rc<RefCell<Vec<Change>>>,
}

fn path_of(item: &IShellItem) -> String {
    unsafe {
        let Ok(text) = item.GetDisplayName(SIGDN_FILESYSPATH) else {
            return String::new();
        };
        let path = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0 as *const _));
        path
    }
}

fn identity(item: &IShellItem) -> Vec<u8> {
    unsafe {
        let Ok(list) = SHGetIDListFromObject(item) else {
            return Vec::new();
        };
        let size = ILGetSize(Some(list)) as usize;
        let bytes = std::slice::from_raw_parts(list as *const u8, size).to_vec();
        CoTaskMemFree(Some(list as *const _));
        bytes
    }
}

impl Sink_Impl {
    fn note(&self, item: Ref<IShellItem>, code: HRESULT, made: Ref<IShellItem>) -> Result<()> {
        if let (true, Some(item), Some(made)) = (code.is_ok(), item.as_ref(), made.as_ref()) {
            self.changes.borrow_mut().push(Change {
                from: path_of(item),
                to: path_of(made),
                trace: Vec::new(),
            });
        }
        Ok(())
    }
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _: HRESULT) -> Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: &PCWSTR,
        code: HRESULT,
        made: Ref<IShellItem>,
    ) -> Result<()> {
        self.note(item, code, made)
    }
    fn PreMoveItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        code: HRESULT,
        made: Ref<IShellItem>,
    ) -> Result<()> {
        self.note(item, code, made)
    }
    fn PreCopyItem(&self, _: u32, _: Ref<IShellItem>, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        _: Ref<IShellItem>,
        _: &PCWSTR,
        code: HRESULT,
        made: Ref<IShellItem>,
    ) -> Result<()> {
        self.note(item, code, made)
    }
    fn PreDeleteItem(&self, _: u32, _: Ref<IShellItem>) -> Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _: u32,
        item: Ref<IShellItem>,
        code: HRESULT,
        made: Ref<IShellItem>,
    ) -> Result<()> {
        if let (true, Some(item)) = (code.is_ok(), item.as_ref()) {
            self.changes.borrow_mut().push(Change {
                from: path_of(item),
                to: String::new(),
                trace: made.as_ref().map(identity).unwrap_or_default(),
            });
        }
        Ok(())
    }
    fn PreNewItem(&self, _: u32, _: Ref<IShellItem>, _: &PCWSTR) -> Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _: u32,
        folder: Ref<IShellItem>,
        _: &PCWSTR,
        _: &PCWSTR,
        _: u32,
        code: HRESULT,
        made: Ref<IShellItem>,
    ) -> Result<()> {
        self.note(folder, code, made)
    }
    fn UpdateProgress(&self, _: u32, _: u32) -> Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> Result<()> {
        Ok(())
    }
}

fn item(path: &str) -> Result<IShellItem> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path), None) }
}

fn flags(job: &Job) -> FILEOPERATION_FLAGS {
    let base = FOF_NOCONFIRMMKDIR | FOFX_SHOWELEVATIONPROMPT;
    match job {
        Job::Delete { forever: true, .. } => base,
        Job::Delete { .. } => base | FOF_ALLOWUNDO | FOFX_RECYCLEONDELETE | FOF_WANTNUKEWARNING,
        Job::Copy { paths, to } => {
            let same = |path: &String| {
                parent(path).is_some_and(|folder| folder.eq_ignore_ascii_case(to))
            };
            if paths.iter().any(same) {
                base | FOF_ALLOWUNDO | FOF_RENAMEONCOLLISION
            } else {
                base | FOF_ALLOWUNDO
            }
        }
        _ => base | FOF_ALLOWUNDO,
    }
}

fn plan(operation: &IFileOperation, job: &Job) -> Result<()> {
    unsafe {
        match job {
            Job::Copy { paths, to } => {
                let folder = item(to)?;
                for path in paths {
                    operation.CopyItem(&item(path)?, &folder, PCWSTR::null(), None)?;
                }
            }
            Job::Move { paths, to } => {
                let folder = item(to)?;
                for path in paths {
                    operation.MoveItem(&item(path)?, &folder, PCWSTR::null(), None)?;
                }
            }
            Job::Delete { paths, .. } => {
                for path in paths {
                    operation.DeleteItem(&item(path)?, None)?;
                }
            }
            Job::Rename { path, name } => {
                operation.RenameItem(&item(path)?, &HSTRING::from(name), None)?;
            }
            Job::Create { folder, name } => {
                operation.NewItem(
                    &item(folder)?,
                    FILE_ATTRIBUTE_DIRECTORY.0,
                    &HSTRING::from(name),
                    PCWSTR::null(),
                    None,
                )?;
            }
            Job::Return(changes) => {
                for change in changes {
                    let name = HSTRING::from(name_of(&change.from));
                    let (old, now) = (parent(&change.from), parent(&change.to));
                    if old == now {
                        operation.RenameItem(&item(&change.to)?, &name, None)?;
                    } else {
                        let folder = item(&old.unwrap_or_default())?;
                        operation.MoveItem(&item(&change.to)?, &folder, &name, None)?;
                    }
                }
            }
            Job::Restore(_) | Job::RenameMany(_) => {}
        }
    }
    Ok(())
}

fn restore(change: &Change, owner: HWND) -> Result<()> {
    unsafe {
        let list = change.trace.as_ptr() as *const ITEMIDLIST;
        let item: IShellItem = SHCreateItemFromIDList(list)?;
        let handler: GUID = BHID_SFUIObject;
        let menu: IContextMenu = item.BindToHandler(None, &handler)?;
        let popup = CreatePopupMenu()?;
        let ready = menu.QueryContextMenu(popup, 0, 1, 0x7fff, 0);
        let mut command: CMINVOKECOMMANDINFO = zeroed();
        command.cbSize = size_of::<CMINVOKECOMMANDINFO>() as u32;
        command.fMask = NO_ASYNC;
        command.hwnd = owner;
        command.lpVerb = PCSTR(c"undelete".as_ptr() as *const u8);
        command.nShow = SW_SHOWNORMAL.0;
        let result = ready.ok().and_then(|_| menu.InvokeCommand(&command));
        let _ = DestroyMenu(popup);
        result
    }
}

fn binned(item: &IShellItem) -> Option<Binned> {
    let kept = path_of(item);
    let (folder, name) = kept.rsplit_once('\\')?;
    let note = format!("{folder}\\$I{}", name.strip_prefix("$R")?);
    let (path, size, date) = bin_record(&std::fs::read(note).ok()?)?;
    Some(Binned {
        path,
        folder: std::fs::symlink_metadata(&kept).is_ok_and(|data| data.is_dir()),
        size,
        date,
        trace: identity(item),
    })
}

static READING: Mutex<()> = Mutex::new(());

pub fn bin() -> Vec<Binned> {
    let _alone = READING.lock();
    let list = || -> Result<Vec<Binned>> {
        let mut found = Vec::new();
        unsafe {
            let bin: IShellItem = SHGetKnownFolderItem(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None)?;
            let items: IEnumShellItems = bin.BindToHandler(None, &BHID_EnumItems)?;
            loop {
                let mut next = [None];
                let mut count = 0;
                items.Next(&mut next, Some(&mut count))?;
                let [Some(item)] = next else { break };
                found.extend(binned(&item));
            }
        }
        Ok(found)
    };
    let started = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let found = list().unwrap_or_default();
    if started.is_ok() {
        finish_thread();
    }
    found
}

pub fn bin_size() -> u64 {
    let mut info = SHQUERYRBINFO {
        cbSize: size_of::<SHQUERYRBINFO>() as u32,
        ..Default::default()
    };
    let read = unsafe { SHQueryRecycleBinW(PCWSTR::null(), &mut info) };
    read.map_or(0, |()| info.i64Size.max(0) as u64)
}

pub fn empty_bin(owner: isize) {
    unsafe {
        let started = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let _ = SHEmptyRecycleBinW(Some(HWND(owner as *mut _)), None, 0);
        if started.is_ok() {
            finish_thread();
        }
    }
}

pub fn perform(job: &Job, owner: isize) -> Outcome {
    if let Job::RenameMany(pairs) = job {
        return crate::batch_rename::execute_batch_rename(pairs);
    }
    let owner = HWND(owner as *mut _);
    let started = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let outcome = if let Job::Restore(changes) = job {
        restore_all(changes, owner)
    } else {
        operate(job, owner)
    };
    if started.is_ok() {
        finish_thread();
    }
    outcome
}

fn restore_all(changes: &[Change], owner: HWND) -> Outcome {
    let mut outcome = Outcome::default();
    for change in changes {
        let result = restore(change, owner);
        if std::fs::symlink_metadata(&change.from).is_ok() {
            outcome.changes.push(Change {
                to: change.from.clone(),
                ..change.clone()
            });
        } else {
            outcome.error = Some(result.err().map(|error| error.message()).unwrap_or_default());
        }
    }
    outcome
}

fn operate(job: &Job, owner: HWND) -> Outcome {
    let changes = Rc::new(RefCell::new(Vec::new()));
    let run = || -> Result<bool> {
        unsafe {
            let operation: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL)?;
            operation.SetOperationFlags(flags(job))?;
            if !owner.is_invalid() {
                operation.SetOwnerWindow(owner)?;
            }
            plan(&operation, job)?;
            let sink: IFileOperationProgressSink = Sink {
                changes: changes.clone(),
            }
            .into();
            let ticket = operation.Advise(&sink)?;
            let result = operation.PerformOperations();
            let _ = operation.Unadvise(ticket);
            result?;
            Ok(operation.GetAnyOperationsAborted()?.as_bool())
        }
    };
    let result = run();
    let changes = changes.take();
    match result {
        Ok(stopped) => Outcome {
            changes,
            stopped,
            error: None,
        },
        Err(error) if error.code() == CANCELLED || error.code() == CANCELLED_BY_USER => Outcome {
            changes,
            stopped: true,
            error: None,
        },
        Err(error) => Outcome {
            changes,
            stopped: false,
            error: Some(error.message()),
        },
    }
}

struct Clipboard;

impl Clipboard {
    fn open(owner: isize) -> Option<Self> {
        for _ in 0..8 {
            if unsafe { OpenClipboard(Some(HWND(owner as *mut _))) }.is_ok() {
                return Some(Self);
            }
            std::thread::sleep(std::time::Duration::from_millis(12));
        }
        None
    }
}

impl Drop for Clipboard {
    fn drop(&mut self) {
        let _ = unsafe { CloseClipboard() };
    }
}

fn place(format: u32, bytes: &[u8]) -> bool {
    unsafe {
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, bytes.len()) else {
            return false;
        };
        let target = GlobalLock(memory) as *mut u8;
        if target.is_null() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), target, bytes.len());
        let _ = GlobalUnlock(memory);
        if SetClipboardData(format, Some(HANDLE(memory.0))).is_err() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        true
    }
}

fn effect_format() -> u32 {
    unsafe { RegisterClipboardFormatW(w!("Preferred DropEffect")) }
}

pub fn put_files(paths: &[String], cut: bool, owner: isize) -> bool {
    let header = DROPFILES {
        pFiles: size_of::<DROPFILES>() as u32,
        fWide: true.into(),
        ..Default::default()
    };
    let mut bytes = unsafe {
        std::slice::from_raw_parts(&header as *const DROPFILES as *const u8, size_of::<DROPFILES>())
    }
    .to_vec();
    for path in paths {
        bytes.extend(path.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes));
    }
    bytes.extend([0, 0]);
    let Some(_open) = Clipboard::open(owner) else { return false };
    let effect = if cut { MOVE } else { COPY_OR_LINK };
    unsafe { EmptyClipboard() }.is_ok()
        && place(FILES, &bytes)
        && place(effect_format(), &effect.to_le_bytes())
}

pub fn get_files(owner: isize) -> Option<(Vec<String>, bool)> {
    let _open = Clipboard::open(owner)?;
    unsafe {
        let drop = HDROP(GetClipboardData(FILES).ok()?.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        let paths: Vec<String> = (0..count)
            .map(|i| {
                let length = DragQueryFileW(drop, i, None) as usize;
                let mut buffer = vec![0u16; length + 1];
                DragQueryFileW(drop, i, Some(&mut buffer));
                String::from_utf16_lossy(&buffer[..length])
            })
            .collect();
        let effect = GetClipboardData(effect_format()).ok().and_then(|data| {
            let memory = HGLOBAL(data.0);
            let source = GlobalLock(memory) as *const u8;
            if source.is_null() || GlobalSize(memory) < 4 {
                return None;
            }
            let mut bytes = [0u8; 4];
            std::ptr::copy_nonoverlapping(source, bytes.as_mut_ptr(), 4);
            let _ = GlobalUnlock(memory);
            Some(u32::from_le_bytes(bytes))
        });
        let cut = effect.is_some_and(|effect| effect & MOVE != 0 && effect & 1 == 0);
        (!paths.is_empty()).then_some((paths, cut))
    }
}

pub fn clear_files(owner: isize) {
    if let Some(_open) = Clipboard::open(owner) {
        let _ = unsafe { EmptyClipboard() };
    }
}

pub fn has_files() -> bool {
    unsafe { IsClipboardFormatAvailable(FILES) }.is_ok()
}

pub fn clipboard_turn() -> u32 {
    unsafe { GetClipboardSequenceNumber() }
}

pub fn properties(paths: &[String], owner: isize) {
    if paths.is_empty() {
        return;
    }
    let paths = paths.to_vec();
    on_host(move || unsafe {
        if paths.len() == 1 {
            let _ = SHObjectProperties(
                Some(HWND(owner as *mut _)),
                SHOP_FILEPATH,
                &HSTRING::from(&paths[0]),
                PCWSTR::null(),
            );
            return;
        }
        let mut lists: Vec<*mut ITEMIDLIST> = Vec::new();
        for path in &paths {
            let mut list = std::ptr::null_mut();
            if SHParseDisplayName(&HSTRING::from(path), None, &mut list, 0, None).is_ok() {
                lists.push(list);
            }
        }
        if lists.is_empty() {
            return;
        }
        let borrowed: Vec<*const ITEMIDLIST> = lists.iter().map(|list| list.cast_const()).collect();
        let items = SHCreateShellItemArrayFromIDLists(&borrowed);
        for list in lists {
            CoTaskMemFree(Some(list as *const _));
        }
        if let Ok(data) = items.and_then(|items| items.BindToHandler::<_, IDataObject>(None, &BHID_DataObject)) {
            let _ = SHMultiFileProperties(&data, 0);
        }
    });
}

pub struct Watch(isize);

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = unsafe { SetEvent(HANDLE(self.0 as *mut _)) };
    }
}

pub fn watch(folder: &str, changed: impl Fn() + Send + 'static) -> Option<Watch> {
    let root: String = folder.chars().take(3).collect();
    if !root.ends_with(":\\") || unsafe { GetDriveTypeW(&HSTRING::from(root)) } != FIXED {
        return None;
    }
    let stop = unsafe { CreateEventW(None, true, false, None) }.ok()?;
    let wanted = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_SIZE;
    let news = unsafe { FindFirstChangeNotificationW(&HSTRING::from(folder), false, wanted) };
    let Ok(news) = news else {
        let _ = unsafe { CloseHandle(stop) };
        return None;
    };
    let (stop_value, news_value) = (stop.0 as isize, news.0 as isize);
    std::thread::spawn(move || {
        let (stop, news) = (HANDLE(stop_value as *mut _), HANDLE(news_value as *mut _));
        unsafe {
            while WaitForMultipleObjects(&[stop, news], false, INFINITE).0 == WAIT_OBJECT_0.0 + 1 {
                changed();
                if FindNextChangeNotification(news).is_err() {
                    break;
                }
            }
            let _ = FindCloseChangeNotification(news);
            WaitForMultipleObjects(&[stop], false, INFINITE);
            let _ = CloseHandle(stop);
        }
    });
    Some(Watch(stop_value))
}
