//! The engine thread: reads the source, keeps a preview frame, feeds the live detector, and has
//! CaveGen3 draw each seed's layout (on a thread of its own). The GUI and the Browser Source
//! server only read `Shared` and send `Cmd`s.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use p2live::calibrate::ScaleHint;
use p2live::live::{Live, LiveConfig, LiveResult};
use p2live::templates::{caves, Cave, POD_CAVES};

use crate::capture::{Crop, Frame, Source, SourceSpec};
use crate::feed::FeedFinder;
use crate::chengine::{level_name, ChPipe, ChState};
use crate::rng::Gen;
use crate::manip::{ChMode, ManipSettings};
use crate::settings::{Category, Language, LayoutView};

/// What the detector needs from a profile.
#[derive(Clone, Debug)]
pub struct DetectCfg {
    pub category: Category,
    pub language: Language,
    pub hint: Option<(f64, f64)>,
    pub view: LayoutView,
    pub manip: ManipSettings,
    /// GameCube/Wii/Wii U or Switch: the game's rand()
    pub console: Gen,
}

pub enum Cmd {
    /// Open this source (closing the current one), or none.
    Source(Option<SourceSpec>),
    Crop(Option<Crop>),
    /// Start or stop detecting (a new config also starts a new run).
    Detect(Option<DetectCfg>),
    /// Forget this run's sublevels (the next seed is not chained to the last one).
    NewRun,
    /// Start (true) or stop collecting frames to find the game picture.
    FindFeed(bool),
    /// Draw the current run's layouts again (the layout options changed).
    View(LayoutView),
    /// Challenge Mode: draw these levels' floor 1 with these seeds (the picked option first).
    ChShow(Vec<(usize, u64)>),
    /// A video source: pause or go on.
    VideoPause(bool),
    /// Story: a layout seed the user marked as right (the next seeds are searched near it), or
    /// none to forget it.
    Anchor(Option<u64>),
    /// A video source: start again from this many seconds in.
    VideoSeek(f64),
    /// A video source: speed in percent of real time; 0 = as fast as the seeds can be read.
    VideoSpeed(u32),
    /// Step an entry's layout seed by this many RNG draws (an extra frame advance).
    Nudge(usize, i64),
}

#[derive(Clone, Debug, Default)]
pub struct Status {
    pub source: Option<String>,
    pub error: Option<String>,
    pub w: usize,
    pub h: usize,
    pub fps: f64,
    /// frames per second actually received over the last second or so
    pub received_fps: f64,
    pub detecting: bool,
    /// the source is being opened (a camera can take seconds)
    pub opening: bool,
    /// a video source: seconds played to, its length, speed (percent; 0 = flat out), at its end
    pub video_pos: Option<f64>,
    pub video_len: f64,
    pub video_speed: u32,
    pub video_ended: bool,
    pub video_paused: bool,
    pub on_entry_screen: bool,
    /// entry screens seen (whether or not they gave a seed)
    pub screens: usize,
    /// capture index of the last frame
    pub idx: usize,
}

/// One sublevel of the run.
#[derive(Clone, Debug)]
pub struct Entry {
    /// the entry screen's first frame (identifies the entry across updates)
    pub key: usize,
    pub cave: String,
    pub cave_name: String,
    pub sublevel: Option<u32>,
    /// the sublevel is the order of play's guess, not read on screen yet
    pub sublevel_guess: bool,
    pub layout_seed: Option<u64>,
    /// the detector's seed, and how many draws the user stepped away from it
    pub base_seed: Option<u64>,
    pub nudge: i64,
    pub confidence: String,
    pub chained: bool,
    /// found near the user's anchor
    pub anchored: bool,
    pub rng: Gen,
    pub ready_s: f64,
    pub png: Option<Arc<Vec<u8>>>,
    pub score: Option<f64>,
    pub render_error: Option<String>,
    /// bumped whenever this entry's picture changes
    pub version: u64,
}

