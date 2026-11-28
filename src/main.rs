#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod backup;
mod catalog;
mod naming;
mod settings;
mod ui;

use egui::IconData;
use std::sync::Arc;

const APP_ICON_PNG: &[u8] = include_bytes!("../assets/craftbackup.png");

fn load_window_icon() -> Option<Arc<IconData>> {
    let img = image::load_from_memory(APP_ICON_PNG).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(Arc::new(IconData {
        rgba: img.into_raw(),
        width,
        height,
    }))
}

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_title(concat!("CraftBackup v", env!("CARGO_PKG_VERSION")))
        .with_inner_size([940.0, 720.0])
        .with_min_inner_size([720.0, 520.0]);

    if let Some(icon) = load_window_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "CraftBackup",
        options,
        Box::new(|cc| Ok(Box::new(ui::CraftBackupApp::new(cc)))),
    )
}
