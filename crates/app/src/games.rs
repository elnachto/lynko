use crate::settings;
use crate::system::{self, RegHive, RegistryApp, Watch};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const CACHE_FILE: &str = "games.json";

const COMMON_MOD_DIRS: [&str; 12] = [
    "mods",
    "Mods",
    "Mod",
    "BepInEx\\plugins",
    "BepInEx",
    "AddOns",
    "addons",
    "Plugins",
    "plugins",
    "UserData\\Mods",
    "Content\\Paks\\~mods",
    "Packages\\Community",
];

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct GameEntry {
    pub id: String,
    pub name: String,
    pub launcher: String,
    pub install_path: String,
    pub size: Option<u64>,
    pub icon_path: Option<String>,
    pub exe_path: Option<String>,
    pub launch_target: Option<String>,
    #[serde(default)]
    pub launch_args: Vec<String>,
    pub last_played: Option<i64>,
    pub available: bool,
    #[serde(default)]
    pub minecraft: bool,
    pub mc_version: Option<String>,
    pub mc_loader: Option<String>,
    pub mods_path: Option<String>,
    pub worlds_path: Option<String>,
    pub resource_packs_path: Option<String>,
    pub shader_packs_path: Option<String>,
    pub screenshots_path: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GameCache {
    pub games: Vec<GameEntry>,
}

#[derive(Clone, Debug, Default)]
pub struct BedrockStatus {
    pub gdk_found: bool,
    pub uwp_found: bool,
    pub gdk_path: Option<String>,
    pub uwp_path: Option<String>,
}

#[derive(Clone, Debug, Default)]
pub struct DiscoveryResult {
    pub games: Vec<GameEntry>,
    pub watch_dirs: Vec<String>,
    pub counts_by_launcher: BTreeMap<String, usize>,
    pub bedrock: BedrockStatus,
}

impl GameCache {
    pub fn load() -> Self {
        settings::home()
            .and_then(|folder| fs::read_to_string(folder.join(CACHE_FILE)).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(folder) = settings::home() else { return };
        let Ok(text) = serde_json::to_string_pretty(self) else { return };
        let _ = fs::create_dir_all(&folder);
        let fresh = folder.join("games.new");
        if fs::write(&fresh, text).is_ok() {
            let _ = fs::rename(fresh, folder.join(CACHE_FILE));
        }
    }
}

pub struct GamesWatcher {
    _watches: Vec<Watch>,
}

impl GamesWatcher {
    pub fn start(dirs: &[String], on_change: impl Fn() + Send + Sync + 'static) -> Self {
        let shared = Arc::new(on_change);
        let last_fire = Arc::new(Mutex::new(Instant::now() - Duration::from_secs(10)));
        let mut seen = HashSet::new();
        let mut watches = Vec::new();
        for dir in dirs {
            let norm = normalize_key(dir);
            if norm.is_empty() || !seen.insert(norm) || !Path::new(dir).is_dir() {
                continue;
            }
            let cb = Arc::clone(&shared);
            let gate = Arc::clone(&last_fire);
            if let Some(w) = system::watch(dir, move || {
                let fire = if let Ok(mut last) = gate.lock() {
                    if last.elapsed() >= Duration::from_millis(600) {
                        *last = Instant::now();
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if fire {
                    cb();
                }
            }) {
                watches.push(w);
            }
        }
        Self { _watches: watches }
    }
}

pub fn discover(previous: &[GameEntry]) -> DiscoveryResult {
    let mut result = DiscoveryResult::default();
    let mut entries: Vec<GameEntry> = Vec::new();
    let mut watch_dirs: Vec<String> = Vec::new();
    let uninstall = system::uninstall_entries();
    let prev_sizes: HashMap<String, u64> = previous
        .iter()
        .filter_map(|g| g.size.map(|s| (g.id.clone(), s)))
        .collect();

    discover_steam(&mut entries, &mut watch_dirs);
    discover_epic(&mut entries, &mut watch_dirs);
    discover_xbox(&mut entries, &mut watch_dirs);
    discover_battlenet(&uninstall, &mut entries, &mut watch_dirs);
    discover_gog(&mut entries);
    discover_ubisoft(&uninstall, &mut entries);
    discover_ea(&mut entries, &mut watch_dirs);
    discover_riot(&uninstall, &mut entries, &mut watch_dirs);
    result.bedrock = discover_minecraft(&uninstall, &mut entries, &mut watch_dirs);
    discover_uninstall_fallback(&uninstall, &mut entries);

    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut seen_paths: HashSet<String> = HashSet::new();
    let mut deduped: Vec<GameEntry> = Vec::new();
    for mut entry in entries {
        entry.install_path = clean_path(&entry.install_path);
        let path_key = normalize_key(&entry.install_path);
        if entry.name.trim().is_empty() || path_key.is_empty() {
            continue;
        }
        if !seen_ids.insert(entry.id.clone()) {
            continue;
        }
        if !entry.minecraft && !seen_paths.insert(path_key) {
            continue;
        }
        if entry.size.is_none() {
            if let Some(&cached) = prev_sizes.get(&entry.id) {
                entry.size = Some(cached);
            }
        }
        if entry.available {
            if entry.mods_path.is_none() {
                entry.mods_path = detect_mods_folder(Path::new(&entry.install_path));
            }
            if entry.exe_path.is_none() && !entry.minecraft {
                entry.exe_path = detect_main_exe(Path::new(&entry.install_path));
            }
        }
        deduped.push(entry);
    }

    preserve_disconnected(previous, &mut deduped, &seen_ids, |p| system::volume_available(p));

    for game in &deduped {
        *result.counts_by_launcher.entry(game.launcher.clone()).or_insert(0) += 1;
    }
    result.games = deduped;
    result.watch_dirs = watch_dirs;
    result
}

pub fn measure_folder_size(path: &Path, stop: &AtomicBool) -> Option<u64> {
    if !path.is_dir() {
        return None;
    }
    let mut total = 0u64;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        if stop.load(Ordering::Relaxed) {
            return None;
        }
        let Ok(read) = fs::read_dir(&dir) else { continue };
        for item in read.flatten() {
            if stop.load(Ordering::Relaxed) {
                return None;
            }
            let Ok(meta) = fs::symlink_metadata(item.path()) else { continue };
            if system::is_reparse_point(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(item.path());
            } else if meta.is_file() {
                total = total.saturating_add(meta.len());
            }
        }
    }
    Some(total)
}

fn preserve_disconnected(
    previous: &[GameEntry],
    current: &mut Vec<GameEntry>,
    seen_ids: &HashSet<String>,
    vol_ok: impl Fn(&str) -> bool,
) {
    for old in previous {
        if seen_ids.contains(&old.id) {
            continue;
        }
        if !vol_ok(&old.install_path) {
            let mut kept = old.clone();
            kept.available = false;
            current.push(kept);
        }
    }
}

fn clean_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"').replace('/', "\\");
    if trimmed.len() > 3 {
        trimmed.trim_end_matches('\\').to_string()
    } else {
        trimmed
    }
}

fn normalize_key(path: &str) -> String {
    clean_path(path).to_ascii_lowercase()
}

fn detect_mods_folder(root: &Path) -> Option<String> {
    for rel in COMMON_MOD_DIRS {
        let candidate = root.join(rel);
        if candidate.is_dir() {
            return Some(candidate.to_string_lossy().into_owned());
        }
    }
    None
}

fn detect_main_exe(root: &Path) -> Option<String> {
    let mut candidates: Vec<(u64, PathBuf)> = Vec::new();
    let Ok(read) = fs::read_dir(root) else { return None };
    for item in read.flatten() {
        let p = item.path();
        if !p.is_file() {
            continue;
        }
        let Some(ext) = p.extension().and_then(|e| e.to_str()) else { continue };
        if !ext.eq_ignore_ascii_case("exe") {
            continue;
        }
        let name = p
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if is_helper_exe(&name) {
            continue;
        }
        let size = fs::metadata(&p).map_or(0, |m| m.len());
        candidates.push((size, p));
    }
    candidates.sort_by(|a, b| b.0.cmp(&a.0));
    candidates.first().map(|(_, p)| p.to_string_lossy().into_owned())
}

fn is_helper_exe(lower_name: &str) -> bool {
    const SKIP: [&str; 12] = [
        "unins",
        "uninstall",
        "crashhandler",
        "crashreport",
        "unitycrashhandler",
        "dxsetup",
        "vcredist",
        "vc_redist",
        "redist",
        "setup",
        "updater",
        "cleanup",
    ];
    SKIP.iter().any(|s| lower_name.contains(s))
}

fn is_launcher_or_redist_name(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    if lower.is_empty() {
        return true;
    }
    const PATTERNS: [&str; 11] = [
        "redistributable",
        "prerequisite",
        "online services",
        "anticheat",
        "anti-cheat",
        "vanguard",
        "steamworks",
        "epic games launcher",
        "battle.net",
        "ea app",
        "ubisoft connect",
    ];
    if PATTERNS.iter().any(|p| lower.contains(p)) {
        return true;
    }
    lower == "steam" || lower == "origin" || lower == "riot client" || lower.ends_with(" launcher")
}

fn parse_vdf_quoted(input: &str) -> Vec<VdfToken> {
    let mut tokens = Vec::new();
    let chars: Vec<char> = input.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_whitespace() {
            i += 1;
            continue;
        }
        if ch == '/' && i + 1 < chars.len() && chars[i + 1] == '/' {
            while i < chars.len() && chars[i] != '\n' {
                i += 1;
            }
            continue;
        }
        if ch == '{' {
            tokens.push(VdfToken::Open);
            i += 1;
            continue;
        }
        if ch == '}' {
            tokens.push(VdfToken::Close);
            i += 1;
            continue;
        }
        if ch == '"' {
            i += 1;
            let mut s = String::new();
            while i < chars.len() && chars[i] != '"' {
                if chars[i] == '\\' && i + 1 < chars.len() {
                    i += 1;
                    match chars[i] {
                        'n' => s.push('\n'),
                        't' => s.push('\t'),
                        '\\' => s.push('\\'),
                        '"' => s.push('"'),
                        other => s.push(other),
                    }
                } else {
                    s.push(chars[i]);
                }
                i += 1;
            }
            if i < chars.len() && chars[i] == '"' {
                i += 1;
            }
            tokens.push(VdfToken::Text(s));
            continue;
        }
        let mut s = String::new();
        while i < chars.len() && !chars[i].is_whitespace() && chars[i] != '{' && chars[i] != '}' {
            s.push(chars[i]);
            i += 1;
        }
        if !s.is_empty() {
            tokens.push(VdfToken::Text(s));
        }
    }
    tokens
}

#[derive(Debug)]
enum VdfToken {
    Open,
    Close,
    Text(String),
}

#[derive(Debug)]
enum VdfValue {
    Str(String),
    Map(Vec<(String, VdfValue)>),
}

impl VdfValue {
    fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(s) => Some(s.as_str()),
            Self::Map(_) => None,
        }
    }

    fn as_map(&self) -> Option<&[(String, VdfValue)]> {
        match self {
            Self::Map(m) => Some(m.as_slice()),
            Self::Str(_) => None,
        }
    }

    fn get(&self, key: &str) -> Option<&VdfValue> {
        self.as_map()?
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(key))
            .map(|(_, v)| v)
    }

    fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }
}

