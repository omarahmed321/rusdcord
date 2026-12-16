//! Jumping to a message from search results, pins or the inbox, like
//! Discord's "Jump": open its channel, load older pages until it's there,
//! scroll it into view and light it up for a moment.
//!
//! The chat keeps at most `MAX_MESSAGES` per channel, so the search for an
//! old message stops after a few pages rather than dropping newer ones.

use std::time::{Duration, Instant};

use iced::advanced::widget::{Id, Operation, operate, operation::Outcome};
use iced::widget::operation;
use iced::{Rectangle, Task, Vector};

use super::*;

/// The container id the target message gets, so the scroll can find it.
pub(super) const TARGET: &str = "jump-target";
/// Older pages to load while looking: 3 × 50 plus the first page stays
/// within the 200 messages a channel keeps.
const MAX_PAGES: u8 = 3;
/// How long the jumped-to message stays lit.
pub(super) const FLASH: Duration = Duration::from_millis(1800);

pub(super) struct Jump {
    channel: u64,
    message: u64,
    pages: u8,
}

impl App {
    pub(super) fn jump_to(&mut self, channel: u64, message: u64) -> Task<Message> {
        self.guild = self.store.as_ref().and_then(|s| s.channels.get(&channel)).and_then(|c| c.guild);
        self.jump = Some(Jump { channel, message, pages: 0 });
        let open = if self.channel == Some(channel) { Task::none() } else { self.update(Message::SelectChannel(channel)) };
        // After the channel's own "snap to the newest message", not racing it.
        open.chain(self.try_jump())
    }

    /// Scrolls to the target if it's loaded, loads an older page if it
    /// might be further back, or gives up with a note.
    pub(super) fn try_jump(&mut self) -> Task<Message> {
        let Some(j) = &mut self.jump else { return Task::none() };
        let (channel, message) = (j.channel, j.message);
        if self.channel != Some(channel) {
            self.jump = None;
            return Task::none();
        }
        let loaded = self.store.as_ref().and_then(|s| s.messages.get(&channel)).is_some_and(|l| l.iter().any(|m| m.id == message));
        if loaded {
            self.jump = None;
            self.flash = Some((message, Instant::now()));
            let list = self.scroll.clone();
            let find = FindTarget { list: list.clone(), content_top: None, found: None };
            return operate(find)
                .then(move |y| operation::scroll_to(list.clone(), iced::widget::scrollable::AbsoluteOffset { x: None, y: Some(y) }));
        }
        if self.loading.contains(&channel) {
            // The page on its way may hold it; Loaded calls back here.
            return Task::none();
        }
        if self.no_more.contains(&channel) || j.pages >= MAX_PAGES {
            self.jump = None;
            self.home.error = Some("That message is too far back to open here.".into());
            return Task::none();
        }
        j.pages += 1;
        self.update(Message::LoadOlder)
    }

    /// Whether a jump is waiting on this channel's messages.
    pub(super) fn jumping_in(&self, channel: u64) -> bool {
        self.jump.as_ref().is_some_and(|j| j.channel == channel)
    }

    /// How lit a message is: 1 just after the jump, fading to 0.
    pub(super) fn flash_of(&self, message: u64) -> f32 {
        match self.flash {
            Some((m, at)) if m == message => 1.0 - (at.elapsed().as_secs_f32() / FLASH.as_secs_f32()).min(1.0),
            _ => 0.0,
        }
    }
}

/// Finds how far down the message list the target sits, so it can be
/// scrolled to with a little room above it.
struct FindTarget {
    /// The message list's scrollable.
    list: Id,
    content_top: Option<f32>,
    found: Option<f32>,
}

impl Operation<f32> for FindTarget {
    fn traverse(&mut self, operate: &mut dyn FnMut(&mut dyn Operation<f32>)) {
        operate(self);
    }

    fn scrollable(
        &mut self,
        id: Option<&Id>,
        _: Rectangle,
        content: Rectangle,
        _: Vector,
        _: &mut dyn iced::advanced::widget::operation::Scrollable,
    ) {
        if id == Some(&self.list) {
            self.content_top = Some(content.y);
        }
    }

    fn container(&mut self, id: Option<&Id>, bounds: Rectangle) {
        if id == Some(&Id::new(TARGET)) {
            self.found = Some(bounds.y);
        }
    }

    fn finish(&self) -> Outcome<f32> {
        match (self.content_top, self.found) {
            (Some(top), Some(y)) => Outcome::Some((y - top - 80.0).max(0.0)),
            _ => Outcome::None,
        }
    }
}
