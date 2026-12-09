//! Dynamic Noctalia palette loader and file-fingerprint watcher.
//!
//! Reads the host desktop's live Noctalia-generated theme files under
//! `$XDG_CONFIG_HOME` (`umbriel/noctalia.toml`, `ghostty/themes/noctalia`,
//! `noctalia/config.toml`, and optional `noctalia/colors.json`) with zero
//! external dependencies so `--locked --offline` builds stay self-contained.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::theme::{NOCTALIA_FALLBACK, Roles, blend_rgb};

#[derive(Clone, Debug, PartialEq)]
pub struct NoctaliaPalette {
    pub scheme_name: String,
    pub roles: Roles,
}

/// Resolves `$XDG_CONFIG_HOME` or `$HOME/.config`.
pub fn default_config_dir() -> Option<PathBuf> {
    crate::config::xdg_config_dir()
}

/// Loads the live Noctalia palette from the user's XDG config directory.
pub fn load_noctalia() -> Option<NoctaliaPalette> {
    let dir = default_config_dir()?;
    load_from_config_dir(&dir)
}

/// Computes a fast metadata fingerprint across Noctalia palette files so the
/// editor can hot-reload only when the desktop scheme changes.
pub fn fingerprint_default() -> u64 {
    let Some(dir) = default_config_dir() else {
        return 0;
    };
    fingerprint_in_dir(&dir)
}

pub fn fingerprint_in_dir(config_dir: &Path) -> u64 {
    let paths = [
        config_dir.join("umbriel").join("noctalia.toml"),
        config_dir.join("ghostty").join("themes").join("noctalia"),
        config_dir.join("noctalia").join("config.toml"),
        config_dir.join("noctalia").join("colors.json"),
    ];
    let mut hasher = DefaultHasher::new();
    for path in &paths {
        if let Ok(meta) = std::fs::metadata(path) {
            true.hash(&mut hasher);
            meta.len().hash(&mut hasher);
            if let Ok(modified) = meta.modified()
                && let Ok(dur) = modified.duration_since(UNIX_EPOCH)
            {
                dur.as_secs().hash(&mut hasher);
                dur.subsec_nanos().hash(&mut hasher);
            }
        } else {
            false.hash(&mut hasher);
        }
    }
    hasher.finish()
}

