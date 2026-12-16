//! The window: login screen, server rail, channel list, messages, composer.

use std::collections::{HashMap, HashSet, VecDeque};

use iced::widget::{Id, operation};
use iced::widget::{Space, button, column, container, image, mouse_area, row, scrollable, text, text_input};
use iced::{Alignment, Background, Border, Color, Element, Font, Length, Padding, Subscription, Task, Theme, font};

use crate::gateway::{self, Event, Status};
use crate::model::{self, Message as Msg, Seg, Store};
use crate::net;
use crate::qr_login;

mod background;
mod chat;
mod complete;
#[cfg(all(test, target_os = "linux"))]
mod e2e;
mod forum;
mod gifs;
mod home;
mod jump;
mod keys;
mod menu;
mod popout;
mod ptt;
mod switcher;
mod theme;
mod ui;
mod viewer;
use background::{Running, WindowMsg};
use chat::{Chat, ChatMsg};
use home::{Home, HomeMsg};
use theme::*;
use ui::{Ui, UiMsg};

pub const BOLD: Font = Font { weight: font::Weight::Bold, ..Font::with_name("Noto Sans") };

pub fn theme(_: &App) -> Theme {
    Theme::custom(
        "rusdcord".to_string(),
        iced::theme::Palette { background: BG, text: TEXT, primary: ACCENT, success: GREEN, warning: IDLE, danger: RED },
    )
}

// ---------- image cache ----------

/// Bytes of decoded RGBA kept in memory. Past this the oldest go: they come back
/// from the media proxy, already shrunk, if you scroll to them again, which is
/// cheaper than holding a long chat's pictures in RAM.
const IMAGE_BUDGET: usize = 16 * 1024 * 1024;
/// Pictures load for this many of the newest messages, plus what you scroll to.
const IMAGE_WINDOW: usize = 20;
/// Discord's message length limit without Nitro.
const MAX_MESSAGE: usize = 2000;
/// Size of the white square that holds the QR code on the login screen.
const QR_SIDE: f32 = 176.0;

enum Img {
    Loading,
    Ready(image::Handle, usize),
    /// An animated picture's frames, kept beside its still first frame.
    Anim(std::sync::Arc<crate::anim::Anim>),
    Failed,
}

impl Img {
    fn loaded(r: Result<image::Handle, String>) -> Img {
        match r {
            // net decodes every picture to RGBA, so the size is known exactly.
            Ok(h @ image::Handle::Rgba { width, height, .. }) => {
                let n = width as usize * height as usize * 4;
                Img::Ready(h, n)
            }
            Ok(h) => Img::Ready(h, 0),
            Err(_) => Img::Failed,
        }
    }

    /// Bytes of pixels held, for the memory budget.
    fn weight(&self) -> usize {
        match self {
            Img::Ready(_, n) => *n,
            Img::Anim(a) => a.bytes,
            _ => 0,
        }
    }
}

/// When animated profile pictures and decorations play.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnimMode {
    /// While the pointer is over that person's message or row, like Discord.
    Hover,
    Always,
    Off,
}

#[derive(Default)]
struct Images {
    map: HashMap<String, Img>,
    order: VecDeque<String>,
    bytes: usize,
}

impl Images {
    fn get(&self, url: &str) -> Option<&Img> {
        self.map.get(url)
    }

    fn insert(&mut self, url: String, img: Img) {
        self.bytes += img.weight();
        if let Some(old) = self.map.insert(url.clone(), img) {
            self.bytes -= old.weight();
        }
        self.order.retain(|u| *u != url);
        self.order.push_back(url);
        let mut freed = false;
        while self.bytes > IMAGE_BUDGET {
            let Some(old) = self.order.pop_front() else {
                break;
            };
            freed |= self.evict(&old);
        }
        if freed {
            rusdcord_discord::mem::trim_heap();
        }
    }

    fn evict(&mut self, url: &str) -> bool {
        let Some(img) = self.map.remove(url) else {
            return false;
        };
        self.bytes -= img.weight();
        true
    }

    /// Forgets pictures not in `keep` once over half the budget.
    fn prune(&mut self, keep: &HashSet<&str>) {
        if self.bytes < IMAGE_BUDGET / 2 {
            return;
        }
        let gone: Vec<String> = self.order.iter().filter(|u| !keep.contains(u.as_str())).cloned().collect();
        for u in &gone {
            self.evict(u);
        }
        self.order.retain(|u| keep.contains(u.as_str()));
        if !gone.is_empty() {
            rusdcord_discord::mem::trim_heap();
        }
    }
}

// ---------- state ----------

#[derive(Default)]
struct Login {
    token: String,
    email: String,
    password: String,
    code: String,
    ticket: Option<String>,
    busy: bool,
    error: Option<String>,
    qr: Qr,
    /// Bumped to start a fresh QR session.
    qr_round: u32,
    /// The painted background; dropped with the rest of this struct at login.
    backdrop: Option<image::Handle>,
}

#[derive(Default)]
enum Qr {
    #[default]
    Waiting,
    Code(image::Handle),
    Scanned(String),
    Ended(String),
}

/// A screen share connection: our own (Go Live) or one we watch.
struct StreamSession {
    key: String,
    /// Whose screen it is.
    user: u64,
    /// The voice channel it belongs to.
    channel: u64,
    /// The stream's voice server, from STREAM_CREATE.
    rtc_server: Option<u64>,
    /// (token, endpoint) from STREAM_SERVER_UPDATE.
    server: Option<(String, Option<String>)>,
    /// Our capture, waiting for the connection (our own share only).
    capture: Option<crate::video::capture::Capture>,
    call: Option<crate::voice::Call>,
    connected: Option<bool>,
    problem: Option<String>,
    /// (width, height, frames per second) of our own share.
    size: Option<(usize, usize, f32)>,
}

/// A started screen capture, passed from the picker back to the UI.
#[derive(Clone)]
pub struct Picked(std::sync::Arc<std::sync::Mutex<Option<crate::video::capture::Capture>>>);

impl std::fmt::Debug for Picked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Picked")
    }
}

/// The call we're in or joining.
struct VoiceSession {
    guild: Option<u64>,
    channel: u64,
    /// Our gateway session, once Discord confirms we're in the channel.
    session: Option<String>,
    /// (guild or DM channel id, token, endpoint) from VOICE_SERVER_UPDATE.
    server: Option<(u64, String, Option<String>)>,
    call: Option<crate::voice::Call>,
    controls: std::sync::Arc<crate::voice::Controls>,
    /// None while connecting; Some(e2ee) once audio flows.
    connected: Option<bool>,
    problem: Option<String>,
}

pub struct App {
    token: Option<String>,
    login: Login,
    store: Option<Store>,
    status: Status,
    guild: Option<u64>,
    channel: Option<u64>,
    composer: String,
    loading: HashSet<u64>,
    no_more: HashSet<u64>,
    errors: HashMap<u64, String>,
    images: Images,
    /// Profile pictures (64 px), avatar decorations, server tag badges and nameplates.
    faces: Images,
    /// (guild, user) pairs whose roles we already asked the gateway for.
    asked_members: HashSet<(u64, u64)>,
    /// How many of the newest messages in the open channel get their pictures loaded.
    img_window: usize,
    /// Scrolled well up from the newest messages, so the "Jump To Present"
    /// bar shows over the message box.
    reading_old: bool,
    /// The typed message is over Discord's limit; offer to send it as a file.
    too_long: bool,
    /// A copied picture waiting to go out with the next message.
    pasted: Option<crate::paste::Pasted>,
    paste_error: Option<String>,
    settings_open: bool,
    /// The see-through choice saved for the next start.
    see_through_next: bool,
    anim_mode: AnimMode,
    /// The person whose message or row the pointer is over.
    hovered: Option<u64>,
    /// The modifier keys held: Alt+click marks a message unread and
    /// Shift+delete skips the question, as in Discord.
    keys: iced::keyboard::Modifiers,
    focused: bool,
    /// Animated pictures of people on screen: (user, animated URL).
    anim_shown: Vec<(u64, String)>,
    anim_clock: std::time::Instant,
    /// Milliseconds on the animation clock at the last tick.
    anim_ms: u64,
    nonce: u64,
    scroll: Id,
    input: Id,
    voice: Option<VoiceSession>,
    /// Mute and deafen, kept between calls like Discord does.
    self_mute: bool,
    self_deaf: bool,
    /// People talking right now in our call.
    speaking: HashSet<u64>,
    /// DM calls ringing, by channel: who is being rung.
    ringing: HashMap<u64, Vec<u64>>,
    /// Why the last call ended, shown until the next one.
    voice_note: Option<String>,
    sharing: Option<StreamSession>,
    watching: Option<StreamSession>,
    /// The newest picture of the stream we watch.
    stream_picture: Option<(image::Handle, u32, u32)>,
    /// The screen picker is open.
    picking: bool,
    /// Why the last screen share ended (or couldn't start).
    stream_note: Option<String>,
    /// The Discord-like parts: status, settings pages, call screen, uploads, Quests.
    ui: Ui,
    chat: Chat,
    home: Home,
    /// What's typed in the Quick Switcher (Ctrl+K), while it's open.
    switcher: Option<String>,
    /// The right-click menu that's open, if any.
    menu: Option<menu::Menu>,
    /// The GIF picker, while open.
    gifs: Option<gifs::Gifs>,
    viewer: Option<viewer::Viewer>,
    forum: Option<forum::Forum>,
    /// Suggestions picked while writing the message in the box.
    picked: Vec<complete::Suggestion>,
    /// What was left unsent in each channel, kept while the app runs, as
    /// Discord does when you switch away mid-sentence.
    drafts: HashMap<u64, (String, Vec<complete::Suggestion>)>,
    /// A message picked to forward, (its channel, its id), while the
    /// switcher asks where to.
    forwarding: Option<(u64, u64)>,
    /// A jump to a message waiting for its page to load.
    jump: Option<jump::Jump>,
    /// The message just jumped to and when, so it can light up and fade.
    flash: Option<(u64, std::time::Instant)>,
    /// The open channel was just marked unread by hand: don't mark it read
    /// again until it's left.
    held_unread: Option<u64>,
    /// Files on their way up, by the message's nonce: Discord's upload bar
    /// and its cancel button.
    uploads: HashMap<String, Uploading>,
    /// The profile card opened from a name or picture.
    popout: Option<popout::Popout>,
    /// The ringtone's stop flag and when it started, while a call rings.
    ringtone: Option<(std::sync::Arc<std::sync::atomic::AtomicBool>, std::time::Instant)>,
    /// The window and the tray icon.
    bg: Running,
}

#[derive(Debug, Clone)]
pub enum Message {
    Window(WindowMsg),
    TokenChanged(String),
    EmailChanged(String),
    PasswordChanged(String),
    CodeChanged(String),
    LoginToken,
    LoginBack,
    LoginPassword,
    LoginMfa,
    LoginResult(Result<(Option<String>, Option<String>), String>),
    QrLogin(qr_login::Event),
    QrRetry,
    Gateway(Event),
    SelectGuild(Option<u64>),
    SelectChannel(u64),
    Loaded {
        channel: u64,
        older: bool,
        result: Result<Vec<Msg>, String>,
    },
    LoadOlder,
    /// Back down to the newest messages.
    JumpToPresent,
    /// Opens a person's card, (user, the server it's opened in), or closes it.
    Popout(Option<(u64, Option<u64>)>),
    Scrolled(scrollable::Viewport),
    Composer(String),
    Send,
    UploadLong,
    CancelLong,
    /// Ctrl+V anywhere: look for a picture on the clipboard.
    PasteKey,
    PasteRead(Result<Option<crate::paste::Pasted>, String>),
    PasteRemove,
    Backdrop(image::Handle),
    ToggleSettings,
    SetSeeThrough(bool),
    SetAnimMode(AnimMode),
    /// The pointer went over (Some) or left (None) a person's message or row.
    Hover(u64, bool),
    Focus(bool),
    AnimTick,
    AnimLoaded(String, Result<std::sync::Arc<crate::anim::Anim>, String>),
    Sent {
        channel: u64,
        nonce: String,
        result: Result<(), String>,
    },
    /// Stops an upload and drops its dimmed message, by nonce.
    CancelUpload(String),
    ImageLoaded(String, Result<image::Handle, String>),
    FaceLoaded(String, Result<image::Handle, String>),
    /// A decoration, badge or nameplate picture.
    ExtraLoaded(String, Result<image::Handle, String>),
    Open(String),
    Logout,
    Done,
    JoinVoice(u64),
    /// Up arrow in an empty message box: edit our last message, as in Discord.
    EditLast,
    /// Open a thread seen under a message: (thread, parent channel, name).
    OpenThread(u64, u64, String),
    /// Start a call in a DM: join it, then ring the others.
    StartCall(u64),
    LeaveVoice,
    ToggleMute,
    /// The keyboard's modifier keys changed.
    Held(iced::keyboard::Modifiers),
    ToggleDeafen,
    /// Don't take a ringing DM call.
    DeclineCall(u64),
    /// Open the screen picker and Go Live in our voice channel.
    ShareScreen,
    CaptureReady(Result<Picked, String>),
    StopSharing,
    /// Watch someone's screen share: (voice channel, user).
    Watch(u64, u64),
    StopWatching,
    Voice(crate::voice::VoiceEvent),
    /// A server picture: (round, rounded square).
    GuildIconLoaded(String, Result<(image::Handle, image::Handle), String>),
    Ui(UiMsg),
    Chat(ChatMsg),
    Home(HomeMsg),
    Switch(switcher::SwitchMsg),
    Keys(keys::KeyMsg),
    Menu(menu::MenuMsg),
    Gifs(gifs::GifMsg),
    View(viewer::ViewMsg),
    Forum(forum::ForumMsg),
    /// Take a suggestion while typing; None is Tab, which takes the first.
    Complete(Option<complete::Suggestion>),
    /// Swallows a press so it doesn't reach what lies under it.
    Ignore,
    /// Go to a message: (channel, message).
    Jump(u64, u64),
}

fn settings_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("rusdcord").join("settings"))
}

/// See-through window, read once at start: the window can only be made
/// transparent when it opens, so a change applies on the next start.
pub fn see_through() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        if let Some(v) = std::env::var_os("RUSDCORD_SEE_THROUGH") {
            return v == "1";
        }
        match setting("see_through").as_deref() {
            Some(v) => v == "1",
            // On by default on Linux, where Wayland compositors blend it well.
            None => cfg!(target_os = "linux"),
        }
    })
}

fn save_see_through(on: bool) {
    save_setting("see_through", if on { "1" } else { "0" });
}

/// One `key=value` line of the settings file.
/// The window and keyboard events the app reacts to wherever focus is. It
/// runs for every event, so the frequent ones (pointer moves) are handled
/// here without sending a message.
fn listen(ev: iced::Event) -> Option<Message> {
    match ev {
        iced::Event::Window(iced::window::Event::Rescaled(f)) => {
            crate::voice::set_scale_factor(f);
            None
        }
        iced::Event::Window(iced::window::Event::FileDropped(path)) => Some(Message::Ui(UiMsg::Dropped(path))),
        iced::Event::Mouse(iced::mouse::Event::CursorMoved { position }) => {
            menu::track_cursor(position);
            None
        }
        iced::Event::Window(iced::window::Event::Resized(size)) => {
            menu::track_window(size);
            None
        }
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Escape),
            modifiers,
            ..
        }) if !modifiers.shift() => Some(Message::Ui(UiMsg::Escape)),
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::ArrowUp),
            modifiers,
            ..
        }) if modifiers.is_empty() => Some(Message::EditLast),
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed {
            key: iced::keyboard::Key::Named(iced::keyboard::key::Named::Tab),
            modifiers,
            ..
        }) if modifiers.is_empty() => Some(Message::Complete(None)),
        iced::Event::Keyboard(iced::keyboard::Event::ModifiersChanged(m)) => Some(Message::Held(m)),
        iced::Event::Window(iced::window::Event::Focused) => Some(Message::Focus(true)),
        iced::Event::Window(iced::window::Event::Unfocused) => {
            // A key held when the window lost focus never sends its release here.
            crate::voice::gate::set_held(false);
            Some(Message::Focus(false))
        }
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key: iced::keyboard::Key::Character(c), modifiers, .. })
            if modifiers.command() && !modifiers.shift() && c.eq_ignore_ascii_case("v") =>
        {
            Some(Message::PasteKey)
        }
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key: iced::keyboard::Key::Character(c), modifiers, .. })
            if modifiers.command() && c.eq_ignore_ascii_case("k") =>
        {
            Some(Message::Switch(switcher::SwitchMsg::Toggle))
        }
        iced::Event::Keyboard(iced::keyboard::Event::KeyPressed { key, modifiers, .. }) => shortcut(&key, modifiers),
        _ => None,
    }
}

/// Discord's other shortcuts, with the keys it uses for them.
fn shortcut(key: &iced::keyboard::Key, m: iced::keyboard::Modifiers) -> Option<Message> {
    use iced::keyboard::{Key, key::Named};
    let step = match key {
        Key::Named(Named::ArrowUp) => -1,
        Key::Named(Named::ArrowDown) => 1,
        _ => 0,
    };
    if step != 0 {
        return match (m.command(), m.alt(), m.shift()) {
            (false, true, false) => Some(Message::Keys(keys::KeyMsg::Channel(step))),
            (false, true, true) => Some(Message::Keys(keys::KeyMsg::Unread(step))),
            (true, true, false) => Some(Message::Keys(keys::KeyMsg::Server(step))),
            _ => None,
        };
    }
    if matches!(key, Key::Named(Named::Escape)) && m.shift() {
        return Some(Message::Keys(keys::KeyMsg::MarkServerRead));
    }
    let Key::Character(c) = key else { return None };
    match (m.command(), m.shift(), c.to_lowercase().as_str()) {
        (true, _, "/") => Some(Message::Keys(keys::KeyMsg::Help)),
        (true, true, "m") => Some(Message::ToggleMute),
        (true, true, "d") => Some(Message::ToggleDeafen),
        (true, false, "e") => Some(Message::Home(HomeMsg::ToggleEmoji)),
        (true, false, "g") => Some(Message::Gifs(gifs::GifMsg::Toggle)),
        // The rest are Discord's own: inbox, pins, member list, upload.
        (true, false, "i") => Some(Message::Home(HomeMsg::ToggleInbox)),
        (true, false, "p") => Some(Message::Home(HomeMsg::TogglePins)),
        (true, false, "u") => Some(Message::Home(HomeMsg::ToggleMembers)),
        (true, true, "u") => Some(Message::Ui(ui::UiMsg::PickFiles)),
        _ => None,
    }
}

