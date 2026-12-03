//! Challenge Mode in the engine: results screens -> score-roll RNG state -> the manip plan, and
//! the frame the level select's timing counts from.
//!
//! Per frame: the share of results-screen blue (on a small copy of the game picture) groups
//! frames into results screens. As soon as the score digits stop changing (or the screen ends)
//! the screen is decoded on a worker (`p2live::challenge`), and the plan for the next level is
//! made from the roll's last draw (`manip::plan`). The first black frames after the screen are
//! the fade to the level select; frame 0 of the menu timing is `seconds_of_delay` before the
//! last of them, as in CaveGen.
//!
//! After that, as in CaveGen's Manip:
//! - **Level enter:** the floor's title card (dark, with the floor text, on a red band) for
//!   10 game frames. The run's timer starts on the run's first one (for the splits' delta).
//! - **Levels played:** the level the plan shows is taken as played at the next results screen
//!   (the runner follows the plan); the plan stays shown until the next roll's plan replaces it.
//! - **Title loops:** idling on the level select runs the title demo and comes back 4505 draws
//!   later. With no level enter, an even number (2+) of fades means a loop: the plan is made
//!   again from the menu's state then + 4505, timed from the next fade.
//! - **Anchor:** a known RNG state before the next roll (the last roll's end, or one the user
//!   enters). It lets an unreadable roll be found from a few digits, near the anchor.

use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use p2live::challenge::{blue_fraction, decode_screen_with, register, BLUE_MIN, Placement, RollResult, Screens, REG_MIN};
use p2live::img::Gray;

use crate::capture::{Crop, Frame};
use crate::rng::Gen;
use crate::manip::{menu_state_at, plan, ChMode, ManipSettings, Plan, PlanInput, RunState, ROLL_TO_MENU, TITLE_LOOP};

pub const NAMES: [&str; 30] = [
    "Explorer's Cave",
    "Novice Training",
    "Lost Toy Box",
    "Creator's Garden",
    "Green Hole",
    "Hot House",
    "Brawny Abyss",
    "Red Chasm",
    "Trampled Garden",
    "Twilight Garden",
    "Cryptic Cavern",
    "Concrete Maze",
    "Collector's Room",
    "Dweevil Nest",
    "Cavernous Abyss",
    "Snack Pit",
    "Three Color Training",
    "Hazard Training",
    "Cave of Snarls",
    "Giant's Bath",
    "Rumbling Grotto",
    "Subterranean Lair",
    "Hidden Garden",
    "Abduction Den",
    "Secret Testing Range",
    "Breeding Ground",
    "Cave of Pain",
    "Bully Den",
    "Sniper Room",
    "Emperor's Realm",
];

pub fn level_name(l: usize) -> &'static str {
    NAMES.get(l.wrapping_sub(1)).copied().unwrap_or("?")
}

/// What the GUI shows in a challenge mode.
#[derive(Clone, Debug)]
pub struct ChState {
    pub mode: ChMode,
    pub rng: Gen,
    pub settings: ManipSettings,
    pub run: RunState,
    pub roll: Option<RollResult>,
    pub plan: Option<Plan>,
    /// decoding a results screen or making a plan
    pub busy: Option<String>,
    pub error: Option<String>,
    /// capture index of frame 0 ("Don't Save") of the plan's menu timing
    pub frame0: Option<usize>,
    /// the option the runner picked (index into the plan's options); the best one unless they
    /// chose another
    pub selected: usize,
    /// the runner chose `selected` themself
    pub chosen: bool,
    /// the plan is the last roll's (its level is taken as played): it stays shown until the
    /// next roll's plan replaces it
    pub stale: bool,
    pub on_results: bool,
    pub screens: usize,
    /// a state the user marked as known: the next roll is searched near it
    pub anchor: Option<u64>,
    /// the last roll's end (the automatic anchor for the next screen)
    pub last_end: Option<u64>,
    /// capture frames per second (for the timers)
    pub fps: f64,
    /// capture index of the run's first level enter (the splits' delta counts from it)
    pub run_start: Option<usize>,
    pub level_enters: usize,
    /// fades since the results screen (CaveGen's numFadeouts)
    pub fades: usize,
    /// title loops since the results screen
    pub title_loops: usize,
    /// a level was entered since the plan
    pub entered: bool,
    /// the level of the run's newest level enter, with the capture index
    pub last_enter: Option<(Option<usize>, usize)>,
    /// the GUI made a new plan (a title loop): time it from the next fade
    pub want_fade: bool,
    /// a video played off real time: rolls are read and plans made on the engine thread, so
    /// none is skipped
    pub sync: bool,
    /// every results screen of the run: (its first frame, the roll's end, the totals shown)
    pub rolls: Vec<(usize, Option<u64>, String)>,
    /// RNG states the user stepped the plan away from the roll that was read
    pub offset: i64,
}

