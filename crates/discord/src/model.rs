//! Discord data: the wire shapes (deserialized straight from bytes, skipping
//! every field we don't use) and the compact in-memory store the UI reads.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use serde::{Deserialize, Deserializer};

// ---------- wire helpers ----------

/// Snowflakes arrive as strings (sometimes numbers); keep them as u64.
pub fn snowflake<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum S<'a> {
        Str(&'a str),
        String(String),
        Num(u64),
    }
    Ok(match S::deserialize(d)? {
        S::Str(s) => s.parse().unwrap_or(0),
        S::String(s) => s.parse().unwrap_or(0),
        S::Num(n) => n,
    })
}

pub fn opt_snowflake<'de, D: Deserializer<'de>>(d: D) -> Result<Option<u64>, D::Error> {
    #[derive(Deserialize)]
    struct W(#[serde(deserialize_with = "snowflake")] u64);
    Ok(Option::<W>::deserialize(d)?.map(|w| w.0).filter(|&v| v != 0))
}

pub fn snowflakes<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<u64>, D::Error> {
    #[derive(Deserialize)]
    struct W(#[serde(deserialize_with = "snowflake")] u64);
    Ok(Option::<Vec<W>>::deserialize(d)?.unwrap_or_default().into_iter().map(|w| w.0).collect())
}

pub fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

#[derive(Deserialize, Default, Clone)]
pub struct UserRaw {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub global_name: Option<String>,
    #[serde(default)]
    pub avatar: Option<String>,
    /// Only in READY, for ourselves.
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub avatar_decoration_data: Option<DecorationRaw>,
    #[serde(default)]
    pub collectibles: Option<CollectiblesRaw>,
    #[serde(default)]
    pub primary_guild: Option<PrimaryGuildRaw>,
}

#[derive(Deserialize, Default, Clone)]
pub struct DecorationRaw {
    #[serde(default)]
    pub asset: String,
}

#[derive(Deserialize, Default, Clone)]
pub struct CollectiblesRaw {
    #[serde(default)]
    pub nameplate: Option<NameplateRaw>,
}

#[derive(Deserialize, Default, Clone)]
pub struct NameplateRaw {
    #[serde(default)]
    pub asset: String,
    #[serde(default)]
    pub palette: String,
}

#[derive(Deserialize, Default, Clone)]
pub struct PrimaryGuildRaw {
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub identity_guild_id: Option<u64>,
    #[serde(default)]
    pub identity_enabled: Option<bool>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default)]
    pub badge: Option<String>,
}

fn cdn() -> String {
    std::env::var("RUSDCORD_CDN").unwrap_or_else(|_| "https://cdn.discordapp.com".into())
}

/// A 64-pixel WebP of someone's profile picture, or Discord's default picture
/// for that account when they have none.
pub fn avatar_url(id: u64, hash: Option<&str>) -> Option<Arc<str>> {
    let cdn = cdn();
    Some(match hash.filter(|h| !h.is_empty()) {
        Some(hash) => format!("{cdn}/avatars/{id}/{hash}.webp?size=64").into(),
        None => format!("{cdn}/embed/avatars/{}.png", (id >> 22) % 6).into(),
    })
}

/// The animated version of a profile picture or decoration URL, when the
/// picture is animated ("a_" hash). The plain URL gives its first frame.
pub fn animated_url(url: &str) -> Option<String> {
    if url.contains("/avatars/") && url.contains("/a_") {
        return Some(format!("{url}&animated=true"));
    }
    if url.contains("/avatar-decoration-presets/a_") {
        return url.strip_suffix("passthrough=false").map(|u| format!("{u}passthrough=true"));
    }
    None
}

/// What someone wears: an avatar decoration, a nameplate and a server tag.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Look {
    pub decoration: Option<Arc<str>>,
    pub nameplate: Option<Arc<str>>,
    /// Nameplate background colour, from its palette name.
    pub plate_color: Option<u32>,
    pub tag: Option<Arc<str>>,
    pub badge: Option<Arc<str>>,
}

impl Look {
    pub fn is_empty(&self) -> bool {
        self.decoration.is_none() && self.nameplate.is_none() && self.tag.is_none()
    }
}

/// Dark shades of Discord's nameplate palettes, used behind the picture.
fn palette_color(name: &str) -> Option<u32> {
    Some(match name {
        "crimson" => 0x5c1a24,
        "berry" => 0x4f1d47,
        "sky" => 0x1d3f5c,
        "teal" => 0x16484a,
        "forest" => 0x1f4226,
        "bubble_gum" => 0x5a2a4c,
        "violet" => 0x35245e,
        "cobalt" => 0x1e2f66,
        "clover" => 0x29502c,
        "lemon" => 0x55501a,
        "white" => 0x4a4d55,
        _ => return None,
    })
}

impl UserRaw {
    pub fn avatar_url(&self) -> Option<Arc<str>> {
        avatar_url(self.id, self.avatar.as_deref())
    }

    pub fn look(&self) -> Look {
        let cdn = cdn();
        let decoration = self
            .avatar_decoration_data
            .as_ref()
            .filter(|d| !d.asset.is_empty())
            .map(|d| format!("{cdn}/avatar-decoration-presets/{}.png?size=96&passthrough=false", d.asset).into());
        let plate = self.collectibles.as_ref().and_then(|c| c.nameplate.as_ref()).filter(|n| !n.asset.is_empty());
        let nameplate = plate.map(|n| format!("{cdn}/assets/collectibles/{}static.png", n.asset).into());
        let plate_color = plate.and_then(|n| palette_color(&n.palette));
        let pg = self.primary_guild.as_ref().filter(|g| g.identity_enabled != Some(false));
        let tag = pg.and_then(|g| g.tag.clone()).filter(|t| !t.is_empty()).map(Arc::from);
        let badge = pg.filter(|_| tag.is_some()).and_then(|g| {
            let guild = g.identity_guild_id?;
            let hash = g.badge.as_deref().filter(|b| !b.is_empty())?;
            Some(format!("{cdn}/guild-tag-badges/{guild}/{hash}.png?size=32").into())
        });
        Look { decoration, nameplate, plate_color, tag, badge }
    }

    pub fn display(&self) -> &str {
        self.global_name.as_deref().filter(|s| !s.is_empty()).unwrap_or(&self.username)
    }
}

#[derive(Deserialize, Default)]
pub struct OverwriteRaw {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(rename = "type", default, deserialize_with = "overwrite_kind")]
    pub kind: u8,
    #[serde(default, deserialize_with = "perm")]
    pub allow: u64,
    #[serde(default, deserialize_with = "perm")]
    pub deny: u64,
}

fn overwrite_kind<'de, D: Deserializer<'de>>(d: D) -> Result<u8, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum K {
        N(u8),
        S(String),
    }
    Ok(match K::deserialize(d)? {
        K::N(n) => n,
        K::S(s) => u8::from(s == "member" || s == "1"),
    })
}

fn perm<'de, D: Deserializer<'de>>(d: D) -> Result<u64, D::Error> {
    snowflake(d)
}

#[derive(Deserialize, Default)]
pub struct ChannelRaw {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default, deserialize_with = "null_default")]
    pub name: String,
    #[serde(default, deserialize_with = "null_default")]
    pub position: i32,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub parent_id: Option<u64>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub guild_id: Option<u64>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub last_message_id: Option<u64>,
    #[serde(default, deserialize_with = "null_default")]
    pub permission_overwrites: Vec<OverwriteRaw>,
    #[serde(default, deserialize_with = "null_default")]
    pub recipients: Vec<UserRaw>,
    #[serde(default, deserialize_with = "snowflakes")]
    pub recipient_ids: Vec<u64>,
    #[serde(default)]
    pub topic: Option<String>,
    /// Slowmode: seconds each person waits between messages.
    #[serde(default, deserialize_with = "null_default")]
    pub rate_limit_per_user: u32,
    /// For threads: how many messages it has.
    #[serde(default)]
    pub message_count: Option<u32>,
    /// For threads: who started it.
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub owner_id: Option<u64>,
}

#[derive(Deserialize, Default)]
pub struct RoleRaw {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default)]
    pub name: String,
    #[serde(default, deserialize_with = "perm")]
    pub permissions: u64,
    #[serde(default, deserialize_with = "null_default")]
    pub color: u32,
    #[serde(default)]
    pub colors: Option<RoleColorsRaw>,
    #[serde(default, deserialize_with = "null_default")]
    pub position: i32,
}

#[derive(Deserialize, Default)]
pub struct RoleColorsRaw {
    #[serde(default, deserialize_with = "null_default")]
    pub primary_color: u32,
}

impl RoleRaw {
    pub fn shown_color(&self) -> u32 {
        self.colors.as_ref().map(|c| c.primary_color).filter(|c| *c != 0).unwrap_or(self.color)
    }
}

#[derive(Deserialize, Default)]
pub struct GuildProps {
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub owner_id: Option<u64>,
}

#[derive(Deserialize, Default)]
pub struct GuildRaw {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub owner_id: Option<u64>,
    #[serde(default)]
    pub icon: Option<String>,
    #[serde(default)]
    pub properties: Option<GuildProps>,
    #[serde(default, deserialize_with = "null_default")]
    pub channels: Vec<ChannelRaw>,
    #[serde(default, deserialize_with = "null_default")]
    pub roles: Vec<RoleRaw>,
    #[serde(default)]
    pub unavailable: bool,
    /// Present in GUILD_CREATE: our own member entry among others.
    #[serde(default, deserialize_with = "null_default")]
    pub members: Vec<MemberRaw>,
    /// Who is in which voice channel right now.
    #[serde(default, deserialize_with = "null_default")]
    pub voice_states: Vec<VoiceStateRaw>,
    /// Active threads we can see, sent beside the channels.
    #[serde(default, deserialize_with = "null_default")]
    pub threads: Vec<ChannelRaw>,
    /// The server's own emoji, offered when typing ":name".
    #[serde(default, deserialize_with = "null_default")]
    pub emojis: Vec<EmojiRaw>,
}

/// Someone joining, leaving or changing state in a voice channel or DM call.
#[derive(Deserialize, Default, Clone)]
pub struct VoiceStateRaw {
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub guild_id: Option<u64>,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub channel_id: Option<u64>,
    #[serde(deserialize_with = "snowflake")]
    pub user_id: u64,
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub self_mute: bool,
    #[serde(default)]
    pub self_deaf: bool,
    #[serde(default)]
    pub mute: bool,
    #[serde(default)]
    pub deaf: bool,
    #[serde(default)]
    pub self_stream: Option<bool>,
    #[serde(default)]
    pub member: Option<MemberRaw>,
}

/// One person's place in voice, as the channel list shows it.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct VoiceState {
    pub channel: u64,
    pub muted: bool,
    pub deafened: bool,
    pub streaming: bool,
}

#[derive(Deserialize, Default, Clone)]
pub struct MemberRaw {
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub user_id: Option<u64>,
    #[serde(default)]
    pub user: Option<UserRaw>,
    #[serde(default, deserialize_with = "snowflakes")]
    pub roles: Vec<u64>,
    #[serde(default)]
    pub nick: Option<String>,
}

impl MemberRaw {
    pub fn display_name(&self) -> Option<String> {
        self.nick.clone().filter(|n| !n.is_empty()).or_else(|| self.user.as_ref().map(|u| u.display().to_owned()))
    }
}

#[derive(Deserialize, Default)]
pub struct ReadStateEntry {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub last_message_id: Option<u64>,
    #[serde(default, deserialize_with = "null_default")]
    pub mention_count: u32,
    #[serde(default, deserialize_with = "null_default")]
    pub read_state_type: u8,
}

/// Read states come as a bare list or as `{entries: [...]}` (versioned).
#[derive(Deserialize)]
#[serde(untagged)]
pub enum Entries<T> {
    List(Vec<T>),
    Versioned { entries: Vec<T> },
}

impl<T> Default for Entries<T> {
    fn default() -> Self {
        Entries::List(Vec::new())
    }
}

impl<T> Entries<T> {
    pub fn into_vec(self) -> Vec<T> {
        match self {
            Entries::List(v) | Entries::Versioned { entries: v } => v,
        }
    }
}

#[derive(Deserialize, Default, Clone)]
pub struct ChannelOverride {
    #[serde(deserialize_with = "snowflake")]
    pub channel_id: u64,
    #[serde(default)]
    pub muted: bool,
}