fn setting(key: &str) -> Option<String> {
    let text = std::fs::read_to_string(settings_path()?).ok()?;
    text.lines().find_map(|l| l.trim().strip_prefix(key)?.strip_prefix('=').map(str::to_owned))
}

fn save_setting(key: &str, value: &str) {
    let Some(p) = settings_path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let old = std::fs::read_to_string(&p).unwrap_or_default();
    let mut out: String = old.lines().filter(|l| l.split('=').next() != Some(key)).map(|l| format!("{l}\n")).collect();
    out.push_str(&format!("{key}={value}\n"));
    let _ = std::fs::write(p, out);
}

fn load_anim_mode() -> AnimMode {
    // The variable wins over the saved choice so tests and screenshots don't
    // depend on what someone picked in settings.
    match std::env::var("RUSDCORD_ANIMATE").ok().or_else(|| setting("animate")).as_deref() {
        Some("always") => AnimMode::Always,
        Some("off") => AnimMode::Off,
        _ => AnimMode::Hover,
    }
}

/// How opaque the big surfaces are: fully, or a little see-through so a
/// compositor's blur (Hyprland, KDE) shows behind them.
fn surface(c: Color) -> Color {
    if see_through() { Color { a: ui::opacity(), ..c } } else { c }
}

fn paint_backdrop() -> Task<Message> {
    let alpha = if see_through() { 0.88 } else { 1.0 };
    Task::perform(async move { tokio::task::spawn_blocking(move || crate::backdrop::paint(alpha)).await.ok() }, |px| match px {
        Some(px) => Message::Backdrop(image::Handle::from_rgba(crate::backdrop::WIDTH, crate::backdrop::HEIGHT, px)),
        None => Message::Done,
    })
}

fn token_path() -> Option<std::path::PathBuf> {
    Some(dirs::config_dir()?.join("rusdcord").join("token"))
}

fn load_token() -> Option<String> {
    if let Ok(t) = std::env::var("RUSDCORD_TOKEN")
        && !t.trim().is_empty()
    {
        return Some(t);
    }
    let t = std::fs::read_to_string(token_path()?).ok()?;
    let t = t.trim().to_owned();
    (!t.is_empty()).then_some(t)
}

fn save_token(t: &str) {
    rusdcord_discord::cache::set_account(Some(t));
    let Some(p) = token_path() else { return };
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(&p, t);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600));
    }
}

/// Forgets the account: its token and the messages cached for it.
fn delete_token() {
    rusdcord_discord::cache::clear();
    rusdcord_discord::cache::set_account(None);
    if let Some(p) = token_path() {
        let _ = std::fs::remove_file(p);
    }
}

impl App {
    pub fn new() -> (Self, Task<Message>) {
        let app = App {
            token: load_token(),
            login: Login::default(),
            store: None,
            status: Status::Connecting,
            guild: None,
            channel: None,
            composer: String::new(),
            loading: HashSet::new(),
            no_more: HashSet::new(),
            errors: HashMap::new(),
            images: Images::default(),
            faces: Images::default(),
            asked_members: HashSet::new(),
            img_window: IMAGE_WINDOW,
            reading_old: false,
            too_long: false,
            pasted: None,
            paste_error: None,
            settings_open: false,
            see_through_next: see_through(),
            anim_mode: load_anim_mode(),
            hovered: None,
            keys: iced::keyboard::Modifiers::empty(),
            focused: true,
            anim_shown: Vec::new(),
            anim_clock: std::time::Instant::now(),
            anim_ms: 0,
            nonce: 0,
            scroll: Id::unique(),
            input: Id::unique(),
            voice: None,
            self_mute: false,
            self_deaf: false,
            speaking: HashSet::new(),
            ringing: HashMap::new(),
            voice_note: None,
            sharing: None,
            watching: None,
            stream_picture: None,
            picking: false,
            stream_note: None,
            ui: Ui::load(),
            chat: Chat::default(),
            home: Home::default(),
            switcher: None,
            menu: None,
            gifs: None,
            viewer: None,
            forum: None,
            picked: Vec::new(),
            drafts: HashMap::new(),
            forwarding: None,
            jump: None,
            flash: None,
            held_unread: None,
            uploads: HashMap::new(),
            popout: None,
            ringtone: None,
            bg: Running::load(),
        };
        let mut app = app;
        let backdrop = if app.token.is_none() { paint_backdrop() } else { Task::none() };
        // Show the servers and DMs from last time at once; the gateway's
        // READY replaces them a moment later.
        rusdcord_discord::cache::set_account(app.token.as_deref());
        let cached = match app.token.is_some().then(rusdcord_discord::cache::load_ready).flatten() {
            Some(store) => app.update(Message::Gateway(Event::Ready(std::sync::Arc::new(std::sync::Mutex::new(Some(store)))))),
            None => Task::none(),
        };
        // Started at login: wait in the tray. Only once signed in, though;
        // the sign-in screen needs a window.
        let minimized = app.token.is_some() && std::env::args().any(|a| a == crate::autostart::MINIMIZED);
        let window = if minimized { Task::none() } else { background::open_window() };
        (app, Task::batch([window, backdrop, cached]))
    }

    pub fn title(&self) -> String {
        let unread = self.store.as_ref().map(|s| s.dm_unread() + s.guilds.iter().map(|g| s.guild_unread(g).1).sum::<u32>()).unwrap_or(0);
        if unread > 0 { format!("({unread}) rusdcord") } else { "rusdcord".into() }
    }

    pub fn subscription(&self) -> Subscription<Message> {
        Subscription::batch([
            self.session_subscription(),
            iced::window::close_requests().map(|id| Message::Window(WindowMsg::CloseRequested(id))),
            iced::window::close_events().map(|id| Message::Window(WindowMsg::Closed(id))),
            Subscription::run(crate::tray::events).map(|e| Message::Window(WindowMsg::Tray(e))),
        ])
    }

    /// What runs while signed in (the gateway, calls, timers), or the QR
    /// login while not.
    fn session_subscription(&self) -> Subscription<Message> {
        match &self.token {
            Some(t) => Subscription::batch([
                Subscription::run_with(t.clone(), |t| {
                    let t = t.clone();
                    iced::stream::channel(64, async move |out| gateway::run(t, out).await)
                })
                .map(Message::Gateway),
                Subscription::run(|| iced::stream::channel(64, crate::voice::events)).map(Message::Voice),
                // Animated pictures: a 30 fps clock, only while one plays.
                if self.animating() || self.flash.is_some_and(|(_, at)| at.elapsed() < jump::FLASH) {
                    iced::time::every(std::time::Duration::from_millis(33)).map(|_| Message::AnimTick)
                } else {
                    Subscription::none()
                },
                // The upload bar, only while something is going up.
                if self.uploads.is_empty() {
                    Subscription::none()
                } else {
                    iced::time::every(std::time::Duration::from_millis(100)).map(|_| Message::Done)
                },
                // The call screen's breathing ring, only while a call rings.
                if self.ringtone.is_some() {
                    iced::time::every(std::time::Duration::from_millis(50)).map(|_| Message::Done)
                } else {
                    Subscription::none()
                },
                // The recording timer, a playing voice message's progress,
                // and the mic meter in Voice settings during a call.
                if self.ui.ticking() || (self.settings_open && self.ui.page == ui::Page::Voice && self.voice.is_some()) {
                    iced::time::every(std::time::Duration::from_millis(100)).map(|_| Message::Ui(UiMsg::Tick))
                } else {
                    Subscription::none()
                },
                // Typing notes expire after a few seconds.
                if self.chat.ticking() {
                    iced::time::every(std::time::Duration::from_secs(1)).map(|_| Message::Chat(ChatMsg::TypingTick))
                } else {
                    Subscription::none()
                },
                iced::event::listen_with(|ev, _, _| {
                    if let iced::Event::Keyboard(k) = &ev
                        && let Some(m) = ptt::on_key(k)
                    {
                        return Some(m);
                    }
                    listen(ev)
                }),
            ]),
            // The QR code lives only while the login screen is up and no code has ended.
            None if !matches!(self.login.qr, Qr::Ended(_)) => {
                Subscription::run_with(self.login.qr_round, |_| iced::stream::channel(8, async move |out| qr_login::run(out).await))
                    .map(Message::QrLogin)
            }
            None => Subscription::none(),
        }
    }

    fn tok(&self) -> String {
        self.token.clone().unwrap_or_default()
    }

    pub fn update(&mut self, message: Message) -> Task<Message> {
        let tick = matches!(message, Message::AnimTick);
        let task = self.handle(message);
        self.sync_ringtone();
        if !tick {
            self.sync_tray();
        }
        task
    }

    /// Starts the ringtone when a call starts ringing for us and stops it
    /// once nothing rings any more (answered, declined or hung up).
    fn sync_ringtone(&mut self) {
        let ringing = self.ringing.keys().any(|c| self.voice.as_ref().is_none_or(|v| v.channel != *c));
        match (&self.ringtone, ringing) {
            (None, true) => self.ringtone = Some((crate::sounds::ring(), std::time::Instant::now())),
            (Some((stop, _)), false) => {
                stop.store(true, std::sync::atomic::Ordering::Relaxed);
                self.ringtone = None;
            }
            _ => {}
        }
    }

    /// 0..1, rising and falling about once a second while a call rings; the
    /// call screen's ring breathes with it.
    pub(super) fn ring_phase(&self) -> f32 {
        let secs = self.ringtone.as_ref().map_or(0.0, |(_, t)| t.elapsed().as_secs_f32());
        0.5 - 0.5 * (secs * std::f32::consts::TAU).cos()
    }

