//! What you do with messages, the way Discord's chat works: formatting,
//! spoilers, big emoji, replies, editing, deleting, reactions and the
//! "is typing…" line.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use iced::widget::text::Span;
use iced::widget::{Space, Stack, button, column, container, image, mouse_area, rich_text, row, span, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding, Task, font};

use super::*;
use crate::icons::{Icon, Tint};
use crate::markdown::{self, Block, Line, Run};
use crate::model::Emoji;

/// The reactions on a message's hover bar: Discord's most used ones.
const QUICK: [&str; 8] = ["👍", "❤️", "😂", "😮", "😢", "🔥", "🎉", "👀"];
/// Discord keeps a typing note up for 10 seconds after the last typing event.
const TYPING_SHOWN: Duration = Duration::from_secs(10);
/// Discord's own client re-sends "typing" about this often while keys are
/// pressed: enough to keep the note up for others without a request per key.
const TYPING_RESEND: Duration = Duration::from_secs(8);
const CODE_BG: Color = FIELD;
const SPOILER_SHUT: Color = FIELD;
const SPOILER_OPEN: Color = Color::from_rgba8(0xff, 0xff, 0xff, 0.08);
/// A fixed id so the edit box can be focused the moment it appears.
const EDIT_BOX: Id = Id::new("rusdcord-edit");

#[derive(Default)]
pub struct Chat {
    /// The message under the pointer, whose tool bar shows.
    hover: Option<u64>,
    /// The message the next one answers, with its author's name for the bar.
    pub(super) replying: Option<(u64, Arc<str>)>,
    /// Whether the reply being written pings its author; on for each new reply.
    reply_ping: bool,
    pub(super) editing: Option<(u64, String)>,
    confirm_delete: Option<u64>,
    picker: Option<u64>,
    /// Spoilers clicked open: (message, spoiler number).
    pub(super) revealed: HashSet<(u64, u16)>,
    /// Per channel, who is typing and since when.
    pub(super) typing: HashMap<u64, Vec<(u64, Arc<str>, Instant)>>,
    /// When we last told Discord we're typing, and where.
    typing_sent: Option<(u64, Instant)>,
    /// Why the last edit, delete or reaction failed.
    error: Option<String>,
    /// Who reacted, by (message, emoji, count): a new count asks again.
    /// `None` while the names are on their way.
    pub(super) reactors: HashMap<(u64, String, u32), Option<Vec<String>>>,
    /// Per slowmode channel, when I may send again.
    pub(super) slow_until: HashMap<u64, Instant>,
}

/// What a click on a piece of message text does.
#[derive(Debug, Clone)]
pub enum Tap {
    Url(String),
    Spoiler(u64, u16),
    /// An @mention opens that person's card.
    User(u64),
    /// A #channel mention opens the channel.
    Channel(u64),
}

#[derive(Debug, Clone)]
pub enum ChatMsg {
    /// The pointer entered or left a message: (message, its author, inside).
    Hover(u64, u64, bool),
    Reply(u64),
    CancelReply,
    /// Turn pinging the replied-to author on or off.
    ReplyPing,
    Edit(u64),
    EditText(String),
    SaveEdit,
    CancelEdit,
    AskDelete(u64),
    CancelDelete,
    Delete(u64),
    Picker(u64),
    React(u64, Emoji),
    /// The pointer is on a reaction: (message, emoji, its count). Asks who
    /// reacted, once per count.
    ReactHover(u64, Emoji, u32),
    Reactors((u64, String, u32), Result<Vec<String>, String>),
    Pin(u64, bool),
    /// Picks or unpicks a poll answer: (message, answer).
    Vote(u64, u32),
    /// Copies a message's text, or (CopyLink) its discord.com link.
    Copy(u64),
    /// Opens the switcher to pick where to forward this message.
    Forward(u64),
    CopyLink(u64),
    Done(Result<(), String>),
    Tap(Tap),
    TypingTick,
}

impl Chat {
    /// Whether anyone's typing note may need to expire.
    pub fn ticking(&self) -> bool {
        !self.typing.is_empty() || !self.slow_until.is_empty()
    }

    /// Seconds left before I may send in `channel` again, under slowmode.
    pub fn slow_left(&self, channel: u64) -> Option<u64> {
        let left = self.slow_until.get(&channel)?.saturating_duration_since(Instant::now());
        (!left.is_zero()).then(|| left.as_secs_f32().ceil() as u64)
    }

    /// Escape closes the innermost open thing; false when nothing was open.
    pub fn escape(&mut self) -> bool {
        if self.editing.take().is_some() || self.confirm_delete.take().is_some() || self.picker.take().is_some() {
            return true;
        }
        self.replying.take().is_some()
    }

    /// Someone's message arrived, so their typing note goes, like in Discord.
    pub fn stopped_typing(&mut self, channel: u64, user: u64) {
        if let Some(list) = self.typing.get_mut(&channel) {
            list.retain(|(u, ..)| *u != user);
            if list.is_empty() {
                self.typing.remove(&channel);
            }
        }
    }

