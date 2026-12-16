//! Wraps a text input so the arrow keys move the caret the way it looks in
//! right-to-left text. iced moves the caret by reading order, so in an Arabic
//! line the Left key would jump right. When the line starts right-to-left we
//! swap Left and Right before the input sees them.

use iced::advanced::layout::{self, Layout};
use iced::advanced::renderer;
use iced::advanced::widget::{Operation, Tree, Widget};
use iced::advanced::{Clipboard, Shell, mouse, overlay};
use iced::keyboard::{self, key::Named};
use iced::{Element, Event, Length, Rectangle, Size, Vector};

pub struct RtlKeys<'a, Message, Theme, Renderer> {
    inner: Element<'a, Message, Theme, Renderer>,
    rtl: bool,
}

pub fn rtl_keys<'a, Message, Theme, Renderer>(
    inner: impl Into<Element<'a, Message, Theme, Renderer>>,
    rtl: bool,
) -> RtlKeys<'a, Message, Theme, Renderer> {
    RtlKeys { inner: inner.into(), rtl }
}

fn swap(key: &keyboard::Key) -> Option<keyboard::Key> {
    match key {
        keyboard::Key::Named(Named::ArrowLeft) => Some(keyboard::Key::Named(Named::ArrowRight)),
        keyboard::Key::Named(Named::ArrowRight) => Some(keyboard::Key::Named(Named::ArrowLeft)),
        _ => None,
    }
}

/// The event as the inner input should see it.
pub fn mirror(event: &Event) -> Option<Event> {
    let Event::Keyboard(keyboard::Event::KeyPressed { key, modified_key, physical_key, location, modifiers, text, repeat }) = event else {
        return None;
    };
    let new = swap(key)?;
    Some(Event::Keyboard(keyboard::Event::KeyPressed {
        key: new.clone(),
        modified_key: swap(modified_key).unwrap_or(new),
        physical_key: *physical_key,
        location: *location,
        modifiers: *modifiers,
        text: text.clone(),
        repeat: *repeat,
    }))
}

impl<Message, Theme, Renderer: renderer::Renderer> Widget<Message, Theme, Renderer> for RtlKeys<'_, Message, Theme, Renderer> {
    fn size(&self) -> Size<Length> {
        self.inner.as_widget().size()
    }

    fn size_hint(&self) -> Size<Length> {
        self.inner.as_widget().size_hint()
    }

    fn layout(&mut self, tree: &mut Tree, renderer: &Renderer, limits: &layout::Limits) -> layout::Node {
        self.inner.as_widget_mut().layout(tree, renderer, limits)
    }

    fn draw(
        &self,
        tree: &Tree,
        renderer: &mut Renderer,
        theme: &Theme,
        style: &renderer::Style,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
    ) {
        self.inner.as_widget().draw(tree, renderer, theme, style, layout, cursor, viewport);
    }

    fn tag(&self) -> iced::advanced::widget::tree::Tag {
        self.inner.as_widget().tag()
    }

    fn state(&self) -> iced::advanced::widget::tree::State {
        self.inner.as_widget().state()
    }

    fn children(&self) -> Vec<Tree> {
        self.inner.as_widget().children()
    }

    fn diff(&self, tree: &mut Tree) {
        self.inner.as_widget().diff(tree);
    }

    fn operate(&mut self, tree: &mut Tree, layout: Layout<'_>, renderer: &Renderer, operation: &mut dyn Operation) {
        self.inner.as_widget_mut().operate(tree, layout, renderer, operation);
    }

    fn update(
        &mut self,
        tree: &mut Tree,
        event: &Event,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        renderer: &Renderer,
        clipboard: &mut dyn Clipboard,
        shell: &mut Shell<'_, Message>,
        viewport: &Rectangle,
    ) {
        let mirrored = if self.rtl { mirror(event) } else { None };
        let event = mirrored.as_ref().unwrap_or(event);
        self.inner.as_widget_mut().update(tree, event, layout, cursor, renderer, clipboard, shell, viewport);
    }

    fn mouse_interaction(
        &self,
        tree: &Tree,
        layout: Layout<'_>,
        cursor: mouse::Cursor,
        viewport: &Rectangle,
        renderer: &Renderer,
    ) -> mouse::Interaction {
        self.inner.as_widget().mouse_interaction(tree, layout, cursor, viewport, renderer)
    }

    fn overlay<'b>(
        &'b mut self,
        tree: &'b mut Tree,
        layout: Layout<'b>,
        renderer: &Renderer,
        viewport: &Rectangle,
        translation: Vector,
    ) -> Option<overlay::Element<'b, Message, Theme, Renderer>> {
        self.inner.as_widget_mut().overlay(tree, layout, renderer, viewport, translation)
    }
}

impl<'a, Message: 'a, Theme: 'a, Renderer: renderer::Renderer + 'a> From<RtlKeys<'a, Message, Theme, Renderer>>
    for Element<'a, Message, Theme, Renderer>
{
    fn from(w: RtlKeys<'a, Message, Theme, Renderer>) -> Self {
        Element::new(w)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn swaps_only_arrows() {
        let press = |k: keyboard::Key| {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: k.clone(),
                modified_key: k,
                physical_key: keyboard::key::Physical::Unidentified(keyboard::key::NativeCode::Unidentified),
                location: keyboard::Location::Standard,
                modifiers: keyboard::Modifiers::SHIFT,
                text: None,
                repeat: false,
            })
        };
        let Some(Event::Keyboard(keyboard::Event::KeyPressed { key, modifiers, .. })) =
            mirror(&press(keyboard::Key::Named(Named::ArrowLeft)))
        else {
            panic!("left arrow not mirrored")
        };
        assert_eq!(key, keyboard::Key::Named(Named::ArrowRight));
        assert_eq!(modifiers, keyboard::Modifiers::SHIFT);
        assert!(mirror(&press(keyboard::Key::Named(Named::Home))).is_none());
    }
}
