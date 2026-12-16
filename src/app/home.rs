//! The Discord "home" around the chat: the DM list with its search, the
//! Friends page, the header bar over a conversation, the member list on the
//! right, pinned messages, the emoji picker and the incoming-call screen.

use iced::widget::{Column, Space, Stack, button, column, container, image, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding, Task};

use super::*;
use crate::icons::{Icon, Tint};
use crate::model::{ListRow, Presence, Relation};

/// Which people the Friends page lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FriendsTab {
    #[default]
    Online,
    All,
    Pending,
    Blocked,
    /// The "Add Friend" box instead of a list.
    Add,
}

/// What the home parts keep between frames.
pub struct Home {
    /// The "Find a DM" box.
    pub dm_filter: String,
    pub friends_tab: FriendsTab,
    /// The member list (or, in a one-to-one DM, the profile) on the right.
    pub members_open: bool,
    /// The pinned messages of this channel, once asked for.
    pub pins: Option<(u64, Result<Vec<Msg>, String>)>,
    /// What's typed in the search box over the chat.
    pub search: String,
    /// The last search run, shown over the chat while you're where it looked.
    pub results: Option<Search>,
    /// The mentions inbox, while open (nothing yet while it loads).
    pub inbox: Option<Option<Result<Vec<Msg>, String>>>,
    pub emoji_open: bool,
    pub error: Option<String>,
    /// The username typed in the Add Friend box, and how the last request went.
    pub add_name: String,
    pub add_result: Option<Result<String, String>>,
    /// The channel just opened and the last message read in it before, so
    /// the "New" line can sit above the first unread one.
    pub unread_from: Option<(u64, u64)>,
}

impl Default for Home {
    fn default() -> Self {
        Home {
            dm_filter: String::new(),
            friends_tab: FriendsTab::Online,
            members_open: setting("members") != Some("0".into()),
            pins: None,
            search: String::new(),
            results: None,
            inbox: None,
            emoji_open: false,
            error: None,
            add_name: String::new(),
            add_result: None,
            unread_from: None,
        }
    }
}

/// One search: where it looked, for what, and what came back (nothing yet
/// while it runs). The total counts every match; the list is the newest page.
pub struct Search {
    pub scope: net::SearchIn,
    pub query: String,
    pub found: Option<Result<(u32, Vec<Msg>), String>>,
}

#[derive(Debug, Clone)]
pub enum HomeMsg {
    DmFilter(String),
    FriendsTab(FriendsTab),
    /// Open the DM with someone, making it first if there's none yet.
    Message(u64),
    DmOpened(Result<u64, String>),
    Accept(u64),
    Remove(u64),
    Done(Result<(), String>),
    ToggleMembers,
    TogglePins,
    Pins(u64, Result<Vec<Msg>, String>),
    SearchText(String),
    Search,
    Searched(net::SearchIn, String, Result<(u32, Vec<Msg>), String>),
    CloseSearch,
    ToggleInbox,
    Inbox(Result<Vec<Msg>, String>),
    ToggleEmoji,
    Emoji(&'static str),
    AddName(String),
    SendRequest,
    RequestSent(String, Result<(), String>),
}

/// A short, common set: Discord's own picker has thousands, but these cover
/// most messages without shipping an emoji database.
const EMOJIS: [&str; 48] = [
    "😀", "😂", "🥹", "😊", "😍", "🥰", "😘", "😎", "🤔", "🫡", "😴", "😭", "😡", "🤯", "🥳", "😇", "🙃", "😅", "🤣", "😬", "🙄", "😱",
    "🤝", "👍", "👎", "👏", "🙏", "💪", "👀", "🫶", "❤️", "💔", "🔥", "✨", "🎉", "💯", "✅", "❌", "⚡", "🌙", "☕", "🍕", "🎮", "🎧",
    "📌", "💀", "🤡", "🗿",
];

impl App {
    pub(super) fn update_home(&mut self, m: HomeMsg) -> Task<Message> {
        match m {
            HomeMsg::DmFilter(s) => self.home.dm_filter = s,
            HomeMsg::FriendsTab(t) => self.home.friends_tab = t,
            HomeMsg::Message(user) => {
                self.popout = None;
                let existing = self.store.as_ref().and_then(|s| {
                    s.dms.iter().copied().find(|id| s.channels.get(id).is_some_and(|c| c.kind == 1 && c.dm_user == Some(user)))
                });
                return match existing {
                    Some(c) => self.update(Message::SelectChannel(c)),
                    None => Task::perform(net::open_dm(self.tok(), user), |r| Message::Home(HomeMsg::DmOpened(r))),
                };
            }
            HomeMsg::DmOpened(Ok(c)) => {
                self.guild = None;
                return self.update(Message::SelectChannel(c));
            }
            HomeMsg::DmOpened(Err(e)) | HomeMsg::Done(Err(e)) => self.home.error = Some(e),
            HomeMsg::Done(Ok(())) => self.home.error = None,
            HomeMsg::Accept(user) => {
                return Task::perform(net::accept_friend(self.tok(), user), |r| Message::Home(HomeMsg::Done(r)));
            }
            HomeMsg::Remove(user) => {
                return Task::perform(net::remove_relation(self.tok(), user), |r| Message::Home(HomeMsg::Done(r)));
            }
            HomeMsg::ToggleMembers => {
                self.home.members_open = !self.home.members_open;
                save_setting("members", if self.home.members_open { "1" } else { "0" });
                if self.home.members_open {
                    return self.load_faces();
                }
            }
            HomeMsg::TogglePins => {
                let Some(cid) = self.channel else { return Task::none() };
                if self.home.pins.as_ref().is_some_and(|(c, _)| *c == cid) {
                    self.home.pins = None;
                } else {
                    self.home.results = None;
                    self.home.pins = Some((cid, Ok(Vec::new())));
                    return Task::perform(net::fetch_pins(self.tok(), cid), move |r| Message::Home(HomeMsg::Pins(cid, r)));
                }
            }
            HomeMsg::SearchText(t) => self.home.search = t,
            HomeMsg::Search => {
                let (Some(scope), query) = (self.search_scope(), self.home.search.trim().to_owned()) else { return Task::none() };
                if query.is_empty() {
                    return Task::none();
                }
                // One popup at a time, as in Discord.
                self.home.pins = None;
                self.home.results = Some(Search { scope, query: query.clone(), found: None });
                let q = query.clone();
                return Task::perform(net::search(self.tok(), scope, query), move |r| {
                    Message::Home(HomeMsg::Searched(scope, q.clone(), r))
                });
            }
            HomeMsg::Searched(scope, query, r) => {
                // Drop the answer to a search that has since been replaced.
                if let Some(s) = self.home.results.as_mut().filter(|s| s.scope == scope && s.query == query) {
                    s.found = Some(r);
                }
            }
            HomeMsg::CloseSearch => self.home.results = None,
            HomeMsg::ToggleInbox => {
                if self.home.inbox.take().is_none() {
                    self.home.inbox = Some(None);
                    return Task::perform(net::mentions(self.tok()), |r| Message::Home(HomeMsg::Inbox(r)));
                }
            }
            HomeMsg::Inbox(r) => {
                if let Some(slot) = self.home.inbox.as_mut() {
                    *slot = Some(r);
                }
            }
            HomeMsg::Pins(cid, r) => {
                // Only if that channel's pins are still the ones open.
                if self.home.pins.as_ref().is_some_and(|(c, _)| *c == cid) {
                    self.home.pins = Some((cid, r));
                }
            }
            HomeMsg::AddName(s) => {
                self.home.add_name = s;
                self.home.add_result = None;
            }
            HomeMsg::SendRequest => {
                let name = self.home.add_name.trim().trim_start_matches('@').to_lowercase();
                if !name.is_empty() {
                    return Task::perform(net::add_friend(self.tok(), name.clone()), move |r| {
                        Message::Home(HomeMsg::RequestSent(name.clone(), r))
                    });
                }
            }
            HomeMsg::RequestSent(name, r) => {
                if r.is_ok() {
                    self.home.add_name.clear();
                }
                self.home.add_result = Some(r.map(|()| name));
            }
            HomeMsg::ToggleEmoji => {
                self.home.emoji_open = !self.home.emoji_open;
                self.gifs = None;
            }
            HomeMsg::Emoji(e) => {
                self.composer.push_str(e);
                self.home.emoji_open = false;
                return operation::focus(self.input.clone());
            }
        }
        Task::none()
    }

