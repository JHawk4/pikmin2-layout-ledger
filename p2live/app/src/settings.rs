//! Saved settings: named profiles (input, crop, category, language) and the overlay port. Kept
//! next to the exe (`p2live-settings.json`) so a copied folder brings its setup along, or in
//! %APPDATA%\p2live when that folder is not writable.

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::capture::{Crop, SourceSpec};
use crate::i18n::{tr, UiLang};
use crate::rng::Gen;
use crate::manip::{ChMode, ManipSettings};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    /// Pay Off Debt: the nine caves of the debt route, pod judge.
    Pod,
    /// All Treasures: every story cave, AT judge.
    At,
    /// Challenge Mode, score attack (single levels).
    Attk,
    /// Challenge Mode, all levels to the key.
    Key,
    /// Challenge Mode, all levels, all treasures.
    Cmat,
    /// Challenge Mode, 700k.
    #[serde(rename = "700k")]
    K700,
}

impl Category {
    pub const ALL: [Category; 6] = [Category::Pod, Category::At, Category::Attk, Category::Key, Category::Cmat, Category::K700];
    pub fn label(self) -> &'static str {
        match self {
            Category::Pod => tr!("Pay Off Debt", "借金返済"),
            Category::At => tr!("All Treasures", "お宝全回収"),
            Category::Attk => tr!("Challenge Mode: score attack (attk)", "チャレンジモード：スコアアタック (attk)"),
            Category::Key => tr!("Challenge Mode: all levels, key (key)", "チャレンジモード：全ステージ・鍵 (key)"),
            Category::Cmat => tr!("Challenge Mode: all levels, treasures (cmat)", "チャレンジモード：全ステージ・全お宝 (cmat)"),
            Category::K700 => tr!("Challenge Mode: 700k", "チャレンジモード：700k"),
        }
    }
    pub fn judge(self) -> &'static str {
        match self {
            Category::Pod => "pod",
            Category::At => "at",
            other => other.challenge().map(|m| m.kind()).unwrap_or("attk"),
        }
    }
    /// The challenge manip mode, for Challenge Mode categories.
    pub fn challenge(self) -> Option<ChMode> {
        match self {
            Category::Pod | Category::At => None,
            Category::Attk => Some(ChMode::Attk),
            Category::Key => Some(ChMode::Key),
            Category::Cmat => Some(ChMode::Cmat),
            Category::K700 => Some(ChMode::K700),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Language {
    /// Recognize English and Japanese names.
    Auto,
    En,
    Ja,
}

impl Language {
    pub const ALL: [Language; 3] = [Language::Auto, Language::En, Language::Ja];
    pub fn label(self) -> &'static str {
        match self {
            Language::Auto => tr!("Detect automatically", "自動で判別"),
            Language::En => tr!("English (USA / Europe)", "英語（北米版・欧州版）"),
            Language::Ja => tr!("Japanese", "日本語（日本版）"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LayoutView {
    /// CaveGen's QuickGlance discs behind what matters (pod, treasures, exit, ...).
    pub quick_glance: bool,
    /// Draw the vanilla map units as pictures of the real floor.
    pub pretty: bool,
}

impl Default for LayoutView {
    fn default() -> Self {
        LayoutView { quick_glance: true, pretty: false }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Profile {
    pub name: String,
    pub source: SourceSpec,
    /// The game picture inside the capture, for a capture of `frame_size`.
    pub crop: Crop,
    pub frame_size: (usize, usize),
    pub category: Category,
    pub language: Language,
    /// The name's scale learned on earlier screens (sy, sx/sy): later screens read faster.
    #[serde(default)]
    pub hint: Option<(f64, f64)>,
    #[serde(default)]
    pub view: LayoutView,
    /// Challenge Mode manip settings (CaveGen's config.txt)
    #[serde(default)]
    pub manip: ManipSettings,
    /// The console: its `rand()` decides seeds and layouts (Switch: Pikmin 2 HD)
    #[serde(default)]
    pub console: Gen,
    /// The interface's language (not the game's)
    #[serde(default)]
    pub ui_lang: UiLang,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Settings {
    pub profiles: Vec<Profile>,
    /// The profile used at start.
    pub active: Option<usize>,
    /// Port of the Browser Source page on this computer.
    pub port: u16,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { profiles: Vec::new(), active: None, port: 8787 }
    }
}

fn exe_dir_file() -> Option<PathBuf> {
    Some(std::env::current_exe().ok()?.parent()?.join("layout-lens-settings.json"))
}

/// The per-user settings folder: %APPDATA% on Windows, ~/Library/Application Support on macOS,
/// $XDG_CONFIG_HOME or ~/.config elsewhere.
fn config_dir() -> Option<PathBuf> {
    if let Some(d) = std::env::var_os("APPDATA") {
        return Some(d.into());
    }
    let home = PathBuf::from(std::env::var_os("HOME")?);
    if cfg!(target_os = "macos") {
        return Some(home.join("Library").join("Application Support"));
    }
    Some(std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(|| home.join(".config")))
}

fn appdata_file() -> Option<PathBuf> {
    Some(config_dir()?.join("layout-lens").join("settings.json"))
}

/// Settings saved under the tool's first name (p2live-app).
fn old_files() -> Vec<PathBuf> {
    let mut v = Vec::new();
    if let Some(d) = std::env::current_exe().ok().and_then(|e| e.parent().map(|p| p.join("p2live-settings.json"))) {
        v.push(d);
    }
    if let Some(d) = config_dir() {
        v.push(d.join("p2live").join("settings.json"));
    }
    v
}

impl Settings {
    pub fn load() -> Settings {
        for p in [exe_dir_file(), appdata_file()].into_iter().flatten().chain(old_files()) {
            if let Ok(text) = std::fs::read_to_string(&p) {
                if let Ok(s) = serde_json::from_str(&text) {
                    return s;
                }
            }
        }
        Settings::default()
    }

    /// Save next to the exe, else in %APPDATA%. Returns where it went.
    pub fn save(&self) -> Result<PathBuf, String> {
        let text = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        let mut last = String::from("no place to save settings");
        for p in [exe_dir_file(), appdata_file()].into_iter().flatten() {
            if let Some(d) = p.parent() {
                let _ = std::fs::create_dir_all(d);
            }
            match std::fs::write(&p, &text) {
                Ok(()) => return Ok(p),
                Err(e) => last = format!("{}: {e}", p.display()),
            }
        }
        Err(last)
    }

    pub fn profile(&self) -> Option<&Profile> {
        self.active.and_then(|i| self.profiles.get(i))
    }
}
