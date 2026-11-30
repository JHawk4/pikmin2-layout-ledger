//! The window: a four-step setup wizard, then the main view (the layout, the run so far, the
//! Browser Source link).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2};

use crate::capture::{cameras, Crop, SourceSpec};
use crate::engine::{Cmd, DetectCfg, Engine, Entry};
use crate::rng::Gen;
use crate::server::{self, Overlay};
use crate::settings::{Category, Language, LayoutView, Profile, Settings};

const ACCENT: Color32 = Color32::from_rgb(255, 200, 60);
const GOOD: Color32 = Color32::from_rgb(120, 220, 120);
const WARN: Color32 = Color32::from_rgb(255, 170, 70);

pub struct App {
    engine: Engine,
    settings: Settings,
    overlay: Overlay,
    screen: Screen,
    preview: Option<(u64, TextureHandle, [usize; 2])>,
    /// layout pictures by entry key: (the entry's version, the texture, its size)
    layout: std::collections::HashMap<usize, (u64, TextureHandle, [usize; 2])>,
    /// the entry shown large (None: the newest)
    selected: Option<usize>,
    toast: Option<(String, Instant)>,
    show_log: bool,
    /// the hint last saved to the profile
    saved_hint: Option<(f64, f64)>,
    /// the anchor / seed text box
    anchor_text: String,
    /// the video position being dragged to (seconds)
    seek_drag: Option<f64>,
    /// Challenge Mode: plan again at this time (settings or played levels changed)
    replan_at: Option<Instant>,
    /// the splits being typed (they are applied when all 30 parse)
    splits_text: Option<String>,
    /// "Delete profile" was clicked: waiting for the yes
    confirm_delete: bool,
}

enum Screen {
    Wizard(Wizard),
    Main,
}

struct Wizard {
    step: usize,
    cameras: Vec<String>,
    source: Option<SourceSpec>,
    video_path: String,
    /// the "video file" choice is picked (its path may still be empty)
    video_picked: bool,
    crop: Option<Crop>,
    /// the runner moved the crop: stop taking the detected one
    crop_edited: bool,
    frame_size: (usize, usize),
    category: Category,
    language: Language,
    console: Gen,
    name: String,
    /// editing this profile (else a new one)
    editing: Option<usize>,
    drag: Option<Handle>,
    seen_screens: usize,
}

#[derive(Clone, Copy, PartialEq)]
enum Handle {
    Corner(bool, bool),
    Move,
}

fn detect_cfg(p: &Profile) -> DetectCfg {
    DetectCfg { category: p.category, language: p.language, hint: p.hint, view: p.view.clone(), manip: p.manip.clone(), console: p.console }
}

impl App {
    pub fn new(cc: &eframe::CreationContext) -> App {
        let ctx = cc.egui_ctx.clone();
        let engine = Engine::start(Box::new(move || ctx.request_repaint()));
        let settings = Settings::load();
        let overlay = server::start(engine.shared.clone(), settings.port);
        let mut app = App { engine, settings, overlay, screen: Screen::Main, preview: None, layout: Default::default(), selected: None, toast: None, show_log: false, saved_hint: None, anchor_text: String::new(), seek_drag: None, replan_at: None, splits_text: None, confirm_delete: false };
        match app.settings.profile().cloned() {
            Some(p) => app.start_profile(&p),
            None => app.screen = Screen::Wizard(app.new_wizard(None)),
        }
        app
    }

    fn new_wizard(&self, editing: Option<usize>) -> Wizard {
        let cams = cameras();
        let p = editing.and_then(|i| self.settings.profiles.get(i));
        let source = p.map(|p| p.source.clone()).or_else(|| cams.iter().find(|c| c.to_lowercase().contains("obs")).map(|c| SourceSpec::Camera { name: c.clone() }));
        let video_path = match &source {
            Some(SourceSpec::Video { path }) => path.clone(),
            _ => String::new(),
        };
        if let Some(s) = &source {
            self.engine.send(Cmd::Detect(None));
            self.engine.send(Cmd::Source(Some(s.clone())));
        }
        Wizard {
            step: 0,
            cameras: cams,
            video_picked: matches!(source, Some(SourceSpec::Video { .. })),
            source,
            video_path,
            crop: p.map(|p| p.crop),
            crop_edited: p.is_some(),
            frame_size: p.map(|p| p.frame_size).unwrap_or((0, 0)),
            category: p.map(|p| p.category).unwrap_or(Category::Pod),
            language: p.map(|p| p.language).unwrap_or(Language::Auto),
            console: p.map(|p| p.console).unwrap_or_default(),
            name: p.map(|p| p.name.clone()).unwrap_or_default(),
            editing,
            drag: None,
            seen_screens: 0,
        }
    }

    fn start_profile(&mut self, p: &Profile) {
        self.engine.send(Cmd::Source(Some(p.source.clone())));
        self.engine.send(Cmd::Crop(Some(p.crop)));
        self.engine.send(Cmd::Detect(Some(detect_cfg(p))));
        self.saved_hint = p.hint;
        self.screen = Screen::Main;
    }

    fn toast(&mut self, s: impl Into<String>) {
        self.toast = Some((s.into(), Instant::now()));
    }

    fn save(&mut self) {
        match self.settings.save() {
            Ok(_) => {}
            Err(e) => self.toast(format!("could not save the settings: {e}")),
        }
    }

    /// Keep the learned name scale in the profile, so the next session reads names fast at once.
    fn keep_hint(&mut self) {
        let h = *self.engine.shared.hint.lock().unwrap();
        if h.is_some() && h != self.saved_hint {
            if let Some(i) = self.settings.active {
                if let Some(p) = self.settings.profiles.get_mut(i) {
                    p.hint = h;
                    self.saved_hint = h;
                    self.save();
                }
            }
        }
    }

    fn preview_texture(&mut self, ctx: &egui::Context) -> Option<(TextureHandle, [usize; 2])> {
        let n = self.engine.shared.preview_n.load(Ordering::SeqCst);
        if self.preview.as_ref().is_none_or(|(seen, _, _)| *seen != n) {
            let frame = self.engine.shared.preview.lock().unwrap().clone();
            match frame {
                Some(f) => {
                    let img = ColorImage::from_rgb([f.w, f.h], &f.rgb);
                    match self.preview.as_mut() {
                        Some((seen, tex, size)) => {
                            tex.set(img, TextureOptions::LINEAR);
                            *seen = n;
                            *size = [f.w, f.h];
                        }
                        None => self.preview = Some((n, ctx.load_texture("preview", img, TextureOptions::LINEAR), [f.w, f.h])),
                    }
                }
                None => self.preview = None,
            }
        }
        self.preview.as_ref().map(|(_, t, s)| (t.clone(), *s))
    }

    fn layout_texture(&mut self, ctx: &egui::Context, e: &Entry) -> Option<(TextureHandle, [usize; 2])> {
        let png = e.png.as_ref()?;
        if self.layout.get(&e.key).is_none_or(|(v, _, _)| *v != e.version) {
            let img = decode_png(png)?;
            let size = img.size;
            if self.layout.len() > 24 {
                self.layout.clear();
            }
            self.layout.insert(e.key, (e.version, ctx.load_texture(format!("layout{}", e.key), img, TextureOptions::LINEAR), size));
        }
        self.layout.get(&e.key).map(|(_, t, s)| (t.clone(), *s))
    }
}

fn decode_png(bytes: &[u8]) -> Option<ColorImage> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().ok()?;
    let mut buf = vec![0u8; r.output_buffer_size()];
    let info = r.next_frame(&mut buf).ok()?;
    let (w, h) = (info.width as usize, info.height as usize);
    let data = &buf[..info.buffer_size()];
    Some(match info.color_type {
        png::ColorType::Rgba => ColorImage::from_rgba_unmultiplied([w, h], data),
        png::ColorType::Rgb => ColorImage::from_rgb([w, h], data),
        png::ColorType::GrayscaleAlpha => ColorImage::from_rgba_unmultiplied([w, h], &data.chunks(2).flat_map(|p| [p[0], p[0], p[0], p[1]]).collect::<Vec<_>>()),
        _ => ColorImage::from_rgb([w, h], &data.iter().flat_map(|&v| [v, v, v]).collect::<Vec<_>>()),
    })
}

/// The largest rect of aspect `size` inside `avail`, centred.
fn fit(avail: Rect, size: [usize; 2]) -> Rect {
    let (w, h) = (size[0].max(1) as f32, size[1].max(1) as f32);
    let s = (avail.width() / w).min(avail.height() / h);
    Rect::from_center_size(avail.center(), Vec2::new(w * s, h * s))
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        let mut wizard = match std::mem::replace(&mut self.screen, Screen::Main) {
            Screen::Wizard(w) => Some(w),
            Screen::Main => None,
        };
        match wizard.as_mut() {
            Some(w) => {
                if self.wizard_ui(ui, &ctx, w) {
                    wizard = None;
                }
            }
            None => self.main_ui(ui, &ctx),
        }
        if let Some(w) = wizard {
            self.screen = Screen::Wizard(w);
        } else if matches!(self.screen, Screen::Main) {
            self.keep_hint();
        }
        if let Some((msg, t)) = &self.toast {
            if t.elapsed() > Duration::from_secs(4) {
                self.toast = None;
            } else {
                let msg = msg.clone();
                egui::Area::new(egui::Id::unique("toast")).anchor(egui::Align2::CENTER_BOTTOM, [0.0, -24.0]).show(&ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| ui.label(RichText::new(msg).size(16.0)));
                });
                ctx.request_repaint_after(Duration::from_millis(250));
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.keep_hint();
    }
}

impl App {
    // ---------------------------------------------------------------------------------------
    // the wizard

