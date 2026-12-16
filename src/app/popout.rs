//! The card that opens when a name or picture is clicked, as in Discord:
//! the person's picture, names, what they're doing, their roles in this
//! server, and a button to message them.

use iced::widget::{Space, Stack, button, column, container, mouse_area, row, text};
use iced::{Alignment, Background, Border, Element, Length, Padding, Point};

use super::*;

/// About Discord's popout width.
const WIDTH: f32 = 300.0;
/// A guess at its height, only to keep it inside the window.
const HEIGHT: f32 = 360.0;

pub(super) struct Popout {
    pub(super) user: u64,
    /// The server it was opened in, for roles; none in a DM.
    pub(super) guild: Option<u64>,
    at: Point,
}

impl Popout {
    pub(super) fn new(user: u64, guild: Option<u64>) -> Self {
        Popout { user, guild, at: menu::cursor() }
    }
}

impl App {
    /// The open card, if any, as a layer over the window; a click outside
    /// closes it.
    pub(super) fn popout_view<'a>(&'a self, store: &'a Store) -> Option<Element<'a, Message>> {
        let p = self.popout.as_ref()?;
        let user = p.user;
        let mut info = self.profile_info(store, user);
        let roles = p.guild.and_then(|g| store.guilds.iter().find(|x| x.id == g)).map(|g| g.roles_of(user)).unwrap_or_default();
        if !roles.is_empty() {
            let mut chips = row![].spacing(4);
            for (name, color) in roles {
                let dot = if color == 0 { GREY } else { rgb(color) };
                chips = chips.push(
                    container(
                        row![
                            container(Space::new().width(10).height(10)).style(move |_| rounded(dot, 5.0)),
                            text(name.to_string()).size(12).color(TEXT).shaping(text::Shaping::Advanced)
                        ]
                        .spacing(4)
                        .align_y(Alignment::Center),
                    )
                    .padding([2, 6])
                    .style(|_| rounded(BG_INPUT, 4.0)),
                );
            }
            info = info.push(column![text("Roles").size(12).font(BOLD).color(MUTED), chips.wrap().vertical_spacing(4)].spacing(6));
        }
        if user != store.me {
            let send = button(text(format!("Message @{}", store.name(user))).size(14).shaping(text::Shaping::Advanced))
                .width(Length::Fill)
                .padding([8, 12])
                .style(|_, s| primary_style(s))
                .on_press(Message::Home(HomeMsg::Message(user)));
            info = info.push(send);
        }
        let card = container(column![self.profile_top(store, user), container(info).padding([8, 16])].spacing(0))
            .width(WIDTH)
            .padding(Padding { bottom: 12.0, ..Padding::ZERO })
            .style(|_| container::Style {
                background: Some(Background::Color(BG_SIDE)),
                border: Border { radius: 8.0.into(), width: 1.0, color: LINE },
                ..Default::default()
            });
        let at = menu::keep_inside(p.at, iced::Size::new(WIDTH + 12.0, HEIGHT));
        let placed = container(card).padding(Padding { top: at.y, left: at.x, right: 0.0, bottom: 0.0 });
        let backdrop = mouse_area(container(Space::new()).width(Length::Fill).height(Length::Fill))
            .on_press(Message::Popout(None))
            .on_right_press(Message::Popout(None));
        Some(Stack::new().push(backdrop).push(placed).width(Length::Fill).height(Length::Fill).into())
    }
}