impl Entry {
    pub fn sublevel_id(&self) -> Option<String> {
        self.sublevel.map(|s| format!("{}-{s}", self.cave))
    }
    pub fn title(&self) -> String {
        match self.sublevel {
            Some(s) => format!("{} {}{}", self.cave_name, s, if self.sublevel_guess { "?" } else { "" }),
            None => self.cave_name.clone(),
        }
    }
    pub fn seed_text(&self) -> String {
        self.layout_seed.map(|s| self.rng.hex(s)).unwrap_or_else(|| "no seed".into())
    }
}

pub struct Shared {
    pub status: Mutex<Status>,
    pub preview: Mutex<Option<Arc<Frame>>>,
    pub preview_n: AtomicU64,
    pub entries: Mutex<Vec<Entry>>,
    /// bumped on any change to `entries`
    pub version: AtomicU64,
    pub feed: Mutex<(usize, Option<Crop>)>,
    pub hint: Mutex<Option<(f64, f64)>>,
    pub log: Mutex<VecDeque<String>>,
    pub cavegen: Mutex<Result<(), String>>,
    /// Challenge Mode state (the plan, the run's levels)
    pub ch: Arc<Mutex<ChState>>,
    /// Story: the anchor the detector searches near (the user's, moved along by trusted seeds)
    pub anchor: Mutex<Option<u64>>,
}

impl Shared {
    pub fn log(&self, s: impl Into<String>) {
        let mut l = self.log.lock().unwrap();
        l.push_back(s.into());
        while l.len() > 300 {
            l.pop_front();
        }
    }
    /// The newest entry with a seed.
    pub fn current(&self) -> Option<Entry> {
        self.entries.lock().unwrap().iter().rev().find(|e| e.layout_seed.is_some()).cloned()
    }
}

pub struct Engine {
    pub shared: Arc<Shared>,
    tx: Sender<Cmd>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Engine {
    pub fn start(repaint: Box<dyn Fn() + Send + Sync>) -> Engine {
        let shared = Arc::new(Shared {
            status: Mutex::new(Status::default()),
            preview: Mutex::new(None),
            preview_n: AtomicU64::new(0),
            entries: Mutex::new(Vec::new()),
            version: AtomicU64::new(0),
            feed: Mutex::new((0, None)),
            hint: Mutex::new(None),
            log: Mutex::new(VecDeque::new()),
            cavegen: Mutex::new(Ok(())),
            ch: Arc::new(Mutex::new(ChState::new(ChMode::Attk, Gen::Gc, ManipSettings::default()))),
            anchor: Mutex::new(None),
        });
        let (tx, rx) = channel();
        let stop = Arc::new(AtomicBool::new(false));
        let thread = {
            let (shared, stop) = (shared.clone(), stop.clone());
            std::thread::Builder::new().name("engine".into()).spawn(move || run(shared, rx, stop, Arc::from(repaint))).unwrap()
        };
        Engine { shared, tx, stop, thread: Some(thread) }
    }

    pub fn send(&self, c: Cmd) {
        let _ = self.tx.send(c);
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn cave_list(cat: Category, lang: Language) -> Vec<Cave> {
    caves()
        .into_iter()
        .filter(|c| match lang {
            Language::Auto => true,
            Language::En => c.lang == "en",
            Language::Ja => c.lang == "ja",
        })
        .filter(|c| cat != Category::Pod || POD_CAVES.contains(&c.cavegen))
        .collect()
}

struct RenderJob {
    key: usize,
    sublevel: String,
    seed: u64,
    judge: &'static str,
    view: LayoutView,
    rng: Gen,
}

pub fn cavegen_data() -> std::path::PathBuf {
    if let Some(d) = std::env::var_os("CAVEGEN3_DATA") {
        return d.into();
    }
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("cavegen3-data"))) {
        if d.is_dir() {
            return d;
        }
    }
    match unpack_data() {
        Ok(d) => d,
        Err(_) => cavegen3_cli::default_data_dir(),
    }
}

/// CaveGen3's data for the vanilla game, built into the exe (build.rs) and unpacked once into
/// the temp folder.
fn unpack_data() -> Result<std::path::PathBuf, String> {
    static ZIP: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/cavegen3-data.zip"));
    let dir = std::env::temp_dir().join("layout-lens").join(format!("cavegen3-data-{}", ZIP.len()));
    let done = dir.join(".unpacked");
    if done.is_file() {
        return Ok(dir);
    }
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(ZIP)).map_err(|e| e.to_string())?;
    for i in 0..zip.len() {
        let mut f = zip.by_index(i).map_err(|e| e.to_string())?;
        let Some(rel) = f.enclosed_name() else { continue };
        let out = dir.join(rel);
        if let Some(p) = out.parent() {
            std::fs::create_dir_all(p).map_err(|e| e.to_string())?;
        }
        let mut w = std::fs::File::create(&out).map_err(|e| e.to_string())?;
        std::io::copy(&mut f, &mut w).map_err(|e| e.to_string())?;
    }
    std::fs::write(&done, b"ok").map_err(|e| e.to_string())?;
    Ok(dir)
}