#[derive(Deserialize, Default, Clone)]
pub struct GuildSettingsRaw {
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub guild_id: Option<u64>,
    #[serde(default)]
    pub muted: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub channel_overrides: Vec<ChannelOverride>,
    /// 0 all messages, 1 only @mentions, 2 nothing; 3 or missing means the
    /// server's own default.
    #[serde(default)]
    pub message_notifications: Option<u8>,
}

/// When a server's messages notify, as Discord's Notification Settings say.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NotifyLevel {
    All,
    /// What we assume when nothing is set: big servers default to it.
    #[default]
    Mentions,
    Nothing,
}

impl NotifyLevel {
    /// Discord's number for it, in settings and in the request that sets it.
    pub fn code(self) -> u8 {
        match self {
            NotifyLevel::All => 0,
            NotifyLevel::Mentions => 1,
            NotifyLevel::Nothing => 2,
        }
    }

    fn from_code(c: u8) -> Option<Self> {
        match c {
            0 => Some(NotifyLevel::All),
            1 => Some(NotifyLevel::Mentions),
            2 => Some(NotifyLevel::Nothing),
            _ => None,
        }
    }
}

#[derive(Deserialize)]
pub struct ReadyRaw {
    pub session_id: String,
    #[serde(default)]
    pub resume_gateway_url: Option<String>,
    pub user: UserRaw,
    #[serde(default, deserialize_with = "null_default")]
    pub users: Vec<UserRaw>,
    #[serde(default, deserialize_with = "null_default")]
    pub guilds: Vec<GuildRaw>,
    #[serde(default, deserialize_with = "null_default")]
    pub private_channels: Vec<ChannelRaw>,
    #[serde(default, deserialize_with = "null_default")]
    pub read_state: Entries<ReadStateEntry>,
    #[serde(default, deserialize_with = "null_default")]
    pub user_guild_settings: Entries<GuildSettingsRaw>,
    #[serde(default, deserialize_with = "null_default")]
    pub merged_members: Vec<Vec<MemberRaw>>,
    #[serde(default)]
    pub user_settings: Option<UserSettingsRaw>,
    #[serde(default, deserialize_with = "null_default")]
    pub relationships: Vec<RelationshipRaw>,
}

/// A friend, a block or a pending request, as READY and RELATIONSHIP_ADD send it.
#[derive(Deserialize, Default)]
pub struct RelationshipRaw {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(rename = "type", default)]
    pub kind: u8,
    /// Sent instead of `user` when READY dedupes user objects.
    #[serde(default)]
    pub user: Option<UserRaw>,
}

/// How things stand between us and someone: Discord's relationship types.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Relation {
    Friend,
    Blocked,
    /// They asked to be friends.
    Incoming,
    /// We asked them.
    Outgoing,
}

impl Relation {
    pub fn from_kind(kind: u8) -> Option<Self> {
        Some(match kind {
            1 => Relation::Friend,
            2 => Relation::Blocked,
            3 => Relation::Incoming,
            4 => Relation::Outgoing,
            _ => return None,
        })
    }
}

/// Someone's online status and what they're up to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Presence {
    /// "online", "idle", "dnd" or "offline". Static so a few thousand
    /// presences cost no string allocations.
    pub status: &'static str,
    /// One line for under their name: their custom status, or the game,
    /// music or stream they're on.
    pub activity: Option<Arc<str>>,
}

#[derive(Deserialize, Default)]
pub struct PresenceRaw {
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub user_id: Option<u64>,
    #[serde(default)]
    pub user: Option<IdOnlyUser>,
    #[serde(default)]
    pub status: String,
    #[serde(default, deserialize_with = "null_default")]
    pub activities: Vec<ActivityRaw>,
}

/// GUILD_MEMBER_LIST_UPDATE: edits to the rows of a channel's member list.
/// Discord only sends the rows a client asked for with op 37, and keeps
/// them current with SYNC (a whole range), INSERT, UPDATE and DELETE.
#[derive(Deserialize, Default)]
pub struct MemberListRaw {
    #[serde(deserialize_with = "snowflake")]
    pub guild_id: u64,
    #[serde(default, deserialize_with = "null_default")]
    pub ops: Vec<ListOpRaw>,
}

#[derive(Deserialize, Default)]
pub struct ListOpRaw {
    #[serde(default)]
    pub op: String,
    #[serde(default)]
    pub range: Option<[usize; 2]>,
    #[serde(default)]
    pub index: Option<usize>,
    #[serde(default, deserialize_with = "null_default")]
    pub items: Vec<ListItemRaw>,
    #[serde(default)]
    pub item: Option<ListItemRaw>,
}

/// A row: either a heading (a hoisted role, "online" or "offline") or a member.
#[derive(Deserialize, Default)]
pub struct ListItemRaw {
    #[serde(default)]
    pub group: Option<ListGroupRaw>,
    #[serde(default)]
    pub member: Option<ListMemberRaw>,
}

#[derive(Deserialize, Default)]
pub struct ListGroupRaw {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub count: u32,
}

#[derive(Deserialize, Default)]
pub struct ListMemberRaw {
    #[serde(default)]
    pub user: Option<UserRaw>,
    #[serde(default, deserialize_with = "snowflakes")]
    pub roles: Vec<u64>,
    #[serde(default)]
    pub presence: Option<PresenceRaw>,
}

/// One row of a member list, ready to draw.
#[derive(Debug, Clone, PartialEq)]
pub enum ListRow {
    /// A group's heading: its title as shown ("Online", a role name) and size.
    Heading {
        title: Arc<str>,
        count: u32,
        offline: bool,
    },
    Member {
        user: u64,
        offline: bool,
    },
}

#[derive(Deserialize, Default)]
pub struct IdOnlyUser {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
}

#[derive(Deserialize, Default)]
pub struct ActivityRaw {
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub state: Option<String>,
    #[serde(default)]
    pub details: Option<String>,
}

impl PresenceRaw {
    pub fn user(&self) -> Option<u64> {
        self.user_id.or(self.user.as_ref().map(|u| u.id))
    }

    pub fn into_presence(self) -> Presence {
        let status = match self.status.as_str() {
            "online" => "online",
            "idle" => "idle",
            "dnd" => "dnd",
            _ => "offline",
        };
        // A custom status wins, as in Discord's lists; otherwise the first
        // activity, worded the way Discord words it.
        let custom = self.activities.iter().find(|a| a.kind == 4).and_then(|a| a.state.clone()).filter(|s| !s.is_empty());
        let activity = custom.or_else(|| {
            let a = self.activities.iter().find(|a| a.kind != 4)?;
            Some(match a.kind {
                1 => format!("Streaming {}", a.details.as_deref().unwrap_or(&a.name)),
                2 => format!("Listening to {}", a.name),
                3 => format!("Watching {}", a.name),
                5 => format!("Competing in {}", a.name),
                _ => format!("Playing {}", a.name),
            })
        });
        Presence { status, activity: activity.map(Arc::from) }
    }
}

#[derive(Deserialize, Default)]
pub struct UserSettingsRaw {
    #[serde(default)]
    pub status: Option<String>,
    #[serde(default)]
    pub custom_status: Option<CustomStatusRaw>,
    /// How the server list is ordered and grouped.
    #[serde(default)]
    pub guild_folders: Vec<GuildFolderRaw>,
}

/// One entry of the server list as the user arranged it. A real folder has
/// an id; a server on its own comes as an entry with no id and one server.
#[derive(Deserialize, Default)]
pub struct GuildFolderRaw {
    /// A number in some payloads and a string in others.
    #[serde(default)]
    pub id: Option<serde_json::Value>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub color: Option<u32>,
    #[serde(default, deserialize_with = "snowflakes")]
    pub guild_ids: Vec<u64>,
}

/// A server folder, or (with id 0) a lone server in its place in the list.
#[derive(Clone, Debug, PartialEq)]
pub struct Folder {
    pub id: u64,
    pub name: Option<String>,
    pub color: Option<u32>,
    pub guilds: Vec<u64>,
}

impl From<GuildFolderRaw> for Folder {
    fn from(f: GuildFolderRaw) -> Self {
        let id = match f.id {
            Some(serde_json::Value::Number(n)) => n.as_u64().unwrap_or(0),
            Some(serde_json::Value::String(s)) => s.parse().unwrap_or(0),
            _ => 0,
        };
        Folder { id, name: f.name.filter(|n| !n.is_empty()), color: f.color, guilds: f.guild_ids }
    }
}

/// What the server rail shows, top to bottom.
pub enum RailEntry<'a> {
    Guild(&'a Guild),
    /// A folder and the servers in it that we're still in.
    Folder(&'a Folder, Vec<&'a Guild>),
}

/// The line people set under their name ("In a meeting"), with an optional
/// emoji in front.
#[derive(Deserialize, Default)]
pub struct CustomStatusRaw {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub emoji_name: Option<String>,
}

impl CustomStatusRaw {
    /// The status as one line: the emoji (if it's a plain one), then the text.
    pub fn line(&self) -> Option<String> {
        let text = self.text.as_deref().unwrap_or("").trim();
        let line = match self.emoji_name.as_deref().filter(|e| !e.is_empty()) {
            Some(e) if text.is_empty() => e.to_owned(),
            Some(e) => format!("{e} {text}"),
            None => text.to_owned(),
        };
        (!line.is_empty()).then_some(line)
    }
}

#[derive(Deserialize, Default)]
pub struct AttachmentRaw {
    #[serde(default)]
    pub filename: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub content_type: Option<String>,
    /// Set on voice messages.
    #[serde(default)]
    pub duration_secs: Option<f32>,
    #[serde(default)]
    pub waveform: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct EmbedMedia {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub proxy_url: Option<String>,
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
}

#[derive(Deserialize, Default)]
pub struct EmbedRaw {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub image: Option<EmbedMedia>,
    #[serde(default)]
    pub thumbnail: Option<EmbedMedia>,
    /// The stripe down the left side, as 0xRRGGBB.
    #[serde(default)]
    pub color: Option<u32>,
    #[serde(default)]
    pub author: Option<EmbedName>,
    #[serde(default, deserialize_with = "null_default")]
    pub fields: Vec<EmbedFieldRaw>,
    #[serde(default)]
    pub footer: Option<EmbedFooter>,
    /// Who made the page a link preview is of, such as "YouTube".
    #[serde(default)]
    pub provider: Option<EmbedName>,
}

#[derive(Deserialize, Default)]
pub struct EmbedName {
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct EmbedFooter {
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Deserialize, Default)]
pub struct EmbedFieldRaw {
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub inline: bool,
}

/// The longest embed text we keep. Discord allows 4096 in a description;
/// a chat line rarely needs more than this, and it keeps memory flat.
const EMBED_TEXT: usize = 1000;

/// A box under a message: a link preview, or what a bot built.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Embed {
    /// The small line on top: who or what it's from.
    pub author: Option<String>,
    pub title: Option<String>,
    pub url: Option<String>,
    pub description: Option<String>,
    /// (name, value, whether it may sit beside the one before it).
    pub fields: Vec<(String, String, bool)>,
    pub footer: Option<String>,
    pub color: Option<u32>,
}

impl Embed {
    /// A plain box with a title and a line, for notes the app makes itself.
    pub fn note(title: impl Into<String>, line: impl Into<String>) -> Self {
        Embed { title: Some(title.into()), description: Some(line.into()), ..Default::default() }
    }

    fn from_raw(e: EmbedRaw) -> Option<Self> {
        let cut = |t: String| -> String { t.chars().take(EMBED_TEXT).collect() };
        let out = Embed {
            author: e.author.and_then(|a| a.name).or_else(|| e.provider.and_then(|p| p.name)),
            title: e.title,
            url: e.url,
            description: e.description.map(cut),
            fields: e.fields.into_iter().take(25).map(|f| (f.name, cut(f.value), f.inline)).collect(),
            footer: e.footer.and_then(|f| f.text),
            color: e.color,
        };
        // A preview that's only a picture shows as the picture alone.
        let empty = out.title.is_none() && out.description.is_none() && out.fields.is_empty() && out.author.is_none();
        (!empty).then_some(out)
    }
}

#[derive(Deserialize, Default)]
pub struct MemberNick {
    #[serde(default)]
    pub nick: Option<String>,
    #[serde(default, deserialize_with = "snowflakes")]
    pub roles: Vec<u64>,
}

fn nonce<'de, D: Deserializer<'de>>(d: D) -> Result<Option<String>, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum N {
        S(String),
        I(u64),
    }
    Ok(Option::<N>::deserialize(d)?.map(|n| match n {
        N::S(s) => s,
        N::I(i) => i.to_string(),
    }))
}

