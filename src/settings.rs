//! Settings, and the desktop files Mixdial writes.
use std::path::{Path, PathBuf};
use std::{env, fs, io};

use serde_json::{Value, json};

use crate::APP_ID;

/// Everything with a game and a chat side is an array in this order.
pub const LABELS: [&str; 2] = ["Game", "Chat"];
pub const CHANNELS: [&str; 2] = ["game_output", "chat_output"];
pub const COLORS: [u32; 2] = [0x8c6bff, 0x2ee6a6];

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub popup: bool,
    pub background: bool,
    pub setup_done: bool,
    pub colors: [u32; 2],
    /// The output each slider controls.
    pub targets: [String; 2],
}

impl Default for Settings {
    fn default() -> Self {
        let targets = CHANNELS.map(String::from);
        Settings { popup: true, background: true, setup_done: false, colors: COLORS, targets }
    }
}

pub fn parse_color(text: &str) -> Option<u32> {
    let hex = text.strip_prefix('#')?;
    (hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then(|| u32::from_str_radix(hex, 16).ok())?
}

/// Output names end up in module arguments, so an imported one may not contain spaces or start with a dash.
fn valid_target(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && name.chars().all(|c| c.is_alphanumeric() || "_.:+-".contains(c))
}

impl Settings {
    /// Defaults overlaid with whatever in `raw` is valid. `raw` may come from an imported file.
    pub fn from_json(raw: &Value) -> Self {
        let mut s = Settings::default();
        for (key, field) in
            [("popup", &mut s.popup), ("background", &mut s.background), ("setup_done", &mut s.setup_done)]
        {
            *field = raw[key].as_bool().unwrap_or(*field);
        }
        for (i, key) in CHANNELS.iter().enumerate() {
            if let Some(color) = raw["colors"][key].as_str().and_then(parse_color) {
                s.colors[i] = color;
            }
            if let Some(target) = raw["targets"][key].as_str().filter(|t| valid_target(t)) {
                s.targets[i] = target.into();
            }
        }
        s
    }

    pub fn to_json(&self) -> Value {
        let color = |i: usize| format!("#{:06x}", self.colors[i]);
        json!({
            "popup": self.popup,
            "background": self.background,
            "setup_done": self.setup_done,
            "colors": {CHANNELS[0]: color(0), CHANNELS[1]: color(1)},
            "targets": {CHANNELS[0]: self.targets[0], CHANNELS[1]: self.targets[1]},
        })
    }

    pub fn load() -> Self {
        let raw = fs::read(settings_file()).ok().and_then(|data| serde_json::from_slice(&data).ok());
        Settings::from_json(&raw.unwrap_or_default())
    }

    pub fn save(&self) -> io::Result<()> {
        replace(&settings_file(), format!("{:#}", self.to_json()).as_bytes())
    }
}

fn dir(variable: &str, fallback: &str) -> PathBuf {
    match env::var_os(variable) {
        Some(path) if !path.is_empty() => path.into(),
        _ => env::home_dir().unwrap_or_default().join(fallback),
    }
}

pub fn config_dir() -> PathBuf {
    dir("XDG_CONFIG_HOME", ".config")
}

pub fn data_dir() -> PathBuf {
    dir("XDG_DATA_HOME", ".local/share")
}

fn settings_file() -> PathBuf {
    config_dir().join("mixdial/settings.json")
}

/// Write a file in one step, so a crash or a full disk never leaves half of it.
pub fn replace(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    fs::create_dir_all(path.parent().unwrap_or(path))?;
    fs::write(&tmp, data)?;
    fs::rename(tmp, path)
}

fn desktop_entry(command: &str) -> String {
    format!(
        "[Desktop Entry]\nType=Application\nName=Mixdial\nComment=Balance game audio against voice chat\n\
         Exec={command}\nIcon={APP_ID}\nCategories=AudioVideo;Audio;\nTerminal=false\n"
    )
}

fn write_launcher(path: &Path, arguments: &str) -> io::Result<()> {
    let program = match env::var_os("APPIMAGE") {
        Some(path) => path.into(),
        None => env::current_exe()?,
    };
    let icon = data_dir().join(format!("icons/hicolor/scalable/apps/{APP_ID}.svg"));
    replace(&icon, include_bytes!("../data/io.github.haloman363.Mixdial.svg"))?;
    replace(path, desktop_entry(&format!("\"{}\"{arguments}", program.display())).as_bytes())
}

pub fn add_to_menu() -> io::Result<()> {
    write_launcher(&data_dir().join(format!("applications/{APP_ID}.desktop")), "")
}

fn autostart_file() -> PathBuf {
    config_dir().join(format!("autostart/{APP_ID}.desktop"))
}

pub fn autostart() -> bool {
    autostart_file().exists()
}

pub fn set_autostart(on: bool) -> io::Result<()> {
    if on {
        return write_launcher(&autostart_file(), " --background");
    }
    match fs::remove_file(autostart_file()) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn junk_is_rejected() {
        let s = Settings::from_json(&json!({
            "popup": "no", "background": false, "evil": 1, "instant": true,
            "colors": {"game_output": "red; } *{", "chat_output": "#112233"},
            "targets": {"game_output": "--help", "chat_output": "music_output"},
        }));
        assert!(s.popup && !s.background);
        assert_eq!(s.colors, [COLORS[0], 0x112233]);
        assert_eq!(s.targets, ["game_output", "music_output"]);
        assert_eq!(Settings::from_json(&json!([1])), Settings::default());
        assert_eq!(Settings::from_json(&s.to_json()), s);
        for bad in ["a b", "", "-x", "a\nb"] {
            assert!(!valid_target(bad), "{bad:?}");
        }
        assert_eq!(parse_color("#+12345"), None);
    }

    #[test]
    fn launcher_quotes_the_path() {
        assert!(desktop_entry("\"/a b.AppImage\" --background").contains("Exec=\"/a b.AppImage\" --background\n"));
    }
}