/// CaveGen3 on its own thread: draws the layouts and judges them.
fn render_thread(shared: Arc<Shared>, rx: Receiver<RenderJob>, repaint: Arc<dyn Fn() + Send + Sync>) {
    let mut painter = match cavegen3_cli::Painter::new(&cavegen_data()) {
        Ok(p) => p,
        Err(e) => {
            *shared.cavegen.lock().unwrap() = Err(crate::i18n::trf!("CaveGen3 data not found ({e}); layouts will not be drawn", "CaveGen3 のデータが見つかりません（{e}）。地形は表示されません"));
            return;
        }
    };
    // warm up: the first layout loads the map pictures
    let _ = painter.png("EC-1", 0, &cavegen3_cli::render::Options::default());
    let mut pending: VecDeque<RenderJob> = VecDeque::new();
    loop {
        // only the newest job of each entry matters
        if pending.is_empty() {
            match rx.recv() {
                Ok(j) => pending.push_back(j),
                Err(_) => return,
            }
        }
        while let Ok(j) = rx.try_recv() {
            pending.retain(|p| p.key != j.key);
            pending.push_back(j);
        }
        let Some(job) = pending.pop_front() else { continue };
        let t0 = Instant::now();
        painter.generator = job.rng.cavegen();
        let res = draw_layout(&painter, &job.sublevel, job.seed, &job.view);
        let score = painter
            .query(&["judge", &job.sublevel, job.judge, &job.seed.to_string(), job.rng.name()])
            .ok()
            .and_then(|v| v["score"].as_f64());
        let took = t0.elapsed().as_secs_f64();
        let mut entries = shared.entries.lock().unwrap();
        if let Some(e) = entries.iter_mut().find(|e| e.key == job.key && e.layout_seed == Some(job.seed) && e.sublevel_id().as_deref() == Some(&job.sublevel)) {
            match res {
                Ok(png) => {
                    e.png = Some(Arc::new(png));
                    e.render_error = None;
                }
                Err(err) => e.render_error = Some(err),
            }
            e.score = score;
            e.version += 1;
            drop(entries);
            shared.version.fetch_add(1, Ordering::SeqCst);
            shared.log(format!("drew {} {} in {:.2} s", job.sublevel, job.rng.hex(job.seed), took));
            repaint();
        }
    }
}