fn parse_vdf_map(tokens: &[VdfToken], pos: &mut usize) -> Vec<(String, VdfValue)> {
    let mut map = Vec::new();
    while *pos < tokens.len() {
        match &tokens[*pos] {
            VdfToken::Close => {
                *pos += 1;
                break;
            }
            VdfToken::Text(key) => {
                let k = key.clone();
                *pos += 1;
                if *pos >= tokens.len() {
                    break;
                }
                match &tokens[*pos] {
                    VdfToken::Open => {
                        *pos += 1;
                        let child = parse_vdf_map(tokens, pos);
                        map.push((k, VdfValue::Map(child)));
                    }
                    VdfToken::Text(val) => {
                        let v = val.clone();
                        *pos += 1;
                        map.push((k, VdfValue::Str(v)));
                    }
                    VdfToken::Close => {
                        *pos += 1;
                        break;
                    }
                }
            }
            VdfToken::Open => {
                *pos += 1;
                let _ = parse_vdf_map(tokens, pos);
            }
        }
    }
    map
}

fn parse_vdf(input: &str) -> VdfValue {
    let tokens = parse_vdf_quoted(input);
    let mut pos = 0;
    VdfValue::Map(parse_vdf_map(&tokens, &mut pos))
}

pub(crate) fn steam_root_dir() -> Option<PathBuf> {
    steam_root()
}

fn steam_root() -> Option<PathBuf> {
    let candidates = [
        (RegHive::CurrentUser, "Software\\Valve\\Steam", "SteamPath"),
        (RegHive::LocalMachine, "SOFTWARE\\WOW6432Node\\Valve\\Steam", "InstallPath"),
        (RegHive::LocalMachine, "SOFTWARE\\Valve\\Steam", "InstallPath"),
    ];
    for (hive, key, val) in candidates {
        if let Some(path) = system::reg_read_string(hive, key, val) {
            let clean = clean_path(&path);
            let p = PathBuf::from(&clean);
            if p.is_dir() {
                return Some(p);
            }
        }
    }
    None
}

fn steam_libraries_from_vdf(steam_dir: &Path, vdf_text: &str) -> Vec<PathBuf> {
    let mut libs = Vec::new();
    let mut seen = HashSet::new();
    let mut push_lib = |p: PathBuf| {
        let key = normalize_key(&p.to_string_lossy());
        if !key.is_empty() && seen.insert(key) {
            libs.push(p);
        }
    };
    push_lib(steam_dir.to_path_buf());
    let parsed = parse_vdf(vdf_text);
    if let Some(root) = parsed.get("libraryfolders").and_then(VdfValue::as_map) {
        for (_, val) in root {
            if let Some(path) = val.get_str("path") {
                push_lib(PathBuf::from(clean_path(path)));
            } else if let Some(path) = val.as_str() {
                if path.contains(':') || path.starts_with("\\\\") {
                    push_lib(PathBuf::from(clean_path(path)));
                }
            }
        }
    }
    libs
}

fn is_steam_redist_only(install_dir: &Path) -> bool {
    let Ok(read) = fs::read_dir(install_dir) else { return false };
    let mut count = 0usize;
    let mut only_redist = true;
    for item in read.flatten() {
        count += 1;
        let name = item.file_name().to_string_lossy().to_ascii_lowercase();
        if name != "_commonredist" && name != "directx" && name != "vcredist" {
            only_redist = false;
            break;
        }
    }
    count > 0 && only_redist
}

fn find_steam_art(steam_dir: &Path, appid: &str) -> Option<String> {
    let cache = steam_dir.join("appcache").join("librarycache");
    let sub = cache.join(appid);
    let preferred = [
        "library_600x900.jpg",
        "library_capsule.jpg",
        "library_header.jpg",
        "header.jpg",
    ];
    if sub.is_dir() {
        for name in preferred {
            let p = sub.join(name);
            if p.is_file() {
                return Some(p.to_string_lossy().into_owned());
            }
        }
        let mut nested: Vec<PathBuf> = Vec::new();
        if let Ok(read) = fs::read_dir(&sub) {
            for item in read.flatten() {
                let p = item.path();
                if p.is_dir() {
                    nested.push(p);
                }
            }
        }
        for name in preferred {
            for dir in &nested {
                let p = dir.join(name);
                if p.is_file() {
                    return Some(p.to_string_lossy().into_owned());
                }
            }
        }
    }
    for suffix in ["_library_600x900.jpg", "_library_capsule.jpg", "_header.jpg"] {
        let p = cache.join(format!("{appid}{suffix}"));
        if p.is_file() {
            return Some(p.to_string_lossy().into_owned());
        }
    }
    None
}

fn parse_steam_acf(acf_text: &str, steamapps: &Path, steam_dir: &Path) -> Option<GameEntry> {
    let parsed = parse_vdf(acf_text);
    let state = parsed.get("AppState")?;
    let appid = state.get_str("appid")?.trim();
    let name = state.get_str("name")?.trim();
    let installdir = state.get_str("installdir")?.trim();
    if appid.is_empty() || name.is_empty() || installdir.is_empty() {
        return None;
    }
    let flags = state
        .get_str("StateFlags")
        .and_then(|s| s.parse::<u32>().ok())
        .unwrap_or(4);
    if (flags & 4) == 0 {
        return None;
    }
    let install_path = steamapps.join("common").join(installdir);
    let available = install_path.is_dir();
    if available && is_steam_redist_only(&install_path) {
        return None;
    }
    let size = state
        .get_str("SizeOnDisk")
        .and_then(|s| s.parse::<u64>().ok())
        .filter(|&n| n > 0);
    let last_played = state
        .get_str("LastPlayed")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&t| t > 0);
    let icon_path = find_steam_art(steam_dir, appid);
    Some(GameEntry {
        id: format!("steam:{appid}"),
        name: name.to_string(),
        launcher: "Steam".to_string(),
        install_path: install_path.to_string_lossy().into_owned(),
        size,
        icon_path,
        exe_path: None,
        launch_target: Some(format!("steam://rungameid/{appid}")),
        launch_args: Vec::new(),
        last_played,
        available,
        minecraft: false,
        mc_version: None,
        mc_loader: None,
        mods_path: None,
        worlds_path: None,
        resource_packs_path: None,
        shader_packs_path: None,
        screenshots_path: None,
    })
}

fn discover_steam(out: &mut Vec<GameEntry>, watch_dirs: &mut Vec<String>) {
    let Some(steam_dir) = steam_root() else { return };
    let vdf_path = steam_dir.join("steamapps").join("libraryfolders.vdf");
    let vdf_text = fs::read_to_string(&vdf_path).unwrap_or_default();
    let libraries = steam_libraries_from_vdf(&steam_dir, &vdf_text);
    for lib in libraries {
        let steamapps = lib.join("steamapps");
        if steamapps.is_dir() {
            watch_dirs.push(steamapps.to_string_lossy().into_owned());
            let Ok(read) = fs::read_dir(&steamapps) else { continue };
            for item in read.flatten() {
                let p = item.path();
                let fname = item.file_name().to_string_lossy().to_ascii_lowercase();
                if !fname.starts_with("appmanifest_") || !fname.ends_with(".acf") {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&p) else { continue };
                if let Some(entry) = parse_steam_acf(&text, &steamapps, &steam_dir) {
                    out.push(entry);
                }
            }
        }
    }
}

#[derive(Deserialize)]
struct EpicManifest {
    #[serde(rename = "DisplayName", default)]
    display_name: String,
    #[serde(rename = "AppName", default)]
    app_name: String,
    #[serde(rename = "CatalogNamespace", default)]
    catalog_namespace: String,
    #[serde(rename = "CatalogItemId", default)]
    catalog_item_id: String,
    #[serde(rename = "InstallLocation", default)]
    install_location: String,
    #[serde(rename = "LaunchExecutable", default)]
    launch_executable: String,
    #[serde(rename = "InstallSize", default)]
    install_size: u64,
    #[serde(rename = "bIsIncompleteInstall", default)]
    incomplete: bool,
    #[serde(rename = "AppCategories", default)]
    categories: Vec<String>,
}

