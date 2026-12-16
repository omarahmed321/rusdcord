//! The palette. These are Discord's current dark-theme tones (the near-black
//! refresh, not the older grey one), so the app reads as Discord at a glance.
//! Every colour the views use lives here, so a re-theme is one file.

use iced::Color;

/// The chat area and the header above it.
pub const BG: Color = Color::from_rgb8(0x1e, 0x1f, 0x24);
/// The channel and DM list, and the member list on the right.
pub const BG_SIDE: Color = Color::from_rgb8(0x17, 0x18, 0x1c);
/// The server rail on the far left.
pub const BG_RAIL: Color = Color::from_rgb8(0x11, 0x12, 0x15);
/// The message box and other raised surfaces inside the chat.
pub const BG_INPUT: Color = Color::from_rgb8(0x2a, 0x2b, 0x32);
/// Sunken fields: "Find a DM", the search box.
pub const FIELD: Color = Color::from_rgb8(0x0e, 0x0f, 0x12);
/// The account panel at the bottom of the side list.
pub const PANEL: Color = Color::from_rgb8(0x12, 0x13, 0x16);
pub const HOVER: Color = Color::from_rgb8(0x24, 0x25, 0x2b);
pub const SELECTED: Color = Color::from_rgb8(0x2c, 0x2d, 0x35);
/// Hairlines between areas.
pub const LINE: Color = Color::from_rgb8(0x26, 0x27, 0x2d);

pub const TEXT: Color = Color::from_rgb8(0xdb, 0xde, 0xe1);
pub const MUTED: Color = Color::from_rgb8(0x94, 0x9b, 0xa4);
pub const FAINT: Color = Color::from_rgb8(0x6d, 0x6f, 0x78);

/// Discord's blurple, for buttons and focus.
pub const ACCENT: Color = Color::from_rgb8(0x58, 0x65, 0xf2);
pub const MENTION_BG: Color = Color::from_rgba8(0x58, 0x65, 0xf2, 0.3);
pub const MENTION_FG: Color = Color::from_rgb8(0xc9, 0xcd, 0xfb);
pub const MENTION_ROW: Color = Color::from_rgba8(0xf0, 0xb2, 0x32, 0.08);
pub const LINK: Color = Color::from_rgb8(0x00, 0xa8, 0xfc);
pub const RED: Color = Color::from_rgb8(0xf2, 0x3f, 0x43);
pub const GREEN: Color = Color::from_rgb8(0x23, 0xa5, 0x59);
pub const IDLE: Color = Color::from_rgb8(0xf0, 0xb2, 0x32);
pub const GREY: Color = Color::from_rgb8(0x80, 0x84, 0x8e);
/// The "New" line over the first unread message, red as in Discord.
pub const NEW: Color = Color::from_rgb8(0xf2, 0x3f, 0x43);

/// Behind call tiles and the stream view.
pub const CALL_BG: Color = Color::from_rgb8(0x0b, 0x0b, 0x0d);
pub const TILE: Color = Color::from_rgb8(0x23, 0x24, 0x28);