fn run(shared: Arc<Shared>, rx: Receiver<Cmd>, stop: Arc<AtomicBool>, repaint: Arc<dyn Fn() + Send + Sync>) {
    let (rtx, rrx) = channel::<RenderJob>();
    {
        let (shared, repaint) = (shared.clone(), repaint.clone());
        std::thread::Builder::new().name("cavegen".into()).spawn(move || render_thread(shared, rrx, repaint)).unwrap();
    }
    // keep COM's multithreaded apartment alive on this thread: cameras are opened on short-lived
    // threads and used from here
    #[cfg(windows)]
    crate::dshow::init();
    let mut source: Option<Source> = None;
    let mut cur_spec: Option<SourceSpec> = None;
    // a video's speed (percent; 0 = flat out). Off real time, the detectors work on this thread
    // (nothing is skipped; the video waits for them)
    let mut speed = 100u32;
    let mut paused = false;
    // keys of the Challenge Mode layouts drawn (counting down, clear of the story entries')
    let mut ch_key = usize::MAX;
    // sources are opened (and closed) on threads of their own: a camera can take seconds, or
    // never answer, and nothing here may wait for it
    let (otx, orx) = channel::<(u64, SourceSpec, Result<Source, String>)>();
    let mut open_gen = 0u64;
    let mut crop: Option<Crop> = None;
    let mut detect: Option<DetectCfg> = None;
    let mut live: Option<(Live, Receiver<LiveResult>)> = None;
    let mut finder: Option<FeedFinder> = None;
    let mut chpipe: Option<ChPipe> = None;
    let mut idx = 0usize;
    let mut fps_window: VecDeque<Instant> = VecDeque::new();
    let mut last_preview = Instant::now() - Duration::from_secs(1);
    let mut was_on_screen = false;

    let new_live = |shared: &Arc<Shared>, d: &DetectCfg, fps: f64, sync: bool| -> (Live, Receiver<LiveResult>) {
        let mut cfg = LiveConfig::new(fps, cave_list(d.category, d.language));
        if sync {
            cfg.workers = 0;
        }
        cfg.hint = shared.hint.lock().unwrap().or(d.hint).map(|(sy, ratio)| ScaleHint { sy, ratio });
        set_rng(&mut cfg, d.console);
        let sh = shared.clone();
        let (lv, rx) = Live::new(cfg, Box::new(move |s| sh.log(s.trim().to_string())));
        live_set_anchor(&lv, *shared.anchor.lock().unwrap());
        (lv, rx)
    };

    while !stop.load(Ordering::SeqCst) {
        // commands
        loop {
            match rx.try_recv() {
                Ok(Cmd::Source(spec)) => {
                    if let Some(old) = source.take() {
                        std::thread::spawn(move || drop(old));
                    }
                    live = None;
                    open_gen += 1;
                    {
                        let mut st = shared.status.lock().unwrap();
                        *st = Status { detecting: st.detecting, video_speed: speed, video_paused: paused, ..Default::default() };
                        st.source = spec.as_ref().map(|s| s.label());
                        st.opening = spec.is_some();
                    }
                    *shared.preview.lock().unwrap() = None;
                    cur_spec = spec.clone();
                    if let Some(spec) = spec {
                        spawn_open(&otx, open_gen, spec, 0.0, speed, &repaint);
                    }
                    repaint();
                }
                Ok(Cmd::VideoSeek(pos)) => {
                    if let Some(spec @ SourceSpec::Video { .. }) = cur_spec.clone() {
                        if let Some(old) = source.take() {
                            std::thread::spawn(move || drop(old));
                        }
                        // the frames jump: the detectors start afresh (the run's entries stay)
                        live = None;
                        if chpipe.is_some() {
                            chpipe = Some(ChPipe::new(speed != 100));
                        }
                        open_gen += 1;
                        {
                            let mut st = shared.status.lock().unwrap();
                            st.opening = true;
                            st.error = None;
                            st.video_ended = false;
                            st.video_pos = Some(pos.max(0.0));
                        }
                        spawn_open(&otx, open_gen, spec, pos.max(0.0), speed, &repaint);
                        repaint();
                    }
                }
                Ok(Cmd::VideoPause(p)) => {
                    paused = p;
                    shared.status.lock().unwrap().video_paused = p;
                    if let Some(v) = source.as_ref().and_then(|s| s.video.as_ref()) {
                        v.paused.store(p, Ordering::Relaxed);
                    }
                    repaint();
                }
                Ok(Cmd::VideoSpeed(s)) => {
                    let was_sync = speed != 100;
                    speed = s;
                    shared.status.lock().unwrap().video_speed = s;
                    if let Some(v) = source.as_ref().and_then(|s| s.video.as_ref()) {
                        v.speed.store(s, Ordering::Relaxed);
                    }
                    if was_sync != (s != 100) {
                        live = None;
                        if let Some(p) = chpipe.as_mut() {
                            p.sync = s != 100;
                        }
                    }
                    repaint();
                }
                Ok(Cmd::Nudge(key, delta)) => {
                    let mut entries = shared.entries.lock().unwrap();
                    if let (Some(e), Some(d)) = (entries.iter_mut().find(|e| e.key == key), detect.as_ref()) {
                        if let Some(s) = e.layout_seed {
                            let ns = d.console.core().next(s, delta);
                            e.layout_seed = Some(ns);
                            e.nudge += delta;
                            e.png = None;
                            e.score = None;
                            e.version += 1;
                            if let Some(sub) = e.sublevel_id() {
                                let _ = rtx.send(RenderJob { key: e.key, sublevel: sub, seed: ns, judge: d.category.judge(), view: d.view.clone(), rng: d.console });
                            }
                        }
                    }
                    drop(entries);
                    shared.version.fetch_add(1, Ordering::SeqCst);
                    repaint();
                }
                Ok(Cmd::Crop(c)) => crop = c,
                Ok(Cmd::Detect(d)) => {
                    live = None;
                    chpipe = None;
                    if let Some(d) = &d {
                        *shared.hint.lock().unwrap() = d.hint;
                        if let Some(m) = d.category.challenge() {
                            let mut ch = shared.ch.lock().unwrap();
                            if ch.mode != m || ch.rng != d.console {
                                *ch = ChState::new(m, d.console, d.manip.clone());
                            }
                            ch.settings = d.manip.clone();
                            chpipe = Some(ChPipe::new(speed != 100));
                        }
                    }
                    detect = d;
                    shared.status.lock().unwrap().detecting = detect.is_some();
                }
                Ok(Cmd::NewRun) => {
                    live = None; // a fresh detector: no previous seed to chain from
                    {
                        let mut ch = shared.ch.lock().unwrap();
                        let (m, g, s) = (ch.mode, ch.rng, ch.settings.clone());
                        *ch = ChState::new(m, g, s);
                    }
                    *shared.anchor.lock().unwrap() = None;
                    if chpipe.is_some() {
                        chpipe = Some(ChPipe::new(speed != 100));
                    }
                    shared.entries.lock().unwrap().clear();
                    shared.version.fetch_add(1, Ordering::SeqCst);
                    shared.status.lock().unwrap().screens = 0;
                    repaint();
                }
                Ok(Cmd::FindFeed(on)) => {
                    finder = on.then(FeedFinder::new);
                    *shared.feed.lock().unwrap() = (0, None);
                }
                Ok(Cmd::View(v)) => {
                    if let Some(d) = detect.as_mut() {
                        d.view = v.clone();
                    }
                    let entries = shared.entries.lock().unwrap();
                    for e in entries.iter() {
                        if let (Some(sub), Some(seed), Some(d)) = (e.sublevel_id(), e.layout_seed, detect.as_ref()) {
                            let _ = rtx.send(RenderJob { key: e.key, sublevel: sub, seed, judge: d.category.judge(), view: v.clone(), rng: d.console });
                        }
                    }
                }
                Ok(Cmd::ChShow(want)) => {
                    let mut entries = shared.entries.lock().unwrap();
                    let has = |e: &Entry, w: &(usize, u64)| e.cave == format!("CH{}", w.0) && e.layout_seed == Some(w.1);
                    let same = entries.len() == want.len() && want.iter().all(|w| entries.iter().any(|e| has(e, w)));
                    if !same {
                        let mut next: Vec<Entry> = Vec::new();
                        // the picked one last: the Browser Source shows the newest entry
                        for w in want.iter().rev() {
                            if let Some(i) = entries.iter().position(|e| has(e, w)) {
                                next.push(entries.remove(i));
                                continue;
                            }
                            let (level, seed) = *w;
                            ch_key -= 1;
                            next.push(Entry {
                                key: ch_key,
                                cave: format!("CH{level}"),
                                cave_name: level_name(level).to_string(),
                                sublevel: Some(1),
                                sublevel_guess: false,
                                layout_seed: Some(seed),
                                confidence: "high".into(),
                                chained: false,
                                anchored: false,
                                base_seed: Some(seed),
                                nudge: 0,
                                rng: detect.as_ref().map(|d| d.console).unwrap_or_default(),
                                ready_s: 0.0,
                                png: None,
                                score: None,
                                render_error: None,
                                version: 0,
                            });
                            let judge = detect.as_ref().map(|d| d.category.judge()).unwrap_or("attk");
                            let view = detect.as_ref().map(|d| d.view.clone()).unwrap_or_default();
                            let rng = detect.as_ref().map(|d| d.console).unwrap_or_default();
                            let _ = rtx.send(RenderJob { key: ch_key, sublevel: format!("CH{level}-1"), seed, judge, view, rng });
                        }
                        *entries = next;
                        drop(entries);
                        shared.version.fetch_add(1, Ordering::SeqCst);
                    }
                }
                Ok(Cmd::Anchor(a)) => {
                    *shared.anchor.lock().unwrap() = a;
                    if let Some((lv, _)) = live.as_ref() {
                        live_set_anchor(lv, a);
                    }
                    shared.log(match a {
                        Some(s) => format!("anchor set: seeds are searched near {s:X} first"),
                        None => "anchor cleared".to_string(),
                    });
                    repaint();
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return,
            }
        }

        // a source that finished opening (a stale one, replaced meanwhile, is closed again)
        while let Ok((id, spec, res)) = orx.try_recv() {
            if id != open_gen {
                std::thread::spawn(move || drop(res));
                continue;
            }
            let mut st = shared.status.lock().unwrap();
            st.opening = false;
            match res {
                Ok(s) => {
                    if let Some(v) = &s.video {
                        v.paused.store(paused, Ordering::Relaxed);
                    }
                    (st.w, st.h, st.fps) = (s.w, s.h, s.fps);
                    shared.log(format!("opened {} ({}x{} at {:.2} fps)", spec.label(), s.w, s.h, s.fps));
                    source = Some(s);
                }
                Err(e) => {
                    shared.log(format!("could not open {}: {e}", spec.label()));
                    st.error = Some(e);
                }
            }
            drop(st);
            repaint();
        }
        let Some(src) = source.as_ref() else {
            std::thread::sleep(Duration::from_millis(30));
            continue;
        };
        if let Some(v) = &src.video {
            let mut st = shared.status.lock().unwrap();
            st.video_pos = Some(v.start_s + v.frames.load(Ordering::Relaxed) as f64 / src.fps.max(1.0));
            st.video_len = v.duration_s;
            let ended = v.ended.load(Ordering::SeqCst);
            if ended != st.video_ended {
                st.video_ended = ended;
                repaint();
            }
        }
        let frame = match src.rx.recv_timeout(Duration::from_millis(100)) {
            Ok(f) => f,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => {
                let mut st = shared.status.lock().unwrap();
                st.received_fps = 0.0;
                continue;
            }
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
                let mut st = shared.status.lock().unwrap();
                if source.as_ref().is_some_and(|s| s.video.is_some()) {
                    // a video's end: it can be played again from anywhere
                    st.video_ended = true;
                    st.received_fps = 0.0;
                } else {
                    st.error = Some(crate::i18n::tr!("the source stopped", "入力が止まりました").into());
                }
                drop(st);
                repaint();
                source = None;
                continue;
            }
        };
        idx += 1;
        let now = Instant::now();
        fps_window.push_back(now);
        while fps_window.front().is_some_and(|t| now - *t > Duration::from_secs(2)) {
            fps_window.pop_front();
        }

        if let Some(f) = finder.as_mut() {
            // about four samples a second
            if idx % ((src.fps / 4.0).round().max(1.0) as usize) == 0 {
                let (g, step) = frame.small_gray(320);
                f.add(&g, step);
                *shared.feed.lock().unwrap() = (f.samples, f.find());
                repaint();
            }
        }

        shared.status.lock().unwrap().idx = idx;
        if let (Some(pipe), Some(c)) = (chpipe.as_mut(), crop) {
            pipe.push(idx, &frame, c, src.fps, &shared.ch, &repaint);
        } else if let (Some(d), Some(c)) = (detect.as_ref(), crop) {
            let (lv, _) = live.get_or_insert_with(|| new_live(&shared, d, src.fps, speed != 100));
            lv.push(idx, frame.gray(c));
            let on = lv.on_entry_screen();
            if on != was_on_screen {
                was_on_screen = on;
                let mut st = shared.status.lock().unwrap();
                st.on_entry_screen = on;
                if on {
                    st.screens += 1;
                }
                drop(st);
                repaint();
            }
        }

        // results
        if let (Some((lv, results)), Some(d)) = (live.as_ref(), detect.as_ref()) {
            let mut changed = false;
            while let Ok(r) = results.try_recv() {
                changed = true;
                let entry = apply(&shared, &r, d.console);
                let a = live_anchor(lv);
                *shared.anchor.lock().unwrap() = a;
                if let (Some(sub), Some(seed)) = (entry.sublevel_id(), entry.layout_seed) {
                    if entry.png.is_none() {
                        let _ = rtx.send(RenderJob { key: entry.key, sublevel: sub, seed, judge: d.category.judge(), view: d.view.clone(), rng: d.console });
                    }
                }
                if let Some(h) = lv.hint() {
                    *shared.hint.lock().unwrap() = Some((h.sy, h.ratio));
                }
            }
            if changed {
                shared.version.fetch_add(1, Ordering::SeqCst);
                repaint();
            }
        }

        {
            let mut st = shared.status.lock().unwrap();
            st.received_fps = fps_window.len() as f64 / 2.0;
            st.error = None;
        }
        // the preview: about 15 a second is plenty
        if now - last_preview > Duration::from_millis(66) {
            last_preview = now;
            *shared.preview.lock().unwrap() = Some(Arc::new(frame));
            shared.preview_n.fetch_add(1, Ordering::SeqCst);
            repaint();
        }
    }
}

