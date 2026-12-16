//! The icon in the system tray, so rusdcord can keep running (and keep you
//! reachable) with its window closed, like Discord.
//!
//! - Linux: a StatusNotifierItem over D-Bus (`ksni`). KDE, Waybar, most
//!   panels, and GNOME with the AppIndicator extension show it.
//! - Windows: the notification area (`tray-icon`).
//! - Anywhere else, or with no tray host running, there is no icon and closing
//!   the window quits as before.
//!
//! The app only sees [`TrayEvent`]s from [`events`], and tells the icon about
//! unread messages with [`set_unread`].

use std::sync::atomic::{AtomicBool, Ordering};

use iced::futures::Stream;
use iced::futures::channel::mpsc::Sender;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayEvent {
    /// Whether the icon is showing. Without one, closing the window must
    /// quit, or there'd be no way back in.
    Ready(bool),
    /// Bring the window back (a click on the icon, or "Open rusdcord").
    Open,
    Quit,
}

/// Whether to draw the red dot. Read by the platform code when it changes.
static UNREAD: AtomicBool = AtomicBool::new(false);
#[cfg(target_os = "linux")]
static CHANGED: tokio::sync::Notify = tokio::sync::Notify::const_new();

/// Shows or hides the red dot on the icon; cheap to call on every update.
pub fn set_unread(on: bool) {
    if UNREAD.swap(on, Ordering::Relaxed) != on {
        #[cfg(target_os = "linux")]
        CHANGED.notify_one();
    }
}

/// The tray icon, run for as long as the subscription lives.
pub fn events() -> impl Stream<Item = TrayEvent> {
    iced::stream::channel(8, async |out: Sender<TrayEvent>| run(out).await)
}

const TITLE: &str = "rusdcord";
const OPEN: &str = "Open rusdcord";
const QUIT: &str = "Quit rusdcord";

/// The mark, with a red dot at the bottom right while something is unread.
fn picture(size: u32) -> Vec<u8> {
    let mut img = crate::logo::rgba(size);
    if UNREAD.load(Ordering::Relaxed) {
        let r = size as f32 * 0.22;
        let c = size as f32 - r - 0.5;
        for y in 0..size {
            for x in 0..size {
                let d = ((x as f32 + 0.5 - c).powi(2) + (y as f32 + 0.5 - c).powi(2)).sqrt();
                let a = (r - d + 0.5).clamp(0.0, 1.0);
                if a > 0.0 {
                    let px = &mut img[((y * size + x) * 4) as usize..][..4];
                    for (v, dot) in px.iter_mut().zip([0xf2u8, 0x3f, 0x43, 0xff]) {
                        *v = (*v as f32 * (1.0 - a) + dot as f32 * a) as u8;
                    }
                }
            }
        }
    }
    img
}

#[cfg(target_os = "linux")]
async fn run(mut out: Sender<TrayEvent>) {
    use iced::futures::SinkExt;
    use ksni::TrayMethods;

    struct Icon {
        tx: Sender<TrayEvent>,
    }

    impl ksni::Tray for Icon {
        fn id(&self) -> String {
            TITLE.into()
        }
        fn title(&self) -> String {
            TITLE.into()
        }
        fn icon_pixmap(&self) -> Vec<ksni::Icon> {
            // Two sizes, so the panel can pick the sharper one.
            [32, 64]
                .into_iter()
                .map(|s| {
                    // ksni wants ARGB in network order; ours is RGBA.
                    let mut data = picture(s);
                    data.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p.rotate_right(1));
                    ksni::Icon { width: s as i32, height: s as i32, data }
                })
                .collect()
        }
        fn activate(&mut self, _x: i32, _y: i32) {
            let _ = self.tx.try_send(TrayEvent::Open);
        }
        fn menu(&self) -> Vec<ksni::MenuItem<Self>> {
            use ksni::menu::StandardItem;
            let item = |label: &str, ev: TrayEvent| {
                StandardItem {
                    label: label.into(),
                    activate: Box::new(move |t: &mut Self| {
                        let _ = t.tx.try_send(ev);
                    }),
                    ..Default::default()
                }
                .into()
            };
            vec![item(OPEN, TrayEvent::Open), ksni::MenuItem::Separator, item(QUIT, TrayEvent::Quit)]
        }
    }

    match (Icon { tx: out.clone() }).spawn().await {
        Ok(handle) => {
            let _ = out.send(TrayEvent::Ready(true)).await;
            loop {
                CHANGED.notified().await;
                // Asking for an update makes the panel fetch the new picture.
                handle.update(|_| ()).await;
            }
        }
        Err(_) => {
            let _ = out.send(TrayEvent::Ready(false)).await;
        }
    }
}

