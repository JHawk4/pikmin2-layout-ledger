//! Cameras on macOS and Linux, through `nokhwa` (AVFoundation and V4L2). OBS's Virtual Camera is
//! an ordinary camera on both: a camera extension on macOS, a v4l2loopback device on Linux.
//!
//! Windows uses DirectShow instead (`dshow.rs`). This file has been built by CI but not yet run
//! against a camera by anyone.

use std::sync::mpsc::SyncSender;

use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{ApiBackend, CameraFormat, FrameFormat, RequestedFormat, RequestedFormatType, Resolution};
use nokhwa::{Buffer, CallbackCamera};

use crate::capture::Frame;

/// macOS asks the user for camera access the first time; wait for the answer.
fn permission() -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        if nokhwa::nokhwa_check() {
            return Ok(());
        }
        let (tx, rx) = std::sync::mpsc::channel();
        nokhwa::nokhwa_initialize(move |granted| {
            let _ = tx.send(granted);
        });
        match rx.recv_timeout(std::time::Duration::from_secs(120)) {
            Ok(true) => {}
            _ => return Err("no access to cameras: allow Layout Lens under System Settings > Privacy & Security > Camera".into()),
        }
    }
    Ok(())
}

/// The names of the cameras the system lists.
pub fn list() -> Vec<String> {
    if permission().is_err() {
        return Vec::new();
    }
    nokhwa::query(ApiBackend::Auto).map(|v| v.iter().map(|c| c.human_name()).collect()).unwrap_or_default()
}

/// A running camera; frames go to the channel until it is dropped.
pub struct Camera {
    _cam: CallbackCamera,
    pub w: usize,
    pub h: usize,
    pub fps: f64,
}

// the camera sits behind nokhwa's own mutex and is only dropped from another thread
unsafe impl Send for Camera {}

impl Camera {
    /// Open the camera named `name` (the first with that name), aiming for about `want_lines`
    /// at 30 frames a second.
    pub fn open(name: &str, want_lines: i32, tx: SyncSender<Frame>) -> Result<Camera, String> {
        permission()?;
        let cams = nokhwa::query(ApiBackend::Auto).map_err(|e| format!("listing cameras: {e}"))?;
        let info = cams.iter().find(|c| c.human_name() == name).ok_or_else(|| format!("no camera named {name:?}"))?;
        let lines = want_lines.max(1) as u32;
        let wanted = [
            RequestedFormatType::Closest(CameraFormat::new(Resolution::new(lines * 16 / 9, lines), FrameFormat::NV12, 30)),
            RequestedFormatType::Closest(CameraFormat::new(Resolution::new(lines * 16 / 9, lines), FrameFormat::YUYV, 30)),
            RequestedFormatType::Closest(CameraFormat::new(Resolution::new(lines * 16 / 9, lines), FrameFormat::MJPEG, 30)),
            RequestedFormatType::None,
        ];
        let mut last = String::from("no format");
        for want in wanted {
            let tx = tx.clone();
            let callback = move |buf: Buffer| {
                if let Ok(img) = buf.decode_image::<RgbFormat>() {
                    let (w, h) = (img.width() as usize, img.height() as usize);
                    // a full queue means the reader is behind: drop this frame
                    let _ = tx.try_send(Frame::from_rgb(w, h, img.into_raw()));
                }
            };
            let mut cam = match CallbackCamera::new(info.index().clone(), RequestedFormat::new::<RgbFormat>(want), callback) {
                Ok(c) => c,
                Err(e) => {
                    last = e.to_string();
                    continue;
                }
            };
            if let Err(e) = cam.open_stream() {
                last = e.to_string();
                continue;
            }
            let f = cam.camera_format().map_err(|e| format!("reading the camera's format: {e}"))?;
            return Ok(Camera { w: f.width() as usize, h: f.height() as usize, fps: f.frame_rate().max(1) as f64, _cam: cam });
        }
        Err(format!("opening the camera (is another program using it?): {last}"))
    }
}