fn parse_hex(s: &Option<String>) -> Option<u64> {
    s.as_deref().and_then(|t| u64::from_str_radix(t.trim_start_matches("0x"), 16).ok())
}

/// Fold a detector result into the run; returns the entry as it now is.
fn apply(shared: &Shared, r: &LiveResult, rng: Gen) -> Entry {
    let mut entries = shared.entries.lock().unwrap();
    let seed = parse_hex(&r.layout_seed);
    let guess = r.sublevel_source != "digit";
    let i = match entries.iter().position(|e| e.key == r.run_start && e.cave == r.cave) {
        Some(i) => i,
        None => {
            entries.push(Entry {
                key: r.run_start,
                cave: r.cave.clone(),
                cave_name: r.cave_name.clone(),
                sublevel: None,
                sublevel_guess: true,
                layout_seed: None,
                confidence: String::new(),
                chained: false,
                anchored: false,
                base_seed: None,
                nudge: 0,
                rng,
                ready_s: r.ready_after_s,
                png: None,
                score: None,
                render_error: None,
                version: 0,
            });
            entries.len() - 1
        }
    };
    let e = &mut entries[i];
    // a seed the user stepped stays, unless the detector changes its own answer
    let changed = e.base_seed != seed;
    let redraw = changed || e.sublevel != r.sublevel;
    e.sublevel = r.sublevel;
    e.sublevel_guess = guess;
    if changed {
        e.base_seed = seed;
        e.layout_seed = seed;
        e.nudge = 0;
    }
    e.confidence = format!("{:?}", r.confidence).to_lowercase();
    e.chained = r.chained.is_some();
    e.anchored = live_anchored(r);
    if !r.update {
        e.ready_s = r.ready_after_s;
    }
    if redraw {
        e.png = None;
        e.score = None;
        e.version += 1;
    }
    shared.log(format!(
        "{} {}: {} ({}{})",
        e.title(),
        if r.update { "update" } else { "seed" },
        e.seed_text(),
        e.confidence,
        if e.chained { ", chained" } else { "" }
    ));
    e.clone()
}

