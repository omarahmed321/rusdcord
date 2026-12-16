//! Right-click menus on servers, channels, DMs and messages, as in Discord:
//! mark everything read (or a message unread), mute, copy a link or an id,
//! or close a DM.
//!
//! iced tells a widget that it was right-clicked but not where, and a
//! message for every pointer move would rebuild the whole view each time.
//! So the pointer's last position is kept in a pair of atomics, written
//! straight from the event listener, and read once when a menu opens.

use std::sync::atomic::{AtomicU32, Ordering};

use iced::widget::{Space, button, column, container, mouse_area, text};
use iced::{Background, Border, Color, Element, Length, Padding, Point, Task};

use super::*;
use crate::net::MuteTarget;

/// Width of the menu, about Discord's.
const WIDTH: f32 = 188.0;
/// Height of one item, used to keep the menu inside the window.
const ITEM: f32 = 32.0;

static CURSOR_X: AtomicU32 = AtomicU32::new(0);
static CURSOR_Y: AtomicU32 = AtomicU32::new(0);
static WINDOW_W: AtomicU32 = AtomicU32::new(0);
static WINDOW_H: AtomicU32 = AtomicU32::new(0);

/// Remembers where the pointer is; called for every move.
pub fn track_cursor(p: Point) {
    CURSOR_X.store(p.x.to_bits(), Ordering::Relaxed);
    CURSOR_Y.store(p.y.to_bits(), Ordering::Relaxed);
}

/// Remembers the window size, so a menu opened near an edge stays on screen.
pub fn track_window(size: iced::Size) {
    WINDOW_W.store(size.width.to_bits(), Ordering::Relaxed);
    WINDOW_H.store(size.height.to_bits(), Ordering::Relaxed);
}

fn load(a: &AtomicU32) -> f32 {
    f32::from_bits(a.load(Ordering::Relaxed))
}

/// Where the pointer was last seen, for anything that opens beside it.
pub(super) fn cursor() -> Point {
    Point::new(load(&CURSOR_X), load(&CURSOR_Y))
}

/// What was right-clicked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Target {
    Guild(u64),
    /// A server channel, a DM or a group DM.
    Channel(u64),
    /// A message: (channel, message).
    Message(u64, u64),
    /// A person, on a message or in the member list, with the server they
    /// were clicked in, so their card shows that server's roles.
    User(u64, Option<u64>),
}

#[derive(Debug, Clone)]
pub enum MenuMsg {
    Open(Target),
    Close,
    MarkRead,
    Mute(bool),
    /// A server's notification setting.
    Notify(model::NotifyLevel),
    CopyLink,
    CloseDm,
    /// Marks a message and everything after it unread.
    MarkUnread,
    /// A plain click on a message; with Alt held it's Mark Unread.
    AltClick(u64, u64),
    CopyId,
    /// Puts `<@id>` in the message box, as Discord's Mention does.
    Mention,
    /// A message tool's own action (reply, pin, delete…), run once the
    /// menu has closed.
    Run(Box<Message>),
    /// A request to Discord failed; undo what we showed and say why.
    Failed(Target, bool, String),
    /// Setting a server's notifications failed: put back the old one.
    NotifyFailed(u64, model::NotifyLevel, String),
}

pub struct Menu {
    at: Point,
    target: Target,
}

/// One entry: its label, what it does, and whether it's red (Discord colours
/// the ones that remove something).
struct Item {
    label: &'static str,
    msg: MenuMsg,
    danger: bool,
}

