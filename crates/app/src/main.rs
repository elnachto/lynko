#![cfg_attr(windows, windows_subsystem = "windows")]

mod address;
mod archive;
mod batch_rename;
mod blocks;
mod engine;
mod explorer;
mod extract;
mod folder;
mod games;
mod guard;
mod layout;
mod names;
mod pictures;
mod quicklook;
mod saves;
mod settings;
mod system;
mod theme;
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
        (Some("--menu"), None) => {
            let _ = system::run_menu();
            return Ok(());
        }
        (Some("--menu"), Some(_)) => {
            return Ok(());
        }
        _ => {}
    }
    system::start_host();
    guard::start();
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .with_winit_window_attributes_hook(frame)
        .select()?;
    explorer::run()
}