    /// Returns true when finished (or cancelled).
    fn wizard_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, w: &mut Wizard) -> bool {
        const STEPS: [&str; 4] = ["Input", "Game picture", "Category", "Check"];
        let mut done = false;
        egui::Panel::top("steps").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading("Setup");
                ui.add_space(20.0);
                for (i, s) in STEPS.iter().enumerate() {
                    let text = RichText::new(format!("{}. {s}", i + 1)).size(15.0);
                    ui.label(if i == w.step { text.strong().color(ACCENT) } else if i < w.step { text.color(GOOD) } else { text.weak() });
                    if i + 1 < STEPS.len() {
                        ui.label(RichText::new("›").weak());
                    }
                }
            });
            ui.add_space(4.0);
        });
        let status = self.engine.shared.status.lock().unwrap().clone();
        if status.video_pos.is_some() {
            egui::Panel::top("wvideo").show(ui, |ui| self.video_bar(ui, &status));
        }
        let receiving = status.received_fps > 0.0;
        egui::Panel::bottom("nav").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if w.step > 0 && ui.button("‹ Back").clicked() {
                    w.step -= 1;
                    if w.step < 3 {
                        self.engine.send(Cmd::Detect(None));
                    }
                }
                if self.settings.profile().is_some() && ui.button("Cancel").clicked() {
                    if let Some(p) = self.settings.profile().cloned() {
                        self.engine.send(Cmd::FindFeed(false));
                        self.start_profile(&p);
                    }
                    done = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, ok) = match w.step {
                        0 => ("Next ›", receiving),
                        1 => ("Next ›", w.crop.is_some()),
                        2 => ("Next ›", true),
                        _ => ("Finish", true),
                    };
                    let b = ui.add_enabled(ok, egui::Button::new(RichText::new(label).size(16.0).strong()).min_size(Vec2::new(110.0, 30.0)));
                    if b.clicked() {
                        match w.step {
                            0 => {
                                w.frame_size = (status.w, status.h);
                                if w.crop.is_some_and(|c| c.x1 > status.w || c.y1 > status.h) {
                                    w.crop = None;
                                    w.crop_edited = false;
                                }
                                self.engine.send(Cmd::FindFeed(true));
                                w.step = 1;
                            }
                            1 => {
                                self.engine.send(Cmd::FindFeed(false));
                                if w.name.is_empty() {
                                    w.name = w.source.as_ref().map(|s| s.label()).unwrap_or_default();
                                }
                                w.step = 2;
                            }
                            2 => {
                                self.engine.send(Cmd::Crop(w.crop));
                                self.engine.send(Cmd::NewRun);
                                self.engine.send(Cmd::Detect(Some(DetectCfg { category: w.category, language: w.language, hint: None, view: LayoutView::default(), manip: self.settings.profiles.get(w.editing.unwrap_or(usize::MAX)).map(|p| p.manip.clone()).unwrap_or_default(), console: w.console })));
                                w.seen_screens = 0;
                                w.step = 3;
                            }
                            _ => {
                                self.finish_wizard(w);
                                done = true;
                            }
                        }
                    }
                    if !ok {
                        ui.label(
                            RichText::new(match w.step {
                                0 => "waiting for frames from the input…",
                                _ => "waiting for the game picture…",
                            })
                            .weak(),
                        );
                    }
                });
            });
            ui.add_space(6.0);
        });
        egui::CentralPanel::default().show(ui, |ui| match w.step {
            0 => self.step_input(ui, ctx, w, &status),
            1 => self.step_crop(ui, ctx, w),
            2 => {
                egui::ScrollArea::vertical().id_salt("catstep").show(ui, |ui| step_category(ui, w));
            }
            _ => self.step_check(ui, ctx, w, &status),
        });
        done
    }

    fn step_input(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, w: &mut Wizard, status: &crate::engine::Status) {
        ui.label(RichText::new("Where does the game picture come from?").size(18.0));
        ui.add_space(4.0);
        ui.label("In OBS, click Start Virtual Camera (in Controls). The OBS Virtual Camera then shows here like a webcam. A capture card works too, when OBS is not using it.");
        ui.add_space(8.0);
        let mut pick: Option<SourceSpec> = None;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(330.0);
                for c in &w.cameras {
                    let spec = SourceSpec::Camera { name: c.clone() };
                    let label = if c.to_lowercase().contains("obs virtual camera") { format!("{c}  (recommended)") } else { c.clone() };
                    if ui.radio(!w.video_picked && w.source.as_ref() == Some(&spec), label).clicked() {
                        w.video_picked = false;
                        pick = Some(spec);
                    }
                }
                if w.cameras.is_empty() {
                    ui.colored_label(WARN, "No cameras found. Start the OBS Virtual Camera, then Refresh.");
                }
                if ui.button("⟳ Refresh").clicked() {
                    w.cameras = cameras();
                }
                ui.add_space(10.0);
                let mut play = false;
                let mut focus_path = false;
                if ui.radio(w.video_picked, "A video file or a YouTube link (a recorded run)").clicked() {
                    w.video_picked = true;
                    play = true;
                    focus_path = w.video_path.trim().is_empty();
                }
                // a file dropped on the window
                if let Some(p) = ui.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf())) {
                    w.video_path = p.to_string_lossy().to_string();
                    w.video_picked = true;
                    play = true;
                }
                ui.horizontal(|ui| {
                    let r = ui.add(egui::TextEdit::singleline(&mut w.video_path).hint_text("C:\\path\\to\\run.mp4 or https://youtu.be/…").desired_width(240.0));
                    if focus_path {
                        r.request_focus();
                    }
                    if ui.button("Browse…").clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter("Video", &VIDEO_EXT).pick_file() {
                            w.video_path = p.to_string_lossy().to_string();
                            w.video_picked = true;
                            play = true;
                        }
                    }
                    if ui.button("Play").clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        w.video_picked = true;
                        play = true;
                    }
                });
                if w.video_picked && w.video_path.trim().is_empty() {
                    ui.label(RichText::new("Browse, drop a file on this window, or paste a path or a YouTube link.").weak());
                }
                if w.video_picked && !have_ffmpeg() {
                    ui.colored_label(WARN, "ffmpeg was not found. Videos need it: install it (in a terminal: winget install Gyan.FFmpeg), then start Layout Lens again.");
                    if ui.small_button("Copy the install command").clicked() {
                        ctx.copy_text("winget install Gyan.FFmpeg".into());
                    }
                } else if w.video_picked {
                    ui.label(RichText::new("Links also need yt-dlp (winget install yt-dlp.yt-dlp).").weak().size(12.0));
                }
                if play && !w.video_path.trim().is_empty() {
                    pick = Some(SourceSpec::Video { path: w.video_path.trim().trim_matches('"').to_string() });
                }
            });
            ui.separator();
            ui.vertical(|ui| {
                match (&status.error, status.received_fps > 0.0) {
                    (Some(e), _) => {
                        ui.colored_label(WARN, e);
                    }
                    (None, true) => {
                        ui.colored_label(GOOD, format!("✔ {}×{}, {:.0} frames a second", status.w, status.h, status.received_fps));
                    }
                    (None, false) if status.opening => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            let link = matches!(&w.source, Some(SourceSpec::Video { path }) if crate::capture::is_link(path));
                            ui.label(if link { "Downloading the video… (a minute or two for a long run; kept for next time)" } else { "Opening… (a camera can take a few seconds; pick another input if it never answers)" });
                        });
                    }
                    (None, false) if w.source.is_some() => {
                        ui.label("Open, but no frames yet. The OBS Virtual Camera sends nothing until it is started in OBS; a camera another program is using sends nothing either.");
                    }
                    _ => {}
                }
                if let Some((tex, size)) = self.preview_texture(ctx) {
                    let avail = Rect::from_min_size(ui.cursor().min, Vec2::new(ui.available_width(), (ui.available_height() - 10.0).max(100.0)));
                    let r = fit(avail, size);
                    ui.allocate_rect(avail, Sense::hover());
                    ui.painter().image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                }
            });
        });
        if let Some(spec) = pick {
            if w.source.as_ref() != Some(&spec) {
                self.preview = None;
                self.engine.send(Cmd::Source(Some(spec.clone())));
                w.source = Some(spec);
            }
        }
    }

    fn step_crop(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, w: &mut Wizard) {
        let (samples, found) = *self.engine.shared.feed.lock().unwrap();
        if !w.crop_edited {
            if let Some(c) = found {
                w.crop = Some(c);
            }
        }
        ui.label(RichText::new("Where is the game in the picture?").size(18.0));
        ui.horizontal_wrapped(|ui| {
            if w.crop_edited {
                ui.label("Drag the corners or the box to fit the game picture exactly (no borders, no timer).");
            } else if found.is_some() {
                ui.colored_label(GOOD, format!("✔ Found from what moves on screen ({samples} samples). Play for a bit and it gets more exact; drag to adjust."));
            } else {
                ui.label(format!("Play the game for a few seconds: the part that moves is the game ({samples} samples)…"));
            }
        });
        ui.horizontal(|ui| {
            if ui.button("Use the whole picture").clicked() {
                w.crop = Some(Crop::full(w.frame_size.0, w.frame_size.1));
                w.crop_edited = true;
            }
            if ui.button("Detect again").clicked() {
                w.crop_edited = false;
                w.crop = None;
                self.engine.send(Cmd::FindFeed(true));
            }
            if let Some(c) = w.crop {
                ui.label(RichText::new(format!("x {}–{}, y {}–{}  ({}×{})", c.x0, c.x1, c.y0, c.y1, c.w(), c.h())).weak());
            }
        });
        let Some((tex, size)) = self.preview_texture(ctx) else {
            ui.label("No picture from the input.");
            return;
        };
        let avail = Rect::from_min_size(ui.cursor().min, ui.available_size());
        ui.allocate_rect(avail, Sense::hover());
        let r = fit(avail, size);
        let p = ui.painter();
        p.image(tex.id(), r, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
        let Some(c) = w.crop else { return };
        let s = r.width() / size[0] as f32;
        let to_screen = |x: usize, y: usize| Pos2::new(r.min.x + x as f32 * s, r.min.y + y as f32 * s);
        let cr = Rect::from_min_max(to_screen(c.x0, c.y0), to_screen(c.x1, c.y1));
        // dim what is outside
        let dim = Color32::from_black_alpha(150);
        p.rect_filled(Rect::from_min_max(r.min, Pos2::new(r.max.x, cr.min.y)), 0.0, dim);
        p.rect_filled(Rect::from_min_max(Pos2::new(r.min.x, cr.max.y), r.max), 0.0, dim);
        p.rect_filled(Rect::from_min_max(Pos2::new(r.min.x, cr.min.y), Pos2::new(cr.min.x, cr.max.y)), 0.0, dim);
        p.rect_filled(Rect::from_min_max(Pos2::new(cr.max.x, cr.min.y), Pos2::new(r.max.x, cr.max.y)), 0.0, dim);
        p.rect_stroke(cr, 0.0, Stroke::new(2.0, ACCENT), StrokeKind::Outside);

        // handles
        let hs = 9.0;
        let mut handles = vec![(Handle::Move, cr.shrink(hs))];
        for (right, bottom) in [(false, false), (true, false), (false, true), (true, true)] {
            let pt = Pos2::new(if right { cr.max.x } else { cr.min.x }, if bottom { cr.max.y } else { cr.min.y });
            handles.push((Handle::Corner(right, bottom), Rect::from_center_size(pt, Vec2::splat(hs * 2.0))));
        }
        for (h, hr) in handles.iter().rev() {
            if let Handle::Corner(..) = h {
                p.rect_filled(hr.shrink(3.0), 2.0, ACCENT);
            }
            let resp = ui.interact(*hr, ui.scope_id().with(("crop", format!("{:?}", hr.min))), Sense::drag());
            if resp.drag_started() {
                w.drag = Some(*h);
            }
            if resp.hovered() || resp.dragged() {
                ctx.set_cursor_icon(match h {
                    Handle::Move => egui::CursorIcon::Move,
                    Handle::Corner(r, b) if r == b => egui::CursorIcon::ResizeNwSe,
                    _ => egui::CursorIcon::ResizeNeSw,
                });
            }
        }
        if let Some(h) = w.drag {
            let d = ui.input(|i| i.pointer.delta());
            if ui.input(|i| i.pointer.primary_down()) {
                if d != Vec2::ZERO {
                    let dx = (d.x / s).round() as i64;
                    let dy = (d.y / s).round() as i64;
                    let mv = |v: usize, by: i64| (v as i64 + by).max(0) as usize;
                    let mut c = c;
                    match h {
                        Handle::Move => {
                            let dx = dx.clamp(-(c.x0 as i64), (size[0] - c.x1) as i64);
                            let dy = dy.clamp(-(c.y0 as i64), (size[1] - c.y1) as i64);
                            c = Crop { x0: mv(c.x0, dx), x1: mv(c.x1, dx), y0: mv(c.y0, dy), y1: mv(c.y1, dy) };
                        }
                        Handle::Corner(right, bottom) => {
                            if right {
                                c.x1 = mv(c.x1, dx).min(size[0]).max(c.x0 + 32);
                            } else {
                                c.x0 = mv(c.x0, dx).min(c.x1 - 32);
                            }
                            if bottom {
                                c.y1 = mv(c.y1, dy).min(size[1]).max(c.y0 + 32);
                            } else {
                                c.y0 = mv(c.y0, dy).min(c.y1 - 32);
                            }
                        }
                    }
                    w.crop = Some(c);
                    w.crop_edited = true;
                }
            } else {
                w.drag = None;
            }
        }
    }

    fn step_check(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, w: &mut Wizard, status: &crate::engine::Status) {
        if w.category.challenge().is_some() {
            ui.label(RichText::new("Finish any challenge level").size(18.0));
            ui.label("When the results screen's score digits stop rolling, the RNG state read from them shows here. You can also finish now and check later.");
            ui.add_space(8.0);
            let ch = self.engine.shared.ch.lock().unwrap().clone();
            if ch.on_results {
                ui.colored_label(ACCENT, RichText::new("• results screen, reading the roll…").size(16.0));
            } else if let Some(b) = &ch.busy {
                ui.colored_label(ACCENT, RichText::new(b).size(16.0));
            } else if let Some(r) = &ch.roll {
                match r.end_state {
                    Some(e) => ui.colored_label(GOOD, RichText::new(format!("✔ roll read: RNG 0x{e:08X} ({})", r.note)).size(16.0)),
                    None => ui.colored_label(WARN, RichText::new(format!("results screen seen, roll not read: {}", r.note)).size(16.0)),
                };
            } else {
                ui.colored_label(Color32::GRAY, RichText::new("waiting for a results screen…").size(16.0));
            }
            if let Some(e) = &ch.error {
                ui.colored_label(WARN, e);
            }
            if let (Some((tex, size)), Some(c)) = (self.preview_texture(ctx), w.crop) {
                let avail = Rect::from_min_size(ui.cursor().min, Vec2::new(ui.available_width().min(520.0), ui.available_width().min(520.0) * 0.75));
                ui.allocate_rect(avail, Sense::hover());
                let uv = Rect::from_min_max(
                    Pos2::new(c.x0 as f32 / size[0] as f32, c.y0 as f32 / size[1] as f32),
                    Pos2::new(c.x1 as f32 / size[0] as f32, c.y1 as f32 / size[1] as f32),
                );
                ui.painter().image(tex.id(), fit(avail, [c.w(), c.h()]), uv, Color32::WHITE);
            }
            return;
        }
        ui.label(RichText::new("Enter any cave").size(18.0));
        ui.label("Go into a cave (or load a save in front of one). When the cave's name falls in, the seed and layout show here. You can also finish now and check later.");
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let read = self.engine.shared.current();
            let (txt, col) = if status.on_entry_screen {
                ("• cave name on screen, reading…".to_string(), ACCENT)
            } else if let Some(e) = &read {
                (format!("✔ Read {}: seed {}", e.title(), e.seed_text()), GOOD)
            } else if status.screens > 0 {
                ("Saw a cave name but could not read a seed. Check the game picture (step 2), and the console and game language (step 3).".to_string(), WARN)
            } else {
                ("waiting for a cave name screen…".to_string(), Color32::GRAY)
            };
            ui.colored_label(col, RichText::new(txt).size(16.0));
            if status.received_fps == 0.0 {
                ui.colored_label(WARN, "no frames from the input");
            }
        });
        w.seen_screens = status.screens;
        ui.add_space(6.0);
        ui.columns(2, |cols| {
            cols[0].label(RichText::new("What the detector sees").weak());
            if let (Some((tex, size)), Some(c)) = (self.preview_texture(ctx), w.crop) {
                let avail = Rect::from_min_size(cols[0].cursor().min, Vec2::new(cols[0].available_width(), cols[0].available_width() * 0.75));
                cols[0].allocate_rect(avail, Sense::hover());
                let uv = Rect::from_min_max(
                    Pos2::new(c.x0 as f32 / size[0] as f32, c.y0 as f32 / size[1] as f32),
                    Pos2::new(c.x1 as f32 / size[0] as f32, c.y1 as f32 / size[1] as f32),
                );
                cols[0].painter().image(tex.id(), fit(avail, [c.w(), c.h()]), uv, Color32::WHITE);
            }
            if let Some(e) = self.engine.shared.current() {
                self.entry_header(&mut cols[1], &e);
                if let Some((tex, size)) = self.layout_texture(ctx, &e) {
                    let avail = Rect::from_min_size(cols[1].cursor().min, cols[1].available_size());
                    cols[1].allocate_rect(avail, Sense::hover());
                    cols[1].painter().image(tex.id(), fit(avail, size), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                }
            }
        });
    }

    fn finish_wizard(&mut self, w: &Wizard) {
        let (Some(source), Some(crop)) = (w.source.clone(), w.crop) else { return };
        let hint = *self.engine.shared.hint.lock().unwrap();
        let old = w.editing.and_then(|i| self.settings.profiles.get(i));
        let p = Profile {
            name: if w.name.trim().is_empty() { source.label() } else { w.name.trim().to_string() },
            source,
            crop,
            frame_size: w.frame_size,
            category: w.category,
            language: w.language,
            // a new crop or input changes the scale of the name
            hint: hint.or(old.filter(|o| o.crop == crop && o.frame_size == w.frame_size).and_then(|o| o.hint)),
            view: old.map(|o| o.view.clone()).unwrap_or_default(),
            manip: old.map(|o| o.manip.clone()).unwrap_or_default(),
            console: w.console,
        };
        let i = match w.editing {
            Some(i) if i < self.settings.profiles.len() => {
                self.settings.profiles[i] = p.clone();
                i
            }
            _ => {
                self.settings.profiles.push(p.clone());
                self.settings.profiles.len() - 1
            }
        };
        self.settings.active = Some(i);
        self.save();
        self.engine.send(Cmd::FindFeed(false));
        // keep the run going (the check may already have found a seed)
        self.engine.send(Cmd::Detect(Some(detect_cfg(&p))));
        self.saved_hint = p.hint;
        if matches!(p.source, SourceSpec::Video { .. }) {
            // the setup took a while of the video: read it from its start
            self.engine.send(Cmd::NewRun);
            self.engine.send(Cmd::VideoSeek(0.0));
            self.toast(format!("Saved profile \"{}\"; the video starts again from its beginning", p.name));
        } else {
            self.toast(format!("Saved profile \"{}\"", p.name));
        }
    }

    // ---------------------------------------------------------------------------------------
    // the main view

    fn entry_header(&self, ui: &mut egui::Ui, e: &Entry) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(e.title()).size(24.0).strong());
            let sure = e.confidence == "high" || e.chained;
            ui.label(RichText::new(e.seed_text()).monospace().size(20.0).color(if sure { GOOD } else { WARN }));
            ui.label(RichText::new(format!("{}{}{}", e.confidence, if e.chained { ", chained" } else { "" }, if e.anchored { ", near the anchor" } else { "" })).weak());
            if let Some(s) = e.score {
                ui.label(RichText::new(format!("score {s:.0}")).weak()).on_hover_text("CaveGen's estimate for this layout; lower is better");
            }
            if let Some(seed) = e.layout_seed {
                if !e.cave.starts_with("CH") {
                    // an extra (or missing) frame advance: the layouts of the RNG states next to this one
                    if ui.small_button("◀").on_hover_text("The layout one RNG state earlier").clicked() {
                        self.engine.send(Cmd::Nudge(e.key, -1));
                    }
                    if e.nudge != 0 {
                        ui.label(RichText::new(format!("{:+}", e.nudge)).monospace().color(ACCENT)).on_hover_text("RNG states away from the seed that was read");
                    }
                    if ui.small_button("▶").on_hover_text("The layout one RNG state later").clicked() {
                        self.engine.send(Cmd::Nudge(e.key, 1));
                    }
                    if e.nudge != 0 && ui.small_button("reset").clicked() {
                        self.engine.send(Cmd::Nudge(e.key, -e.nudge));
                    }
                    let is_anchor = *self.engine.shared.anchor.lock().unwrap() == Some(seed);
                    if !is_anchor
                        && ui
                            .small_button("✔ This layout is correct")
                            .on_hover_text("Confirm this seed. The next sublevels are then found faster and more reliably, starting from it.")
                            .clicked()
                    {
                        self.engine.send(Cmd::Anchor(Some(seed)));
                    }
                }
            }
            if let Some(err) = &e.render_error {
                ui.colored_label(WARN, err);
            }
        });
    }

    fn main_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let status = self.engine.shared.status.lock().unwrap().clone();
        let profile = self.settings.profile().cloned();
        egui::Panel::top("bar").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                let names: Vec<String> = self.settings.profiles.iter().map(|p| p.name.clone()).collect();
                let mut active = self.settings.active.unwrap_or(0);
                egui::ComboBox::from_id_salt("profile")
                    .selected_text(names.get(active).cloned().unwrap_or_else(|| "no profile".into()))
                    .show_ui(ui, |ui| {
                        for (i, n) in names.iter().enumerate() {
                            ui.selectable_value(&mut active, i, n);
                        }
                    });
                if Some(active) != self.settings.active && active < self.settings.profiles.len() {
                    self.keep_hint();
                    self.settings.active = Some(active);
                    self.save();
                    let p = self.settings.profiles[active].clone();
                    self.engine.send(Cmd::NewRun);
                    self.start_profile(&p);
                }
                if ui.button("Setup…").on_hover_text("Change the input, the game picture or the category").clicked() {
                    self.keep_hint();
                    self.screen = Screen::Wizard(self.new_wizard(self.settings.active));
                }
                if ui.button("New profile…").on_hover_text("Set up another input or category; this one is kept").clicked() {
                    self.keep_hint();
                    self.screen = Screen::Wizard(self.new_wizard(None));
                }
                if self.settings.profiles.len() > 1 {
                    if !self.confirm_delete {
                        if ui.button("Delete profile").on_hover_text("Remove the profile picked on the left").clicked() {
                            self.confirm_delete = true;
                        }
                    } else {
                        ui.colored_label(WARN, "Delete this profile?");
                        if ui.button("Yes, delete").clicked() {
                            self.confirm_delete = false;
                            if let Some(i) = self.settings.active.filter(|i| *i < self.settings.profiles.len()) {
                                self.settings.profiles.remove(i);
                                self.settings.active = Some(0);
                                self.save();
                                let p = self.settings.profiles[0].clone();
                                self.engine.send(Cmd::NewRun);
                                self.start_profile(&p);
                            }
                        }
                        if ui.button("No").clicked() {
                            self.confirm_delete = false;
                        }
                    }
                }
                if ui.button("Open video…").on_hover_text("Read the seeds of a recorded run: a video file, or a YouTube link pasted in the setup's first step").clicked() {
                    if let Some(path) = rfd::FileDialog::new().add_filter("Video", &VIDEO_EXT).pick_file() {
                        self.keep_hint();
                        let mut w = self.new_wizard(None);
                        let spec = SourceSpec::Video { path: path.to_string_lossy().to_string() };
                        w.video_path = path.to_string_lossy().to_string();
                        w.video_picked = true;
                        w.source = Some(spec.clone());
                        self.preview = None;
                        self.engine.send(Cmd::Source(Some(spec)));
                        self.screen = Screen::Wizard(w);
                    }
                }
                ui.separator();
                if ui.button("New run").on_hover_text("Start over: clears this run's sublevels (in Challenge Mode: the levels played, the seeds read and the clock). The next seed is not linked to the last one.").clicked() {
                    self.engine.send(Cmd::NewRun);
                    self.selected = None;
                }
                ui.hyperlink_to("Suggestion box", SUGGEST_URL).on_hover_text("Ideas and problems: a short form on the Layout Ledger site");
                if ui.button("📋 Copy Browser Source URL").on_hover_text(format!("{}\nIn OBS: Sources › + › Browser, paste it as the URL", self.overlay.url())).clicked() {
                    ctx.copy_text(self.overlay.url());
                    self.toast(format!("Copied {}", self.overlay.url()));
                }
            });
            ui.horizontal_wrapped(|ui| {
                let input = status.source.clone().unwrap_or_else(|| "no input".into());
                if let Some(e) = &status.error {
                    ui.colored_label(WARN, format!("{input}: {e}"));
                } else if status.received_fps > 0.0 {
                    ui.colored_label(GOOD, format!("• {input}  {}×{}  {:.0} fps", status.w, status.h, status.received_fps));
                } else {
                    let video = matches!(profile.as_ref().map(|p| &p.source), Some(SourceSpec::Video { .. }));
                    if status.opening {
                        ui.colored_label(ACCENT, format!("• {input}: opening…"));
                    } else if video && status.video_ended {
                        ui.colored_label(ACCENT, format!("• {input}: end of the video"));
                    } else if video {
                        ui.colored_label(WARN, format!("• {input}: no picture from the video"));
                    } else {
                        ui.colored_label(WARN, format!("• {input}: no picture. In OBS, click Start Virtual Camera"));
                    }
                }
                if let Some(p) = &profile {
                    if status.w > 0 && (status.w, status.h) != p.frame_size {
                        ui.colored_label(WARN, format!("the input is {}×{} but was {}×{} at setup: run Setup again", status.w, status.h, p.frame_size.0, p.frame_size.1));
                    }
                    ui.label(RichText::new(format!("{} · {} · {}", p.category.label(), p.console.label(), if p.language == Language::Auto { "any language".into() } else { p.language.label().to_string() })).weak());
                }
                if status.on_entry_screen {
                    ui.colored_label(ACCENT, "• reading the cave name…");
                }
                if let Some(err) = &self.overlay.error {
                    ui.colored_label(WARN, format!("Browser Source off: {err}"));
                }
                if let Err(e) = &*self.engine.shared.cavegen.lock().unwrap() {
                    ui.colored_label(WARN, e);
                }
            });
            if status.video_pos.is_some() {
                self.video_bar(ui, &status);
            }
            ui.add_space(4.0);
        });

        if let Some(p) = &profile {
            if p.category.challenge().is_some() {
                self.challenge_ui(ui, ctx, &status);
                return;
            }
        }
        let entries = self.engine.shared.entries.lock().unwrap().clone();
        egui::Panel::right("run").resizable(true).default_size(270.0).show(ui, |ui| {
          egui::ScrollArea::vertical().id_salt("runpane").show(ui, |ui| {
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.label(RichText::new("This run").strong());
                if !entries.is_empty() && ui.small_button("📋 Copy seeds").on_hover_text("Every sublevel and its seed, one a line").clicked() {
                    let text: String = entries.iter().map(|e| format!("{}\t{}\n", e.sublevel_id().unwrap_or_else(|| e.cave.clone()), e.seed_text())).collect();
                    ctx.copy_text(text);
                    self.toast("Copied the run's seeds");
                }
            });
            egui::ScrollArea::vertical()
                .id_salt("runlist")
                .max_height(260.0)
                .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
                .stick_to_bottom(true)
                .show(ui, |ui| {
                ui.set_min_width(ui.available_width());
                if entries.is_empty() {
                    ui.label(RichText::new("Sublevels show here as you enter them.").weak());
                }
                for e in &entries {
                    let sure = e.confidence == "high" || e.chained;
                    let col = if e.layout_seed.is_none() { Color32::GRAY } else if sure { Color32::LIGHT_GRAY } else { WARN };
                    let picked = self.selected == Some(e.key);
                    let mut clicked = false;
                    ui.horizontal(|ui| {
                        clicked |= ui.selectable_label(picked, RichText::new(e.title()).color(col)).clicked();
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            clicked |= ui.selectable_label(picked, RichText::new(e.seed_text()).monospace().size(if e.seed_text().len() > 8 { 11.0 } else { 13.0 }).color(col)).clicked();
                        });
                    });
                    if clicked {
                        self.selected = if picked { None } else { Some(e.key) };
                    }
                }
            });
            ui.separator();
            self.story_anchor_ui(ui, profile.as_ref().map(|p| p.console).unwrap_or_default());
            ui.separator();
            self.view_options_ui(ui);
            ui.separator();
            egui::CollapsingHeader::new("Input").default_open(true).show(ui, |ui| {
                if let (Some((tex, size)), Some(p)) = (self.preview_texture(ctx), &profile) {
                    let c = p.crop;
                    let wdt = ui.available_width();
                    let avail = Rect::from_min_size(ui.cursor().min, Vec2::new(wdt, wdt * c.h() as f32 / c.w().max(1) as f32));
                    ui.allocate_rect(avail, Sense::hover());
                    let uv = Rect::from_min_max(
                        Pos2::new(c.x0 as f32 / size[0] as f32, c.y0 as f32 / size[1] as f32),
                        Pos2::new(c.x1 as f32 / size[0] as f32, c.y1 as f32 / size[1] as f32),
                    );
                    ui.painter().image(tex.id(), avail, uv, Color32::WHITE);
                }
            });
            ui.checkbox(&mut self.show_log, "Show the log");
          });
        });

        if self.show_log {
            egui::Panel::bottom("log").resizable(true).default_size(150.0).show(ui, |ui| {
                egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                    for l in self.engine.shared.log.lock().unwrap().iter() {
                        ui.label(RichText::new(l).monospace().size(12.0));
                    }
                });
            });
        }

        egui::CentralPanel::default().show(ui, |ui| {
            let shown = match self.selected {
                Some(k) => entries.iter().find(|e| e.key == k).cloned(),
                None => entries.iter().rev().find(|e| e.layout_seed.is_some()).cloned(),
            };
            match shown {
                None => {
                    ui.vertical_centered(|ui| {
                        ui.add_space(ui.available_height() * 0.35);
                        ui.label(RichText::new("Enter a cave: its layout shows here.").size(20.0).weak());
                        ui.label(RichText::new(format!("Browser Source for OBS: {}", self.overlay.url())).weak());
                    });
                }
                Some(e) => {
                    self.entry_header(ui, &e);
                    match self.layout_texture(ctx, &e) {
                        Some((tex, size)) => {
                            let avail = Rect::from_min_size(ui.cursor().min, ui.available_size());
                            ui.allocate_rect(avail, Sense::hover());
                            ui.painter().image(tex.id(), fit(avail, size), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                        }
                        None if e.layout_seed.is_some() && e.render_error.is_none() => {
                            ui.label("drawing…");
                        }
                        None => {}
                    }
                }
            }
        });
    }
}