impl App {
    pub(super) fn update_menu(&mut self, m: MenuMsg) -> Task<Message> {
        let token = self.token.clone().unwrap_or_default();
        match m {
            MenuMsg::Open(target) => {
                self.menu = Some(Menu { at: cursor(), target });
                return Task::none();
            }
            MenuMsg::Failed(target, was, why) => {
                if let Some(store) = &mut self.store {
                    match target {
                        Target::Guild(g) => store.set_guild_muted(g, was),
                        Target::Channel(c) => store.set_channel_muted(c, was),
                        Target::Message(..) | Target::User(..) => {}
                    }
                }
                self.home.error = Some(why);
                return Task::none();
            }
            MenuMsg::NotifyFailed(guild, was, why) => {
                if let Some(store) = &mut self.store {
                    store.notify.insert(guild, was);
                }
                self.home.error = Some(why);
                return Task::none();
            }
            MenuMsg::Run(m) => {
                self.menu = None;
                return self.update(*m);
            }
            MenuMsg::Mention => {
                let Some(Menu { target: Target::User(u, _), .. }) = self.menu.take() else {
                    return Task::none();
                };
                // After what's typed, with a space either side so it stays
                // its own word.
                let mut s = self.composer.clone();
                if !s.is_empty() && !s.ends_with(' ') {
                    s.push(' ');
                }
                s.push_str(&format!("<@{u}> "));
                let input = self.input.clone();
                return Task::batch([
                    self.update(Message::Composer(s)),
                    iced::widget::operation::focus(input.clone()),
                    iced::widget::operation::move_cursor_to_end(input),
                ]);
            }
            MenuMsg::AltClick(c, id) => {
                if !self.keys.alt() {
                    return Task::none();
                }
                self.menu = Some(Menu { at: Point::ORIGIN, target: Target::Message(c, id) });
                return self.update_menu(MenuMsg::MarkUnread);
            }
            MenuMsg::MarkUnread => {
                let Some(Menu { target: Target::Message(c, id), .. }) = self.menu.take() else {
                    return Task::none();
                };
                let Some(store) = &mut self.store else {
                    return Task::none();
                };
                let mentions = store.mark_unread(c, id);
                // Stay unread while this channel is open, as Discord does,
                // until it's left or something new is sent here.
                self.held_unread = Some(c);
                self.home.unread_from = Some((c, id - 1));
                return Task::perform(net::ack_manual(token, c, id - 1, mentions), |_| Message::Done);
            }
            _ => {}
        }
        let (Some(menu), Some(store)) = (self.menu.take(), &mut self.store) else {
            return Task::none();
        };
        match m {
            MenuMsg::MarkRead => {
                let channels: Vec<u64> = match menu.target {
                    Target::Guild(g) => store.guilds.iter().find(|x| x.id == g).map(|g| g.channels.clone()).unwrap_or_default(),
                    Target::Channel(c) | Target::Message(c, _) => vec![c],
                    Target::User(..) => return Task::none(),
                };
                ack_all(token, store.mark_read(&channels))
            }
            MenuMsg::Mute(on) => {
                let target = menu.target;
                let net_target = match target {
                    Target::Guild(g) => {
                        store.set_guild_muted(g, on);
                        MuteTarget::Guild(g)
                    }
                    Target::User(..) => return Task::none(),
                    Target::Channel(c) | Target::Message(c, _) => {
                        store.set_channel_muted(c, on);
                        MuteTarget::Channel { guild: store.channels.get(&c).and_then(|c| c.guild), channel: c }
                    }
                };
                Task::perform(net::set_muted(token, net_target, on), move |r| match r {
                    Ok(()) => Message::Done,
                    Err(e) => Message::Menu(MenuMsg::Failed(target, !on, format!("Couldn't change notifications: {e}"))),
                })
            }
            MenuMsg::Notify(level) => {
                let Target::Guild(g) = menu.target else {
                    return Task::none();
                };
                let was = store.notify.insert(g, level).unwrap_or_default();
                Task::perform(net::set_notify(token, g, level.code()), move |r| match r {
                    Ok(()) => Message::Done,
                    Err(e) => Message::Menu(MenuMsg::NotifyFailed(g, was, format!("Couldn't change notifications: {e}"))),
                })
            }
            MenuMsg::CopyLink => {
                let place = |c: u64| store.channels.get(&c).and_then(|c| c.guild).map_or_else(|| "@me".to_owned(), |g| g.to_string());
                let link = match menu.target {
                    Target::Guild(g) => format!("https://discord.com/channels/{g}"),
                    Target::Channel(c) => format!("https://discord.com/channels/{}/{c}", place(c)),
                    Target::Message(c, m) => format!("https://discord.com/channels/{}/{c}/{m}", place(c)),
                    Target::User(u, _) => format!("https://discord.com/users/{u}"),
                };
                iced::clipboard::write(link)
            }
            MenuMsg::CopyId => iced::clipboard::write(match menu.target {
                Target::Guild(id) | Target::Channel(id) | Target::Message(_, id) | Target::User(id, _) => id.to_string(),
            }),
            MenuMsg::CloseDm => {
                let Target::Channel(c) = menu.target else {
                    return Task::none();
                };
                // The gateway would remove it too, but closing it here at
                // once is what the click should feel like.
                store.remove_channel(c);
                if self.channel == Some(c) {
                    self.channel = None;
                }
                Task::perform(net::close_dm(token, c), |r| match r {
                    Ok(()) => Message::Done,
                    Err(e) => Message::Home(HomeMsg::Done(Err(format!("Couldn't close the DM: {e}")))),
                })
            }
            MenuMsg::Open(_)
            | MenuMsg::Close
            | MenuMsg::Failed(..)
            | MenuMsg::NotifyFailed(..)
            | MenuMsg::Run(_)
            | MenuMsg::MarkUnread
            | MenuMsg::AltClick(..)
            | MenuMsg::Mention => Task::none(),
        }
    }

