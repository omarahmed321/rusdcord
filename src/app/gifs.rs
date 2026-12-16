//! The GIF picker over the message box, as in Discord: trending GIFs when
//! it opens, a search box, and a click sends the GIF at once while keeping
//! whatever was typed.
//!
//! The grid shows stills, and they live only while the picker is open, so
//! browsing GIFs doesn't leave pictures in memory afterwards.

use std::collections::HashMap;
use std::time::Duration;

use iced::widget::{button, column, container, image, operation, row, scrollable, text, text_input};
use iced::{Background, Border, Color, Element, Length, Task};

use super::*;
use crate::net::Gif;

/// Wait this long after the last key before searching, so typing "cats"
/// asks once, not four times.
const SEARCH_DELAY: Duration = Duration::from_millis(350);
const COLUMNS: usize = 3;
const TILE_W: f32 = 128.0;
/// The height a tile gets when the GIF's size isn't known.
const TILE_H: f32 = 96.0;
const FIELD_ID: &str = "gif-search";

#[derive(Debug, Clone)]
pub enum GifMsg {
    Toggle,
    Query(String),
    /// The pause after typing ended; search if the words are still these.
    Search(String),
    Found(String, Result<Vec<Gif>, String>),
    Thumb(String, Result<image::Handle, String>),
    Pick(usize),
}

#[derive(Default)]
pub struct Gifs {
    query: String,
    /// The words the results are for ("" for trending), and the results.
    found: Option<(String, Result<Vec<Gif>, String>)>,
    thumbs: HashMap<String, Option<image::Handle>>,
}

/// A tile's height at the grid's column width, keeping the GIF's shape
/// within sensible bounds.
fn tile_height(gif: &Gif) -> f32 {
    if gif.width == 0 || gif.height == 0 {
        return TILE_H;
    }
    (TILE_W * gif.height as f32 / gif.width as f32).clamp(56.0, 220.0)
}

impl Gifs {
    /// How many stills have arrived, for tests.
    #[cfg(test)]
    pub fn loaded(&self) -> usize {
        self.thumbs.values().filter(|t| t.is_some()).count()
    }
}

impl App {
    pub(super) fn update_gifs(&mut self, m: GifMsg) -> Task<Message> {
        match m {
            GifMsg::Toggle => {
                if self.gifs.take().is_some() {
                    return Task::none();
                }
                self.home.emoji_open = false;
                self.gifs = Some(Gifs::default());
                return Task::batch([operation::focus(FIELD_ID), self.fetch_gifs(String::new())]);
            }
            GifMsg::Query(q) => {
                let Some(g) = &mut self.gifs else { return Task::none() };
                g.query = q.clone();
                return Task::perform(async { tokio::time::sleep(SEARCH_DELAY).await }, move |_| Message::Gifs(GifMsg::Search(q.clone())));
            }
            GifMsg::Search(q) => {
                if self.gifs.as_ref().is_some_and(|g| g.query == q) {
                    return self.fetch_gifs(q);
                }
            }
            GifMsg::Found(q, r) => {
                let Some(g) = self.gifs.as_mut().filter(|g| g.query.trim() == q) else {
                    return Task::none();
                };
                let wanted: Vec<String> = r.iter().flatten().map(|x| x.preview.clone()).collect();
                // Stills of the last results go; the new ones load.
                g.thumbs.retain(|k, _| wanted.contains(k));
                let mut loads = Vec::new();
                for url in wanted {
                    if !g.thumbs.contains_key(&url) {
                        g.thumbs.insert(url.clone(), None);
                        loads.push(Task::perform(net::fetch_image(url.clone(), TILE_W as u32 * 2, 440), move |r| {
                            Message::Gifs(GifMsg::Thumb(url.clone(), r))
                        }));
                    }
                }
                g.found = Some((q, r));
                return Task::batch(loads);
            }
            GifMsg::Thumb(url, r) => {
                if let (Some(g), Ok(h)) = (&mut self.gifs, r)
                    && let Some(slot) = g.thumbs.get_mut(&url)
                {
                    *slot = Some(h);
                }
            }
            GifMsg::Pick(i) => {
                let gif = self.gifs.as_ref().and_then(|g| g.found.as_ref()?.1.as_ref().ok()?.get(i).cloned());
                let (Some(gif), Some(channel)) = (gif, self.channel) else {
                    return Task::none();
                };
                self.gifs = None;
                return self.send_out(net::Outgoing { channel, content: gif.url, ..Default::default() }, None);
            }
        }
        Task::none()
    }