const SUGGEST_URL: &str = "https://jhawk4.github.io/pikmin2-layout-ledger/suggest.html";
const VIDEO_EXT: [&str; 8] = ["mp4", "mkv", "mov", "webm", "avi", "flv", "ts", "m4v"];

/// Level-select cursor moves, spelled out: "DDR" is "move D D R".
fn moves(scroll: &str) -> String {
    if scroll.is_empty() {
        "already on it".to_string()
    } else {
        format!("move {}", scroll.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" "))
    }
}

fn have_ffmpeg() -> bool {
    static HAVE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *HAVE.get_or_init(|| {
        let mut c = std::process::Command::new(std::env::var("P2LIVE_FFMPEG").unwrap_or_else(|_| "ffmpeg".into()));
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.creation_flags(0x0800_0000);
        }
        c.arg("-version").stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|s| s.success())
    })
}

/// A setting on two lines: its name, then the control (the pane is narrow).
fn labelled(ui: &mut egui::Ui, text: &str, w: impl egui::Widget) -> egui::Response {
    ui.label(text);
    ui.add(w)
}

fn clock(s: f64) -> String {
    let s = s.max(0.0) as u64;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

impl App {
    /// A video source's controls: where it is, jumping back and ahead, and the speed.
    fn video_bar(&mut self, ui: &mut egui::Ui, status: &crate::engine::Status) {
        let Some(pos) = status.video_pos else { return };
        let len = status.video_len.max(1.0);
        ui.horizontal(|ui| {
            let mut seek: Option<f64> = None;
            let paused = status.video_paused;
            if ui.small_button(if paused { "▶" } else { "⏸" }).on_hover_text(if paused { "Play" } else { "Pause" }).clicked() {
                self.engine.send(Cmd::VideoPause(!paused));
            }
            for (label, d, tip) in [("⏮", f64::NEG_INFINITY, "From the start"), ("−5 m", -300.0, "Back 5 minutes"), ("−30 s", -30.0, "Back 30 seconds"), ("+30 s", 30.0, "Ahead 30 seconds"), ("+5 m", 300.0, "Ahead 5 minutes")] {
                if ui.small_button(label).on_hover_text(tip).clicked() {
                    seek = Some((pos + d).clamp(0.0, len - 1.0));
                }
            }
            let mut v = self.seek_drag.unwrap_or(pos);
            ui.spacing_mut().slider_width = (ui.available_width() - 390.0).max(120.0);
            let r = ui.add(egui::Slider::new(&mut v, 0.0..=len).show_value(false));
            if r.dragged() || r.changed() {
                self.seek_drag = Some(v);
            }
            if self.seek_drag.is_some() && !r.dragged() {
                seek = self.seek_drag.take();
            }
            ui.label(RichText::new(format!("{} / {}", clock(self.seek_drag.unwrap_or(pos)), clock(len))).monospace());
            let mut speed = status.video_speed;
            let name = |s: u32| match s {
                0 => "max".to_string(),
                s => format!("{}×", s / 100),
            };
            ui.label("Speed");
            egui::ComboBox::from_id_salt("vspeed")
                .selected_text(name(speed))
                .width(60.0)
                .show_ui(ui, |ui| {
                    for s in [100, 200, 400, 800, 0] {
                        ui.selectable_value(&mut speed, s, name(s));
                    }
                })
                .response
                .on_hover_text("Faster than 1×: the video waits while each screen is read, so no seed is skipped. \"max\" reads a whole run as fast as the PC can.");
            if speed != status.video_speed {
                self.engine.send(Cmd::VideoSpeed(speed));
            }
            if status.video_ended {
                ui.colored_label(ACCENT, "end of the video");
            } else if paused {
                ui.colored_label(ACCENT, "paused");
            } else if status.opening {
                ui.spinner();
            }
            if let Some(s) = seek {
                self.engine.send(Cmd::VideoSeek(s));
            }
        });
    }

    /// How the layouts are drawn.
    fn view_options_ui(&mut self, ui: &mut egui::Ui) {
        let Some(i) = self.settings.active else { return };
        let mut view = self.settings.profiles[i].view.clone();
        ui.checkbox(&mut view.quick_glance, "Highlight key objects").on_hover_text("Coloured discs behind the pod, treasures, exits and hazards (CaveGen's QuickGlance)");
        ui.checkbox(&mut view.pretty, "Show real floor textures").on_hover_text("Draw the rooms as pictures of the in-game floor (CaveGen's Pretty) instead of plain shapes");
        if view != self.settings.profiles[i].view {
            self.settings.profiles[i].view = view.clone();
            self.save();
            self.engine.send(Cmd::View(view));
        }
    }

    fn story_anchor_ui(&mut self, ui: &mut egui::Ui, rng: Gen) {
        let anchor = *self.engine.shared.anchor.lock().unwrap();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new("Confirmed seed").strong());
            match anchor {
                Some(a) => {
                    ui.label(RichText::new(rng.hex(a)).monospace().color(GOOD));
                    if ui.small_button("clear").clicked() {
                        self.engine.send(Cmd::Anchor(None));
                    }
                }
                None => {
                    ui.label(RichText::new("none").weak());
                }
            }
        })
        .response
        .on_hover_text("A layout seed you know is correct. The next seeds are looked for just after it first, and it moves along with each sure seed.");
        ui.horizontal(|ui| {
            ui.add(egui::TextEdit::singleline(&mut self.anchor_text).hint_text("layout seed (hex)").desired_width(140.0).font(egui::TextStyle::Monospace));
            let parsed = rng.parse(&self.anchor_text);
            if ui.add_enabled(parsed.is_some(), egui::Button::new("Set")).on_hover_text("Confirm the seed typed in the box").on_disabled_hover_text("Type a seed (hex digits) in the box first").clicked() {
                self.engine.send(Cmd::Anchor(parsed));
                self.anchor_text.clear();
            }
        });
    }

    /// Challenge Mode: the level grid, the plan (levels, seeds, when to press A) and the layout.
    fn challenge_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, status: &crate::engine::Status) {
        let shared = self.engine.shared.clone();
        let ch = shared.ch.lock().unwrap().clone();
        let Some(pi) = self.settings.active else { return };
        let realtime = ch.mode.realtime();

        egui::Panel::right("levels").resizable(true).default_size(300.0).show(ui, |ui| {
          egui::ScrollArea::vertical().id_salt("chpane").show(ui, |ui| {
            ui.add_space(4.0);
            if !ch.rolls.is_empty() {
                egui::CollapsingHeader::new(format!("Results screens read ({})", ch.rolls.len())).default_open(false).show(ui, |ui| {
                    if ui.small_button("📋 Copy").clicked() {
                        let text: String = ch.rolls.iter().map(|(f, e, d)| format!("{f}\t{}\t{d}\n", e.map(|e| ch.rng.hex(e)).unwrap_or_else(|| "-".into()))).collect();
                        ctx.copy_text(text);
                    }
                    egui::ScrollArea::vertical().id_salt("rolls").max_height(140.0).stick_to_bottom(true).show(ui, |ui| {
                        for (i, (_, e, d)) in ch.rolls.iter().enumerate() {
                            ui.label(RichText::new(format!("{:>2}  {}  {d}", i + 1, e.map(|e| ch.rng.hex(e)).unwrap_or_else(|| "not read".into()))).monospace().size(12.0));
                        }
                    });
                });
            }
            ui.label(RichText::new(format!("Levels ({} played)", ch.run.played.len())).strong());
            ui.label(
                RichText::new(if realtime { "Click a level you have played (X). Shift-click: the menu cursor is there." } else { "Click: prefer (P), skip (I), no preference. Right-click: played (X). Shift-click: the menu cursor is there." })
                    .weak()
                    .size(12.0),
            );
            let mut manip = self.settings.profiles[pi].manip.clone();
            let mut run = ch.run.clone();
            egui::Grid::new("chgrid").spacing([4.0, 4.0]).show(ui, |ui| {
                for row in 0..6 {
                    for col in 0..5 {
                        let l = row * 5 + col + 1;
                        let played = run.played.contains(&l);
                        let (mark, color) = if played {
                            ("X", Color32::DARK_GRAY)
                        } else if !realtime && manip.levels_to_play.contains(&l) {
                            ("P", GOOD)
                        } else if !realtime && manip.levels_to_ignore.contains(&l) {
                            ("I", Color32::from_rgb(150, 90, 90))
                        } else {
                            ("·", Color32::LIGHT_GRAY)
                        };
                        let b = egui::Button::new(RichText::new(format!("{l:>2} {mark}")).monospace().color(color)).min_size(Vec2::new(50.0, 22.0));
                        let r = ui.add(b).on_hover_text(format!("CH{l} {}", crate::chengine::level_name(l)));
                        if r.clicked() && ui.input(|i| i.modifiers.shift) {
                            run.last = Some(l);
                        } else if r.clicked() {
                            if realtime || played {
                                if played {
                                    run.played.retain(|x| *x != l);
                                } else {
                                    run.played.push(l);
                                    run.last = Some(l);
                                }
                            } else if manip.levels_to_play.contains(&l) {
                                manip.levels_to_play.retain(|x| *x != l);
                                manip.levels_to_ignore.push(l);
                            } else if manip.levels_to_ignore.contains(&l) {
                                manip.levels_to_ignore.retain(|x| *x != l);
                            } else {
                                manip.levels_to_play.push(l);
                            }
                        }
                        if r.secondary_clicked() && !played {
                            run.played.push(l);
                            run.last = Some(l);
                        }
                    }
                    ui.end_row();
                }
            });
            if run.played != ch.run.played || run.last != ch.run.last {
                let mut s = shared.ch.lock().unwrap();
                s.run.played = run.played.clone();
                s.run.last = run.last;
                drop(s);
                self.replan_at = Some(Instant::now() + Duration::from_millis(300));
            }
            ui.separator();
            egui::CollapsingHeader::new("Seed-picking settings").default_open(false).show(ui, |ui| {
                ui.label(RichText::new("Hover a setting for what it does.").weak().size(12.0));
                let mut rows = manip.options_shown as u32;
                if labelled(ui, "options listed", egui::Slider::new(&mut rows, 1..=30)).on_hover_text("Rows in the options table, best first.\n1 shows just the best level and seed; more rows show the alternatives to pick from.").changed() {
                    manip.options_shown = rows as usize;
                }
                let mut pics = manip.layouts_shown as u32;
                if labelled(ui, "layouts drawn", egui::Slider::new(&mut pics, 1..=4)).on_hover_text("Layout pictures side by side: the picked option's first, then the next best.").changed() {
                    manip.layouts_shown = pics as usize;
                }
                if !realtime {
                    labelled(ui, "best % of layouts", egui::Slider::new(&mut manip.rank_threshold, 0.1..=20.0))
                        .on_hover_text("Score attack: only layouts ranked in the best this-many percent of the level's random layouts are offered.\nLower = pickier, and longer waits for a seed.");
                    labelled(ui, "seconds ahead", egui::Slider::new(&mut manip.max_wait_s, 10.0..=600.0))
                        .on_hover_text("Score attack: how long you are willing to wait on the level select.\nThe menu moves to a new seed about every 5 seconds, so 180 looks at about 36 seeds.");
                } else {
                    labelled(ui, "first level: seconds ahead", egui::Slider::new(&mut manip.first_level_wait_s, 10.0..=600.0))
                        .on_hover_text("Before the run's first level the clock is not running, so waiting is cheap: this many seconds of seeds are looked at.\nAfter that, only the next 5 seeds (about 25 s).");
                    labelled(ui, "first level: cost of waiting", egui::Slider::new(&mut manip.give_up_per_second_wait, 0.0..=1.0))
                        .on_hover_text("Seconds of layout time given up per second waited before the first level.\n0.03: waiting 100 s must find a layout 3 s faster. 1 treats the wait as run time.");
                    labelled(ui, "play swingy levels early", egui::Slider::new(&mut manip.give_up_per_second_vol, 0.0..=2.0))
                        .on_hover_text("Levels whose later floors vary a lot are worth playing early, while a reset is cheap.\nThis many seconds are given up per second of that variation (it fades to 0 by the run's end). 0 turns it off.");
                }
                labelled(ui, "seconds of delay", egui::Slider::new(&mut manip.seconds_of_delay, 0.0..=5.0))
                    .on_hover_text("The countdown starts from the \"Don't Save\" press, taken as this long before the last black frame of the fade after the results.\nIf you keep getting the seed BEFORE the target, lower it; AFTER the target, raise it.");
                labelled(ui, "frames per menu move", egui::Slider::new(&mut manip.frames_to_scroll_level, 5..=60))
                    .on_hover_text("How long one cursor move on the level select takes you, in frames (30 a second).\nOptions whose window would pass before you could scroll there are left out.");
                labelled(ui, "frames to react", egui::Slider::new(&mut manip.frames_to_select_level, 0..=180))
                    .on_hover_text("The least time from the level select appearing to an A press, in frames. Windows that end sooner are left out.");
                labelled(ui, "smallest window (frames)", egui::Slider::new(&mut manip.frames_needed_for_window, 1..=60))
                    .on_hover_text("Options whose A-press window is this short or shorter are left out as too hard to hit (10 frames = a third of a second).");
                ui.checkbox(&mut manip.detect_title_loops, "Detect title-screen loops (+4505)")
                    .on_hover_text("Left alone, the level select runs the title demo and comes back 4505 RNG draws later.\nWith no level entered, an even number of fades counts as such a loop and the plan is made again.\nTurn it off if plans change when they should not (a missed floor card can look like a loop).");
                ui.label("Special targets:").on_hover_text("Seeds you want whenever they come near, as CaveGen's lines: @CH18,151AC72B,195B5B5E\nThe nearest one ahead shows above the options, with the title loops it is away.");
                ui.add(egui::TextEdit::multiline(&mut manip.special_targets).hint_text("@CH18,151AC72B,195B5B5E").desired_rows(2).font(egui::TextStyle::Monospace));
                let mut far = manip.max_dist_to_consider as f64;
                if labelled(ui, "draws ahead at most", egui::Slider::new(&mut far, 1e3..=1e9).logarithmic(true)).on_hover_text("Special targets further ahead than this many RNG draws are not shown (a title loop is 4505 draws).").changed() {
                    manip.max_dist_to_consider = far as u64;
                }
                if realtime {
                ui.label("Splits, CH1..CH30 (m.ss):").on_hover_text("Your target time for each level, 30 numbers: 1.20 is 1 minute 20 seconds.\n\"vs splits\" compares the run's time with the summed splits of the levels played.");
                let mut text = self.splits_text.clone().unwrap_or_else(|| manip.splits.iter().map(|v| format!("{v:.2}")).collect::<Vec<_>>().join(","));
                let r = ui.add(egui::TextEdit::multiline(&mut text).desired_rows(2).font(egui::TextStyle::Monospace)).on_hover_text("30 times, CH1 to CH30, with commas between: 1.20 is 1 minute 20 seconds.");
                if r.changed() {
                    let v: Vec<f64> = text.split(',').filter_map(|x| x.trim().parse().ok()).collect();
                    if v.len() == 30 {
                        manip.splits = v;
                    }
                    self.splits_text = Some(text.clone());
                }
                if let Some(t) = &self.splits_text {
                    let n = t.split(',').filter(|x| x.trim().parse::<f64>().is_ok()).count();
                    if n != 30 {
                        ui.colored_label(WARN, format!("{n} of 30 times: not applied yet"));
                    }
                }
                if r.lost_focus() {
                    self.splits_text = None;
                }
                }
            });
            if manip != self.settings.profiles[pi].manip {
                self.settings.profiles[pi].manip = manip.clone();
                shared.ch.lock().unwrap().settings = manip;
                self.save();
                self.replan_at = Some(Instant::now() + Duration::from_millis(400));
            }
            // settings or played levels changed: pick again from the same results screen
            if let Some(at) = self.replan_at {
                if Instant::now() >= at {
                    self.replan_at = None;
                    if let Some(p) = &ch.plan {
                        let repaint: Arc<dyn Fn() + Send + Sync> = {
                            let ctx = ui.ctx().clone();
                            Arc::new(move || ctx.request_repaint())
                        };
                        crate::chengine::spawn_plan(&shared.ch, p.end_state, p.title_loops, &repaint);
                    }
                } else {
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                }
            }
            ui.separator();
            self.view_options_ui(ui);
            ui.separator();
            if let (Some((tex, size)), Some(p)) = (self.preview_texture(ctx), self.settings.profile()) {
                let c = p.crop;
                let wdt = ui.available_width();
                let avail = Rect::from_min_size(ui.cursor().min, Vec2::new(wdt, wdt * c.h() as f32 / c.w().max(1) as f32));
                ui.allocate_rect(avail, Sense::hover());
                let uv = Rect::from_min_max(
                    Pos2::new(c.x0 as f32 / size[0] as f32, c.y0 as f32 / size[1] as f32),
                    Pos2::new(c.x1 as f32 / size[0] as f32, c.y1 as f32 / size[1] as f32),
                );
                ui.painter().image(tex.id(), avail, uv, Color32::WHITE);
            }
            ui.checkbox(&mut self.show_log, "Show the log");
          });
        });

        egui::CentralPanel::default().show(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(ch.mode.label()).strong());
                if ch.rng == Gen::Switch {
                    ui.label(RichText::new("Switch").weak());
                }
                if let Some(r) = &ch.roll {
                    match r.end_state {
                        Some(e) => ui.label(RichText::new(format!("Seed after results: {}", ch.rng.hex(e))).monospace()),
                        None => ui.colored_label(WARN, "Could not read this results screen"),
                    };
                    if r.found_by_anchor {
                        ui.label(RichText::new(format!("found near the anchor (+{})", r.from_anchor.unwrap_or(0))).weak());
                    }
                    if let Some(p) = &ch.plan {
                        // the game took one random number more or fewer than expected: every
                        // seed of the plan moves with it
                        let mut step = 0i64;
                        if ui.small_button("◀ seed −1").on_hover_text("Layouts do not match what you got? Plan again from one random number earlier.").clicked() {
                            step = -1;
                        }
                        if ch.offset != 0 {
                            ui.label(RichText::new(format!("{:+}", ch.offset)).monospace().color(ACCENT)).on_hover_text("Random numbers away from the seed that was read");
                        }
                        if ui.small_button("seed +1 ▶").on_hover_text("Layouts do not match what you got? Plan again from one random number later.").clicked() {
                            step = 1;
                        }
                        if ch.offset != 0 && ui.small_button("reset").on_hover_text("Back to the seed that was read").clicked() {
                            step = -ch.offset;
                        }
                        if step != 0 {
                            let repaint: Arc<dyn Fn() + Send + Sync> = {
                                let ctx = ui.ctx().clone();
                                Arc::new(move || ctx.request_repaint())
                            };
                            shared.ch.lock().unwrap().offset += step;
                            crate::chengine::spawn_plan(&shared.ch, p.rng.next(p.end_state, step), p.title_loops, &repaint);
                        }
                    }
                    if r.note != "ok" {
                        ui.colored_label(WARN, &r.note);
                    }
                }
                if ch.on_results {
                    ui.colored_label(ACCENT, "• results screen");
                }
                if let Some(b) = &ch.busy {
                    ui.colored_label(ACCENT, b);
                }
                if let Some(e) = &ch.error {
                    ui.colored_label(WARN, e);
                }
            });
            self.challenge_status_ui(ui, &ch, status);
            let Some(plan) = ch.plan.clone() else {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.3);
                    ui.label(RichText::new("Finish a challenge level: the plan for the next one shows here when its results screen's score stops rolling.").size(18.0).weak());
                    ui.add_space(8.0);
                    ui.label(RichText::new("Mash A through the results screen as you normally do: the reader was made on runs that do.").weak());
                    ui.label(RichText::new("If screens are not read, set OBS's output to 30 fps (it was tested at 30) and check the game picture in Setup.").weak());
                });
                return;
            };
            if plan.greedy() {
                ui.colored_label(WARN, "No times table for this category: levels are ranked by this layout alone.");
            }
            if let Some(sp) = &plan.special {
                let e = ch.frame0.map(|f0| (status.idx.saturating_sub(f0)) as f64 / status.fps.max(1.0) * 30.0);
                let mut t = format!("Special target: CH{} {}  {}  {} draws ahead ({} title loops + {})", sp.level, crate::chengine::level_name(sp.level), plan.rng.hex(sp.seed), sp.dist, sp.dist / 4505, sp.dist % 4505);
                if sp.window > 0 {
                    let start = (sp.target_frame - sp.window / 2) as f64;
                    match e {
                        Some(e) => t += &format!(", press A in {:.1} s (window {:.1} s)", ((start - e) / 30.0).max(0.0), sp.window as f64 / 30.0),
                        None => t += &format!(", A at {:.1} s (window {:.1} s)", start / 30.0, sp.window as f64 / 30.0),
                    }
                }
                ui.colored_label(ACCENT, t);
            }
            if plan.options.is_empty() {
                ui.colored_label(WARN, "Nothing good enough in reach. Wait for the next results screen, or loosen the seed-picking settings (best % of layouts, seconds ahead).");
                return;
            }
            let mut sel = ch.selected.min(plan.options.len() - 1);
            let fps = status.fps.max(1.0);
            // game frames since frame 0 ("Don't Save"); None until the fade to the level select
            let elapsed = ch.frame0.map(|f0| (status.idx.saturating_sub(f0)) as f64 / fps * 30.0);
            let countdown = |o: &crate::manip::Option_| -> (Option<f64>, Option<f64>) {
                match elapsed {
                    None => (None, None),
                    Some(e) => {
                        let start = (o.target_frame - o.window / 2) as f64;
                        let t = (start - e) / 30.0;
                        (Some(t), Some((o.window as f64 + (start - e)) / 30.0))
                    }
                }
            };
            // the picked option's window passed: go on to the best one still in reach
            if countdown(&plan.options[sel]).1.is_some_and(|w| w <= 0.0) {
                if let Some(i) = (0..plan.options.len()).find(|&i| countdown(&plan.options[i]).1.is_some_and(|w| w > 0.5)) {
                    sel = i;
                    shared.ch.lock().unwrap().selected = i;
                }
            }
            {
                let o = &plan.options[sel];
                let (t, w) = countdown(o);
                let big = match (t, w) {
                    (None, _) => format!("CH{} {}: {}  ·  the countdown starts at the level select", o.level, crate::chengine::level_name(o.level), moves(&o.scroll)),
                    (Some(t), _) if t > 0.0 => format!("CH{} {}: {}, press A in {t:.1} s", o.level, crate::chengine::level_name(o.level), moves(&o.scroll)),
                    (Some(_), Some(w)) if w > 0.0 => format!("CH{}: PRESS A NOW  ({w:.1} s left)", o.level),
                    _ => format!("CH{}: missed (nothing later in reach)", o.level),
                };
                let col = match (t, w) {
                    (Some(t), Some(w)) if t <= 0.0 && w > 0.0 => GOOD,
                    (Some(t), _) if t <= 3.0 && t > 0.0 => ACCENT,
                    _ => Color32::LIGHT_GRAY,
                };
                ui.label(RichText::new(big).size(24.0).strong().color(col));
                if t.is_some_and(|t| t > -10.0) {
                    ctx.request_repaint_after(Duration::from_millis(50));
                }
            }
            let rows = ch.settings.options_shown.clamp(1, plan.options.len());
            let pics = ch.settings.layouts_shown.clamp(1, 4).min(plan.options.len());
            {
                // the picked option's numbers, in words
                let o = &plan.options[sel];
                let mut line = format!("seed {}  ·  {} menu advance{}  ·  layout in the best {:.1}%  ·  {:+.0} vs the level's average", plan.rng.hex(o.seed), o.advances, if o.advances == 1 { "" } else { "s" }, o.rank, o.delta);
                if !realtime {
                    line = format!("seed {}  ·  {} menu advance{}  ·  layout in the best {:.1}%", plan.rng.hex(o.seed), o.advances, if o.advances == 1 { "" } else { "s" }, o.rank);
                }
                if o.no_key {
                    line += "  ·  NO KEY on this floor";
                }
                ui.label(RichText::new(line).monospace());
            }
            let mut pick = None;
            if rows > 1 {
                ui.add_space(2.0);
                egui::ScrollArea::vertical().id_salt("opts").max_height((ui.available_height() * 0.32).max(60.0)).show(ui, |ui| {
                    egui::Grid::new("options").striped(true).spacing([14.0, 3.0]).show(ui, |ui| {
                        for (h, tip) in [
                            ("#", "Best first; click a row to pick it"),
                            ("level", ""),
                            ("moves", "Cursor moves from the last level: U, D, L, R"),
                            ("A in", "Seconds until its window opens"),
                            ("window", "Seconds the window stays open"),
                            ("seed", ""),
                            ("adv", "Menu advances waited for"),
                            ("rank", "Where the layout ranks among the level's random layouts (0% = best)"),
                            ("Δ", "Against the level's average (full-game modes) or its best 5% (score attack); lower is better"),
                        ] {
                            let r = ui.label(RichText::new(h).weak());
                            if !tip.is_empty() {
                                r.on_hover_text(tip);
                            }
                        }
                        ui.end_row();
                        for (i, o) in plan.options.iter().take(rows).enumerate() {
                            let (t, w) = countdown(o);
                            let txt = |s: String| RichText::new(s).monospace();
                            if ui.selectable_label(i == sel, txt(format!("{}", i + 1))).clicked() {
                                pick = Some(i);
                            }
                            if ui.selectable_label(i == sel, txt(format!("CH{} {}", o.level, crate::chengine::level_name(o.level)))).clicked() {
                                pick = Some(i);
                            }
                            ui.label(txt(o.scroll.clone()));
                            ui.label(txt(match t {
                                Some(t) => format!("{:.1}", t.max(0.0)),
                                None => format!("{:.1}", (o.target_frame - o.window / 2) as f64 / 30.0),
                            }));
                            ui.label(txt(match (t, w) {
                                (Some(t), Some(w)) if t <= 0.0 => format!("{:.1}", w.max(0.0)),
                                _ => format!("{:.1}", o.window as f64 / 30.0),
                            }));
                            ui.label(txt(plan.rng.hex(o.seed)));
                            ui.label(txt(format!("{}", o.advances)));
                            ui.label(txt(format!("{:.1}%", o.rank)));
                            ui.label(txt(if o.no_key { format!("{:.0} no key", o.delta) } else { format!("{:.0}", o.delta) }));
                            ui.end_row();
                        }
                    });
                });
            }
            ui.add_space(4.0);
            // the layouts: the picked option's, then the next best ones
            let mut shown: Vec<usize> = vec![sel];
            shown.extend((0..plan.options.len()).filter(|i| *i != sel).take(pics - 1));
            let want: Vec<(usize, u64)> = shown.iter().map(|&i| (plan.options[i].level, plan.options[i].seed)).collect();
            let entries = shared.entries.lock().unwrap().clone();
            let find = |w: &(usize, u64)| entries.iter().find(|e| e.cave == format!("CH{}", w.0) && e.layout_seed == Some(w.1)).cloned();
            if entries.len() != want.len() || want.iter().any(|w| find(w).is_none()) {
                self.engine.send(Cmd::ChShow(want.clone()));
            }
            let area = Rect::from_min_size(ui.cursor().min, ui.available_size());
            ui.allocate_rect(area, Sense::hover());
            let cell_w = area.width() / pics as f32;
            for (k, (&i, w)) in shown.iter().zip(&want).enumerate() {
                let cell = Rect::from_min_size(Pos2::new(area.min.x + k as f32 * cell_w, area.min.y), Vec2::new(cell_w - 6.0, area.height()));
                let o = &plan.options[i];
                let caption = format!("{}. CH{} {}  {}", i + 1, o.level, crate::chengine::level_name(o.level), plan.rng.hex(o.seed));
                if pics > 1 {
                    ui.painter().text(cell.min, egui::Align2::LEFT_TOP, caption, egui::FontId::proportional(14.0), if i == sel { ACCENT } else { Color32::LIGHT_GRAY });
                }
                let pic = if pics > 1 { Rect::from_min_max(Pos2::new(cell.min.x, cell.min.y + 20.0), cell.max) } else { cell };
                match find(w) {
                    Some(e) => match self.layout_texture(ctx, &e) {
                        Some((tex, size)) => {
                            ui.painter().image(tex.id(), fit(pic, size), Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
                        }
                        None => {
                            ui.painter().text(pic.min, egui::Align2::LEFT_TOP, e.render_error.clone().unwrap_or_else(|| "drawing…".into()), egui::FontId::proportional(14.0), Color32::GRAY);
                        }
                    },
                    None => {
                        ui.painter().text(pic.min, egui::Align2::LEFT_TOP, "drawing…", egui::FontId::proportional(14.0), Color32::GRAY);
                    }
                }
            }
            if let Some(i) = pick {
                shared.ch.lock().unwrap().selected = i;
            }
        });
        if self.show_log {
            egui::Panel::bottom("chlog").resizable(true).default_size(120.0).show(ui, |ui| {
                egui::ScrollArea::vertical().stick_to_bottom(true).show(ui, |ui| {
                    for l in self.engine.shared.log.lock().unwrap().iter() {
                        ui.label(RichText::new(l).monospace().size(12.0));
                    }
                });
            });
        }
    }
}