/// Loads a Noctalia palette from a given XDG config root (pure & testable).
pub fn load_from_config_dir(config_dir: &Path) -> Option<NoctaliaPalette> {
    let umbriel_raw =
        std::fs::read_to_string(config_dir.join("umbriel").join("noctalia.toml")).ok();
    let ghostty_raw =
        std::fs::read_to_string(config_dir.join("ghostty").join("themes").join("noctalia")).ok();
    let config_raw = std::fs::read_to_string(config_dir.join("noctalia").join("config.toml")).ok();
    let matugen_raw = std::fs::read_to_string(config_dir.join("noctalia").join("colors.json")).ok();

    let scheme_name = config_raw
        .as_deref()
        .and_then(parse_scheme_name)
        .unwrap_or_else(|| "desktop live".to_owned());

    if umbriel_raw.is_some() || ghostty_raw.is_some() {
        let umbriel = umbriel_raw
            .as_deref()
            .map(parse_umbriel_toml)
            .unwrap_or_default();
        let ghostty = ghostty_raw
            .as_deref()
            .map(parse_ghostty_theme)
            .unwrap_or_default();

        let bg = umbriel
            .border_outer
            .or(umbriel.workspace_background)
            .or(ghostty.background)
            .unwrap_or(NOCTALIA_FALLBACK.bg);
        let elevated = umbriel
            .background
            .or(umbriel.border_unfocused)
            .unwrap_or_else(|| {
                if is_dark(bg) {
                    blend_rgb(bg, 0xffffff, 0.08)
                } else {
                    blend_rgb(bg, 0x000000, 0.06)
                }
            });
        let surface = if is_dark(bg) {
            blend_rgb(bg, 0x000000, 0.20)
        } else {
            blend_rgb(bg, 0x000000, 0.06)
        };
        let text = umbriel
            .text_primary
            .or(ghostty.foreground)
            .unwrap_or(NOCTALIA_FALLBACK.text);
        let muted = umbriel
            .text_muted
            .unwrap_or_else(|| blend_rgb(text, bg, 0.25));
        let accent = umbriel
            .accent_primary
            .or(umbriel.border_focused)
            .or(ghostty.palette[4])
            .unwrap_or(NOCTALIA_FALLBACK.accent);
        let on_accent = umbriel.tab_active_text.unwrap_or(bg);

        let line = ghostty.palette[0].unwrap_or_else(|| blend_rgb(elevated, text, 0.16));
        let line_soft = elevated;
        let faint = ghostty.palette[8]
            .map(|c| blend_rgb(c, muted, 0.30))
            .unwrap_or_else(|| blend_rgb(muted, elevated, 0.35));
        let known = ghostty.palette[2].unwrap_or(accent);
        let pending = ghostty.palette[3].unwrap_or(NOCTALIA_FALLBACK.pending);
        let syn_key = ghostty.palette[1].or(umbriel.error).unwrap_or(accent);
        let syn_str = ghostty.palette[2].unwrap_or(known);
        let syn_num = ghostty.palette[3].unwrap_or(pending);
        let syn_fn = ghostty.palette[4]
            .or(umbriel.accent_secondary)
            .unwrap_or(accent);
        let syn_com = ghostty.palette[8]
            .map(|c| blend_rgb(c, muted, 0.25))
            .unwrap_or(faint);
        let syn_punct = ghostty.palette[7]
            .map(|c| blend_rgb(c, faint, 0.40))
            .unwrap_or(muted);

        return Some(NoctaliaPalette {
            scheme_name,
            roles: Roles {
                bg,
                surface,
                elevated,
                line,
                line_soft,
                text,
                muted,
                faint,
                accent,
                accent_soft: (accent, 0.16),
                on_accent,
                known,
                pending,
                syn_key,
                syn_str,
                syn_num,
                syn_fn,
                syn_com,
                syn_punct,
            },
        });
    }

    if let Some(json) = matugen_raw.as_deref()
        && let Some(roles) = parse_matugen_json(json)
    {
        return Some(NoctaliaPalette { scheme_name, roles });
    }

    None
}

#[derive(Default)]
struct UmbrielColors {
    background: Option<u32>,
    text_primary: Option<u32>,
    text_muted: Option<u32>,
    accent_primary: Option<u32>,
    accent_secondary: Option<u32>,
    error: Option<u32>,
    border_focused: Option<u32>,
    border_unfocused: Option<u32>,
    border_outer: Option<u32>,
    workspace_background: Option<u32>,
    tab_active_text: Option<u32>,
}

#[derive(Default)]
struct GhosttyTheme {
    background: Option<u32>,
    foreground: Option<u32>,
    palette: [Option<u32>; 16],
}

fn parse_umbriel_toml(src: &str) -> UmbrielColors {
    let mut out = UmbrielColors::default();
    let mut section = String::new();
    for raw in src.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(sec) = trimmed
            .strip_prefix('[')
            .and_then(|s| s.split(']').next())
            .filter(|_| trimmed.ends_with(']') || trimmed.contains("]#") || trimmed.contains("] #"))
        {
            section = sec.trim().to_owned();
            continue;
        }
        let Some((k, v)) = trimmed.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let Some(hex) = parse_quoted_or_raw_hex(v) else {
            continue;
        };
        match (section.as_str(), key) {
            ("colors", "background") => out.background = Some(hex),
            ("colors", "text_primary") => out.text_primary = Some(hex),
            ("colors", "text_muted") => out.text_muted = Some(hex),
            ("colors", "accent_primary") => out.accent_primary = Some(hex),
            ("colors", "accent_secondary") => out.accent_secondary = Some(hex),
            ("colors", "error") => out.error = Some(hex),
            ("colors.border", "focused") => out.border_focused = Some(hex),
            ("colors.border", "unfocused") => out.border_unfocused = Some(hex),
            ("colors.border", "outer") => out.border_outer = Some(hex),
            ("colors.overview", "workspace_background") => out.workspace_background = Some(hex),
            ("colors.tab_bar", "active_text") => out.tab_active_text = Some(hex),
            _ => {}
        }
    }
    out
}