fn epic_manifests_dir() -> Option<PathBuf> {
    if let Some(app_data) = system::reg_read_string(
        RegHive::LocalMachine,
        "SOFTWARE\\WOW6432Node\\Epic Games\\EpicGamesLauncher",
        "AppDataPath",
    )
    .or_else(|| {
        system::reg_read_string(
            RegHive::LocalMachine,
            "SOFTWARE\\Epic Games\\EpicGamesLauncher",
            "AppDataPath",
        )
    }) {
        let p = PathBuf::from(clean_path(&app_data)).join("Manifests");
        if p.is_dir() {
            return Some(p);
        }
    }
    if let Some(meta_dir) = system::reg_read_string(
        RegHive::CurrentUser,
        "Software\\Epic Games\\EOS",
        "ModSdkMetadataDir",
    ) {
        let p = PathBuf::from(clean_path(&meta_dir));
        if p.is_dir() {
            return Some(p);
        }
    }
    let pd = system::program_data_dir()?;
    let fallback = pd.join("Epic").join("EpicGamesLauncher").join("Data").join("Manifests");
    fallback.is_dir().then_some(fallback)
}

fn parse_epic_item(json_text: &str) -> Option<GameEntry> {
    let manifest: EpicManifest = serde_json::from_str(json_text).ok()?;
    if manifest.incomplete || manifest.display_name.trim().is_empty() || manifest.install_location.trim().is_empty() {
        return None;
    }
    let is_game = manifest
        .categories
        .iter()
        .any(|c| c.eq_ignore_ascii_case("games"));
    if !manifest.categories.is_empty() && !is_game {
        return None;
    }
    let install_path = clean_path(&manifest.install_location);
    let available = Path::new(&install_path).is_dir();
    if !available && system::volume_available(&install_path) {
        return None;
    }
    let exe_path = if !manifest.launch_executable.trim().is_empty() {
        let rel = manifest.launch_executable.trim().replace('/', "\\");
        let full = Path::new(&install_path).join(rel);
        full.is_file().then(|| full.to_string_lossy().into_owned())
    } else {
        None
    };
    let launch_target = if !manifest.catalog_namespace.is_empty()
        && !manifest.catalog_item_id.is_empty()
        && !manifest.app_name.is_empty()
    {
        Some(format!(
            "com.epicgames.launcher://apps/{}%3A{}%3A{}?action=launch&silent=true",
            manifest.catalog_namespace, manifest.catalog_item_id, manifest.app_name
        ))
    } else {
        exe_path.clone()
    };
    let id_part = if !manifest.app_name.is_empty() {
        manifest.app_name
    } else {
        manifest.catalog_item_id
    };
    Some(GameEntry {
        id: format!("epic:{id_part}"),
        name: manifest.display_name.trim().to_string(),
        launcher: "Epic Games".to_string(),
        install_path,
        size: (manifest.install_size > 0).then_some(manifest.install_size),
        icon_path: None,
        exe_path,
        launch_target,
        launch_args: Vec::new(),
        last_played: None,
        available,
        minecraft: false,
        mc_version: None,
        mc_loader: None,
        mods_path: None,
        worlds_path: None,
        resource_packs_path: None,
        shader_packs_path: None,
        screenshots_path: None,
    })
}

fn discover_epic(out: &mut Vec<GameEntry>, watch_dirs: &mut Vec<String>) {
    let Some(dir) = epic_manifests_dir() else { return };
    watch_dirs.push(dir.to_string_lossy().into_owned());
    let Ok(read) = fs::read_dir(&dir) else { return };
    for item in read.flatten() {
        let p = item.path();
        if !p.extension().is_some_and(|e| e.eq_ignore_ascii_case("item")) {
            continue;
        }
        let Ok(text) = fs::read_to_string(&p) else { continue };
        if let Some(entry) = parse_epic_item(&text) {
            out.push(entry);
        }
    }
}

fn parse_gaming_root(bytes: &[u8]) -> Option<String> {
    if bytes.len() < 10 || &bytes[0..4] != b"RGBX" {
        return None;
    }
    let body = &bytes[8..];
    let mut units = Vec::with_capacity(body.len() / 2);
    for pair in body.chunks_exact(2) {
        let u = u16::from_le_bytes([pair[0], pair[1]]);
        if u == 0 {
            break;
        }
        units.push(u);
    }
    let folder = String::from_utf16(&units).ok()?;
    let clean = folder.trim().trim_matches(['\\', '/']).to_string();
    (!clean.is_empty()).then_some(clean)
}

fn strip_xml_comments(xml: &str) -> String {
    let mut out = String::with_capacity(xml.len());
    let mut rest = xml;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 4..];
        if let Some(end) = after.find("-->") {
            rest = &after[end + 3..];
        } else {
            return out;
        }
    }
    out.push_str(rest);
    out
}

fn xml_tag_attr(xml: &str, tag: &str, attr: &str) -> Option<String> {
    let needle = format!("<{tag}");
    let mut search = xml;
    while let Some(pos) = search.find(&needle) {
        let after_tag = &search[pos + needle.len()..];
        if !after_tag.starts_with(|c: char| c.is_whitespace() || c == '>' || c == '/') {
            search = after_tag;
            continue;
        }
        let end = after_tag.find('>')?;
        let block = &after_tag[..end];
        if let Some(val) = extract_xml_attr(block, attr) {
            return Some(val);
        }
        search = &after_tag[end + 1..];
    }
    None
}

fn extract_xml_attr(block: &str, attr: &str) -> Option<String> {
    let bytes = block.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b'/') {
            i += 1;
        }
        let name_start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() && bytes[i] != b'=' && bytes[i] != b'/' {
            i += 1;
        }
        let name = &block[name_start..i];
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() || bytes[i] != b'=' {
            continue;
        }
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let quote = bytes[i];
        if quote != b'"' && quote != b'\'' {
            continue;
        }
        i += 1;
        let val_start = i;
        while i < bytes.len() && bytes[i] != quote {
            i += 1;
        }
        let val = &block[val_start..i];
        if i < bytes.len() {
            i += 1;
        }
        if name.eq_ignore_ascii_case(attr) {
            return Some(
                val.replace("&amp;", "&")
                    .replace("&quot;", "\"")
                    .replace("&apos;", "'")
                    .replace("&lt;", "<")
                    .replace("&gt;", ">"),
            );
        }
    }
    None
}

fn parse_xbox_game_config(xml_raw: &str, game_dir: &Path, content_dir: &Path) -> Option<GameEntry> {
    let xml = strip_xml_comments(xml_raw);
    let identity = xml_tag_attr(&xml, "Identity", "Name")?;
    let display_name = xml_tag_attr(&xml, "ShellVisuals", "DefaultDisplayName")
        .or_else(|| game_dir.file_name().map(|n| n.to_string_lossy().into_owned()))?;
    if is_launcher_or_redist_name(&display_name) {
        return None;
    }
    let exe_rel = xml_tag_attr(&xml, "Executable", "Name");
    let exe_id = xml_tag_attr(&xml, "Executable", "Id").unwrap_or_else(|| "Game".to_string());
    let exe_path = exe_rel.and_then(|rel| {
        let p = content_dir.join(rel.replace('/', "\\"));
        p.is_file().then(|| p.to_string_lossy().into_owned())
    });
    let logo_path = ["Square480x480Logo", "Square150x150Logo", "StoreLogo", "Square44x44Logo"]
        .into_iter()
        .find_map(|attr| {
            let rel = xml_tag_attr(&xml, "ShellVisuals", attr)?;
            let p = content_dir.join(rel.replace('/', "\\"));
            p.is_file().then(|| p.to_string_lossy().into_owned())
        });
    let launch_target = system::resolve_package_family_name(&identity)
        .map(|pfn| format!("shell:AppsFolder\\{pfn}!{exe_id}"))
        .or_else(|| {
            xml_tag_attr(&xml, "Protocol", "Name").map(|proto| format!("{proto}://"))
        })
        .or_else(|| exe_path.clone());
    Some(GameEntry {
        id: format!("xbox:{identity}"),
        name: display_name.trim().to_string(),
        launcher: "Xbox".to_string(),
        install_path: game_dir.to_string_lossy().into_owned(),
        size: None,
        icon_path: logo_path,
        exe_path,
        launch_target,
        launch_args: Vec::new(),
        last_played: None,
        available: true,
        minecraft: false,
        mc_version: None,
        mc_loader: None,
        mods_path: None,
        worlds_path: None,
        resource_packs_path: None,
        shader_packs_path: None,
        screenshots_path: None,
    })
}

fn discover_xbox(out: &mut Vec<GameEntry>, watch_dirs: &mut Vec<String>) {
    for drive in system::drives() {
        let root = Path::new(&drive.path);
        let gr = root.join(".GamingRoot");
        let Ok(bytes) = fs::read(&gr) else { continue };
        let Some(rel_folder) = parse_gaming_root(&bytes) else { continue };
        let lib_dir = root.join(rel_folder);
        if !lib_dir.is_dir() {
            continue;
        }
        watch_dirs.push(lib_dir.to_string_lossy().into_owned());
        let Ok(read) = fs::read_dir(&lib_dir) else { continue };
        for item in read.flatten() {
            let game_dir = item.path();
            if !game_dir.is_dir() {
                continue;
            }
            let content_dir = game_dir.join("Content");
            let cfg_path = content_dir.join("MicrosoftGame.config");
            let Ok(xml) = fs::read_to_string(&cfg_path) else { continue };
            if let Some(entry) = parse_xbox_game_config(&xml, &game_dir, &content_dir) {
                out.push(entry);
            }
        }
    }
}

