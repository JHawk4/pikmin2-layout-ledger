//! Frame sources: a camera (DirectShow, which includes the OBS Virtual Camera) or a video file
//! played at real speed (for trying the app without a game; needs ffmpeg on PATH).

use std::io::Read;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{sync_channel, Receiver};
use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use p2live::img::Gray;
use serde::{Deserialize, Serialize};

/// One captured frame, RGB24 top-down.
pub struct Frame {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<u8>,
}

/// A rectangle of the capture, in its pixels (x1, y1 exclusive).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Crop {
    pub x0: usize,
    pub y0: usize,
    pub x1: usize,
    pub y1: usize,
}

impl Crop {
    pub fn full(w: usize, h: usize) -> Crop {
        Crop { x0: 0, y0: 0, x1: w, y1: h }
    }
    /// Clamped to a w x h frame and at least 16 x 16.
    pub fn clamp(self, w: usize, h: usize) -> Crop {
        let x0 = self.x0.min(w.saturating_sub(16));
        let y0 = self.y0.min(h.saturating_sub(16));
        Crop { x0, y0, x1: self.x1.clamp(x0 + 16, w.max(x0 + 16)).min(w), y1: self.y1.clamp(y0 + 16, h.max(y0 + 16)).min(h) }
    }
    pub fn w(&self) -> usize {
        self.x1 - self.x0
    }
    pub fn h(&self) -> usize {
        self.y1 - self.y0
    }
}

impl Frame {
    pub fn from_rgb(w: usize, h: usize, rgb: Vec<u8>) -> Frame {
        Frame { w, h, rgb }
    }

    /// The cropped part in gray, as OpenCV converts BGR (what the detector was tuned on).
    pub fn gray(&self, crop: Crop) -> Gray {
        let c = crop.clamp(self.w, self.h);
        let (fw, fh) = (c.w(), c.h());
        let mut g = vec![0u8; fw * fh];
        for y in 0..fh {
            let row = &self.rgb[((c.y0 + y) * self.w + c.x0) * 3..];
            for x in 0..fw {
                let (r, gg, b) = (row[x * 3] as u32, row[x * 3 + 1] as u32, row[x * 3 + 2] as u32);
                g[y * fw + x] = ((b * 1868 + gg * 9617 + r * 4899 + 8192) >> 14) as u8;
            }
        }
        Gray::new(fw, fh, g)
    }

    /// Gray of the whole frame shrunk to at most `max_w` wide (for finding the game picture).
    pub fn small_gray(&self, max_w: usize) -> (Gray, usize) {
        let step = self.w.div_ceil(max_w).max(1);
        let (sw, sh) = (self.w / step, self.h / step);
        let mut g = vec![0u8; sw * sh];
        for y in 0..sh {
            for x in 0..sw {
                let i = ((y * step) * self.w + x * step) * 3;
                let (r, gg, b) = (self.rgb[i] as u32, self.rgb[i + 1] as u32, self.rgb[i + 2] as u32);
                g[y * sw + x] = ((b * 1868 + gg * 9617 + r * 4899 + 8192) >> 14) as u8;
            }
        }
        (Gray::new(sw, sh, g), step)
    }
}

/// Where frames come from (saved in a profile).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum SourceSpec {
    Camera { name: String },
    Video { path: String },
}

impl SourceSpec {
    pub fn label(&self) -> String {
        match self {
            SourceSpec::Camera { name } => name.clone(),
            SourceSpec::Video { path } if is_link(path) => crate::i18n::trf!("link: {path}", "リンク: {path}"),
            SourceSpec::Video { path } => crate::i18n::trf!("video: {}", "動画: {}", std::path::Path::new(path).file_name().map(|f| f.to_string_lossy().to_string()).unwrap_or_default()),
        }
    }
}

/// The cameras to offer (the OBS Virtual Camera first when present).
pub fn cameras() -> Vec<String> {
    #[cfg(windows)]
    let mut v = crate::dshow::list();
    #[cfg(not(windows))]
    let mut v = crate::camera::list();
    v.sort_by_key(|n| !n.to_lowercase().contains("obs virtual camera"));
    v
}

