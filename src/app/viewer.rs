//! The picture viewer: a click on a picture in the chat opens it over the
//! whole window, dimmed behind, as Discord does, instead of sending you to
//! the browser.
//!
//! The full-size picture belongs to the viewer alone and is dropped when it
//! closes, so looking at a large photo doesn't leave megabytes in the image
//! cache. Until it arrives, the chat's smaller copy stands in for it.

use iced::widget::{button, column, container, image, mouse_area, text};
use iced::{Alignment, Background, Color, ContentFit, Element, Length, Task};

use super::*;

#[derive(Debug, Clone)]
pub enum ViewMsg {
    /// Open a picture: its chat preview, the full-size address, the link to
    /// the original and its file name.
    Open {
        preview: String,
        full: String,
        link: String,
        name: String,
    },
    Loaded(String, Result<image::Handle, String>),
    Close,
}

pub struct Viewer {
    preview: String,
    full: String,
    link: String,
    name: String,
    picture: Option<image::Handle>,
    failed: bool,
}

impl App {
    pub(super) fn update_viewer(&mut self, msg: ViewMsg) -> Task<Message> {
        match msg {
            ViewMsg::Open { preview, full, link, name } => {
                let url = full.clone();
                self.viewer = Some(Viewer { preview, full, link, name, picture: None, failed: false });
                // Decoded no bigger than the address asked the proxy for.
                return Task::perform(net::fetch_image(url.clone(), 1920, 1080), move |r| Message::View(ViewMsg::Loaded(url.clone(), r)));
            }
            ViewMsg::Loaded(url, r) => {
                // A late answer for a picture already closed or replaced is dropped.
                if let Some(v) = self.viewer.as_mut().filter(|v| v.full == url) {
                    match r {
                        Ok(h) => v.picture = Some(h),
                        Err(_) => v.failed = true,
                    }
                }
            }
            ViewMsg::Close => self.viewer = None,
        }
        Task::none()
    }

    pub(super) fn viewer_view(&self) -> Option<Element<'_, Message>> {
        let v = self.viewer.as_ref()?;
        let shown = v.picture.clone().or_else(|| match self.images.get(&v.preview) {
            Some(Img::Ready(h, _)) => Some(h.clone()),
            _ => None,
        });
        let picture: Element<'_, Message> = match shown {
            // A press on the picture itself shouldn't close it.
            Some(h) => mouse_area(image(h).content_fit(ContentFit::Contain).width(Length::Fill).height(Length::Fill))
                .on_press(Message::Ignore)
                .into(),
            None if v.failed => text("Couldn't load this picture.").color(MUTED).into(),
            None => text("Loading…").color(MUTED).into(),
        };
        let open = button(text("Open in Browser").size(14).color(Color::WHITE))
            .padding([4, 8])
            .style(|_, s| button::Style {
                background: hot(s).then_some(Background::Color(Color::from_rgba8(0xff, 0xff, 0xff, 0.1))),
                ..Default::default()
            })
            .on_press(Message::Open(v.link.clone()));
        let body = column![
            container(picture).center(Length::Fill).height(Length::Fill),
            text(v.name.clone()).size(13).color(MUTED).shaping(text::Shaping::Advanced),
            open,
        ]
        .spacing(8)
        .padding([32, 64])
        .align_x(Alignment::Center);
        Some(
            mouse_area(container(body).width(Length::Fill).height(Length::Fill).style(|_| bg(Color::from_rgba8(0, 0, 0, 0.85))))
                .on_press(Message::View(ViewMsg::Close))
                .into(),
        )
    }
}
