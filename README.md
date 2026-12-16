# rusdcord

A small, fast, native Discord client written in Rust. No browser engine and no Electron: the window is drawn by [iced](https://iced.rs) on the CPU with tiny-skia, so it starts at once and stays light on memory.

> **Warning:** Discord does not allow third-party clients that log in with a user account. Using rusdcord can get your account banned. Use it at your own risk.

## What works

- Log in by scanning a QR code with the Discord phone app, with email and password (including 2-step codes), or with a token. The token is saved in your config folder with owner-only permissions.
- Servers, channels, categories, DMs and group DMs, with unread and mention markers.
- Reading and sending messages, mentions, links, embeds and image attachments. Sent messages appear at once and are matched with the server's copy.
- Messages longer than 2000 characters can be sent as a `message.txt` file, like the official client.
- Arabic and mixed Arabic/English text: correct shaping, right-to-left lines aligned to the right, Arabic channel and server names. Noto Sans and Noto Sans Arabic are built in, so it looks the same on every machine.
- Voice calls in server voice channels, DMs and group DMs, with Discord's end-to-end encryption (DAVE) and Opus audio. Join or ring with one click, answer or decline incoming calls, mute and deafen, and see who is in each voice channel with a green ring around whoever is talking.
- Screen share (Go Live) and watching other people's streams, end-to-end encrypted. You share at your screen's own resolution and refresh rate, picked from the system screen picker on Wayland (PipeWire), the whole desktop on X11, or the primary screen on Windows. Video is H.264 (OpenH264), and a stream you watch is scaled down to the size of its window before it is drawn, which keeps CPU and memory low.
- Profile pictures, avatar decorations, nameplates and server tags. Paste a copied picture straight into a message.
- Animated profile pictures and avatar decorations. Like Discord, they play while the pointer is over that person's message or DM; Settings can make them always play (paused when the window isn't focused) or never. They play at 30 fps at most and cost nothing while still. Nameplates stay still.
- Discord's own layout: server pictures on the left that turn from circles into rounded squares with the name on hover, a user panel at the bottom with your picture, status, mute, deafen and settings, and a full-window User Settings screen (My Account, Appearance, Voice & Audio, Log Out). Esc closes it.
- Your status: Online, Idle, Do Not Disturb or Invisible, picked from the user panel. It is saved and sent to Discord, so other apps show it too.
- Microphone and speakers: pick any input and output device on the computer, and input and output volume, in Voice & Audio. A change applies to a running call at once.
- A call screen like Discord's: a tile for each person, a green outline on whoever talks, mute icons, a LIVE badge and Watch button for screen shares, and round mute, deafen, screen share and red disconnect buttons. In a DM it sits above the messages.
- The + button in the message box: upload files from the computer (up to 10 files of 10 MB each), or record a voice message, which shows in the chat as a waveform you can play. Files can also be dropped onto the window.
- Quests: see your Quests with their reward, task, progress and end date, and accept them. Progress itself counts through Discord's own app, which sees the game running.
- See-through window, on by default on Linux, with an opacity slider. With Hyprland or KDE blur on, the desktop shows behind the app like frosted glass.
- Automatic reconnect: resumes the session after a dropped connection and replays missed events.
- Messages the way Discord writes them: Markdown (bold, italic, underline, strike, code, spoilers, headings, quotes, lists, small text), masked links, `<t:…>` timestamps, rich embeds with their colour stripe, fields and footer, polls you can vote in, forwards, stickers, video attachments with their first frame, spoiler pictures, and custom emoji drawn inside the text.
- Reply (with the @ ping switch), edit (Up arrow edits your last message), delete, pin, forward, react, and see who reacted by hovering a reaction. Right-click a message, a person, a channel or a server for Discord's menus: Mark Unread, Copy Link, Copy ID, Mention, Mute and notification levels.
- Friends (online, all, pending, blocked, add), profile cards with roles, member lists, threads, forum channels, pins, search, the inbox of mentions, Ctrl+K Quick Switcher and Discord's keyboard shortcuts (Ctrl+/ lists them).
- Typing indicators both ways, desktop notifications, mute and notification settings that stay in step with your other devices, read-only channels, slowmode with its countdown, an upload bar with cancel, and per-channel drafts.
- Noise suppression (RNNoise) on the microphone and voice messages, push to talk while the window is focused, an incoming call screen with ringtone (also while you're already in a call), a tray icon, and start at login minimised.
- Linux (Wayland and X11) and Windows.

Not yet: camera video, push to talk while another app is focused on Wayland, animated stickers (shown by name), echo cancellation, animated custom emoji (shown still).

## Measured numbers

Measured on Linux x86_64 against a local test server, release build.

| | |
|---|---|
| Memory when idle (RSS) | about 30 MB |
| Memory once logged in with servers, friends and a channel open | about 34 MB |
| Memory after scrolling a channel of 40 full-HD pictures | about 72 MB at the peak, back to about 36 MB after leaving it |
| CPU when idle | under 1% |
| Time from launch to window on screen | about 20 ms |
| Linux binary | about 24 MB, no extra files needed |
| Watching a 1080p 60 fps stream | about 60 fps, about 57% of one core, about 75 MB |
| Sharing a 1080p 60 fps screen | about 56–60 fps reach the viewer |
| Windows .exe | about 9–10 MB |
| Network when idle | one heartbeat about every 41 seconds on a compressed connection |

Pictures are asked from Discord's media proxy already shrunk to the size they are drawn at (WebP, at most 400×300), and only the visible ones are loaded. Avatars are fetched at 64 px.

## Install

### Arch Linux and CachyOS

From the AUR (once published):

```sh
paru -S rusdcord-bin   # prebuilt binary
paru -S rusdcord       # build from source
```

Or by hand from a release: download `rusdcord-<version>-linux-x86_64.tar.gz`, unpack it and run `./rusdcord`.

### Windows

Download `rusdcord-<version>-windows-x86_64.exe` from the [Releases](https://github.com/omarahmed321/rusdcord/releases) page and run it. It needs no installer and no runtime.

With Scoop (once the repository is public):

```powershell
scoop bucket add rusdcord https://github.com/omarahmed321/rusdcord
scoop install rusdcord/rusdcord
```

With winget (once accepted into winget-pkgs):

```powershell
winget install OmarAhmed.rusdcord
```

## Build from source

You need Rust 1.88 or newer.

```sh
cargo build --release
./target/release/rusdcord
```

On Linux the build needs the usual window-system libraries. On Arch: `libxkbcommon wayland alsa-lib libpipewire`, plus `cmake clang nasm` to build (and `libx11 libxcursor libxrandr libxi` for X11). On Debian/Ubuntu: `libxkbcommon-dev libwayland-dev libasound2-dev libpipewire-0.3-dev cmake clang nasm`. `nasm` is optional but makes screen-share encoding several times faster. On Windows, install `nasm` for the same reason.

## Testing without a real account

`tools/fake_discord.py` is a small fake Discord server (gateway v9 with zlib-stream compression plus the REST calls rusdcord makes). It needs Python 3 and `aiohttp`.

```sh
python3 tools/fake_discord.py 8765 fake.log
RUSDCORD_API=http://127.0.0.1:8765/api/v9 \
RUSDCORD_GATEWAY=ws://127.0.0.1:8765 \
RUSDCORD_REMOTE_AUTH=ws://127.0.0.1:8765/ra \
RUSDCORD_TOKEN=fake-token-123 \
cargo run --release
```

The server also has control endpoints (`/control/post`, `/control/close`, `/control/op7`, `/control/op9`, `/control/log`) to push messages and test reconnects, and a QR login gateway driven by `/control/ra_scan`, `/control/ra_approve` and `/control/ra_cancel`. Leave out `RUSDCORD_TOKEN` to see the login screen. See the top of the file.

Voice calls can be tested the same way with `tools/fake_voice`, a stand-in voice server (voice gateway, UDP relay and the DAVE end-to-end encryption steps). Build it with `cargo build --release` in that folder, run `fake_voice 8766 8767 dave=1 113`, and the fake Discord sends clients there when they join the "Voice" channel. `RUSDCORD_VOICE_TONE=1` replaces the microphone with a test tone and `RUSDCORD_VOICE_DUMP=out.raw` writes what you'd hear to a file, so it works on machines without sound. `rusdcord --voice-test ENDPOINT SERVER CHANNEL USER SECONDS` joins a call from the command line, without a window.

Screen share uses the same `fake_voice` as a stream server: run a second one with `fake_voice 8768 8769 dave=1 113`, and the fake Discord points Go Live there (`FAKE_STREAM` changes the address). `RUSDCORD_SCREEN_TEST=WxH@FPS` replaces the screen with a moving test picture. `rusdcord --stream-test ENDPOINT SERVER CHANNEL USER SECONDS share|watch [last.ppm]` shares or watches a stream from the command line and prints the frame rate.

The fake server also has a server picture, two Quests (`GET /quests/@me`, accepting one logs `rest_enroll`), logs status changes (`op 3` and `PATCH /users/@me/settings`) and keeps uploaded files, so a voice message you send can be played back. To record without a microphone, point ALSA's default capture at a raw file with the `file` plugin in `~/.asoundrc`.

User 3 in the fake server has an animated profile picture and decoration (`tools/anim_avatar.webp`, `tools/deco_anim.png`); `RUSDCORD_ANIMATE=hover|always|off` overrides the setting.

`cargo test` runs the unit tests (zlib stream, message parsing, text direction).

## Releasing

Push a tag such as `v0.1.0`. The **Release** workflow then:

1. builds the Linux binary on Ubuntu 24.04 (it runs on glibc 2.39 or newer; PipeWire 1.0 headers are needed for screen share) and the Windows `.exe` with MSVC (static C runtime),
2. uploads both, a `.zip` for Windows, `SHA256SUMS` and a bundle of package files to a GitHub release,
3. fills in the version and checksums in the AUR `PKGBUILD`s, the Scoop manifest (`bucket/rusdcord.json`) and the winget manifests, and commits them to `main`.

Package templates live in `packaging/`. The filled-in files are what you upload to the AUR or submit to winget-pkgs.

## License

GPL-3.0-or-later. The bundled Noto fonts are under the SIL Open Font License (`assets/fonts/OFL.txt`).

---

## ملخص بالعربي

rusdcord برنامج ديسكورد خفيف وسريع مكتوب بلغة Rust، من غير متصفح ولا Electron. بيشتغل على لينكس (Wayland و X11) وويندوز، وبياخد حوالي 30 ميجا رام وهو فاضي و34 ميجا وهو فاتح سيرفرات وقناة، والملف نفسه حوالي 24 ميجا.

بيدعم العربي كويس: الحروف متوصلة صح، والسطور العربي بتتظبط على اليمين، والرسايل اللي فيها عربي وإنجليزي مع بعض بتظهر مظبوط. الخطوط مدمجة جوه البرنامج.

فيه مكالمات صوت في رومات السيرفرات والخاص والجروبات، متشفرة من الطرف للطرف زي ديسكورد بالظبط، ومعاها ميوت وديفن وبتشوف مين بيتكلم بدايرة خضرا حوالين صورته.

وفيه مشاركة شاشة (Go Live) ومشاهدة شاشات الناس، متشفرة برضو، بنفس دقة شاشتك وعدد الهرتز بتاعها.

شكله زي ديسكورد: صور السيرفرات على الشمال، وتحت فيه صورتك وحالتك (أونلاين، Idle، عدم الإزعاج، مخفي) وزراير الميوت والديفن والإعدادات. الإعدادات شاشة كاملة زي ديسكورد، ومنها تختار المايك والسماعة لو عندك أكتر من واحد، وتقدر تبدل بينهم وإنت في الكول. شاشة الكول نفسها زي ديسكورد، وزرار الـ + في خانة الكتابة بيبعت ملفات من الكمبيوتر أو رسالة صوتية. وفيه صفحة للـ Quests.

وفيه كل حاجات الرسايل اللي في ديسكورد: الرد والتعديل والمسح والتثبيت والتحويل والرياكشنز (وتشوف مين عمل رياكشن)، والماركداون والإمبدز والاستطلاعات والاستيكرز والإيموجي الخاصة جوه الكلام، والقوايم اللي بتطلع بالكليك اليمين، وصفحة الأصحاب وكارت البروفايل، والثريدز والفورم، والبحث، وكتم الضوضاء في المايك، والأيقونة جنب الساعة.

تقدر تسجل دخول بالـ QR code من موبايل ديسكورد، أو بالإيميل والباسورد (ومعاه كود الحماية)، أو بالتوكن. الرسايل الطويلة أكتر من 2000 حرف تقدر تبعتها كملف `message.txt`.

تنبيه: ديسكورد مش بيسمح بالبرامج الخارجية اللي بتدخل بحساب عادي، فاستخدامه ممكن يعرض الحساب للحظر.
