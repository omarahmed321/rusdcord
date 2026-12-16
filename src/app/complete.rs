//! Suggestions while typing, as in Discord: a word starting with "@" offers
//! people (and @everyone/@here in a server), one starting with "#" offers
//! the server's channels, and ":" with two letters or more offers emoji,
//! the server's own first. Picking one (a click, or Tab for the first)
//! writes it in readable form, "@Sara", and the message goes out with the
//! real mention, `<@id>`, so the box never shows raw ids.

use iced::widget::{button, column, container, row, text};
use iced::{Alignment, Background, Border, Color, Element, Length, Task};

use super::*;

/// The most suggestions shown at once, as in Discord.
const SHOWN: usize = 8;

/// Discord's names for the emoji people use most. Its full list has
/// thousands; shipping them all would cost more than the handful of
/// names nearly every message uses.
pub const SHORTCODES: &[(&str, &str)] = &[
    ("grinning", "😀"),
    ("joy", "😂"),
    ("rofl", "🤣"),
    ("sweat_smile", "😅"),
    ("blush", "😊"),
    ("heart_eyes", "😍"),
    ("smiling_face_with_3_hearts", "🥰"),
    ("kissing_heart", "😘"),
    ("sunglasses", "😎"),
    ("thinking", "🤔"),
    ("saluting_face", "🫡"),
    ("sleeping", "😴"),
    ("sob", "😭"),
    ("rage", "😡"),
    ("exploding_head", "🤯"),
    ("partying_face", "🥳"),
    ("innocent", "😇"),
    ("upside_down", "🙃"),
    ("grimacing", "😬"),
    ("rolling_eyes", "🙄"),
    ("scream", "😱"),
    ("face_holding_back_tears", "🥹"),
    ("slight_smile", "🙂"),
    ("wink", "😉"),
    ("smirk", "😏"),
    ("pensive", "😔"),
    ("cry", "😢"),
    ("neutral_face", "😐"),
    ("skull", "💀"),
    ("clown", "🤡"),
    ("moyai", "🗿"),
    ("handshake", "🤝"),
    ("thumbsup", "👍"),
    ("thumbsdown", "👎"),
    ("clap", "👏"),
    ("pray", "🙏"),
    ("muscle", "💪"),
    ("eyes", "👀"),
    ("heart_hands", "🫶"),
    ("wave", "👋"),
    ("ok_hand", "👌"),
    ("point_up", "☝️"),
    ("raised_hands", "🙌"),
    ("heart", "❤️"),
    ("broken_heart", "💔"),
    ("fire", "🔥"),
    ("sparkles", "✨"),
    ("tada", "🎉"),
    ("100", "💯"),
    ("white_check_mark", "✅"),
    ("x", "❌"),
    ("zap", "⚡"),
    ("crescent_moon", "🌙"),
    ("coffee", "☕"),
    ("pizza", "🍕"),
    ("video_game", "🎮"),
    ("headphones", "🎧"),
    ("pushpin", "📌"),
    ("star", "⭐"),
    ("rocket", "🚀"),
    ("bug", "🐛"),
    ("crab", "🦀"),
    ("warning", "⚠️"),
    ("question", "❓"),
    ("exclamation", "❗"),
    ("smile", "😄"),
];

#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    /// What goes in the box, such as "@Sara".
    pub shown: String,
    /// What the message carries in its place, such as "<@4>".
    pub raw: String,
    /// The heading of the group it belongs to.
    group: &'static str,
    /// A server emoji's picture, shown beside its name.
    picture: Option<u64>,
    /// What the list shows when it differs from `shown`, such as
    /// "😀  :grinning:" for an emoji that goes in the box as itself.
    label: Option<String>,
}

