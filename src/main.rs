#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod autostart;
mod backdrop;
mod files;
mod icons;
mod logo;
mod notify;
mod paste;
mod rtl_input;
mod tray;

// The libraries keep their module names here, so `crate::model` and friends
// read the same in the app as they did before the split.
use rusdcord_discord::{anim, gateway, markdown, model, net, qr_login};
use rusdcord_media::{sounds, video, voice, voicemsg};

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
    // A daemon rather than an application, so closing the window can leave
    // rusdcord running in the tray; the app opens (and reopens) its window.
    // Draw on the CPU: tiny-skia is the only renderer compiled in.
    let app = iced::daemon(app::App::new, app::App::update, app::App::view_window)
        .title(app::App::window_title)
        .subscription(app::App::subscription)
        .theme(|app: &app::App, _| app::theme(app));
    FONTS.iter().fold(app, |app, f| app.font(*f)).default_font(iced::Font::with_name("Noto Sans")).antialiasing(false).run()
}

pub(crate) fn window_settings() -> iced::window::Settings {
    iced::window::Settings {
        size: iced::Size::new(1100.0, 720.0),
        icon: iced::window::icon::from_rgba(logo::rgba(64), 64, 64).ok(),
        // The app decides: hide to the tray, or quit when there's no tray.
        exit_on_close_request: false,
        transparent: app::see_through(),
        min_size: Some(iced::Size::new(640.0, 420.0)),
        // Matches rusdcord.desktop, so Hyprland/GNOME/KDE group the window and window rules work.
        #[cfg(target_os = "linux")]
        platform_specific: iced::window::settings::PlatformSpecific { application_id: "rusdcord".into(), ..Default::default() },
        ..Default::default()
    }
}
