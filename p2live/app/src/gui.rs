//! The window: a four-step setup wizard, then the main view (the layout and the run so far).

use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{self, Color32, ColorImage, Pos2, Rect, RichText, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Vec2};

use crate::capture::{cameras, Crop, SourceSpec};
use crate::engine::{Cmd, DetectCfg, Engine, Entry};
use crate::i18n::{self, tr, trf, UiLang};
use crate::rng::Gen;
use crate::settings::{Category, Language, LayoutView, Profile, Settings};

const ACCENT: Color32 = Color32::from_rgb(255, 200, 60);
const GOOD: Color32 = Color32::from_rgb(120, 220, 120);
const WARN: Color32 = Color32::from_rgb(255, 170, 70);

pub struct App {
    engine: Engine,
    settings: Settings,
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
    /// the interface's language (applies at once)
    ui_lang: UiLang,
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
        let mut app = App { engine, settings, screen: Screen::Main, preview: None, layout: Default::default(), selected: None, toast: None, show_log: false, saved_hint: None, seek_drag: None, replan_at: None, splits_text: None, confirm_delete: false };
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
            // a new profile starts in the language in use
            ui_lang: p.map(|p| p.ui_lang).unwrap_or_else(i18n::get),
            name: p.map(|p| p.name.clone()).unwrap_or_default(),
            editing,
            drag: None,
            seen_screens: 0,
        }
    }

    fn start_profile(&mut self, p: &Profile) {
        i18n::set(p.ui_lang);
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
            Err(e) => self.toast(trf!("could not save the settings: {e}", "設定を保存できませんでした: {e}")),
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
        // the interface's language: the setup's choice while it is open, else the profile's
        i18n::set(match &wizard {
            Some(w) => w.ui_lang,
            None => self.settings.profile().map(|p| p.ui_lang).unwrap_or_else(i18n::get),
        });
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
        // the settings are saved: end now. Waiting for the engine's threads to wind down can
        // hang (a camera driver that does not answer, a decode under way); ffmpeg ends on its
        // own when its pipe closes.
        std::process::exit(0);
    }
}

impl App {
    // ---------------------------------------------------------------------------------------
    // the wizard