    /// A deleted message: drop what pointed at it.
    pub fn forget(&mut self, message: u64) {
        if self.editing.as_ref().is_some_and(|(id, _)| *id == message) {
            self.editing = None;
        }
        if self.replying.as_ref().is_some_and(|(id, _)| *id == message) {
            self.replying = None;
        }
        self.revealed.retain(|(id, _)| *id != message);
    }

    /// The message our next one answers, and whether to ping its author;
    /// taken when it's sent.
    pub fn take_reply(&mut self) -> (Option<u64>, bool) {
        self.typing_sent = None;
        (self.replying.take().map(|(id, _)| id), self.reply_ping)
    }
}

impl App {
    pub(super) fn update_chat(&mut self, msg: ChatMsg) -> Task<Message> {
        if !matches!(msg, ChatMsg::Hover(..) | ChatMsg::TypingTick | ChatMsg::Done(_) | ChatMsg::ReactHover(..) | ChatMsg::Reactors(..)) {
            self.chat.error = None;
        }
        let channel = self.channel.unwrap_or(0);
        match msg {
            ChatMsg::Hover(id, user, inside) => {
                if inside {
                    self.chat.hover = Some(id);
                } else if self.chat.hover == Some(id) {
                    self.chat.hover = None;
                    if self.chat.picker == Some(id) {
                        self.chat.picker = None;
                    }
                }
                // The same pointer move also plays that person's animated picture.
                return self.update(Message::Hover(user, inside));
            }
            ChatMsg::Reply(id) => {
                let Some(m) = self.store.as_mut().and_then(|s| s.find_message(channel, id)) else {
                    return Task::none();
                };
                self.chat.replying = Some((id, m.author.clone()));
                self.chat.reply_ping = true;
                return operation::focus(self.input.clone());
            }
            ChatMsg::CancelReply => self.chat.replying = None,
            ChatMsg::ReplyPing => self.chat.reply_ping = !self.chat.reply_ping,
            ChatMsg::Edit(id) => {
                let Some(m) = self.store.as_mut().and_then(|s| s.find_message(channel, id)) else {
                    return Task::none();
                };
                self.chat.editing = Some((id, m.content.clone()));
                return operation::focus(EDIT_BOX);
            }
            ChatMsg::EditText(s) => {
                if let Some((_, t)) = &mut self.chat.editing {
                    *t = s;
                }
            }
            ChatMsg::CancelEdit => self.chat.editing = None,
            ChatMsg::SaveEdit => {
                let Some((id, new)) = self.chat.editing.take() else {
                    return Task::none();
                };
                let new = new.trim().to_owned();
                // Like Discord: saving an empty edit asks to delete the message instead.
                if new.is_empty() {
                    self.chat.confirm_delete = Some(id);
                    return Task::none();
                }
                let Some(m) = self.store.as_mut().and_then(|s| s.find_message(channel, id)) else {
                    return Task::none();
                };
                if m.content == new {
                    return Task::none();
                }
                m.content = new.clone();
                m.edited = true;
                return Task::batch([
                    Task::perform(net::edit_message(self.tok(), channel, id, new), |r| Message::Chat(ChatMsg::Done(r))),
                    operation::focus(self.input.clone()),
                ]);
            }
            // Shift skips the question, as Discord's Shift+delete does.
            ChatMsg::AskDelete(id) if self.keys.shift() => return self.update(Message::Chat(ChatMsg::Delete(id))),
            ChatMsg::AskDelete(id) => self.chat.confirm_delete = Some(id),
            ChatMsg::CancelDelete => self.chat.confirm_delete = None,
            ChatMsg::Delete(id) => {
                self.chat.confirm_delete = None;
                if let Some(list) = self.store.as_mut().and_then(|s| s.messages.get_mut(&channel)) {
                    list.retain(|m| m.id != id);
                }
                self.chat.forget(id);
                return Task::perform(net::delete_message(self.tok(), channel, id), |r| Message::Chat(ChatMsg::Done(r)));
            }
            ChatMsg::Pin(id, on) => {
                let Some(m) = self.store.as_mut().and_then(|s| s.find_message(channel, id)) else {
                    return Task::none();
                };
                m.pinned = on;
                let m = m.clone();
                // Keep an open pins list in step, newest first like Discord's.
                if let Some((c, Ok(list))) = &mut self.home.pins
                    && *c == channel
                {
                    list.retain(|x| x.id != id);
                    if on {
                        list.insert(0, m);
                    }
                }
                return Task::perform(net::pin(self.tok(), channel, id, on), |r| Message::Chat(ChatMsg::Done(r)));
            }
            ChatMsg::Vote(id, answer) => {
                let Some(p) = self.store.as_mut().and_then(|s| s.find_message(channel, id)).and_then(|m| m.poll.as_mut()) else {
                    return Task::none();
                };
                if !p.open() {
                    return Task::none();
                }
                // One answer: picking it again takes the vote back, picking
                // another moves it. Several: each click toggles one.
                let was = p.answers.iter().any(|a| a.id == answer && a.me);
                let picks: Vec<u32> =
                    p.answers.iter().filter(|a| if a.id == answer { !was } else { p.multi && a.me }).map(|a| a.id).collect();
                // Show it now; the gateway's echo of our own vote is ignored.
                let ids: Vec<u32> = p.answers.iter().map(|a| a.id).collect();
                for a in ids {
                    p.vote(a, true, picks.contains(&a));
                }
                return Task::perform(net::poll_vote(self.tok(), channel, id, picks), |r| Message::Chat(ChatMsg::Done(r)));
            }
            ChatMsg::Copy(id) => {
                let Some(m) = self.store.as_mut().and_then(|s| s.find_message(channel, id)) else {
                    return Task::none();
                };
                return iced::clipboard::write(m.content.clone());
            }
            ChatMsg::CopyLink(id) => {
                let guild = self.store.as_ref().and_then(|s| s.channels.get(&channel)?.guild);
                let place = guild.map_or_else(|| "@me".to_owned(), |g| g.to_string());
                return iced::clipboard::write(format!("https://discord.com/channels/{place}/{channel}/{id}"));
            }
            ChatMsg::Forward(id) => {
                self.forwarding = Some((channel, id));
                self.switcher = Some(String::new());
                return operation::focus(switcher::FIELD_ID);
            }
            ChatMsg::ReactHover(id, emoji, count) => {
                let key = (id, emoji.api_key(), count);
                if self.chat.reactors.contains_key(&key) {
                    return Task::none();
                }
                // Only the open channel's names are kept; they're cheap to ask again.
                self.chat.reactors.retain(|(m, ..), _| {
                    self.store.as_ref().and_then(|s| s.messages.get(&channel)).is_some_and(|l| l.iter().any(|x| x.id == *m))
                });
                self.chat.reactors.insert(key.clone(), None);
                let ask = net::reactors(self.tok(), channel, id, key.1.clone());
                return Task::perform(ask, move |r| Message::Chat(ChatMsg::Reactors(key.clone(), r)));
            }
            ChatMsg::Reactors(key, r) => {
                // A failed ask leaves the tip as the bare emoji.
                self.chat.reactors.insert(key, Some(r.unwrap_or_default()));
            }
            ChatMsg::Picker(id) => self.chat.picker = if self.chat.picker == Some(id) { None } else { Some(id) },
            ChatMsg::React(id, emoji) => {
                self.chat.picker = None;
                let Some(store) = &mut self.store else {
                    return Task::none();
                };
                let me = store.me;
                let Some(m) = store.find_message(channel, id) else {
                    return Task::none();
                };
                let add = !m.reactions.iter().any(|r| r.emoji == emoji && r.me);
                // Shown at once; the gateway's echo of our own reaction is then ignored.
                store.reaction(channel, id, &emoji, me, add);
                let load = self.load_images();
                return Task::batch([
                    load,
                    Task::perform(net::react(self.tok(), channel, id, emoji.api_key(), add), |r| Message::Chat(ChatMsg::Done(r))),
                ]);
            }
            ChatMsg::Done(Err(e)) => self.chat.error = Some(e),
            ChatMsg::Done(Ok(())) => {}
            ChatMsg::Tap(Tap::Url(u)) => return self.update(Message::Open(u)),
            ChatMsg::Tap(Tap::User(u)) => {
                let guild = self.store.as_ref().and_then(|s| s.channels.get(&channel)?.guild);
                return self.update(Message::Popout(Some((u, guild))));
            }
            ChatMsg::Tap(Tap::Channel(c)) => {
                // Only channels we can see; the name of a hidden one is all
                // Discord shows too.
                if self.store.as_ref().is_some_and(|s| s.channels.get(&c).is_some_and(|c| c.visible)) {
                    return self.update(Message::SelectChannel(c));
                }
            }
            ChatMsg::Tap(Tap::Spoiler(id, n)) => {
                self.chat.revealed.insert((id, n));
                // An opened picture spoiler starts its download now.
                return self.load_images();
            }
            ChatMsg::TypingTick => {
                let now = Instant::now();
                self.chat.typing.retain(|_, list| {
                    list.retain(|(_, _, at)| now.duration_since(*at) < TYPING_SHOWN);
                    !list.is_empty()
                });
                self.chat.slow_until.retain(|_, until| *until > now);
            }
        }
        Task::none()
    }