#[derive(Deserialize, Default)]
pub struct MessageRaw {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default)]
    pub pinned: bool,
    #[serde(deserialize_with = "snowflake")]
    pub channel_id: u64,
    #[serde(default)]
    pub author: Option<UserRaw>,
    #[serde(default)]
    pub member: Option<MemberNick>,
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub timestamp: Option<String>,
    #[serde(default)]
    pub edited_timestamp: Option<String>,
    #[serde(default)]
    pub attachments: Option<Vec<AttachmentRaw>>,
    #[serde(default)]
    pub embeds: Option<Vec<EmbedRaw>>,
    #[serde(default)]
    pub mentions: Option<Vec<UserRaw>>,
    #[serde(default, deserialize_with = "snowflakes")]
    pub mention_roles: Vec<u64>,
    #[serde(default)]
    pub mention_everyone: bool,
    #[serde(default)]
    pub referenced_message: Option<Box<MessageRaw>>,
    #[serde(default, deserialize_with = "nonce")]
    pub nonce: Option<String>,
    #[serde(rename = "type", default)]
    pub kind: u8,
    #[serde(default)]
    pub reactions: Vec<ReactionRaw>,
    #[serde(default)]
    pub poll: Option<PollRaw>,
    /// The thread started from this message, if any.
    #[serde(default)]
    pub thread: Option<Box<ChannelRaw>>,
    #[serde(default)]
    pub sticker_items: Vec<StickerRaw>,
    /// A forwarded message: a copy of the original, which has no text of
    /// its own outside this list.
    #[serde(default, deserialize_with = "null_default")]
    pub message_snapshots: Vec<SnapshotRaw>,
}

/// One forwarded message, as Discord copies it into the new one.
#[derive(Deserialize, Default)]
pub struct SnapshotRaw {
    #[serde(default)]
    pub message: SnapshotMessage,
}

/// The parts of a forwarded message that are copied: never its author.
#[derive(Deserialize, Default)]
pub struct SnapshotMessage {
    #[serde(default)]
    pub content: Option<String>,
    #[serde(default)]
    pub attachments: Option<Vec<AttachmentRaw>>,
    #[serde(default)]
    pub embeds: Option<Vec<EmbedRaw>>,
    #[serde(default)]
    pub sticker_items: Vec<StickerRaw>,
}

/// A sticker as a message carries it: just enough to fetch its picture.
#[derive(Deserialize, Clone)]
pub struct StickerRaw {
    #[serde(deserialize_with = "snowflake")]
    pub id: u64,
    #[serde(default)]
    pub name: String,
    /// 1 PNG, 2 APNG, 3 Lottie, 4 GIF.
    #[serde(default)]
    pub format_type: u8,
}

/// Discord draws stickers at this size, without a frame.
pub const STICKER_SIZE: u32 = 160;

impl StickerRaw {
    /// The sticker as a picture to show, or None for Lottie ones, which are
    /// vector animations that would need a whole renderer of their own.
    fn picture(self) -> Option<Attachment> {
        let ext = match self.format_type {
            1 | 2 => "png",
            4 => "gif",
            _ => return None,
        };
        let url = format!("{}/stickers/{}.{ext}?size={STICKER_SIZE}", cdn(), self.id);
        Some(Attachment {
            filename: self.name,
            preview: Some(url.clone()),
            url,
            width: STICKER_SIZE,
            height: STICKER_SIZE,
            size: 0,
            voice: None,
            video: false,
        })
    }
}

#[derive(Deserialize, Default, Clone)]
pub struct PollRaw {
    #[serde(default)]
    pub question: PollMediaRaw,
    #[serde(default)]
    pub answers: Vec<PollAnswerRaw>,
    #[serde(default)]
    pub expiry: Option<String>,
    #[serde(default)]
    pub allow_multiselect: bool,
    #[serde(default)]
    pub results: Option<PollResultsRaw>,
}

#[derive(Deserialize, Default, Clone)]
pub struct PollMediaRaw {
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub emoji: Option<EmojiRaw>,
}

#[derive(Deserialize, Default, Clone)]
pub struct PollAnswerRaw {
    pub answer_id: u32,
    #[serde(default)]
    pub poll_media: PollMediaRaw,
}

#[derive(Deserialize, Default, Clone)]
pub struct PollResultsRaw {
    #[serde(default)]
    pub is_finalized: bool,
    #[serde(default)]
    pub answer_counts: Vec<PollCountRaw>,
}

#[derive(Deserialize, Default, Clone)]
pub struct PollCountRaw {
    pub id: u32,
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub me_voted: bool,
}

/// A poll in a message, with the votes so far.
#[derive(Debug, Clone)]
pub struct Poll {
    pub question: String,
    pub answers: Vec<PollAnswer>,
    /// More than one answer may be picked.
    pub multi: bool,
    /// Discord has closed it and counted the votes.
    pub finalized: bool,
    pub expiry: Option<chrono::DateTime<chrono::Utc>>,
}

#[derive(Debug, Clone)]
pub struct PollAnswer {
    pub id: u32,
    pub text: String,
    pub emoji: Option<Emoji>,
    pub votes: u32,
    pub me: bool,
}

impl Poll {
    fn from_raw(p: PollRaw) -> Self {
        let counts = p.results.as_ref().map(|r| r.answer_counts.as_slice()).unwrap_or_default();
        let answers = p
            .answers
            .into_iter()
            .map(|a| {
                let c = counts.iter().find(|c| c.id == a.answer_id);
                PollAnswer {
                    id: a.answer_id,
                    text: a.poll_media.text.unwrap_or_default(),
                    emoji: a.poll_media.emoji.filter(|e| e.name.is_some() || e.id.is_some()).map(Emoji::from_raw),
                    votes: c.map_or(0, |c| c.count),
                    me: c.is_some_and(|c| c.me_voted),
                }
            })
            .collect();
        Poll {
            question: p.question.text.unwrap_or_default(),
            answers,
            multi: p.allow_multiselect,
            finalized: p.results.is_some_and(|r| r.is_finalized),
            expiry: p.expiry.and_then(|e| chrono::DateTime::parse_from_rfc3339(&e).ok()).map(|t| t.to_utc()),
        }
    }

    /// Votes can still change: not counted yet and not past its end.
    pub fn open(&self) -> bool {
        !self.finalized && self.expiry.is_none_or(|e| e > chrono::Utc::now())
    }

    pub fn total(&self) -> u32 {
        self.answers.iter().map(|a| a.votes).sum()
    }

    pub fn voted(&self) -> bool {
        self.answers.iter().any(|a| a.me)
    }

    /// Counts one vote coming or going; for our own (`mine`), only if it
    /// changes what we've picked.
    pub fn vote(&mut self, answer: u32, mine: bool, add: bool) {
        let Some(a) = self.answers.iter_mut().find(|a| a.id == answer) else { return };
        if mine {
            if a.me == add {
                return;
            }
            a.me = add;
        }
        a.votes = if add { a.votes + 1 } else { a.votes.saturating_sub(1) };
    }
}

#[derive(Deserialize, Default, Clone)]
pub struct EmojiRaw {
    #[serde(default, deserialize_with = "opt_snowflake")]
    pub id: Option<u64>,
    #[serde(default)]
    pub name: Option<String>,
    /// Only a server's own emoji can move; the picture is still for those.
    #[serde(default)]
    pub animated: bool,
}

#[derive(Deserialize, Default)]
pub struct ReactionRaw {
    #[serde(default)]
    pub count: u32,
    #[serde(default)]
    pub me: bool,
    pub emoji: EmojiRaw,
}

// ---------- in-memory model ----------

/// A unicode emoji, or a server's own emoji with its picture id.
#[derive(Debug, Clone)]
pub struct Emoji {
    pub name: String,
    pub id: Option<u64>,
}

/// Server emoji are the same emoji by id alone: their name can change.
impl PartialEq for Emoji {
    fn eq(&self, o: &Self) -> bool {
        match (self.id, o.id) {
            (Some(a), Some(b)) => a == b,
            (None, None) => self.name == o.name,
            _ => false,
        }
    }
}

impl Emoji {
    pub fn from_raw(e: EmojiRaw) -> Self {
        Emoji { name: e.name.unwrap_or_default(), id: e.id }
    }

    pub fn unicode(s: &str) -> Self {
        Emoji { name: s.to_owned(), id: None }
    }

    /// How the reactions API names it.
    pub fn api_key(&self) -> String {
        match self.id {
            Some(id) => format!("{}:{id}", self.name),
            None => self.name.clone(),
        }
    }

    pub fn picture(&self) -> Option<String> {
        self.id.map(emoji_url)
    }
}

/// Always the still WebP, also for animated emoji: decoding every frame of
/// every emoji on screen would cost far more memory than it's worth.
pub fn emoji_url(id: u64) -> String {
    format!("{}/emojis/{id}.webp?size=48", cdn())
}

/// Discord shows a message that is only custom emoji (27 at most) with big emoji.
pub fn only_emoji(text: &str) -> Option<Vec<(String, u64)>> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        let inner = word.strip_prefix('<')?.strip_suffix('>')?;
        let inner = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':'))?;
        let (name, id) = inner.split_once(':')?;
        out.push((name.to_owned(), id.parse().ok()?));
    }
    (!out.is_empty() && out.len() <= 27).then_some(out)
}

/// Every custom emoji in a message's text, wherever it stands, so their
/// pictures can be fetched before the line is drawn.
pub fn custom_emoji(text: &str) -> impl Iterator<Item = u64> + '_ {
    text.split('<').skip(1).filter_map(|tail| {
        let inner = tail.split_once('>')?.0;
        let inner = inner.strip_prefix("a:").or_else(|| inner.strip_prefix(':'))?;
        inner.split_once(':')?.1.parse().ok()
    })
}

#[derive(Debug, Clone)]
pub struct Reaction {
    pub emoji: Emoji,
    pub count: u32,
    pub me: bool,
}

#[derive(Debug, Clone)]
pub struct Attachment {
    pub filename: String,
    pub url: String,
    /// Shrunk preview URL (media proxy) for pictures, if this is one.
    pub preview: Option<String>,
    pub width: u32,
    pub height: u32,
    pub size: u64,
    /// A voice message: its length in seconds and loudness steps (0..1).
    pub voice: Option<(f32, Arc<[f32]>)>,
    /// A video: `preview` is then its first frame, which Discord's media
    /// proxy makes for us, and opening it plays it in the system player.
    pub video: bool,
}

/// Biggest a picture shows in the chat.
pub const MAX_IMG_W: u32 = 400;
pub const MAX_IMG_H: u32 = 300;

pub fn fit(w: u32, h: u32) -> (u32, u32) {
    if w == 0 || h == 0 {
        return (MAX_IMG_W, MAX_IMG_H);
    }
    let s = (MAX_IMG_W as f32 / w as f32).min(MAX_IMG_H as f32 / h as f32).min(1.0);
    (((w as f32 * s) as u32).max(1), ((h as f32 * s) as u32).max(1))
}

/// Ask Discord's media proxy for the picture at the size we draw it.
fn preview_url(proxy: &str, w: u32, h: u32) -> String {
    let (fw, fh) = fit(w, h);
    let sep = if proxy.contains('?') { '&' } else { '?' };
    // WebP at the drawn size: a 4 MB photo comes down as a few tens of KB.
    format!("{proxy}{sep}format=webp&width={fw}&height={fh}")
}

/// Largest a picture is fetched for the image viewer: a full HD screen.
const VIEW_MAX: (u32, u32) = (1920, 1080);

impl Attachment {
    /// The address to open this picture at full size in the viewer: the
    /// same media proxy as the chat preview, asked for a size that fits a
    /// screen instead of the chat column, and never larger than the original.
    pub fn full(&self) -> Option<String> {
        let p = self.preview.as_deref()?;
        let Some(at) = p.find("format=webp&width=") else {
            // Not a proxied picture (a sticker): it is already as big as it gets.
            return Some(p.to_owned());
        };
        let proxy = &p[..at - 1];
        let sep = &p[at - 1..at];
        if self.width == 0 || self.height == 0 {
            return Some(format!("{proxy}{sep}format=webp"));
        }
        let k = (VIEW_MAX.0 as f32 / self.width as f32).min(VIEW_MAX.1 as f32 / self.height as f32).min(1.0);
        let (w, h) = ((self.width as f32 * k).round().max(1.0) as u32, (self.height as f32 * k).round().max(1.0) as u32);
        Some(format!("{proxy}{sep}format=webp&width={w}&height={h}"))
    }
}