    fn handle(&mut self, message: Message) -> Task<Message> {
        match message {
            Message::TokenChanged(s) => self.login.token = s,
            Message::EmailChanged(s) => self.login.email = s,
            Message::PasswordChanged(s) => self.login.password = s,
            Message::CodeChanged(s) => self.login.code = s,
            Message::LoginBack => {
                self.login.ticket = None;
                self.login.code.clear();
                self.login.error = None;
            }
            Message::LoginToken => {
                let t = self.login.token.trim().trim_matches('"').to_owned();
                if !t.is_empty() {
                    save_token(&t);
                    self.token = Some(t);
                    self.login = Login::default();
                    self.status = Status::Connecting;
                }
            }
            Message::LoginPassword => {
                if self.login.email.is_empty() || self.login.password.is_empty() {
                    return Task::none();
                }
                self.login.busy = true;
                self.login.error = None;
                let (e, p) = (self.login.email.clone(), self.login.password.clone());
                return Task::perform(net::login(e, p), |r| {
                    Message::LoginResult(r.map(|x| match x {
                        net::LoginResult::Token(t) => (Some(t), None),
                        net::LoginResult::Mfa(ticket) => (None, Some(ticket)),
                    }))
                });
            }
            Message::LoginMfa => {
                let Some(ticket) = self.login.ticket.clone() else {
                    return Task::none();
                };
                self.login.busy = true;
                let code = self.login.code.trim().replace(' ', "");
                return Task::perform(net::login_mfa(ticket, code), |r| Message::LoginResult(r.map(|t| (Some(t), None))));
            }
            Message::QrLogin(ev) => match ev {
                qr_login::Event::Code(h) => self.login.qr = Qr::Code(h),
                qr_login::Event::Scanned(name) => self.login.qr = Qr::Scanned(name),
                qr_login::Event::Ended(why) => self.login.qr = Qr::Ended(why),
                qr_login::Event::Token(t) => {
                    save_token(&t);
                    self.token = Some(t);
                    self.login = Login::default();
                }
            },
            Message::QrRetry => {
                self.login.qr = Qr::Waiting;
                self.login.qr_round = self.login.qr_round.wrapping_add(1);
            }
            Message::LoginResult(r) => {
                self.login.busy = false;
                match r {
                    Ok((Some(t), _)) => {
                        save_token(&t);
                        self.token = Some(t);
                        self.login = Login::default();
                    }
                    Ok((None, Some(ticket))) => self.login.ticket = Some(ticket),
                    Ok(_) => {}
                    Err(e) => self.login.error = Some(e),
                }
            }
            Message::Gateway(ev) => return self.on_event(ev),
            Message::SelectGuild(g) => {
                self.guild = g;
                self.ui.call_open = false;
                self.ui.quests_open = false;
                // Open the first unread or first text channel.
                if let Some(store) = &self.store {
                    let list: Vec<u64> = match g {
                        Some(gid) => store.guilds.iter().find(|x| x.id == gid).map(|x| x.channels.clone()).unwrap_or_default(),
                        None => store.dms.clone(),
                    };
                    let pick = list.iter().filter_map(|id| store.channels.get(id)).find(|c| c.is_text() && c.visible).map(|c| c.id);
                    if let Some(c) = pick
                        && g.is_some()
                    {
                        return self.update(Message::SelectChannel(c));
                    }
                }
                if g.is_none() {
                    self.channel = None;
                    return self.load_faces();
                }
            }
            Message::SelectChannel(id) => {
                self.forum = None;
                self.ui.call_open = false;
                self.ui.quests_open = false;
                if self.channel != Some(id) {
                    self.pasted = None;
                    self.paste_error = None;
                    // Keep what was being written here, and bring back what
                    // was left in the channel we're opening.
                    let left = (std::mem::take(&mut self.composer), std::mem::take(&mut self.picked));
                    if let Some(old) = self.channel.filter(|_| !left.0.trim().is_empty()) {
                        self.drafts.insert(old, left);
                    }
                    (self.composer, self.picked) = self.drafts.remove(&id).unwrap_or_default();
                    // Where the "New" line goes: after the last message we'd read.
                    self.home.unread_from = self.store.as_ref().and_then(|s| {
                        let c = s.channels.get(&id)?;
                        s.is_unread(c).then(|| (id, s.read.get(&id).map_or(0, |r| r.last_read)))
                    });
                    self.home.emoji_open = false;
                    self.held_unread = None;
                    self.channel = Some(id);
                    self.subscribe_member_list();
                }
                self.img_window = IMAGE_WINDOW;
                self.reading_old = false;
                let mut tasks = vec![operation::focus(self.input.clone()), operation::move_cursor_to_end(self.input.clone())];
                if let Some(store) = &mut self.store {
                    store.touch(id);
                    if !store.messages.contains_key(&id) && !self.loading.contains(&id) {
                        self.loading.insert(id);
                        self.errors.remove(&id);
                        // Last time's messages while the fresh ones load.
                        if let Some(mut cached) = rusdcord_discord::cache::load_messages(id) {
                            for m in &mut cached {
                                store.absorb(m);
                            }
                            store.messages.insert(id, cached.into());
                        }
                        tasks.push(Task::perform(net::fetch_messages(self.token.clone().unwrap_or_default(), id, None), move |r| {
                            Message::Loaded { channel: id, older: false, result: r }
                        }));
                    } else {
                        tasks.push(self.ack_open());
                        tasks.push(self.load_images());
                    }
                }
                tasks.push(operation::snap_to_end(self.scroll.clone()));
                return Task::batch(tasks);
            }
            Message::Loaded { channel, older, result } => {
                self.loading.remove(&channel);
                let Some(store) = &mut self.store else {
                    return Task::none();
                };
                match result {
                    Ok(mut list) => {
                        if list.len() < 50 {
                            self.no_more.insert(channel);
                        }
                        for m in &mut list {
                            store.absorb(m);
                        }
                        let entry = store.messages.entry(channel).or_default();
                        if older {
                            for m in list.into_iter().rev() {
                                if !entry.iter().any(|x| x.id == m.id) {
                                    entry.push_front(m);
                                }
                            }
                            while entry.len() > model::MAX_MESSAGES {
                                entry.pop_back();
                            }
                        } else {
                            let pending: Vec<Msg> = entry.drain(..).filter(|m| m.pending.is_some()).collect();
                            entry.extend(list);
                            entry.extend(pending);
                        }
                        if let Some(last) = entry.back().map(|m| m.id)
                            && let Some(c) = store.channels.get_mut(&channel)
                        {
                            c.last_message_id = c.last_message_id.max(last);
                        }
                    }
                    Err(e) => {
                        self.errors.insert(channel, e);
                    }
                }
                self.ask_members(channel);
                let mut tasks = vec![self.ack_open(), self.load_images()];
                if self.jumping_in(channel) {
                    tasks.push(self.try_jump());
                } else if !older {
                    tasks.push(operation::snap_to_end(self.scroll.clone()));
                }
                return Task::batch(tasks);
            }
            Message::Scrolled(v) => {
                // Load pictures for messages as they scroll into view.
                let Some(len) = self.channel.and_then(|c| self.store.as_ref()?.messages.get(&c)).map(|l| l.len()) else {
                    return Task::none();
                };
                let content = v.content_bounds().height.max(1.0);
                let view = v.bounds().height;
                // Discord offers the way back after a few screens up.
                self.reading_old = content - view - v.absolute_offset().y > 2.0 * view;
                let from_bottom = (content - view - v.absolute_offset().y).max(0.0) + view;
                let want = ((from_bottom / content) * len as f32).ceil() as usize + 10;
                if want > self.img_window + 5 {
                    self.img_window = want.min(len);
                    return self.load_images();
                }
                return Task::none();
            }
            Message::Popout(p) => {
                self.popout = p.map(|(user, guild)| popout::Popout::new(user, guild));
            }
            Message::JumpToPresent => {
                self.reading_old = false;
                return operation::snap_to_end(self.scroll.clone());
            }
            Message::LoadOlder => {
                let Some(id) = self.channel else {
                    return Task::none();
                };
                let Some(store) = &self.store else {
                    return Task::none();
                };
                if self.loading.contains(&id) || self.no_more.contains(&id) {
                    return Task::none();
                }
                let before = store.messages.get(&id).and_then(|l| l.iter().find(|m| m.id != 0)).map(|m| m.id);
                if let Some(b) = before {
                    self.loading.insert(id);
                    return Task::perform(net::fetch_messages(self.tok(), id, Some(b)), move |r| Message::Loaded {
                        channel: id,
                        older: true,
                        result: r,
                    });
                }
            }
            Message::Composer(s) => {
                if s.is_empty() {
                    self.picked.clear();
                }
                self.composer = s;
                self.paste_error = None;
                if self.too_long && self.composer.chars().count() <= MAX_MESSAGE {
                    self.too_long = false;
                }
                // Server emoji in the suggestion list need their pictures.
                if self.composer.contains(':') {
                    return Task::batch([self.typed(), self.load_images()]);
                }
                return self.typed();
            }
            Message::CancelLong => {
                self.too_long = false;
                return operation::focus(self.input.clone());
            }
            Message::PasteKey => {
                if self.channel.is_none() {
                    return Task::none();
                }
                return Task::perform(
                    async { tokio::task::spawn_blocking(crate::paste::read).await.unwrap_or_else(|e| Err(e.to_string())) },
                    Message::PasteRead,
                );
            }
            Message::PasteRead(r) => match r {
                Ok(Some(p)) => {
                    self.pasted = Some(p);
                    self.paste_error = None;
                    return operation::focus(self.input.clone());
                }
                Ok(None) => {}
                Err(e) => self.paste_error = Some(e),
            },
            Message::PasteRemove => {
                self.pasted = None;
                self.paste_error = None;
                rusdcord_discord::mem::trim_heap();
                return operation::focus(self.input.clone());
            }
            Message::UploadLong => {
                // Like Discord: a message over the limit goes up as message.txt.
                let content = self.composer.trim().to_owned();
                let Some(channel) = self.channel else {
                    return Task::none();
                };
                if content.is_empty() {
                    return Task::none();
                }
                self.too_long = false;
                self.composer.clear();
                let file = net::Upload {
                    name: "message.txt".into(),
                    mime: "text/plain; charset=utf-8".into(),
                    bytes: content.into_bytes().into(),
                };
                return self.send_out(net::Outgoing { channel, files: vec![file], ..Default::default() }, None);
            }
            Message::Send => {
                let content = self.composer.trim().to_owned();
                let Some(channel) = self.channel else {
                    return Task::none();
                };
                // Discord refuses a message before slowmode is over; keep
                // the words in the box until the timer runs out.
                if self.chat.slow_left(channel).is_some() {
                    return Task::none();
                }
                if content.chars().count() > MAX_MESSAGE {
                    self.too_long = true;
                    return Task::none();
                }
                let mut files = self.take_uploads();
                if let Some(p) = self.pasted.take() {
                    let bytes: std::sync::Arc<[u8]> =
                        std::sync::Arc::from(std::sync::Arc::try_unwrap(p.bytes).unwrap_or_else(|a| (*a).clone()));
                    files.push(net::Upload { name: p.filename.into(), mime: p.mime.into(), bytes });
                    self.paste_error = None;
                }
                if content.is_empty() && files.is_empty() {
                    return Task::none();
                }
                self.composer.clear();
                self.ui.upload_error = None;
                let content = complete::with_shortcodes(&complete::with_mentions(&content, &std::mem::take(&mut self.picked)));
                return self.send_out(net::Outgoing { channel, content, files, ..Default::default() }, None);
            }
            Message::Sent { channel, nonce, result } => {
                self.uploads.remove(&nonce);
                if let Err(e) = result
                    && let Some(list) = self.store.as_mut().and_then(|s| s.messages.get_mut(&channel))
                    && let Some(m) = list.iter_mut().find(|m| m.pending.is_some() && m.nonce.as_deref() == Some(&nonce))
                {
                    m.pending = Some(true);
                    m.embeds.push(model::Embed::note("Not sent", e));
                }
            }
            Message::CancelUpload(nonce) => {
                if let Some(up) = self.uploads.remove(&nonce) {
                    up.abort.abort();
                }
                if let Some(store) = &mut self.store {
                    for list in store.messages.values_mut() {
                        list.retain(|m| !(m.pending.is_some() && m.nonce.as_deref() == Some(&nonce)));
                    }
                }
            }
            Message::ImageLoaded(url, r) => self.images.insert(url, Img::loaded(r)),
            Message::FaceLoaded(url, r) | Message::ExtraLoaded(url, r) => self.faces.insert(url, Img::loaded(r)),
            Message::Open(url) => {
                // A link to a channel or message we can see opens here, not in
                // the browser, the way Discord's own app treats its links.
                if let Some((channel, message)) = discord_link(&url)
                    && self.store.as_ref().is_some_and(|s| s.channels.contains_key(&channel))
                {
                    return match message {
                        Some(message) => self.update(Message::Jump(channel, message)),
                        None => self.update(Message::SelectChannel(channel)),
                    };
                }
                if url.starts_with("https://") || url.starts_with("http://") {
                    let _ = open::that_detached(url);
                }
            }
            Message::Logout => {
                self.leave_voice(None);
                self.ringing.clear();
                self.voice_note = None;
                delete_token();
                self.token = None;
                self.store = None;
                self.channel = None;
                self.guild = None;
                self.images = Images::default();
                self.faces = Images::default();
                self.settings_open = false;
                self.ui.uploads.clear();
                self.ui.quests = None;
                rusdcord_discord::mem::trim_heap();
                return paint_backdrop();
            }
            Message::Backdrop(h) => {
                if self.token.is_none() {
                    self.login.backdrop = Some(h);
                }
            }
            Message::ToggleSettings => self.settings_open = !self.settings_open,
            Message::SetSeeThrough(on) => {
                self.see_through_next = on;
                save_see_through(on);
            }
            Message::SetAnimMode(m) => {
                self.anim_mode = m;
                save_setting(
                    "animate",
                    match m {
                        AnimMode::Hover => "hover",
                        AnimMode::Always => "always",
                        AnimMode::Off => "off",
                    },
                );
                return self.load_faces();
            }
            Message::Hover(user, inside) => {
                if inside {
                    if self.hovered != Some(user) {
                        self.hovered = Some(user);
                        if self.anim_mode == AnimMode::Hover {
                            return self.load_faces();
                        }
                    }
                } else if self.hovered == Some(user) {
                    self.hovered = None;
                }
            }
            Message::Focus(on) => self.focused = on,
            Message::Window(m) => return self.update_window(m),
            Message::AnimTick => self.anim_ms = self.anim_clock.elapsed().as_millis() as u64,
            Message::AnimLoaded(url, r) => {
                let img = match r {
                    Ok(a) => Img::Anim(a),
                    Err(_) => Img::Failed,
                };
                self.faces.insert(url, img);
            }
            Message::Done => {}
            Message::Ui(m) => return self.update_ui(m),
            Message::Chat(m) => return self.update_chat(m),
            Message::Home(m) => return self.update_home(m),
            Message::Switch(m) => return self.update_switcher(m),
            Message::Keys(m) => return self.update_keys(m),
            Message::Menu(m) => return self.update_menu(m),
            Message::Gifs(m) => return self.update_gifs(m),
            Message::View(m) => return self.update_viewer(m),
            Message::Forum(m) => return self.update_forum(m),
            Message::Complete(pick) => {
                let pick = pick.or_else(|| {
                    let (store, channel) = (self.store.as_ref()?, self.channel?);
                    complete::suggestions(store, channel, &self.composer).into_iter().next()
                });
                if let Some(pick) = pick {
                    return self.complete(pick);
                }
            }
            Message::Ignore => {}
            Message::EditLast => {
                // Only from an empty box with nothing else open, so arrows
                // still move through text, menus and the switcher.
                let busy = !self.composer.is_empty() || self.chat.editing.is_some() || self.switcher.is_some() || self.menu.is_some();
                let (Some(store), Some(channel)) = (&self.store, self.channel) else {
                    return Task::none();
                };
                let last = store.messages.get(&channel).and_then(|l| {
                    l.iter().rev().find(|m| m.author_id == store.me && m.id != 0 && m.pending.is_none() && matches!(m.kind, 0 | 19))
                });
                if let (false, Some(m)) = (busy, last) {
                    return self.update(Message::Chat(ChatMsg::Edit(m.id)));
                }
            }
            Message::OpenThread(thread, parent, name) => {
                if let Some(store) = &mut self.store {
                    store.ensure_thread(thread, parent, &name);
                }
                return self.update(Message::SelectChannel(thread));
            }
            Message::Jump(channel, message) => {
                // The inbox and pins are lists to leave; search stays open
                // so the next result is a click away, as in Discord.
                self.home.inbox = None;
                self.home.pins = None;
                return self.jump_to(channel, message);
            }
            Message::GuildIconLoaded(url, r) => match r {
                Ok((round, square)) => {
                    self.faces.insert(format!("{url}#sq"), Img::Ready(square, 96 * 96 * 4));
                    self.faces.insert(url, Img::Ready(round, 96 * 96 * 4));
                }
                Err(_) => self.faces.insert(url, Img::Failed),
            },
            Message::JoinVoice(channel) => {
                let t = self.join_voice(channel);
                self.ui.call_open = true;
                self.ui.quests_open = false;
                // Answering a DM call opens that conversation, as in Discord.
                let dm = self.store.as_ref().and_then(|s| s.channels.get(&channel)).is_some_and(|c| c.guild.is_none());
                if dm && self.channel != Some(channel) {
                    self.guild = None;
                    return Task::batch([t, self.update(Message::SelectChannel(channel))]);
                }
                return t;
            }
            Message::StartCall(channel) => {
                let t = self.join_voice(channel);
                let ring = Task::perform(net::ring(self.tok(), channel), |_| Message::Done);
                return Task::batch([t, ring]);
            }
            Message::LeaveVoice => self.leave_voice(None),
            Message::Held(m) => self.keys = m,
            Message::ToggleMute => {
                // Unmuting while deafened undeafens too, as in Discord.
                if self.self_deaf && self.self_mute {
                    self.self_deaf = false;
                }
                self.self_mute = !self.self_mute;
                self.push_voice_controls();
            }
            Message::ToggleDeafen => {
                self.self_deaf = !self.self_deaf;
                self.push_voice_controls();
            }
            Message::DeclineCall(channel) => {
                self.ringing.remove(&channel);
                if let Some(me) = self.store.as_ref().map(|s| s.me) {
                    return Task::perform(net::stop_ringing(self.tok(), channel, me), |_| Message::Done);
                }
            }
            Message::Voice(ev) => self.on_voice(ev),
            Message::ShareScreen => {
                if self.voice.is_none() || self.sharing.is_some() || self.picking {
                    return Task::none();
                }
                self.picking = true;
                self.stream_note = None;
                return Task::perform(
                    async {
                        match tokio::task::spawn_blocking(crate::video::capture::start).await {
                            Ok(Ok(c)) => Ok(Picked(std::sync::Arc::new(std::sync::Mutex::new(Some(c))))),
                            Ok(Err(e)) => Err(e),
                            Err(_) => Err("Screen capture stopped".into()),
                        }
                    },
                    Message::CaptureReady,
                );
            }
            Message::CaptureReady(r) => {
                self.picking = false;
                match r {
                    Ok(p) => {
                        let capture = p.0.lock().ok().and_then(|mut c| c.take());
                        let (Some(capture), Some(v), Some(me)) = (capture, &self.voice, self.store.as_ref().map(|s| s.me)) else {
                            return Task::none();
                        };
                        let key = gateway::stream_key(v.guild, v.channel, me);
                        let size = Some((capture.size.0, capture.size.1, capture.fps));
                        gateway::stream_create(v.guild, v.channel);
                        self.sharing = Some(StreamSession {
                            key,
                            user: me,
                            channel: v.channel,
                            rtc_server: None,
                            server: None,
                            capture: Some(capture),
                            call: None,
                            connected: None,
                            problem: None,
                            size,
                        });
                    }
                    Err(e) => self.stream_note = Some(e),
                }
            }
            Message::StopSharing => {
                if let Some(s) = self.sharing.take() {
                    gateway::stream_delete(&s.key);
                }
            }
            Message::Watch(channel, user) => {
                let Some(store) = &self.store else {
                    return Task::none();
                };
                let guild = store.channels.get(&channel).and_then(|c| c.guild);
                let key = gateway::stream_key(guild, channel, user);
                if self.watching.as_ref().is_some_and(|w| w.key == key) {
                    return Task::none();
                }
                if let Some(old) = self.watching.take() {
                    gateway::stream_delete(&old.key);
                }
                // Watching needs us in the same voice channel, as in Discord.
                let join = self.join_voice(channel);
                gateway::stream_watch(&key);
                self.stream_picture = None;
                self.stream_note = None;
                self.watching = Some(StreamSession {
                    key,
                    user,
                    channel,
                    rtc_server: None,
                    server: None,
                    capture: None,
                    call: None,
                    connected: None,
                    problem: None,
                    size: None,
                });
                return join;
            }
            Message::StopWatching => {
                if let Some(w) = self.watching.take() {
                    gateway::stream_delete(&w.key);
                }
                self.stream_picture = None;
            }
        }
        Task::none()
    }

    fn join_voice(&mut self, channel: u64) -> Task<Message> {
        let Some(store) = &self.store else {
            return Task::none();
        };
        if self.voice.as_ref().is_some_and(|v| v.channel == channel) {
            return Task::none();
        }
        let guild = store.channels.get(&channel).and_then(|c| c.guild);
        // Leaving a call in another server first keeps Discord from holding both.
        if let Some(old) = &self.voice
            && old.guild != guild
        {
            gateway::voice_state(old.guild, None, self.self_mute, self.self_deaf);
        }
        let controls = std::sync::Arc::new(crate::voice::Controls::default());
        controls.muted.store(self.self_mute || self.self_deaf, std::sync::atomic::Ordering::Relaxed);
        controls.deafened.store(self.self_deaf, std::sync::atomic::Ordering::Relaxed);
        self.voice =
            Some(VoiceSession { guild, channel, session: None, server: None, call: None, controls, connected: None, problem: None });
        self.speaking.clear();
        self.voice_note = None;
        self.ringing.remove(&channel);
        gateway::voice_state(guild, Some(channel), self.self_mute || self.self_deaf, self.self_deaf);
        self.load_faces()
    }

    /// Hangs up. `reason` is shown when the call ended by itself.
    fn leave_voice(&mut self, reason: Option<String>) {
        // Screen shares live inside the call: they end with it.
        if let Some(s) = self.sharing.take() {
            gateway::stream_delete(&s.key);
        }
        if let Some(w) = self.watching.take() {
            gateway::stream_delete(&w.key);
        }
        self.stream_picture = None;
        if let Some(v) = self.voice.take() {
            gateway::voice_state(v.guild, None, self.self_mute, self.self_deaf);
            if self.ui.sounds {
                crate::sounds::play(crate::sounds::Sound::Leave);
            }
        }
        self.speaking.clear();
        self.voice_note = reason;
    }

    /// Tells the running call and everyone else about mute and deafen.
    fn push_voice_controls(&mut self) {
        let (mute, deaf) = (self.self_mute || self.self_deaf, self.self_deaf);
        if let Some(v) = &self.voice {
            v.controls.muted.store(mute, std::sync::atomic::Ordering::Relaxed);
            v.controls.deafened.store(deaf, std::sync::atomic::Ordering::Relaxed);
            gateway::voice_state(v.guild, Some(v.channel), mute, deaf);
        }
    }

    /// Starts the voice connection once we have both our session and the server.
    fn connect_voice(&mut self) {
        let Some(me) = self.store.as_ref().map(|s| s.me) else {
            return;
        };
        let Some(v) = &mut self.voice else { return };
        if v.call.is_some() {
            return;
        }
        let (Some(session), Some((server, token, Some(endpoint)))) = (&v.session, &v.server) else {
            return;
        };
        let info = crate::voice::JoinInfo {
            server_id: *server,
            channel_id: v.channel,
            user_id: me,
            session_id: session.clone(),
            token: token.clone(),
            endpoint: endpoint.clone(),
        };
        v.connected = None;
        v.call = Some(crate::voice::start(info, v.controls.clone()));
    }

    /// The screen share a stream event is about: ours (true) or the one we watch.
    fn stream_mut(&mut self, key: &str) -> Option<(bool, &mut StreamSession)> {
        if let Some(st) = self.sharing.as_mut().filter(|s| s.key == key) {
            return Some((true, st));
        }
        self.watching.as_mut().filter(|s| s.key == key).map(|st| (false, st))
    }

    /// Starts a screen share connection once its server, token and our session are known.
    fn connect_stream(&mut self, share: bool) {
        let Some(store) = &self.store else { return };
        let (me, session) = (store.me, store.session_id.clone());
        let slot = if share { &mut self.sharing } else { &mut self.watching };
        let Some(st) = slot else { return };
        if st.call.is_some() {
            return;
        }
        let (Some(rtc), Some((token, Some(endpoint)))) = (st.rtc_server, &st.server) else {
            return;
        };
        let media = if share {
            match st.capture.take() {
                Some(c) => crate::voice::Media::Share(c),
                None => return,
            }
        } else {
            crate::voice::Media::Watch
        };
        let info = crate::voice::JoinInfo {
            server_id: rtc,
            channel_id: st.channel,
            user_id: me,
            session_id: session,
            token: token.clone(),
            endpoint: endpoint.clone(),
        };
        st.connected = None;
        st.call = Some(crate::voice::start_media(info, std::sync::Arc::new(crate::voice::Controls::default()), media));
    }