    /// A picture with the status dot cut into its bottom right corner, the
    /// way Discord shows people in lists. `ring` is the colour behind it.
    pub(super) fn face_with_status<'a>(&self, store: &'a Store, user: u64, size: f32, ring: Color) -> Element<'a, Message> {
        let name = store.name(user);
        let face = self.dressed_face(store, user, store.avatars.get(&user).map(|a| &**a), &name, size);
        let slot = (size * 1.2).round();
        let dot = (size * 0.38).round();
        let status = store.status(user);
        Stack::new()
            .push(container(face).center(slot))
            .push(
                container(container(ui::status_dot(status, dot, ring)).padding(2.0).style(move |_| rounded(ring, dot)))
                    .align_right(slot - size * 0.06)
                    .align_bottom(slot - size * 0.06),
            )
            .into()
    }

    /// The left list on the home screen: search, Friends, Quests, then DMs
    /// with each person's status and what they're doing.
    pub(super) fn dm_list<'a>(&'a self, store: &'a Store) -> Column<'a, Message> {
        let friends_on = self.channel.is_none() && !self.ui.quests_open;
        let pending = store.relations.values().filter(|r| **r == Relation::Incoming).count() as u32;
        let mut friends = row![
            image(crate::icons::get(Icon::People, if friends_on { Tint::Light } else { Tint::Muted })).width(22).height(22),
            text("Friends").size(15).font(BOLD).color(if friends_on { Color::WHITE } else { MUTED }),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        if pending > 0 {
            friends = friends.push(Space::new().width(Length::Fill)).push(badge(pending));
        }
        let mut col = column![
            button(container(friends.width(Length::Fill)).padding([9, 10]))
                .width(Length::Fill)
                .padding(0)
                .style(move |_, s| item_style(friends_on, s))
                .on_press(Message::SelectGuild(None)),
            self.quests_entry(),
            container(text("Direct Messages").size(12).font(BOLD).color(FAINT)).padding(Padding {
                top: 14.0,
                right: 4.0,
                bottom: 6.0,
                left: 10.0
            }),
        ]
        .spacing(2)
        .padding([8, 8]);
        let filter = self.home.dm_filter.trim().to_lowercase();
        for id in &store.dms {
            let Some(c) = store.channels.get(id) else { continue };
            if !filter.is_empty() && !c.name.to_lowercase().contains(&filter) {
                continue;
            }
            col = col.push(self.dm_row(store, c));
        }
        col
    }

    fn dm_row<'a>(&'a self, store: &'a Store, c: &'a model::Channel) -> Element<'a, Message> {
        let selected = self.channel == Some(c.id);
        let unread = store.is_unread(c) && !c.muted;
        let mentions = store.mentions(c.id);
        let face: Element<'a, Message> = match c.dm_user {
            Some(u) => self.face_with_status(store, u, 32.0, if selected { SELECTED } else { BG_SIDE }),
            None => container(face_placeholder(c.id, &c.name, 32.0)).center(38).into(),
        };
        let second: Option<String> = match c.dm_user {
            Some(u) => store.presence.get(&u).and_then(|p: &Presence| p.activity.as_deref().map(str::to_owned)),
            None => Some(format!("{} Members", c.recipients.len() + 1)),
        };
        let name_color = if selected || unread { Color::WHITE } else { MUTED };
        let name = text(c.name.clone())
            .size(15)
            .color(name_color)
            .font(if unread { BOLD } else { Font::with_name("Noto Sans") })
            .shaping(text::Shaping::Advanced)
            .wrapping(text::Wrapping::None);
        let mut lines = column![name].spacing(0);
        if let Some(s) = second {
            lines = lines.push(text(s).size(12).color(FAINT).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None));
        }
        let mut r = row![face, lines.width(Length::Fill)].spacing(10).align_y(Alignment::Center);
        if mentions > 0 {
            r = r.push(badge(mentions));
        }
        let content = self.with_plate(store, c.dm_user, container(r.width(Length::Fill)).padding([4, 8]).into());
        let b = button(content)
            .width(Length::Fill)
            .padding(0)
            .style(move |_, s| item_style(selected, s))
            .on_press(Message::SelectChannel(c.id));
        let b = mouse_area(b).on_right_press(Message::Menu(super::menu::MenuMsg::Open(super::menu::Target::Channel(c.id))));
        match c.dm_user {
            Some(u) => self.hover_zone(u, b),
            None => b.into(),
        }
    }

    /// Lays someone's nameplate (a picture or a colour fade) behind a list row,
    /// as Discord does in DMs and member lists.
    pub(super) fn with_plate<'a>(&self, store: &Store, user: Option<u64>, content: Element<'a, Message>) -> Element<'a, Message> {
        let plate = user.and_then(|u| store.looks.get(&u)).and_then(|l| Some((l.nameplate.clone()?, l.plate_color)));
        let Some((url, color)) = plate else { return content };
        let mut st = Stack::new().push(content);
        if let Some(Img::Ready(h, _)) = self.faces.get(&url) {
            st = st.push_under(
                image(h.clone()).width(Length::Fill).height(Length::Fill).content_fit(iced::ContentFit::Cover).opacity(0.85_f32),
            );
        }
        if let Some(c) = color {
            let c = rgb(c);
            st = st.push_under(container(Space::new()).width(Length::Fill).height(Length::Fill).style(move |_| {
                container::Style {
                    background: Some(Background::Gradient(iced::Gradient::Linear(
                        iced::gradient::Linear::new(iced::Radians(std::f32::consts::FRAC_PI_2))
                            .add_stop(0.0, Color { a: 0.0, ..c })
                            .add_stop(1.0, Color { a: 0.9, ..c }),
                    ))),
                    border: Border { radius: 4.0.into(), ..Border::default() },
                    ..Default::default()
                }
            }));
        }
        st.width(Length::Fill).clip(true).into()
    }

    /// The top of the DM list: a sunken "Find a DM" box, as in Discord.
    pub(super) fn dm_search<'a>(&'a self) -> Element<'a, Message> {
        container(
            text_input("Find or start a conversation", &self.home.dm_filter)
                .on_input(|s| Message::Home(HomeMsg::DmFilter(s)))
                .padding([6, 10])
                .size(13)
                .style(|_, st| field_style(st, FIELD, FIELD, 6.0)),
        )
        .padding([10, 10])
        .into()
    }

    /// The main area when nothing is open: friends, with tabs like Discord's.
    pub(super) fn view_friends<'a>(&'a self, store: &'a Store) -> Element<'a, Message> {
        let tab = self.home.friends_tab;
        let pending = store.relations.values().filter(|r| **r == Relation::Incoming).count();
        let tab_button = |label: String, t: FriendsTab| {
            let on = tab == t;
            button(text(label).size(14).font(BOLD).color(if on { Color::WHITE } else { MUTED }))
                .padding([3, 10])
                .style(move |_, s| item_style(on, s))
                .on_press(Message::Home(HomeMsg::FriendsTab(t)))
        };
        let head = row![
            image(crate::icons::get(Icon::People, Tint::Muted)).width(22).height(22),
            text("Friends").size(16).font(BOLD).color(Color::WHITE),
            container(Space::new().width(1).height(20)).style(|_| bg(LINE)),
            tab_button("Online".into(), FriendsTab::Online),
            tab_button("All".into(), FriendsTab::All),
            tab_button(if pending > 0 { format!("Pending {pending}") } else { "Pending".into() }, FriendsTab::Pending),
            tab_button("Blocked".into(), FriendsTab::Blocked),
            // Discord's one green tab; filled while closed, green text once open.
            button(text("Add Friend").size(14).font(BOLD).color(if tab == FriendsTab::Add { GREEN } else { Color::WHITE }))
                .padding([3, 10])
                .style(move |_, _| button::Style {
                    background: (tab != FriendsTab::Add).then_some(Background::Color(Color::from_rgb8(0x24, 0x80, 0x46))),
                    border: Border { radius: 4.0.into(), ..Border::default() },
                    ..button::Style::default()
                })
                .on_press(Message::Home(HomeMsg::FriendsTab(FriendsTab::Add))),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let people = match tab {
            FriendsTab::Add => return self.friends_frame(head, self.add_friend()),
            FriendsTab::Online => {
                let mut v = store.people(|r| r == Relation::Friend);
                v.retain(|u| store.status(*u) != "offline");
                v
            }
            FriendsTab::All => store.people(|r| r == Relation::Friend),
            FriendsTab::Pending => store.people(|r| matches!(r, Relation::Incoming | Relation::Outgoing)),
            FriendsTab::Blocked => store.people(|r| r == Relation::Blocked),
        };
        let label = match tab {
            FriendsTab::Online => "Online",
            FriendsTab::All => "All friends",
            FriendsTab::Pending => "Pending",
            FriendsTab::Blocked | FriendsTab::Add => "Blocked",
        };
        let mut list = column![text(format!("{} — {}", label.to_uppercase(), people.len())).size(12).font(BOLD).color(FAINT)].spacing(2);
        if people.is_empty() {
            let empty = match tab {
                FriendsTab::Online => "No one's around to play with right now.",
                FriendsTab::Pending => "There are no pending friend requests.",
                FriendsTab::Blocked => "You haven't blocked anyone.",
                FriendsTab::All | FriendsTab::Add => "No friends yet.",
            };
            list = list.push(container(text(empty).size(14).color(MUTED)).padding([40, 0]).center_x(Length::Fill));
        }
        for u in people {
            list = list.push(ui::divider());
            list = list.push(self.friend_row(store, u));
        }
        let mut body = column![list].padding([16, 24]);
        if let Some(e) = &self.home.error {
            body = body.push(text(e.clone()).size(13).color(RED));
        }
        self.friends_frame(head, scrollable(body).height(Length::Fill).direction(thin_scroll()).into())
    }

    /// The Friends page around its body: the tab bar, a line, then the body.
    fn friends_frame<'a>(&'a self, head: iced::widget::Row<'a, Message>, body: Element<'a, Message>) -> Element<'a, Message> {
        column![
            container(head)
                .padding([12, 16])
                .width(Length::Fill)
                .style(|_| container::Style { border: Border { color: LINE, width: 0.0, radius: 0.0.into() }, ..bg(surface(BG)) }),
            container(Space::new().height(1)).width(Length::Fill).style(|_| bg(LINE)),
            body,
        ]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
    }

    /// Discord's Add Friend box: a username and a button that sends a request.
    fn add_friend(&self) -> Element<'_, Message> {
        let name = self.home.add_name.trim();
        let send = button(text("Send Friend Request").size(14).font(BOLD).color(Color::WHITE))
            .padding([8, 16])
            .style(|_, s| {
                let mut st = primary_style(s);
                st.border.radius = 4.0.into();
                st
            })
            .on_press_maybe((!name.is_empty()).then_some(Message::Home(HomeMsg::SendRequest)));
        let field = row![
            text_input("You can add friends with their Discord username.", &self.home.add_name)
                .on_input(|s| Message::Home(HomeMsg::AddName(s)))
                .on_submit(Message::Home(HomeMsg::SendRequest))
                .padding(12)
                .size(15)
                .style(|_, st| field_style(st, FIELD, FIELD, 8.0)),
            send,
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        let edge = match &self.home.add_result {
            Some(Ok(_)) => GREEN,
            Some(Err(_)) => RED,
            None => LINE,
        };
        let mut col = column![
            text("ADD FRIEND").size(16).font(BOLD).color(Color::WHITE),
            text("You can add friends with their Discord username.").size(14).color(MUTED),
            container(field)
                .padding(4)
                .style(move |_| container::Style { border: Border { color: edge, width: 1.0, radius: 10.0.into() }, ..bg(FIELD) }),
        ]
        .spacing(8);
        match &self.home.add_result {
            Some(Ok(n)) => col = col.push(text(format!("Success! Your friend request to {n} was sent.")).size(13).color(GREEN)),
            Some(Err(e)) => col = col.push(text(format!("That didn't work: {e}")).size(13).color(RED)),
            None => {}
        }
        container(col).padding([20, 30]).width(Length::Fill).into()
    }

    fn friend_row<'a>(&'a self, store: &'a Store, user: u64) -> Element<'a, Message> {
        let relation = store.relations.get(&user).copied();
        let status = store.status(user);
        let second = match relation {
            Some(Relation::Incoming) => "Incoming friend request".to_owned(),
            Some(Relation::Outgoing) => "Outgoing friend request".to_owned(),
            Some(Relation::Blocked) => "Blocked".to_owned(),
            _ => store
                .presence
                .get(&user)
                .and_then(|p| p.activity.as_deref().map(str::to_owned))
                .unwrap_or_else(|| ui::status_label(status).to_owned()),
        };
        let round = |icon: Icon, tint: Tint, msg: Message, tip: &'static str| {
            ui::with_tip(
                button(container(image(crate::icons::get(icon, tint)).width(20).height(20)).center(36))
                    .padding(0)
                    .style(|_, s| button::Style {
                        background: Some(Background::Color(if hot(s) { SELECTED } else { BG_SIDE })),
                        border: Border { radius: 18.0.into(), ..Border::default() },
                        ..Default::default()
                    })
                    .on_press(msg),
                tip,
            )
        };
        let mut actions = row![].spacing(10);
        match relation {
            Some(Relation::Incoming) => {
                actions = actions.push(round(Icon::Plus, Tint::Light, Message::Home(HomeMsg::Accept(user)), "Accept")).push(round(
                    Icon::Close,
                    Tint::Red,
                    Message::Home(HomeMsg::Remove(user)),
                    "Ignore",
                ));
            }
            Some(Relation::Outgoing) => {
                actions = actions.push(round(Icon::Close, Tint::Red, Message::Home(HomeMsg::Remove(user)), "Cancel"))
            }
            Some(Relation::Blocked) => {
                actions = actions.push(round(Icon::Close, Tint::Muted, Message::Home(HomeMsg::Remove(user)), "Unblock"))
            }
            _ => actions = actions.push(round(Icon::Chat, Tint::Light, Message::Home(HomeMsg::Message(user)), "Message")),
        }
        let r = row![
            self.face_with_status(store, user, 32.0, BG),
            column![
                text(store.name(user).to_string()).size(15).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced),
                text(second).size(13).color(MUTED).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
            ]
            .width(Length::Fill),
            actions,
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let b = button(container(r).padding([8, 10])).width(Length::Fill).padding(0).style(|_, s| item_style(false, s));
        let b = if relation == Some(Relation::Friend) { b.on_press(Message::Home(HomeMsg::Message(user))) } else { b };
        self.hover_zone(user, b)
    }

    /// The bar over a conversation: who or where it is, then call, pins,
    /// member list and the people in a running call.
    pub(super) fn chat_header<'a>(&'a self, store: &'a Store, cid: u64) -> Element<'a, Message> {
        let ch = store.channels.get(&cid);
        let name = ch.map(|c| c.name.clone()).unwrap_or_default();
        let guild = ch.and_then(|c| c.guild);
        let lead: Element<'a, Message> = match ch {
            Some(c) if c.kind == 1 => match c.dm_user {
                Some(u) => self.face_with_status(store, u, 24.0, BG),
                None => face_placeholder(c.id, &c.name, 24.0),
            },
            Some(c) if c.kind == 3 => face_placeholder(c.id, &c.name, 24.0),
            // In a thread, the parent channel comes first and takes you back.
            Some(c) if c.is_thread() => match c.parent.and_then(|p| store.channels.get(&p)) {
                Some(p) => row![
                    text(if p.kind == 15 { "💬" } else { "#" }).size(20).color(FAINT).shaping(text::Shaping::Advanced),
                    button(
                        text(p.name.clone())
                            .size(16)
                            .font(BOLD)
                            .color(MUTED)
                            .shaping(text::Shaping::Advanced)
                            .wrapping(text::Wrapping::None)
                    )
                    .padding(0)
                    .style(|_, _| button::Style::default())
                    .on_press(if p.kind == 15 {
                        Message::Forum(super::forum::ForumMsg::Open(p.id))
                    } else {
                        Message::SelectChannel(p.id)
                    }),
                    text("›").size(18).color(FAINT),
                ]
                .spacing(10)
                .align_y(Alignment::Center)
                .into(),
                None => text("#").size(22).color(FAINT).into(),
            },
            Some(c) if c.kind == 15 => text("💬").size(20).color(FAINT).shaping(text::Shaping::Advanced).into(),
            _ => text("#").size(22).color(FAINT).into(),
        };
        let mut head =
            row![lead, text(name).size(16).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None)]
                .spacing(10)
                .align_y(Alignment::Center);
        if let Some(topic) = ch.and_then(|c| c.topic.as_deref()) {
            let short: String = topic.lines().next().unwrap_or_default().chars().take(90).collect();
            head = head.push(container(Space::new().width(1).height(20)).style(|_| bg(LINE)));
            head = head.push(text(short).size(13).color(MUTED).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None));
        }
        head = head.push(Space::new().width(Length::Fill));
        if guild.is_none() {
            let in_call = self.voice.as_ref().is_some_and(|v| v.channel == cid);
            for (user, _) in store.voice_members(cid) {
                let n = store.name(user);
                let talking = in_call && self.speaking.contains(&user);
                head =
                    head.push(container(self.face(user, store.avatars.get(&user).map(|a| &**a), &n, 22.0)).center(26).style(move |_| {
                        container::Style {
                            border: Border { color: if talking { GREEN } else { Color::TRANSPARENT }, width: 2.0, radius: 13.0.into() },
                            ..Default::default()
                        }
                    }));
            }
            let call = if in_call {
                ui::with_tip(icon_button(Icon::Phone, Tint::Red, true, Message::LeaveVoice), "Leave call")
            } else if store.voice_members(cid).is_empty() {
                ui::with_tip(icon_button(Icon::Call, Tint::Light, false, Message::StartCall(cid)), "Start voice call")
            } else {
                ui::with_tip(icon_button(Icon::Call, Tint::Light, false, Message::JoinVoice(cid)), "Join call")
            };
            head = head.push(call);
        }
        let pins_on = self.home.pins.as_ref().is_some_and(|(c, _)| *c == cid);
        head = head.push(
            text_input("Search", &self.home.search)
                .on_input(|s| Message::Home(HomeMsg::SearchText(s)))
                .on_submit(Message::Home(HomeMsg::Search))
                .padding([4, 8])
                .size(13)
                .width(180)
                .style(|_, st| field_style(st, FIELD, FIELD, 4.0)),
        );
        head = head.push(ui::with_tip(
            icon_button(Icon::Pin, if pins_on { Tint::Light } else { Tint::Muted }, false, Message::Home(HomeMsg::TogglePins)),
            "Pinned messages",
        ));
        let one_to_one = ch.is_some_and(|c| c.kind == 1);
        let members_tip = if one_to_one { "Show user profile" } else { "Show member list" };
        let mut toggle = row![
            image(crate::icons::get(Icon::People, if self.home.members_open { Tint::Light } else { Tint::Muted })).width(20).height(20)
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if let Some(c) = ch.filter(|c| c.kind == 3) {
            toggle = toggle.push(text(format!("{} members", c.recipients.len() + 1)).size(14).font(BOLD).color(TEXT));
        }
        let inbox_on = self.home.inbox.is_some();
        head = head.push(ui::with_tip(
            icon_button(Icon::Inbox, if inbox_on { Tint::Light } else { Tint::Muted }, false, Message::Home(HomeMsg::ToggleInbox)),
            "Inbox",
        ));
        head = head.push(ui::with_tip(
            button(container(toggle).center_y(32).padding([0, 6]))
                .padding(0)
                .style(|_, s| button::Style {
                    background: hot(s).then_some(Background::Color(HOVER)),
                    border: Border { radius: 6.0.into(), ..Border::default() },
                    ..Default::default()
                })
                .on_press(Message::Home(HomeMsg::ToggleMembers)),
            members_tip,
        ));
        container(head.spacing(8))
            .padding([10, 16])
            .height(56)
            .width(Length::Fill)
            .style(|_| container::Style { border: Border { color: LINE, width: 0.0, radius: 0.0.into() }, ..bg(surface(BG)) })
            .into()
    }

    /// The right column: the profile of the person in a one-to-one DM, or
    /// the members of a group DM or server channel, online first.
    pub(super) fn side_panel<'a>(&'a self, store: &'a Store, cid: u64) -> Option<Element<'a, Message>> {
        if !self.home.members_open {
            return None;
        }
        let ch = store.channels.get(&cid)?;
        let streamed = ch.guild.and_then(|g| store.member_list.get(&g)).filter(|l| !l.is_empty());
        let body: Element<'a, Message> = if ch.kind == 1 {
            self.profile_panel(store, ch.dm_user?)
        } else if let Some(rows) = streamed {
            self.member_list(store, ch.guild, rows)
        } else {
            let mut people: Vec<u64> = match ch.guild {
                None => std::iter::once(store.me).chain(ch.recipients.iter().copied()).collect(),
                // Without the server's full list (which Discord only streams
                // to clients that subscribe), list who we know is here: the
                // people in this chat and anyone whose colour we've learned.
                Some(g) => {
                    let mut v: Vec<u64> = store.messages.get(&cid).map(|l| l.iter().map(|m| m.author_id).collect()).unwrap_or_default();
                    if let Some(g) = store.guilds.iter().find(|x| x.id == g) {
                        v.extend(g.member_colors.keys().copied());
                    }
                    v.push(store.me);
                    v
                }
            };
            people.sort_unstable();
            people.dedup();
            let (mut online, mut offline): (Vec<u64>, Vec<u64>) =
                people.into_iter().partition(|u| *u == store.me || store.status(*u) != "offline");
            let by_name = |v: &mut Vec<u64>| v.sort_by_cached_key(|u| store.name(*u).to_lowercase());
            by_name(&mut online);
            by_name(&mut offline);
            let mut col = column![].spacing(2).padding(Padding { top: 16.0, right: 8.0, bottom: 16.0, left: 8.0 });
            for (label, list) in [("Online", online), ("Offline", offline)] {
                if list.is_empty() {
                    continue;
                }
                col = col.push(list_heading(label, list.len()));
                for u in list {
                    col = col.push(self.member_row(store, ch.guild, u, label == "Offline"));
                }
            }
            scrollable(col).height(Length::Fill).direction(thin_scroll()).into()
        };
        Some(container(body).width(240).height(Length::Fill).style(|_| bg(surface(BG_SIDE))).into())
    }

    /// A server channel's members as Discord groups them: hoisted roles,
    /// then online, then offline, each under its heading and count.
    fn member_list<'a>(&'a self, store: &'a Store, guild: Option<u64>, rows: &'a [ListRow]) -> Element<'a, Message> {
        let mut col = column![].spacing(2).padding(Padding { top: 16.0, right: 8.0, bottom: 16.0, left: 8.0 });
        for row in rows {
            col = col.push(match row {
                ListRow::Heading { title, count, .. } => list_heading(title, *count as usize),
                ListRow::Member { user, offline } => self.member_row(store, guild, *user, *offline),
            });
        }
        scrollable(col).height(Length::Fill).direction(thin_scroll()).into()
    }

    fn member_row<'a>(&'a self, store: &'a Store, guild: Option<u64>, user: u64, faded: bool) -> Element<'a, Message> {
        let color = guild
            .and_then(|g| store.guilds.iter().find(|x| x.id == g))
            .and_then(|g| g.member_colors.get(&user).copied())
            .filter(|c| *c != 0)
            .map(rgb)
            .unwrap_or(if faded { FAINT } else { TEXT });
        let mut lines = column![
            text(store.name(user).to_string()).size(15).color(color).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None)
        ];
        if let Some(a) = store.presence.get(&user).and_then(|p| p.activity.clone()) {
            lines = lines.push(text(a.to_string()).size(12).color(FAINT).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None));
        }
        let r = row![self.face_with_status(store, user, 32.0, BG_SIDE), lines.width(Length::Fill)].spacing(10).align_y(Alignment::Center);
        let content = self.with_plate(store, Some(user), container(r).padding([4, 8]).into());
        let b = button(content).width(Length::Fill).padding(0).style(|_, s| item_style(false, s));
        // As in Discord, a click shows their card; messaging is a button on it.
        let b = b.on_press(Message::Popout(Some((user, guild))));
        let b = mouse_area(b).on_right_press(Message::Menu(super::menu::MenuMsg::Open(super::menu::Target::User(user, guild))));
        self.hover_zone(user, b)
    }

    /// The person in a one-to-one DM: banner colour, big picture, names,
    /// what they're doing and whether you're friends.
    fn profile_panel<'a>(&'a self, store: &'a Store, user: u64) -> Element<'a, Message> {
        let body = column![self.profile_top(store, user), container(self.profile_info(store, user)).padding([8, 16])];
        scrollable(body).height(Length::Fill).direction(thin_scroll()).into()
    }

    /// The top of a profile, shared by the DM side panel and the popout:
    /// a banner in the person's colour with their picture over its edge.
    pub(super) fn profile_top<'a>(&'a self, store: &'a Store, user: u64) -> Element<'a, Message> {
        let banner = container(Space::new()).width(Length::Fill).height(96).style(move |_| bg(ui::face_tint(user)));
        let face = container(self.face_with_status(store, user, 80.0, BG_SIDE)).padding(4).style(|_| rounded(BG_SIDE, 52.0));
        Stack::new()
            .push(column![banner, Space::new().height(48)])
            .push(container(face).padding(Padding { top: 50.0, right: 0.0, bottom: 0.0, left: 14.0 }))
            .into()
    }

    /// Name, what they're doing, and whether you're friends.
    pub(super) fn profile_info<'a>(&'a self, store: &'a Store, user: u64) -> iced::widget::Column<'a, Message> {
        let mut info =
            column![text(store.name(user).to_string()).size(20).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced)].spacing(8);
        if let Some(a) = store.presence.get(&user).and_then(|p| p.activity.clone()) {
            info = info.push(
                container(text(a.to_string()).size(13).color(TEXT).shaping(text::Shaping::Advanced))
                    .padding(10)
                    .width(Length::Fill)
                    .style(|_| rounded(BG_INPUT, 8.0)),
            );
        }
        if user == store.me {
            return info;
        }
        let since = match store.relations.get(&user) {
            Some(Relation::Friend) => "Friends",
            Some(Relation::Incoming) => "Sent you a friend request",
            Some(Relation::Outgoing) => "Friend request sent",
            Some(Relation::Blocked) => "Blocked",
            None => "Not friends",
        };
        info.push(container(text(since).size(13).color(MUTED)).padding(10).width(Length::Fill).style(|_| rounded(BG_INPUT, 8.0)))
    }

    /// The search scope for what's open: the whole server, or this DM.
    pub(super) fn search_scope(&self) -> Option<net::SearchIn> {
        let cid = self.channel?;
        let guild = self.store.as_ref()?.channels.get(&cid)?.guild;
        Some(guild.map_or(net::SearchIn::Channel(cid), net::SearchIn::Guild))
    }

    /// Search results or pinned messages, over the top right of the chat.
    pub(super) fn chat_popup<'a>(&'a self, store: &'a Store, cid: u64) -> Option<Element<'a, Message>> {
        if let Some(inbox) = &self.home.inbox {
            return Some(inbox_popup(store, inbox.as_ref()));
        }
        if let Some(s) = self.home.results.as_ref().filter(|s| Some(s.scope) == self.search_scope()) {
            return Some(self.results_popup(store, s));
        }
        let (c, pins) = self.home.pins.as_ref()?;
        if *c != cid {
            return None;
        }
        let mut col = column![text("Pinned Messages").size(16).font(BOLD).color(Color::WHITE)].spacing(8);
        match pins {
            Err(e) => col = col.push(text(format!("Couldn't load pins: {e}")).size(13).color(RED)),
            Ok(list) if list.is_empty() => {
                col = col.push(text("This channel doesn't have any pinned messages… yet.").size(13).color(MUTED))
            }
            Ok(list) => {
                for m in list {
                    col = col.push(message_card(store, m, None, Some(Message::Jump(m.channel_id, m.id))));
                }
            }
        }
        Some(popup(col))
    }

    fn results_popup<'a>(&'a self, store: &'a Store, s: &'a Search) -> Element<'a, Message> {
        let title = match &s.found {
            None => "Searching…".to_string(),
            Some(Ok((1, _))) => "1 Result".to_string(),
            Some(Ok((n, _))) => format!("{n} Results"),
            Some(Err(_)) => "Search".to_string(),
        };
        let close = button(text("✕").size(14).color(MUTED)).padding([2, 6]).style(|_, _| button::Style::default());
        let mut col = column![
            row![
                text(title).size(16).font(BOLD).color(Color::WHITE),
                Space::new().width(Length::Fill),
                close.on_press(Message::Home(HomeMsg::CloseSearch))
            ]
            .align_y(Alignment::Center)
        ]
        .spacing(8);
        match &s.found {
            None => {}
            Some(Err(e)) => col = col.push(text(format!("Couldn't search: {e}")).size(13).color(RED)),
            Some(Ok((_, hits))) if hits.is_empty() => {
                col = col.push(text(format!("No results for “{}”.", s.query)).size(13).color(MUTED).shaping(text::Shaping::Advanced))
            }
            Some(Ok((_, hits))) => {
                // In a server each result says which channel it's from, and a
                // click takes you there.
                let in_server = matches!(s.scope, net::SearchIn::Guild(_));
                for m in hits {
                    let place = in_server.then(|| store.channels.get(&m.channel_id).map(|c| format!("#{}", c.name))).flatten();
                    col = col.push(message_card(store, m, place, Some(Message::Jump(m.channel_id, m.id))));
                }
            }
        }
        popup(col)
    }

    /// The emoji grid above the message box.
    pub(super) fn emoji_picker<'a>(&self) -> Option<Element<'a, Message>> {
        if !self.home.emoji_open {
            return None;
        }
        let mut grid = column![].spacing(2);
        for chunk in EMOJIS.chunks(8) {
            let mut r = row![].spacing(2);
            for e in chunk {
                r = r.push(
                    button(container(text(*e).size(22).shaping(text::Shaping::Advanced)).center(36))
                        .padding(0)
                        .style(|_, s| item_style(false, s))
                        .on_press(Message::Home(HomeMsg::Emoji(e))),
                );
            }
            grid = grid.push(r);
        }
        Some(
            container(grid)
                .padding(8)
                .style(|_| container::Style {
                    background: Some(Background::Color(BG_SIDE)),
                    border: Border { radius: 8.0.into(), width: 1.0, color: LINE },
                    ..Default::default()
                })
                .into(),
        )
    }

    /// The incoming call screen: the caller's picture pulsing over the app,
    /// with decline and accept, the way Discord shows a ring.
    pub(super) fn incoming_call<'a>(&'a self, store: &'a Store) -> Option<Element<'a, Message>> {
        let (channel, _) = self.ringing.iter().find(|(c, _)| self.voice.as_ref().is_none_or(|v| v.channel != **c))?;
        let ch = store.channels.get(channel);
        let name = ch.map(|c| c.name.clone()).unwrap_or_else(|| "Someone".into());
        let caller = ch.and_then(|c| c.dm_user);
        let face: Element<'a, Message> = match caller {
            Some(u) => self.dressed_face(store, u, store.avatars.get(&u).map(|a| &**a), &name, 80.0),
            None => face_placeholder(*channel, &name, 80.0),
        };
        // The ring around the picture breathes with the clock that drives
        // the ringtone, so it reads as "ringing" even with sound off.
        let pulse = self.ring_phase();
        let ring = container(face).padding(6.0 + 4.0 * pulse).style(move |_| container::Style {
            border: Border { color: Color { a: 0.35 + 0.5 * pulse, ..GREEN }, width: 3.0, radius: 60.0.into() },
            ..Default::default()
        });
        let round = |icon: Icon, color: Color, msg: Message, tip: &'static str| {
            ui::with_tip(
                button(container(image(crate::icons::get(icon, Tint::Light)).width(26).height(26)).center(56))
                    .padding(0)
                    .style(move |_, s| button::Style {
                        background: Some(Background::Color(if hot(s) { Color { a: 0.85, ..color } } else { color })),
                        border: Border { radius: 28.0.into(), ..Border::default() },
                        ..Default::default()
                    })
                    .on_press(msg),
                tip,
            )
        };
        let in_other = self.voice.is_some();
        let card = column![
            ring,
            text(name).size(20).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced),
            text(if in_other { "Incoming call · joining ends your current call" } else { "Incoming call…" }).size(13).color(MUTED),
            Space::new().height(8),
            row![
                round(Icon::Close, RED, Message::DeclineCall(*channel), "Decline"),
                round(Icon::Call, GREEN, Message::JoinVoice(*channel), "Accept"),
            ]
            .spacing(40),
        ]
        .spacing(8)
        .align_x(Alignment::Center);
        Some(
            container(container(card).padding([28, 40]).style(|_| container::Style {
                background: Some(Background::Color(BG_RAIL)),
                border: Border { radius: 12.0.into(), width: 1.0, color: LINE },
                shadow: iced::Shadow { color: Color::from_rgba8(0, 0, 0, 0.6), offset: iced::Vector::new(0.0, 12.0), blur_radius: 40.0 },
                ..Default::default()
            }))
            .center(Length::Fill)
            .style(|_| bg(Color::from_rgba8(0, 0, 0, 0.55)))
            .into(),
        )
    }
}