fn read_pb_varint(buf: &[u8], pos: &mut usize) -> Option<u64> {
    let mut val = 0u64;
    let mut shift = 0u32;
    while *pos < buf.len() && shift < 64 {
        let b = buf[*pos];
        *pos += 1;
        val |= u64::from(b & 0x7F) << shift;
        if (b & 0x80) == 0 {
            return Some(val);
        }
        shift += 7;
    }
    None
}

fn skip_pb_field(buf: &[u8], pos: &mut usize, wire: u64) -> Option<()> {
    match wire {
        0 => {
            read_pb_varint(buf, pos)?;
            Some(())
        }
        1 => {
            *pos = pos.checked_add(8)?;
            (*pos <= buf.len()).then_some(())
        }
        2 => {
            let len = read_pb_varint(buf, pos)? as usize;
            *pos = pos.checked_add(len)?;
            (*pos <= buf.len()).then_some(())
        }
        5 => {
            *pos = pos.checked_add(4)?;
            (*pos <= buf.len()).then_some(())
        }
        _ => None,
    }
}

struct BattleNetProduct {
    uid: String,
    product_code: String,
    install_path: String,
}

fn parse_bnet_settings(buf: &[u8]) -> Option<String> {
    let mut pos = 0;
    while pos < buf.len() {
        let tag = read_pb_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = tag & 7;
        if field == 1 && wire == 2 {
            let len = read_pb_varint(buf, &mut pos)? as usize;
            let end = pos.checked_add(len)?;
            if end > buf.len() {
                return None;
            }
            let s = std::str::from_utf8(&buf[pos..end]).ok()?.to_string();
            return Some(s);
        }
        skip_pb_field(buf, &mut pos, wire)?;
    }
    None
}

fn parse_bnet_install(buf: &[u8]) -> Option<BattleNetProduct> {
    let mut pos = 0;
    let mut uid = String::new();
    let mut product_code = String::new();
    let mut install_path = String::new();
    while pos < buf.len() {
        let tag = read_pb_varint(buf, &mut pos)?;
        let field = tag >> 3;
        let wire = tag & 7;
        if wire == 2 {
            let len = read_pb_varint(buf, &mut pos)? as usize;
            let end = pos.checked_add(len)?;
            if end > buf.len() {
                return None;
            }
            let slice = &buf[pos..end];
            pos = end;
            match field {
                1 => {
                    if let Ok(s) = std::str::from_utf8(slice) {
                        uid = s.to_string();
                    }
                }
                2 => {
                    if let Ok(s) = std::str::from_utf8(slice) {
                        product_code = s.to_string();
                    }
                }
                3 => {
                    if let Some(p) = parse_bnet_settings(slice) {
                        install_path = p;
                    }
                }
                _ => {}
            }
        } else {
            skip_pb_field(buf, &mut pos, wire)?;
        }
    }
    if uid.is_empty() || install_path.is_empty() {
        return None;
    }
    Some(BattleNetProduct {
        uid,
        product_code,
        install_path,
    })
}

fn parse_battlenet_product_db(bytes: &[u8]) -> Vec<BattleNetProduct> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos < bytes.len() {
        let Some(tag) = read_pb_varint(bytes, &mut pos) else { break };
        let field = tag >> 3;
        let wire = tag & 7;
        if field == 1 && wire == 2 {
            let Some(len) = read_pb_varint(bytes, &mut pos) else { break };
            let Some(end) = pos.checked_add(len as usize) else { break };
            if end > bytes.len() {
                break;
            }
            if let Some(prod) = parse_bnet_install(&bytes[pos..end]) {
                out.push(prod);
            }
            pos = end;
        } else if skip_pb_field(bytes, &mut pos, wire).is_none() {
            break;
        }
    }
    out
}

fn discover_battlenet(uninstall: &[RegistryApp], out: &mut Vec<GameEntry>, watch_dirs: &mut Vec<String>) {
    let Some(pd) = system::program_data_dir() else { return };
    let agent_dir = pd.join("Battle.net").join("Agent");
    let db_path = agent_dir.join("product.db");
    let Ok(bytes) = fs::read(&db_path) else { return };
    watch_dirs.push(agent_dir.to_string_lossy().into_owned());
    let products = parse_battlenet_product_db(&bytes);
    for prod in products {
        let uid_lower = prod.uid.to_ascii_lowercase();
        if uid_lower == "agent" || uid_lower == "battle.net" || uid_lower == "bna" {
            continue;
        }
        let install_path = clean_path(&prod.install_path);
        let available = Path::new(&install_path).is_dir();
        if !available && system::volume_available(&install_path) {
            continue;
        }
        let uid_flag = format!("--uid={}", uid_lower);
        let norm_install = normalize_key(&install_path);
        let matched = uninstall.iter().find(|u| {
            u.uninstall_string.to_ascii_lowercase().contains(&uid_flag)
                || (!u.install_location.is_empty() && normalize_key(&u.install_location) == norm_install)
        });
        let name = matched
            .map(|u| u.display_name.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                Path::new(&install_path)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
            })
            .unwrap_or_else(|| prod.uid.clone());
        let icon_spec = matched
            .map(|u| u.display_icon.trim().to_string())
            .filter(|s| !s.is_empty());
        let code = if !prod.product_code.is_empty() {
            prod.product_code.to_ascii_uppercase()
        } else {
            prod.uid.to_ascii_uppercase()
        };
        out.push(GameEntry {
            id: format!("battlenet:{uid_lower}"),
            name,
            launcher: "Battle.net".to_string(),
            install_path,
            size: None,
            icon_path: icon_spec.clone(),
            exe_path: icon_spec,
            launch_target: Some(format!("battlenet://{code}")),
            launch_args: Vec::new(),
            last_played: None,
            available,
            minecraft: false,
            mc_version: None,
            mc_loader: None,
            mods_path: None,
            worlds_path: None,
            resource_packs_path: None,
            shader_packs_path: None,
            screenshots_path: None,
        });
    }
}

fn discover_gog(out: &mut Vec<GameEntry>) {
    for base in ["SOFTWARE\\WOW6432Node\\GOG.com\\Games", "SOFTWARE\\GOG.com\\Games"] {
        for sub in system::reg_list_subkeys(RegHive::LocalMachine, base) {
            let key = format!("{base}\\{sub}");
            let Some(raw_path) = system::reg_read_string(RegHive::LocalMachine, &key, "path") else { continue };
            let install_path = clean_path(&raw_path);
            if install_path.is_empty() {
                continue;
            }
            let available = Path::new(&install_path).is_dir();
            if !available && system::volume_available(&install_path) {
                continue;
            }
            let name = system::reg_read_string(RegHive::LocalMachine, &key, "gameName")
                .filter(|s| !s.trim().is_empty())
                .or_else(|| {
                    Path::new(&install_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            let game_id = system::reg_read_string(RegHive::LocalMachine, &key, "gameID")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| sub.clone());
            let exe = system::reg_read_string(RegHive::LocalMachine, &key, "exe")
                .map(|s| clean_path(&s))
                .filter(|s| !s.is_empty());
            let launch_target = if !game_id.is_empty() {
                Some(format!("goggalaxy://openGameView/{game_id}"))
            } else {
                exe.clone()
            };
            out.push(GameEntry {
                id: format!("gog:{game_id}"),
                name,
                launcher: "GOG Galaxy".to_string(),
                install_path,
                size: None,
                icon_path: None,
                exe_path: exe,
                launch_target,
                launch_args: Vec::new(),
                last_played: None,
                available,
                minecraft: false,
                mc_version: None,
                mc_loader: None,
                mods_path: None,
                worlds_path: None,
                resource_packs_path: None,
                shader_packs_path: None,
                screenshots_path: None,
            });
        }
    }
}

fn discover_ubisoft(uninstall: &[RegistryApp], out: &mut Vec<GameEntry>) {
    for base in [
        "SOFTWARE\\WOW6432Node\\Ubisoft\\Launcher\\Installs",
        "SOFTWARE\\Ubisoft\\Launcher\\Installs",
    ] {
        for sub in system::reg_list_subkeys(RegHive::LocalMachine, base) {
            let key = format!("{base}\\{sub}");
            let Some(raw_path) = system::reg_read_string(RegHive::LocalMachine, &key, "InstallDir") else {
                continue;
            };
            let install_path = clean_path(&raw_path);
            if install_path.is_empty() {
                continue;
            }
            let available = Path::new(&install_path).is_dir();
            if !available && system::volume_available(&install_path) {
                continue;
            }
            let expected_key = format!("uplay install {sub}");
            let matched = uninstall
                .iter()
                .find(|u| u.key.eq_ignore_ascii_case(&expected_key));
            let name = matched
                .map(|u| u.display_name.trim().to_string())
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    Path::new(&install_path)
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                })
                .unwrap_or_default();
            let icon_path = matched
                .map(|u| u.display_icon.trim().to_string())
                .filter(|s| !s.is_empty());
            out.push(GameEntry {
                id: format!("ubisoft:{sub}"),
                name,
                launcher: "Ubisoft Connect".to_string(),
                install_path,
                size: None,
                icon_path: icon_path.clone(),
                exe_path: icon_path,
                launch_target: Some(format!("uplay://launch/{sub}/0")),
                launch_args: Vec::new(),
                last_played: None,
                available,
                minecraft: false,
                mc_version: None,
                mc_loader: None,
                mods_path: None,
                worlds_path: None,
                resource_packs_path: None,
                shader_packs_path: None,
                screenshots_path: None,
            });
        }
    }
}

