use crate::settings::{self, Settings};
use crate::theme::{named_tone, Themes, Tone};
use crate::{engine, explorer, system, Look, Say, SetupWindow};
use slint::{ComponentHandle, Image};
use std::path::{Path, PathBuf};

const KEPT: &str = "backups";

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Errand {
    Install,
    Remove,
}

#[derive(Clone, Copy, Debug, PartialEq)]
#[repr(u32)]
pub enum Failure {
    Files = 11,
    Reader = 12,
    Entries = 13,
    Input = 14,
}

pub fn errand(program: &Path, word: Option<&str>) -> Option<Errand> {
    let name = program.file_stem()?.to_string_lossy().to_lowercase();
    match word {
        Some("--setup") => Some(Errand::Install),
        Some("--uninstall") => Some(Errand::Remove),
        None if name.split(|letter: char| !letter.is_alphanumeric()).any(|part| part == "setup") => Some(Errand::Install),
        _ => None,
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
pub fn valid_user(sid: &str) -> bool {
    let mut parts = sid.split('-');
    parts.next() == Some("S")
        && sid.len() <= 184
        && parts.clone().count() >= 3
        && parts.all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit()))
}

fn problem(code: u32, say: impl Fn(&str, &str) -> String) -> String {
    match code {
        code if code == Failure::Files as u32 => say("The program could not be copied", "No se pudo copiar el programa"),
        code if code == Failure::Reader as u32 => say("The drive reader could not start", "No se pudo iniciar el lector de discos"),
        code if code == Failure::Entries as u32 => say("Windows did not accept the program", "Windows no aceptó el programa"),
        _ => say("Something did not work", "Algo no salió bien"),
    }
}

fn forget_everything() {
    let kept = |path: &PathBuf| path.file_name().is_some_and(|name| name == KEPT);
    for entry in settings::home().and_then(|home| std::fs::read_dir(home).ok()).into_iter().flatten().flatten() {
        let path = entry.path();
        if kept(&path) {
            continue;
        }
        let _ = if path.is_dir() { std::fs::remove_dir_all(&path) } else { std::fs::remove_file(&path) };
    }
    if let Some(data) = engine::data_folder() {
        let _ = std::fs::remove_dir_all(data);
    }
}

fn install(owner: isize, folders: bool, desktop: bool) -> Result<bool, u32> {
    let data = engine::data_folder().unwrap_or_default();
    let user = system::user_id().ok_or(Failure::Input as u32)?;
    system::run_elevated(&format!("--install {user} \"{}\"", data.to_string_lossy().trim_end_matches('\\')), owner)?;
    if desktop {
        system::put_on_desktop();
    }
    if !folders {
        system::release_folders();
        return Ok(false);
    }
    system::take_folders();
    Ok(!system::key_settles())
}

fn remove(owner: isize, forget: bool) -> Result<bool, u32> {
    let had = system::has_folders();
    system::release_folders();
    let words = if forget { "--remove all" } else { "--remove" };
    if let Err(code) = system::run_elevated(words, owner) {
        if had {
            system::take_folders();
        }
        return Err(code);
    }
    system::take_off_desktop();
    if forget {
        forget_everything();
    }
    Ok(false)
}

pub fn run(errand: Errand) -> Result<(), slint::PlatformError> {
    system::prepare_thread();
    let window = SetupWindow::new()?;
    let settings = Settings::load();
    let spanish = system::spanish();
    let tone: Tone = named_tone(&settings.color);
    let neutral = Themes::load(None, spanish).list.iter().any(|theme| theme.neutral && theme.id == settings.theme);
    let dark = match settings.appearance.as_str() {
        "light" => false,
        "dark" => true,
        _ => system::dark().unwrap_or(false),
    };
    explorer::dress(&window.global::<Look>(), tone, dark, neutral);
    window.global::<Look>().set_motion(system::animations());
    window.global::<Say>().set_spanish(spanish);
    window.set_logo(Image::load_from_svg_data(explorer::logo(tone).as_bytes()).unwrap_or_default());
    window.set_removing(errand == Errand::Remove);
    window.set_updating(errand == Errand::Install && system::installed().is_some());
    window.set_folders(system::has_folders());

    let weak = window.as_weak();
    window.on_start(move || {
        let Some(window) = weak.upgrade() else { return };
        if window.get_step() == 1 {
            return;
        }
        window.set_step(1);
        let owner = explorer::window_hwnd(window.window());
        let (folders, desktop, forget) = (window.get_folders(), window.get_desktop(), window.get_forget());
        let weak = weak.clone();
        std::thread::spawn(move || {
            system::prepare_thread();
            let done = match errand {
                Errand::Install => install(owner, folders, desktop),
                Errand::Remove => remove(owner, forget),
            };
            let _ = weak.upgrade_in_event_loop(move |window| match done {
                Ok(later) => {
                    window.set_later(later);
                    window.set_step(2);
                }
                Err(0) => window.set_step(0),
                Err(code) => {
                    let say = |english: &str, translated: &str| if spanish { translated } else { english }.to_string();
                    window.set_problem(problem(code, say).into());
                    window.set_step(3);
                }
            });
        });
    });
    window.on_finish(move || {
        if errand == Errand::Install {
            if let Some(program) = system::installed() {
                let _ = std::process::Command::new(program).spawn();
            }
        }
        let _ = slint::quit_event_loop();
    });
    window.on_leave(|| {
        let _ = slint::quit_event_loop();
    });
    window.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_when_it_should_install() {
        let at = |name: &str, word| errand(Path::new(name), word);
        assert_eq!(at("Lynko-Setup.exe", None), Some(Errand::Install));
        assert_eq!(at("Lynko_setup (1).exe", None), Some(Errand::Install));
        assert_eq!(at("Lynko.exe", None), None);
        assert_eq!(at("Lynko.exe", Some("--uninstall")), Some(Errand::Remove));
        assert_eq!(at("Lynko-Setup.exe", Some("C:\\Users")), None);
    }

    #[test]
    fn only_accepts_real_user_identifiers() {
        assert!(valid_user("S-1-5-21-1004336348-1177238915-682003330-1001"));
        assert!(valid_user("S-1-12-1-111-222-333-444"));
        for wrong in ["", "S", "S-1-5", "S-1-5-21-", "S-1-5-21-1)(A;;GA;;;WD", "S-1-5-21 1", "X-1-5-21-1"] {
            assert!(!valid_user(wrong), "{wrong}");
        }
    }
}
