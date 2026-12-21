//! Zest — a retro peer-to-peer-style desktop client for Spotify.

mod api;
mod backend;
mod theme;
mod ui;
mod engine;
mod x11icon;

use eframe::egui;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,zest=info"))
        .init();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("zest-net")
        .build()
        .expect("tokio runtime");

    // Same artwork as the desktop/menu icon (assets/zest.svg rendered to PNG).
    let icon = eframe::icon_data::from_png_bytes(include_bytes!("../assets/zest-256.png"))
        .unwrap_or_else(|_| egui::IconData { rgba: theme::icon_rgba(64), width: 64, height: 64 });
    x11icon::apply_in_background(icon.clone());
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Zest — Spotify, the old-fashioned way")
            .with_app_id("zest")
            .with_inner_size([1200.0, 780.0])
            .with_min_inner_size([860.0, 540.0])
            .with_icon(icon),
        ..Default::default()
    };

    eframe::run_native(
        "zest",
        options,
        Box::new(move |cc| {
            theme::apply(&cc.egui_ctx);
            let (tx, rx) = std::sync::mpsc::channel();
            let link = backend::UiLink { tx, ctx: cc.egui_ctx.clone() };
            let cmd = backend::spawn(&rt, link);
            Ok(Box::new(ui::App::new(rt, cmd, rx)))
        }),
    )
}
