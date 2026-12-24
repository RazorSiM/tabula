//! App config under the XDG config home (`theme`, `font_scale`, `glass`, `glass_opacity`, `folding`, `keyring`, `ipc`).

use std::path::{Path, PathBuf};

use crate::theme::ThemeId;

pub const MIN_FONT_SCALE: f32 = 0.7;
pub const MAX_FONT_SCALE: f32 = 1.8;
pub const MIN_GLASS_OPACITY: f32 = 0.35;
pub const MAX_GLASS_OPACITY: f32 = 0.95;
pub const DEFAULT_GLASS_OPACITY: f32 = 0.70;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AppConfig {
    pub theme: ThemeId,
    pub font_scale: f32,
    pub glass: bool,
    pub glass_opacity: f32,
    pub folding: bool,
    pub keyring: bool,
    pub ipc: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeId::default(),
            font_scale: 1.0,
            glass: true,
            glass_opacity: DEFAULT_GLASS_OPACITY,
            folding: true,
            keyring: true,
            ipc: true,
        }
    }
}

/// Resolves `$XDG_CONFIG_HOME` or `$HOME/.config`.
pub fn xdg_config_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".config"))
        })
}

/// Resolves `$XDG_DATA_HOME` or `$HOME/.local/share`.
pub fn xdg_data_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_DATA_HOME")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            std::env::var_os("HOME")
                .filter(|v| !v.is_empty())
                .map(|h| PathBuf::from(h).join(".local/share"))
        })
}

/// Resolves `$XDG_CONFIG_HOME/tabula/config` or `$HOME/.config/tabula/config`.
pub fn default_config_path() -> Option<PathBuf> {
    xdg_config_dir().map(|base| base.join("tabula").join("config"))
}

/// Resolves `$XDG_DATA_HOME/tabula/notes.db` or `$HOME/.local/share/tabula/notes.db`.
pub fn default_store_path() -> Option<PathBuf> {
    xdg_data_dir().map(|base| base.join("tabula").join("notes.db"))
}

/// Reads the full app config at `path` (theme + font_scale + glass + folding).
pub fn load_config(path: &Path) -> AppConfig {
    let mut cfg = AppConfig::default();
    let Ok(file) = std::fs::read_to_string(path) else {
        return cfg;
    };
    for line in file.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let value = value.trim();
        match key.trim() {
            "theme" => {
                if let Some(id) = ThemeId::from_name(value) {
                    cfg.theme = id;
                }
            }
            "font_scale" => {
                if let Ok(scale) = value.parse::<f32>()
                    && scale.is_finite()
                {
                    cfg.font_scale = scale.clamp(MIN_FONT_SCALE, MAX_FONT_SCALE);
                }
            }
            "glass_opacity" => {
                if let Ok(opacity) = value.parse::<f32>()
                    && opacity.is_finite()
                {
                    cfg.glass_opacity = opacity.clamp(MIN_GLASS_OPACITY, MAX_GLASS_OPACITY);
                }
            }
            "glass" => {
                if let Ok(glass) = value.parse::<bool>() {
                    cfg.glass = glass;
                }
            }
            "folding" => {
                if let Ok(folding) = value.parse::<bool>() {
                    cfg.folding = folding;
                }
            }
            "keyring" => {
                if let Ok(keyring) = value.parse::<bool>() {
                    cfg.keyring = keyring;
                }
            }
            "ipc" => {
                if let Ok(ipc) = value.parse::<bool>() {
                    cfg.ipc = ipc;
                }
            }
            _ => {}
        }
    }
    cfg
}

/// Writes the full app config to `path` atomically, creating parent directories if needed.
pub fn save_config(path: &Path, cfg: AppConfig) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let scale = cfg.font_scale.clamp(MIN_FONT_SCALE, MAX_FONT_SCALE);
    let opacity = cfg
        .glass_opacity
        .clamp(MIN_GLASS_OPACITY, MAX_GLASS_OPACITY);
    let body = format!(
        "theme = {}\nfont_scale = {:.2}\nglass = {}\nglass_opacity = {:.2}\nfolding = {}\nkeyring = {}\nipc = {}\n",
        cfg.theme.name(),
        scale,
        cfg.glass,
        opacity,
        cfg.folding,
        cfg.keyring,
        cfg.ipc
    );
    tabula_core::file_mode::save_bytes(path, body.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn theme_choice_round_trips_through_config() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config");
        for id in crate::theme::ALL {
            save_config(
                &path,
                AppConfig {
                    theme: *id,
                    font_scale: 1.0,
                    glass: true,
                    glass_opacity: DEFAULT_GLASS_OPACITY,
                    folding: true,
                    keyring: true,
                    ipc: true,
                },
            )
            .expect("config writes");
            assert_eq!(load_config(&path).theme, *id);
        }
    }

    #[test]
    fn folding_choice_round_trips_and_defaults_on() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("config");
        std::fs::write(&path, "theme = nord\n").unwrap();
        assert!(
            load_config(&path).folding,
            "a config from before folding keeps it on"
        );

        let cfg = AppConfig {
            folding: false,
            ..AppConfig::default()
        };
        save_config(&path, cfg).expect("config writes");
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("\nfolding = false\n")
        );
        assert!(!load_config(&path).folding);
    }

    #[test]
    fn file_holds_plain_theme_font_scale_and_glass_lines() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested").join("config");
        save_config(
            &path,
            AppConfig {
                theme: ThemeId::Nord,
                font_scale: 1.0,
                glass: true,
                glass_opacity: DEFAULT_GLASS_OPACITY,
                folding: true,
                keyring: true,
                ipc: true,
            },
        )
        .expect("config writes");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("theme = nord\n"));
        let mut cfg = load_config(&path);
        assert_eq!(cfg.theme, ThemeId::Nord);
        assert_eq!(cfg.font_scale, 1.0);
        assert!(cfg.glass);
        assert!(cfg.keyring);
        assert!(cfg.ipc);
        assert!((cfg.glass_opacity - DEFAULT_GLASS_OPACITY).abs() < 0.01);
        cfg.font_scale = 1.25;
        cfg.glass = false;
        cfg.glass_opacity = 0.50;
        cfg.keyring = false;
        cfg.ipc = false;
        cfg.theme = ThemeId::Noctalia;
        save_config(&path, cfg).unwrap();
        let reloaded = load_config(&path);
        assert_eq!(reloaded.theme, ThemeId::Noctalia);
        assert!((reloaded.font_scale - 1.25).abs() < 0.01);
        assert!(!reloaded.glass);
        assert!(!reloaded.keyring);
        assert!(!reloaded.ipc);
        assert!((reloaded.glass_opacity - 0.50).abs() < 0.01);
    }

    #[test]
    fn unknown_or_absent_config_returns_default() {
        let dir = TempDir::new().unwrap();
        assert_eq!(
            load_config(&dir.path().join("absent")),
            AppConfig::default()
        );

        let junk = dir.path().join("junk");
        std::fs::write(&junk, "theme = solarized-light\n").unwrap();
        assert_eq!(load_config(&junk), AppConfig::default());

        let empty = dir.path().join("empty");
        std::fs::write(&empty, "").unwrap();
        assert_eq!(load_config(&empty), AppConfig::default());

        let leading = dir.path().join("leading");
        std::fs::write(&leading, "# comment\ntheme = dracula\n").unwrap();
        assert_eq!(load_config(&leading).theme, ThemeId::Dracula);
    }
}