impl ChState {
    pub fn new(mode: ChMode, rng: Gen, settings: ManipSettings) -> Self {
        ChState {
            mode,
            rng,
            settings,
            run: RunState::default(),
            roll: None,
            plan: None,
            busy: None,
            error: None,
            frame0: None,
            selected: 0,
            chosen: false,
            stale: false,
            on_results: false,
            screens: 0,
            anchor: None,
            last_end: None,
            fps: 30.0,
            run_start: None,
            level_enters: 0,
            fades: 0,
            title_loops: 0,
            entered: false,
            last_enter: None,
            want_fade: false,
            sync: false,
            rolls: Vec::new(),
            offset: 0,
        }
    }

    /// The splits' delta at capture index `idx`: seconds behind (+) or ahead (-) of the summed
    /// splits of the levels played.
    pub fn delta(&self, idx: usize) -> Option<(f64, f64)> {
        let t0 = self.run_start?;
        let elapsed = idx.saturating_sub(t0) as f64 / self.fps;
        let splits: f64 = self.run.played.iter().filter_map(|&l| self.settings.splits.get(l - 1)).map(|&s| crate::manip::split_seconds(s)).sum();
        Some((elapsed, elapsed - splits))
    }

    /// The level-select state now (capture index `idx`), from the plan's menu and frame 0.
    pub fn menu_state(&self, idx: usize) -> Option<(u64, i64)> {
        let (p, f0) = (self.plan.as_ref()?, self.frame0?);
        let frames = ((idx as f64 - f0 as f64) / self.fps * 30.0).max(0.0) as i64;
        Some(menu_state_at(p.rng, p.start(), frames))
    }
}

/// Make the plan from `end` on a worker (also used by the GUI: an entered seed, a title loop).
pub fn spawn_plan(st: &Arc<Mutex<ChState>>, end: u64, title_loops: usize, repaint: &Arc<dyn Fn() + Send + Sync>) {
    let (st, repaint) = (st.clone(), repaint.clone());
    let (screen, sync) = {
        let mut s = st.lock().unwrap();
        s.busy = Some(crate::i18n::tr!("judging the levels…", "ステージを評価中…").into());
        s.title_loops = title_loops;
        (s.screens, s.sync)
    };
    repaint();
    let job = move || {
            let (inp, run, cfg) = {
                let s = st.lock().unwrap();
                (PlanInput { mode: s.mode, rng: s.rng, end, title_loops }, s.run.clone(), s.settings.clone())
            };
            let t = std::time::Instant::now();
            let p = plan(&inp, &run, &cfg);
            if std::env::var("P2LIVE_DEBUG").is_ok() {
                eprintln!("plan in {:.2} s", t.elapsed().as_secs_f64());
            }
            let mut s = st.lock().unwrap();
            if s.screens != screen {
                return; // a newer results screen came meanwhile: this plan is for an old roll
            }
            s.busy = None;
            match p {
                Ok(p) => {
                    // the same results screen planned again (settings, a level marked played, a
                    // seed step): the level the runner said they play stays picked
                    let keep = s.plan.as_ref().and_then(|o| o.options.get(s.selected)).map(|o| o.level).filter(|_| s.chosen);
                    s.selected = keep.and_then(|l| p.options.iter().position(|o| o.level == l)).unwrap_or(0);
                    s.plan = Some(p);
                    s.stale = false;
                    s.error = None;
                }
                Err(e) => s.error = Some(e),
            }
            drop(s);
            repaint();
    };
    if sync {
        job();
    } else {
        std::thread::Builder::new().name("plan".into()).spawn(job).ok();
    }
}