fn spawn_open(otx: &Sender<(u64, SourceSpec, Result<Source, String>)>, id: u64, spec: SourceSpec, start_s: f64, speed: u32, repaint: &Arc<dyn Fn() + Send + Sync>) {
    let (otx, rp) = (otx.clone(), repaint.clone());
    std::thread::Builder::new()
        .name("open".into())
        .spawn(move || {
            let r = Source::open_at(&spec, start_s, speed);
            let _ = otx.send((id, spec, r));
            rp();
        })
        .ok();
}

/// One clockwise quarter turn of a layout's coordinates (the picture's x right, z down): what
/// was at the top goes to the right. Icons are then drawn upright, as the layout is drawn after.
fn quarter_turn(l: &mut cavegen3_cli::render::Layout) {
    const UNIT: f32 = 170.0; // world units per grid cell
    let hw = l.height * UNIT;
    let pt = |x: f32, z: f32| (hw - z, x);
    for u in &mut l.units {
        (u.x, u.z, u.w, u.h) = (l.height - (u.z + u.h), u.x, u.h, u.w);
        u.rot = (u.rot + 1) % 4;
        // water boxes are measured from the unit's centre
        for w in &mut u.water {
            *w = [-w[3], w[0], -w[1], w[2]];
        }
    }
    for o in &mut l.objects {
        (o.x, o.z) = pt(o.x, o.z);
        o.angle = o.angle.map(|a| a - 90.0);
        o.dir = o.dir.map(|d| (d + 1) % 4);
        if let Some(p) = o.path.as_mut() {
            for c in p.chunks_exact_mut(2) {
                (c[0], c[1]) = pt(c[0], c[1]);
            }
        }
    }
    for sp in &mut l.spawnpoints {
        (sp.x, sp.z) = pt(sp.x, sp.z);
        sp.angle -= 90.0;
    }
    for d in &mut l.doors {
        (d.x, d.z) = pt(d.x, d.z);
        d.dir = (d.dir + 1) % 4;
    }
    for w in &mut l.waypoints {
        (w.x, w.z) = pt(w.x, w.z);
    }
    (l.width, l.height) = (l.height, l.width);
}

