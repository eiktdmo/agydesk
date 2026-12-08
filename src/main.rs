mod app;
mod config;
mod duplicates;
mod search;

use app::AgyDeskApp;
use eframe::egui;

fn load_icon() -> Option<egui::IconData> {
    let bytes = include_bytes!("../assets/icon-64.png");
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (width, height) = img.dimensions();
    Some(egui::IconData {
        rgba: img.into_raw(),
        width,
        height,
    })
}

fn main() -> eframe::Result<()> {
    let mut viewport = egui::ViewportBuilder::default()
        .with_inner_size([920.0, 620.0])
        .with_min_inner_size([640.0, 420.0])
        .with_title("AgyDesk — Fast File Search & Duplicate Finder");

    if let Some(icon) = load_icon() {
        viewport = viewport.with_icon(icon);
    }

    let options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "AgyDesk",
        options,
        Box::new(|cc| Ok(Box::new(AgyDeskApp::new(cc)))),
    )
}
