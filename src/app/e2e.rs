//! End-to-end tests: the whole app against `tools/fake_discord.py`.
//!
//! Everything real runs: the gateway (zlib stream, resume), the REST calls,
//! the update loop and the views. Clicks and typing go through the real
//! widgets with iced_test's simulator, so a button that's drawn but wired to
//! the wrong message fails here. Only the window itself is missing.
//!
//! Needs `python3` with `aiohttp`, like the fake server itself.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::time::{Duration, Instant};

use iced::futures::StreamExt;
use iced_runtime::Action;
use iced_test::Simulator;
use serde_json::Value;

use super::*;
use crate::model::Relation;

const SERVER: u64 = 100;
const CHAT: u64 = 112;
const DM: u64 = 200;
/// Long enough for a slow CI machine, short enough to fail fast when stuck.
const WAIT: Duration = Duration::from_secs(15);

struct Harness {
    app: App,
    rt: tokio::runtime::Runtime,
    tx: tokio::sync::mpsc::UnboundedSender<Message>,
    rx: tokio::sync::mpsc::UnboundedReceiver<Message>,
    server: Child,
    port: u16,
    log: PathBuf,
}

impl Drop for Harness {
    fn drop(&mut self) {
        let _ = self.server.kill();
        let _ = self.server.wait();
    }
}