fn xml_inner_text(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}");
    let close = format!("</{tag}>");
    let start = xml.find(&open)?;
    let after_open = &xml[start + open.len()..];
    let gt = after_open.find('>')?;
    let body = &after_open[gt + 1..];
    let end = body.find(&close)?;
    let text = body[..end].trim();
    (!text.is_empty()).then(|| text.to_string())
}

fn discover_ea(out: &mut Vec<GameEntry>, watch_dirs: &mut Vec<String>) {
    for base in ["SOFTWARE\\WOW6432Node\\EA Games", "SOFTWARE\\EA Games"] {
        for sub in system::reg_list_subkeys(RegHive::LocalMachine, base) {
            let key = format!("{base}\\{sub}");
            let Some(raw_path) = system::reg_read_string(RegHive::LocalMachine, &key, "Install Dir") else {
                continue;
            };
            let install_path = clean_path(&raw_path);
            let available = Path::new(&install_path).is_dir();
            if !available && system::volume_available(&install_path) {
                continue;
            }
            let name = system::reg_read_string(RegHive::LocalMachine, &key, "DisplayName")
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| sub.clone());
            out.push(GameEntry {
                id: format!("ea:{}", normalize_key(&install_path)),
                name,
                launcher: "EA app".to_string(),
                install_path,
                size: None,
                icon_path: None,
                exe_path: None,
                launch_target: None,
                launch_args: Vec::new(),
                last_played: None,
                available,
                minecraft: false,
                mc_version: None,
                mc_loader: None,
                mods_path: None,
                worlds_path: None,
                resource_packs_path: None,
                shader_packs_path: None,
                screenshots_path: None,
            });
        }
    }
    let Some(pd) = system::program_data_dir() else { return };
    let machine_ini = pd.join("EA Desktop").join("machine.ini");
    let Ok(ini_text) = fs::read_to_string(&machine_ini) else { return };
    let download_dir = ini_text.lines().find_map(|line| {
        let (k, v) = line.split_once('=')?;
        k.trim()
            .eq_ignore_ascii_case("machine.downloadinplacedir")
            .then(|| clean_path(v))
    });
    let Some(ea_dir) = download_dir.filter(|s| !s.is_empty()) else { return };
    let ea_root = PathBuf::from(&ea_dir);
    if !ea_root.is_dir() {
        return;
    }
    watch_dirs.push(ea_dir);
    let Ok(read) = fs::read_dir(&ea_root) else { return };
    for item in read.flatten() {
        let game_dir = item.path();
        if !game_dir.is_dir() {
            continue;
        }
        let manifest = game_dir.join("__Installer").join("installerdata.xml");
        let Ok(xml) = fs::read_to_string(&manifest) else { continue };
        let name = xml_inner_text(&xml, "gameTitle")
            .or_else(|| game_dir.file_name().map(|n| n.to_string_lossy().into_owned()))
            .unwrap_or_default();
        let content_id = xml_inner_text(&xml, "contentID");
        let install_path = game_dir.to_string_lossy().into_owned();
        let id = content_id
            .as_deref()
            .map(|cid| format!("ea:{cid}"))
            .unwrap_or_else(|| format!("ea:{}", normalize_key(&install_path)));
        let launch_target = content_id.map(|cid| format!("origin2://game/launch?offerIds={cid}"));
        out.push(GameEntry {
            id,
            name,
            launcher: "EA app".to_string(),
            install_path,
            size: None,
            icon_path: None,
            exe_path: None,
            launch_target,
            launch_args: Vec::new(),
            last_played: None,
            available: true,
            minecraft: false,
            mc_version: None,
            mc_loader: None,
            mods_path: None,
            worlds_path: None,
            resource_packs_path: None,
            shader_packs_path: None,
            screenshots_path: None,
        });
    }
}

fn discover_riot(uninstall: &[RegistryApp], out: &mut Vec<GameEntry>, watch_dirs: &mut Vec<String>) {
    let Some(pd) = system::program_data_dir() else { return };
    let riot_root = pd.join("Riot Games");
    if !riot_root.is_dir() {
        return;
    }
    let client_exe = fs::read_to_string(riot_root.join("RiotClientInstalls.json"))
        .ok()
        .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
        .and_then(|v| {
            v.get("rc_default")
                .or_else(|| v.get("rc_live"))
                .and_then(|x| x.as_str())
                .map(clean_path)
        });
    let meta_dir = riot_root.join("Metadata");
    if meta_dir.is_dir() {
        watch_dirs.push(meta_dir.to_string_lossy().into_owned());
        if let Ok(read) = fs::read_dir(&meta_dir) {
            for item in read.flatten() {
                let prod_dir = item.path();
                if !prod_dir.is_dir() {
                    continue;
                }
                let prod_key = item.file_name().to_string_lossy().into_owned();
                if prod_key.eq_ignore_ascii_case("Riot Client") {
                    continue;
                }
                let Ok(files) = fs::read_dir(&prod_dir) else { continue };
                let yaml = files.flatten().map(|f| f.path()).find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.ends_with(".product_settings.yaml"))
                });
                let Some(yaml_path) = yaml else { continue };
                let Ok(text) = fs::read_to_string(&yaml_path) else { continue };
                let install_path = text.lines().find_map(|line| {
                    let trimmed = line.trim();
                    let val = trimmed.strip_prefix("product_install_full_path:")?;
                    let cleaned = clean_path(val.trim().trim_matches('"'));
                    (!cleaned.is_empty()).then_some(cleaned)
                });
                let Some(install_path) = install_path else { continue };
                let available = Path::new(&install_path).is_dir();
                if !available && system::volume_available(&install_path) {
                    continue;
                }
                let product_id = prod_key.split('.').next().unwrap_or(&prod_key).to_string();
                let matched = uninstall.iter().find(|u| {
                    u.uninstall_string
                        .to_ascii_lowercase()
                        .contains(&format!("--uninstall-product={}", product_id.to_ascii_lowercase()))
                });
                let name = matched
                    .map(|u| u.display_name.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        Path::new(&install_path)
                            .file_name()
                            .map(|n| n.to_string_lossy().into_owned())
                    })
                    .unwrap_or_else(|| product_id.clone());
                let icon_path = matched
                    .map(|u| u.display_icon.trim().to_string())
                    .filter(|s| !s.is_empty());
                let (launch_target, launch_args) = match &client_exe {
                    Some(exe) => (
                        Some(exe.clone()),
                        vec![
                            format!("--launch-product={product_id}"),
                            "--launch-patchline=live".to_string(),
                        ],
                    ),
                    None => (None, Vec::new()),
                };
                out.push(GameEntry {
                    id: format!("riot:{}", product_id.to_ascii_lowercase()),
                    name,
                    launcher: "Riot Games".to_string(),
                    install_path,
                    size: None,
                    icon_path: icon_path.clone(),
                    exe_path: icon_path,
                    launch_target,
                    launch_args,
                    last_played: None,
                    available,
                    minecraft: false,
                    mc_version: None,
                    mc_loader: None,
                    mods_path: None,
                    worlds_path: None,
                    resource_packs_path: None,
                    shader_packs_path: None,
                    screenshots_path: None,
                });
            }
        }
    }
}

fn dir_if_exists(base: &Path, name: &str) -> Option<String> {
    let p = base.join(name);
    p.is_dir().then(|| p.to_string_lossy().into_owned())
}

fn discover_minecraft(
    uninstall: &[RegistryApp],
    out: &mut Vec<GameEntry>,
    watch_dirs: &mut Vec<String>,
) -> BedrockStatus {
    let mut bedrock = BedrockStatus::default();
    let roaming = dirs::config_dir();
    let local = dirs::data_local_dir();

    if let Some(roam) = &roaming {
        let dot_mc = roam.join(".minecraft");
        if dot_mc.is_dir()
            && (dot_mc.join("versions").is_dir()
                || dot_mc.join("saves").is_dir()
                || dot_mc.join("mods").is_dir()
                || dot_mc.join("launcher_profiles.json").is_file())
        {
            watch_dirs.push(dot_mc.to_string_lossy().into_owned());
            let mc_launcher = system::resolve_package_family_name("Microsoft.4297127D64EC6")
                .map(|pfn| format!("shell:AppsFolder\\{pfn}!Minecraft"));
            let mc_icon = system::resolve_package_root("Microsoft.4297127D64EC6").and_then(|root| {
                ["GraphicsLogo.png", "StoreLogo.png", "SmallLogo.png"]
                    .into_iter()
                    .find_map(|name| {
                        let p = root.join(name);
                        p.is_file().then(|| p.to_string_lossy().into_owned())
                    })
            });
            out.push(GameEntry {
                id: "mc:java".to_string(),
                name: "Minecraft: Java Edition".to_string(),
                launcher: "Minecraft".to_string(),
                install_path: dot_mc.to_string_lossy().into_owned(),
                size: None,
                icon_path: mc_icon,
                exe_path: None,
                launch_target: mc_launcher,
                launch_args: Vec::new(),
                last_played: None,
                available: true,
                minecraft: true,
                mc_version: None,
                mc_loader: None,
                mods_path: dir_if_exists(&dot_mc, "mods"),
                worlds_path: dir_if_exists(&dot_mc, "saves"),
                resource_packs_path: dir_if_exists(&dot_mc, "resourcepacks"),
                shader_packs_path: dir_if_exists(&dot_mc, "shaderpacks"),
                screenshots_path: dir_if_exists(&dot_mc, "screenshots"),
            });
        }

        let gdk_root = roam.join("Minecraft Bedrock");
        let (gdk_base, gdk_worlds, gdk_res, gdk_shots) = detect_bedrock_gdk(&gdk_root);
        if let Some(base) = gdk_base {
            bedrock.gdk_found = true;
            bedrock.gdk_path = Some(base.clone());
            watch_dirs.push(base.clone());
            attach_or_add_bedrock(out, "mc:bedrock:gdk", base, gdk_worlds, gdk_res, gdk_shots);
        }
    }

    if let Some(loc) = &local {
        let uwp_mojang = loc
            .join("Packages")
            .join("Microsoft.MinecraftUWP_8wekyb3d8bbwe")
            .join("LocalState")
            .join("games")
            .join("com.mojang");
        if uwp_mojang.is_dir()
            && (uwp_mojang.join("minecraftWorlds").is_dir()
                || uwp_mojang.join("resource_packs").is_dir()
                || uwp_mojang.join("behavior_packs").is_dir())
        {
            let base = uwp_mojang.to_string_lossy().into_owned();
            bedrock.uwp_found = true;
            bedrock.uwp_path = Some(base.clone());
            watch_dirs.push(base.clone());
            let worlds = dir_if_exists(&uwp_mojang, "minecraftWorlds");
            let res = dir_if_exists(&uwp_mojang, "resource_packs")
                .or_else(|| dir_if_exists(&uwp_mojang, "development_resource_packs"));
            let shots = dir_if_exists(&uwp_mojang, "Screenshots");
            if !bedrock.gdk_found {
                attach_or_add_bedrock(out, "mc:bedrock:uwp", base, worlds, res, shots);
            }
        }
    }

    if let Some(roam) = &roaming {
        discover_mmc_family(
            "Prism Launcher",
            "prism",
            &roam.join("PrismLauncher"),
            "prismlauncher.cfg",
            "prismlauncher.exe",
            uninstall,
            out,
            watch_dirs,
        );
        discover_mmc_family(
            "MultiMC",
            "multimc",
            &roam.join("MultiMC"),
            "multimc.cfg",
            "multimc.exe",
            uninstall,
            out,
            watch_dirs,
        );
        discover_modrinth(roam, out, watch_dirs);
    }
    discover_curseforge(roaming.as_deref(), local.as_deref(), out, watch_dirs);

    bedrock
}