    pub(super) fn on_typing(&mut self, channel: u64, user: u64, name: Option<String>) {
        let Some(store) = &self.store else { return };
        if user == store.me {
            return;
        }
        // The event carries the server nickname; in DMs it has none.
        let name: Arc<str> = name.map_or_else(|| store.name(user), Into::into);
        let list = self.chat.typing.entry(channel).or_default();
        list.retain(|(u, ..)| *u != user);
        list.push((user, name, Instant::now()));
    }

    /// Tells Discord we're typing in the open channel, at most every few seconds.
    pub(super) fn typed(&mut self) -> Task<Message> {
        let Some(channel) = self.channel else {
            return Task::none();
        };
        if self.composer.trim().is_empty() {
            return Task::none();
        }
        if self.chat.typing_sent.is_some_and(|(c, at)| c == channel && at.elapsed() < TYPING_RESEND) {
            return Task::none();
        }
        self.chat.typing_sent = Some((channel, Instant::now()));
        Task::perform(net::typing(self.tok(), channel), |_| Message::Done)
    }

    /// Custom emoji pictures the open channel shows: in reactions and in
    /// the text.
    pub(super) fn emoji_pictures(&self, list: &std::collections::VecDeque<Msg>, window: usize) -> Vec<String> {
        let mut out = Vec::new();
        for m in list.iter().rev().take(window) {
            out.extend(m.reactions.iter().filter_map(|r| r.emoji.picture()));
            out.extend(model::custom_emoji(&m.content).map(model::emoji_url));
        }
        out
    }

