//! Windows screen capture with Windows.Graphics.Capture. The system picker
//! lets the user choose a screen or a window, like Discord's own dialog.

use super::{Capture, Slot};
use crate::video::Frame;
use std::sync::Arc;
use std::sync::mpsc;
use std::time::Duration;
use windows_capture::capture::{Context, GraphicsCaptureApiHandler};
use windows_capture::frame::Frame as WinFrame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::graphics_capture_picker::GraphicsCapturePicker;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings, SecondaryWindowSettings,
    Settings,
};

struct Handler {
    slot: Arc<Slot>,
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Arc<Slot>;
    type Error = String;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self { slot: ctx.flags })
    }

    fn on_frame_arrived(&mut self, frame: &mut WinFrame, control: InternalCaptureControl) -> Result<(), Self::Error> {
        if self.slot.stopped() {
            control.stop();
            return Ok(());
        }
        let mut buf = frame.buffer().map_err(|e| e.to_string())?;
        let (w, h, pitch) = (buf.width() as usize, buf.height() as usize, buf.row_pitch() as usize);
        let raw = buf.as_raw_buffer();
        if raw.len() >= pitch * (h.max(1) - 1) + w * 4 {
            self.slot.put(Frame::from_rows(w, h, pitch, raw, true));
        }
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.slot.end("The shared window was closed".into());
        Ok(())
    }
}

pub fn start() -> Result<Capture, String> {
    let slot = Arc::new(Slot::default());
    let (tx, rx) = mpsc::channel::<Result<(usize, usize), String>>();
    let s = slot.clone();
    std::thread::Builder::new()
        .name("capture".into())
        .spawn(move || {
            let picked = match GraphicsCapturePicker::pick_item() {
                Ok(Some(p)) => p,
                Ok(None) | Err(windows_capture::graphics_capture_picker::Error::Canceled) => {
                    let _ = tx.send(Err("Screen share was cancelled".into()));
                    return;
                }
                Err(e) => {
                    let _ = tx.send(Err(format!("Couldn't open the screen picker ({e})")));
                    return;
                }
            };
            let (w, h) = picked.size().map(|(w, h)| (w.max(2) as usize, h.max(2) as usize)).unwrap_or((1920, 1080));
            let _ = tx.send(Ok((w & !1, h & !1)));
            let settings = Settings::new(
                picked,
                CursorCaptureSettings::WithCursor,
                DrawBorderSettings::WithoutBorder,
                SecondaryWindowSettings::Default,
                MinimumUpdateIntervalSettings::Default,
                DirtyRegionSettings::Default,
                ColorFormat::Bgra8,
                s.clone(),
            );
            if let Err(e) = Handler::start(settings) {
                s.end(format!("Screen capture stopped ({e})"));
            }
        })
        .map_err(|e| e.to_string())?;
    let size = match rx.recv_timeout(Duration::from_secs(300)) {
        Ok(Ok(size)) => size,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err("The screen picker didn't answer".into()),
    };
    let fps = Monitor::primary().and_then(|m| m.refresh_rate()).map(|r| r as f32).unwrap_or(60.0).clamp(1.0, 240.0);
    Ok(Capture { slot, fps, size })
}
