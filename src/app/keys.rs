//! Discord's keyboard shortcuts: moving between channels and servers without
//! the mouse, marking things read, muting, and the Ctrl+/ list of them all.
//! `listen` in app.rs turns key presses into these messages; the moves are
//! worked out here from what the side list shows, so a shortcut never lands
//! on a channel the list hides.

use iced::widget::{column, container, mouse_area, row, text};
use iced::{Alignment, Background, Color, Element, Length, Task};

use super::*;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum KeyMsg {
    /// Alt+Up/Down: the channel above or below.
    Channel(i32),
    /// Alt+Shift+Up/Down: the next unread channel that way.
    Unread(i32),
    /// Ctrl+Alt+Up/Down: the server above or below, Direct Messages first.
    Server(i32),
    /// Shift+Escape: everything in the open server read.
    MarkServerRead,
    /// Ctrl+/: shows or hides the list of shortcuts.
    Help,
}

/// What the help list shows, in Discord's own words where it has them.
const SHORTCUTS: [(&str, &str); 20] = [
    ("Ctrl + K", "Find or start a conversation"),
    ("Alt + ↑ / ↓", "Previous or next channel"),
    ("Alt + Shift + ↑ / ↓", "Previous or next unread channel"),
    ("Ctrl + Alt + ↑ / ↓", "Previous or next server"),
    ("Shift + Esc", "Mark server read"),
    ("Esc", "Close what's open, cancel a reply or edit"),
    ("↑", "Edit your last message"),
    ("Alt + Click", "Mark a message unread"),
    ("Shift + Delete", "Delete a message without asking"),
    ("Tab", "Take the first suggestion"),
    ("Ctrl + V", "Paste a picture or file"),
    ("Ctrl + Shift + M", "Mute or unmute"),
    ("Ctrl + Shift + D", "Deafen or undeafen"),
    ("Ctrl + E", "Emoji picker"),
    ("Ctrl + G", "GIF picker"),
    ("Ctrl + I", "Inbox"),
    ("Ctrl + P", "Pinned messages"),
    ("Ctrl + U", "Member list"),
    ("Ctrl + Shift + U", "Upload a file"),
    ("Ctrl + /", "Show these shortcuts"),
];

/// The channels the side list shows for a server, top to bottom, that a
/// shortcut can open: no categories, no voice rooms and no forum posts
/// (those live inside their forum).
fn openable(store: &Store, guild: Option<u64>) -> Vec<u64> {
    let ids = match guild.and_then(|g| store.guilds.iter().find(|x| x.id == g)) {
        Some(g) => &g.channels,
        None => &store.dms,
    };
    ids.iter()
        .filter_map(|id| store.channels.get(id))
        .filter(|c| c.visible && (c.is_text() || c.kind == 15))
        .filter(|c| !(c.is_thread() && c.parent.and_then(|p| store.channels.get(&p)).is_some_and(|p| p.kind == 15)))
        .map(|c| c.id)
        .collect()
}

/// The one `step` places from `from` in `list`, wrapping round at the ends
/// like Discord; `keep` skips those that don't qualify.
fn step_from(list: &[u64], from: Option<u64>, step: i32, keep: impl Fn(u64) -> bool) -> Option<u64> {
    let n = list.len() as i32;
    if n == 0 {
        return None;
    }
    // With nothing open, Down starts at the top and Up at the bottom.
    let start = from.and_then(|f| list.iter().position(|x| *x == f)).map_or(if step > 0 { -1 } else { n }, |i| i as i32);
    (1..=n).map(|k| list[(start + k * step.signum()).rem_euclid(n) as usize]).find(|id| keep(*id))
}

/// Direct Messages (None) and then every server in rail order, folders opened.
fn servers(store: &Store) -> Vec<Option<u64>> {
    let mut out = vec![None];
    for entry in store.rail() {
        match entry {
            model::RailEntry::Guild(g) => out.push(Some(g.id)),
            model::RailEntry::Folder(_, inside) => out.extend(inside.into_iter().map(|g| Some(g.id))),
        }
    }
    out
}

impl App {
    pub(super) fn update_keys(&mut self, m: KeyMsg) -> Task<Message> {
        let Some(store) = &self.store else {
            return Task::none();
        };
        match m {
            KeyMsg::Channel(step) => {
                let list = openable(store, self.guild);
                if let Some(id) = step_from(&list, self.channel, step, |_| true) {
                    return self.update(Message::SelectChannel(id));
                }
            }
            KeyMsg::Unread(step) => {
                let list = openable(store, self.guild);
                let unread = |id: u64| store.channels.get(&id).is_some_and(|c| store.is_unread(c) && !c.muted);
                if let Some(id) = step_from(&list, self.channel, step, unread) {
                    return self.update(Message::SelectChannel(id));
                }
            }
            KeyMsg::Server(step) => {
                let list = servers(store);
                let at = list.iter().position(|g| *g == self.guild).unwrap_or(0) as i32;
                let next = list[(at + step.signum()).rem_euclid(list.len() as i32) as usize];
                return self.update(Message::SelectGuild(next));
            }
            KeyMsg::MarkServerRead => {
                let token = self.tok();
                if let (Some(g), Some(store)) = (self.guild, &mut self.store) {
                    let channels = store.guilds.iter().find(|x| x.id == g).map(|g| g.channels.clone()).unwrap_or_default();
                    return menu::ack_all(token, store.mark_read(&channels));
                }
            }
            KeyMsg::Help => self.ui.shortcuts = !self.ui.shortcuts,
        }
        Task::none()
    }

    /// The Ctrl+/ list over the app; a click outside closes it.
    pub(super) fn shortcuts_view<'a>(&self) -> Option<Element<'a, Message>> {
        if !self.ui.shortcuts {
            return None;
        }
        let mut list = column![text("Keyboard Shortcuts").size(20).font(BOLD).color(Color::WHITE)].spacing(10).width(460);
        for (keys, what) in SHORTCUTS {
            list = list.push(
                row![
                    text(what).size(14).color(MUTED).width(Length::Fill),
                    container(text(keys).size(12).font(BOLD).color(Color::WHITE)).padding([3, 8]).style(|_| rounded(BG_INPUT, 4.0)),
                ]
                .align_y(Alignment::Center),
            );
        }
        let card = mouse_area(container(list).padding(24).style(|_| rounded(BG_SIDE, 8.0))).on_press(Message::Ignore);
        let backdrop = container(card).center(Length::Fill).style(|_| container::Style {
            background: Some(Background::Color(Color::from_rgba(0.0, 0.0, 0.0, 0.7))),
            ..Default::default()
        });
        Some(mouse_area(backdrop).on_press(Message::Keys(KeyMsg::Help)).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_wrap_and_skip() {
        let list = [1, 2, 3, 4];
        assert_eq!(step_from(&list, Some(2), 1, |_| true), Some(3));
        assert_eq!(step_from(&list, Some(4), 1, |_| true), Some(1));
        assert_eq!(step_from(&list, Some(1), -1, |_| true), Some(4));
        assert_eq!(step_from(&list, None, 1, |_| true), Some(1));
        assert_eq!(step_from(&list, None, -1, |_| true), Some(4));
        // Only 4 is unread: Down from 1 skips to it; from 4 it comes round to itself.
        assert_eq!(step_from(&list, Some(1), 1, |id| id == 4), Some(4));
        assert_eq!(step_from(&list, Some(4), 1, |id| id == 4), Some(4));
        assert_eq!(step_from(&list, Some(1), 1, |_| false), None);
    }
}