fn parse_quoted_or_raw_hex(after_eq: &str) -> Option<u32> {
    let after_eq = after_eq.trim();
    let candidate = if let Some(rest) = after_eq.strip_prefix('"') {
        rest.split('"').next()?
    } else if let Some(rest) = after_eq.strip_prefix('\'') {
        rest.split('\'').next()?
    } else {
        after_eq.split_whitespace().next()?
    };
    parse_hex_rgb(candidate)
}

fn parse_ghostty_theme(src: &str) -> GhosttyTheme {
    let mut out = GhosttyTheme::default();
    for raw in src.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim();
        if key == "palette" {
            if let Some((idx_str, hex_str)) = val.split_once('=')
                && let Ok(idx) = idx_str.trim().parse::<usize>()
                && idx < 16
                && let Some(hex) = parse_hex_rgb(hex_str)
            {
                out.palette[idx] = Some(hex);
            }
        } else if key == "background" {
            out.background = parse_hex_rgb(val);
        } else if key == "foreground" {
            out.foreground = parse_hex_rgb(val);
        }
    }
    out
}

fn parse_scheme_name(src: &str) -> Option<String> {
    let mut source = None;
    let mut community_palette = None;
    let mut builtin = None;
    let mut wallpaper_scheme = None;
    for raw in src.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        let Some((k, v)) = line.split_once('=') else {
            continue;
        };
        let key = k.trim();
        let val = v.trim().trim_matches('"').trim_matches('\'');
        if val.is_empty() {
            continue;
        }
        match key {
            "source" => source = Some(val.to_owned()),
            "community_palette" => community_palette = Some(val.to_owned()),
            "builtin" => builtin = Some(val.to_owned()),
            "wallpaper_scheme" => wallpaper_scheme = Some(val.to_owned()),
            _ => {}
        }
    }
    match source.as_deref() {
        Some("community") => community_palette.or(builtin),
        Some("wallpaper") => Some(match wallpaper_scheme {
            Some(w) => format!("wallpaper · {w}"),
            None => "wallpaper".to_owned(),
        }),
        _ => builtin.or(community_palette),
    }
}

fn parse_matugen_json(src: &str) -> Option<Roles> {
    let bg = find_json_hex(src, "mSurface")?;
    let text = find_json_hex(src, "mOnSurface")?;
    let accent = find_json_hex(src, "mPrimary")?;
    let elevated =
        find_json_hex(src, "mSurfaceVariant").unwrap_or_else(|| blend_rgb(bg, text, 0.08));
    let muted =
        find_json_hex(src, "mOnSurfaceVariant").unwrap_or_else(|| blend_rgb(text, bg, 0.25));
    let secondary = find_json_hex(src, "mSecondary").unwrap_or(accent);
    let tertiary = find_json_hex(src, "mTertiary").unwrap_or(accent);
    let error = find_json_hex(src, "mError").unwrap_or(NOCTALIA_FALLBACK.syn_key);
    let line = find_json_hex(src, "mOutline").unwrap_or_else(|| blend_rgb(elevated, text, 0.16));
    let surface = if is_dark(bg) {
        blend_rgb(bg, 0x000000, 0.20)
    } else {
        blend_rgb(bg, 0x000000, 0.06)
    };
    let faint = blend_rgb(muted, elevated, 0.35);

    Some(Roles {
        bg,
        surface,
        elevated,
        line,
        line_soft: elevated,
        text,
        muted,
        faint,
        accent,
        accent_soft: (accent, 0.16),
        on_accent: bg,
        known: secondary,
        pending: tertiary,
        syn_key: error,
        syn_str: secondary,
        syn_num: tertiary,
        syn_fn: accent,
        syn_com: faint,
        syn_punct: muted,
    })
}

