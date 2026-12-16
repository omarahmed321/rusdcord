//! Suggestions while typing, as in Discord: a word starting with "@" offers
//! people (and @everyone/@here in a server), one starting with "#" offers
//! the server's channels. Picking one (a click, or Tab for the first)
//! writes it in readable form, "@Sara", and the message goes out with the
//! real mention, `<@id>`, so the box never shows raw ids.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Task};

use super::*;

/// The most suggestions shown at once, as in Discord.
const SHOWN: usize = 8;

#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    /// What goes in the box, such as "@Sara".
    pub shown: String,
    /// What the message carries in its place, such as "<@4>".
    pub raw: String,
    /// The heading of the group it belongs to.
    group: &'static str,
}

/// The word being typed at the end of the box, if it asks for suggestions.
fn last_word(composer: &str) -> Option<(char, &str)> {
    if composer.ends_with(char::is_whitespace) {
        return None;
    }
    let word = composer.rsplit(char::is_whitespace).next()?;
    let mut chars = word.chars();
    let sigil = chars.next().filter(|c| matches!(c, '@' | '#'))?;
    Some((sigil, chars.as_str()))
}

/// The suggestions for what's typed in `channel`, best first: names that
/// start with the typed letters before names that only contain them.
pub fn suggestions(store: &Store, channel: u64, composer: &str) -> Vec<Suggestion> {
    let Some((sigil, typed)) = last_word(composer) else {
        return Vec::new();
    };
    let typed = typed.to_lowercase();
    let guild = store.channels.get(&channel).and_then(|c| c.guild);
    let rank = |name: &str| {
        let n = name.to_lowercase();
        if n.starts_with(&typed) {
            Some(0)
        } else if n.contains(&typed) {
            Some(1)
        } else {
            None
        }
    };
    let mut found: Vec<(u8, Suggestion)> = Vec::new();
    match sigil {
        '@' => {
            for (id, name) in &store.users {
                if *id == store.me {
                    continue;
                }
                if let Some(r) = rank(name) {
                    found.push((r, Suggestion { shown: format!("@{name}"), raw: format!("<@{id}>"), group: "MEMBERS" }));
                }
            }
            if guild.is_some() {
                for word in ["everyone", "here"] {
                    if word.starts_with(&typed) {
                        found.push((2, Suggestion { shown: format!("@{word}"), raw: format!("@{word}"), group: "MEMBERS" }));
                    }
                }
            }
        }
        _ => {
            let Some(g) = guild.and_then(|g| store.guilds.iter().find(|x| x.id == g)) else {
                return Vec::new();
            };
            for c in g.channels.iter().filter_map(|id| store.channels.get(id)) {
                if c.visible
                    && (c.is_text() || c.kind == 15)
                    && let Some(r) = rank(&c.name)
                {
                    found.push((r, Suggestion { shown: format!("#{}", c.name), raw: format!("<#{}>", c.id), group: "TEXT CHANNELS" }));
                }
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.shown.to_lowercase().cmp(&b.1.shown.to_lowercase())));
    found.dedup_by(|a, b| a.1.shown == b.1.shown);
    found.into_iter().take(SHOWN).map(|(_, s)| s).collect()
}

/// The message as sent: every suggestion picked while writing it turned
/// back into its real mention.
pub fn with_mentions(content: &str, picked: &[Suggestion]) -> String {
    // Longest first, so "@Sara Ahmed" isn't taken as "@Sara" plus " Ahmed".
    let mut picked: Vec<&Suggestion> = picked.iter().collect();
    picked.sort_by_key(|s| std::cmp::Reverse(s.shown.len()));
    let mut out = content.to_owned();
    for s in picked {
        out = out.replace(&s.shown, &s.raw);
    }
    out
}

impl App {
    /// Puts a suggestion in place of the word being typed.
    pub(super) fn complete(&mut self, pick: Suggestion) -> Task<Message> {
        if let Some((_, typed)) = last_word(&self.composer) {
            let cut = self.composer.len() - typed.len() - 1;
            self.composer.truncate(cut);
            self.composer.push_str(&pick.shown);
            self.composer.push(' ');
            self.picked.push(pick);
        }
        Task::batch([operation::focus(self.input.clone()), operation::move_cursor_to_end(self.input.clone())])
    }

    /// The list over the message box while a suggestion word is typed.
    pub(super) fn suggestion_list<'a>(&self, store: &'a Store, channel: u64) -> Option<Element<'a, Message>> {
        let found = suggestions(store, channel, &self.composer);
        let first = found.first()?;
        let mut col = column![text(first.group).size(12).font(BOLD).color(MUTED)].spacing(2);
        for (i, s) in found.into_iter().enumerate() {
            let label =
                row![text(s.shown.clone()).size(15).color(Color::WHITE).shaping(text::Shaping::Advanced)].align_y(Alignment::Center);
            col = col.push(
                button(label)
                    .width(Length::Fill)
                    .padding([6, 8])
                    .style(move |_, st| button::Style {
                        // The first one is what Tab takes.
                        background: (i == 0 || hot(st)).then_some(Background::Color(BG_INPUT)),
                        border: Border { radius: 4.0.into(), ..Border::default() },
                        ..Default::default()
                    })
                    .on_press(Message::Complete(Some(s))),
            );
        }
        Some(container(col).padding(8).width(Length::Fill).style(|_| rounded(BG_SIDE, 8.0)).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mentions_go_out_as_ids() {
        let picked = vec![
            Suggestion { shown: "@Sara".into(), raw: "<@4>".into(), group: "MEMBERS" },
            Suggestion { shown: "@Sara Ahmed".into(), raw: "<@5>".into(), group: "MEMBERS" },
            Suggestion { shown: "#general".into(), raw: "<#10>".into(), group: "TEXT CHANNELS" },
        ];
        assert_eq!(with_mentions("@Sara Ahmed and @Sara, see #general", &picked), "<@5> and <@4>, see <#10>");
        assert_eq!(last_word("hi @sa"), Some(('@', "sa")));
        assert_eq!(last_word("hi @sa "), None);
        assert_eq!(last_word("mail me@x"), None);
    }
}
