#![cfg_attr(windows, windows_subsystem = "windows")]

use lab_shared::{Entry, Place};
use std::collections::HashMap;
use tauri::ipc::Response;

#[derive(serde::Serialize)]
struct Start {
    places: Vec<Place>,
    icons: HashMap<String, String>,
    motion: bool,
    testing: bool,
    big: String,
}

#[tauri::command]
fn start() -> Start {
    Start {
        places: lab_shared::places(),
        icons: lab_shared::theme_icons(),
        motion: lab_shared::animations_enabled(),
        testing: lab_shared::testing(),
        big: lab_shared::big_folder(),
    }
}

#[tauri::command(async)]
fn list(path: String) -> Result<Vec<Entry>, String> {
    lab_shared::list(&path).map_err(|error| error.to_string())
}

#[tauri::command]
fn parent(path: String) -> Option<String> {
    lab_shared::parent(&path)
}

#[tauri::command(async)]
fn icon(extension: String) -> Response {
    let mut bytes = Vec::new();
    if let Some(picture) = lab_shared::program_icon(&extension) {
        let mut encoder = png::Encoder::new(&mut bytes, picture.width, picture.height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        if let Ok(mut writer) = encoder.write_header() {
            let _ = writer.write_image_data(&picture.rgba);
        }
    }
    Response::new(bytes)
}

#[tauri::command]
fn open_file(path: String) {
    lab_shared::open_file(&path);
}

#[tauri::command]
fn report(line: String) {
    lab_shared::report(&line);
}

fn main() {
    lab_shared::quit_with_parent();
    tauri::Builder::default()
        .invoke_handler(tauri::generate_handler![
            start, list, parent, icon, open_file, report
        ])
        .run(tauri::generate_context!())
        .unwrap();
}
