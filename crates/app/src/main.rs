#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]

mod address;
mod archive;
mod batch_rename;
mod blocks;
mod copies;
mod engine;
mod explorer;
mod extract;
mod folder;
mod games;
mod guard;
mod inside;
mod layout;
mod names;
mod pdf;
mod pictures;
mod quicklook;
mod saves;
mod settings;
mod setup;
mod system;
mod theme;
mod twins;
mod work;

use slint::winit_030::winit::window::WindowAttributes;

slint::include_modules!();

#[cfg(windows)]
fn frame(attributes: WindowAttributes) -> WindowAttributes {
    use slint::winit_030::winit::platform::windows::{CornerPreference, WindowAttributesExtWindows};
    attributes
        .with_decorations(false)
        .with_drag_and_drop(false)
        .with_undecorated_shadow(true)
        .with_corner_preference(CornerPreference::Round)
}

#[cfg(not(windows))]
fn frame(attributes: WindowAttributes) -> WindowAttributes {
    attributes
}

fn main() -> Result<(), slint::PlatformError> {
    let mut words = std::env::args().skip(1);
    match (words.next().as_deref(), words.next()) {
        (Some("--engine"), Some(line)) => {
            let _ = engine::run(&line);
            return Ok(());
        }
        (Some("--read"), None) => {
            inside::run();
            return Ok(());
        }
        (Some("--keys"), None) => {
            system::run_keys();
            return Ok(());
        }
        (Some("--service"), Some(user)) => {
            let _ = system::run_service(&user);
            return Ok(());
        }
        (Some("--install"), Some(user)) => {
            std::process::exit(system::install_machine(&user, &words.next().unwrap_or_default()) as i32);
        }
        (Some("--remove"), what) => {
            std::process::exit(system::remove_machine(what.as_deref() == Some("all")) as i32);
        }
        (Some("--menu"), None) => {
            let _ = system::run_menu();
            return Ok(());
        }
        (Some("--menu"), Some(_)) => {
            return Ok(());
        }
        _ => {}
    }
    let program = std::env::current_exe().unwrap_or_default();
    let errand = setup::errand(&program, std::env::args().nth(1).as_deref());
    if errand.is_none() {
        system::start_host();
        guard::start();
    }
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(frame)
        .select()?;
    match errand {
        Some(errand) => setup::run(errand),
        None => explorer::run(),
    }
}
