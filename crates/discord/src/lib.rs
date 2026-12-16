//! Everything rusdcord knows about Discord itself, with no window code:
//! the data model, the REST calls, the gateway connection, QR login and
//! message markdown. The app crate draws this; the media crate builds on it.
//!
//! Pictures come back as `iced_core` image handles, the one UI type here, so
//! the app can show them without copying the pixels again.

pub mod anim;
pub mod cache;
pub mod gateway;
pub mod markdown;
pub mod mem;
pub mod model;
pub mod net;
pub mod qr_login;