    // ---------- views ----------

    /// A message's text: formatted, or the edit box while we edit it.
    pub(super) fn message_text<'a>(
        &'a self,
        store: &'a Store,
        m: &'a Msg,
        guild: Option<u64>,
        content: String,
    ) -> Option<Element<'a, Message>> {
        if let Some((id, draft)) = &self.chat.editing
            && *id == m.id
        {
            return Some(self.edit_box(draft));
        }
        if content.is_empty() {
            return None;
        }
        if let Some(big) = model::only_emoji(&content) {
            return Some(self.big_emoji(big, m.edited));
        }
        let base = match m.pending {
            Some(false) => MUTED,
            Some(true) => RED,
            None => TEXT,
        };
        // iced 0.14 draws span backgrounds and lines in the wrong place on
        // right-to-left text, so a message with Arabic in it gets colour only.
        let rtl = has_rtl(&content);
        let blocks = if markdown::is_plain(&content) {
            vec![Block::Text(Line::Normal, vec![Run { text: content, style: 0, spoiler: 0, link: None }])]
        } else {
            markdown::parse(&content)
        };
        let last = blocks.len().saturating_sub(1);
        let mut col = column![].spacing(2);
        for (i, block) in blocks.into_iter().enumerate() {
            let edited = m.edited && i == last;
            col = col.push(match block {
                Block::Code(code) => {
                    let code = container(text(code).font(Font::MONOSPACE).size(13).color(TEXT).shaping(text::Shaping::Advanced))
                        .padding(8)
                        .width(Length::Fill)
                        .style(|_| rounded(CODE_BG, 4.0));
                    if edited { column![code, edited_note()].into() } else { code.into() }
                }
                Block::Text(line, runs) => self.text_line(store, m.id, guild, line, runs, base, rtl, edited),
            });
        }
        Some(col.into())
    }

    #[allow(clippy::too_many_arguments)]
    fn text_line<'a>(
        &self,
        store: &Store,
        id: u64,
        guild: Option<u64>,
        line: Line,
        runs: Vec<Run>,
        base: Color,
        rtl: bool,
        edited: bool,
    ) -> Element<'a, Message> {
        let (size, line_style, color): (f32, u8, Color) = match line {
            Line::Heading(1) => (24.0, markdown::BOLD, base),
            Line::Heading(2) => (20.0, markdown::BOLD, base),
            Line::Heading(_) => (17.0, markdown::BOLD, base),
            Line::Sub => (12.0, 0, FAINT),
            _ => (15.0, 0, base),
        };
        let right = starts_rtl(runs.iter().map(|r| r.text.as_str()));
        // A line with a custom emoji is laid out word by word so the
        // pictures can sit between the words; rich_text only holds text.
        // Right-to-left lines keep the names, since a row of words would
        // come out in the wrong order.
        let flow = !rtl && runs.iter().any(|r| model::custom_emoji(&r.text).next().is_some());
        let mut spans: Vec<Piece<'a>> = Vec::new();
        if line == Line::Bullet {
            spans.push(Piece::Text(span("•  ").color(color)));
        }
        for run in runs {
            let style = run.style | line_style;
            if style & markdown::SPOILER != 0 && !self.chat.revealed.contains(&(id, run.spoiler)) {
                spans.push(Piece::Text(shut_spoiler(&run.text, rtl).link(Tap::Spoiler(id, run.spoiler))));
                continue;
            }
            if style & markdown::CODE != 0 {
                spans.push(Piece::Text(styled(span(run.text).color(color), style, rtl)));
                continue;
            }
            if let Some(url) = run.link {
                spans.push(Piece::Text(styled(span(run.text).color(LINK).underline(!rtl), style, rtl).link(Tap::Url(url))));
                continue;
            }
            for seg in store.resolve_mentions(&run.text, guild) {
                if let Seg::Emoji(name, eid) = &seg
                    && flow
                {
                    spans.push(Piece::Emoji(name.clone(), *eid));
                    continue;
                }
                if let Seg::Text(t) = &seg
                    && flow
                {
                    for word in t.split_inclusive(' ') {
                        spans.push(Piece::Text(styled(span(word.to_owned()).color(color), style, rtl)));
                    }
                    continue;
                }
                spans.push(Piece::Text(match seg {
                    Seg::Emoji(name, _) => styled(span(format!(":{name}:")).color(color), style, rtl),
                    Seg::Text(t) => styled(span(t).color(color), style, rtl),
                    Seg::Mention(t, kind, mid) => {
                        let s = if rtl {
                            styled(span(t).color(MENTION_FG), style | markdown::BOLD, rtl)
                        } else {
                            styled(span(t).color(MENTION_FG).background(MENTION_BG), style, rtl)
                        };
                        match kind {
                            '@' => s.link(Tap::User(mid)),
                            '#' => s.link(Tap::Channel(mid)),
                            _ => s,
                        }
                    }
                    Seg::Link(u) => styled(span(u.clone()).color(LINK).underline(!rtl), style, rtl).link(Tap::Url(u)),
                    // Discord sets timestamps on a faint grey patch.
                    Seg::Time(t) if rtl => styled(span(t).color(color), style, rtl),
                    Seg::Time(t) => styled(span(t).color(color).background(Color::from_rgba8(0xff, 0xff, 0xff, 0.06)), style, rtl),
                }));
            }
        }
        if edited {
            spans.push(Piece::Text(span(" (edited)").color(FAINT).size(11)));
        }
        let tap = |t| Message::Chat(ChatMsg::Tap(t));
        let el: Element<'a, Message> = if flow {
            // Discord draws inline emoji about 1.4 times the text's height.
            let side = (size * 1.45_f32).round();
            let words = spans.into_iter().map(|p| match p {
                Piece::Text(s) => rich_text([s]).size(size).on_link_click(tap).into(),
                Piece::Emoji(name, eid) => self.emoji_image(&name, Some(eid), side),
            });
            row(words).align_y(Alignment::Center).wrap().into()
        } else {
            let spans: Vec<Span<'a, Tap>> = spans.into_iter().filter_map(|p| if let Piece::Text(s) = p { Some(s) } else { None }).collect();
            let rich = rich_text(spans).size(size).on_link_click(tap);
            // A container, not rich_text's own alignment: that draws past the edge in iced 0.14.
            if right { container(rich).align_right(Length::Fill).into() } else { rich.into() }
        };
        if line == Line::Quote {
            let bar = container(Space::new()).width(4).height(Length::Fill).style(|_| rounded(Color::from_rgb8(0x4e, 0x50, 0x58), 2.0));
            return row![bar, el].spacing(10).height(Length::Shrink).into();
        }
        el
    }

    /// A message that's only custom emoji shows them big, like in Discord.
    fn big_emoji<'a>(&self, list: Vec<(String, u64)>, edited: bool) -> Element<'a, Message> {
        let mut r = row![].spacing(4).align_y(Alignment::End);
        for (name, id) in list {
            r = r.push(self.emoji_image(&name, Some(id), 48.0));
        }
        if edited {
            r = r.push(edited_note());
        }
        r.into()
    }

    pub(super) fn emoji_image<'a>(&self, name: &str, id: Option<u64>, side: f32) -> Element<'a, Message> {
        match id.map(model::emoji_url).and_then(|u| match self.images.get(&u) {
            Some(Img::Ready(h, _)) => Some(h.clone()),
            _ => None,
        }) {
            Some(h) => image(h).width(side).height(side).into(),
            None if id.is_some() => text(format!(":{name}:")).size(side * 0.4).color(MUTED).shaping(text::Shaping::Advanced).into(),
            None => text(name.to_owned()).size(side * 0.8).shaping(text::Shaping::Advanced).into(),
        }
    }

    fn edit_box<'a>(&'a self, draft: &'a str) -> Element<'a, Message> {
        let rtl = starts_rtl([draft]);
        let input = text_input("Edit message", draft)
            .id(EDIT_BOX)
            .on_input(|s| Message::Chat(ChatMsg::EditText(s)))
            .on_submit(Message::Chat(ChatMsg::SaveEdit))
            .padding(10)
            .size(15)
            .align_x(if rtl { iced::alignment::Horizontal::Right } else { iced::alignment::Horizontal::Left })
            .style(input_style);
        let hint = row![
            text("escape to ").size(12).color(FAINT),
            link_button("cancel", Message::Chat(ChatMsg::CancelEdit)),
            text(" • enter to ").size(12).color(FAINT),
            link_button("save", Message::Chat(ChatMsg::SaveEdit)),
        ]
        .align_y(Alignment::Center);
        column![crate::rtl_input::rtl_keys(input, rtl), hint].spacing(4).into()
    }

    /// A poll as Discord draws it: the question, then the answers. Before
    /// you vote they're buttons; after you vote, or once it closes, each
    /// shows its share of the votes as a bar.
    pub(super) fn poll_view<'a>(&self, m: &'a Msg) -> Option<Element<'a, Message>> {
        let p = m.poll.as_deref()?;
        let open = p.open();
        let results = p.voted() || !open;
        let total = p.total();
        let mut col = column![
            text(p.question.clone()).size(16).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced),
            text(if p.multi { "Select one or more answers" } else { "Select one answer" }).size(12).color(MUTED),
        ]
        .spacing(8);
        for a in &p.answers {
            let share = (a.votes * 100 + total / 2).checked_div(total).unwrap_or(0);
            let mut label = row![].spacing(8).align_y(Alignment::Center);
            if let Some(e) = &a.emoji {
                label = label.push(self.emoji_image(&e.name, e.id, 18.0));
            }
            label = label.push(text(a.text.clone()).size(14).color(TEXT).shaping(text::Shaping::Advanced).width(Length::Fill));
            if results {
                let votes = if a.votes == 1 { "1 vote".to_string() } else { format!("{} votes", a.votes) };
                label = label.push(text(format!("{votes}  {share}%")).size(12).font(BOLD).color(if a.me { Color::WHITE } else { MUTED }));
            }
            let me = a.me;
            // The bar: the answer's share of the width filled, left to right,
            // drawn as a hard-edged gradient behind the label.
            let bar = results.then(|| {
                let fill = if me { Color::from_rgba8(0x58, 0x65, 0xf2, 0.45) } else { Color::from_rgba8(255, 255, 255, 0.08) };
                let f = share.min(100) as f32 / 100.0;
                Background::Gradient(iced::Gradient::Linear(
                    iced::gradient::Linear::new(iced::Radians(std::f32::consts::FRAC_PI_2))
                        .add_stop(0.0, fill)
                        .add_stop(f, fill)
                        .add_stop((f + 0.001).min(1.0), BG)
                        .add_stop(1.0, BG),
                ))
            });
            let b = button(container(label).width(Length::Fill)).padding([8, 12]).width(Length::Fill).style(move |_, st| button::Style {
                background: Some(match bar {
                    Some(g) => g,
                    None => Background::Color(if hot(st) { HOVER } else { BG }),
                }),
                border: Border { color: if me { ACCENT } else { Color::TRANSPARENT }, width: 1.0, radius: 6.0.into() },
                ..Default::default()
            });
            col = col.push(if open { b.on_press(Message::Chat(ChatMsg::Vote(m.id, a.id))) } else { b });
        }
        let votes = if total == 1 { "1 vote".to_string() } else { format!("{total} votes") };
        let when = match p.expiry {
            _ if !open => "Poll closed".to_string(),
            Some(e) => {
                let left = (e - chrono::Utc::now()).num_minutes().max(1);
                match left {
                    m if m < 60 => format!("{m}m left"),
                    m if m < 48 * 60 => format!("{}h left", m / 60),
                    m => format!("{}d left", m / (24 * 60)),
                }
            }
            None => String::new(),
        };
        col = col.push(text(if when.is_empty() { votes } else { format!("{votes} · {when}") }).size(12).color(FAINT));
        Some(container(col).padding(14).max_width(460).style(|_| rounded(BG_SIDE, 8.0)).into())
    }

    /// The row of reaction pills under a message.
    pub(super) fn reactions<'a>(&self, m: &Msg) -> Option<Element<'a, Message>> {
        if m.reactions.is_empty() {
            return None;
        }
        let mut r = row![].spacing(4);
        for re in &m.reactions {
            let me = re.me;
            let pill = row![
                self.emoji_image(&re.emoji.name, re.emoji.id, 18.0),
                text(re.count.to_string()).size(13).color(if me { MENTION_FG } else { MUTED })
            ]
            .spacing(5)
            .align_y(Alignment::Center);
            let key = (m.id, re.emoji.api_key(), re.count);
            let tip = reacted_tip(self.chat.reactors.get(&key), re.count, &re.emoji);
            let b = button(pill)
                .padding([2, 7])
                .style(move |_, s| button::Style {
                    background: Some(Background::Color(match (me, s) {
                        (true, _) => Color::from_rgba8(0x58, 0x65, 0xf2, 0.15),
                        (false, button::Status::Hovered) => HOVER,
                        _ => BG_SIDE,
                    })),
                    border: Border { color: if me { ACCENT } else { Color::TRANSPARENT }, width: 1.0, radius: 8.0.into() },
                    ..Default::default()
                })
                .on_press(Message::Chat(ChatMsg::React(m.id, re.emoji.clone())));
            let hover = mouse_area(b).on_enter(Message::Chat(ChatMsg::ReactHover(m.id, re.emoji.clone(), re.count)));
            r = r.push(iced::widget::tooltip(
                hover,
                container(text(tip).size(13).shaping(text::Shaping::Advanced)).padding([6, 10]).max_width(260).style(ui::tip_style),
                iced::widget::tooltip::Position::Top,
            ));
        }
        Some(r.wrap().vertical_spacing(4).into())
    }

    /// A message row with its hover tool bar: react, reply, and edit or delete
    /// for our own. The bar sits over the row's top right corner, as in Discord.
    pub(super) fn with_tools<'a>(&'a self, store: &Store, m: &Msg, row: Element<'a, Message>) -> Element<'a, Message> {
        let id = m.id;
        let open = id != 0 && (self.chat.hover == Some(id) || self.chat.picker == Some(id) || self.chat.confirm_delete == Some(id));
        let bar: Element<'a, Message> = if !open || self.chat.editing.as_ref().is_some_and(|(e, _)| *e == id) {
            Space::new().into()
        } else if self.chat.confirm_delete == Some(id) {
            tool_bar(
                row![
                    text("Delete this message?").size(13).color(TEXT),
                    button(text("Delete").size(13))
                        .padding([4, 10])
                        .style(|_, s| call_style(RED, s))
                        .on_press(Message::Chat(ChatMsg::Delete(id))),
                    button(text("Cancel").size(13))
                        .padding([4, 10])
                        .style(|_, s| item_style(false, s))
                        .on_press(Message::Chat(ChatMsg::CancelDelete)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            )
        } else if self.chat.picker == Some(id) {
            let mut r = row![].spacing(2);
            for e in QUICK {
                r = r.push(
                    button(text(e).size(18).shaping(text::Shaping::Advanced))
                        .padding([2, 5])
                        .style(|_, s| item_style(false, s))
                        .on_press(Message::Chat(ChatMsg::React(id, Emoji::unicode(e)))),
                );
            }
            tool_bar(r)
        } else {
            let mut r = row![
                tool(Icon::Smile, "tool-react", "Add Reaction", ChatMsg::Picker(id)),
                tool(Icon::Reply, "tool-reply", "Reply", ChatMsg::Reply(id)),
                tool(Icon::Forward, "tool-forward", "Forward", ChatMsg::Forward(id))
            ]
            .spacing(2);
            // 19 is a reply; other kinds are system messages, which can't be edited.
            if !m.content.is_empty() {
                r = r.push(tool(Icon::Copy, "tool-copy", "Copy Text", ChatMsg::Copy(id)));
            }
            r = r.push(tool(Icon::Link, "tool-link", "Copy Message Link", ChatMsg::CopyLink(id))).push(tool(
                Icon::Pin,
                if m.pinned { "tool-unpin" } else { "tool-pin" },
                if m.pinned { "Unpin Message" } else { "Pin Message" },
                ChatMsg::Pin(id, !m.pinned),
            ));
            if m.author_id == store.me && matches!(m.kind, 0 | 19) {
                r = r.push(tool(Icon::Pencil, "tool-edit", "Edit", ChatMsg::Edit(id))).push(tool(
                    Icon::Trash,
                    "tool-delete",
                    "Delete Message",
                    ChatMsg::AskDelete(id),
                ));
            }
            tool_bar(r)
        };
        let over = container(bar).align_right(Length::Fill).padding(Padding { top: 2.0, right: 16.0, bottom: 0.0, left: 0.0 });
        let highlight = open && self.chat.editing.is_none();
        let base =
            container(row).style(move |_| if highlight { bg(Color::from_rgba8(0, 0, 0, 0.08)) } else { container::Style::default() });
        let mut area = mouse_area(Stack::new().push(base).push(over));
        if id != 0 {
            area = area
                .on_right_press(Message::Menu(menu::MenuMsg::Open(menu::Target::Message(m.channel_id, id))))
                .on_press(Message::Menu(menu::MenuMsg::AltClick(m.channel_id, id)));
        }
        area.on_enter(Message::Chat(ChatMsg::Hover(id, m.author_id, true)))
            .on_exit(Message::Chat(ChatMsg::Hover(id, m.author_id, false)))
            .into()
    }

    /// "Replying to X" above the composer.
    pub(super) fn reply_bar<'a>(&self) -> Option<Element<'a, Message>> {
        let (_, name) = self.chat.replying.as_ref()?;
        Some(
            container(
                row![
                    text("Replying to ").size(13).color(MUTED),
                    text(name.to_string()).size(13).font(BOLD).color(TEXT).shaping(text::Shaping::Advanced),
                    Space::new().width(Length::Fill),
                    button(text(if self.chat.reply_ping { "@ ON" } else { "@ OFF" }).size(13).font(BOLD).color(if self.chat.reply_ping {
                        LINK
                    } else {
                        MUTED
                    }))
                    .padding([0, 8])
                    .style(|_, s| item_style(false, s))
                    .on_press(Message::Chat(ChatMsg::ReplyPing)),
                    button(text("✕").size(13).color(MUTED))
                        .padding([0, 6])
                        .style(|_, s| item_style(false, s))
                        .on_press(Message::Chat(ChatMsg::CancelReply)),
                ]
                .align_y(Alignment::Center),
            )
            .padding([6, 12])
            .style(|_| rounded(BG_SIDE, 8.0))
            .into(),
        )
    }

    /// The small line under the composer: who is typing, or why an action failed.
    /// It always takes its height so the messages don't jump when it fills.
    pub(super) fn under_composer<'a>(&self, channel: u64) -> Element<'a, Message> {
        let line = self.typing_or_error(channel);
        // Discord's slowmode note sits at the right of the same line, with
        // the time left once I've sent.
        let slowmode = self.store.as_ref().and_then(|s| s.channels.get(&channel)).map_or(0, |c| c.slowmode);
        let line: Element<'a, Message> = if slowmode == 0 {
            line
        } else {
            let note = match self.chat.slow_left(channel) {
                Some(left) => format!("⏱ {}:{:02}", left / 60, left % 60),
                None => "⏱ Slowmode is enabled".into(),
            };
            let note = text(note).size(12).color(MUTED).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None);
            row![container(line).width(Length::Fill), note].into()
        };
        container(line).height(18).padding(Padding { top: 2.0, right: 4.0, bottom: 0.0, left: 4.0 }).into()
    }

    fn typing_or_error<'a>(&self, channel: u64) -> Element<'a, Message> {
        let line = if let Some(e) = &self.chat.error {
            text(format!("Couldn't do that: {e}")).color(RED)
        } else {
            let names: Vec<&str> = self.chat.typing.get(&channel).map(|l| l.iter().map(|(_, n, _)| &**n).collect()).unwrap_or_default();
            text(match names.as_slice() {
                [] => String::new(),
                [a] => format!("{a} is typing…"),
                [a, b] => format!("{a} and {b} are typing…"),
                [a, b, c] => format!("{a}, {b} and {c} are typing…"),
                _ => "Several people are typing…".into(),
            })
            .color(MUTED)
        };
        line.size(12).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None).into()
    }
}

