//! The parts that make rusdcord look and work like Discord's own app: server
//! pictures on the rail, the user panel with status, the settings screen,
//! the call screen, the + menu (files and voice messages), voice message
//! playback and Quests.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};

use iced::widget::{
    Space, button, column, container, image, mouse_area, operation, pick_list, row, scrollable, slider, text, text_input, tooltip,
};
use iced::{Alignment, Background, Border, Color, Element, Length, Padding, Task};

use super::*;
use crate::icons::{Icon, Tint};
use crate::model::Quest;
use crate::net::{Upload, VoiceNote};
use crate::voice::audio::{self, AudioDevice};

/// The longest voice message we record: 20 minutes, Discord's own cap.
const MAX_VOICE_SECS: u32 = 20 * 60;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Page {
    Account,
    Voice,
    Appearance,
}

pub struct Recording {
    stop: Arc<AtomicBool>,
    level: Arc<AtomicU32>,
    started: std::time::Instant,
    send: bool,
}

pub struct Playing {
    url: String,
    stop: Arc<AtomicBool>,
    pos: Arc<AtomicU64>,
    /// Samples in the message, once it's downloaded.
    total: u64,
}

/// What the Discord-like parts keep.
pub struct Ui {
    /// The rail item under the pointer: a server, or 0 for Direct Messages.
    rail_hover: Option<u64>,
    /// Server folders shown open; kept between runs, as Discord does.
    open_folders: std::collections::HashSet<u64>,
    pub status: String,
    status_menu: bool,
    /// Our custom status line, empty when none is set.
    pub custom: String,
    /// The custom status being typed in the status menu.
    custom_edit: Option<String>,
    pub page: Page,
    mics: Vec<AudioDevice>,
    speakers: Vec<AudioDevice>,
    mic: Option<String>,
    speaker: Option<String>,
    in_vol: f32,
    out_vol: f32,
    /// Input sensitivity in dBFS; `None` is automatic.
    gate: Option<f32>,
    /// Input mode: push-to-talk (true) or voice activity.
    ptt: bool,
    /// The push-to-talk key's physical code, as `ptt` stores it.
    ptt_key: Option<String>,
    /// Waiting for a key press to bind.
    ptt_recording: bool,
    opacity: f32,
    pub call_open: bool,
    pub uploads: Vec<Upload>,
    plus_menu: bool,
    pub upload_error: Option<String>,
    recording: Option<Recording>,
    playing: Option<Playing>,
    pub quests: Option<Result<Vec<Quest>, String>>,
    pub quests_open: bool,
    /// The Ctrl+/ list of keyboard shortcuts is showing.
    pub shortcuts: bool,
    quest_note: Option<String>,
    reveal_email: bool,
    /// Desktop notifications for DMs and mentions.
    pub notify: bool,
    /// The join, leave and message sounds.
    pub sounds: bool,
}

#[derive(Debug, Clone)]
pub enum UiMsg {
    RailHover(Option<u64>),
    ToggleFolder(u64),
    StatusMenu,
    SetStatus(&'static str),
    PushToTalk(bool),
    RecordPtt,
    /// A key was pressed to bind (None: Escape, keep the old one).
    PttBound(Option<String>),
    /// Typing a custom status (the first one opens the field).
    EditCustom(String),
    SaveCustom,
    ClearCustom,
    Page(Page),
    Devices((Vec<AudioDevice>, Vec<AudioDevice>)),
    PickMic(AudioDevice),
    PickSpeaker(AudioDevice),
    InVolume(f32),
    OutVolume(f32),
    SaveVolumes,
    Opacity(f32),
    Restart,
    ShowCall(bool),
    Plus,
    PickFiles,
    Picked(Result<Vec<PathBuf>, String>),
    Read(Result<Vec<Upload>, String>),
    RemoveUpload(usize),
    Dropped(PathBuf),
    Record,
    StopRecord(bool),
    Recorded(Result<Vec<f32>, String>),
    Play(String),
    VoiceLoaded(String, Result<Arc<[f32]>, String>),
    Played(String),
    Tick,
    Quests,
    QuestsLoaded(Result<Vec<Quest>, String>),
    Enroll(String),
    Enrolled(Result<(), String>),
    Escape,
    RevealEmail,
    Notify(bool),
    NoiseSuppression(bool),
    Sounds(bool),
    /// "Automatically determine input sensitivity" ticked or not.
    AutoGate(bool),
    Gate(f32),
    SaveGate,
}

/// The default microphone or speakers, as the first choice in the lists.
fn default_device() -> AudioDevice {
    AudioDevice { id: String::new(), name: "Default".into() }
}

fn vol_setting(key: &str) -> f32 {
    setting(key).and_then(|v| v.parse().ok()).filter(|v: &f32| (0.0..=2.0).contains(v)).unwrap_or(1.0)
}

impl Ui {
    pub fn load() -> Self {
        let mic = setting("mic").filter(|s| !s.is_empty());
        let speaker = setting("speaker").filter(|s| !s.is_empty());
        let (in_vol, out_vol) = (vol_setting("mic_volume"), vol_setting("speaker_volume"));
        audio::choose_devices(mic.clone(), speaker.clone());
        audio::set_volumes(in_vol, out_vol);
        crate::voice::denoise::set_enabled(setting("noise").as_deref() != Some("0"));
        let gate = setting("gate").and_then(|v| v.parse().ok()).filter(|v: &f32| (-100.0..=0.0).contains(v));
        crate::voice::gate::set_sensitivity(gate);
        let ptt = setting("input_mode").as_deref() == Some("ptt");
        let ptt_key = setting("ptt_key").filter(|k| !k.is_empty());
        apply_ptt(ptt, ptt_key.as_deref());
        let status =
            setting("status").filter(|s| ["online", "idle", "dnd", "invisible"].contains(&s.as_str())).unwrap_or_else(|| "online".into());
        gateway::set_status(&status);
        let open_folders = setting("open_folders").unwrap_or_default().split(',').filter_map(|id| id.parse().ok()).collect();
        Ui {
            rail_hover: None,
            open_folders,
            status,
            status_menu: false,
            custom: String::new(),
            custom_edit: None,
            page: Page::Account,
            mics: Vec::new(),
            speakers: Vec::new(),
            mic,
            speaker,
            in_vol,
            out_vol,
            gate,
            ptt,
            ptt_key,
            ptt_recording: false,
            opacity: opacity(),
            call_open: false,
            uploads: Vec::new(),
            plus_menu: false,
            upload_error: None,
            recording: None,
            playing: None,
            notify: setting("notify").as_deref() != Some("0"),
            sounds: setting("sounds").as_deref() != Some("0"),
            quests: None,
            quests_open: false,
            shortcuts: false,
            quest_note: None,
            reveal_email: false,
        }
    }

    /// Whether a clock should tick for the recording timer or a playing voice message.
    pub fn ticking(&self) -> bool {
        self.recording.is_some() || self.playing.as_ref().is_some_and(|p| p.total > 0)
    }
}

fn status_color(s: &str) -> Color {
    match s {
        "online" => GREEN,
        "idle" => IDLE,
        "dnd" => RED,
        _ => GREY,
    }
}

pub(super) fn status_label(s: &str) -> &'static str {
    match s {
        "online" => "Online",
        "idle" => "Idle",
        "dnd" => "Do Not Disturb",
        _ => "Invisible",
    }
}

/// The small status dot, the way Discord draws each kind.
pub(super) fn status_dot<'a>(s: &str, size: f32, ring: Color) -> Element<'a, Message> {
    let c = status_color(s);
    let inner: Element<'a, Message> = match s {
        "dnd" => {
            container(container(Space::new()).width(size * 0.5).height(size * 0.16).style(move |_| rounded(ring, 2.0))).center(size).into()
        }
        "invisible" | "offline" => {
            container(container(Space::new()).width(size * 0.4).height(size * 0.4).style(move |_| rounded(ring, size * 0.2)))
                .center(size)
                .into()
        }
        "idle" => container(
            // The moon: a smaller ring-coloured circle bites into the top left.
            container(Space::new()).width(size * 0.5).height(size * 0.5).style(move |_| rounded(ring, size * 0.25)),
        )
        .width(size)
        .height(size)
        .padding(Padding { top: 0.0, left: 0.0, right: size * 0.45, bottom: size * 0.45 })
        .into(),
        _ => Space::new().width(size).height(size).into(),
    };
    container(inner).width(size).height(size).style(move |_| rounded(c, size / 2.0)).padding(0).into()
}

/// Round, dark call button like Discord's (red when `on` is a warning state).
fn call_button<'a>(icon: Icon, tint: Tint, on: bool, tip: &'static str, msg: Option<Message>) -> Element<'a, Message> {
    let b = button(container(image(crate::icons::get(icon, tint)).width(24).height(24)).center(56)).padding(0).style(move |_, s| {
        let base = if on { Color::from_rgb8(0xfb, 0xfb, 0xfb) } else { BG_SIDE };
        let base = if hot(s) && !on { Color::from_rgb8(0x3a, 0x3c, 0x42) } else { base };
        let base = if matches!(s, button::Status::Disabled) { BG_RAIL } else { base };
        button::Style {
            background: Some(Background::Color(base)),
            border: Border { radius: 28.0.into(), ..Border::default() },
            ..Default::default()
        }
    });
    let b = match msg {
        Some(m) => b.on_press(m),
        None => b,
    };
    with_tip(b, tip)
}

pub(super) fn tip_style(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgb8(0x11, 0x12, 0x14))),
        text_color: Some(TEXT),
        border: Border { radius: 6.0.into(), ..Border::default() },
        ..Default::default()
    }
}

fn panel_button<'a>(icon: Icon, tint: Tint, on: bool, tip: &'static str, msg: Message) -> Element<'a, Message> {
    with_tip(icon_button(icon, tint, on, msg), tip)
}

