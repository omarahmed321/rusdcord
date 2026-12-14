#![cfg_attr(windows, windows_subsystem = "windows")]

mod anim;
mod app;
mod backdrop;
mod files;
mod icons;
mod gateway;
mod markdown;
mod model;
mod notify;
mod net;
mod paste;
mod qr_login;
mod rtl_input;
mod video;
mod voicemsg;
mod voice;

// The system allocator measured lighter than mimalloc here (mimalloc's eager
// arenas got backed by 2 MB huge pages on Linux). On glibc we cap the number of
// malloc arenas so image-decoding threads don't each keep their own pool.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn tune_malloc() {
    unsafe extern "C" {
        fn mallopt(param: i32, value: i32) -> i32;
    }
    const M_ARENA_MAX: i32 = -8;
    // SAFETY: plain glibc call with valid arguments, made before other threads start.
    unsafe {
        mallopt(M_ARENA_MAX, 2);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn tune_malloc() {}

/// Bundled so Arabic shapes the same everywhere, whatever fonts the system has.
pub(crate) static FONTS: [&[u8]; 4] = [
    include_bytes!("../assets/fonts/NotoSans-Regular.ttf"),
    include_bytes!("../assets/fonts/NotoSans-Bold.ttf"),
    include_bytes!("../assets/fonts/NotoSansArabic-Regular.ttf"),
    include_bytes!("../assets/fonts/NotoSansArabic-Bold.ttf"),
];

fn main() -> iced::Result {
    tune_malloc();
    let args: Vec<String> = std::env::args().collect();
    if voice::test_cli(&args) || voice::stream_test_cli(&args) {
        return Ok(());
    }
    // Two async workers are plenty for one socket and a few downloads.
    if std::env::var_os("TOKIO_WORKER_THREADS").is_none() {
        // SAFETY: called first thing in main, before any other thread exists.
        unsafe { std::env::set_var("TOKIO_WORKER_THREADS", "2") };
    }
    // Draw on the CPU: tiny-skia is the only renderer compiled in.
    let app = iced::application(app::App::new, app::App::update, app::App::view)
        .title(app::App::title)
        .subscription(app::App::subscription)
        .theme(app::theme);
    FONTS
        .iter()
        .fold(app, |app, f| app.font(*f))
        .default_font(iced::Font::with_name("Noto Sans"))
        .window(window_settings())
        .antialiasing(false)
        .run()
}

fn window_settings() -> iced::window::Settings {
    iced::window::Settings {
        size: iced::Size::new(1100.0, 720.0),
        transparent: app::see_through(),
        min_size: Some(iced::Size::new(640.0, 420.0)),
        // Matches rusdcord.desktop, so Hyprland/GNOME/KDE group the window and window rules work.
        #[cfg(target_os = "linux")]
        platform_specific: iced::window::settings::PlatformSpecific { application_id: "rusdcord".into(), ..Default::default() },
        ..Default::default()
    }
}
