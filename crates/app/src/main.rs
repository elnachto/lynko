#![cfg_attr(windows, windows_subsystem = "windows")]

mod explorer;
mod folder;
mod pictures;
mod settings;
mod system;
mod theme;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    slint::BackendSelector::new()
        .backend_name("winit".into())
        .renderer_name("software".into())
        .select()?;
    explorer::run()
}