fn detect_bedrock_gdk(gdk_root: &Path) -> (Option<String>, Option<String>, Option<String>, Option<String>) {
    if !gdk_root.is_dir() {
        return (None, None, None, None);
    }
    let users_dir = gdk_root.join("Users");
    let mut worlds: Option<String> = None;
    let mut resource_packs: Option<String> = None;
    let mut screenshots: Option<String> = None;
    let mut primary_mojang: Option<PathBuf> = None;
    let shared_mojang = users_dir.join("Shared").join("games").join("com.mojang");

    if users_dir.is_dir() {
        if let Ok(read) = fs::read_dir(&users_dir) {
            for item in read.flatten() {
                let p = item.path();
                if !p.is_dir() {
                    continue;
                }
                let name = item.file_name().to_string_lossy().into_owned();
                if name.eq_ignore_ascii_case("Shared") {
                    continue;
                }
                let mojang = p.join("games").join("com.mojang");
                if mojang.is_dir() {
                    if primary_mojang.is_none() {
                        primary_mojang = Some(mojang.clone());
                    }
                    if worlds.is_none() {
                        worlds = dir_if_exists(&mojang, "minecraftWorlds");
                    }
                    if resource_packs.is_none() {
                        resource_packs = dir_if_exists(&mojang, "resource_packs");
                    }
                    if screenshots.is_none() {
                        screenshots = dir_if_exists(&mojang, "Screenshots");
                    }
                }
            }
        }
    }
    if shared_mojang.is_dir() {
        if primary_mojang.is_none() {
            primary_mojang = Some(shared_mojang.clone());
        }
        if worlds.is_none() {
            worlds = dir_if_exists(&shared_mojang, "minecraftWorlds");
        }
        if resource_packs.is_none() {
            resource_packs = dir_if_exists(&shared_mojang, "resource_packs")
                .or_else(|| dir_if_exists(&shared_mojang, "development_resource_packs"));
        }
    }
    if worlds.is_none() && resource_packs.is_none() {
        return (None, None, None, None);
    }
    let base = primary_mojang.map(|p| p.to_string_lossy().into_owned());
    (base, worlds, resource_packs, screenshots)
}

fn attach_or_add_bedrock(
    out: &mut Vec<GameEntry>,
    id: &str,
    base: String,
    worlds: Option<String>,
    resource_packs: Option<String>,
    screenshots: Option<String>,
) {
    if let Some(xbox_mc) = out
        .iter_mut()
        .find(|g| g.id.eq_ignore_ascii_case("xbox:Microsoft.MinecraftUWP"))
    {
        xbox_mc.minecraft = true;
        xbox_mc.worlds_path = worlds;
        xbox_mc.resource_packs_path = resource_packs;
        xbox_mc.screenshots_path = screenshots;
        return;
    }
    let launch_target = system::resolve_package_family_name("Microsoft.MinecraftUWP")
        .map(|pfn| format!("shell:AppsFolder\\{pfn}!Game"))
        .or_else(|| Some("minecraft://".to_string()));
    out.push(GameEntry {
        id: id.to_string(),
        name: "Minecraft: Bedrock Edition".to_string(),
        launcher: "Minecraft".to_string(),
        install_path: base,
        size: None,
        icon_path: None,
        exe_path: None,
        launch_target,
        launch_args: Vec::new(),
        last_played: None,
        available: true,
        minecraft: true,
        mc_version: None,
        mc_loader: None,
        mods_path: None,
        worlds_path: worlds,
        resource_packs_path: resource_packs,
        shader_packs_path: None,
        screenshots_path: screenshots,
    });
}

