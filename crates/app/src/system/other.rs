use super::{Drive, Ejected, Holder, MenuOutcome, OpenWithApp, Picture, RecentLink, ShellMenuEvent, ShortcutTarget, Visit};
use crate::engine::{Reader, Writer};
use crate::work::{free_name, join, name_of, Binned, Change, Job, Outcome};
use std::fs::Metadata;
use std::sync::Mutex;

pub fn drives() -> Vec<Drive> {
    let drive = |label: &str, path: &str, removable, format: &str, total: u64, free: u64| Drive {
        label: label.to_string(),
        path: path.to_string(),
        removable,
        system: path == "/",
        format: format.to_string(),
        total: total << 30,
        free: free << 30,
    };
    if std::env::var_os("LYNKO_DRIVES").is_some() {
        return vec![
            Drive {
                system: true,
                ..drive("Windows (C:)", "C:\\", false, "NTFS", 931, 194)
            },
            drive(if spanish() { "Datos (D:)" } else { "Data (D:)" }, "D:\\", false, "NTFS", 465, 310),
            drive("Kingston (E:)", "E:\\", true, "exFAT", 58, 40),
        ];
    }
    vec![
        drive("Disk (/)", "/", false, "NTFS", 931, 194),
        drive("Kingston (/tmp)", "/tmp", true, "exFAT", 58, 40),
    ]
}

pub fn hidden(_data: &Metadata) -> bool {
    false
}

pub fn system_file(_data: &Metadata) -> bool {
    false
}

pub fn online_only(_data: &Metadata) -> bool {
    false
}

pub fn is_reparse_point(data: &Metadata) -> bool {
    data.file_type().is_symlink()
}

pub fn set_hidden(_path: &std::path::Path, _hidden: bool) {}

pub fn free_space(_folder: &str) -> Option<u64> {
    None
}

pub fn available_memory_bytes() -> Option<u64> {
    Some(8 << 30)
}

pub fn decode_oem_bytes(bytes: &[u8]) -> String {
    if let Ok(text) = std::str::from_utf8(bytes) {
        return text.to_string();
    }
    const CP437: [char; 128] = [
        'Ç', 'ü', 'é', 'â', 'ä', 'à', 'å', 'ç', 'ê', 'ë', 'è', 'ï', 'î', 'ì', 'Ä', 'Å',
        'É', 'æ', 'Æ', 'ô', 'ö', 'ò', 'û', 'ù', 'ÿ', 'Ö', 'Ü', '¢', '£', '¥', '₧', 'ƒ',
        'á', 'í', 'ó', 'ú', 'ñ', 'Ñ', 'ª', 'º', '¿', '⌐', '¬', '½', '¼', '¡', '«', '»',
        '░', '▒', '▓', '│', '┤', '╡', '╢', '╖', '╕', '╣', '║', '╗', '╝', '╜', '╛', '┐',
        '└', '┴', '┬', '├', '─', '┼', '╞', '╟', '╚', '╔', '╩', '╦', '╠', '═', '╬', '╧',
        '╨', '╤', '╥', '╙', '╘', '╒', '╓', '╫', '╪', '┘', '┌', '█', '▄', '▌', '▐', '▀',
        'α', 'ß', 'Γ', 'π', 'Σ', 'σ', 'µ', 'τ', 'Φ', 'Θ', 'Ω', 'δ', '∞', 'φ', 'ε', '∩',
        '≡', '±', '≥', '≤', '⌠', '⌡', '÷', '≈', '°', '∙', '·', '√', 'ⁿ', '²', '■', '\u{00A0}',
    ];
    bytes
        .iter()
        .map(|&b| if b < 0x80 { b as char } else { CP437[(b - 0x80) as usize] })
        .collect()
}

pub fn set_modified_time(path: &std::path::Path, unix_seconds: i64) {
    if unix_seconds <= 0 {
        return;
    }
    let time = std::time::UNIX_EPOCH + std::time::Duration::from_secs(unix_seconds as u64);
    if let Ok(file) = std::fs::OpenOptions::new().write(true).open(path) {
        let _ = file.set_modified(time);
    }
}

pub fn local_to_utc(local_seconds: i64) -> i64 {
    local_seconds
}

pub fn perceived_type(_extension: &str) -> String {
    String::new()
}