fn is_image(name: &str, ct: Option<&str>) -> bool {
    if let Some(ct) = ct {
        return ct.starts_with("image/");
    }
    let n = name.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg", ".gif", ".webp"].iter().any(|e| n.ends_with(e))
}

fn is_video(name: &str, ct: Option<&str>) -> bool {
    if let Some(ct) = ct {
        return ct.starts_with("video/");
    }
    let n = name.to_ascii_lowercase();
    [".mp4", ".webm", ".mov", ".mkv"].iter().any(|e| n.ends_with(e))
}

#[derive(Debug, Clone)]
pub struct Reply {
    /// The message replied to, so clicking the quote can jump there.
    pub id: u64,
    pub author: Arc<str>,
    pub snippet: String,
}

#[derive(Debug, Clone)]
pub struct Message {
    pub id: u64,
    pub channel_id: u64,
    pub author_id: u64,
    pub author: Arc<str>,
    pub avatar: Option<Arc<str>>,
    pub content: String,
    pub time: String,
    pub edited: bool,
    pub attachments: Vec<Attachment>,
    pub embeds: Vec<Embed>,
    pub mention_ids: Vec<u64>,
    pub mention_roles: Vec<u64>,
    pub mention_everyone: bool,
    pub reply: Option<Reply>,
    pub nonce: Option<String>,
    pub kind: u8,
    /// Local only: sending (Some(false)) or failed (Some(true)).
    pub pending: Option<bool>,
    /// Handed to the store on arrival, then None.
    pub look: Option<Look>,
    pub member_roles: Option<Vec<u64>>,
    pub reactions: Vec<Reaction>,
    pub pinned: bool,
    /// Boxed: few messages have one, and it keeps the rest small.
    pub poll: Option<Box<Poll>>,
    /// The thread started from this message: its id, name and message count.
    pub thread: Option<Box<(u64, String, u32)>>,
    /// It is a copy of a message forwarded from elsewhere.
    pub forwarded: bool,
}

/// The local day something was created, read from its snowflake id (the top
/// bits are milliseconds since Discord's epoch, the start of 2015). Our own
/// message has no id until Discord echoes it, and it's being sent today.
pub fn local_day(id: u64) -> Option<chrono::NaiveDate> {
    use chrono::{Local, TimeZone};
    if id == 0 {
        return Some(Local::now().date_naive());
    }
    let ms = (id >> 22) as i64 + 1_420_070_400_000;
    Local.timestamp_millis_opt(ms).single().map(|t| t.date_naive())
}

/// "16 December 2026", for the line between days in a chat.
pub fn day_label(day: chrono::NaiveDate) -> String {
    day.format("%-d %B %Y").to_string()
}

pub fn local_time(ts: &str) -> String {
    use chrono::{DateTime, Local};
    match DateTime::parse_from_rfc3339(ts) {
        Ok(t) => {
            let t = t.with_timezone(&Local);
            let today = Local::now().date_naive();
            if t.date_naive() == today { t.format("%H:%M").to_string() } else { t.format("%Y-%m-%d %H:%M").to_string() }
        }
        Err(_) => String::new(),
    }
}

impl Message {
    pub fn from_raw(mut m: MessageRaw) -> Self {
        // A forward shows the copied message as its own body, under a
        // "Forwarded" line; any comment sent with it comes first.
        let forwarded = !m.message_snapshots.is_empty();
        for snap in std::mem::take(&mut m.message_snapshots).into_iter().map(|s| s.message) {
            let copied = snap.content.unwrap_or_default();
            if !copied.is_empty() {
                let own = m.content.take().unwrap_or_default();
                m.content = Some(if own.is_empty() { copied } else { format!("{own}\n{copied}") });
            }
            m.attachments.get_or_insert_default().extend(snap.attachments.unwrap_or_default());
            m.embeds.get_or_insert_default().extend(snap.embeds.unwrap_or_default());
            m.sticker_items.extend(snap.sticker_items);
        }
        let author = m.author.unwrap_or_default();
        let member_roles = m.member.as_ref().map(|mm| mm.roles.clone());
        let name: Arc<str> =
            m.member.and_then(|mm| mm.nick).filter(|n| !n.is_empty()).unwrap_or_else(|| author.display().to_owned()).into();
        let mut attachments = Vec::new();
        for a in m.attachments.unwrap_or_default() {
            let w = a.width.unwrap_or(0);
            let h = a.height.unwrap_or(0);
            let video = is_video(&a.filename, a.content_type.as_deref());
            // A video only gets a still when its size is known, or the frame
            // would be asked for at a made-up size.
            let still = is_image(&a.filename, a.content_type.as_deref()) || (video && w > 0 && h > 0);
            let preview = (still && !a.proxy_url.is_empty()).then(|| preview_url(&a.proxy_url, w, h));
            let voice = a.duration_secs.map(|d| (d, Arc::from(crate::model::waveform_levels(a.waveform.as_deref().unwrap_or_default()))));
            attachments.push(Attachment { filename: a.filename, url: a.url, preview, width: w, height: h, size: a.size, voice, video });
        }
        let mut embeds = Vec::new();
        for mut e in m.embeds.unwrap_or_default() {
            let media = e.image.take().or(e.thumbnail.take());
            if let Some(media) = media {
                let proxy = media.proxy_url.clone().unwrap_or_else(|| media.url.clone());
                if !proxy.is_empty() {
                    let w = media.width.unwrap_or(0);
                    let h = media.height.unwrap_or(0);
                    attachments.push(Attachment {
                        filename: e.title.clone().unwrap_or_else(|| "image".into()),
                        url: e.url.clone().unwrap_or(media.url),
                        preview: Some(preview_url(&proxy, w, h)),
                        width: w,
                        height: h,
                        size: 0,
                        voice: None,
                        video: false,
                    });
                }
            }
            embeds.extend(Embed::from_raw(e));
        }
        for st in m.sticker_items {
            let name = st.name.clone();
            match st.picture() {
                Some(pic) => attachments.push(pic),
                // What the official app shows when it can't play one.
                None => embeds.push(Embed::note(name, "Sticker")),
            }
        }
        let reply = m.referenced_message.map(|r| {
            let a = r.author.unwrap_or_default();
            Reply {
                id: r.id,
                author: a.display().to_owned().into(),
                snippet: crate::markdown::plain(&r.content.unwrap_or_default()).chars().take(80).collect(),
            }
        });
        Message {
            id: m.id,
            channel_id: m.channel_id,
            author_id: author.id,
            avatar: author.avatar_url(),
            author: name,
            content: m.content.unwrap_or_default(),
            time: m.timestamp.as_deref().map(local_time).unwrap_or_default(),
            edited: m.edited_timestamp.is_some(),
            attachments,
            embeds,
            mention_ids: m.mentions.unwrap_or_default().into_iter().map(|u| u.id).collect(),
            mention_roles: m.mention_roles,
            mention_everyone: m.mention_everyone,
            reply,
            nonce: m.nonce,
            kind: m.kind,
            pending: None,
            look: Some(author.look()),
            member_roles,
            reactions: m.reactions.into_iter().map(|r| Reaction { emoji: Emoji::from_raw(r.emoji), count: r.count, me: r.me }).collect(),
            pinned: m.pinned,
            poll: m.poll.map(|p| Box::new(Poll::from_raw(p))),
            thread: m.thread.map(|t| Box::new((t.id, t.name, t.message_count.unwrap_or(0)))),
            forwarded,
        }
    }
}

pub const VIEW_CHANNEL: u64 = 1 << 10;
pub const SEND_MESSAGES: u64 = 1 << 11;
pub const ADMINISTRATOR: u64 = 1 << 3;
pub const MANAGE_CHANNELS: u64 = 1 << 4;
pub const MANAGE_MESSAGES: u64 = 1 << 13;

/// The slowmode that applies to me: people who manage the channel or its
/// messages aren't held back by it, as in Discord.
pub fn slowmode(seconds: u32, perms: u64) -> u32 {
    if perms & (MANAGE_CHANNELS | MANAGE_MESSAGES) != 0 { 0 } else { seconds }
}

#[derive(Debug, Clone)]
pub struct Channel {
    pub id: u64,
    pub kind: u8,
    pub name: String,
    pub position: i32,
    pub parent: Option<u64>,
    pub guild: Option<u64>,
    pub last_message_id: u64,
    pub visible: bool,
    /// A server channel I may read but not write in: the composer gives way
    /// to Discord's "no permission" line.
    pub read_only: bool,
    /// Slowmode seconds that apply to me; 0 when it's off or I may skip it.
    pub slowmode: u32,
    pub muted: bool,
    /// The other person in a one-to-one DM, for their picture.
    pub dm_user: Option<u64>,
    /// Everyone else in a DM or group DM, for the member list.
    pub recipients: Vec<u64>,
    /// A server channel's topic, shown in the header.
    pub topic: Option<Box<str>>,
}

impl Channel {
    pub fn is_text(&self) -> bool {
        matches!(self.kind, 0 | 5 | 1 | 3) || self.is_thread()
    }

    /// A thread in a server, seen as `visible` (its parent's visibility).
    pub fn thread(t: &ChannelRaw, guild: u64, visible: bool, muted: bool) -> Channel {
        Channel {
            id: t.id,
            kind: t.kind,
            name: t.name.clone(),
            position: 0,
            parent: t.parent_id,
            guild: Some(guild),
            last_message_id: t.last_message_id.unwrap_or(0),
            visible,
            read_only: false,
            slowmode: t.rate_limit_per_user,
            muted,
            dm_user: None,
            recipients: Vec::new(),
            topic: None,
        }
    }

    /// Announcement, public and private threads, which hang under a text
    /// channel instead of a category.
    pub fn is_thread(&self) -> bool {
        matches!(self.kind, 10..=12)
    }
}

#[derive(Debug, Clone)]
pub struct Guild {
    pub id: u64,
    pub name: String,
    /// The server picture, 96 px.
    pub icon: Option<Arc<str>>,
    pub owner_id: u64,
    pub roles: HashMap<u64, u64>,
    pub role_names: HashMap<u64, Arc<str>>,
    /// Role id to (position, colour) for roles that have a colour.
    pub role_colors: HashMap<u64, (i32, u32)>,
    /// Name colour of each member we know; 0 means no coloured role.
    pub member_colors: HashMap<u64, u32>,
    /// The roles of each member we know, for their profile card.
    pub member_roles: HashMap<u64, Box<[u64]>>,
    pub my_roles: Vec<u64>,
    /// Sorted for display: categories followed by their children.
    pub channels: Vec<u64>,
    pub muted: bool,
    /// The server's own emoji, for suggestions while typing.
    pub emojis: Vec<GuildEmoji>,
}

/// One of a server's own emoji.
#[derive(Debug, Clone)]
pub struct GuildEmoji {
    pub id: u64,
    pub name: Arc<str>,
    pub animated: bool,
}

impl GuildEmoji {
    /// Keeps the ones that have both an id and a name.
    pub fn list(raw: Vec<EmojiRaw>) -> Vec<GuildEmoji> {
        raw.into_iter().filter_map(|e| Some(GuildEmoji { id: e.id?, name: e.name?.into(), animated: e.animated })).collect()
    }