    /// The menu that's open, if any, as a layer over the whole window. A
    /// click anywhere outside it closes it.
    pub(super) fn menu_view<'a>(&'a self, store: &'a Store) -> Option<Element<'a, Message>> {
        let menu = self.menu.as_ref()?;
        let items = items(store, menu.target);
        let n = items.len() as f32;
        let mut col = column![].spacing(2);
        for it in items {
            col = col.push(
                button(text(it.label).size(14))
                    .width(Length::Fill)
                    .padding([6, 8])
                    .style(move |_, s| menu_item_style(it.danger, s))
                    .on_press(Message::Menu(it.msg)),
            );
        }
        let card = container(col).padding(6).width(WIDTH).style(|_| container::Style {
            background: Some(Background::Color(PANEL)),
            border: Border { radius: 6.0.into(), width: 1.0, color: LINE },
            shadow: iced::Shadow { color: Color::from_rgba8(0, 0, 0, 0.5), offset: iced::Vector::new(0.0, 6.0), blur_radius: 18.0 },
            ..Default::default()
        });
        let at = keep_inside(menu.at, iced::Size::new(WIDTH + 12.0, n * ITEM + 12.0));
        let placed = container(card).padding(Padding { top: at.y, left: at.x, right: 0.0, bottom: 0.0 });
        let backdrop = mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill))
            .on_press(Message::Menu(MenuMsg::Close))
            .on_right_press(Message::Menu(MenuMsg::Close));
        Some(iced::widget::Stack::new().push(backdrop).push(placed).width(Length::Fill).height(Length::Fill).into())
    }
}

/// Moves a menu of `size` opened at `at` left or up just enough that it
/// fits the window, as Discord's menus flip near the edges.
pub(super) fn keep_inside(at: Point, size: iced::Size) -> Point {
    let (w, h) = (load(&WINDOW_W), load(&WINDOW_H));
    let x = if w > 0.0 && at.x + size.width > w { (at.x - size.width).max(0.0) } else { at.x };
    let y = if h > 0.0 && at.y + size.height > h { (h - size.height).max(0.0) } else { at.y };
    Point::new(x, y)
}

/// The entries for what was clicked, in Discord's order.
fn items(store: &Store, target: Target) -> Vec<Item> {
    match target {
        Target::Message(c, id) => return message_items(store, c, id),
        Target::User(u, g) => return user_items(store, u, g),
        _ => {}
    }
    let mut out = Vec::new();
    let (unread, muted, kind) = match target {
        Target::Guild(g) => {
            let g = store.guilds.iter().find(|x| x.id == g);
            let unread = g.is_some_and(|g| store.guild_unread(g) != (false, 0));
            (unread, g.is_some_and(|g| g.muted), "Server")
        }
        Target::Channel(c) => {
            let ch = store.channels.get(&c);
            let unread = ch.is_some_and(|ch| store.is_unread(ch)) || store.mentions(c) > 0;
            let kind = match ch {
                Some(ch) if ch.guild.is_some() => "Channel",
                _ => "Conversation",
            };
            (unread, ch.is_some_and(|ch| ch.muted), kind)
        }
        Target::Message(..) | Target::User(..) => unreachable!("handled above"),
    };
    if unread {
        out.push(Item { label: "Mark As Read", msg: MenuMsg::MarkRead, danger: false });
    }
    let label = match (muted, kind) {
        (false, "Server") => "Mute Server",
        (true, "Server") => "Unmute Server",
        (false, "Channel") => "Mute Channel",
        (true, "Channel") => "Unmute Channel",
        (false, _) => "Mute Conversation",
        (true, _) => "Unmute Conversation",
    };
    out.push(Item { label, msg: MenuMsg::Mute(!muted), danger: false });
    // Discord's Notification Settings for a server, the current one ticked.
    if let Target::Guild(g) = target {
        let now = store.notify.get(&g).copied().unwrap_or_default();
        for (level, on, off) in [
            (model::NotifyLevel::All, "✓ All Messages", "All Messages"),
            (model::NotifyLevel::Mentions, "✓ Only @mentions", "Only @mentions"),
            (model::NotifyLevel::Nothing, "✓ Nothing", "Nothing"),
        ] {
            out.push(Item { label: if now == level { on } else { off }, msg: MenuMsg::Notify(level), danger: false });
        }
    }
    out.push(Item { label: "Copy Link", msg: MenuMsg::CopyLink, danger: false });
    // Only one-to-one DMs close; leaving a group is a bigger step that
    // Discord asks about, so it isn't offered here.
    if let Target::Channel(c) = target
        && store.channels.get(&c).is_some_and(|c| c.dm_user.is_some())
    {
        out.push(Item { label: "Close DM", msg: MenuMsg::CloseDm, danger: true });
    }
    // Discord ends every menu with the id, for bots and support tickets.
    let label = match kind {
        "Server" => "Copy Server ID",
        "Channel" => "Copy Channel ID",
        _ => "Copy Conversation ID",
    };
    out.push(Item { label, msg: MenuMsg::CopyId, danger: false });
    out
}