/// A video source's controls and progress, shared with its reader thread.
pub struct VideoCtl {
    /// playback speed in percent of real time; 0 = as fast as the detector takes the frames
    pub speed: AtomicU32,
    /// frames delivered since `start_s`
    pub frames: AtomicU64,
    pub start_s: f64,
    pub duration_s: f64,
    pub ended: AtomicBool,
    pub paused: AtomicBool,
    /// the source is being closed
    pub closed: AtomicBool,
}

/// A running source: frames arrive on `rx`; dropping it stops the source.
pub struct Source {
    pub rx: Receiver<Frame>,
    pub fps: f64,
    pub w: usize,
    pub h: usize,
    /// for a video file or link
    pub video: Option<Arc<VideoCtl>>,
    _keep: Keep,
}

enum Keep {
    #[cfg(windows)]
    Camera(#[allow(dead_code)] crate::dshow::Camera),
    #[cfg(not(windows))]
    Camera(#[allow(dead_code)] crate::camera::Camera),
    Video(Child, Option<JoinHandle<()>>, Arc<VideoCtl>),
}

impl Drop for Keep {
    fn drop(&mut self) {
        if let Keep::Video(child, t, ctl) = self {
            // (a paused reader waits in a loop: let it out)
            ctl.closed.store(true, Ordering::SeqCst);
            let _ = child.kill();
            let _ = child.wait();
            if let Some(t) = t.take() {
                let _ = t.join();
            }
        }
    }
}

/// Queue length between the capture and the detector: about two seconds at 60 fps.
const QUEUE: usize = 120;

impl Source {
    /// Open a source; a video starts `start_s` seconds in, at `speed` percent (0 = flat out).
    pub fn open_at(spec: &SourceSpec, start_s: f64, speed: u32) -> Result<Source, String> {
        match spec {
            #[cfg(windows)]
            SourceSpec::Camera { name } => {
                let (tx, rx) = sync_channel(QUEUE);
                let cam = crate::dshow::Camera::open(name, 720, tx)?;
                Ok(Source { rx, fps: cam.fps, w: cam.w, h: cam.h, video: None, _keep: Keep::Camera(cam) })
            }
            #[cfg(not(windows))]
            SourceSpec::Camera { name } => {
                let (tx, rx) = sync_channel(QUEUE);
                let cam = crate::camera::Camera::open(name, 720, tx)?;
                Ok(Source { rx, fps: cam.fps, w: cam.w, h: cam.h, video: None, _keep: Keep::Camera(cam) })
            }
            SourceSpec::Video { path } => open_video(path, start_s, speed),
        }
    }

    pub fn open(spec: &SourceSpec) -> Result<Source, String> {
        Self::open_at(spec, 0.0, 100)
    }
}

pub fn is_link(path: &str) -> bool {
    path.starts_with("http://") || path.starts_with("https://")
}

fn no_window(c: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW: no console flashing up from the GUI
    }
    c
}

/// Where downloaded videos are kept (they are reused the next time the same link is opened).
pub fn video_cache() -> std::path::PathBuf {
    std::env::temp_dir().join("p2live-videos")
}

/// A YouTube (or other yt-dlp) link, downloaded: a video-only stream of at most 480 lines, which
/// is what the detector is tuned for. Streaming it is throttled to about twice real time; a
/// download is many times faster, and the file can be jumped around in at once.
fn resolve_link(url: &str) -> Result<String, String> {
    let dir = video_cache();
    let _ = std::fs::create_dir_all(&dir);
    let out_tpl = dir.join("%(id)s.%(ext)s");
    let mut tools: Vec<std::path::PathBuf> = Vec::new();
    if let Some(p) = std::env::var_os("P2LIVE_YTDLP") {
        tools.push(p.into());
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join(if cfg!(windows) { "yt-dlp.exe" } else { "yt-dlp" }))) {
        if d.is_file() {
            tools.push(d);
        }
    }
    tools.push("yt-dlp".into());
    let mut last = String::new();
    for t in tools {
        let out = no_window(&mut Command::new(&t))
            .args(["--no-playlist", "--no-progress", "-q", "--print", "after_move:filepath", "-f", "bv*[height<=480][vcodec^=avc1]/bv*[height<=480]/b[height<=480]/bv*/b", "-o"])
            .arg(&out_tpl)
            .arg(url)
            .stdin(Stdio::null())
            .output();
        match out {
            Ok(o) if o.status.success() => {
                let text = String::from_utf8_lossy(&o.stdout);
                if let Some(l) = text.lines().map(|l| l.trim()).find(|l| std::path::Path::new(l).is_file()) {
                    return Ok(l.to_string());
                }
                last = crate::i18n::tr!("yt-dlp did not say where it put the video", "yt-dlp が動画の保存先を返しませんでした").into();
            }
            Ok(o) => last = String::from_utf8_lossy(&o.stderr).lines().last().unwrap_or("yt-dlp failed").to_string(),
            Err(_) => {
                last = crate::i18n::tr!(
                    "links need yt-dlp: install it (winget install yt-dlp.yt-dlp) or put yt-dlp.exe next to layout-lens.exe",
                    "リンクには yt-dlp が必要です。インストールするか（winget install yt-dlp.yt-dlp）、yt-dlp.exe を layout-lens.exe と同じフォルダに置いてください"
                )
                .into()
            }
        }
    }
    Err(last)
}