/// "ONLINE — 3": the heading over a group in a member list.
fn list_heading<'a>(title: &str, count: usize) -> Element<'a, Message> {
    container(text(format!("{} — {count}", title.to_uppercase())).size(12).font(BOLD).color(FAINT).shaping(text::Shaping::Advanced))
        .padding(Padding { top: 8.0, right: 8.0, bottom: 4.0, left: 8.0 })
        .into()
}

/// A message as Discord lists it in pins and search: name, time, plain text,
/// and where it was said when that isn't obvious.
fn message_card<'a>(store: &Store, m: &'a Msg, place: Option<String>, open: Option<Message>) -> Element<'a, Message> {
    let mut top = row![text(m.author.to_string()).size(14).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced)]
        .spacing(8)
        .align_y(Alignment::Center);
    if let Some(p) = place {
        top = top.push(text(p).size(12).color(MUTED).shaping(text::Shaping::Advanced));
    }
    top = top.push(text(m.time.clone()).size(11).color(FAINT));
    let body = column![top, text(store.plain_text(m)).size(14).color(TEXT).shaping(text::Shaping::Advanced)].spacing(2);
    let card = button(body).padding(10).width(Length::Fill).style(|_, st| button::Style {
        background: Some(Background::Color(if hot(st) { HOVER } else { BG })),
        border: Border { radius: 8.0.into(), ..Border::default() },
        ..Default::default()
    });
    match open {
        Some(msg) => card.on_press(msg).into(),
        None => card.into(),
    }
}

