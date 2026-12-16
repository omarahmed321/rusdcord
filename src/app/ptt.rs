//! Push-to-talk: hold a key to talk, as in Discord's Input Mode setting.
//!
//! The key is matched by its physical position, not the letter it types,
//! so it keeps working when the keyboard switches to Arabic. Key events are
//! handled right in the event listener, without a message each, because
//! the audio thread only needs a flag and a message would rebuild the view.
//!
//! It works while rusdcord's window has focus; on Wayland a program can't
//! see keys pressed in other windows without the desktop's permission.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use iced::keyboard;

use super::{Message, UiMsg};

/// The bound key, as the `Debug` text of its physical code (empty: none).
static KEY: Mutex<String> = Mutex::new(String::new());
/// True while the settings screen waits for a key to bind.
static RECORDING: AtomicBool = AtomicBool::new(false);

/// Sets the key to listen for (empty for none).
pub fn bind(code: &str) {
    if let Ok(mut k) = KEY.lock() {
        *k = code.to_owned();
    }
}

/// Makes the next key press the new push-to-talk key.
pub fn start_recording() {
    RECORDING.store(true, Ordering::Relaxed);
}

/// Looks at a key event: binds it while recording, else opens or closes
/// the mic if it's the push-to-talk key. Gives back a message only when a
/// key was just bound (or Escape cancelled).
pub fn on_key(event: &keyboard::Event) -> Option<Message> {
    match event {
        keyboard::Event::KeyPressed { physical_key, key, repeat: false, .. } if RECORDING.swap(false, Ordering::Relaxed) => {
            let code = (*key != keyboard::Key::Named(keyboard::key::Named::Escape)).then(|| format!("{physical_key:?}"));
            Some(Message::Ui(UiMsg::PttBound(code)))
        }
        keyboard::Event::KeyPressed { physical_key, .. } if is_bound(physical_key) => {
            crate::voice::gate::set_held(true);
            None
        }
        keyboard::Event::KeyReleased { physical_key, .. } if is_bound(physical_key) => {
            crate::voice::gate::set_held(false);
            None
        }
        _ => None,
    }
}

fn is_bound(physical: &keyboard::key::Physical) -> bool {
    KEY.lock().is_ok_and(|k| !k.is_empty() && *k == format!("{physical:?}"))
}

/// A short name for a bound key: "Code(KeyV)" reads as "V",
/// "Code(ControlLeft)" as "Left Control".
pub fn label(code: &str) -> String {
    let inner = code.strip_prefix("Code(").and_then(|c| c.strip_suffix(')')).unwrap_or(code);
    let short = inner.strip_prefix("Key").or_else(|| inner.strip_prefix("Digit")).unwrap_or(inner);
    for side in ["Left", "Right"] {
        if let Some(base) = short.strip_suffix(side) {
            return format!("{side} {base}");
        }
    }
    short.to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn key_names_read_well() {
        assert_eq!(label("Code(KeyV)"), "V");
        assert_eq!(label("Code(Digit4)"), "4");
        assert_eq!(label("Code(ControlLeft)"), "Left Control");
        assert_eq!(label("Code(F13)"), "F13");
        assert_eq!(label("Code(Backquote)"), "Backquote");
    }
}
