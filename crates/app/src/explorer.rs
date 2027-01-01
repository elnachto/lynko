mod drags;
mod views;

use crate::address;
use crate::archive::{self, ArchiveFormat, CompressLevel, JobControl, ZipOutcome, ZipProgress};
use crate::batch_rename::{self, BatchInput, BatchOptions, CaseMode, ConflictKind, NumberPosition};
use crate::engine::{Ask, Engine};
use crate::extract::{self, ConflictChoice, ExtractMode, ExtractOutcome, ExtractProgress};
use crate::folder::{self, Entry, Sort, State};
use crate::games::{self, GameCache, GameEntry, GamesWatcher};
use crate::guard;
use crate::layout::{self, Group};
use crate::names::{Name, Names};
use crate::pictures::{self, Key, Pictures};
use crate::quicklook::{self, PreviewContent};
use crate::saves::{self, BackupKind, BackupOutcome, BackupRecord, GameSaveStore, SaveConfidence, SaveFolder};
use crate::settings::{self, Settings, WindowPos, WindowSize};
use crate::system::{self, Drive, Picture, TaskbarState};
use crate::theme::{self, Themes, Tone};
use crate::work::{self, Change, Job, Outcome};
use crate::{AppEntry, AppWindow, BatchActionChip, BatchRenameRow, BatchRenameWindow, CodeLine, CodeSpan, CompressOptionsWindow, CompressProgressWindow, DriveInfo, ExtractConflictWindow, ExtractPasswordWindow, ExtractRatioWindow, Fact, GameMenuState, Item, Line, Look, Nav, PanelAction, Place, PreviewRow, QuickLookWindow, SaveMenuState, Say, ShellEntry, Shift, Shortcut, TabInfo, ThemeInfo, ToneInfo};
use slint::platform::{Key as Pressed, WindowEvent};
use slint::{Color, ComponentHandle, Image, Model, ModelNotify, ModelRc, ModelTracker, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

const HOME: &str = "";
const COMPUTER: &str = ":computer";
const GAMES: &str = ":games";
const GAME_SAVES: &str = ":games-saves:";
const DELETED: &str = ":deleted";
const SPACE: &str = ":space";
const FOUND: &str = ":found:";
const SEARCH: &str = ":search:";
const BY_RELEVANCE: i32 = 4;
const STEP: f32 = 24.0;
const LOGO: &str = include_str!("../../../docs/logo.svg");
const SORTS: [Sort; 4] = [Sort::Name, Sort::Modified, Sort::Kind, Sort::Size];

thread_local! {
    static EXPLORER: RefCell<Option<Rc<Explorer>>> = const { RefCell::new(None) };
}

struct Known {
    name: String,
    path: String,
    icon: &'static str,
}

struct Tab {
    id: i32,
    past: Vec<String>,
    position: usize,
}

impl Tab {
    fn new(id: i32, location: &str) -> Self {
        Self {
            id,
            past: vec![location.to_string()],
            position: 0,
        }
    }

    fn location(&self) -> &str {
        &self.past[self.position]
    }
}

struct Items {
    entries: RefCell<Vec<Entry>>,
    order: RefCell<Vec<usize>>,
    marked: RefCell<BTreeSet<usize>>,
    notify: ModelNotify,
}

impl Items {
    fn entry(&self, row: usize) -> Option<Entry> {
        let entry = *self.order.borrow().get(row)?;
        self.entries.borrow().get(entry).cloned()
    }

    fn mark(&self, rows: BTreeSet<usize>) {
        let before = self.marked.replace(rows);
        let changed: Vec<usize> = before.symmetric_difference(&self.marked.borrow()).copied().collect();
        for row in changed {
            self.notify.row_changed(row);
        }
    }

    fn marked_entries(&self) -> Vec<Entry> {
        let marked = self.marked.borrow();
        marked.iter().filter_map(|row| self.entry(*row)).collect()
    }
}

struct Rows(Rc<Items>);

impl Model for Rows {
    type Data = Item;

    fn row_count(&self) -> usize {
        self.0.order.borrow().len()
    }

    fn row_data(&self, row: usize) -> Option<Item> {
        let entry = self.0.entry(row)?;
        let marked = self.0.marked.borrow().contains(&row);
        current(|explorer| explorer.item(&entry, marked))
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.0.notify
    }
}

struct PreloadedMenu {
    paths: Vec<String>,
    folder: String,
    extended: bool,
    cache_key: MenuCacheKey,
    location: system::MenuLocation,
    cache_gen: u64,
    session: system::ShellMenuSession,
    items: Option<Vec<system::ShellItem>>,
    session_id: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SessionRoute {
    Preload,
    Active,
    Drop,
}

#[derive(Default)]
struct MenuSessionRouter {
    next_id: u64,
    active_id: u64,
    preload_id: u64,
}

impl MenuSessionRouter {
    fn alloc(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1).max(1);
        self.next_id
    }

    fn start_preload(&mut self) -> u64 {
        let id = self.alloc();
        self.preload_id = id;
        id
    }

    fn clear_preload(&mut self) {
        self.preload_id = 0;
    }

    fn adopt_preload(&mut self, id: u64) {
        if self.preload_id == id {
            self.preload_id = 0;
        }
        self.active_id = id;
    }

    fn start_active(&mut self) -> u64 {
        let id = self.alloc();
        self.active_id = id;
        id
    }

    fn clear_active(&mut self) {
        self.active_id = 0;
    }

    fn active(&self) -> u64 {
        self.active_id
    }

    fn route(&self, session_id: u64) -> SessionRoute {
        if session_id == 0 {
            return SessionRoute::Drop;
        }
        if self.preload_id == session_id {
            SessionRoute::Preload
        } else if self.active_id == session_id {
            SessionRoute::Active
        } else {
            SessionRoute::Drop
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum MenuItemKind {
    Background,
    Drive,
    Folder,
    File { ext: String, perceived: String },
    Multi { all_folders: bool, same_ext: Option<(String, String)> },
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct MenuCacheKey {
    kind: MenuItemKind,
    extended: bool,
    icon_px: u32,
    dark: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LocationScope {
    VolumeAndSyncRoot,
    ParentFolder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FastClickMatch {
    Found(u32),
    Missing,
    Ambiguous,
}

#[derive(Clone)]
struct CachedMenu {
    items: Vec<system::ShellItem>,
    submenus: HashMap<String, Vec<system::ShellItem>>,
    location: system::MenuLocation,
}

enum PendingShellAction {
    Invoke {
        identity: String,
    },
    InvokeSub {
        parent_identity: String,
        child_identity: String,
    },
    Expand {
        parent_identity: String,
        display_index: u32,
    },
}

struct CompressOptionsState {
    window: CompressOptionsWindow,
    paths: Vec<String>,
    placed: bool,
    user_moved: bool,
}

struct CompressJobState {
    window: CompressProgressWindow,
    kind: &'static str,
    extracting: bool,
    dest: String,
    target_path: Option<String>,
    base_heading: String,
    full_heading: String,
    control: Arc<JobControl>,
    active_elapsed: Duration,
    resumed_at: Option<Instant>,
    samples: VecDeque<(Instant, u64)>,
    speed_history: VecDeque<f64>,
    avg_speed_ema: Option<f64>,
    eta_ema: Option<f64>,
    eta_samples: u32,
    last_done: u64,
    last_total: u64,
    last_written: u64,
    calculating: bool,
    paused: bool,
    finished: bool,
    failed: bool,
    hovered: bool,
    placed: bool,
    user_moved: bool,
    auto_close: slint::Timer,
    elapsed_timer: slint::Timer,
}

impl CompressJobState {
    fn elapsed(&self) -> Duration {
        self.active_elapsed + self.resumed_at.map_or(Duration::ZERO, |t| t.elapsed())
    }
}

enum ExtractDialogState {
    Conflict {
        window: ExtractConflictWindow,
        reply: Option<std::sync::mpsc::Sender<(ConflictChoice, bool)>>,
    },
    Password {
        window: ExtractPasswordWindow,
        reply: Option<std::sync::mpsc::Sender<Option<String>>>,
    },
    Ratio {
        window: ExtractRatioWindow,
        reply: Option<std::sync::mpsc::Sender<bool>>,
    },
}

#[derive(Default)]
struct GameSavesPage {
    game_id: String,
    loading: bool,
    turn: u64,
    saves: Vec<(SaveFolder, i64, Option<u64>)>,
    backups: Vec<BackupRecord>,
    mod_targets: Vec<String>,
    mod_calc_stop: Arc<AtomicBool>,
    mod_include_whole: bool,
    restore_path: Option<String>,
    open_mod_confirm_after_load: bool,
}

struct QuickLookState {
    window: QuickLookWindow,
    row: usize,
    entry: Entry,
    turn: u64,
    placed: bool,
    user_resized: bool,
    pending_saved_size: Option<WindowSize>,
    last_dpi: u32,
    opened_at: Instant,
    details_open: bool,
    open_with_open: bool,
    choosing_app: bool,
    open_with_turn: u64,
    open_with_ext: String,
    open_with_ids: Vec<String>,
    path_copied_timer: slint::Timer,
    programmatic_until: Option<Instant>,
    box_rect: (f32, f32, f32, f32),
    settle_timer: slint::Timer,
    folder_size_stop: Arc<AtomicBool>,
    host: Option<system::PreviewHost>,
    host_timeout: slint::Timer,
}

struct DetailsPreviewState {
    turn: u64,
    pending_path: Option<String>,
    loaded_path: Option<String>,
    entry: Option<Entry>,
    settle_timer: slint::Timer,
    folder_size_stop: Arc<AtomicBool>,
    host: Option<system::PreviewHost>,
    host_timeout: slint::Timer,
    box_rect: (f32, f32, f32, f32),
    panel_top: f32,
    hint_bumped: bool,
}

impl Default for DetailsPreviewState {
    fn default() -> Self {
        Self {
            turn: 0,
            pending_path: None,
            loaded_path: None,
            entry: None,
            settle_timer: slint::Timer::default(),
            folder_size_stop: Arc::new(AtomicBool::new(false)),
            host: None,
            host_timeout: slint::Timer::default(),
            box_rect: (0.0, 0.0, 0.0, 0.0),
            panel_top: 0.0,
            hint_bumped: false,
        }
    }
}

struct BatchRenameState {
    window: BatchRenameWindow,
    inputs: Vec<BatchInput>,
    placed: bool,
}

struct CachedMenuIcon {
    image: Image,
    outlined: bool,
}

type ShellIconCacheKey = (u64, u32, u32, [u8; 3], [u8; 3], [u8; 3], bool);

struct PendingMenuOpen {
    session_id: u64,
    x: f32,
    y: f32,
    by_key: bool,
}

struct Explorer {
    window: slint::Weak<AppWindow>,
    items: Rc<Items>,
    settings: RefCell<Settings>,
    themes: RefCell<Themes>,
    pictures: RefCell<Pictures>,
    names: RefCell<Names>,
    links: RefCell<HashMap<(String, i64), Option<system::ShortcutTarget>>>,
    waiting_links: RefCell<HashSet<(String, i64)>>,
    folder_sizes: RefCell<folder::FolderSizes>,
    games: RefCell<Vec<GameEntry>>,
    games_watcher: RefCell<Option<GamesWatcher>>,
    games_size_stop: RefCell<Arc<AtomicBool>>,
    games_turn: Cell<u64>,
    game_launcher: RefCell<String>,
    game_icons: RefCell<HashMap<(String, u32), Option<Image>>>,
    game_icons_pending: RefCell<HashSet<(String, u32)>>,
    save_store: RefCell<GameSaveStore>,
    game_saves: RefCell<BTreeMap<String, Vec<SaveFolder>>>,
    game_saves_turn: Cell<u64>,
    game_saves_page: RefCell<GameSavesPage>,
    quick_look_win: RefCell<Option<QuickLookState>>,
    details_preview: RefCell<DetailsPreviewState>,
    batch_rename_win: RefCell<Option<BatchRenameState>>,
    space_opened: Cell<bool>,
    size_stop: RefCell<Arc<AtomicBool>>,
    measuring: Cell<bool>,
    working: Cell<usize>,
    known: Vec<Known>,
    drives: RefCell<Vec<Drive>>,
    tabs: RefCell<Vec<Tab>>,
    tab: Cell<usize>,
    strip: Rc<VecModel<TabInfo>>,
    last_id: Cell<i32>,
    closed: RefCell<Vec<(Vec<String>, usize)>>,
    anchor: Cell<usize>,
    base: RefCell<BTreeSet<usize>>,
    letters: RefCell<(String, Option<Instant>)>,
    turn: Cell<u64>,
    arrived: Cell<u64>,
    wanted: RefCell<HashSet<String>>,
    undos: RefCell<Vec<(String, Job)>>,
    cut: RefCell<HashSet<String>>,
    clipboard: Cell<u32>,
    naming: RefCell<Option<String>>,
    typed_name: RefCell<Option<String>>,
    keep_filter: RefCell<Option<String>>,
    focused_at: Cell<Instant>,
    lost: Cell<usize>,
    shown: RefCell<String>,
    groups: RefCell<Vec<Group>>,
    motion: RefCell<layout::Motion>,
    plan: Cell<i32>,
    dragging: RefCell<drags::Dragging>,
    accepting: Cell<bool>,
    name_next: RefCell<Option<String>>,
    notice: RefCell<Option<String>>,
    watch: RefCell<Option<(u64, system::Watch)>>,
    stale: Cell<bool>,
    refresh_on_focus: Cell<bool>,
    open_with_turn: Cell<u64>,
    open_with_ids: RefCell<(String, Vec<String>)>,
    compress_next_id: Cell<u64>,
    compress_jobs: RefCell<HashMap<u64, CompressJobState>>,
    compress_options: RefCell<Option<CompressOptionsState>>,
    archive_cache: RefCell<HashMap<(String, u64, i64), Option<ArchiveFormat>>>,
    extract_dialog: RefCell<Option<ExtractDialogState>>,
    shell_session: RefCell<Option<system::ShellMenuSession>>,
    menu_sessions: RefCell<MenuSessionRouter>,
    shell_raw_items: RefCell<Vec<system::ShellItem>>,
    shell_live_items: RefCell<Vec<system::ShellItem>>,
    shell_sub_cache: RefCell<HashMap<u32, Vec<ShellEntry>>>,
    shell_live_subs: RefCell<HashMap<u32, Vec<system::ShellItem>>>,
    shell_cached_subs: RefCell<HashMap<u32, (String, Vec<system::ShellItem>)>>,
    shell_icon_cache: RefCell<HashMap<ShellIconCacheKey, CachedMenuIcon>>,
    menu_cache: RefCell<HashMap<MenuCacheKey, CachedMenu>>,
    location_dependent: RefCell<HashMap<String, LocationScope>>,
    expected_counts: RefCell<HashMap<MenuItemKind, usize>>,
    menu_cache_gen: Cell<u64>,
    menu_reg_watch: Option<system::MenuRegistryWatch>,
    shell_active_key: RefCell<Option<(MenuCacheKey, u64)>>,
    shell_active_location: RefCell<system::MenuLocation>,
    shell_from_cache: Cell<bool>,
    shell_session_ready: Cell<bool>,
    shell_showing_placeholders: Cell<bool>,
    shell_more_loading: Cell<bool>,
    shell_displayed_main: RefCell<Vec<system::ShellItem>>,
    pending_shell_action: RefCell<Option<PendingShellAction>>,
    pending_invoke_session: Cell<u64>,
    preload_gen: Cell<u64>,
    preload_timer: slint::Timer,
    preload_expire: slint::Timer,
    open_wait_timer: slint::Timer,
    preloaded: RefCell<Option<PreloadedMenu>>,
    pending_open: RefCell<Option<PendingMenuOpen>>,
    permit: RefCell<views::Permit>,
    starting: RefCell<Option<Engine>>,
    savings: RefCell<views::Savings>,
    other_sort: Cell<(i32, bool)>,
    total: Cell<usize>,
    newest: Cell<i64>,
    stamp: Cell<(usize, i64)>,
    asking: Cell<bool>,
    focused: Cell<bool>,
    pulse: slint::Timer,
    dark: Cell<bool>,
    unsaved: Cell<bool>,
    spanish: bool,
}

fn shape(look: &crate::Shaped) -> layout::Shape {
    layout::Shape {
        columns: look.columns.max(1) as usize,
        cell: look.cell.max(1.0),
        head: look.head,
    }
}

fn with_groups<T>(look: &crate::Shaped, empty: T, action: impl FnOnce(&[Group], layout::Shape) -> T) -> T {
    let explorer = EXPLORER.with(|explorer| explorer.borrow().clone());
    match explorer {
        Some(explorer) => action(&explorer.groups.borrow(), shape(look)),
        None => empty,
    }
}

#[track_caller]
fn current<T>(action: impl FnOnce(&Rc<Explorer>) -> T) -> Option<T> {
    let explorer = EXPLORER.with(|explorer| explorer.borrow().clone())?;
    let outer = guard::enter(std::panic::Location::caller());
    let result = action(&explorer);
    guard::leave(outer);
    Some(result)
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(items)).into()
}

fn paint([r, g, b]: [u8; 3]) -> Color {
    Color::from_rgb_u8(r, g, b)
}

fn drive_icon(drive: &Drive) -> &'static str {
    match (drive.removable, drive.system) {
        (true, _) => "usb",
        (_, true) => "drive-system",
        _ => "drive",
    }
}

fn virtual_place(path: &str) -> bool {
    path == HOME || path.starts_with(':')
}

fn open_with_extension(entries: &[Entry]) -> Option<String> {
    if entries.is_empty() || entries.iter().any(|entry| entry.folder || entry.state != State::Here) {
        return None;
    }
    let extension = folder::extension(&entries[0].name);
    if matches!(extension.as_str(), "exe" | "msi" | "lnk" | "com" | "scr" | "pif" | "lynkotheme") {
        return None;
    }
    entries
        .iter()
        .all(|entry| folder::extension(&entry.name) == extension)
        .then_some(extension)
}

fn to_image(picture: Picture) -> Image {
    Image::from_rgba8_premultiplied(slint::SharedPixelBuffer::clone_from_slice(
        &picture.rgba,
        picture.width,
        picture.height,
    ))
}

fn srgb_to_linear(c: f32) -> f32 {
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn relative_luminance(r: f32, g: f32, b: f32) -> f32 {
    0.2126 * srgb_to_linear(r) + 0.7152 * srgb_to_linear(g) + 0.0722 * srgb_to_linear(b)
}

const ICON_OPAQUE_ALPHA: u8 = 24;
const ICON_EDGE_CONTRAST_MIN: f32 = 2.0;
const ICON_EDGE_COLOR_SAT_MIN: f32 = 0.30;
const ICON_EDGE_COLOR_CR_MIN: f32 = 1.4;
const ICON_UNIFORM_SHARE_MIN: f32 = 0.90;
const ICON_MAX_SATURATION: f32 = 0.18;
const ICON_LIGHT_LUM_MIN: f32 = 0.72;
const ICON_DARK_LUM_MAX: f32 = 0.12;
const ICON_CONTENT_CONTRAST_MIN: f32 = 2.5;
const ICON_OUTLINE_ALPHA_LIGHT: f32 = 0.55;
const ICON_OUTLINE_ALPHA_DARK: f32 = 0.65;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum IconTreatment {
    Untouched,
    Tinted,
    Outlined,
}

fn color_rgb(color: Color) -> [u8; 3] {
    [color.red(), color.green(), color.blue()]
}

fn hash_picture(picture: &Picture) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in &picture.rgba {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn analyze_menu_icon(picture: &Picture, menu_bg: Color, dark: bool) -> IconTreatment {
    let w = picture.width as usize;
    let h = picture.height as usize;
    let bg_l = relative_luminance(
        menu_bg.red() as f32 / 255.0,
        menu_bg.green() as f32 / 255.0,
        menu_bg.blue() as f32 / 255.0,
    );
    let mut edge_cr_sum = 0.0f32;
    let mut edge_sat_sum = 0.0f32;
    let mut edge_w = 0.0f32;
    let mut light_w = 0.0f32;
    let mut dark_w = 0.0f32;
    let mut sat_sum = 0.0f32;
    let mut total_w = 0.0f32;
    let mut crs: Vec<f32> = Vec::new();
    let alpha_at = |x: usize, y: usize| -> u8 {
        picture.rgba.get((y * w + x) * 4 + 3).copied().unwrap_or(0)
    };
    for y in 0..h {
        for x in 0..w {
            let idx = (y * w + x) * 4;
            let Some(px) = picture.rgba.get(idx..idx + 4) else { continue };
            let a = px[3];
            if a < ICON_OPAQUE_ALPHA {
                continue;
            }
            let af = a as f32;
            let wt = af / 255.0;
            let ur = (px[0] as f32 / af).min(1.0);
            let ug = (px[1] as f32 / af).min(1.0);
            let ub = (px[2] as f32 / af).min(1.0);
            let lum = relative_luminance(ur, ug, ub);
            let max_c = ur.max(ug).max(ub);
            let min_c = ur.min(ug).min(ub);
            let sat = if max_c > 0.001 { (max_c - min_c) / max_c } else { 0.0 };
            let cr = (lum.max(bg_l) + 0.05) / (lum.min(bg_l) + 0.05);
            total_w += wt;
            sat_sum += sat * wt;
            if lum >= ICON_LIGHT_LUM_MIN && sat <= ICON_MAX_SATURATION {
                light_w += wt;
            }
            if lum <= ICON_DARK_LUM_MAX && sat <= ICON_MAX_SATURATION {
                dark_w += wt;
            }
            crs.push(cr);
            let is_edge = x == 0
                || y == 0
                || x + 1 == w
                || y + 1 == h
                || alpha_at(x - 1, y) < ICON_OPAQUE_ALPHA
                || alpha_at(x + 1, y) < ICON_OPAQUE_ALPHA
                || alpha_at(x, y - 1) < ICON_OPAQUE_ALPHA
                || alpha_at(x, y + 1) < ICON_OPAQUE_ALPHA;
            if is_edge {
                edge_cr_sum += cr * wt;
                edge_sat_sum += sat * wt;
                edge_w += wt;
            }
        }
    }
    if total_w <= 0.0 {
        return IconTreatment::Untouched;
    }
    crs.sort_by(|a, b| a.total_cmp(b));
    let p90_idx = ((crs.len() - 1) as f32 * 0.9).floor() as usize;
    let content_contrast = crs[p90_idx];
    let edge_contrast = if edge_w > 0.0 { edge_cr_sum / edge_w } else { 1.0 };
    let edge_saturation = if edge_w > 0.0 { edge_sat_sum / edge_w } else { 0.0 };
    let light_share = light_w / total_w;
    let dark_share = dark_w / total_w;
    let saturation = sat_sum / total_w;
    let edge_clear = edge_contrast >= ICON_EDGE_CONTRAST_MIN
        || (edge_saturation >= ICON_EDGE_COLOR_SAT_MIN && edge_contrast >= ICON_EDGE_COLOR_CR_MIN);
    let uniform_share = if dark { dark_share } else { light_share };
    if edge_clear {
        IconTreatment::Untouched
    } else if uniform_share >= ICON_UNIFORM_SHARE_MIN && saturation <= ICON_MAX_SATURATION {
        IconTreatment::Tinted
    } else if content_contrast >= ICON_CONTENT_CONTRAST_MIN {
        IconTreatment::Outlined
    } else {
        IconTreatment::Tinted
    }
}

fn tint_menu_icon(picture: &Picture, ink: Color) -> Picture {
    let mut rgba = vec![0u8; picture.rgba.len()];
    let tr = ink.red() as f32;
    let tg = ink.green() as f32;
    let tb = ink.blue() as f32;
    for (src, dst) in picture.rgba.chunks_exact(4).zip(rgba.chunks_exact_mut(4)) {
        let a = src[3];
        if a == 0 {
            continue;
        }
        let af = a as f32 / 255.0;
        dst[0] = (tr * af).round().clamp(0.0, a as f32) as u8;
        dst[1] = (tg * af).round().clamp(0.0, a as f32) as u8;
        dst[2] = (tb * af).round().clamp(0.0, a as f32) as u8;
        dst[3] = a;
    }
    Picture {
        width: picture.width,
        height: picture.height,
        rgba,
    }
}

fn outline_menu_icon(picture: &Picture, border: Color, alpha_scale: f32) -> Picture {
    let sw = picture.width as usize;
    let sh = picture.height as usize;
    let dw = sw + 2;
    let dh = sh + 2;
    let mut rgba = vec![0u8; dw * dh * 4];
    let src_at = |ix: isize, iy: isize| -> [u8; 4] {
        if ix < 0 || iy < 0 || ix >= sw as isize || iy >= sh as isize {
            return [0, 0, 0, 0];
        }
        let o = (iy as usize * sw + ix as usize) * 4;
        [
            picture.rgba[o],
            picture.rgba[o + 1],
            picture.rgba[o + 2],
            picture.rgba[o + 3],
        ]
    };
    let br = border.red() as f32;
    let bg = border.green() as f32;
    let bb = border.blue() as f32;
    for dy in 0..dh {
        let iy = dy as isize - 1;
        for dx in 0..dw {
            let ix = dx as isize - 1;
            let src = src_at(ix, iy);
            let sa = src[3] as f32 / 255.0;
            let mut nb = 0.0f32;
            for (ox, oy, weight) in [
                (-1, 0, 1.0f32),
                (1, 0, 1.0),
                (0, -1, 1.0),
                (0, 1, 1.0),
                (-1, -1, 0.5),
                (1, -1, 0.5),
                (-1, 1, 0.5),
                (1, 1, 0.5),
            ] {
                let na = src_at(ix + ox, iy + oy)[3] as f32 / 255.0;
                nb = nb.max(na * weight);
            }
            let oa = (nb * alpha_scale).clamp(0.0, 1.0);
            let inv_sa = 1.0 - sa;
            let out_a = (sa + oa * inv_sa).clamp(0.0, 1.0);
            let out_r = (src[0] as f32 + br * oa * inv_sa).round().clamp(0.0, 255.0) as u8;
            let out_g = (src[1] as f32 + bg * oa * inv_sa).round().clamp(0.0, 255.0) as u8;
            let out_b = (src[2] as f32 + bb * oa * inv_sa).round().clamp(0.0, 255.0) as u8;
            let out_a_u8 = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
            let dst = (dy * dw + dx) * 4;
            rgba[dst] = out_r.min(out_a_u8);
            rgba[dst + 1] = out_g.min(out_a_u8);
            rgba[dst + 2] = out_b.min(out_a_u8);
            rgba[dst + 3] = out_a_u8;
        }
    }
    Picture {
        width: dw as u32,
        height: dh as u32,
        rgba,
    }
}

fn process_menu_icon(
    picture: &Picture,
    menu_bg: Color,
    ink: Color,
    border: Color,
    dark: bool,
) -> (Picture, IconTreatment) {
    let treatment = analyze_menu_icon(picture, menu_bg, dark);
    let out = match treatment {
        IconTreatment::Untouched => picture.clone(),
        IconTreatment::Tinted => tint_menu_icon(picture, ink),
        IconTreatment::Outlined => {
            let alpha = if dark { ICON_OUTLINE_ALPHA_DARK } else { ICON_OUTLINE_ALPHA_LIGHT };
            outline_menu_icon(picture, border, alpha)
        }
    };
    (out, treatment)
}

fn partition_shell_items(
    items: &[system::ShellItem],
    pins: &BTreeMap<String, bool>,
) -> (Vec<usize>, Vec<usize>) {
    let mut main_raw = Vec::new();
    let mut more_raw = Vec::new();
    let mut last_bucket_main = true;
    for (idx, item) in items.iter().enumerate() {
        if item.separator {
            if last_bucket_main {
                main_raw.push(idx);
            } else {
                more_raw.push(idx);
            }
            continue;
        }
        let in_main = if !item.pin_id.is_empty() {
            pins.get(&item.pin_id).copied().unwrap_or(item.modern)
        } else {
            item.modern
        };
        last_bucket_main = in_main;
        if in_main {
            main_raw.push(idx);
        } else {
            more_raw.push(idx);
        }
    }
    let clean = |indices: Vec<usize>| -> Vec<usize> {
        let mut out: Vec<usize> = Vec::new();
        for idx in indices {
            if items[idx].separator {
                if !out.is_empty() && !items[*out.last().unwrap_or(&0)].separator {
                    out.push(idx);
                }
            } else {
                out.push(idx);
            }
        }
        while out.last().is_some_and(|&idx| items[idx].separator) {
            out.pop();
        }
        out
    };
    (clean(main_raw), clean(more_raw))
}

fn is_drive_root(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() == 2 || (bytes.len() == 3 && (bytes[2] == b'\\' || bytes[2] == b'/')))
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
}

fn classify_menu_kind(
    paths: &[String],
    is_dir: impl Fn(&str) -> bool,
    perceived: impl Fn(&str) -> String,
) -> MenuItemKind {
    if paths.is_empty() {
        return MenuItemKind::Background;
    }
    if paths.len() == 1 {
        let first = &paths[0];
        if is_drive_root(first) {
            return MenuItemKind::Drive;
        }
        if is_dir(first) {
            return MenuItemKind::Folder;
        }
        let ext = folder::extension(first).to_ascii_lowercase();
        let kind = if ext.is_empty() { String::new() } else { perceived(&ext) };
        return MenuItemKind::File { ext, perceived: kind };
    }
    let mut dirs = 0usize;
    let mut files = 0usize;
    let mut shared_ext: Option<Option<String>> = None;
    for path in paths {
        if is_dir(path) {
            dirs += 1;
        } else {
            files += 1;
            let ext = folder::extension(path).to_ascii_lowercase();
            let cur = (!ext.is_empty()).then_some(ext);
            shared_ext = match shared_ext {
                None => Some(cur),
                Some(prev) if prev == cur => Some(prev),
                Some(_) => Some(None),
            };
        }
    }
    if dirs > 0 && files == 0 {
        MenuItemKind::Multi {
            all_folders: true,
            same_ext: None,
        }
    } else if files > 0 && dirs == 0 {
        let same_ext = shared_ext.flatten().map(|ext| {
            let kind = perceived(&ext);
            (ext, kind)
        });
        MenuItemKind::Multi {
            all_folders: false,
            same_ext,
        }
    } else {
        MenuItemKind::Multi {
            all_folders: false,
            same_ext: None,
        }
    }
}

fn shell_item_key(item: &system::ShellItem) -> String {
    if !item.pin_id.is_empty() {
        item.pin_id.clone()
    } else {
        format!("text:{}", item.text.to_lowercase())
    }
}

fn merge_timed_out_items(
    previous: &[system::ShellItem],
    mut fresh: Vec<system::ShellItem>,
    timed_out: &[String],
) -> Vec<system::ShellItem> {
    if timed_out.is_empty() || previous.is_empty() {
        return fresh;
    }
    let timed: HashSet<&str> = timed_out.iter().map(String::as_str).collect();
    let present: HashSet<String> = fresh
        .iter()
        .filter(|item| !item.pin_id.is_empty())
        .map(|item| item.pin_id.clone())
        .collect();
    let mut kept_modern = Vec::new();
    let mut kept_classic = Vec::new();
    for item in previous {
        if !item.pin_id.is_empty() && timed.contains(item.pin_id.as_str()) && !present.contains(&item.pin_id) {
            if item.modern {
                kept_modern.push(item.clone());
            } else {
                kept_classic.push(item.clone());
            }
        }
    }
    if !kept_modern.is_empty() {
        let insert_at = fresh.iter().position(|item| !item.modern).unwrap_or(fresh.len());
        fresh.splice(insert_at..insert_at, kept_modern);
    }
    fresh.extend(kept_classic);
    fresh
}

fn merge_late_items(current: &mut Vec<system::ShellItem>, late: Vec<system::ShellItem>) -> bool {
    let mut changed = false;
    for item in late {
        if !item.pin_id.is_empty() {
            if let Some(pos) = current.iter().position(|existing| existing.pin_id == item.pin_id) {
                current[pos] = item;
                changed = true;
                continue;
            }
        }
        if item.modern {
            let insert_at = current.iter().position(|existing| !existing.modern).unwrap_or(current.len());
            current.insert(insert_at, item);
        } else {
            current.push(item);
        }
        changed = true;
    }
    changed
}

fn row_height_units(items: &[system::ShellItem]) -> usize {
    items.iter().map(|item| if item.separator { 9 } else { 33 }).sum()
}

fn same_shell_row(a: &system::ShellItem, b: &system::ShellItem) -> bool {
    a.separator == b.separator && (a.separator || shell_item_key(a) == shell_item_key(b))
}

fn can_update_menu_in_place(
    old_main: &[system::ShellItem],
    new_main: &[system::ShellItem],
    hover_index: i32,
    fits_below: bool,
) -> bool {
    if hover_index <= -2 {
        return true;
    }
    let same_height = row_height_units(old_main) == row_height_units(new_main);
    if same_height {
        if hover_index < 0 || hover_index as usize >= old_main.len() {
            return true;
        }
        let idx = hover_index as usize;
        return idx < new_main.len()
            && same_shell_row(&old_main[idx], &new_main[idx])
            && row_height_units(&old_main[..idx]) == row_height_units(&new_main[..idx]);
    }
    if !fits_below {
        return false;
    }
    if hover_index == -1 {
        return true;
    }
    if hover_index >= 0 && (hover_index as usize) < old_main.len() {
        let idx = hover_index as usize;
        return idx < new_main.len() && (0..=idx).all(|i| same_shell_row(&old_main[i], &new_main[i]));
    }
    false
}

fn placeholder_shell_entries(count: usize) -> Vec<ShellEntry> {
    (0..count)
        .map(|_| placeholder_shell_entry())
        .collect()
}

fn placeholder_shell_entry() -> ShellEntry {
    ShellEntry {
        id: 0,
        index: -1,
        text: Default::default(),
        icon: Image::default(),
        has_icon: false,
        icon_extra: 0.0,
        builtin_shape: Default::default(),
        enabled: false,
        submenu: false,
        separator: false,
        pin_id: Default::default(),
        pinned: false,
        loading: true,
    }
}

fn same_volume_and_sync_root(a: &system::MenuLocation, b: &system::MenuLocation) -> bool {
    !a.volume.is_empty()
        && a.volume == b.volume
        && a.drive_type == b.drive_type
        && a.sync_root_id == b.sync_root_id
        && a.sfgao == b.sfgao
        && a.cloud_attrs == b.cloud_attrs
}

fn same_parent_location(a: &system::MenuLocation, b: &system::MenuLocation) -> bool {
    !a.parent.is_empty()
        && a.parent == b.parent
        && a.sfgao == b.sfgao
        && a.cloud_attrs == b.cloud_attrs
}

fn location_matches(
    cached: &system::MenuLocation,
    current: &system::MenuLocation,
    scope: LocationScope,
) -> bool {
    match scope {
        LocationScope::VolumeAndSyncRoot => {
            same_parent_location(cached, current) || same_volume_and_sync_root(cached, current)
        }
        LocationScope::ParentFolder => same_parent_location(cached, current),
    }
}

fn item_icon_fingerprint(item: &system::ShellItem) -> (u64, u32, u32, &str) {
    match &item.icon {
        Some(pic) => (hash_picture(pic), pic.width, pic.height, item.builtin_shape.as_str()),
        None => (0, 0, 0, item.builtin_shape.as_str()),
    }
}

fn record_location_differences(
    prev_loc: &system::MenuLocation,
    prev_items: &[system::ShellItem],
    new_loc: &system::MenuLocation,
    new_items: &[system::ShellItem],
    dependent: &mut HashMap<String, LocationScope>,
) -> Vec<(String, &'static str)> {
    if prev_loc == new_loc {
        return Vec::new();
    }
    let scope = if same_volume_and_sync_root(prev_loc, new_loc) {
        LocationScope::ParentFolder
    } else {
        LocationScope::VolumeAndSyncRoot
    };
    let prev_map: HashMap<String, &system::ShellItem> = prev_items
        .iter()
        .filter(|i| !i.separator)
        .map(|i| (shell_item_key(i), i))
        .collect();
    let new_map: HashMap<String, &system::ShellItem> = new_items
        .iter()
        .filter(|i| !i.separator)
        .map(|i| (shell_item_key(i), i))
        .collect();
    let mut keys: HashSet<&str> = HashSet::new();
    for k in prev_map.keys() {
        keys.insert(k.as_str());
    }
    for k in new_map.keys() {
        keys.insert(k.as_str());
    }
    let mut marked = Vec::new();
    for key in keys {
        let reason = match (prev_map.get(key), new_map.get(key)) {
            (Some(_), None) | (None, Some(_)) => Some("presence"),
            (Some(a), Some(b)) if a.text != b.text => Some("title"),
            (Some(a), Some(b)) if a.enabled != b.enabled || a.submenu != b.submenu => Some("state"),
            (Some(a), Some(b)) if item_icon_fingerprint(a) != item_icon_fingerprint(b) => Some("icon"),
            _ => None,
        };
        if let Some(reason) = reason {
            let entry = dependent.entry(key.to_string()).or_insert(scope);
            if scope == LocationScope::ParentFolder {
                *entry = LocationScope::ParentFolder;
            }
            marked.push((key.to_string(), reason));
        }
    }
    marked
}

fn resolve_live_command_by_identity(
    live_items: &[system::ShellItem],
    identity: &str,
) -> FastClickMatch {
    if identity.is_empty() {
        return FastClickMatch::Missing;
    }
    let mut found: Option<u32> = None;
    for item in live_items {
        if !item.submenu && item.pin_id == identity {
            if found.is_some() {
                return FastClickMatch::Ambiguous;
            }
            found = Some(item.id);
        }
    }
    found.map_or(FastClickMatch::Missing, FastClickMatch::Found)
}

fn resolve_live_submenu_by_identity(
    live_items: &[system::ShellItem],
    identity: &str,
) -> FastClickMatch {
    if identity.is_empty() {
        return FastClickMatch::Missing;
    }
    let mut found: Option<u32> = None;
    for item in live_items {
        if item.submenu && item.pin_id == identity {
            if found.is_some() {
                return FastClickMatch::Ambiguous;
            }
            found = Some(item.index);
        }
    }
    found.map_or(FastClickMatch::Missing, FastClickMatch::Found)
}

impl Explorer {
    fn say(&self, english: &str, spanish: &str) -> String {
        if self.spanish { spanish } else { english }.to_string()
    }

    fn tone(&self) -> Tone {
        theme::named_tone(&self.settings.borrow().color)
    }

    fn icon(&self, name: &str, pixels: u32) -> Image {
        self.icon_in(name, self.tone(), pixels)
    }

    fn icon_in(&self, name: &str, tone: Tone, pixels: u32) -> Image {
        let themes = self.themes.borrow();
        let position = themes.position(&self.settings.borrow().theme);
        themes.icon(position, name, tone, self.dark.get(), pixels)
    }

    fn slot_pixels(&self, base: f32, with_text_scale: bool) -> u32 {
        let dpi = self.window.upgrade().map_or(1.0, |window| window.window().scale_factor());
        let logical = if with_text_scale {
            (base * system::text_scale()).round()
        } else {
            base
        };
        (logical * dpi).round().clamp(16.0, 512.0) as u32
    }

    fn fact_icon_pixels(&self) -> u32 {
        self.slot_pixels(128.0, false)
    }

    fn location(&self) -> String {
        self.tabs.borrow()[self.tab.get()].location().to_string()
    }

    fn folder_icon(&self, path: &str, pixels: u32) -> Image {
        if path == HOME {
            return self.icon("home", pixels);
        }
        if path == COMPUTER {
            return self.icon("computer", pixels);
        }
        if path == GAMES || path.starts_with(GAME_SAVES) {
            return self.icon("games", pixels);
        }
        if path == DELETED {
            return self.icon("deleted", pixels);
        }
        if path.starts_with(SEARCH) {
            return self.icon("computer", pixels);
        }
        if path == SPACE || path.starts_with(FOUND) {
            return self.icon("space", pixels);
        }
        let path = path.strip_prefix(":space:").unwrap_or(path);
        if let Some(known) = self.known.iter().find(|known| known.path == path) {
            return self.icon(known.icon, pixels);
        }
        if let Some(drive) = self.drives.borrow().iter().find(|drive| drive.path == path) {
            return self.icon(drive_icon(drive), pixels);
        }
        match self.settings.borrow().folder_colors.get(path) {
            Some(color) => self.icon_in("folder", theme::named_tone(color), pixels),
            None => {
                let themes = self.themes.borrow();
                let own = themes.list[themes.position(&self.settings.borrow().theme)].folder;
                self.icon_in("folder", own.unwrap_or_else(|| self.tone()), pixels)
            }
        }
    }

    fn folder_name(&self, path: &str) -> String {
        if path == HOME {
            return self.say("Home", "Inicio");
        }
        if path == COMPUTER {
            return self.say("This PC", "Este equipo");
        }
        if let Some(known) = self.known.iter().find(|known| known.path == path) {
            return known.name.clone();
        }
        if let Some(drive) = self.drives.borrow().iter().find(|drive| drive.path == path) {
            return drive.label.clone();
        }
        self.view_name(path).unwrap_or_else(|| folder::last_name(path))
    }

    fn file_icon(&self, entry: &Entry, pixels: u32) -> Image {
        if entry.folder {
            if entry.hidden {
                let tone = self.tone();
                let light = if self.dark.get() { 0.44 } else { 0.80 };
                return self.icon_in(
                    "folder",
                    Tone {
                        light,
                        chroma: tone.chroma * 0.35,
                        hue: tone.hue,
                    },
                    pixels,
                );
            }
            return self.folder_icon(&entry.path, pixels);
        }
        let extension = folder::extension(&entry.name);
        if extension == "lynkotheme" {
            return self.icon("theme", pixels);
        }
        if self.settings.borrow().program_icons {
            if let Some(image) = self.pictures.borrow_mut().get(entry, pixels) {
                return image;
            }
        } else if folder::is_shortcut(&entry.name) {
            let key = (entry.path.clone(), entry.modified);
            let cached = self.links.borrow().get(&key).cloned();
            match cached {
                Some(Some(target)) if target.folder => return self.folder_icon(&target.path, pixels),
                Some(Some(target)) => return self.drawn_icon(&folder::extension(&target.path), pixels),
                Some(None) => {}
                None => self.read_shortcut(entry),
            }
        }
        self.drawn_icon(&extension, pixels)
    }

    fn drawn_icon(&self, extension: &str, pixels: u32) -> Image {
        self.icon(match extension {
            "doc" | "docx" | "odt" | "rtf" => "document",
            "xls" | "xlsx" | "ods" | "csv" => "spreadsheet",
            "ppt" | "pptx" | "odp" => "presentation",
            "pdf" => "pdf",
            "zip" | "rar" | "7z" | "tar" | "gz" | "xz" => "archive",
            "mp3" | "wav" | "flac" | "ogg" | "m4a" => "audio",
            "mp4" | "mkv" | "mov" | "avi" | "webm" | "wmv" => "video",
            "jpg" | "jpeg" | "png" | "gif" | "bmp" | "webp" | "svg" | "ico" | "heic" => "image",
            "exe" | "msi" => "application",
            "rs" | "py" | "js" | "ts" | "c" | "cpp" | "h" | "cs" | "java" | "html" | "css" | "json" | "php"
            | "go" | "sql" | "sh" | "bat" | "ps1" | "toml" | "yml" | "yaml" | "xml" => "code",
            _ => "text",
        }, pixels)
    }

    fn typed_entry(&self, entry: Entry) -> Entry {
        if self.naming.borrow().as_ref() != Some(&entry.path) {
            return entry;
        }
        let extensions = self.settings.borrow().file_extensions;
        let name = self
            .typed_name
            .borrow()
            .as_deref()
            .map(|typed| work::renamed_name(&entry.name, typed, entry.folder, extensions))
            .filter(|name| !name.is_empty());
        Entry {
            name: name.unwrap_or(entry.name),
            ..entry
        }
    }

    fn typed_icon(&self, entry: &Entry, pixels: u32) -> Image {
        let extension = folder::extension(&entry.name);
        if entry.folder || extension == folder::extension(&entry.path) {
            return self.file_icon(entry, pixels);
        }
        if extension == "lynkotheme" {
            return self.icon("theme", pixels);
        }
        if self.settings.borrow().program_icons {
            if let Some(image) = self.pictures.borrow_mut().plain(&extension, pixels) {
                return image;
            }
        }
        self.drawn_icon(&extension, pixels)
    }

    fn typing_name(&self, text: &str) {
        *self.typed_name.borrow_mut() = Some(text.trim().to_string());
        self.show_typed();
        self.show_facts();
    }

    fn show_typed(&self) {
        let (Some(window), Some(entry)) = (self.window.upgrade(), self.selected()) else { return };
        if self.naming.borrow().is_none() || self.typed_name.borrow().is_none() {
            return;
        }
        let entry = self.typed_entry(entry);
        window.set_rename_icon(self.typed_icon(&entry, self.icon_pixels()));
        window.set_rename_live(true);
    }

    fn stop_naming(&self) {
        let typed = self.typed_name.borrow_mut().take().is_some();
        if let Some(window) = self.window.upgrade() {
            window.set_rename_live(false);
            window.invoke_stop_renaming();
        }
        if typed {
            self.show_facts();
        }
    }

    fn kind(&self, entry: &Entry) -> String {
        if entry.folder {
            return self.say("Folder", "Carpeta");
        }
        let extension = folder::extension(&entry.name);
        if extension == "lynkotheme" {
            return self.say("Lynko theme", "Tema de Lynko");
        }
        let known = self.names.borrow_mut().get(&extension).kind;
        known.unwrap_or_else(|| match extension.as_str() {
            "" => self.say("File", "Archivo"),
            extension if self.spanish => format!("Archivo {}", extension.to_uppercase()),
            extension => format!("{} file", extension.to_uppercase()),
        })
    }

    fn named(&self, found: Vec<(String, Name)>) {
        self.names.borrow_mut().put(found);
        if (self.mode() == 0 || self.mode() == 3) && self.sorting().0 == 2 && self.naming.borrow().is_none() {
            self.arrange(false);
        } else {
            for row in 0..self.items.order.borrow().len() {
                self.items.notify.row_changed(row);
            }
            self.show_facts();
        }
    }

    fn icon_pixels(&self) -> u32 {
        let view = match self.mode() {
            0 => self.settings.borrow().view.clamp(0, 4),
            5 => self.settings.borrow().games_view.clamp(0, 4),
            _ => 4,
        };
        match view {
            0 => self.slot_pixels(128.0, false),
            1 => self.slot_pixels(88.0, false),
            2 => self.slot_pixels(52.0, false),
            _ => self.slot_pixels(22.0, true),
        }
    }

    fn game_icon_for(&self, game: &GameEntry, pixels: u32) -> Image {
        let key = (game.id.clone(), pixels);
        if let Some(cached) = self.game_icons.borrow().get(&key) {
            return cached.clone().unwrap_or_else(|| self.icon("games", pixels));
        }
        if (game.icon_path.is_some() || game.exe_path.is_some())
            && self.game_icons_pending.borrow_mut().insert(key)
        {
            let id = game.id.clone();
            let art = game.icon_path.clone();
            let exe = game.exe_path.clone();
            std::thread::spawn(move || {
                system::prepare_thread();
                let pic = system::game_art(art.as_deref(), exe.as_deref(), pixels);
                system::finish_thread();
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.game_icons_ready(pixels, vec![(id, pic)]));
                });
            });
        }
        self.icon("games", pixels)
    }

    fn save_confidence_label(&self, confidence: SaveConfidence) -> String {
        match confidence {
            SaveConfidence::Certain => self.say("Certain", "Cierta"),
            SaveConfidence::Probable => self.say("Probable", "Probable"),
            SaveConfidence::Confirmed => self.say("Confirmed", "Confirmada"),
            SaveConfidence::Manual => self.say("Manual", "Manual"),
        }
    }

    fn item(&self, entry: &Entry, marked: bool) -> Item {
        let mode = self.mode();
        if mode == 5 {
            let px = self.icon_pixels();
            if let Some(id) = entry.path.strip_prefix(":game:") {
                if let Some(game) = self.games.borrow().iter().find(|g| g.id == id).cloned() {
                    let size_text = match game.size {
                        Some(bytes) => folder::size(bytes, self.spanish),
                        None if game.available => self.say("Calculating...", "Calculando..."),
                        None => String::new(),
                    };
                    let played_text = game
                        .last_played
                        .filter(|&t| t > 0)
                        .map(|t| folder::date(t, self.spanish))
                        .unwrap_or_default();
                    return Item {
                        marked,
                        faded: !game.available,
                        name: game.name.as_str().into(),
                        icon: self.game_icon_for(&game, px),
                        modified: played_text.into(),
                        kind: game.launcher.as_str().into(),
                        size: size_text.into(),
                        extra: game.install_path.as_str().into(),
                        gone: false,
                        hidden: !game.available,
                        shortcut: false,
                    };
                }
            }
        }
        if mode == 6 {
            let px = self.icon_pixels();
            let page = self.game_saves_page.borrow();
            if let Some(path) = entry.path.strip_prefix(":save-dir:") {
                if let Some((sf, mtime, sz)) = page.saves.iter().find(|(s, ..)| s.path == path) {
                    let conf = self.save_confidence_label(sf.confidence);
                    let detail = if sf.method.is_empty() {
                        conf
                    } else {
                        format!("{conf} · {}", sf.method)
                    };
                    let size_text = sz.map(|b| folder::size(b, self.spanish)).unwrap_or_default();
                    let date_text = if *mtime > 0 {
                        folder::date(*mtime, self.spanish)
                    } else {
                        String::new()
                    };
                    return Item {
                        marked,
                        faded: false,
                        name: entry.name.as_str().into(),
                        icon: self.icon("folder", px),
                        modified: date_text.into(),
                        kind: detail.into(),
                        size: size_text.into(),
                        extra: sf.path.as_str().into(),
                        gone: false,
                        hidden: false,
                        shortcut: false,
                    };
                }
            }
            if let Some(path) = entry.path.strip_prefix(":save-bkp:") {
                if let Some(rec) = page.backups.iter().find(|b| b.dir.to_string_lossy() == path) {
                    let kind_label = match rec.manifest.kind {
                        BackupKind::Saves => self.say("Saves", "Partidas"),
                        BackupKind::Mods => self.say("Mods", "Mods"),
                    };
                    let files = if rec.manifest.total_files == 1 {
                        self.say("1 file", "1 archivo")
                    } else {
                        self.say(
                            &format!("{} files", rec.manifest.total_files),
                            &format!("{} archivos", rec.manifest.total_files),
                        )
                    };
                    return Item {
                        marked,
                        faded: false,
                        name: entry.name.as_str().into(),
                        icon: self.icon("archive", px),
                        modified: saves::format_backup_date(rec.manifest.created_unix).into(),
                        kind: format!("{kind_label} · {files}").into(),
                        size: folder::size(rec.manifest.total_bytes, self.spanish).into(),
                        extra: path.into(),
                        gone: false,
                        hidden: false,
                        shortcut: false,
                    };
                }
            }
        }
        let extensions = self.settings.borrow().file_extensions;
        Item {
            marked,
            faded: self.cut.borrow().contains(&entry.path),
            name: folder::shown_name(&entry.name, entry.folder, extensions).into(),
            icon: self.file_icon(entry, self.icon_pixels()),
            modified: folder::date(entry.modified, self.spanish).into(),
            kind: match mode {
                0 | 3 => self.kind(entry),
                _ => folder::outer(&entry.path).unwrap_or_default(),
            }
            .into(),
            gone: entry.state == State::Gone,
            hidden: entry.hidden,
            shortcut: !entry.folder && folder::is_shortcut(&entry.name),
            size: if entry.size == 0 && (entry.folder || entry.state != State::Here) {
                Default::default()
            } else {
                folder::size(entry.size, self.spanish).into()
            },
            extra: Default::default(),
        }
    }

    fn read_shortcut(&self, entry: &Entry) {
        let key = (entry.path.clone(), entry.modified);
        if self.links.borrow().contains_key(&key) || !self.waiting_links.borrow_mut().insert(key.clone()) {
            return;
        }
        let path = key.0.clone();
        let modified = key.1;
        std::thread::spawn(move || {
            let target = system::shortcut_target(&path);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.shortcut_ready(path, modified, target));
            });
        });
    }

    fn shortcut_ready(&self, path: String, modified: i64, target: Option<system::ShortcutTarget>) {
        let key = (path.clone(), modified);
        self.waiting_links.borrow_mut().remove(&key);
        self.links.borrow_mut().insert(key, target);
        if !self.settings.borrow().program_icons {
            let rows: Vec<usize> = {
                let (order, entries) = (self.items.order.borrow(), self.items.entries.borrow());
                (0..order.len())
                    .filter(|row| entries[order[*row]].path == path)
                    .collect()
            };
            for row in rows {
                self.items.notify.row_changed(row);
            }
        }
        if self.selected().is_some_and(|entry| entry.path == path) {
            self.show_facts();
        }
    }

    pub(super) fn follow_shortcut(&self, entry: &Entry, locate: bool) {
        let turn = self.turn.get();
        let path = entry.path.clone();
        let modified = entry.modified;
        std::thread::spawn(move || {
            let target = system::shortcut_target(&path);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.shortcut_action(turn, path, modified, target, locate));
            });
        });
    }

    fn shortcut_action(
        &self,
        turn: u64,
        path: String,
        modified: i64,
        target: Option<system::ShortcutTarget>,
        locate: bool,
    ) {
        self.links.borrow_mut().insert((path.clone(), modified), target.clone());
        if turn != self.turn.get() {
            return;
        }
        if locate {
            match target {
                Some(target) if target.exists => {
                    if let Some(outer) = folder::outer(&target.path) {
                        if self.location().eq_ignore_ascii_case(&outer) {
                            self.mark_paths(&HashSet::from([target.path]));
                            if let (Some(row), Some(window)) = (self.cursor(), self.window.upgrade()) {
                                window.invoke_reveal(row as i32);
                            }
                        } else {
                            *self.wanted.borrow_mut() = HashSet::from([target.path]);
                            self.go(&outer, STEP, 0.0);
                        }
                    } else {
                        self.go(&target.path, STEP, 0.0);
                    }
                }
                Some(_) => {
                    self.show_facts();
                    self.tell(self.say(
                        "The shortcut target does not exist",
                        "El destino del acceso directo no existe",
                    ));
                }
                None => self.tell(self.say(
                    "This shortcut has no target location",
                    "Este acceso directo no tiene una ubicación de destino",
                )),
            }
            return;
        }
        match target {
            Some(target) if !target.exists => {
                self.show_facts();
                self.tell(self.say(
                    "The shortcut target does not exist",
                    "El destino del acceso directo no existe",
                ));
            }
            Some(target) if target.folder => self.go(&target.path, STEP, 0.0),
            _ => system::open(&path),
        }
    }

    fn open_target(&self) {
        let Some(entry) = self.selected().filter(|entry| !entry.folder && folder::is_shortcut(&entry.name)) else {
            return;
        };
        self.follow_shortcut(&entry, true);
    }

    fn prepare_open_with(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let marked = self.items.marked_entries();
        let Some(extension) = open_with_extension(&marked) else {
            window.set_open_with_apps(model(Vec::new()));
            return;
        };
        let turn = self.open_with_turn.get().wrapping_add(1);
        self.open_with_turn.set(turn);
        let same = self.open_with_ids.borrow().0 == extension && !self.open_with_ids.borrow().1.is_empty();
        if !same {
            window.set_open_with_apps(model(Vec::new()));
            *self.open_with_ids.borrow_mut() = (extension.clone(), Vec::new());
        }
        let size = self.slot_pixels(18.0, true);
        std::thread::spawn(move || {
            let apps = system::open_with_apps(&extension, size);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.open_with_ready(turn, extension, apps));
            });
        });
    }

    fn open_with_ready(&self, turn: u64, extension: String, apps: Vec<system::OpenWithApp>) {
        if turn != self.open_with_turn.get() {
            return;
        }
        let Some(window) = self.window.upgrade() else { return };
        let mut ids = Vec::with_capacity(apps.len());
        let mut rows = Vec::with_capacity(apps.len());
        for app in apps {
            ids.push(app.id);
            let (has_icon, icon) = match app.icon {
                Some(picture) => (true, to_image(picture)),
                None => (false, Image::default()),
            };
            rows.push(AppEntry {
                name: app.name.into(),
                icon,
                has_icon,
            });
        }
        *self.open_with_ids.borrow_mut() = (extension, ids);
        window.set_open_with_apps(model(rows));
    }

    fn open_with(&self, index: usize) {
        let marked = self.items.marked_entries();
        let Some(extension) = open_with_extension(&marked) else { return };
        let (stored_ext, ids) = &*self.open_with_ids.borrow();
        if *stored_ext != extension {
            return;
        }
        let Some(app_id) = ids.get(index).cloned() else { return };
        let paths: Vec<String> = marked.into_iter().map(|entry| entry.path).collect();
        self.refresh_on_focus.set(true);
        system::open_with(&paths, &extension, &app_id);
    }

    fn choose_app(&self) {
        let marked = self.items.marked_entries();
        let [entry] = marked.as_slice() else { return };
        if entry.folder || entry.state != State::Here {
            return;
        }
        self.refresh_on_focus.set(true);
        system::choose_app(&entry.path, self.owner());
    }

    fn is_archive(&self, entry: &Entry) -> Option<ArchiveFormat> {
        if entry.folder || entry.state != State::Here || entry.online {
            return None;
        }
        let key = (entry.path.to_lowercase(), entry.size, entry.modified);
        if let Some(&cached) = self.archive_cache.borrow().get(&key) {
            return cached;
        }
        let detected = extract::detect_archive(std::path::Path::new(&entry.path));
        let mut cache = self.archive_cache.borrow_mut();
        if cache.len() >= 1024 {
            cache.clear();
        }
        cache.insert(key, detected);
        detected
    }

    fn extract_selection(&self) -> Option<(Vec<String>, String)> {
        if self.mode() == 1 {
            return None;
        }
        let marked = self.items.marked_entries();
        if marked.is_empty() {
            return None;
        }
        for entry in &marked {
            self.is_archive(entry)?;
        }
        let first = marked.first()?;
        let paths: Vec<String> = marked.iter().map(|entry| entry.path.clone()).collect();
        let location = self.location();
        let dest = work::zip_destination(&paths, Some(&first.path), &location, virtual_place(&location))?;
        Some((paths, dest))
    }

    fn extract_quick(&self, kind: i32) {
        let Some((paths, dest)) = self.extract_selection() else { return };
        let mode = if kind == 1 { ExtractMode::Subfolder } else { ExtractMode::Here };
        self.start_extract(paths, dest, mode);
    }

    fn extract_to_picker(&self) {
        let Some((paths, initial)) = self.extract_selection() else { return };
        system::pick_folder(&initial, self.owner(), move |picked| {
            let Some(folder) = picked else { return };
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.start_extract(paths, folder, ExtractMode::IntoChosen));
            });
        });
    }

    fn start_extract(&self, paths: Vec<String>, dest: String, mode: ExtractMode) {
        let Some(main_window) = self.window.upgrade() else { return };
        let Ok(progress_win) = CompressProgressWindow::new() else { return };
        sync_child_look(&main_window, &progress_win.global::<Look>(), &progress_win.global::<Say>());
        let id = self.compress_next_id.get() + 1;
        self.compress_next_id.set(id);
        let first_name = paths.first().map(|p| work::name_of(p)).unwrap_or_default();
        let heading = extract_heading(0, &first_name, self.spanish);
        let full_heading = extract_heading_full(0, &first_name, self.spanish);
        let details_open = self.settings.borrow().progress_details.get("extract").copied().unwrap_or(false);
        progress_win.set_extracting(true);
        progress_win.set_heading(heading.clone().into());
        progress_win.set_full_heading(full_heading.clone().into());
        progress_win.set_calculating(true);
        progress_win.set_paused(false);
        progress_win.set_finished(false);
        progress_win.set_failed(false);
        progress_win.set_cancelling(false);
        progress_win.set_details_open(details_open);
        progress_win.set_progress(0.0);
        progress_win.set_percent_text(Default::default());
        progress_win.set_bytes_text(Default::default());
        progress_win.set_items_text(Default::default());
        progress_win.set_speed_text(Default::default());
        progress_win.set_eta_text(Default::default());
        progress_win.set_elapsed_text(format_elapsed(Duration::ZERO, self.spanish).into());
        progress_win.set_ratio_text(Default::default());
        progress_win.set_current_file(Default::default());
        progress_win.set_full_current_file(Default::default());
        progress_win.set_summary_text(Default::default());
        progress_win.set_error_text(Default::default());
        progress_win.set_graph_line_commands(Default::default());
        progress_win.set_graph_fill_commands(Default::default());
        progress_win.set_graph_peak_text(Default::default());
        progress_win.on_toggle_pause(move || {
            current(|explorer| explorer.toggle_pause_compress(id));
        });
        progress_win.on_toggle_details(move |open| {
            current(|explorer| explorer.toggle_details_compress(id, open));
        });
        progress_win.on_open_folder(move || {
            current(|explorer| explorer.open_progress_folder(id));
        });
        progress_win.on_cancel(move || {
            current(|explorer| explorer.cancel_compress(id));
        });
        progress_win.on_dismiss(move || {
            current(|explorer| explorer.dismiss_compress(id));
        });
        progress_win.window().on_close_requested(move || {
            current(|explorer| explorer.close_compress_requested(id));
            slint::CloseRequestResponse::KeepWindowShown
        });
        if progress_win.show().is_err() {
            return;
        }
        let child_hwnd = window_hwnd(progress_win.window());
        system::set_window_owner(child_hwnd, self.owner());
        let cascade = self.compress_jobs.borrow().len();
        self.place_child_window(child_hwnd, "extract", cascade);
        attach_progress_window_events(progress_win.window(), id);

        let control = JobControl::new();
        let elapsed_timer = slint::Timer::default();
        elapsed_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            current(|explorer| explorer.tick_compress_elapsed(id));
        });
        self.compress_jobs.borrow_mut().insert(
            id,
            CompressJobState {
                window: progress_win,
                kind: "extract",
                extracting: true,
                dest: dest.clone(),
                target_path: None,
                base_heading: heading,
                full_heading,
                control: Arc::clone(&control),
                active_elapsed: Duration::ZERO,
                resumed_at: Some(Instant::now()),
                samples: VecDeque::new(),
                speed_history: VecDeque::new(),
                avg_speed_ema: None,
                eta_ema: None,
                eta_samples: 0,
                last_done: 0,
                last_total: 0,
                last_written: 0,
                calculating: true,
                paused: false,
                finished: false,
                failed: false,
                hovered: false,
                placed: false,
                user_moved: false,
                auto_close: slint::Timer::default(),
                elapsed_timer,
            },
        );
        slint::Timer::single_shot(Duration::from_millis(80), move || {
            current(|explorer| {
                if let Some(job) = explorer.compress_jobs.borrow_mut().get_mut(&id) {
                    job.placed = true;
                }
            });
        });
        self.update_taskbar_progress();
        let spanish = self.spanish;
        let folder = dest.clone();
        std::thread::spawn(move || {
            let outcome = extract::extract_archives(
                &paths,
                &folder,
                mode,
                control,
                move |progress| {
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.extract_progress(id, progress, spanish));
                    });
                },
                move |item_name, is_dir| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let name = item_name.to_string();
                    if slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.show_extract_conflict(id, name, is_dir, tx));
                    })
                    .is_err()
                    {
                        return (ConflictChoice::Cancel, false);
                    }
                    rx.recv().unwrap_or((ConflictChoice::Cancel, false))
                },
                move |archive_name, wrong| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let name = archive_name.to_string();
                    if slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.show_extract_password(id, name, wrong, tx));
                    })
                    .is_err()
                    {
                        return None;
                    }
                    rx.recv().unwrap_or(None)
                },
                move |archive_name, expanded, compressed| {
                    let (tx, rx) = std::sync::mpsc::channel();
                    let name = archive_name.to_string();
                    if slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.show_extract_ratio(id, name, expanded, compressed, tx));
                    })
                    .is_err()
                    {
                        return false;
                    }
                    rx.recv().unwrap_or(false)
                },
            );
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.extract_done(id, dest, outcome));
            });
        });
    }

    fn extract_progress(&self, id: u64, progress: ExtractProgress, spanish: bool) {
        {
            let mut jobs = self.compress_jobs.borrow_mut();
            if let Some(job) = jobs.get_mut(&id) {
                if !job.failed && !job.finished {
                    let heading = extract_heading(progress.items, &progress.archive_name, spanish);
                    let full_heading = extract_heading_full(progress.items, &progress.archive_name, spanish);
                    job.base_heading = heading;
                    job.full_heading = full_heading.clone();
                    let shown_heading = if job.paused {
                        paused_heading(&job.base_heading, spanish)
                    } else {
                        job.base_heading.clone()
                    };
                    job.window.set_heading(shown_heading.into());
                    job.window.set_full_heading(full_heading.into());
                }
            }
        }
        self.compress_progress(
            id,
            ZipProgress {
                done: progress.done,
                total: progress.total,
                written: progress.written,
                items_done: progress.items_done,
                items_total: progress.items_total,
                current: progress.current,
                calculating: progress.calculating,
            },
            spanish,
        );
    }

    fn show_extract_conflict(
        &self,
        job_id: u64,
        item_name: String,
        is_folder: bool,
        tx: std::sync::mpsc::Sender<(ConflictChoice, bool)>,
    ) {
        let Some(main_window) = self.window.upgrade() else {
            let _ = tx.send((ConflictChoice::Cancel, false));
            return;
        };
        self.close_extract_dialog();
        let Ok(dialog) = ExtractConflictWindow::new() else {
            let _ = tx.send((ConflictChoice::Cancel, false));
            return;
        };
        sync_child_look(&main_window, &dialog.global::<Look>(), &dialog.global::<Say>());
        dialog.set_item_name(item_name.into());
        dialog.set_is_folder(is_folder);
        dialog.set_apply_all(false);
        dialog.on_decide(|code| {
            current(|explorer| explorer.answer_extract_conflict(code));
        });
        dialog.window().on_close_requested(|| {
            current(|explorer| explorer.answer_extract_conflict(3));
            slint::CloseRequestResponse::HideWindow
        });
        if dialog.show().is_err() {
            let _ = tx.send((ConflictChoice::Cancel, false));
            return;
        }
        let owner = self
            .compress_jobs
            .borrow()
            .get(&job_id)
            .map(|j| window_hwnd(j.window.window()))
            .filter(|&h| h != 0)
            .unwrap_or_else(|| self.owner());
        system::set_window_owner(window_hwnd(dialog.window()), owner);
        *self.extract_dialog.borrow_mut() = Some(ExtractDialogState::Conflict {
            window: dialog,
            reply: Some(tx),
        });
    }

    fn answer_extract_conflict(&self, code: i32) {
        let choice = match code {
            0 => ConflictChoice::Replace,
            1 => ConflictChoice::KeepBoth,
            2 => ConflictChoice::Skip,
            _ => ConflictChoice::Cancel,
        };
        if let Some(ExtractDialogState::Conflict { window, mut reply }) = self.extract_dialog.borrow_mut().take() {
            let apply_all = window.get_apply_all();
            let _ = window.hide();
            if let Some(tx) = reply.take() {
                let _ = tx.send((choice, apply_all));
            }
        }
    }

    fn show_extract_password(
        &self,
        job_id: u64,
        archive_name: String,
        wrong: bool,
        tx: std::sync::mpsc::Sender<Option<String>>,
    ) {
        let Some(main_window) = self.window.upgrade() else {
            let _ = tx.send(None);
            return;
        };
        self.close_extract_dialog();
        let Ok(dialog) = ExtractPasswordWindow::new() else {
            let _ = tx.send(None);
            return;
        };
        sync_child_look(&main_window, &dialog.global::<Look>(), &dialog.global::<Say>());
        dialog.set_archive_name(archive_name.into());
        dialog.set_password(Default::default());
        if wrong {
            dialog.set_error(self.say("Incorrect password", "Contraseña incorrecta").into());
        } else {
            dialog.set_error(Default::default());
        }
        dialog.on_confirm(|| {
            current(|explorer| explorer.answer_extract_password(true));
        });
        dialog.on_cancel(|| {
            current(|explorer| explorer.answer_extract_password(false));
        });
        dialog.window().on_close_requested(|| {
            current(|explorer| explorer.answer_extract_password(false));
            slint::CloseRequestResponse::HideWindow
        });
        if dialog.show().is_err() {
            let _ = tx.send(None);
            return;
        }
        let owner = self
            .compress_jobs
            .borrow()
            .get(&job_id)
            .map(|j| window_hwnd(j.window.window()))
            .filter(|&h| h != 0)
            .unwrap_or_else(|| self.owner());
        system::set_window_owner(window_hwnd(dialog.window()), owner);
        *self.extract_dialog.borrow_mut() = Some(ExtractDialogState::Password {
            window: dialog,
            reply: Some(tx),
        });
    }

    fn answer_extract_password(&self, confirmed: bool) {
        if let Some(ExtractDialogState::Password { window, mut reply }) = self.extract_dialog.borrow_mut().take() {
            let pw = if confirmed { Some(window.get_password().to_string()) } else { None };
            let _ = window.hide();
            if let Some(tx) = reply.take() {
                let _ = tx.send(pw);
            }
        }
    }

    fn show_extract_ratio(
        &self,
        job_id: u64,
        archive_name: String,
        expanded: u64,
        compressed: u64,
        tx: std::sync::mpsc::Sender<bool>,
    ) {
        let Some(main_window) = self.window.upgrade() else {
            let _ = tx.send(false);
            return;
        };
        self.close_extract_dialog();
        let Ok(dialog) = ExtractRatioWindow::new() else {
            let _ = tx.send(false);
            return;
        };
        sync_child_look(&main_window, &dialog.global::<Look>(), &dialog.global::<Say>());
        let exp_s = folder::size(expanded, self.spanish);
        let cmp_s = folder::size(compressed, self.spanish);
        let prompt = if self.spanish {
            format!("Este archivo se expande mucho al extraerse ({exp_s} de {cmp_s}). ¿Continuar?")
        } else {
            format!("This archive expands a lot when extracted ({exp_s} from {cmp_s}). Continue?")
        };
        dialog.set_archive_name(archive_name.into());
        dialog.set_prompt_text(prompt.into());
        dialog.on_decide(|proceed| {
            current(|explorer| explorer.answer_extract_ratio(proceed));
        });
        dialog.window().on_close_requested(|| {
            current(|explorer| explorer.answer_extract_ratio(false));
            slint::CloseRequestResponse::HideWindow
        });
        if dialog.show().is_err() {
            let _ = tx.send(false);
            return;
        }
        let owner = self
            .compress_jobs
            .borrow()
            .get(&job_id)
            .map(|j| window_hwnd(j.window.window()))
            .filter(|&h| h != 0)
            .unwrap_or_else(|| self.owner());
        system::set_window_owner(window_hwnd(dialog.window()), owner);
        *self.extract_dialog.borrow_mut() = Some(ExtractDialogState::Ratio {
            window: dialog,
            reply: Some(tx),
        });
    }

    fn answer_extract_ratio(&self, proceed: bool) {
        if let Some(ExtractDialogState::Ratio { window, mut reply }) = self.extract_dialog.borrow_mut().take() {
            let _ = window.hide();
            if let Some(tx) = reply.take() {
                let _ = tx.send(proceed);
            }
        }
    }

    fn close_extract_dialog(&self) {
        match self.extract_dialog.borrow_mut().take() {
            Some(ExtractDialogState::Conflict { window, mut reply }) => {
                let _ = window.hide();
                if let Some(tx) = reply.take() {
                    let _ = tx.send((ConflictChoice::Cancel, false));
                }
            }
            Some(ExtractDialogState::Password { window, mut reply }) => {
                let _ = window.hide();
                if let Some(tx) = reply.take() {
                    let _ = tx.send(None);
                }
            }
            Some(ExtractDialogState::Ratio { window, mut reply }) => {
                let _ = window.hide();
                if let Some(tx) = reply.take() {
                    let _ = tx.send(false);
                }
            }
            None => {}
        }
    }

    fn extract_done(&self, id: u64, dest: String, outcome: ExtractOutcome) {
        self.close_extract_dialog();
        if outcome.cancelled {
            self.dismiss_compress(id);
            return self.tell(self.say("Cancelled", "Cancelado"));
        }
        if let Some(error) = outcome.error {
            let mut shown_in_window = false;
            if let Some(job) = self.compress_jobs.borrow_mut().get_mut(&id) {
                job.failed = true;
                job.paused = false;
                job.calculating = false;
                job.elapsed_timer.stop();
                job.auto_close.stop();
                job.window.set_calculating(false);
                job.window.set_paused(false);
                job.window.set_cancelling(false);
                job.window.set_failed(true);
                job.window.set_error_text(error.as_str().into());
                shown_in_window = true;
            }
            self.update_taskbar_progress();
            if shown_in_window {
                return;
            }
            let start = self.say("It could not be extracted", "No se pudo extraer");
            return self.tell(format!("{start}. {error}"));
        }
        let target_path = outcome.touched.first().cloned();
        let summary = self.finish_progress_window(id, target_path, outcome.written_bytes, 0, outcome.items_done);
        let _ = summary;
        if !outcome.created.is_empty() {
            let label = self.say("Undo extract", "Deshacer extracción");
            let undo = Job::Delete {
                paths: outcome.created.clone(),
                forever: false,
            };
            {
                let mut undos = self.undos.borrow_mut();
                undos.push((label, undo));
                if undos.len() > 50 {
                    undos.remove(0);
                }
            }
            self.show_undo();
        }
        for path in &outcome.touched {
            self.folder_sizes.borrow_mut().mark_ancestors_stale(path);
        }
        let in_dest = self.mode() == 0 && self.location().eq_ignore_ascii_case(&dest);
        let mut message = match outcome.touched.as_slice() {
            [only] if in_dest => {
                let name = work::name_of(only);
                self.say(&format!("Extracted to {name}"), &format!("Extraído en {name}"))
            }
            [only] => self.say(&format!("Extracted to {only}"), &format!("Extraído en {only}")),
            [] => self.say("Nothing extracted", "No se extrajo ningún archivo"),
            many => self.say(
                &format!("Extracted {} items", many.len()),
                &format!("Se extrajeron {} elementos", many.len()),
            ),
        };
        if !outcome.skipped.is_empty() {
            let shown: Vec<&str> = outcome.skipped.iter().take(4).map(String::as_str).collect();
            let extra = outcome.skipped.len().saturating_sub(shown.len());
            let list = if extra > 0 {
                format!("{}, +{extra}", shown.join(", "))
            } else {
                shown.join(", ")
            };
            let note = self.say(
                &format!("{} unsafe skipped: {list}", outcome.skipped.len()),
                &format!("{} no seguros omitidos: {list}", outcome.skipped.len()),
            );
            message = format!("{message} ({note})");
        }
        if !outcome.renamed.is_empty() {
            let note = self.say(
                &format!("{} renamed safely", outcome.renamed.len()),
                &format!("{} renombrados de forma segura", outcome.renamed.len()),
            );
            message = format!("{message} ({note})");
        }
        if in_dest {
            if !outcome.touched.is_empty() {
                *self.wanted.borrow_mut() = outcome.touched.into_iter().collect();
            }
            *self.notice.borrow_mut() = Some(message);
            self.refresh();
        } else {
            self.tell(message);
        }
    }

    fn compress_selection(&self) -> Option<(Vec<String>, String, String)> {
        if self.mode() == 1 {
            return None;
        }
        let marked: Vec<Entry> = self
            .items
            .marked_entries()
            .into_iter()
            .filter(|entry| entry.state == State::Here)
            .collect();
        let first = marked.first()?;
        let lead = self
            .selected()
            .filter(|entry| marked.iter().any(|item| item.path == entry.path))
            .unwrap_or_else(|| first.clone());
        let stem = work::zip_stem(&lead.name, lead.folder);
        let paths: Vec<String> = marked.iter().map(|entry| entry.path.clone()).collect();
        let location = self.location();
        let dest = work::zip_destination(&paths, Some(&lead.path), &location, virtual_place(&location))?;
        Some((paths, dest, stem))
    }

    fn compress_quick(&self, format_idx: i32) {
        let Some((paths, dest, stem)) = self.compress_selection() else { return };
        let (format, level) = match format_idx {
            1 => (ArchiveFormat::SevenZ, CompressLevel::Normal),
            2 => (ArchiveFormat::Tar, CompressLevel::Fast),
            _ => (ArchiveFormat::Zip, CompressLevel::Fast),
        };
        self.start_compress(paths, dest, stem, format, level);
    }

    fn open_compress_options(&self) {
        let Some((paths, dest, stem)) = self.compress_selection() else { return };
        let Some(main_window) = self.window.upgrade() else { return };
        self.close_compress_options();
        let Ok(dialog) = CompressOptionsWindow::new() else { return };
        sync_child_look(&main_window, &dialog.global::<Look>(), &dialog.global::<Say>());
        let settings = self.settings.borrow();
        let format = ArchiveFormat::from_id(&settings.compress_format);
        let level = CompressLevel::from_id(&settings.compress_level);
        drop(settings);
        let count = paths.len();
        let subtitle = if count == 1 {
            self.say("1 item", "1 elemento")
        } else {
            self.say(&format!("{count} items"), &format!("{count} elementos"))
        };
        dialog.set_format(format.index());
        dialog.set_level(level.index());
        dialog.set_archive_name(stem.into());
        dialog.set_destination(dest.into());
        dialog.set_error(Default::default());
        dialog.set_subtitle(subtitle.into());
        dialog.on_cancel(|| {
            current(|explorer| explorer.close_compress_options());
        });
        dialog.on_confirm(|| {
            current(|explorer| explorer.confirm_compress_options());
        });
        dialog.on_browse(|| {
            current(|explorer| explorer.browse_compress_destination());
        });
        dialog.window().on_close_requested(|| {
            current(|explorer| explorer.close_compress_options());
            slint::CloseRequestResponse::HideWindow
        });
        if dialog.show().is_err() {
            return;
        }
        let child_hwnd = window_hwnd(dialog.window());
        system::set_window_owner(child_hwnd, self.owner());
        self.place_child_window(child_hwnd, "compress_options", 0);
        {
            use slint::winit_030::winit::event::WindowEvent;
            use slint::winit_030::{EventResult, WinitWindowAccessor};
            dialog.window().on_winit_window_event(|_, event| {
                if matches!(event, WindowEvent::Moved(_)) {
                    let _ = slint::invoke_from_event_loop(|| {
                        current(|explorer| explorer.options_window_moved());
                    });
                }
                EventResult::Propagate
            });
        }
        *self.compress_options.borrow_mut() = Some(CompressOptionsState {
            window: dialog,
            paths,
            placed: false,
            user_moved: false,
        });
        slint::Timer::single_shot(Duration::from_millis(80), || {
            current(|explorer| {
                if let Some(state) = explorer.compress_options.borrow_mut().as_mut() {
                    state.placed = true;
                }
            });
        });
    }

    fn options_window_moved(&self) {
        let pos = {
            let mut guard = self.compress_options.borrow_mut();
            let Some(state) = guard.as_mut() else { return };
            if !state.placed {
                return;
            }
            state.user_moved = true;
            system::window_rect(window_hwnd(state.window.window())).map(|(x, y, _, _)| WindowPos { x, y })
        };
        if let Some(pos) = pos {
            self.settings.borrow_mut().window_positions.insert("compress_options".to_string(), pos);
            self.save_soon();
        }
    }

    fn close_compress_options(&self) {
        if let Some(state) = self.compress_options.borrow_mut().take() {
            if state.user_moved {
                if let Some((x, y, _, _)) = system::window_rect(window_hwnd(state.window.window())) {
                    self.settings
                        .borrow_mut()
                        .window_positions
                        .insert("compress_options".to_string(), WindowPos { x, y });
                    self.save_soon();
                }
            }
            let _ = state.window.hide();
        }
    }

    fn browse_compress_destination(&self) {
        let (initial, owner) = {
            let guard = self.compress_options.borrow();
            let Some(state) = guard.as_ref() else { return };
            (state.window.get_destination().to_string(), window_hwnd(state.window.window()))
        };
        let fallback_owner = self.owner();
        let use_owner = if owner != 0 { owner } else { fallback_owner };
        system::pick_folder(&initial, use_owner, move |picked| {
            let Some(folder) = picked else { return };
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| {
                    if let Some(state) = explorer.compress_options.borrow().as_ref() {
                        state.window.set_destination(folder.into());
                        state.window.set_error(Default::default());
                    }
                });
            });
        });
    }

    fn confirm_compress_options(&self) {
        let (paths, dest, stem, format, level) = {
            let guard = self.compress_options.borrow();
            let Some(state) = guard.as_ref() else { return };
            let format = ArchiveFormat::from_index(state.window.get_format());
            let level = CompressLevel::from_index(state.window.get_level());
            let raw_name = state.window.get_archive_name().to_string();
            let stem = work::strip_archive_extension(&raw_name, format.extension());
            let dest = state.window.get_destination().trim().to_string();
            if stem.is_empty() || !work::valid_name(&stem) {
                state.window.set_error(
                    self.say(
                        "Enter a valid file name",
                        "Escribe un nombre de archivo válido",
                    )
                    .into(),
                );
                return;
            }
            if dest.is_empty() || !std::path::Path::new(&dest).is_dir() {
                state.window.set_error(
                    self.say(
                        "Choose an existing destination folder",
                        "Elige una carpeta de destino que exista",
                    )
                    .into(),
                );
                return;
            }
            (state.paths.clone(), dest, stem, format, level)
        };
        {
            let mut settings = self.settings.borrow_mut();
            settings.compress_format = format.id().to_string();
            settings.compress_level = level.id().to_string();
        }
        self.save_soon();
        self.close_compress_options();
        self.start_compress(paths, dest, stem, format, level);
    }

    fn start_compress(
        &self,
        paths: Vec<String>,
        dest: String,
        stem: String,
        format: ArchiveFormat,
        level: CompressLevel,
    ) {
        let Some(main_window) = self.window.upgrade() else { return };
        let Ok(progress_win) = CompressProgressWindow::new() else { return };
        sync_child_look(&main_window, &progress_win.global::<Look>(), &progress_win.global::<Say>());
        let id = self.compress_next_id.get() + 1;
        self.compress_next_id.set(id);
        let target_name = work::free_archive_name(&dest, &stem, format.extension());
        let heading = compress_heading(paths.len(), &target_name, self.spanish);
        let full_heading = compress_heading_full(paths.len(), &target_name, self.spanish);
        let details_open = self.settings.borrow().progress_details.get("compress").copied().unwrap_or(false);
        progress_win.set_extracting(false);
        progress_win.set_heading(heading.clone().into());
        progress_win.set_full_heading(full_heading.clone().into());
        progress_win.set_calculating(true);
        progress_win.set_paused(false);
        progress_win.set_finished(false);
        progress_win.set_failed(false);
        progress_win.set_cancelling(false);
        progress_win.set_details_open(details_open);
        progress_win.set_progress(0.0);
        progress_win.set_percent_text(Default::default());
        progress_win.set_bytes_text(Default::default());
        progress_win.set_items_text(Default::default());
        progress_win.set_speed_text(Default::default());
        progress_win.set_eta_text(Default::default());
        progress_win.set_elapsed_text(format_elapsed(Duration::ZERO, self.spanish).into());
        progress_win.set_ratio_text(Default::default());
        progress_win.set_current_file(Default::default());
        progress_win.set_full_current_file(Default::default());
        progress_win.set_summary_text(Default::default());
        progress_win.set_error_text(Default::default());
        progress_win.set_graph_line_commands(Default::default());
        progress_win.set_graph_fill_commands(Default::default());
        progress_win.set_graph_peak_text(Default::default());
        progress_win.on_toggle_pause(move || {
            current(|explorer| explorer.toggle_pause_compress(id));
        });
        progress_win.on_toggle_details(move |open| {
            current(|explorer| explorer.toggle_details_compress(id, open));
        });
        progress_win.on_open_folder(move || {
            current(|explorer| explorer.open_progress_folder(id));
        });
        progress_win.on_cancel(move || {
            current(|explorer| explorer.cancel_compress(id));
        });
        progress_win.on_dismiss(move || {
            current(|explorer| explorer.dismiss_compress(id));
        });
        progress_win.window().on_close_requested(move || {
            current(|explorer| explorer.close_compress_requested(id));
            slint::CloseRequestResponse::KeepWindowShown
        });
        if progress_win.show().is_err() {
            return;
        }
        let child_hwnd = window_hwnd(progress_win.window());
        system::set_window_owner(child_hwnd, self.owner());
        let cascade = self.compress_jobs.borrow().len();
        self.place_child_window(child_hwnd, "compress", cascade);
        attach_progress_window_events(progress_win.window(), id);

        let control = JobControl::new();
        let elapsed_timer = slint::Timer::default();
        elapsed_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            current(|explorer| explorer.tick_compress_elapsed(id));
        });
        self.compress_jobs.borrow_mut().insert(
            id,
            CompressJobState {
                window: progress_win,
                kind: "compress",
                extracting: false,
                dest: dest.clone(),
                target_path: None,
                base_heading: heading,
                full_heading,
                control: Arc::clone(&control),
                active_elapsed: Duration::ZERO,
                resumed_at: Some(Instant::now()),
                samples: VecDeque::new(),
                speed_history: VecDeque::new(),
                avg_speed_ema: None,
                eta_ema: None,
                eta_samples: 0,
                last_done: 0,
                last_total: 0,
                last_written: 0,
                calculating: true,
                paused: false,
                finished: false,
                failed: false,
                hovered: false,
                placed: false,
                user_moved: false,
                auto_close: slint::Timer::default(),
                elapsed_timer,
            },
        );
        slint::Timer::single_shot(Duration::from_millis(80), move || {
            current(|explorer| {
                if let Some(job) = explorer.compress_jobs.borrow_mut().get_mut(&id) {
                    job.placed = true;
                }
            });
        });
        self.update_taskbar_progress();
        let spanish = self.spanish;
        let folder = dest.clone();
        std::thread::spawn(move || {
            let outcome = archive::compress_with(&paths, &folder, &stem, format, level, control, move |progress| {
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.compress_progress(id, progress, spanish));
                });
            });
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.compress_done(id, dest, outcome));
            });
        });
    }

    fn place_child_window(&self, hwnd: isize, kind: &str, cascade_index: usize) {
        let Some((cur_x, cur_y, cur_w, cur_h)) = system::window_rect(hwnd) else { return };
        let areas = system::monitor_work_areas();
        let saved = self.settings.borrow().window_positions.get(kind).copied();
        let base = match saved {
            Some(pos) => (pos.x, pos.y),
            None => system::window_rect(self.owner())
                .map(|(mx, my, mw, mh)| (mx + (mw - cur_w) / 2, my + (mh - cur_h) / 2))
                .unwrap_or((cur_x, cur_y)),
        };
        let scale = self.window.upgrade().map_or(1.0, |w| w.window().scale_factor());
        let step = (28.0 * scale).round() as i32;
        let (tx, ty) = cascaded_window_position(base, (cur_w, cur_h), cascade_index, step, &areas);
        system::set_window_position(hwnd, tx, ty);
    }

    fn progress_window_moved(&self, id: u64) {
        let update = {
            let mut jobs = self.compress_jobs.borrow_mut();
            let Some(job) = jobs.get_mut(&id) else { return };
            if !job.placed {
                return;
            }
            job.user_moved = true;
            system::window_rect(window_hwnd(job.window.window()))
                .map(|(x, y, _, _)| (job.kind, WindowPos { x, y }))
        };
        if let Some((kind, pos)) = update {
            self.settings.borrow_mut().window_positions.insert(kind.to_string(), pos);
            self.save_soon();
        }
    }

    fn progress_hover_changed(&self, id: u64, hovered: bool) {
        let mut jobs = self.compress_jobs.borrow_mut();
        let Some(job) = jobs.get_mut(&id) else { return };
        job.hovered = hovered;
        if !hovered {
            job.window.set_title_hovered(false);
        }
        if job.finished && !job.failed {
            if hovered {
                job.auto_close.stop();
            } else {
                job.auto_close.start(slint::TimerMode::SingleShot, Duration::from_millis(1200), move || {
                    current(|explorer| explorer.dismiss_compress(id));
                });
            }
        }
    }

    fn progress_title_hovered(&self, id: u64, hovered: bool) {
        let jobs = self.compress_jobs.borrow();
        if let Some(job) = jobs.get(&id) {
            if job.window.get_title_hovered() != hovered {
                job.window.set_title_hovered(hovered);
            }
        }
    }

    fn tick_compress_elapsed(&self, id: u64) {
        let jobs = self.compress_jobs.borrow();
        let Some(job) = jobs.get(&id) else { return };
        if job.paused || job.finished || job.failed {
            return;
        }
        job.window.set_elapsed_text(format_elapsed(job.elapsed(), self.spanish).into());
    }

    fn toggle_pause_compress(&self, id: u64) {
        {
            let mut jobs = self.compress_jobs.borrow_mut();
            let Some(job) = jobs.get_mut(&id) else { return };
            if job.failed || job.finished {
                return;
            }
            if job.paused {
                job.paused = false;
                job.resumed_at = Some(Instant::now());
                job.samples.clear();
                job.control.set_paused(false);
                job.window.set_paused(false);
                job.window.set_heading(job.base_heading.clone().into());
                job.elapsed_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
                    current(|explorer| explorer.tick_compress_elapsed(id));
                });
            } else {
                job.paused = true;
                if let Some(since) = job.resumed_at.take() {
                    job.active_elapsed += since.elapsed();
                }
                job.elapsed_timer.stop();
                job.control.set_paused(true);
                job.window.set_paused(true);
                job.window.set_heading(paused_heading(&job.base_heading, self.spanish).into());
                job.window.set_eta_text(self.say("Paused", "En pausa").into());
                job.window.set_elapsed_text(format_elapsed(job.elapsed(), self.spanish).into());
            }
        }
        self.update_taskbar_progress();
    }

    fn toggle_details_compress(&self, id: u64, open: bool) {
        let kind_hwnd = {
            let jobs = self.compress_jobs.borrow();
            jobs.get(&id).map(|job| (job.kind, window_hwnd(job.window.window())))
        };
        if let Some((kind, hwnd)) = kind_hwnd {
            self.settings.borrow_mut().progress_details.insert(kind.to_string(), open);
            self.save_soon();
            if open {
                slint::Timer::single_shot(Duration::from_millis(30), move || {
                    if let Some((x, y, w, h)) = system::window_rect(hwnd) {
                        let areas = system::monitor_work_areas();
                        let (cx, cy) = clamp_window_position((x, y), (w, h), &areas);
                        if cx != x || cy != y {
                            system::set_window_position(hwnd, cx, cy);
                        }
                    }
                });
            }
        }
    }

    fn open_progress_folder(&self, id: u64) {
        let target = {
            let jobs = self.compress_jobs.borrow();
            jobs.get(&id).map(|job| (job.dest.clone(), job.target_path.clone()))
        };
        self.dismiss_compress(id);
        let Some((dest, target_path)) = target else { return };
        if let Some(path) = target_path {
            *self.wanted.borrow_mut() = HashSet::from([path]);
        }
        if self.mode() == 0 && self.location().eq_ignore_ascii_case(&dest) {
            self.refresh();
        } else {
            self.go(&dest, 0.0, STEP);
        }
        system::bring_to_front(self.owner());
    }

    fn finish_progress_window(
        &self,
        id: u64,
        target_path: Option<String>,
        written_bytes: u64,
        source_bytes: u64,
        items_done: usize,
    ) -> bool {
        let shown = {
            let mut jobs = self.compress_jobs.borrow_mut();
            let Some(job) = jobs.get_mut(&id) else { return false };
            if let Some(since) = job.resumed_at.take() {
                job.active_elapsed += since.elapsed();
            }
            job.elapsed_timer.stop();
            job.calculating = false;
            job.paused = false;
            job.finished = true;
            job.target_path = target_path;
            let elapsed = job.active_elapsed;
            let summary = if job.extracting {
                format_extract_summary(elapsed, written_bytes.max(job.last_written), items_done, self.spanish)
            } else {
                format_compress_summary(elapsed, source_bytes.max(job.last_done), written_bytes.max(job.last_written), self.spanish)
            };
            job.window.set_calculating(false);
            job.window.set_paused(false);
            job.window.set_cancelling(false);
            job.window.set_finished(true);
            job.window.set_heading(job.base_heading.clone().into());
            job.window.set_progress(1.0);
            job.window.set_percent_text("100%".into());
            job.window.set_eta_text(Default::default());
            job.window.set_elapsed_text(format_elapsed(elapsed, self.spanish).into());
            job.window.set_summary_text(summary.into());
            job.window.set_current_file(Default::default());
            job.window.set_full_current_file(Default::default());
            if !job.hovered {
                job.auto_close.start(slint::TimerMode::SingleShot, Duration::from_millis(3500), move || {
                    current(|explorer| explorer.dismiss_compress(id));
                });
            }
            true
        };
        self.update_taskbar_progress();
        shown
    }

    fn update_taskbar_progress(&self) {
        let jobs = self.compress_jobs.borrow();
        let mut any_error = false;
        let mut active_count = 0usize;
        let mut paused_count = 0usize;
        let mut calc_count = 0usize;
        let mut total_done = 0u64;
        let mut total_all = 0u64;
        for job in jobs.values() {
            let hwnd = window_hwnd(job.window.window());
            if job.failed {
                any_error = true;
                system::set_taskbar_progress(hwnd, TaskbarState::Error, 100, 100);
            } else if job.finished {
                system::set_taskbar_progress(hwnd, TaskbarState::None, 0, 0);
            } else {
                active_count += 1;
                let (done, total) = if job.last_total > 0 {
                    (job.last_done.min(job.last_total), job.last_total)
                } else {
                    (0, 100)
                };
                total_done = total_done.saturating_add(done);
                total_all = total_all.saturating_add(total);
                if job.paused {
                    paused_count += 1;
                    system::set_taskbar_progress(hwnd, TaskbarState::Paused, done.max(1), total.max(1));
                } else if job.calculating {
                    calc_count += 1;
                    system::set_taskbar_progress(hwnd, TaskbarState::Indeterminate, 0, 0);
                } else {
                    system::set_taskbar_progress(hwnd, TaskbarState::Normal, done, total.max(1));
                }
            }
        }
        let main_hwnd = self.owner();
        if any_error {
            system::set_taskbar_progress(main_hwnd, TaskbarState::Error, 100, 100);
        } else if active_count == 0 {
            system::set_taskbar_progress(main_hwnd, TaskbarState::None, 0, 0);
        } else if paused_count == active_count {
            system::set_taskbar_progress(main_hwnd, TaskbarState::Paused, total_done.max(1), total_all.max(1));
        } else if calc_count == active_count {
            system::set_taskbar_progress(main_hwnd, TaskbarState::Indeterminate, 0, 0);
        } else {
            system::set_taskbar_progress(main_hwnd, TaskbarState::Normal, total_done, total_all.max(1));
        }
    }

    fn compress_progress(&self, id: u64, progress: ZipProgress, spanish: bool) {
        {
            let mut jobs = self.compress_jobs.borrow_mut();
            let Some(job) = jobs.get_mut(&id) else { return };
            if job.failed || job.finished {
                return;
            }
            if progress.calculating {
                job.calculating = true;
                job.window.set_calculating(true);
                job.window.set_progress(0.0);
                job.window.set_percent_text(Default::default());
                job.window.set_bytes_text(Default::default());
                job.window.set_items_text(Default::default());
                job.window.set_speed_text(Default::default());
                if !job.paused {
                    job.window.set_eta_text(Default::default());
                }
                job.window.set_ratio_text(Default::default());
                job.window.set_current_file(Default::default());
                job.window.set_full_current_file(Default::default());
                job.window.set_elapsed_text(format_elapsed(job.elapsed(), spanish).into());
                drop(jobs);
                self.update_taskbar_progress();
                return;
            }
            job.calculating = false;
            job.last_done = progress.done;
            job.last_total = progress.total;
            job.last_written = progress.written;
            let now = Instant::now();
            let elapsed = job.elapsed();
            if !job.paused {
                job.samples.push_back((now, progress.done));
                while job.samples.len() > 2 {
                    if let Some((oldest_t, _)) = job.samples.front() {
                        if now.duration_since(*oldest_t) > Duration::from_millis(2500) {
                            job.samples.pop_front();
                            continue;
                        }
                    }
                    break;
                }
            }
            let cur_speed = if job.paused {
                0.0
            } else {
                job.samples
                    .front()
                    .and_then(|(oldest_t, oldest_bytes)| {
                        let dt = now.duration_since(*oldest_t).as_secs_f64();
                        (dt >= 0.25).then(|| progress.done.saturating_sub(*oldest_bytes) as f64 / dt)
                    })
                    .unwrap_or(0.0)
            };
            let elapsed_secs = elapsed.as_secs_f64();
            let raw_avg = if elapsed_secs >= 0.4 {
                progress.done as f64 / elapsed_secs
            } else {
                cur_speed
            };
            let avg_speed = if raw_avg >= 1.0 {
                let s = match job.avg_speed_ema {
                    Some(prev) => 0.22 * raw_avg + 0.78 * prev,
                    None => raw_avg,
                };
                job.avg_speed_ema = Some(s);
                s
            } else {
                job.avg_speed_ema.unwrap_or(0.0)
            };
            if !job.paused && (cur_speed >= 1.0 || avg_speed >= 1.0) {
                let sample = if cur_speed >= 1.0 { cur_speed } else { avg_speed };
                job.speed_history.push_back(sample);
                if job.speed_history.len() > 60 {
                    job.speed_history.pop_front();
                }
                job.eta_samples = job.eta_samples.saturating_add(1);
            }
            let ratio = if progress.total == 0 {
                1.0
            } else {
                (progress.done as f64 / progress.total as f64).clamp(0.0, 1.0) as f32
            };
            let pct = (ratio * 100.0).round() as u32;
            let bytes_text = if progress.total > 0 {
                let done_s = folder::size(progress.done, spanish);
                let total_s = folder::size(progress.total, spanish);
                if spanish {
                    format!("{done_s} de {total_s}")
                } else {
                    format!("{done_s} of {total_s}")
                }
            } else {
                String::new()
            };
            let items_text = format_items_progress(progress.items_done, progress.items_total, spanish);
            let speed_text = if job.paused {
                if avg_speed >= 1.0 {
                    format_speed_pair(0.0, avg_speed, spanish)
                } else {
                    String::new()
                }
            } else {
                format_speed_pair(cur_speed, avg_speed, spanish)
            };
            let eta_text = if job.paused {
                if spanish { "En pausa".to_string() } else { "Paused".to_string() }
            } else if elapsed_secs >= 2.0
                && job.eta_samples >= 4
                && avg_speed >= 1.0
                && progress.total > progress.done
            {
                let blended = if cur_speed >= 1.0 {
                    0.65 * avg_speed + 0.35 * cur_speed
                } else {
                    avg_speed
                };
                let raw_eta = (progress.total - progress.done) as f64 / blended.max(1.0);
                let smooth = match job.eta_ema {
                    Some(prev) => {
                        let clamped = raw_eta.clamp(prev * 0.75, prev * 1.25 + 2.0);
                        0.18 * clamped + 0.82 * prev
                    }
                    None => raw_eta,
                };
                job.eta_ema = Some(smooth);
                format_eta(smooth, spanish)
            } else {
                String::new()
            };
            let ratio_text = if job.extracting {
                format_extracted_written(progress.written, spanish)
            } else {
                format_compression_ratio(progress.done, progress.written, spanish)
            };
            let history: Vec<f64> = job.speed_history.iter().copied().collect();
            let (line_cmd, fill_cmd, peak_bps) = build_speed_graph_paths(&history, 300.0, 72.0);
            let peak_text = if peak_bps >= 1.0 {
                format_speed(peak_bps, spanish)
            } else {
                String::new()
            };
            job.window.set_calculating(false);
            job.window.set_progress(ratio);
            job.window.set_percent_text(format!("{pct}%").into());
            job.window.set_bytes_text(bytes_text.into());
            job.window.set_items_text(items_text.into());
            job.window.set_speed_text(speed_text.into());
            job.window.set_eta_text(eta_text.into());
            job.window.set_elapsed_text(format_elapsed(elapsed, spanish).into());
            job.window.set_ratio_text(ratio_text.into());
            job.window.set_current_file(middle_elide(&progress.current, 54).into());
            job.window.set_full_current_file(progress.current.into());
            job.window.set_graph_line_commands(line_cmd.into());
            job.window.set_graph_fill_commands(fill_cmd.into());
            job.window.set_graph_peak_text(peak_text.into());
        }
        self.update_taskbar_progress();
    }

    fn cancel_compress(&self, id: u64) {
        let jobs = self.compress_jobs.borrow();
        let Some(job) = jobs.get(&id) else { return };
        if job.failed || job.finished {
            return;
        }
        job.control.cancel();
        job.window.set_cancelling(true);
    }

    fn dismiss_compress(&self, id: u64) {
        if let Some(job) = self.compress_jobs.borrow_mut().remove(&id) {
            job.elapsed_timer.stop();
            job.auto_close.stop();
            let hwnd = window_hwnd(job.window.window());
            if job.user_moved {
                if let Some((x, y, _, _)) = system::window_rect(hwnd) {
                    self.settings
                        .borrow_mut()
                        .window_positions
                        .insert(job.kind.to_string(), WindowPos { x, y });
                    self.save_soon();
                }
            }
            system::set_taskbar_progress(hwnd, TaskbarState::None, 0, 0);
            let _ = job.window.hide();
        }
        self.update_taskbar_progress();
    }

    fn close_compress_requested(&self, id: u64) {
        let done_or_failed = self
            .compress_jobs
            .borrow()
            .get(&id)
            .is_some_and(|job| job.failed || job.finished);
        if done_or_failed {
            self.dismiss_compress(id);
        } else {
            self.cancel_compress(id);
        }
    }

    fn close_all_compress_jobs(&self) {
        let jobs: Vec<CompressJobState> = self.compress_jobs.borrow_mut().drain().map(|(_, job)| job).collect();
        for job in jobs {
            job.elapsed_timer.stop();
            job.auto_close.stop();
            job.control.cancel();
            let hwnd = window_hwnd(job.window.window());
            system::set_taskbar_progress(hwnd, TaskbarState::None, 0, 0);
            let _ = job.window.hide();
        }
        system::set_taskbar_progress(self.owner(), TaskbarState::None, 0, 0);
    }

    fn screen_point(&self, x: f32, y: f32) -> (i32, i32) {
        let scale = self.window.upgrade().map_or(1.0, |window| window.window().scale_factor());
        let origin = Cell::new((0i32, 0i32));
        self.native(|window| {
            if let Ok(position) = window.inner_position() {
                origin.set((position.x, position.y));
            }
        });
        let (ox, oy) = origin.get();
        (ox + (x * scale).round() as i32, oy + (y * scale).round() as i32)
    }

    fn more_options(&self, x: f32, y: f32) {
        if self.mode() == 1 {
            return;
        }
        if system::is_elevated() {
            return self.tell(self.say(
                "More Windows options is disabled while running as administrator",
                "Más opciones de Windows no se abre con permisos de administrador",
            ));
        }
        if let Some(session) = self.shell_session.borrow_mut().take() {
            session.show_native();
            return;
        }
        let Some((paths, folder)) = self.menu_targets() else { return };
        let (sx, sy) = self.screen_point(x, y);
        let extended = system::shift_held();
        system::show_shell_menu(&paths, &folder, sx, sy, extended, |outcome| {
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.shell_menu_done(outcome));
            });
        });
    }

    fn menu_targets(&self) -> Option<(Vec<String>, String)> {
        let mode = self.mode();
        if mode == 1 || mode == 5 || mode == 6 {
            return None;
        }
        let paths: Vec<String> = self
            .items
            .marked_entries()
            .into_iter()
            .filter(|entry| entry.state == State::Here && !virtual_place(&entry.path))
            .map(|entry| entry.path)
            .collect();
        let location = self.location();
        let folder = if paths.is_empty() {
            if virtual_place(&location) {
                return None;
            }
            location
        } else if !virtual_place(&location) {
            location
        } else {
            paths
                .first()
                .and_then(|path| folder::outer(path))
                .unwrap_or_default()
        };
        Some((paths, folder))
    }

    fn cancel_preload(&self) {
        self.preload_gen.set(self.preload_gen.get().wrapping_add(1));
        self.preload_timer.stop();
        self.preload_expire.stop();
        self.menu_sessions.borrow_mut().clear_preload();
        if let Some(old) = self.preloaded.borrow_mut().take() {
            old.session.close();
        }
    }

    fn schedule_preload(&self) {
        self.preload_gen.set(self.preload_gen.get().wrapping_add(1));
        self.preload_timer.stop();
        if self.mode() == 1 || system::is_elevated() {
            self.cancel_preload();
            return;
        }
        let Some((paths, folder)) = self.menu_targets() else {
            self.cancel_preload();
            return;
        };
        if paths.is_empty() {
            self.cancel_preload();
            return;
        }
        let unchanged = self.preloaded.borrow().as_ref().is_some_and(|p| {
            p.paths == paths && p.folder.eq_ignore_ascii_case(&folder) && !p.extended
        });
        if unchanged {
            return;
        }
        self.preload_expire.stop();
        if let Some(old) = self.preloaded.borrow_mut().take() {
            old.session.close();
        }
        let gen = self.preload_gen.get();
        self.preload_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(150),
            move || {
                current(|explorer| explorer.start_preload(gen));
            },
        );
    }

    fn sync_menu_cache_gen(&self) -> u64 {
        let reg_gen = self
            .menu_reg_watch
            .as_ref()
            .map_or(0, system::MenuRegistryWatch::generation);
        if reg_gen != self.menu_cache_gen.get() {
            self.menu_cache_gen.set(reg_gen);
            self.menu_cache.borrow_mut().clear();
            self.location_dependent.borrow_mut().clear();
            self.shell_icon_cache.borrow_mut().clear();
            self.cancel_preload();
        }
        reg_gen
    }

    fn invalidate_menu_cache(&self) {
        let _ = self.sync_menu_cache_gen();
    }

    fn menu_cache_key(&self, paths: &[String], extended: bool) -> MenuCacheKey {
        let kind = classify_menu_kind(
            paths,
            |path| std::path::Path::new(path).is_dir(),
            system::perceived_type,
        );
        MenuCacheKey {
            kind,
            extended,
            icon_px: self.slot_pixels(18.0, true),
            dark: self.dark.get(),
        }
    }

    fn expected_main_count(&self, kind: &MenuItemKind) -> usize {
        let counts = self.expected_counts.borrow();
        if let Some(&exact) = counts.get(kind) {
            return exact;
        }
        match kind {
            MenuItemKind::File { perceived, .. } => {
                if !perceived.is_empty() {
                    if let Some((_, &c)) = counts.iter().find(|(k, _)| {
                        matches!(k, MenuItemKind::File { perceived: p, .. } if p == perceived)
                    }) {
                        return c;
                    }
                }
                counts
                    .iter()
                    .find(|(k, _)| matches!(k, MenuItemKind::File { .. }))
                    .map(|(_, &c)| c)
                    .unwrap_or(0)
            }
            MenuItemKind::Folder | MenuItemKind::Drive => counts
                .iter()
                .find(|(k, _)| matches!(k, MenuItemKind::Folder | MenuItemKind::Drive))
                .map(|(_, &c)| c)
                .unwrap_or(0),
            MenuItemKind::Multi { all_folders, .. } => counts
                .iter()
                .find(|(k, _)| matches!(k, MenuItemKind::Multi { all_folders: af, .. } if af == all_folders))
                .or_else(|| {
                    counts.iter().find(|(k, _)| {
                        if *all_folders {
                            matches!(k, MenuItemKind::Folder)
                        } else {
                            matches!(k, MenuItemKind::File { .. })
                        }
                    })
                })
                .map(|(_, &c)| c)
                .unwrap_or(0),
            MenuItemKind::Background => 0,
        }
    }

    fn store_menu_cache(
        &self,
        key: MenuCacheKey,
        location: system::MenuLocation,
        gen: u64,
        items: &[system::ShellItem],
    ) {
        if gen != self.sync_menu_cache_gen() {
            return;
        }
        let pins = &self.settings.borrow().menu_pins;
        let (main_idx, _) = partition_shell_items(items, pins);
        self.expected_counts.borrow_mut().insert(key.kind.clone(), main_idx.len());
        let mut cache = self.menu_cache.borrow_mut();
        if let Some(existing) = cache.get_mut(&key) {
            record_location_differences(
                &existing.location,
                &existing.items,
                &location,
                items,
                &mut self.location_dependent.borrow_mut(),
            );
            existing.items = items.to_vec();
            existing.location = location;
        } else {
            if cache.len() >= 64 {
                cache.clear();
            }
            cache.insert(
                key,
                CachedMenu {
                    items: items.to_vec(),
                    submenus: HashMap::new(),
                    location,
                },
            );
        }
    }

    fn start_preload(&self, gen: u64) {
        let mode = self.mode();
        if gen != self.preload_gen.get() || mode == 1 || mode == 5 || mode == 6 || system::is_elevated() {
            return;
        }
        if self.window.upgrade().is_none_or(|window| window.get_menu() != 0)
            || self.pending_open.borrow().is_some()
        {
            return;
        }
        let Some((paths, folder)) = self.menu_targets() else { return };
        if paths.is_empty() {
            return;
        }
        let cache_key = self.menu_cache_key(&paths, false);
        let location = system::menu_location(&paths, &folder);
        let cache_gen = self.sync_menu_cache_gen();
        let session_id = self.menu_sessions.borrow_mut().start_preload();
        let Some(session) = system::ShellMenuSession::start(&paths, &folder, 0, 0, false, move |event| {
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.shell_event(session_id, event));
            });
        }) else {
            self.menu_sessions.borrow_mut().clear_preload();
            return;
        };
        *self.preloaded.borrow_mut() = Some(PreloadedMenu {
            paths,
            folder,
            extended: false,
            cache_key,
            location,
            cache_gen,
            session,
            items: None,
            session_id,
        });
        let expire_id = session_id;
        self.preload_expire.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(10),
            move || {
                current(|explorer| explorer.expire_preload(expire_id));
            },
        );
    }

    fn expire_preload(&self, session_id: u64) {
        let should_drop = self.preloaded.borrow().as_ref().is_some_and(|p| p.session_id == session_id);
        if should_drop {
            self.menu_sessions.borrow_mut().clear_preload();
            if let Some(old) = self.preloaded.borrow_mut().take() {
                old.session.close();
            }
        }
    }

    fn request_context_menu(&self, x: f32, y: f32, by_key: bool) {
        self.open_wait_timer.stop();
        self.pending_open.borrow_mut().take();
        self.pending_shell_action.borrow_mut().take();
        self.pending_invoke_session.set(0);
        self.menu_sessions.borrow_mut().clear_active();
        if let Some(old) = self.shell_session.borrow_mut().take() {
            old.close();
        }
        self.shell_sub_cache.borrow_mut().clear();
        self.shell_live_subs.borrow_mut().clear();
        self.shell_cached_subs.borrow_mut().clear();
        self.shell_raw_items.borrow_mut().clear();
        self.shell_live_items.borrow_mut().clear();
        self.shell_displayed_main.borrow_mut().clear();
        self.shell_active_key.borrow_mut().take();
        self.shell_from_cache.set(false);
        self.shell_session_ready.set(false);
        self.shell_showing_placeholders.set(false);
        self.shell_more_loading.set(false);
        let Some(window) = self.window.upgrade() else { return };
        if self.mode() == 5 {
            if let Some(entry) = self.selected() {
                if let Some(id) = entry.path.strip_prefix(":game:") {
                    if let Some(game) = self.games.borrow().iter().find(|g| g.id == id).cloned() {
                        let has_saves = self
                            .game_saves
                            .borrow()
                            .get(&game.id)
                            .is_some_and(|list| !list.is_empty());
                        window.set_menu_game_state(GameMenuState {
                            id: game.id.as_str().into(),
                            available: game.available,
                            can_play: game.launch_target.is_some(),
                            has_mods: game.mods_path.is_some(),
                            has_saves,
                            minecraft: game.minecraft,
                            has_worlds: game.worlds_path.is_some(),
                            has_resource_packs: game.resource_packs_path.is_some(),
                            has_shaders: game.shader_packs_path.is_some(),
                        });
                        window.invoke_show_custom_menu(6, x, y, by_key);
                    }
                }
            }
            return;
        }
        if self.mode() == 6 {
            if let Some(entry) = self.selected() {
                let page = self.game_saves_page.borrow();
                if let Some(path) = entry.path.strip_prefix(":save-dir:") {
                    let probable = page
                        .saves
                        .iter()
                        .find(|(s, ..)| s.path == path)
                        .is_some_and(|(s, ..)| s.confidence == SaveConfidence::Probable);
                    window.set_menu_save_state(SaveMenuState {
                        kind: 1,
                        path: path.into(),
                        date: Default::default(),
                        probable,
                    });
                    window.invoke_show_custom_menu(7, x, y, by_key);
                } else if let Some(path) = entry.path.strip_prefix(":save-bkp:") {
                    let date = page
                        .backups
                        .iter()
                        .find(|b| b.dir.to_string_lossy() == path)
                        .map(|b| saves::format_backup_date(b.manifest.created_unix))
                        .unwrap_or_default();
                    window.set_menu_save_state(SaveMenuState {
                        kind: 2,
                        path: path.into(),
                        date: date.into(),
                        probable: false,
                    });
                    window.invoke_show_custom_menu(7, x, y, by_key);
                }
            }
            return;
        }
        window.set_shell_items(model(Vec::new()));
        window.set_more_items(model(Vec::new()));
        window.set_more_loading(false);
        window.set_shell_sub_items(model(Vec::new()));

        let Some((paths, folder)) = self.menu_targets() else {
            window.invoke_show_context_menu(x, y, by_key);
            return;
        };
        if system::is_elevated() {
            window.invoke_show_context_menu(x, y, by_key);
            return;
        }
        let extended = !by_key && system::shift_held();
        let cache_key = self.menu_cache_key(&paths, extended);
        let location = system::menu_location(&paths, &folder);
        let cache_gen = self.sync_menu_cache_gen();
        let matched_preload = self.preloaded.borrow().as_ref().is_some_and(|p| {
            !paths.is_empty()
                && p.paths == paths
                && p.folder.eq_ignore_ascii_case(&folder)
                && p.extended == extended
                && p.cache_gen == cache_gen
        });
        if matched_preload {
            self.preload_timer.stop();
            self.preload_expire.stop();
            if let Some(pre) = self.preloaded.borrow_mut().take() {
                let session_id = pre.session_id;
                self.menu_sessions.borrow_mut().adopt_preload(session_id);
                *self.shell_session.borrow_mut() = Some(pre.session);
                *self.shell_active_key.borrow_mut() = Some((cache_key.clone(), cache_gen));
                *self.shell_active_location.borrow_mut() = pre.location.clone();
                if let Some(items) = pre.items {
                    self.shell_session_ready.set(true);
                    *self.shell_live_items.borrow_mut() = items.clone();
                    *self.shell_raw_items.borrow_mut() = items;
                    self.apply_shell_items();
                    window.invoke_show_context_menu(x, y, by_key);
                    return;
                }
                if let Some(cached) = self.menu_cache.borrow().get(&cache_key).cloned() {
                    self.open_from_cache(&window, cached, &location, x, y, by_key);
                    return;
                }
                self.shell_more_loading.set(true);
                window.set_more_loading(true);
                let expected = self.expected_main_count(&cache_key.kind);
                if expected > 0 {
                    window.set_shell_items(model(placeholder_shell_entries(expected)));
                    self.shell_showing_placeholders.set(true);
                }
                *self.pending_open.borrow_mut() = Some(PendingMenuOpen { session_id, x, y, by_key });
                self.open_wait_timer.start(
                    slint::TimerMode::SingleShot,
                    Duration::from_millis(if expected > 0 { 80 } else { 250 }),
                    move || {
                        current(|explorer| explorer.finish_pending_open(session_id));
                    },
                );
                return;
            }
        }
        self.cancel_preload();
        let cached = self.menu_cache.borrow().get(&cache_key).cloned();
        let session_id = self.menu_sessions.borrow_mut().start_active();
        *self.shell_active_key.borrow_mut() = Some((cache_key.clone(), cache_gen));
        *self.shell_active_location.borrow_mut() = location.clone();
        let (sx, sy) = self.screen_point(x, y);
        let session = system::ShellMenuSession::start(&paths, &folder, sx, sy, extended, move |event| {
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.shell_event(session_id, event));
            });
        });
        *self.shell_session.borrow_mut() = session;
        if let Some(cached) = cached {
            self.open_from_cache(&window, cached, &location, x, y, by_key);
            return;
        }
        if self.shell_session.borrow().is_none() {
            window.invoke_show_context_menu(x, y, by_key);
            return;
        }
        self.shell_more_loading.set(true);
        window.set_more_loading(true);
        let expected = self.expected_main_count(&cache_key.kind);
        if expected > 0 {
            window.set_shell_items(model(placeholder_shell_entries(expected)));
            self.shell_showing_placeholders.set(true);
            window.invoke_show_context_menu(x, y, by_key);
            return;
        }
        *self.pending_open.borrow_mut() = Some(PendingMenuOpen { session_id, x, y, by_key });
        self.open_wait_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(250),
            move || {
                current(|explorer| explorer.finish_pending_open(session_id));
            },
        );
    }

    fn open_from_cache(
        &self,
        window: &AppWindow,
        cached: CachedMenu,
        current_loc: &system::MenuLocation,
        x: f32,
        y: f32,
        by_key: bool,
    ) {
        self.shell_from_cache.set(true);
        let dep = self.location_dependent.borrow();
        let item_mismatched = |item: &system::ShellItem| -> bool {
            if item.separator {
                return false;
            }
            let key = shell_item_key(item);
            dep.get(&key)
                .is_some_and(|scope| !location_matches(&cached.location, current_loc, *scope))
        };
        for item in &cached.items {
            if item.submenu && !item_mismatched(item) {
                let parent_key = shell_item_key(item);
                if let Some(sub_items) = cached.submenus.get(&parent_key) {
                    let entries = self.shell_entries(sub_items, window);
                    self.shell_sub_cache.borrow_mut().insert(item.index, entries);
                    self.shell_cached_subs
                        .borrow_mut()
                        .insert(item.index, (item.pin_id.clone(), sub_items.clone()));
                }
            }
        }
        let pins = &self.settings.borrow().menu_pins;
        let (main_idx, more_idx) = partition_shell_items(&cached.items, pins);
        let mut main_items = Vec::with_capacity(main_idx.len());
        let mut main_entries = Vec::with_capacity(main_idx.len());
        let mut has_main_placeholders = false;
        for i in main_idx {
            let item = &cached.items[i];
            main_items.push(item.clone());
            if item_mismatched(item) {
                has_main_placeholders = true;
                main_entries.push(placeholder_shell_entry());
            } else {
                main_entries.push(self.shell_entry(item, true, window));
            }
        }
        let mut more_entries = Vec::new();
        let mut withheld_more = false;
        for i in more_idx {
            let item = &cached.items[i];
            if item_mismatched(item) {
                withheld_more = true;
            } else {
                more_entries.push(self.shell_entry(item, false, window));
            }
        }
        drop(dep);
        *self.shell_raw_items.borrow_mut() = cached.items;
        *self.shell_displayed_main.borrow_mut() = main_items;
        self.shell_showing_placeholders.set(has_main_placeholders);
        self.shell_more_loading.set(withheld_more);
        window.set_more_loading(withheld_more);
        window.set_shell_items(model(main_entries));
        window.set_more_items(model(more_entries));
        window.invoke_show_context_menu(x, y, by_key);
    }

    fn finish_pending_open(&self, session_id: u64) {
        self.open_wait_timer.stop();
        let pending = {
            let mut slot = self.pending_open.borrow_mut();
            if slot.as_ref().is_some_and(|p| p.session_id == session_id) {
                slot.take()
            } else {
                None
            }
        };
        if session_id != self.menu_sessions.borrow().active() {
            return;
        }
        if let (Some(open), Some(window)) = (pending, self.window.upgrade()) {
            if !self.shell_session_ready.get() && !self.shell_showing_placeholders.get() {
                let expected = self
                    .shell_active_key
                    .borrow()
                    .as_ref()
                    .map(|(k, _)| self.expected_main_count(&k.kind))
                    .unwrap_or(0);
                if expected > 0 {
                    window.set_shell_items(model(placeholder_shell_entries(expected)));
                    self.shell_showing_placeholders.set(true);
                }
            }
            window.invoke_show_context_menu(open.x, open.y, open.by_key);
        }
    }

    fn menu_icon_cached(&self, picture: &Picture, window: &AppWindow) -> (Image, f32) {
        let look = window.global::<Look>();
        let menu_bg = look.get_menu();
        let ink = look.get_ink();
        let border = look.get_muted();
        let dark = look.get_dark();
        let dpi = window.window().scale_factor().max(1.0);
        let key: ShellIconCacheKey = (
            hash_picture(picture),
            picture.width,
            picture.height,
            color_rgb(menu_bg),
            color_rgb(ink),
            color_rgb(border),
            dark,
        );
        if let Some(hit) = self.shell_icon_cache.borrow().get(&key) {
            let extra = if hit.outlined { 2.0 / dpi } else { 0.0 };
            return (hit.image.clone(), extra);
        }
        let (processed, treatment) = process_menu_icon(picture, menu_bg, ink, border, dark);
        let outlined = treatment == IconTreatment::Outlined;
        let image = to_image(processed);
        let mut cache = self.shell_icon_cache.borrow_mut();
        if cache.len() >= 256 {
            cache.clear();
        }
        cache.insert(key, CachedMenuIcon { image: image.clone(), outlined });
        let extra = if outlined { 2.0 / dpi } else { 0.0 };
        (image, extra)
    }

    fn shell_entry(&self, item: &system::ShellItem, pinned: bool, window: &AppWindow) -> ShellEntry {
        let (has_icon, icon, icon_extra) = match &item.icon {
            Some(picture) => {
                let (img, extra) = self.menu_icon_cached(picture, window);
                (true, img, extra)
            }
            None => (false, Image::default(), 0.0),
        };
        ShellEntry {
            id: item.id as i32,
            index: item.index as i32,
            text: item.text.as_str().into(),
            icon,
            has_icon,
            icon_extra,
            builtin_shape: item.builtin_shape.as_str().into(),
            enabled: item.enabled,
            submenu: item.submenu,
            separator: item.separator,
            pin_id: item.pin_id.as_str().into(),
            pinned,
            loading: false,
        }
    }

    fn shell_entries(&self, items: &[system::ShellItem], window: &AppWindow) -> Vec<ShellEntry> {
        items.iter().map(|item| self.shell_entry(item, false, window)).collect()
    }

    fn apply_shell_items(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let items = self.shell_raw_items.borrow();
        let pins = &self.settings.borrow().menu_pins;
        let (main_idx, more_idx) = partition_shell_items(&items, pins);
        let main_items: Vec<system::ShellItem> = main_idx.iter().map(|&i| items[i].clone()).collect();
        let main_entries: Vec<ShellEntry> = main_idx
            .into_iter()
            .map(|i| self.shell_entry(&items[i], true, &window))
            .collect();
        let more_entries: Vec<ShellEntry> = more_idx
            .into_iter()
            .map(|i| self.shell_entry(&items[i], false, &window))
            .collect();
        *self.shell_displayed_main.borrow_mut() = main_items;
        self.shell_showing_placeholders.set(false);
        self.shell_more_loading.set(false);
        window.set_more_loading(false);
        window.set_shell_items(model(main_entries));
        window.set_more_items(model(more_entries));
    }

    fn apply_verified_items_if_safe(&self, window: &AppWindow, items: &[system::ShellItem]) {
        let pins = &self.settings.borrow().menu_pins;
        let (main_idx, more_idx) = partition_shell_items(items, pins);
        let new_main: Vec<system::ShellItem> = main_idx.iter().map(|&i| items[i].clone()).collect();
        let old_main = self.shell_displayed_main.borrow().clone();
        let hover = window.get_menu_hover_shell();
        let scale = window.global::<Look>().get_scale();
        let est_height = (360.0 + row_height_units(&new_main) as f32) * scale;
        let fits_below = window.get_menu_room_below() >= est_height;
        let can_main = self.shell_showing_placeholders.get()
            || can_update_menu_in_place(&old_main, &new_main, hover, fits_below);
        if can_main {
            let main_entries: Vec<ShellEntry> = main_idx
                .into_iter()
                .map(|i| self.shell_entry(&items[i], true, window))
                .collect();
            *self.shell_displayed_main.borrow_mut() = new_main;
            self.shell_showing_placeholders.set(false);
            window.set_shell_items(model(main_entries));
        }
        let can_more = !window.get_menu_more_open() || self.shell_more_loading.get();
        if can_more {
            let more_entries: Vec<ShellEntry> = more_idx
                .into_iter()
                .map(|i| self.shell_entry(&items[i], false, window))
                .collect();
            self.shell_more_loading.set(false);
            window.set_more_loading(false);
            window.set_more_items(model(more_entries));
        }
        if can_main && can_more {
            *self.shell_raw_items.borrow_mut() = items.to_vec();
            self.shell_from_cache.set(false);
        }
    }

    fn option_unavailable(&self) {
        self.pending_invoke_session.set(0);
        if let Some(session) = self.shell_session.borrow_mut().take() {
            session.close();
        }
        self.menu_sessions.borrow_mut().clear_active();
        if let Some(window) = self.window.upgrade() {
            if window.get_menu() == 3 {
                window.set_menu(0);
            }
        }
        self.tell(self.say(
            "This option is no longer available",
            "Esta opción ya no está disponible",
        ));
    }

    fn run_pending_shell_action(&self) {
        let Some(action) = self.pending_shell_action.borrow_mut().take() else { return };
        match action {
            PendingShellAction::Invoke { identity } => {
                self.pending_invoke_session.set(0);
                let live = self.shell_live_items.borrow();
                match resolve_live_command_by_identity(&live, &identity) {
                    FastClickMatch::Found(live_id) => {
                        drop(live);
                        if let Some(session) = self.shell_session.borrow_mut().take() {
                            session.invoke(live_id);
                        }
                    }
                    FastClickMatch::Missing | FastClickMatch::Ambiguous => {
                        drop(live);
                        self.option_unavailable();
                    }
                }
            }
            PendingShellAction::InvokeSub {
                parent_identity,
                child_identity,
            } => {
                let parent_res = {
                    let live = self.shell_live_items.borrow();
                    resolve_live_submenu_by_identity(&live, &parent_identity)
                };
                let FastClickMatch::Found(live_index) = parent_res else {
                    self.option_unavailable();
                    return;
                };
                if let Some(sub_items) = self.shell_live_subs.borrow().get(&live_index).cloned() {
                    self.pending_invoke_session.set(0);
                    match resolve_live_command_by_identity(&sub_items, &child_identity) {
                        FastClickMatch::Found(live_id) => {
                            if let Some(session) = self.shell_session.borrow_mut().take() {
                                session.invoke(live_id);
                            }
                        }
                        FastClickMatch::Missing | FastClickMatch::Ambiguous => {
                            self.option_unavailable();
                        }
                    }
                    return;
                }
                *self.pending_shell_action.borrow_mut() = Some(PendingShellAction::InvokeSub {
                    parent_identity,
                    child_identity,
                });
                if let Some(session) = self.shell_session.borrow().as_ref() {
                    session.expand(live_index);
                }
            }
            PendingShellAction::Expand {
                parent_identity,
                display_index,
            } => {
                let live = self.shell_live_items.borrow();
                let target = match resolve_live_submenu_by_identity(&live, &parent_identity) {
                    FastClickMatch::Found(idx) => Some(idx),
                    _ => live
                        .iter()
                        .find(|item| item.submenu && item.index == display_index)
                        .map(|item| item.index),
                };
                drop(live);
                if let Some(live_index) = target {
                    if let Some(session) = self.shell_session.borrow().as_ref() {
                        session.expand(live_index);
                    }
                }
            }
        }
    }

    fn toggle_pin(&self, pin_id: &str) {
        if pin_id.is_empty() {
            return;
        }
        let target = {
            let items = self.shell_raw_items.borrow();
            items
                .iter()
                .find(|item| item.pin_id == pin_id)
                .map(|item| (item.modern, item.submenu.then_some(item.index)))
        };
        let Some((default_modern, sub_index)) = target else { return };
        {
            let mut settings = self.settings.borrow_mut();
            let current_in_main = settings.menu_pins.get(pin_id).copied().unwrap_or(default_modern);
            let next_in_main = !current_in_main;
            if next_in_main == default_modern {
                settings.menu_pins.remove(pin_id);
            } else {
                settings.menu_pins.insert(pin_id.to_string(), next_in_main);
            }
        }
        self.save_soon();
        if let (Some(idx), Some(window)) = (sub_index, self.window.upgrade()) {
            if window.get_shell_sub_index() == idx as i32 {
                window.set_shell_sub_index(-1);
                window.set_shell_sub_items(model(Vec::new()));
            }
        }
        self.apply_shell_items();
    }

    fn shell_event(&self, session_id: u64, event: system::ShellMenuEvent) {
        let route = self.menu_sessions.borrow().route(session_id);
        match event {
            system::ShellMenuEvent::Done(outcome) => {
                if route == SessionRoute::Active && !self.shell_session_ready.get() {
                    self.shell_more_loading.set(false);
                    if let Some(window) = self.window.upgrade() {
                        window.set_more_loading(false);
                    }
                }
                self.shell_menu_done(outcome);
            }
            system::ShellMenuEvent::Items { items, timed_out } => match route {
                SessionRoute::Drop => {}
                SessionRoute::Preload => {
                    let key_loc_gen = self
                        .preloaded
                        .borrow()
                        .as_ref()
                        .filter(|p| p.session_id == session_id)
                        .map(|p| (p.cache_key.clone(), p.location.clone(), p.cache_gen));
                    let Some((key, loc, gen)) = key_loc_gen else { return };
                    let prev = self
                        .menu_cache
                        .borrow()
                        .get(&key)
                        .map(|c| c.items.clone())
                        .unwrap_or_default();
                    let merged = merge_timed_out_items(&prev, items, &timed_out);
                    self.store_menu_cache(key, loc, gen, &merged);
                    if let Some(pre) = self.preloaded.borrow_mut().as_mut() {
                        if pre.session_id == session_id {
                            pre.items = Some(merged);
                        }
                    }
                }
                SessionRoute::Active => {
                    let active_key = self.shell_active_key.borrow().clone();
                    let active_loc = self.shell_active_location.borrow().clone();
                    let merged = if let Some((ref key, _)) = active_key {
                        let prev = self
                            .menu_cache
                            .borrow()
                            .get(key)
                            .map(|c| c.items.clone())
                            .unwrap_or_default();
                        merge_timed_out_items(&prev, items, &timed_out)
                    } else {
                        items
                    };
                    if let Some((key, gen)) = active_key {
                        self.store_menu_cache(key, active_loc, gen, &merged);
                    }
                    self.shell_session_ready.set(true);
                    *self.shell_live_items.borrow_mut() = merged.clone();
                    self.run_pending_shell_action();
                    let has_pending = self
                        .pending_open
                        .borrow()
                        .as_ref()
                        .is_some_and(|p| p.session_id == session_id);
                    if has_pending {
                        *self.shell_raw_items.borrow_mut() = merged;
                        self.apply_shell_items();
                        self.finish_pending_open(session_id);
                        return;
                    }
                    if let Some(window) = self.window.upgrade().filter(|window| window.get_menu() == 3) {
                        if self.shell_from_cache.get() || self.shell_showing_placeholders.get() {
                            self.apply_verified_items_if_safe(&window, &merged);
                        } else {
                            *self.shell_raw_items.borrow_mut() = merged;
                            self.apply_shell_items();
                        }
                    }
                }
            },
            system::ShellMenuEvent::LateItems(late) => {
                if late.is_empty() {
                    return;
                }
                match route {
                    SessionRoute::Drop => {}
                    SessionRoute::Preload => {
                        let updated = {
                            let mut slot = self.preloaded.borrow_mut();
                            slot.as_mut().and_then(|pre| {
                                if pre.session_id != session_id {
                                    return None;
                                }
                                let items = pre.items.get_or_insert_with(Vec::new);
                                merge_late_items(items, late).then(|| {
                                    (pre.cache_key.clone(), pre.location.clone(), pre.cache_gen, items.clone())
                                })
                            })
                        };
                        if let Some((key, loc, gen, items)) = updated {
                            self.store_menu_cache(key, loc, gen, &items);
                        }
                    }
                    SessionRoute::Active => {
                        let merged = {
                            let mut live = self.shell_live_items.borrow_mut();
                            if !merge_late_items(&mut live, late) {
                                return;
                            }
                            live.clone()
                        };
                        if let Some((key, gen)) = self.shell_active_key.borrow().clone() {
                            let active_loc = self.shell_active_location.borrow().clone();
                            self.store_menu_cache(key, active_loc, gen, &merged);
                        }
                        if let Some(window) = self.window.upgrade().filter(|window| window.get_menu() == 3) {
                            self.apply_verified_items_if_safe(&window, &merged);
                        }
                    }
                }
            }
            system::ShellMenuEvent::Submenu { index, items } => {
                if route != SessionRoute::Active {
                    return;
                }
                self.shell_live_subs.borrow_mut().insert(index, items.clone());
                let parent_key = self
                    .shell_live_items
                    .borrow()
                    .iter()
                    .find(|item| item.submenu && item.index == index)
                    .map(shell_item_key);
                if let (Some(ref key), Some((cache_key, cache_gen))) =
                    (&parent_key, self.shell_active_key.borrow().clone())
                {
                    if cache_gen == self.sync_menu_cache_gen() {
                        if let Some(cached) = self.menu_cache.borrow_mut().get_mut(&cache_key) {
                            cached.submenus.insert(key.clone(), items.clone());
                        }
                    }
                }
                let pending_sub = matches!(
                    self.pending_shell_action.borrow().as_ref(),
                    Some(PendingShellAction::InvokeSub { .. })
                );
                if pending_sub {
                    self.run_pending_shell_action();
                }
                let Some(window) = self.window.upgrade() else { return };
                let entries = self.shell_entries(&items, &window);
                let display_index = parent_key
                    .as_deref()
                    .and_then(|key| {
                        self.shell_raw_items
                            .borrow()
                            .iter()
                            .find(|item| item.submenu && shell_item_key(item) == key)
                            .map(|item| item.index)
                    })
                    .unwrap_or(index);
                self.shell_sub_cache.borrow_mut().insert(display_index, entries.clone());
                if window.get_menu() == 3 && window.get_shell_sub_index() == display_index as i32 {
                    window.set_shell_sub_items(model(entries));
                }
            }
        }
    }

    fn expand_shell(&self, index: u32) {
        let Some(window) = self.window.upgrade() else { return };
        let parent_identity = self
            .shell_raw_items
            .borrow()
            .iter()
            .find(|item| item.submenu && item.index == index)
            .map(|item| item.pin_id.clone())
            .unwrap_or_default();
        let resolve_expand = || -> Option<u32> {
            let live = self.shell_live_items.borrow();
            match resolve_live_submenu_by_identity(&live, &parent_identity) {
                FastClickMatch::Found(idx) => Some(idx),
                _ => (!self.shell_from_cache.get())
                    .then(|| live.iter().find(|item| item.submenu && item.index == index).map(|item| item.index))
                    .flatten(),
            }
        };
        if let Some(cached) = self.shell_sub_cache.borrow().get(&index).cloned() {
            window.set_shell_sub_items(model(cached));
            if self.shell_session_ready.get() {
                if let Some(live_idx) = resolve_expand() {
                    if !self.shell_live_subs.borrow().contains_key(&live_idx) {
                        if let Some(session) = self.shell_session.borrow().as_ref() {
                            session.expand(live_idx);
                        }
                    }
                }
            } else {
                *self.pending_shell_action.borrow_mut() = Some(PendingShellAction::Expand {
                    parent_identity,
                    display_index: index,
                });
            }
            return;
        }
        window.set_shell_sub_items(model(Vec::new()));
        if self.shell_session_ready.get() {
            if let Some(live_idx) = resolve_expand() {
                if let Some(session) = self.shell_session.borrow().as_ref() {
                    session.expand(live_idx);
                }
            }
        } else {
            *self.pending_shell_action.borrow_mut() = Some(PendingShellAction::Expand {
                parent_identity,
                display_index: index,
            });
        }
    }

    fn invoke_shell(&self, id: u32) {
        let top_match = self
            .shell_raw_items
            .borrow()
            .iter()
            .find(|item| !item.submenu && item.id == id)
            .map(|item| item.pin_id.clone());
        if let Some(identity) = top_match {
            if self.shell_session_ready.get() {
                if !self.shell_from_cache.get() {
                    if let Some(session) = self.shell_session.borrow_mut().take() {
                        session.invoke(id);
                    }
                    return;
                }
                let matched = resolve_live_command_by_identity(&self.shell_live_items.borrow(), &identity);
                match matched {
                    FastClickMatch::Found(live_id) => {
                        if let Some(session) = self.shell_session.borrow_mut().take() {
                            session.invoke(live_id);
                        }
                    }
                    FastClickMatch::Missing | FastClickMatch::Ambiguous => {
                        self.option_unavailable();
                    }
                }
            } else if self.shell_session.borrow().is_some() {
                self.pending_invoke_session.set(self.menu_sessions.borrow().active());
                *self.pending_shell_action.borrow_mut() = Some(PendingShellAction::Invoke { identity });
            } else {
                self.option_unavailable();
            }
            return;
        }
        let sub_match = self
            .shell_cached_subs
            .borrow()
            .values()
            .find_map(|(parent_identity, items)| {
                items
                    .iter()
                    .find(|item| item.id == id)
                    .map(|item| (parent_identity.clone(), item.pin_id.clone()))
            });
        if let Some((parent_identity, child_identity)) = sub_match {
            if self.shell_session_ready.get() {
                let parent_res =
                    resolve_live_submenu_by_identity(&self.shell_live_items.borrow(), &parent_identity);
                let FastClickMatch::Found(live_idx) = parent_res else {
                    self.option_unavailable();
                    return;
                };
                if let Some(live_sub) = self.shell_live_subs.borrow().get(&live_idx).cloned() {
                    match resolve_live_command_by_identity(&live_sub, &child_identity) {
                        FastClickMatch::Found(live_id) => {
                            if let Some(session) = self.shell_session.borrow_mut().take() {
                                session.invoke(live_id);
                            }
                        }
                        FastClickMatch::Missing | FastClickMatch::Ambiguous => {
                            self.option_unavailable();
                        }
                    }
                    return;
                }
                if self.shell_session.borrow().is_some() {
                    self.pending_invoke_session.set(self.menu_sessions.borrow().active());
                    *self.pending_shell_action.borrow_mut() = Some(PendingShellAction::InvokeSub {
                        parent_identity,
                        child_identity,
                    });
                    if let Some(session) = self.shell_session.borrow().as_ref() {
                        session.expand(live_idx);
                    }
                } else {
                    self.option_unavailable();
                }
                return;
            } else if self.shell_session.borrow().is_some() {
                self.pending_invoke_session.set(self.menu_sessions.borrow().active());
                *self.pending_shell_action.borrow_mut() = Some(PendingShellAction::InvokeSub {
                    parent_identity,
                    child_identity,
                });
                return;
            } else {
                self.option_unavailable();
                return;
            }
        }
        if !self.shell_session_ready.get() {
            self.option_unavailable();
            return;
        }
        if let Some(session) = self.shell_session.borrow_mut().take() {
            session.invoke(id);
        }
    }

    fn menu_closed(&self) {
        self.open_wait_timer.stop();
        self.pending_open.borrow_mut().take();
        self.shell_sub_cache.borrow_mut().clear();
        self.shell_cached_subs.borrow_mut().clear();
        self.shell_displayed_main.borrow_mut().clear();
        self.shell_from_cache.set(false);
        self.shell_showing_placeholders.set(false);
        self.shell_more_loading.set(false);
        if let Some(window) = self.window.upgrade() {
            window.set_more_loading(false);
        }
        let active_id = self.menu_sessions.borrow().active();
        let keeping_for_invoke = self.pending_invoke_session.get() == active_id
            && active_id != 0
            && self.pending_shell_action.borrow().is_some();
        if keeping_for_invoke {
            return;
        }
        self.pending_shell_action.borrow_mut().take();
        self.pending_invoke_session.set(0);
        self.menu_sessions.borrow_mut().clear_active();
        self.shell_raw_items.borrow_mut().clear();
        self.shell_live_items.borrow_mut().clear();
        self.shell_live_subs.borrow_mut().clear();
        self.shell_active_key.borrow_mut().take();
        self.shell_session_ready.set(false);
        if let Some(session) = self.shell_session.borrow_mut().take() {
            session.close();
        }
    }

    fn shell_menu_done(&self, outcome: system::MenuOutcome) {
        match outcome {
            system::MenuOutcome::Closed | system::MenuOutcome::Busy => {}
            system::MenuOutcome::Invoked => {
                self.refresh_on_focus.set(true);
                if self.mode() == 0 {
                    self.folder_changed();
                } else {
                    self.load(0.0, 0.0, false);
                }
            }
            system::MenuOutcome::Elevated => self.tell(self.say(
                "More Windows options is disabled while running as administrator",
                "Más opciones de Windows no se abre con permisos de administrador",
            )),
            system::MenuOutcome::Crashed => self.tell(self.say(
                "The Windows menu closed unexpectedly",
                "El menú de Windows se cerró de forma inesperada",
            )),
            system::MenuOutcome::Hung => self.tell(self.say(
                "The Windows menu stopped responding and was closed",
                "El menú de Windows dejó de responder y se cerró",
            )),
        }
    }

    fn compress_done(&self, id: u64, dest: String, outcome: ZipOutcome) {
        if outcome.cancelled {
            self.dismiss_compress(id);
            return self.tell(self.say("Cancelled", "Cancelado"));
        }
        if let Some(error) = outcome.error {
            let mut shown_in_window = false;
            if let Some(job) = self.compress_jobs.borrow_mut().get_mut(&id) {
                job.failed = true;
                job.paused = false;
                job.calculating = false;
                job.elapsed_timer.stop();
                job.auto_close.stop();
                job.window.set_calculating(false);
                job.window.set_paused(false);
                job.window.set_cancelling(false);
                job.window.set_failed(true);
                job.window.set_error_text(error.as_str().into());
                shown_in_window = true;
            }
            self.update_taskbar_progress();
            if shown_in_window {
                return;
            }
            let start = self.say("It could not be compressed", "No se pudo comprimir");
            return self.tell(format!("{start}. {error}"));
        }
        let Some(zip_path) = outcome.path else {
            self.dismiss_compress(id);
            return;
        };
        let _ = self.finish_progress_window(
            id,
            Some(zip_path.clone()),
            outcome.output_bytes,
            outcome.source_bytes,
            outcome.items_done,
        );
        let label = self.say("Undo compress", "Deshacer compresión");
        let undo = Job::Delete {
            paths: vec![zip_path.clone()],
            forever: false,
        };
        {
            let mut undos = self.undos.borrow_mut();
            undos.push((label, undo));
            if undos.len() > 50 {
                undos.remove(0);
            }
        }
        self.show_undo();
        self.folder_sizes.borrow_mut().mark_ancestors_stale(&zip_path);
        let zip_name = work::name_of(&zip_path);
        let in_dest = self.mode() == 0 && self.location().eq_ignore_ascii_case(&dest);
        let mut message = if in_dest {
            self.say(&format!("Compressed to {zip_name}"), &format!("Comprimido en {zip_name}"))
        } else {
            self.say(&format!("Compressed to {zip_path}"), &format!("Comprimido en {zip_path}"))
        };
        if !outcome.skipped.is_empty() {
            let shown: Vec<&str> = outcome.skipped.iter().take(4).map(String::as_str).collect();
            let extra = outcome.skipped.len().saturating_sub(shown.len());
            let list = if extra > 0 {
                format!("{}, +{extra}", shown.join(", "))
            } else {
                shown.join(", ")
            };
            let note = self.say(
                &format!("{} skipped: {list}", outcome.skipped.len()),
                &format!("{} omitidos: {list}", outcome.skipped.len()),
            );
            message = format!("{message} ({note})");
        }
        if in_dest {
            *self.wanted.borrow_mut() = HashSet::from([zip_path]);
            *self.notice.borrow_mut() = Some(message);
            self.refresh();
        } else {
            self.tell(message);
        }
    }

    fn refresh_games(&self) {
        let turn = self.games_turn.get().wrapping_add(1);
        self.games_turn.set(turn);
        let previous = self.games.borrow().clone();
        std::thread::spawn(move || {
            let found = games::discover(&previous);
            let watcher = GamesWatcher::start(&found.watch_dirs, || {
                let _ = slint::invoke_from_event_loop(|| {
                    current(|explorer| explorer.refresh_games());
                });
            });
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.games_ready(turn, found, watcher));
            });
        });
    }

    fn games_ready(&self, turn: u64, found: games::DiscoveryResult, watcher: GamesWatcher) {
        if turn != self.games_turn.get() {
            return;
        }
        let was_empty = self.games.borrow().is_empty();
        let changed = *self.games.borrow() != found.games;
        *self.games.borrow_mut() = found.games.clone();
        let now_empty = self.games.borrow().is_empty();
        if changed {
            let snapshot = GameCache { games: found.games };
            std::thread::spawn(move || snapshot.save());
        }
        *self.games_watcher.borrow_mut() = Some(watcher);
        if was_empty != now_empty || changed {
            self.show_frame();
        }
        if self.mode() == 5 {
            self.load_games_view(false);
        }
        self.start_game_sizes(turn);
        self.refresh_game_saves();
    }

    fn refresh_game_saves(&self) {
        let turn = self.game_saves_turn.get().wrapping_add(1);
        self.game_saves_turn.set(turn);
        let list = self.games.borrow().clone();
        let store = self.save_store.borrow().clone();
        std::thread::spawn(move || {
            let found = saves::discover_all_saves(&list, &store);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.game_saves_ready(turn, found));
            });
        });
    }

    fn game_saves_ready(&self, turn: u64, found: BTreeMap<String, Vec<SaveFolder>>) {
        if turn != self.game_saves_turn.get() {
            return;
        }
        *self.game_saves.borrow_mut() = found;
        if self.mode() == 5 {
            self.show_facts();
        }
    }

    fn start_game_sizes(&self, turn: u64) {
        self.games_size_stop.borrow().store(true, Ordering::Relaxed);
        let stop = Arc::new(AtomicBool::new(false));
        *self.games_size_stop.borrow_mut() = Arc::clone(&stop);
        let pending: Vec<(String, String)> = self
            .games
            .borrow()
            .iter()
            .filter(|g| g.available && g.size.is_none())
            .map(|g| (g.id.clone(), g.install_path.clone()))
            .collect();
        if pending.is_empty() {
            return;
        }
        std::thread::spawn(move || {
            for (id, path) in pending {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                if let Some(bytes) = games::measure_folder_size(std::path::Path::new(&path), &stop) {
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.game_size_ready(turn, &id, bytes));
                    });
                }
            }
        });
    }

    fn game_size_ready(&self, turn: u64, id: &str, bytes: u64) {
        if turn != self.games_turn.get() {
            return;
        }
        let mut updated = false;
        {
            let mut list = self.games.borrow_mut();
            if let Some(entry) = list.iter_mut().find(|g| g.id == id) {
                if entry.size != Some(bytes) {
                    entry.size = Some(bytes);
                    updated = true;
                }
            }
        }
        if updated {
            if self.mode() == 5 {
                let target_path = format!(":game:{id}");
                let mut changed_idx = None;
                {
                    let mut entries = self.items.entries.borrow_mut();
                    if let Some((idx, entry)) = entries.iter_mut().enumerate().find(|(_, e)| e.path == target_path) {
                        entry.size = bytes;
                        changed_idx = Some(idx);
                    }
                }
                if self.sorting().0 == 2 {
                    self.arrange(false);
                } else if let Some(idx) = changed_idx {
                    let row = self.items.order.borrow().iter().position(|&i| i == idx);
                    if let Some(r) = row {
                        self.items.notify.row_changed(r);
                        if self.cursor() == Some(r) {
                            self.show_facts();
                        }
                    }
                }
            }
            let snapshot = GameCache {
                games: self.games.borrow().clone(),
            };
            std::thread::spawn(move || snapshot.save());
        }
    }

    fn stop_games_work(&self) {
        self.games_size_stop.borrow().store(true, Ordering::Relaxed);
        self.game_saves_page.borrow().mod_calc_stop.store(true, Ordering::Relaxed);
        self.games_watcher.borrow_mut().take();
    }

    fn game_launcher_list(&self) -> Vec<String> {
        let mut launchers: BTreeSet<String> = BTreeSet::new();
        for g in self.games.borrow().iter() {
            launchers.insert(g.launcher.clone());
        }
        let mut list = vec![self.say("All", "Todos")];
        list.extend(launchers);
        list
    }

    fn set_game_launcher(&self, index: i32) {
        let list = self.game_launcher_list();
        let chosen = if index <= 0 {
            String::new()
        } else {
            list.get(index as usize).cloned().unwrap_or_default()
        };
        if *self.game_launcher.borrow() != chosen {
            *self.game_launcher.borrow_mut() = chosen;
            if let Some(window) = self.window.upgrade() {
                window.set_game_launcher(index.max(0));
            }
            if self.mode() == 5 {
                self.arrange_with(false, true);
            }
        }
    }

    fn set_games_grouped(&self, on: bool) {
        if self.settings.borrow().games_group_launcher == on {
            return;
        }
        self.settings.borrow_mut().games_group_launcher = on;
        self.save_soon();
        if let Some(window) = self.window.upgrade() {
            window.set_games_grouped(on);
        }
        if self.mode() == 5 {
            self.arrange_with(false, true);
        }
    }

    fn load_games_view(&self, fresh: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let launchers = self.game_launcher_list();
        let active_launcher = self.game_launcher.borrow().clone();
        let launcher_idx = if active_launcher.is_empty() {
            0
        } else {
            launchers.iter().position(|l| l == &active_launcher).unwrap_or(0)
        };
        if launcher_idx == 0 && !active_launcher.is_empty() {
            self.game_launcher.borrow_mut().clear();
        }
        window.set_game_launchers(model(launchers.into_iter().map(Into::into).collect()));
        window.set_game_launcher(launcher_idx as i32);
        let entries: Vec<Entry> = self
            .games
            .borrow()
            .iter()
            .map(|g| Entry {
                state: State::Here,
                name: g.name.clone(),
                path: format!(":game:{}", g.id),
                folder: true,
                hidden: false,
                online: false,
                size: g.size.unwrap_or(0),
                modified: g.last_played.unwrap_or(0),
            })
            .collect();
        *self.items.entries.borrow_mut() = entries;
        self.arrange(fresh);
        let wanted = self.wanted.take();
        if !wanted.is_empty() {
            self.mark_paths(&wanted);
        }
    }

    fn arrange_games(&self, filter: &str) -> (Vec<usize>, Vec<Group>) {
        let active_launcher = self.game_launcher.borrow().clone();
        let (sort, descending) = self.sorting();
        let grouped = self.settings.borrow().games_group_launcher || sort == 1;
        let games = self.games.borrow();
        let entries = self.items.entries.borrow();
        let by_id: HashMap<&str, &GameEntry> = games.iter().map(|g| (g.id.as_str(), g)).collect();
        let words: Vec<String> = filter
            .trim()
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        let mut indices: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| {
                let id = entry.path.strip_prefix(":game:")?;
                let g = by_id.get(id)?;
                if !active_launcher.is_empty() && g.launcher != active_launcher {
                    return None;
                }
                if !words.is_empty() {
                    let hay = format!(
                        "{} {} {} {} {}",
                        g.name,
                        g.launcher,
                        g.install_path,
                        g.mc_version.as_deref().unwrap_or(""),
                        g.mc_loader.as_deref().unwrap_or("")
                    )
                    .to_lowercase();
                    if !words.iter().all(|w| hay.contains(w.as_str())) {
                        return None;
                    }
                }
                Some(idx)
            })
            .collect();

        let cmp_game = |a: &GameEntry, b: &GameEntry| -> std::cmp::Ordering {
            let ord = match sort {
                0 => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
                1 => a
                    .launcher
                    .to_lowercase()
                    .cmp(&b.launcher.to_lowercase())
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
                2 => a
                    .size
                    .unwrap_or(0)
                    .cmp(&b.size.unwrap_or(0))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
                3 => a
                    .last_played
                    .unwrap_or(0)
                    .cmp(&b.last_played.unwrap_or(0))
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
                4 => a
                    .install_path
                    .to_lowercase()
                    .cmp(&b.install_path.to_lowercase())
                    .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())),
                _ => a.name.to_lowercase().cmp(&b.name.to_lowercase()),
            };
            if descending { ord.reverse() } else { ord }
        };

        let game_of = |idx: usize| -> Option<&GameEntry> {
            entries
                .get(idx)
                .and_then(|e| e.path.strip_prefix(":game:"))
                .and_then(|id| by_id.get(id).copied())
        };

        if grouped && !indices.is_empty() {
            indices.sort_by(|&ia, &ib| match (game_of(ia), game_of(ib)) {
                (Some(a), Some(b)) => {
                    let l_ord = a.launcher.to_lowercase().cmp(&b.launcher.to_lowercase());
                    let l_ord = if sort == 1 && descending { l_ord.reverse() } else { l_ord };
                    l_ord.then_with(|| cmp_game(a, b))
                }
                _ => std::cmp::Ordering::Equal,
            });
            let mut groups = Vec::new();
            let mut start = 0usize;
            while start < indices.len() {
                let title = game_of(indices[start])
                    .map(|g| g.launcher.clone())
                    .unwrap_or_default();
                let mut end = start + 1;
                while end < indices.len()
                    && game_of(indices[end]).is_some_and(|g| g.launcher == title)
                {
                    end += 1;
                }
                groups.push(Group {
                    title,
                    start,
                    count: end - start,
                });
                start = end;
            }
            if groups.len() == 1 {
                groups[0].title.clear();
            }
            (indices, groups)
        } else {
            indices.sort_by(|&ia, &ib| match (game_of(ia), game_of(ib)) {
                (Some(a), Some(b)) => cmp_game(a, b),
                _ => std::cmp::Ordering::Equal,
            });
            let count = indices.len();
            (
                indices,
                vec![Group {
                    title: String::new(),
                    start: 0,
                    count,
                }],
            )
        }
    }

    fn game_icons_ready(&self, px: u32, loaded: Vec<(String, Option<Picture>)>) {
        let mut changed_ids: HashSet<String> = HashSet::new();
        {
            let mut icons = self.game_icons.borrow_mut();
            let mut pending = self.game_icons_pending.borrow_mut();
            for (id, pic) in loaded {
                let key = (id.clone(), px);
                pending.remove(&key);
                let img = pic.map(to_image);
                if img.is_some() {
                    changed_ids.insert(id);
                }
                icons.insert(key, img);
            }
        }
        if changed_ids.is_empty() || self.mode() != 5 {
            return;
        }
        let rows: Vec<usize> = {
            let order = self.items.order.borrow();
            let entries = self.items.entries.borrow();
            (0..order.len())
                .filter(|&row| {
                    entries
                        .get(order[row])
                        .and_then(|e| e.path.strip_prefix(":game:"))
                        .is_some_and(|id| changed_ids.contains(id))
                })
                .collect()
        };
        let selected = self.cursor();
        let mut refresh_facts = false;
        for row in rows {
            self.items.notify.row_changed(row);
            if selected == Some(row) {
                refresh_facts = true;
            }
        }
        if refresh_facts || px == self.fact_icon_pixels() {
            self.show_facts();
        }
    }

    fn game_action(&self, id: &str, action: &str) {
        let target = self
            .games
            .borrow()
            .iter()
            .find(|g| g.id == id)
            .cloned();
        let Some(game) = target else { return };
        match action {
            "folder" => {
                if game.available {
                    self.go(&game.install_path, STEP, 0.0);
                }
            }
            "mods" => {
                if let Some(p) = &game.mods_path {
                    self.go(p, STEP, 0.0);
                }
            }
            "worlds" => {
                if let Some(p) = &game.worlds_path {
                    self.go(p, STEP, 0.0);
                }
            }
            "resourcepacks" => {
                if let Some(p) = &game.resource_packs_path {
                    self.go(p, STEP, 0.0);
                }
            }
            "shaders" => {
                if let Some(p) = &game.shader_packs_path {
                    self.go(p, STEP, 0.0);
                }
            }
            "play" => {
                if game.available {
                    if let Some(launch) = game.launch_target.clone() {
                        let args = game.launch_args.clone();
                        std::thread::spawn(move || {
                            system::launch_target(&launch, &args);
                        });
                    }
                }
            }
            "copy-path" => {
                if let Ok(mut clipboard) = arboard::Clipboard::new() {
                    let _ = clipboard.set_text(game.install_path);
                }
            }
            "properties" => {
                if game.available {
                    self.refresh_on_focus.set(true);
                    system::properties(&[game.install_path], self.owner());
                }
            }
            "saves" => {
                if game.available {
                    self.open_game_saves_page(&game.id, false);
                }
            }
            "backup-saves" => {
                if game.available {
                    let folders: Vec<String> = self
                        .game_saves
                        .borrow()
                        .get(&game.id)
                        .map(|list| list.iter().map(|s| s.path.clone()).collect())
                        .unwrap_or_default();
                    if folders.is_empty() {
                        self.open_game_saves_page(&game.id, false);
                    } else {
                        self.start_backup_job(game, BackupKind::Saves, folders);
                    }
                }
            }
            "backup-mods" => {
                if game.available {
                    self.open_game_saves_page(&game.id, true);
                }
            }
            _ => {}
        }
    }

    fn game_for_selection(&self, marked: &[Entry], location: &str) -> Option<GameEntry> {
        let probe = if marked.len() == 1 && marked[0].folder && marked[0].state == State::Here {
            marked[0].path.as_str()
        } else if marked.is_empty() && !virtual_place(location) {
            location
        } else {
            return None;
        };
        let norm = probe.trim().trim_end_matches(['\\', '/']).to_ascii_lowercase();
        if norm.is_empty() {
            return None;
        }
        self.games.borrow().iter().find(|g| {
            let install = g.install_path.trim().trim_end_matches(['\\', '/']).to_ascii_lowercase();
            let mods = g
                .mods_path
                .as_deref()
                .map(|m| m.trim().trim_end_matches(['\\', '/']).to_ascii_lowercase());
            install == norm || mods.as_deref() == Some(norm.as_str())
        }).cloned()
    }

    fn mod_backup_selected(&self) {
        let marked = self.items.marked_entries();
        let location = self.location();
        if let Some(game) = self.game_for_selection(&marked, &location) {
            self.open_game_saves_page(&game.id, true);
        }
    }

    fn open_game_saves_page(&self, game_id: &str, open_mod_confirm: bool) {
        let dest = format!("{GAME_SAVES}{game_id}");
        {
            let mut page = self.game_saves_page.borrow_mut();
            page.open_mod_confirm_after_load = open_mod_confirm;
        }
        if self.location() == dest {
            if open_mod_confirm {
                self.saves_prepare_mod();
            } else {
                self.load_game_saves_view(game_id, false);
            }
        } else {
            self.go(&dest, STEP, 0.0);
        }
    }

    fn load_game_saves_view(&self, game_id: &str, fresh: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(game) = self.games.borrow().iter().find(|g| g.id == game_id).cloned() else {
            self.items.entries.borrow_mut().clear();
            self.arrange(true);
            window.set_message(self.say("Game not found", "No se encontró el juego").into());
            return;
        };
        let (turn, cached_saves) = {
            let mut page = self.game_saves_page.borrow_mut();
            page.mod_calc_stop.store(true, Ordering::Relaxed);
            page.game_id = game_id.to_string();
            page.loading = true;
            page.turn = page.turn.wrapping_add(1).max(1);
            page.mod_include_whole = false;
            page.restore_path = None;
            let cached = self.game_saves.borrow().get(game_id).cloned().unwrap_or_default();
            if fresh {
                page.saves = cached.iter().cloned().map(|s| (s, 0, None)).collect();
                page.backups.clear();
                page.mod_targets.clear();
            }
            (page.turn, cached)
        };
        window.set_saves_can_backup(!cached_saves.is_empty());
        window.set_saves_mod_confirm(false);
        window.set_saves_mod_calculating(false);
        window.set_saves_mod_whole(false);
        window.set_saves_restore_path(Default::default());
        window.set_saves_restore_text(Default::default());
        self.rebuild_game_saves_entries(fresh);
        if cached_saves.is_empty() && self.game_saves_page.borrow().backups.is_empty() {
            window.set_message(
                self.say(
                    "Searching save folders and backups...",
                    "Buscando partidas y respaldos...",
                )
                .into(),
            );
        }
        let store = self.save_store.borrow().clone();
        let game_id_owned = game.id.clone();
        std::thread::spawn(move || {
            let found_saves = saves::discover_saves(&game, &store);
            let mut detailed_saves: Vec<(SaveFolder, i64, Option<u64>)> = Vec::with_capacity(found_saves.len());
            let stop = AtomicBool::new(false);
            for sf in found_saves {
                let mtime = saves::folder_modified_unix(&sf.path);
                let sz = games::measure_folder_size(std::path::Path::new(&sf.path), &stop);
                detailed_saves.push((sf, mtime, sz));
            }
            let backups = saves::list_backups(&game_id_owned, None);
            let mod_targets = saves::detect_mod_backup_targets(&game);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| {
                    explorer.game_saves_page_ready(turn, &game_id_owned, detailed_saves, backups, mod_targets);
                });
            });
        });
    }

    fn game_saves_page_ready(
        &self,
        turn: u64,
        game_id: &str,
        saves_list: Vec<(SaveFolder, i64, Option<u64>)>,
        backups: Vec<BackupRecord>,
        mod_targets: Vec<String>,
    ) {
        let plain: Vec<SaveFolder> = saves_list.iter().map(|(s, ..)| s.clone()).collect();
        if plain.is_empty() {
            self.game_saves.borrow_mut().remove(game_id);
        } else {
            self.game_saves.borrow_mut().insert(game_id.to_string(), plain);
        }
        let open_mod = {
            let mut page = self.game_saves_page.borrow_mut();
            if page.turn != turn || page.game_id != game_id {
                return;
            }
            page.loading = false;
            page.saves = saves_list;
            page.backups = backups;
            page.mod_targets = mod_targets;
            let flag = page.open_mod_confirm_after_load;
            page.open_mod_confirm_after_load = false;
            flag
        };
        if let Some(window) = self.window.upgrade() {
            let page = self.game_saves_page.borrow();
            window.set_saves_can_backup(!page.saves.is_empty());
            window.set_saves_mod_has_detected(!page.mod_targets.is_empty());
        }
        if self.mode() == 6 {
            self.rebuild_game_saves_entries(false);
            if open_mod {
                self.saves_prepare_mod();
            }
        }
    }

    fn rebuild_game_saves_entries(&self, fresh: bool) {
        let mut entries = Vec::new();
        {
            let page = self.game_saves_page.borrow();
            for (sf, mtime, sz) in &page.saves {
                entries.push(Entry {
                    state: State::Here,
                    name: folder::last_name(&sf.path),
                    path: format!(":save-dir:{}", sf.path),
                    folder: true,
                    hidden: false,
                    online: false,
                    size: sz.unwrap_or(0),
                    modified: *mtime,
                });
            }
            for rec in &page.backups {
                let kind = match rec.manifest.kind {
                    BackupKind::Saves => self.say("Saves backup", "Respaldo de partidas"),
                    BackupKind::Mods => self.say("Mods backup", "Respaldo de mods"),
                };
                let date = saves::format_backup_date(rec.manifest.created_unix);
                entries.push(Entry {
                    state: State::Here,
                    name: format!("{kind} - {date}"),
                    path: format!(":save-bkp:{}", rec.dir.to_string_lossy()),
                    folder: true,
                    hidden: false,
                    online: false,
                    size: rec.manifest.total_bytes,
                    modified: rec.manifest.created_unix,
                });
            }
        }
        *self.items.entries.borrow_mut() = entries;
        self.arrange(fresh);
        if let Some(window) = self.window.upgrade() {
            if self.items.order.borrow().is_empty() && !self.game_saves_page.borrow().loading {
                window.set_message(
                    self.say(
                        "No save folders or backups found yet. Use \"Add folder...\" to set one by hand.",
                        "No se encontraron carpetas de partidas ni respaldos. Usa \"Añadir carpeta...\" para elegir una.",
                    )
                    .into(),
                );
            }
        }
    }

    fn arrange_game_saves(&self, filter: &str) -> (Vec<usize>, Vec<Group>) {
        let words: Vec<String> = filter
            .trim()
            .to_lowercase()
            .split_whitespace()
            .map(String::from)
            .collect();
        let entries = self.items.entries.borrow();
        let mut save_indices = Vec::new();
        let mut backup_indices = Vec::new();
        for (idx, entry) in entries.iter().enumerate() {
            if !words.is_empty() {
                let hay = format!("{} {}", entry.name, entry.path).to_lowercase();
                if !words.iter().all(|w| hay.contains(w.as_str())) {
                    continue;
                }
            }
            if entry.path.starts_with(":save-dir:") {
                save_indices.push(idx);
            } else {
                backup_indices.push(idx);
            }
        }
        let mut order = Vec::with_capacity(save_indices.len() + backup_indices.len());
        let mut groups = Vec::new();
        if !save_indices.is_empty() {
            let start = order.len();
            let count = save_indices.len();
            order.extend(save_indices);
            groups.push(Group {
                title: self.say("Save folders", "Carpetas de partidas"),
                start,
                count,
            });
        }
        if !backup_indices.is_empty() {
            let start = order.len();
            let count = backup_indices.len();
            order.extend(backup_indices);
            groups.push(Group {
                title: self.say("Backups", "Respaldos"),
                start,
                count,
            });
        }
        if groups.is_empty() {
            groups.push(Group {
                title: String::new(),
                start: 0,
                count: 0,
            });
        }
        (order, groups)
    }

    fn active_saves_game(&self) -> Option<GameEntry> {
        let id = self.game_saves_page.borrow().game_id.clone();
        self.games.borrow().iter().find(|g| g.id == id).cloned()
    }

    fn save_item_action(&self, action: &str, path: &str) {
        let game_id = self.game_saves_page.borrow().game_id.clone();
        match action {
            "open" => self.go(path, STEP, 0.0),
            "confirm" => {
                {
                    let mut store = self.save_store.borrow_mut();
                    store.confirm_local(&game_id, path);
                    store.save_async();
                }
                self.load_game_saves_view(&game_id, false);
            }
            "remove" => {
                {
                    let mut store = self.save_store.borrow_mut();
                    store.remove_local(&game_id, path);
                    store.save_async();
                }
                self.load_game_saves_view(&game_id, false);
            }
            "copy-path" => {
                if let Ok(mut clipboard) = arboard::Clipboard::new() {
                    let _ = clipboard.set_text(path.to_string());
                }
            }
            "properties" => {
                self.refresh_on_focus.set(true);
                system::properties(&[path.to_string()], self.owner());
            }
            "restore" => {
                let date = self
                    .game_saves_page
                    .borrow()
                    .backups
                    .iter()
                    .find(|b| b.dir.to_string_lossy() == path)
                    .map(|b| saves::format_backup_date(b.manifest.created_unix))
                    .unwrap_or_default();
                self.saves_ask_restore(path, &date);
            }
            _ => {}
        }
    }

    fn saves_add_folder(&self) {
        let Some(game) = self.active_saves_game() else { return };
        let game_id = game.id.clone();
        system::pick_folder(&game.install_path, self.owner(), move |picked| {
            if let Some(folder) = picked {
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| {
                        {
                            let mut store = explorer.save_store.borrow_mut();
                            store.add_manual_local(&game_id, &folder);
                            store.save_async();
                        }
                        if explorer.mode() == 6 && explorer.game_saves_page.borrow().game_id == game_id {
                            explorer.load_game_saves_view(&game_id, false);
                        }
                    });
                });
            }
        });
    }

    fn saves_backup(&self) {
        let Some(game) = self.active_saves_game() else { return };
        let folders: Vec<String> = self
            .game_saves_page
            .borrow()
            .saves
            .iter()
            .map(|(s, ..)| s.path.clone())
            .collect();
        if !folders.is_empty() {
            self.start_backup_job(game, BackupKind::Saves, folders);
        }
    }

    fn saves_prepare_mod(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(game) = self.active_saves_game() else { return };
        let (targets, stop) = {
            let mut page = self.game_saves_page.borrow_mut();
            page.mod_calc_stop.store(true, Ordering::Relaxed);
            let stop = Arc::new(AtomicBool::new(false));
            page.mod_calc_stop = Arc::clone(&stop);
            window.set_saves_mod_confirm(true);
            window.set_saves_mod_calculating(true);
            window.set_saves_mod_has_detected(!page.mod_targets.is_empty());
            let targets = if page.mod_include_whole {
                vec![game.install_path.clone()]
            } else {
                page.mod_targets.clone()
            };
            (targets, stop)
        };
        if targets.is_empty() {
            window.set_saves_mod_calculating(false);
            window.set_saves_mod_text(
                self.say(
                    "No mod folders were detected. Check the option below to back up the whole game folder.",
                    "No se detectaron carpetas de mods. Marca la opción de abajo para respaldar toda la carpeta del juego.",
                )
                .into(),
            );
            return;
        }
        let count = targets.len();
        std::thread::spawn(move || {
            let (bytes, files) = saves::measure_paths_size(&targets, &stop);
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| {
                    let Some(window) = explorer.window.upgrade() else { return };
                    if explorer.mode() != 6 || !window.get_saves_mod_confirm() {
                        return;
                    }
                    window.set_saves_mod_calculating(false);
                    let sz = folder::size(bytes, explorer.spanish);
                    let whole = explorer.game_saves_page.borrow().mod_include_whole;
                    let text = if whole {
                        explorer.say(
                            &format!("Whole game folder: {sz} ({files} files)."),
                            &format!("Carpeta completa del juego: {sz} ({files} archivos)."),
                        )
                    } else if count == 1 {
                        explorer.say(
                            &format!("1 mod folder: {sz} ({files} files)."),
                            &format!("1 carpeta de mods: {sz} ({files} archivos)."),
                        )
                    } else {
                        explorer.say(
                            &format!("{count} mod folders: {sz} ({files} files)."),
                            &format!("{count} carpetas de mods: {sz} ({files} archivos)."),
                        )
                    };
                    window.set_saves_mod_text(text.into());
                });
            });
        });
    }

    fn saves_toggle_mod_whole(&self, whole: bool) {
        self.game_saves_page.borrow_mut().mod_include_whole = whole;
        self.saves_prepare_mod();
    }

    fn saves_start_mod(&self) {
        let Some(game) = self.active_saves_game() else { return };
        let targets = {
            let page = self.game_saves_page.borrow();
            page.mod_calc_stop.store(true, Ordering::Relaxed);
            if page.mod_include_whole {
                vec![game.install_path.clone()]
            } else {
                page.mod_targets.clone()
            }
        };
        if let Some(window) = self.window.upgrade() {
            window.set_saves_mod_confirm(false);
            window.set_saves_mod_calculating(false);
        }
        if !targets.is_empty() {
            self.start_backup_job(game, BackupKind::Mods, targets);
        }
    }

    fn saves_cancel_mod(&self) {
        self.game_saves_page.borrow().mod_calc_stop.store(true, Ordering::Relaxed);
        if let Some(window) = self.window.upgrade() {
            window.set_saves_mod_confirm(false);
            window.set_saves_mod_calculating(false);
        }
    }

    fn saves_ask_restore(&self, path: &str, date: &str) {
        self.game_saves_page.borrow_mut().restore_path = Some(path.to_string());
        if let Some(window) = self.window.upgrade() {
            window.set_saves_restore_path(path.into());
            let label = self.say(
                &format!("Restore backup from {date}? Current files will be moved to the Recycle Bin first so this can be undone."),
                &format!("¿Restaurar el respaldo del {date}? Los archivos actuales se moverán primero a la Papelera para poder deshacerlo."),
            );
            window.set_saves_restore_text(label.into());
        }
    }

    fn saves_cancel_restore(&self) {
        self.game_saves_page.borrow_mut().restore_path = None;
        if let Some(window) = self.window.upgrade() {
            window.set_saves_restore_path(Default::default());
            window.set_saves_restore_text(Default::default());
        }
    }

    fn saves_confirm_restore(&self) {
        let Some(game) = self.active_saves_game() else { return };
        let Some(path) = self.game_saves_page.borrow_mut().restore_path.take() else { return };
        if let Some(window) = self.window.upgrade() {
            window.set_saves_restore_path(Default::default());
            window.set_saves_restore_text(Default::default());
        }
        self.start_restore_job(game, path);
    }

    fn fact_action(&self, action: &str) {
        let Some(entry) = self.selected() else { return };
        if let Some(id) = entry.path.strip_prefix(":game:") {
            self.game_action(id, action);
        } else if let Some(path) = entry.path.strip_prefix(":save-dir:") {
            self.save_item_action(action, path);
        } else if let Some(path) = entry.path.strip_prefix(":save-bkp:") {
            self.save_item_action(action, path);
        }
    }

    fn quick_look(&self) {
        let Some(main) = self.window.upgrade() else { return };
        let row = {
            let sel = main.get_selected();
            if sel >= 0 {
                Some(sel as usize)
            } else {
                self.items.marked.borrow().iter().next().copied()
            }
        };
        let Some(row) = row else { return };
        if let Some(open_row) = self.quick_look_win.borrow().as_ref().map(|s| s.row) {
            if open_row == row {
                self.close_quick_look();
                return;
            }
            let turn = self.prepare_quick_look_row(row);
            if turn > 0 {
                self.start_quick_look_load(turn);
            }
            self.position_quick_look_window(true);
            return;
        }
        let Some(entry) = self.items.entry(row) else { return };
        if entry.state != State::Here {
            return;
        }
        if self.settings.borrow().details_hint_shown < 4 {
            self.settings.borrow_mut().details_hint_shown = 4;
            main.set_fact_quicklook_hint(false);
            self.save_soon();
        }
        self.stop_details_preview_host();
        let Ok(ql) = QuickLookWindow::new() else { return };
        sync_child_look(&main, &ql.global::<Look>(), &ql.global::<Say>());
        let saved_size = self.settings.borrow().quick_look_size;
        let details_open = self.settings.borrow().quick_look_details;
        ql.set_details_open(details_open);
        let owner = self.owner();
        let owner_dpi = system::window_dpi(owner);
        ql.on_navigate(|delta| {
            current(|explorer| explorer.quick_look_navigate(delta));
        });
        ql.on_open_current(|| {
            current(|explorer| explorer.quick_look_open());
        });
        ql.on_dismiss(|| {
            current(|explorer| explorer.close_quick_look());
        });
        ql.on_preview_box_sync(|bx, by, bw, bh| {
            current(|explorer| explorer.quick_look_box_sync(bx, by, bw, bh));
        });
        ql.on_toggle_details(|open| {
            current(|explorer| explorer.quick_look_toggle_details(open));
        });
        ql.on_copy_path(|| {
            current(|explorer| explorer.quick_look_copy_path());
        });
        ql.on_toggle_open_with(|open| {
            current(|explorer| explorer.quick_look_toggle_open_with(open));
        });
        ql.on_open_with_pick(|idx| {
            current(|explorer| explorer.quick_look_open_with_pick(idx as usize));
        });
        ql.on_choose_app_pick(|| {
            current(|explorer| explorer.quick_look_choose_app());
        });
        ql.window().on_close_requested(|| {
            current(|explorer| explorer.close_quick_look());
            slint::CloseRequestResponse::HideWindow
        });
        if ql.show().is_err() {
            return;
        }
        {
            use slint::winit_030::winit::event::WindowEvent as WinitEvent;
            use slint::winit_030::{EventResult, WinitWindowAccessor};
            ql.window().on_winit_window_event(|_, event| {
                match event {
                    WinitEvent::Focused(true) => {
                        let _ = slint::invoke_from_event_loop(|| {
                            current(|explorer| {
                                if let Some(state) = explorer.quick_look_win.borrow().as_ref() {
                                    state.window.invoke_focus_keys();
                                }
                            });
                        });
                    }
                    WinitEvent::Focused(false) => {
                        slint::Timer::single_shot(Duration::from_millis(70), || {
                            current(|explorer| explorer.quick_look_focus_lost());
                        });
                    }
                    WinitEvent::Resized(_) => {
                        let _ = slint::invoke_from_event_loop(|| {
                            current(|explorer| explorer.quick_look_resized());
                        });
                    }
                    WinitEvent::ScaleFactorChanged { .. } => {
                        let _ = slint::invoke_from_event_loop(|| {
                            current(|explorer| explorer.quick_look_scale_changed());
                        });
                        slint::Timer::single_shot(Duration::from_millis(80), || {
                            current(|explorer| explorer.sync_quick_look_host());
                        });
                    }
                    WinitEvent::Moved(_) => {
                        let _ = slint::invoke_from_event_loop(|| {
                            current(|explorer| explorer.sync_quick_look_host());
                        });
                    }
                    WinitEvent::RedrawRequested => {
                        let needs_place = current(|explorer| {
                            explorer.quick_look_win.borrow().as_ref().is_some_and(|s| !s.placed)
                        })
                        .unwrap_or(false);
                        if needs_place {
                            let _ = slint::invoke_from_event_loop(|| {
                                current(|explorer| explorer.position_quick_look_window(false));
                            });
                        }
                    }
                    _ => {}
                }
                EventResult::Propagate
            });
        }
        *self.quick_look_win.borrow_mut() = Some(QuickLookState {
            window: ql,
            row,
            entry,
            turn: 0,
            placed: false,
            user_resized: saved_size.is_some(),
            pending_saved_size: saved_size,
            last_dpi: owner_dpi,
            opened_at: Instant::now(),
            details_open,
            open_with_open: false,
            choosing_app: false,
            open_with_turn: 0,
            open_with_ext: String::new(),
            open_with_ids: Vec::new(),
            path_copied_timer: slint::Timer::default(),
            programmatic_until: Some(Instant::now() + Duration::from_millis(450)),
            box_rect: (0.0, 0.0, 0.0, 0.0),
            settle_timer: slint::Timer::default(),
            folder_size_stop: Arc::new(AtomicBool::new(false)),
            host: None,
            host_timeout: slint::Timer::default(),
        });
        self.position_quick_look_window(true);
        let _ = slint::invoke_from_event_loop(|| {
            current(|explorer| explorer.position_quick_look_window(true));
        });
        slint::Timer::single_shot(Duration::from_millis(30), || {
            current(|explorer| explorer.position_quick_look_window(false));
        });
        let turn = self.prepare_quick_look_row(row);
        if turn > 0 {
            self.start_quick_look_load(turn);
        }
    }

    fn position_quick_look_window(&self, force: bool) {
        let owner = self.owner();
        {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            if state.placed && !force {
                return;
            }
            let child_hwnd = window_hwnd(state.window.window());
            if child_hwnd == 0 {
                return;
            }
            let Some((_, _, mut cur_w, mut cur_h)) = system::window_rect(child_hwnd) else { return };
            if cur_w <= 0 || cur_h <= 0 {
                return;
            }
            state.programmatic_until = Some(Instant::now() + Duration::from_millis(450));
            system::set_window_owner(child_hwnd, owner);
            let work = system::monitor_work_area_for_window(owner)
                .unwrap_or_else(|| system::monitor_work_areas().into_iter().next().unwrap_or((0, 0, 1280, 800)));
            let area = vec![work];
            let base = system::window_rect(owner)
                .map(|(mx, my, mw, mh)| (mx + (mw - cur_w) / 2, my + (mh - cur_h) / 2))
                .unwrap_or((work.0 + 40, work.1 + 40));
            let (tx, ty) = clamp_window_position(base, (cur_w, cur_h), &area);
            system::set_window_position(child_hwnd, tx, ty);
            let actual_dpi = system::window_dpi(child_hwnd);
            state.last_dpi = actual_dpi;
            let dpr = (actual_dpi as f32 / 96.0).max(1.0);
            let look_scale = state.window.global::<Look>().get_scale().max(0.5);
            let work_w = (work.2 - work.0).max(480);
            let work_h = (work.3 - work.1).max(360);
            let max_w = ((work_w as f32) * 0.90).round() as i32;
            let max_h = ((work_h as f32) * 0.90).round() as i32;
            let min_w = (460.0 * look_scale * dpr).round() as i32;
            let min_h = (360.0 * look_scale * dpr).round() as i32;
            if let Some(sz) = state.pending_saved_size.take() {
                let pw = ((sz.width as f32) * dpr).round() as i32;
                let ph = ((sz.height as f32) * dpr).round() as i32;
                let w = pw.clamp(min_w.min(max_w), max_w).max(200);
                let h = ph.clamp(min_h.min(max_h), max_h).max(200);
                state.window.window().set_size(slint::PhysicalSize::new(w as u32, h as u32));
                cur_w = w;
                cur_h = h;
            } else if cur_w > max_w || cur_h > max_h {
                let w = cur_w.clamp(min_w.min(max_w), max_w).max(200);
                let h = cur_h.clamp(min_h.min(max_h), max_h).max(200);
                state.window.window().set_size(slint::PhysicalSize::new(w as u32, h as u32));
                cur_w = w;
                cur_h = h;
            }
            let base2 = system::window_rect(owner)
                .map(|(mx, my, mw, mh)| (mx + (mw - cur_w) / 2, my + (mh - cur_h) / 2))
                .unwrap_or((work.0 + (work_w - cur_w) / 2, work.1 + (work_h - cur_h) / 2));
            let (tx2, ty2) = clamp_window_position(base2, (cur_w, cur_h), &area);
            system::set_window_position(child_hwnd, tx2, ty2);
            system::bring_to_front(child_hwnd);
            state.window.invoke_focus_keys();
            state.placed = true;
        }
        self.sync_quick_look_host();
        slint::Timer::single_shot(Duration::from_millis(60), || {
            current(|explorer| explorer.sync_quick_look_host());
        });
    }

    fn quick_look_scale_changed(&self) {
        let reload = {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            state.programmatic_until = Some(Instant::now() + Duration::from_millis(500));
            let child_hwnd = window_hwnd(state.window.window());
            let new_dpi = system::window_dpi(child_hwnd);
            if let Some(work) = system::monitor_work_area_for_window(child_hwnd) {
                let work_w = (work.2 - work.0).max(480);
                let work_h = (work.3 - work.1).max(360);
                let max_w = ((work_w as f32) * 0.90).round() as i32;
                let max_h = ((work_h as f32) * 0.90).round() as i32;
                let cur = state.window.window().size();
                if (cur.width as i32) > max_w || (cur.height as i32) > max_h {
                    let nw = (cur.width as i32).min(max_w).max(200);
                    let nh = (cur.height as i32).min(max_h).max(200);
                    state.window.window().set_size(slint::PhysicalSize::new(nw as u32, nh as u32));
                    if let Some((x, y, _, _)) = system::window_rect(child_hwnd) {
                        let (cx, cy) = clamp_window_position((x, y), (nw, nh), &[work]);
                        system::set_window_position(child_hwnd, cx, cy);
                    }
                }
            }
            let dpi_changed = new_dpi != state.last_dpi;
            state.last_dpi = new_dpi;
            if dpi_changed && state.host.is_some() {
                if let Some(host) = state.host.take() {
                    host.stop();
                }
                Some((state.turn, state.entry.path.clone()))
            } else {
                None
            }
        };
        if let Some((turn, path)) = reload {
            slint::Timer::single_shot(Duration::from_millis(90), move || {
                current(|explorer| explorer.start_quick_look_shell_host(turn, path));
            });
        } else {
            self.sync_quick_look_host();
            if let Some(state) = self.quick_look_win.borrow().as_ref() {
                if let Some(host) = state.host.as_ref() {
                    host.force_sync();
                }
            }
        }
    }

    fn apply_quick_look_content_size(&self, aspect: Option<f32>, is_pdf: bool) {
        let owner = self.owner();
        let resized = {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            if state.user_resized {
                return;
            }
            let child_hwnd = window_hwnd(state.window.window());
            let target_hwnd = if child_hwnd != 0 { child_hwnd } else { owner };
            let work = system::monitor_work_area_for_window(owner)
                .or_else(|| system::monitor_work_area_for_window(target_hwnd))
                .unwrap_or_else(|| system::monitor_work_areas().into_iter().next().unwrap_or((0, 0, 1280, 800)));
            let dpr = (system::window_dpi(target_hwnd) as f32 / 96.0)
                .max(state.window.window().scale_factor())
                .max(1.0);
            let look_scale = state.window.global::<Look>().get_scale().max(0.5);
            let (mut tw, th) = quick_look_target_size(aspect, is_pdf, work, dpr, look_scale);
            if state.details_open {
                let max_w = (((work.2 - work.0).max(480) as f32) * 0.90).round() as i32;
                let extra = (249.0 * look_scale * dpr).round() as i32;
                tw = (tw + extra).min(max_w);
            }
            let cur = state.window.window().size();
            if (cur.width as i32 - tw).abs() < 6 && (cur.height as i32 - th).abs() < 6 {
                return;
            }
            state.programmatic_until = Some(Instant::now() + Duration::from_millis(350));
            state.window.window().set_size(slint::PhysicalSize::new(tw.max(200) as u32, th.max(200) as u32));
            if child_hwnd != 0 {
                let area = vec![work];
                let work_w = (work.2 - work.0).max(1);
                let work_h = (work.3 - work.1).max(1);
                let base = system::window_rect(owner)
                    .map(|(mx, my, mw, mh)| (mx + (mw - tw) / 2, my + (mh - th) / 2))
                    .unwrap_or((work.0 + (work_w - tw) / 2, work.1 + (work_h - th) / 2));
                let (tx, ty) = clamp_window_position(base, (tw, th), &area);
                system::set_window_position(child_hwnd, tx, ty);
            }
            true
        };
        if resized {
            self.sync_quick_look_host();
        }
    }

    fn quick_look_box_sync(&self, bx: f32, by: f32, bw: f32, bh: f32) {
        {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            state.box_rect = (bx, by, bw, bh);
        }
        self.sync_quick_look_host();
    }

    fn quick_look_resized(&self) {
        let save_logical = {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            let manual = state.placed
                && state
                    .programmatic_until
                    .is_none_or(|until| Instant::now() > until);
            if manual {
                let hwnd = window_hwnd(state.window.window());
                let dpr = (system::window_dpi(hwnd) as f32 / 96.0)
                    .max(state.window.window().scale_factor())
                    .max(1.0);
                let sz = state.window.window().size();
                let lw = (sz.width as f32 / dpr).round() as i32;
                let lh = (sz.height as f32 / dpr).round() as i32;
                if lw >= 360 && lh >= 280 {
                    state.user_resized = true;
                    Some(WindowSize { width: lw, height: lh })
                } else {
                    None
                }
            } else {
                None
            }
        };
        if let Some(sz) = save_logical {
            self.settings.borrow_mut().quick_look_size = Some(sz);
            self.save_soon();
        }
        self.sync_quick_look_host();
    }

    fn sync_quick_look_host(&self) {
        let slot = self.quick_look_win.borrow();
        let Some(state) = slot.as_ref() else { return };
        if let Some(host) = state.host.as_ref() {
            let rect = self.quick_look_preview_rect(state);
            host.resize(rect);
        }
    }

    fn quick_look_navigate(&self, delta: i32) {
        let total = self.items.order.borrow().len();
        if total == 0 {
            return;
        }
        let cur = self
            .quick_look_win
            .borrow()
            .as_ref()
            .map_or(0, |s| s.row);
        let next = (cur as isize + delta as isize).clamp(0, (total - 1) as isize) as usize;
        if next == cur {
            return;
        }
        self.choose(next as i32);
        let turn = self.prepare_quick_look_row(next);
        if turn == 0 {
            return;
        }
        let mut slot = self.quick_look_win.borrow_mut();
        if let Some(state) = slot.as_mut() {
            state.settle_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(120),
                move || {
                    current(|explorer| explorer.start_quick_look_load(turn));
                },
            );
        }
    }

    fn quick_look_toggle_details(&self, open: bool) {
        self.settings.borrow_mut().quick_look_details = open;
        self.save_soon();
        let owner = self.owner();
        {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            state.details_open = open;
            if open {
                let child_hwnd = window_hwnd(state.window.window());
                let work = system::monitor_work_area_for_window(child_hwnd)
                    .or_else(|| system::monitor_work_area_for_window(owner))
                    .unwrap_or_else(|| system::monitor_work_areas().into_iter().next().unwrap_or((0, 0, 1280, 800)));
                let dpr = (system::window_dpi(child_hwnd) as f32 / 96.0)
                    .max(state.window.window().scale_factor())
                    .max(1.0);
                let look_scale = state.window.global::<Look>().get_scale().max(0.5);
                let max_w = (((work.2 - work.0).max(480) as f32) * 0.90).round() as i32;
                let cur = state.window.window().size();
                let wanted = ((cur.width as i32) + (249.0 * look_scale * dpr).round() as i32).min(max_w);
                if wanted > (cur.width as i32) + 8 {
                    state.programmatic_until = Some(Instant::now() + Duration::from_millis(350));
                    state.window.window().set_size(slint::PhysicalSize::new(wanted as u32, cur.height));
                    if let Some((x, y, _, h)) = system::window_rect(child_hwnd) {
                        let (cx, cy) = clamp_window_position((x, y), (wanted, h), &[work]);
                        system::set_window_position(child_hwnd, cx, cy);
                    }
                }
            }
        }
        self.sync_quick_look_host();
    }

    fn quick_look_copy_path(&self) {
        let mut slot = self.quick_look_win.borrow_mut();
        let Some(state) = slot.as_mut() else { return };
        let path = state.window.get_full_path().to_string();
        if path.is_empty() {
            return;
        }
        if let Ok(mut clipboard) = arboard::Clipboard::new() {
            let _ = clipboard.set_text(path);
            state.window.set_path_copied(true);
            state.path_copied_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(1600),
                || {
                    current(|explorer| {
                        if let Some(st) = explorer.quick_look_win.borrow().as_ref() {
                            st.window.set_path_copied(false);
                        }
                    });
                },
            );
        }
    }

    fn quick_look_toggle_open_with(&self, open: bool) {
        let mut slot = self.quick_look_win.borrow_mut();
        let Some(state) = slot.as_mut() else { return };
        state.open_with_open = open;
        if let Some(host) = state.host.as_ref() {
            host.set_visible(!open);
            if !open {
                host.force_sync();
            }
        }
    }

    fn quick_look_open_with_pick(&self, index: usize) {
        let picked = {
            let slot = self.quick_look_win.borrow();
            let Some(state) = slot.as_ref() else { return };
            let app_id = state.open_with_ids.get(index).cloned();
            app_id.map(|id| (state.entry.path.clone(), state.open_with_ext.clone(), id))
        };
        let Some((path, ext, app_id)) = picked else { return };
        self.close_quick_look_with_focus(false);
        self.refresh_on_focus.set(true);
        system::open_with(&[path], &ext, &app_id);
    }

    fn quick_look_choose_app(&self) {
        let path = {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            state.choosing_app = true;
            state.entry.path.clone()
        };
        let owner = self.owner();
        self.close_quick_look_with_focus(false);
        self.refresh_on_focus.set(true);
        system::choose_app(&path, owner);
    }

    fn quick_look_focus_lost(&self) {
        let action = {
            let slot = self.quick_look_win.borrow();
            let Some(state) = slot.as_ref() else { return };
            if state.opened_at.elapsed() < Duration::from_millis(350)
                || state.open_with_open
                || state.choosing_app
            {
                return;
            }
            let ql_hwnd = window_hwnd(state.window.window());
            if system::is_window_or_descendant_foreground(ql_hwnd) {
                return;
            }
            let fg = system::foreground_window();
            fg != 0 && fg == self.owner()
        };
        self.close_quick_look_with_focus(action);
    }

    fn quick_look_open(&self) {
        let row = self.quick_look_win.borrow().as_ref().map(|s| s.row);
        self.close_quick_look();
        if let Some(r) = row {
            self.open(r as i32);
        }
    }

    fn close_quick_look(&self) {
        self.close_quick_look_with_focus(true);
    }

    fn close_quick_look_with_focus(&self, restore_focus: bool) {
        let closed_row = if let Some(mut state) = self.quick_look_win.borrow_mut().take() {
            let row = state.row;
            state.settle_timer.stop();
            state.path_copied_timer.stop();
            state.folder_size_stop.store(true, Ordering::Relaxed);
            state.host_timeout.stop();
            if let Some(host) = state.host.take() {
                host.stop();
            }
            let _ = state.window.hide();
            Some(row)
        } else {
            None
        };
        if restore_focus && closed_row.is_some() {
            let owner = self.owner();
            if owner != 0 {
                system::bring_to_front(owner);
            }
            if let Some(main) = self.window.upgrade() {
                main.invoke_focus_keys();
            }
        }
        self.details_overlay_changed();
    }

    fn quick_look_preview_rect(&self, state: &QuickLookState) -> (i32, i32, i32, i32) {
        let win = &state.window;
        let hwnd = window_hwnd(win.window());
        let dpr = win.window().scale_factor().max(1.0);
        let (cli_w, cli_h) = system::window_client_size(hwnd).unwrap_or_else(|| {
            let phys = win.window().size();
            (phys.width as i32, phys.height as i32)
        });
        let (bx, by, bw, bh) = state.box_rect;
        if bw >= 20.0 && bh >= 20.0 {
            let x = ((bx + 1.0) * dpr).round() as i32;
            let y = ((by + 1.0) * dpr).round() as i32;
            let max_w = (cli_w - x).max(16);
            let max_h = (cli_h - y).max(16);
            let w = (((bw - 2.0) * dpr).round() as i32).clamp(16, max_w);
            let h = (((bh - 2.0) * dpr).round() as i32).clamp(16, max_h);
            return (x.max(0), y.max(0), w, h);
        }
        let look_scale = win.global::<Look>().get_scale().max(0.5);
        let pad_x = (15.0 * dpr).round() as i32;
        let top = (37.0 * dpr).round() as i32;
        let bottom = ((32.0 * look_scale + 30.0) * dpr).round() as i32;
        let w = (cli_w - pad_x * 2).max(16);
        let h = (cli_h - top - bottom).max(16);
        (pad_x, top, w, h)
    }

    fn prepare_quick_look_row(&self, row: usize) -> u64 {
        let Some(entry) = self.items.entry(row) else {
            self.close_quick_look();
            return 0;
        };
        let total = self.items.order.borrow().len();
        let mut slot = self.quick_look_win.borrow_mut();
        let Some(state) = slot.as_mut() else { return 0 };
        state.settle_timer.stop();
        state.folder_size_stop.store(true, Ordering::Relaxed);
        state.host_timeout.stop();
        if let Some(host) = state.host.take() {
            host.stop();
        }
        state.row = row;
        state.entry = entry.clone();
        state.turn = state.turn.wrapping_add(1).max(1);
        state.open_with_open = false;
        state.choosing_app = false;
        state.path_copied_timer.stop();
        let win = &state.window;
        win.set_item_name(entry.name.as_str().into());
        let counter = if self.spanish {
            format!("{} de {total}", row + 1)
        } else {
            format!("{} of {total}", row + 1)
        };
        win.set_counter_text(counter.into());
        win.set_footer_info(Default::default());
        win.set_can_prev(row > 0);
        win.set_can_next(row + 1 < total);
        win.set_zoom(1.0);
        win.set_preview_mode(0);
        win.set_code_lines(model(Vec::new()));
        win.set_list_rows(model(Vec::new()));
        win.set_summary_text(Default::default());
        win.set_folder_size_text(Default::default());
        win.set_detail_facts(model(Vec::new()));
        win.set_path_copied(false);
        win.set_open_with_shown(false);
        let is_game = entry.path.starts_with(":game:");
        win.set_full_path(if is_game { Default::default() } else { entry.path.as_str().into() });
        let ext = if entry.folder || is_game {
            String::new()
        } else {
            std::path::Path::new(&entry.path)
                .extension()
                .and_then(|e| e.to_str())
                .map(|e| e.to_ascii_lowercase())
                .unwrap_or_default()
        };
        let can_ow = !ext.is_empty() && entry.state == State::Here;
        win.set_can_open_with(can_ow);
        let ow_fetch = if can_ow {
            if state.open_with_ext != ext || state.open_with_ids.is_empty() {
                state.open_with_turn = state.open_with_turn.wrapping_add(1).max(1);
                state.open_with_ext = ext.clone();
                state.open_with_ids.clear();
                win.set_open_with_apps(model(Vec::new()));
                Some((state.open_with_turn, ext, self.slot_pixels(18.0, true)))
            } else {
                None
            }
        } else {
            state.open_with_ext.clear();
            state.open_with_ids.clear();
            win.set_open_with_apps(model(Vec::new()));
            None
        };
        let turn = state.turn;
        drop(slot);
        if let Some((ow_turn, ext, icon_px)) = ow_fetch {
            std::thread::spawn(move || {
                let apps = system::open_with_apps(&ext, icon_px);
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.quick_look_open_with_ready(ow_turn, ext, apps));
                });
            });
        }
        turn
    }

    fn quick_look_open_with_ready(&self, ow_turn: u64, ext: String, apps: Vec<system::OpenWithApp>) {
        let mut slot = self.quick_look_win.borrow_mut();
        let Some(state) = slot.as_mut() else { return };
        if state.open_with_turn != ow_turn || state.open_with_ext != ext {
            return;
        }
        let mut ids = Vec::with_capacity(apps.len());
        let mut rows = Vec::with_capacity(apps.len());
        for app in apps {
            ids.push(app.id);
            let (has_icon, icon) = match app.icon {
                Some(picture) => (true, to_image(picture)),
                None => (false, Image::default()),
            };
            rows.push(AppEntry {
                name: app.name.into(),
                icon,
                has_icon,
            });
        }
        state.open_with_ids = ids;
        state.window.set_open_with_apps(model(rows));
    }

    fn start_quick_look_load(&self, turn: u64) {
        let (entry, max_img_px, fallback_px, spanish) = {
            let slot = self.quick_look_win.borrow();
            let Some(state) = slot.as_ref() else { return };
            if state.turn != turn {
                return;
            }
            let dpr = state.window.window().scale_factor().max(1.0);
            let max_img = (1400.0 * dpr).round().clamp(800.0, 2048.0) as u32;
            let fallback_px = (96.0 * dpr).round().clamp(64.0, 256.0) as u32;
            (state.entry.clone(), max_img, fallback_px, self.spanish)
        };
        if let Some(id) = entry.path.strip_prefix(":game:") {
            if let Some(game) = self.games.borrow().iter().find(|g| g.id == id).cloned() {
                let art_px = (160.0 * self.window.upgrade().map_or(1.0, |w| w.window().scale_factor()))
                    .round()
                    .clamp(128.0, 320.0) as u32;
                let kind_text = match (&game.mc_version, &game.mc_loader) {
                    (Some(v), Some(l)) => format!("{} · {v} · {l}", game.launcher),
                    (Some(v), None) => format!("{} · {v}", game.launcher),
                    (None, Some(l)) => format!("{} · {l}", game.launcher),
                    (None, None) => game.launcher.clone(),
                };
                let size_text = game.size.map(|b| folder::size(b, spanish)).unwrap_or_default();
                let played_text = game
                    .last_played
                    .filter(|&t| t > 0)
                    .map(|t| {
                        let d = folder::date(t, spanish);
                        if spanish { format!("Último jugado: {d}") } else { format!("Last played: {d}") }
                    })
                    .unwrap_or_default();
                let saves_count = self.game_saves.borrow().get(&game.id).map_or(0, Vec::len);
                let saves_note = if saves_count > 0 {
                    if spanish {
                        if saves_count == 1 {
                            "\n1 carpeta de partidas detectada".to_string()
                        } else {
                            format!("\n{saves_count} carpetas de partidas detectadas")
                        }
                    } else if saves_count == 1 {
                        "\n1 save folder detected".to_string()
                    } else {
                        format!("\n{saves_count} save folders detected")
                    }
                } else {
                    String::new()
                };
                let summary = format!("{}{saves_note}", game.install_path);
                let install_path = game.install_path.clone();
                let mut game_facts: Vec<(String, String)> = Vec::new();
                game_facts.push((
                    if spanish { "Plataforma".to_string() } else { "Launcher".to_string() },
                    game.launcher.clone(),
                ));
                if !size_text.is_empty() {
                    game_facts.push((
                        if spanish { "Tamaño".to_string() } else { "Size".to_string() },
                        size_text.clone(),
                    ));
                }
                if !played_text.is_empty() {
                    game_facts.push((
                        if spanish { "Último jugado".to_string() } else { "Last played".to_string() },
                        game.last_played.map(|t| folder::date(t, spanish)).unwrap_or_default(),
                    ));
                }
                let art_path = game.icon_path.clone();
                let exe_path = game.exe_path.clone();
                std::thread::spawn(move || {
                    system::prepare_thread();
                    let pic = system::game_art(art_path.as_deref(), exe_path.as_deref(), art_px);
                    system::finish_thread();
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| {
                            explorer.quick_look_game_ready(
                                turn,
                                pic,
                                kind_text,
                                size_text,
                                played_text,
                                summary,
                                game_facts,
                                install_path,
                            );
                        });
                    });
                });
                return;
            }
        }
        let path = entry.path.clone();
        let is_dir = entry.folder;
        let size = entry.size;
        let modified = entry.modified;
        let kind_label = String::new();
        std::thread::spawn(move || {
            system::prepare_thread();
            let content = quicklook::load_preview(
                &path,
                is_dir,
                size,
                modified,
                &kind_label,
                max_img_px,
                fallback_px,
                spanish,
            );
            let details = quicklook::load_details(&path, is_dir, size, modified, &content, spanish);
            let (aspect, is_pdf) = quicklook::content_aspect_hint(std::path::Path::new(&path), &content);
            system::finish_thread();
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.quick_look_content_ready(turn, content, Some(details), aspect, is_pdf));
            });
        });
    }

    fn quick_look_game_ready(
        &self,
        turn: u64,
        pic: Option<Picture>,
        kind: String,
        size: String,
        modified: String,
        summary: String,
        facts: Vec<(String, String)>,
        install_path: String,
    ) {
        let slot = self.quick_look_win.borrow();
        let Some(state) = slot.as_ref() else { return };
        if state.turn != turn {
            return;
        }
        let win = &state.window;
        if let Some(p) = pic {
            win.set_fallback_icon(to_image(p));
            win.set_has_fallback_icon(true);
        } else {
            win.set_fallback_icon(self.icon("games", 160));
            win.set_has_fallback_icon(true);
        }
        win.set_fallback_kind(kind.into());
        win.set_fallback_size(size.into());
        win.set_fallback_modified(modified.into());
        win.set_summary_text(summary.into());
        win.set_full_path(install_path.into());
        let fact_rows: Vec<Fact> = facts
            .into_iter()
            .map(|(n, v)| Fact { name: n.into(), value: v.into() })
            .collect();
        win.set_detail_facts(model(fact_rows));
        win.set_preview_mode(6);
    }

    fn quick_look_content_ready(
        &self,
        turn: u64,
        content: PreviewContent,
        details: Option<quicklook::QuickDetails>,
        aspect: Option<f32>,
        is_pdf: bool,
    ) {
        let is_current = self
            .quick_look_win
            .borrow()
            .as_ref()
            .is_some_and(|s| s.turn == turn);
        if !is_current {
            return;
        }
        self.apply_quick_look_content_size(aspect, is_pdf);
        let mut launch_folder_size: Option<(String, Arc<AtomicBool>)> = None;
        let mut launch_shell_handler: Option<String> = None;
        {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            if state.turn != turn {
                return;
            }
            let win = &state.window;
            if let Some(det) = details {
                let fact_rows: Vec<Fact> = det
                    .facts
                    .into_iter()
                    .map(|(n, v)| Fact { name: n.into(), value: v.into() })
                    .collect();
                win.set_detail_facts(model(fact_rows));
                win.set_full_path(det.path.into());
            }
            match content {
                PreviewContent::Image { picture, info } => {
                    win.set_image_width(picture.width as f32);
                    win.set_image_height(picture.height as f32);
                    win.set_preview_image(to_image(picture));
                    win.set_footer_info(info.into());
                    win.set_preview_mode(1);
                }
                PreviewContent::Text { lines, note } => {
                    let rows: Vec<CodeLine> = lines
                        .into_iter()
                        .map(|l| CodeLine {
                            number: l.number.into(),
                            spans: model(
                                l.spans
                                    .into_iter()
                                    .map(|s| CodeSpan {
                                        text: s.text.into(),
                                        tone: s.tone,
                                    })
                                    .collect(),
                            ),
                        })
                        .collect();
                    win.set_code_lines(model(rows));
                    win.set_footer_info(note.into());
                    win.set_preview_mode(2);
                }
                PreviewContent::Folder { count_text, items } => {
                    let rows: Vec<PreviewRow> = items
                        .into_iter()
                        .map(|it| PreviewRow {
                            name: it.name.into(),
                            detail: it.detail.into(),
                            is_dir: it.is_dir,
                        })
                        .collect();
                    win.set_summary_text(count_text.into());
                    win.set_folder_size_text(self.say("Calculating...", "Calculando...").into());
                    win.set_list_rows(model(rows));
                    win.set_preview_mode(3);
                    let stop = Arc::new(AtomicBool::new(false));
                    state.folder_size_stop = Arc::clone(&stop);
                    launch_folder_size = Some((state.entry.path.clone(), stop));
                }
                PreviewContent::Archive { summary, items } => {
                    let rows: Vec<PreviewRow> = items
                        .into_iter()
                        .map(|it| PreviewRow {
                            name: it.name.into(),
                            detail: it.detail.into(),
                            is_dir: it.is_dir,
                        })
                        .collect();
                    win.set_summary_text(summary.into());
                    win.set_list_rows(model(rows));
                    win.set_preview_mode(4);
                }
                PreviewContent::ShellHandler => {
                    launch_shell_handler = Some(state.entry.path.clone());
                }
                PreviewContent::Fallback {
                    icon,
                    kind,
                    size,
                    modified,
                } => {
                    if let Some(pic) = icon {
                        win.set_fallback_icon(to_image(pic));
                        win.set_has_fallback_icon(true);
                    } else {
                        win.set_fallback_icon(Image::default());
                        win.set_has_fallback_icon(false);
                    }
                    win.set_fallback_kind(kind.into());
                    win.set_fallback_size(size.into());
                    win.set_fallback_modified(modified.into());
                    win.set_preview_mode(6);
                }
            }
        }
        if let Some((path, stop)) = launch_folder_size {
            std::thread::spawn(move || {
                if let Some(bytes) = games::measure_folder_size(std::path::Path::new(&path), &stop) {
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| {
                            if let Some(state) = explorer.quick_look_win.borrow().as_ref() {
                                if state.turn == turn {
                                    state
                                        .window
                                        .set_folder_size_text(folder::size(bytes, explorer.spanish).into());
                                }
                            }
                        });
                    });
                }
            });
        }
        if let Some(path) = launch_shell_handler {
            slint::Timer::single_shot(Duration::from_millis(35), move || {
                current(|explorer| explorer.start_quick_look_shell_host(turn, path));
            });
        }
    }

    fn start_quick_look_shell_host(&self, turn: u64, path: String) {
        self.stop_details_preview_host();
        let target = {
            let slot = self.quick_look_win.borrow();
            let Some(state) = slot.as_ref() else { return };
            if state.turn != turn {
                return;
            }
            let hwnd = window_hwnd(state.window.window());
            if hwnd == 0 {
                return;
            }
            let rect = self.quick_look_preview_rect(state);
            let bg = state.window.global::<Look>().get_pane();
            (hwnd, rect, [bg.red(), bg.green(), bg.blue()])
        };
        let started = system::PreviewHost::start(
            target.0,
            target.1,
            target.2,
            &path,
            move |ok| {
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.quick_look_shell_ready(turn, ok));
                });
            },
            move |host_hwnd| {
                let _ = slint::invoke_from_event_loop(move || {
                    system::destroy_child_window(host_hwnd);
                });
            },
        );
        if let Some(host) = started {
            if let Some(state) = self.quick_look_win.borrow_mut().as_mut() {
                if state.turn == turn {
                    state.host = Some(host);
                    state.host_timeout.start(
                        slint::TimerMode::SingleShot,
                        Duration::from_millis(2500),
                        move || {
                            current(|explorer| explorer.quick_look_shell_ready(turn, false));
                        },
                    );
                } else {
                    host.stop();
                }
            } else {
                host.stop();
            }
        } else {
            self.quick_look_shell_ready(turn, false);
        }
    }

    fn quick_look_shell_ready(&self, turn: u64, ok: bool) {
        let fallback_req = {
            let mut slot = self.quick_look_win.borrow_mut();
            let Some(state) = slot.as_mut() else { return };
            if state.turn != turn {
                return;
            }
            state.host_timeout.stop();
            if ok {
                state.window.set_preview_mode(5);
                if let Some(host) = state.host.as_ref() {
                    let rect = self.quick_look_preview_rect(state);
                    host.resize(rect);
                    host.set_visible(true);
                    host.force_sync();
                }
                return;
            }
            if let Some(host) = state.host.take() {
                host.stop();
            }
            let dpr = state.window.window().scale_factor().max(1.0);
            let icon_px = (96.0 * dpr).round().clamp(64.0, 256.0) as u32;
            (
                state.entry.path.clone(),
                state.entry.size,
                state.entry.modified,
                String::new(),
                icon_px,
                self.spanish,
            )
        };
        std::thread::spawn(move || {
            system::prepare_thread();
            let fb = quicklook::load_fallback(
                &fallback_req.0,
                fallback_req.1,
                fallback_req.2,
                &fallback_req.3,
                fallback_req.4,
                fallback_req.5,
            );
            system::finish_thread();
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.quick_look_content_ready(turn, fb, None, None, false));
            });
        });
    }

    fn stop_details_preview_host(&self) {
        {
            let mut state = self.details_preview.borrow_mut();
            state.turn = state.turn.wrapping_add(1).max(1);
            state.settle_timer.stop();
            state.host_timeout.stop();
            if let Some(host) = state.host.take() {
                host.stop();
            }
            state.pending_path = None;
            state.loaded_path = None;
        }
        if let Some(window) = self.window.upgrade() {
            if window.get_fact_preview_mode() == 5 {
                window.set_fact_preview_mode(0);
            }
        }
    }

    fn clear_details_preview(&self) {
        {
            let mut state = self.details_preview.borrow_mut();
            state.turn = state.turn.wrapping_add(1).max(1);
            state.settle_timer.stop();
            state.folder_size_stop.store(true, Ordering::Relaxed);
            state.host_timeout.stop();
            if let Some(host) = state.host.take() {
                host.stop();
            }
            state.pending_path = None;
            state.loaded_path = None;
            state.entry = None;
        }
        if let Some(window) = self.window.upgrade() {
            window.set_fact_preview_mode(0);
            window.set_fact_preview_note(Default::default());
            window.set_fact_preview_summary(Default::default());
            window.set_fact_preview_size(Default::default());
            window.set_fact_preview_lines(model(Vec::new()));
            window.set_fact_preview_rows(model(Vec::new()));
            window.set_fact_preview_can_ql(false);
            window.set_fact_quicklook_hint(false);
        }
    }

    fn details_panel_eligible(&self, window: &AppWindow) -> bool {
        window.get_details()
            && !window.get_painting()
            && !window.get_at_home()
            && self.mode() < 5
            && self.quick_look_win.borrow().is_none()
    }

    fn schedule_details_preview(&self, entry: Option<&Entry>) {
        let Some(window) = self.window.upgrade() else { return };
        if !self.details_panel_eligible(&window) {
            self.clear_details_preview();
            return;
        }
        let Some(entry) = entry.filter(|e| e.state == State::Here && !e.path.starts_with(':')) else {
            self.clear_details_preview();
            return;
        };
        window.set_fact_preview_can_ql(true);
        let show_hint = self.settings.borrow().details_hint_shown < 4;
        window.set_fact_quicklook_hint(show_hint);
        {
            let state = self.details_preview.borrow();
            if state.loaded_path.as_deref() == Some(entry.path.as_str())
                || state.pending_path.as_deref() == Some(entry.path.as_str())
            {
                drop(state);
                self.sync_details_host();
                return;
            }
        }
        let expected_turn = {
            let mut state = self.details_preview.borrow_mut();
            state.turn = state.turn.wrapping_add(1).max(1);
            state.settle_timer.stop();
            state.folder_size_stop.store(true, Ordering::Relaxed);
            state.host_timeout.stop();
            if let Some(host) = state.host.take() {
                host.stop();
            }
            state.pending_path = Some(entry.path.clone());
            state.loaded_path = None;
            state.entry = Some(entry.clone());
            let turn = state.turn;
            state.settle_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(140),
                move || {
                    current(|explorer| explorer.start_details_preview(turn));
                },
            );
            turn
        };
        window.set_fact_preview_mode(0);
        window.set_fact_preview_note(Default::default());
        window.set_fact_preview_summary(Default::default());
        window.set_fact_preview_size(Default::default());
        window.set_fact_preview_lines(model(Vec::new()));
        window.set_fact_preview_rows(model(Vec::new()));
        let _ = expected_turn;
    }

    fn start_details_preview(&self, turn: u64) {
        let Some(window) = self.window.upgrade() else { return };
        if !self.details_panel_eligible(&window) {
            self.clear_details_preview();
            return;
        }
        let entry = {
            let state = self.details_preview.borrow();
            if state.turn != turn {
                return;
            }
            state.entry.clone()
        };
        let Some(entry) = entry else { return };
        let dpr = window.window().scale_factor().max(1.0);
        let look_scale = window.global::<Look>().get_scale().max(0.5);
        let max_img_px = (240.0 * look_scale * dpr).round().clamp(240.0, 640.0) as u32;
        let fallback_px = self.fact_icon_pixels();
        let spanish = self.spanish;
        let path = entry.path.clone();
        let is_dir = entry.folder;
        let size = entry.size;
        let modified = entry.modified;
        std::thread::spawn(move || {
            system::prepare_thread();
            let content = quicklook::load_preview(
                &path,
                is_dir,
                size,
                modified,
                "",
                max_img_px,
                fallback_px,
                spanish,
            );
            system::finish_thread();
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.details_preview_ready(turn, content));
            });
        });
    }

    fn details_preview_ready(&self, turn: u64, content: PreviewContent) {
        let Some(window) = self.window.upgrade() else { return };
        if !self.details_panel_eligible(&window) {
            self.clear_details_preview();
            return;
        }
        let mut launch_folder_size: Option<(String, Arc<AtomicBool>)> = None;
        let mut launch_shell_handler: Option<String> = None;
        let bump_hint = {
            let mut state = self.details_preview.borrow_mut();
            if state.turn != turn {
                return;
            }
            state.loaded_path = state.pending_path.clone();
            let should_bump = !state.hint_bumped;
            state.hint_bumped = true;
            match content {
                PreviewContent::Image { picture, info } => {
                    window.set_fact_preview_image(to_image(picture));
                    window.set_fact_preview_note(info.into());
                    window.set_fact_preview_mode(1);
                }
                PreviewContent::Text { lines, note } => {
                    let rows: Vec<CodeLine> = lines
                        .into_iter()
                        .take(14)
                        .map(|l| CodeLine {
                            number: l.number.into(),
                            spans: model(
                                l.spans
                                    .into_iter()
                                    .map(|s| CodeSpan {
                                        text: s.text.into(),
                                        tone: s.tone,
                                    })
                                    .collect(),
                            ),
                        })
                        .collect();
                    window.set_fact_preview_lines(model(rows));
                    window.set_fact_preview_note(note.into());
                    window.set_fact_preview_mode(2);
                }
                PreviewContent::Folder { count_text, items } => {
                    let rows: Vec<PreviewRow> = items
                        .into_iter()
                        .take(7)
                        .map(|it| PreviewRow {
                            name: it.name.into(),
                            detail: it.detail.into(),
                            is_dir: it.is_dir,
                        })
                        .collect();
                    window.set_fact_preview_summary(count_text.into());
                    window.set_fact_preview_size(self.say("Calculating...", "Calculando...").into());
                    window.set_fact_preview_rows(model(rows));
                    window.set_fact_preview_mode(3);
                    let stop = Arc::new(AtomicBool::new(false));
                    state.folder_size_stop = Arc::clone(&stop);
                    if let Some(e) = state.entry.as_ref() {
                        launch_folder_size = Some((e.path.clone(), stop));
                    }
                }
                PreviewContent::Archive { summary, items } => {
                    let rows: Vec<PreviewRow> = items
                        .into_iter()
                        .take(7)
                        .map(|it| PreviewRow {
                            name: it.name.into(),
                            detail: it.detail.into(),
                            is_dir: it.is_dir,
                        })
                        .collect();
                    window.set_fact_preview_summary(summary.into());
                    window.set_fact_preview_size(Default::default());
                    window.set_fact_preview_rows(model(rows));
                    window.set_fact_preview_mode(4);
                }
                PreviewContent::ShellHandler => {
                    if let Some(e) = state.entry.as_ref() {
                        launch_shell_handler = Some(e.path.clone());
                    }
                }
                PreviewContent::Fallback { .. } => {
                    window.set_fact_preview_mode(0);
                }
            }
            should_bump
        };
        if bump_hint {
            let shown = self.settings.borrow().details_hint_shown;
            if shown < 4 {
                self.settings.borrow_mut().details_hint_shown = shown + 1;
                self.save_soon();
            }
        }
        if let Some((path, stop)) = launch_folder_size {
            let spanish = self.spanish;
            std::thread::spawn(move || {
                if let Some(bytes) = games::measure_folder_size(std::path::Path::new(&path), &stop) {
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| {
                            if explorer.details_preview.borrow().turn == turn {
                                if let Some(win) = explorer.window.upgrade() {
                                    win.set_fact_preview_size(folder::size(bytes, spanish).into());
                                }
                            }
                        });
                    });
                }
            });
        }
        if let Some(path) = launch_shell_handler {
            if self.quick_look_win.borrow().is_some() {
                return;
            }
            window.set_fact_preview_mode(5);
            let owner = self.owner();
            let rect = self.details_host_physical_rect(&window);
            if owner != 0 && rect.2 >= 20 && rect.3 >= 20 {
                let bg = window.global::<Look>().get_window();
                if let Some(host) = system::PreviewHost::start(
                    owner,
                    rect,
                    [bg.red(), bg.green(), bg.blue()],
                    &path,
                    move |ok| {
                        let _ = slint::invoke_from_event_loop(move || {
                            current(|explorer| explorer.details_preview_shell_ready(turn, ok));
                        });
                    },
                    move |host_hwnd| {
                        let _ = slint::invoke_from_event_loop(move || {
                            system::destroy_child_window(host_hwnd);
                        });
                    },
                ) {
                    let mut state = self.details_preview.borrow_mut();
                    if state.turn == turn {
                        state.host = Some(host);
                        state.host_timeout.start(
                            slint::TimerMode::SingleShot,
                            Duration::from_millis(2500),
                            move || {
                                current(|explorer| explorer.details_preview_shell_ready(turn, false));
                            },
                        );
                    } else {
                        host.stop();
                    }
                } else {
                    self.details_preview_shell_ready(turn, false);
                }
            } else {
                self.details_preview_shell_ready(turn, false);
            }
        }
    }

    fn details_preview_shell_ready(&self, turn: u64, ok: bool) {
        let fallback_req = {
            let mut state = self.details_preview.borrow_mut();
            if state.turn != turn {
                return;
            }
            state.host_timeout.stop();
            if ok {
                drop(state);
                self.sync_details_host();
                return;
            }
            if let Some(host) = state.host.take() {
                host.stop();
            }
            let Some(entry) = state.entry.as_ref() else { return };
            (
                entry.path.clone(),
                entry.size,
                entry.modified,
                self.fact_icon_pixels(),
                self.spanish,
            )
        };
        if let Some(window) = self.window.upgrade() {
            window.set_fact_preview_mode(0);
        }
        std::thread::spawn(move || {
            system::prepare_thread();
            let fb = quicklook::load_fallback(
                &fallback_req.0,
                fallback_req.1,
                fallback_req.2,
                "",
                fallback_req.3,
                fallback_req.4,
            );
            system::finish_thread();
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.details_preview_ready(turn, fb));
            });
        });
    }

    fn details_host_physical_rect(&self, window: &AppWindow) -> (i32, i32, i32, i32) {
        let dpr = window.window().scale_factor().max(1.0);
        let look_scale = window.global::<Look>().get_scale().max(0.5);
        let (bx, by, bw, bh) = self.details_preview.borrow().box_rect;
        let target_h = if window.get_fact_preview_mode() == 5 {
            bh.max(200.0 * look_scale)
        } else {
            bh
        };
        let x = ((bx + 1.0) * dpr).round() as i32;
        let y = ((by + 1.0) * dpr).round() as i32;
        let w = ((bw - 2.0).max(1.0) * dpr).round() as i32;
        let h = ((target_h - 2.0).max(1.0) * dpr).round() as i32;
        (x, y, w, h)
    }

    fn details_host_should_be_visible(&self, window: &AppWindow) -> bool {
        let state = self.details_preview.borrow();
        let (_, by, bw, bh) = state.box_rect;
        let panel_top = state.panel_top;
        self.details_panel_eligible(window)
            && !window.get_sliding()
            && window.get_menu() == 0
            && !window.get_help()
            && self.quick_look_win.borrow().is_none()
            && window.get_fact_preview_mode() == 5
            && bw >= 20.0
            && bh >= 20.0
            && by >= panel_top - 1.0
    }

    fn sync_details_host(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let visible = self.details_host_should_be_visible(&window);
        let rect = self.details_host_physical_rect(&window);
        let state = self.details_preview.borrow();
        if let Some(host) = state.host.as_ref() {
            if visible {
                host.resize(rect);
                host.set_visible(true);
            } else {
                host.set_visible(false);
            }
        }
    }

    fn details_preview_bounds(&self, x: f32, y: f32, w: f32, h: f32, panel_top: f32) {
        {
            let mut state = self.details_preview.borrow_mut();
            state.box_rect = (x, y, w, h);
            state.panel_top = panel_top;
        }
        self.sync_details_host();
    }

    fn details_overlay_changed(&self) {
        let Some(window) = self.window.upgrade() else { return };
        if !self.details_panel_eligible(&window) {
            self.clear_details_preview();
            return;
        }
        self.sync_details_host();
        let has_preview = {
            let state = self.details_preview.borrow();
            state.pending_path.is_some() || state.loaded_path.is_some()
        };
        if !has_preview {
            let marked = self.items.marked_entries();
            let entry = self.selected().filter(|_| marked.len() < 2);
            self.schedule_details_preview(entry.as_ref());
        }
    }

    fn spawn_backup_progress(
        &self,
        dest: String,
        heading: String,
        full_heading: String,
    ) -> Option<(u64, Arc<JobControl>)> {
        let main = self.window.upgrade()?;
        let progress_win = CompressProgressWindow::new().ok()?;
        sync_child_look(&main, &progress_win.global::<Look>(), &progress_win.global::<Say>());
        let id = self.compress_next_id.get() + 1;
        self.compress_next_id.set(id);
        let details_open = self.settings.borrow().progress_details.get("backup").copied().unwrap_or(false);
        progress_win.set_extracting(true);
        progress_win.set_heading(heading.clone().into());
        progress_win.set_full_heading(full_heading.clone().into());
        progress_win.set_calculating(true);
        progress_win.set_paused(false);
        progress_win.set_finished(false);
        progress_win.set_failed(false);
        progress_win.set_cancelling(false);
        progress_win.set_details_open(details_open);
        progress_win.set_progress(0.0);
        progress_win.set_percent_text(Default::default());
        progress_win.set_bytes_text(Default::default());
        progress_win.set_items_text(Default::default());
        progress_win.set_speed_text(Default::default());
        progress_win.set_eta_text(Default::default());
        progress_win.set_elapsed_text(format_elapsed(Duration::ZERO, self.spanish).into());
        progress_win.set_ratio_text(Default::default());
        progress_win.set_current_file(Default::default());
        progress_win.set_full_current_file(Default::default());
        progress_win.set_summary_text(Default::default());
        progress_win.set_error_text(Default::default());
        progress_win.set_graph_line_commands(Default::default());
        progress_win.set_graph_fill_commands(Default::default());
        progress_win.set_graph_peak_text(Default::default());
        progress_win.on_toggle_pause(move || { current(|explorer| explorer.toggle_pause_compress(id)); });
        progress_win.on_toggle_details(move |open| { current(|explorer| explorer.toggle_details_compress(id, open)); });
        progress_win.on_open_folder(move || { current(|explorer| explorer.open_progress_folder(id)); });
        progress_win.on_cancel(move || { current(|explorer| explorer.cancel_compress(id)); });
        progress_win.on_dismiss(move || { current(|explorer| explorer.dismiss_compress(id)); });
        progress_win.window().on_close_requested(move || {
            current(|explorer| explorer.close_compress_requested(id));
            slint::CloseRequestResponse::KeepWindowShown
        });
        if progress_win.show().is_err() {
            return None;
        }
        let child_hwnd = window_hwnd(progress_win.window());
        system::set_window_owner(child_hwnd, self.owner());
        let cascade = self.compress_jobs.borrow().len();
        self.place_child_window(child_hwnd, "backup", cascade);
        attach_progress_window_events(progress_win.window(), id);
        let control = JobControl::new();
        let elapsed_timer = slint::Timer::default();
        elapsed_timer.start(slint::TimerMode::Repeated, Duration::from_secs(1), move || {
            current(|explorer| explorer.tick_compress_elapsed(id));
        });
        self.compress_jobs.borrow_mut().insert(
            id,
            CompressJobState {
                window: progress_win,
                kind: "backup",
                extracting: true,
                dest,
                target_path: None,
                base_heading: heading,
                full_heading,
                control: Arc::clone(&control),
                active_elapsed: Duration::ZERO,
                resumed_at: Some(Instant::now()),
                samples: VecDeque::new(),
                speed_history: VecDeque::new(),
                avg_speed_ema: None,
                eta_ema: None,
                eta_samples: 0,
                last_done: 0,
                last_total: 0,
                last_written: 0,
                calculating: true,
                paused: false,
                finished: false,
                failed: false,
                hovered: false,
                placed: false,
                user_moved: false,
                auto_close: slint::Timer::default(),
                elapsed_timer,
            },
        );
        slint::Timer::single_shot(Duration::from_millis(80), move || {
            current(|explorer| {
                if let Some(job) = explorer.compress_jobs.borrow_mut().get_mut(&id) {
                    job.placed = true;
                }
            });
        });
        self.update_taskbar_progress();
        Some((id, control))
    }

    fn start_backup_job(&self, game: GameEntry, kind: BackupKind, folders: Vec<String>) {
        let short_name = middle_elide(&game.name, 26);
        let heading = match kind {
            BackupKind::Saves => self.say(
                &format!("Backing up saves for {short_name}"),
                &format!("Respaldando partidas de {short_name}"),
            ),
            BackupKind::Mods => self.say(
                &format!("Backing up mods for {short_name}"),
                &format!("Respaldando mods de {short_name}"),
            ),
        };
        let full_heading = match kind {
            BackupKind::Saves => self.say(
                &format!("Backing up saves for {}", game.name),
                &format!("Respaldando partidas de {}", game.name),
            ),
            BackupKind::Mods => self.say(
                &format!("Backing up mods for {}", game.name),
                &format!("Respaldando mods de {}", game.name),
            ),
        };
        let dest_dir = saves::backups_base_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default();
        let Some((id, control)) = self.spawn_backup_progress(dest_dir, heading, full_heading) else { return };
        let spanish = self.spanish;
        let game_id = game.id;
        let game_name = game.name;
        std::thread::spawn(move || {
            let outcome = saves::create_backup(
                &game_id,
                &game_name,
                kind,
                &folders,
                control,
                move |progress| {
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.compress_progress(id, progress, spanish));
                    });
                },
            );
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.backup_job_done(id, false, outcome));
            });
        });
    }

    fn start_restore_job(&self, game: GameEntry, backup_path: String) {
        let short_name = middle_elide(&game.name, 26);
        let heading = self.say(
            &format!("Restoring backup for {short_name}"),
            &format!("Restaurando respaldo de {short_name}"),
        );
        let full_heading = self.say(
            &format!("Restoring backup for {}", game.name),
            &format!("Restaurando respaldo de {}", game.name),
        );
        let Some((id, control)) = self.spawn_backup_progress(game.install_path.clone(), heading, full_heading) else {
            return;
        };
        let spanish = self.spanish;
        std::thread::spawn(move || {
            system::prepare_thread();
            let outcome = saves::restore_backup(
                std::path::Path::new(&backup_path),
                control,
                move |progress| {
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.compress_progress(id, progress, spanish));
                    });
                },
            );
            system::finish_thread();
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.backup_job_done(id, true, outcome));
            });
        });
    }

    fn backup_job_done(&self, id: u64, restoring: bool, outcome: BackupOutcome) {
        if outcome.cancelled {
            self.dismiss_compress(id);
            self.tell(self.say("Cancelled", "Cancelado"));
            return;
        }
        if let Some(error) = outcome.error {
            if let Some(job) = self.compress_jobs.borrow_mut().get_mut(&id) {
                job.elapsed_timer.stop();
                job.failed = true;
                job.paused = false;
                job.window.set_failed(true);
                job.window.set_paused(false);
                job.window.set_error_text(error.as_str().into());
            }
            self.update_taskbar_progress();
            self.tell(error);
            return;
        }
        if let Some(ref p) = outcome.path {
            if let Some(job) = self.compress_jobs.borrow_mut().get_mut(&id) {
                job.dest = p.clone();
            }
        }
        let _ = self.finish_progress_window(
            id,
            outcome.path.clone(),
            outcome.bytes,
            outcome.bytes,
            outcome.files,
        );
        if self.mode() == 6 {
            let game_id = self.game_saves_page.borrow().game_id.clone();
            if !game_id.is_empty() {
                self.load_game_saves_view(&game_id, false);
            }
        }
        let mut msg = if restoring {
            self.say("Backup restored", "Respaldo restaurado")
        } else {
            self.say("Backup created", "Respaldo creado")
        };
        if !outcome.skipped.is_empty() {
            let note = self.say(
                &format!("{} skipped", outcome.skipped.len()),
                &format!("{} omitidos", outcome.skipped.len()),
            );
            msg = format!("{msg} ({note})");
        }
        self.tell(msg);
    }

    fn sidebar(&self) -> Vec<String> {
        let mut paths = vec![HOME.to_string()];
        paths.extend(self.known.iter().map(|known| known.path.clone()));
        if !self.games.borrow().is_empty() {
            paths.push(GAMES.to_string());
        }
        let pinned = self.settings.borrow().pinned.clone();
        for path in pinned {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        paths.push(COMPUTER.to_string());
        paths.extend(self.drives.borrow().iter().map(|drive| drive.path.clone()));
        paths.push(DELETED.to_string());
        paths.push(SPACE.to_string());
        paths
    }

    fn show_frame(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let location = self.location();
        self.show_tabs();
        let tabs = self.tabs.borrow();
        let tab = &tabs[self.tab.get()];
        window.set_can_back(tab.position > 0);
        window.set_can_forward(tab.position + 1 < tab.past.len());
        window.set_can_up(location != HOME);
        let paths = self.sidebar();
        let computer = paths.iter().position(|path| path == COMPUTER).unwrap_or(0);
        let deleted = paths.len() - 2;
        let sidebar_px = self.slot_pixels(20.0, true);
        let quick_px = self.slot_pixels(64.0, false);
        let drive_px = self.slot_pixels(48.0, false);
        window.set_places(model(
            paths
                .iter()
                .enumerate()
                .map(|(i, path)| Place {
                    name: self.folder_name(path).into(),
                    icon: self.folder_icon(path, sidebar_px),
                    shape: Default::default(),
                    section: if i >= deleted { 3 } else if i >= computer { 2 } else { i32::from(i > 0) },
                    starts: i == 1 || i == computer || i == deleted,
                    pinned: path != GAMES && i > self.known.len() && i < computer,
                })
                .collect(),
        ));
        let game_crumb = game_breadcrumb(&location, &self.games.borrow(), self.spanish);
        let within = if location.starts_with(SPACE) || location.starts_with(FOUND) {
            SPACE
        } else if game_crumb.is_some() {
            GAMES
        } else {
            location.as_str()
        };
        window.set_place(paths.iter().position(|path| *path == within).map_or(-1, |i| i as i32));
        let location_icon = if game_crumb.is_some() {
            self.icon("games", sidebar_px)
        } else {
            self.folder_icon(&location, sidebar_px)
        };
        window.set_location_icon(location_icon);
        window.set_location_shape(Default::default());
        window.set_can_narrow(self.search_origin().is_some());
        let crumb_labels: Vec<slint::SharedString> = match &game_crumb {
            Some((_, labels)) => labels.iter().map(|s| s.as_str().into()).collect(),
            None => self.trail().iter().map(|path| self.folder_name(path).into()).collect(),
        };
        window.set_crumbs(model(crumb_labels));
        window.set_address(if virtual_place(&location) { Default::default() } else { location.as_str().into() });
        window.set_quick(model(
            self.known
                .iter()
                .map(|known| Place {
                    name: known.name.as_str().into(),
                    icon: self.icon(known.icon, quick_px),
                    ..Default::default()
                })
                .collect(),
        ));
        window.set_drives(model(
            self.drives
                .borrow()
                .iter()
                .map(|drive| DriveInfo {
                    name: drive.label.as_str().into(),
                    icon: self.icon(drive_icon(drive), drive_px),
                    format: drive.format.as_str().into(),
                    free: if self.spanish {
                        format!("{} libres de {}", folder::size(drive.free, true), folder::size(drive.total, true))
                    } else {
                        format!("{} free of {}", folder::size(drive.free, false), folder::size(drive.total, false))
                    }
                    .into(),
                    system: drive.system,
                    used: 1.0 - drive.free as f32 / drive.total.max(1) as f32,
                })
                .collect(),
        ));
        window.window().set_title_text(&self.folder_name(&location));
    }

    fn trail(&self) -> Vec<String> {
        let location = self.location();
        if location == HOME || location == GAMES {
            return vec![location];
        }
        if let Some((paths, _)) = game_breadcrumb(&location, &self.games.borrow(), self.spanish) {
            return paths;
        }
        let mut trail = vec![location];
        while let Some(parent) = self.above(&trail[trail.len() - 1]) {
            let known = self.known.iter().any(|known| known.path == trail[trail.len() - 1]);
            if known || parent == HOME || trail.len() == 5 {
                break;
            }
            trail.push(parent);
        }
        trail.push(HOME.to_string());
        trail.reverse();
        trail
    }

    fn above(&self, path: &str) -> Option<String> {
        if path == HOME {
            return None;
        }
        if path == COMPUTER {
            return Some(HOME.to_string());
        }
        if path.starts_with(':') {
            return self.view_above(path);
        }
        Some(folder::parent(path).unwrap_or_else(|| COMPUTER.to_string()))
    }

    fn load(&self, x: f32, y: f32, fresh: bool) {
        let Some(window) = self.window.upgrade() else { return };
        self.cancel_preload();
        self.stop_folder_sizes();
        if self.naming.borrow_mut().take().is_some() {
            self.stop_naming();
        }
        let turn = self.turn.get() + 1;
        self.turn.set(turn);
        self.pictures.borrow_mut().forget_waiting();
        let location = self.location();
        if fresh {
            window.invoke_focus_keys();
            let kept = self.keep_filter.borrow_mut().take().unwrap_or_default();
            let text = location.strip_prefix(SEARCH).unwrap_or(&kept);
            if window.get_filter() != text {
                window.set_filter(text.into());
            }
        }
        self.show_frame();
        if fresh {
            self.other_sort.set(if location == DELETED {
                (1, true)
            } else if location.starts_with(SEARCH) {
                (BY_RELEVANCE, false)
            } else {
                (3, true)
            });
        }
        if self.mode() == 5 {
            self.watch.take();
            self.show_mode();
            window.set_show_space(false);
            window.set_at_home(false);
            window.set_show_quick(false);
            self.load_games_view(fresh);
            if fresh {
                window.invoke_enter(x, y);
            }
            return;
        }
        if self.mode() == 6 {
            self.watch.take();
            self.show_mode();
            window.set_show_space(false);
            window.set_at_home(false);
            window.set_show_quick(false);
            let game_id = location.strip_prefix(GAME_SAVES).unwrap_or("").to_string();
            self.load_game_saves_view(&game_id, fresh);
            if fresh {
                window.invoke_enter(x, y);
            }
            return;
        }
        if self.mode() != 0 {
            self.watch.take();
            if fresh {
                self.wait_a_little(turn);
            }
            return self.query(turn, x, y, fresh);
        }
        if virtual_place(&location) {
            self.watch.take();
            self.show_mode();
            window.set_show_space(location == SPACE);
            window.set_at_home(true);
            window.set_show_quick(location == HOME);
            self.items.entries.borrow_mut().clear();
            self.arrange(true);
            window.set_status(self.folder_name(&location).into());
            if fresh {
                window.invoke_enter(x, y);
            }
            if location == SPACE {
                self.show_overview();
            }
            return;
        }
        if fresh {
            self.wait_a_little(turn);
        }
        std::thread::spawn(move || {
            let found = folder::list(&location);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.loaded(turn, found, x, y, fresh));
            });
        });
    }

    fn wait_a_little(&self, turn: u64) {
        slint::Timer::single_shot(Duration::from_millis(250), move || {
            current(|explorer| explorer.still_loading(turn));
        });
    }

    fn still_loading(&self, turn: u64) {
        let Some(window) = self.window.upgrade() else { return };
        if turn != self.turn.get() || self.arrived.get() == turn {
            return;
        }
        self.show_mode();
        window.set_at_home(false);
        self.items.entries.borrow_mut().clear();
        self.arrange(true);
        window.set_message(self.say("Opening...", "Abriendo...").into());
    }

    fn loaded(&self, turn: u64, found: std::io::Result<Vec<Entry>>, x: f32, y: f32, fresh: bool) {
        let Some(window) = self.window.upgrade() else { return };
        if turn != self.turn.get() {
            return;
        }
        self.arrived.set(turn);
        self.show_mode();
        window.set_at_home(false);
        if fresh && found.is_ok() && self.mode() == 0 {
            self.look_after(&self.location());
        }
        let moved = self.shown.replace(self.location()) != self.location();
        let mut entries = match &found {
            Ok(found) => found.clone(),
            Err(_) => Vec::new(),
        };
        if self.mode() == 0 && self.settings.borrow().folder_sizes {
            let cache = self.folder_sizes.borrow();
            for entry in &mut entries {
                if entry.folder {
                    if let Some(cached) = cache.get(&entry.path) {
                        entry.size = cached.size;
                    }
                }
            }
        }
        let same = !moved && found.is_ok() && entries == *self.items.entries.borrow();
        if !fresh && same && self.wanted.borrow().is_empty() && self.name_next.borrow().is_none() {
            if let Some(notice) = self.notice.borrow_mut().take() {
                self.tell(notice);
            }
            if self.mode() == 0 && !virtual_place(&self.location()) && self.settings.borrow().folder_sizes {
                self.measure_folders();
            }
            return;
        }
        let kept = if fresh { HashSet::new() } else { self.marked_paths() };
        let error = found.as_ref().err().map(|error| match error.kind() {
            std::io::ErrorKind::PermissionDenied => self.say(
                "Windows does not let you open this folder",
                "Windows no te deja abrir esta carpeta",
            ),
            std::io::ErrorKind::NotFound => {
                self.say("This folder no longer exists", "Esta carpeta ya no existe")
            }
            _ => error.to_string(),
        });
        *self.items.entries.borrow_mut() = entries;
        self.arrange(true);
        if let Some(error) = error {
            window.set_message(error.into());
        }
        let wanted = self.wanted.take();
        self.mark_paths(if wanted.is_empty() { &kept } else { &wanted });
        if fresh {
            window.invoke_enter(x, y);
        }
        if let (false, Some(row)) = (wanted.is_empty(), self.cursor()) {
            window.invoke_reveal(row as i32);
        }
        if let Some(notice) = self.notice.borrow_mut().take() {
            self.tell(notice);
        }
        let next = self.name_next.borrow_mut().take();
        if next.is_some_and(|path| self.selected().is_some_and(|entry| entry.path == path)) {
            self.rename();
        }
        if self.mode() == 0 && !virtual_place(&self.location()) && self.settings.borrow().folder_sizes {
            self.measure_folders();
        }
    }

    fn stop_folder_sizes(&self) {
        self.size_stop.borrow().store(true, Ordering::Relaxed);
        *self.size_stop.borrow_mut() = Arc::new(AtomicBool::new(false));
    }

    fn measure_folders(&self) {
        self.stop_folder_sizes();
        if self.mode() != 0 || !self.settings.borrow().folder_sizes {
            return;
        }
        let location = self.location();
        if virtual_place(&location) {
            return;
        }
        let show_hidden = self.settings.borrow().hidden_files;
        let folders: Vec<(String, i64)> = {
            let cache = self.folder_sizes.borrow();
            self.items
                .entries
                .borrow()
                .iter()
                .filter(|entry| {
                    entry.folder
                        && (show_hidden || !entry.hidden)
                        && cache.needs_measure(&entry.path, entry.modified)
                })
                .map(|entry| (entry.path.clone(), entry.modified))
                .collect()
        };
        if folders.is_empty() {
            return;
        }
        let turn = self.turn.get();
        let stop = self.size_stop.borrow().clone();
        if self.space_opened.get() {
            let stop_reply = stop.clone();
            let fallback = folders.clone();
            let asked = self.ask(
                Ask::Folder {
                    path: location,
                    if_loaded: true,
                },
                move |answer| {
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| {
                            if answer.missing {
                                if turn == explorer.turn.get()
                                    && !stop_reply.load(Ordering::Relaxed)
                                    && explorer.settings.borrow().folder_sizes
                                {
                                    explorer.walk_folder_sizes(turn, stop_reply, fallback);
                                }
                                return;
                            }
                            let dates: HashMap<String, i64> = fallback
                                .into_iter()
                                .map(|(path, modified)| (path.to_lowercase(), modified))
                                .collect();
                            let sizes: Vec<(String, u64, i64)> = answer
                                .rows
                                .into_iter()
                                .filter(|row| row.folder)
                                .map(|row| {
                                    let modified = dates.get(&row.path.to_lowercase()).copied().unwrap_or(0);
                                    (row.path, row.size, modified)
                                })
                                .collect();
                            explorer.apply_folder_sizes(turn, sizes);
                        });
                    });
                },
            );
            if asked {
                return;
            }
        }
        self.walk_folder_sizes(turn, stop, folders);
    }

    fn walk_folder_sizes(&self, turn: u64, stop: Arc<AtomicBool>, folders: Vec<(String, i64)>) {
        std::thread::spawn(move || {
            let mut batch = Vec::new();
            let mut last = Instant::now();
            for (path, modified) in folders {
                if stop.load(Ordering::Relaxed) {
                    break;
                }
                if let Some(size) = folder::folder_size(&path, &stop) {
                    batch.push((path, size, modified));
                }
                if !batch.is_empty() && last.elapsed() >= Duration::from_millis(80) {
                    let ready = std::mem::take(&mut batch);
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.apply_folder_sizes(turn, ready));
                    });
                    last = Instant::now();
                }
            }
            if !batch.is_empty() {
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.apply_folder_sizes(turn, batch));
                });
            }
        });
    }

    fn apply_folder_sizes(&self, turn: u64, sizes: Vec<(String, u64, i64)>) {
        if sizes.is_empty() {
            return;
        }
        {
            let mut cache = self.folder_sizes.borrow_mut();
            for (path, size, modified) in &sizes {
                cache.put(path, *size, *modified);
            }
        }
        if turn != self.turn.get() || self.mode() != 0 || !self.settings.borrow().folder_sizes {
            return;
        }
        let lookup: HashMap<String, u64> = sizes
            .into_iter()
            .map(|(path, size, _)| (path.to_lowercase(), size))
            .collect();
        let mut changed = HashSet::new();
        {
            let mut entries = self.items.entries.borrow_mut();
            for (index, entry) in entries.iter_mut().enumerate() {
                if entry.folder {
                    if let Some(&size) = lookup.get(&entry.path.to_lowercase()) {
                        if entry.size != size {
                            entry.size = size;
                            changed.insert(index);
                        }
                    }
                }
            }
        }
        if changed.is_empty() {
            return;
        }
        if self.sorting().0 == 3 && self.naming.borrow().is_none() {
            self.arrange(false);
        } else {
            let rows: Vec<usize> = {
                let order = self.items.order.borrow();
                (0..order.len()).filter(|row| changed.contains(&order[*row])).collect()
            };
            let selected = self.cursor();
            let mut refresh_facts = false;
            for row in rows {
                self.items.notify.row_changed(row);
                if selected == Some(row) {
                    refresh_facts = true;
                }
            }
            if refresh_facts {
                self.show_facts();
            }
        }
    }

    fn set_folder_sizes(&self, on: bool) {
        if self.settings.borrow().folder_sizes == on {
            return;
        }
        self.settings.borrow_mut().folder_sizes = on;
        self.save_soon();
        if let Some(window) = self.window.upgrade() {
            window.set_folder_sizes(on);
        }
        if !on {
            self.stop_folder_sizes();
            if self.mode() == 0 {
                let mut cleared = false;
                for entry in self.items.entries.borrow_mut().iter_mut() {
                    if entry.folder && entry.size > 0 {
                        entry.size = 0;
                        cleared = true;
                    }
                }
                if cleared {
                    if self.sorting().0 == 3 && self.naming.borrow().is_none() {
                        self.arrange(false);
                    } else {
                        for row in 0..self.items.order.borrow().len() {
                            self.items.notify.row_changed(row);
                        }
                        self.show_facts();
                    }
                }
            }
        } else if self.mode() == 0 {
            let mut filled = false;
            {
                let cache = self.folder_sizes.borrow();
                for entry in self.items.entries.borrow_mut().iter_mut() {
                    if entry.folder {
                        if let Some(cached) = cache.get(&entry.path) {
                            if entry.size != cached.size {
                                entry.size = cached.size;
                                filled = true;
                            }
                        }
                    }
                }
            }
            if filled {
                if self.sorting().0 == 3 && self.naming.borrow().is_none() {
                    self.arrange(false);
                } else {
                    for row in 0..self.items.order.borrow().len() {
                        self.items.notify.row_changed(row);
                    }
                    self.show_facts();
                }
            }
            self.measure_folders();
        }
    }

    fn set_hidden_files(&self, on: bool) {
        if self.settings.borrow().hidden_files == on {
            return;
        }
        if self.naming.borrow_mut().take().is_some() {
            self.stop_naming();
        }
        self.settings.borrow_mut().hidden_files = on;
        self.save_soon();
        if let Some(window) = self.window.upgrade() {
            window.set_hidden_files(on);
        }
        self.arrange(false);
        if on && self.mode() == 0 && self.settings.borrow().folder_sizes {
            self.measure_folders();
        }
    }

    fn set_file_extensions(&self, on: bool) {
        if self.settings.borrow().file_extensions == on {
            return;
        }
        if self.naming.borrow_mut().take().is_some() {
            self.stop_naming();
        }
        self.settings.borrow_mut().file_extensions = on;
        self.save_soon();
        if let Some(window) = self.window.upgrade() {
            window.set_file_extensions(on);
        }
        self.items.notify.reset();
        self.show_facts();
    }

    fn arrange(&self, forget: bool) {
        self.arrange_with(forget, false);
    }

    fn arrange_with(&self, forget: bool, glide: bool) {
        let Some(window) = self.window.upgrade() else { return };
        let kept = if forget { HashSet::new() } else { self.marked_paths() };
        let mode = self.mode();
        let (sort, descending) = self.sorting();
        let relevant = sort == BY_RELEVANCE;
        let sort = SORTS[sort.clamp(0, 3) as usize];
        let filter = window.get_filter();
        let words = if mode == 1 || mode == 4 { "" } else { filter.as_str() };
        let entries = self.items.entries.borrow();
        let (order, groups) = if mode == 5 {
            self.arrange_games(filter.as_str())
        } else if mode == 6 {
            self.arrange_game_saves(filter.as_str())
        } else if relevant {
            let order: Vec<usize> = (0..entries.len()).collect();
            let groups = vec![Group {
                title: String::new(),
                start: 0,
                count: order.len(),
            }];
            (order, groups)
        } else {
            let now = std::time::UNIX_EPOCH.elapsed().map_or(0, |time| time.as_secs() as i64);
            let grouped = mode == 0 || mode == 3 || sort != Sort::Kind;
            let show_hidden = self.settings.borrow().hidden_files;
            folder::arrange(
                &entries,
                words,
                sort,
                descending,
                grouped,
                show_hidden,
                self.spanish,
                now,
                |entry| match mode {
                    0 | 3 => self.kind(entry),
                    _ => folder::outer(&entry.path).unwrap_or_default().to_lowercase(),
                },
                |english, spanish| self.say(english, spanish),
            )
        };
        let motion = if glide && window.global::<Look>().get_motion() && !window.get_at_home() {
            let look = shape(&window.get_shape());
            let space = window.get_view_height();
            let limit = space.min(640.0 * window.global::<Look>().get_scale());
            layout::sort_motion(
                &self.groups.borrow(),
                &self.items.order.borrow(),
                window.get_offset(),
                &groups,
                &order,
                look,
                space,
                window.get_cell_span(),
                limit,
                &self.motion.borrow(),
                window.get_sort_rest(),
            )
        } else {
            layout::Motion::default()
        };
        let moving = !motion.is_empty();
        *self.motion.borrow_mut() = motion;
        *self.groups.borrow_mut() = groups;
        drop(entries);
        let count = order.len();
        *self.items.order.borrow_mut() = order;
        self.items.marked.borrow_mut().clear();
        window.set_count(count as i32);
        self.items.notify.reset();
        self.plan.set(self.plan.get().wrapping_add(1));
        window.set_plan(self.plan.get());
        let message = match (count, filter.is_empty()) {
            (0, true) if mode == 1 => self.say("Nothing deleted yet", "Todavía no hay nada borrado"),
            (0, true) if mode == 2 => self.say("Nothing to review here", "No hay nada que revisar aquí"),
            (0, true) if mode == 5 => self.say("No games found", "No se encontraron juegos"),
            (0, true) if mode == 6 => String::new(),
            (0, true) => self.say("This folder is empty", "Esta carpeta está vacía"),
            (0, false) => self.say("Nothing with that name", "Nada con ese nombre"),
            _ => String::new(),
        };
        window.set_message(message.into());
        self.mark_paths(&kept);
        if moving {
            window.invoke_start_sort();
        } else {
            window.invoke_stop_sort();
        }
    }

    fn cursor(&self) -> Option<usize> {
        usize::try_from(self.window.upgrade()?.get_selected()).ok()
    }

    fn selected(&self) -> Option<Entry> {
        self.items.entry(self.cursor()?)
    }

    fn mark(&self, rows: BTreeSet<usize>, cursor: Option<usize>) {
        let Some(window) = self.window.upgrade() else { return };
        self.items.mark(rows);
        window.set_selected(cursor.map_or(-1, |row| row as i32));
        self.show_facts();
        self.schedule_preload();
    }

    fn marked_paths(&self) -> HashSet<String> {
        self.items.marked_entries().into_iter().map(|entry| entry.path).collect()
    }

    fn mark_paths(&self, paths: &HashSet<String>) {
        let count = if paths.is_empty() { 0 } else { self.items.order.borrow().len() };
        let lowered: HashSet<String> = paths.iter().map(|path| path.to_lowercase()).collect();
        let rows: BTreeSet<usize> = (0..count)
            .filter(|row| {
                self.items
                    .entry(*row)
                    .is_some_and(|entry| lowered.contains(&entry.path.to_lowercase()))
            })
            .collect();
        let first = rows.first().copied();
        self.anchor.set(first.unwrap_or(0));
        self.mark(rows, first);
    }

    fn choose(&self, row: i32) {
        let row = usize::try_from(row).ok().filter(|row| *row < self.items.order.borrow().len());
        self.anchor.set(row.unwrap_or(0));
        self.mark(row.into_iter().collect(), row);
    }

    fn extend(&self, row: usize) {
        let from = self.anchor.get().min(self.items.order.borrow().len().saturating_sub(1));
        self.mark((from.min(row)..=from.max(row)).collect(), Some(row));
    }

    fn pick(&self, row: usize, control: bool, shift: bool) {
        if shift {
            return self.extend(row);
        }
        if !control {
            return self.choose(row as i32);
        }
        let mut rows = self.items.marked.borrow().clone();
        if !rows.remove(&row) {
            rows.insert(row);
        }
        self.anchor.set(row);
        let cursor = if rows.contains(&row) { Some(row) } else { rows.last().copied() };
        self.mark(rows, cursor);
    }

    fn mark_all(&self) {
        let count = self.items.order.borrow().len();
        let cursor = self.cursor().or(count.checked_sub(1));
        self.mark((0..count).collect(), cursor);
    }

    fn lasso(&self, x1: f32, y1: f32, x2: f32, y2: f32) {
        let Some(window) = self.window.upgrade() else { return };
        let shape = shape(&window.get_shape());
        let mut rows = self.base.borrow().clone();
        rows.extend(layout::inside(&self.groups.borrow(), shape, (x1, y1), (x2, y2)));
        if *self.items.marked.borrow() == rows {
            return;
        }
        let cursor = rows.last().copied();
        self.mark(rows, cursor);
    }

    fn typed(&self, text: &str) {
        let special = |c: char| c.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&c);
        if text.is_empty() || text.chars().any(special) {
            return;
        }
        let word = {
            let mut letters = self.letters.borrow_mut();
            if letters.1.is_none_or(|time| time.elapsed() > Duration::from_millis(900)) {
                letters.0.clear();
            }
            letters.0.push_str(&text.to_lowercase());
            letters.1 = Some(Instant::now());
            letters.0.clone()
        };
        let count = self.items.order.borrow().len();
        let single = word.chars().count() == 1;
        let from = self.cursor().map_or(0, |row| row + usize::from(single));
        let found = (0..count).map(|i| (from + i) % count).find(|row| {
            self.items
                .entry(*row)
                .is_some_and(|entry| entry.name.to_lowercase().starts_with(&word))
        });
        if let (Some(row), Some(window)) = (found, self.window.upgrade()) {
            self.choose(row as i32);
            window.invoke_reveal(row as i32);
        }
    }

    fn show_facts(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let location = self.location();
        let count = self.items.order.borrow().len();
        let mut facts = Vec::new();
        let mut add = |english: &str, spanish: &str, value: String| {
            if !value.is_empty() {
                facts.push(Fact {
                    name: self.say(english, spanish).into(),
                    value: value.into(),
                });
            }
        };
        let marked = self.items.marked_entries();
        let entry = self.selected().filter(|_| marked.len() < 2).map(|entry| self.typed_entry(entry));
        let count = if marked.len() > 1 { marked.len() } else { count };
        let mut many = match (count, self.spanish) {
            (1, true) => "1 elemento".to_string(),
            (1, false) => "1 item".to_string(),
            (count, true) => format!("{count} elementos"),
            (count, false) => format!("{count} items"),
        };
        let mode = self.mode();
        let mut actions: Vec<PanelAction> = Vec::new();
        if mode == 5 {
            self.clear_details_preview();
            let game_opt = entry
                .as_ref()
                .and_then(|e| e.path.strip_prefix(":game:"))
                .and_then(|id| self.games.borrow().iter().find(|g| g.id == id).cloned());
            let has_game = game_opt.is_some();
            match game_opt {
                Some(game) => {
                    add("Launcher", "Lanzador", game.launcher.clone());
                    let size_val = match game.size {
                        Some(b) => folder::size(b, self.spanish),
                        None if game.available => self.say("Calculating...", "Calculando..."),
                        None => String::new(),
                    };
                    add("Size", "Tamaño", size_val);
                    if let Some(ts) = game.last_played.filter(|&t| t > 0) {
                        add("Last played", "Último jugado", folder::date(ts, self.spanish));
                    }
                    match (&game.mc_version, &game.mc_loader) {
                        (Some(v), Some(l)) => add("Version", "Versión", format!("{v} · {l}")),
                        (Some(v), None) => add("Version", "Versión", v.clone()),
                        (None, Some(l)) => add("Loader", "Cargador", l.clone()),
                        (None, None) => {}
                    }
                    add("Location", "Ubicación", game.install_path.clone());
                    if !game.available {
                        add("Status", "Estado", self.say("Drive disconnected", "Disco desconectado"));
                    }
                    let saves_text = match self.game_saves.borrow().get(&game.id) {
                        Some(list) if !list.is_empty() => list
                            .iter()
                            .map(|s| format!("{} ({})", folder::last_name(&s.path), self.save_confidence_label(s.confidence)))
                            .collect::<Vec<_>>()
                            .join("\n"),
                        _ => self.say("None detected", "Ninguna detectada"),
                    };
                    add("Saved games", "Partidas guardadas", saves_text);
                    if game.available {
                        if game.launch_target.is_some() {
                            actions.push(PanelAction {
                                id: "play".into(),
                                label: self.say("Play", "Jugar").into(),
                                primary: true,
                            });
                        }
                        actions.push(PanelAction {
                            id: "folder".into(),
                            label: self.say("Open folder", "Abrir carpeta").into(),
                            primary: false,
                        });
                        actions.push(PanelAction {
                            id: "saves".into(),
                            label: self.say("Saved games", "Partidas guardadas").into(),
                            primary: false,
                        });
                        if game.mods_path.is_some() {
                            actions.push(PanelAction {
                                id: "mods".into(),
                                label: self.say("Mods folder", "Carpeta de mods").into(),
                                primary: false,
                            });
                        }
                        if game.minecraft && game.worlds_path.is_some() {
                            actions.push(PanelAction {
                                id: "worlds".into(),
                                label: self.say("Worlds", "Mundos").into(),
                                primary: false,
                            });
                        }
                        if game.minecraft && game.resource_packs_path.is_some() {
                            actions.push(PanelAction {
                                id: "resourcepacks".into(),
                                label: self.say("Resource packs", "Paquetes de recursos").into(),
                                primary: false,
                            });
                        }
                        if game.minecraft && game.shader_packs_path.is_some() {
                            actions.push(PanelAction {
                                id: "shaders".into(),
                                label: "Shaders".into(),
                                primary: false,
                            });
                        }
                    }
                    let fact_px = self.fact_icon_pixels();
                    window.set_fact_icon(self.game_icon_for(&game, fact_px));
                    window.set_fact_name(game.name.as_str().into());
                }
                None => {
                    let games_count = self.items.order.borrow().len();
                    let label = if games_count == 1 {
                        self.say("1 game", "1 juego")
                    } else {
                        self.say(&format!("{games_count} games"), &format!("{games_count} juegos"))
                    };
                    add("Content", "Contenido", label);
                    window.set_fact_icon(self.icon("games", self.fact_icon_pixels()));
                    window.set_fact_name(self.say("Games", "Juegos").into());
                }
            }
            window.set_fact_preview_can_ql(has_game);
            window.set_facts(model(facts));
            window.set_fact_actions(model(actions));
            window.set_marked(marked.len() as i32);
            window.set_can_restore(false);
            window.set_selected_pinned(false);
            window.set_folder_selected(false);
            window.set_fact_shortcut(false);
            window.set_shortcut_selected(false);
            window.set_can_open_with(false);
            window.set_can_choose_app(false);
            window.set_can_mod_backup(false);
            window.set_can_extract(false);
            window.set_extract_to_label(Default::default());
            window.set_folder_tone(-1);
            window.set_status(self.view_status(count).unwrap_or_default().into());
            return;
        }
        if mode == 6 {
            self.clear_details_preview();
            let page = self.game_saves_page.borrow();
            match &entry {
                Some(e) if e.path.starts_with(":save-dir:") => {
                    let path = e.path.strip_prefix(":save-dir:").unwrap_or("");
                    if let Some((sf, mtime, sz)) = page.saves.iter().find(|(s, ..)| s.path == path) {
                        add("Confidence", "Confianza", self.save_confidence_label(sf.confidence));
                        add("Source", "Origen", sf.method.clone());
                        if let Some(b) = sz {
                            add("Size", "Tamaño", folder::size(*b, self.spanish));
                        }
                        if *mtime > 0 {
                            add("Modified", "Modificado", folder::date(*mtime, self.spanish));
                        }
                        add("Location", "Ubicación", sf.path.clone());
                        actions.push(PanelAction {
                            id: "open".into(),
                            label: self.say("Open folder", "Abrir carpeta").into(),
                            primary: true,
                        });
                        if sf.confidence == SaveConfidence::Probable {
                            actions.push(PanelAction {
                                id: "confirm".into(),
                                label: self.say("Confirm save folder", "Confirmar carpeta").into(),
                                primary: false,
                            });
                        }
                        actions.push(PanelAction {
                            id: "remove".into(),
                            label: self.say("Remove from list", "Quitar de la lista").into(),
                            primary: false,
                        });
                        window.set_fact_icon(self.icon("folder", self.fact_icon_pixels()));
                        window.set_fact_name(e.name.as_str().into());
                    }
                }
                Some(e) if e.path.starts_with(":save-bkp:") => {
                    let path = e.path.strip_prefix(":save-bkp:").unwrap_or("");
                    if let Some(rec) = page.backups.iter().find(|b| b.dir.to_string_lossy() == path) {
                        let kind = match rec.manifest.kind {
                            BackupKind::Saves => self.say("Saves", "Partidas"),
                            BackupKind::Mods => self.say("Mods", "Mods"),
                        };
                        add("Type", "Tipo", kind);
                        add("Date", "Fecha", saves::format_backup_date(rec.manifest.created_unix));
                        add("Size", "Tamaño", folder::size(rec.manifest.total_bytes, self.spanish));
                        add("Files", "Archivos", rec.manifest.total_files.to_string());
                        actions.push(PanelAction {
                            id: "restore".into(),
                            label: self.say("Restore...", "Restaurar...").into(),
                            primary: true,
                        });
                        actions.push(PanelAction {
                            id: "open".into(),
                            label: self.say("Open backup folder", "Abrir carpeta del respaldo").into(),
                            primary: false,
                        });
                        window.set_fact_icon(self.icon("archive", self.fact_icon_pixels()));
                        window.set_fact_name(e.name.as_str().into());
                    }
                }
                _ => {
                    let s_count = page.saves.len();
                    let b_count = page.backups.len();
                    add("Save folders", "Carpetas de partidas", s_count.to_string());
                    add("Backups", "Respaldos", b_count.to_string());
                    window.set_fact_icon(self.icon("games", self.fact_icon_pixels()));
                    window.set_fact_name(self.say("Saved games", "Partidas guardadas").into());
                }
            }
            drop(page);
            window.set_facts(model(facts));
            window.set_fact_actions(model(actions));
            window.set_marked(marked.len() as i32);
            window.set_can_restore(false);
            window.set_selected_pinned(false);
            window.set_folder_selected(false);
            window.set_fact_shortcut(false);
            window.set_shortcut_selected(false);
            window.set_can_open_with(false);
            window.set_can_choose_app(false);
            window.set_can_mod_backup(false);
            window.set_can_extract(false);
            window.set_extract_to_label(Default::default());
            window.set_folder_tone(-1);
            window.set_status(self.view_status(count).unwrap_or_default().into());
            return;
        }
        window.set_fact_actions(model(Vec::new()));
        match &entry {
            Some(entry) => {
                add("Type", "Tipo", self.kind(entry));
                if entry.size > 0 || (!entry.folder && entry.state == State::Here) {
                    add("Size", "Tamaño", folder::size(entry.size, self.spanish));
                }
                if !entry.folder {
                    let extension = folder::extension(&entry.name);
                    let program = if extension == "lynkotheme" {
                        Some("Lynko".to_string())
                    } else {
                        self.names.borrow_mut().get(&extension).program
                    };
                    add("Opens with", "Se abre con", program.unwrap_or_default());
                }
                if virtual_place(&location) {
                    add("Location", "Ubicación", folder::outer(&entry.path).unwrap_or_default());
                } else {
                    add("Location", "Ubicación", location.clone());
                }
                let date = folder::date(entry.modified, self.spanish);
                match entry.state {
                    State::Here => add("Modified", "Modificado", date),
                    State::Recycled => {
                        add("Deleted", "Borrado", date);
                        add("Status", "Estado", self.say("In the Recycle Bin", "En la Papelera"));
                    }
                    State::Gone => {
                        add("Deleted", "Borrado", date);
                        add("Status", "Estado", self.say("No longer exists", "Ya no existe"));
                    }
                }
                if !entry.folder && folder::is_shortcut(&entry.name) && entry.state == State::Here {
                    let key = (entry.path.clone(), entry.modified);
                    let cached = self.links.borrow().get(&key).cloned();
                    match cached {
                        Some(Some(target)) => {
                            add("Target", "Destino", target.path);
                            if !target.exists {
                                add("Status", "Estado", self.say("Target is missing", "El destino no existe"));
                            }
                        }
                        Some(None) => {}
                        None => self.read_shortcut(entry),
                    }
                }
                let fact_px = self.fact_icon_pixels();
                window.set_fact_icon(self.typed_icon(entry, fact_px));
                window.set_fact_name(
                    folder::shown_name(&entry.name, entry.folder, self.settings.borrow().file_extensions).into(),
                );
            }
            None if marked.len() > 1 => {
                let bytes = marked.iter().map(|entry| entry.size).sum();
                let folders = marked.iter().filter(|entry| entry.folder).count();
                let number = |count: usize| if count > 0 { count.to_string() } else { String::new() };
                let size = if bytes > 0 { folder::size(bytes, self.spanish) } else { String::new() };
                let location = if virtual_place(&location) { String::new() } else { location.clone() };
                add("Folders", "Carpetas", number(folders));
                add("Files", "Archivos", number(count - folders));
                add("Size", "Tamaño", size.clone());
                add("Location", "Ubicación", location.clone());
                window.set_fact_icon(self.icon("duplicates", self.fact_icon_pixels()));
                window.set_fact_name(many.as_str().into());
                many = format!("{count} {}", self.say("selected", "seleccionados"));
                if bytes > 0 {
                    many = format!("{many}, {size}");
                }
            }
            None => {
                let place = location.strip_prefix(":space:").unwrap_or(&location);
                add("Content", "Contenido", many.clone());
                add("Location", "Ubicación", if place.starts_with(':') { String::new() } else { place.to_string() });
                window.set_fact_icon(self.folder_icon(&location, self.fact_icon_pixels()));
                window.set_fact_name(self.folder_name(&location).into());
            }
        }
        window.set_facts(model(facts));
        window.set_marked(marked.len() as i32);
        window.set_can_restore(marked.iter().any(|entry| entry.state == State::Recycled));
        window.set_selected_pinned(
            !marked.is_empty() && marked.iter().all(|entry| self.settings.borrow().pinned.contains(&entry.path)),
        );
        window.set_folder_selected(!marked.is_empty() && marked.iter().all(|entry| entry.folder));
        let shortcut = entry
            .as_ref()
            .is_some_and(|entry| !entry.folder && folder::is_shortcut(&entry.name) && entry.state == State::Here);
        window.set_fact_shortcut(shortcut);
        window.set_shortcut_selected(shortcut);
        let open_with_ok = self.mode() != 1 && open_with_extension(&marked).is_some();
        window.set_can_open_with(open_with_ok);
        window.set_can_choose_app(open_with_ok && marked.len() == 1);
        window.set_can_mod_backup(self.game_for_selection(&marked, &location).is_some());
        let can_extract = self.extract_selection().is_some();
        window.set_can_extract(can_extract);
        if can_extract {
            let label = if marked.len() == 1 {
                let stem = extract::archive_stem(&marked[0].name);
                let shown = middle_elide(&stem, 24);
                self.say(&format!("Extract to \"{shown}\""), &format!("Extraer en \"{shown}\""))
            } else {
                self.say("Extract each to its folder", "Extraer cada uno en su carpeta")
            };
            window.set_extract_to_label(label.into());
        } else {
            window.set_extract_to_label(Default::default());
        }
        let settings = self.settings.borrow();
        let folder_color = entry.as_ref().and_then(|entry| settings.folder_colors.get(&entry.path).cloned());
        window.set_folder_tone(folder_color.map_or(-1, |color| {
            theme::PRESETS.iter().position(|(id, ..)| *id == color).map_or(-1, |i| i as i32)
        }));
        drop(settings);
        self.schedule_details_preview(entry.as_ref());
        if self.mode() != 0 && marked.len() < 2 {
            window.set_status(self.view_status(count).unwrap_or_default().into());
        } else if self.mode() != 0 || !virtual_place(&location) {
            window.set_status(many.into());
        }
    }

    fn show_look(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let settings = self.settings.borrow().clone();
        let dark = match settings.appearance.as_str() {
            "light" => false,
            "dark" => true,
            _ => system::dark().unwrap_or_else(|| window.get_system_dark()),
        };
        self.dark.set(dark);
        let tone = self.tone();
        let shade = |light, share| paint(tone.shade(light, share));
        let neutral = {
            let themes = self.themes.borrow();
            themes.list[themes.position(&settings.theme)].neutral
        };
        let calm = |light, share| paint(tone.shade(light, if neutral { 0.0 } else { share }));
        let look = window.global::<Look>();
        look.set_dark(dark);
        if dark {
            look.set_window(calm(0.235, 0.24));
            look.set_pane(calm(0.285, 0.26));
            look.set_ink(calm(0.965, 0.08));
            look.set_muted(calm(0.81, 0.26));
            look.set_line(calm(0.38, 0.34));
            look.set_hover(calm(0.325, 0.28));
            look.set_selected(shade(0.41, 0.42));
            look.set_nav(calm(0.33, 0.28));
            look.set_accent(shade(0.8, 1.0));
            look.set_menu(calm(0.325, 0.3));
        } else {
            look.set_window(calm(if neutral { 0.963 } else { 0.945 }, 0.11));
            look.set_pane(Color::from_rgb_u8(255, 255, 255));
            look.set_ink(calm(0.27, 0.28));
            look.set_muted(calm(0.47, 0.25));
            look.set_line(calm(0.9, 0.15));
            look.set_hover(calm(0.965, 0.08));
            look.set_selected(shade(0.905, 0.27));
            look.set_nav(calm(0.905, 0.17));
            look.set_accent(shade(0.49, 0.7));
            look.set_menu(Color::from_rgb_u8(255, 255, 255));
        }
        look.set_bar(shade(0.64, 0.9));
        window.window().set_dark_title(match settings.appearance.as_str() {
            "light" => Some(false),
            "dark" => Some(true),
            _ => None,
        });
        window.set_appearance(match settings.appearance.as_str() {
            "light" => 0,
            "dark" => 1,
            _ => 2,
        });
        window.set_tones(model(
            theme::PRESETS
                .iter()
                .map(|(_, english, spanish, tone)| ToneInfo {
                    name: self.say(english, spanish).into(),
                    tone: paint(tone.shade(tone.light, 1.0)),
                })
                .collect(),
        ));
        let preset = theme::PRESETS.iter().position(|(id, ..)| *id == settings.color);
        window.set_tone(preset.map_or(-1, |i| i as i32));
        window.set_hue(tone.hue);
        let preview_px = self.slot_pixels(48.0, false);
        let themes = self.themes.borrow();
        window.set_theme(themes.position(&settings.theme) as i32);
        window.set_themes(model(
            (0..themes.list.len())
                .map(|i| ThemeInfo {
                    name: themes.list[i].name.as_str().into(),
                    icon: themes.icon(
                        i,
                        "folder",
                        themes.list[i].folder.unwrap_or_else(|| theme::named_tone(&themes.list[i].tone)),
                        dark,
                        preview_px,
                    ),
                })
                .collect(),
        ));
        let logo = LOGO
            .replace("#0E7A57", &hex(tone.shade(tone.light - 0.22, 0.72)))
            .replace("#2CC58C", &hex(tone.shade(tone.light, 1.0)));
        window.set_logo(Image::load_from_svg_data(logo.as_bytes()).unwrap_or_default());
        window.set_program_icons(settings.program_icons);
        window.set_details(settings.details);
        window.set_folder_sizes(settings.folder_sizes);
        window.set_hidden_files(settings.hidden_files);
        window.set_file_extensions(settings.file_extensions);
        drop(themes);
        self.show_mode();
        self.show_frame();
        if self.location() == SPACE {
            self.show_overview();
        }
        self.items.notify.reset();
        self.show_facts();
        if window.get_menu() == 3 && !self.shell_raw_items.borrow().is_empty() {
            self.apply_shell_items();
        }
        if let Some(state) = self.compress_options.borrow().as_ref() {
            sync_child_look(&window, &state.window.global::<Look>(), &state.window.global::<Say>());
        }
        for job in self.compress_jobs.borrow().values() {
            sync_child_look(&window, &job.window.global::<Look>(), &job.window.global::<Say>());
        }
        match self.extract_dialog.borrow().as_ref() {
            Some(ExtractDialogState::Conflict { window: dialog, .. }) => {
                sync_child_look(&window, &dialog.global::<Look>(), &dialog.global::<Say>());
            }
            Some(ExtractDialogState::Password { window: dialog, .. }) => {
                sync_child_look(&window, &dialog.global::<Look>(), &dialog.global::<Say>());
            }
            Some(ExtractDialogState::Ratio { window: dialog, .. }) => {
                sync_child_look(&window, &dialog.global::<Look>(), &dialog.global::<Say>());
            }
            None => {}
        }
        if let Some(state) = self.quick_look_win.borrow().as_ref() {
            sync_child_look(&window, &state.window.global::<Look>(), &state.window.global::<Say>());
        }
        if let Some(state) = self.batch_rename_win.borrow().as_ref() {
            sync_child_look(&window, &state.window.global::<Look>(), &state.window.global::<Say>());
        }
    }

    fn save(&self) {
        if self.unsaved.replace(false) {
            self.settings.borrow().save();
        }
    }

    fn change(&self, action: impl FnOnce(&mut Settings)) {
        action(&mut self.settings.borrow_mut());
        self.save_soon();
        self.show_look();
    }

    fn save_soon(&self) {
        if !self.unsaved.replace(true) {
            slint::Timer::single_shot(Duration::from_millis(500), || {
                current(|explorer| explorer.save());
            });
        }
    }

    fn go(&self, path: &str, x: f32, y: f32) {
        if self.location() == path {
            return;
        }
        {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[self.tab.get()];
            tab.past.truncate(tab.position + 1);
            tab.past.push(path.to_string());
            tab.position += 1;
        }
        self.load(x, y, true);
    }

    fn visit(&self, row: usize) {
        let paths = self.sidebar();
        let Some(path) = paths.get(row) else { return };
        let here = self.location();
        let before = paths.iter().position(|path| *path == here);
        let down = before.is_none_or(|before| row > before);
        self.go(path, 0.0, if down { STEP } else { -STEP });
    }

    fn travel(&self, by: i32) {
        {
            let mut tabs = self.tabs.borrow_mut();
            let tab = &mut tabs[self.tab.get()];
            let target = tab.position as i32 + by;
            if target < 0 || target as usize >= tab.past.len() {
                return;
            }
            if by < 0 {
                *self.wanted.borrow_mut() = HashSet::from([tab.location().to_string()]);
            }
            tab.position = target as usize;
        }
        self.load(STEP * by as f32, 0.0, true);
    }

    fn up(&self) {
        let location = self.location();
        if let Some(parent) = self.above(&location) {
            *self.wanted.borrow_mut() = HashSet::from([location]);
            self.go(&parent, -STEP, 0.0);
        }
    }

    fn open(&self, row: i32) {
        let Some(entry) = usize::try_from(row).ok().and_then(|row| self.items.entry(row)) else {
            return;
        };
        if self.mode() != 0 {
            self.open_entry(&entry);
        } else if entry.folder {
            self.go(&entry.path, STEP, 0.0);
        } else if folder::is_shortcut(&entry.name) {
            self.follow_shortcut(&entry, false);
        } else if folder::extension(&entry.name) == "lynkotheme" {
            self.apply_theme(&entry.path);
        } else {
            system::open(&entry.path);
        }
    }

    fn apply_theme(&self, path: &str) {
        let added = self.themes.borrow_mut().add(path);
        let Some(window) = self.window.upgrade() else { return };
        match added {
            Ok(i) => {
                self.set_theme(i);
                window.set_painting(true);
            }
            Err(error) => window.set_status(
                format!("{}: {error}", self.say("This theme could not be opened", "No se pudo abrir el tema")).into(),
            ),
        }
    }

    fn set_theme(&self, position: usize) {
        let chosen = self.themes.borrow().list.get(position).map(|theme| (theme.id.clone(), theme.tone.clone()));
        if let Some((id, tone)) = chosen {
            self.change(|settings| {
                settings.theme = id;
                settings.color = tone;
            });
        }
    }

    fn next_id(&self) -> i32 {
        self.last_id.set(self.last_id.get() + 1);
        self.last_id.get()
    }

    fn new_tab(&self, location: &str) {
        let tab = Tab::new(self.next_id(), location);
        self.add_tab(tab);
    }

    fn add_tab(&self, tab: Tab) {
        self.tabs.borrow_mut().push(tab);
        self.tab.set(self.tabs.borrow().len() - 1);
        self.load(0.0, STEP, true);
    }

    fn reopen_tab(&self) {
        let last = self.closed.borrow_mut().pop();
        if let Some((past, position)) = last {
            let id = self.next_id();
            self.add_tab(Tab { id, past, position });
        }
    }

    fn position_of(&self, id: i32) -> Option<usize> {
        self.tabs.borrow().iter().position(|tab| tab.id == id)
    }

    fn pick_tab(&self, tab: usize) {
        if tab >= self.tabs.borrow().len() || tab == self.tab.get() {
            return;
        }
        let x = if tab > self.tab.get() { STEP } else { -STEP };
        self.tab.set(tab);
        self.load(x, 0.0, true);
    }

    fn next_tab(&self, by: i32) {
        let count = self.tabs.borrow().len() as i32;
        self.pick_tab((self.tab.get() as i32 + by).rem_euclid(count) as usize);
    }

    fn close_tab(&self, tab: usize) {
        let count = self.tabs.borrow().len();
        if tab >= count {
            return;
        }
        if count == 1 {
            let _ = slint::quit_event_loop();
            return;
        }
        let gone = self.tabs.borrow_mut().remove(tab);
        self.fade_tab(gone.id);
        self.closed.borrow_mut().push((gone.past, gone.position));
        let active = self.tab.get();
        if tab < active || active == count - 1 {
            self.tab.set(active - 1);
        }
        if tab == active {
            self.load(0.0, -STEP, true);
        } else {
            self.show_frame();
        }
    }

    fn fade_tab(&self, id: i32) {
        let row = self.strip.iter().position(|info| info.id == id);
        let Some((row, info)) = row.and_then(|row| Some((row, self.strip.row_data(row)?))) else {
            return;
        };
        self.strip.set_row_data(
            row,
            TabInfo {
                closing: true,
                active: false,
                ..info
            },
        );
        slint::Timer::single_shot(Duration::from_millis(210), move || {
            current(|explorer| {
                if let Some(row) = explorer.strip.iter().position(|info| info.id == id) {
                    explorer.strip.remove(row);
                }
            });
        });
    }

    fn show_tabs(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let tabs = self.tabs.borrow();
        window.set_tab_count(tabs.len() as i32);
        for (i, tab) in tabs.iter().enumerate() {
            let row = self.strip.iter().position(|info| info.id == tab.id);
            let info = TabInfo {
                id: tab.id,
                name: self.folder_name(tab.location()).into(),
                icon: self.folder_icon(tab.location(), self.slot_pixels(17.0, true)),
                shape: Default::default(),
                active: i == self.tab.get(),
                fresh: row.is_none() && self.strip.row_count() > 0,
                closing: false,
            };
            match row {
                Some(row) => self.strip.set_row_data(row, info),
                None => self.strip.push(info),
            }
        }
    }

    fn go_to(&self, text: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let wanted = text.trim().trim_matches('"').to_lowercase();
        let place = self
            .sidebar()
            .into_iter()
            .find(|path| self.folder_name(path).to_lowercase() == wanted);
        if wanted.is_empty() || place.is_some() {
            window.invoke_stop_typing();
            if let Some(place) = place {
                self.go(&place, STEP, 0.0);
            }
            return;
        }
        let text = text.to_string();
        std::thread::spawn(move || {
            let target = address::resolve(&text);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.arrive(target));
            });
        });
    }

    fn arrive(&self, target: Option<address::Target>) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(target) = target else {
            window.set_address_wrong(true);
            window.set_status(self.say("That address does not exist", "Esa dirección no existe").into());
            return;
        };
        window.invoke_stop_typing();
        if self.location() == target.folder {
            self.mark_paths(&target.file.into_iter().collect());
            if let Some(row) = self.cursor() {
                window.invoke_reveal(row as i32);
            }
        } else {
            *self.wanted.borrow_mut() = target.file.into_iter().collect();
            self.go(&target.folder, STEP, 0.0);
        }
    }

    fn shortcuts(&self) -> Vec<Shortcut> {
        [
            ("Copy", "Copiar", "Ctrl C"),
            ("New tab", "Pestaña nueva", "Ctrl T"),
            ("Cut", "Cortar", "Ctrl X"),
            ("Close tab", "Cerrar pestaña", "Ctrl W"),
            ("Paste", "Pegar", "Ctrl V"),
            ("Reopen closed tab", "Reabrir pestaña", "Ctrl Shift T"),
            ("Undo", "Deshacer", "Ctrl Z"),
            ("Next tab", "Pestaña siguiente", "Ctrl Tab"),
            ("Rename", "Cambiar nombre", "F2"),
            ("Go to a tab", "Ir a una pestaña", "Ctrl 1 - 9"),
            ("Delete", "Eliminar", "Del"),
            ("Open", "Abrir", "Enter"),
            ("Delete for good", "Eliminar para siempre", "Shift Del"),
            ("Open in new tab", "Abrir en otra pestaña", "Ctrl Enter"),
            ("New folder", "Nueva carpeta", "Ctrl Shift N"),
            ("Back and forward", "Atrás y adelante", "Alt ← | →"),
            ("Select all", "Seleccionar todo", "Ctrl A"),
            ("Up one level", "Subir un nivel", "Alt ↑"),
            ("Add or remove one", "Agregar o quitar uno", "Ctrl click"),
            ("Address bar", "Barra de direcciones", "Ctrl L | F4"),
            ("Select up to", "Seleccionar hasta", "Shift click"),
            ("Filter this folder", "Filtrar esta carpeta", "Ctrl F | F3"),
            ("Extend the selection", "Ampliar la selección", "Shift ↑ | ↓"),
            ("Move around the window", "Moverte por la ventana", "Tab"),
            ("Copy path", "Copiar ruta", "Ctrl Shift C"),
            ("Icon size", "Tamaño de iconos", "Ctrl + | −"),
            ("Properties", "Propiedades", "Alt Enter"),
            ("Details panel", "Panel de detalles", "Alt P"),
            ("Jump to a name", "Saltar a un nombre", "A - Z"),
            ("Refresh", "Actualizar", "F5"),
        ]
        .into_iter()
        .map(|(english, spanish, keys)| Shortcut {
            name: self.say(english, spanish).into(),
            keys: model(
                keys.split(' ')
                    .map(|key| match (key, self.spanish) {
                        ("Shift", true) => "Mayús".into(),
                        ("Del", true) => "Supr".into(),
                        _ => key.into(),
                    })
                    .collect(),
            ),
        })
        .collect()
    }

    fn native(&self, action: impl FnOnce(&slint::winit_030::winit::window::Window)) {
        use slint::winit_030::WinitWindowAccessor;
        if let Some(window) = self.window.upgrade() {
            window.window().with_winit_window(action);
        }
    }

    fn owner(&self) -> isize {
        use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let owner = Cell::new(0);
        self.native(|window| {
            if let Ok(RawWindowHandle::Win32(handle)) = window.window_handle().map(|handle| handle.as_raw()) {
                owner.set(handle.hwnd.get());
            }
        });
        owner.get()
    }

    fn run(&self, job: Job, undoing: bool) {
        let owner = self.owner();
        self.working.set(self.working.get() + 1);
        std::thread::spawn(move || {
            let occupied = job.occupied();
            let outcome = system::perform(&job, owner);
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.done(job, occupied, outcome, undoing));
            });
        });
    }

    fn worked(&self) {
        self.working.set(self.working.get().saturating_sub(1));
        if self.working.get() == 0 {
            system::wake_window(self.owner());
        }
    }

    fn done(&self, job: Job, occupied: HashSet<String>, outcome: Outcome, undoing: bool) {
        self.worked();
        let changes = job.own_changes(outcome.changes);
        if !undoing {
            if let Some(undo) = job.undo(&changes, &occupied) {
                let mut undos = self.undos.borrow_mut();
                undos.push((self.undo_label(&job), undo));
                if undos.len() > 50 {
                    undos.remove(0);
                }
            }
        }
        self.show_undo();
        self.follow(&job, &changes);
        {
            let mut cache = self.folder_sizes.borrow_mut();
            for change in &changes {
                if !change.from.is_empty() {
                    cache.mark_ancestors_stale(&change.from);
                }
                if !change.to.is_empty() {
                    cache.mark_ancestors_stale(&change.to);
                }
            }
        }
        let listed = self.mode() != 0;
        let here = self.location();
        *self.wanted.borrow_mut() = changes
            .iter()
            .filter(|change| listed || folder::parent(&change.to).is_some_and(|parent| parent.eq_ignore_ascii_case(&here)))
            .map(|change| change.to.clone())
            .collect();
        if let (Job::Create { .. }, Some(change), false) = (&job, changes.first(), undoing) {
            *self.name_next.borrow_mut() = Some(change.to.clone());
        }
        if matches!(job, Job::Move { .. }) && !undoing && !changes.is_empty() {
            self.set_cut(HashSet::new());
            system::clear_files(self.owner());
        }
        *self.notice.borrow_mut() = self.report(&job, &changes, outcome.stopped, outcome.error, undoing);
        self.show_clipboard();
        if listed {
            let notice = self.notice.borrow_mut().take();
            let gone = matches!(job, Job::Delete { .. } | Job::Restore(_) | Job::Move { .. });
            if !gone {
                self.update_paths(&changes);
            }
            self.forget(if gone { &changes } else { &[] });
            if let Some(notice) = notice {
                self.tell(notice);
            }
            return;
        }
        self.refresh();
    }

    fn follow(&self, job: &Job, changes: &[Change]) {
        if !matches!(
            job,
            Job::Move { .. } | Job::Rename { .. } | Job::RenameMany(_) | Job::Return(_)
        ) {
            return;
        }
        let mut settings = self.settings.borrow_mut();
        let mut changed = false;
        for change in changes {
            let (from, to) = (&change.from, &change.to);
            if let Some(color) = settings.folder_colors.remove(from) {
                settings.folder_colors.insert(to.clone(), color);
                changed = true;
            }
            for pinned in settings.pinned.iter_mut().filter(|pinned| *pinned == from) {
                *pinned = to.clone();
                changed = true;
            }
        }
        drop(settings);
        if changed {
            self.save_soon();
        }
    }

    fn undo_label(&self, job: &Job) -> String {
        match job {
            Job::Copy { .. } => self.say("Undo copy", "Deshacer copia"),
            Job::Move { .. } => self.say("Undo move", "Deshacer mover"),
            Job::Rename { .. } => self.say("Undo rename", "Deshacer cambio de nombre"),
            Job::RenameMany(_) => self.say("Undo batch rename", "Deshacer cambio de nombre en lote"),
            Job::Create { .. } => self.say("Undo new folder", "Deshacer carpeta nueva"),
            _ => self.say("Undo delete", "Deshacer borrado"),
        }
    }

    fn report(
        &self,
        job: &Job,
        changes: &[Change],
        stopped: bool,
        error: Option<String>,
        undoing: bool,
    ) -> Option<String> {
        if let Some(error) = error {
            let start = if undoing {
                self.say("It could not be undone", "No se pudo deshacer")
            } else {
                self.say("It could not be completed", "No se pudo completar")
            };
            return Some(format!("{start}. {error}").trim().to_string());
        }
        if undoing {
            return (!changes.is_empty()).then(|| self.say("Undone", "Deshecho"));
        }
        if stopped && changes.is_empty() {
            return Some(self.say("Cancelled", "Cancelado"));
        }
        let count = changes.len();
        let things = match (count, self.spanish) {
            (0, _) => return None,
            (1, true) => "1 elemento".to_string(),
            (1, false) => "1 item".to_string(),
            (_, true) => format!("{count} elementos"),
            (_, false) => format!("{count} items"),
        };
        let (english, spanish) = match job {
            Job::Copy { .. } => ("copied", "copiado"),
            Job::Move { .. } => ("moved", "movido"),
            Job::RenameMany(_) => ("renamed. Ctrl+Z to undo", "renombrado. Ctrl+Z para deshacer"),
            Job::Delete { forever: true, .. } => ("deleted for good", "borrado para siempre"),
            Job::Delete { .. } if changes.iter().any(|change| change.trace.is_empty()) => ("deleted", "borrado"),
            Job::Restore(_) => ("restored", "restaurado"),
            Job::Delete { .. } => ("deleted. Ctrl+Z to undo", "borrado. Ctrl+Z para deshacer"),
            _ => return None,
        };
        let spanish = if count == 1 {
            spanish.to_string()
        } else {
            spanish.replacen("ado", "ados", 1).replacen("ido", "idos", 1)
        };
        Some(format!("{things} {}", self.say(english, &spanish)))
    }

    fn tell(&self, text: String) {
        if let Some(window) = self.window.upgrade() {
            window.set_status(text.into());
        }
    }

    fn show_undo(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let undos = self.undos.borrow();
        window.set_can_undo(!undos.is_empty());
        let label = undos.last().map_or_else(|| self.say("Undo", "Deshacer"), |(label, _)| label.clone());
        window.set_undo_name(label.into());
    }

    fn show_clipboard(&self) {
        if system::clipboard_turn() != self.clipboard.get() {
            self.set_cut(HashSet::new());
        }
        if let Some(window) = self.window.upgrade() {
            window.set_can_paste(system::has_files());
        }
    }

    fn set_cut(&self, paths: HashSet<String>) {
        let before = self.cut.replace(paths);
        let after = self.cut.borrow().clone();
        if before == after {
            return;
        }
        let rows: Vec<usize> = (0..self.items.order.borrow().len())
            .filter(|row| {
                self.items
                    .entry(*row)
                    .is_some_and(|entry| before.contains(&entry.path) != after.contains(&entry.path))
            })
            .collect();
        for row in rows {
            self.items.notify.row_changed(row);
        }
    }

    fn marked_list(&self) -> Vec<String> {
        self.items.marked_entries().into_iter().map(|entry| entry.path).collect()
    }

    fn grab(&self, cut: bool) {
        if self.mode() == 1 {
            return;
        }
        let paths = self.marked_list();
        if paths.is_empty() {
            return;
        }
        if cut && self.guarded(&paths) {
            return;
        }
        if !system::put_files(&paths, cut, self.owner()) {
            return self.tell(self.say("The clipboard is busy", "El portapapeles está ocupado"));
        }
        self.clipboard.set(system::clipboard_turn());
        let count = paths.len();
        self.set_cut(if cut { paths.into_iter().collect() } else { HashSet::new() });
        self.show_clipboard();
        self.tell(if cut {
            self.say(&format!("{count} ready to move"), &format!("{count} para mover"))
        } else {
            self.say(&format!("{count} ready to copy"), &format!("{count} para copiar"))
        });
    }

    fn guarded(&self, paths: &[String]) -> bool {
        let Some(path) = paths.iter().find(|path| work::protected(path)) else {
            return false;
        };
        let name = folder::last_name(path);
        self.tell(self.say(
            &format!("{name} is part of the system, so Lynko does not touch it"),
            &format!("{name} es parte del sistema, así que Lynko no lo toca"),
        ));
        true
    }

    fn paste(&self) {
        let here = self.location();
        if virtual_place(&here) {
            return;
        }
        let Some((paths, cut)) = system::get_files(self.owner()) else { return };
        if work::inside_itself(&paths, &here) {
            return self.tell(self.say(
                "A folder cannot go inside itself",
                "Una carpeta no puede ir dentro de sí misma",
            ));
        }
        let same = |path: &String| folder::parent(path).is_some_and(|parent| parent.eq_ignore_ascii_case(&here));
        if cut && paths.iter().all(same) {
            self.set_cut(HashSet::new());
            system::clear_files(self.owner());
            return self.show_clipboard();
        }
        let job = if cut {
            Job::Move { paths, to: here }
        } else {
            Job::Copy { paths, to: here }
        };
        self.run(job, false);
    }

    fn delete(&self, forever: bool) {
        let paths = self.marked_list();
        if self.guarded(&paths) {
            return;
        }
        if !paths.is_empty() && self.mode() != 1 {
            self.run(Job::Delete { paths, forever }, false);
        }
    }

    fn undo(&self) {
        let last = self.undos.borrow_mut().pop();
        self.show_undo();
        if let Some((_, job)) = last {
            self.run(job, true);
        }
    }

    fn new_folder(&self) {
        let folder = self.location();
        if virtual_place(&folder) {
            return;
        }
        let name = work::free_name(&folder, &self.say("New folder", "Nueva carpeta"));
        self.run(Job::Create { folder, name }, false);
    }

    fn rename(&self) {
        let Some(window) = self.window.upgrade() else { return };
        if self.mode() == 1 {
            return;
        }
        let marked = self.items.marked_entries();
        if marked.len() >= 2 {
            let paths: Vec<String> = marked.iter().map(|e| e.path.clone()).collect();
            if self.guarded(&paths) {
                return;
            }
            self.open_batch_rename(marked);
            return;
        }
        let ([entry], Some(row)) = (marked.as_slice(), self.cursor()) else { return };
        if self.guarded(std::slice::from_ref(&entry.path)) {
            return;
        }
        *self.naming.borrow_mut() = Some(entry.path.clone());
        self.typed_name.borrow_mut().take();
        window.set_rename_live(false);
        window.set_rename_wrong(false);
        let extensions = self.settings.borrow().file_extensions;
        let shown = folder::shown_name(&entry.name, entry.folder, extensions);
        window.set_rename_start(shown.into());
        window.set_rename_end(work::stem_length(shown, entry.folder || !extensions) as i32);
        window.invoke_reveal(row as i32);
        window.set_renaming(row as i32);
    }

    fn open_batch_rename(&self, marked: Vec<Entry>) {
        self.close_batch_rename();
        let Some(main) = self.window.upgrade() else { return };
        let Ok(dialog) = BatchRenameWindow::new() else { return };
        sync_child_look(&main, &dialog.global::<Look>(), &dialog.global::<Say>());
        let count = marked.len();
        let heading = self.say(
            &format!("Rename {count} items"),
            &format!("Cambiar nombre a {count} elementos"),
        );
        let saved_tab = self.settings.borrow().batch_rename_tab.clamp(0, 4);
        let saved_size = self.settings.borrow().window_sizes.get("batch_rename").copied();
        dialog.set_heading(heading.into());
        dialog.set_active_tab(saved_tab);
        dialog.set_find_text(Default::default());
        dialog.set_replace_text(Default::default());
        dialog.set_match_case(false);
        dialog.set_numbering(false);
        dialog.set_pattern_text(Default::default());
        dialog.set_start_text("1".into());
        dialog.set_step_text("1".into());
        dialog.set_number_pos(0);
        dialog.set_prefix_text(Default::default());
        dialog.set_suffix_text(Default::default());
        dialog.set_case_mode(0);
        dialog.set_change_ext(false);
        dialog.set_ext_text(Default::default());
        dialog.on_tab_picked(|tab| {
            current(|explorer| {
                explorer.settings.borrow_mut().batch_rename_tab = tab.clamp(0, 4);
                explorer.save_soon();
            });
        });
        dialog.on_clear_action(|action| {
            current(|explorer| explorer.clear_batch_rename_action(action));
        });
        dialog.on_options_changed(|| {
            current(|explorer| explorer.update_batch_rename_preview());
        });
        dialog.on_apply(|| {
            current(|explorer| explorer.apply_batch_rename());
        });
        dialog.on_dismiss(|| {
            current(|explorer| explorer.close_batch_rename());
        });
        dialog.window().on_close_requested(|| {
            current(|explorer| explorer.close_batch_rename());
            slint::CloseRequestResponse::HideWindow
        });
        #[cfg(target_os = "windows")]
        {
            use slint::winit_030::winit::event::WindowEvent as WinitEvent;
            use slint::winit_030::{EventResult, WinitWindowAccessor};
            dialog.window().on_winit_window_event(|_, event| {
                match event {
                    WinitEvent::Moved(_) | WinitEvent::Resized(_) => {
                        current(|explorer| explorer.save_batch_rename_bounds());
                    }
                    _ => {}
                }
                EventResult::Propagate
            });
        }
        if let Some(sz) = saved_size {
            let areas = system::monitor_work_areas();
            let max_w = areas.iter().map(|a| a.2).max().unwrap_or(1600).max(600);
            let max_h = areas.iter().map(|a| a.3).max().unwrap_or(1000).max(480);
            let w = sz.width.clamp(580, max_w) as u32;
            let h = sz.height.clamp(460, max_h) as u32;
            dialog.window().set_size(slint::PhysicalSize::new(w, h));
        }
        if dialog.show().is_err() {
            return;
        }
        let inputs: Vec<BatchInput> = marked
            .into_iter()
            .filter(|e| e.state == State::Here)
            .map(|e| BatchInput {
                path: e.path,
                name: e.name,
                folder: e.folder,
            })
            .collect();
        *self.batch_rename_win.borrow_mut() = Some(BatchRenameState {
            window: dialog,
            inputs,
            placed: false,
        });
        self.update_batch_rename_preview();
        self.position_batch_rename_window(true);
        let _ = slint::invoke_from_event_loop(|| {
            current(|explorer| explorer.position_batch_rename_window(true));
        });
        slint::Timer::single_shot(Duration::from_millis(30), || {
            current(|explorer| explorer.position_batch_rename_window(false));
        });
    }

    fn position_batch_rename_window(&self, force: bool) {
        let owner = self.owner();
        let mut slot = self.batch_rename_win.borrow_mut();
        let Some(state) = slot.as_mut() else { return };
        if state.placed && !force {
            return;
        }
        let child_hwnd = window_hwnd(state.window.window());
        if child_hwnd == 0 {
            return;
        }
        system::set_window_owner(child_hwnd, owner);
        self.place_child_window(child_hwnd, "batch_rename", 0);
        system::bring_to_front(child_hwnd);
        state.window.invoke_focus_keys();
        state.placed = true;
    }

    fn save_batch_rename_bounds(&self) {
        let rect = {
            let slot = self.batch_rename_win.borrow();
            let Some(state) = slot.as_ref() else { return };
            if !state.placed {
                return;
            }
            system::window_rect(window_hwnd(state.window.window()))
        };
        if let Some((x, y, w, h)) = rect {
            if w >= 400 && h >= 320 {
                let mut settings = self.settings.borrow_mut();
                settings
                    .window_positions
                    .insert("batch_rename".to_string(), WindowPos { x, y });
                settings
                    .window_sizes
                    .insert("batch_rename".to_string(), WindowSize { width: w, height: h });
                drop(settings);
                self.save_soon();
            }
        }
    }

    fn clear_batch_rename_action(&self, action: i32) {
        {
            let slot = self.batch_rename_win.borrow();
            let Some(state) = slot.as_ref() else { return };
            let win = &state.window;
            match action {
                0 => {
                    win.set_find_text(Default::default());
                    win.set_replace_text(Default::default());
                    win.set_match_case(false);
                }
                1 => {
                    win.set_numbering(false);
                    win.set_pattern_text(Default::default());
                    win.set_start_text("1".into());
                    win.set_step_text("1".into());
                    win.set_number_pos(0);
                }
                2 => {
                    win.set_prefix_text(Default::default());
                    win.set_suffix_text(Default::default());
                }
                3 => {
                    win.set_case_mode(0);
                }
                4 => {
                    win.set_change_ext(false);
                    win.set_ext_text(Default::default());
                }
                _ => return,
            }
        }
        self.update_batch_rename_preview();
    }

    fn batch_rename_options(win: &BatchRenameWindow) -> BatchOptions {
        let start = win.get_start_text().trim().parse::<i64>().unwrap_or(1);
        let step = win.get_step_text().trim().parse::<i64>().unwrap_or(1);
        BatchOptions {
            find: win.get_find_text().to_string(),
            replace: win.get_replace_text().to_string(),
            match_case: win.get_match_case(),
            numbering: win.get_numbering(),
            pattern: win.get_pattern_text().to_string(),
            start,
            step,
            number_pos: NumberPosition::from_index(win.get_number_pos()),
            prefix: win.get_prefix_text().to_string(),
            suffix: win.get_suffix_text().to_string(),
            case_mode: CaseMode::from_index(win.get_case_mode()),
            change_ext: win.get_change_ext(),
            new_ext: win.get_ext_text().to_string(),
        }
    }

    fn update_batch_rename_preview(&self) {
        let slot = self.batch_rename_win.borrow();
        let Some(state) = slot.as_ref() else { return };
        let opts = Self::batch_rename_options(&state.window);
        let plan = batch_rename::compute_plan(&state.inputs, &opts);
        let flags = batch_rename::active_flags(&opts);
        let chips: Vec<BatchActionChip> = batch_rename::active_summaries(&opts, self.spanish)
            .into_iter()
            .map(|(action, label)| BatchActionChip {
                action,
                label: label.into(),
            })
            .collect();
        let rows: Vec<BatchRenameRow> = plan
            .items
            .iter()
            .map(|item| {
                let conflict = match item.conflict {
                    ConflictKind::None => String::new(),
                    ConflictKind::Empty => self.say("Name is empty or invalid", "Nombre vacío o inválido"),
                    ConflictKind::InvalidChars => self.say("Contains invalid characters", "Contiene caracteres inválidos"),
                    ConflictKind::ReservedName => self.say("Reserved by Windows", "Reservado por Windows"),
                    ConflictKind::TooLong => self.say("Name is too long", "Nombre demasiado largo"),
                    ConflictKind::DuplicateInBatch => self.say("Duplicate name", "Nombre duplicado"),
                    ConflictKind::ExistsOnDisk => self.say("Already exists", "Ya existe en la carpeta"),
                };
                BatchRenameRow {
                    current: item.current.as_str().into(),
                    proposed: item.proposed.as_str().into(),
                    diff_before: item.diff_before.as_str().into(),
                    diff_changed: item.diff_changed.as_str().into(),
                    diff_after: item.diff_after.as_str().into(),
                    changed: item.changed,
                    conflict: conflict.into(),
                }
            })
            .collect();
        let total = plan.items.len();
        let summary = if self.spanish {
            let change_word = if plan.changed_count == 1 { "cambia" } else { "cambian" };
            let conflict_word = if plan.conflict_count == 1 { "conflicto" } else { "conflictos" };
            format!("{} de {total} {change_word}, {} {conflict_word}", plan.changed_count, plan.conflict_count)
        } else {
            let change_word = if plan.changed_count == 1 { "changes" } else { "change" };
            let conflict_word = if plan.conflict_count == 1 { "conflict" } else { "conflicts" };
            format!("{} of {total} {change_word}, {} {conflict_word}", plan.changed_count, plan.conflict_count)
        };
        state.window.set_active_marks(model(flags.to_vec()));
        state.window.set_active_chips(model(chips));
        state.window.set_rows(model(rows));
        state.window.set_changed_count(plan.changed_count as i32);
        state.window.set_conflict_count(plan.conflict_count as i32);
        state.window.set_summary_text(summary.into());
    }

    fn apply_batch_rename(&self) {
        let pairs = {
            let slot = self.batch_rename_win.borrow();
            let Some(state) = slot.as_ref() else { return };
            let opts = Self::batch_rename_options(&state.window);
            let plan = batch_rename::compute_plan(&state.inputs, &opts);
            if plan.conflict_count > 0 || plan.changed_count == 0 {
                return;
            }
            plan.items
                .into_iter()
                .filter(|item| item.changed)
                .map(|item| (item.path, item.proposed))
                .collect::<Vec<_>>()
        };
        self.close_batch_rename();
        if !pairs.is_empty() {
            self.run(Job::RenameMany(pairs), false);
        }
    }

    fn close_batch_rename(&self) {
        self.save_batch_rename_bounds();
        if let Some(state) = self.batch_rename_win.borrow_mut().take() {
            let _ = state.window.hide();
        }
        let owner = self.owner();
        if owner != 0 {
            system::bring_to_front(owner);
        }
        if let Some(main) = self.window.upgrade() {
            main.invoke_focus_keys();
        }
        self.sync_details_host();
    }

    fn renamed(&self, text: &str) {
        let Some(window) = self.window.upgrade() else { return };
        let Some(path) = self.naming.borrow_mut().take() else { return };
        let folder = self
            .items
            .entries
            .borrow()
            .iter()
            .find(|entry| entry.path == path)
            .is_some_and(|entry| entry.folder);
        let original = work::name_of(&path);
        let extensions = self.settings.borrow().file_extensions;
        let name = work::renamed_name(&original, text, folder, extensions);
        if name.is_empty() || name == original {
            return self.stop_naming();
        }
        if !work::valid_name(&name) {
            *self.naming.borrow_mut() = Some(path);
            window.set_rename_wrong(true);
            return self.tell(self.say(
                "A name cannot have \\ / : * ? \" < > | or end with a dot",
                "Un nombre no puede llevar \\ / : * ? \" < > | ni terminar en punto",
            ));
        }
        self.stop_naming();
        self.run(
            Job::Rename {
                path,
                name,
            },
            false,
        );
    }

    fn pin(&self) {
        let marked: Vec<Entry> = self.items.marked_entries().into_iter().filter(|entry| entry.folder).collect();
        self.change(|settings| {
            let all = marked.iter().all(|entry| settings.pinned.contains(&entry.path));
            for entry in marked {
                settings.pinned.retain(|path| *path != entry.path);
                if !all {
                    settings.pinned.push(entry.path);
                }
            }
        });
    }

    fn unpin(&self, row: usize) {
        if let Some(path) = self.sidebar().get(row) {
            self.change(|settings| settings.pinned.retain(|pinned| pinned != path));
        }
    }

    fn look_after(&self, location: &str) {
        let turn = self.turn.get();
        let watch = system::watch(location, move || {
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.folder_changed());
            });
        });
        self.watch.replace(watch.map(|watch| (turn, watch)));
    }

    fn folder_changed(&self) {
        if self.stale.replace(true) {
            return;
        }
        let pause = if self.items.entries.borrow().len() > 3000 { 1500 } else { 350 };
        slint::Timer::single_shot(Duration::from_millis(pause), || {
            current(|explorer| explorer.catch_up());
        });
    }

    fn catch_up(&self) {
        self.stale.set(false);
        let location = self.location();
        if virtual_place(&location) {
            return;
        }
        self.folder_sizes.borrow_mut().mark_ancestors_stale(&location);
        if self.naming.borrow().is_some() {
            return self.folder_changed();
        }
        self.load(0.0, 0.0, false);
    }

    fn show_system(&self) {
        let Some(window) = self.window.upgrade() else { return };
        let look = window.global::<Look>();
        look.set_motion(system::animations());
        look.set_scale(system::text_scale());
        window.set_click_pause(system::double_click());
        if let Some(state) = self.compress_options.borrow().as_ref() {
            sync_child_look(&window, &state.window.global::<Look>(), &state.window.global::<Say>());
        }
        for job in self.compress_jobs.borrow().values() {
            sync_child_look(&window, &job.window.global::<Look>(), &job.window.global::<Say>());
        }
        match self.extract_dialog.borrow().as_ref() {
            Some(ExtractDialogState::Conflict { window: dialog, .. }) => {
                sync_child_look(&window, &dialog.global::<Look>(), &dialog.global::<Say>());
            }
            Some(ExtractDialogState::Password { window: dialog, .. }) => {
                sync_child_look(&window, &dialog.global::<Look>(), &dialog.global::<Say>());
            }
            Some(ExtractDialogState::Ratio { window: dialog, .. }) => {
                sync_child_look(&window, &dialog.global::<Look>(), &dialog.global::<Say>());
            }
            None => {}
        }
        if let Some(state) = self.quick_look_win.borrow().as_ref() {
            sync_child_look(&window, &state.window.global::<Look>(), &state.window.global::<Say>());
        }
        if let Some(state) = self.batch_rename_win.borrow().as_ref() {
            sync_child_look(&window, &state.window.global::<Look>(), &state.window.global::<Say>());
        }
    }

    fn awake(&self) {
        self.show_system();
        self.show_clipboard();
        self.accept_drags();
        let refresh = self.refresh_on_focus.replace(false);
        if refresh && self.mode() == 0 && !virtual_place(&self.location()) {
            self.folder_sizes.borrow_mut().mark_ancestors_stale(&self.location());
        }
        if refresh || self.mode() == 1 || self.location() == SPACE {
            self.load(0.0, 0.0, false);
        }
        self.read_drives();
    }

    fn read_drives(&self) {
        std::thread::spawn(|| {
            let drives = system::drives();
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| {
                    if *explorer.drives.borrow() != drives {
                        *explorer.drives.borrow_mut() = drives;
                        explorer.show_frame();
                        if explorer.location() == SPACE {
                            explorer.show_drives();
                        }
                    }
                });
            });
        });
    }

    fn refresh(&self) {
        if self.mode() == 0 && !virtual_place(&self.location()) {
            let mut cache = self.folder_sizes.borrow_mut();
            cache.mark_ancestors_stale(&self.location());
            for entry in self.items.entries.borrow().iter() {
                if entry.folder {
                    cache.mark_stale(&entry.path);
                }
            }
        }
        self.read_drives();
        self.load(0.0, 0.0, false);
    }

    fn picture_ready(&self, key: Key, picture: Option<Picture>) {
        self.pictures.borrow_mut().put(key.clone(), picture);
        let pixels = self.icon_pixels();
        if key.1 == pixels {
            let rows: Vec<usize> = {
                let (order, entries) = (self.items.order.borrow(), self.items.entries.borrow());
                (0..order.len())
                    .filter(|row| !entries[order[*row]].folder && pictures::key(&entries[order[*row]], pixels).0 == key)
                    .collect()
            };
            for row in rows {
                self.items.notify.row_changed(row);
            }
        }
        if key.0.starts_with('?') {
            self.show_typed();
        }
        let fact_px = self.fact_icon_pixels();
        if key.1 == fact_px {
            if let (Some(window), Some(entry)) = (self.window.upgrade(), self.selected()) {
                let entry = self.typed_entry(entry);
                window.set_fact_icon(self.typed_icon(&entry, fact_px));
            }
        }
    }
}

#[cfg(test)]
fn filter_and_sort_games(
    games: &[GameEntry],
    launcher: &str,
    query: &str,
    sort: i32,
) -> Vec<GameEntry> {
    let q = query.trim().to_ascii_lowercase();
    let mut out: Vec<GameEntry> = games
        .iter()
        .filter(|g| launcher.is_empty() || g.launcher == launcher)
        .filter(|g| {
            if q.is_empty() {
                return true;
            }
            g.name.to_ascii_lowercase().contains(&q)
                || g.launcher.to_ascii_lowercase().contains(&q)
                || g.mc_version
                    .as_deref()
                    .is_some_and(|v| v.to_ascii_lowercase().contains(&q))
                || g.mc_loader
                    .as_deref()
                    .is_some_and(|l| l.to_ascii_lowercase().contains(&q))
        })
        .cloned()
        .collect();
    match sort {
        1 => out.sort_by(|a, b| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase())),
        2 => out.sort_by(|a, b| {
            b.available
                .cmp(&a.available)
                .then_with(|| b.size.unwrap_or(0).cmp(&a.size.unwrap_or(0)))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        }),
        _ => out.sort_by(|a, b| {
            b.available
                .cmp(&a.available)
                .then_with(|| b.last_played.is_some().cmp(&a.last_played.is_some()))
                .then_with(|| b.last_played.unwrap_or(0).cmp(&a.last_played.unwrap_or(0)))
                .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
        }),
    }
    out
}

fn path_relative_parts<'a>(path: &'a str, base: &str) -> Option<Vec<&'a str>> {
    let p = path.trim_end_matches(['\\', '/']);
    let b = base.trim_end_matches(['\\', '/']);
    if b.is_empty() || p.len() < b.len() {
        return None;
    }
    let head = p.get(..b.len())?;
    if !head.eq_ignore_ascii_case(b) {
        return None;
    }
    let rest = &p[b.len()..];
    if rest.is_empty() {
        return Some(Vec::new());
    }
    if !rest.starts_with('\\') && !rest.starts_with('/') {
        return None;
    }
    Some(
        rest.split(['\\', '/'])
            .filter(|s| !s.is_empty())
            .collect(),
    )
}

fn game_breadcrumb(location: &str, games: &[GameEntry], spanish: bool) -> Option<(Vec<String>, Vec<String>)> {
    if location.is_empty() {
        return None;
    }
    let games_label = if spanish { "Juegos" } else { "Games" }.to_string();
    if let Some(id) = location.strip_prefix(GAME_SAVES) {
        let saves_label = if spanish { "Partidas guardadas" } else { "Saved games" }.to_string();
        if let Some(game) = games.iter().find(|g| g.id == id) {
            return Some((
                vec![GAMES.to_string(), game.install_path.clone(), location.to_string()],
                vec![games_label, game.name.clone(), saves_label],
            ));
        }
        return Some((
            vec![GAMES.to_string(), location.to_string()],
            vec![games_label, saves_label],
        ));
    }
    if virtual_place(location) {
        return None;
    }
    for game in games {
        if let Some(rel) = path_relative_parts(location, &game.install_path) {
            let mut paths = vec![GAMES.to_string(), game.install_path.clone()];
            let mut labels = vec![games_label, game.name.clone()];
            let mut cur = game.install_path.trim_end_matches(['\\', '/']).to_string();
            for seg in rel {
                cur.push('\\');
                cur.push_str(seg);
                paths.push(cur.clone());
                labels.push(seg.to_string());
            }
            return Some((paths, labels));
        }
        let extra = [
            (&game.worlds_path, if spanish { "Mundos" } else { "Worlds" }),
            (&game.mods_path, "Mods"),
            (&game.resource_packs_path, if spanish { "Paquetes de recursos" } else { "Resource packs" }),
            (&game.shader_packs_path, "Shaders"),
            (&game.screenshots_path, if spanish { "Capturas" } else { "Screenshots" }),
        ];
        for (slot, label) in extra {
            if let Some(extra_base) = slot {
                if let Some(rel) = path_relative_parts(location, extra_base) {
                    let mut paths = vec![GAMES.to_string(), game.install_path.clone(), extra_base.clone()];
                    let mut labels = vec![games_label, game.name.clone(), label.to_string()];
                    let mut cur = extra_base.trim_end_matches(['\\', '/']).to_string();
                    for seg in rel {
                        cur.push('\\');
                        cur.push_str(seg);
                        paths.push(cur.clone());
                        labels.push(seg.to_string());
                    }
                    return Some((paths, labels));
                }
            }
        }
    }
    None
}

fn hex([r, g, b]: [u8; 3]) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn compress_heading(count: usize, name: &str, spanish: bool) -> String {
    let shown = middle_elide(name, 26);
    compress_heading_full(count, &shown, spanish)
}

fn compress_heading_full(count: usize, name: &str, spanish: bool) -> String {
    match (count, spanish) {
        (1, true) => format!("Comprimiendo 1 elemento en {name}"),
        (1, false) => format!("Compressing 1 item to {name}"),
        (_, true) => format!("Comprimiendo {count} elementos en {name}"),
        (_, false) => format!("Compressing {count} items to {name}"),
    }
}

fn extract_heading(count: usize, name: &str, spanish: bool) -> String {
    let shown = middle_elide(name, 26);
    extract_heading_full(count, &shown, spanish)
}

fn extract_heading_full(count: usize, name: &str, spanish: bool) -> String {
    match (count, spanish) {
        (0, true) => format!("Extrayendo {name}"),
        (0, false) => format!("Extracting {name}"),
        (1, true) => format!("Extrayendo 1 elemento de {name}"),
        (1, false) => format!("Extracting 1 item from {name}"),
        (_, true) => format!("Extrayendo {count} elementos de {name}"),
        (_, false) => format!("Extracting {count} items from {name}"),
    }
}

fn paused_heading(base: &str, spanish: bool) -> String {
    if spanish {
        format!("En pausa - {base}")
    } else {
        format!("Paused - {base}")
    }
}

fn format_count(n: usize, spanish: bool) -> String {
    let sep = if spanish { '.' } else { ',' };
    let digits = n.to_string();
    let len = digits.len();
    let mut out = String::with_capacity(len + len / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (len - i) % 3 == 0 {
            out.push(sep);
        }
        out.push(ch);
    }
    out
}

fn format_items_progress(done: usize, total: usize, spanish: bool) -> String {
    if total > 0 {
        let d = format_count(done.min(total), spanish);
        let t = format_count(total, spanish);
        if total == 1 {
            if spanish {
                format!("{d} de {t} archivo")
            } else {
                format!("{d} of {t} file")
            }
        } else if spanish {
            format!("{d} de {t} archivos")
        } else {
            format!("{d} of {t} files")
        }
    } else if done > 0 {
        let d = format_count(done, spanish);
        if done == 1 {
            if spanish { format!("{d} archivo") } else { format!("{d} file") }
        } else if spanish {
            format!("{d} archivos")
        } else {
            format!("{d} files")
        }
    } else {
        String::new()
    }
}

fn format_elapsed(duration: Duration, spanish: bool) -> String {
    let total_secs = duration.as_secs();
    let hours = total_secs / 3600;
    let mins = (total_secs % 3600) / 60;
    let secs = total_secs % 60;
    let clock = if hours > 0 {
        format!("{hours}:{mins:02}:{secs:02}")
    } else {
        format!("{mins}:{secs:02}")
    };
    if spanish {
        format!("Transcurrido {clock}")
    } else {
        format!("Elapsed {clock}")
    }
}

fn format_duration_short(duration: Duration, spanish: bool) -> String {
    let secs = duration.as_secs();
    if secs < 1 {
        let ms = duration.as_millis();
        return format!("{ms} ms");
    }
    if secs < 60 {
        return format!("{secs} s");
    }
    let mins = secs / 60;
    let rem_s = secs % 60;
    if mins < 60 {
        if rem_s == 0 {
            return format!("{mins} min");
        }
        return format!("{mins} min {rem_s} s");
    }
    let hours = mins / 60;
    let rem_m = mins % 60;
    if spanish {
        format!("{hours} h {rem_m} min")
    } else {
        format!("{hours} h {rem_m} min")
    }
}

fn format_speed_pair(current_bps: f64, avg_bps: f64, spanish: bool) -> String {
    if current_bps >= 1.0 && avg_bps >= 1.0 {
        let cur = format_speed(current_bps, spanish);
        let avg = format_speed(avg_bps, spanish);
        if spanish {
            format!("{cur} (prom. {avg})")
        } else {
            format!("{cur} (avg {avg})")
        }
    } else if avg_bps >= 1.0 {
        let avg = format_speed(avg_bps, spanish);
        if spanish {
            format!("Prom. {avg}")
        } else {
            format!("Avg {avg}")
        }
    } else if current_bps >= 1.0 {
        format_speed(current_bps, spanish)
    } else {
        String::new()
    }
}

fn saved_percent(source: u64, output: u64) -> u32 {
    if source == 0 || output >= source {
        0
    } else {
        (((source - output) as f64 / source as f64) * 100.0).round().clamp(0.0, 100.0) as u32
    }
}

fn format_compression_ratio(source_done: u64, output_written: u64, spanish: bool) -> String {
    if output_written == 0 {
        return String::new();
    }
    let size_s = folder::size(output_written, spanish);
    if source_done == 0 {
        return size_s;
    }
    let saved = saved_percent(source_done, output_written);
    if spanish {
        format!("{size_s} · Ahorro {saved} %")
    } else {
        format!("{size_s} · Saved {saved} %")
    }
}

fn format_extracted_written(written: u64, spanish: bool) -> String {
    if written == 0 {
        return String::new();
    }
    let size_s = folder::size(written, spanish);
    if spanish {
        format!("Escrito: {size_s}")
    } else {
        format!("Written: {size_s}")
    }
}

fn format_compress_summary(elapsed: Duration, source: u64, output: u64, spanish: bool) -> String {
    let time_s = format_duration_short(elapsed, spanish);
    let size_s = folder::size(output, spanish);
    let saved = saved_percent(source, output);
    if spanish {
        format!("Listo en {time_s} · {size_s} · Ahorro {saved} %")
    } else {
        format!("Done in {time_s} · {size_s} · Saved {saved} %")
    }
}

fn format_extract_summary(elapsed: Duration, written: u64, items_done: usize, spanish: bool) -> String {
    let time_s = format_duration_short(elapsed, spanish);
    let size_s = folder::size(written, spanish);
    let items_s = format_items_progress(items_done, 0, spanish);
    if items_s.is_empty() {
        if spanish {
            format!("Listo en {time_s} · {size_s}")
        } else {
            format!("Done in {time_s} · {size_s}")
        }
    } else if spanish {
        format!("Listo en {time_s} · {size_s} · {items_s}")
    } else {
        format!("Done in {time_s} · {size_s} · {items_s}")
    }
}

fn build_speed_graph_paths(samples: &[f64], width: f32, height: f32) -> (String, String, f64) {
    if samples.len() < 2 {
        return (String::new(), String::new(), 0.0);
    }
    let peak = samples.iter().copied().fold(0.0_f64, f64::max);
    if peak < 1.0 {
        return (String::new(), String::new(), 0.0);
    }
    let top = peak * 1.15;
    let denom = (samples.len() - 1) as f32;
    let mut line = String::with_capacity(samples.len() * 16);
    let mut fill = String::with_capacity(samples.len() * 16 + 32);
    for (i, &val) in samples.iter().enumerate() {
        let x = (i as f32 / denom) * width;
        let norm = (val / top).clamp(0.0, 1.0) as f32;
        let y = height - norm * (height - 4.0) - 2.0;
        if i == 0 {
            let _ = std::fmt::Write::write_fmt(&mut line, format_args!("M {x:.1} {y:.1}"));
            let _ = std::fmt::Write::write_fmt(&mut fill, format_args!("M {x:.1} {height:.1} L {x:.1} {y:.1}"));
        } else {
            let _ = std::fmt::Write::write_fmt(&mut line, format_args!(" L {x:.1} {y:.1}"));
            let _ = std::fmt::Write::write_fmt(&mut fill, format_args!(" L {x:.1} {y:.1}"));
        }
    }
    let _ = std::fmt::Write::write_fmt(&mut fill, format_args!(" L {width:.1} {height:.1} Z"));
    (line, fill, peak)
}

fn clamp_window_position(
    desired: (i32, i32),
    size: (i32, i32),
    work_areas: &[(i32, i32, i32, i32)],
) -> (i32, i32) {
    if work_areas.is_empty() {
        return desired;
    }
    let (dx, dy) = desired;
    let (w, h) = (size.0.max(1), size.1.max(1));
    let cx = dx + w / 2;
    let cy = dy + h / 2;
    let mut best = work_areas[0];
    let mut best_overlap: i64 = -1;
    let mut best_dist: i64 = i64::MAX;
    for &area in work_areas {
        let (l, t, r, b) = area;
        let ox = (dx + w).min(r) - dx.max(l);
        let oy = (dy + h).min(b) - dy.max(t);
        let overlap = if ox > 0 && oy > 0 { i64::from(ox) * i64::from(oy) } else { 0 };
        let px = cx.clamp(l, r);
        let py = cy.clamp(t, b);
        let dist = i64::from(cx - px).pow(2) + i64::from(cy - py).pow(2);
        if overlap > best_overlap || (overlap == best_overlap && dist < best_dist) {
            best_overlap = overlap;
            best_dist = dist;
            best = area;
        }
    }
    let (l, t, r, b) = best;
    let max_x = (r - w).max(l);
    let max_y = (b - h).max(t);
    (dx.clamp(l, max_x), dy.clamp(t, max_y))
}

fn quick_look_target_size(
    aspect: Option<f32>,
    is_pdf: bool,
    work_area: (i32, i32, i32, i32),
    dpr: f32,
    look_scale: f32,
) -> (i32, i32) {
    let work_w = (work_area.2 - work_area.0).max(480);
    let work_h = (work_area.3 - work_area.1).max(360);
    let max_w = ((work_w as f32) * 0.88).round() as i32;
    let max_h = ((work_h as f32) * 0.88).round() as i32;
    let min_w = (460.0 * look_scale * dpr).round() as i32;
    let min_h = (360.0 * look_scale * dpr).round() as i32;
    let chrome_w = (30.0 * dpr).round();
    let pdf_bar = if is_pdf { (52.0 * dpr).round() } else { 0.0 };
    let chrome_h = ((36.0 + 10.0 + 32.0 * look_scale + 22.0) * dpr).round() + pdf_bar;
    let max_pw = (max_w as f32 - chrome_w).max(240.0);
    let max_ph = (max_h as f32 - chrome_h).max(200.0);
    let (raw_w, raw_h) = match aspect {
        Some(a) if a > 1.08 => {
            let mut pw = (940.0 * look_scale.min(1.25) * dpr).min(max_pw);
            let mut ph = pw / a;
            if ph > max_ph {
                ph = max_ph;
                pw = (ph * a).min(max_pw);
            }
            ((pw + chrome_w).round() as i32, (ph + chrome_h).round() as i32)
        }
        Some(a) if a < 0.92 => {
            let mut ph = (780.0 * look_scale.min(1.25) * dpr).min(max_ph);
            let mut pw = ph * a;
            if pw > max_pw {
                pw = max_pw;
                ph = (pw / a).min(max_ph);
            }
            ((pw + chrome_w).round() as i32, (ph + chrome_h).round() as i32)
        }
        Some(_) => {
            let side = (680.0 * look_scale.min(1.25) * dpr).min(max_pw).min(max_ph);
            ((side + chrome_w).round() as i32, (side + chrome_h).round() as i32)
        }
        None => (
            (820.0 * look_scale * dpr).round() as i32,
            (620.0 * look_scale * dpr).round() as i32,
        ),
    };
    (
        raw_w.clamp(min_w.min(max_w), max_w),
        raw_h.clamp(min_h.min(max_h), max_h),
    )
}

fn cascaded_window_position(
    base: (i32, i32),
    size: (i32, i32),
    step_index: usize,
    step_px: i32,
    work_areas: &[(i32, i32, i32, i32)],
) -> (i32, i32) {
    let clamped_base = clamp_window_position(base, size, work_areas);
    if step_index == 0 || step_px <= 0 {
        return clamped_base;
    }
    let offset = (step_index as i32).saturating_mul(step_px);
    let candidate = (clamped_base.0.saturating_add(offset), clamped_base.1.saturating_add(offset));
    if work_areas.is_empty() {
        return candidate;
    }
    let (w, h) = (size.0.max(1), size.1.max(1));
    let cx = clamped_base.0 + w / 2;
    let cy = clamped_base.1 + h / 2;
    let area = work_areas
        .iter()
        .copied()
        .find(|&(l, t, r, b)| cx >= l && cx <= r && cy >= t && cy <= b)
        .unwrap_or(work_areas[0]);
    let (l, t, r, b) = area;
    let span_x = (r - w - l).max(1);
    let span_y = (b - h - t).max(1);
    let x = if candidate.0 <= r - w {
        candidate.0
    } else {
        l + (candidate.0 - l).rem_euclid(span_x)
    };
    let y = if candidate.1 <= b - h {
        candidate.1
    } else {
        t + (candidate.1 - t).rem_euclid(span_y)
    };
    clamp_window_position((x, y), size, work_areas)
}

fn attach_progress_window_events(window: &slint::Window, id: u64) {
    use slint::winit_030::winit::event::WindowEvent;
    use slint::winit_030::{EventResult, WinitWindowAccessor};
    let title_state = Cell::new(false);
    window.on_winit_window_event(move |win, event| {
        match event {
            WindowEvent::Moved(_) => {
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.progress_window_moved(id));
                });
            }
            WindowEvent::CursorEntered { .. } => {
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.progress_hover_changed(id, true));
                });
            }
            WindowEvent::CursorLeft { .. } => {
                title_state.set(false);
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| explorer.progress_hover_changed(id, false));
                });
            }
            WindowEvent::CursorMoved { position, .. } => {
                let scale = f64::from(win.scale_factor());
                let size = win.size();
                let in_title = position.y >= 0.0
                    && position.y <= 36.0 * scale
                    && position.x >= 14.0 * scale
                    && position.x <= f64::from(size.width) - 50.0 * scale;
                if in_title != title_state.get() {
                    title_state.set(in_title);
                    let _ = slint::invoke_from_event_loop(move || {
                        current(|explorer| explorer.progress_title_hovered(id, in_title));
                    });
                }
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

fn middle_elide(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars || max_chars < 5 {
        return text.to_string();
    }
    let ext_len = text
        .rsplit('/')
        .next()
        .and_then(|file| file.rfind('.').filter(|dot| *dot > 0).map(|dot| file[dot..].chars().count()))
        .unwrap_or(0)
        .min(12);
    let tail_len = (max_chars / 2).max(ext_len + 5).min(max_chars - 3);
    let head_len = max_chars - 1 - tail_len;
    let mut out = String::with_capacity(text.len());
    for c in &chars[..head_len] {
        out.push(*c);
    }
    out.push('\u{2026}');
    for c in &chars[chars.len() - tail_len..] {
        out.push(*c);
    }
    out
}

fn format_speed(bytes_per_sec: f64, spanish: bool) -> String {
    let unit = folder::size(bytes_per_sec.max(0.0) as u64, spanish);
    format!("{unit}/s")
}

fn format_eta(seconds: f64, spanish: bool) -> String {
    let secs = seconds.max(1.0);
    if secs < 60.0 {
        let rounded = (((secs / 5.0).ceil() as u64) * 5).clamp(5, 55);
        return if spanish {
            format!("Alrededor de {rounded} segundos")
        } else {
            format!("About {rounded} seconds")
        };
    }
    if secs < 3600.0 {
        let mins = (secs / 60.0).round().max(1.0) as u64;
        return match (mins, spanish) {
            (1, true) => "Alrededor de 1 minuto".to_string(),
            (1, false) => "About 1 minute".to_string(),
            (_, true) => format!("Alrededor de {mins} minutos"),
            (_, false) => format!("About {mins} minutes"),
        };
    }
    let total_mins = (secs / 60.0).round() as u64;
    let hours = total_mins / 60;
    let mins = ((total_mins % 60 + 2) / 5) * 5;
    let (hours, mins) = if mins >= 60 { (hours + 1, 0) } else { (hours, mins) };
    match (hours, mins, spanish) {
        (1, 0, true) => "Alrededor de 1 hora".to_string(),
        (1, 0, false) => "About 1 hour".to_string(),
        (h, 0, true) => format!("Alrededor de {h} horas"),
        (h, 0, false) => format!("About {h} hours"),
        (1, m, true) => format!("Alrededor de 1 hora y {m} minutos"),
        (1, m, false) => format!("About 1 hour {m} minutes"),
        (h, m, true) => format!("Alrededor de {h} horas y {m} minutos"),
        (h, m, false) => format!("About {h} hours {m} minutes"),
    }
}

fn sync_child_look(main: &AppWindow, target_look: &Look<'_>, target_say: &Say<'_>) {
    let src_look = main.global::<Look>();
    let src_say = main.global::<Say>();
    target_look.set_dark(src_look.get_dark());
    target_look.set_window(src_look.get_window());
    target_look.set_pane(src_look.get_pane());
    target_look.set_ink(src_look.get_ink());
    target_look.set_muted(src_look.get_muted());
    target_look.set_line(src_look.get_line());
    target_look.set_hover(src_look.get_hover());
    target_look.set_selected(src_look.get_selected());
    target_look.set_nav(src_look.get_nav());
    target_look.set_accent(src_look.get_accent());
    target_look.set_menu(src_look.get_menu());
    target_look.set_bar(src_look.get_bar());
    target_look.set_motion(src_look.get_motion());
    target_look.set_scale(src_look.get_scale());
    target_say.set_spanish(src_say.get_spanish());
}

fn window_hwnd(window: &slint::Window) -> isize {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use slint::winit_030::WinitWindowAccessor;
    let owner = Cell::new(0);
    window.with_winit_window(|native| {
        if let Ok(RawWindowHandle::Win32(handle)) = native.window_handle().map(|handle| handle.as_raw()) {
            owner.set(handle.hwnd.get());
        }
    });
    owner.get()
}

trait Frame {
    fn set_title_text(&self, text: &str);
    fn set_dark_title(&self, dark: Option<bool>);
}

impl Frame for slint::Window {
    fn set_title_text(&self, text: &str) {
        use slint::winit_030::WinitWindowAccessor;
        self.with_winit_window(|window| window.set_title(&format!("{text} - Lynko")));
    }

    fn set_dark_title(&self, dark: Option<bool>) {
        use slint::winit_030::{winit::window::Theme, WinitWindowAccessor};
        self.with_winit_window(|window| {
            window.set_theme(dark.map(|dark| if dark { Theme::Dark } else { Theme::Light }));
        });
    }
}

fn known(spanish: bool) -> Vec<Known> {
    [
        ("Desktop", "Escritorio", dirs::desktop_dir(), "desktop"),
        ("Downloads", "Descargas", dirs::download_dir(), "downloads"),
        ("Documents", "Documentos", dirs::document_dir(), "documents"),
        ("Pictures", "Imágenes", dirs::picture_dir(), "pictures"),
        ("Music", "Música", dirs::audio_dir(), "music"),
        ("Videos", "Videos", dirs::video_dir(), "videos"),
    ]
    .into_iter()
    .filter_map(|(english, translated, path, icon)| {
        Some(Known {
            name: if spanish { translated } else { english }.to_string(),
            path: path.filter(|path| path.is_dir())?.to_string_lossy().into_owned(),
            icon,
        })
    })
    .collect()
}

pub fn run() -> Result<(), slint::PlatformError> {
    system::prepare_thread();
    system::prepare_window();
    let window = AppWindow::new()?;
    let spanish = system::spanish();
    window.global::<Say>().set_spanish(spanish);
    let start = std::env::args()
        .nth(1)
        .filter(|path| path == GAMES || std::path::Path::new(path).is_dir())
        .unwrap_or_else(|| HOME.to_string());
    let items = Rc::new(Items {
        entries: RefCell::default(),
        order: RefCell::default(),
        marked: RefCell::default(),
        notify: ModelNotify::default(),
    });
    let strip = Rc::new(VecModel::<TabInfo>::default());
    window.set_tabs(strip.clone().into());
    let explorer = Rc::new(Explorer {
        window: window.as_weak(),
        items: items.clone(),
        settings: RefCell::new(Settings::load()),
        themes: RefCell::new(Themes::load(settings::home().map(|folder| folder.join("themes")), spanish)),
        pictures: RefCell::new(Pictures::start(|key, picture| {
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.picture_ready(key, picture));
            });
        })),
        names: RefCell::new(Names::start(|found| {
            let _ = slint::invoke_from_event_loop(move || {
                current(|explorer| explorer.named(found));
            });
        })),
        links: RefCell::default(),
        waiting_links: RefCell::default(),
        folder_sizes: RefCell::default(),
        games: RefCell::new(GameCache::load().games),
        games_watcher: RefCell::default(),
        games_size_stop: RefCell::new(Arc::new(AtomicBool::new(false))),
        games_turn: Cell::new(0),
        game_launcher: RefCell::default(),
        game_icons: RefCell::default(),
        game_icons_pending: RefCell::default(),
        save_store: RefCell::new(GameSaveStore::load()),
        game_saves: RefCell::default(),
        game_saves_turn: Cell::new(0),
        game_saves_page: RefCell::default(),
        quick_look_win: RefCell::default(),
        details_preview: RefCell::default(),
        batch_rename_win: RefCell::default(),
        space_opened: Cell::new(false),
        size_stop: RefCell::new(Arc::new(AtomicBool::new(false))),
        measuring: Cell::new(false),
        working: Cell::new(0),
        known: known(spanish),
        drives: RefCell::new(system::drives()),
        tabs: RefCell::new(vec![Tab::new(1, &start)]),
        tab: Cell::new(0),
        strip: strip.clone(),
        last_id: Cell::new(1),
        closed: RefCell::default(),
        anchor: Cell::new(0),
        base: RefCell::default(),
        letters: RefCell::default(),
        turn: Cell::new(0),
        arrived: Cell::new(0),
        wanted: RefCell::default(),
        undos: RefCell::default(),
        cut: RefCell::default(),
        clipboard: Cell::new(system::clipboard_turn()),
        naming: RefCell::default(),
        typed_name: RefCell::default(),
        keep_filter: RefCell::default(),
        focused_at: Cell::new(Instant::now()),
        lost: Cell::new(0),
        shown: RefCell::default(),
        groups: RefCell::default(),
        motion: RefCell::default(),
        plan: Cell::new(0),
        dragging: RefCell::default(),
        accepting: Cell::new(false),
        name_next: RefCell::default(),
        notice: RefCell::default(),
        watch: RefCell::default(),
        stale: Cell::new(false),
        refresh_on_focus: Cell::new(false),
        open_with_turn: Cell::new(0),
        open_with_ids: RefCell::default(),
        compress_next_id: Cell::new(0),
        compress_jobs: RefCell::default(),
        compress_options: RefCell::default(),
        archive_cache: RefCell::default(),
        extract_dialog: RefCell::default(),
        shell_session: RefCell::default(),
        menu_sessions: RefCell::default(),
        shell_raw_items: RefCell::default(),
        shell_live_items: RefCell::default(),
        shell_sub_cache: RefCell::default(),
        shell_live_subs: RefCell::default(),
        shell_cached_subs: RefCell::default(),
        shell_icon_cache: RefCell::default(),
        menu_cache: RefCell::default(),
        location_dependent: RefCell::default(),
        expected_counts: RefCell::default(),
        menu_cache_gen: Cell::new(0),
        menu_reg_watch: system::MenuRegistryWatch::start(|| {
            let _ = slint::invoke_from_event_loop(|| {
                current(|explorer| explorer.invalidate_menu_cache());
            });
        }),
        shell_active_key: RefCell::default(),
        shell_active_location: RefCell::default(),
        shell_from_cache: Cell::new(false),
        shell_session_ready: Cell::new(false),
        shell_showing_placeholders: Cell::new(false),
        shell_more_loading: Cell::new(false),
        shell_displayed_main: RefCell::default(),
        pending_shell_action: RefCell::default(),
        pending_invoke_session: Cell::new(0),
        preload_gen: Cell::new(0),
        preload_timer: slint::Timer::default(),
        preload_expire: slint::Timer::default(),
        open_wait_timer: slint::Timer::default(),
        preloaded: RefCell::default(),
        pending_open: RefCell::default(),
        permit: RefCell::default(),
        starting: RefCell::default(),
        savings: RefCell::default(),
        other_sort: Cell::new((1, true)),
        total: Cell::new(0),
        newest: Cell::new(0),
        stamp: Cell::default(),
        asking: Cell::new(false),
        focused: Cell::new(true),
        pulse: slint::Timer::default(),
        dark: Cell::new(false),
        unsaved: Cell::new(false),
        spanish,
    });
    EXPLORER.with(|slot| *slot.borrow_mut() = Some(explorer.clone()));
    window.set_items(Rc::new(Rows(items)).into());
    connect(&window);
    window.set_shortcuts(model(explorer.shortcuts()));
    explorer.show_system();
    explorer.show_undo();
    explorer.show_clipboard();
    explorer.show_look();
    explorer.load(0.0, 0.0, true);
    explorer.refresh_games();
    window.window().on_close_requested(|| {
        current(|explorer| {
            explorer.close_quick_look();
            explorer.close_batch_rename();
            explorer.close_compress_options();
            explorer.clear_details_preview();
        });
        slint::CloseRequestResponse::HideWindow
    });
    window.show()?;
    watch(&window);
    let result = slint::run_event_loop();
    explorer.stop_games_work();
    explorer.close_batch_rename();
    explorer.clear_details_preview();
    explorer.close_quick_look();
    explorer.close_extract_dialog();
    explorer.close_all_compress_jobs();
    explorer.close_compress_options();
    explorer.cancel_preload();
    explorer.menu_closed();
    explorer.save();
    EXPLORER.with(|slot| slot.borrow_mut().take());
    result
}

fn watch(window: &AppWindow) {
    use slint::winit_030::winit::event::{ElementState, MouseButton, WindowEvent};
    use slint::winit_030::{EventResult, WinitWindowAccessor};
    window.window().on_winit_window_event(|window, event| {
        match event {
            WindowEvent::Focused(on) => {
                let on = *on;
                if on {
                    current(|explorer| explorer.focused_at.set(Instant::now()));
                }
                let _ = slint::invoke_from_event_loop(move || {
                    current(|explorer| {
                        explorer.focused.set(on);
                        guard::focus(on);
                        if on {
                            explorer.awake();
                        }
                    });
                });
            }
            WindowEvent::ScaleFactorChanged { .. } => {
                let _ = slint::invoke_from_event_loop(|| {
                    current(|explorer| explorer.show_look());
                });
            }
            WindowEvent::Resized(_) => {
                let large = window.with_winit_window(|window| window.is_maximized());
                current(|explorer| {
                    if let Some(window) = explorer.window.upgrade() {
                        window.set_large(large.unwrap_or(false));
                    }
                    explorer.sync_details_host();
                });
            }
            WindowEvent::MouseInput {
                state: ElementState::Pressed,
                button: button @ (MouseButton::Back | MouseButton::Forward),
                ..
            } => {
                let by = if *button == MouseButton::Back { -1 } else { 1 };
                current(|explorer| explorer.travel(by));
            }
            _ => {}
        }
        EventResult::Propagate
    });
}

fn connect(window: &AppWindow) {
    #[track_caller]
    fn with(action: impl FnOnce(&Rc<Explorer>)) {
        current(action);
    }
    window.on_pick_tab(|id| {
        with(|e| {
            if let Some(tab) = e.position_of(id) {
                e.pick_tab(tab);
            }
        })
    });
    window.on_close_tab(|id| {
        with(|e| {
            if let Some(tab) = e.position_of(id) {
                e.close_tab(tab);
            }
        })
    });
    window.on_close_current_tab(|| with(|e| e.close_tab(e.tab.get())));
    window.on_next_tab(|by| with(|e| e.next_tab(by)));
    window.on_number_tab(|i| {
        with(|e| {
            let last = e.tabs.borrow().len() - 1;
            e.pick_tab(if i == 9 { last } else { (i - 1).max(0) as usize });
        })
    });
    window.on_reopen_tab(|| with(|e| e.reopen_tab()));
    window.on_new_tab(|| with(|e| e.new_tab(HOME)));
    window.on_minimize(|| with(|e| e.native(|window| window.set_minimized(true))));
    window.on_enlarge(|| with(|e| e.native(|window| window.set_maximized(!window.is_maximized()))));
    window.on_go_to(|text| with(|e| e.go_to(&text)));
    window.on_pick(|i, control, shift| with(|e| e.pick(i as usize, control, shift)));
    window.on_extend(|i| with(|e| e.extend(i as usize)));
    window.on_mark_all(|| with(|e| e.mark_all()));
    window.on_lasso_start(|adding| {
        with(|e| {
            let kept = if adding { e.items.marked.borrow().clone() } else { BTreeSet::new() };
            *e.base.borrow_mut() = kept;
        })
    });
    window.on_lasso(|x1, y1, x2, y2| with(|e| e.lasso(x1, y1, x2, y2)));
    window.on_typed(|text| with(|e| e.typed(&text)));
    window.on_visit(|i| with(|e| e.visit(i as usize)));
    window.on_visit_quick(|i| with(|e| e.visit(i as usize + 1)));
    window.on_visit_drive(|i| {
        with(|e| {
            let path = e.drives.borrow().get(i as usize).map(|drive| drive.path.clone());
            if let Some(path) = path {
                e.go(&path, 0.0, STEP);
            }
        })
    });
    window.on_new_folder(|| with(|e| e.new_folder()));
    window.on_cut(|| with(|e| e.grab(true)));
    window.on_copy(|| with(|e| e.grab(false)));
    window.on_paste(|| with(|e| e.paste()));
    window.on_delete(|forever| with(|e| e.delete(forever)));
    window.on_rename(|| with(|e| e.rename()));
    window.on_renamed(|text| with(|e| e.renamed(&text)));
    window.on_undo(|| with(|e| e.undo()));
    window.on_pin(|| with(|e| e.pin()));
    window.on_unpin(|i| with(|e| e.unpin(i as usize)));
    window.on_properties(|| {
        with(|e| {
            let paths: Vec<String> = e
                .marked_list()
                .into_iter()
                .filter_map(|path| {
                    if let Some(id) = path.strip_prefix(":game:") {
                        e.games.borrow().iter().find(|g| g.id == id && g.available).map(|g| g.install_path.clone())
                    } else if let Some(p) = path.strip_prefix(":save-dir:") {
                        Some(p.to_string())
                    } else if let Some(p) = path.strip_prefix(":save-bkp:") {
                        Some(p.to_string())
                    } else if !virtual_place(&path) {
                        Some(path)
                    } else {
                        None
                    }
                })
                .collect();
            let paths = if paths.is_empty() {
                let here = e.location();
                if virtual_place(&here) { Vec::new() } else { vec![here] }
            } else {
                paths
            };
            if !paths.is_empty() {
                e.refresh_on_focus.set(true);
                system::properties(&paths, e.owner());
            }
        })
    });
    window.global::<Nav>().on_move(|forward| {
        slint::Timer::single_shot(Duration::ZERO, move || {
            with(|e| {
                let Some(window) = e.window.upgrade() else { return };
                let key = if forward { Pressed::Tab } else { Pressed::Backtab };
                window.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
                window.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
            })
        });
    });
    window.on_crumb(|i| {
        with(|e| {
            if let Some(path) = e.trail().get(i as usize) {
                e.go(path, -STEP, 0.0);
            }
        })
    });
    window.on_back(|| with(|e| e.travel(-1)));
    window.on_forward(|| with(|e| e.travel(1)));
    window.on_up(|| with(|e| e.up()));
    window.on_refresh(|| with(|e| e.refresh()));
    window.on_open(|i| with(|e| e.open(i)));
    window.on_open_in_tab(|i| {
        with(|e| {
            if let Some(entry) = e.items.entry(i as usize).filter(|entry| entry.folder) {
                if let Some(id) = entry.path.strip_prefix(":game:") {
                    let target = e
                        .games
                        .borrow()
                        .iter()
                        .find(|g| g.id == id && g.available)
                        .map(|g| g.install_path.clone());
                    if let Some(path) = target {
                        e.new_tab(&path);
                    }
                } else if let Some(path) = entry.path.strip_prefix(":save-dir:").or_else(|| entry.path.strip_prefix(":save-bkp:")) {
                    e.new_tab(path);
                } else {
                    e.new_tab(&entry.path);
                }
            }
        })
    });
    window.on_choose(|i| with(|e| e.choose(i)));
    window.on_typing_name(|text| with(|e| e.typing_name(&text)));
    window.on_click_name(|| {
        with(|e| {
            if e.focused_at.get().elapsed() > Duration::from_millis(system::double_click() as u64 + 350) {
                e.rename();
            }
        })
    });
    window.on_search_all(|all| with(|e| e.search_all(all)));
    window.on_filtered(|_| {
        with(|e| {
            e.filtered();
        })
    });
    window.on_tall_of(|look| with_groups(&look, 0.0, |groups, shape| layout::tall(groups, shape)));
    window.on_line_at(|look, y| with_groups(&look, 0, |groups, shape| layout::line_at(groups, shape, y) as i32));
    window.on_line(|look, at| {
        let explorer = EXPLORER.with(|explorer| explorer.borrow().clone());
        let Some(explorer) = explorer else { return Line::default() };
        let at = at.max(0) as usize;
        let line = layout::line(&explorer.groups.borrow(), shape(&look), at);
        let fade = explorer.motion.borrow().titles.contains(&at);
        Line {
            top: line.top,
            height: line.height,
            title: line.title.into(),
            start: line.start as i32,
            count: line.count as i32,
            fade,
        }
    });
    window.on_shift_of(|_, i| {
        let explorer = EXPLORER.with(|explorer| explorer.borrow().clone());
        explorer
            .and_then(|explorer| explorer.motion.borrow().items.get(&(i.max(0) as usize)).copied())
            .map_or_else(Shift::default, |shift| Shift {
                x: shift.x,
                y: shift.y,
                fade: shift.fade,
            })
    });
    window.on_find(|look, column, y| {
        with_groups(&look, -1, |groups, shape| {
            layout::hit(groups, shape, column.max(0) as usize, y).map_or(-1, |row| row as i32)
        })
    });
    window.on_top_of(|look, i| with_groups(&look, 0.0, |groups, shape| layout::top_of(groups, shape, i.max(0) as usize)));
    window.on_lead(|look, i| with_groups(&look, 0.0, |groups, shape| layout::lead(groups, shape, i.max(0) as usize)));
    window.on_beside(|look, i, by| {
        with_groups(&look, 0, |groups, shape| layout::beside(groups, shape, i.max(0) as usize, by) as i32)
    });
    window.on_start_drag(|| with(|e| e.start_drag()));
    window.on_drag_inside(|x, y, control, shift| {
        with(|e| {
            let allowed = drags::COPY | drags::MOVE;
            e.drag_inside(x, y, &system::Held { control, shift, allowed });
        })
    });
    window.on_drop_inside(|x, y, control, shift| {
        with(|e| {
            let allowed = drags::COPY | drags::MOVE;
            e.drop_inside(x, y, &system::Held { control, shift, allowed });
        })
    });
    window.on_ask_permit(|| with(|e| e.ask_permit()));
    window.on_open_block(|i| with(|e| e.open_block(i as usize)));
    window.on_review(|i| with(|e| e.review(i as usize)));
    window.on_restore(|| with(|e| e.restore()));
    window.on_locate(|| {
        with(|e| {
            if let Some(entry) = e.selected() {
                e.locate(&entry.path);
            }
        })
    });
    window.on_open_target(|| with(|e| e.open_target()));
    window.on_prepare_open_with(|| with(|e| e.prepare_open_with()));
    window.on_open_with(|i| with(|e| if let Ok(index) = usize::try_from(i) { e.open_with(index); }));
    window.on_choose_app(|| with(|e| e.choose_app()));
    window.on_extract_quick(|kind| with(|e| e.extract_quick(kind)));
    window.on_extract_to_picker(|| with(|e| e.extract_to_picker()));
    window.on_compress_quick(|i| with(|e| e.compress_quick(i)));
    window.on_open_compress_options(|| with(|e| e.open_compress_options()));
    window.on_request_context_menu(|x, y, by_key| with(|e| e.request_context_menu(x, y, by_key)));
    window.on_menu_closed(|| with(|e| e.menu_closed()));
    window.on_expand_shell(|i| with(|e| if let Ok(index) = u32::try_from(i) { e.expand_shell(index); }));
    window.on_invoke_shell(|id| with(|e| if let Ok(cmd) = u32::try_from(id) { e.invoke_shell(cmd); }));
    window.on_toggle_pin(|pin_id| with(|e| e.toggle_pin(&pin_id)));
    window.on_more_options(|x, y| with(|e| e.more_options(x, y)));
    window.on_set_game_launcher(|idx| with(|e| e.set_game_launcher(idx)));
    window.on_set_games_grouped(|on| with(|e| e.set_games_grouped(on)));
    window.on_game_action(|id, action| with(|e| e.game_action(&id, &action)));
    window.on_fact_action(|action| with(|e| e.fact_action(&action)));
    window.on_save_item_action(|action, path| with(|e| e.save_item_action(&action, &path)));
    window.on_saves_add_folder(|| with(|e| e.saves_add_folder()));
    window.on_saves_backup(|| with(|e| e.saves_backup()));
    window.on_saves_prepare_mod(|| with(|e| e.saves_prepare_mod()));
    window.on_saves_toggle_mod_whole(|whole| with(|e| e.saves_toggle_mod_whole(whole)));
    window.on_saves_start_mod(|| with(|e| e.saves_start_mod()));
    window.on_saves_cancel_mod(|| with(|e| e.saves_cancel_mod()));
    window.on_saves_confirm_restore(|| with(|e| e.saves_confirm_restore()));
    window.on_saves_cancel_restore(|| with(|e| e.saves_cancel_restore()));
    window.on_mod_backup_selected(|| with(|e| e.mod_backup_selected()));
    window.on_quick_look(|| with(|e| e.quick_look()));
    window.on_set_view(|i| {
        with(|e| {
            let mode = e.mode();
            if mode == 0 {
                e.pictures.borrow_mut().forget_waiting();
                e.change(|settings| settings.view = i);
            } else if mode == 5 {
                e.change(|settings| settings.games_view = i);
            } else {
                return;
            }
            if let Some(window) = e.window.upgrade() {
                window.invoke_enter(0.0, STEP);
            }
        })
    });
    window.on_set_folder_sizes(|on| with(|e| e.set_folder_sizes(on)));
    window.on_set_hidden_files(|on| with(|e| e.set_hidden_files(on)));
    window.on_set_file_extensions(|on| with(|e| e.set_file_extensions(on)));
    window.on_set_sort(|i| {
        with(|e| {
            let mode = e.mode();
            let newest_first = (i != e.sorting().0).then_some(if mode == 5 {
                i == 2 || i == 3
            } else {
                i == 1 || i == 3
            });
            e.sort_by(Some(i), newest_first);
        })
    });
    window.on_set_descending(|on| {
        with(|e| e.sort_by(None, Some(on)))
    });
    window.on_toggle_details(|| with(|e| e.change(|settings| settings.details = !settings.details)));
    window.on_set_appearance(|i| {
        with(|e| {
            let name = ["light", "dark", "system"][i.clamp(0, 2) as usize];
            e.change(|settings| settings.appearance = name.to_string());
        })
    });
    window.on_set_tone(|i| {
        with(|e| {
            if let Some((id, ..)) = theme::PRESETS.get(i as usize) {
                e.change(|settings| settings.color = id.to_string());
            }
        })
    });
    window.on_set_hue(|hue| with(|e| e.change(|settings| settings.color = format!("hue:{hue:.0}"))));
    window.on_set_theme(|i| with(|e| e.set_theme(i as usize)));
    window.on_set_program_icons(|on| with(|e| e.change(|settings| settings.program_icons = on)));
    window.on_set_folder_tone(|i| {
        with(|e| {
            let marked = e.items.marked_entries();
            let folders = marked.into_iter().filter(|entry| entry.folder);
            e.change(|settings| {
                for folder in folders {
                    match usize::try_from(i).ok().and_then(|i| theme::PRESETS.get(i)) {
                        Some((id, ..)) => settings.folder_colors.insert(folder.path, id.to_string()),
                        None => settings.folder_colors.remove(&folder.path),
                    };
                }
            });
        })
    });
    window.on_copy_path(|| {
        with(|e| {
            let marked = e.items.marked_entries();
            let paths: Vec<String> = marked
                .into_iter()
                .filter_map(|entry| {
                    if let Some(id) = entry.path.strip_prefix(":game:") {
                        e.games.borrow().iter().find(|g| g.id == id).map(|g| g.install_path.clone())
                    } else if let Some(p) = entry.path.strip_prefix(":save-dir:").or_else(|| entry.path.strip_prefix(":save-bkp:")) {
                        Some(p.to_string())
                    } else if !virtual_place(&entry.path) {
                        Some(entry.path)
                    } else {
                        None
                    }
                })
                .collect();
            let path = if paths.is_empty() { e.location() } else { paths.join("\r\n") };
            if virtual_place(&path) {
                return;
            }
            if let Ok(mut clipboard) = arboard::Clipboard::new() {
                let _ = clipboard.set_text(path);
            }
        })
    });
    window.on_terminal(|| {
        with(|e| {
            let folder = e
                .selected()
                .map(|entry| {
                    if entry.folder {
                        entry.path
                    } else {
                        folder::outer(&entry.path).unwrap_or_else(|| e.location())
                    }
                })
                .unwrap_or_else(|| e.location());
            if !virtual_place(&folder) {
                system::open_terminal(&folder);
            }
        })
    });
    window.on_system_changed(|| with(|e| e.show_look()));
    window.on_details_preview_sync(|x, y, w, h, top| {
        with(|e| e.details_preview_bounds(x, y, w, h, top))
    });
    window.on_details_overlay_changed(|| with(|e| e.details_overlay_changed()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, folder: bool) -> Entry {
        Entry {
            state: State::Here,
            name: name.to_string(),
            path: format!("C:\\{name}"),
            folder,
            hidden: false,
            online: false,
            size: 10,
            modified: 1,
        }
    }

    #[test]
    fn open_with_checks_file_types_and_selection() {
        assert_eq!(open_with_extension(&[file("notes.txt", false)]), Some("txt".to_string()));
        assert_eq!(
            open_with_extension(&[file("a.png", false), file("b.PNG", false)]),
            Some("png".to_string())
        );
        assert_eq!(open_with_extension(&[file("a.txt", false), file("b.png", false)]), None);
        assert_eq!(open_with_extension(&[file("Docs", true)]), None);
        assert_eq!(open_with_extension(&[file("app.exe", false)]), None);
        assert_eq!(open_with_extension(&[file("link.lnk", false)]), None);
        assert_eq!(open_with_extension(&[]), None);
    }

    #[test]
    fn partitions_modern_classic_and_pinned_items_in_order() {
        let item = |id: u32, text: &str, modern: bool, pin_id: &str| system::ShellItem {
            id,
            index: 0,
            text: text.to_string(),
            icon: None,
            builtin_shape: String::new(),
            enabled: true,
            submenu: false,
            separator: false,
            modern,
            pin_id: pin_id.to_string(),
        };
        let items = vec![
            item(1, "ModernA", true, "pkg:a_1:cmd1"),
            item(2, "ModernB", true, "pkg:b_1:cmd2"),
            item(3, "ClassicA", false, "shellex:{00000000-0000-0000-0000-000000000001}:a"),
            item(4, "ClassicB", false, "verb:b"),
        ];
        let (main, more) = partition_shell_items(&items, &BTreeMap::new());
        assert_eq!(main, vec![0, 1]);
        assert_eq!(more, vec![2, 3]);

        let mut pins = BTreeMap::new();
        pins.insert("shellex:{00000000-0000-0000-0000-000000000001}:a".to_string(), true);
        pins.insert("pkg:b_1:cmd2".to_string(), false);
        pins.insert("verb:missing".to_string(), true);
        let (main2, more2) = partition_shell_items(&items, &pins);
        assert_eq!(main2, vec![0, 2]);
        assert_eq!(more2, vec![1, 3]);
    }

    #[test]
    fn menu_icon_contrast_rules_handle_untouched_tinted_and_outlined() {
        let solid = |r: u8, g: u8, b: u8| Picture {
            width: 8,
            height: 8,
            rgba: [r, g, b, 255].repeat(64),
        };
        let framed = |edge: [u8; 3], inner: [u8; 3]| {
            let mut rgba = vec![0u8; 8 * 8 * 4];
            for y in 0..8 {
                for x in 0..8 {
                    let c = if (2..6).contains(&x) && (2..6).contains(&y) { inner } else { edge };
                    let o = (y * 8 + x) * 4;
                    rgba[o] = c[0];
                    rgba[o + 1] = c[1];
                    rgba[o + 2] = c[2];
                    rgba[o + 3] = 255;
                }
            }
            Picture { width: 8, height: 8, rgba }
        };
        let white_bg = Color::from_rgb_u8(255, 255, 255);
        let dark_bg = Color::from_rgb_u8(46, 56, 52);
        let dark_ink = Color::from_rgb_u8(34, 54, 47);
        let border = Color::from_rgb_u8(120, 140, 132);

        assert_eq!(analyze_menu_icon(&solid(250, 250, 250), white_bg, false), IconTreatment::Tinted);
        assert_eq!(analyze_menu_icon(&solid(250, 250, 250), dark_bg, true), IconTreatment::Untouched);
        assert_eq!(analyze_menu_icon(&solid(10, 10, 10), white_bg, false), IconTreatment::Untouched);
        assert_eq!(analyze_menu_icon(&solid(10, 10, 10), dark_bg, true), IconTreatment::Tinted);
        assert_eq!(analyze_menu_icon(&solid(240, 80, 50), white_bg, false), IconTreatment::Untouched);
        assert_eq!(analyze_menu_icon(&solid(30, 120, 220), dark_bg, true), IconTreatment::Untouched);

        let light_badge = framed([250, 250, 250], [20, 20, 20]);
        assert_eq!(analyze_menu_icon(&light_badge, white_bg, false), IconTreatment::Outlined);
        assert_eq!(analyze_menu_icon(&light_badge, dark_bg, true), IconTreatment::Untouched);

        let dark_badge = framed([24, 24, 24], [240, 240, 240]);
        assert_eq!(analyze_menu_icon(&dark_badge, white_bg, false), IconTreatment::Untouched);
        assert_eq!(analyze_menu_icon(&dark_badge, dark_bg, true), IconTreatment::Outlined);

        let (tinted, _) = process_menu_icon(&solid(255, 255, 255), white_bg, dark_ink, border, false);
        assert_eq!(tinted.width, 8);
        assert_eq!(&tinted.rgba[0..4], &[34, 54, 47, 255]);

        let (outlined, _) = process_menu_icon(&light_badge, white_bg, dark_ink, border, false);
        assert_eq!(outlined.width, 10);
        assert_eq!(outlined.height, 10);
        assert!(outlined.rgba[4 + 3] > 0);
        let center_o = (4 * 10 + 4) * 4;
        assert_eq!(&outlined.rgba[center_o..center_o + 4], &[20, 20, 20, 255]);
    }

    #[test]
    fn menu_cache_kind_safe_updates_and_slow_handler_merge() {
        let mk = |id: u32, text: &str, modern: bool, pin_id: &str| system::ShellItem {
            id,
            index: 0,
            text: text.to_string(),
            icon: None,
            builtin_shape: String::new(),
            enabled: true,
            submenu: false,
            separator: false,
            modern,
            pin_id: pin_id.to_string(),
        };
        let is_dir = |p: &str| p.ends_with("\\folder") || p == "C:\\";
        let perceived = |ext: &str| match ext {
            "txt" => "text".to_string(),
            "png" => "image".to_string(),
            _ => String::new(),
        };
        assert_eq!(classify_menu_kind(&[], is_dir, perceived), MenuItemKind::Background);
        assert_eq!(classify_menu_kind(&["C:\\".to_string()], is_dir, perceived), MenuItemKind::Drive);
        assert_eq!(
            classify_menu_kind(&["C:\\work\\folder".to_string()], is_dir, perceived),
            MenuItemKind::Folder
        );
        assert_eq!(
            classify_menu_kind(&["C:\\a.txt".to_string()], is_dir, perceived),
            MenuItemKind::File {
                ext: "txt".to_string(),
                perceived: "text".to_string()
            }
        );
        assert_eq!(
            classify_menu_kind(&["C:\\a.txt".to_string(), "C:\\b.TXT".to_string()], is_dir, perceived),
            MenuItemKind::Multi {
                all_folders: false,
                same_ext: Some(("txt".to_string(), "text".to_string()))
            }
        );
        assert_eq!(
            classify_menu_kind(&["C:\\a.txt".to_string(), "C:\\b.png".to_string()], is_dir, perceived),
            MenuItemKind::Multi {
                all_folders: false,
                same_ext: None
            }
        );

        let a = mk(1, "A", true, "pkg:a:1");
        let b = mk(2, "B", true, "pkg:b:2");
        let c = mk(3, "C", true, "pkg:c:3");
        let old = vec![a.clone(), b.clone()];
        let grown = vec![a.clone(), b.clone(), c.clone()];
        let shifted = vec![c.clone(), a.clone(), b.clone()];

        assert!(can_update_menu_in_place(&old, &grown, -2, false));
        assert!(can_update_menu_in_place(&old, &grown, -1, true));
        assert!(!can_update_menu_in_place(&old, &grown, -1, false));
        assert!(can_update_menu_in_place(&old, &grown, 1, true));
        assert!(!can_update_menu_in_place(&old, &shifted, 0, true));
        assert!(!can_update_menu_in_place(&old, &grown, 10000, true));
        assert!(can_update_menu_in_place(&old, &old, 10000, true));

        let prev = vec![a.clone(), b.clone(), mk(4, "Classic", false, "verb:x")];
        let fresh = vec![a.clone(), mk(4, "Classic", false, "verb:x")];
        let merged = merge_timed_out_items(&prev, fresh, &["pkg:b:2".to_string()]);
        assert_eq!(merged.len(), 3);
        assert!(merged.iter().any(|i| i.pin_id == "pkg:b:2"));

        let mut live = merged;
        let updated = merge_late_items(&mut live, vec![mk(99, "B updated", true, "pkg:b:2")]);
        assert!(updated);
        assert_eq!(live.len(), 3);
        assert_eq!(live.iter().find(|i| i.pin_id == "pkg:b:2").map(|i| i.id), Some(99));
    }

    #[test]
    fn stress_test_menu_sessions_always_keep_more_options_and_match_current_item() {
        let mut router = MenuSessionRouter::default();
        let mut cache: HashMap<MenuItemKind, Vec<system::ShellItem>> = HashMap::new();
        let mut in_flight: Vec<(u64, MenuItemKind, Vec<system::ShellItem>, bool)> = Vec::new();
        let mut stale_dropped = 0usize;
        let mut verified_applied = 0usize;
        let mut cache_hits = 0usize;
        let mut preload_hits = 0usize;

        let targets: &[(&str, MenuItemKind)] = &[
            ("txt", MenuItemKind::File { ext: "txt".into(), perceived: "text".into() }),
            ("png", MenuItemKind::File { ext: "png".into(), perceived: "image".into() }),
            ("zip", MenuItemKind::File { ext: "zip".into(), perceived: "compressed".into() }),
            ("folder", MenuItemKind::Folder),
            ("bg", MenuItemKind::Background),
            ("multi", MenuItemKind::Multi { all_folders: false, same_ext: Some(("txt".into(), "text".into())) }),
        ];

        let items_for = |tag: &str, id_base: u32| -> Vec<system::ShellItem> {
            vec![
                system::ShellItem {
                    id: id_base,
                    index: 0,
                    text: format!("Modern-{tag}"),
                    icon: None,
                    builtin_shape: String::new(),
                    enabled: true,
                    submenu: false,
                    separator: false,
                    modern: true,
                    pin_id: format!("pkg:{tag}:main"),
                },
                system::ShellItem {
                    id: id_base + 1,
                    index: 1,
                    text: format!("Classic-{tag}"),
                    icon: None,
                    builtin_shape: String::new(),
                    enabled: true,
                    submenu: true,
                    separator: false,
                    modern: false,
                    pin_id: format!("shellex:{tag}:more"),
                },
            ]
        };

        let mut rng: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next_rand = || -> usize {
            rng ^= rng << 13;
            rng ^= rng >> 7;
            rng ^= rng << 17;
            rng as usize
        };

        for iter in 0..1000usize {
            let (tag, kind) = &targets[next_rand() % targets.len()];
            let mut preload_ready: Option<(u64, MenuItemKind, Vec<system::ShellItem>)> = None;

            if next_rand() % 3 == 0 && !matches!(kind, MenuItemKind::Background) {
                let pid = router.start_preload();
                let pre_items = items_for(tag, (iter as u32) * 10 + 1);
                if next_rand() % 2 == 0 {
                    assert_eq!(router.route(pid), SessionRoute::Preload);
                    cache.insert(kind.clone(), pre_items.clone());
                    preload_ready = Some((pid, kind.clone(), pre_items));
                } else {
                    in_flight.push((pid, kind.clone(), pre_items, false));
                }
            }

            let mut more_row_present = true;
            let mut more_loading = false;
            let mut displayed_main: Vec<system::ShellItem> = Vec::new();
            let mut displayed_more: Vec<system::ShellItem> = Vec::new();
            let active_id: u64;

            if let Some((pid, _, items)) = preload_ready {
                router.adopt_preload(pid);
                active_id = pid;
                preload_hits += 1;
                let (m, mo) = partition_shell_items(&items, &BTreeMap::new());
                displayed_main = m.into_iter().map(|i| items[i].clone()).collect();
                displayed_more = mo.into_iter().map(|i| items[i].clone()).collect();
            } else {
                router.clear_preload();
                active_id = router.start_active();
                if let Some(cached) = cache.get(kind).cloned() {
                    cache_hits += 1;
                    let (m, mo) = partition_shell_items(&cached, &BTreeMap::new());
                    displayed_main = m.into_iter().map(|i| cached[i].clone()).collect();
                    displayed_more = mo.into_iter().map(|i| cached[i].clone()).collect();
                } else {
                    more_loading = true;
                }
                let failed = next_rand() % 11 == 0;
                in_flight.push((active_id, kind.clone(), items_for(tag, (iter as u32) * 10 + 5), failed));
            }

            assert!(more_row_present);
            assert!(displayed_more.iter().all(|i| i.pin_id.contains(tag)));
            assert!(displayed_main.iter().all(|i| i.pin_id.contains(tag)));

            if next_rand() % 4 == 0 {
                let stale_pre = router.start_preload();
                assert_eq!(router.active(), active_id);
                assert_eq!(router.route(stale_pre), SessionRoute::Preload);
                in_flight.push((stale_pre, MenuItemKind::Folder, items_for("folder", 999), false));
            }

            let drain_count = in_flight.len().min(3);
            for _ in 0..drain_count {
                let pick = next_rand() % in_flight.len();
                let (sid, skind, sitems, failed) = in_flight.remove(pick);
                match router.route(sid) {
                    SessionRoute::Drop => {
                        stale_dropped += 1;
                    }
                    SessionRoute::Preload => {
                        if !failed {
                            cache.insert(skind, sitems);
                        }
                    }
                    SessionRoute::Active => {
                        assert_eq!(sid, active_id);
                        more_loading = false;
                        if !failed {
                            verified_applied += 1;
                            cache.insert(skind, sitems.clone());
                            let (m, mo) = partition_shell_items(&sitems, &BTreeMap::new());
                            displayed_main = m.into_iter().map(|i| sitems[i].clone()).collect();
                            displayed_more = mo.into_iter().map(|i| sitems[i].clone()).collect();
                        }
                    }
                }
            }

            assert!(more_row_present);
            if !more_loading {
                assert!(displayed_more.iter().all(|i| i.pin_id.contains(tag)));
                assert!(displayed_main.iter().all(|i| i.pin_id.contains(tag)));
            }

            router.clear_active();
            more_row_present = false;
            let _ = more_row_present;
            if in_flight.len() > 16 {
                in_flight.drain(0..8);
            }
        }
        assert!(stale_dropped > 100);
        assert!(verified_applied > 200);
        assert!(cache_hits > 100);
        assert!(preload_hits > 50);
    }

    #[test]
    fn location_dependent_items_are_detected_and_gated_by_location() {
        let mk = |id: u32, text: &str, pin: &str, enabled: bool| system::ShellItem {
            id,
            index: 0,
            text: text.to_string(),
            icon: None,
            builtin_shape: String::new(),
            enabled,
            submenu: false,
            separator: false,
            modern: true,
            pin_id: pin.to_string(),
        };
        let loc_a = system::MenuLocation {
            parent: "c:\\work\\repo".into(),
            volume: "c:\\".into(),
            drive_type: 3,
            sfgao: 0,
            cloud_attrs: 0,
            sync_root_id: None,
        };
        let loc_b_same_vol = system::MenuLocation {
            parent: "c:\\work\\plain".into(),
            volume: "c:\\".into(),
            drive_type: 3,
            sfgao: 0,
            cloud_attrs: 0,
            sync_root_id: None,
        };
        let loc_c_cloud = system::MenuLocation {
            parent: "c:\\cloud\\docs".into(),
            volume: "c:\\".into(),
            drive_type: 3,
            sfgao: 0,
            cloud_attrs: 0x0008_0000,
            sync_root_id: Some(42),
        };
        let loc_d_same_cloud = system::MenuLocation {
            parent: "c:\\cloud\\other".into(),
            volume: "c:\\".into(),
            drive_type: 3,
            sfgao: 0,
            cloud_attrs: 0x0008_0000,
            sync_root_id: Some(42),
        };
        let mut dep = HashMap::new();
        let prev = vec![
            mk(1, "Common", "verb:common", true),
            mk(2, "RepoAction", "pkg:vcs:open", true),
        ];
        let next_same_vol = vec![mk(1, "Common", "verb:common", true)];
        let diffs1 = record_location_differences(&loc_a, &prev, &loc_b_same_vol, &next_same_vol, &mut dep);
        assert_eq!(diffs1, vec![("pkg:vcs:open".to_string(), "presence")]);
        assert_eq!(dep.get("pkg:vcs:open"), Some(&LocationScope::ParentFolder));
        assert!(!dep.contains_key("verb:common"));
        assert!(location_matches(&loc_a, &loc_a, LocationScope::ParentFolder));
        assert!(!location_matches(&loc_a, &loc_b_same_vol, LocationScope::ParentFolder));

        let cloud_items = vec![
            mk(1, "Common", "verb:common", true),
            mk(3, "Free up space", "shellex:{1}:cloud", true),
        ];
        let diffs2 = record_location_differences(&loc_b_same_vol, &next_same_vol, &loc_c_cloud, &cloud_items, &mut dep);
        assert_eq!(diffs2, vec![("shellex:{1}:cloud".to_string(), "presence")]);
        assert_eq!(dep.get("shellex:{1}:cloud"), Some(&LocationScope::VolumeAndSyncRoot));
        assert!(location_matches(&loc_c_cloud, &loc_d_same_cloud, LocationScope::VolumeAndSyncRoot));
        assert!(!location_matches(&loc_c_cloud, &loc_b_same_vol, LocationScope::VolumeAndSyncRoot));
    }

    #[test]
    fn safe_fast_clicks_resolve_strictly_by_identity() {
        let mk = |id: u32, text: &str, pin: &str| system::ShellItem {
            id,
            index: 0,
            text: text.to_string(),
            icon: None,
            builtin_shape: String::new(),
            enabled: true,
            submenu: false,
            separator: false,
            modern: true,
            pin_id: pin.to_string(),
        };
        let live = vec![
            mk(10, "Open", "verb:edit"),
            mk(20, "Scan", "shellex:{aaaa}:scan"),
            mk(30, "Scan", "shellex:{bbbb}:scan"),
            mk(40, "NoId", ""),
        ];
        assert_eq!(resolve_live_command_by_identity(&live, "verb:edit"), FastClickMatch::Found(10));
        assert_eq!(
            resolve_live_command_by_identity(&live, "shellex:{bbbb}:scan"),
            FastClickMatch::Found(30)
        );
        assert_eq!(resolve_live_command_by_identity(&live, "verb:missing"), FastClickMatch::Missing);
        assert_eq!(resolve_live_command_by_identity(&live, ""), FastClickMatch::Missing);

        let same_text_missing_id = vec![mk(20, "Scan", "shellex:{bbbb}:scan")];
        assert_eq!(
            resolve_live_command_by_identity(&same_text_missing_id, "shellex:{aaaa}:scan"),
            FastClickMatch::Missing
        );

        let duplicate_id = vec![
            mk(20, "Scan", "shellex:{aaaa}:scan"),
            mk(21, "Scan", "shellex:{aaaa}:scan"),
        ];
        assert_eq!(
            resolve_live_command_by_identity(&duplicate_id, "shellex:{aaaa}:scan"),
            FastClickMatch::Ambiguous
        );
    }

    #[test]
    fn formats_compression_progress_labels() {
        assert_eq!(compress_heading(1, "pack.zip", false), "Compressing 1 item to pack.zip");
        assert_eq!(compress_heading(4, "pack.7z", true), "Comprimiendo 4 elementos en pack.7z");
        let long = "project/deep/nested/very_long_filename_document_2026.tar.gz";
        let cut = middle_elide(long, 30);
        assert!(cut.contains('\u{2026}'));
        assert!(cut.starts_with("project/"));
        assert!(cut.ends_with(".tar.gz"));
        assert!(cut.chars().count() <= 30);
        assert_eq!(format_eta(3.0, false), "About 5 seconds");
        assert_eq!(format_eta(17.0, false), "About 20 seconds");
        assert_eq!(format_eta(62.0, false), "About 1 minute");
        assert_eq!(format_eta(62.0, true), "Alrededor de 1 minuto");
        assert_eq!(format_eta(180.0, false), "About 3 minutes");
        assert_eq!(format_eta(3600.0, false), "About 1 hour");
        assert_eq!(format_eta(4500.0, false), "About 1 hour 15 minutes");
        assert!(format_speed(5_000_000.0, false).ends_with("/s"));
        assert_eq!(format_count(2180, false), "2,180");
        assert_eq!(format_count(2180, true), "2.180");
        assert_eq!(format_items_progress(312, 2180, false), "312 of 2,180 files");
        assert_eq!(format_items_progress(312, 2180, true), "312 de 2.180 archivos");
        assert_eq!(format_elapsed(Duration::from_secs(75), false), "Elapsed 1:15");
        assert_eq!(format_elapsed(Duration::from_secs(75), true), "Transcurrido 1:15");
        assert_eq!(saved_percent(1000, 660), 34);
        assert!(format_compression_ratio(1000, 660, false).contains("Saved 34 %"));
        assert!(format_compression_ratio(1000, 660, true).contains("Ahorro 34 %"));
        assert!(format_extracted_written(2_000_000, false).starts_with("Written:"));
        assert!(format_extracted_written(2_000_000, true).starts_with("Escrito:"));
        let long_arch = "very_long_backup_archive_name_for_project_2026.tar.gz";
        let short_heading = compress_heading(3, long_arch, false);
        assert!(short_heading.contains('\u{2026}'));
        assert!(short_heading.ends_with(".tar.gz"));
        assert_eq!(
            compress_heading_full(3, long_arch, false),
            format!("Compressing 3 items to {long_arch}")
        );
        assert!(paused_heading(&short_heading, false).starts_with("Paused - "));
        assert!(paused_heading(&short_heading, true).starts_with("En pausa - "));
        let (line, fill, peak) = build_speed_graph_paths(&[1_000_000.0, 4_000_000.0, 2_500_000.0], 300.0, 72.0);
        assert!(line.starts_with("M "));
        assert!(fill.ends_with(" Z"));
        assert!((peak - 4_000_000.0).abs() < 1.0);
    }

    #[test]
    fn clamps_and_cascades_progress_window_positions() {
        let single = vec![(0, 0, 1920, 1040)];
        assert_eq!(clamp_window_position((200, 150), (488, 276), &single), (200, 150));
        assert_eq!(clamp_window_position((2500, 300), (488, 276), &single), (1432, 300));
        assert_eq!(clamp_window_position((-900, -400), (488, 276), &single), (0, 0));
        assert_eq!(clamp_window_position((500, 900), (488, 276), &single), (500, 764));

        let dual = vec![(0, 0, 1920, 1040), (1920, 0, 3840, 1040)];
        assert_eq!(clamp_window_position((2100, 200), (488, 276), &dual), (2100, 200));
        assert_eq!(clamp_window_position((2100, 200), (488, 276), &single), (1432, 200));

        let p0 = cascaded_window_position((200, 150), (488, 276), 0, 28, &single);
        let p1 = cascaded_window_position((200, 150), (488, 276), 1, 28, &single);
        let p2 = cascaded_window_position((200, 150), (488, 276), 2, 28, &single);
        assert_eq!(p0, (200, 150));
        assert_eq!(p1, (228, 178));
        assert_eq!(p2, (256, 206));
        let p_far = cascaded_window_position((1400, 740), (488, 276), 5, 28, &single);
        assert!(p_far.0 >= 0 && p_far.0 + 488 <= 1920);
        assert!(p_far.1 >= 0 && p_far.1 + 276 <= 1040);

        #[cfg(windows)]
        {
            let real = system::monitor_work_areas();
            assert!(!real.is_empty());
            assert!(real.iter().all(|&(l, t, r, b)| r > l && b > t));
            let clamped = clamp_window_position((99_999, 99_999), (488, 276), &real);
            assert!(real.iter().any(|&(l, t, r, b)| {
                clamped.0 >= l && clamped.0 + 488 <= r && clamped.1 >= t && clamped.1 + 276 <= b
            }));
        }
    }

    #[test]
    fn sorts_filters_and_builds_game_breadcrumbs() {
        let mk = |id: &str, name: &str, launcher: &str, path: &str, size: Option<u64>, last: Option<i64>| GameEntry {
            id: id.into(),
            name: name.into(),
            launcher: launcher.into(),
            install_path: path.into(),
            size,
            icon_path: None,
            exe_path: None,
            launch_target: None,
            launch_args: Vec::new(),
            last_played: last,
            available: true,
            minecraft: false,
            mc_version: None,
            mc_loader: None,
            mods_path: None,
            worlds_path: None,
            resource_packs_path: None,
            shader_packs_path: None,
            screenshots_path: None,
        };
        let mut mc = mk("mc:1", "Sandbox", "Xbox", "C:\\Games\\Sandbox", Some(500), Some(100));
        mc.minecraft = true;
        mc.worlds_path = Some("C:\\Users\\Data\\Bedrock\\minecraftWorlds".into());
        let list = vec![
            mk("s:1", "Zeta", "Steam", "D:\\Steam\\Zeta", Some(10_000), Some(200)),
            mk("e:1", "Alpha", "Epic Games", "D:\\Epic\\Alpha", Some(50_000), None),
            mc,
        ];

        let by_last = filter_and_sort_games(&list, "", "", 0);
        assert_eq!(by_last.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), vec!["Zeta", "Sandbox", "Alpha"]);
        let by_name = filter_and_sort_games(&list, "", "", 1);
        assert_eq!(by_name.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), vec!["Alpha", "Sandbox", "Zeta"]);
        let by_size = filter_and_sort_games(&list, "", "", 2);
        assert_eq!(by_size.iter().map(|g| g.name.as_str()).collect::<Vec<_>>(), vec!["Alpha", "Zeta", "Sandbox"]);
        let only_steam = filter_and_sort_games(&list, "Steam", "", 1);
        assert_eq!(only_steam.len(), 1);
        let search_hit = filter_and_sort_games(&list, "", "sand", 1);
        assert_eq!(search_hit.len(), 1);

        let (p1, l1) = game_breadcrumb("D:\\Steam\\Zeta\\Data\\Mods", &list, false)
            .unwrap_or_else(|| panic!("expected breadcrumb"));
        assert_eq!(l1, vec!["Games", "Zeta", "Data", "Mods"]);
        assert_eq!(p1[0], GAMES);
        let (p2, l2) = game_breadcrumb(":games-saves:s:1", &list, true)
            .unwrap_or_else(|| panic!("expected saves breadcrumb"));
        assert_eq!(l2, vec!["Juegos", "Zeta", "Partidas guardadas"]);
        assert_eq!(p2, vec![GAMES, "D:\\Steam\\Zeta", ":games-saves:s:1"]);
        assert_eq!(p1[1], "D:\\Steam\\Zeta");

        let (p2, l2) = game_breadcrumb("C:\\Users\\Data\\Bedrock\\minecraftWorlds\\MyWorld", &list, true)
            .unwrap_or_else(|| panic!("expected external breadcrumb"));
        assert_eq!(l2, vec!["Juegos", "Sandbox", "Mundos", "MyWorld"]);
        assert_eq!(p2[0], GAMES);
        assert!(game_breadcrumb("C:\\Windows\\System32", &list, false).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn lists_open_with_apps_for_common_types() {
        for ext in ["txt", "png", "pdf"] {
            let apps = system::open_with_apps(ext, 24);
            assert!(!apps.is_empty(), "{ext}");
            assert!(apps.iter().all(|app| !app.name.is_empty() && !app.id.is_empty()));
        }
    }

    #[cfg(windows)]
    #[test]
    fn system_icons_match_exact_physical_pixels() {
        system::prepare_thread();
        for &(target, expected_win) in &[
            (17u32, 48u32),
            (20, 48),
            (22, 48),
            (26, 48),
            (30, 48),
            (33, 48),
            (48, 48),
            (52, 256),
            (64, 256),
            (72, 256),
            (78, 256),
            (88, 256),
            (96, 256),
            (128, 256),
            (132, 256),
            (192, 256),
        ] {
            let Some((pic, win_w, win_h)) = system::picture_detailed("C:\\lynko_size_test.zip", target, false) else {
                panic!("expected icon for {target}");
            };
            assert_eq!((pic.width, pic.height), (target, target));
            assert_eq!((win_w, win_h), (expected_win, expected_win));
        }
    }

    #[test]
    fn quick_look_sizes_to_landscape_portrait_and_monitor_bounds() {
        let mon1 = (0, 0, 1920, 1032);
        let (lw, lh) = quick_look_target_size(Some(842.0 / 595.0), true, mon1, 1.0, 1.0);
        let (pw, ph) = quick_look_target_size(Some(595.0 / 842.0), true, mon1, 1.0, 1.0);
        assert!(lw > lh, "landscape PDF should open wider than tall: {lw}x{lh}");
        assert!(ph > pw, "portrait PDF should open taller than wide: {pw}x{ph}");
        assert!(lw <= 1690 && lh <= 909);
        assert!(pw <= 1690 && ph <= 909);

        let mon2 = (1920, -531, 3360, 2029);
        let (m2w, m2h) = quick_look_target_size(Some(842.0 / 595.0), true, mon2, 1.25, 1.0);
        assert!(m2w <= ((1440.0_f32 * 0.88).round() as i32) + 1);
        assert!(m2h <= ((2560.0_f32 * 0.88).round() as i32) + 1);
    }
}