/// Discord's inbox: recent mentions from everywhere, each saying where it
/// was; a click goes there.
fn inbox_popup<'a>(store: &'a Store, inbox: Option<&'a Result<Vec<Msg>, String>>) -> Element<'a, Message> {
    let close = button(text("✕").size(14).color(MUTED)).padding([2, 6]).style(|_, _| button::Style::default());
    let mut col = column![
        row![
            text("Mentions").size(16).font(BOLD).color(Color::WHITE),
            Space::new().width(Length::Fill),
            close.on_press(Message::Home(HomeMsg::ToggleInbox))
        ]
        .align_y(Alignment::Center)
    ]
    .spacing(8);
    match inbox {
        None => col = col.push(text("Loading…").size(13).color(MUTED)),
        Some(Err(e)) => col = col.push(text(format!("Couldn't load mentions: {e}")).size(13).color(RED)),
        Some(Ok(list)) if list.is_empty() => col = col.push(text("Nobody has mentioned you lately.").size(13).color(MUTED)),
        Some(Ok(list)) => {
            for m in list {
                let place = store.channels.get(&m.channel_id).map(|c| {
                    let server = c.guild.and_then(|g| store.guilds.iter().find(|x| x.id == g));
                    match server {
                        Some(g) => format!("#{} · {}", c.name, g.name),
                        None => c.name.to_string(),
                    }
                });
                col = col.push(message_card(store, m, place, Some(Message::Jump(m.channel_id, m.id))));
            }
        }
    }
    popup(col)
}

/// The floating panel pins and search results sit in.
fn popup<'a>(col: Column<'a, Message>) -> Element<'a, Message> {
    container(scrollable(col).direction(thin_scroll()))
        .padding(14)
        .width(420)
        .max_height(480)
        .style(|_| container::Style {
            background: Some(Background::Color(BG_SIDE)),
            border: Border { radius: 8.0.into(), width: 1.0, color: LINE },
            shadow: iced::Shadow { color: Color::from_rgba8(0, 0, 0, 0.5), offset: iced::Vector::new(0.0, 8.0), blur_radius: 24.0 },
            ..Default::default()
        })
        .into()
}