/// Decode a results screen, near `anchor` when the roll alone does not give its state.
fn decode(frames: &[(usize, Gray)], hint: Option<&Placement>, rng: Gen, anchor: Option<u64>) -> Option<RollResult> {
    decode_screen_with(frames, hint, rng.core(), anchor)
}

pub struct ChPipe {
    screens: Screens,
    hint: Arc<Mutex<Option<Placement>>>,
    decoded: bool,
    prev_band: Option<Vec<u8>>,
    static_run: usize,
    /// waiting for the fade after a results screen (or after a title loop)
    await_fade: bool,
    /// in a black run: its last frame
    black_last: Option<usize>,
    /// the last black frame of the previous fade (debounce: 1 s)
    fade_end: Option<usize>,
    /// the current blue run is long enough to be a results screen
    real: bool,
    /// consecutive frames that look like a floor's title card
    enter_run: usize,
    enter_last: Option<usize>,
    /// the current blue run is not the results panel (Switch's level select is as blue)
    rejected: bool,
    /// Switch: the panel check of the current blue run (on a worker): its verdict, whether one
    /// is running, and how many failed
    gate: Arc<Mutex<Option<bool>>>,
    gate_busy: bool,
    gate_tries: usize,
    /// a blue run was cut at the buffer's length here: the blue that follows is the same screen
    cut_at: Option<usize>,
    /// the first black frame of the current black run, and of the last fade
    black_first: Option<usize>,
    fade_start: Option<usize>,
    /// where the last results screen ended
    real_end: Option<usize>,
    /// read rolls on this thread (a video off real time)
    pub sync: bool,
    /// the current screen's roll read: 0 none yet or running, 1 read, 2 failed
    roll_state: Arc<AtomicU8>,
}

/// Blue frames before a run counts as a results screen.
const REAL_SCREEN: usize = 15;
/// Lines the results screens are read at.
const READ_LINES: usize = 360;
/// The results panel's match for a blue run to count as a results screen.
const GATE_MIN: f64 = 0.5;
/// Game frames of title card before it counts as a level enter (CaveGen: 10).
const ENTER_FRAMES: usize = 10;

fn small_rgb(f: &Frame, c: Crop, sw: usize, sh: usize) -> Vec<u8> {
    let c = c.clamp(f.w, f.h);
    let (w, h) = (c.w(), c.h());
    let mut out = vec![0u8; sw * sh * 3];
    for sy in 0..sh {
        let y = c.y0 + (sy * h + h / (2 * sh)) / sh;
        for sx in 0..sw {
            let x = c.x0 + (sx * w + w / (2 * sw)) / sw;
            let i = (y * f.w + x) * 3;
            out[(sy * sw + sx) * 3..(sy * sw + sx) * 3 + 3].copy_from_slice(&f.rgb[i..i + 3]);
        }
    }
    out
}

/// A small gray copy of the band where the score digits are (to see when the roll stops).
fn digit_band(f: &Frame, c: Crop) -> Vec<u8> {
    let s = small_rgb(f, c, 96, 72);
    (72 * 25 / 100..72 * 62 / 100).flat_map(|y| (0..96).map(move |x| (y, x))).map(|(y, x)| {
        let i = (y * 96 + x) * 3;
        ((s[i] as u32 + s[i + 1] as u32 + s[i + 2] as u32) / 3) as u8
    }).collect()
}

fn is_black(f: &Frame, c: Crop) -> bool {
    let s = small_rgb(f, c, 64, 48);
    let bright = s.chunks(3).filter(|p| (p[0] as u32 + p[1] as u32 + p[2] as u32) / 3 > 28).count();
    // most of the picture dark (a capture may keep a splits bar or a timer in its crop)
    bright < 64 * 48 * 15 / 100
}