pub fn menu_location(paths: &[String], folder: &str) -> super::MenuLocation {
    let parent = if let Some(first) = paths.first() {
        if std::path::Path::new(first).is_dir() {
            first.to_lowercase()
        } else {
            crate::folder::outer(first).unwrap_or_else(|| folder.to_string()).to_lowercase()
        }
    } else {
        folder.to_lowercase()
    };
    super::MenuLocation {
        parent,
        ..Default::default()
    }
}

pub struct MenuRegistryWatch;

impl MenuRegistryWatch {
    pub fn start(_on_change: impl Fn() + Send + 'static) -> Option<Self> {
        None
    }

    pub fn generation(&self) -> u64 {
        0
    }
}

pub fn local_time(seconds: i64) -> i64 {
    seconds
}

pub fn prepare_thread() {}

pub fn start_host() {}

pub fn wake_window(_owner: isize) {}

pub fn photograph(path: &std::path::Path) {
    let _ = std::fs::write(path, []);
}

pub fn picture_detailed(_path: &str, _size: u32, _thumbnail: bool) -> Option<(Picture, u32, u32)> {
    None
}

pub fn picture(_path: &str, _size: u32, _thumbnail: bool) -> Option<Picture> {
    None
}

pub fn preview_image(_path: &str, _max_dim: u32) -> Option<Picture> {
    None
}

pub fn preview_handler_clsid(_path: &str) -> Option<String> {
    None
}

pub struct PreviewHost;

impl PreviewHost {
    pub fn start(
        _parent_hwnd: isize,
        _rect: (i32, i32, i32, i32),
        _bg_rgb: [u8; 3],
        _path: &str,
        _on_result: impl FnOnce(bool) + Send + 'static,
        _on_cleanup: impl FnOnce(isize) + Send + 'static,
    ) -> Option<Self> {
        None
    }

    pub fn resize(&self, _rect: (i32, i32, i32, i32)) {}

    pub fn set_visible(&self, _visible: bool) {}

    pub fn force_sync(&self) {}

    pub fn stop(self) {}
}

pub fn destroy_child_window(_hwnd: isize) {}

pub fn window_client_size(_hwnd: isize) -> Option<(i32, i32)> {
    None
}

pub fn window_dpi(_hwnd: isize) -> u32 {
    96
}

pub fn foreground_window() -> isize {
    0
}

pub fn is_window_or_descendant_foreground(_hwnd: isize) -> bool {
    true
}

pub fn media_meta(_path: &str) -> super::MediaMeta {
    super::MediaMeta::default()
}

pub fn kind(_extension: &str) -> Option<String> {
    None
}

pub fn opens_with(_extension: &str) -> Option<String> {
    None
}

pub fn shortcut_target(_path: &str) -> Option<ShortcutTarget> {
    None
}

pub fn open(_path: &str) {}

pub fn open_terminal(_folder: &str) {}

pub fn open_with_apps(_extension: &str, _size: u32) -> Vec<OpenWithApp> {
    Vec::new()
}

pub fn open_with(_paths: &[String], _extension: &str, _app_id: &str) {}

pub fn choose_app(_path: &str, _owner: isize) {}

pub fn pick_folder(_initial: &str, _owner: isize, done: impl FnOnce(Option<String>) + Send + 'static) {
    done(None);
}

pub fn set_window_owner(_child: isize, _owner: isize) {}

pub fn window_rect(_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    None
}

pub fn set_window_position(_hwnd: isize, _x: i32, _y: i32) {}

pub fn monitor_work_areas() -> Vec<(i32, i32, i32, i32)> {
    Vec::new()
}

pub fn monitor_work_area_for_window(_hwnd: isize) -> Option<(i32, i32, i32, i32)> {
    None
}

pub fn bring_to_front(_hwnd: isize) {}

pub fn set_taskbar_progress(_hwnd: isize, _state: super::TaskbarState, _done: u64, _total: u64) {}

pub fn program_data_dir() -> Option<std::path::PathBuf> {
    None
}

pub fn saved_games_dir() -> Option<std::path::PathBuf> {
    None
}

pub fn local_low_dir() -> Option<std::path::PathBuf> {
    None
}

pub fn exe_version_info(_path: &str) -> (Option<String>, Option<String>) {
    (None, None)
}

pub fn reg_read_string(_hive: super::RegHive, _subkey: &str, _value: &str) -> Option<String> {
    None
}