    /// How a message writes it: `<:name:id>`, or `<a:name:id>` when it moves.
    pub fn raw(&self) -> String {
        format!("<{}:{}:{}>", if self.animated { "a" } else { "" }, self.name, self.id)
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub struct ReadState {
    pub last_read: u64,
    pub mentions: u32,
}

/// Messages kept per channel; older ones are dropped.
pub const MAX_MESSAGES: usize = 200;
/// Channels whose messages stay in memory after you leave them.
pub const CACHED_CHANNELS: usize = 6;

#[derive(Default)]
pub struct Store {
    pub me: u64,
    pub my_name: String,
    pub my_username: String,
    pub my_email: Option<String>,
    /// The status saved in Discord's settings when we connected.
    pub my_status: Option<String>,
    /// Our custom status, as Discord kept it when we connected.
    pub my_custom: Option<String>,
    pub guilds: Vec<Guild>,
    /// The server list's order and folders, from Discord's settings.
    pub folders: Vec<Folder>,
    pub channels: HashMap<u64, Channel>,
    pub dms: Vec<u64>,
    pub users: HashMap<u64, Arc<str>>,
    pub avatars: HashMap<u64, Arc<str>>,
    /// Decorations, nameplates and server tags of people who wear any.
    pub looks: HashMap<u64, Arc<Look>>,
    pub read: HashMap<u64, ReadState>,
    pub messages: HashMap<u64, VecDeque<Message>>,
    pub recent: VecDeque<u64>,
    pub muted_channels: std::collections::HashSet<u64>,
    pub muted_guilds: std::collections::HashSet<u64>,
    /// Servers whose notifications were set to something other than
    /// "Only @mentions".
    pub notify: HashMap<u64, NotifyLevel>,
    /// The gateway session, which voice connections name.
    pub session_id: String,
    /// (guild id, or 0 for DM calls; user) to where they are in voice.
    pub voice: HashMap<(u64, u64), VoiceState>,
    pub relations: HashMap<u64, Relation>,
    /// Statuses we've been told about; anyone missing is offline.
    pub presence: HashMap<u64, Presence>,
    /// The member list of the server channel on screen, per server, as
    /// Discord streams it after we subscribe (see `apply_member_list`).
    pub member_list: HashMap<u64, Vec<ListRow>>,
}

/// A Discord Quest: play or watch something to earn a reward.
#[derive(Debug, Clone, Default)]
pub struct Quest {
    pub id: String,
    pub name: String,
    pub game: String,
    pub publisher: String,
    pub reward: String,
    /// What to do, in words, e.g. "Play for 15 minutes".
    pub task: String,
    /// Seconds (or whatever the task counts) needed and done so far.
    pub target: u64,
    pub progress: u64,
    pub expires: String,
    pub enrolled: bool,
    pub completed: bool,
    pub claimed: bool,
    pub image: Option<String>,
}

impl Quest {
    /// Reads the answer of GET /quests/@me. Fields Discord doesn't send are left empty.
    pub fn list(v: &serde_json::Value) -> Vec<Quest> {
        let items = v["quests"].as_array().or_else(|| v.as_array()).cloned().unwrap_or_default();
        items.iter().filter_map(Quest::one).collect()
    }

    fn one(q: &serde_json::Value) -> Option<Quest> {
        let id = q["id"].as_str()?.to_owned();
        let c = &q["config"];
        let m = &c["messages"];
        let st = &q["user_status"];
        let tasks = c["task_config"]["tasks"].as_object().or_else(|| c["task_config_v2"]["tasks"].as_object());
        let (kind, target) =
            tasks.and_then(|t| t.iter().next()).map(|(k, t)| (k.clone(), t["target"].as_u64().unwrap_or(0))).unwrap_or_default();
        let progress =
            st["progress"].get(&kind).and_then(|p| p["value"].as_u64()).or_else(|| st["stream_progress_seconds"].as_u64()).unwrap_or(0);
        let minutes = target.div_ceil(60);
        let task = match kind.as_str() {
            "PLAY_ON_DESKTOP" | "PLAY_ON_XBOX" | "PLAY_ON_PLAYSTATION" => {
                format!("Play for {minutes} minutes")
            }
            "STREAM_ON_DESKTOP" => format!("Stream the game to a friend for {minutes} minutes"),
            "WATCH_VIDEO" | "WATCH_VIDEO_ON_MOBILE" => format!("Watch the video ({minutes} min)"),
            "PLAY_ACTIVITY" => format!("Play the Activity for {minutes} minutes"),
            "" => String::new(),
            k => k.to_lowercase().replace('_', " "),
        };
        let reward = c["rewards_config"]["rewards"]
            .as_array()
            .and_then(|r| r.first())
            .and_then(|r| r["messages"]["name"].as_str().or(r["messages"]["name_with_article"].as_str()))
            .unwrap_or("A reward")
            .to_owned();
        let image =
            c["assets"]["hero"].as_str().map(|h| if h.starts_with("http") { h.to_owned() } else { format!("{}/quests/{id}/{h}", cdn()) });
        Some(Quest {
            name: m["quest_name"].as_str().unwrap_or("Quest").to_owned(),
            game: m["game_title"].as_str().unwrap_or_default().to_owned(),
            publisher: m["game_publisher"].as_str().unwrap_or_default().to_owned(),
            reward,
            task,
            target,
            progress: progress.min(target.max(progress)),
            expires: c["expires_at"].as_str().unwrap_or_default().chars().take(10).collect(),
            enrolled: st["enrolled_at"].is_string(),
            completed: st["completed_at"].is_string(),
            claimed: st["claimed_at"].is_string(),
            image,
            id,
        })
    }
}

impl Guild {
    /// Remembers a member's roles, and the name colour they give.
    pub fn learn_member(&mut self, user: u64, roles: &[u64]) {
        self.member_colors.insert(user, name_color(&self.role_colors, roles));
        self.member_roles.insert(user, roles.into());
    }

    /// A member's roles with their names and colours, highest first, for
    /// their profile card. @everyone is left out, as in Discord.
    pub fn roles_of(&self, user: u64) -> Vec<(Arc<str>, u32)> {
        let Some(ids) = self.member_roles.get(&user) else { return Vec::new() };
        let mut out: Vec<(i32, Arc<str>, u32)> = ids
            .iter()
            .filter(|r| **r != self.id)
            .filter_map(|r| {
                let (pos, color) = self.role_colors.get(r).copied().unwrap_or((0, 0));
                Some((pos, self.role_names.get(r)?.clone(), color))
            })
            .collect();
        out.sort_by_key(|(pos, ..)| std::cmp::Reverse(*pos));
        out.into_iter().map(|(_, name, color)| (name, color)).collect()
    }
}

/// The colour of a member's highest coloured role, or 0.
pub fn name_color(role_colors: &HashMap<u64, (i32, u32)>, roles: &[u64]) -> u32 {
    roles.iter().filter_map(|r| role_colors.get(r)).max_by_key(|(pos, _)| *pos).map(|(_, c)| *c).unwrap_or(0)
}

/// What I may do in a server channel, worked out the way Discord's docs
/// lay it out: @everyone, then my roles, then the channel's overwrites for
/// @everyone, my roles and me. Owners and administrators may do everything.
fn my_permissions(owner: u64, me: u64, guild_id: u64, roles: &HashMap<u64, u64>, my_roles: &[u64], ow: &[OverwriteRaw]) -> u64 {
    if owner == me {
        return u64::MAX;
    }
    let mut perms = roles.get(&guild_id).copied().unwrap_or(0);
    for r in my_roles {
        perms |= roles.get(r).copied().unwrap_or(0);
    }
    if perms & ADMINISTRATOR != 0 {
        return u64::MAX;
    }
    if let Some(o) = ow.iter().find(|o| o.id == guild_id) {
        perms = (perms & !o.deny) | o.allow;
    }
    let (mut allow, mut deny) = (0, 0);
    for o in ow.iter().filter(|o| o.kind == 0 && my_roles.contains(&o.id)) {
        allow |= o.allow;
        deny |= o.deny;
    }
    perms = (perms & !deny) | allow;
    if let Some(o) = ow.iter().find(|o| o.kind == 1 && o.id == me) {
        perms = (perms & !o.deny) | o.allow;
    }
    perms
}

impl Store {
    pub fn from_ready(mut r: ReadyRaw) -> Self {
        let mut s = Store {
            me: r.user.id,
            my_name: r.user.display().to_owned(),
            my_username: r.user.username.clone(),
            my_email: r.user.email.clone(),
            my_status: r.user_settings.as_ref().and_then(|u| u.status.clone()),
            my_custom: r.user_settings.as_ref().and_then(|u| u.custom_status.as_ref()?.line()),
            folders: r
                .user_settings
                .as_mut()
                .map(|u| std::mem::take(&mut u.guild_folders).into_iter().map(Folder::from).collect())
                .unwrap_or_default(),
            session_id: r.session_id.clone(),
            ..Default::default()
        };
        s.learn_user(&r.user);
        for u in &r.users {
            s.learn_user(u);
        }
        for rel in r.relationships {
            s.set_relation(rel);
        }
        for gs in r.user_guild_settings.into_vec() {
            s.apply_guild_settings(gs);
        }
        for rs in r.read_state.into_vec() {
            if rs.read_state_type == 0 {
                s.read.insert(rs.id, ReadState { last_read: rs.last_message_id.unwrap_or(0), mentions: rs.mention_count });
            }
        }
        let mut merged = r.merged_members.into_iter();
        for g in r.guilds {
            let mine = merged.next().unwrap_or_default();
            let my_roles = mine.into_iter().find(|m| m.user_id.unwrap_or(0) == s.me).map(|m| m.roles).unwrap_or_default();
            s.add_guild(g, Some(my_roles));
        }
        for c in r.private_channels {
            s.add_dm(c);
        }
        s.sort_dms();
        s
    }

    /// The server rail in the user's order. Servers the settings don't place
    /// yet (just joined) go first, as Discord puts new servers at the top;
    /// folders whose servers we've all left are dropped.
    pub fn rail(&self) -> Vec<RailEntry<'_>> {
        let placed: std::collections::HashSet<u64> = self.folders.iter().flat_map(|f| f.guilds.iter().copied()).collect();
        let find = |id: &u64| self.guilds.iter().find(|g| g.id == *id);
        let mut out: Vec<RailEntry<'_>> = self.guilds.iter().filter(|g| !placed.contains(&g.id)).map(RailEntry::Guild).collect();
        for f in &self.folders {
            let inside: Vec<&Guild> = f.guilds.iter().filter_map(find).collect();
            if f.id == 0 {
                out.extend(inside.into_iter().map(RailEntry::Guild));
            } else if !inside.is_empty() {
                out.push(RailEntry::Folder(f, inside));
            }
        }
        out
    }

    pub fn add_guild(&mut self, g: GuildRaw, my_roles: Option<Vec<u64>>) {
        if g.unavailable && g.channels.is_empty() {
            return;
        }
        let props = g.properties.unwrap_or_default();
        let name = g.name.or(props.name).unwrap_or_else(|| "?".into());
        let icon = g.icon.or(props.icon).filter(|h| !h.is_empty()).map(|h| Arc::from(format!("{}/icons/{}/{h}.webp?size=96", cdn(), g.id)));
        let owner = g.owner_id.or(props.owner_id).unwrap_or(0);
        let my_roles = my_roles
            .filter(|r| !r.is_empty())
            .or_else(|| g.members.iter().find(|m| m.user_id.or(m.user.as_ref().map(|u| u.id)) == Some(self.me)).map(|m| m.roles.clone()))
            .or_else(|| self.guilds.iter().find(|x| x.id == g.id).map(|x| x.my_roles.clone()))
            .unwrap_or_default();
        let roles: HashMap<u64, u64> = g.roles.iter().map(|r| (r.id, r.permissions)).collect();
        let role_names = g.roles.iter().map(|r| (r.id, Arc::from(r.name.as_str()))).collect();
        let role_colors: HashMap<u64, (i32, u32)> =
            g.roles.iter().filter(|r| r.shown_color() != 0).map(|r| (r.id, (r.position, r.shown_color()))).collect();
        let (mut member_colors, mut member_roles) = self
            .guilds
            .iter_mut()
            .find(|x| x.id == g.id)
            .map(|x| (std::mem::take(&mut x.member_colors), std::mem::take(&mut x.member_roles)))
            .unwrap_or_default();
        for m in &g.members {
            if let Some(uid) = m.user_id.or(m.user.as_ref().map(|u| u.id)) {
                member_colors.insert(uid, name_color(&role_colors, &m.roles));
                member_roles.insert(uid, m.roles.clone().into());
            }
            if let Some(u) = &m.user {
                self.learn_user(u);
            }
        }
        self.voice.retain(|(scope, _), _| *scope != g.id);
        for v in &g.voice_states {
            self.voice_state(VoiceStateRaw { guild_id: Some(g.id), ..v.clone() });
        }
        let muted = self.muted_guilds.contains(&g.id);
        let mut ids = Vec::new();
        for c in g.channels {
            let perms = my_permissions(owner, self.me, g.id, &roles, &my_roles, &c.permission_overwrites);
            let visible = c.kind == 4 || perms & VIEW_CHANNEL != 0;
            ids.push(c.id);
            self.channels.insert(
                c.id,
                Channel {
                    id: c.id,
                    kind: c.kind,
                    name: c.name,
                    position: c.position,
                    parent: c.parent_id,
                    guild: Some(g.id),
                    last_message_id: c.last_message_id.unwrap_or(0),
                    visible,
                    read_only: perms & SEND_MESSAGES == 0,
                    slowmode: slowmode(c.rate_limit_per_user, perms),
                    muted: self.muted_channels.contains(&c.id),
                    dm_user: None,
                    recipients: Vec::new(),
                    topic: c.topic.filter(|t| !t.is_empty()).map(Box::from),
                },
            );
        }
        // Threads see what their parent channel sees.
        for t in g.threads {
            let visible = t.parent_id.and_then(|p| self.channels.get(&p)).is_some_and(|p| p.visible);
            ids.push(t.id);
            self.channels.insert(t.id, Channel::thread(&t, g.id, visible, self.muted_channels.contains(&t.id)));
        }
        let emojis = GuildEmoji::list(g.emojis);
        let guild = Guild {
            id: g.id,
            name,
            icon,
            owner_id: owner,
            roles,
            role_names,
            role_colors,
            member_colors,
            member_roles,
            my_roles,
            channels: ids,
            muted,
            emojis,
        };
        match self.guilds.iter_mut().find(|x| x.id == g.id) {
            Some(x) => *x = guild,
            None => self.guilds.push(guild),
        }
        self.sort_guild(g.id);
    }

    pub fn sort_guild(&mut self, gid: u64) {
        let Some(g) = self.guilds.iter_mut().find(|x| x.id == gid) else {
            return;
        };
        let chans = &self.channels;
        let key = |c: &Channel| (u8::from(matches!(c.kind, 2 | 13)), c.position, c.id);
        let mut top: Vec<&Channel> =
            g.channels.iter().filter_map(|id| chans.get(id)).filter(|c| c.parent.is_none() && c.kind != 4).collect();
        top.sort_by_key(|c| key(c));
        let mut cats: Vec<&Channel> = g.channels.iter().filter_map(|id| chans.get(id)).filter(|c| c.kind == 4).collect();
        cats.sort_by_key(|c| (c.position, c.id));
        let mut out: Vec<u64> = top.iter().map(|c| c.id).collect();
        for cat in cats {
            let mut kids: Vec<&Channel> = g
                .channels
                .iter()
                .filter_map(|id| chans.get(id))
                .filter(|c| c.parent == Some(cat.id) && c.kind != 4 && !c.is_thread())
                .collect();
            kids.sort_by_key(|c| key(c));
            out.push(cat.id);
            out.extend(kids.iter().map(|c| c.id));
        }
        // Each channel's threads come right under it, newest first.
        let mut threads: Vec<&Channel> = g.channels.iter().filter_map(|id| chans.get(id)).filter(|c| c.is_thread()).collect();
        threads.sort_by_key(|c| std::cmp::Reverse(c.id));
        for t in threads {
            if let Some(at) = out.iter().position(|id| Some(*id) == t.parent) {
                out.insert(at + 1, t.id);
            }
        }
        g.channels = out;
    }

    /// Makes sure a thread we're about to open is known, as when it's only
    /// been seen on the message that started it.
    pub fn ensure_thread(&mut self, id: u64, parent: u64, name: &str) {
        if self.channels.contains_key(&id) {
            return;
        }
        let Some((guild, visible)) = self.channels.get(&parent).and_then(|p| Some((p.guild?, p.visible))) else {
            return;
        };
        let raw = ChannelRaw { id, kind: 11, name: name.to_owned(), parent_id: Some(parent), ..Default::default() };
        self.channels.insert(id, Channel::thread(&raw, guild, visible, self.muted_channels.contains(&id)));
        if let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild) {
            g.channels.push(id);
        }
        self.sort_guild(guild);
    }

