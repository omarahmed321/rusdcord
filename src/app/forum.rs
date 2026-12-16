//! Forum channels, as in Discord: in place of a chat, a list of posts (each
//! one a thread with a title), newest activity first, and a box at the top
//! to start a new post. Opening a post shows it like any thread.

use iced::widget::{Space, button, column, container, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Task};

use super::*;
use crate::net::ForumPost;

#[derive(Debug, Clone)]
pub enum ForumMsg {
    Open(u64),
    Loaded(u64, Result<Vec<ForumPost>, String>),
    Title(String),
    Body(String),
    Post,
    Posted(String, Result<u64, String>),
}

/// The forum on screen. Its posts are dropped when another channel opens.
pub struct Forum {
    pub channel: u64,
    posts: Option<Vec<ForumPost>>,
    title: String,
    body: String,
    sending: bool,
    error: Option<String>,
}

impl App {
    pub(super) fn update_forum(&mut self, msg: ForumMsg) -> Task<Message> {
        let token = self.token.clone().unwrap_or_default();
        match msg {
            ForumMsg::Open(id) => {
                self.channel = Some(id);
                self.forum =
                    Some(Forum { channel: id, posts: None, title: String::new(), body: String::new(), sending: false, error: None });
                return Task::perform(net::forum_posts(token, id), move |r| Message::Forum(ForumMsg::Loaded(id, r)));
            }
            ForumMsg::Loaded(id, r) => {
                let Some(f) = self.forum.as_mut().filter(|f| f.channel == id) else {
                    return Task::none();
                };
                match r {
                    Ok(posts) => {
                        // Known to the store, so a post opens like any thread.
                        if let Some(store) = &mut self.store {
                            for p in &posts {
                                store.ensure_thread(p.id, id, &p.name);
                            }
                        }
                        f.posts = Some(posts);
                    }
                    Err(e) => f.error = Some(e),
                }
            }
            ForumMsg::Title(t) => {
                if let Some(f) = &mut self.forum {
                    f.title = t;
                }
            }
            ForumMsg::Body(b) => {
                if let Some(f) = &mut self.forum {
                    f.body = b;
                }
            }
            ForumMsg::Post => {
                let Some(f) = self.forum.as_mut().filter(|f| !f.sending && !f.title.trim().is_empty() && !f.body.trim().is_empty()) else {
                    return Task::none();
                };
                f.sending = true;
                f.error = None;
                let (forum, title, body) = (f.channel, f.title.trim().to_owned(), f.body.clone());
                let shown = title.clone();
                return Task::perform(net::create_post(token, forum, title, body), move |r| {
                    Message::Forum(ForumMsg::Posted(shown.clone(), r))
                });
            }
            ForumMsg::Posted(title, r) => {
                let Some(f) = &mut self.forum else {
                    return Task::none();
                };
                f.sending = false;
                let forum = f.channel;
                match r {
                    // Straight into the new post, as Discord does.
                    Ok(id) => return self.update(Message::OpenThread(id, forum, title)),
                    Err(e) => f.error = Some(e),
                }
            }
        }
        Task::none()
    }

    pub(super) fn forum_view<'a>(&'a self, store: &'a Store, header: Element<'a, Message>) -> Element<'a, Message> {
        let Some(f) = &self.forum else {
            return header;
        };
        let new_post = column![
            text_input("Post title", &f.title).on_input(|t| Message::Forum(ForumMsg::Title(t))).padding(10).size(16).style(input_style),
            row![
                text_input("Write the first message", &f.body)
                    .on_input(|b| Message::Forum(ForumMsg::Body(b)))
                    .on_submit(Message::Forum(ForumMsg::Post))
                    .padding(10)
                    .size(15)
                    .style(input_style),
                button(text(if f.sending { "Posting…" } else { "Post" }).size(14).font(BOLD).color(Color::WHITE))
                    .padding([10, 16])
                    .style(|_, s| button::Style {
                        background: Some(Background::Color(if hot(s) { Color::from_rgb8(0x47, 0x52, 0xc4) } else { ACCENT })),
                        border: Border { radius: 8.0.into(), ..Border::default() },
                        ..Default::default()
                    })
                    .on_press(Message::Forum(ForumMsg::Post)),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        ]
        .spacing(8);
        let mut list = column![container(new_post).padding(12).style(|_| rounded(BG_SIDE, 8.0))].spacing(8).padding([16, 16]);
        if let Some(e) = &f.error {
            list = list.push(text(format!("Couldn't do that: {e}")).size(13).color(RED));
        }
        match &f.posts {
            None => list = list.push(text("Loading posts…").color(FAINT)),
            Some(posts) if posts.is_empty() => list = list.push(text("No posts yet. Start the first one.").color(MUTED)),
            Some(posts) => {
                for p in posts {
                    list = list.push(post_card(store, f.channel, p));
                }
            }
        }
        column![header, scrollable(list).height(Length::Fill).direction(thin_scroll())].into()
    }
}

/// One post in the list: its title, the start of its opening message, who
/// started it and how many replies it has.
fn post_card<'a>(store: &'a Store, forum: u64, p: &'a ForumPost) -> Element<'a, Message> {
    let mut body = column![text(p.name.clone()).size(16).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced)].spacing(4);
    if let Some(first) = &p.first {
        let preview: String = first.chars().take(160).collect();
        body = body.push(text(preview).size(14).color(MUTED).shaping(text::Shaping::Advanced));
    }
    let author = store.users.get(&p.author).map(|n| n.to_string()).unwrap_or_default();
    let replies = match p.replies {
        1 => "1 message".to_owned(),
        n => format!("{n} messages"),
    };
    body = body.push(
        row![
            text(author).size(13).color(TEXT).shaping(text::Shaping::Advanced),
            Space::new().width(Length::Fill),
            text(format!("💬 {replies}")).size(13).color(FAINT).shaping(text::Shaping::Advanced),
        ]
        .align_y(Alignment::Center),
    );
    button(body)
        .width(Length::Fill)
        .padding(Padding::from([12, 16]))
        .style(|_, s| button::Style {
            background: Some(Background::Color(if hot(s) { BG_INPUT } else { BG_SIDE })),
            border: Border { radius: 8.0.into(), ..Border::default() },
            ..Default::default()
        })
        .on_press(Message::OpenThread(p.id, forum, p.name.clone()))
        .into()
}