    fn on_stream(&mut self, share: bool, ev: crate::voice::StreamEvent) {
        use crate::voice::StreamEvent;
        if let StreamEvent::Frame = ev {
            if self.watching.is_some()
                && let Some(f) = crate::voice::take_frame()
            {
                self.stream_picture = Some((image::Handle::from_rgba(f.w, f.h, f.rgba), f.source.0, f.source.1));
            }
            return;
        }
        let slot = if share { &mut self.sharing } else { &mut self.watching };
        let Some(st) = slot else { return };
        match ev {
            StreamEvent::Connected { e2ee } => st.connected = Some(e2ee),
            StreamEvent::Problem(p) => st.problem = Some(p),
            StreamEvent::Ended(reason) => {
                if st.call.is_some() {
                    let key = std::mem::take(&mut st.key);
                    *slot = None;
                    gateway::stream_delete(&key);
                    if !share {
                        self.stream_picture = None;
                    }
                    self.stream_note = Some(reason);
                }
            }
            StreamEvent::Frame => {}
        }
    }

    fn on_voice(&mut self, ev: crate::voice::VoiceEvent) {
        use crate::voice::VoiceEvent;
        match ev {
            VoiceEvent::Stream { share, ev } => self.on_stream(share, ev),
            VoiceEvent::Connected { e2ee } => {
                if let Some(v) = &mut self.voice {
                    if v.connected.is_none() && self.ui.sounds {
                        crate::sounds::play(crate::sounds::Sound::Join);
                    }
                    v.connected = Some(e2ee);
                }
            }
            VoiceEvent::Problem(p) => {
                if let Some(v) = &mut self.voice {
                    v.problem = Some(p);
                }
            }
            VoiceEvent::Ended(reason) => {
                if self.voice.as_ref().is_some_and(|v| v.call.is_some()) {
                    self.leave_voice(Some(reason));
                }
            }
            VoiceEvent::Speaking(user, on) => {
                if on && self.voice.is_some() {
                    self.speaking.insert(user);
                } else {
                    self.speaking.remove(&user);
                }
            }
        }
    }

    fn on_event(&mut self, ev: Event) -> Task<Message> {
        match ev {
            Event::Status(s) => {
                if matches!(s, Status::AuthFailed) {
                    delete_token();
                    self.token = None;
                    self.store = None;
                    self.login.error = Some("Discord rejected the token. Log in again.".into());
                    self.status = s;
                    return paint_backdrop();
                }
                self.status = s;
            }
            Event::Ready(cell) => {
                let Some(mut store) = cell.lock().ok().and_then(|mut c| c.take()) else {
                    return Task::none();
                };
                // A new gateway session: the old voice session is gone, so join again.
                if let Some(v) = &mut self.voice {
                    v.call = None;
                    v.session = None;
                    v.server = None;
                    v.connected = None;
                    gateway::voice_state(v.guild, Some(v.channel), self.self_mute || self.self_deaf, self.self_deaf);
                }
                // Your status: the one picked here, else the one Discord keeps.
                if setting("status").is_none()
                    && let Some(st) = store.my_status.as_deref().filter(|s| ["online", "idle", "dnd", "invisible"].contains(s))
                    && st != self.ui.status
                {
                    self.ui.status = st.to_owned();
                    gateway::set_status(st);
                }
                // A custom status lives in Discord's settings, so it follows
                // the account; send it with our presence on every connect.
                self.ui.custom = store.my_custom.clone().unwrap_or_default();
                if !self.ui.custom.is_empty() {
                    gateway::set_custom_status(&self.ui.custom);
                }
                // The status picked here wins over the one Discord kept.
                if setting("status").is_some() {
                    store.my_status = Some(self.ui.status.clone());
                }
                // Keep the open chat on screen (it may be from the cache)
                // until its refetch below replaces it.
                if let (Some(old), Some(c)) = (&mut self.store, self.channel)
                    && let Some(list) = old.messages.remove(&c)
                {
                    store.messages.insert(c, list);
                }
                // Keep nothing stale: refetch the open channel.
                self.loading.clear();
                self.no_more.clear();
                if let Some(g) = self.guild
                    && !store.guilds.iter().any(|x| x.id == g)
                {
                    self.guild = None;
                    self.channel = None;
                }
                if let Some(c) = self.channel {
                    if store.channels.contains_key(&c) {
                        store.touch(c);
                        self.store = Some(store);
                        // Subscriptions die with the old session.
                        self.subscribe_member_list();
                        self.loading.insert(c);
                        return Task::perform(net::fetch_messages(self.tok(), c, None), move |r| Message::Loaded {
                            channel: c,
                            older: false,
                            result: r,
                        });
                    }
                    self.channel = None;
                }
                self.store = Some(store);
                return self.load_faces();
            }
            Event::Resumed => {}
            Event::VoiceState(v) => {
                let Some(store) = &mut self.store else {
                    return Task::none();
                };
                let mine = v.user_id == store.me && v.session_id.as_deref() == Some(store.session_id.as_str());
                let raw = (*v).clone();
                // Someone else coming into or leaving the call we're in gets Discord's sound.
                if let Some(call) = self.voice.as_ref().map(|c| c.channel)
                    && v.user_id != store.me
                    && self.ui.sounds
                {
                    let was = store.voice.get(&(v.guild_id.unwrap_or(0), v.user_id)).map(|s| s.channel);
                    if was != Some(call) && v.channel_id == Some(call) {
                        crate::sounds::play(crate::sounds::Sound::Join);
                    } else if was == Some(call) && v.channel_id != Some(call) {
                        crate::sounds::play(crate::sounds::Sound::Leave);
                    }
                }
                store.voice_state(*v);
                if mine && let Some(call) = &mut self.voice {
                    match raw.channel_id {
                        Some(c) if c == call.channel => {
                            call.session = raw.session_id;
                            self.connect_voice();
                        }
                        // Moved to another channel by a moderator: follow.
                        Some(c) if raw.guild_id == call.guild => {
                            call.channel = c;
                            call.call = None;
                            call.session = raw.session_id;
                            self.connect_voice();
                        }
                        None if raw.guild_id == call.guild => self.leave_voice(Some("Disconnected from the call".into())),
                        _ => {}
                    }
                }
                return self.load_faces();
            }
            Event::VoiceServer { server, token, endpoint } => {
                if let Some(v) = &mut self.voice
                    && v.guild.unwrap_or(v.channel) == server
                {
                    // A new server (or a moved one): reconnect there.
                    v.call = None;
                    v.server = Some((server, token, endpoint));
                    self.connect_voice();
                }
            }
            Event::Call { channel, ringing, states } => {
                if let Some(store) = &mut self.store {
                    for st in states {
                        store.voice_state(st);
                    }
                    let me = store.me;
                    let in_call = self.voice.as_ref().is_some_and(|v| v.channel == channel);
                    if ringing.contains(&me) && !in_call {
                        self.ringing.insert(channel, ringing);
                    } else {
                        self.ringing.remove(&channel);
                    }
                }
                return self.load_faces();
            }
            Event::StreamCreate { key, rtc_server } => {
                if let Some((share, st)) = self.stream_mut(&key) {
                    st.rtc_server = Some(rtc_server);
                    if share {
                        // Discord creates a Go Live paused; we start sending right away.
                        gateway::stream_set_paused(&key, false);
                    }
                    self.connect_stream(share);
                }
            }
            Event::StreamServer { key, token, endpoint } => {
                if let Some((share, st)) = self.stream_mut(&key) {
                    // A new server means the old connection is dead; drop it before reconnecting.
                    st.call = None;
                    st.server = Some((token, endpoint));
                    self.connect_stream(share);
                }
            }
            Event::StreamDelete { key, reason } => {
                if self.sharing.as_ref().is_some_and(|s| s.key == key) {
                    self.sharing = None;
                    self.stream_note = Some(stream_end_reason(reason.as_deref(), true));
                }
                if self.watching.as_ref().is_some_and(|s| s.key == key) {
                    self.watching = None;
                    self.stream_picture = None;
                    self.stream_note = Some(stream_end_reason(reason.as_deref(), false));
                }
            }
            Event::CallDelete(channel) => {
                self.ringing.remove(&channel);
                if let Some(store) = &mut self.store {
                    store.voice.retain(|(scope, _), st| *scope != 0 || st.channel != channel);
                }
            }
            Event::Presences(list) => {
                if let Some(store) = &mut self.store {
                    for (user, p) in list {
                        if p.status == "offline" && p.activity.is_none() {
                            store.presence.remove(&user);
                        } else {
                            store.presence.insert(user, p);
                        }
                    }
                }
            }
            Event::MemberList(cell) => {
                let Some(raw) = cell.lock().ok().and_then(|mut c| c.take()) else {
                    return Task::none();
                };
                if let Some(store) = &mut self.store {
                    store.apply_member_list(raw);
                }
                return self.load_faces();
            }
            Event::Relationship(cell) => {
                let Some(rel) = cell.lock().ok().and_then(|mut c| c.take()) else {
                    return Task::none();
                };
                if let Some(store) = &mut self.store {
                    store.set_relation(rel);
                }
                return self.load_faces();
            }
            Event::Members(cell) => {
                let Some((guild, members)) = cell.lock().ok().and_then(|mut c| c.take()) else {
                    return Task::none();
                };
                if let Some(store) = &mut self.store {
                    store.add_members(guild, members);
                }
                return self.load_faces();
            }
            Event::MessageCreate(m) => {
                let Some(store) = &mut self.store else {
                    return Task::none();
                };
                let cid = m.channel_id;
                let mine = m.author_id == store.me;
                let mentions_me = store.mentions_me(&m);
                let is_dm = store.channels.get(&cid).is_some_and(|c| c.guild.is_none());
                let id = m.id;
                if is_dm {
                    store.bump_dm(cid);
                }
                let author = m.author_id;
                let muted = store.channels.get(&cid).is_some_and(|c| c.muted);
                let looking = self.focused && self.channel == Some(cid);
                // A server's own notification setting decides; DMs always
                // notify unless muted.
                let level = store.channels.get(&cid).and_then(|c| c.guild).map(|g| store.notify.get(&g).copied().unwrap_or_default());
                let wanted = match level {
                    None => mentions_me || (is_dm && !muted),
                    Some(model::NotifyLevel::All) => mentions_me || !muted,
                    Some(model::NotifyLevel::Mentions) => mentions_me,
                    Some(model::NotifyLevel::Nothing) => false,
                };
                let for_me = !mine && self.ui.status != "dnd" && !looking && wanted;
                if for_me && self.ui.sounds {
                    crate::sounds::play(crate::sounds::Sound::Message);
                }
                let alert = (for_me && self.ui.notify).then(|| store.notification(&m));
                store.push_message(*m);
                self.chat.stopped_typing(cid, author);
                let alert =
                    alert.map_or_else(Task::none, |(title, body)| Task::perform(crate::notify::show(title, body), |_| Message::Done));
                if self.channel == Some(cid) && self.held_unread != Some(cid) {
                    let r = store.read.entry(cid).or_default();
                    r.last_read = id;
                    r.mentions = 0;
                    let tok = self.tok();
                    return Task::batch([
                        if mine { Task::none() } else { Task::perform(net::ack(tok, cid, id), |_| Message::Done) },
                        self.load_images(),
                        alert,
                    ]);
                }
                let r = store.read.entry(cid).or_default();
                if mine {
                    r.last_read = id;
                    r.mentions = 0;
                } else if mentions_me || (is_dm && !muted) {
                    r.mentions += 1;
                }
                return alert;
            }
            Event::MessageUpdate { id, channel, content, msg } => {
                if let Some(list) = self.store.as_mut().and_then(|s| s.messages.get_mut(&channel))
                    && let Some(m) = list.iter_mut().find(|m| m.id == id)
                {
                    match msg {
                        Some(mut full) => {
                            // Updates that aren't about reactions can leave them out.
                            if full.reactions.is_empty() {
                                full.reactions = std::mem::take(&mut m.reactions);
                            }
                            *m = *full;
                        }
                        None => {
                            if let Some(c) = content {
                                m.content = c;
                                m.edited = true;
                            }
                        }
                    }
                }
            }
            Event::MessageDelete { id, channel } => {
                if let Some(list) = self.store.as_mut().and_then(|s| s.messages.get_mut(&channel)) {
                    list.retain(|m| m.id != id);
                }
                self.chat.forget(id);
            }
            Event::Reaction { channel, message, user, emoji, add } => {
                if let Some(store) = &mut self.store {
                    store.reaction(channel, message, &emoji, user, add);
                }
                if self.channel == Some(channel) {
                    return self.load_images();
                }
            }
            Event::PollVote { channel, message, user, answer, add } => {
                if let Some(store) = &mut self.store {
                    store.poll_vote(channel, message, answer, user, add);
                }
            }
            Event::ReactionsCleared { channel, message, emoji } => {
                if let Some(store) = &mut self.store {
                    store.clear_reactions(channel, message, emoji.as_ref());
                }
            }
            Event::Typing { channel, user, name } => self.on_typing(channel, user, name),
            Event::MessageAck { channel, message, mentions, manual } => {
                if let Some(store) = &mut self.store {
                    let r = store.read.entry(channel).or_default();
                    // Reading only moves the line forward; "Mark Unread",
                    // here or on another device, moves it back.
                    r.last_read = if manual { message } else { r.last_read.max(message) };
                    r.mentions = mentions;
                }
            }
            Event::ChannelUpsert(cell) => {
                if let (Some(store), Some(c)) = (&mut self.store, cell.lock().ok().and_then(|mut c| c.take())) {
                    store.channel_event(c);
                }
            }
            Event::ChannelDelete(id) => {
                if let Some(store) = &mut self.store {
                    store.remove_channel(id);
                }
                if self.channel == Some(id) {
                    self.channel = None;
                }
            }
            Event::GuildUpsert(cell) => {
                if let (Some(store), Some(g)) = (&mut self.store, cell.lock().ok().and_then(|mut c| c.take())) {
                    store.add_guild(g, None);
                }
            }
            Event::GuildDelete(id) => {
                if let Some(store) = &mut self.store {
                    store.remove_guild(id);
                }
                if self.guild == Some(id) {
                    self.guild = None;
                    self.channel = None;
                }
            }
            Event::Folders(folders) => {
                if let Some(store) = &mut self.store {
                    store.folders = folders;
                }
            }
            Event::Emojis(guild, emojis) => {
                if let Some(g) = self.store.as_mut().and_then(|s| s.guilds.iter_mut().find(|g| g.id == guild)) {
                    g.emojis = emojis;
                }
            }
            Event::GuildSettings(settings) => {
                if let Some(s) = self.store.as_mut() {
                    s.apply_guild_settings(settings);
                }
            }
        }
        Task::none()
    }

    /// Marks the open channel read, locally and on Discord.
    fn ack_open(&mut self) -> Task<Message> {
        let Some(id) = self.channel.filter(|c| self.held_unread != Some(*c)) else {
            return Task::none();
        };
        let Some(store) = &mut self.store else {
            return Task::none();
        };
        let Some(last) = store.messages.get(&id).and_then(|l| l.iter().rev().find(|m| m.id != 0)).map(|m| m.id) else {
            return Task::none();
        };
        let r = store.read.entry(id).or_default();
        let needs = last > r.last_read || r.mentions > 0;
        r.last_read = r.last_read.max(last);
        r.mentions = 0;
        if needs { Task::perform(net::ack(self.tok(), id, last), |_| Message::Done) } else { Task::none() }
    }