#[cfg(windows)]
async fn run(mut out: Sender<TrayEvent>) {
    use iced::futures::SinkExt;
    let (ready_tx, ready_rx) = iced::futures::channel::oneshot::channel();
    let tx = out.clone();
    // The icon belongs to the thread that made it, and that thread must pump
    // window messages for clicks to arrive, so it gets a thread of its own.
    let _ = std::thread::Builder::new().name("tray".into()).spawn(move || windows::run(tx, ready_tx));
    let ok = ready_rx.await.unwrap_or(false);
    let _ = out.send(TrayEvent::Ready(ok)).await;
}

#[cfg(windows)]
mod windows {
    use std::sync::Mutex;
    use std::sync::atomic::Ordering;

    use iced::futures::channel::{mpsc::Sender, oneshot};
    use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
    use tray_icon::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, TranslateMessage,
    };

    use super::{OPEN, QUIT, TITLE, TrayEvent, UNREAD, picture};

    fn icon() -> Option<tray_icon::Icon> {
        tray_icon::Icon::from_rgba(picture(32), 32, 32).ok()
    }

    pub fn run(tx: Sender<TrayEvent>, ready: oneshot::Sender<bool>) {
        let menu = Menu::new();
        let open = MenuItem::new(OPEN, true, None);
        let quit = MenuItem::new(QUIT, true, None);
        let built = menu
            .append_items(&[&open, &PredefinedMenuItem::separator(), &quit])
            .ok()
            .and_then(|()| TrayIconBuilder::new().with_tooltip(TITLE).with_icon(icon()?).with_menu(Box::new(menu)).build().ok());
        let Some(tray) = built else {
            let _ = ready.send(false);
            return;
        };
        let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
        let menu_tx = Mutex::new(tx.clone());
        MenuEvent::set_event_handler(Some(move |e: MenuEvent| {
            let ev = if e.id == open_id {
                TrayEvent::Open
            } else if e.id == quit_id {
                TrayEvent::Quit
            } else {
                return;
            };
            let _ = menu_tx.lock().unwrap_or_else(|e| e.into_inner()).try_send(ev);
        }));
        let click_tx = Mutex::new(tx);
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| {
            if let TrayIconEvent::Click { button: MouseButton::Left, button_state: MouseButtonState::Up, .. } = e {
                let _ = click_tx.lock().unwrap_or_else(|e| e.into_inner()).try_send(TrayEvent::Open);
            }
        }));
        let _ = ready.send(true);
        let mut shown = false;
        loop {
            // Sleep until a window message comes, or half a second passes to
            // look at the unread dot.
            // SAFETY: no handles are passed; this only waits on this thread's queue.
            unsafe { MsgWaitForMultipleObjects(0, std::ptr::null(), 0, 500, QS_ALLINPUT) };
            // SAFETY: the standard message pump, on the thread that owns the icon.
            unsafe {
                let mut msg: MSG = std::mem::zeroed();
                while PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_REMOVE) != 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            let unread = UNREAD.load(Ordering::Relaxed);
            if unread != shown {
                shown = unread;
                let _ = tray.set_icon(icon());
            }
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
async fn run(mut out: Sender<TrayEvent>) {
    use iced::futures::SinkExt;
    let _ = out.send(TrayEvent::Ready(false)).await;
}