fn open_video(path: &str, start_s: f64, speed: u32) -> Result<Source, String> {
    let link = is_link(path);
    let input = if link { resolve_link(path)? } else { path.to_string() };
    let info = p2live::video::probe(&input).map_err(|e| crate::i18n::trf!("reading {path} (is ffmpeg installed?): {e}", "{path} を読み込めません（ffmpeg はインストール済みですか？）: {e}"))?;
    let (w, h) = (info.w, info.h);
    if w == 0 || h == 0 {
        return Err(crate::i18n::trf!("no video found in {path} (is ffmpeg installed?)", "{path} に映像がありません（ffmpeg はインストール済みですか？）"));
    }
    let duration_s = info.frames as f64 / info.fps.max(1.0);
    let start_s = start_s.clamp(0.0, (duration_s - 1.0).max(0.0));
    let mut cmd = Command::new(std::env::var("P2LIVE_FFMPEG").unwrap_or_else(|_| "ffmpeg".into()));
    cmd.args(["-v", "error", "-nostdin"]);
    cmd.args(["-ss", &format!("{start_s:.3}"), "-i", &input, "-an", "-vf", "scale=in_color_matrix=bt601", "-f", "rawvideo", "-pix_fmt", "rgb24", "-"]);
    let mut child = no_window(&mut cmd).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| crate::i18n::trf!("starting ffmpeg: {e}", "ffmpeg を起動できません: {e}"))?;
    let mut out = child.stdout.take().unwrap();
    let ctl = Arc::new(VideoCtl { speed: AtomicU32::new(speed), frames: AtomicU64::new(0), start_s, duration_s, ended: AtomicBool::new(false), paused: AtomicBool::new(false), closed: AtomicBool::new(false) });
    let (tx, rx) = sync_channel(QUEUE);
    let (c, fps) = (ctl.clone(), info.fps.max(1.0));
    let t = std::thread::spawn(move || {
        // pacing: `since` frames were sent since `t0` at the current speed
        let (mut t0, mut since, mut cur) = (Instant::now(), 0u64, speed);
        loop {
            let mut buf = vec![0u8; w * h * 3];
            if out.read_exact(&mut buf).is_err() {
                c.ended.store(true, Ordering::SeqCst);
                break;
            }
            let mut waited = false;
            while c.paused.load(Ordering::Relaxed) && !c.closed.load(Ordering::Relaxed) {
                waited = true;
                std::thread::sleep(Duration::from_millis(30));
            }
            let sp = c.speed.load(Ordering::Relaxed);
            if sp != cur || waited {
                (t0, since, cur) = (Instant::now(), 0, sp);
            }
            if sp > 0 {
                let due = Duration::from_secs_f64(since as f64 / (fps * sp as f64 / 100.0));
                let now = t0.elapsed();
                if due > now {
                    std::thread::sleep(due - now);
                } else if now - due > Duration::from_secs(1) {
                    // the detector fell behind: do not race to catch up
                    (t0, since) = (Instant::now(), 0);
                }
            }
            since += 1;
            // blocks while the detector is busy: a video never drops frames
            if tx.send(Frame::from_rgb(w, h, buf)).is_err() {
                break;
            }
            c.frames.fetch_add(1, Ordering::Relaxed);
        }
    });
    Ok(Source { rx, fps: info.fps, w, h, video: Some(ctl.clone()), _keep: Keep::Video(child, Some(t), ctl) })
}