/// Bold, italic, code, underline and strike for one piece of text. Lines and
/// backgrounds are left off right-to-left text, which iced draws them wrong on.
fn styled<'a>(s: Span<'a, Tap>, style: u8, rtl: bool) -> Span<'a, Tap> {
    let s = if style & markdown::CODE != 0 {
        let s = s.font(Font::MONOSPACE);
        if rtl { s } else { s.background(CODE_BG).padding([0, 2]) }
    } else if style & (markdown::BOLD | markdown::ITALIC) != 0 {
        s.font(Font {
            weight: if style & markdown::BOLD != 0 { font::Weight::Bold } else { font::Weight::Normal },
            style: if style & markdown::ITALIC != 0 { font::Style::Italic } else { font::Style::Normal },
            ..Font::with_name("Noto Sans")
        })
    } else {
        s
    };
    if rtl {
        return s;
    }
    let s = if style & markdown::SPOILER != 0 { s.background(SPOILER_OPEN) } else { s };
    s.underline(style & markdown::UNDERLINE != 0).strikethrough(style & markdown::STRIKE != 0)
}

/// A closed spoiler: a dark block over the text, or on right-to-left lines
/// (where backgrounds draw in the wrong place) the text swapped for shading.
fn shut_spoiler<'a>(t: &str, rtl: bool) -> Span<'a, Tap> {
    if rtl {
        span("▒".repeat(t.chars().count().clamp(1, 24))).color(FAINT)
    } else {
        span(t.to_owned()).color(SPOILER_SHUT).background(SPOILER_SHUT)
    }
}