    /// A nonce in Discord's own shape, a snowflake for "now": the echo of a sent
    /// message carries it back, which is how the dimmed preview finds its real copy.
    pub(super) fn next_nonce(&mut self) -> String {
        self.nonce += 1;
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0);
        (((now.saturating_sub(1_420_070_400_000)) << 22) + self.nonce).to_string()
    }

    /// Every way of sending (typed text, files, message.txt, a voice message)
    /// ends here, so replies and the dimmed preview work the same for all.
    fn send_out(&mut self, mut out: net::Outgoing, voice: Option<(f32, std::sync::Arc<[f32]>)>) -> Task<Message> {
        out.nonce = self.next_nonce();
        let slowmode = self.store.as_ref().and_then(|s| s.channels.get(&out.channel)).map_or(0, |c| c.slowmode);
        if slowmode > 0 {
            self.chat.slow_until.insert(out.channel, std::time::Instant::now() + std::time::Duration::from_secs(slowmode.into()));
        }
        (out.reply, out.ping) = self.chat.take_reply();
        let attachments = out
            .files
            .iter()
            .map(|f| model::Attachment {
                filename: f.name.clone(),
                url: String::new(),
                preview: None,
                width: 0,
                height: 0,
                size: f.bytes.len() as u64,
                voice: voice.clone(),
                video: false,
            })
            .collect();
        if !out.files.is_empty() {
            out.sent = Some(Default::default());
        }
        self.push_pending(&out, attachments);
        let (channel, nonce) = (out.channel, out.nonce.clone());
        let upload = out.sent.clone().map(|sent| (sent, out.files.iter().map(|f| f.bytes.len() as u64).sum()));
        let key = nonce.clone();
        let (send, abort) =
            Task::perform(net::send(self.tok(), out), move |result| Message::Sent { channel, nonce: nonce.clone(), result }).abortable();
        if let Some((sent, total)) = upload {
            self.uploads.insert(key, Uploading { sent, total, abort });
        }
        Task::batch([
            send,
            operation::snap_to_end(self.scroll.clone()),
            // Previews above the box may have gone away, which rebuilds the box.
            operation::focus(self.input.clone()),
        ])
    }

    /// Shows our message at once (dimmed) until the gateway echoes it back with the same nonce.
    fn push_pending(&mut self, out: &net::Outgoing, attachments: Vec<model::Attachment>) {
        let Some(store) = &mut self.store else { return };
        let me = store.me;
        let name: std::sync::Arc<str> = store.my_name.clone().into();
        let avatar = store.avatars.get(&me).cloned();
        let Some(list) = store.messages.get_mut(&out.channel) else {
            return;
        };
        let reply = out.reply.and_then(|id| list.iter().find(|m| m.id == id)).map(|m| model::Reply {
            id: m.id,
            author: m.author.clone(),
            snippet: crate::markdown::plain(&m.content).chars().take(80).collect(),
        });
        list.push_back(Msg {
            id: 0,
            channel_id: out.channel,
            author_id: me,
            avatar,
            author: name,
            content: out.content.clone(),
            time: chrono::Local::now().format("%H:%M").to_string(),
            edited: false,
            attachments,
            embeds: Vec::new(),
            mention_ids: Vec::new(),
            mention_roles: Vec::new(),
            mention_everyone: false,
            reply,
            nonce: Some(out.nonce.clone()),
            kind: 0,
            look: None,
            member_roles: None,
            pending: Some(false),
            reactions: Vec::new(),
            pinned: false,
            poll: None,
            thread: None,
            forwarded: false,
        });
    }

    /// Profile pictures for the people in the open channel and the top of the DM list.
    fn load_faces(&mut self) -> Task<Message> {
        use crate::anim::Shape;
        let Some(store) = &self.store else {
            return Task::none();
        };
        let mut want: Vec<std::sync::Arc<str>> = Vec::new();
        // (url, max width, max height)
        let mut extras: Vec<(std::sync::Arc<str>, u32, u32)> = Vec::new();
        // Pictures that may be animated: (user, still URL, how to cut it).
        let mut cands: Vec<(u64, std::sync::Arc<str>, Shape)> = Vec::new();
        let wear = |id: u64,
                    plate: bool,
                    extras: &mut Vec<(std::sync::Arc<str>, u32, u32)>,
                    cands: &mut Vec<(u64, std::sync::Arc<str>, Shape)>| {
            if let Some(look) = store.looks.get(&id) {
                if let Some(d) = &look.decoration {
                    extras.push((d.clone(), 96, 96));
                    cands.push((id, d.clone(), Shape::Fit(96, 96)));
                }
                if let Some(b) = &look.badge {
                    extras.push((b.clone(), 32, 32));
                }
                if plate && let Some(n) = &look.nameplate {
                    extras.push((n.clone(), 480, 96));
                }
            }
        };
        let face = |id: u64,
                    url: Option<&std::sync::Arc<str>>,
                    want: &mut Vec<std::sync::Arc<str>>,
                    cands: &mut Vec<(u64, std::sync::Arc<str>, Shape)>| {
            if let Some(u) = url {
                want.push(u.clone());
                cands.push((id, u.clone(), Shape::Face(64)));
            }
        };
        if let Some(list) = self.channel.and_then(|c| store.messages.get(&c)) {
            let mut seen = HashSet::new();
            for m in list {
                face(m.author_id, m.avatar.as_ref(), &mut want, &mut cands);
                if seen.insert(m.author_id) {
                    wear(m.author_id, false, &mut extras, &mut cands);
                }
            }
        }
        // People in the voice channels on screen, and in our call.
        for ((scope, user), st) in &store.voice {
            let shown = match self.guild {
                Some(g) => *scope == g,
                None => *scope == 0,
            };
            if shown || self.voice.as_ref().is_some_and(|v| v.channel == st.channel) {
                face(*user, store.avatars.get(user), &mut want, &mut cands);
            }
        }
        for u in self.ringing.values().flatten() {
            face(*u, store.avatars.get(u), &mut want, &mut cands);
        }
        face(store.me, store.avatars.get(&store.me), &mut want, &mut cands);
        if self.guild.is_none() {
            for u in store.dms.iter().take(40).filter_map(|id| store.channels.get(id)?.dm_user) {
                face(u, store.avatars.get(&u), &mut want, &mut cands);
                wear(u, true, &mut extras, &mut cands);
            }
        }
        let mut out = Vec::new();
        for url in want {
            if self.faces.get(&url).is_some() {
                continue;
            }
            let u = url.to_string();
            self.faces.map.insert(u.clone(), Img::Loading);
            out.push(Task::perform(net::fetch_face(u.clone(), 64), move |r| Message::FaceLoaded(u.clone(), r)));
        }
        for (url, w, h) in extras {
            if self.faces.get(&url).is_some() {
                continue;
            }
            let u = url.to_string();
            self.faces.map.insert(u.clone(), Img::Loading);
            out.push(Task::perform(net::fetch_image(u.clone(), w, h), move |r| Message::ExtraLoaded(u.clone(), r)));
        }
        // Animations load only when they would play: for the hovered person,
        // or everyone on screen with "Always".
        let mut shown = HashSet::new();
        self.anim_shown.clear();
        for (user, url, shape) in cands {
            let Some(a) = crate::model::animated_url(&url) else {
                continue;
            };
            if !shown.insert((user, a.clone())) {
                continue;
            }
            self.anim_shown.push((user, a.clone()));
            if !self.animates(user) || self.faces.get(&a).is_some() {
                continue;
            }
            self.faces.map.insert(a.clone(), Img::Loading);
            out.push(Task::perform(net::fetch_anim(a.clone(), shape), move |r| Message::AnimLoaded(a.clone(), r)));
        }
        // Server pictures on the rail, each as a circle and a rounded square.
        if let Some(store) = &self.store {
            let icons: Vec<String> = store.guilds.iter().filter_map(|g| g.icon.as_ref().map(|u| u.to_string())).collect();
            for u in icons {
                if self.faces.get(&u).is_some() {
                    continue;
                }
                self.faces.map.insert(u.clone(), Img::Loading);
                out.push(Task::perform(net::fetch_guild_icon(u.clone(), 96), move |r| Message::GuildIconLoaded(u.clone(), r)));
            }
        }
        Task::batch(out)
    }

    /// Wraps a message or row so hovering it plays that person's animated
    /// pictures. Only people who have one get the wrapper, so moving the
    /// pointer over everyone else costs nothing.
    fn hover_zone<'a>(&self, user: u64, content: impl Into<Element<'a, Message>>) -> Element<'a, Message> {
        if self.anim_mode != AnimMode::Hover || !self.anim_shown.iter().any(|(u, _)| *u == user) {
            return content.into();
        }
        mouse_area(content).on_enter(Message::Hover(user, true)).on_exit(Message::Hover(user, false)).into()
    }

    /// Whether this person's animated pictures play right now.
    fn animates(&self, user: u64) -> bool {
        match self.anim_mode {
            AnimMode::Off => false,
            AnimMode::Hover => self.hovered == Some(user),
            AnimMode::Always => self.focused,
        }
    }

    /// Whether anything on screen is animating, so the clock should tick.
    fn animating(&self) -> bool {
        self.anim_shown.iter().any(|(u, a)| self.animates(*u) && matches!(self.faces.get(a), Some(Img::Anim(_))))
    }

    /// The picture to draw for `url`: the current frame when it's animated
    /// and playing, otherwise the still picture.
    fn picture(&self, user: u64, url: &str) -> Option<image::Handle> {
        if self.animates(user)
            && let Some(a) = crate::model::animated_url(url)
            && let Some(Img::Anim(anim)) = self.faces.get(&a)
        {
            return Some(anim.frame(self.anim_ms).clone());
        }
        match self.faces.get(url) {
            Some(Img::Ready(h, _)) => Some(h.clone()),
            _ => None,
        }
    }

    /// Subscribes to the open server channel's member list. Discord answers
    /// with the whole first range, so the rows we held for that server (from
    /// another channel) are dropped rather than shown under the wrong one.
    fn subscribe_member_list(&mut self) {
        let Some(store) = &mut self.store else { return };
        let Some((guild, channel)) = self.channel.and_then(|c| Some((store.channels.get(&c)?.guild?, c))) else {
            return;
        };
        store.member_list.remove(&guild);
        crate::gateway::subscribe_member_list(guild, channel);
    }

    /// Asks for the roles of message authors we don't know yet, so their
    /// names get their role colours.
    fn ask_members(&mut self, channel: u64) {
        let Some(store) = &self.store else { return };
        let Some(gid) = store.channels.get(&channel).and_then(|c| c.guild) else {
            return;
        };
        let Some(list) = store.messages.get(&channel) else {
            return;
        };
        let mut ids: Vec<u64> = list.iter().map(|m| m.author_id).filter(|u| *u != 0 && !store.knows_member(gid, *u)).collect();
        ids.sort_unstable();
        ids.dedup();
        ids.retain(|u| self.asked_members.insert((gid, *u)));
        if !ids.is_empty() {
            crate::gateway::request_members(gid, &ids);
        }
    }

    /// Starts downloads for pictures in the open channel; forgets others when over budget.
    fn load_images(&mut self) -> Task<Message> {
        let faces = self.load_faces();
        let Some(id) = self.channel else { return faces };
        let Some(list) = self.store.as_ref().and_then(|s| s.messages.get(&id)) else {
            return faces;
        };
        let mut tasks = Vec::new();
        let mut keep = HashSet::new();
        // Only the newest messages and the ones scrolled to.
        for m in list.iter().rev().take(self.img_window) {
            for (i, a) in m.attachments.iter().enumerate() {
                // A closed spoiler isn't downloaded until it's opened.
                if spoiler_shut(&self.chat.revealed, m.id, i, &a.filename) {
                    continue;
                }
                if let Some(url) = &a.preview {
                    keep.insert(url.as_str());
                    if self.images.get(url).is_none() {
                        let (w, h) = model::fit(a.width, a.height);
                        let u = url.clone();
                        tasks.push((
                            u.clone(),
                            Task::perform(net::fetch_image(u.clone(), w, h), move |r| Message::ImageLoaded(u.clone(), r)),
                        ));
                    }
                }
            }
        }
        let mut emoji = self.emoji_pictures(list, self.img_window);
        if let Some(store) = &self.store {
            emoji.extend(complete::pictures(store, id, &self.composer));
        }
        for u in &emoji {
            keep.insert(u.as_str());
            if self.images.get(u).is_none() && !tasks.iter().any(|(x, _)| x == u) {
                let u = u.clone();
                tasks.push((u.clone(), Task::perform(net::fetch_image(u.clone(), 48, 48), move |r| Message::ImageLoaded(u.clone(), r))));
            }
        }
        let keep_owned: HashSet<String> = keep.iter().map(|s| s.to_string()).collect();
        let keep_ref: HashSet<&str> = keep_owned.iter().map(String::as_str).collect();
        self.images.prune(&keep_ref);
        let mut out = vec![faces];
        for (u, t) in tasks {
            self.images.map.insert(u, Img::Loading);
            out.push(t);
        }
        Task::batch(out)
    }

    // ---------- views ----------

    pub fn view(&self) -> Element<'_, Message> {
        if self.token.is_none() {
            return self.view_login();
        }
        let Some(store) = &self.store else {
            let label = match self.status {
                Status::Reconnecting(s) => format!("Can't reach Discord. Retrying in {s}s…"),
                _ => "Connecting…".into(),
            };
            return container(
                column![text(label).size(18).color(MUTED), button(text("Log out")).on_press(Message::Logout)]
                    .spacing(12)
                    .align_x(Alignment::Center),
            )
            .center(Length::Fill)
            .style(|_| bg(surface(BG)))
            .into();
        };
        if self.settings_open {
            return self.view_settings(store);
        }
        let dm_call = self.ui.call_open && self.voice.as_ref().is_some_and(|v| v.guild.is_none() && Some(v.channel) == self.channel);
        let main = if self.watching.is_some() {
            self.view_stream(store)
        } else if self.ui.quests_open {
            self.view_quests()
        } else if self.call_shown() {
            self.view_call(store, false)
        } else if self.channel.is_none() && self.guild.is_none() {
            self.view_friends(store)
        } else if dm_call {
            column![self.view_call(store, true), self.view_chat(store)].into()
        } else {
            self.view_chat(store)
        };
        let app = row![self.view_rail(store), self.view_channels(store), main];
        // A ring covers everything, as in Discord, until it's answered or
        // declined; the Quick Switcher sits over the app below that.
        let mut layers = iced::widget::Stack::new().push(app);
        if let Some(s) = self.switcher_view(store) {
            layers = layers.push(s);
        }
        if let Some(m) = self.menu_view(store) {
            layers = layers.push(m);
        }
        if let Some(p) = self.popout_view(store) {
            layers = layers.push(p);
        }
        if let Some(v) = self.viewer_view() {
            layers = layers.push(v);
        }
        if let Some(k) = self.shortcuts_view() {
            layers = layers.push(k);
        }
        if let Some(call) = self.incoming_call(store) {
            layers = layers.push(call);
        }
        layers.into()
    }

    fn view_login(&self) -> Element<'_, Message> {
        let l = &self.login;
        // Discord-like layout and colours, with rusdcord's own name and a spot for its logo.
        let label = |t: &'static str| text(t).size(12).font(BOLD).color(Color::from_rgb8(0xb5, 0xba, 0xc1));
        let field = |p: &str, v: &str| text_input(p, v).padding(10).size(15).style(login_input_style);
        let wide_button = |t: &'static str, msg: Option<Message>| {
            button(container(text(t).size(15).font(BOLD).color(Color::WHITE)).center_x(Length::Fill))
                .width(Length::Fill)
                .padding([11, 16])
                .style(|_, s| primary_style(s))
                .on_press_maybe(msg)
        };

        // Left: email + password (or the 2-step code), like Discord's main form.
        let mut left = column![
            container(logo(56.0)).center_x(Length::Fill),
            Space::new().height(4),
            container(text("Welcome back!").size(24).font(BOLD).color(Color::WHITE)).center_x(Length::Fill),
            container(text("Log in to rusdcord").size(15).color(Color::from_rgb8(0xb5, 0xba, 0xc1))).center_x(Length::Fill),
            Space::new().height(12),
        ]
        .spacing(6)
        .width(Length::Fill);
        if l.ticket.is_some() {
            left = left
                .push(label("2-STEP CODE"))
                .push(
                    field("6-digit code from your authenticator app", &l.code).on_input(Message::CodeChanged).on_submit(Message::LoginMfa),
                )
                .push(Space::new().height(10))
                .push(wide_button(if l.busy { "Checking…" } else { "Verify" }, (!l.busy).then_some(Message::LoginMfa)))
                .push(
                    button(text("Back").size(13).color(LINK))
                        .padding(0)
                        .style(|_, _| button::Style::default())
                        .on_press(Message::LoginBack),
                );
        } else {
            left = left
                .push(label("EMAIL OR PHONE NUMBER"))
                .push(field("", &l.email).on_input(Message::EmailChanged).on_submit(Message::LoginPassword))
                .push(Space::new().height(8))
                .push(label("PASSWORD"))
                .push(field("", &l.password).secure(true).on_input(Message::PasswordChanged).on_submit(Message::LoginPassword))
                .push(Space::new().height(14))
                .push(wide_button(if l.busy { "Logging in…" } else { "Log In" }, (!l.busy).then_some(Message::LoginPassword)));
        }
        if let Some(e) = &l.error {
            left = left
                .push(Space::new().height(4))
                .push(text(e.clone()).size(14).color(Color::from_rgb8(0xfa, 0x77, 0x7c)).shaping(text::Shaping::Advanced));
        }

        // Right: the QR code, like Discord's, with token login under it.
        let sub = Color::from_rgb8(0xb5, 0xba, 0xc1);
        let qr_box = |inner: Element<'static, Message>| {
            container(inner).width(QR_SIDE).height(QR_SIDE).center(QR_SIDE).style(|_| rounded(Color::WHITE, 8.0))
        };
        let small = |t: String| text(t).size(13).color(Color::from_rgb8(0x5c, 0x5e, 0x66)).center();
        let (qr_inner, qr_title, qr_sub): (Element<'_, Message>, &str, String) = match &l.qr {
            Qr::Waiting => (
                qr_box(small("Getting a code…".into()).into()).into(),
                "Log in with QR Code",
                "Scan this with the Discord mobile app to log in instantly.".into(),
            ),
            Qr::Code(h) => (
                qr_box(
                    iced::widget::image(h.clone())
                        .width(QR_SIDE - 16.0)
                        .height(QR_SIDE - 16.0)
                        .filter_method(image::FilterMethod::Nearest)
                        .into(),
                )
                .into(),
                "Log in with QR Code",
                "Scan this with the Discord mobile app to log in instantly.".into(),
            ),
            Qr::Scanned(name) => (
                qr_box(small("Scanned".into()).into()).into(),
                "Check your phone!",
                if name.is_empty() {
                    "Approve the login on your phone.".into()
                } else {
                    format!("Logging in as {name}. Approve it on your phone.")
                },
            ),
            Qr::Ended(why) => (
                qr_box(
                    column![
                        small(why.clone()),
                        button(text("New code").size(13).font(BOLD).color(Color::WHITE))
                            .padding([6, 12])
                            .style(|_, s| primary_style(s))
                            .on_press(Message::QrRetry)
                    ]
                    .spacing(10)
                    .padding(10)
                    .align_x(Alignment::Center)
                    .into(),
                )
                .into(),
                "Log in with QR Code",
                "Scan this with the Discord mobile app to log in instantly.".into(),
            ),
        };
        let right = column![
            container(qr_inner).center_x(Length::Fill),
            Space::new().height(6),
            container(text(qr_title).size(20).font(BOLD).color(Color::WHITE)).center_x(Length::Fill),
            container(text(qr_sub).size(14).color(sub).center().shaping(text::Shaping::Advanced)).center_x(Length::Fill),
            Space::new().height(10),
            label("OR USE A TOKEN"),
            field("", &l.token).secure(true).on_input(Message::TokenChanged).on_submit(Message::LoginToken),
            Space::new().height(6),
            wide_button("Log In with Token", Some(Message::LoginToken)),
            Space::new().height(10),
            text("Discord's terms don't allow third-party clients. Using one can get an account banned.").size(12).color(FAINT),
        ]
        .spacing(6)
        .width(Length::Fill);

        let card = container(row![left, right].spacing(48).height(Length::Shrink)).padding(32).max_width(784).style(|_| container::Style {
            background: Some(Background::Color(Color { a: 0.93, ..BG })),
            border: Border { radius: 12.0.into(), width: 1.0, color: Color { a: 0.08, ..Color::WHITE } },
            ..Default::default()
        });
        let wordmark =
            container(row![logo(30.0), text("rusdcord").size(18).font(BOLD).color(Color::WHITE)].spacing(10).align_y(Alignment::Center))
                .padding([20, 28]);
        if let Some(h) = &l.backdrop {
            return iced::widget::stack![
                iced::widget::image(h.clone()).width(Length::Fill).height(Length::Fill).content_fit(iced::ContentFit::Cover),
                container(card).center(Length::Fill).padding(24),
                wordmark,
            ]
            .into();
        }
        container(card)
            .center(Length::Fill)
            .padding(24)
            .style(|_| container::Style {
                background: Some(Background::Gradient(iced::Gradient::Linear(
                    iced::gradient::Linear::new(iced::Radians(2.4))
                        .add_stop(0.0, Color::from_rgb8(0x40, 0x4e, 0xed))
                        .add_stop(0.55, Color::from_rgb8(0x2a, 0x2f, 0x8a))
                        .add_stop(1.0, Color::from_rgb8(0x1e, 0x1f, 0x22)),
                ))),
                ..Default::default()
            })
            .into()
    }

    fn view_rail<'a>(&'a self, store: &'a Store) -> Element<'a, Message> {
        let dm_mentions = store.dm_unread();
        let mut col =
            column![self.rail_item(0, "Direct Messages", None, self.guild.is_none(), (false, dm_mentions), Message::SelectGuild(None))]
                .spacing(8)
                .padding([12, 0])
                .align_x(Alignment::Center);
        col = col.push(container(Space::new().width(32).height(2)).style(|_| bg(SELECTED)));
        for entry in store.rail() {
            let g = match entry {
                model::RailEntry::Guild(g) => g,
                model::RailEntry::Folder(f, guilds) => {
                    col = col.push(self.rail_folder(store, f, &guilds));
                    continue;
                }
            };
            let (unread, mentions) = store.guild_unread(g);
            let item = self.rail_item(
                g.id,
                &g.name,
                g.icon.as_deref(),
                self.guild == Some(g.id),
                (unread, mentions),
                Message::SelectGuild(Some(g.id)),
            );
            col = col.push(mouse_area(item).on_right_press(Message::Menu(menu::MenuMsg::Open(menu::Target::Guild(g.id)))));
        }
        container(scrollable(col).width(72).height(Length::Fill).direction(thin_scroll())).style(|_| bg(surface(BG_RAIL))).into()
    }

    fn view_channels<'a>(&'a self, store: &'a Store) -> Element<'a, Message> {
        let (title, ids): (String, &[u64]) = match self.guild.and_then(|g| store.guilds.iter().find(|x| x.id == g)) {
            Some(g) => (g.name.clone(), &g.channels),
            None => ("Direct Messages".into(), &store.dms),
        };
        if self.guild.is_none() {
            return self.side_column(store, self.dm_search(), self.dm_list(store));
        }
        let mut col = column![].spacing(1).padding([8, 8]);
        for id in ids {
            let Some(c) = store.channels.get(id) else {
                continue;
            };
            if !c.visible {
                continue;
            }
            // Forum posts live in their forum's list; the side shows only
            // the one that's open, as Discord does.
            if c.is_thread() && self.channel != Some(c.id) && c.parent.and_then(|p| store.channels.get(&p)).is_some_and(|p| p.kind == 15) {
                continue;
            }
            if c.kind == 4 {
                col = col.push(
                    container(text(c.name.to_uppercase()).size(11).font(BOLD).color(FAINT).shaping(text::Shaping::Advanced))
                        .padding(Padding { top: 12.0, right: 4.0, bottom: 4.0, left: 4.0 }),
                );
                continue;
            }
            let unread = store.is_unread(c) && !c.muted;
            let mentions = store.mentions(c.id);
            let selected = self.channel == Some(c.id);
            let prefix = match c.kind {
                0 => "# ",
                5 => "📢 ",
                2 | 13 => "🔊 ",
                15 | 16 => "💬 ",
                1 | 3 => "@ ",
                _ => "# ",
            };
            let color = if selected || unread {
                Color::WHITE
            } else if c.muted || !(c.is_text() || c.kind == 15) {
                FAINT
            } else {
                MUTED
            };
            // The icon is its own widget: inside one string, an Arabic name would
            // flip the paragraph to right-to-left and push the "#" to the far side.
            let icon: Element<'_, Message> = match c.kind {
                1 => self.dressed_face(
                    store,
                    c.dm_user.unwrap_or(c.id),
                    c.dm_user.and_then(|u| store.avatars.get(&u)).map(|a| &**a),
                    &c.name,
                    32.0,
                ),
                3 => face_placeholder(c.id, &c.name, 32.0),
                2 | 13 => image(crate::icons::get(crate::icons::Icon::Speaker, crate::icons::Tint::Muted)).width(18).height(18).into(),
                _ => text(prefix.trim_end()).size(15).color(FAINT).wrapping(text::Wrapping::None).into(),
            };
            let label = text(c.name.clone()).size(15).color(color).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None);
            let label = if unread { label.font(BOLD) } else { label };
            // A thread hangs under its channel, joined to it by a branch.
            let (icon, label) = if c.is_thread() { (text("└").size(15).color(FAINT).into(), label.size(14)) } else { (icon, label) };
            let mut r = row![icon, label].align_y(Alignment::Center).spacing(6);
            if c.is_thread() {
                r = row![Space::new().width(10), r].align_y(Alignment::Center);
            }
            if mentions > 0 {
                r = r.push(Space::new().width(Length::Fill)).push(badge(mentions));
            }
            let plate = c.dm_user.and_then(|u| store.looks.get(&u)).and_then(|l| Some((l.nameplate.as_deref()?, l.plate_color)));
            let content: Element<'_, Message> = match plate {
                Some((url, color)) => {
                    let mut st = iced::widget::Stack::new().push(container(r.width(Length::Fill)).padding([6, 8]));
                    if let Some(Img::Ready(h, _)) = self.faces.get(url) {
                        st = st.push_under(
                            image(h.clone())
                                .width(Length::Fill)
                                .height(Length::Fill)
                                .content_fit(iced::ContentFit::Cover)
                                .opacity(0.85_f32),
                        );
                    }
                    if let Some(c) = color {
                        let c = rgb(c);
                        st = st.push_under(container(Space::new()).width(Length::Fill).height(Length::Fill).style(move |_| {
                            container::Style {
                                background: Some(Background::Gradient(iced::Gradient::Linear(
                                    iced::gradient::Linear::new(iced::Radians(std::f32::consts::FRAC_PI_2))
                                        .add_stop(0.0, Color { a: 0.0, ..c })
                                        .add_stop(1.0, Color { a: 0.9, ..c }),
                                ))),
                                border: Border { radius: 4.0.into(), ..Border::default() },
                                ..Default::default()
                            }
                        }));
                    }
                    st.width(Length::Fill).clip(true).into()
                }
                None => container(r.width(Length::Fill)).padding([6, 8]).into(),
            };
            let in_here = self.voice.as_ref().is_some_and(|v| v.channel == c.id);
            let b = button(content).width(Length::Fill).padding(0).style(move |_, s| item_style(selected || in_here, s));
            let b = if c.is_text() {
                b.on_press(Message::SelectChannel(c.id))
            } else if c.kind == 2 {
                b.on_press(Message::JoinVoice(c.id))
            } else if c.kind == 15 {
                b.on_press(Message::Forum(forum::ForumMsg::Open(c.id)))
            } else {
                b
            };
            let b = mouse_area(b).on_right_press(Message::Menu(menu::MenuMsg::Open(menu::Target::Channel(c.id))));
            col = col.push(match c.dm_user {
                Some(u) => self.hover_zone(u, b),
                None => b.into(),
            });
            if c.kind == 2 {
                for (user, st) in store.voice_members(c.id) {
                    col = col.push(self.voice_member(store, user, st));
                }
            }
        }
        let top =
            container(text(title).size(16).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None))
                .padding([16, 16])
                .height(56)
                .width(Length::Fill);
        self.side_column(store, top.into(), col)
    }

    /// The side list's frame: its top (server name or DM search), the list,
    /// then the call panel and the account panel pinned to the bottom.
    fn side_column<'a>(
        &'a self,
        store: &'a Store,
        top: Element<'a, Message>,
        list: iced::widget::Column<'a, Message>,
    ) -> Element<'a, Message> {
        let mut side = column![
            top,
            container(Space::new().height(1)).width(Length::Fill).style(|_| bg(LINE)),
            scrollable(list).height(Length::Fill).direction(thin_scroll()),
        ];
        if let Some(panel) = self.voice_panel(store) {
            side = side.push(panel);
        }
        if let Some(menu) = self.status_menu() {
            side = side.push(container(menu).padding([0, 8]));
        }
        side = side.push(self.user_panel(store));
        container(side).width(250).height(Length::Fill).style(|_| bg(surface(BG_SIDE))).into()
    }

    /// Someone's screen share, filling the main area.
    fn view_stream<'a>(&'a self, store: &'a Store) -> Element<'a, Message> {
        let Some(w) = &self.watching else {
            return Space::new().into();
        };
        let name = store.name(w.user).to_string();
        let mut head = row![
            live_pill(),
            text(format!("Watching {name}")).size(16).font(BOLD).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None)
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if let Some((_, pw, ph)) = &self.stream_picture {
            head = head.push(text(format!("{pw}×{ph}")).size(12).color(FAINT));
        }
        match w.connected {
            Some(true) => head = head.push(text("End-to-end encrypted").size(12).color(GREEN)),
            Some(false) => head = head.push(text("Encrypted in transit").size(12).color(FAINT)),
            None => {}
        }
        head = head.push(Space::new().width(Length::Fill)).push(
            button(text("Stop watching").size(13))
                .padding([6, 12])
                .style(|_, s| call_style(Color::from_rgb8(0x4e, 0x50, 0x58), s))
                .on_press(Message::StopWatching),
        );
        let header = container(head).padding([10, 16]).width(Length::Fill).style(|_| bg(surface(BG)));
        let body: Element<'a, Message> = match &self.stream_picture {
            Some((h, _, _)) => {
                let h = h.clone();
                // The decoder shrinks pictures to this area, so a big screen
                // shown in a small window costs little to draw.
                iced::widget::responsive(move |size| {
                    crate::voice::set_view_size(size.width, size.height);
                    image(h.clone()).content_fit(iced::ContentFit::Contain).width(Length::Fill).height(Length::Fill).into()
                })
                .into()
            }
            None => {
                let msg = match (&w.problem, w.call.is_some(), w.connected) {
                    (Some(p), _, _) => p.clone(),
                    (None, false, _) | (None, true, None) => "Connecting to the stream…".into(),
                    (None, true, Some(_)) => "Waiting for the picture…".into(),
                };
                container(text(msg).size(15).color(MUTED)).center(Length::Fill).into()
            }
        };
        column![header, container(body).width(Length::Fill).height(Length::Fill).style(|_| bg(Color::BLACK))]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    fn view_chat<'a>(&'a self, store: &'a Store) -> Element<'a, Message> {
        let Some(cid) = self.channel else {
            return container(
                column![
                    logo(56.0),
                    Space::new().height(6),
                    text("Pick a conversation").size(20).font(BOLD).color(Color::WHITE),
                    text("Choose a direct message or a server on the left to start chatting.").size(14).color(MUTED),
                ]
                .spacing(6)
                .align_x(Alignment::Center),
            )
            .center(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Gradient(iced::Gradient::Linear(
                    iced::gradient::Linear::new(iced::Radians(std::f32::consts::PI))
                        .add_stop(0.0, surface(BG))
                        .add_stop(1.0, surface(Color::from_rgb8(0x2a, 0x2b, 0x3d))),
                ))),
                ..Default::default()
            })
            .into();
        };
        let ch = store.channels.get(&cid);
        let name = ch.map(|c| c.name.clone()).unwrap_or_default();
        let guild = ch.and_then(|c| c.guild);
        let header = self.chat_header(store, cid);
        if ch.is_some_and(|c| c.kind == 15) {
            return self.forum_view(store, header);
        }

        let mut col = column![].spacing(0).padding([8, 0]);
        if self.loading.contains(&cid) {
            col = col.push(container(text("Loading…").color(FAINT)).padding(16));
        } else if !self.no_more.contains(&cid) && store.messages.get(&cid).is_some_and(|l| !l.is_empty()) {
            col = col.push(
                container(button(text("Load older messages").size(13)).style(|_, s| item_style(false, s)).on_press(Message::LoadOlder))
                    .center_x(Length::Fill)
                    .padding(8),
            );
        }
        if let Some(e) = self.errors.get(&cid) {
            col = col.push(container(text(format!("Couldn't load messages: {e}")).color(RED)).padding(16));
        }
        if self.no_more.contains(&cid) {
            col = col.push(self.chat_beginning(store, cid));
        }
        if let Some(list) = store.messages.get(&cid) {
            let new_after = self.home.unread_from.filter(|(c, _)| *c == cid).map(|(_, last)| last);
            let mut prev: Option<&Msg> = None;
            for m in list {
                let day = model::local_day(m.id);
                let new_day = prev.is_none_or(|p| model::local_day(p.id) != day);
                if new_day && let Some(d) = day {
                    col = col.push(day_line(&model::day_label(d)));
                }
                let first_new = new_after.is_some_and(|last| m.id > last && prev.is_none_or(|p| p.id <= last));
                if first_new && m.author_id != store.me {
                    col = col.push(new_line());
                }
                let grouped = !new_day
                    && !first_new
                    && prev.is_some_and(|p| {
                        p.author_id == m.author_id && m.reply.is_none() && p.time.get(..13) == m.time.get(..13) && p.kind == 0
                    });
                col = col.push(self.view_message(store, m, guild, grouped));
                prev = Some(m);
            }
        }
        let messages = scrollable(col)
            .id(self.scroll.clone())
            .anchor_bottom()
            .on_scroll(Message::Scrolled)
            .height(Length::Fill)
            .width(Length::Fill)
            .direction(thin_scroll());
        let len = self.composer.chars().count();
        let rtl = starts_rtl([self.composer.as_str()]);
        let mut composer = row![
            self.plus_button(),
            crate::rtl_input::rtl_keys(
                text_input(&format!("Message {}{name}", if guild.is_some() { "#" } else { "@" }), &self.composer)
                    .id(self.input.clone())
                    .on_input(Message::Composer)
                    .on_submit(Message::Send)
                    .padding(12)
                    .size(15)
                    .align_x(if rtl { iced::alignment::Horizontal::Right } else { iced::alignment::Horizontal::Left })
                    .style(input_style),
                rtl,
            )
        ]
        .align_y(Alignment::Center)
        .spacing(4);
        if len > MAX_MESSAGE - 200 {
            composer =
                composer.push(text(format!("{}", MAX_MESSAGE as i64 - len as i64)).color(if len > MAX_MESSAGE { RED } else { MUTED }));
        }
        {
            use crate::icons::{Icon, Tint};
            let emoji_on = self.home.emoji_open;
            // Discord's GIF button is the word in a small rounded box.
            let gifs_on = self.gifs.is_some();
            let gif_button =
                button(container(text("GIF").size(11).font(BOLD).color(if gifs_on { Color::WHITE } else { MUTED })).padding([1, 4]).style(
                    move |_| container::Style {
                        border: Border { radius: 3.0.into(), width: 1.5, color: if gifs_on { Color::WHITE } else { MUTED } },
                        ..Default::default()
                    },
                ))
                .padding([8, 6])
                .style(|_, _| button::Style::default())
                .on_press(Message::Gifs(gifs::GifMsg::Toggle));
            composer = composer
                .push(ui::with_tip(gif_button, "GIFs"))
                .push(ui::with_tip(
                    icon_button(Icon::Smile, if emoji_on { Tint::Light } else { Tint::Muted }, false, Message::Home(HomeMsg::ToggleEmoji)),
                    "Emoji",
                ))
                .push(ui::with_tip(icon_button(Icon::Send, Tint::Muted, false, Message::Send), "Send"));
        }
        let mut bottom = column![].spacing(8);
        if let Some(p) = &self.pasted {
            bottom = bottom.push(
                container(
                    row![
                        image(p.thumb.clone()).height(72).content_fit(iced::ContentFit::Contain),
                        column![
                            text(p.filename).size(14).font(BOLD).color(TEXT),
                            text(format!("{}×{}  ·  {}", p.width, p.height, human_size(p.bytes.len() as u64))).size(12).color(MUTED),
                            text("Press Enter to send, with or without a message.").size(12).color(FAINT),
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        button(text("Remove").size(13)).padding([6, 12]).style(|_, s| item_style(false, s)).on_press(Message::PasteRemove),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center),
                )
                .padding(10)
                .style(|_| rounded(BG_SIDE, 8.0)),
            );
        }
        if let Some(e) = &self.paste_error {
            bottom = bottom.push(text(format!("Couldn't paste the picture: {e}")).size(13).color(RED));
        }
        if self.too_long {
            bottom = bottom.push(
                container(
                    row![
                        text(format!("This message is too long ({len}/{MAX_MESSAGE}). Send it as a text file instead?"))
                            .size(14)
                            .color(TEXT)
                            .width(Length::Fill),
                        button(text("Upload as message.txt").size(13))
                            .padding([6, 12])
                            .style(|_, s| primary_style(s))
                            .on_press(Message::UploadLong),
                        button(text("Cancel").size(13)).padding([6, 12]).style(|_, s| item_style(false, s)).on_press(Message::CancelLong),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding([8, 12])
                .style(|_| rounded(BG_SIDE, 8.0)),
            );
        }
        for extra in self.composer_extras() {
            bottom = bottom.push(extra);
        }
        let composer =
            container(composer).padding(Padding { top: 0.0, right: 4.0, bottom: 0.0, left: 14.0 }).style(|_| rounded(BG_INPUT, 8.0));
        if let Some(r) = self.reply_bar() {
            bottom = bottom.push(r);
        }
        if self.reading_old {
            bottom = bottom.push(jump_bar());
        }
        if let Some(list) = self.suggestion_list(store, cid) {
            bottom = bottom.push(list);
        }
        if let Some(picker) = self.emoji_picker().or_else(|| self.gif_picker()) {
            bottom = bottom.push(container(picker).align_right(Length::Fill));
        }
        // A channel I can read but not write in, such as #rules, shows
        // Discord's own line where the box would be.
        let composer: Element<'_, Message> = if store.channels.get(&cid).is_some_and(|c| c.read_only) {
            container(text("You do not have permission to send messages in this channel.").size(15).color(FAINT))
                .padding([12, 14])
                .width(Length::Fill)
                .style(|_| rounded(BG_INPUT, 8.0))
                .into()
        } else {
            composer.into()
        };
        bottom = bottom.push(column![composer, self.under_composer(cid)]);
        let chat = column![messages, container(bottom).padding(Padding { top: 0.0, right: 16.0, bottom: 4.0, left: 16.0 })];
        // Search results and pinned messages float over the top right of the chat.
        // Always a stack, even with nothing over the chat: the widget tree
        // keeps its shape, so opening a popup doesn't reset the scroll.
        let popup: Element<'a, Message> = match self.chat_popup(store, cid) {
            Some(p) => container(p).align_right(Length::Fill).padding([8, 16]).into(),
            None => Space::new().into(),
        };
        let chat: Element<'a, Message> = iced::widget::Stack::new().push(chat).push(popup).into();
        let mut body = row![container(chat).width(Length::Fill).height(Length::Fill).style(|_| bg(surface(BG)))];
        if let Some(panel) = self.side_panel(store, cid) {
            body = body.push(panel);
        }
        column![header, container(Space::new().height(1)).width(Length::Fill).style(|_| bg(LINE)), body]
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    }

    /// "This is the beginning…", over the oldest message once there's
    /// nothing older to load.
    fn chat_beginning<'a>(&'a self, store: &'a Store, cid: u64) -> Element<'a, Message> {
        let Some(c) = store.channels.get(&cid) else { return Space::new().into() };
        let (big, title, line): (Element<'a, Message>, String, String) = match c.kind {
            1 => (
                match c.dm_user {
                    Some(u) => self.dressed_face(store, u, store.avatars.get(&u).map(|a| &**a), &c.name, 80.0),
                    None => face_placeholder(c.id, &c.name, 80.0),
                },
                c.name.clone(),
                format!("This is the beginning of your direct message history with {}.", c.name),
            ),
            3 => (face_placeholder(c.id, &c.name, 80.0), c.name.clone(), format!("Welcome to the beginning of the {} group.", c.name)),
            10..=12 => (
                container(text("#").size(44).color(Color::WHITE)).center(68).style(|_| rounded(BG_INPUT, 34.0)).into(),
                c.name.clone(),
                "This is the start of the thread.".to_owned(),
            ),
            _ => (
                container(text("#").size(44).color(Color::WHITE)).center(68).style(|_| rounded(BG_INPUT, 34.0)).into(),
                format!("Welcome to #{}!", c.name),
                format!("This is the start of the #{} channel.", c.name),
            ),
        };
        container(
            column![
                big,
                text(title).size(28).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced),
                text(line).size(15).color(MUTED).shaping(text::Shaping::Advanced),
            ]
            .spacing(8),
        )
        .padding(Padding { top: 24.0, right: 16.0, bottom: 12.0, left: 16.0 })
        .into()
    }

    fn view_message<'a>(&'a self, store: &'a Store, m: &'a Msg, guild: Option<u64>, grouped: bool) -> Element<'a, Message> {
        let mentions_me = store.mentions_me(m);
        let mut body = column![].spacing(4);
        if !grouped {
            if let Some(r) = &m.reply {
                // Separate pieces, so an Arabic name doesn't turn the whole line right to left.
                let quote = row![
                    text("↱").size(12).color(FAINT),
                    text(r.author.to_string())
                        .size(12)
                        .font(BOLD)
                        .color(MUTED)
                        .shaping(text::Shaping::Advanced)
                        .wrapping(text::Wrapping::None),
                    text(r.snippet.clone()).size(12).color(FAINT).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
                ]
                .spacing(6);
                // Clicking the quote jumps up to the message it answers, as in Discord.
                let to = Message::Jump(m.channel_id, r.id);
                body = body.push(mouse_area(quote).on_press(to).interaction(iced::mouse::Interaction::Pointer));
            }
            let name_color = store.name_color(guild, m.author_id).map(rgb).unwrap_or(Color::WHITE);
            let card = Message::Popout(Some((m.author_id, guild)));
            let name = text(m.author.to_string()).font(BOLD).color(name_color).shaping(text::Shaping::Advanced);
            let mut head = row![
                mouse_area(name)
                    .on_press(card)
                    .on_right_press(person_menu(m.author_id, guild))
                    .interaction(iced::mouse::Interaction::Pointer)
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if let Some(look) = store.looks.get(&m.author_id)
                && let Some(tag) = &look.tag
            {
                head = head.push(self.server_tag(tag, look.badge.as_deref()));
            }
            head = head.push(text(m.time.clone()).size(12).color(FAINT));
            body = body.push(head);
        }
        let content = if m.kind != 0 && m.kind != 19 && m.content.is_empty() { system_text(m.kind) } else { m.content.clone() };
        if m.forwarded {
            body = body.push(text("↪  Forwarded").size(13).font(Font { style: font::Style::Italic, ..Font::DEFAULT }).color(FAINT));
        }
        if let Some(t) = self.message_text(store, m, guild, content) {
            body = body.push(t);
        }
        let uploading = m.pending == Some(false) && m.nonce.as_ref().is_some_and(|n| self.uploads.contains_key(n));
        if uploading && let Some(nonce) = &m.nonce {
            body = body.push(self.upload_card(m, nonce));
        }
        for (i, a) in m.attachments.iter().enumerate().filter(|_| !uploading) {
            if let Some((secs, levels)) = &a.voice {
                body = body.push(self.voice_bubble(a, *secs, levels));
                continue;
            }
            match &a.preview {
                Some(_) if spoiler_shut(&self.chat.revealed, m.id, i, &a.filename) => {
                    let (w, h) = model::fit(a.width, a.height);
                    let cover =
                        container(container(text("SPOILER").size(13).font(BOLD).color(Color::WHITE)).padding([4, 10]).style(|_| {
                            container::Style {
                                background: Some(Background::Color(Color::from_rgba8(0, 0, 0, 0.6))),
                                border: Border { radius: 12.0.into(), ..Border::default() },
                                ..Default::default()
                            }
                        }))
                        .center_x(w)
                        .center_y(h)
                        .style(|_| rounded(BG_RAIL, 8.0));
                    let open = Message::Chat(ChatMsg::Tap(chat::Tap::Spoiler(m.id, spoiler_key(i))));
                    body = body.push(mouse_area(cover).on_press(open).interaction(iced::mouse::Interaction::Pointer));
                }
                Some(url) => {
                    let (w, h) = model::fit(a.width, a.height);
                    let inner: Element<'_, Message> = match self.images.get(url) {
                        Some(Img::Ready(handle, _)) => image(handle.clone()).width(w).height(h).into(),
                        Some(Img::Failed) => {
                            container(text(format!("🖼 {}", a.filename)).color(LINK).shaping(text::Shaping::Advanced)).padding(8).into()
                        }
                        _ => container(Space::new()).width(w).height(h).style(|_| bg(BG_INPUT)).into(),
                    };
                    // A video's still gets a play button; we don't decode video in
                    // the chat (it would cost far more memory than a picture), so
                    // it plays in the system's own player.
                    let (inner, open) = if a.video {
                        let play = container(text("▶").size(22).color(Color::WHITE).shaping(text::Shaping::Advanced))
                            .center_x(56)
                            .center_y(56)
                            .style(|_| rounded(Color::from_rgba8(0, 0, 0, 0.6), 28.0));
                        let still = iced::widget::Stack::new().push(inner).push(container(play).center_x(w).center_y(h));
                        (still.into(), Message::Open(a.url.clone()))
                    } else {
                        let view = viewer::ViewMsg::Open {
                            preview: url.clone(),
                            full: a.full().unwrap_or_else(|| url.clone()),
                            link: a.url.clone(),
                            name: a.filename.clone(),
                        };
                        (inner, Message::View(view))
                    };
                    body = body.push(mouse_area(inner).on_press(open).interaction(iced::mouse::Interaction::Pointer));
                }
                None => {
                    body = body.push(
                        button(text(format!("📎 {}  ({})", a.filename, human_size(a.size))).color(LINK).shaping(text::Shaping::Advanced))
                            .padding([8, 12])
                            .style(|_, s| match s {
                                button::Status::Hovered => button::Style {
                                    background: Some(Background::Color(HOVER)),
                                    text_color: TEXT,
                                    border: Border { radius: 6.0.into(), ..Border::default() },
                                    ..Default::default()
                                },
                                _ => button::Style {
                                    background: Some(Background::Color(BG_SIDE)),
                                    text_color: TEXT,
                                    border: Border { radius: 6.0.into(), ..Border::default() },
                                    ..Default::default()
                                },
                            })
                            .on_press(Message::Open(a.url.clone())),
                    );
                }
            }
        }
        for e in &m.embeds {
            body = body.push(embed_view(e));
        }
        if let Some(p) = self.poll_view(m) {
            body = body.push(p);
        }
        if let Some(t) = thread_chip(m) {
            body = body.push(t);
        }
        if let Some(r) = self.reactions(m) {
            body = body.push(r);
        }
        let pad_top = if grouped { 2 } else { 12 };
        let left: Element<'_, Message> = if grouped {
            Space::new().width(48).into()
        } else {
            let face = self.dressed_face(store, m.author_id, m.avatar.as_deref(), &m.author, 40.0);
            mouse_area(face)
                .on_press(Message::Popout(Some((m.author_id, guild))))
                .on_right_press(person_menu(m.author_id, guild))
                .interaction(iced::mouse::Interaction::Pointer)
                .into()
        };
        let flash = self.flash_of(m.id);
        let mut row =
            container(row![Space::new().width(12), left, Space::new().width(10), body.width(Length::Fill), Space::new().width(16)])
                .padding(Padding { top: pad_top as f32, right: 0.0, bottom: 2.0, left: 0.0 })
                .width(Length::Fill)
                .style(move |_| {
                    if flash > 0.0 {
                        bg(Color { a: 0.25 * flash, ..MENTION_FG })
                    } else if mentions_me {
                        bg(MENTION_ROW)
                    } else {
                        container::Style::default()
                    }
                });
        if self.flash.is_some_and(|(f, _)| f == m.id) {
            row = row.id(jump::TARGET);
        }
        self.with_tools(store, m, row.into())
    }
}

