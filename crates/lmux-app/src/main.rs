//! `lmux-app`: the window onto the sessions held by `lmuxd`.
// No console window behind the app on Windows.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod backend;
mod drag;
mod input;
mod overlay;
mod panes;
mod settings_ui;
mod sidebar;
mod terminal_view;
mod theme;
mod toasts;
mod update;
mod updates_ui;

use gpui::{
    App, AppContext, Bounds, TitlebarOptions, WindowBounds, WindowDecorations, WindowOptions, px,
    size,
};
use lmux_core::config::Config;

fn main() -> anyhow::Result<()> {
    let config = Config::load();
    update::clean_up();
    // Fail with a readable message before opening a window.
    let connection = backend::connect()?;
    gpui_platform::application().run(move |cx: &mut App| {
        let fonts = cx.text_system().all_font_names();
        cx.set_global(theme::Settings::new(&config, &fonts));
        app::bind_keys(cx);
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let bounds = Bounds::centered(None, size(px(1200.), px(780.)), cx);
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            titlebar: Some(TitlebarOptions {
                title: Some("lmux".into()),
                ..Default::default()
            }),
            app_id: Some("lmux".into()),
            window_min_size: Some(size(px(480.), px(320.))),
            window_decorations: Some(WindowDecorations::Server),
            ..Default::default()
        };
        let opened = cx.open_window(options, |window, cx| {
            cx.new(|cx| app::LmuxApp::new(connection, window, cx))
        });
        if let Err(err) = opened {
            eprintln!("lmux-app: cannot open a window: {err:#}");
            cx.quit();
        }
        cx.activate(true);
    });
    Ok(())
}