    pub fn add_dm(&mut self, c: ChannelRaw) {
        let dm_user = (c.kind == 1).then(|| c.recipients.first().map(|u| u.id).or(c.recipient_ids.first().copied())).flatten();
        let name = if !c.name.is_empty() {
            c.name.clone()
        } else {
            let mut names: Vec<String> = c.recipients.iter().map(|u| u.display().to_owned()).collect();
            for u in &c.recipients {
                self.learn_user(u);
            }
            for id in &c.recipient_ids {
                if let Some(n) = self.users.get(id) {
                    names.push(n.to_string());
                }
            }
            if names.is_empty() { "Unknown".into() } else { names.join(", ") }
        };
        let mut recipients: Vec<u64> = c.recipients.iter().map(|u| u.id).collect();
        recipients.extend(c.recipient_ids.iter().filter(|id| !recipients.contains(id)).collect::<Vec<_>>());
        if !self.dms.contains(&c.id) {
            self.dms.push(c.id);
        }
        self.channels.insert(
            c.id,
            Channel {
                id: c.id,
                kind: c.kind,
                name,
                position: 0,
                parent: None,
                guild: None,
                last_message_id: c.last_message_id.unwrap_or(0),
                visible: true,
                read_only: false,
                slowmode: 0,
                muted: self.muted_channels.contains(&c.id),
                dm_user,
                recipients,
                topic: None,
            },
        );
    }

    pub fn sort_dms(&mut self) {
        let chans = &self.channels;
        self.dms.sort_by_key(|id| std::cmp::Reverse(chans.get(id).map(|c| c.last_message_id.max(c.id)).unwrap_or(0)));
    }

    /// Moves a DM to the top of the list, as a new message there does.
    pub fn bump_dm(&mut self, id: u64) {
        if let Some(pos) = self.dms.iter().position(|x| *x == id) {
            let x = self.dms.remove(pos);
            self.dms.insert(0, x);
        }
    }

    pub fn channel_event(&mut self, c: ChannelRaw) {
        match c.guild_id {
            None if matches!(c.kind, 1 | 3) => {
                self.add_dm(c);
                self.sort_dms();
            }
            Some(gid) => {
                let Some(g) = self.guilds.iter_mut().find(|g| g.id == gid) else {
                    return;
                };
                let perms = my_permissions(g.owner_id, self.me, gid, &g.roles, &g.my_roles, &c.permission_overwrites);
                let thread = matches!(c.kind, 10..=12);
                let visible = if thread {
                    c.parent_id.and_then(|p| self.channels.get(&p)).is_some_and(|p| p.visible)
                } else {
                    c.kind == 4 || perms & VIEW_CHANNEL != 0
                };
                if !g.channels.contains(&c.id) {
                    g.channels.push(c.id);
                }
                let last = self.channels.get(&c.id).map(|x| x.last_message_id).unwrap_or(0);
                self.channels.insert(
                    c.id,
                    Channel {
                        id: c.id,
                        kind: c.kind,
                        name: c.name,
                        position: c.position,
                        parent: c.parent_id,
                        guild: Some(gid),
                        last_message_id: c.last_message_id.unwrap_or(last),
                        visible,
                        read_only: !thread && perms & SEND_MESSAGES == 0,
                        slowmode: slowmode(c.rate_limit_per_user, perms),
                        muted: self.muted_channels.contains(&c.id),
                        dm_user: None,
                        recipients: Vec::new(),
                        topic: c.topic.filter(|t| !t.is_empty()).map(Box::from),
                    },
                );
                self.sort_guild(gid);
            }
            None => {}
        }
    }