/// A Challenge Mode floor's title card: the level's name in orange letters over "Sublevel N", on
/// black. CaveGen's test: the band of the name (rows 4/20..8/20, middle half) is red
/// (red - blue > 15 on average). Gameplay can be that red too, so the picture must also be dark
/// (mostly black, like a fade: a splits bar or timer in the crop is allowed).
fn is_level_card(f: &Frame, c: Crop) -> bool {
    let (sw, sh) = (160, 120);
    let s = small_rgb(f, c, sw, sh);
    let bright = s.chunks(3).filter(|p| (p[0] as u32 + p[1] as u32 + p[2] as u32) / 3 > 28).count();
    if bright * 100 >= sw * sh * 15 {
        return false;
    }
    let (mut r, mut b, mut n) = (0i64, 0i64, 0i64);
    for y in sh * 4 / 20..sh * 8 / 20 {
        for x in sw / 4..sw * 3 / 4 {
            let i = (y * sw + x) * 3;
            r += s[i] as i64;
            b += s[i + 2] as i64;
            n += 1;
        }
    }
    (r - b) as f64 / n as f64 > 15.0
}

/// The screen tests on one frame, for `--probe-card`.
pub fn probe(f: &Frame, c: Crop) -> String {
    let (sw, sh) = (160, 120);
    let s = small_rgb(f, c, sw, sh);
    let bright = s.chunks(3).filter(|p| (p[0] as u32 + p[1] as u32 + p[2] as u32) / 3 > 28).count() as f64 / (sw * sh) as f64;
    let (mut r, mut b, mut n) = (0i64, 0i64, 0i64);
    for y in sh * 4 / 20..sh * 8 / 20 {
        for x in sw / 4..sw * 3 / 4 {
            let i = (y * sw + x) * 3;
            r += s[i] as i64;
            b += s[i + 2] as i64;
            n += 1;
        }
    }
    format!(
        "blue {:.2} black {} bright {:.3} red {:.1} entry {} card {}",
        blue_fraction(&small_rgb(f, c, 160, 90), 160, 90),
        is_black(f, c),
        bright,
        (r - b) as f64 / n as f64,
        p2live::calibrate::is_entry_screen(&f.gray(c)),
        is_level_card(f, c)
    )
}

impl ChPipe {
    pub fn new(sync: bool) -> Self {
        ChPipe { sync, roll_state: Arc::new(AtomicU8::new(0)), screens: Screens::new(), hint: Arc::new(Mutex::new(None)), decoded: false, prev_band: None, static_run: 0, await_fade: false, black_last: None, fade_end: None, real: false, enter_run: 0, enter_last: None, rejected: false, gate: Arc::new(Mutex::new(None)), gate_busy: false, gate_tries: 0, cut_at: None, black_first: None, fade_start: None, real_end: None }
    }