fn edited_note<'a>() -> Element<'a, Message> {
    text("(edited)").size(11).color(FAINT).into()
}

fn link_button<'a>(label: &'a str, msg: Message) -> Element<'a, Message> {
    button(text(label).size(12).color(LINK)).padding(0).style(|_, _| button::Style::default()).on_press(msg).into()
}

/// `id` names the button for the end-to-end tests; only one bar shows at a time.
/// One button of a message's hover tool bar, with its name on hover.
fn tool<'a>(icon: Icon, id: &'static str, tip: &'static str, msg: ChatMsg) -> Element<'a, Message> {
    let b = button(container(image(crate::icons::get(icon, Tint::Light)).width(18).height(18)).center(28).id(id))
        .padding(0)
        .style(|_, s| item_style(false, s))
        .on_press(Message::Chat(msg));
    ui::with_tip(b, tip)
}

fn tool_bar<'a>(content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
    container(content)
        .padding(3)
        .style(|_| container::Style {
            background: Some(Background::Color(BG_SIDE)),
            border: Border { color: Color::from_rgba8(0, 0, 0, 0.35), width: 1.0, radius: 6.0.into() },
            ..Default::default()
        })
        .into()
}

/// Discord's tip on a reaction: "Sara, Lina and 3 others reacted with :fire:".
fn reacted_tip(names: Option<&Option<Vec<String>>>, count: u32, emoji: &Emoji) -> String {
    let what = if emoji.id.is_some() { format!(":{}:", emoji.name) } else { emoji.name.clone() };
    let names = match names {
        Some(Some(n)) if !n.is_empty() => n,
        Some(None) => return "Loading…".into(),
        _ => return format!("{count} reacted with {what}"),
    };
    let others = count.saturating_sub(names.len() as u32);
    let who = match (names.as_slice(), others) {
        ([one], 0) => one.clone(),
        ([a, b], 0) => format!("{a} and {b}"),
        (list, 0) => format!("{} and {}", list[..list.len() - 1].join(", "), list[list.len() - 1]),
        (list, 1) => format!("{} and 1 other", list.join(", ")),
        (list, n) => format!("{} and {n} others", list.join(", ")),
    };
    format!("{who} reacted with {what}")
}