    fn fetch_gifs(&self, query: String) -> Task<Message> {
        let q = query.trim().to_owned();
        let search = (!q.is_empty()).then(|| q.clone());
        Task::perform(net::gifs(self.tok(), search), move |r| Message::Gifs(GifMsg::Found(q.clone(), r)))
    }

    /// The picker, when open: the search box over a grid of stills.
    pub(super) fn gif_picker<'a>(&'a self) -> Option<Element<'a, Message>> {
        let g = self.gifs.as_ref()?;
        let field = text_input("Search Tenor", &g.query)
            .id(FIELD_ID)
            .on_input(|q| Message::Gifs(GifMsg::Query(q)))
            .padding(8)
            .size(14)
            .style(input_style);
        let heading = if g.query.trim().is_empty() { "Trending GIFs" } else { "Results" };
        let body: Element<'a, Message> = match &g.found {
            None => text("Loading…").size(13).color(MUTED).into(),
            Some((_, Err(e))) => text(format!("Couldn't load GIFs: {e}")).size(13).color(RED).into(),
            Some((q, Ok(list))) if list.is_empty() => {
                text(format!("No GIFs for “{q}”.")).size(13).color(MUTED).shaping(text::Shaping::Advanced).into()
            }
            Some((_, Ok(list))) => {
                // Masonry, like Discord: each GIF keeps its shape and goes
                // under the shortest column so far.
                let mut cols: Vec<(f32, iced::widget::Column<'a, Message>)> = (0..COLUMNS).map(|_| (0.0, column![].spacing(6))).collect();
                for (i, gif) in list.iter().enumerate() {
                    let h = tile_height(gif);
                    let shortest = cols.iter_mut().min_by(|a, b| a.0.total_cmp(&b.0)).expect("COLUMNS > 0");
                    shortest.0 += h + 6.0;
                    shortest.1 = std::mem::replace(&mut shortest.1, column![]).push(self.gif_tile(g, gif, h, i));
                }
                let grid = row(cols.into_iter().map(|(_, c)| c.into())).spacing(6);
                scrollable(grid).direction(thin_scroll()).height(Length::Fill).into()
            }
        };
        let col = column![field, text(heading).size(12).font(BOLD).color(MUTED), body].spacing(10);
        Some(
            container(col)
                .padding(10)
                .width(TILE_W * COLUMNS as f32 + 6.0 * (COLUMNS - 1) as f32 + 28.0)
                .height(380)
                .style(|_| container::Style {
                    background: Some(Background::Color(BG_SIDE)),
                    border: Border { radius: 8.0.into(), width: 1.0, color: LINE },
                    shadow: iced::Shadow { color: Color::from_rgba8(0, 0, 0, 0.4), offset: iced::Vector::new(0.0, 6.0), blur_radius: 18.0 },
                    ..Default::default()
                })
                .into(),
        )
    }

    fn gif_tile<'a>(&'a self, g: &'a Gifs, gif: &Gif, height: f32, index: usize) -> Element<'a, Message> {
        let inner: Element<'a, Message> = match g.thumbs.get(&gif.preview) {
            Some(Some(h)) => image(h.clone()).width(TILE_W).height(height).content_fit(iced::ContentFit::Contain).into(),
            _ => container(text("GIF").size(12).color(FAINT)).center(TILE_W).height(height).into(),
        };
        button(container(inner).style(|_| rounded(BG_RAIL, 6.0)))
            .padding(0)
            .on_press(Message::Gifs(GifMsg::Pick(index)))
            .style(|_, s| button::Style {
                border: Border {
                    radius: 6.0.into(),
                    width: 2.0,
                    color: if matches!(s, button::Status::Hovered) { ACCENT } else { Color::TRANSPARENT },
                },
                ..Default::default()
            })
            .into()
    }
}
