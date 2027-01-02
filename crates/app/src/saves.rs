use crate::archive::{JobControl, ZipProgress};
use crate::games::GameEntry;
use crate::settings;
use crate::system;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const SAVES_FILE: &str = "game_saves.json";
const COPY_BUF: usize = 256 * 1024;

const MOD_BACKUP_DIRS: [&str; 25] = [
    "BepInEx",
    "MelonLoader",
    "Doorstop",
    "SMAPI",
    "Red4ext",
    "r6\\scripts",
    "r6\\tweaks",
    "archive\\pc\\mod",
    "mods",
    "Mods",
    "Mod",
    "AddOns",
    "addons",
    "Plugins",
    "plugins",
    "UserData\\Mods",
    "Content\\Paks\\~mods",
    "Packages\\Community",
    "Data\\Mods",
    "Data\\SKSE",
    "SKSE",
    "bin\\x64\\plugins",
    "shaderpacks",
    "resourcepacks",
    "config",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SaveConfidence {
    Certain,
    Probable,
    Confirmed,
    Manual,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SaveFolder {
    pub path: String,
    pub confidence: SaveConfidence,
    pub method: String,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GameSavePrefs {
    #[serde(default)]
    pub confirmed: Vec<String>,
    #[serde(default)]
    pub removed: Vec<String>,
    #[serde(default)]
    pub manual: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct GameSaveStore {
    #[serde(default)]
    pub games: BTreeMap<String, GameSavePrefs>,
}

impl GameSaveStore {
    pub fn load() -> Self {
        settings::home()
            .and_then(|folder| fs::read_to_string(folder.join(SAVES_FILE)).ok())
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let Some(folder) = settings::home() else { return };
        let Ok(text) = serde_json::to_string_pretty(self) else { return };
        let _ = fs::create_dir_all(&folder);
        let fresh = folder.join("game_saves.new");
        if fs::write(&fresh, text).is_ok() {
            let _ = fs::rename(fresh, folder.join(SAVES_FILE));
        }
    }

    pub fn prefs_for(&self, game_id: &str) -> GameSavePrefs {
        self.games.get(game_id).cloned().unwrap_or_default()
    }

    pub fn confirm_local(&mut self, game_id: &str, path: &str) {
        let norm = norm_path(path);
        let entry = self.games.entry(game_id.to_string()).or_default();
        entry.removed.retain(|p| norm_path(p) != norm);
        if !entry.confirmed.iter().any(|p| norm_path(p) == norm) {
            entry.confirmed.push(clean_path(path));
        }
    }

    pub fn remove_local(&mut self, game_id: &str, path: &str) {
        let norm = norm_path(path);
        let entry = self.games.entry(game_id.to_string()).or_default();
        let was_manual = entry.manual.iter().any(|p| norm_path(p) == norm);
        entry.manual.retain(|p| norm_path(p) != norm);
        entry.confirmed.retain(|p| norm_path(p) != norm);
        if !was_manual && !entry.removed.iter().any(|p| norm_path(p) == norm) {
            entry.removed.push(clean_path(path));
        }
    }

    pub fn add_manual_local(&mut self, game_id: &str, path: &str) {
        let clean = clean_path(path);
        let norm = norm_path(&clean);
        if norm.is_empty() {
            return;
        }
        let entry = self.games.entry(game_id.to_string()).or_default();
        entry.removed.retain(|p| norm_path(p) != norm);
        if !entry.manual.iter().any(|p| norm_path(p) == norm) {
            entry.manual.push(clean);
        }
    }

    pub fn save_async(&self) {
        let snapshot = self.clone();
        std::thread::spawn(move || snapshot.save());
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BackupKind {
    Saves,
    Mods,
}

impl BackupKind {
    pub fn dir_name(self) -> &'static str {
        match self {
            Self::Saves => "saves",
            Self::Mods => "mods",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupSlot {
    pub slot: String,
    pub original_path: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackupManifest {
    pub game_id: String,
    pub game_name: String,
    pub kind: BackupKind,
    pub created_unix: i64,
    pub total_bytes: u64,
    pub total_files: usize,
    pub sources: Vec<BackupSlot>,
}

#[derive(Clone, Debug)]
pub struct BackupRecord {
    pub dir: PathBuf,
    pub manifest: BackupManifest,
}

#[derive(Clone, Debug, Default)]
pub struct BackupOutcome {
    pub path: Option<String>,
    pub files: usize,
    pub bytes: u64,
    pub skipped: Vec<String>,
    pub cancelled: bool,
    pub error: Option<String>,
}

#[derive(Debug, Clone)]
struct Nested {
    label: &'static str,
    path: PathBuf,
    name: String,
}

pub struct SaveSearchRoots {
    nested: std::sync::OnceLock<Vec<Nested>>,
    pub roots: Vec<(&'static str, PathBuf)>,
    pub steam_dir: Option<PathBuf>,
    pub local_app_data: Option<PathBuf>,
}

impl SaveSearchRoots {
    pub fn system_default() -> Self {
        let mut roots = Vec::new();
        if let Some(sg) = system::saved_games_dir().filter(|p| p.is_dir()) {
            roots.push(("Saved Games", sg));
        }
        if let Some(docs) = dirs::document_dir().filter(|p| p.is_dir()) {
            let my_games = docs.join("My Games");
            if my_games.is_dir() {
                roots.push(("My Games", my_games));
            }
            roots.push(("Documents", docs));
        }
        let local = dirs::data_local_dir().filter(|p| p.is_dir());
        if let Some(ref l) = local {
            roots.push(("AppData Local", l.clone()));
        }
        if let Some(ll) = system::local_low_dir().filter(|p| p.is_dir()) {
            roots.push(("AppData LocalLow", ll));
        }
        if let Some(roaming) = dirs::data_dir().filter(|p| p.is_dir()) {
            roots.push(("AppData Roaming", roaming));
        }
        Self {
            nested: Default::default(),
            roots,
            steam_dir: crate::games::steam_root_dir(),
            local_app_data: local,
        }
    }

    fn nested(&self) -> &[Nested] {
        self.nested.get_or_init(|| {
            self.roots
                .iter()
                .filter(|(label, _)| !matches!(*label, "AppData Local" | "AppData Roaming"))
                .flat_map(|(label, root)| folders_in(root).into_iter().map(move |studio| (*label, studio)))
                .filter(|(_, studio)| !is_ignored_dir_name(&folder_key(studio)))
                .flat_map(|(label, studio)| folders_in(&studio).into_iter().map(move |path| (label, path)))
                .map(|(label, path)| Nested { label, name: folder_key(&path), path })
                .collect()
        })
    }
}

fn folders_in(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .collect()
}

fn folder_key(path: &Path) -> String {
    path.file_name().map(|name| normalize_name(&name.to_string_lossy())).unwrap_or_default()
}

fn unity_identity(install: &Path) -> Option<(String, String)> {
    let data = folders_in(install)
        .into_iter()
        .find(|path| path.to_string_lossy().ends_with("_Data") && path.join("app.info").is_file())?;
    let text = fs::read_to_string(data.join("app.info")).ok()?;
    let mut lines = text.trim_start_matches('\u{feff}').lines().map(str::trim).filter(|line| !line.is_empty());
    Some((lines.next()?.to_string(), lines.next()?.to_string()))
}

fn only_logs(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else { return true };
    entries.flatten().all(|entry| {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        name.ends_with(".log") || name == "output_log.txt" || name == "unity" || name == "crashes"
    })
}

pub fn normalize_name(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if matches!(ch, '™' | '®' | '©') {
            continue;
        }
        if ch.is_alphanumeric() {
            for lower in ch.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
}

fn clean_path(raw: &str) -> String {
    let trimmed = raw.trim().trim_matches('"');
    let trimmed = if cfg!(windows) { trimmed.replace('/', "\\") } else { trimmed.to_string() };
    if trimmed.len() > 3 {
        trimmed.trim_end_matches('\\').to_string()
    } else {
        trimmed
    }
}

fn norm_path(raw: &str) -> String {
    clean_path(raw).to_ascii_lowercase()
}

fn is_ignored_dir_name(norm: &str) -> bool {
    const SKIP: [&str; 32] = [
        "microsoft",
        "windows",
        "packages",
        "temp",
        "tmp",
        "cache",
        "programs",
        "steam",
        "valve",
        "epicgameslauncher",
        "epicgames",
        "battlenet",
        "blizzardentertainment",
        "ubisoft",
        "electronicarts",
        "riotgames",
        "lynko",
        "google",
        "mozilla",
        "nvidia",
        "amd",
        "intel",
        "crashdumps",
        "d3dscache",
        "elevateddiagnostics",
        "squirreltemp",
        "mymusic",
        "mypictures",
        "myvideos",
        "mygames",
        "desktop",
        "downloads",
    ];
    norm.len() < 3 || SKIP.contains(&norm)
}

fn is_generic_company(norm: &str) -> bool {
    const GENERIC: [&str; 12] = [
        "microsoft",
        "microsoftcorporation",
        "valve",
        "valvecorporation",
        "epicgames",
        "epicgamesinc",
        "unity",
        "unitytechnologies",
        "defaultcompany",
        "unknown",
        "none",
        "company",
    ];
    norm.len() < 4 || GENERIC.contains(&norm)
}

fn is_generic_product(norm: &str) -> bool {
    const GENERIC: [&str; 10] = [
        "bootstrap",
        "bootstrapper",
        "launcher",
        "game",
        "client",
        "unrealengine",
        "unityplayer",
        "shipping",
        "win64",
        "app",
    ];
    norm.len() < 4 || GENERIC.contains(&norm)
}

fn game_match_keys(game: &GameEntry, extra_company: Option<&str>, extra_product: Option<&str>) -> (Vec<String>, Vec<String>, Vec<String>) {
    let mut game_keys = Vec::new();
    let mut subtitle_keys = Vec::new();
    let mut push_game = |raw: &str| {
        let k = normalize_name(raw);
        if k.len() >= 4 && !is_generic_product(&k) && !game_keys.contains(&k) {
            game_keys.push(k);
        }
    };
    push_game(&game.name);
    if let Some((_, tail)) = game.name.split_once(':') {
        let tk = normalize_name(tail);
        if tk.len() >= 5 && !is_generic_product(&tk) && !subtitle_keys.contains(&tk) {
            subtitle_keys.push(tk);
        }
    }
    if let Some(leaf) = Path::new(&game.install_path).file_name().and_then(|n| n.to_str()) {
        if !game.minecraft && normalize_name(leaf).len() >= 5 {
            push_game(leaf);
        }
    }
    let (pe_company, pe_product) = game
        .exe_path
        .as_deref()
        .map(system::exe_version_info)
        .unwrap_or((None, None));
    if !game.minecraft && game.worlds_path.is_none() {
        if let Some(prod) = extra_product.or(pe_product.as_deref()) {
            push_game(prod);
        }
    }

    let mut company_keys = Vec::new();
    let mut push_company = |raw: &str| {
        let k = normalize_name(raw);
        if !is_generic_company(&k) && !company_keys.contains(&k) {
            company_keys.push(k);
        }
    };
    if let Some(comp) = pe_company.as_deref() {
        push_company(comp);
    }
    if let Some(comp) = extra_company {
        push_company(comp);
    }
    (game_keys, subtitle_keys, company_keys)
}

fn key_matches_folder(folder_norm: &str, key: &str, allow_relaxed: bool) -> bool {
    if folder_norm.is_empty() || key.is_empty() {
        return false;
    }
    if folder_norm == key {
        return true;
    }
    if !allow_relaxed {
        return false;
    }
    let shorter = folder_norm.len().min(key.len());
    let longer = folder_norm.len().max(key.len());
    if shorter >= 6 && shorter * 100 >= longer * 65 {
        return folder_norm.starts_with(key) || key.starts_with(folder_norm);
    }
    false
}

fn discover_launcher_saves(
    game: &GameEntry,
    roots: &SaveSearchRoots,
    out: &mut Vec<SaveFolder>,
) {
    if let Some(worlds) = game.worlds_path.as_deref() {
        let p = Path::new(worlds);
        if p.is_dir() {
            out.push(SaveFolder {
                path: clean_path(worlds),
                confidence: SaveConfidence::Certain,
                method: "Minecraft worlds".to_string(),
            });
        }
    }

    if let Some(appid) = game.id.strip_prefix("steam:") {
        if let Some(steam_dir) = roots.steam_dir.as_deref() {
            let userdata = steam_dir.join("userdata");
            if let Ok(users) = fs::read_dir(&userdata) {
                for user in users.flatten() {
                    let user_dir = user.path();
                    if !user_dir.is_dir() {
                        continue;
                    }
                    let remote = user_dir.join(appid).join("remote");
                    if remote.is_dir() {
                        out.push(SaveFolder {
                            path: clean_path(&remote.to_string_lossy()),
                            confidence: SaveConfidence::Certain,
                            method: "Steam userdata".to_string(),
                        });
                    }
                }
            }
        }
    }

    if let Some(identity) = game.id.strip_prefix("xbox:") {
        if let Some(pfn) = system::resolve_package_family_name(identity) {
            if let Some(local) = roots.local_app_data.as_deref() {
                let pkg = local.join("Packages").join(&pfn);
                let wgs = pkg.join("SystemAppData").join("wgs");
                if wgs.is_dir() && dir_has_entries(&wgs) {
                    out.push(SaveFolder {
                        path: clean_path(&wgs.to_string_lossy()),
                        confidence: SaveConfidence::Certain,
                        method: "Xbox WGS".to_string(),
                    });
                }
            }
        }
    }

    if let Some(app_name) = game.id.strip_prefix("epic:") {
        let in_install = Path::new(&game.install_path).join("Saved").join("SaveGames");
        if in_install.is_dir() {
            out.push(SaveFolder {
                path: clean_path(&in_install.to_string_lossy()),
                confidence: SaveConfidence::Certain,
                method: "Epic save folder".to_string(),
            });
        }
        if let Some(local) = roots.local_app_data.as_deref() {
            let ue_save = local.join(app_name).join("Saved").join("SaveGames");
            if ue_save.is_dir() {
                out.push(SaveFolder {
                    path: clean_path(&ue_save.to_string_lossy()),
                    confidence: SaveConfidence::Certain,
                    method: "Epic save folder".to_string(),
                });
            }
        }
    }
}

fn dir_has_entries(dir: &Path) -> bool {
    fs::read_dir(dir)
        .ok()
        .and_then(|mut it| it.next())
        .is_some()
}

pub fn discover_saves_with_roots(
    game: &GameEntry,
    roots: &SaveSearchRoots,
    prefs: &GameSavePrefs,
    extra_company: Option<&str>,
    extra_product: Option<&str>,
) -> Vec<SaveFolder> {
    let mut found: Vec<SaveFolder> = Vec::new();
    discover_launcher_saves(game, roots, &mut found);

    let (mut game_keys, subtitle_keys, mut company_keys) = game_match_keys(game, extra_company, extra_product);
    if let Some((company, product)) = unity_identity(Path::new(&game.install_path)) {
        for (label, root) in &roots.roots {
            let place = root.join(&company).join(&product);
            if *label == "AppData LocalLow" && !only_logs(&place) {
                found.push(SaveFolder {
                    path: clean_path(&place.to_string_lossy()),
                    confidence: SaveConfidence::Certain,
                    method: "Unity".to_string(),
                });
            }
        }
        let (product, company) = (normalize_name(&product), normalize_name(&company));
        if !is_generic_product(&product) {
            game_keys.push(product);
        }
        if !is_generic_company(&company) {
            company_keys.push(company);
        }
    }
    let install_norm = norm_path(&game.install_path);
    if !game_keys.is_empty() {
        for (label, root) in &roots.roots {
            let Ok(entries) = fs::read_dir(root) else { continue };
            let game_only_root = *label == "Saved Games" || *label == "My Games";
            for entry in entries.flatten() {
                if !entry.file_type().is_ok_and(|t| t.is_dir()) {
                    continue;
                }
                let p = entry.path();
                let name = entry.file_name().to_string_lossy().into_owned();
                let norm = normalize_name(&name);
                if is_ignored_dir_name(&norm) {
                    continue;
                }
                if game_keys.iter().any(|k| key_matches_folder(&norm, k, game_only_root)) {
                    let chosen = refine_save_subfolder(&p);
                    if norm_path(&chosen.to_string_lossy()) != install_norm {
                        found.push(SaveFolder {
                            path: clean_path(&chosen.to_string_lossy()),
                            confidence: SaveConfidence::Probable,
                            method: format!("Name match ({label})"),
                        });
                    }
                    continue;
                }
                if company_keys.iter().any(|c| key_matches_folder(&norm, c, false)) {
                    if let Ok(children) = fs::read_dir(&p) {
                        for child in children.flatten() {
                            if !child.file_type().is_ok_and(|t| t.is_dir()) {
                                continue;
                            }
                            let cp = child.path();
                            let cnorm = normalize_name(&child.file_name().to_string_lossy());
                            if cnorm.len() < 3 {
                                continue;
                            }
                            let matched = game_keys.iter().any(|k| key_matches_folder(&cnorm, k, false))
                                || subtitle_keys.iter().any(|k| cnorm == *k || (k.len() >= 6 && cnorm.ends_with(k)));
                            if matched {
                                let chosen = refine_save_subfolder(&cp);
                                if norm_path(&chosen.to_string_lossy()) != install_norm {
                                    found.push(SaveFolder {
                                        path: clean_path(&chosen.to_string_lossy()),
                                        confidence: SaveConfidence::Probable,
                                        method: format!("Publisher/game match ({label})"),
                                    });
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    for nested in roots.nested() {
        let matched = game_keys.iter().any(|key| key_matches_folder(&nested.name, key, false));
        if matched && norm_path(&nested.path.to_string_lossy()) != install_norm && !only_logs(&nested.path) {
            found.push(SaveFolder {
                path: clean_path(&refine_save_subfolder(&nested.path).to_string_lossy()),
                confidence: SaveConfidence::Probable,
                method: format!("Studio folder ({})", nested.label),
            });
        }
    }

    let removed_set: HashSet<String> = prefs.removed.iter().map(|p| norm_path(p)).collect();
    let confirmed_set: HashSet<String> = prefs.confirmed.iter().map(|p| norm_path(p)).collect();
    let certain_paths: Vec<String> = found
        .iter()
        .filter(|s| s.confidence == SaveConfidence::Certain)
        .map(|s| norm_path(&s.path))
        .collect();

    let mut deduped: Vec<SaveFolder> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for mut item in found {
        let key = norm_path(&item.path);
        if key.is_empty() || removed_set.contains(&key) || !seen.insert(key.clone()) {
            continue;
        }
        if item.confidence == SaveConfidence::Probable {
            let overlaps_certain = certain_paths.iter().any(|c| {
                c.starts_with(&format!("{key}\\")) || key.starts_with(&format!("{c}\\"))
            });
            if overlaps_certain {
                continue;
            }
            if confirmed_set.contains(&key) {
                item.confidence = SaveConfidence::Confirmed;
            }
        }
        deduped.push(item);
    }

    for manual in &prefs.manual {
        let clean = clean_path(manual);
        let key = norm_path(&clean);
        if key.is_empty() || !Path::new(&clean).is_dir() || !seen.insert(key) {
            continue;
        }
        deduped.push(SaveFolder {
            path: clean,
            confidence: SaveConfidence::Manual,
            method: "Manual".to_string(),
        });
    }

    deduped
}

fn refine_save_subfolder(dir: &Path) -> PathBuf {
    let ue = dir.join("Saved").join("SaveGames");
    if ue.is_dir() {
        return ue;
    }
    dir.to_path_buf()
}

pub fn folder_modified_unix(path: &str) -> i64 {
    fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_secs() as i64)
}

pub fn discover_saves(game: &GameEntry, store: &GameSaveStore) -> Vec<SaveFolder> {
    let roots = SaveSearchRoots::system_default();
    let prefs = store.prefs_for(&game.id);
    let home = norm_path(&game.install_path);
    let publisher = system::uninstall_entries()
        .into_iter()
        .find(|app| norm_path(&app.install_location) == home)
        .map(|app| app.publisher.trim().to_string())
        .filter(|publisher| !publisher.is_empty());
    discover_saves_with_roots(game, &roots, &prefs, publisher.as_deref(), None)
}

pub fn discover_all_saves(games: &[GameEntry], store: &GameSaveStore) -> BTreeMap<String, Vec<SaveFolder>> {
    let roots = SaveSearchRoots::system_default();
    let uninstall = system::uninstall_entries();
    let mut pub_by_path: BTreeMap<String, String> = BTreeMap::new();
    for u in &uninstall {
        let k = norm_path(&u.install_location);
        if !k.is_empty() && !u.publisher.trim().is_empty() {
            pub_by_path.insert(k, u.publisher.trim().to_string());
        }
    }
    let mut out = BTreeMap::new();
    for game in games {
        let prefs = store.prefs_for(&game.id);
        let extra_pub = pub_by_path.get(&norm_path(&game.install_path)).map(String::as_str);
        let list = discover_saves_with_roots(game, &roots, &prefs, extra_pub, None);
        if !list.is_empty() {
            out.insert(game.id.clone(), list);
        }
    }
    out
}

pub fn detect_mod_backup_targets(game: &GameEntry) -> Vec<String> {
    let root = Path::new(&game.install_path);
    let mut candidates: Vec<String> = Vec::new();
    if root.is_dir() {
        for rel in MOD_BACKUP_DIRS {
            let p = root.join(rel);
            if p.is_dir() {
                candidates.push(clean_path(&p.to_string_lossy()));
            }
        }
    }
    if let Some(m) = game.mods_path.as_deref() {
        if Path::new(m).is_dir() {
            candidates.push(clean_path(m));
        }
    }
    if let Some(rp) = game.resource_packs_path.as_deref() {
        if Path::new(rp).is_dir() {
            candidates.push(clean_path(rp));
        }
    }
    if let Some(sp) = game.shader_packs_path.as_deref() {
        if Path::new(sp).is_dir() {
            candidates.push(clean_path(sp));
        }
    }
    dedup_nested_paths(candidates)
}

fn dedup_nested_paths(mut paths: Vec<String>) -> Vec<String> {
    paths.sort_by_key(|p| p.len());
    let mut kept: Vec<String> = Vec::new();
    let mut kept_norm: Vec<String> = Vec::new();
    for p in paths {
        let n = norm_path(&p);
        if n.is_empty() {
            continue;
        }
        let nested = kept_norm.iter().any(|parent| {
            n == *parent || n.strip_prefix(parent.as_str()).is_some_and(|rest| rest.starts_with(['\\', '/']))
        });
        if !nested {
            kept.push(p);
            kept_norm.push(n);
        }
    }
    kept
}

pub fn measure_paths_size(paths: &[String], stop: &AtomicBool) -> (u64, usize) {
    let mut bytes = 0u64;
    let mut files = 0usize;
    for raw in paths {
        let root = Path::new(raw);
        if !root.is_dir() {
            continue;
        }
        let mut stack = vec![root.to_path_buf()];
        while let Some(dir) = stack.pop() {
            if stop.load(Ordering::Relaxed) {
                return (bytes, files);
            }
            let Ok(read) = fs::read_dir(&dir) else { continue };
            for item in read.flatten() {
                if stop.load(Ordering::Relaxed) {
                    return (bytes, files);
                }
                let p = item.path();
                let Ok(meta) = fs::symlink_metadata(&p) else { continue };
                if system::is_reparse_point(&meta) {
                    continue;
                }
                if meta.is_dir() {
                    stack.push(p);
                } else if meta.is_file() {
                    bytes = bytes.saturating_add(meta.len());
                    files += 1;
                }
            }
        }
    }
    (bytes, files)
}

fn safe_id(game_id: &str) -> String {
    let mut out = String::with_capacity(game_id.len());
    for ch in game_id.chars() {
        if ch.is_ascii_alphanumeric() || ch == '-' || ch == '_' {
            out.push(ch);
        } else {
            out.push('_');
        }
    }
    if out.is_empty() {
        "game".to_string()
    } else {
        out
    }
}

pub fn backups_base_dir() -> Option<PathBuf> {
    settings::home().map(|h| h.join("backups"))
}

pub fn list_backups_in(base: &Path, game_id: &str, kind: Option<BackupKind>) -> Vec<BackupRecord> {
    let mut records = Vec::new();
    let game_dir = base.join(safe_id(game_id));
    let kinds: &[BackupKind] = match kind {
        Some(k) => std::slice::from_ref(match k {
            BackupKind::Saves => &BackupKind::Saves,
            BackupKind::Mods => &BackupKind::Mods,
        }),
        None => &[BackupKind::Saves, BackupKind::Mods],
    };
    for &k in kinds {
        let kdir = game_dir.join(k.dir_name());
        let Ok(read) = fs::read_dir(&kdir) else { continue };
        for item in read.flatten() {
            let p = item.path();
            if !p.is_dir() {
                continue;
            }
            let name = item.file_name().to_string_lossy().into_owned();
            if name.starts_with(".tmp-") {
                continue;
            }
            let Ok(text) = fs::read_to_string(p.join("manifest.json")) else { continue };
            let Ok(manifest) = serde_json::from_str::<BackupManifest>(&text) else { continue };
            records.push(BackupRecord { dir: p, manifest });
        }
    }
    records.sort_by(|a, b| b.manifest.created_unix.cmp(&a.manifest.created_unix));
    records
}

pub fn list_backups(game_id: &str, kind: Option<BackupKind>) -> Vec<BackupRecord> {
    let Some(base) = backups_base_dir() else { return Vec::new() };
    list_backups_in(&base, game_id, kind)
}

fn format_timestamp_name(unix_secs: i64) -> String {
    let local = system::local_time(unix_secs);
    let secs_per_day = 86_400i64;
    let days = local.div_euclid(secs_per_day);
    let sod = local.rem_euclid(secs_per_day);
    let hour = sod / 3600;
    let min = (sod % 3600) / 60;
    let sec = sod % 60;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}_{hour:02}-{min:02}-{sec:02}")
}

struct CopyItem {
    src: PathBuf,
    dst: PathBuf,
    modified: i64,
    is_dir: bool,
    display: String,
}

fn collect_copy_tree(
    src_root: &Path,
    dst_root: &Path,
    control: &JobControl,
    items: &mut Vec<CopyItem>,
    total_bytes: &mut u64,
    total_files: &mut usize,
    skipped: &mut Vec<String>,
) {
    let mut stack = vec![(src_root.to_path_buf(), dst_root.to_path_buf())];
    while let Some((src_dir, dst_dir)) = stack.pop() {
        if control.wait_if_paused() {
            return;
        }
        items.push(CopyItem {
            src: src_dir.clone(),
            dst: dst_dir.clone(),
            modified: 0,
            is_dir: true,
            display: String::new(),
        });
        let Ok(read) = fs::read_dir(&src_dir) else {
            skipped.push(src_dir.to_string_lossy().into_owned());
            continue;
        };
        for child in read.flatten() {
            if control.wait_if_paused() {
                return;
            }
            let cp = child.path();
            let name = child.file_name();
            let Ok(meta) = fs::symlink_metadata(&cp) else {
                skipped.push(cp.to_string_lossy().into_owned());
                continue;
            };
            if system::is_reparse_point(&meta) {
                continue;
            }
            let target = dst_dir.join(&name);
            if meta.is_dir() {
                stack.push((cp, target));
            } else if meta.is_file() {
                let size = meta.len();
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_secs() as i64);
                *total_bytes = total_bytes.saturating_add(size);
                *total_files += 1;
                items.push(CopyItem {
                    src: cp,
                    dst: target,
                    modified,
                    is_dir: false,
                    display: name.to_string_lossy().into_owned(),
                });
            }
        }
    }
}

fn execute_copy_plan(
    items: &[CopyItem],
    total_bytes: u64,
    total_files: usize,
    control: &JobControl,
    skipped: &mut Vec<String>,
    progress: &(impl Fn(ZipProgress) + Send + Sync),
) -> io::Result<(u64, usize)> {
    let mut done_bytes = 0u64;
    let mut done_files = 0usize;
    let mut last_report = Instant::now() - Duration::from_secs(1);
    let mut buf = vec![0u8; COPY_BUF];
    for item in items {
        if control.wait_if_paused() {
            return Ok((done_bytes, done_files));
        }
        if item.is_dir {
            fs::create_dir_all(&item.dst)?;
            continue;
        }
        if let Some(parent) = item.dst.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut src = match File::open(&item.src) {
            Ok(f) => f,
            Err(_) => {
                skipped.push(item.src.to_string_lossy().into_owned());
                continue;
            }
        };
        let mut dst = File::create(&item.dst)?;
        loop {
            if control.wait_if_paused() {
                drop(dst);
                return Ok((done_bytes, done_files));
            }
            let n = src.read(&mut buf)?;
            if n == 0 {
                break;
            }
            dst.write_all(&buf[..n])?;
            done_bytes = done_bytes.saturating_add(n as u64);
            if last_report.elapsed() >= Duration::from_millis(100) {
                last_report = Instant::now();
                progress(ZipProgress {
                    done: done_bytes.min(total_bytes),
                    total: total_bytes,
                    written: done_bytes,
                    items_done: done_files,
                    items_total: total_files,
                    current: item.display.clone(),
                    calculating: false,
                });
            }
        }
        drop(dst);
        if item.modified > 0 {
            system::set_modified_time(&item.dst, item.modified);
        }
        done_files += 1;
        if last_report.elapsed() >= Duration::from_millis(100) {
            last_report = Instant::now();
            progress(ZipProgress {
                done: done_bytes.min(total_bytes),
                total: total_bytes,
                written: done_bytes,
                items_done: done_files,
                items_total: total_files,
                current: item.display.clone(),
                calculating: false,
            });
        }
    }
    progress(ZipProgress {
        done: done_bytes.min(total_bytes),
        total: total_bytes,
        written: done_bytes,
        items_done: done_files,
        items_total: total_files,
        current: String::new(),
        calculating: false,
    });
    Ok((done_bytes, done_files))
}

pub fn create_backup_in(
    base: &Path,
    game_id: &str,
    game_name: &str,
    kind: BackupKind,
    source_folders: &[String],
    control: Arc<JobControl>,
    progress: impl Fn(ZipProgress) + Send + Sync,
) -> BackupOutcome {
    progress(ZipProgress {
        done: 0,
        total: 0,
        written: 0,
        items_done: 0,
        items_total: 0,
        current: String::new(),
        calculating: true,
    });
    let valid_sources: Vec<String> = source_folders
        .iter()
        .map(|s| clean_path(s))
        .filter(|s| !s.is_empty() && Path::new(s).is_dir())
        .collect();
    if valid_sources.is_empty() {
        return BackupOutcome {
            error: Some("no folders found to back up".to_string()),
            ..Default::default()
        };
    }
    let parent_dir = base.join(safe_id(game_id)).join(kind.dir_name());
    if let Err(err) = fs::create_dir_all(&parent_dir) {
        return BackupOutcome {
            error: Some(err.to_string()),
            ..Default::default()
        };
    }
    let now_unix = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let stamp = format_timestamp_name(now_unix);
    let tmp_dir = parent_dir.join(format!(".tmp-{}-{now_unix}", std::process::id()));
    let _ = fs::remove_dir_all(&tmp_dir);
    if let Err(err) = fs::create_dir_all(&tmp_dir) {
        return BackupOutcome {
            error: Some(err.to_string()),
            ..Default::default()
        };
    }
    system::set_hidden(&tmp_dir, true);

    let mut plan = Vec::new();
    let mut slots = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    let mut skipped = Vec::new();
    for (idx, src) in valid_sources.iter().enumerate() {
        let slot = format!("s{idx}");
        let dst_slot = tmp_dir.join(&slot);
        collect_copy_tree(
            Path::new(src),
            &dst_slot,
            &control,
            &mut plan,
            &mut total_bytes,
            &mut total_files,
            &mut skipped,
        );
        if control.is_cancelled() {
            let _ = fs::remove_dir_all(&tmp_dir);
            return BackupOutcome {
                cancelled: true,
                ..Default::default()
            };
        }
        slots.push(BackupSlot {
            slot,
            original_path: src.clone(),
        });
    }

    let copied = execute_copy_plan(&plan, total_bytes, total_files, &control, &mut skipped, &progress);
    if control.is_cancelled() {
        let _ = fs::remove_dir_all(&tmp_dir);
        return BackupOutcome {
            cancelled: true,
            ..Default::default()
        };
    }
    let (done_bytes, done_files) = match copied {
        Ok(res) => res,
        Err(err) => {
            let _ = fs::remove_dir_all(&tmp_dir);
            return BackupOutcome {
                skipped,
                error: Some(err.to_string()),
                ..Default::default()
            };
        }
    };

    let manifest = BackupManifest {
        game_id: game_id.to_string(),
        game_name: game_name.to_string(),
        kind,
        created_unix: now_unix,
        total_bytes: done_bytes,
        total_files: done_files,
        sources: slots,
    };
    if let Ok(text) = serde_json::to_string_pretty(&manifest) {
        if let Err(err) = fs::write(tmp_dir.join("manifest.json"), text) {
            let _ = fs::remove_dir_all(&tmp_dir);
            return BackupOutcome {
                skipped,
                error: Some(err.to_string()),
                ..Default::default()
            };
        }
    }

    system::set_hidden(&tmp_dir, false);
    let mut final_dir = parent_dir.join(&stamp);
    let mut suffix = 2u32;
    while final_dir.exists() {
        final_dir = parent_dir.join(format!("{stamp}_{suffix}"));
        suffix += 1;
    }
    if let Err(err) = fs::rename(&tmp_dir, &final_dir) {
        let _ = fs::remove_dir_all(&tmp_dir);
        return BackupOutcome {
            skipped,
            error: Some(err.to_string()),
            ..Default::default()
        };
    }
    BackupOutcome {
        path: Some(final_dir.to_string_lossy().into_owned()),
        files: done_files,
        bytes: done_bytes,
        skipped,
        cancelled: false,
        error: None,
    }
}

pub fn create_backup(
    game_id: &str,
    game_name: &str,
    kind: BackupKind,
    source_folders: &[String],
    control: Arc<JobControl>,
    progress: impl Fn(ZipProgress) + Send + Sync,
) -> BackupOutcome {
    let Some(base) = backups_base_dir() else {
        return BackupOutcome {
            error: Some("settings folder unavailable".to_string()),
            ..Default::default()
        };
    };
    create_backup_in(&base, game_id, game_name, kind, source_folders, control, progress)
}

pub fn restore_backup_with_bin(
    backup_dir: &Path,
    control: Arc<JobControl>,
    move_to_bin: impl Fn(&[String]) -> Result<(), String>,
    progress: impl Fn(ZipProgress) + Send + Sync,
) -> BackupOutcome {
    progress(ZipProgress {
        done: 0,
        total: 0,
        written: 0,
        items_done: 0,
        items_total: 0,
        current: String::new(),
        calculating: true,
    });
    let Ok(text) = fs::read_to_string(backup_dir.join("manifest.json")) else {
        return BackupOutcome {
            error: Some("backup manifest not found".to_string()),
            ..Default::default()
        };
    };
    let Ok(manifest) = serde_json::from_str::<BackupManifest>(&text) else {
        return BackupOutcome {
            error: Some("invalid backup manifest".to_string()),
            ..Default::default()
        };
    };
    let mut plan = Vec::new();
    let mut total_bytes = 0u64;
    let mut total_files = 0usize;
    let mut skipped = Vec::new();
    let mut existing_targets = Vec::new();
    for slot in &manifest.sources {
        let src_slot = backup_dir.join(&slot.slot);
        if !src_slot.is_dir() {
            continue;
        }
        let target = PathBuf::from(&slot.original_path);
        if target.exists() {
            existing_targets.push(slot.original_path.clone());
        }
        collect_copy_tree(
            &src_slot,
            &target,
            &control,
            &mut plan,
            &mut total_bytes,
            &mut total_files,
            &mut skipped,
        );
        if control.is_cancelled() {
            return BackupOutcome {
                cancelled: true,
                ..Default::default()
            };
        }
    }
    if !existing_targets.is_empty() {
        if let Err(err) = move_to_bin(&existing_targets) {
            return BackupOutcome {
                error: Some(err),
                ..Default::default()
            };
        }
    }
    match execute_copy_plan(&plan, total_bytes, total_files, &control, &mut skipped, &progress) {
        Ok((done_bytes, done_files)) => BackupOutcome {
            path: manifest.sources.first().map(|s| s.original_path.clone()),
            files: done_files,
            bytes: done_bytes,
            skipped,
            cancelled: control.is_cancelled(),
            error: None,
        },
        Err(err) => BackupOutcome {
            skipped,
            error: Some(err.to_string()),
            ..Default::default()
        },
    }
}

pub fn restore_backup(
    backup_dir: &Path,
    control: Arc<JobControl>,
    progress: impl Fn(ZipProgress) + Send + Sync,
) -> BackupOutcome {
    restore_backup_with_bin(
        backup_dir,
        control,
        |paths| {
            let outcome = system::perform(
                &crate::work::Job::Delete {
                    paths: paths.to_vec(),
                    forever: false,
                },
                0,
            );
            if let Some(error) = outcome.error {
                Err(error)
            } else {
                Ok(())
            }
        },
        progress,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("lynko-saves-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let _ = fs::create_dir_all(&dir);
        dir
    }

    fn sample_game(id: &str, name: &str, install: &Path) -> GameEntry {
        GameEntry {
            id: id.to_string(),
            name: name.to_string(),
            launcher: "Steam".to_string(),
            install_path: install.to_string_lossy().into_owned(),
            size: None,
            icon_path: None,
            exe_path: None,
            launch_target: None,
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
        }
    }

    #[test]
    fn finds_saves_kept_under_the_name_of_the_studio() {
        let dir = temp_dir("studio");
        let low = dir.join("LocalLow");
        let install = dir.join("Hollow Knight");
        let saves = low.join("Team Cherry").join("Hollow Knight");
        let _ = fs::create_dir_all(&saves);
        let _ = fs::create_dir_all(install.join("hollow_knight_Data"));
        let _ = fs::write(saves.join("user1.dat"), b"save");
        let game = sample_game("steam:367520", "Hollow Knight", &install);
        let find = || {
            let roots = SaveSearchRoots {
                nested: Default::default(),
                roots: vec![("AppData LocalLow", low.clone())],
                steam_dir: None,
                local_app_data: None,
            };
            discover_saves_with_roots(&game, &roots, &GameSavePrefs::default(), None, None)
        };
        let guessed = find();
        assert_eq!(guessed.len(), 1);
        assert_eq!(guessed[0].confidence, SaveConfidence::Probable);
        let _ = fs::write(install.join("hollow_knight_Data").join("app.info"), b"Team Cherry\nHollow Knight");
        let known = find();
        assert_eq!(known.len(), 1);
        assert_eq!(known[0].confidence, SaveConfidence::Certain);
        let _ = fs::remove_file(saves.join("user1.dat"));
        let _ = fs::write(saves.join("Player.log"), b"log");
        assert!(find().iter().all(|found| found.confidence != SaveConfidence::Certain));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn normalizes_matches_and_applies_user_overrides() {
        let dir = temp_dir("match");
        let steam = dir.join("Steam");
        let steam_remote = steam.join("userdata").join("999").join("4200").join("remote");
        let saved_games = dir.join("Saved Games");
        let game_sg = saved_games.join("Alpha Quest");
        let local_low = dir.join("LocalLow");
        let dev_game = local_low.join("Studio Nova").join("Alpha Quest");
        let manual_dir = dir.join("CustomSaves");
        let install = dir.join("Games").join("AlphaQuest");
        for p in [&steam_remote, &game_sg, &dev_game, &manual_dir, &install] {
            let _ = fs::create_dir_all(p);
        }

        let game = sample_game("steam:4200", "Alpha Quest: Deluxe", &install);
        let roots = SaveSearchRoots {
            nested: Default::default(),
            roots: vec![("Saved Games", saved_games), ("AppData LocalLow", local_low)],
            steam_dir: Some(steam),
            local_app_data: None,
        };

        let found = discover_saves_with_roots(
            &game,
            &roots,
            &GameSavePrefs::default(),
            Some("Studio Nova"),
            None,
        );
        assert_eq!(found.len(), 3);
        assert!(found.iter().any(|s| s.confidence == SaveConfidence::Certain && s.method == "Steam userdata"));
        assert!(found.iter().any(|s| s.confidence == SaveConfidence::Probable && norm_path(&s.path) == norm_path(&game_sg.to_string_lossy())));
        assert!(found.iter().any(|s| s.confidence == SaveConfidence::Probable && norm_path(&s.path) == norm_path(&dev_game.to_string_lossy())));

        let prefs = GameSavePrefs {
            confirmed: vec![game_sg.to_string_lossy().into_owned()],
            removed: vec![dev_game.to_string_lossy().into_owned()],
            manual: vec![manual_dir.to_string_lossy().into_owned()],
        };
        let adjusted = discover_saves_with_roots(&game, &roots, &prefs, Some("Studio Nova"), None);
        assert!(adjusted.iter().any(|s| s.confidence == SaveConfidence::Confirmed && norm_path(&s.path) == norm_path(&game_sg.to_string_lossy())));
        assert!(!adjusted.iter().any(|s| norm_path(&s.path) == norm_path(&dev_game.to_string_lossy())));
        assert!(adjusted.iter().any(|s| s.confidence == SaveConfidence::Manual && norm_path(&s.path) == norm_path(&manual_dir.to_string_lossy())));

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn backup_and_restore_roundtrip_moves_old_to_bin_and_detects_mod_folders() {
        let dir = temp_dir("backup");
        let install = dir.join("GameInstall");
        let bepinex = install.join("BepInEx");
        let _ = fs::create_dir_all(bepinex.join("plugins"));
        let _ = fs::create_dir_all(install.join("mods"));
        let _ = fs::write(bepinex.join("plugins").join("a.dll"), b"mod-a");
        let _ = fs::write(install.join("mods").join("b.pak"), b"mod-b");
        let _ = fs::write(install.join("huge_asset.pak"), b"not-a-mod");

        let mut game = sample_game("steam:777", "Modded Test", &install);
        game.mods_path = Some(bepinex.join("plugins").to_string_lossy().into_owned());
        let targets = detect_mod_backup_targets(&game);
        assert_eq!(targets.len(), 2);
        assert!(!targets.iter().any(|t| norm_path(t) == norm_path(&install.to_string_lossy())));

        let save_dir = dir.join("PlayerSaves");
        let _ = fs::create_dir_all(save_dir.join("slot1"));
        let _ = fs::write(save_dir.join("slot1").join("save.dat"), b"original-save-v1");

        let backups_root = dir.join("lynko_backups");
        let out = create_backup_in(
            &backups_root,
            &game.id,
            &game.name,
            BackupKind::Saves,
            &[save_dir.to_string_lossy().into_owned()],
            JobControl::new(),
            |_| {},
        );
        assert!(out.error.is_none(), "{:?}", out.error);
        assert_eq!(out.files, 1);
        let listed = list_backups_in(&backups_root, &game.id, Some(BackupKind::Saves));
        assert_eq!(listed.len(), 1);

        let _ = fs::write(save_dir.join("slot1").join("save.dat"), b"corrupted-v2");
        let binned = std::sync::Mutex::new(Vec::<String>::new());
        let restored = restore_backup_with_bin(
            &listed[0].dir,
            JobControl::new(),
            |paths| {
                if let Ok(mut b) = binned.lock() {
                    b.extend_from_slice(paths);
                }
                for p in paths {
                    let _ = fs::remove_dir_all(p);
                }
                Ok(())
            },
            |_| {},
        );
        assert!(restored.error.is_none(), "{:?}", restored.error);
        assert_eq!(binned.lock().map(|b| b.len()).unwrap_or(0), 1);
        assert_eq!(
            fs::read(save_dir.join("slot1").join("save.dat")).unwrap_or_default(),
            b"original-save-v1"
        );

        let _ = fs::remove_dir_all(&dir);
    }
}