/// One piece of a text line: a span of text, or a custom emoji drawn as
/// its picture between the words. Nearly every piece is text and they live
/// for one frame, so boxing the big variant would only add an allocation
/// per span.
#[allow(clippy::large_enum_variant)]
enum Piece<'a> {
    Text(Span<'a, Tap>),
    Emoji(String, u64),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reaction_tips() {
        let fire = Emoji { name: "🔥".into(), id: None };
        let names = |v: &[&str]| Some(v.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        assert_eq!(reacted_tip(Some(&names(&["Sara"])), 1, &fire), "Sara reacted with 🔥");
        assert_eq!(reacted_tip(Some(&names(&["Sara", "Lina"])), 2, &fire), "Sara and Lina reacted with 🔥");
        assert_eq!(reacted_tip(Some(&names(&["A", "B", "C"])), 3, &fire), "A, B and C reacted with 🔥");
        assert_eq!(reacted_tip(Some(&names(&["A", "B", "C"])), 4, &fire), "A, B, C and 1 other reacted with 🔥");
        assert_eq!(reacted_tip(Some(&names(&["A", "B", "C"])), 9, &fire), "A, B, C and 6 others reacted with 🔥");
        assert_eq!(reacted_tip(Some(&None), 2, &fire), "Loading…");
        let party = Emoji { name: "party".into(), id: Some(777) };
        assert_eq!(reacted_tip(None, 2, &party), "2 reacted with :party:");
    }
}