fn parse_ini_key(text: &str, target: &str) -> Option<String> {
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with('[') {
            continue;
        }
        if let Some((k, v)) = trimmed.split_once('=') {
            if k.trim().eq_ignore_ascii_case(target) {
                let val = v.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn parse_mmc_pack(json_text: &str) -> (Option<String>, Option<String>) {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_text) else {
        return (None, None);
    };
    let Some(comps) = val.get("components").and_then(|c| c.as_array()) else {
        return (None, None);
    };
    let mut mc_version = None;
    let mut loader = None;
    for comp in comps {
        let uid = comp.get("uid").and_then(|u| u.as_str()).unwrap_or_default();
        let ver = comp.get("version").and_then(|v| v.as_str()).unwrap_or_default();
        if uid == "net.minecraft" && !ver.is_empty() {
            mc_version = Some(ver.to_string());
        } else if uid == "net.fabricmc.fabric-loader" {
            loader = Some("Fabric".to_string());
        } else if uid == "org.quiltmc.quilt-loader" {
            loader = Some("Quilt".to_string());
        } else if uid == "net.neoforged" {
            loader = Some("NeoForge".to_string());
        } else if uid == "net.minecraftforge" {
            loader = Some("Forge".to_string());
        }
    }
    (mc_version, loader)
}

fn parse_mmc_instance(
    launcher_name: &str,
    id_prefix: &str,
    instance_dir: &Path,
    launcher_exe: Option<&str>,
) -> Option<GameEntry> {
    let cfg_text = fs::read_to_string(instance_dir.join("instance.cfg")).ok()?;
    let dir_name = instance_dir.file_name()?.to_string_lossy().into_owned();
    let name = parse_ini_key(&cfg_text, "name").unwrap_or_else(|| dir_name.clone());
    let last_played = parse_ini_key(&cfg_text, "lastLaunchTime")
        .and_then(|s| s.parse::<i64>().ok())
        .filter(|&ms| ms > 0)
        .map(|ms| if ms > 10_000_000_000 { ms / 1000 } else { ms });
    let (mc_version, mc_loader) = fs::read_to_string(instance_dir.join("mmc-pack.json"))
        .ok()
        .map(|t| parse_mmc_pack(&t))
        .unwrap_or((None, None));
    let mc_root = if instance_dir.join(".minecraft").is_dir() {
        instance_dir.join(".minecraft")
    } else if instance_dir.join("minecraft").is_dir() {
        instance_dir.join("minecraft")
    } else {
        instance_dir.to_path_buf()
    };
    let (launch_target, launch_args) = match launcher_exe {
        Some(exe) => (
            Some(exe.to_string()),
            vec!["--launch".to_string(), dir_name.clone()],
        ),
        None => (None, Vec::new()),
    };
    Some(GameEntry {
        id: format!("{id_prefix}:{dir_name}"),
        name,
        launcher: launcher_name.to_string(),
        install_path: mc_root.to_string_lossy().into_owned(),
        size: None,
        icon_path: None,
        exe_path: launcher_exe.map(str::to_string),
        launch_target,
        launch_args,
        last_played,
        available: true,
        minecraft: true,
        mc_version,
        mc_loader,
        mods_path: dir_if_exists(&mc_root, "mods"),
        worlds_path: dir_if_exists(&mc_root, "saves"),
        resource_packs_path: dir_if_exists(&mc_root, "resourcepacks"),
        shader_packs_path: dir_if_exists(&mc_root, "shaderpacks"),
        screenshots_path: dir_if_exists(&mc_root, "screenshots"),
    })
}

fn discover_mmc_family(
    launcher_name: &str,
    id_prefix: &str,
    config_root: &Path,
    cfg_file: &str,
    exe_name: &str,
    uninstall: &[RegistryApp],
    out: &mut Vec<GameEntry>,
    watch_dirs: &mut Vec<String>,
) {
    let launcher_exe = uninstall.iter().find_map(|u| {
        if !u.display_name.to_ascii_lowercase().contains(&launcher_name.to_ascii_lowercase()) {
            return None;
        }
        let loc = clean_path(&u.install_location);
        let exe = Path::new(&loc).join(exe_name);
        if exe.is_file() {
            return Some(exe.to_string_lossy().into_owned());
        }
        let icon = clean_path(u.display_icon.split(',').next().unwrap_or_default());
        Path::new(&icon).is_file().then_some(icon)
    });
    let mut roots = Vec::new();
    if config_root.is_dir() {
        roots.push(config_root.to_path_buf());
    }
    if let Some(exe) = &launcher_exe {
        if let Some(parent) = Path::new(exe).parent() {
            if parent.join(cfg_file).is_file() && !roots.iter().any(|r| r == parent) {
                roots.push(parent.to_path_buf());
            }
        }
    }
    for root in roots {
        let cfg_text = fs::read_to_string(root.join(cfg_file)).unwrap_or_default();
        let instances_dir = parse_ini_key(&cfg_text, "InstanceDir")
            .map(|raw| {
                let p = PathBuf::from(clean_path(&raw));
                if p.is_absolute() { p } else { root.join(p) }
            })
            .unwrap_or_else(|| root.join("instances"));
        if !instances_dir.is_dir() {
            continue;
        }
        watch_dirs.push(instances_dir.to_string_lossy().into_owned());
        let Ok(read) = fs::read_dir(&instances_dir) else { continue };
        for item in read.flatten() {
            let p = item.path();
            if !p.is_dir() {
                continue;
            }
            if let Some(entry) = parse_mmc_instance(launcher_name, id_prefix, &p, launcher_exe.as_deref()) {
                out.push(entry);
            }
        }
    }
}

fn parse_curseforge_instance(json_text: &str, dir: &Path) -> Option<GameEntry> {
    let val: serde_json::Value = serde_json::from_str(json_text).ok()?;
    let dir_name = dir.file_name()?.to_string_lossy().into_owned();
    let name = val
        .get("name")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&dir_name)
        .to_string();
    let mc_version = val
        .get("baseModLoader")
        .and_then(|b| b.get("minecraftVersion"))
        .and_then(|v| v.as_str())
        .or_else(|| val.get("gameVersion").and_then(|v| v.as_str()))
        .map(str::to_string);
    let mc_loader = val
        .get("baseModLoader")
        .and_then(|b| b.get("name"))
        .and_then(|v| v.as_str())
        .map(|s| {
            let l = s.to_ascii_lowercase();
            if l.contains("neoforge") {
                "NeoForge".to_string()
            } else if l.contains("fabric") {
                "Fabric".to_string()
            } else if l.contains("quilt") {
                "Quilt".to_string()
            } else if l.contains("forge") {
                "Forge".to_string()
            } else {
                s.to_string()
            }
        });
    Some(GameEntry {
        id: format!("curseforge:{dir_name}"),
        name,
        launcher: "CurseForge".to_string(),
        install_path: dir.to_string_lossy().into_owned(),
        size: None,
        icon_path: None,
        exe_path: None,
        launch_target: None,
        launch_args: Vec::new(),
        last_played: None,
        available: true,
        minecraft: true,
        mc_version,
        mc_loader,
        mods_path: dir_if_exists(dir, "mods"),
        worlds_path: dir_if_exists(dir, "saves"),
        resource_packs_path: dir_if_exists(dir, "resourcepacks"),
        shader_packs_path: dir_if_exists(dir, "shaderpacks"),
        screenshots_path: dir_if_exists(dir, "screenshots"),
    })
}

fn discover_curseforge(
    roaming: Option<&Path>,
    local: Option<&Path>,
    out: &mut Vec<GameEntry>,
    watch_dirs: &mut Vec<String>,
) {
    let mut mc_roots: Vec<PathBuf> = Vec::new();
    let cfg_candidates = [
        roaming.map(|r| r.join("CurseForge").join("agent").join("GameInstances").join("GameInstance.json")),
        local.map(|l| l.join("Overwolf").join("Extensions")),
    ];
    if let Some(Some(p)) = cfg_candidates.first() {
        if let Ok(text) = fs::read_to_string(p) {
            if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                if let Some(dir) = val.get("minecraftInstanceDir").and_then(|v| v.as_str()) {
                    let p = PathBuf::from(clean_path(dir));
                    if p.is_dir() {
                        mc_roots.push(p);
                    }
                }
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        let def = home.join("curseforge").join("minecraft");
        if def.is_dir() && !mc_roots.iter().any(|r| r == &def) {
            mc_roots.push(def);
        }
    }
    for root in mc_roots {
        let inst_dir = root.join("Instances");
        if !inst_dir.is_dir() {
            continue;
        }
        watch_dirs.push(inst_dir.to_string_lossy().into_owned());
        let Ok(read) = fs::read_dir(&inst_dir) else { continue };
        for item in read.flatten() {
            let p = item.path();
            if !p.is_dir() {
                continue;
            }
            let Ok(text) = fs::read_to_string(p.join("minecraftinstance.json")) else { continue };
            if let Some(entry) = parse_curseforge_instance(&text, &p) {
                out.push(entry);
            }
        }
    }
}

fn discover_modrinth(roaming: &Path, out: &mut Vec<GameEntry>, watch_dirs: &mut Vec<String>) {
    for folder in ["ModrinthApp", "com.modrinth.theseus"] {
        let base = roaming.join(folder);
        if !base.is_dir() {
            continue;
        }
        let custom_dir = fs::read_to_string(base.join("settings.json"))
            .ok()
            .and_then(|t| serde_json::from_str::<serde_json::Value>(&t).ok())
            .and_then(|v| {
                v.get("loaded_config_dir")
                    .or_else(|| v.get("custom_dir"))
                    .and_then(|x| x.as_str())
                    .map(|s| PathBuf::from(clean_path(s)))
            });
        let profiles_dir = custom_dir.unwrap_or(base).join("profiles");
        if !profiles_dir.is_dir() {
            continue;
        }
        watch_dirs.push(profiles_dir.to_string_lossy().into_owned());
        let Ok(read) = fs::read_dir(&profiles_dir) else { continue };
        for item in read.flatten() {
            let p = item.path();
            if !p.is_dir() {
                continue;
            }
            let dir_name = item.file_name().to_string_lossy().into_owned();
            let mut name = dir_name.clone();
            let mut mc_version = None;
            let mut mc_loader = None;
            let mut icon_path = None;
            if let Ok(text) = fs::read_to_string(p.join("profile.json")) {
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&text) {
                    if let Some(n) = val.get("name").and_then(|v| v.as_str()).filter(|s| !s.is_empty()) {
                        name = n.to_string();
                    }
                    mc_version = val
                        .get("game_version")
                        .and_then(|v| v.as_str())
                        .map(str::to_string);
                    mc_loader = val
                        .get("loader")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.eq_ignore_ascii_case("vanilla"))
                        .map(|s| {
                            let mut c = s.chars();
                            match c.next() {
                                Some(first) => first.to_uppercase().collect::<String>() + c.as_str(),
                                None => String::new(),
                            }
                        });
                    icon_path = val
                        .get("icon_path")
                        .and_then(|v| v.as_str())
                        .map(clean_path)
                        .filter(|s| Path::new(s).is_file());
                }
            } else if dir_if_exists(&p, "mods").is_none()
                && dir_if_exists(&p, "saves").is_none()
                && dir_if_exists(&p, "resourcepacks").is_none()
            {
                continue;
            }
            out.push(GameEntry {
                id: format!("modrinth:{dir_name}"),
                name,
                launcher: "Modrinth".to_string(),
                install_path: p.to_string_lossy().into_owned(),
                size: None,
                icon_path,
                exe_path: None,
                launch_target: None,
                launch_args: Vec::new(),
                last_played: None,
                available: true,
                minecraft: true,
                mc_version,
                mc_loader,
                mods_path: dir_if_exists(&p, "mods"),
                worlds_path: dir_if_exists(&p, "saves"),
                resource_packs_path: dir_if_exists(&p, "resourcepacks"),
                shader_packs_path: dir_if_exists(&p, "shaderpacks"),
                screenshots_path: dir_if_exists(&p, "screenshots"),
            });
        }
    }
}

fn classify_uninstall_launcher(entry: &RegistryApp) -> Option<(&'static str, Option<String>)> {
    let key_lower = entry.key.to_ascii_lowercase();
    let uninst = entry.uninstall_string.to_ascii_lowercase();
    if let Some(appid) = entry.key.strip_prefix("Steam App ") {
        let id = appid.trim();
        if !id.is_empty() && id.chars().all(|c| c.is_ascii_digit()) {
            return Some(("Steam", Some(format!("steam://rungameid/{id}"))));
        }
    }
    if let Some(uid) = key_lower.strip_prefix("uplay install ") {
        let id = uid.trim();
        if !id.is_empty() {
            return Some(("Ubisoft Connect", Some(format!("uplay://launch/{id}/0"))));
        }
    }
    if uninst.contains("blizzard uninstaller.exe") && uninst.contains("--uid=") {
        if let Some(after) = uninst.split("--uid=").nth(1) {
            let uid = after.split_whitespace().next().unwrap_or_default().trim_matches('"');
            if !uid.is_empty() && uid != "battle.net" && uid != "agent" {
                return Some(("Battle.net", Some(format!("battlenet://{}", uid.to_ascii_uppercase()))));
            }
        }
    }
    if uninst.contains("riotclientservices.exe") && uninst.contains("--uninstall-product=") {
        return Some(("Riot Games", None));
    }
    if key_lower.ends_with("_is1") && entry.url_info_about.to_ascii_lowercase().contains("gog.com") {
        return Some(("GOG Galaxy", None));
    }
    None
}

