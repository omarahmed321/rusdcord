//! Linux screen capture: the desktop portal + PipeWire (Wayland, and GNOME/KDE
//! on X11), with plain X11 as the fallback when there's no portal.

use super::{Capture, Slot};
use crate::video::Frame;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

pub fn start() -> Result<Capture, String> {
    match portal() {
        Ok(c) => Ok(c),
        Err(PortalError::Cancelled) => Err("Screen share was cancelled".into()),
        Err(PortalError::Failed(e)) => {
            if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("DISPLAY").is_some() {
                x11()
            } else {
                Err(e)
            }
        }
    }
}

enum PortalError {
    Cancelled,
    Failed(String),
}

/// What the PipeWire thread reports once the picture's format is known.
type Started = Result<((usize, usize), f32), PortalError>;

fn portal() -> Result<Capture, PortalError> {
    let slot = Arc::new(Slot::default());
    let (tx, rx) = mpsc::channel::<Started>();
    let s = slot.clone();
    std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || portal_thread(s, tx))
        .map_err(|e| PortalError::Failed(e.to_string()))?;
    // The portal shows its own picker; give the user time to choose.
    match rx.recv_timeout(Duration::from_secs(300)) {
        Ok(Ok((size, fps))) => Ok(Capture { slot, fps, size }),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            slot.stop.store(true, std::sync::atomic::Ordering::Relaxed);
            Err(PortalError::Failed("The screen picker didn't answer".into()))
        }
    }
}

fn portal_thread(slot: Arc<Slot>, tx: mpsc::Sender<Started>) {
    use ashpd::desktop::PersistMode;
    use ashpd::desktop::screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType};

    let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
        let _ = tx.send(Err(PortalError::Failed("Couldn't start screen capture".into())));
        return;
    };
    let picked = rt.block_on(async {
        let proxy = Screencast::new().await.map_err(|e| PortalError::Failed(format!("No screen share portal ({e})")))?;
        let session = proxy.create_session(Default::default()).await.map_err(|e| PortalError::Failed(e.to_string()))?;
        proxy
            .select_sources(
                &session,
                SelectSourcesOptions::default()
                    .set_cursor_mode(CursorMode::EMBEDDED)
                    .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                    .set_multiple(false)
                    .set_persist_mode(PersistMode::DoNot),
            )
            .await
            .map_err(|e| PortalError::Failed(e.to_string()))?;
        let streams = match proxy.start(&session, None, Default::default()).await.and_then(|r| r.response()) {
            Ok(s) => s,
            Err(ashpd::Error::Response(_)) => return Err(PortalError::Cancelled),
            Err(e) => return Err(PortalError::Failed(e.to_string())),
        };
        let node = streams.streams().first().map(|s| s.pipe_wire_node_id()).ok_or(PortalError::Cancelled)?;
        let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await.map_err(|e| PortalError::Failed(e.to_string()))?;
        Ok((proxy, session, node, fd))
    });
    let (_proxy, session, node, fd) = match picked {
        Ok(x) => x,
        Err(e) => {
            let _ = tx.send(Err(e));
            return;
        }
    };
    if let Err(e) = pipewire_loop(&slot, fd, node, &tx) {
        let _ = tx.send(Err(PortalError::Failed(e.clone())));
        slot.end(e);
    }
    let _ = rt.block_on(session.close());
}

struct Format {
    size: (usize, usize),
    stride: usize,
    /// R and B swapped compared to BGRA.
    rgb: bool,
    started: bool,
}