fn find_json_hex(src: &str, key: &str) -> Option<u32> {
    let needle = format!("\"{key}\"");
    let idx = src.find(&needle)?;
    let rest = &src[idx + needle.len()..];
    let colon = rest.find(':')?;
    let after_colon = rest[colon + 1..].trim_start();
    let quote_start = after_colon.strip_prefix('"')?;
    let val = quote_start.split('"').next()?;
    parse_hex_rgb(val)
}

pub fn parse_hex_rgb(s: &str) -> Option<u32> {
    let hex = s.trim().strip_prefix('#').unwrap_or(s.trim());
    if hex.len() != 6 && hex.len() != 8 {
        return None;
    }
    u32::from_str_radix(&hex[..6], 16).ok()
}

fn is_dark(hex: u32) -> bool {
    let r = ((hex >> 16) & 0xff) as f32;
    let g = ((hex >> 8) & 0xff) as f32;
    let b = (hex & 0xff) as f32;
    0.2126 * r + 0.7152 * g + 0.0722 * b < 128.0
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn loads_umbriel_ghostty_and_config_palette() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("umbriel")).unwrap();
        std::fs::create_dir_all(dir.path().join("ghostty").join("themes")).unwrap();
        std::fs::create_dir_all(dir.path().join("noctalia")).unwrap();

        std::fs::write(
            dir.path().join("umbriel").join("noctalia.toml"),
            r##"
[colors]
background = "#313244FF"
text_primary = "#cdd6f4FF"
text_muted = "#a6adc8FF"
accent_primary = "#74c7ecFF"
accent_secondary = "#89b4faFF"
error = "#f38ba8FF"

[colors.border]
focused = "#74c7ecFF"
unfocused = "#313244FF"
outer = "#1e1e2eFF"

[colors.tab_bar]
active_text = "#1e1e2eFF"
"##,
        )
        .unwrap();

        std::fs::write(
            dir.path().join("ghostty").join("themes").join("noctalia"),
            r#"
palette = 0=#45475a
palette = 1=#f38ba8
palette = 2=#a6e3a1
palette = 3=#f9e2af
palette = 4=#89b4fa
palette = 7=#bac2de
palette = 8=#585b70
background = #1e1e2e
foreground = #cdd6f4
"#,
        )
        .unwrap();

        std::fs::write(
            dir.path().join("noctalia").join("config.toml"),
            "source = \"community\"\ncommunity_palette = \"Catppuccin Mocha Sapphire\"\n",
        )
        .unwrap();

        let pal = load_from_config_dir(dir.path()).expect("loads noctalia palette");
        assert_eq!(pal.scheme_name, "Catppuccin Mocha Sapphire");
        assert_eq!(pal.roles.bg, 0x1e1e2e);
        assert_eq!(pal.roles.elevated, 0x313244);
        assert_eq!(pal.roles.text, 0xcdd6f4);
        assert_eq!(pal.roles.muted, 0xa6adc8);
        assert_eq!(pal.roles.accent, 0x74c7ec);
        assert_eq!(pal.roles.syn_key, 0xf38ba8);
        assert_eq!(pal.roles.syn_str, 0xa6e3a1);
        assert_eq!(pal.roles.syn_fn, 0x89b4fa);
    }

    #[test]
    fn loads_matugen_json_fallback() {
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("noctalia")).unwrap();
        std::fs::write(
            dir.path().join("noctalia").join("colors.json"),
            r##"{
  "mSurface": "#14161f",
  "mSurfaceVariant": "#222533",
  "mOnSurface": "#e2e6f5",
  "mOnSurfaceVariant": "#9aa3c2",
  "mPrimary": "#6ec2f7",
  "mSecondary": "#95d5a7",
  "mTertiary": "#f2cf8c",
  "mError": "#f08298",
  "mOutline": "#3a3f54"
}"##,
        )
        .unwrap();

        let pal = load_from_config_dir(dir.path()).expect("loads matugen fallback");
        assert_eq!(pal.roles.bg, 0x14161f);
        assert_eq!(pal.roles.accent, 0x6ec2f7);
        assert_eq!(pal.roles.syn_key, 0xf08298);
    }

    #[test]
    fn empty_dir_returns_none() {
        let dir = TempDir::new().unwrap();
        assert!(load_from_config_dir(dir.path()).is_none());
    }
}
