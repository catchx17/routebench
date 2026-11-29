#![cfg_attr(
    all(target_os = "windows", not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

mod benchmark;
mod ui;

fn main() -> eframe::Result {
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/AppIcon.png"))
        .expect("valid bundled application icon");
    let viewport = eframe::egui::ViewportBuilder::default()
        .with_title("Routebench")
        .with_app_id("local.routebench.desktop")
        .with_icon(icon)
        .with_inner_size([1000.0, 820.0])
        .with_min_inner_size([780.0, 580.0]);
    eframe::run_native(
        "Routebench",
        eframe::NativeOptions {
            viewport,
            renderer: eframe::Renderer::Glow,
            ..Default::default()
        },
        Box::new(|context| Ok(Box::new(ui::Routebench::new(context)))),
    )
}