pub(super) fn with_tip<'a>(e: impl Into<Element<'a, Message>>, tip: &'static str) -> Element<'a, Message> {
    tooltip(e, container(text(tip).size(13)).padding([6, 10]).style(tip_style), tooltip::Position::Top).into()
}

fn pick_menu_style(_: &Theme) -> iced::overlay::menu::Style {
    iced::overlay::menu::Style {
        background: Background::Color(BG_SIDE),
        border: Border { radius: 4.0.into(), width: 1.0, color: BG_RAIL },
        text_color: TEXT,
        selected_text_color: Color::WHITE,
        selected_background: Background::Color(Color::from_rgb8(0x40, 0x42, 0x49)),
        shadow: iced::Shadow::default(),
    }
}

fn menu_style(_: &Theme) -> container::Style {
    container::Style {
        background: Some(Background::Color(Color::from_rgb8(0x11, 0x12, 0x14))),
        // No drop shadow: the software renderer leaves a shadow's edges behind when the menu closes.
        border: Border { radius: 8.0.into(), color: Color::from_rgba8(255, 255, 255, 0.08), width: 1.0 },
        ..Default::default()
    }
}

fn menu_item(s: button::Status, danger: bool) -> button::Style {
    let hot = hot(s);
    button::Style {
        background: hot.then_some(Background::Color(if danger { RED } else { ACCENT })),
        text_color: if danger && !hot {
            RED
        } else if hot {
            Color::WHITE
        } else {
            TEXT
        },
        border: Border { radius: 4.0.into(), ..Border::default() },
        ..Default::default()
    }
}

/// A faint line between groups in menus and settings.
pub(super) fn divider<'a>() -> Element<'a, Message> {
    container(Space::new().height(1)).width(Length::Fill).style(|_| bg(Color::from_rgba8(255, 255, 255, 0.06))).into()
}

const CUSTOM_FIELD: &str = "custom-status";

/// Turns push-to-talk on only once a key is bound; with no key the mic
/// stays on voice activity, so choosing the mode never silences a call.
fn apply_ptt(on: bool, key: Option<&str>) {
    super::ptt::bind(key.unwrap_or(""));
    crate::voice::gate::set_push_to_talk(on && key.is_some());
    crate::voice::gate::set_held(false);
}

fn mmss(secs: f32) -> String {
    let s = secs.max(0.0).round() as u64;
    format!("{}:{:02}", s / 60, s % 60)
}