    /// Returns true when finished (or cancelled).
    fn wizard_ui(&mut self, ui: &mut egui::Ui, ctx: &egui::Context, w: &mut Wizard) -> bool {
        let steps: [&str; 4] = [tr!("Input", "入力"), tr!("Game picture", "ゲーム画面"), tr!("Category", "カテゴリー"), tr!("Check", "確認")];
        let mut done = false;
        egui::Panel::top("steps").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(tr!("Setup", "セットアップ"));
                ui.add_space(20.0);
                for (i, s) in steps.iter().enumerate() {
                    let text = RichText::new(format!("{}. {s}", i + 1)).size(15.0);
                    ui.label(if i == w.step { text.strong().color(ACCENT) } else if i < w.step { text.color(GOOD) } else { text.weak() });
                    if i + 1 < steps.len() {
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
                if w.step > 0 && ui.button(tr!("‹ Back", "‹ 戻る")).clicked() {
                    w.step -= 1;
                    if w.step < 3 {
                        self.engine.send(Cmd::Detect(None));
                    }
                }
                if self.settings.profile().is_some() && ui.button(tr!("Cancel", "キャンセル")).clicked() {
                    if let Some(p) = self.settings.profile().cloned() {
                        self.engine.send(Cmd::FindFeed(false));
                        self.start_profile(&p);
                    }
                    done = true;
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let (label, ok) = match w.step {
                        0 => (tr!("Next ›", "次へ ›"), receiving),
                        1 => (tr!("Next ›", "次へ ›"), w.crop.is_some()),
                        2 => (tr!("Next ›", "次へ ›"), true),
                        _ => (tr!("Finish", "完了"), true),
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
                                0 => tr!("waiting for frames from the input…", "入力からの映像を待っています…"),
                                _ => tr!("waiting for the game picture…", "ゲーム画面の検出を待っています…"),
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
        // the interface's language comes first: it applies at once
        ui.horizontal(|ui| {
            ui.label(RichText::new("Language / 言語").strong());
            for l in UiLang::ALL {
                ui.radio_value(&mut w.ui_lang, l, l.label());
            }
            if w.ui_lang == UiLang::Ja && !i18n::ja_font() {
                ui.colored_label(WARN, "No Japanese font was found on this system. / このシステムに日本語フォントが見つかりません。");
            }
        });
        ui.add_space(6.0);
        ui.label(RichText::new(tr!("Where does the game picture come from?", "ゲームの映像はどこから取り込みますか？")).size(18.0));
        ui.add_space(4.0);
        ui.label(tr!(
            "In OBS, click Start Virtual Camera (in Controls). The OBS Virtual Camera then shows here like a webcam. A capture card works too, when OBS is not using it.",
            "OBS の「コントロール」で「仮想カメラ開始」を押してください。OBS の仮想カメラが Web カメラのようにここに表示されます。OBS が使用中でなければ、キャプチャーボードも使えます。"
        ));
        ui.add_space(8.0);
        let mut pick: Option<SourceSpec> = None;
        ui.horizontal(|ui| {
            ui.vertical(|ui| {
                ui.set_width(330.0);
                for c in &w.cameras {
                    let spec = SourceSpec::Camera { name: c.clone() };
                    let label = if c.to_lowercase().contains("obs virtual camera") { trf!("{c}  (recommended)", "{c}  （おすすめ）") } else { c.clone() };
                    if ui.radio(!w.video_picked && w.source.as_ref() == Some(&spec), label).clicked() {
                        w.video_picked = false;
                        pick = Some(spec);
                    }
                }
                if w.cameras.is_empty() {
                    ui.colored_label(WARN, tr!("No cameras found. Start the OBS Virtual Camera, then Refresh.", "カメラが見つかりません。OBS の仮想カメラを開始してから「更新」を押してください。"));
                }
                if ui.button(tr!("⟳ Refresh", "⟳ 更新")).clicked() {
                    w.cameras = cameras();
                }
                ui.add_space(10.0);
                let mut play = false;
                let mut focus_path = false;
                if ui.radio(w.video_picked, tr!("A video file or a YouTube link (a recorded run)", "動画ファイルまたは YouTube のリンク（録画）")).clicked() {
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
                    let r = ui.add(egui::TextEdit::singleline(&mut w.video_path).hint_text(tr!("C:\\path\\to\\run.mp4 or https://youtu.be/…", "C:\\path\\to\\run.mp4 または https://youtu.be/…")).desired_width(240.0));
                    if focus_path {
                        r.request_focus();
                    }
                    if ui.button(tr!("Browse…", "参照…")).clicked() {
                        if let Some(p) = rfd::FileDialog::new().add_filter(tr!("Video", "動画"), &VIDEO_EXT).pick_file() {
                            w.video_path = p.to_string_lossy().to_string();
                            w.video_picked = true;
                            play = true;
                        }
                    }
                    if ui.button(tr!("Play", "再生")).clicked() || (r.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter))) {
                        w.video_picked = true;
                        play = true;
                    }
                });
                if w.video_picked && w.video_path.trim().is_empty() {
                    ui.label(RichText::new(tr!("Browse, drop a file on this window, or paste a path or a YouTube link.", "「参照」で選ぶか、ファイルをこのウィンドウにドロップするか、パスや YouTube のリンクを貼り付けてください。")).weak());
                }
                if w.video_picked && !have_ffmpeg() {
                    ui.colored_label(
                        WARN,
                        tr!(
                            "ffmpeg was not found. Videos need it: install it (in a terminal: winget install Gyan.FFmpeg), then start Layout Lens again.",
                            "ffmpeg が見つかりません。動画の読み込みに必要です。インストールしてから（ターミナルで: winget install Gyan.FFmpeg）、Layout Lens を起動し直してください。"
                        ),
                    );
                    if ui.small_button(tr!("Copy the install command", "インストール用コマンドをコピー")).clicked() {
                        ctx.copy_text("winget install Gyan.FFmpeg".into());
                    }
                } else if w.video_picked {
                    ui.label(RichText::new(tr!("Links also need yt-dlp (winget install yt-dlp.yt-dlp).", "リンクには yt-dlp も必要です（winget install yt-dlp.yt-dlp）。")).weak().size(12.0));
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
                        ui.colored_label(GOOD, trf!("✔ {}×{}, {:.0} frames a second", "✔ {}×{}、毎秒 {:.0} フレーム", status.w, status.h, status.received_fps));
                    }
                    (None, false) if status.opening => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            let link = matches!(&w.source, Some(SourceSpec::Video { path }) if crate::capture::is_link(path));
                            ui.label(if link {
                                tr!("Downloading the video… (a minute or two for a long run; kept for next time)", "動画をダウンロード中…（長い動画は 1〜2 分かかります。次回からは保存済みのものを使います）")
                            } else {
                                tr!("Opening… (a camera can take a few seconds; pick another input if it never answers)", "開いています…（カメラは数秒かかることがあります。反応がなければ別の入力を選んでください）")
                            });
                        });
                    }
                    (None, false) if w.source.is_some() => {
                        ui.label(tr!(
                            "Open, but no frames yet. The OBS Virtual Camera sends nothing until it is started in OBS; a camera another program is using sends nothing either.",
                            "開きましたが、まだ映像が届いていません。OBS の仮想カメラは OBS 側で開始するまで何も送りません。他のソフトが使用中のカメラも同じです。"
                        ));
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
        ui.label(RichText::new(tr!("Where is the game in the picture?", "映像のどこがゲーム画面ですか？")).size(18.0));
        ui.horizontal_wrapped(|ui| {
            if w.crop_edited {
                ui.label(tr!("Drag the corners or the box to fit the game picture exactly (no borders, no timer).", "角や枠をドラッグして、ゲーム画面にぴったり合わせてください（余白やタイマーを含めない）。"));
            } else if found.is_some() {
                ui.colored_label(GOOD, trf!("✔ Found from what moves on screen ({samples} samples). Play for a bit and it gets more exact; drag to adjust.", "✔ 画面内の動きから検出しました（{samples} サンプル）。少しプレイすると精度が上がります。ドラッグで調整できます。"));
            } else {
                ui.label(trf!("Play the game for a few seconds: the part that moves is the game ({samples} samples)…", "数秒間ゲームをプレイしてください。動いている部分をゲーム画面として検出します（{samples} サンプル）…"));
            }
        });
        ui.horizontal(|ui| {
            if ui.button(tr!("Use the whole picture", "映像全体を使う")).clicked() {
                w.crop = Some(Crop::full(w.frame_size.0, w.frame_size.1));
                w.crop_edited = true;
            }
            if ui.button(tr!("Detect again", "もう一度検出")).clicked() {
                w.crop_edited = false;
                w.crop = None;
                self.engine.send(Cmd::FindFeed(true));
            }
            if let Some(c) = w.crop {
                ui.label(RichText::new(format!("x {}–{}, y {}–{}  ({}×{})", c.x0, c.x1, c.y0, c.y1, c.w(), c.h())).weak());
            }
        });
        let Some((tex, size)) = self.preview_texture(ctx) else {
            ui.label(tr!("No picture from the input.", "入力から映像が届いていません。"));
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
            ui.label(RichText::new(tr!("Finish any challenge level", "チャレンジモードのステージを 1 つクリアしてください")).size(18.0));
            ui.label(tr!(
                "When the results screen's score digits stop rolling, the RNG state read from them shows here. You can also finish now and check later.",
                "結果画面のスコアの数字が止まると、そこから読み取った乱数の状態がここに表示されます。今は完了して、あとで確認することもできます。"
            ));
            ui.add_space(8.0);
            let ch = self.engine.shared.ch.lock().unwrap().clone();
            if ch.on_results {
                ui.colored_label(ACCENT, RichText::new(tr!("• results screen, reading the roll…", "• 結果画面：スコアの回転を読み取り中…")).size(16.0));
            } else if let Some(b) = &ch.busy {
                ui.colored_label(ACCENT, RichText::new(b).size(16.0));
            } else if let Some(r) = &ch.roll {
                match r.end_state {
                    Some(e) => ui.colored_label(GOOD, RichText::new(trf!("✔ roll read: RNG 0x{e:08X} ({})", "✔ 読み取り成功：乱数 0x{e:08X}（{}）", r.note)).size(16.0)),
                    None => ui.colored_label(WARN, RichText::new(trf!("results screen seen, roll not read: {}", "結果画面は検出しましたが、読み取れませんでした: {}", r.note)).size(16.0)),
                };
            } else {
                ui.colored_label(Color32::GRAY, RichText::new(tr!("waiting for a results screen…", "結果画面を待っています…")).size(16.0));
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
        ui.label(RichText::new(tr!("Enter any cave", "どれかの洞窟に入ってください")).size(18.0));
        ui.label(tr!(
            "Go into a cave (or load a save in front of one). When the cave's name falls in, the seed and layout show here. You can also finish now and check later.",
            "洞窟に入ってください（洞窟の前のセーブをロードしても構いません）。洞窟名が落ちてくると、シードと地形がここに表示されます。今は完了して、あとで確認することもできます。"
        ));
        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let read = self.engine.shared.current();
            let (txt, col) = if status.on_entry_screen {
                (tr!("• cave name on screen, reading…", "• 洞窟名を読み取り中…").to_string(), ACCENT)
            } else if let Some(e) = &read {
                (trf!("✔ Read {}: seed {}", "✔ {} を読み取りました：シード {}", e.title(), e.seed_text()), GOOD)
            } else if status.screens > 0 {
                (
                    tr!(
                        "Saw a cave name but could not read a seed. Check the game picture (step 2), and the console and game language (step 3).",
                        "洞窟名は検出しましたが、シードを読み取れませんでした。ゲーム画面の範囲（手順 2）と、本体・ゲームの言語（手順 3）を確認してください。"
                    )
                    .to_string(),
                    WARN,
                )
            } else {
                (tr!("waiting for a cave name screen…", "洞窟名の画面を待っています…").to_string(), Color32::GRAY)
            };
            ui.colored_label(col, RichText::new(txt).size(16.0));
            if status.received_fps == 0.0 {
                ui.colored_label(WARN, tr!("no frames from the input", "入力から映像が届いていません"));
            }
        });
        w.seen_screens = status.screens;
        ui.add_space(6.0);
        ui.columns(2, |cols| {
            cols[0].label(RichText::new(tr!("What the detector sees", "検出に使っている映像")).weak());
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
            ui_lang: w.ui_lang,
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
            self.toast(trf!("Saved profile \"{}\"; the video starts again from its beginning", "プロファイル「{}」を保存しました。動画は最初から再生し直します", p.name));
        } else {
            self.toast(trf!("Saved profile \"{}\"", "プロファイル「{}」を保存しました", p.name));
        }
    }

    // ---------------------------------------------------------------------------------------
    // the main view

    /// The judge's verdict on a story entry: (% of random layouts it beats, seconds against the
    /// median one).
    fn luck(&self, e: &Entry) -> Option<(f64, f64)> {
        let kind = self.settings.profile()?.category.judge();
        crate::luck::luck(&e.sublevel_id()?, kind, e.score?)
    }

    fn entry_header(&self, ui: &mut egui::Ui, e: &Entry) {
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(e.title()).size(24.0).strong());
            let sure = e.confidence == "high" || e.chained;
            ui.label(RichText::new(e.seed_text()).monospace().size(20.0).color(if sure { GOOD } else { WARN }));
            ui.label(RichText::new(confidence_line(e)).weak());
            if let Some((pct, d)) = self.luck(e) {
                ui.label(RichText::new(trf!("better than {pct:.0}% of layouts", "地形の {pct:.0}% より良い")).color(if pct >= 50.0 { GOOD } else { WARN }))
                    .on_hover_text(tr!("Where CaveGen's judge puts this layout among 1000 random layouts of the sublevel", "CaveGen の評価で、この階層のランダムな地形 1000 個の中でのこの地形の位置です"));
                ui.label(RichText::new(trf!("{:+.1} s vs the median", "中央値比 {:+.1} 秒", d)).monospace().color(if d <= 0.0 { GOOD } else { WARN }))
                    .on_hover_text(tr!("Time this layout should save (−) or lose (+) against the median random layout, by CaveGen's judge", "CaveGen の評価で、中央値のランダムな地形と比べて縮まる（−）または失う（+）見込みの時間です"));
            }
            if let Some(seed) = e.layout_seed {
                if !e.cave.starts_with("CH") {
                    // an extra (or missing) frame advance: the layouts of the RNG states next to this one
                    if ui.small_button("◀").on_hover_text(tr!("The layout one RNG state earlier", "乱数を 1 つ前に戻した地形")).clicked() {
                        self.engine.send(Cmd::Nudge(e.key, -1));
                    }
                    if e.nudge != 0 {
                        ui.label(RichText::new(format!("{:+}", e.nudge)).monospace().color(ACCENT)).on_hover_text(tr!("RNG states away from the seed that was read", "読み取ったシードから乱数をずらした数"));
                    }
                    if ui.small_button("▶").on_hover_text(tr!("The layout one RNG state later", "乱数を 1 つ先に進めた地形")).clicked() {
                        self.engine.send(Cmd::Nudge(e.key, 1));
                    }
                    if e.nudge != 0 && ui.small_button(tr!("reset", "元に戻す")).clicked() {
                        self.engine.send(Cmd::Nudge(e.key, -e.nudge));
                    }
                    let is_anchor = *self.engine.shared.anchor.lock().unwrap() == Some(seed);
                    if !is_anchor
                        && ui
                            .small_button(tr!("✔ This layout is correct", "✔ この地形で合っている"))
                            .on_hover_text(tr!("Confirm this seed. The next sublevels are then found faster and more reliably, starting from it.", "このシードを確定します。以降の階層は、ここを起点に、より速く確実に見つかります。"))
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
                    .selected_text(names.get(active).cloned().unwrap_or_else(|| tr!("no profile", "プロファイルなし").into()))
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
                if ui.button(tr!("Setup…", "セットアップ…")).on_hover_text(tr!("Change the input, the game picture or the category", "入力、ゲーム画面の範囲、カテゴリーを変更します")).clicked() {
                    self.keep_hint();
                    self.screen = Screen::Wizard(self.new_wizard(self.settings.active));
                }
                if ui.button(tr!("New profile…", "新しいプロファイル…")).on_hover_text(tr!("Set up another input or category; this one is kept", "別の入力やカテゴリーを設定します。今のプロファイルは残ります")).clicked() {
                    self.keep_hint();
                    self.screen = Screen::Wizard(self.new_wizard(None));
                }
                if self.settings.profiles.len() > 1 {
                    if !self.confirm_delete {
                        if ui.button(tr!("Delete profile", "プロファイルを削除")).on_hover_text(tr!("Remove the profile picked on the left", "左で選択中のプロファイルを削除します")).clicked() {
                            self.confirm_delete = true;
                        }
                    } else {
                        ui.colored_label(WARN, tr!("Delete this profile?", "このプロファイルを削除しますか？"));
                        if ui.button(tr!("Yes, delete", "はい、削除する")).clicked() {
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
                        if ui.button(tr!("No", "いいえ")).clicked() {
                            self.confirm_delete = false;
                        }
                    }
                }
                if ui.button(tr!("Open video…", "動画を開く…")).on_hover_text(tr!("Read the seeds of a recorded run: a video file, or a YouTube link pasted in the setup's first step", "録画からシードを読み取ります。動画ファイルを選ぶか、セットアップの最初の手順で YouTube のリンクを貼り付けてください")).clicked() {
                    if let Some(path) = rfd::FileDialog::new().add_filter(tr!("Video", "動画"), &VIDEO_EXT).pick_file() {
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
                if ui.button(tr!("New run", "新しいラン"))
                    .on_hover_text(tr!(
                        "Start over: clears this run's sublevels (in Challenge Mode: the levels played, the seeds read and the clock). The next seed is not linked to the last one.",
                        "最初からやり直します。このランの階層を消去します（チャレンジモードでは、プレイ済みステージ、読み取ったシード、タイマーも）。次のシードは直前のシードと関連付けられません。"
                    )).clicked() {
                    self.engine.send(Cmd::NewRun);
                    self.selected = None;
                }
                ui.hyperlink_to(tr!("Suggestion box", "ご意見箱"), SUGGEST_URL).on_hover_text(tr!("Ideas and problems: a short form on the Layout Ledger site", "要望や不具合の報告はこちら（Layout Ledger サイトの短いフォーム、英語）"));
            });
            ui.horizontal_wrapped(|ui| {
                if let Some(e) = &status.error {
                    let input = status.source.clone().unwrap_or_else(|| tr!("no input", "入力なし").into());
                    ui.colored_label(WARN, format!("{input}: {e}"));
                }
                if let Some(p) = &profile {
                    if status.w > 0 && (status.w, status.h) != p.frame_size {
                        ui.colored_label(WARN, trf!("the input is {}×{} but was {}×{} at setup: run Setup again", "入力は {}×{} ですが、セットアップ時は {}×{} でした。セットアップをやり直してください", status.w, status.h, p.frame_size.0, p.frame_size.1));
                    }
                    ui.label(RichText::new(format!("{} · {} · {}", p.category.label(), p.console.label(), if p.language == Language::Auto { tr!("any language", "ゲームの言語：自動").to_string() } else { p.language.label().to_string() })).weak());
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
                ui.label(RichText::new(tr!("This run", "このラン")).strong());
                if !entries.is_empty() && ui.small_button(tr!("📋 Copy seeds", "📋 シードをコピー")).on_hover_text(tr!("Every sublevel and its seed, one a line", "すべての階層とそのシードを 1 行ずつコピーします")).clicked() {
                    let text: String = entries.iter().map(|e| format!("{}\t{}\n", e.sublevel_id().unwrap_or_else(|| e.cave.clone()), e.seed_text())).collect();
                    ctx.copy_text(text);
                    self.toast(tr!("Copied the run's seeds", "このランのシードをコピーしました"));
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
                    ui.label(RichText::new(tr!("Sublevels show here as you enter them.", "階層に入ると、ここに表示されます。")).weak());
                }
                for e in &entries {
                    let sure = e.confidence == "high" || e.chained;
                    let col = if e.layout_seed.is_none() { Color32::GRAY } else if sure { Color32::LIGHT_GRAY } else { WARN };
                    let picked = self.selected == Some(e.key);
                    let mut clicked = false;
                    let luck = self.luck(e);
                    ui.horizontal(|ui| {
                        clicked |= ui.selectable_label(picked, RichText::new(e.title()).color(col)).clicked();
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            clicked |= ui.selectable_label(picked, RichText::new(e.seed_text()).monospace().size(if e.seed_text().len() > 8 { 11.0 } else { 13.0 }).color(col)).clicked();
                            if let Some((_, d)) = luck {
                                ui.label(RichText::new(format!("{d:+.1}")).monospace().size(11.0).color(if d <= 0.0 { GOOD } else { WARN }))
                                    .on_hover_text(tr!("Seconds against the median random layout (− saves time)", "中央値のランダムな地形との差（秒、− は短縮）"));
                            }
                        });
                    });
                    if clicked {
                        self.selected = if picked { None } else { Some(e.key) };
                    }
                }
            });
            let lucky: Vec<f64> = entries.iter().filter(|e| e.confidence == "high" || e.chained).filter_map(|e| self.luck(e)).map(|l| l.1).collect();
            if !lucky.is_empty() {
                let sum: f64 = lucky.iter().sum();
                ui.label(RichText::new(trf!("Layouts so far: {sum:+.1} s vs the median ({} sublevels)", "ここまでの地形：中央値比 {sum:+.1} 秒（{} 階層）", lucky.len())).monospace().color(if sum <= 0.0 { GOOD } else { WARN }))
                    .on_hover_text(tr!("The sure sublevels' times against median random layouts, added up", "確実な階層の、中央値のランダムな地形との差の合計です"));
            }
            ui.separator();
            self.story_anchor_ui(ui, profile.as_ref().map(|p| p.console).unwrap_or_default());
            ui.separator();
            self.view_options_ui(ui);
            ui.separator();
            egui::CollapsingHeader::new(tr!("Input", "入力")).id_salt("inputpane").default_open(true).show(ui, |ui| {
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
                self.activity_ui(ui, &status, None);
            });
            ui.checkbox(&mut self.show_log, tr!("Show the log", "ログを表示"));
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
                        ui.label(RichText::new(tr!("Enter a cave: its layout shows here.", "洞窟に入ると、その地形がここに表示されます。")).size(20.0).weak());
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
                            ui.label(tr!("drawing…", "描画中…"));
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

/// What an entry's seed rests on, as one phrase: the confidence, and whether it follows from the
/// previous seed or the confirmed one.
fn confidence_line(e: &Entry) -> String {
    let c = i18n::confidence(&e.confidence);
    match (e.chained, e.anchored) {
        (_, true) => trf!("{c}, found from the confirmed seed", "信頼度 {c}・確定シードから特定"),
        (true, false) => trf!("{c}, follows the previous seed", "信頼度 {c}・直前のシードから特定"),
        (false, false) => trf!("{c}", "信頼度 {c}"),
    }
}

/// Level-select cursor moves, spelled out: "DDR" is "move D D R".
fn moves(scroll: &str) -> String {
    if scroll.is_empty() {
        tr!("already on it", "カーソル移動なし").to_string()
    } else {
        trf!("move {}", "カーソル移動 {}", scroll.chars().map(|c| c.to_string()).collect::<Vec<_>>().join(" "))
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
            if ui.small_button(if paused { "▶" } else { "⏸" }).on_hover_text(if paused { tr!("Play", "再生") } else { tr!("Pause", "一時停止") }).clicked() {
                self.engine.send(Cmd::VideoPause(!paused));
            }
            for (label, d, tip) in [
                ("⏮", f64::NEG_INFINITY, tr!("From the start", "最初から")),
                (tr!("−5 m", "−5 分"), -300.0, tr!("Back 5 minutes", "5 分戻る")),
                (tr!("−30 s", "−30 秒"), -30.0, tr!("Back 30 seconds", "30 秒戻る")),
                (tr!("+30 s", "+30 秒"), 30.0, tr!("Ahead 30 seconds", "30 秒進む")),
                (tr!("+5 m", "+5 分"), 300.0, tr!("Ahead 5 minutes", "5 分進む")),
            ] {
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
                0 => tr!("max", "最速").to_string(),
                s => format!("{}×", s / 100),
            };
            ui.label(tr!("Speed", "速度"));
            egui::ComboBox::from_id_salt("vspeed")
                .selected_text(name(speed))
                .width(60.0)
                .show_ui(ui, |ui| {
                    for s in [100, 200, 400, 800, 0] {
                        ui.selectable_value(&mut speed, s, name(s));
                    }
                })
                .response
                .on_hover_text(tr!(
                    "Faster than 1×: the video waits while each screen is read, so no seed is skipped. \"max\" reads a whole run as fast as the PC can.",
                    "1× より速い場合：各画面の読み取りが終わるまで動画が待つので、シードを取りこぼしません。「最速」は PC の限界の速さでラン全体を読み取ります。"
                ));
            if speed != status.video_speed {
                self.engine.send(Cmd::VideoSpeed(speed));
            }
            if status.video_ended {
                ui.colored_label(ACCENT, tr!("end of the video", "動画の終わりです"));
            } else if paused {
                ui.colored_label(ACCENT, tr!("paused", "一時停止中"));
            } else if status.opening {
                ui.spinner();
            }
            if let Some(s) = seek {
                self.engine.send(Cmd::VideoSeek(s));
            }
        });
    }

    /// Under the input's picture: the input's state and what the detector is doing.
    fn activity_ui(&self, ui: &mut egui::Ui, status: &crate::engine::Status, ch: Option<&crate::chengine::ChState>) {
        let input = status.source.clone().unwrap_or_else(|| tr!("no input", "入力なし").into());
        let video = matches!(self.settings.profile().map(|p| &p.source), Some(SourceSpec::Video { .. }));
        if status.error.is_some() {
            ui.colored_label(WARN, trf!("• {input}: not working (see the top bar)", "• {input}：動作していません（上部を参照）"));
        } else if status.received_fps > 0.0 {
            ui.colored_label(GOOD, format!("• {input}  {}×{}  {:.0} fps", status.w, status.h, status.received_fps));
        } else if status.opening {
            ui.colored_label(ACCENT, trf!("• {input}: opening…", "• {input}：開いています…"));
        } else if video && status.video_ended {
            ui.colored_label(ACCENT, trf!("• {input}: end of the video", "• {input}：動画の終わりです"));
        } else if video {
            ui.colored_label(WARN, trf!("• {input}: no picture from the video", "• {input}：動画から映像が届いていません"));
        } else {
            ui.colored_label(WARN, trf!("• {input}: no picture. In OBS, click Start Virtual Camera", "• {input}：映像がありません。OBS で「仮想カメラ開始」を押してください"));
        }
        let size = 15.0;
        match ch {
            None => {
                if status.on_entry_screen {
                    ui.label(RichText::new(tr!("• reading the cave name…", "• 洞窟名を読み取り中…")).color(ACCENT).size(size));
                } else if status.received_fps > 0.0 {
                    ui.label(RichText::new(tr!("• watching for a cave's name", "• 洞窟名の表示を待っています")).weak().size(size));
                }
            }
            Some(ch) => {
                if let Some(b) = &ch.busy {
                    ui.label(RichText::new(format!("• {b}")).color(ACCENT).size(size));
                } else if ch.on_results {
                    ui.label(RichText::new(tr!("• results screen: waiting for the score to stop", "• 結果画面：スコアの回転が止まるのを待っています")).color(ACCENT).size(size));
                } else if ch.stale {
                    ui.label(RichText::new(tr!("• waiting for the next roll", "• 次のスコアの回転を待っています")).weak().size(size));
                } else if ch.plan.is_some() && ch.frame0.is_none() {
                    ui.label(RichText::new(tr!("• waiting for the fade to the level select", "• ステージ選択画面への暗転を待っています")).weak().size(size));
                } else if ch.plan.is_some() {
                    ui.label(RichText::new(tr!("• timing the level select", "• ステージ選択画面のタイミングを計測中")).weak().size(size));
                } else if status.received_fps > 0.0 {
                    ui.label(RichText::new(tr!("• watching for a results screen", "• 結果画面を待っています")).weak().size(size));
                }
                if let Some(e) = &ch.error {
                    ui.colored_label(WARN, e);
                }
            }
        }
    }

    /// How the layouts are drawn.
    fn view_options_ui(&mut self, ui: &mut egui::Ui) {
        let Some(i) = self.settings.active else { return };
        let mut view = self.settings.profiles[i].view.clone();
        ui.checkbox(&mut view.quick_glance, tr!("Highlight key objects", "重要なものを強調表示")).on_hover_text(tr!("Coloured discs behind the pod, treasures, exits and hazards (CaveGen's QuickGlance)", "ポッド、お宝、出口、危険物の後ろに色付きの円を表示します（CaveGen の QuickGlance）"));
        ui.checkbox(&mut view.pretty, tr!("Show real floor textures", "実際の床の見た目で表示")).on_hover_text(tr!("Draw the rooms as pictures of the in-game floor (CaveGen's Pretty) instead of plain shapes", "部屋を単純な図形ではなく、ゲーム内の床の画像で描画します（CaveGen の Pretty）"));
        if view != self.settings.profiles[i].view {
            self.settings.profiles[i].view = view.clone();
            self.save();
            self.engine.send(Cmd::View(view));
        }
    }

    fn story_anchor_ui(&mut self, ui: &mut egui::Ui, rng: Gen) {
        let anchor = *self.engine.shared.anchor.lock().unwrap();
        ui.horizontal_wrapped(|ui| {
            ui.label(RichText::new(tr!("Confirmed seed", "確定シード")).strong());
            match anchor {
                Some(a) => {
                    ui.label(RichText::new(rng.hex(a)).monospace().color(GOOD));
                    if ui.small_button(tr!("clear", "解除")).clicked() {
                        self.engine.send(Cmd::Anchor(None));
                    }
                }
                None => {
                    ui.label(RichText::new(tr!("none", "なし")).weak());
                }
            }
        })
        .response
        .on_hover_text(tr!(
            "A layout seed you know is correct (\"✔ This layout is correct\" above the layout). The next seeds are looked for just after it first, and it moves along with each sure seed.",
            "正しいと分かっている地形シードです（地形の上の「✔ この地形で合っている」で設定）。次のシードはまずその直後から探し、確実なシードが出るたびに確定シードも進みます。"
        ));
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
                egui::CollapsingHeader::new(trf!("Results screens read ({})", "読み取った結果画面（{}）", ch.rolls.len())).id_salt("rollspane").default_open(false).show(ui, |ui| {
                    if ui.small_button(tr!("📋 Copy", "📋 コピー")).clicked() {
                        let text: String = ch.rolls.iter().map(|(f, e, d)| format!("{f}\t{}\t{d}\n", e.map(|e| ch.rng.hex(e)).unwrap_or_else(|| "-".into()))).collect();
                        ctx.copy_text(text);
                    }
                    egui::ScrollArea::vertical().id_salt("rolls").max_height(140.0).stick_to_bottom(true).show(ui, |ui| {
                        for (i, (_, e, d)) in ch.rolls.iter().enumerate() {
                            ui.label(RichText::new(format!("{:>2}  {}  {d}", i + 1, e.map(|e| ch.rng.hex(e)).unwrap_or_else(|| tr!("not read", "読み取り不可").into()))).monospace().size(12.0));
                        }
                    });
                });
            }
            ui.label(RichText::new(trf!("Levels ({} played)", "ステージ（{} 個プレイ済み）", ch.run.played.len())).strong());
            ui.label(
                RichText::new(if realtime {
                    tr!("Click a level you have played (X). Shift-click: the menu cursor is there.", "プレイ済みのステージをクリック（X）。Shift+クリック：メニューのカーソル位置を指定。")
                } else {
                    tr!(
                        "Click: prefer (P), skip (I), no preference. Right-click: played (X). Shift-click: the menu cursor is there.",
                        "クリック：優先 (P) → 除外 (I) → 指定なし。右クリック：プレイ済み (X)。Shift+クリック：メニューのカーソル位置を指定。"
                    )
                })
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
            if !realtime {
                // score attack: how picky to be, level by level
                egui::CollapsingHeader::new(tr!("Best % per level", "ステージごとの上位 %")).id_salt("rankpane").default_open(false).show(ui, |ui| {
                    ui.label(
                        RichText::new(tr!(
                            "Only layouts in a level's best this-many percent are offered. Levels left at the default use \"best % of layouts\" in the settings below.",
                            "ステージごとに、上位この割合に入る地形だけを候補にします。既定のままのステージは、下の設定の「地形の上位 %」を使います。"
                        ))
                        .weak()
                        .size(12.0),
                    );
                    egui::Grid::new("rankgrid").spacing([6.0, 2.0]).striped(true).show(ui, |ui| {
                        for l in 1..=30 {
                            if manip.levels_to_ignore.contains(&l) {
                                continue;
                            }
                            let mut v = manip.rank_for(l);
                            let own = manip.rank_by_level.contains_key(&l);
                            ui.label(RichText::new(format!("CH{l} {}", crate::chengine::level_name(l))).color(if manip.levels_to_play.contains(&l) { GOOD } else { Color32::LIGHT_GRAY }));
                            let r = ui.add(egui::DragValue::new(&mut v).range(0.1..=100.0).speed(0.1).suffix("%").max_decimals(1));
                            if r.changed() {
                                manip.rank_by_level.insert(l, v);
                            }
                            if own {
                                if ui.small_button(tr!("default", "既定")).on_hover_text(tr!("Use the default again", "既定値に戻します")).clicked() {
                                    manip.rank_by_level.remove(&l);
                                }
                            } else {
                                ui.label("");
                            }
                            ui.end_row();
                        }
                    });
                });
            }
            if run.played != ch.run.played || run.last != ch.run.last {
                let mut s = shared.ch.lock().unwrap();
                s.run.played = run.played.clone();
                s.run.last = run.last;
                drop(s);
                self.replan_at = Some(Instant::now() + Duration::from_millis(300));
            }
            ui.separator();
            egui::CollapsingHeader::new(tr!("Seed-picking settings", "シード選びの設定")).id_salt("manippane").default_open(false).show(ui, |ui| {
                ui.label(RichText::new(tr!("Hover a setting for what it does.", "各設定にカーソルを合わせると説明が出ます。")).weak().size(12.0));
                let mut rows = manip.options_shown as u32;
                if !realtime && labelled(ui, tr!("options listed", "候補の表示数"), egui::Slider::new(&mut rows, 1..=30)).on_hover_text(tr!("Rows in the options table, best first.\n1 shows just the best level and seed; more rows show the alternatives to pick from.", "候補の表の行数です（良い順）。\n1 なら最良のステージとシードだけ、増やすと選べる代替候補も表示します。")).changed() {
                    manip.options_shown = rows as usize;
                }
                let mut pics = manip.layouts_shown as u32;
                if labelled(ui, tr!("layouts drawn", "地形の表示数"), egui::Slider::new(&mut pics, 1..=4)).on_hover_text(tr!("Layout pictures side by side: the picked option's first, then the next best.", "地形の画像を横に並べます。選択中の候補が先頭で、次に良い候補が続きます。")).changed() {
                    manip.layouts_shown = pics as usize;
                }
                if !realtime {
                    labelled(ui, tr!("best % of layouts", "地形の上位 %"), egui::Slider::new(&mut manip.rank_threshold, 0.1..=20.0)).on_hover_text(tr!(
                        "Score attack: only layouts ranked in the best this-many percent of the level's random layouts are offered.\nLower = pickier, and longer waits for a seed.",
                        "スコアアタック：そのステージのランダムな地形のうち、上位この割合に入る地形だけを候補にします。\n小さいほど厳選され、シード待ちが長くなります。"
                    ));
                    labelled(ui, tr!("seconds ahead", "先読みする秒数"), egui::Slider::new(&mut manip.max_wait_s, 10.0..=600.0)).on_hover_text(tr!(
                        "Score attack: how long you are willing to wait on the level select.\nThe menu moves to a new seed about every 5 seconds, so 180 looks at about 36 seeds.",
                        "スコアアタック：ステージ選択画面で待てる時間です。\nメニューは約 5 秒ごとに次のシードへ進むので、180 なら約 36 個のシードを調べます。"
                    ));
                } else {
                    labelled(ui, tr!("first level: seconds ahead", "最初のステージ：先読みする秒数"), egui::Slider::new(&mut manip.first_level_wait_s, 10.0..=600.0)).on_hover_text(tr!(
                        "Before the run's first level the clock is not running, so waiting is cheap: this many seconds of seeds are looked at.\nAfter that, only the next 5 seeds (about 25 s).",
                        "ランの最初のステージの前はタイマーが動いていないので、待っても損が小さいです。この秒数分のシードを調べます。\nそれ以降は次の 5 個（約 25 秒）だけです。"
                    ));
                    labelled(ui, tr!("first level: cost of waiting", "最初のステージ：待ち時間のコスト"), egui::Slider::new(&mut manip.give_up_per_second_wait, 0.0..=1.0)).on_hover_text(tr!(
                        "Seconds of layout time given up per second waited before the first level.\n0.03: waiting 100 s must find a layout 3 s faster. 1 treats the wait as run time.",
                        "最初のステージ前に 1 秒待つごとに、地形で何秒分の得を求めるかです。\n0.03：100 秒待つなら 3 秒速い地形が必要。1 は待ち時間をそのままランの時間として扱います。"
                    ));
                    labelled(ui, tr!("play swingy levels early", "ブレの大きいステージを先にプレイ"), egui::Slider::new(&mut manip.give_up_per_second_vol, 0.0..=2.0)).on_hover_text(tr!(
                        "Levels whose later floors vary a lot are worth playing early, while a reset is cheap.\nThis many seconds are given up per second of that variation (it fades to 0 by the run's end). 0 turns it off.",
                        "2 階以降のタイムのブレが大きいステージは、リセットの損が小さい序盤にプレイする価値があります。\nそのブレ 1 秒につき、この秒数分を譲ります（ランの終盤に向けて 0 に近づきます）。0 で無効。"
                    ));
                }
                labelled(ui, tr!("seconds of delay", "遅延（秒）"), egui::Slider::new(&mut manip.seconds_of_delay, 0.0..=5.0)).on_hover_text(tr!(
                    "The countdown starts from the \"Don't Save\" press, taken as this long before the last black frame of the fade after the results.\nIf you keep getting the seed BEFORE the target, lower it; AFTER the target, raise it.",
                    "カウントダウンは「セーブしない」を押した瞬間から始まります。その瞬間を、結果画面後の暗転の最後の黒いフレームからこの秒数だけ前と見なします。\n狙いより「前」のシードを引き続けるなら下げ、「後」なら上げてください。"
                ));
                labelled(ui, tr!("frames per menu move", "カーソル移動 1 回のフレーム数"), egui::Slider::new(&mut manip.frames_to_scroll_level, 5..=60)).on_hover_text(tr!(
                    "How long one cursor move on the level select takes you, in frames (30 a second).\nOptions whose window would pass before you could scroll there are left out.",
                    "ステージ選択画面でカーソルを 1 回動かすのにかかる時間（フレーム数、1 秒 = 30）。\nカーソルが届く前に猶予が終わる候補は除外します。"
                ));
                labelled(ui, tr!("frames to react", "反応に必要なフレーム数"), egui::Slider::new(&mut manip.frames_to_select_level, 0..=180))
                    .on_hover_text(tr!("The least time from the level select appearing to an A press, in frames. Windows that end sooner are left out.", "ステージ選択画面が出てから A を押すまでの最短時間（フレーム数）。それより早く終わる猶予の候補は除外します。"));
                labelled(ui, tr!("smallest window (frames)", "最小の猶予（フレーム数）"), egui::Slider::new(&mut manip.frames_needed_for_window, 1..=60))
                    .on_hover_text(tr!("Options whose A-press window is this short or shorter are left out as too hard to hit (10 frames = a third of a second).", "A を押す猶予がこれ以下の候補は、難しすぎるので除外します（10 フレーム = 1/3 秒）。"));
                ui.checkbox(&mut manip.detect_title_loops, tr!("Detect title-screen loops (+4505)", "タイトル画面のループを検出 (+4505)")).on_hover_text(tr!(
                    "Left alone, the level select runs the title demo and comes back 4505 RNG draws later.\nWith no level entered, an even number of fades counts as such a loop and the plan is made again.\nTurn it off if plans change when they should not (a missed floor card can look like a loop).",
                    "ステージ選択画面を放置するとタイトルデモが流れ、乱数が 4505 個進んで戻ってきます。\nステージに入らないまま暗転が偶数回あると、このループと見なして候補を作り直します。\n変わるはずのない場面で候補が変わるなら、オフにしてください（階層名の表示を見逃すとループに見えることがあります）。"
                ));
                ui.label(tr!("Special targets:", "特別に狙うシード:")).on_hover_text(tr!(
                    "Seeds you want whenever they come near, as CaveGen's lines: @CH18,151AC72B,195B5B5E\nThe nearest one ahead shows above the options, with the title loops it is away.",
                    "近くに来たら必ず狙いたいシードを、CaveGen と同じ書式で書きます: @CH18,151AC72B,195B5B5E\n先にある最も近いものを、タイトルループ何回分先かと合わせて候補の上に表示します。"
                ));
                ui.add(egui::TextEdit::multiline(&mut manip.special_targets).hint_text("@CH18,151AC72B,195B5B5E").desired_rows(2).font(egui::TextStyle::Monospace));
                let mut far = manip.max_dist_to_consider as f64;
                if labelled(ui, tr!("draws ahead at most", "何個先の乱数まで"), egui::Slider::new(&mut far, 1e3..=1e9).logarithmic(true)).on_hover_text(tr!("Special targets further ahead than this many RNG draws are not shown (a title loop is 4505 draws).", "乱数でこの個数より先にある特別なシードは表示しません（タイトルループ 1 回 = 4505 個）。")).changed() {
                    manip.max_dist_to_consider = far as u64;
                }
                if realtime {
                ui.label(tr!("Splits, CH1..CH30 (m.ss):", "区間タイム CH1〜CH30（分.秒）:")).on_hover_text(tr!(
                    "Your target time for each level, 30 numbers: 1.20 is 1 minute 20 seconds.\n\"vs splits\" compares the run's time with the summed splits of the levels played.",
                    "各ステージの目標タイムを 30 個入力します。1.20 は 1 分 20 秒です。\n「区間比」は、ランの経過時間とプレイ済みステージの区間タイムの合計を比べます。"
                ));
                let mut text = self.splits_text.clone().unwrap_or_else(|| manip.splits.iter().map(|v| format!("{v:.2}")).collect::<Vec<_>>().join(","));
                let r = ui.add(egui::TextEdit::multiline(&mut text).desired_rows(2).font(egui::TextStyle::Monospace)).on_hover_text(tr!("30 times, CH1 to CH30, with commas between: 1.20 is 1 minute 20 seconds.", "CH1 から CH30 までの 30 個のタイムをカンマ区切りで入力します。1.20 は 1 分 20 秒です。"));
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
                        ui.colored_label(WARN, trf!("{n} of 30 times: not applied yet", "30 個中 {n} 個：まだ反映されていません"));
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
                    if let Some(p) = ch.plan.as_ref().filter(|_| !ch.stale) {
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
            self.activity_ui(ui, status, Some(&ch));
            ui.checkbox(&mut self.show_log, tr!("Show the log", "ログを表示"));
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
                        Some(e) => ui.label(RichText::new(trf!("Seed after results: {}", "結果画面後のシード: {}", ch.rng.hex(e))).monospace()),
                        None => ui.colored_label(WARN, tr!("Could not read this results screen", "この結果画面は読み取れませんでした")),
                    };
                    if r.found_by_anchor {
                        ui.label(RichText::new(trf!("found near the anchor (+{})", "確定シードの近くで特定 (+{})", r.from_anchor.unwrap_or(0))).weak());
                    }
                    if let Some(p) = ch.plan.as_ref().filter(|_| !ch.stale) {
                        // the game took one random number more or fewer than expected: every
                        // seed of the plan moves with it
                        let mut step = 0i64;
                        if ui.small_button(tr!("◀ seed −1", "◀ シード −1")).on_hover_text(tr!("Layouts do not match what you got? Plan again from one random number earlier.", "実際の地形と合いませんか？乱数を 1 つ前に戻して候補を作り直します。")).clicked() {
                            step = -1;
                        }
                        if ch.offset != 0 {
                            ui.label(RichText::new(format!("{:+}", ch.offset)).monospace().color(ACCENT)).on_hover_text(tr!("Random numbers away from the seed that was read", "読み取ったシードから乱数をずらした数"));
                        }
                        if ui.small_button(tr!("seed +1 ▶", "シード +1 ▶")).on_hover_text(tr!("Layouts do not match what you got? Plan again from one random number later.", "実際の地形と合いませんか？乱数を 1 つ先に進めて候補を作り直します。")).clicked() {
                            step = 1;
                        }
                        if ch.offset != 0 && ui.small_button(tr!("reset", "元に戻す")).on_hover_text(tr!("Back to the seed that was read", "読み取ったシードに戻します")).clicked() {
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
            });
            self.challenge_status_ui(ui, &ch, status);
            let Some(plan) = ch.plan.clone() else {
                ui.vertical_centered(|ui| {
                    ui.add_space(ui.available_height() * 0.3);
                    ui.label(RichText::new(tr!("Finish a challenge level: the plan for the next one shows here when its results screen's score stops rolling.", "チャレンジモードのステージをクリアしてください。結果画面のスコアの回転が止まると、次のステージの候補がここに表示されます。")).size(18.0).weak());
                    ui.add_space(8.0);
                    ui.label(RichText::new(tr!("Mash A through the results screen as you normally do: the reader was made on runs that do.", "結果画面ではいつも通り A を連打してください。読み取りは A 連打のランをもとに作られています。")).weak());
                    ui.label(RichText::new(tr!("If screens are not read, set OBS's output to 30 fps (it was tested at 30) and check the game picture in Setup.", "画面が読み取られない場合は、OBS の出力を 30 fps にして（30 fps で動作確認済み）、セットアップでゲーム画面の範囲を確認してください。")).weak());
                });
                return;
            };
            if plan.greedy() {
                ui.colored_label(WARN, tr!("No times table for this category: levels are ranked by this layout alone.", "このカテゴリーにはタイム表がありません。ステージは今回の地形だけで順位付けされます。"));
            }
            if let Some(sp) = &plan.special {
                let e = ch.frame0.map(|f0| (status.idx.saturating_sub(f0)) as f64 / status.fps.max(1.0) * 30.0);
                let (name, seed, loops, rest) = (crate::chengine::level_name(sp.level), plan.rng.hex(sp.seed), sp.dist / 4505, sp.dist % 4505);
                let head = trf!("Special target: CH{} {name}  {seed}  {} draws ahead ({loops} title loops + {rest})", "特別なシード: CH{} {name}  {seed}  乱数 {} 個先（タイトルループ {loops} 回 + {rest}）", sp.level, sp.dist);
                let t = if sp.window > 0 {
                    let start = (sp.target_frame - sp.window / 2) as f64;
                    let win = sp.window as f64 / 30.0;
                    match e {
                        Some(e) => {
                            let wait = ((start - e) / 30.0).max(0.0);
                            trf!("{head}, press A in {wait:.1} s (window {win:.1} s)", "{head}、あと {wait:.1} 秒で A（猶予 {win:.1} 秒）")
                        }
                        None => {
                            let at = start / 30.0;
                            trf!("{head}, A at {at:.1} s (window {win:.1} s)", "{head}、{at:.1} 秒で A（猶予 {win:.1} 秒）")
                        }
                    }
                } else {
                    head
                };
                ui.colored_label(ACCENT, t);
            }
            if plan.options.is_empty() {
                ui.colored_label(
                    WARN,
                    tr!(
                        "Nothing good enough in reach. Wait for the next results screen, or loosen the seed-picking settings (best % of layouts, seconds ahead).",
                        "届く範囲に条件を満たす候補がありません。次の結果画面を待つか、シード選びの設定（地形の上位 %、先読みする秒数）をゆるめてください。"
                    ),
                );
                return;
            }
            // the full-game modes (key, cmat, 700k): the one level to play, or 5 to choose from
            // before the first level; score attack: as many as the settings say
            let rows = if realtime { if ch.run.played.is_empty() && ch.run_start.is_none() { 5 } else { 1 } } else { ch.settings.options_shown }.clamp(1, plan.options.len());
            let sel = ch.selected.min(plan.options.len() - 1);
            let fps = status.fps.max(1.0);
            // game frames since frame 0 ("Don't Save"); None until the fade to the level select
            let elapsed = ch.frame0.filter(|_| !ch.stale).map(|f0| (status.idx.saturating_sub(f0)) as f64 / fps * 30.0);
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
            let mut pick = None;
            // the level being played: the best option unless the runner says otherwise (it is
            // taken as played at the next results screen)
            let pickable = if realtime { rows } else { plan.options.len() };
            let levels = {
                let mut v: Vec<usize> = plan.options[..pickable].iter().map(|o| o.level).collect();
                v.dedup();
                v.len()
            };
            if !ch.stale && levels > 1 {
            ui.horizontal(|ui| {
                ui.label(tr!("Playing:", "プレイ中:"));
                let name = |i: usize| {
                    let o = &plan.options[i];
                    let best = if i == 0 { tr!("  (best)", "（最良）") } else { "" };
                    format!("CH{} {}{best}", o.level, crate::chengine::level_name(o.level))
                };
                egui::ComboBox::from_id_salt("playing")
                    .selected_text(name(sel))
                    .show_ui(ui, |ui| {
                        // each level once, at its best option, best first
                        let mut seen = Vec::new();
                        for i in 0..pickable {
                            let l = plan.options[i].level;
                            if seen.contains(&l) {
                                continue;
                            }
                            seen.push(l);
                            if ui.selectable_label(i == sel, name(i)).clicked() {
                                pick = Some(i);
                            }
                        }
                    })
                    .response
                    .on_hover_text(tr!(
                        "The level you are going to play. The best one is picked; choose another if you go elsewhere, and its seed, timing and layout show instead.",
                        "これからプレイするステージです。最良のものが選ばれています。別のステージに行く場合は選び直すと、そのシード、タイミング、地形が表示されます。"
                    ));
                if ch.chosen && sel != 0 && ui.small_button(tr!("back to the best", "最良に戻す")).clicked() {
                    pick = Some(0);
                }
            });
            }
            {
                let o = &plan.options[sel];
                let (t, w) = countdown(o);
                let big = match (t, w) {
                    _ if ch.stale => trf!("CH{} {}: played  ·  waiting for the next roll", "CH{} {}：プレイ済み  ·  次のスコアの回転を待っています", o.level, crate::chengine::level_name(o.level)),
                    (None, _) => trf!("CH{} {}: {}  ·  the countdown starts at the level select", "CH{} {}：{}  ·  カウントダウンはステージ選択画面から始まります", o.level, crate::chengine::level_name(o.level), moves(&o.scroll)),
                    (Some(t), _) if t > 0.0 => trf!("CH{} {}: {}, press A in {t:.1} s", "CH{} {}：{}、あと {t:.1} 秒で A", o.level, crate::chengine::level_name(o.level), moves(&o.scroll)),
                    (Some(_), Some(w)) if w > 0.0 => trf!("CH{}: PRESS A NOW  ({w:.1} s left)", "CH{}：今すぐ A！（残り {w:.1} 秒）", o.level),
                    _ => trf!("CH{}: missed (nothing later in reach)", "CH{}：逃しました（届く範囲に次の候補なし）", o.level),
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
            let pics = ch.settings.layouts_shown.clamp(1, 4).min(if realtime { rows } else { plan.options.len() });
            {
                // the picked option's numbers, in words
                let o = &plan.options[sel];
let (seed, adv, rank, delta) = (plan.rng.hex(o.seed), o.advances, o.rank, o.delta);
                let mut line = match (realtime, adv == 1) {
                    (true, true) => trf!("seed {seed}  ·  {adv} menu advance  ·  layout in the best {rank:.1}%  ·  {delta:+.0} vs the level's average", "シード {seed}  ·  メニュー送り {adv} 回  ·  地形は上位 {rank:.1}%  ·  ステージ平均比 {delta:+.0}"),
                    (true, false) => trf!("seed {seed}  ·  {adv} menu advances  ·  layout in the best {rank:.1}%  ·  {delta:+.0} vs the level's average", "シード {seed}  ·  メニュー送り {adv} 回  ·  地形は上位 {rank:.1}%  ·  ステージ平均比 {delta:+.0}"),
                    (false, true) => trf!("seed {seed}  ·  {adv} menu advance  ·  layout in the best {rank:.1}%", "シード {seed}  ·  メニュー送り {adv} 回  ·  地形は上位 {rank:.1}%"),
                    (false, false) => trf!("seed {seed}  ·  {adv} menu advances  ·  layout in the best {rank:.1}%", "シード {seed}  ·  メニュー送り {adv} 回  ·  地形は上位 {rank:.1}%"),
                };
                if o.no_key {
                    line += tr!("  ·  NO KEY on this floor", "  ·  この階には鍵がありません");
                }
                ui.label(RichText::new(line).monospace());
            }
            if rows > 1 {
                ui.add_space(2.0);
                egui::ScrollArea::vertical().id_salt("opts").max_height((ui.available_height() * 0.32).max(60.0)).show(ui, |ui| {
                    egui::Grid::new("options").striped(true).spacing([14.0, 3.0]).show(ui, |ui| {
                        for (h, tip) in [
                            ("#", tr!("Best first; click a row to pick it", "良い順です。行をクリックすると選択します")),
                            (tr!("level", "ステージ"), ""),
                            (tr!("moves", "移動"), tr!("Cursor moves from the last level: U, D, L, R", "直前のステージからのカーソル移動：U（上）、D（下）、L（左）、R（右）")),
                            (tr!("A in", "A まで"), tr!("Seconds until its window opens", "猶予が始まるまでの秒数")),
                            (tr!("window", "猶予"), tr!("Seconds the window stays open", "猶予が続く秒数")),
                            (tr!("seed", "シード"), ""),
                            (tr!("adv", "送り"), tr!("Menu advances waited for", "待つメニュー送りの回数")),
                            (tr!("rank", "順位"), tr!("Where the layout ranks among the level's random layouts (0% = best)", "そのステージのランダムな地形の中での順位（0% = 最良）")),
                            ("Δ", tr!("Against the level's average (full-game modes) or its best 5% (score attack); lower is better", "ステージ平均との差（全ステージ系）または上位 5% との差（スコアアタック）。低いほど良い")),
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
                            ui.label(txt(if o.no_key { trf!("{:.0} no key", "{:.0} 鍵なし", o.delta) } else { format!("{:.0}", o.delta) }));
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
                            ui.painter().text(pic.min, egui::Align2::LEFT_TOP, e.render_error.clone().unwrap_or_else(|| tr!("drawing…", "描画中…").into()), egui::FontId::proportional(14.0), Color32::GRAY);
                        }
                    },
                    None => {
                        ui.painter().text(pic.min, egui::Align2::LEFT_TOP, tr!("drawing…", "描画中…"), egui::FontId::proportional(14.0), Color32::GRAY);
                    }
                }
            }
            if let Some(i) = pick {
                let mut s = shared.ch.lock().unwrap();
                s.selected = i;
                s.chosen = i != 0;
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
                    ui.label(RichText::new(if ch.anchor.is_some() { trf!("confirmed seed {}", "確定シード {}", ch.rng.hex(a)) } else { trf!("last seed read {}", "最後に読み取ったシード {}", ch.rng.hex(a)) }).monospace().weak())
                        .on_hover_text(tr!("The next roll is searched near this state, so a roll with few readable digits still gives its seed.", "次の結果画面はこの状態の近くから探すので、読み取れる数字が少なくてもシードを特定できます。"));
                }
                None => {
                    ui.label(RichText::new(tr!("no seed yet", "シードはまだありません")).weak());
                }
            }
            if (ch.anchor.is_some() || ch.last_end.is_some()) && ui.small_button(tr!("Clear", "解除")).clicked() {
                let mut s = shared.ch.lock().unwrap();
                s.anchor = None;
                s.last_end = None;
            }
            ui.separator();
            if ui
                .add_enabled(ch.plan.is_some() && !ch.stale, egui::Button::new(tr!("Title screen played (+1)", "タイトル画面を経由 (+1)")))
                .on_hover_text(tr!("The game ran its title demo and came back (4505 random numbers later): pick again from there. The countdown restarts at the next fade.", "ゲームがタイトルデモを流して戻ってきました（乱数 4505 個分）。そこから候補を作り直します。カウントダウンは次の暗転からやり直しです。"))
                .on_disabled_hover_text(tr!("Needs a results screen read first", "先に結果画面を読み取る必要があります"))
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
            ui.label(RichText::new(trf!("Menu cursor on CH{last} {}", "メニューのカーソル位置：CH{last} {}", crate::chengine::level_name(last))).weak().size(12.0))
                .on_hover_text(tr!("Where the level select's cursor is: the moves shown start from here. Shift-click a level in the grid to change it.", "ステージ選択画面のカーソル位置です。表示されるカーソル移動はここが起点です。右の一覧でステージを Shift+クリックすると変更できます。"));
            if ch.title_loops > 0 {
                ui.label(RichText::new(trf!("title screens played: {}", "タイトル画面の経由回数: {}", ch.title_loops)).weak().size(12.0));
            }
            if let Some((elapsed, delta)) = ch.delta(status.idx).filter(|_| ch.mode.realtime()) {
                let (m, sec) = ((elapsed / 60.0) as u64, elapsed % 60.0);
                ui.label(RichText::new(trf!("run {m}:{sec:04.1}", "ラン {m}:{sec:04.1}")).monospace());
                ui.label(RichText::new(trf!("{delta:+.0} s vs splits", "区間比 {delta:+.0} 秒")).monospace().color(if delta <= 0.0 { GOOD } else { WARN }))
                    .on_hover_text(tr!("Time since the run's first level enter, against the summed splits of the levels played.", "ランで最初のステージに入ってからの経過時間と、プレイ済みステージの区間タイムの合計との差です。"));
            }
        });
    }
}

fn step_category(ui: &mut egui::Ui, w: &mut Wizard) {
    ui.label(RichText::new(tr!("What are you running?", "どのカテゴリーを走りますか？")).size(18.0));
    ui.add_space(6.0);
    for c in Category::ALL {
        ui.radio_value(&mut w.category, c, RichText::new(c.label()).size(16.0));
    }
    if w.category.challenge().is_some() {
        ui.label(
            RichText::new(tr!(
                "Challenge Mode reads the score roll on each results screen and lists the levels and seeds to aim for, with when to press A. Menu timing is CaveGen's (30 fps).",
                "チャレンジモードでは、結果画面ごとにスコアの回転を読み取り、狙うステージとシード、A を押すタイミングを表示します。メニューのタイミングは CaveGen のもの（30 fps）です。"
            ))
                .weak(),
        );
    }
    ui.add_space(12.0);
    ui.label(RichText::new(tr!("Console", "本体")).size(16.0));
    for g in [Gen::Gc, Gen::Switch] {
        ui.radio_value(&mut w.console, g, g.label());
    }
    if w.console == Gen::Switch {
        ui.label(
            RichText::new(tr!(
                "Pikmin 2 HD uses another random number generator (musl's, 64-bit seeds). Layouts follow CaveGen3's Switch mode; menu timing is assumed the same as GameCube's.",
                "ピクミン2 HD は別の乱数生成器（musl のもの、64 ビットのシード）を使います。地形は CaveGen3 の Switch モードに従います。メニューのタイミングはゲームキューブ版と同じと仮定しています。"
            ))
            .weak(),
        );
    }
    ui.add_space(12.0);
    ui.label(RichText::new(tr!("Game language", "ゲームの言語")).size(16.0)).on_hover_text(tr!("The language of the cave names on screen (not this tool's language)", "画面に出る洞窟名の言語です（このツールの表示言語とは別です）"));
    for l in Language::ALL {
        ui.radio_value(&mut w.language, l, l.label());
    }
    ui.add_space(12.0);
    ui.horizontal(|ui| {
        ui.label(tr!("Profile name", "プロファイル名"));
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
    i18n::set_ja_font(true);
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