fn pipewire_loop(slot: &Arc<Slot>, fd: std::os::fd::OwnedFd, node: u32, tx: &mpsc::Sender<Started>) -> Result<(), String> {
    use pipewire as pw;
    use pw::spa;
    use pw::spa::param::video::VideoFormat;

    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None).map_err(|e| e.to_string())?;
    let context = pw::context::ContextRc::new(&mainloop, None).map_err(|e| e.to_string())?;
    let core = context.connect_fd_rc(fd, None).map_err(|e| format!("Couldn't connect to PipeWire ({e})"))?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "rusdcord-screen",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )
    .map_err(|e| e.to_string())?;

    let fmt = Format { size: (0, 0), stride: 0, rgb: false, started: false };
    let started_flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let started_param = started_flag.clone();
    let tx_param = tx.clone();
    let s_proc = slot.clone();
    let _listener = stream
        .add_local_listener_with_user_data(fmt)
        .param_changed(move |_, f, id, param| {
            let Some(param) = param else { return };
            if id != pw::spa::param::ParamType::Format.as_raw() {
                return;
            }
            let mut info = spa::param::video::VideoInfoRaw::default();
            if info.parse(param).is_err() {
                return;
            }
            let size = info.size();
            f.size = (size.width as usize, size.height as usize);
            f.stride = size.width as usize * 4;
            f.rgb = matches!(info.format(), VideoFormat::RGBx | VideoFormat::RGBA);
            // Variable-rate screens report 0/1 and put the real rate in max_framerate.
            let rate = |fr: spa::utils::Fraction| {
                if fr.denom > 0 { fr.num as f32 / fr.denom as f32 } else { 0.0 }
            };
            let fps = match rate(info.framerate()) {
                r if r >= 1.0 => r,
                _ => rate(info.max_framerate()),
            };
            let fps = if fps >= 1.0 { fps.min(240.0) } else { 60.0 };
            if !f.started {
                f.started = true;
                started_param.store(true, std::sync::atomic::Ordering::Relaxed);
                let _ = tx_param.send(Ok((f.size, fps)));
            }
        })
        .process(move |stream, f| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let Some(d) = buffer.datas_mut().first_mut() else {
                return;
            };
            let chunk = d.chunk();
            let (offset, size) = (chunk.offset() as usize, chunk.size() as usize);
            let stride = if chunk.stride() > 0 { chunk.stride() as usize } else { f.stride };
            let (w, h) = f.size;
            if w == 0 || h == 0 || size == 0 {
                return;
            }
            let Some(bytes) = d.data() else { return };
            let Some(bytes) = bytes.get(offset..offset + size) else {
                return;
            };
            if bytes.len() < stride * (h - 1) + w * 4 {
                return;
            }
            let mut frame = Frame::from_rows(w, h, stride, bytes, true);
            if f.rgb {
                for px in frame.bgra.as_chunks_mut::<4>().0 {
                    px.swap(0, 2);
                }
            }
            s_proc.put(frame);
        })
        .register()
        .map_err(|e| e.to_string())?;

    let obj = pw::spa::pod::object!(
        pw::spa::utils::SpaTypes::ObjectParamFormat,
        pw::spa::param::ParamType::EnumFormat,
        pw::spa::pod::property!(pw::spa::param::format::FormatProperties::MediaType, Id, pw::spa::param::format::MediaType::Video),
        pw::spa::pod::property!(pw::spa::param::format::FormatProperties::MediaSubtype, Id, pw::spa::param::format::MediaSubtype::Raw),
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA
        ),
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            pw::spa::utils::Rectangle { width: 1920, height: 1080 },
            pw::spa::utils::Rectangle { width: 1, height: 1 },
            pw::spa::utils::Rectangle { width: 8192, height: 8192 }
        ),
        // Ask for as many frames as the screen makes: the compositor caps it at its refresh rate.
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            pw::spa::utils::Fraction { num: 240, denom: 1 },
            pw::spa::utils::Fraction { num: 0, denom: 1 },
            pw::spa::utils::Fraction { num: 1000, denom: 1 }
        ),
    );
    let values: Vec<u8> =
        pw::spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &pw::spa::pod::Value::Object(obj))
            .map_err(|e| format!("{e:?}"))?
            .0
            .into_inner();
    let mut params = [pw::spa::pod::Pod::from_bytes(&values).ok_or("bad format")?];
    stream
        .connect(
            spa::utils::Direction::Input,
            Some(node),
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
            &mut params,
        )
        .map_err(|e| format!("Couldn't open the screen stream ({e})"))?;

    // Stop when asked; give up if no format arrives.
    let ml = mainloop.clone();
    let s_timer = slot.clone();
    let opened = Instant::now();
    let tx_timer = tx.clone();
    let started = started_flag.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if s_timer.stopped() {
            ml.quit();
        } else if !started.load(std::sync::atomic::Ordering::Relaxed) && opened.elapsed() > Duration::from_secs(10) {
            let _ = tx_timer.send(Err(PortalError::Failed("The screen stream never started".into())));
            ml.quit();
        }
    });
    let _ = timer.update_timer(Some(Duration::from_millis(100)), Some(Duration::from_millis(100)));
    mainloop.run();
    Ok(())
}

/// Plain X11: grab the root window. The refresh rate comes from RandR when
/// available.
fn x11() -> Result<Capture, String> {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt, ImageFormat};

    let (conn, screen) = x11rb::connect(None).map_err(|e| format!("Couldn't open the X display ({e})"))?;
    let root = conn.setup().roots[screen].root;
    let geo = conn.get_geometry(root).map_err(|e| e.to_string())?.reply().map_err(|e| e.to_string())?;
    let (w, h) = (geo.width as usize, geo.height as usize);
    let fps = x11_refresh(&conn, root).unwrap_or(60.0);
    let slot = Arc::new(Slot::default());
    let s = slot.clone();
    std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            let start = Instant::now();
            let mut n = 0u64;
            while !s.stopped() {
                match conn
                    .get_image(ImageFormat::Z_PIXMAP, root, 0, 0, w as u16, h as u16, !0)
                    .map_err(|e| e.to_string())
                    .and_then(|c| c.reply().map_err(|e| e.to_string()))
                {
                    Ok(img) if img.depth >= 24 && img.data.len() >= w * h * 4 => s.put(Frame::from_rows(w, h, w * 4, &img.data, true)),
                    Ok(_) => {
                        s.end("This X screen's colour depth isn't supported".into());
                        return;
                    }
                    Err(e) => {
                        s.end(format!("Screen capture stopped ({e})"));
                        return;
                    }
                }
                n += 1;
                let next = start + Duration::from_secs_f64(n as f64 / fps as f64);
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
            }
        })
        .map_err(|e| e.to_string())?;
    Ok(Capture { slot, fps, size: (w & !1, h & !1) })
}

fn x11_refresh(conn: &impl x11rb::connection::Connection, root: u32) -> Option<f32> {
    use x11rb::protocol::randr::ConnectionExt;
    let res = conn.randr_get_screen_resources_current(root).ok()?.reply().ok()?;
    let mut best = 0.0f32;
    for &crtc in &res.crtcs {
        let Some(info) = conn.randr_get_crtc_info(crtc, res.config_timestamp).ok().and_then(|c| c.reply().ok()) else {
            continue;
        };
        if let Some(m) = res.modes.iter().find(|m| m.id == info.mode)
            && m.htotal > 0
            && m.vtotal > 0
        {
            best = best.max(m.dot_clock as f32 / (m.htotal as f32 * m.vtotal as f32));
        }
    }
    (best >= 1.0).then_some(best)
}
