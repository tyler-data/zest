//! Zest — a retro peer-to-peer-style desktop client for Spotify.

mod api;
mod backend;
mod theme;
mod ui;
mod x11;

use eframe::egui;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn,zest=info"))
        .init();

    if std::env::args().any(|a| a == "--minimize-spotify") {
        println!("minimized {} Spotify window(s)", x11::minimize_spotify_windows());
        return Ok(());
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("zest-net")
        .build()
        .expect("tokio runtime");

    let icon = egui::IconData { rgba: theme::icon_rgba(64), width: 64, height: 64 };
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
