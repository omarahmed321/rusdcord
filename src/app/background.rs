//! Running in the background. Closing the window doesn't quit when a tray icon
//! is showing: the window (and the memory its pictures and surface hold) goes
//! away, but the gateway stays connected, so messages, notifications, sounds
//! and incoming calls still reach you. The tray icon brings the window back.

use iced::{Element, Task, window};

use super::*;
use crate::tray::TrayEvent;

#[derive(Debug, Clone)]
pub enum WindowMsg {
    Opened(window::Id),
    CloseRequested(window::Id),
    Closed(window::Id),
    Tray(TrayEvent),
    CloseToTray(bool),
    Autostart(bool),
}

#[derive(Default)]
pub struct Running {
    /// The main window, while there is one.
    pub window: Option<window::Id>,
    /// Whether a tray icon is showing, so there's a way back after closing.
    pub tray: bool,
    /// Keep running in the tray when the window is closed (Settings, on by default).
    pub close_to_tray: bool,
    /// Whether rusdcord starts when you sign in; read from the system, not
    /// our settings, so it stays right if you remove the entry by hand.
    pub autostart: bool,
    /// Why the last change to that failed, shown under the checkbox.
    pub autostart_error: Option<String>,
}

impl Running {
    pub fn load() -> Self {
        Running { close_to_tray: setting("tray").as_deref() != Some("0"), autostart: crate::autostart::enabled(), ..Running::default() }
    }
}

/// Opens the main window.
pub fn open_window() -> Task<Message> {
    let (_, opened) = window::open(crate::window_settings());
    opened.map(|id| Message::Window(WindowMsg::Opened(id)))
}

impl App {
    /// There is only one window, so every window shows the same app.
    pub fn view_window(&self, _: window::Id) -> Element<'_, Message> {
        self.view()
    }

    pub fn window_title(&self, _: window::Id) -> String {
        self.title()
    }

    pub(super) fn update_window(&mut self, m: WindowMsg) -> Task<Message> {
        match m {
            WindowMsg::Opened(id) => self.bg.window = Some(id),
            WindowMsg::CloseRequested(id) => {
                if !(self.bg.tray && self.bg.close_to_tray) {
                    return iced::exit();
                }
                return window::close(id);
            }
            WindowMsg::Closed(id) => {
                if self.bg.window == Some(id) {
                    self.bg.window = None;
                }
                // Nobody is looking now: notifications should fire for every chat.
                self.focused = false;
                // Pictures are only needed to draw; they come back when the window does.
                self.images = Images::default();
                self.faces = Images::default();
                self.anim_shown.clear();
                rusdcord_discord::mem::trim_heap();
            }
            WindowMsg::Tray(TrayEvent::Ready(ok)) => {
                self.bg.tray = ok;
                // Started minimized but there's no tray to come back from:
                // show the window, or rusdcord would run with no way in.
                if !ok && self.bg.window.is_none() {
                    return Task::batch([open_window(), self.load_faces(), self.load_images()]);
                }
            }
            WindowMsg::Tray(TrayEvent::Open) => {
                return match self.bg.window {
                    Some(id) => Task::batch([window::minimize(id, false), window::gain_focus(id)]),
                    None => Task::batch([open_window(), self.load_faces(), self.load_images()]),
                };
            }
            WindowMsg::Tray(TrayEvent::Quit) => return iced::exit(),
            WindowMsg::CloseToTray(on) => {
                self.bg.close_to_tray = on;
                save_setting("tray", if on { "1" } else { "0" });
            }
            WindowMsg::Autostart(on) => {
                self.bg.autostart_error = crate::autostart::set(on).err();
                self.bg.autostart = crate::autostart::enabled();
            }
        }
        Task::none()
    }

    /// Shows a red dot on the tray icon while anything is unread.
    pub(super) fn sync_tray(&self) {
        if let Some(s) = &self.store {
            crate::tray::set_unread(s.dm_unread() > 0 || s.guilds.iter().any(|g| s.guild_unread(g).1 > 0));
        }
    }
}