impl App {
    /// Challenge Mode: the anchor / a seed typed in, title loops, level enters and the run's
    /// time against the splits.
    fn challenge_status_ui(&mut self, ui: &mut egui::Ui, ch: &crate::chengine::ChState, status: &crate::engine::Status) {
        let shared = self.engine.shared.clone();
        let repaint: Arc<dyn Fn() + Send + Sync> = {
            let ctx = ui.ctx().clone();
            Arc::new(move || ctx.request_repaint())
        };
        ui.horizontal_wrapped(|ui| {
            match ch.last_end.or(ch.anchor) {
                Some(a) => {
                    ui.label(RichText::new(if ch.anchor.is_some() { format!("confirmed seed {}", ch.rng.hex(a)) } else { format!("last seed read {}", ch.rng.hex(a)) }).monospace().weak())
                        .on_hover_text("The next roll is searched near this state, so a roll with few readable digits still gives its seed.");
                }
                None => {
                    ui.label(RichText::new("no seed yet").weak());
                }
            }
            ui.add(egui::TextEdit::singleline(&mut self.anchor_text).hint_text("seed (hex)").desired_width(150.0).font(egui::TextStyle::Monospace));
            let parsed = ch.rng.parse(&self.anchor_text);
            if ui
                .add_enabled(parsed.is_some(), egui::Button::new("Confirm seed"))
                .on_hover_text("A seed you know is correct: the next results screens are looked for near it.")
                .on_disabled_hover_text("Type a seed (hex digits) in the box first")
                .clicked()
            {
                let mut s = shared.ch.lock().unwrap();
                s.anchor = parsed;
                s.last_end = parsed;
                drop(s);
                self.anchor_text.clear();
            }
            if ui
                .add_enabled(parsed.is_some(), egui::Button::new("Use as current seed"))
                .on_hover_text("Pick levels as if the last results screen had ended on this seed. For when a results screen could not be read.")
                .on_disabled_hover_text("Type a seed (hex digits) in the box first")
                .clicked()
            {
                if let Some(e) = parsed {
                    {
                        let mut s = shared.ch.lock().unwrap();
                        s.anchor = Some(e);
                        s.last_end = Some(e);
                        // timed from the next fade to the level select
                        s.frame0 = None;
                        s.want_fade = true;
                    }
                    crate::chengine::spawn_plan(&shared.ch, e, 0, &repaint);
                    self.anchor_text.clear();
                }
            }
            if (ch.anchor.is_some() || ch.last_end.is_some()) && ui.small_button("Clear").clicked() {
                let mut s = shared.ch.lock().unwrap();
                s.anchor = None;
                s.last_end = None;
            }
            ui.separator();
            if ui
                .add_enabled(ch.plan.is_some(), egui::Button::new("Title screen played (+1)"))
                .on_hover_text("The game ran its title demo and came back (4505 random numbers later): pick again from there. The countdown restarts at the next fade.")
                .on_disabled_hover_text("Needs a results screen read first")
                .clicked()
            {
                let mut s = shared.ch.lock().unwrap();
                let g = s.rng;
                let m = s.menu_state(status.idx).map(|m| m.0).or_else(|| s.plan.as_ref().map(|p| p.start()));
                let loops = s.title_loops + 1;
                s.frame0 = None;
                s.want_fade = true;
                drop(s);
                if let Some(m) = m {
                    crate::chengine::spawn_plan(&shared.ch, g.next(m, crate::manip::TITLE_LOOP - crate::manip::ROLL_TO_MENU), loops, &repaint);
                }
            }
        });
        ui.horizontal_wrapped(|ui| {
            let last = ch.run.last.unwrap_or(8);
            ui.label(RichText::new(format!("Menu cursor on CH{last} {}", crate::chengine::level_name(last))).weak().size(12.0))
                .on_hover_text("Where the level select's cursor is: the moves shown start from here. Shift-click a level in the grid to change it.");
            if ch.title_loops > 0 {
                ui.label(RichText::new(format!("title screens played: {}", ch.title_loops)).weak().size(12.0));
            }
            if let Some((elapsed, delta)) = ch.delta(status.idx).filter(|_| ch.mode.realtime()) {
                let (m, sec) = ((elapsed / 60.0) as u64, elapsed % 60.0);
                ui.label(RichText::new(format!("run {m}:{sec:04.1}")).monospace());
                ui.label(RichText::new(format!("{delta:+.0} s vs splits")).monospace().color(if delta <= 0.0 { GOOD } else { WARN }))
                    .on_hover_text("Time since the run's first level enter, against the summed splits of the levels played.");
            }
        });
    }
}