pub fn reg_list_subkeys(_hive: super::RegHive, _subkey: &str) -> Vec<String> {
    Vec::new()
}

pub fn uninstall_entries() -> Vec<super::RegistryApp> {
    Vec::new()
}

pub fn volume_available(path: &str) -> bool {
    std::path::Path::new(path).exists()
}

pub fn resolve_package_family_name(_identity_name: &str) -> Option<String> {
    None
}

pub fn resolve_package_root(_identity_name: &str) -> Option<std::path::PathBuf> {
    None
}

pub fn launch_target(_target: &str, _args: &[String]) {}

pub fn game_art(_art_path: Option<&str>, _exe_path: Option<&str>, _size: u32) -> Option<Picture> {
    None
}

pub fn is_elevated() -> bool {
    false
}

pub fn shift_held() -> bool {
    false
}

pub struct ShellMenuSession;

impl ShellMenuSession {
    pub fn start(
        _paths: &[String],
        _folder: &str,
        _x: i32,
        _y: i32,
        _extended: bool,
        _on_event: impl Fn(ShellMenuEvent) + Send + 'static,
    ) -> Option<Self> {
        None
    }

    pub fn expand(&self, _index: u32) {}

    pub fn invoke(self, _command: u32) {}

    pub fn show_native(self) {}

    pub fn close(self) {}
}

pub fn show_shell_menu(
    _paths: &[String],
    _folder: &str,
    _x: i32,
    _y: i32,
    _extended: bool,
    done: impl FnOnce(MenuOutcome) + Send + 'static,
) {
    done(MenuOutcome::Closed);
}

pub fn run_menu() -> std::io::Result<()> {
    Ok(())
}

pub fn double_click() -> i64 {
    500
}

pub fn animations() -> bool {
    true
}

pub fn spanish() -> bool {
    std::env::var("LANG").is_ok_and(|language| language.starts_with("es"))
}

pub fn text_scale() -> f32 {
    std::env::var("LYNKO_TEXT")
        .ok()
        .and_then(|scale| scale.parse().ok())
        .unwrap_or(1.0)
}

pub fn dark() -> Option<bool> {
    None
}

static BIN: Mutex<Vec<Binned>> = Mutex::new(Vec::new());
static CLIPBOARD: Mutex<Option<(Vec<String>, bool)>> = Mutex::new(None);

fn copy(from: &str, to: &str) -> std::io::Result<()> {
    if !std::fs::metadata(from)?.is_dir() {
        return std::fs::copy(from, to).map(|_| ());
    }
    std::fs::create_dir_all(to)?;
    for item in std::fs::read_dir(from)?.flatten() {
        let name = item.file_name().to_string_lossy().into_owned();
        copy(&join(from, &name), &join(to, &name))?;
    }
    Ok(())
}

pub fn perform(job: &Job, _owner: isize) -> Outcome {
    if let Job::RenameMany(pairs) = job {
        return crate::batch_rename::execute_batch_rename(pairs);
    }
    let bin = std::env::temp_dir().join("lynko-bin").to_string_lossy().into_owned();
    let _ = std::fs::create_dir_all(&bin);
    let mut outcome = Outcome::default();
    let mut note = |from: &str, to: String, trace: Vec<u8>, result: std::io::Result<()>| match result {
        Ok(()) => outcome.changes.push(Change {
            from: from.to_string(),
            to,
            trace,
        }),
        Err(error) => outcome.error = Some(error.to_string()),
    };
    match job {
        Job::RenameMany(_) => {}
        Job::Copy { paths, to } => {
            for path in paths {
                let target = join(to, &free_name(to, &name_of(path)));
                let result = copy(path, &target);
                note(path, target, Vec::new(), result);
            }
        }
        Job::Move { paths, to } => {
            for path in paths {
                let target = join(to, &free_name(to, &name_of(path)));
                let result = std::fs::rename(path, &target);
                note(path, target, Vec::new(), result);
            }
        }
        Job::Delete { paths, forever } => {
            for path in paths {
                let target = join(&bin, &free_name(&bin, &name_of(path)));
                let result = std::fs::rename(path, &target);
                let trace = if *forever { Vec::new() } else { target.into_bytes() };
                if !*forever {
                    BIN.lock().unwrap().push(Binned {
                        path: path.clone(),
                        folder: false,
                        size: 2 << 20,
                        date: std::time::UNIX_EPOCH.elapsed().map_or(0, |time| time.as_secs() as i64),
                        trace: trace.clone(),
                    });
                }
                note(path, String::new(), trace, result);
            }
        }
        Job::Rename { path, name } => {
            let target = join(&crate::folder::parent(path).unwrap_or_default(), name);
            let result = std::fs::rename(path, &target);
            note(path, target, Vec::new(), result);
        }
        Job::Create { folder, name } => {
            let target = join(folder, name);
            let result = std::fs::create_dir(&target);
            note(folder, target, Vec::new(), result);
        }
        Job::Return(changes) => {
            for change in changes {
                let result = std::fs::rename(&change.to, &change.from);
                note(&change.to, change.from.clone(), Vec::new(), result);
            }
        }
        Job::Restore(changes) => {
            for change in changes {
                let kept = String::from_utf8_lossy(&change.trace).into_owned();
                let result = std::fs::rename(kept, &change.from);
                BIN.lock().unwrap().retain(|binned| binned.path != change.from);
                note(&change.from, change.from.clone(), Vec::new(), result);
            }
        }
    }
    outcome
}

