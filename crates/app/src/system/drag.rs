use super::windows::finish_messages;
use super::{Held, Visit};
use std::cell::RefCell;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use windows::core::{implement, Ref, Result, HSTRING};
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CoCreateInstance, CoTaskMemFree, IDataObject, CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC,
    TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    IDropSource, IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop,
    ReleaseStgMedium, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
use windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture;
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    BHID_DataObject, CLSID_DragDropHelper, DragQueryFileW, IDropTargetHelper,
    SHCreateShellItemArrayFromIDLists, SHDoDragDrop, SHParseDisplayName, HDROP,
};

const FILES: u16 = 15;
const COPY: u32 = 1;
const MOVE: u32 = 2;

static ANSWER: AtomicU32 = AtomicU32::new(0);

type Teller = Box<dyn Fn(Visit)>;

#[implement(IDropTarget, Agile = false)]
struct Target {
    window: HWND,
    tell: Teller,
    paths: RefCell<Arc<Vec<String>>>,
    helper: Option<IDropTargetHelper>,
    waiting: Arc<AtomicBool>,
}

fn paths_in(data: &IDataObject) -> Vec<String> {
    let format = FORMATETC {
        cfFormat: FILES,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    };
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else {
            return Vec::new();
        };
        let drop = HDROP(medium.u.hGlobal.0);
        let count = DragQueryFileW(drop, u32::MAX, None);
        let paths = (0..count)
            .map(|i| {
                let length = DragQueryFileW(drop, i, None) as usize;
                let mut buffer = vec![0u16; length + 1];
                DragQueryFileW(drop, i, Some(&mut buffer));
                String::from_utf16_lossy(&buffer[..length])
            })
            .collect();
        ReleaseStgMedium(&mut medium);
        paths
    }
}

impl Target {
    fn client(&self, point: &POINTL) -> (i32, i32) {
        let mut point = POINT { x: point.x, y: point.y };
        let _ = unsafe { ScreenToClient(self.window, &mut point) };
        (point.x, point.y)
    }

    fn held(keys: MODIFIERKEYS_FLAGS, allowed: DROPEFFECT) -> Held {
        Held {
            control: keys.0 & MK_CONTROL.0 != 0,
            shift: keys.0 & MK_SHIFT.0 != 0,
            allowed: allowed.0 & (COPY | MOVE),
        }
    }

    fn over(&self, keys: MODIFIERKEYS_FLAGS, point: &POINTL, allowed: DROPEFFECT) -> DROPEFFECT {
        let paths = self.paths.borrow().clone();
        if paths.is_empty() {
            return DROPEFFECT_NONE;
        }
        if !self.waiting.swap(true, Ordering::Relaxed) {
            let (x, y) = self.client(point);
            (self.tell)(Visit::Over {
                paths,
                x,
                y,
                held: Self::held(keys, allowed),
            });
        }
        DROPEFFECT(ANSWER.load(Ordering::Relaxed))
    }
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        ANSWER.store(0, Ordering::Relaxed);
        self.waiting.store(false, Ordering::Relaxed);
        *self.paths.borrow_mut() = Arc::new(data.as_ref().map(paths_in).unwrap_or_default());
        unsafe {
            *effect = self.over(keys, point, *effect);
            if let (Some(helper), Some(data)) = (&self.helper, data.as_ref()) {
                let _ = helper.DragEnter(self.window, data, &POINT { x: point.x, y: point.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, point: &POINTL, effect: *mut DROPEFFECT) -> Result<()> {
        unsafe {
            *effect = self.over(keys, point, *effect);
            if let Some(helper) = &self.helper {
                let _ = helper.DragOver(&POINT { x: point.x, y: point.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> Result<()> {
        if let Some(helper) = &self.helper {
            let _ = unsafe { helper.DragLeave() };
        }
        *self.paths.borrow_mut() = Arc::default();
        (self.tell)(Visit::Leave);
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        point: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> Result<()> {
        let answer = ANSWER.load(Ordering::Relaxed);
        let paths = self.paths.replace(Arc::default());
        let (x, y) = self.client(point);
        unsafe {
            let allowed = *effect;
            if let (Some(helper), Some(data)) = (&self.helper, data.as_ref()) {
                let _ = helper.Drop(data, &POINT { x: point.x, y: point.y }, DROPEFFECT(answer));
            }
            *effect = if answer == COPY { DROPEFFECT_COPY } else { DROPEFFECT_NONE };
            if paths.is_empty() {
                (self.tell)(Visit::Leave);
            } else {
                (self.tell)(Visit::Drop {
                    paths,
                    x,
                    y,
                    held: Target::held(keys, allowed),
                });
            }
        }
        Ok(())
    }
}

pub fn answer_drag(effect: u32) {
    ANSWER.store(effect, Ordering::Relaxed);
}

pub fn accept_drags(owner: isize, tell: impl Fn(Visit) + 'static) {
    let waiting = Arc::new(AtomicBool::new(false));
    let window = HWND(owner as *mut _);
    unsafe {
        let helper = CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok();
        let target: IDropTarget = Target {
            window,
            tell: Box::new(tell),
            paths: RefCell::default(),
            helper,
            waiting: waiting.clone(),
        }
        .into();
        let _ = RegisterDragDrop(window, &target);
    }
    WAITING.with(|slot| *slot.borrow_mut() = Some(waiting));
}

thread_local! {
    static WAITING: RefCell<Option<Arc<AtomicBool>>> = const { RefCell::new(None) };
}

pub fn drag_heard() {
    WAITING.with(|slot| {
        if let Some(waiting) = slot.borrow().as_ref() {
            waiting.store(false, Ordering::Relaxed);
        }
    });
}

fn carry(paths: &[String], allowed: u32, owner: HWND) -> Result<()> {
    unsafe {
        let mut lists: Vec<*mut ITEMIDLIST> = Vec::new();
        for path in paths {
            let mut list = std::ptr::null_mut();
            if SHParseDisplayName(&HSTRING::from(path), None, &mut list, 0, None).is_ok() {
                lists.push(list);
            }
        }
        let borrowed: Vec<*const ITEMIDLIST> = lists.iter().map(|list| list.cast_const()).collect();
        let items = SHCreateShellItemArrayFromIDLists(&borrowed);
        for list in lists {
            CoTaskMemFree(Some(list as *const _));
        }
        let data: IDataObject = items?.BindToHandler(None, &BHID_DataObject)?;
        SHDoDragDrop(Some(owner), &data, None::<&IDropSource>, DROPEFFECT(allowed))?;
    }
    Ok(())
}

pub fn begin_drag(paths: &[String], allowed: u32, owner: isize, done: impl FnOnce() + Send + 'static) -> bool {
    let paths = paths.to_vec();
    let window = unsafe { GetCurrentThreadId() };
    let _ = unsafe { ReleaseCapture() };
    std::thread::spawn(move || {
        unsafe {
            let ready = OleInitialize(None).is_ok();
            finish_messages();
            let own = GetCurrentThreadId();
            let joined = AttachThreadInput(own, window, true).as_bool();
            let _ = carry(&paths, allowed, HWND(owner as *mut _));
            if joined {
                let _ = AttachThreadInput(own, window, false);
            }
            finish_messages();
            if ready {
                OleUninitialize();
            }
        }
        done();
    });
    true
}

pub fn prepare_window() {
    let _ = unsafe { OleInitialize(None) };
}