fn discover_uninstall_fallback(uninstall: &[RegistryApp], out: &mut Vec<GameEntry>) {
    let existing_paths: HashSet<String> = out.iter().map(|g| normalize_key(&g.install_path)).collect();
    for entry in uninstall {
        if is_launcher_or_redist_name(&entry.display_name) {
            continue;
        }
        let Some((launcher, launch_target)) = classify_uninstall_launcher(entry) else {
            continue;
        };
        let install_path = clean_path(&entry.install_location);
        if install_path.is_empty() || existing_paths.contains(&normalize_key(&install_path)) {
            continue;
        }
        let available = Path::new(&install_path).is_dir();
        if !available && system::volume_available(&install_path) {
            continue;
        }
        let icon = (!entry.display_icon.trim().is_empty()).then(|| entry.display_icon.trim().to_string());
        out.push(GameEntry {
            id: format!("reg:{}", entry.key.to_ascii_lowercase()),
            name: entry.display_name.trim().to_string(),
            launcher: launcher.to_string(),
            install_path,
            size: None,
            icon_path: icon.clone(),
            exe_path: icon,
            launch_target,
            launch_args: Vec::new(),
            last_played: None,
            available,
            minecraft: false,
            mc_version: None,
            mc_loader: None,
            mods_path: None,
            worlds_path: None,
            resource_packs_path: None,
            shader_packs_path: None,
            screenshots_path: None,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lynko-games-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    #[test]
    fn parses_steam_vdf_and_acf_and_filters_redist_only() {
        let dir = temp_dir("steam");
        let steam_dir = dir.join("Steam");
        let lib2 = dir.join("Lib2");
        let _ = fs::create_dir_all(steam_dir.join("steamapps").join("common").join("AlphaGame"));
        let _ = fs::create_dir_all(
            steam_dir
                .join("steamapps")
                .join("common")
                .join("SharedRedist")
                .join("_CommonRedist"),
        );
        let _ = fs::create_dir_all(lib2.join("steamapps"));

        let vdf = format!(
            "\"libraryfolders\"\n{{\n\"0\" {{ \"path\" \"{}\" }}\n\"1\" {{ \"path\" \"{}\" }}\n}}",
            steam_dir.to_string_lossy().replace('\\', "\\\\"),
            lib2.to_string_lossy().replace('\\', "\\\\")
        );
        let libs = steam_libraries_from_vdf(&steam_dir, &vdf);
        assert_eq!(libs.len(), 2);

        let game_acf = r#"
        "AppState" {
            "appid" "12345"
            "name" "Alpha Game"
            "StateFlags" "4"
            "installdir" "AlphaGame"
            "LastPlayed" "1750000000"
            "SizeOnDisk" "2048000"
        }
        "#;
        let parsed = parse_steam_acf(game_acf, &steam_dir.join("steamapps"), &steam_dir);
        assert!(parsed.is_some());
        let g = parsed.unwrap_or_else(|| panic!("missing parsed steam game"));
        assert_eq!(g.id, "steam:12345");
        assert_eq!(g.name, "Alpha Game");
        assert_eq!(g.size, Some(2_048_000));
        assert_eq!(g.last_played, Some(1_750_000_000));
        assert_eq!(g.launch_target.as_deref(), Some("steam://rungameid/12345"));

        let redist_acf = r#"
        "AppState" {
            "appid" "228980"
            "name" "Shared Redist"
            "StateFlags" "4"
            "installdir" "SharedRedist"
        }
        "#;
        assert!(parse_steam_acf(redist_acf, &steam_dir.join("steamapps"), &steam_dir).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_epic_item_and_skips_non_games() {
        let dir = temp_dir("epic");
        let game_dir = dir.join("SampleEpic");
        let _ = fs::create_dir_all(&game_dir);
        let _ = fs::write(game_dir.join("run.exe"), b"MZ");

        let item = serde_json::json!({
            "DisplayName": "Sample Epic",
            "AppName": "SampleApp",
            "CatalogNamespace": "ns1",
            "CatalogItemId": "cat1",
            "InstallLocation": game_dir.to_string_lossy(),
            "LaunchExecutable": "run.exe",
            "InstallSize": 999999u64,
            "bIsIncompleteInstall": false,
            "AppCategories": ["public", "games"]
        })
        .to_string();
        let g = parse_epic_item(&item).unwrap_or_else(|| panic!("expected epic game"));
        assert_eq!(g.launcher, "Epic Games");
        assert_eq!(g.size, Some(999_999));
        assert!(g.exe_path.is_some());
        assert_eq!(
            g.launch_target.as_deref(),
            Some("com.epicgames.launcher://apps/ns1%3Acat1%3ASampleApp?action=launch&silent=true")
        );

        let engine_item = serde_json::json!({
            "DisplayName": "Engine Tool",
            "AppName": "UE",
            "InstallLocation": game_dir.to_string_lossy(),
            "AppCategories": ["engines"]
        })
        .to_string();
        assert!(parse_epic_item(&engine_item).is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_xbox_gaming_root_and_config_xml() {
        let mut bytes = b"RGBX\x01\x00\x00\x00".to_vec();
        for u in "XboxGames\0".encode_utf16() {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(parse_gaming_root(&bytes).as_deref(), Some("XboxGames"));

        let dir = temp_dir("xbox");
        let content = dir.join("Content");
        let _ = fs::create_dir_all(&content);
        let _ = fs::write(content.join("Game.exe"), b"MZ");
        let _ = fs::write(content.join("Logo.png"), b"PNG");
        let xml = r#"
        <?xml version="1.0" encoding="utf-8"?>
        <Game configVersion="1">
          <!-- <ShellVisuals DefaultDisplayName="CommentedOut"/> -->
          <Identity Name="Test.SampleTitle" Publisher="CN=Test" Version="1.0.0.0"/>
          <ExecutableList><Executable Name="Game.exe" Id="Game"/></ExecutableList>
          <ShellVisuals DefaultDisplayName="Sample Title" Square150x150Logo="Logo.png"/>
        </Game>
        "#;
        let g = parse_xbox_game_config(xml, &dir, &content).unwrap_or_else(|| panic!("expected xbox game"));
        assert_eq!(g.id, "xbox:Test.SampleTitle");
        assert_eq!(g.name, "Sample Title");
        assert!(g.icon_path.is_some());
        assert!(g.exe_path.is_some());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parses_battlenet_protobuf_and_mc_instances_and_disconnected_drives() {
        fn pb_str(field: u8, s: &str) -> Vec<u8> {
            let mut v = vec![(field << 3) | 2, s.len() as u8];
            v.extend_from_slice(s.as_bytes());
            v
        }
        let settings = pb_str(1, "D:/Games/TestProd");
        let mut prod = Vec::new();
        prod.extend(pb_str(1, "tp1"));
        prod.extend(pb_str(2, "TP1"));
        prod.push((3 << 3) | 2);
        prod.push(settings.len() as u8);
        prod.extend(settings);
        let mut db = vec![(1 << 3) | 2, prod.len() as u8];
        db.extend(prod);
        let parsed = parse_battlenet_product_db(&db);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].uid, "tp1");
        assert_eq!(parsed[0].product_code, "TP1");
        assert_eq!(parsed[0].install_path, "D:/Games/TestProd");

        let dir = temp_dir("mc");
        let inst = dir.join("MyPack");
        let mc = inst.join(".minecraft");
        let _ = fs::create_dir_all(mc.join("mods"));
        let _ = fs::create_dir_all(mc.join("saves"));
        let _ = fs::write(
            inst.join("instance.cfg"),
            "name=Custom Modpack\nlastLaunchTime=1750000000000\n",
        );
        let _ = fs::write(
            inst.join("mmc-pack.json"),
            r#"{"components":[{"uid":"net.minecraft","version":"1.21.4"},{"uid":"net.fabricmc.fabric-loader","version":"0.16.0"}]}"#,
        );
        let g = parse_mmc_instance("Prism Launcher", "prism", &inst, None)
            .unwrap_or_else(|| panic!("expected prism instance"));
        assert_eq!(g.name, "Custom Modpack");
        assert_eq!(g.mc_version.as_deref(), Some("1.21.4"));
        assert_eq!(g.mc_loader.as_deref(), Some("Fabric"));
        assert_eq!(g.last_played, Some(1_750_000_000));
        assert!(g.mods_path.is_some());
        assert!(g.worlds_path.is_some());
        assert!(g.shader_packs_path.is_none());

        let old = vec![g];
        let mut cur = Vec::new();
        preserve_disconnected(&old, &mut cur, &HashSet::new(), |_| false);
        assert_eq!(cur.len(), 1);
        assert!(!cur[0].available);

        let mut cur2 = Vec::new();
        preserve_disconnected(&old, &mut cur2, &HashSet::new(), |_| true);
        assert!(cur2.is_empty());

        let mod_root = dir.join("ModdedGame");
        let _ = fs::create_dir_all(mod_root.join("BepInEx").join("plugins"));
        assert!(detect_mods_folder(&mod_root).is_some());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn live_discovery_is_read_only_and_fast() {
        let start = Instant::now();
        let found = discover(&[]);
        let cold = start.elapsed();
        assert!(cold < Duration::from_secs(5), "cold took {cold:?}");
        assert!(!found.games.is_empty());
        assert!(found.games.iter().all(|g| !g.name.is_empty() && !g.install_path.is_empty()));
        let start_warm = Instant::now();
        let found2 = discover(&found.games);
        let warm = start_warm.elapsed();
        assert_eq!(found.games.len(), found2.games.len());
        assert!(warm < Duration::from_secs(5), "warm took {warm:?}");
        if let Some(first_art) = found.games.iter().find(|g| g.icon_path.is_some()) {
            system::prepare_thread();
            let pic = system::game_art(first_art.icon_path.as_deref(), first_art.exe_path.as_deref(), 64);
            assert!(pic.as_ref().is_some_and(|p| p.width == 64 && p.height == 64));
        }
    }
}