impl Harness {
    fn start() -> Self {
        let dir = std::env::temp_dir().join(format!("rusdcord-e2e-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let log = dir.join("server.jsonl");
        let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
        let server = Command::new("python3")
            .arg("-I")
            .arg(root.join("tools/fake_discord.py"))
            .arg(port.to_string())
            .arg(&log)
            .arg(root.join("tools/guild_icon.png"))
            .spawn()
            .expect("python3 must be installed to run the fake Discord server");
        let base = format!("http://127.0.0.1:{port}");
        // SAFETY: this is the only test that touches the environment, and it
        // sets everything before the app starts any thread that reads it.
        unsafe {
            std::env::set_var("XDG_CONFIG_HOME", &dir);
            std::env::set_var("XDG_CACHE_HOME", &dir);
            std::env::set_var("RUSDCORD_TOKEN", "fake-token-123");
            std::env::set_var("RUSDCORD_API", format!("{base}/api/v9"));
            std::env::set_var("RUSDCORD_GATEWAY", format!("ws://127.0.0.1:{port}"));
            std::env::set_var("RUSDCORD_CDN", &base);
            std::env::set_var("RUSDCORD_SEE_THROUGH", "0");
            std::env::set_var("RUSDCORD_ANIMATE", "off");
        }
        let started = Instant::now();
        while TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(started.elapsed() < WAIT, "the fake server didn't start (is aiohttp installed?)");
            std::thread::sleep(Duration::from_millis(50));
        }
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let (app, task) = App::new();
        let mut h = Harness { app, rt, tx, rx, server, port, log };
        h.run(task);
        // What the gateway subscription does in the real app.
        let (events, mut stream) = iced::futures::channel::mpsc::channel(64);
        h.rt.spawn(gateway::run("fake-token-123".into(), events));
        let tx = h.tx.clone();
        h.rt.spawn(async move {
            while let Some(ev) = stream.next().await {
                let _ = tx.send(Message::Gateway(ev));
            }
        });
        h
    }

    /// Runs a task the way iced would; its messages come back through the loop.
    /// Widget operations (focus, scrolling) need a window, so they're skipped.
    fn run(&mut self, task: Task<Message>) {
        let Some(mut stream) = iced_runtime::task::into_stream(task) else {
            return;
        };
        let tx = self.tx.clone();
        self.rt.spawn(async move {
            while let Some(action) = stream.next().await {
                if let Action::Output(m) = action {
                    let _ = tx.send(m);
                }
            }
        });
    }

    fn send(&mut self, m: Message) {
        let task = self.app.update(m);
        self.run(task);
    }

    /// Handles messages as they come until `done` holds.
    fn until(&mut self, what: &str, done: impl Fn(&Harness) -> bool) {
        let end = Instant::now() + WAIT;
        while !done(self) {
            let left = end.saturating_duration_since(Instant::now());
            assert!(!left.is_zero(), "timed out waiting for: {what}");
            let got = self.rt.block_on(async { tokio::time::timeout(left.min(Duration::from_millis(100)), self.rx.recv()).await });
            if let Ok(Some(m)) = got {
                self.send(m);
            }
        }
        // Views are rebuilt after every change in the app; make sure they build.
        drop(self.app.view());
    }

    /// Lets in-flight messages land, for checks that something did NOT happen.
    fn settle(&mut self) {
        let end = Instant::now() + Duration::from_millis(600);
        while Instant::now() < end {
            if let Ok(Some(m)) = self.rt.block_on(async { tokio::time::timeout(Duration::from_millis(50), self.rx.recv()).await }) {
                self.send(m);
            }
        }
    }

    /// Saves what the window shows as `<name>.png` in the folder named by
    /// RUSDCORD_E2E_SHOTS, for looking at by eye; does nothing without it.
    fn shot(&mut self, name: &str) {
        let Some(dir) = std::env::var_os("RUSDCORD_E2E_SHOTS") else { return };
        self.ui(|sim| {
            let snap = sim.snapshot(&iced::Theme::Dark).expect("draw");
            // matches_image saves only when the file isn't there yet, under
            // the renderer's name, so clear last run's picture first.
            let _ = std::fs::remove_file(PathBuf::from(&dir).join(format!("{name}-tiny-skia.png")));
            snap.matches_image(PathBuf::from(&dir).join(name)).expect("save shot");
        });
    }

    /// Does something in the real view, then feeds what it produced back in.
    fn ui(&mut self, act: impl FnOnce(&mut Simulator<'_, Message>)) {
        let settings = iced::Settings {
            fonts: crate::FONTS.iter().map(|f| std::borrow::Cow::Borrowed(*f)).collect(),
            default_font: iced::Font::with_name("Noto Sans"),
            ..Default::default()
        };
        let mut sim = Simulator::with_size(settings, (1280.0, 800.0), self.app.view());
        // Every simulator starts from a fresh widget tree, so the message list
        // starts at the top. The app snaps it to the newest message with a
        // widget operation, which needs a window; a scroll does the same here.
        sim.point_at((800.0, 400.0));
        let wheel = iced::mouse::ScrollDelta::Lines { x: 0.0, y: -100_000.0 };
        sim.simulate([iced::Event::Mouse(iced::mouse::Event::WheelScrolled { delta: wheel })]);
        act(&mut sim);
        let out: Vec<Message> = sim.into_messages().collect();
        for m in out {
            self.send(m);
        }
    }

    fn click(&mut self, text: &'static str) {
        self.ui(|s| {
            s.click(text).unwrap_or_else(|e| panic!("couldn't click {text:?}: {e}"));
        });
    }

    fn click_id(&mut self, id: &'static str) {
        self.ui(|s| {
            s.click(Id::new(id)).unwrap_or_else(|e| panic!("couldn't click #{id}: {e}"));
        });
    }

    /// Points at the element showing `text` and presses the right button.
    fn right_click(&mut self, text: &'static str) {
        self.ui(|s| {
            let target = s.find(text).unwrap_or_else(|e| panic!("couldn't find {text:?}: {e}"));
            let at = iced_test::selector::Bounded::visible_bounds(&target).expect("visible").center();
            s.point_at(at);
            // The simulator moves no real pointer, so tell the menu where it is.
            super::menu::track_cursor(at);
            let b = iced::mouse::Button::Right;
            s.simulate([
                iced::Event::Mouse(iced::mouse::Event::ButtonPressed(b)),
                iced::Event::Mouse(iced::mouse::Event::ButtonReleased(b)),
            ]);
        });
    }

    fn shows(&mut self, text: &'static str) -> bool {
        let mut found = false;
        self.ui(|s| found = s.find(text).is_ok());
        found
    }

    /// Clicks the message box, types and presses Enter.
    fn say(&mut self, words: &str) {
        let input = self.app.input.clone();
        self.ui(|s| {
            s.click(input).expect("the message box");
            s.typewrite(words);
            s.tap_key(iced::keyboard::key::Named::Enter);
        });
    }

    fn store(&self) -> &Store {
        self.app.store.as_ref().expect("signed in")
    }

    fn messages(&self, channel: u64) -> Vec<&Msg> {
        self.store().messages.get(&channel).map(|l| l.iter().collect()).unwrap_or_default()
    }

    fn mine(&self, content: &str) -> Option<&Msg> {
        self.messages(CHAT).into_iter().find(|m| m.id != 0 && m.author_id == self.store().me && m.content == content)
    }

    /// Everything the fake server received, as logged lines.
    fn server_log(&self) -> Vec<Value> {
        std::fs::read_to_string(&self.log).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }

    fn logged(&self, kind: &str) -> Vec<Value> {
        self.server_log().into_iter().filter(|e| e["kind"] == kind).collect()
    }

    /// A call to the fake server's test controls.
    fn control(&self, path: &str, body: &str) {
        let mut s = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        write!(
            s,
            "POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut out = String::new();
        let _ = s.read_to_string(&mut out);
        assert!(out.starts_with("HTTP/1.1 200"), "control call {path} failed: {out}");
    }

    /// Points at a message, as the mouse would, so its tool bar shows.
    fn hover(&mut self, id: u64) {
        let me = self.store().me;
        self.send(Message::Chat(ChatMsg::Hover(id, me, true)));
    }
}

#[test]
fn whole_app_against_fake_discord() {
    let mut h = Harness::start();
    h.until("READY", |h| h.app.store.is_some());
    assert_eq!(h.store().my_name, "عمر");

    // Open the server and a channel by clicking its name.
    h.send(Message::SelectGuild(Some(SERVER)));
    h.click("general-english");
    h.until("history of #general-english", |h| h.messages(CHAT).iter().any(|m| m.content.contains("fn main() {}")));

    // What came in is saved, so the next start shows it before the gateway answers.
    h.until("cache written", |_| rusdcord_discord::cache::load_messages(CHAT).is_some());
    let (next, _) = App::new();
    assert!(next.store.as_ref().is_some_and(|s| s.channels.contains_key(&CHAT)), "servers from the cache");
    drop(next);

    // "Open rusdcord when you sign in" writes a login entry that starts in
    // the tray, and unticking it removes the entry again.
    if cfg!(target_os = "linux") {
        let entry = std::env::temp_dir().join(format!("rusdcord-e2e-{}", std::process::id())).join("autostart/rusdcord.desktop");
        h.send(Message::Window(WindowMsg::Autostart(true)));
        assert!(h.app.bg.autostart, "autostart on");
        assert!(std::fs::read_to_string(&entry).is_ok_and(|e| e.contains("--minimized")), "login entry starts minimized");
        h.send(Message::Window(WindowMsg::Autostart(false)));
        assert!(!h.app.bg.autostart && !entry.exists(), "autostart off");
    }

    // Formatting, reactions and code blocks show.
    assert!(h.shows("fn main() {}"), "code block");
    assert!(h.shows("2"), "reaction count");

    // The member list streams in, grouped under the hoisted role first.
    h.until("member list", |h| h.store().member_list.get(&SERVER).is_some_and(|l| l.len() == 7));
    assert!(h.shows("MODS — 1"), "role heading");
    assert!(h.shows("OFFLINE — 1"), "offline heading");
    assert_eq!(h.store().status(4), "idle", "presence learned from the list");

    // Someone types: the line under the box says so, then it expires.
    h.control("/control/dispatch", r#"{"t":"TYPING_START","d":{"channel_id":"112","user_id":"4","timestamp":1}}"#);
    h.until("typing note", |h| h.app.chat.ticking());
    assert!(h.shows("Sara is typing…"));

    // Send a message through the box.
    h.say("hello **there**");
    h.until("our message echoed back", |h| h.mine("hello **there**").is_some());
    assert_eq!(h.logged("rest_typing").len(), 1, "typing is sent once, not per key");
    let sent = h
        .logged("rest")
        .into_iter()
        .filter(|e| e["path"] == "/api/v9/channels/112/messages" && e["body"]["content"] == "hello **there**")
        .count();
    assert_eq!(sent, 1);

    // Edit it from its tool bar.
    let id = h.mine("hello **there**").unwrap().id;
    h.hover(id);
    h.click_id("tool-edit");
    h.ui(|s| {
        s.click(Id::new("rusdcord-edit")).expect("edit box");
        s.typewrite(" again");
        s.tap_key(iced::keyboard::key::Named::Enter);
    });
    h.until("edit saved", |h| !h.logged("rest_edit").is_empty());
    assert_eq!(h.logged("rest_edit")[0]["body"]["content"], "hello **there** again");
    h.until("edit shown", |h| h.mine("hello **there** again").is_some_and(|m| m.edited));
    // Up arrow in the empty box edits our last message; with words in the
    // box it leaves them alone.
    h.send(Message::Composer("draft".into()));
    h.send(Message::EditLast);
    assert!(h.app.chat.editing.is_none());
    h.send(Message::Composer(String::new()));
    h.send(Message::EditLast);
    assert_eq!(h.app.chat.editing.as_ref().map(|e| e.0), Some(id));
    h.send(Message::Chat(ChatMsg::CancelEdit));

    // React from the picker; the gateway's echo doesn't count it twice.
    h.hover(id);
    h.click_id("tool-react");
    h.click("🔥");
    h.until("reaction sent", |h| !h.logged("rest_reaction").is_empty());
    h.settle();
    let r = &h.mine("hello **there** again").unwrap().reactions;
    assert_eq!((r.len(), r[0].count, r[0].me), (1, 1, true));
    // Hovering the pill asks who reacted and keeps the names for the tooltip.
    let fire = r[0].emoji.clone();
    let key = (id, fire.api_key(), 1);
    h.send(Message::Chat(ChatMsg::ReactHover(id, fire.clone(), 1)));
    h.until("reactors asked", |h| !h.logged("rest_reactors").is_empty());
    h.until("reactors kept", |h| h.app.chat.reactors.get(&key).is_some_and(Option::is_some));
    assert_eq!(h.app.chat.reactors[&key], Some(vec!["عمر".to_owned()]));
    // A second click takes it back.
    h.send(Message::Chat(ChatMsg::React(id, fire)));
    h.until("reaction removed", |h| h.mine("hello **there** again").is_some_and(|m| m.reactions.is_empty()));

    // Pin it from the tool bar; the button then unpins.
    h.hover(id);
    h.click_id("tool-pin");
    h.until("pinned", |h| {
        h.logged("rest_pin").iter().any(|e| e["method"] == "PUT" && e["message"].as_str().and_then(|s| s.parse().ok()) == Some(id))
    });
    assert!(h.mine("hello **there** again").unwrap().pinned);
    h.hover(id);
    h.click_id("tool-unpin");
    h.until("unpinned", |h| h.logged("rest_pin").iter().any(|e| e["method"] == "DELETE"));

    // Search the server from the header box: the code block turns up,
    // labelled with its channel, and the popup closes again.
    h.send(Message::Home(HomeMsg::SearchText("fn main".into())));
    h.send(Message::Home(HomeMsg::Search));
    h.until("search results", |h| h.app.home.results.as_ref().is_some_and(|s| s.found.is_some()));
    assert!(h.shows("1 Result") && h.shows("#general-english"), "search result with its channel");
    h.shot("search");
    assert!(h.logged("rest_search").iter().any(|e| e["path"].as_str().is_some_and(|p| p.contains("/guilds/"))), "searched the server");
    h.send(Message::Home(HomeMsg::CloseSearch));
    assert!(!h.shows("1 Result"));

    // Jumping to a message beyond the first page loads older ones until
    // it's there, then lights it up.
    assert!(!h.messages(CHAT).iter().any(|m| m.content.ends_with("number 0")), "not on the first page");
    h.send(Message::Home(HomeMsg::SearchText("number 0".into())));
    h.send(Message::Home(HomeMsg::Search));
    h.until("found the old one", |h| h.app.home.results.as_ref().is_some_and(|s| s.found.is_some()));
    h.click("older english message number 0");
    h.until("jumped", |h| h.app.flash.is_some());
    let target = h.messages(CHAT).iter().find(|m| m.content.ends_with("number 0")).map(|m| m.id);
    assert_eq!(h.app.flash.map(|(m, _)| m), target);
    h.send(Message::Home(HomeMsg::CloseSearch));

    // Reply to it.
    h.hover(id);
    h.click_id("tool-reply");
    assert!(h.app.chat.replying.is_some());
    h.say("a reply");
    h.until("reply echoed", |h| h.mine("a reply").is_some_and(|m| m.reply.is_some()));
    let posted = h.logged("rest").into_iter().find(|e| e["body"]["content"] == "a reply").unwrap();
    assert_eq!(posted["body"]["message_reference"]["message_id"], id.to_string());
    assert!(h.app.chat.replying.is_none(), "the reply bar closed after sending");
    assert!(posted["body"]["allowed_mentions"].is_null(), "a reply pings its author by default");
    // "@ ON" turns the ping off for this reply only.
    h.hover(id);
    h.click_id("tool-reply");
    h.click("@ ON");
    assert!(h.shows("@ OFF"));
    h.say("quiet reply");
    h.until("quiet reply sent", |h| h.logged("rest").iter().any(|e| e["body"]["content"] == "quiet reply"));
    let quiet = h.logged("rest").into_iter().find(|e| e["body"]["content"] == "quiet reply").unwrap();
    assert_eq!(quiet["body"]["allowed_mentions"]["replied_user"], false);

    // Typing "@" or "#" offers people and channels; picks read as names in
    // the box and go out as real mentions.
    h.send(Message::Composer("hey @sa".into()));
    assert!(h.shows("MEMBERS"));
    h.shot("mention-suggestions");
    h.click("@Sara");
    assert_eq!(h.app.composer, "hey @Sara ");
    h.send(Message::Composer("hey @Sara look at #gen".into()));
    h.send(Message::Complete(None));
    assert_eq!(h.app.composer, "hey @Sara look at #general-english ");
    h.send(Message::Send);
    h.until("mentions sent", |h| h.logged("rest").iter().any(|e| e["body"]["content"] == "hey <@4> look at <#112>"));

    // ":" and two letters offers emoji, the server's own first, with its
    // picture; a full ":name:" typed out becomes the emoji on send.
    h.send(Message::Composer("so :fi".into()));
    assert!(h.shows("EMOJI"));
    assert!(h.shows(":fire_dance:"));
    h.until("emoji picture asked for", |h| h.logged("cdn").iter().any(|e| e["path"] == "/emojis/778.webp"));
    h.settle();
    h.shot("emoji-suggestions");
    h.send(Message::Complete(None));
    assert_eq!(h.app.composer, "so :fire_dance: ");
    h.send(Message::Composer("so :fire_dance: and :tada:".into()));
    h.send(Message::Send);
    h.until("emoji sent", |h| h.logged("rest").iter().any(|e| e["body"]["content"] == "so <a:fire_dance:778> and 🎉"));
    // In the chat the emoji is its picture between the words, not its name.
    h.until("emoji echoed", |h| h.mine("so <a:fire_dance:778> and 🎉").is_some_and(|m| m.id != 0));
    h.until("emoji picture fetched", |h| h.logged("cdn").iter().any(|e| e["path"].as_str().is_some_and(|p| p.starts_with("/emojis/778"))));
    h.settle();
    h.shot("inline-emoji");
    assert!(!h.shows("so :fire_dance: and 🎉"));

    // A click on an @mention opens that person's card; on a #channel, the
    // channel.
    h.send(Message::Chat(ChatMsg::Tap(chat::Tap::User(4))));
    assert_eq!(h.app.popout.as_ref().map(|p| (p.user, p.guild)), Some((4, Some(SERVER))));
    h.send(Message::Ui(UiMsg::Escape));
    assert!(h.app.popout.is_none());
    h.send(Message::Chat(ChatMsg::Tap(chat::Tap::Channel(111))));
    assert_eq!(h.app.channel, Some(111));
    h.send(Message::SelectChannel(CHAT));

    // Alt+Down moves to the next channel and keeps the unsent words here;
    // Alt+Up comes back to them. The thread under this channel is next.
    h.send(Message::Composer("half written".into()));
    h.send(Message::Keys(keys::KeyMsg::Channel(1)));
    assert_eq!(h.app.channel, Some(115));
    assert_eq!(h.app.composer, "");
    h.send(Message::Keys(keys::KeyMsg::Channel(-1)));
    assert_eq!(h.app.channel, Some(CHAT));
    assert_eq!(h.app.composer, "half written");
    h.send(Message::Composer(String::new()));
    // Forward picks a place in the switcher, sends a copy there and opens it.
    let quiet_id = h.mine("quiet reply").unwrap().id;
    h.hover(quiet_id);
    h.click_id("tool-forward");
    assert!(h.shows("Forward to"));
    let dm_name = h.store().channels[&DM].name.clone();
    h.send(Message::Switch(switcher::SwitchMsg::Text(dm_name)));
    h.shot("forward-pick");
    h.send(Message::Switch(switcher::SwitchMsg::Go));
    h.until("forward sent", |h| h.logged("rest").iter().any(|e| e["body"]["message_reference"]["type"] == 1));
    let fwd = h.logged("rest").into_iter().find(|e| e["body"]["message_reference"]["type"] == 1).unwrap();
    assert_eq!(fwd["path"], format!("/api/v9/channels/{DM}/messages"));
    assert_eq!(fwd["body"]["message_reference"]["message_id"], quiet_id.to_string());
    h.until("the copy arrives", |h| h.messages(DM).iter().any(|m| m.forwarded && m.content == "quiet reply"));
    assert!(h.app.forwarding.is_none());
    h.send(Message::SelectChannel(CHAT));

    // Ctrl+/ lists the shortcuts; Escape closes the list.
    h.send(Message::Keys(keys::KeyMsg::Help));
    assert!(h.shows("Keyboard Shortcuts") && h.shows("Ctrl + Shift + U"));
    h.shot("shortcuts");
    // Ctrl+P opens this channel's pins, as in Discord.
    let ctrl = iced::keyboard::Modifiers::CTRL;
    let p = super::shortcut(&iced::keyboard::Key::Character("p".into()), ctrl);
    assert!(matches!(p, Some(Message::Home(super::home::HomeMsg::TogglePins))));
    h.send(Message::Ui(UiMsg::Escape));
    assert!(!h.app.ui.shortcuts);

    // Delete the reply, after confirming.
    let reply = h.mine("a reply").unwrap().id;
    h.hover(reply);
    h.click_id("tool-delete");
    h.click("Delete");
    h.until("delete sent", |h| !h.logged("rest_delete").is_empty());
    h.settle();
    assert!(h.mine("a reply").is_none());
    // With Shift held, Delete skips the question.
    h.say("gone soon");
    h.until("sent", |h| h.mine("gone soon").is_some_and(|m| m.id != 0));
    let gone = h.mine("gone soon").unwrap().id;
    let deletes = h.logged("rest_delete").len();
    h.send(Message::Held(iced::keyboard::Modifiers::SHIFT));
    h.send(Message::Chat(ChatMsg::AskDelete(gone)));
    h.send(Message::Held(iced::keyboard::Modifiers::empty()));
    assert!(h.mine("gone soon").is_none() && !h.shows("Delete"));
    h.until("second delete sent", |h| h.logged("rest_delete").len() > deletes);

    // Escape backs out of a reply without sending it.
    h.hover(id);
    h.click_id("tool-reply");
    h.send(Message::Ui(UiMsg::Escape));
    assert!(h.app.chat.replying.is_none());

    // Spoilers open on click.
    h.say("look ||hidden|| here");
    h.until("spoiler echoed", |h| h.mine("look ||hidden|| here").is_some());
    let sp = h.mine("look ||hidden|| here").unwrap().id;
    h.send(Message::Chat(ChatMsg::Tap(chat::Tap::Spoiler(sp, 1))));
    assert!(h.app.chat.revealed.contains(&(sp, 1)));

    // A message over 2000 characters goes up as message.txt.
    let long = "ك".repeat(2100);
    h.say(&long);
    assert!(h.shows("Upload as message.txt"));
    h.click("Upload as message.txt");
    h.until("message.txt uploaded", |h| !h.logged("rest_upload").is_empty());
    let up = &h.logged("rest_upload")[0];
    assert_eq!(up["files"][0]["filename"], "message.txt");
    assert_eq!(up["text_len"], 2100);

    // A file shows Discord's upload card while it goes up; its ✕ stops it,
    // the dimmed message goes away and nothing is posted.
    let file = net::Upload { name: "slow.bin".into(), mime: "application/octet-stream".into(), bytes: vec![1u8; 300_000].into() };
    h.until("message.txt answered", |h| h.app.uploads.is_empty());
    h.send(Message::Ui(UiMsg::Read(Ok(vec![file]))));
    h.say("big one");
    let nonce = h.app.uploads.keys().next().cloned().expect("an upload under way");
    h.until("file handed over", |h| {
        h.app.uploads.get(&nonce).is_some_and(|u| u.sent.load(std::sync::atomic::Ordering::Relaxed) == u.total)
    });
    h.shot("upload");
    assert!(h.shows("slow.bin") && h.shows("293.0 KB of 293.0 KB"));
    // The dimmed message has no id yet; it belongs to today, not to 2015.
    assert!(!h.shows("1 January 2015"));
    let here = h.app.channel.unwrap();
    assert!(
        h.messages(here).iter().any(|m| m.nonce.as_deref() == Some(nonce.as_str())),
        "{here} {nonce} {:?}",
        h.store()
            .messages
            .iter()
            .map(|(c, l)| (c, l.iter().rev().take(2).map(|m| (m.id, m.nonce.clone(), m.pending)).collect::<Vec<_>>()))
            .collect::<Vec<_>>()
    );
    h.send(Message::CancelUpload(nonce.clone()));
    assert!(h.app.uploads.is_empty() && !h.messages(here).iter().any(|m| m.nonce.as_deref() == Some(nonce.as_str())));
    h.until("server saw the hang-up", |h| !h.logged("upload_cancelled").is_empty());
    assert_eq!(h.logged("rest_upload").len(), 1);

    // A DM that mentions us while we're elsewhere counts as unread.
    h.control("/control/post", r#"{"channel_id":"200","content":"<@2> شوف ده","author":"3"}"#);
    h.until("DM unread", |h| h.store().read.get(&DM).is_some_and(|r| r.mentions > 0));
    // Opening it loads it and clears the count.
    h.send(Message::SelectGuild(None));
    h.send(Message::SelectChannel(DM));
    h.until("DM opened", |h| h.messages(DM).iter().any(|m| m.content == "<@2> شوف ده"));
    assert_eq!(h.store().read[&DM].mentions, 0);
    let (title, body) = h.store().notification(h.messages(DM).last().unwrap());
    assert_eq!((title.as_str(), body.as_str()), ("أحمد", "@عمر شوف ده"));

    // The inbox lists that mention, and a click on it goes to the DM.
    h.send(Message::Home(HomeMsg::ToggleInbox));
    h.until("inbox loaded", |h| h.app.home.inbox.as_ref().is_some_and(|i| i.is_some()));
    assert!(h.shows("Mentions") && h.shows("@عمر شوف ده"), "the mention is in the inbox");
    h.shot("inbox");
    h.click("@عمر شوف ده");
    let mention = h.messages(DM).iter().find(|m| m.content == "<@2> شوف ده").unwrap().id;
    assert!(h.app.home.inbox.is_none() && h.app.channel == Some(DM));
    assert_eq!(h.app.flash.map(|(m, _)| m), Some(mention), "the mention is lit up");

    // A poll in the group: vote, see the shares, then move the vote.
    const GROUP: u64 = 201;
    h.send(Message::SelectChannel(GROUP));
    h.until("poll loaded", |h| h.messages(GROUP).iter().any(|m| m.poll.is_some()));
    assert!(h.shows("Pizza or koshary?") && h.shows("Select one answer"));
    let poll = h.messages(GROUP).iter().find(|m| m.poll.is_some()).unwrap().id;
    h.click("Pizza");
    h.until("vote sent", |h| h.logged("rest_poll").iter().any(|e| e["answers"] == serde_json::json!([1])));
    assert!(h.shows("1 vote  50%"), "results show once we've voted");
    h.shot("poll");
    h.send(Message::Chat(ChatMsg::Vote(poll, 2)));
    h.until("vote moved", |h| h.logged("rest_poll").iter().any(|e| e["answers"] == serde_json::json!([2])));
    // Let the gateway's echoes land: they mustn't count our vote twice.
    h.until("echo", |h| h.logged("rest_poll").len() == 2);
    let p = h.messages(GROUP).iter().find(|m| m.id == poll).unwrap().poll.clone().unwrap();
    assert_eq!(p.answers.iter().map(|a| (a.votes, a.me)).collect::<Vec<_>>(), [(0, false), (2, true)]);

    // Back to the server through the Quick Switcher: it lists recent DMs
    // first, then finds the channel by part of its name, server and all.
    h.send(Message::Switch(switcher::SwitchMsg::Toggle));
    assert!(h.shows("Where would you like to go?") && h.shows("أحمد"), "switcher with recent DMs");
    h.send(Message::Switch(switcher::SwitchMsg::Text("english".into())));
    assert!(h.shows("general-english"));
    h.shot("switcher");
    h.send(Message::Switch(switcher::SwitchMsg::Go));
    assert_eq!((h.app.guild, h.app.channel, h.app.switcher.is_none()), (Some(SERVER), Some(CHAT), true));

    // Right-click a channel: mute it, and the setting goes to Discord.
    h.right_click("general-english");
    assert!(h.shows("Mute Channel") && h.shows("Copy Link") && h.shows("Copy Channel ID") && !h.shows("Close DM"));
    h.shot("menu");
    h.click("Mute Channel");
    h.until("channel muted", |h| {
        h.logged("rest_guild_settings").iter().any(|e| e["guild"] == "100" && e["body"]["channel_overrides"]["112"]["muted"] == true)
    });
    assert!(h.store().channels[&CHAT].muted && h.app.menu.is_none());
    // A new message elsewhere in the server: Mark As Read clears it.
    h.control("/control/post", r#"{"channel_id":"111","content":"unread here","author":"4"}"#);
    h.until("server unread", |h| h.store().is_unread(&h.store().channels[&111]));
    h.send(Message::Menu(menu::MenuMsg::Open(menu::Target::Guild(SERVER))));
    assert!(h.shows("Mute Server"));
    h.click("Mark As Read");
    h.until("acked", |h| h.logged("rest").iter().any(|e| e["path"].as_str().is_some_and(|p| p.starts_with("/api/v9/channels/111/"))));
    assert!(!h.store().is_unread(&h.store().channels[&111]));
    // A server's notifications: "Only @mentions" until changed; All
    // Messages is saved on Discord and ticked next time.
    h.send(Message::Menu(menu::MenuMsg::Open(menu::Target::Guild(SERVER))));
    assert!(h.shows("✓ Only @mentions"));
    h.click("All Messages");
    h.until("notifications set", |h| h.logged("rest_guild_settings").iter().any(|e| e["body"]["message_notifications"] == 0));
    assert_eq!(h.store().notify.get(&SERVER), Some(&model::NotifyLevel::All));
    h.send(Message::Menu(menu::MenuMsg::Open(menu::Target::Guild(SERVER))));
    assert!(h.shows("✓ All Messages"));
    h.shot("server-notifications");
    h.send(Message::Menu(menu::MenuMsg::Close));
    // A change made on the phone arrives here too: the server muted, set
    // back to its default level, and one channel muted.
    h.control(
        "/control/dispatch",
        r#"{"t":"USER_GUILD_SETTINGS_UPDATE","d":{"guild_id":"100","muted":true,"message_notifications":3,"channel_overrides":[{"channel_id":"113","muted":true}]}}"#,
    );
    h.until("settings from another device", |h| h.store().muted_guilds.contains(&SERVER));
    assert!(!h.store().notify.contains_key(&SERVER) && h.store().channels[&113].muted);
    h.control("/control/dispatch", r#"{"t":"USER_GUILD_SETTINGS_UPDATE","d":{"guild_id":"100","muted":false,"channel_overrides":[]}}"#);
    h.until("unmuted again", |h| !h.store().muted_guilds.contains(&SERVER));
    assert!(!h.store().channels[&113].muted, "a channel left off the new list is unmuted");

    // Threads: the one from READY hangs under its channel, and the box under
    // the message that started it opens it; what we write goes to the thread.
    const THREAD: u64 = 115;
    assert!(h.store().channels.get(&THREAD).is_some_and(|t| t.is_thread() && t.parent == Some(CHAT)));
    h.send(Message::SelectChannel(CHAT));
    h.until("back in #general-english", |h| h.app.channel == Some(CHAT));
    // The chip under the starting message is what a click on "2 Messages ›" sends.
    let (thread, name) = h.messages(CHAT).iter().find_map(|m| m.thread.as_deref().map(|t| (t.0, t.1.clone()))).unwrap();
    assert_eq!((thread, name.as_str()), (THREAD, "rust-help"));
    h.send(Message::OpenThread(thread, CHAT, name));
    h.until("thread history", |h| h.messages(THREAD).iter().any(|m| m.content == "use a RefCell, or clone it"));
    assert_eq!(h.app.channel, Some(THREAD));
    h.shot("thread");
    assert!(h.shows("This is the start of the thread.") && h.shows("rust-help"));
    h.say("thanks!");
    h.until("reply in the thread", |h| {
        h.logged("rest").iter().any(|e| e["path"] == "/api/v9/channels/115/messages" && e["body"]["content"] == "thanks!")
    });

    // A forum lists its posts; a new post opens straight away and its
    // first message is the one we wrote.
    h.click("help-forum");
    h.until("forum searched", |h| !h.logged("rest_forum_search").is_empty());
    h.settle();
    assert!(h.shows("How do I install on Windows?"));
    assert!(h.shows("I tried winget but it says no package found") && h.shows("💬 3 messages"));
    h.shot("forum");
    h.send(Message::Forum(forum::ForumMsg::Title("Voice cuts out on Wayland".into())));
    h.send(Message::Forum(forum::ForumMsg::Body("only when screen sharing".into())));
    h.send(Message::Forum(forum::ForumMsg::Post));
    h.until("post created", |h| h.logged("rest_forum_post").iter().any(|e| e["body"]["message"]["content"] == "only when screen sharing"));
    h.until("new post open", |h| {
        h.app
            .channel
            .and_then(|c| h.store().channels.get(&c))
            .is_some_and(|c| c.name == "Voice cuts out on Wayland" && c.parent == Some(116))
    });
    h.until("its first message", |h| h.messages(h.app.channel.unwrap()).iter().any(|m| m.content == "only when screen sharing"));
    h.shot("forum-post");
    assert!(!h.shows("How do I install on Windows?"), "other posts stay in the forum's list, not the side");

    // Stickers show as pictures; a Lottie one, which we can't play, says
    // which sticker it was instead.
    h.send(Message::SelectChannel(111));
    h.until("sticker messages", |h| h.messages(111).iter().any(|m| m.attachments.iter().any(|a| a.filename == "Wave")));
    h.until("sticker picture fetched", |h| h.logged("cdn").iter().any(|e| e["path"] == "/stickers/888.png"));
    assert!(h.messages(111).iter().any(|m| m.embeds.iter().any(|e| e.title.as_deref() == Some("Dancing"))));
    // A forwarded message shows the copy's text under a "Forwarded" line.
    assert!(h.messages(111).iter().any(|m| m.forwarded && m.content == "a forwarded **tip**"));
    assert!(h.shows("↪  Forwarded"));
    // A video shows its first frame, which the media proxy makes, and
    // plays in the system's player rather than in here.
    assert!(h.messages(111).iter().any(|m| m.attachments.iter().any(|a| a.video && a.filename == "clip.mp4")));
    h.until("video still fetched", |h| h.logged("img").iter().any(|e| e["path"] == "/img/clip.mp4" && e["query"]["format"] == "webp"));
    assert!(h.shows("▶"));
    // A bot's embed keeps its author, fields and footer, not only the title.
    let build = h.messages(111).iter().flat_map(|m| m.embeds.clone()).find(|e| e.title.as_deref() == Some("Build passed"));
    let build = build.expect("the bot's embed");
    assert_eq!((build.author.as_deref(), build.footer.as_deref(), build.color), (Some("Build Bot"), Some("rusdcord CI"), Some(0x57F287)));
    assert_eq!(build.fields.len(), 3);
    assert!(h.shows("2m 10s") && h.shows("Build Bot") && h.shows("rusdcord CI"));
    h.shot("sticker");
    // A picture sent as a spoiler stays covered, and isn't even downloaded,
    // until it's clicked.
    assert!(h.shows("SPOILER"));
    assert!(!h.logged("img").iter().any(|e| e["path"] == "/img/ending.png"));
    // (Newer messages push it above the fold, so tap it by message.)
    let guess = h.messages(111).iter().find(|m| m.content == "guess").map(|m| m.id).unwrap();
    h.send(Message::Chat(ChatMsg::Tap(chat::Tap::Spoiler(guess, spoiler_key(0)))));
    h.until("spoiler picture fetched", |h| h.logged("img").iter().any(|e| e["path"] == "/img/ending.png"));
    assert!(!h.shows("SPOILER"));
    h.shot("spoiler-open");
    // Far up the history, a bar offers the way back down.
    h.app.reading_old = true;
    // (Drawing the chat at the bottom reports its scroll, which hides the
    // bar again, so look only once.)
    assert!(h.shows("You're viewing older messages"));
    h.send(Message::JumpToPresent);
    assert!(!h.app.reading_old);

    // #rules can be read but not written in, so its box is Discord's
    // "no permission" line; the chat next door still has a box.
    assert!(h.store().channels[&119].read_only && !h.store().channels[&111].read_only);
    h.send(Message::SelectChannel(119));
    assert!(h.shows("You do not have permission to send messages in this channel."));
    h.send(Message::SelectChannel(111));
    assert!(!h.shows("You do not have permission to send messages in this channel."));

    // Slowmode: Discord's note under the box, then a countdown once I've
    // sent, and the next message waits in the box until it's over.
    assert_eq!(h.store().channels[&118].slowmode, 30);
    h.send(Message::SelectChannel(118));
    h.until("slow channel loaded", |h| h.store().messages.contains_key(&118));
    assert!(h.shows("⏱ Slowmode is enabled"));
    h.say("first");
    h.until("first sent", |h| h.logged("rest").iter().any(|e| e["body"]["content"] == "first"));
    assert!(h.app.chat.slow_left(118).is_some_and(|s| s > 25));
    assert!(h.shows("⏱ 0:30") || h.shows("⏱ 0:29"));
    h.say("second");
    assert_eq!(h.app.composer, "second");
    assert!(!h.logged("rest").iter().any(|e| e["body"]["content"] == "second"));
    h.send(Message::Composer(String::new()));
    h.send(Message::SelectChannel(111));

    // Right-click a message, Mark Unread: the line moves back to it and stays
    // there while the channel is open, and Discord is told by hand.
    let guess = h.messages(111).iter().find(|m| m.content == "guess").map(|m| m.id).unwrap();
    h.send(Message::Menu(menu::MenuMsg::Open(menu::Target::Message(111, guess))));
    assert!(h.shows("Copy Message ID"));
    h.shot("message-menu");
    h.click("Mark Unread");
    h.until("manual ack sent", |h| h.logged("rest").iter().any(|e| e["body"]["manual"] == true));
    h.settle();
    assert_eq!(h.store().read[&111].last_read, guess - 1);
    assert!(h.store().is_unread(&h.store().channels[&111]));
    assert!(h.shows("NEW"));
    // Escape with nothing open marks the channel read again.
    let acks = h.logged("rest").iter().filter(|e| e["path"].as_str().is_some_and(|p| p.ends_with("/ack"))).count();
    h.send(Message::Ui(UiMsg::Escape));
    assert!(!h.store().is_unread(&h.store().channels[&111]) && !h.shows("NEW"));
    h.until("read sent", |h| h.logged("rest").iter().filter(|e| e["path"].as_str().is_some_and(|p| p.ends_with("/ack"))).count() > acks);
    // A plain click does nothing; Alt+click is Discord's quick Mark Unread.
    h.send(Message::Menu(menu::MenuMsg::AltClick(111, guess)));
    assert!(!h.store().is_unread(&h.store().channels[&111]));
    h.send(Message::Held(iced::keyboard::Modifiers::ALT));
    h.send(Message::Menu(menu::MenuMsg::AltClick(111, guess)));
    h.send(Message::Held(iced::keyboard::Modifiers::empty()));
    assert!(h.store().is_unread(&h.store().channels[&111]) && h.shows("NEW"));
    h.send(Message::Ui(UiMsg::Escape));

    // A name opens the person's card: their roles in this server and a
    // button that opens the DM with them.
    let ahmed = h.store().channels[&DM].dm_user.unwrap();
    h.send(Message::Popout(Some((ahmed, Some(SERVER)))));
    // (The simulator's selectors want a 'static str; one small leak in a test.)
    let message_them: &'static str = Box::leak(format!("Message @{}", h.store().name(ahmed)).into_boxed_str());
    assert!(h.shows(message_them) && h.shows("Roles") && h.shows("Mods"));
    h.shot("profile-card");
    h.send(Message::Home(HomeMsg::Message(ahmed)));
    h.until("DM opened from the card", |h| h.app.channel == Some(DM) && h.app.popout.is_none());
    h.send(Message::SelectChannel(111));

    // Right-click on a person: their menu, and Mention puts them in the box
    // after what's already typed.
    h.send(Message::Composer("hey".into()));
    h.send(Message::Menu(menu::MenuMsg::Open(menu::Target::User(ahmed, Some(SERVER)))));
    assert!(h.shows("Profile") && h.shows("Mention") && h.shows("Copy User ID"));
    h.shot("user-menu");
    h.click("Mention");
    assert_eq!(h.app.composer, format!("hey <@{ahmed}> "));
    assert!(h.app.menu.is_none());
    h.send(Message::Composer(String::new()));

    // A discord.com link to a message we can see opens it here and lights
    // it up, rather than going to the browser; so does a reply's quote.
    // (Only the last few channels keep their messages, so load it again.)
    h.send(Message::SelectChannel(CHAT));
    h.until("chat loaded", |h| h.messages(CHAT).iter().any(|m| m.reply.is_some()));
    h.send(Message::SelectChannel(111));
    let answered = h.messages(CHAT).iter().find_map(|m| m.reply.as_ref().map(|r| r.id)).expect("a reply in the chat");
    h.send(Message::Open(format!("https://discord.com/channels/{SERVER}/{CHAT}/{answered}")));
    h.until("jumped to the linked message", |h| h.app.channel == Some(CHAT) && h.app.flash.is_some_and(|(id, _)| id == answered));
    h.send(Message::SelectChannel(111));

    // A picture opens in the viewer at screen size, and Escape closes it.
    let cat = h.messages(111).iter().flat_map(|m| m.attachments.clone()).find(|a| a.filename == "cat.png").unwrap();
    h.send(Message::View(viewer::ViewMsg::Open {
        preview: cat.preview.clone().unwrap(),
        full: cat.full().unwrap(),
        link: cat.url.clone(),
        name: cat.filename.clone(),
    }));
    h.until("full picture fetched", |h| h.logged("img").iter().any(|e| e["query"]["width"] == "800" && e["query"]["height"] == "600"));
    h.settle();
    assert!(h.shows("Open in Browser") && h.shows("cat.png"));
    h.shot("viewer");
    h.send(Message::Ui(UiMsg::Escape));
    assert!(h.app.viewer.is_none());

    // Server folders follow the user's settings: the folder starts closed,
    // opens to show its servers, and a settings change from another device
    // reorders the rail.
    let rail = |h: &Harness| -> Vec<String> {
        h.store()
            .rail()
            .iter()
            .map(|e| match e {
                model::RailEntry::Guild(g) => g.id.to_string(),
                model::RailEntry::Folder(f, gs) => format!("{}:{:?}", f.id, gs.iter().map(|g| g.id).collect::<Vec<_>>()),
            })
            .collect()
    };
    assert_eq!(rail(&h), ["100", "9001:[300, 301]"]);
    h.shot("folder-closed");
    h.send(Message::Ui(UiMsg::ToggleFolder(9001)));
    h.send(Message::SelectGuild(Some(300)));
    assert!(h.shows("general"));
    h.shot("folder");
    h.control(
        "/control/dispatch",
        r#"{"t":"USER_SETTINGS_UPDATE","d":{"guild_folders":[{"id":null,"guild_ids":["300"]},{"id":null,"guild_ids":["100"]},{"id":"9001","color":15105570,"guild_ids":["301"]}]}}"#,
    );
    h.until("rail reordered", |h| rail(h) == ["300", "100", "9001:[301]"]);
    h.send(Message::Ui(UiMsg::ToggleFolder(9001)));
    h.send(Message::SelectGuild(Some(SERVER)));
    h.send(Message::SelectChannel(CHAT));

    // A custom status from the status menu: it shows under our name, goes
    // out with our presence and is saved in Discord's settings.
    h.send(Message::Ui(UiMsg::StatusMenu));
    h.click("Set Custom Status");
    h.ui(|s| {
        s.click(Id::new("custom-status")).expect("the custom status field");
        s.typewrite("في محاضرة");
        s.tap_key(iced::keyboard::key::Named::Enter);
    });
    h.until("custom status saved", |h| h.logged("rest_settings").iter().any(|e| e["body"]["custom_status"]["text"] == "في محاضرة"));
    h.until("custom status sent", |h| h.logged("op").iter().any(|e| e["op"] == 3 && e["d"]["activities"][0]["state"] == "في محاضرة"));
    assert!(h.shows("في محاضرة") && !h.shows("Set Custom Status"));
    h.shot("custom-status");

    // Push to Talk: choosing it asks for a key; then only holding that key
    // opens the mic, whatever the level.
    h.send(Message::ToggleSettings);
    h.send(Message::Ui(UiMsg::Page(ui::Page::Voice)));
    assert!(h.shows("INPUT MODE"));
    // A radio's label isn't a text widget the simulator can find, so pick it by message.
    h.send(Message::Ui(UiMsg::PushToTalk(true)));
    assert!(h.shows("Press a key…") && !h.shows("INPUT SENSITIVITY"));
    let key = |pressed: bool| {
        use iced::keyboard::{Event, Key, Location, Modifiers, key::Code, key::Physical};
        let (key, physical_key) = (Key::Character("v".into()), Physical::Code(Code::KeyV));
        if pressed {
            Event::KeyPressed {
                modified_key: key.clone(),
                key,
                physical_key,
                location: Location::Standard,
                modifiers: Modifiers::default(),
                text: None,
                repeat: false,
            }
        } else {
            Event::KeyReleased {
                key: key.clone(),
                modified_key: key,
                physical_key,
                location: Location::Standard,
                modifiers: Modifiers::default(),
            }
        }
    };
    h.send(ptt::on_key(&key(true)).expect("the key gets bound"));
    assert!(h.shows("Edit Keybind") && !h.shows("Press a key…"));
    assert!(!crate::voice::gate::open(0.5), "silent until the key is held");
    assert!(ptt::on_key(&key(true)).is_none());
    assert!(crate::voice::gate::open(0.0), "open while held");
    ptt::on_key(&key(false));
    assert!(!crate::voice::gate::open(0.5));
    h.shot("push-to-talk");
    h.send(Message::Ui(UiMsg::PushToTalk(false)));
    assert!(crate::voice::gate::open(0.5) && h.shows("INPUT SENSITIVITY"));
    h.send(Message::ToggleSettings);

    // The GIF picker: trending on open, a search after a short pause, and
    // a click sends the GIF's link without touching what's typed.
    h.send(Message::Composer("half a thought".into()));
    h.click("GIF");
    h.until("trending GIFs", |h| {
        h.logged("img").iter().filter(|e| e["path"].as_str().is_some_and(|p| p.contains("gif-trend"))).count() == 5
    });
    assert!(h.shows("Trending GIFs"));
    h.send(Message::Gifs(gifs::GifMsg::Query("cats".into())));
    h.until("searched", |h| h.logged("rest_gifs").iter().any(|e| e["q"] == "cats"));
    h.until("results", |h| h.logged("img").iter().filter(|e| e["path"].as_str().is_some_and(|p| p.contains("gif-cat"))).count() == 4);
    assert!(h.shows("Results"));
    h.until("stills shown", |h| h.app.gifs.as_ref().is_some_and(|g| g.loaded() == 4));
    h.shot("gifs");
    h.send(Message::Gifs(gifs::GifMsg::Pick(1)));
    h.until("GIF sent", |h| h.messages(CHAT).iter().any(|m| m.content == "https://tenor.com/view/cat-1"));
    assert!(h.app.gifs.is_none() && h.app.composer == "half a thought");
    h.send(Message::Composer(String::new()));

    // The gateway drops; the app resumes and keeps getting messages.
    h.control("/control/close?code=4000", "");
    h.control("/control/post", r#"{"channel_id":"112","content":"after the drop","author":"4"}"#);
    h.until("message after reconnect", |h| h.messages(CHAT).iter().any(|m| m.content == "after the drop"));
    assert!(h.logged("op").iter().any(|e| e["op"] == 6), "it resumed instead of starting over");

    // Someone else's message clears their typing note.
    assert!(!h.app.chat.typing.contains_key(&CHAT));

    // Friends come from READY, and what they're doing from READY_SUPPLEMENTAL.
    assert_eq!(h.store().relations.get(&5), Some(&Relation::Incoming));
    assert_eq!(h.store().status(3), "online");
    assert_eq!(h.store().status(4), "idle");
    h.send(Message::SelectGuild(None));
    assert!(h.shows("Playing Rust Analyzer") && h.shows("brb, coffee"), "the Online tab");
    h.click("Pending 1");
    assert!(h.shows("Incoming friend request"));
    h.send(Message::Home(HomeMsg::Accept(5)));
    h.until("request accepted", |h| h.logged("rest_relationship").iter().any(|e| e["method"] == "PUT"));
    // Add Friend sends a request by username.
    h.click("Add Friend");
    h.send(Message::Home(HomeMsg::AddName("@Sara".into())));
    h.click("Send Friend Request");
    h.until("request sent", |h| h.app.home.add_result.is_some());
    assert!(h.logged("rest_relationship").iter().any(|e| e["body"]["username"] == "sara"));
    assert!(h.shows("Success! Your friend request to sara was sent."));

    // Someone rings us: the call screen comes up over everything, and
    // Decline stops the ringing for us.
    h.control(
        "/control/dispatch",
        r#"{"t":"CALL_CREATE","d":{"channel_id":"200","message_id":"1","region":"x","ringing":["2"],"voice_states":[]}}"#,
    );
    h.until("ringing", |h| h.app.ringtone.is_some());
    assert!(h.shows("Incoming call…"));
    h.send(Message::DeclineCall(DM));
    h.until("declined", |h| h.app.ringtone.is_none());
    h.until("ringing stopped on the server", |h| !h.logged("rest_stop_ringing").is_empty());

    // Close DM from its right-click menu takes it off the list.
    h.send(Message::Menu(menu::MenuMsg::Open(menu::Target::Channel(DM))));
    h.click("Close DM");
    h.until("DM closed", |h| h.logged("rest_close_dm").iter().any(|e| e["channel"] == "200"));
    assert!(!h.store().dms.contains(&DM));
}