impl App {
    pub(super) fn update_ui(&mut self, m: UiMsg) -> Task<Message> {
        match m {
            UiMsg::RailHover(h) => self.ui.rail_hover = h,
            UiMsg::ToggleFolder(id) => {
                if !self.ui.open_folders.remove(&id) {
                    self.ui.open_folders.insert(id);
                }
                let ids: Vec<String> = self.ui.open_folders.iter().map(u64::to_string).collect();
                save_setting("open_folders", &ids.join(","));
            }
            UiMsg::StatusMenu => {
                self.ui.status_menu = !self.ui.status_menu;
                self.ui.custom_edit = None;
            }
            UiMsg::EditCustom(t) => {
                let opening = self.ui.custom_edit.is_none();
                self.ui.custom_edit = Some(t);
                if opening {
                    return operation::focus(CUSTOM_FIELD);
                }
            }
            UiMsg::SaveCustom | UiMsg::ClearCustom => {
                let line = match m {
                    UiMsg::SaveCustom => self.ui.custom_edit.take().unwrap_or_default().trim().to_owned(),
                    _ => String::new(),
                };
                self.ui.custom_edit = None;
                self.ui.status_menu = false;
                if line == self.ui.custom {
                    return Task::none();
                }
                self.ui.custom = line.clone();
                gateway::set_custom_status(&line);
                return Task::perform(net::save_custom_status(self.tok(), (!line.is_empty()).then_some(line)), |r| {
                    Message::Home(HomeMsg::Done(r.map_err(|e| format!("Couldn't save your custom status: {e}"))))
                });
            }
            UiMsg::SetStatus(s) => {
                self.ui.status = s.to_owned();
                self.ui.status_menu = false;
                if let Some(store) = &mut self.store {
                    store.my_status = Some(s.to_owned());
                }
                save_setting("status", s);
                gateway::set_status(s);
                return Task::perform(net::save_status(self.tok(), s.to_owned()), |_| Message::Done);
            }
            UiMsg::Page(p) => {
                self.ui.page = p;
                if p == Page::Voice {
                    return Task::perform(async { tokio::task::spawn_blocking(audio::devices).await.unwrap_or_default() }, |d| {
                        Message::Ui(UiMsg::Devices(d))
                    });
                }
            }
            UiMsg::Devices((mics, speakers)) => {
                self.ui.mics = mics;
                self.ui.speakers = speakers;
            }
            UiMsg::PickMic(d) => {
                self.ui.mic = (!d.id.is_empty()).then_some(d.id);
                save_setting("mic", self.ui.mic.as_deref().unwrap_or_default());
                audio::choose_devices(self.ui.mic.clone(), self.ui.speaker.clone());
            }
            UiMsg::PickSpeaker(d) => {
                self.ui.speaker = (!d.id.is_empty()).then_some(d.id);
                save_setting("speaker", self.ui.speaker.as_deref().unwrap_or_default());
                audio::choose_devices(self.ui.mic.clone(), self.ui.speaker.clone());
            }
            UiMsg::InVolume(v) => {
                self.ui.in_vol = v;
                audio::set_volumes(self.ui.in_vol, self.ui.out_vol);
            }
            UiMsg::OutVolume(v) => {
                self.ui.out_vol = v;
                audio::set_volumes(self.ui.in_vol, self.ui.out_vol);
            }
            UiMsg::SaveVolumes => {
                save_setting("mic_volume", &format!("{:.2}", self.ui.in_vol));
                save_setting("speaker_volume", &format!("{:.2}", self.ui.out_vol));
            }
            UiMsg::Opacity(v) => {
                self.ui.opacity = v;
                set_opacity(v);
                save_setting("opacity", &format!("{v:.2}"));
            }
            UiMsg::Restart => {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = std::process::Command::new(exe).args(std::env::args_os().skip(1)).spawn();
                    return iced::exit();
                }
            }
            UiMsg::ShowCall(on) => {
                self.ui.call_open = on;
                if on {
                    self.ui.quests_open = false;
                }
            }
            UiMsg::Plus => self.ui.plus_menu = !self.ui.plus_menu,
            UiMsg::PickFiles => {
                self.ui.plus_menu = false;
                return Task::perform(crate::files::pick(), |r| Message::Ui(UiMsg::Picked(r)));
            }
            UiMsg::Picked(Ok(paths)) if !paths.is_empty() => {
                return Task::perform(crate::files::read(paths), |r| Message::Ui(UiMsg::Read(r)));
            }
            UiMsg::Picked(Ok(_)) => {}
            UiMsg::Picked(Err(e)) => self.ui.upload_error = Some(format!("Couldn't open the file dialog: {e}")),
            UiMsg::Dropped(p) => {
                if self.channel.is_some() {
                    return Task::perform(crate::files::read(vec![p]), |r| Message::Ui(UiMsg::Read(r)));
                }
            }
            UiMsg::Read(Ok(files)) => {
                self.ui.upload_error = None;
                for f in files {
                    if self.ui.uploads.len() < 10 {
                        self.ui.uploads.push(f);
                    } else {
                        self.ui.upload_error = Some("Discord takes up to 10 files per message.".into());
                    }
                }
                return operation::focus(self.input.clone());
            }
            UiMsg::Read(Err(e)) => self.ui.upload_error = Some(e),
            UiMsg::RemoveUpload(i) => {
                if i < self.ui.uploads.len() {
                    self.ui.uploads.remove(i);
                }
                self.ui.upload_error = None;
            }
            UiMsg::Record => {
                self.ui.plus_menu = false;
                if self.ui.recording.is_some() || self.channel.is_none() {
                    return Task::none();
                }
                let stop = Arc::new(AtomicBool::new(false));
                let level = Arc::new(AtomicU32::new(0));
                self.ui.recording =
                    Some(Recording { stop: stop.clone(), level: level.clone(), started: std::time::Instant::now(), send: false });
                return Task::perform(
                    async move {
                        tokio::task::spawn_blocking(move || audio::record(&stop, &level, MAX_VOICE_SECS))
                            .await
                            .map_err(|e| e.to_string())
                            .and_then(|r| r)
                    },
                    |r| Message::Ui(UiMsg::Recorded(r)),
                );
            }
            UiMsg::StopRecord(send) => {
                if let Some(r) = &mut self.ui.recording {
                    r.send = send;
                    r.stop.store(true, Ordering::Relaxed);
                }
            }
            UiMsg::Recorded(result) => {
                let Some(rec) = self.ui.recording.take() else {
                    return Task::none();
                };
                let samples = match result {
                    Ok(s) => s,
                    Err(e) => {
                        self.ui.upload_error = Some(format!("Couldn't record: {e}"));
                        return Task::none();
                    }
                };
                if !rec.send {
                    return Task::none();
                }
                if samples.is_empty() && rec.started.elapsed().as_secs_f32() > 1.0 {
                    self.ui.upload_error =
                        Some("No sound came from the microphone. Check the input device in Settings > Voice & Audio.".into());
                    return Task::none();
                }
                // Under half a second is a slip of the finger, as in Discord.
                if samples.len() < audio::RATE as usize / 2 {
                    return Task::none();
                }
                let Some(channel) = self.channel else {
                    return Task::none();
                };
                let Ok(enc) = crate::voicemsg::encode(&samples) else {
                    self.ui.upload_error = Some("Couldn't encode the voice message.".into());
                    return Task::none();
                };
                let note = VoiceNote { seconds: enc.seconds, waveform: enc.waveform.clone() };
                let levels: Arc<[f32]> = Arc::from(crate::voicemsg::levels(&enc.waveform));
                let file = Upload { name: "voice-message.ogg".into(), mime: "audio/ogg".into(), bytes: enc.ogg.into() };
                return self.send_out(
                    net::Outgoing { channel, files: vec![file], voice: Some(note), ..Default::default() },
                    Some((enc.seconds, levels)),
                );
            }
            UiMsg::Play(url) => {
                let same = self.ui.playing.as_ref().is_some_and(|p| p.url == url);
                if let Some(p) = self.ui.playing.take() {
                    p.stop.store(true, Ordering::Relaxed);
                }
                if same || url.is_empty() {
                    return Task::none();
                }
                self.ui.playing =
                    Some(Playing { url: url.clone(), stop: Arc::new(AtomicBool::new(false)), pos: Arc::new(AtomicU64::new(0)), total: 0 });
                let u = url.clone();
                return Task::perform(
                    async move {
                        let bytes = net::fetch_bytes(u).await?;
                        tokio::task::spawn_blocking(move || crate::voicemsg::decode(&bytes).map(Arc::<[f32]>::from))
                            .await
                            .map_err(|e| e.to_string())?
                    },
                    move |r| Message::Ui(UiMsg::VoiceLoaded(url.clone(), r)),
                );
            }
            UiMsg::VoiceLoaded(url, result) => {
                let Some(p) = self.ui.playing.as_mut().filter(|p| p.url == url) else {
                    return Task::none();
                };
                match result {
                    Ok(samples) => {
                        p.total = samples.len() as u64;
                        let (stop, pos) = (p.stop.clone(), p.pos.clone());
                        return Task::perform(
                            async move {
                                let _ = tokio::task::spawn_blocking(move || audio::play_mono(&samples, &stop, &pos)).await;
                            },
                            move |_| Message::Ui(UiMsg::Played(url.clone())),
                        );
                    }
                    Err(e) => {
                        self.ui.playing = None;
                        self.ui.upload_error = Some(format!("Couldn't play the voice message: {e}"));
                    }
                }
            }
            UiMsg::Played(url) => {
                if self.ui.playing.as_ref().is_some_and(|p| p.url == url) {
                    self.ui.playing = None;
                }
            }
            UiMsg::Tick => {}
            UiMsg::Quests => {
                self.ui.quests_open = true;
                self.ui.call_open = false;
                self.guild = None;
                self.channel = None;
                self.ui.quest_note = None;
                return Task::perform(net::fetch_quests(self.tok()), |r| Message::Ui(UiMsg::QuestsLoaded(r)));
            }
            UiMsg::QuestsLoaded(r) => {
                // The Quest's banner picture, through the same cache as chat pictures.
                let mut tasks = Vec::new();
                for url in r.iter().flatten().filter_map(|q| q.image.clone()) {
                    if self.images.get(&url).is_none() {
                        self.images.insert(url.clone(), Img::Loading);
                        tasks.push(Task::perform(net::fetch_image(url.clone(), 320, 180), move |r| Message::ImageLoaded(url.clone(), r)));
                    }
                }
                self.ui.quests = Some(r);
                return Task::batch(tasks);
            }
            UiMsg::Enroll(id) => {
                return Task::perform(net::enroll_quest(self.tok(), id), |r| Message::Ui(UiMsg::Enrolled(r)));
            }
            UiMsg::Enrolled(r) => {
                self.ui.quest_note = Some(match r {
                    Ok(()) => "Quest accepted. Play the game with Discord's own app open and it counts your time there.".into(),
                    Err(e) => format!("Couldn't accept the Quest: {e}"),
                });
                return Task::perform(net::fetch_quests(self.tok()), |r| Message::Ui(UiMsg::QuestsLoaded(r)));
            }
            UiMsg::Escape => {
                if self.viewer.take().is_some()
                    || std::mem::take(&mut self.ui.shortcuts)
                    || self.menu.take().is_some()
                    || self.popout.take().is_some()
                    || self.gifs.take().is_some()
                    || self.forwarding.take().is_some() | self.switcher.take().is_some()
                    || self.chat.escape()
                {
                    return Task::none();
                }
                if self.ui.status_menu || self.ui.plus_menu {
                    self.ui.status_menu = false;
                    self.ui.custom_edit = None;
                    self.ui.plus_menu = false;
                } else if self.ui.recording.is_some() {
                    return self.update_ui(UiMsg::StopRecord(false));
                } else if self.settings_open {
                    self.settings_open = false;
                } else if let (Some(c), Some(store)) = (self.channel, &mut self.store) {
                    // With nothing open, Escape marks the channel read, as in
                    // Discord, also after Mark Unread.
                    self.held_unread = None;
                    self.home.unread_from = None;
                    return super::menu::ack_all(self.token.clone().unwrap_or_default(), store.mark_read(&[c]));
                }
            }
            UiMsg::RevealEmail => self.ui.reveal_email = !self.ui.reveal_email,
            UiMsg::Notify(on) => {
                self.ui.notify = on;
                save_setting("notify", if on { "1" } else { "0" });
            }
            UiMsg::NoiseSuppression(on) => {
                crate::voice::denoise::set_enabled(on);
                save_setting("noise", if on { "1" } else { "0" });
            }
            UiMsg::AutoGate(auto) => {
                self.ui.gate = if auto { None } else { Some(crate::voice::gate::AUTO_DB) };
                crate::voice::gate::set_sensitivity(self.ui.gate);
                save_setting("gate", &self.ui.gate.map(|d| d.to_string()).unwrap_or_default());
            }
            UiMsg::Gate(db) => {
                self.ui.gate = Some(db);
                crate::voice::gate::set_sensitivity(self.ui.gate);
            }
            UiMsg::PushToTalk(on) => {
                self.ui.ptt = on;
                save_setting("input_mode", if on { "ptt" } else { "voice" });
                apply_ptt(on, self.ui.ptt_key.as_deref());
                // Discord asks for a key straight away the first time.
                if on && self.ui.ptt_key.is_none() {
                    self.ui.ptt_recording = true;
                    super::ptt::start_recording();
                }
            }
            UiMsg::RecordPtt => {
                self.ui.ptt_recording = true;
                super::ptt::start_recording();
            }
            UiMsg::PttBound(code) => {
                self.ui.ptt_recording = false;
                if let Some(code) = code {
                    save_setting("ptt_key", &code);
                    self.ui.ptt_key = Some(code);
                }
                apply_ptt(self.ui.ptt, self.ui.ptt_key.as_deref());
            }
            UiMsg::SaveGate => save_setting("gate", &self.ui.gate.map(|d| d.to_string()).unwrap_or_default()),
            UiMsg::Sounds(on) => {
                self.ui.sounds = on;
                save_setting("sounds", if on { "1" } else { "0" });
            }
        }
        Task::none()
    }

    /// Files and a voice note waiting to go out with the next message.
    pub(super) fn take_uploads(&mut self) -> Vec<Upload> {
        std::mem::take(&mut self.ui.uploads)
    }

    // ---------- rail ----------

    /// One rail entry: the server picture (or initials), which turns from a
    /// circle into a rounded square when hovered or selected, the white pill
    /// on the left, a mention badge, and the server's name on hover.
    pub(super) fn rail_item<'a>(
        &'a self,
        key: u64,
        name: &str,
        icon: Option<&str>,
        selected: bool,
        (unread, mentions): (bool, u32),
        msg: Message,
    ) -> Element<'a, Message> {
        let hot = self.ui.rail_hover == Some(key);
        let square = selected || hot;
        let pic = icon.and_then(|u| {
            let url = if square { format!("{u}#sq") } else { u.to_owned() };
            match self.faces.get(&url) {
                Some(Img::Ready(h, _)) => Some(h.clone()),
                _ => None,
            }
        });
        let inner: Element<'a, Message> = match pic {
            Some(h) => image(h).width(48).height(48).into(),
            None if key == 0 => container(image(crate::icons::get(Icon::Chat, Tint::Light)).width(26).height(26)).center(48).into(),
            None => container(text(initials(name)).size(15).font(BOLD).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None))
                .center(48)
                .into(),
        };
        let has_pic = icon.is_some_and(|u| self.faces.get(u).is_some_and(|i| matches!(i, Img::Ready(..))));
        let fill = (!has_pic).then_some(if square { ACCENT } else { BG });
        self.rail_slot(key, name, inner, fill, square, selected, (unread, mentions), msg)
    }

    /// The parts every rail entry shares, around its 48 px face: the fill
    /// and corner, the white pill on the left, the mention badge and the
    /// name shown on hover.
    #[allow(clippy::too_many_arguments)]
    fn rail_slot<'a>(
        &'a self,
        key: u64,
        name: &str,
        inner: Element<'a, Message>,
        fill: Option<Color>,
        square: bool,
        selected: bool,
        (unread, mentions): (bool, u32),
        msg: Message,
    ) -> Element<'a, Message> {
        let hot = self.ui.rail_hover == Some(key);
        let b = button(inner).width(48).height(48).padding(0).on_press(msg).style(move |_, _| button::Style {
            background: fill.map(Background::Color),
            text_color: if square { Color::WHITE } else { TEXT },
            border: Border { radius: (if square { 16.0 } else { 24.0 }).into(), ..Border::default() },
            ..Default::default()
        });
        let pill_h = if selected {
            40
        } else if hot {
            20
        } else if unread {
            8
        } else {
            0
        };
        let pill = container(Space::new().width(4).height(pill_h)).style(|_| rounded(Color::WHITE, 2.0));
        let mut stack = iced::widget::Stack::new().push(b);
        if mentions > 0 {
            stack = stack.push(container(badge(mentions)).align_right(48).align_bottom(48));
        }
        let tip = container(text(name.to_owned()).size(15).font(BOLD).shaping(text::Shaping::Advanced)).padding([8, 12]).style(tip_style);
        let item = mouse_area(tooltip(stack, tip, tooltip::Position::Right).gap(14))
            .on_enter(Message::Ui(UiMsg::RailHover(Some(key))))
            .on_exit(Message::Ui(UiMsg::RailHover(None)));
        row![container(pill).width(4).height(48).align_y(Alignment::Center), Space::new().width(8), item, Space::new().width(12)]
            .align_y(Alignment::Center)
            .into()
    }

    /// A server folder. Closed, it is a tinted square showing up to four of
    /// its servers in small, with the folder's unread pill and mentions;
    /// open, it is the folder icon with its servers listed under it on a
    /// tinted strip, as in Discord.
    pub(super) fn rail_folder<'a>(
        &'a self,
        store: &'a Store,
        folder: &'a model::Folder,
        guilds: &[&'a model::Guild],
    ) -> Element<'a, Message> {
        let color = folder_color(folder.color);
        // Folder ids and server ids could meet; the top bit keeps hover apart.
        let key = folder.id | 1 << 63;
        let name = folder.name.clone().unwrap_or_else(|| guilds.iter().map(|g| g.name.as_str()).collect::<Vec<_>>().join(", "));
        let selected = self.guild.is_some_and(|id| guilds.iter().any(|g| g.id == id));
        let (unread, mentions) = guilds.iter().map(|g| store.guild_unread(g)).fold((false, 0), |(u, m), (gu, gm)| (u || gu, m + gm));
        let toggle = Message::Ui(UiMsg::ToggleFolder(folder.id));
        if !self.ui.open_folders.contains(&folder.id) {
            let mini = |g: &model::Guild| -> Element<'a, Message> {
                match g.icon.as_deref().and_then(|u| self.faces.get(u)) {
                    Some(Img::Ready(h, _)) => image(h.clone()).width(16).height(16).into(),
                    _ => container(
                        text(initials(&g.name)).size(7).font(BOLD).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
                    )
                    .center(16)
                    .style(|_| rounded(BG, 8.0))
                    .into(),
                }
            };
            let mut grid = column![].spacing(4);
            for pair in guilds.chunks(2).take(2) {
                grid = grid.push(row(pair.iter().map(|g| mini(g))).spacing(4));
            }
            let inner = container(grid).center(48).into();
            let fill = Color { a: 0.4, ..color };
            // The pill shows only while the folder hides the open server.
            return self.rail_slot(key, &name, inner, Some(fill), true, selected, (unread, mentions), toggle);
        }
        let head = container(image(crate::icons::get(Icon::Folder, folder_tint(color))).width(28).height(28)).center(48).into();
        let mut col =
            column![self.rail_slot(key, &name, head, Some(Color { a: 0.4, ..color }), true, false, (false, 0), toggle)].spacing(8);
        for g in guilds {
            let (u, m) = store.guild_unread(g);
            let item = self.rail_item(g.id, &g.name, g.icon.as_deref(), self.guild == Some(g.id), (u, m), Message::SelectGuild(Some(g.id)));
            col = col.push(mouse_area(item).on_right_press(Message::Menu(super::menu::MenuMsg::Open(super::menu::Target::Guild(g.id)))));
        }
        // The strip behind an open folder, inset so the pills stay outside it.
        let strip = container(Space::new().width(48).height(Length::Fill)).style(move |_| rounded(Color { a: 0.12, ..color }, 16.0));
        iced::widget::Stack::new()
            .push(col)
            .push_under(container(strip).padding(Padding { left: 12.0, ..Padding::ZERO }).height(Length::Fill))
            .into()
    }

    // ---------- user panel ----------

    /// The bar at the bottom of the channel list: your picture with your
    /// status, your name, then mute, deafen and settings.
    pub(super) fn user_panel<'a>(&'a self, store: &'a Store) -> Element<'a, Message> {
        let me = store.me;
        let face = self.face(me, store.avatars.get(&me).map(|a| &**a), &store.my_name, 32.0);
        let shown = match self.status {
            Status::Connected => self.ui.status.as_str(),
            _ => "offline",
        };
        let avatar = iced::widget::Stack::new().push(container(face).center(36)).push(
            container(container(status_dot(shown, 10.0, PANEL)).padding(3).style(|_| rounded(PANEL, 8.0))).align_right(38).align_bottom(38),
        );
        let sub = match self.status {
            Status::Connected if !self.ui.custom.is_empty() => self.ui.custom.clone(),
            Status::Connected => status_label(&self.ui.status).to_owned(),
            Status::Reconnecting(s) => format!("Reconnecting in {s}s"),
            Status::Connecting => "Connecting…".to_owned(),
            Status::AuthFailed => "Logged out".to_owned(),
        };
        let who = button(
            row![
                avatar,
                column![
                    text(store.my_name.clone())
                        .size(14)
                        .font(BOLD)
                        .color(Color::WHITE)
                        .shaping(text::Shaping::Advanced)
                        .wrapping(text::Wrapping::None),
                    text(sub).size(12).color(MUTED).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
                ]
                .spacing(0),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding([2, 4])
        .width(Length::Fill)
        .on_press(Message::Ui(UiMsg::StatusMenu))
        .style(|_, s| button::Style {
            background: hot(s).then(|| Background::Color(Color::from_rgb8(0x3d, 0x3e, 0x45))),
            border: Border { radius: 6.0.into(), ..Border::default() },
            ..Default::default()
        });
        let (mute, deaf) = (self.self_mute || self.self_deaf, self.self_deaf);
        container(
            row![
                who,
                panel_button(
                    if mute { Icon::MicOff } else { Icon::Mic },
                    if mute { Tint::Red } else { Tint::Light },
                    mute,
                    if mute { "Unmute" } else { "Mute" },
                    Message::ToggleMute
                ),
                panel_button(
                    if deaf { Icon::HeadphonesOff } else { Icon::Headphones },
                    if deaf { Tint::Red } else { Tint::Light },
                    deaf,
                    if deaf { "Undeafen" } else { "Deafen" },
                    Message::ToggleDeafen
                ),
                panel_button(Icon::Gear, Tint::Light, false, "User Settings", Message::ToggleSettings),
            ]
            .spacing(2)
            .align_y(Alignment::Center),
        )
        .padding([6, 8])
        .style(|_| bg(surface(PANEL)))
        .into()
    }

    /// The menu over the user panel for picking a status.
    pub(super) fn status_menu<'a>(&'a self) -> Option<Element<'a, Message>> {
        if !self.ui.status_menu {
            return None;
        }
        let item = |s: &'static str, note: &'static str| {
            let mut c = column![text(status_label(s)).size(14)];
            if !note.is_empty() {
                c = c.push(text(note).size(12).color(MUTED));
            }
            button(row![status_dot(s, 12.0, Color::from_rgb8(0x11, 0x12, 0x14)), c.spacing(1)].spacing(10).align_y(Alignment::Center))
                .width(Length::Fill)
                .padding([7, 10])
                .on_press(Message::Ui(UiMsg::SetStatus(s)))
                .style(|_, st| menu_item(st, false))
        };
        // Discord puts the custom status at the top of this menu: a button,
        // or the field while typing one, and a way to clear it.
        let custom: Element<'a, Message> = match &self.ui.custom_edit {
            Some(t) => text_input("What's on your mind?", t)
                .id(CUSTOM_FIELD)
                .on_input(|t| Message::Ui(UiMsg::EditCustom(t)))
                .on_submit(Message::Ui(UiMsg::SaveCustom))
                .padding(8)
                .size(14)
                .into(),
            None => {
                let label = if self.ui.custom.is_empty() { "Set Custom Status" } else { "Edit Custom Status" };
                button(text(label).size(14))
                    .width(Length::Fill)
                    .padding([7, 10])
                    .on_press(Message::Ui(UiMsg::EditCustom(self.ui.custom.clone())))
                    .style(|_, st| menu_item(st, false))
                    .into()
            }
        };
        let mut top = column![custom].spacing(2);
        if !self.ui.custom.is_empty() {
            top = top.push(
                button(text("Clear Custom Status").size(14))
                    .width(Length::Fill)
                    .padding([7, 10])
                    .on_press(Message::Ui(UiMsg::ClearCustom))
                    .style(|_, st| menu_item(st, true)),
            );
        }
        Some(
            container(
                column![
                    top,
                    divider(),
                    item("online", ""),
                    divider(),
                    item("idle", ""),
                    item("dnd", "You will not receive desktop notifications"),
                    item("invisible", "You will appear offline"),
                ]
                .spacing(2),
            )
            .padding(6)
            .width(Length::Fill)
            .style(menu_style)
            .into(),
        )
    }

    // ---------- settings ----------

    /// The full-window settings screen, like Discord's User Settings.
    pub(super) fn view_settings<'a>(&'a self, store: &'a Store) -> Element<'a, Message> {
        let heading = |t: &'static str| {
            container(text(t).size(12).font(BOLD).color(FAINT)).padding(Padding { top: 6.0, right: 10.0, bottom: 6.0, left: 10.0 })
        };
        let item = |label: &'static str, page: Page| {
            let on = self.ui.page == page;
            button(text(label).size(15))
                .width(Length::Fill)
                .padding([6, 10])
                .on_press(Message::Ui(UiMsg::Page(page)))
                .style(move |_, s| item_style(on, s))
        };
        let side = column![
            heading("USER SETTINGS"),
            item("My Account", Page::Account),
            Space::new().height(8),
            heading("APP SETTINGS"),
            item("Appearance", Page::Appearance),
            item("Voice & Audio", Page::Voice),
            Space::new().height(8),
            divider(),
            button(text("Log Out").size(15))
                .width(Length::Fill)
                .padding([6, 10])
                .on_press(Message::Logout)
                .style(|_, s| menu_item(s, true)),
            Space::new().height(8),
            text(format!("rusdcord {}", env!("CARGO_PKG_VERSION"))).size(12).color(FAINT),
        ]
        .spacing(2)
        .width(218)
        .padding(Padding { top: 60.0, right: 6.0, bottom: 20.0, left: 20.0 });
        let side = container(scrollable(side).direction(thin_scroll()))
            .width(Length::FillPortion(2))
            .height(Length::Fill)
            .align_x(iced::alignment::Horizontal::Right)
            .style(|_| bg(surface(BG_SIDE)));
        let page: Element<'a, Message> = match self.ui.page {
            Page::Account => self.page_account(store),
            Page::Voice => self.page_voice(),
            Page::Appearance => self.page_appearance(),
        };
        let close = column![
            button(container(image(crate::icons::get(Icon::Close, Tint::Muted)).width(18).height(18)).center(36))
                .padding(0)
                .on_press(Message::ToggleSettings)
                .style(|_, s| button::Style {
                    border: Border {
                        radius: 18.0.into(),
                        width: 2.0,
                        color: if matches!(s, button::Status::Hovered) { TEXT } else { FAINT },
                    },
                    ..Default::default()
                }),
            text("ESC").size(12).font(BOLD).color(FAINT),
        ]
        .spacing(6)
        .align_x(Alignment::Center);
        let content = row![
            container(
                scrollable(container(page).max_width(740).padding(Padding { top: 60.0, right: 40.0, bottom: 60.0, left: 40.0 }))
                    .direction(thin_scroll())
            )
            .width(Length::Fill),
            container(close).padding(Padding { top: 60.0, right: 20.0, bottom: 0.0, left: 0.0 })
        ];
        let content = container(content).width(Length::FillPortion(3)).height(Length::Fill).style(|_| bg(surface(BG)));
        row![side, content].into()
    }

    fn page_account<'a>(&'a self, store: &'a Store) -> Element<'a, Message> {
        let me = store.me;
        let face = self.dressed_face(store, me, store.avatars.get(&me).map(|a| &**a), &store.my_name, 80.0);
        let banner = container(Space::new()).width(Length::Fill).height(100).style(|_| container::Style {
            background: Some(Background::Color(ACCENT)),
            border: Border { radius: iced::border::Radius::default().top(8.0), ..Border::default() },
            ..Default::default()
        });
        let ring = container(face).padding(6).style(|_| rounded(BG_RAIL, 60.0));
        let field = |label: &'static str, value: String, extra: Option<Element<'a, Message>>| {
            let mut r = row![
                column![text(label).size(12).font(BOLD).color(MUTED), text(value).size(15).color(TEXT).shaping(text::Shaping::Advanced)]
                    .spacing(2)
                    .width(Length::Fill)
            ];
            if let Some(e) = extra {
                r = r.push(e);
            }
            r.align_y(Alignment::Center)
        };
        let email = match (&store.my_email, self.ui.reveal_email) {
            (Some(e), true) => e.clone(),
            (Some(e), false) => {
                let (user, domain) = e.split_once('@').unwrap_or((e, ""));
                format!("{}@{domain}", "*".repeat(user.chars().count().min(12)))
            }
            (None, _) => "Not shared with this app".into(),
        };
        let reveal = store.my_email.is_some().then(|| {
            Element::from(
                button(text(if self.ui.reveal_email { "Hide" } else { "Reveal" }).size(13).color(LINK))
                    .padding([4, 8])
                    .on_press(Message::Ui(UiMsg::RevealEmail))
                    .style(|_, _| button::Style::default()),
            )
        });
        let details = container(
            column![
                field("DISPLAY NAME", store.my_name.clone(), None),
                field("USERNAME", store.my_username.clone(), None),
                field("EMAIL", email, reveal),
                field("STATUS", status_label(&self.ui.status).to_owned(), None),
            ]
            .spacing(18),
        )
        .padding(16)
        .width(Length::Fill)
        .style(|_| rounded(BG_SIDE, 8.0));
        let card = container(
            column![
                banner,
                container(
                    row![
                        ring,
                        column![
                            text(store.my_name.clone()).size(20).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced),
                            text(store.my_username.clone()).size(14).color(MUTED),
                        ]
                        .spacing(2)
                    ]
                    .spacing(12)
                    .align_y(Alignment::End)
                )
                .padding(Padding { top: -46.0, right: 16.0, bottom: 0.0, left: 16.0 }),
                container(details).padding(16),
            ]
            .spacing(0),
        )
        .width(Length::Fill)
        .style(|_| rounded(BG_RAIL, 8.0));
        column![
            text("My Account").size(20).font(BOLD).color(Color::WHITE),
            card,
            text("Your name, picture and password are changed in Discord's own app or website.").size(13).color(FAINT),
            Space::new().height(12),
            button(text("Log Out").size(14).font(BOLD).color(Color::WHITE))
                .padding([10, 18])
                .on_press(Message::Logout)
                .style(|_, s| call_style(RED, s)),
        ]
        .spacing(16)
        .into()
    }

    fn page_voice<'a>(&'a self) -> Element<'a, Message> {
        let mut mics = vec![default_device()];
        mics.extend(self.ui.mics.iter().cloned());
        let mut speakers = vec![default_device()];
        speakers.extend(self.ui.speakers.iter().cloned());
        let pick = |list: &[AudioDevice], id: &Option<String>| {
            list.iter().find(|d| Some(&d.id) == id.as_ref()).cloned().or_else(|| Some(default_device()))
        };
        let sel_mic = pick(&mics, &self.ui.mic);
        let sel_spk = pick(&speakers, &self.ui.speaker);
        let label = |t: &'static str| text(t).size(12).font(BOLD).color(MUTED);
        let pl_style = |_: &Theme, s: pick_list::Status| pick_list::Style {
            text_color: TEXT,
            placeholder_color: FAINT,
            handle_color: MUTED,
            background: Background::Color(BG_RAIL),
            border: Border {
                radius: 4.0.into(),
                width: 1.0,
                color: if matches!(s, pick_list::Status::Hovered | pick_list::Status::Opened { .. }) {
                    Color::from_rgb8(0x4e, 0x50, 0x58)
                } else {
                    Color::TRANSPARENT
                },
            },
        };
        let in_list = pick_list(mics, sel_mic, |d| Message::Ui(UiMsg::PickMic(d)))
            .width(Length::Fill)
            .padding(10)
            .style(pl_style)
            .menu_style(pick_menu_style);
        let out_list = pick_list(speakers, sel_spk, |d| Message::Ui(UiMsg::PickSpeaker(d)))
            .width(Length::Fill)
            .padding(10)
            .style(pl_style)
            .menu_style(pick_menu_style);
        let in_vol = slider(0.0..=2.0, self.ui.in_vol, |v| Message::Ui(UiMsg::InVolume(v)))
            .step(0.01_f32)
            .on_release(Message::Ui(UiMsg::SaveVolumes));
        let out_vol = slider(0.0..=2.0, self.ui.out_vol, |v| Message::Ui(UiMsg::OutVolume(v)))
            .step(0.01_f32)
            .on_release(Message::Ui(UiMsg::SaveVolumes));
        let note = if self.voice.is_some() { "A change applies to your call right away." } else { "Used for calls and voice messages." };
        column![
            text("Voice & Audio").size(20).font(BOLD).color(Color::WHITE),
            row![
                column![label("INPUT DEVICE"), in_list].spacing(8).width(Length::Fill),
                column![label("OUTPUT DEVICE"), out_list].spacing(8).width(Length::Fill),
            ]
            .spacing(16),
            row![
                column![label("INPUT VOLUME"), in_vol, text(format!("{}%", (self.ui.in_vol * 100.0).round())).size(12).color(FAINT)]
                    .spacing(8)
                    .width(Length::Fill),
                column![label("OUTPUT VOLUME"), out_vol, text(format!("{}%", (self.ui.out_vol * 100.0).round())).size(12).color(FAINT)]
                    .spacing(8)
                    .width(Length::Fill),
            ]
            .spacing(16),
            text(note).size(13).color(FAINT),
            column![
                label("VOICE PROCESSING"),
                iced::widget::checkbox(crate::voice::denoise::enabled())
                    .label("Noise suppression")
                    .on_toggle(|on| Message::Ui(UiMsg::NoiseSuppression(on)))
                    .size(18)
                    .text_size(15),
                text("Filters out background noise such as fans, typing and hum before others hear you.").size(13).color(FAINT),
                iced::widget::checkbox(self.ui.sounds)
                    .label("Sound effects")
                    .on_toggle(|on| Message::Ui(UiMsg::Sounds(on)))
                    .size(18)
                    .text_size(15),
                text("A sound when someone joins or leaves your call, and when a message reaches you.").size(13).color(FAINT),
            ]
            .spacing(8),
            self.input_mode(),
            if self.ui.ptt { Space::new().into() } else { self.input_sensitivity() },
        ]
        .spacing(20)
        .into()
    }

    /// Discord's "Open Discord" setting. It starts in the tray, so signing in
    /// to your computer doesn't throw a window at you. Hidden where we don't
    /// know how to register a login item.
    fn startup_setting<'a>(&'a self) -> Element<'a, Message> {
        if !crate::autostart::supported() {
            return Space::new().into();
        }
        let note = match &self.bg.autostart_error {
            Some(e) => text(format!("Couldn't change that: {e}")).size(13).color(theme::RED),
            None => text("Starts in the tray when you sign in to your computer, so you're online without a window in the way.")
                .size(13)
                .color(FAINT),
        };
        column![
            text("STARTUP").size(12).font(BOLD).color(MUTED),
            iced::widget::checkbox(self.bg.autostart)
                .label("Open rusdcord when you sign in")
                .on_toggle(|on| Message::Window(WindowMsg::Autostart(on)))
                .size(18)
                .text_size(15),
            note,
        ]
        .spacing(8)
        .into()
    }

    /// Discord's "Input Mode": voice activity, or push-to-talk with the key
    /// to hold.
    fn input_mode<'a>(&'a self) -> Element<'a, Message> {
        let mut col = column![
            text("INPUT MODE").size(12).font(BOLD).color(MUTED),
            iced::widget::radio("Voice Activity", false, Some(self.ui.ptt), |p| Message::Ui(UiMsg::PushToTalk(p))).size(18).text_size(15),
            iced::widget::radio("Push to Talk", true, Some(self.ui.ptt), |p| Message::Ui(UiMsg::PushToTalk(p))).size(18).text_size(15),
        ]
        .spacing(8);
        if self.ui.ptt {
            let key = match (&self.ui.ptt_key, self.ui.ptt_recording) {
                (_, true) => "Press a key…".to_owned(),
                (Some(k), false) => super::ptt::label(k),
                (None, false) => "No key yet".to_owned(),
            };
            let record = if self.ui.ptt_recording { "Recording" } else { "Edit Keybind" };
            col = col.push(text("SHORTCUT").size(12).font(BOLD).color(MUTED));
            col = col.push(
                row![
                    container(text(key).size(15).color(if self.ui.ptt_recording { RED } else { TEXT }))
                        .padding([8, 12])
                        .width(Length::Fill)
                        .style(|_| rounded(BG_RAIL, 4.0)),
                    button(text(record).size(14))
                        .padding([8, 14])
                        .on_press_maybe((!self.ui.ptt_recording).then_some(Message::Ui(UiMsg::RecordPtt)))
                        .style(|_, s| primary_style(s)),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
            col = col.push(
                text("Hold the key while rusdcord's window is in front to talk. It goes by the key's place on the keyboard, so it works in any layout.")
                    .size(12)
                    .color(FAINT),
            );
        }
        col.into()
    }

    /// Discord's "Input Sensitivity": automatic, or a slider in dB with the
    /// mic's live level under it while in a call, so the right spot is easy
    /// to find by talking.
    fn input_sensitivity<'a>(&'a self) -> Element<'a, Message> {
        let mut col = column![
            text("INPUT SENSITIVITY").size(12).font(BOLD).color(MUTED),
            iced::widget::checkbox(self.ui.gate.is_none())
                .label("Automatically determine input sensitivity")
                .on_toggle(|on| Message::Ui(UiMsg::AutoGate(on)))
                .size(18)
                .text_size(15),
        ]
        .spacing(8);
        if let Some(db) = self.ui.gate {
            col =
                col.push(slider(-100.0..=0.0, db, |v| Message::Ui(UiMsg::Gate(v))).step(1.0_f32).on_release(Message::Ui(UiMsg::SaveGate)));
            col = col.push(text(format!("Others hear you once your mic is louder than {db:.0} dB.")).size(12).color(FAINT));
        }
        if self.voice.is_some() {
            // The bar fills to the mic's level, green once it opens the gate.
            let level = crate::voice::gate::level_db();
            let threshold = self.ui.gate.unwrap_or(crate::voice::gate::AUTO_DB);
            let fill = ((level + 100.0) / 100.0).clamp(0.0, 1.0);
            let color = if level > threshold { GREEN } else { Color::from_rgb8(0xf0, 0xb2, 0x32) };
            let on = (fill * 1000.0) as u16 + 1;
            let bar = container(row![
                container(Space::new()).width(Length::FillPortion(on)).height(6).style(move |_| rounded(color, 3.0)),
                Space::new().width(Length::FillPortion(1002 - on)).height(6),
            ])
            .width(Length::Fill)
            .style(|_| rounded(BG_RAIL, 3.0));
            col = col.push(bar);
        }
        col.into()
    }

    fn page_appearance<'a>(&'a self) -> Element<'a, Message> {
        let label = |t: &'static str| text(t).size(12).font(BOLD).color(MUTED);
        let restart_needed = self.see_through_next != see_through();
        let mut see = column![
            label("TRANSPARENCY"),
            iced::widget::checkbox(self.see_through_next)
                .label("See-through window")
                .on_toggle(Message::SetSeeThrough)
                .size(18)
                .text_size(15),
            text("Your desktop shows behind the app. With Hyprland or KDE blur on, it looks like frosted glass.").size(13).color(FAINT),
        ]
        .spacing(8);
        if restart_needed {
            see = see.push(
                row![
                    text("Restart rusdcord to apply this.").size(13).color(IDLE),
                    button(text("Restart now").size(13))
                        .padding([6, 12])
                        .on_press(Message::Ui(UiMsg::Restart))
                        .style(|_, s| primary_style(s)),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            );
        }
        if see_through() {
            see = see.push(
                column![
                    text(format!("Window opacity: {}%", (self.ui.opacity * 100.0).round())).size(14),
                    slider(0.4..=1.0, self.ui.opacity, |v| Message::Ui(UiMsg::Opacity(v))).step(0.01_f32),
                ]
                .spacing(6),
            );
        }
        column![
            text("Appearance").size(20).font(BOLD).color(Color::WHITE),
            see,
            column![
                label("ANIMATED PICTURES"),
                row![
                    choice("On hover", self.anim_mode == AnimMode::Hover, Message::SetAnimMode(AnimMode::Hover)),
                    choice("Always", self.anim_mode == AnimMode::Always, Message::SetAnimMode(AnimMode::Always)),
                    choice("Off", self.anim_mode == AnimMode::Off, Message::SetAnimMode(AnimMode::Off)),
                ]
                .spacing(6),
                text("Profile pictures and decorations. On hover plays them like Discord and costs nothing when idle.").size(13).color(FAINT),
            ]
            .spacing(8),
            column![
                label("NOTIFICATIONS"),
                iced::widget::checkbox(self.ui.notify).label("Desktop notifications").on_toggle(|on| Message::Ui(UiMsg::Notify(on))).size(18).text_size(15),
                text("For direct messages and mentions, while you're looking at another chat or another window. Off while you're on Do Not Disturb.").size(13).color(FAINT),
            ]
            .spacing(8),
            column![
                label("WHEN YOU CLOSE THE WINDOW"),
                iced::widget::checkbox(self.bg.close_to_tray)
                    .label("Keep running in the tray")
                    .on_toggle(|on| Message::Window(WindowMsg::CloseToTray(on)))
                    .size(18)
                    .text_size(15),
                text(if self.bg.tray {
                    "You stay online and still get messages, calls and notifications. Quit from the tray icon."
                } else {
                    "Your desktop shows no tray right now, so closing the window quits."
                })
                .size(13)
                .color(FAINT),
            ]
            .spacing(8),
            self.startup_setting(),
        ]
        .spacing(28)
        .into()
    }

    // ---------- call ----------

    /// Whether the main area shows the call screen.
    pub(super) fn call_shown(&self) -> bool {
        self.ui.call_open && self.voice.as_ref().is_some_and(|v| v.guild.is_some())
    }

    /// The call screen: a tile for each person (green outline while they
    /// talk, LIVE when they share their screen) and the round controls.
    /// `compact` is the strip over a DM's messages.
    pub(super) fn view_call<'a>(&'a self, store: &'a Store, compact: bool) -> Element<'a, Message> {
        let Some(v) = &self.voice else {
            return Space::new().into();
        };
        let members = store.voice_members(v.channel);
        let n = members.len().max(1);
        let cols = match n {
            1 => 1,
            2..=4 => 2,
            5..=9 => 3,
            _ => 4,
        };
        let face_size = if compact {
            64.0
        } else if n <= 2 {
            96.0
        } else {
            80.0
        };
        let mut grid = column![].spacing(8).height(Length::Fill);
        for chunk in members.chunks(cols) {
            let mut r = row![].spacing(8).height(Length::Fill);
            for (user, st) in chunk {
                r = r.push(self.call_tile(store, *user, *st, face_size));
            }
            for _ in chunk.len()..cols {
                r = r.push(Space::new().width(Length::Fill));
            }
            grid = grid.push(r);
        }
        if members.is_empty() {
            grid = grid.push(container(text("Connecting…").size(16).color(MUTED)).center(Length::Fill));
        }
        let (mute, deaf) = (self.self_mute || self.self_deaf, self.self_deaf);
        let sharing = self.sharing.is_some();
        let controls = row![
            call_button(
                if mute { Icon::MicOff } else { Icon::Mic },
                if mute { Tint::Red } else { Tint::Light },
                mute,
                if mute { "Unmute" } else { "Mute" },
                Some(Message::ToggleMute)
            ),
            call_button(
                if deaf { Icon::HeadphonesOff } else { Icon::Headphones },
                if deaf { Tint::Red } else { Tint::Light },
                deaf,
                if deaf { "Undeafen" } else { "Deafen" },
                Some(Message::ToggleDeafen)
            ),
            call_button(Icon::CameraOff, Tint::Muted, false, "Camera isn't supported yet", None),
            call_button(
                Icon::Screen,
                if sharing { Tint::Red } else { Tint::Light },
                false,
                if sharing { "Stop Streaming" } else { "Share Your Screen" },
                Some(if sharing { Message::StopSharing } else { Message::ShareScreen })
            ),
            tooltip(
                button(container(image(crate::icons::get(Icon::Phone, Tint::Light)).width(26).height(26)).center_x(76).center_y(56))
                    .padding(0)
                    .on_press(Message::LeaveVoice)
                    .style(|_, s| {
                        let c = if hot(s) { Color::from_rgb8(0xa1, 0x28, 0x29) } else { Color::from_rgb8(0xda, 0x37, 0x3c) };
                        button::Style {
                            background: Some(Background::Color(c)),
                            border: Border { radius: 28.0.into(), ..Border::default() },
                            ..Default::default()
                        }
                    }),
                container(text("Disconnect").size(13)).padding([6, 10]).style(tip_style),
                tooltip::Position::Top
            ),
        ]
        .spacing(14)
        .align_y(Alignment::Center);
        let place = store.channels.get(&v.channel).map(|c| c.name.clone()).unwrap_or_else(|| "Call".into());
        let state = match v.connected {
            Some(true) => "Voice Connected · End-to-end encrypted",
            Some(false) => "Voice Connected",
            None => "Connecting…",
        };
        let mut top = row![
            image(crate::icons::get(Icon::Speaker, Tint::Light)).width(20).height(20),
            text(place).size(16).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
            text(state).size(12).color(if v.connected.is_some() { GREEN } else { IDLE }),
        ]
        .spacing(10)
        .align_y(Alignment::Center);
        top = top.push(Space::new().width(Length::Fill));
        top = top.push(
            button(text(if compact { "Hide" } else { "Back to chat" }).size(13))
                .padding([6, 12])
                .on_press(Message::Ui(UiMsg::ShowCall(false)))
                .style(|_, s| item_style(false, s)),
        );
        let mut body = column![top, grid, container(controls).center_x(Length::Fill)].spacing(16).padding(16);
        if let Some(p) = &v.problem {
            body = body.push(container(text(p.clone()).size(13).color(IDLE)).center_x(Length::Fill));
        }
        let h = if compact { Length::Fixed(340.0) } else { Length::Fill };
        container(body).width(Length::Fill).height(h).style(|_| bg(surface(CALL_BG))).into()
    }

    fn call_tile<'a>(&'a self, store: &'a Store, user: u64, st: model::VoiceState, face_size: f32) -> Element<'a, Message> {
        let name = store.name(user).to_string();
        let talking = self.speaking.contains(&user);
        let face = self.dressed_face(store, user, store.avatars.get(&user).map(|a| &**a), &name, face_size);
        let mut tag =
            row![text(name).size(13).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None)]
                .spacing(6)
                .align_y(Alignment::Center);
        if st.deafened {
            tag = tag.push(image(crate::icons::get(Icon::HeadphonesOff, Tint::Red)).width(14).height(14));
        } else if st.muted {
            tag = tag.push(image(crate::icons::get(Icon::MicOff, Tint::Red)).width(14).height(14));
        }
        let tag = container(tag).padding([3, 8]).style(|_| rounded(Color::from_rgba8(0, 0, 0, 0.55), 6.0));
        let mut stack = iced::widget::Stack::new()
            .push(container(face).center(Length::Fill))
            .push(container(tag).align_left(Length::Fill).align_bottom(Length::Fill).padding(10));
        if st.streaming {
            let live = if user == store.me {
                Element::from(live_pill())
            } else {
                button(row![live_pill(), text("Watch Stream").size(13).color(Color::WHITE)].spacing(6).align_y(Alignment::Center))
                    .padding([6, 10])
                    .on_press(Message::Watch(st.channel, user))
                    .style(|_, s| button::Style {
                        background: Some(Background::Color(if matches!(s, button::Status::Hovered) {
                            Color::from_rgba8(0, 0, 0, 0.8)
                        } else {
                            Color::from_rgba8(0, 0, 0, 0.55)
                        })),
                        border: Border { radius: 6.0.into(), ..Border::default() },
                        ..Default::default()
                    })
                    .into()
            };
            stack = stack.push(container(live).align_right(Length::Fill).align_top(Length::Fill).padding(10));
        }
        let tint = face_tint(user);
        container(stack)
            .width(Length::Fill)
            .height(Length::Fill)
            .style(move |_| container::Style {
                background: Some(Background::Color(tint)),
                border: Border { radius: 8.0.into(), width: if talking { 3.0 } else { 0.0 }, color: GREEN },
                ..Default::default()
            })
            .into()
    }

    // ---------- composer ----------

    /// The + button at the left of the message box.
    pub(super) fn plus_button<'a>(&self) -> Element<'a, Message> {
        let on = self.ui.plus_menu;
        button(container(image(crate::icons::get(Icon::Plus, Tint::Dark)).width(16).height(16)).center(24))
            .padding(0)
            .on_press(Message::Ui(UiMsg::Plus))
            .style(move |_, s| button::Style {
                background: Some(Background::Color(if on || matches!(s, button::Status::Hovered) { TEXT } else { MUTED })),
                border: Border { radius: 12.0.into(), ..Border::default() },
                ..Default::default()
            })
            .into()
    }

    /// What sits above the message box: the + menu, files waiting to go,
    /// the recording bar, or an upload problem.
    pub(super) fn composer_extras<'a>(&'a self) -> Vec<Element<'a, Message>> {
        let mut out: Vec<Element<'a, Message>> = Vec::new();
        if self.ui.plus_menu {
            let item = |icon: Icon, label: &'static str, msg: Message| {
                button(
                    row![image(crate::icons::get(icon, Tint::Light)).width(20).height(20), text(label).size(14)]
                        .spacing(10)
                        .align_y(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([8, 10])
                .on_press(msg)
                .style(|_, s| menu_item(s, false))
            };
            out.push(
                container(
                    column![
                        item(Icon::File, "Upload a File", Message::Ui(UiMsg::PickFiles)),
                        item(Icon::Mic, "Record Voice Message", Message::Ui(UiMsg::Record)),
                    ]
                    .spacing(2),
                )
                .padding(6)
                .width(240)
                .style(menu_style)
                .into(),
            );
        }
        if !self.ui.uploads.is_empty() {
            let mut r = row![].spacing(8);
            for (i, f) in self.ui.uploads.iter().enumerate() {
                let kind = if f.mime.starts_with("image/") {
                    "🖼"
                } else if f.mime.starts_with("audio/") {
                    "🎵"
                } else if f.mime.starts_with("video/") {
                    "🎞"
                } else {
                    "📄"
                };
                r = r.push(
                    container(
                        column![
                            row![
                                Space::new().width(Length::Fill),
                                button(image(crate::icons::get(Icon::Close, Tint::Red)).width(16).height(16))
                                    .padding(2)
                                    .on_press(Message::Ui(UiMsg::RemoveUpload(i)))
                                    .style(|_, s| button::Style {
                                        background: matches!(s, button::Status::Hovered).then(|| Background::Color(HOVER)),
                                        border: Border { radius: 4.0.into(), ..Border::default() },
                                        ..Default::default()
                                    }),
                            ],
                            container(text(kind).size(34).shaping(text::Shaping::Advanced)).center_x(Length::Fill),
                            text(f.name.clone()).size(12).color(TEXT).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
                            text(human_size(f.bytes.len() as u64)).size(11).color(FAINT),
                        ]
                        .spacing(4),
                    )
                    .width(150)
                    .padding(8)
                    .clip(true)
                    .style(|_| rounded(BG_SIDE, 8.0)),
                );
            }
            out.push(
                scrollable(r).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new().width(4).scroller_width(4))).into(),
            );
        }
        if let Some(rec) = &self.ui.recording {
            let secs = rec.started.elapsed().as_secs_f32();
            let level = f32::from_bits(rec.level.load(Ordering::Relaxed));
            let dot = container(Space::new().width(10).height(10)).style(|_| rounded(RED, 5.0));
            let meter = container(container(Space::new()).width(160.0 * level.clamp(0.02, 1.0)).height(6).style(|_| rounded(GREEN, 3.0)))
                .width(160)
                .style(|_| rounded(BG_RAIL, 3.0));
            out.push(
                container(
                    row![
                        dot,
                        text(format!("Recording {}", mmss(secs))).size(14).color(TEXT),
                        meter,
                        Space::new().width(Length::Fill),
                        button(text("Cancel").size(13))
                            .padding([6, 12])
                            .on_press(Message::Ui(UiMsg::StopRecord(false)))
                            .style(|_, s| item_style(false, s)),
                        button(text("Send").size(13))
                            .padding([6, 14])
                            .on_press(Message::Ui(UiMsg::StopRecord(true)))
                            .style(|_, s| primary_style(s)),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center),
                )
                .padding([8, 12])
                .style(|_| rounded(BG_SIDE, 8.0))
                .into(),
            );
        }
        if let Some(e) = &self.ui.upload_error {
            out.push(text(e.clone()).size(13).color(RED).shaping(text::Shaping::Advanced).into());
        }
        out
    }

    /// A message's files while they upload, as Discord shows them: the
    /// names, a bar, how much has gone, and an ✕ that stops it.
    pub(super) fn upload_card<'a>(&'a self, m: &'a model::Message, nonce: &'a str) -> Element<'a, Message> {
        let Some(up) = self.uploads.get(nonce) else {
            return Space::new().into();
        };
        let sent = up.sent.load(Ordering::Relaxed).min(up.total);
        let names = match m.attachments.as_slice() {
            [one] => one.filename.clone(),
            many => format!("{} files", many.len()),
        };
        let bar =
            iced::widget::progress_bar(0.0..=up.total.max(1) as f32, sent as f32).girth(6).style(|_| iced::widget::progress_bar::Style {
                background: Background::Color(BG_INPUT),
                bar: Background::Color(ACCENT),
                border: Border { radius: 3.0.into(), ..Border::default() },
            });
        let info = column![
            text(names).size(14).color(TEXT).shaping(text::Shaping::Advanced).wrapping(text::Wrapping::None),
            bar,
            text(format!("{} of {}", if sent == 0 { "0 B".into() } else { human_size(sent) }, human_size(up.total))).size(12).color(FAINT),
        ]
        .spacing(4)
        .width(Length::Fill);
        let cancel = button(text("✕").size(14).shaping(text::Shaping::Advanced))
            .padding([4, 8])
            .style(|_, s| button::Style {
                background: matches!(s, button::Status::Hovered).then_some(Background::Color(HOVER)),
                text_color: MUTED,
                border: Border { radius: 4.0.into(), ..Border::default() },
                ..Default::default()
            })
            .on_press(Message::CancelUpload(nonce.to_owned()));
        let card = row![text("📄").size(26).shaping(text::Shaping::Advanced), info, cancel].spacing(10).align_y(Alignment::Center);
        container(card).padding([10, 12]).max_width(420).style(|_| rounded(BG_SIDE, 8.0)).into()
    }

    /// A voice message in the chat: play button, waveform and time.
    pub(super) fn voice_bubble<'a>(&'a self, a: &'a model::Attachment, seconds: f32, levels: &'a [f32]) -> Element<'a, Message> {
        let playing = self.ui.playing.as_ref().filter(|p| p.url == a.url && !a.url.is_empty());
        let frac = playing.filter(|p| p.total > 0).map(|p| (p.pos.load(Ordering::Relaxed) as f32 / p.total as f32).min(1.0)).unwrap_or(0.0);
        let icon = if playing.is_some() { Icon::Pause } else { Icon::Play };
        let play = button(container(image(crate::icons::get(icon, Tint::Light)).width(18).height(18)).center(32))
            .padding(0)
            .on_press_maybe((!a.url.is_empty()).then(|| Message::Ui(UiMsg::Play(a.url.clone()))))
            .style(|_, s| button::Style {
                background: Some(Background::Color(if matches!(s, button::Status::Hovered) {
                    Color::from_rgb8(0x47, 0x52, 0xc4)
                } else {
                    ACCENT
                })),
                border: Border { radius: 16.0.into(), ..Border::default() },
                ..Default::default()
            });
        // Discord sends far more loudness steps than fit; 40 bars is what its own player shows.
        const BARS: usize = 40;
        let mut wave = row![].spacing(2).align_y(Alignment::Center).height(28);
        for i in 0..BARS {
            let v = if levels.is_empty() {
                0.3
            } else {
                let a0 = i * levels.len() / BARS;
                let a1 = ((i + 1) * levels.len() / BARS).max(a0 + 1).min(levels.len());
                levels[a0..a1].iter().cloned().fold(0.0, f32::max)
            };
            let done = (i as f32 + 0.5) / BARS as f32 <= frac;
            wave = wave.push(
                container(Space::new())
                    .width(3)
                    .height((v * 24.0).max(3.0))
                    .style(move |_| rounded(if done { Color::WHITE } else { Color::from_rgb8(0x8a, 0x8f, 0xc9) }, 1.5)),
            );
        }
        let time = if playing.is_some() { mmss(seconds * frac) } else { mmss(seconds) };
        container(row![play, wave, text(time).size(13).color(TEXT)].spacing(10).align_y(Alignment::Center))
            .padding([8, 12])
            .style(|_| rounded(BG_SIDE, 22.0))
            .into()
    }

    // ---------- quests ----------

    /// The Quests entry at the top of the Direct Messages list.
    pub(super) fn quests_entry<'a>(&self) -> Element<'a, Message> {
        let on = self.ui.quests_open;
        button(
            row![
                image(crate::icons::get(Icon::Compass, Tint::Light)).width(22).height(22),
                text("Quests").size(15).color(if on { Color::WHITE } else { MUTED })
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([8, 10])
        .on_press(Message::Ui(UiMsg::Quests))
        .style(move |_, s| item_style(on, s))
        .into()
    }

    pub(super) fn view_quests<'a>(&'a self) -> Element<'a, Message> {
        let header = container(
            row![image(crate::icons::get(Icon::Compass, Tint::Light)).width(22).height(22), text("Quests").size(16).font(BOLD)]
                .spacing(10)
                .align_y(Alignment::Center),
        )
        .padding([14, 16])
        .width(Length::Fill);
        let mut list = column![].spacing(16).padding(20).max_width(900);
        list = list.push(text("Complete Quests to earn rewards. Playing counts through Discord's own app, which sees the game running; rusdcord shows your Quests and can accept them.").size(13).color(FAINT));
        if let Some(n) = &self.ui.quest_note {
            list = list.push(text(n.clone()).size(13).color(IDLE));
        }
        match &self.ui.quests {
            None => list = list.push(text("Loading Quests…").color(MUTED)),
            Some(Err(e)) => list = list.push(text(format!("Couldn't load Quests: {e}")).color(RED)),
            Some(Ok(qs)) if qs.is_empty() => list = list.push(text("No Quests right now. Check back later.").color(MUTED)),
            Some(Ok(qs)) => {
                for q in qs {
                    list = list.push(self.quest_card(q));
                }
            }
        }
        container(column![header, scrollable(container(list).center_x(Length::Fill)).height(Length::Fill).direction(thin_scroll())])
            .width(Length::Fill)
            .height(Length::Fill)
            .style(|_| bg(surface(BG)))
            .into()
    }

    fn quest_card<'a>(&'a self, q: &'a Quest) -> Element<'a, Message> {
        let mut info = column![
            text(if q.publisher.is_empty() || q.publisher == q.game {
                q.game.to_uppercase()
            } else {
                format!("{} · {}", q.game.to_uppercase(), q.publisher)
            })
            .size(12)
            .font(BOLD)
            .color(MUTED)
            .shaping(text::Shaping::Advanced),
            text(q.name.clone()).size(18).font(BOLD).color(Color::WHITE).shaping(text::Shaping::Advanced),
            text(format!("Reward: {}", q.reward)).size(14).color(TEXT).shaping(text::Shaping::Advanced),
        ]
        .spacing(4)
        .width(Length::Fill);
        if !q.task.is_empty() {
            info = info.push(text(q.task.clone()).size(13).color(MUTED));
        }
        if !q.expires.is_empty() {
            info = info.push(text(format!("Ends {}", q.expires)).size(12).color(FAINT));
        }
        if q.enrolled && q.target > 0 {
            let frac = (q.progress as f32 / q.target as f32).min(1.0);
            info = info.push(
                row![
                    container(row![
                        container(Space::new())
                            .width(Length::FillPortion((frac * 1000.0).max(1.0) as u16))
                            .height(8)
                            .style(|_| rounded(ACCENT, 4.0)),
                        Space::new().width(Length::FillPortion(((1.0 - frac) * 1000.0) as u16)),
                    ])
                    .width(Length::Fill)
                    .style(|_| rounded(BG_RAIL, 4.0)),
                    text(format!("{}%", (frac * 100.0).round())).size(12).color(MUTED),
                ]
                .spacing(8)
                .align_y(Alignment::Center),
            );
        }
        let action: Element<'a, Message> = if q.claimed {
            text("Reward claimed").size(13).color(GREEN).into()
        } else if q.completed {
            text("Done. Claim the reward in Discord's app.").size(13).color(GREEN).into()
        } else if q.enrolled {
            text("Accepted").size(13).color(MUTED).into()
        } else {
            button(text("Accept Quest").size(14).font(BOLD).color(Color::WHITE))
                .padding([8, 16])
                .on_press(Message::Ui(UiMsg::Enroll(q.id.clone())))
                .style(|_, s| primary_style(s))
                .into()
        };
        let mut r = row![].spacing(16).align_y(Alignment::Center);
        if let Some(Img::Ready(h, _)) = q.image.as_deref().and_then(|u| self.images.get(u)) {
            r = r.push(
                container(image(h.clone()).width(160).height(90).content_fit(iced::ContentFit::Contain))
                    .clip(true)
                    .style(|_| container::Style { border: Border { radius: 8.0.into(), ..Border::default() }, ..Default::default() }),
            );
        }
        container(r.push(info).push(action))
            .padding(18)
            .width(Length::Fill)
            .style(|_| container::Style {
                background: Some(Background::Gradient(iced::Gradient::Linear(
                    iced::gradient::Linear::new(iced::Radians(std::f32::consts::FRAC_PI_2))
                        .add_stop(0.0, BG_SIDE)
                        .add_stop(1.0, Color::from_rgb8(0x2a, 0x2c, 0x4a)),
                ))),
                border: Border { radius: 10.0.into(), ..Border::default() },
                ..Default::default()
            })
            .into()
    }
}