fn step_category(ui: &mut egui::Ui, w: &mut Wizard) {
    ui.label(RichText::new("What are you running?").size(18.0));
    ui.add_space(6.0);
    for c in Category::ALL {
        ui.radio_value(&mut w.category, c, RichText::new(c.label()).size(16.0));
    }
    if w.category.challenge().is_some() {
        ui.label(
            RichText::new("Challenge Mode reads the score roll on each results screen and lists the levels and seeds to aim for, with when to press A. Menu timing is CaveGen's (30 fps).")
                .weak(),
        );
    }
    ui.add_space(12.0);
    ui.label(RichText::new("Console").size(16.0));
    for g in [Gen::Gc, Gen::Switch] {
        ui.radio_value(&mut w.console, g, g.label());
    }
    if w.console == Gen::Switch {
        ui.label(RichText::new("Pikmin 2 HD uses another random number generator (musl's, 64-bit seeds). Layouts follow CaveGen3's Switch mode; menu timing is assumed the same as GameCube's.").weak());
    }
    ui.add_space(12.0);
    ui.label(RichText::new("Game language").size(16.0));
    for l in Language::ALL {
        ui.radio_value(&mut w.language, l, l.label());
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.label("Profile name");
        ui.text_edit_singleline(&mut w.name);
    });
}