    /// One captured frame (capture index `idx`, `fps` capture frames a second).
    pub fn push(&mut self, idx: usize, f: &Frame, crop: Crop, fps: f64, st: &Arc<Mutex<ChState>>, repaint: &Arc<dyn Fn() + Send + Sync>) {
        let dbg = std::env::var("P2LIVE_DEBUG").is_ok();
        let mult = ((fps / 30.0).round() as usize).max(1);
        let active = self.screens.active();
        let blue = if active || idx % 3 == 0 { blue_fraction(&small_rgb(f, crop, 160, 90), 160, 90) } else { 0.0 };
        let was_active = active;
        let rejected = self.rejected;
        // the reader matches the results panel at up to about 440 lines (it was made on 360-line
        // video): a 720 or 1080 line capture is scaled down first
        let finished = self.screens.push(idx, blue, || {
            if rejected {
                return Gray::new(1, 1, vec![0]);
            }
            let g = f.gray(crop);
            if g.h > READ_LINES { p2live::live::downscale(&g, READ_LINES) } else { g }
        });
        let switch = {
            let mut s = st.lock().unwrap();
            s.fps = fps;
            s.sync = self.sync;
            s.rng == Gen::Switch
        };
        let real_at = REAL_SCREEN * mult;
        if !was_active && self.screens.active() {
            self.real = false;
            // blue right after a run cut at the buffer's length is the same screen going on
            // so is blue before the fade that follows a results screen (the Save / Don't Save
            // dialog splits the screen), for up to 10 s
            let after_dialog = self.await_fade && self.real_end.is_some_and(|e| (idx.saturating_sub(e) as f64) < 10.0 * fps);
            self.rejected = after_dialog || self.cut_at.is_some_and(|c| idx <= c + 3);
            self.cut_at = None;
            self.gate = Arc::new(Mutex::new(None));
            self.gate_busy = false;
            self.gate_tries = 0;
            if !self.rejected {
                st.lock().unwrap().on_results = true;
                repaint();
            }
        }
        // a blue run long enough to be a results screen (the Save / Don't Save dialog splits a
        // screen; the short blue run after it is not a new one)
        let mut pass = false;
        if self.screens.active() && !self.real && !self.rejected && self.screens.so_far().len() >= real_at {
            // GameCube's menus are not this blue, but other screens can be (12 such runs in one
            // Wii U video): once the panel's place is known, every console's run must show it
            if !switch && self.hint.lock().unwrap().is_none() {
                pass = true;
            } else {
                // Switch's level select is as blue as the results screen: the run must show the
                // results panel. Checked on a worker (0.3-1 s), on up to three frames half a
                // second apart, since the panel may still be sliding in.
                let verdict = self.gate.lock().unwrap().take();
                match verdict {
                    Some(true) => pass = true,
                    Some(false) => {
                        self.gate_busy = false;
                        self.gate_tries += 1;
                        if self.gate_tries >= 3 {
                            self.rejected = true;
                            st.lock().unwrap().on_results = false;
                            if dbg {
                                eprintln!("[{idx}] blue, but not the results panel: skipped");
                            }
                            repaint();
                        }
                    }
                    None => {
                        if !self.gate_busy && self.screens.so_far().len() >= real_at * (self.gate_tries + 1) {
                            self.gate_busy = true;
                            let g = self.screens.so_far().last().unwrap().1.clone();
                            let (hint, gate) = (self.hint.clone(), self.gate.clone());
                            std::thread::spawn(move || {
                                let known = *hint.lock().unwrap();
                                let p = register(&g, known.as_ref());
                                // (a real screen with effects over it can score under REG_MIN;
                                // other blue screens score 0.15-0.25)
                                let ok = p.score >= GATE_MIN;
                                if std::env::var("P2LIVE_DEBUG").is_ok() {
                                    eprintln!("    panel check: {:.2}", p.score);
                                }
                                if p.score >= REG_MIN {
                                    hint.lock().unwrap().get_or_insert(p);
                                }
                                *gate.lock().unwrap() = Some(ok);
                            });
                        }
                    }
                }
            }
        }
        if pass {
            self.real = true;
            if dbg {
                eprintln!("[{idx}] results screen from {}", self.screens.so_far()[0].0);
            }
            let mut s = st.lock().unwrap();
            s.screens += 1;
            s.fps = fps;
            // the level the plan showed was played (the runner follows the plan; level enters are
            // not used for this). The plan stays shown, marked as the last roll's, until the next
            // roll's plan comes.
            if let Some(l) = s.plan.as_ref().filter(|_| !s.stale).and_then(|p| p.options.get(s.selected.min(p.options.len().saturating_sub(1)))).map(|o| o.level) {
                mark_played(&mut s, l);
            }
            s.stale = s.plan.is_some();
            s.chosen = false;
            s.frame0 = None;
            s.fades = 0;
            s.title_loops = 0;
            s.entered = false;
            drop(s);
            self.decoded = false;
            self.roll_state = Arc::new(AtomicU8::new(0));
            self.prev_band = None;
            self.static_run = 0;
            self.await_fade = false;
            self.black_last = None;
            self.fade_end = None;
            repaint();
        }
        if let Some(frames) = finished {
            st.lock().unwrap().on_results = false;
            // still blue: the run was cut at the buffer's length, not over
            if blue >= BLUE_MIN {
                self.cut_at = Some(idx);
            }
            if self.real {
                if dbg {
                    eprintln!("[{idx}] results screen ends ({} frames, {}..{})", frames.len(), frames.first().map(|f| f.0).unwrap_or(0), frames.last().map(|f| f.0).unwrap_or(0));
                }
                // (also when an early read failed: the whole screen may do better)
                if !self.decoded || self.roll_state.load(Ordering::SeqCst) == 2 {
                    self.spawn(frames, st, repaint);
                }
                self.decoded = false;
                self.await_fade = true;
                self.real_end = Some(idx);
                self.black_last = None;
            }
            self.real = false;
            repaint();
        } else if self.screens.active() && self.real && !self.decoded {
            // find the panel early (the first screen of a session), so decoding is quick
            if self.screens.so_far().len() == real_at && self.hint.lock().unwrap().is_none() {
                let g = self.screens.so_far()[real_at - 1].1.clone();
                let hint = self.hint.clone();
                std::thread::spawn(move || {
                    let p = register(&g, None);
                    if p.score >= REG_MIN {
                        hint.lock().unwrap().get_or_insert(p);
                    }
                });
            }
            // the roll is over when the digits have not changed for a while
            let band = digit_band(f, crop);
            let still = self.prev_band.as_ref().is_some_and(|p| p.iter().zip(&band).all(|(a, b)| (*a as i16 - *b as i16).abs() < 10));
            self.static_run = if still { self.static_run + 1 } else { 0 };
            // the digits moved again after a read that failed (it came before the roll, when
            // the runner does not hold A): read again when they next stop
            self.prev_band = Some(band);
            if !still && self.decoded && self.roll_state.load(Ordering::SeqCst) == 2 {
                self.decoded = false;
                self.roll_state.store(0, Ordering::SeqCst);
            }
            let need = (0.8 * fps).round() as usize;
            if self.screens.so_far().len() >= (2.0 * fps) as usize && self.static_run >= need {
                self.decoded = true;
                if dbg {
                    eprintln!("[{idx}] digits still for {} frames: decoding", self.static_run);
                }
                let frames = self.screens.so_far().to_vec();
                self.spawn(frames, st, repaint);
            }
        }
        // (a blue run that is not a results screen, like Switch's level select, still has fades)
        if self.screens.active() && self.real {
            return;
        }
        {
            let mut s = st.lock().unwrap();
            if s.want_fade {
                s.want_fade = false;
                s.fades = 0;
                self.await_fade = true;
            }
        }

        // fades: frame 0 is seconds_of_delay before the last black frame of the first fade
        // after the results screen (or after a title loop)
        let black = is_black(f, crop);
        if black {
            if self.black_last.is_none() {
                self.black_first = Some(idx);
                if dbg {
                    eprintln!("[{idx}] black");
                }
            }
            self.black_last = Some(idx);
        } else if let Some(last) = self.black_last.take() {
            // a fade ended (fades within 1 s of each other are one, as in CaveGen)
            let new_fade = self.fade_end.is_none_or(|e| last.saturating_sub(e) as f64 > fps);
            self.fade_end = Some(last);
            if new_fade {
                self.fade_start = self.black_first;
            }
            let mut s = st.lock().unwrap();
            if new_fade {
                s.fades += 1;
            }
            if self.await_fade {
                self.await_fade = false;
                let back = (s.settings.seconds_of_delay * fps).round() as usize;
                s.frame0 = Some(last.saturating_sub(back));
                if dbg {
                    eprintln!("[{idx}] fade over (last black {last}): frame 0 = {:?}", s.frame0);
                }
                repaint();
            }
        }

        // level enters: the floor's title card for ENTER_FRAMES game frames
        // (the card is dark: it may count as black, inside the fade into the level)
        let card = idx % mult == 0 && is_level_card(f, crop);
        if idx % mult == 0 {
            self.enter_run = if card { self.enter_run + 1 } else { 0 };
        }
        if self.enter_run == ENTER_FRAMES && self.enter_last.is_none_or(|e| idx.saturating_sub(e) as f64 > fps) {
            self.enter_last = Some(idx);
            let mut s = st.lock().unwrap();
            s.level_enters += 1;
            if s.run_start.is_none() {
                s.run_start = Some(idx.saturating_sub(ENTER_FRAMES * mult));
            }
            // the level the plan shows (it is marked played at the next results screen)
            let level = s.plan.as_ref().filter(|_| !s.stale).and_then(|p| p.options.get(s.selected)).map(|o| o.level);
            s.entered = true;
            s.last_enter = Some((level, idx));
            if dbg {
                eprintln!("[{idx}] level enter {} ({level:?})", s.level_enters);
            }
            drop(s);
            repaint();
        }

        // title loops (CaveGen: 2+ fades, an even number, the last over 1 s ago, no level enter,
        // the timer running)
        if let Some(e) = self.fade_end {
            let mut s = st.lock().unwrap();
            let due = s.settings.detect_title_loops && !black && !s.stale && !s.entered && s.fades >= 2 && s.fades % 2 == 0 && s.frame0.is_some() && idx.saturating_sub(e) as f64 > fps;
            if due {
                // the level select's state when it faded out (CaveGen's tracker stops there too)
                let menu = s.menu_state(self.fade_start.unwrap_or(e)).map(|m| m.0);
                let loops = s.title_loops + 1;
                s.fades = 0;
                s.frame0 = None;
                drop(s);
                if let Some(m) = menu {
                    if dbg {
                        eprintln!("[{idx}] title loop {loops}: menu state {m:X} + {TITLE_LOOP}");
                    }
                    // the menu's first state is then menu + 4505 = end + 4
                    let g = st.lock().unwrap().rng;
                    spawn_plan(st, g.next(m, TITLE_LOOP - ROLL_TO_MENU), loops, repaint);
                    self.await_fade = true;
                }
            }
        }
    }