/// Turn a layout by quarter turns so the pod (its angle: 0 = down the picture, 90 = right)
/// faces as close to up as it can.
fn face_pod_up(l: &mut cavegen3_cli::render::Layout) {
    let Some(a) = l.objects.iter().find(|o| o.kind == "ship").and_then(|o| o.angle) else { return };
    // each clockwise turn takes 90 off the angle; up is 180
    let off = |a: f32| ((a - 180.0).rem_euclid(360.0) - 180.0).abs() - 180.0;
    let turns = (0..4).min_by(|&i, &j| off(a - 90.0 * i as f32).abs().total_cmp(&off(a - 90.0 * j as f32).abs())).unwrap_or(0);
    for _ in 0..turns {
        quarter_turn(l);
    }
}

/// A layout's picture as the app shows it: turned so the pod faces up, with the pod's arrow.
pub fn draw_layout(painter: &cavegen3_cli::Painter, sublevel: &str, seed: u64, view: &LayoutView) -> Result<Vec<u8>, String> {
    let opts = cavegen3_cli::render::Options { quick_glance: view.quick_glance, pretty: view.pretty, pod_angle: true, ..Default::default() };
    let mut layout = painter.layout(sublevel, seed, opts.needs_details())?;
    face_pod_up(&mut layout);
    let pixmap = cavegen3_cli::render::render(&layout, &opts, &painter.assets)?;
    pixmap.encode_png().map_err(|e| e.to_string())
}

// the core detector's console and anchor (p2live::live)
fn set_rng(cfg: &mut LiveConfig, g: Gen) {
    cfg.rng = g.core();
}
fn live_set_anchor(lv: &Live, a: Option<u64>) {
    lv.set_anchor(a);
}
fn live_anchor(lv: &Live) -> Option<u64> {
    lv.anchor()
}
fn live_anchored(r: &LiveResult) -> bool {
    r.anchored
}