/// A person's menu, in Discord's order. Mention needs somewhere to type,
/// so it's left out where the open channel can't take messages.
fn user_items(store: &Store, user: u64, guild: Option<u64>) -> Vec<Item> {
    let run = |msg: Message| MenuMsg::Run(Box::new(msg));
    let mut out = vec![Item { label: "Profile", msg: run(Message::Popout(Some((user, guild)))), danger: false }];
    if user != store.me {
        out.push(Item { label: "Message", msg: run(Message::Home(HomeMsg::Message(user))), danger: false });
    }
    if guild.is_some() {
        out.push(Item { label: "Mention", msg: MenuMsg::Mention, danger: false });
    }
    out.push(Item { label: "Copy User ID", msg: MenuMsg::CopyId, danger: false });
    out
}

/// A message's menu: the hover tools again, plus Mark Unread and the ids.
fn message_items(store: &Store, channel: u64, id: u64) -> Vec<Item> {
    let Some(m) = store.messages.get(&channel).and_then(|l| l.iter().find(|m| m.id == id)) else {
        return Vec::new();
    };
    let run = |msg: ChatMsg| MenuMsg::Run(Box::new(Message::Chat(msg)));
    let mut out = vec![
        Item { label: "Add Reaction", msg: run(ChatMsg::Picker(id)), danger: false },
        Item { label: "Reply", msg: run(ChatMsg::Reply(id)), danger: false },
        Item { label: "Forward", msg: run(ChatMsg::Forward(id)), danger: false },
    ];
    if !m.content.is_empty() {
        out.push(Item { label: "Copy Text", msg: run(ChatMsg::Copy(id)), danger: false });
    }
    let pin = if m.pinned { "Unpin Message" } else { "Pin Message" };
    out.push(Item { label: pin, msg: run(ChatMsg::Pin(id, !m.pinned)), danger: false });
    out.push(Item { label: "Mark Unread", msg: MenuMsg::MarkUnread, danger: false });
    out.push(Item { label: "Copy Message Link", msg: MenuMsg::CopyLink, danger: false });
    out.push(Item { label: "Copy Message ID", msg: MenuMsg::CopyId, danger: false });
    if m.author_id == store.me && matches!(m.kind, 0 | 19) {
        out.push(Item { label: "Edit Message", msg: run(ChatMsg::Edit(id)), danger: false });
        out.push(Item { label: "Delete Message", msg: run(ChatMsg::AskDelete(id)), danger: true });
    }
    out
}

fn menu_item_style(danger: bool, s: button::Status) -> button::Style {
    let hot = matches!(s, button::Status::Hovered | button::Status::Pressed);
    button::Style {
        background: hot.then_some(Background::Color(if danger { RED } else { ACCENT })),
        text_color: if hot {
            Color::WHITE
        } else if danger {
            RED
        } else {
            TEXT
        },
        border: Border { radius: 3.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Tells Discord about channels just marked read: one request for one
/// channel, the bulk one for more.
pub(super) fn ack_all(token: String, read: Vec<(u64, u64)>) -> Task<Message> {
    match read.as_slice() {
        [] => Task::none(),
        [(c, m)] => Task::perform(net::ack(token, *c, *m), |_| Message::Done),
        _ => Task::perform(net::ack_bulk(token, read), |_| Message::Done),
    }
}