    fn spawn(&mut self, frames: Vec<(usize, Gray)>, st: &Arc<Mutex<ChState>>, repaint: &Arc<dyn Fn() + Send + Sync>) {
        let (st, repaint, hint, state) = (st.clone(), repaint.clone(), self.hint.clone(), self.roll_state.clone());
        st.lock().unwrap().busy = Some(crate::i18n::tr!("reading the score roll…", "スコアの回転を読み取り中…").into());
        let job = move || {
                let h = *hint.lock().unwrap();
                let (rng, anchor, screen) = {
                    let s = st.lock().unwrap();
                    (s.rng, s.last_end.or(s.anchor), s.screens)
                };
                let mut res = decode(&frames, h.as_ref(), rng, anchor);
                // the panel's place from an early frame can be off: try once more without it
                if res.is_none() && h.is_some() {
                    res = decode(&frames, None, rng, anchor);
                }
                let mut s = st.lock().unwrap();
                if s.screens != screen {
                    return; // a newer results screen came meanwhile
                }
                state.store(if res.as_ref().is_some_and(|r| r.end_state.is_some()) { 1 } else { 2 }, Ordering::SeqCst);
                if let Some(r) = &res {
                    let row = (r.first_frame, r.end_state, r.final_display.clone());
                    match s.rolls.iter_mut().find(|x| x.0 == row.0) {
                        Some(x) => *x = row,
                        None => s.rolls.push(row),
                    }
                }
                let Some(r) = res else {
                    s.busy = None;
                    s.error = Some(
                        crate::i18n::tr!(
                            "could not find the score panel on this results screen: check the game picture in Setup (it must be the game alone, no borders)",
                            "この結果画面でスコア表示が見つかりません。セットアップでゲーム画面の範囲を確認してください（枠なしでゲーム画面だけにします）"
                        )
                        .into(),
                    );
                    drop(s);
                    repaint();
                    return;
                };
                *hint.lock().unwrap() = Some(r.placement);
                let end = r.end_state;
                // the next screen is searched near this one: its end, or its start when the end
                // is unsure. The user's own anchor moves only to an end that can be trusted.
                if let Some(a) = r.end_state.or(r.first_state) {
                    s.last_end = Some(a);
                }
                if let (Some(_), Some(e)) = (s.anchor, r.end_state) {
                    s.anchor = Some(e);
                }
                s.roll = Some(r);
                s.offset = 0;
                s.error = None;
                let Some(end) = end else {
                    s.busy = None;
                    s.error = Some(
                        crate::i18n::tr!(
                            "could not read the roll (no seed for this screen): enter the seed by hand, or wait for the next screen",
                            "スコアの回転を読み取れませんでした（この画面のシードなし）。シードを手入力するか、次の結果画面を待ってください"
                        )
                        .into(),
                    );
                    drop(s);
                    repaint();
                    return;
                };
                drop(s);
                spawn_plan(&st, end, 0, &repaint);
        };
        if self.sync {
            job();
        } else {
            std::thread::Builder::new().name("challenge".into()).spawn(job).ok();
        }
    }
}

fn mark_played(s: &mut ChState, l: usize) {
    if !s.run.played.contains(&l) {
        s.run.played.push(l);
    }
    s.run.last = Some(l);
}