pub fn put_files(paths: &[String], cut: bool, _owner: isize) -> bool {
    *CLIPBOARD.lock().unwrap() = Some((paths.to_vec(), cut));
    true
}

pub fn get_files(_owner: isize) -> Option<(Vec<String>, bool)> {
    CLIPBOARD.lock().unwrap().clone()
}

pub fn clear_files(_owner: isize) {
    CLIPBOARD.lock().unwrap().take();
}

pub fn has_files() -> bool {
    CLIPBOARD.lock().unwrap().is_some()
}

pub fn clipboard_turn() -> u32 {
    0
}

pub fn properties(_paths: &[String], _owner: isize) {}

pub struct Watch;

pub fn watch(_folder: &str, _changed: impl Fn() + Send + 'static) -> Option<Watch> {
    None
}

pub fn bin() -> Vec<Binned> {
    BIN.lock().unwrap().clone()
}

pub fn bin_size() -> u64 {
    bin().iter().map(|binned| binned.size).sum()
}

pub fn empty_bin(_owner: isize) {
    BIN.lock().unwrap().clear();
}

pub fn start_engine(_owner: isize, _quiet: bool) -> std::io::Result<(Reader, Writer)> {
    use std::process::{Command, Stdio};
    let mut child = Command::new(std::env::current_exe()?)
        .args(["--engine", "-"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let missing = || std::io::Error::other("no engine");
    let reader = child.stdout.take().ok_or_else(missing)?;
    let writer = child.stdin.take().ok_or_else(missing)?;
    Ok((Box::new(reader), Box::new(writer)))
}

pub fn join_window(_line: &str) -> std::io::Result<(Reader, Writer)> {
    Ok((Box::new(std::io::stdin()), Box::new(std::io::stdout())))
}

pub fn prepare_window() {}

pub fn begin_drag(_paths: &[String], _allowed: u32, _owner: isize, _done: impl FnOnce() + Send + 'static) -> bool {
    false
}

pub fn accept_drags(_owner: isize, _tell: impl Fn(Visit) + 'static) {}

pub fn answer_drag(_effect: u32) {}

pub fn drag_heard() {}

pub fn finish_thread() {}

pub fn thumbnail(_path: &str, _max_dim: u32) -> Option<Picture> {
    None
}

pub fn rename_new(from: &str, to: &str) -> std::io::Result<()> {
    if std::fs::symlink_metadata(to).is_ok() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}

pub fn copy_file(from: &std::path::Path, to: &std::path::Path, going: &mut dyn FnMut(u64) -> bool) -> std::io::Result<()> {
    use std::io::{Read, Write};
    let mut source = std::fs::File::open(from)?;
    let data = source.metadata()?;
    let mut target = std::fs::File::create_new(to)?;
    let mut room = vec![0u8; 1 << 20];
    let mut done = 0;
    let rest = std::env::var("LYNKO_SLOW").ok().and_then(|rest| rest.parse().ok()).unwrap_or(0);
    loop {
        std::thread::sleep(std::time::Duration::from_millis(rest));
        let length = source.read(&mut room)?;
        if length == 0 {
            break;
        }
        target.write_all(&room[..length])?;
        done += length as u64;
        if !going(done) {
            return Err(std::io::ErrorKind::Interrupted.into());
        }
    }
    target.set_modified(data.modified()?)?;
    std::fs::set_permissions(to, data.permissions())
}

pub fn remove_part(path: &std::path::Path) -> std::io::Result<()> {
    std::fs::remove_file(path)
}

pub fn dress_folder(_from: &std::path::Path, _to: &std::path::Path) {}

pub fn open_fresh(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::File::open(path)
}

pub const DRIVES_CHANGED: &str = "drives";

pub fn open_frame(_heard: fn(String) -> bool) {}

pub fn tell_frame(_frame: isize, _words: &str) -> bool {
    false
}

pub fn tell_frames(_words: &str) {}

pub fn steady_window(_window: isize) {}

pub fn frame_under_pointer() -> Option<isize> {
    None
}

pub fn holds_own_strip(_window: isize) -> bool {
    false
}

pub fn window_shape(_window: isize) -> Option<(i32, i32)> {
    None
}

pub fn pointer_held() -> bool {
    false
}

pub fn escape_held() -> bool {
    false
}

pub fn eject(root: &str) -> Ejected {
    match root.starts_with("/tmp") {
        true => Ejected::Done,
        false => Ejected::Busy,
    }
}

pub fn recent_links(most: usize) -> Vec<RecentLink> {
    let Some(list) = std::env::var_os("LYNKO_RECENT") else { return Vec::new() };
    std::fs::read_to_string(list)
        .unwrap_or_default()
        .lines()
        .take(most)
        .filter_map(|line| {
            let (opened, target) = line.split_once(' ')?;
            Some(RecentLink {
                link: String::new(),
                target: target.to_string(),
                opened: opened.parse().ok()?,
            })
        })
        .collect()
}

pub fn near(_path: &str) -> bool {
    true
}

pub fn held(path: &str, _erasing: bool) -> bool {
    std::path::Path::new(&format!("{path}.held")).exists()
}

pub fn ours_alone(_path: &str) -> bool {
    false
}

pub fn holders(paths: &[String], _spanish: bool) -> Vec<Holder> {
    let words = paths.first().and_then(|path| std::fs::read_to_string(format!("{path}.held")).ok()).unwrap_or_default();
    words
        .lines()
        .zip(1..)
        .map(|(name, process)| Holder {
            process,
            started: 1,
            name: name.trim_start_matches('*').to_string(),
            program: String::new(),
            closes: !name.starts_with('*'),
        })
        .collect()
}

pub fn ask_to_close(_holder: &Holder) -> bool {
    true
}

pub fn force_close(_holder: &Holder) -> bool {
    true
}

pub fn document_text(_path: &std::path::Path, _most: usize) -> Option<String> {
    None
}

pub fn in_background(_command: &mut std::process::Command) {}

pub fn reader_ready() -> bool {
    false
}

pub fn installed() -> Option<std::path::PathBuf> {
    std::env::var_os("LYNKO_INSTALLED").map(std::path::PathBuf::from)
}

static FOLDERS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

pub fn has_folders() -> bool {
    FOLDERS.load(std::sync::atomic::Ordering::Relaxed)
}

pub fn take_folders() -> bool {
    FOLDERS.store(true, std::sync::atomic::Ordering::Relaxed);
    true
}

pub fn release_folders() {
    FOLDERS.store(false, std::sync::atomic::Ordering::Relaxed);
}

pub fn run_keys() {}

pub fn keys_ready() -> bool {
    std::env::var_os("LYNKO_KEYS").is_some()
}

pub fn start_keys(_renew: bool) {}

pub fn put_on_desktop() {}

pub fn take_off_desktop() {}

pub fn user_id() -> Option<String> {
    Some("S-1-5-21-1-2-3-1000".to_string())
}

pub fn run_elevated(_words: &str, _owner: isize) -> Result<(), u32> {
    std::thread::sleep(std::time::Duration::from_secs(2));
    Ok(())
}

pub fn run_service(_user: &str) -> std::io::Result<()> {
    Ok(())
}

pub fn install_machine(_user: &str, _data: &str) -> u32 {
    0
}

pub fn remove_machine(_forget: bool) -> u32 {
    0
}