// ---------- small widgets & styles ----------

/// One option of a small segmented choice in Settings.
fn choice<'a>(label: &'a str, on: bool, msg: Message) -> Element<'a, Message> {
    button(text(label).size(12)).padding([3, 8]).style(move |_, s| item_style(on, s)).on_press(msg).into()
}

fn bg(c: Color) -> container::Style {
    container::Style { background: Some(Background::Color(c)), ..Default::default() }
}

fn rounded(c: Color, radius: f32) -> container::Style {
    container::Style {
        background: Some(Background::Color(c)),
        border: Border { radius: radius.into(), ..Border::default() },
        ..Default::default()
    }
}

/// Hover and press look the same, like Discord's buttons.
fn hot(s: button::Status) -> bool {
    matches!(s, button::Status::Hovered | button::Status::Pressed)
}

/// The composer has no focus edge: like Discord's, it is always the place you type.
fn input_style(_: &Theme, status: text_input::Status) -> text_input::Style {
    field_style(status, BG_INPUT, BG_INPUT, 8.0)
}

/// The sign-in fields follow Discord's login page: darker, squarer, blue when focused.
fn login_input_style(_: &Theme, status: text_input::Status) -> text_input::Style {
    field_style(status, BG_RAIL, LINK, 3.0)
}

/// A text field that shows focus as a coloured edge; unfocused, the edge
/// matches the fill so the size doesn't change.
fn field_style(status: text_input::Status, fill: Color, focus: Color, radius: f32) -> text_input::Style {
    let edge = if matches!(status, text_input::Status::Focused { .. }) { focus } else { fill };
    text_input::Style {
        background: Background::Color(fill),
        border: Border { color: edge, width: 1.0, radius: radius.into() },
        icon: MUTED,
        placeholder: FAINT,
        value: TEXT,
        selection: Color::from_rgba8(0x58, 0x65, 0xf2, 0.5),
    }
}

