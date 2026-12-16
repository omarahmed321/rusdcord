//! Discord's Quick Switcher: Ctrl+K, type part of a name, Enter to go there.
//! It looks through DMs, groups and the text channels you can see, so you
//! can jump anywhere without hunting through the server list.

use iced::widget::{Space, button, column, container, operation, row, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Task};

use super::*;
use crate::model::Channel;

/// How many places the list shows; Discord shows about this many too.
const SHOWN: usize = 8;
pub(super) const FIELD_ID: &str = "quick-switcher";

#[derive(Debug, Clone)]
pub enum SwitchMsg {
    Toggle,
    Text(String),
    /// Enter: go to the best match.
    Go,
    Open(u64),
}

/// One place to jump to.
pub struct Place {
    pub channel: u64,
    pub name: String,
    /// The server it's in, or nothing for DMs.
    pub server: Option<String>,
}

impl App {
    pub(super) fn update_switcher(&mut self, m: SwitchMsg) -> Task<Message> {
        match m {
            SwitchMsg::Toggle => {
                // Closing or reopening it drops a forward that wasn't sent.
                self.forwarding = None;
                if self.switcher.take().is_none() && self.store.is_some() {
                    self.switcher = Some(String::new());
                    return operation::focus(FIELD_ID);
                }
            }
            SwitchMsg::Text(t) => self.switcher = Some(t),
            SwitchMsg::Go => {
                if let Some(p) = self.store.as_ref().zip(self.switcher.as_deref()).and_then(|(s, q)| places(s, q).into_iter().next()) {
                    return self.update_switcher(SwitchMsg::Open(p.channel));
                }
            }
            SwitchMsg::Open(c) => {
                self.switcher = None;
                // Picking a place for a forward sends it there, and opens it
                // so the forward can be seen arriving.
                if let Some((from, id)) = self.forwarding.take() {
                    let nonce = self.next_nonce();
                    let send = Task::perform(net::forward(self.tok(), c, from, id, nonce), |r| Message::Chat(ChatMsg::Done(r)));
                    return Task::batch([send, self.update_switcher(SwitchMsg::Open(c))]);
                }
                // Picking a channel in another server moves the rail there too.
                self.guild = self.store.as_ref().and_then(|s| s.channels.get(&c)).and_then(|ch| ch.guild);
                return self.update(Message::SelectChannel(c));
            }
        }
        Task::none()
    }

    /// The switcher over a dimmed app, when open.
    pub(super) fn switcher_view<'a>(&'a self, store: &'a Store) -> Option<Element<'a, Message>> {
        let query = self.switcher.as_deref()?;
        let field = text_input("Where would you like to go?", query)
            .id(FIELD_ID)
            .on_input(|t| Message::Switch(SwitchMsg::Text(t)))
            .on_submit(Message::Switch(SwitchMsg::Go))
            .padding([12, 14])
            .size(18)
            .style(|_, st| field_style(st, BG_INPUT, BG_INPUT, 6.0));
        let mut list = column![].spacing(2);
        for (i, p) in places(store, query).into_iter().enumerate() {
            let prefix = if store.channels.get(&p.channel).is_some_and(|c| c.guild.is_some()) { "#" } else { "@" };
            let mut line = row![
                text(prefix).size(16).color(FAINT),
                text(p.name).size(15).color(if i == 0 { Color::WHITE } else { TEXT }).shaping(text::Shaping::Advanced),
                Space::new().width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if let Some(server) = p.server {
                line = line.push(text(server).size(12).font(BOLD).color(FAINT).shaping(text::Shaping::Advanced));
            }
            // The first match is what Enter picks, so it's lit like Discord's.
            let first = i == 0;
            list =
                list.push(button(line).padding([8, 10]).width(Length::Fill).on_press(Message::Switch(SwitchMsg::Open(p.channel))).style(
                    move |_, st| button::Style {
                        background: (first || hot(st)).then_some(Background::Color(HOVER)),
                        border: Border { radius: 4.0.into(), ..Border::default() },
                        ..Default::default()
                    },
                ));
        }
        let card = container(
            column![
                text(if self.forwarding.is_some() { "Forward to" } else { "Search for servers, channels or DMs" })
                    .size(12)
                    .font(BOLD)
                    .color(MUTED),
                field,
                list,
                text("Ctrl+K to open or close · Enter to go").size(12).color(FAINT)
            ]
            .spacing(12),
        )
        .padding(18)
        .width(560)
        .style(|_| container::Style {
            background: Some(Background::Color(BG_SIDE)),
            border: Border { radius: 8.0.into(), width: 1.0, color: LINE },
            ..Default::default()
        });
        // Clicking the dimmed backdrop closes it, like any Discord modal.
        let backdrop = iced::widget::mouse_area(
            container(iced::widget::opaque(card))
                .center_x(Length::Fill)
                .padding(iced::Padding { top: 120.0, ..iced::Padding::ZERO })
                .height(Length::Fill)
                .style(|_| container::Style { background: Some(Background::Color(Color::from_rgba8(0, 0, 0, 0.7))), ..Default::default() }),
        )
        .on_press(Message::Switch(SwitchMsg::Toggle));
        Some(backdrop.into())
    }
}

/// The places matching what's typed, best first: names that start with it,
/// then names that contain it; ties go to unread places, then shorter names.
/// With nothing typed, the most recent DMs.
pub fn places(store: &Store, query: &str) -> Vec<Place> {
    let q = query.trim().trim_start_matches(['#', '@']).to_lowercase();
    let server = |c: &Channel| c.guild.and_then(|g| store.guilds.iter().find(|x| x.id == g)).map(|g| g.name.clone());
    let to_place = |c: &Channel| Place { channel: c.id, name: c.name.to_string(), server: server(c) };
    if q.is_empty() {
        return store.dms.iter().filter_map(|d| store.channels.get(d)).take(SHOWN).map(to_place).collect();
    }
    let mut hits: Vec<(u8, bool, usize, &Channel)> = store
        .channels
        .values()
        // Text, announcement and DM channels; voice and categories aren't somewhere to read.
        .filter(|c| matches!(c.kind, 0 | 1 | 3 | 5) && (c.guild.is_none() || c.visible))
        .filter_map(|c| {
            let name = c.name.to_lowercase();
            let rank = if name.starts_with(&q) {
                0
            } else if name.contains(&q) {
                1
            } else {
                return None;
            };
            Some((rank, !store.is_unread(c), name.chars().count(), c))
        })
        .collect();
    hits.sort_by(|a, b| (a.0, a.1, a.2).cmp(&(b.0, b.1, b.2)).then_with(|| a.3.id.cmp(&b.3.id)));
    hits.into_iter().take(SHOWN).map(|h| to_place(h.3)).collect()
}