/// A dark tile colour that differs a little per person, like Discord's.
pub(super) fn face_tint(user: u64) -> Color {
    const TINTS: [Color; 6] = [
        Color::from_rgb8(0x2a, 0x2d, 0x45),
        Color::from_rgb8(0x2d, 0x33, 0x3a),
        Color::from_rgb8(0x24, 0x38, 0x2e),
        Color::from_rgb8(0x3d, 0x33, 0x24),
        Color::from_rgb8(0x3d, 0x26, 0x2a),
        Color::from_rgb8(0x3a, 0x27, 0x38),
    ];
    let _ = TILE;
    TINTS[((user >> 22) % 6) as usize]
}

/// How see-through the big surfaces are, 0.4 to 1.0.
static OPACITY: AtomicU32 = AtomicU32::new(0);

pub fn opacity() -> f32 {
    let bits = OPACITY.load(Ordering::Relaxed);
    if bits != 0 {
        return f32::from_bits(bits);
    }
    let v = setting("opacity").and_then(|v| v.parse::<f32>().ok()).filter(|v| (0.4..=1.0).contains(v)).unwrap_or(0.82);
    OPACITY.store(v.to_bits(), Ordering::Relaxed);
    v
}

fn set_opacity(v: f32) {
    OPACITY.store(v.clamp(0.4, 1.0).to_bits(), Ordering::Relaxed);
}

/// A folder's colour; folders without one use Discord's blurple.
fn folder_color(c: Option<u32>) -> Color {
    let c = c.unwrap_or(0x5865F2);
    Color::from_rgb8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn folder_tint(c: Color) -> Tint {
    let [r, g, b, _] = c.into_rgba8();
    Tint::Rgb(r, g, b)
}