/// The app's icon: the Stupendous Lens.
fn icon() -> Option<egui::IconData> {
    let img = decode_png(include_bytes!("../assets/icon.png"))?;
    Some(egui::IconData { rgba: img.as_raw().to_vec(), width: img.size[0] as u32, height: img.size[1] as u32 })
}

/// A Japanese font from the system, after egui's own (which have no kana or kanji): cave names
/// in Japanese, and the Japanese interface.
fn add_japanese_font(ctx: &egui::Context) {
    const FILES: [&str; 12] = [
        "C:\\Windows\\Fonts\\YuGothM.ttc",
        "C:\\Windows\\Fonts\\meiryo.ttc",
        "C:\\Windows\\Fonts\\msgothic.ttc",
        "/System/Library/Fonts/ヒラギノ角ゴシック W4.ttc",
        "/System/Library/Fonts/Hiragino Sans GB.ttc",
        "/System/Library/Fonts/Supplemental/Arial Unicode.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/google-noto-cjk/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/truetype/noto/NotoSansCJK-Regular.ttc",
        "/usr/share/fonts/opentype/ipafont-gothic/ipag.ttf",
        "/usr/share/fonts/truetype/fonts-japanese-gothic.ttf",
    ];
    let Some(bytes) = FILES.iter().find_map(|f| std::fs::read(f).ok()) else { return };
    let mut fonts = egui::FontDefinitions::default();
    fonts.font_data.insert("japanese".into(), Arc::new(egui::FontData::from_owned(bytes)));
    for family in [egui::FontFamily::Proportional, egui::FontFamily::Monospace] {
        fonts.families.entry(family).or_default().push("japanese".into());
    }
    ctx.set_fonts(fonts);
}

pub fn run() -> eframe::Result {
    let mut viewport = egui::ViewportBuilder::default().with_title("Layout Lens").with_inner_size([1100.0, 720.0]).with_min_inner_size([760.0, 480.0]);
    if let Some(i) = icon() {
        viewport = viewport.with_icon(Arc::new(i));
    }
    let opts = eframe::NativeOptions { viewport, ..Default::default() };
    eframe::run_native(
        "Layout Lens",
        opts,
        Box::new(|cc| {
            add_japanese_font(&cc.egui_ctx);
            Ok(Box::new(App::new(cc)))
        }),
    )
}

#[allow(dead_code)]
fn _assert_send() {
    fn is_send<T: Send>() {}
    is_send::<Arc<crate::engine::Shared>>();
}