fn item_style(selected: bool, s: button::Status) -> button::Style {
    let background = if selected {
        Some(Background::Color(SELECTED))
    } else if hot(s) {
        Some(Background::Color(HOVER))
    } else {
        None
    };
    button::Style { background, text_color: TEXT, border: Border { radius: 4.0.into(), ..Border::default() }, ..Default::default() }
}

/// Stand-in for the rusdcord logo, which is still being designed; the one
/// place to swap for the picture later. `side` is the square's size in pixels.
/// The rusdcord mark, painted at twice its size so it stays sharp on HiDPI.
fn logo<'a>(side: f32) -> Element<'a, Message> {
    let px = (side * 2.0) as u32;
    image(image::Handle::from_rgba(px, px, crate::logo::rgba(px))).width(side).height(side).into()
}

fn primary_style(s: button::Status) -> button::Style {
    let c = if hot(s) { Color::from_rgb8(0x47, 0x52, 0xc4) } else { ACCENT };
    button::Style {
        background: Some(Background::Color(c)),
        text_color: Color::WHITE,
        border: Border { radius: 4.0.into(), ..Border::default() },
        ..Default::default()
    }
}

fn thin_scroll() -> scrollable::Direction {
    scrollable::Direction::Vertical(scrollable::Scrollbar::new().width(6).scroller_width(6).margin(1))
}

/// The thin rule with the date on it between days in a chat.
fn day_line<'a>(label: &str) -> Element<'a, Message> {
    let rule = || container(Space::new().height(1)).width(Length::Fill).style(|_| bg(LINE));
    container(row![rule(), text(label.to_owned()).size(12).font(BOLD).color(FAINT), rule()].spacing(8).align_y(Alignment::Center))
        .padding([12, 16])
        .into()
}

/// The red line over the first message that arrived since we last read here.
fn new_line<'a>() -> Element<'a, Message> {
    let rule = || container(Space::new().height(1)).width(Length::Fill).style(|_| bg(NEW));
    container(
        row![rule(), container(text("NEW").size(10).font(BOLD).color(Color::WHITE)).padding([1, 5]).style(|_| rounded(NEW, 4.0))]
            .align_y(Alignment::Center),
    )
    .padding(Padding { top: 6.0, right: 16.0, bottom: 6.0, left: 16.0 })
    .into()
}

fn badge<'a>(n: u32) -> Element<'a, Message> {
    container(text(if n > 99 { "99+".into() } else { n.to_string() }).size(11).font(BOLD).color(Color::WHITE))
        .padding([1, 6])
        .style(|_| rounded(RED, 8.0))
        .into()
}

impl App {
    /// A profile picture with its avatar decoration around it, in a square
    /// 1.2 times the picture's size, the way Discord draws it.
    fn dressed_face<'a>(&self, store: &Store, id: u64, url: Option<&str>, name: &str, size: f32) -> Element<'a, Message> {
        let slot = (size * 1.2).round();
        let face = container(self.face(id, url, name, size)).center(slot);
        let deco = store.looks.get(&id).and_then(|l| l.decoration.as_deref()).and_then(|d| self.picture(id, d));
        match deco {
            Some(h) => iced::widget::Stack::new().push(face).push(image(h).width(slot).height(slot)).into(),
            None => face.into(),
        }
    }

    /// The small server tag pill shown after a name.
    fn server_tag<'a>(&self, tag: &str, badge: Option<&str>) -> Element<'a, Message> {
        let mut r = row![].spacing(3).align_y(Alignment::Center);
        if let Some(Img::Ready(h, _)) = badge.and_then(|b| self.faces.get(b)) {
            r = r.push(image(h.clone()).width(14).height(14));
        }
        r = r.push(text(tag.to_owned()).size(12).font(BOLD).color(TEXT).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None));
        container(r).padding([1, 5]).style(|_| rounded(BG_SIDE, 4.0)).into()
    }

    fn face<'a>(&self, id: u64, url: Option<&str>, name: &str, size: f32) -> Element<'a, Message> {
        if let Some(h) = url.and_then(|u| self.picture(id, u)) {
            return image(h).width(size).height(size).into();
        }
        face_placeholder(id, name, size)
    }
}

/// A small square button holding one icon, for the voice controls. `on`
/// tints it red because the toggles it's used for (mute, deafen) are warnings.
fn icon_button<'a>(icon: crate::icons::Icon, tint: crate::icons::Tint, on: bool, msg: Message) -> iced::widget::Button<'a, Message> {
    button(container(image(crate::icons::get(icon, tint)).width(20).height(20)).center(32))
        .padding(0)
        .style(move |_, s| button::Style {
            background: if on {
                Some(Background::Color(Color::from_rgba8(0xf2, 0x3f, 0x43, 0.15)))
            } else if hot(s) {
                Some(Background::Color(HOVER))
            } else {
                None
            },
            border: Border { radius: 6.0.into(), ..Border::default() },
            ..Default::default()
        })
        .on_press(msg)
}