    /// Mutes or unmutes a whole server, the same way the gateway's settings
    /// do, so its unread dot and the channel badges go quiet at once.
    pub fn set_guild_muted(&mut self, guild: u64, on: bool) {
        if on {
            self.muted_guilds.insert(guild);
        } else {
            self.muted_guilds.remove(&guild);
        }
        if let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild) {
            g.muted = on;
        }
    }

    /// Marks `message` and everything after it unread, and gives back how
    /// many of those mention me, which becomes the channel's badge.
    pub fn mark_unread(&mut self, channel: u64, message: u64) -> u32 {
        let mentions =
            self.messages.get(&channel).map_or(0, |l| l.iter().filter(|m| m.id >= message && self.mentions_me(m)).count() as u32);
        let r = self.read.entry(channel).or_default();
        r.last_read = message - 1;
        r.mentions = mentions;
        mentions
    }

    /// Takes one server's settings, from READY or from a change made on
    /// another device. The entry with no server holds the DM overrides.
    /// Discord always sends a server's settings whole, so a level that's
    /// missing means "back to the default", not "unchanged".
    pub fn apply_guild_settings(&mut self, gs: GuildSettingsRaw) {
        if let Some(g) = gs.guild_id {
            self.set_guild_muted(g, gs.muted);
            match gs.message_notifications.and_then(NotifyLevel::from_code) {
                Some(level) => self.notify.insert(g, level),
                None => self.notify.remove(&g),
            };
            // The overrides are the whole list too: a channel of this server
            // that's no longer on it was unmuted.
            let listed: HashSet<u64> = gs.channel_overrides.iter().map(|o| o.channel_id).collect();
            let unmuted: Vec<u64> =
                self.channels.values().filter(|c| c.guild == Some(g) && c.muted && !listed.contains(&c.id)).map(|c| c.id).collect();
            for c in unmuted {
                self.set_channel_muted(c, false);
            }
        }
        for o in gs.channel_overrides {
            self.set_channel_muted(o.channel_id, o.muted);
        }
    }

    /// Mutes or unmutes one channel or DM.
    pub fn set_channel_muted(&mut self, channel: u64, on: bool) {
        if on {
            self.muted_channels.insert(channel);
        } else {
            self.muted_channels.remove(&channel);
        }
        if let Some(c) = self.channels.get_mut(&channel) {
            c.muted = on;
        }
    }

    /// Marks the given channels read up to their newest message and clears
    /// their mentions. Gives back (channel, newest message) for each one that
    /// changed, which is what Discord's bulk acknowledge wants.
    pub fn mark_read(&mut self, channels: &[u64]) -> Vec<(u64, u64)> {
        let mut changed = Vec::new();
        for id in channels {
            let Some(last) = self.channels.get(id).filter(|c| c.is_text() && c.last_message_id != 0).map(|c| c.last_message_id) else {
                continue;
            };
            let r = self.read.entry(*id).or_default();
            if last > r.last_read || r.mentions > 0 {
                r.last_read = r.last_read.max(last);
                r.mentions = 0;
                changed.push((*id, last));
            }
        }
        changed
    }

    pub fn remove_channel(&mut self, id: u64) {
        if let Some(c) = self.channels.remove(&id) {
            match c.guild.and_then(|gid| self.guilds.iter_mut().find(|g| g.id == gid)) {
                Some(g) => g.channels.retain(|x| *x != id),
                None => self.dms.retain(|x| *x != id),
            }
        }
        self.messages.remove(&id);
    }

    pub fn remove_guild(&mut self, id: u64) {
        if let Some(pos) = self.guilds.iter().position(|g| g.id == id) {
            let g = self.guilds.remove(pos);
            for c in g.channels {
                self.channels.remove(&c);
                self.messages.remove(&c);
            }
        }
    }

    /// A person's shown name, or "Someone" for a user the gateway hasn't told us about.
    pub fn name(&self, user: u64) -> Arc<str> {
        self.users.get(&user).cloned().unwrap_or_else(|| "Someone".into())
    }

    pub fn mentions_me(&self, m: &Message) -> bool {
        if m.author_id == self.me {
            return false;
        }
        if m.mention_everyone || m.mention_ids.contains(&self.me) {
            return true;
        }
        let Some(gid) = self.channels.get(&m.channel_id).and_then(|c| c.guild) else {
            return false;
        };
        self.guilds.iter().find(|g| g.id == gid).is_some_and(|g| m.mention_roles.iter().any(|r| g.my_roles.contains(r)))
    }

    /// Title and text of a desktop notification for a new message, the way
    /// Discord words them: the sender, and where it was sent in a server.
    /// A message as one line of plain words, with mentions as @names: for
    /// notifications, pins, search results and the inbox.
    pub fn plain_text(&self, m: &Message) -> String {
        let guild = self.channels.get(&m.channel_id).and_then(|c| c.guild);
        self.resolve_mentions(&crate::markdown::plain(&m.content), guild)
            .into_iter()
            .map(|s| match s {
                Seg::Text(t) | Seg::Mention(t, ..) | Seg::Link(t) | Seg::Time(t) => t,
                Seg::Emoji(name, _) => format!(":{name}:"),
            })
            .collect()
    }

    pub fn notification(&self, m: &Message) -> (String, String) {
        let place = self.channels.get(&m.channel_id).and_then(|c| Some((c, self.guilds.iter().find(|g| Some(g.id) == c.guild)?)));
        let title = match place {
            Some((c, g)) => format!("{} (#{}, {})", m.author, c.name, g.name),
            None => m.author.to_string(),
        };
        let text = self.plain_text(m);
        let body = match (text.trim(), m.attachments.first()) {
            ("", Some(a)) if a.voice.is_some() => "Sent a voice message".to_owned(),
            ("", Some(a)) => format!("Sent {}", a.filename),
            (t, _) => t.chars().take(200).collect(),
        };
        (title, body)
    }

    pub fn is_unread(&self, c: &Channel) -> bool {
        if !c.is_text() || !c.visible || c.last_message_id == 0 {
            return false;
        }
        match self.read.get(&c.id) {
            Some(r) => c.last_message_id > r.last_read,
            None => c.guild.is_none(),
        }
    }

    pub fn mentions(&self, id: u64) -> u32 {
        self.read.get(&id).map(|r| r.mentions).unwrap_or(0)
    }

    pub fn guild_unread(&self, g: &Guild) -> (bool, u32) {
        let mut unread = false;
        let mut mentions = 0;
        for id in &g.channels {
            if let Some(c) = self.channels.get(id) {
                if !c.muted && !g.muted && self.is_unread(c) {
                    unread = true;
                }
                if c.visible {
                    mentions += self.mentions(*id);
                }
            }
        }
        (unread, mentions)
    }

    pub fn dm_unread(&self) -> u32 {
        self.dms.iter().map(|id| self.mentions(*id)).sum()
    }

    /// Marks a channel as being looked at, dropping messages of channels
    /// you left long ago.
    pub fn touch(&mut self, id: u64) {
        self.recent.retain(|x| *x != id);
        self.recent.push_front(id);
        while self.recent.len() > CACHED_CHANNELS {
            if let Some(old) = self.recent.pop_back() {
                self.messages.remove(&old);
            }
        }
    }

    /// Records a friend, block or request; type 0 (or unknown) forgets it.
    pub fn set_relation(&mut self, rel: RelationshipRaw) {
        if let Some(u) = &rel.user {
            self.learn_user(u);
        }
        match Relation::from_kind(rel.kind) {
            Some(r) => self.relations.insert(rel.id, r),
            None => self.relations.remove(&rel.id),
        };
    }

    pub fn status(&self, user: u64) -> &'static str {
        // Discord never sends our own presence back, so ours comes from the
        // status we picked. Invisible shows as offline, as others see it.
        if user == self.me {
            return match self.my_status.as_deref() {
                Some("idle") => "idle",
                Some("dnd") => "dnd",
                Some("invisible") => "offline",
                _ => "online",
            };
        }
        self.presence.get(&user).map_or("offline", |p| p.status)
    }

    /// Friends, then requests, by name: what the Friends page lists.
    pub fn people(&self, want: impl Fn(Relation) -> bool) -> Vec<u64> {
        let mut v: Vec<u64> = self.relations.iter().filter(|(_, r)| want(**r)).map(|(id, _)| *id).collect();
        v.sort_by_cached_key(|id| self.name(*id).to_lowercase());
        v
    }

    /// Remembers who someone is: name, picture and what they wear.
    pub fn learn_user(&mut self, u: &UserRaw) {
        if u.id == 0 {
            return;
        }
        self.users.insert(u.id, u.display().into());
        if let Some(a) = u.avatar_url() {
            self.avatars.insert(u.id, a);
        }
        self.set_look(u.id, u.look());
    }

    fn set_look(&mut self, id: u64, look: Look) {
        if look.is_empty() {
            self.looks.remove(&id);
        } else if self.looks.get(&id).is_none_or(|l| **l != look) {
            self.looks.insert(id, Arc::new(look));
        }
    }

    /// Takes what a message tells about its author: what they wear and, in a
    /// server, their roles.
    pub fn absorb(&mut self, m: &mut Message) {
        if let Some(look) = m.look.take() {
            self.set_look(m.author_id, look);
        }
        if let Some(roles) = m.member_roles.take()
            && let Some(gid) = self.channels.get(&m.channel_id).and_then(|c| c.guild)
            && let Some(g) = self.guilds.iter_mut().find(|g| g.id == gid)
        {
            g.learn_member(m.author_id, &roles);
        }
    }

    /// Name colour for someone in a server, if known and coloured.
    pub fn name_color(&self, guild: Option<u64>, user: u64) -> Option<u32> {
        let g = self.guilds.iter().find(|g| Some(g.id) == guild)?;
        g.member_colors.get(&user).copied().filter(|c| *c != 0)
    }

    pub fn knows_member(&self, guild: u64, user: u64) -> bool {
        self.guilds.iter().find(|g| g.id == guild).is_some_and(|g| g.member_colors.contains_key(&user))
    }

    /// Applies a GUILD_MEMBER_LIST_UPDATE. Members in it also teach us their
    /// names, role colours and presence, so the rest of the app shows them
    /// the same way the list does.
    pub fn apply_member_list(&mut self, raw: MemberListRaw) {
        let guild = raw.guild_id;
        for op in raw.ops {
            let mut rows: Vec<ListRow> = Vec::new();
            for item in op.items.into_iter().chain(op.item) {
                rows.extend(self.list_row(guild, item));
            }
            let list = self.member_list.entry(guild).or_default();
            match (op.op.as_str(), op.range, op.index) {
                ("SYNC", Some([from, to]), _) => {
                    // Clamped, so a range past what we hold (after rows
                    // were deleted) appends instead of panicking.
                    let from = from.min(list.len());
                    let to = (to + 1).min(list.len()).max(from);
                    list.splice(from..to, rows);
                }
                ("INSERT", _, Some(i)) => {
                    let i = i.min(list.len());
                    list.splice(i..i, rows);
                }
                ("UPDATE", _, Some(i)) => {
                    if let (Some(slot), Some(row)) = (list.get_mut(i), rows.pop()) {
                        *slot = row;
                    }
                }
                ("DELETE", _, Some(i)) if i < list.len() => {
                    list.remove(i);
                }
                // INVALIDATE: Discord stops updating a range we scrolled
                // away from. We ask for one range only, so nothing to drop.
                _ => {}
            }
        }
        // Members under a heading take its offline flag, so they can be
        // drawn faded without looking back up the list.
        if let Some(list) = self.member_list.get_mut(&guild) {
            let mut offline = false;
            for row in list.iter_mut() {
                match row {
                    ListRow::Heading { offline: o, .. } => offline = *o,
                    ListRow::Member { offline: o, .. } => *o = offline,
                }
            }
        }
    }

    fn list_row(&mut self, guild: u64, item: ListItemRaw) -> Option<ListRow> {
        if let Some(g) = item.group {
            let offline = g.id == "offline";
            let title: Arc<str> = match g.id.as_str() {
                "online" => "Online".into(),
                "offline" => "Offline".into(),
                id => id
                    .parse::<u64>()
                    .ok()
                    .and_then(|r| self.guilds.iter().find(|x| x.id == guild)?.role_names.get(&r).cloned())
                    .unwrap_or_else(|| "Members".into()),
            };
            return Some(ListRow::Heading { title, count: g.count, offline });
        }
        let m = item.member?;
        let u = m.user?;
        self.learn_user(&u);
        if let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild) {
            g.learn_member(u.id, &m.roles);
        }
        if let Some(p) = m.presence {
            self.presence.insert(u.id, p.into_presence());
        }
        Some(ListRow::Member { user: u.id, offline: false })
    }

    /// Records a voice state change (from READY, GUILD_CREATE, CALL_CREATE or VOICE_STATE_UPDATE).
    pub fn voice_state(&mut self, v: VoiceStateRaw) {
        if let Some(u) = v.member.as_ref().and_then(|m| m.user.as_ref()) {
            self.learn_user(u);
        }
        let scope = v.guild_id.unwrap_or(0);
        match v.channel_id {
            Some(channel) => {
                let streaming = v.self_stream.unwrap_or(false);
                let st = VoiceState { channel, muted: v.self_mute || v.mute, deafened: v.self_deaf || v.deaf, streaming };
                self.voice.insert((scope, v.user_id), st);
            }
            None => {
                self.voice.remove(&(scope, v.user_id));
            }
        }
    }

    /// Who's in a voice channel or DM call, by name.
    pub fn voice_members(&self, channel: u64) -> Vec<(u64, VoiceState)> {
        let mut v: Vec<(u64, VoiceState)> = self.voice.iter().filter(|(_, s)| s.channel == channel).map(|((_, u), s)| (*u, *s)).collect();
        v.sort_by_cached_key(|(u, _)| self.users.get(u).map(|n| n.to_lowercase()).unwrap_or_default());
        v
    }

    /// A batch of members from the gateway.
    pub fn add_members(&mut self, guild: u64, members: Vec<MemberRaw>) {
        for m in members {
            let Some(u) = m.user else { continue };
            self.learn_user(&u);
            if let Some(g) = self.guilds.iter_mut().find(|g| g.id == guild) {
                g.learn_member(u.id, &m.roles);
            }
        }
    }

    pub fn push_message(&mut self, mut m: Message) {
        self.absorb(&mut m);
        let cid = m.channel_id;
        if let Some(c) = self.channels.get_mut(&cid) {
            c.last_message_id = c.last_message_id.max(m.id);
        }
        if let Some(list) = self.messages.get_mut(&cid) {
            if let Some(n) = &m.nonce
                && let Some(p) = list.iter_mut().find(|x| x.pending.is_some() && x.nonce.as_deref() == Some(n))
            {
                *p = m;
                return;
            }
            if list.iter().any(|x| x.id == m.id) {
                return;
            }
            list.push_back(m);
            while list.len() > MAX_MESSAGES {
                list.pop_front();
            }
        }
    }

    pub fn find_message(&mut self, channel: u64, id: u64) -> Option<&mut Message> {
        self.messages.get_mut(&channel)?.iter_mut().find(|m| m.id == id)
    }

    /// Counts a reaction in or out. Our own reactions are shown the moment we
    /// click, so the gateway's echo of them must not count twice.
    pub fn reaction(&mut self, channel: u64, message: u64, emoji: &Emoji, user: u64, add: bool) {
        let mine = user == self.me;
        let Some(m) = self.find_message(channel, message) else {
            return;
        };
        match m.reactions.iter().position(|r| r.emoji == *emoji) {
            Some(i) => {
                let r = &mut m.reactions[i];
                if mine {
                    if r.me == add {
                        return;
                    }
                    r.me = add;
                }
                r.count = if add { r.count + 1 } else { r.count.saturating_sub(1) };
                if r.count == 0 {
                    m.reactions.remove(i);
                }
            }
            None if add => m.reactions.push(Reaction { emoji: emoji.clone(), count: 1, me: mine }),
            None => {}
        }
    }

    /// Someone else's vote from the gateway. Our own are skipped: they were
    /// counted when we clicked, and their echoes can arrive after we've
    /// already changed our mind (vote 1, then 2, then the echo of 1).
    pub fn poll_vote(&mut self, channel: u64, message: u64, answer: u32, user: u64, add: bool) {
        if user == self.me {
            return;
        }
        if let Some(p) = self.find_message(channel, message).and_then(|m| m.poll.as_mut()) {
            p.vote(answer, false, add);
        }
    }

    pub fn clear_reactions(&mut self, channel: u64, message: u64, emoji: Option<&Emoji>) {
        if let Some(m) = self.find_message(channel, message) {
            m.reactions.retain(|r| emoji.is_some_and(|e| r.emoji != *e));
        }
    }

    pub fn resolve_mentions(&self, text: &str, guild: Option<u64>) -> Vec<Seg> {
        segment(text, |kind, id| match kind {
            '@' => self.users.get(&id).map(|n| format!("@{n}")).unwrap_or_else(|| "@user".into()),
            '&' => guild
                .and_then(|g| self.guilds.iter().find(|x| x.id == g))
                .and_then(|g| g.role_names.get(&id))
                .map(|n| format!("@{n}"))
                .unwrap_or_else(|| "@role".into()),
            _ => self.channels.get(&id).map(|c| format!("#{}", c.name)).unwrap_or_else(|| "#channel".into()),
        })
    }
}

/// A piece of message text, for drawing.
#[derive(Debug, Clone, PartialEq)]
pub enum Seg {
    Text(String),
    /// A mention as drawn, with its kind ('@' person, '#' channel, '&'
    /// role) and id, so a click can open what it names.
    Mention(String, char, u64),
    Link(String),
    /// A `<t:unix:style>` timestamp, already written in local time.
    Time(String),
    /// A server's own emoji, `<:name:id>`, drawn as its picture in the line.
    Emoji(String, u64),
}