/// The word being typed at the end of the box, if it asks for suggestions.
fn last_word(composer: &str) -> Option<(char, &str)> {
    if composer.ends_with(char::is_whitespace) {
        return None;
    }
    let word = composer.rsplit(char::is_whitespace).next()?;
    let mut chars = word.chars();
    let sigil = chars.next().filter(|c| matches!(c, '@' | '#' | ':'))?;
    let typed = chars.as_str();
    // Discord waits for two letters before offering emoji, so a lone
    // ":" or ":D" stays as typed.
    if sigil == ':' && (typed.chars().count() < 2 || typed.contains(':')) {
        return None;
    }
    Some((sigil, typed))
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
                    found.push((
                        r,
                        Suggestion { shown: format!("@{name}"), raw: format!("<@{id}>"), group: "MEMBERS", picture: None, label: None },
                    ));
                }
            }
            // The server's roles, as Discord lists them under the people.
            if let Some(g) = guild.and_then(|g| store.guilds.iter().find(|x| x.id == g)) {
                for (id, name) in &g.role_names {
                    // The @everyone role has the server's own id.
                    if *id != g.id
                        && let Some(r) = rank(name)
                    {
                        found.push((
                            r + 1,
                            Suggestion {
                                shown: format!("@{name}"),
                                raw: format!("<@&{id}>"),
                                group: "MEMBERS",
                                picture: None,
                                label: None,
                            },
                        ));
                    }
                }
            }
            if guild.is_some() {
                for word in ["everyone", "here"] {
                    if word.starts_with(&typed) {
                        found.push((
                            2,
                            Suggestion { shown: format!("@{word}"), raw: format!("@{word}"), group: "MEMBERS", picture: None, label: None },
                        ));
                    }
                }
            }
        }
        ':' => {
            // This server's own emoji first, then the other servers' (Discord
            // lets everyone use them with Nitro; without it they still show
            // as their name), then the common unicode ones.
            let servers = store.guilds.iter().filter(|g| Some(g.id) == guild).chain(store.guilds.iter().filter(|g| Some(g.id) != guild));
            for (i, g) in servers.enumerate() {
                let here = if i == 0 && guild.is_some() { 0 } else { 2 };
                for e in &g.emojis {
                    if let Some(r) = rank(&e.name) {
                        found.push((
                            here + r,
                            Suggestion { shown: format!(":{}:", e.name), raw: e.raw(), group: "EMOJI", picture: Some(e.id), label: None },
                        ));
                    }
                }
            }
            for (name, emoji) in SHORTCODES {
                if let Some(r) = rank(name) {
                    found.push((
                        r,
                        Suggestion {
                            shown: (*emoji).to_owned(),
                            raw: (*emoji).to_owned(),
                            group: "EMOJI",
                            picture: None,
                            label: Some(format!("{emoji}  :{name}:")),
                        },
                    ));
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
                    found.push((
                        r,
                        Suggestion {
                            shown: format!("#{}", c.name),
                            raw: format!("<#{}>", c.id),
                            group: "TEXT CHANNELS",
                            picture: None,
                            label: None,
                        },
                    ));
                }
            }
        }
    }
    found.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.listed().to_lowercase().cmp(&b.1.listed().to_lowercase())));
    found.dedup_by(|a, b| a.1.shown == b.1.shown);
    found.into_iter().take(SHOWN).map(|(_, s)| s).collect()
}

impl Suggestion {
    fn listed(&self) -> &str {
        self.label.as_deref().unwrap_or(&self.shown)
    }
}

/// The custom emoji pictures the open list shows, to load with the others.
pub fn pictures(store: &Store, channel: u64, composer: &str) -> Vec<String> {
    suggestions(store, channel, composer).iter().filter_map(|s| s.picture).map(model::emoji_url).collect()
}

/// Turns ":name:" typed out in full into the emoji, as Discord does on
/// send, for the names it knows. Code is left alone, since there ":x:"
/// means what it says.
pub fn with_shortcodes(content: &str) -> String {
    if content.contains('`') || !content.contains(':') {
        return content.to_owned();
    }
    let mut out = content.to_owned();
    for (name, emoji) in SHORTCODES {
        let code = format!(":{name}:");
        if out.contains(&code) {
            out = out.replace(&code, emoji);
        }
    }
    out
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
            let mut label = row![].spacing(8).align_y(Alignment::Center);
            let name = match (s.picture, &s.label) {
                (Some(id), _) => {
                    label = label.push(self.emoji_image(&s.shown, Some(id), 22.0));
                    s.shown.clone()
                }
                // A unicode emoji: itself at picture size, then its name.
                (None, Some(l)) => {
                    label = label.push(text(s.shown.clone()).size(20).shaping(text::Shaping::Advanced));
                    l.trim_start_matches(s.shown.as_str()).trim_start().to_owned()
                }
                (None, None) => s.shown.clone(),
            };
            label = label.push(text(name).size(15).color(Color::WHITE).shaping(text::Shaping::Advanced));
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
            Suggestion { shown: "@Sara".into(), raw: "<@4>".into(), group: "MEMBERS", picture: None, label: None },
            Suggestion { shown: "@Sara Ahmed".into(), raw: "<@5>".into(), group: "MEMBERS", picture: None, label: None },
            Suggestion { shown: "#general".into(), raw: "<#10>".into(), group: "TEXT CHANNELS", picture: None, label: None },
        ];
        assert_eq!(with_mentions("@Sara Ahmed and @Sara, see #general", &picked), "<@5> and <@4>, see <#10>");
        assert_eq!(last_word("hi @sa"), Some(('@', "sa")));
        assert_eq!(last_word("hi @sa "), None);
        assert_eq!(last_word("mail me@x"), None);
        // Emoji wait for two letters, and a closed ":name:" is done.
        assert_eq!(last_word("hi :f"), None);
        assert_eq!(last_word("hi :fi"), Some((':', "fi")));
        assert_eq!(last_word("hi :fire:"), None);
    }

    #[test]
    fn shortcodes_become_emoji() {
        assert_eq!(with_shortcodes("nice :fire: :tada:"), "nice 🔥 🎉");
        assert_eq!(with_shortcodes("time 10:30 :nope:"), "time 10:30 :nope:");
        assert_eq!(with_shortcodes("`:fire:`"), "`:fire:`");
    }
}