impl App {
    /// One person under a voice channel: picture (ringed green while they
    /// talk), name, and whether they're muted, deafened or streaming.
    fn voice_member<'a>(&'a self, store: &'a Store, user: u64, st: model::VoiceState) -> Element<'a, Message> {
        use crate::icons::{Icon, Tint};
        let name = store.name(user).to_string();
        let talking = self.speaking.contains(&user) && self.voice.as_ref().is_some_and(|v| v.channel == st.channel);
        let face =
            container(self.face(user, store.avatars.get(&user).map(|a| &**a), &name, 22.0)).center(26).style(move |_| container::Style {
                border: Border { color: if talking { GREEN } else { Color::TRANSPARENT }, width: 2.0, radius: 13.0.into() },
                ..Default::default()
            });
        let mut r = row![
            face,
            text(name)
                .size(13)
                .color(if talking { Color::WHITE } else { MUTED })
                .shaping(text::Shaping::Advanced)
                .wrapping(text::Wrapping::None),
            Space::new().width(Length::Fill),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        if st.streaming {
            let pill = container(text("LIVE").size(10).font(BOLD).color(Color::WHITE)).padding([1, 5]).style(|_| rounded(RED, 4.0));
            // Someone else's share: a click watches it.
            if user == store.me {
                r = r.push(pill);
            } else {
                r = r.push(button(pill).padding(0).style(|_, _| button::Style::default()).on_press(Message::Watch(st.channel, user)));
            }
        }
        if st.deafened {
            r = r.push(image(crate::icons::get(Icon::HeadphonesOff, Tint::Red)).width(15).height(15));
        } else if st.muted {
            r = r.push(image(crate::icons::get(Icon::MicOff, Tint::Red)).width(15).height(15));
        }
        container(r).padding(Padding { top: 2.0, right: 8.0, bottom: 2.0, left: 30.0 }).into()
    }

    /// The panel above the footer: an incoming call, the call we're in, or why
    /// the last one ended.
    fn voice_panel<'a>(&'a self, store: &'a Store) -> Option<Element<'a, Message>> {
        use crate::icons::{Icon, Tint};
        let mut col = column![].spacing(8);
        for (channel, _) in self.ringing.iter().filter(|(c, _)| self.voice.as_ref().is_none_or(|v| v.channel != **c)) {
            let who = store.channels.get(channel).map(|c| c.name.clone()).unwrap_or_else(|| "Someone".into());
            col = col.push(
                column![
                    text("Incoming call").size(12).font(BOLD).color(GREEN),
                    text(who).size(14).color(Color::WHITE).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
                    row![
                        button(text("Join").size(13))
                            .padding([5, 12])
                            .style(|_, s| call_style(GREEN, s))
                            .on_press(Message::JoinVoice(*channel)),
                        button(text("Decline").size(13))
                            .padding([5, 12])
                            .style(|_, s| call_style(RED, s))
                            .on_press(Message::DeclineCall(*channel)),
                    ]
                    .spacing(6),
                ]
                .spacing(4),
            );
        }
        if let Some(v) = &self.voice {
            let (state, color) = match v.connected {
                Some(_) => ("Voice connected", GREEN),
                None => ("Connecting…", IDLE),
            };
            let place = match store.channels.get(&v.channel) {
                Some(c) => match c.guild.and_then(|g| store.guilds.iter().find(|x| x.id == g)) {
                    Some(g) => format!("{} / {}", c.name, g.name),
                    None => c.name.clone(),
                },
                None => "Call".into(),
            };
            let mut info = column![
                text(state).size(13).font(BOLD).color(color),
                text(place).size(12).color(MUTED).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
            ]
            .spacing(1);
            match v.connected {
                Some(true) => info = info.push(text("End-to-end encrypted").size(11).color(GREEN)),
                Some(false) => info = info.push(text("Encrypted in transit").size(11).color(FAINT)),
                None => {}
            }
            if let Some(p) = &v.problem {
                info = info.push(text(p.clone()).size(11).color(IDLE));
            }
            if let Some(sh) = &self.sharing {
                let detail = match (sh.connected, sh.size) {
                    (Some(_), Some((w, h, fps))) => {
                        format!("Sharing your screen · {w}×{h} · {} fps", fps.round())
                    }
                    (Some(_), None) => "Sharing your screen".into(),
                    (None, _) => "Starting screen share…".into(),
                };
                info = info.push(row![live_pill(), text(detail).size(11).color(Color::WHITE)].spacing(6).align_y(Alignment::Center));
                if let Some(p) = &sh.problem {
                    info = info.push(text(p.clone()).size(11).color(IDLE));
                }
            } else if self.picking {
                info = info.push(text("Choose a screen or window to share…").size(11).color(MUTED));
            } else if let Some(n) = &self.stream_note {
                info = info.push(text(n.clone()).size(11).color(MUTED).shaping(text::Shaping::Advanced));
            }
            let (mute, deaf) = (self.self_mute || self.self_deaf, self.self_deaf);
            let sharing = self.sharing.is_some();
            // Clicking the call's name opens the call screen, as in Discord.
            let open = button(info)
                .width(Length::Fill)
                .padding([2, 4])
                .on_press(Message::Ui(UiMsg::ShowCall(true)))
                .style(|_, s| item_style(false, s));
            col = col.push(open).push(
                row![
                    icon_button(
                        if mute { Icon::MicOff } else { Icon::Mic },
                        if mute { Tint::Red } else { Tint::Light },
                        mute,
                        Message::ToggleMute
                    ),
                    icon_button(
                        if deaf { Icon::HeadphonesOff } else { Icon::Headphones },
                        if deaf { Tint::Red } else { Tint::Light },
                        deaf,
                        Message::ToggleDeafen
                    ),
                    icon_button(
                        Icon::Screen,
                        if sharing { Tint::Red } else { Tint::Light },
                        sharing,
                        if sharing { Message::StopSharing } else { Message::ShareScreen }
                    ),
                    Space::new().width(Length::Fill),
                    button(container(image(crate::icons::get(Icon::Phone, Tint::Light)).width(20).height(20)).center(32))
                        .padding(0)
                        .style(|_, s| call_style(RED, s))
                        .on_press(Message::LeaveVoice),
                ]
                .spacing(4)
                .align_y(Alignment::Center),
            );
        } else if let Some(note) = &self.voice_note {
            col = col.push(text(format!("Call ended: {note}")).size(12).color(MUTED).shaping(text::Shaping::Advanced));
        } else if self.ringing.is_empty() {
            return None;
        }
        Some(
            container(col)
                .padding([10, 10])
                .width(Length::Fill)
                .style(|_| container::Style {
                    background: Some(Background::Color(surface(Color::from_rgb8(0x23, 0x24, 0x28)))),
                    border: Border { color: Color::from_rgba8(0, 0, 0, 0.35), width: 1.0, radius: 0.0.into() },
                    ..Default::default()
                })
                .into(),
        )
    }
}

fn live_pill<'a>() -> Element<'a, Message> {
    container(text("LIVE").size(10).font(BOLD).color(Color::WHITE)).padding([1, 5]).style(|_| rounded(RED, 4.0)).into()
}

/// Words for why a screen share ended, from Discord's STREAM_DELETE reason.
fn stream_end_reason(reason: Option<&str>, mine: bool) -> String {
    match (reason, mine) {
        (Some("unauthorized"), _) => "Discord didn't allow the screen share".into(),
        (Some("stream_full"), _) => "That stream is full".into(),
        (_, true) => "Screen share ended".into(),
        (_, false) => "The stream ended".into(),
    }
}

fn call_style(c: Color, s: button::Status) -> button::Style {
    let c = if hot(s) { Color { r: c.r * 0.85, g: c.g * 0.85, b: c.b * 0.85, a: 1.0 } } else { c };
    button::Style {
        background: Some(Background::Color(c)),
        text_color: Color::WHITE,
        border: Border { radius: 6.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// One message's files on their way up.
struct Uploading {
    /// File bytes the connection has taken so far.
    sent: std::sync::Arc<std::sync::atomic::AtomicU64>,
    total: u64,
    abort: iced::task::Handle,
}

/// Right-click on someone's name or picture opens their menu.
fn person_menu(user: u64, guild: Option<u64>) -> Message {
    Message::Menu(menu::MenuMsg::Open(menu::Target::User(user, guild)))
}

fn rgb(c: u32) -> Color {
    Color::from_rgb8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

/// A coloured circle with the first letter, while a profile picture loads or
/// when the person has none. The colour comes from the id so it never changes.
fn face_placeholder<'a>(id: u64, name: &str, size: f32) -> Element<'a, Message> {
    const COLORS: [Color; 6] = [
        Color::from_rgb8(0x58, 0x65, 0xf2),
        Color::from_rgb8(0x75, 0x7e, 0x8a),
        Color::from_rgb8(0x3b, 0xa5, 0x5c),
        Color::from_rgb8(0xfa, 0xa6, 0x1a),
        Color::from_rgb8(0xed, 0x42, 0x45),
        Color::from_rgb8(0xeb, 0x45, 0x9f),
    ];
    let c = COLORS[((id >> 22) % 6) as usize];
    let letter: String = name.chars().find(|c| c.is_alphanumeric()).map(|c| c.to_uppercase().collect()).unwrap_or_default();
    container(text(letter).size(size * 0.42).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced))
        .center(size)
        .style(move |_| rounded(c, size / 2.0))
        .into()
}

fn has_rtl(s: &str) -> bool {
    s.chars().any(is_rtl_char)
}

/// Paragraph direction by the first strong letter (Unicode bidi rules P2/P3):
/// true when the first letter in the text is right-to-left.
fn starts_rtl<'a>(parts: impl IntoIterator<Item = &'a str>) -> bool {
    for part in parts {
        for c in part.chars() {
            if is_rtl_char(c) {
                return true;
            }
            if c.is_alphabetic() {
                return false;
            }
        }
    }
    false
}

fn is_rtl_char(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF | 0x10800..=0x10FFF | 0x1E800..=0x1EFFF)
}

fn initials(name: &str) -> String {
    let s: String = name.split_whitespace().filter_map(|w| w.chars().find(|c| c.is_alphanumeric())).take(3).collect();
    if s.is_empty() { name.chars().take(2).collect() } else { s }
}

fn human_size(n: u64) -> String {
    match n {
        0 => "file".into(),
        n if n < 1024 => format!("{n} B"),
        n if n < 1024 * 1024 => format!("{:.1} KB", n as f64 / 1024.0),
        n => format!("{:.1} MB", n as f64 / 1024.0 / 1024.0),
    }
}

fn system_text(kind: u8) -> String {
    match kind {
        1 => "added someone to the group",
        2 => "removed someone from the group",
        3 => "started a call",
        4 => "changed the channel name",
        6 => "pinned a message",
        7 => "joined the server",
        8 => "boosted the server",
        _ => "",
    }
    .into()
}

/// The box under a message that started a thread: its name and how many
/// replies it has, opening the thread when pressed, as in Discord.
fn thread_chip(m: &Msg) -> Option<Element<'_, Message>> {
    let (id, name, count) = m.thread.as_deref()?;
    let replies = match count {
        1 => "1 Message ›".to_owned(),
        n => format!("{n} Messages ›"),
    };
    let body = column![
        text(name.clone()).size(14).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced),
        text(replies).size(13).color(LINK),
    ]
    .spacing(2);
    Some(
        button(body)
            .padding([8, 12])
            .width(Length::Shrink)
            .style(|_, s| button::Style {
                background: Some(Background::Color(if hot(s) { BG_INPUT } else { BG_SIDE })),
                border: Border { radius: 8.0.into(), ..Border::default() },
                ..Default::default()
            })
            .on_press(Message::OpenThread(*id, m.channel_id, name.clone()))
            .into(),
    )
}

/// The bar over the message box while reading far back, as in Discord.
fn jump_bar<'a>() -> Element<'a, Message> {
    let jump = button(text("Jump To Present").size(13).font(BOLD).color(Color::WHITE))
        .padding([2, 8])
        .style(|_, s| button::Style {
            background: hot(s).then_some(Background::Color(Color::from_rgba8(0xff, 0xff, 0xff, 0.12))),
            border: Border { radius: 4.0.into(), ..Border::default() },
            ..Default::default()
        })
        .on_press(Message::JumpToPresent);
    container(row![text("You're viewing older messages").size(13).color(Color::WHITE).width(Length::Fill), jump].align_y(Alignment::Center))
        .padding([4, 12])
        .style(|_| rounded(ACCENT, 8.0))
        .into()
}

/// Spoilered pictures share the revealed set with spoilered text, numbered
/// from here up so the two never clash.
fn spoiler_key(attachment: usize) -> u16 {
    1000 + attachment as u16
}

/// A picture sent as a spoiler (Discord marks it by a "SPOILER_" name) that
/// hasn't been clicked open yet.
fn spoiler_shut(revealed: &HashSet<(u64, u16)>, message: u64, attachment: usize, name: &str) -> bool {
    name.starts_with("SPOILER_") && !revealed.contains(&(message, spoiler_key(attachment)))
}

/// One embed card, drawn like Discord's: a coloured stripe on the left,
/// then author, title, text, fields and footer, each only when present.
fn embed_view(e: &model::Embed) -> Element<'_, Message> {
    let shaped = |t: &str, size: f32, color: Color| text(t.to_owned()).size(size).color(color).shaping(text::Shaping::Advanced);
    let mut card = column![].spacing(4);
    if let Some(a) = &e.author {
        card = card.push(shaped(a, 13.0, TEXT).font(BOLD));
    }
    if let Some(t) = &e.title {
        let t = shaped(t, 15.0, if e.url.is_some() { LINK } else { TEXT }).font(BOLD);
        card = card.push(match &e.url {
            Some(u) => Element::from(mouse_area(t).on_press(Message::Open(u.clone())).interaction(iced::mouse::Interaction::Pointer)),
            None => t.into(),
        });
    }
    if let Some(d) = &e.description {
        card = card.push(shaped(d, 13.0, MUTED));
    }
    // Inline fields share a row, up to three across, as Discord lays them out;
    // a field that isn't inline always starts a row of its own.
    let mut rows: Vec<Vec<&(String, String, bool)>> = Vec::new();
    for f in &e.fields {
        match rows.last_mut() {
            Some(last) if f.2 && last.len() < 3 && last.iter().all(|g| g.2) => last.push(f),
            _ => rows.push(vec![f]),
        }
    }
    for fields in rows {
        let mut line = row![].spacing(16);
        for (name, value, _) in fields {
            line = line.push(column![shaped(name, 13.0, TEXT).font(BOLD), shaped(value, 13.0, MUTED)].spacing(2).width(Length::Fill));
        }
        card = card.push(line);
    }
    if let Some(f) = &e.footer {
        card = card.push(shaped(f, 11.0, FAINT));
    }
    let stripe = e.color.filter(|&c| c != 0).map_or(LINE, |c| Color::from_rgb8((c >> 16) as u8, (c >> 8) as u8, c as u8));
    // The stripe is the outer box's own colour showing through a 4 px gap on
    // the left, so it always runs the card's full height.
    let inner = container(card).padding([8, 12]).width(Length::Fill).style(|_| container::Style {
        background: Some(Background::Color(BG_SIDE)),
        border: Border { radius: iced::border::right(4), ..Default::default() },
        ..Default::default()
    });
    container(inner)
        .padding(Padding { left: 4.0, ..Padding::ZERO })
        .max_width(520)
        .style(move |_| container::Style {
            background: Some(Background::Color(stripe)),
            border: Border { radius: 4.0.into(), ..Default::default() },
            ..Default::default()
        })
        .into()
}

/// The channel and maybe message a discord.com link points at:
/// `https://discord.com/channels/<server or @me>/<channel>[/<message>]`,
/// also from the ptb, canary and old discordapp.com hosts.
fn discord_link(url: &str) -> Option<(u64, Option<u64>)> {
    let rest = url.strip_prefix("https://").or_else(|| url.strip_prefix("http://"))?;
    let (host, path) = rest.split_once('/')?;
    let host = host.strip_prefix("www.").unwrap_or(host);
    let ok = ["discord.com", "ptb.discord.com", "canary.discord.com", "discordapp.com"].contains(&host);
    let mut parts = path.split(['?', '#']).next()?.trim_end_matches('/').split('/');
    if !ok || parts.next()? != "channels" {
        return None;
    }
    let _place = parts.next()?;
    let channel = parts.next()?.parse().ok()?;
    let message = match parts.next() {
        Some(m) => Some(m.parse().ok()?),
        None => None,
    };
    parts.next().is_none().then_some((channel, message))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discord_links() {
        assert_eq!(discord_link("https://discord.com/channels/100/112/9"), Some((112, Some(9))));
        assert_eq!(discord_link("https://ptb.discord.com/channels/@me/200"), Some((200, None)));
        assert_eq!(discord_link("https://discordapp.com/channels/1/2/3?x=1"), Some((2, Some(3))));
        assert_eq!(discord_link("https://discord.com/channels/1/2/3/4"), None);
        assert_eq!(discord_link("https://evil.com/channels/1/2"), None);
        assert_eq!(discord_link("https://discord.com.evil.com/channels/1/2"), None);
        assert_eq!(discord_link("https://discord.com/invite/abc"), None);
    }

    #[test]
    fn paragraph_direction() {
        assert!(starts_rtl(["مرحبا world"]));
        assert!(!starts_rtl(["hello عالم"]));
        assert!(starts_rtl(["123 ، 😀 ", "مرحبا"]));
        assert!(!starts_rtl(["2026"]));
        assert!(has_rtl("Rust هو"));
        assert!(!has_rtl("plain"));
    }

    #[test]
    fn arabic_initials() {
        assert_eq!(initials("سيرفر الأصحاب"), "سا");
        assert_eq!(initials("مجتمع الرست"), "ما");
        assert_eq!(initials("Rust Egypt"), "RE");
    }
}