/// Writes the inside of a `<t:…>` tag ("1700000000" or "1700000000:R") the
/// way Discord does for each style letter, in the reader's own time zone.
/// `now` is passed in so relative times can be tested.
pub fn stamp<Tz: chrono::TimeZone>(inner: &str, now: chrono::DateTime<Tz>) -> Option<String>
where
    Tz::Offset: std::fmt::Display,
{
    let (secs, style) = inner.split_once(':').unwrap_or((inner, "f"));
    let at = chrono::DateTime::from_timestamp(secs.parse().ok()?, 0)?.with_timezone(&now.timezone());
    Some(match style {
        "t" => at.format("%H:%M").to_string(),
        "T" => at.format("%H:%M:%S").to_string(),
        "d" => at.format("%d/%m/%Y").to_string(),
        "D" => at.format("%-d %B %Y").to_string(),
        "F" => at.format("%A, %-d %B %Y %H:%M").to_string(),
        "R" => relative(at.signed_duration_since(&now).num_seconds()),
        _ => at.format("%-d %B %Y %H:%M").to_string(),
    })
}

/// "in 3 days", "5 minutes ago": the largest whole unit, as Discord words it.
fn relative(secs: i64) -> String {
    let n = secs.unsigned_abs();
    let (count, unit) = match n {
        0..60 => (n, "second"),
        60..3600 => (n / 60, "minute"),
        3600..86_400 => (n / 3600, "hour"),
        86_400..2_592_000 => (n / 86_400, "day"),
        2_592_000..31_536_000 => (n / 2_592_000, "month"),
        _ => (n / 31_536_000, "year"),
    };
    let words = if count == 1 { format!("{} {unit}", if unit == "hour" { "an" } else { "a" }) } else { format!("{count} {unit}s") };
    if secs < 0 { format!("{words} ago") } else { format!("in {words}") }
}

/// Splits message text into plain text, mentions (`<@id>`, `<@!id>`, `<@&id>`,
/// `<#id>`, custom emoji `<:name:id>`) and links.
pub fn segment(text: &str, name: impl Fn(char, u64) -> String) -> Vec<Seg> {
    let mut out = Vec::new();
    let mut buf = String::new();
    let mut rest = text;
    while !rest.is_empty() {
        if rest.starts_with('<')
            && let Some(end) = rest.find('>')
        {
            let inner = &rest[1..end];
            let seg = if let Some(id) = inner.strip_prefix("@&") {
                id.parse().ok().map(|id| Seg::Mention(name('&', id), '&', id))
            } else if let Some(id) = inner.strip_prefix("@!").or_else(|| inner.strip_prefix('@')) {
                id.parse().ok().map(|id| Seg::Mention(name('@', id), '@', id))
            } else if let Some(id) = inner.strip_prefix('#') {
                id.parse().ok().map(|id| Seg::Mention(name('#', id), '#', id))
            } else if let Some(e) = inner.strip_prefix(':').or_else(|| inner.strip_prefix("a:")) {
                e.split_once(':').and_then(|(n, id)| Some(Seg::Emoji(n.to_owned(), id.parse().ok()?)))
            } else if let Some(t) = inner.strip_prefix("t:") {
                stamp(t, chrono::Local::now()).map(Seg::Time)
            } else if inner.starts_with("http://") || inner.starts_with("https://") {
                Some(Seg::Link(inner.to_owned()))
            } else {
                None
            };
            if let Some(seg) = seg {
                if !buf.is_empty() {
                    out.push(Seg::Text(std::mem::take(&mut buf)));
                }
                out.push(seg);
                rest = &rest[end + 1..];
                continue;
            }
        }
        if rest.starts_with("https://") || rest.starts_with("http://") {
            let end = rest.find(|c: char| c.is_whitespace() || c == '<' || c == '>').unwrap_or(rest.len());
            if !buf.is_empty() {
                out.push(Seg::Text(std::mem::take(&mut buf)));
            }
            out.push(Seg::Link(rest[..end].to_owned()));
            rest = &rest[end..];
            continue;
        }
        let ch = rest.chars().next().unwrap_or(' ');
        buf.push(ch);
        rest = &rest[ch.len_utf8()..];
    }
    if !buf.is_empty() {
        out.push(Seg::Text(buf));
    }
    out
}

/// Reads a voice message's waveform (base64 of 0..255 loudness steps) back
/// into 0..1 levels for drawing.
pub fn waveform_levels(waveform: &str) -> Vec<f32> {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.decode(waveform).unwrap_or_default().into_iter().map(|b| b as f32 / 255.0).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_mentions_and_links() {
        let s = segment("hi <@12> see https://x.y/z and <#5> <:wave:99>!", |k, id| format!("{k}{id}"));
        assert_eq!(
            s,
            vec![
                Seg::Text("hi ".into()),
                Seg::Mention("@12".into(), '@', 12),
                Seg::Text(" see ".into()),
                Seg::Link("https://x.y/z".into()),
                Seg::Text(" and ".into()),
                Seg::Mention("#5".into(), '#', 5),
                Seg::Text(" ".into()),
                Seg::Emoji("wave".into(), 99),
                Seg::Text("!".into()),
            ]
        );
    }

    #[test]
    fn emoji_only_messages() {
        assert_eq!(only_emoji("<:wave:1> <a:dance:2>"), Some(vec![("wave".into(), 1), ("dance".into(), 2)]));
        assert_eq!(only_emoji("hi <:wave:1>"), None);
        assert_eq!(only_emoji(""), None);
        assert_eq!(custom_emoji("hi <:wave:1>, <@5> and <a:dance:2>! <:bad:x>").collect::<Vec<_>>(), [1, 2]);
    }

    #[test]
    fn view_permission() {
        let mut roles = HashMap::new();
        roles.insert(1, VIEW_CHANNEL); // @everyone, guild id 1
        roles.insert(7, 0);
        let deny_everyone = vec![OverwriteRaw { id: 1, kind: 0, allow: 0, deny: VIEW_CHANNEL }];
        assert!(my_permissions(9, 2, 1, &roles, &[], &deny_everyone) & VIEW_CHANNEL == 0);
        let allow_role = vec![
            OverwriteRaw { id: 1, kind: 0, allow: 0, deny: VIEW_CHANNEL },
            OverwriteRaw { id: 7, kind: 0, allow: VIEW_CHANNEL, deny: 0 },
        ];
        assert!(my_permissions(9, 2, 1, &roles, &[7], &allow_role) & VIEW_CHANNEL != 0);
        assert!(my_permissions(2, 2, 1, &roles, &[], &deny_everyone) & VIEW_CHANNEL != 0);
    }

    #[test]
    fn parses_ready_both_shapes() {
        let j = r#"{"session_id":"s","user":{"id":"2","username":"me"},
          "users":[{"id":"3","username":"bob","global_name":"Bob"}],
          "guilds":[{"id":"1","properties":{"name":"G","owner_id":"9"},
             "roles":[{"id":"1","permissions":"1024"}],
             "channels":[{"id":"10","type":0,"name":"general","position":0,"last_message_id":"50"},
                         {"id":"11","type":4,"name":"Cat","position":1}]}],
          "private_channels":[{"id":"20","type":1,"recipient_ids":["3"],"last_message_id":"60"}],
          "read_state":{"entries":[{"id":"10","last_message_id":"40","mention_count":2}],"version":1},
          "merged_members":[[{"user_id":"2","roles":[]}]]}"#;
        let r: ReadyRaw = serde_json::from_str(j).unwrap();
        let s = Store::from_ready(r);
        assert_eq!(s.guilds[0].name, "G");
        let c = &s.channels[&10];
        assert!(c.visible && s.is_unread(c));
        assert_eq!(s.mentions(10), 2);
        assert_eq!(s.channels[&20].name, "Bob");
    }

    #[test]
    fn full_size_pictures() {
        let a = |w, h, preview: &str| Attachment {
            filename: "p.png".into(),
            url: "u".into(),
            preview: Some(preview.into()),
            width: w,
            height: h,
            size: 0,
            voice: None,
            video: false,
        };
        let big = a(4000, 2000, &preview_url("https://m/p.png?ex=1", 4000, 2000));
        assert_eq!(big.full().as_deref(), Some("https://m/p.png?ex=1&format=webp&width=1920&height=960"));
        let small = a(300, 200, &preview_url("https://m/s.png", 300, 200));
        assert_eq!(small.full().as_deref(), Some("https://m/s.png?format=webp&width=300&height=200"));
        assert_eq!(a(160, 160, "https://cdn/stickers/1.png?size=160").full().as_deref(), Some("https://cdn/stickers/1.png?size=160"));
    }

    #[test]
    fn timestamps() {
        let now = chrono::DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        assert_eq!(stamp("1700000000:t", now).as_deref(), Some("22:13"));
        assert_eq!(stamp("1700000000", now).as_deref(), Some("14 November 2023 22:13"));
        assert_eq!(stamp("1700000000:F", now).as_deref(), Some("Tuesday, 14 November 2023 22:13"));
        assert_eq!(stamp("1700007200:R", now).as_deref(), Some("in 2 hours"));
        assert_eq!(stamp("1699999940:R", now).as_deref(), Some("a minute ago"));
        assert_eq!(stamp("1699654400:R", now).as_deref(), Some("4 days ago"));
        assert_eq!(stamp("soon", now), None);
        let s = segment("ends <t:1700000000:d>!", |_, _| String::new());
        assert!(matches!(&s[1], Seg::Time(_)));
    }

    #[test]
    fn rail_follows_folders() {
        // Three servers: 3 is new (not in the settings yet), 1 sits alone,
        // 2 is in a folder whose other server (4) we've left. An empty
        // folder disappears.
        let g = |id: u32| format!(r#"{{"id":"{id}","properties":{{"name":"G{id}","owner_id":"9"}},"roles":[],"channels":[]}}"#);
        let j = format!(
            r#"{{"session_id":"s","user":{{"id":"2","username":"me"}},"guilds":[{},{},{}],
              "user_settings":{{"guild_folders":[{{"id":null,"guild_ids":["1"]}},
                 {{"id":77,"name":"Work","color":3447003,"guild_ids":["2","4"]}},{{"id":"78","guild_ids":["5"]}}]}}}}"#,
            g(1),
            g(2),
            g(3)
        );
        let s = Store::from_ready(serde_json::from_str(&j).unwrap());
        let shape: Vec<String> = s
            .rail()
            .iter()
            .map(|e| match e {
                RailEntry::Guild(g) => g.id.to_string(),
                RailEntry::Folder(f, gs) => format!("{}:{:?}", f.id, gs.iter().map(|g| g.id).collect::<Vec<_>>()),
            })
            .collect();
        assert_eq!(shape, ["3", "1", "77:[2]"]);
        assert_eq!(s.folders[1].name.as_deref(), Some("Work"));
    }

    #[test]
    fn member_list_follows_sync_insert_update_delete() {
        let mut store = Store::default();
        let row = |json: &str| -> MemberListRaw { serde_json::from_str(json).unwrap() };
        let member = |id: u32, status: &str| {
            format!(
                r#"{{"member":{{"user":{{"id":"{id}","username":"u{id}"}},"roles":[],"presence":{{"status":"{status}","activities":[]}}}}}}"#
            )
        };
        let sync = format!(
            r#"{{"guild_id":"9","ops":[{{"op":"SYNC","range":[0,99],"items":[{{"group":{{"id":"online","count":2}}}},{},{},{{"group":{{"id":"offline","count":1}}}},{}]}}]}}"#,
            member(1, "online"),
            member(2, "idle"),
            member(3, "offline")
        );
        store.apply_member_list(row(&sync));
        let list = &store.member_list[&9];
        assert_eq!(list.len(), 5);
        assert_eq!(list[4], ListRow::Member { user: 3, offline: true });
        assert_eq!(store.status(2), "idle");
        assert_eq!(&*store.users[&1], "u1");

        let ops = format!(
            r#"{{"guild_id":"9","ops":[{{"op":"DELETE","index":2}},{{"op":"INSERT","index":3,"item":{}}},{{"op":"UPDATE","index":0,"item":{{"group":{{"id":"online","count":1}}}}}}]}}"#,
            member(4, "offline")
        );
        store.apply_member_list(row(&ops));
        let list = &store.member_list[&9];
        let users: Vec<u64> = list.iter().filter_map(|r| if let ListRow::Member { user, .. } = r { Some(*user) } else { None }).collect();
        assert_eq!(users, [1, 4, 3]);
        assert_eq!(list[0], ListRow::Heading { title: "Online".into(), count: 1, offline: false });
    }
}
