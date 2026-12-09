//! Leaf color tokens and typography constants for live Noctalia and all six static dark themes.
//!
//! Pure data: hex values as `0xRRGGBB`, converted to GPUI colors at the
//! render layer so this module stays testable without a window.

use crate::config::{MAX_GLASS_OPACITY, MIN_GLASS_OPACITY};

/// The 19 authored roles, gruvbox (dark).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Roles {
    pub bg: u32,
    pub surface: u32,
    pub elevated: u32,
    pub line: u32,
    pub line_soft: u32,
    pub text: u32,
    pub muted: u32,
    pub faint: u32,
    pub accent: u32,
    /// `--color-accent`: `rgba(184,187,38,0.14)` — selection bands, not a
    /// solid surface.
    pub accent_soft: (u32, f32),
    pub on_accent: u32,
    pub known: u32,
    pub pending: u32,
    pub syn_key: u32,
    pub syn_str: u32,
    pub syn_num: u32,
    pub syn_fn: u32,
    pub syn_com: u32,
    pub syn_punct: u32,
}

/// One of the seven dark themes (live Noctalia + six static palettes).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThemeId {
    Noctalia,
    #[default]
    Gruvbox,
    CatppuccinMocha,
    Nord,
    TokyoNight,
    Dracula,
    RosePine,
}

/// The gallery in display order.
pub const ALL: &[ThemeId] = &[
    ThemeId::Noctalia,
    ThemeId::Gruvbox,
    ThemeId::CatppuccinMocha,
    ThemeId::Nord,
    ThemeId::TokyoNight,
    ThemeId::Dracula,
    ThemeId::RosePine,
];

impl ThemeId {
    pub fn name(&self) -> &'static str {
        match self {
            ThemeId::Noctalia => "noctalia",
            ThemeId::Gruvbox => "gruvbox",
            ThemeId::CatppuccinMocha => "catppuccin-mocha",
            ThemeId::Nord => "nord",
            ThemeId::TokyoNight => "tokyo-night",
            ThemeId::Dracula => "dracula",
            ThemeId::RosePine => "rose-pine",
        }
    }

    pub fn from_name(name: &str) -> Option<ThemeId> {
        ALL.iter().copied().find(|id| id.name() == name)
    }

    pub fn position(&self) -> usize {
        ALL.iter()
            .position(|id| id == self)
            .expect("every theme is in ALL")
    }

    pub fn roles(&self) -> Roles {
        match self {
            ThemeId::Noctalia => NOCTALIA_FALLBACK,
            ThemeId::Gruvbox => GRUVBOX,
            ThemeId::CatppuccinMocha => CATPPUCCIN_MOCHA,
            ThemeId::Nord => NORD,
            ThemeId::TokyoNight => TOKYO_NIGHT,
            ThemeId::Dracula => DRACULA,
            ThemeId::RosePine => ROSE_PINE,
        }
    }
}

pub(crate) fn blend_rgb(a: u32, b: u32, t: f32) -> u32 {
    let t = t.clamp(0.0, 1.0);
    let ar = ((a >> 16) & 0xff) as f32;
    let ag = ((a >> 8) & 0xff) as f32;
    let ab = (a & 0xff) as f32;
    let br = ((b >> 16) & 0xff) as f32;
    let bg = ((b >> 8) & 0xff) as f32;
    let bb = (b & 0xff) as f32;
    let r = (ar + (br - ar) * t).round() as u32;
    let g = (ag + (bg - ag) * t).round() as u32;
    let bl = (ab + (bb - ab) * t).round() as u32;
    (r << 16) | (g << 8) | bl
}

impl Roles {
    pub fn ground_bg(&self, glass: bool, opacity: f32) -> (u32, f32) {
        let a = opacity.clamp(MIN_GLASS_OPACITY, MAX_GLASS_OPACITY);
        (self.bg, if glass { a } else { 1.0 })
    }

    pub fn surface_bg(&self, glass: bool, opacity: f32) -> (u32, f32) {
        let a = opacity.clamp(MIN_GLASS_OPACITY, MAX_GLASS_OPACITY);
        if glass {
            (
                blend_rgb(self.surface, self.text, 0.03),
                (a + 0.06).min(0.96),
            )
        } else {
            (self.surface, 1.0)
        }
    }

    pub fn card_bg(&self, glass: bool, opacity: f32) -> (u32, f32) {
        let a = opacity.clamp(MIN_GLASS_OPACITY, MAX_GLASS_OPACITY);
        if glass {
            (
                blend_rgb(self.elevated, self.text, 0.09),
                (0.34 + (a - MIN_GLASS_OPACITY) * 0.20).clamp(0.32, 0.48),
            )
        } else {
            (self.elevated, 1.0)
        }
    }

    pub fn modal_bg(&self, glass: bool, opacity: f32) -> (u32, f32) {
        let a = opacity.clamp(MIN_GLASS_OPACITY, MAX_GLASS_OPACITY);
        if glass {
            (
                blend_rgb(self.surface, self.text, 0.04),
                (a + 0.16).clamp(0.76, 0.94),
            )
        } else {
            (self.surface, 1.0)
        }
    }

    pub fn row_selected_bg(&self, glass: bool, _opacity: f32) -> (u32, f32) {
        if glass {
            (blend_rgb(self.elevated, self.text, 0.10), 0.56)
        } else {
            (self.elevated, 1.0)
        }
    }

    pub fn edge(&self, glass: bool) -> (u32, f32) {
        if glass {
            (self.text, 0.20)
        } else {
            (self.line, 1.0)
        }
    }

    pub fn edge_soft(&self, glass: bool) -> (u32, f32) {
        if glass {
            (self.text, 0.10)
        } else {
            (self.line_soft, 1.0)
        }
    }

    pub fn edge_accent(&self, glass: bool) -> (u32, f32) {
        if glass {
            (self.accent, 0.55)
        } else {
            (self.line, 1.0)
        }
    }

    pub fn scrim(&self, glass: bool) -> (u32, f32) {
        if glass {
            (0x0c0d16, 0.34)
        } else {
            (0x000000, 0.27)
        }
    }
}

/// Fallback Noctalia palette (Catppuccin Mocha Sapphire) when host files are absent.
pub const NOCTALIA_FALLBACK: Roles = Roles {
    bg: 0x1e1e2e,
    surface: 0x181825,
    elevated: 0x313244,
    line: 0x45475a,
    line_soft: 0x313244,
    text: 0xcdd6f4,
    muted: 0xa6adc8,
    faint: 0x7f849c,
    accent: 0x74c7ec,
    accent_soft: (0x74c7ec, 0.16),
    on_accent: 0x1e1e2e,
    known: 0xa6e3a1,
    pending: 0xf9e2af,
    syn_key: 0xf38ba8,
    syn_str: 0xa6e3a1,
    syn_num: 0xfab387,
    syn_fn: 0x89b4fa,
    syn_com: 0x6c7086,
    syn_punct: 0x9399b2,
};

pub const GRUVBOX: Roles = Roles {
    bg: 0x282828,
    surface: 0x1d2021,
    elevated: 0x3c3836,
    line: 0x504945,
    line_soft: 0x3c3836,
    text: 0xebdbb2,
    muted: 0xa89984,
    faint: 0x7c6f64,
    accent: 0xb8bb26,
    accent_soft: (0xb8bb26, 0.14),
    on_accent: 0x1d2021,
    known: 0xb8bb26,
    pending: 0xd79921,
    syn_key: 0xfb4934,
    syn_str: 0xb8bb26,
    syn_num: 0xd3869b,
    syn_fn: 0xfabd2f,
    syn_com: 0x928374,
    syn_punct: 0xa89984,
};

pub const CATPPUCCIN_MOCHA: Roles = Roles {
    bg: 0x1e1e2e,
    surface: 0x181825,
    elevated: 0x313244,
    line: 0x45475a,
    line_soft: 0x313244,
    text: 0xcdd6f4,
    muted: 0xa6adc8,
    faint: 0x7f849c,
    accent: 0xcba6f7,
    accent_soft: (0xcba6f7, 0.14),
    on_accent: 0x1e1e2e,
    known: 0xa6e3a1,
    pending: 0xf9e2af,
    syn_key: 0xcba6f7,
    syn_str: 0xa6e3a1,
    syn_num: 0xfab387,
    syn_fn: 0x89b4fa,
    syn_com: 0x6c7086,
    syn_punct: 0x9399b2,
};

pub const NORD: Roles = Roles {
    bg: 0x2e3440,
    surface: 0x292e39,
    elevated: 0x3b4252,
    line: 0x434c5e,
    line_soft: 0x3b4252,
    text: 0xeceff4,
    muted: 0xd8dee9,
    faint: 0x7b88a1,
    accent: 0x88c0d0,
    accent_soft: (0x88c0d0, 0.14),
    on_accent: 0x232831,
    known: 0xa3be8c,
    pending: 0xebcb8b,
    syn_key: 0x81a1c1,
    syn_str: 0xa3be8c,
    syn_num: 0xb48ead,
    syn_fn: 0x88c0d0,
    syn_com: 0x616e88,
    syn_punct: 0xd8dee9,
};

pub const TOKYO_NIGHT: Roles = Roles {
    bg: 0x1a1b26,
    surface: 0x16161e,
    elevated: 0x24283b,
    line: 0x2f3549,
    line_soft: 0x24283b,
    text: 0xc0caf5,
    muted: 0x9aa5ce,
    faint: 0x565f89,
    accent: 0x7aa2f7,
    accent_soft: (0x7aa2f7, 0.14),
    on_accent: 0x16161e,
    known: 0x9ece6a,
    pending: 0xe0af68,
    syn_key: 0xbb9af7,
    syn_str: 0x9ece6a,
    syn_num: 0xff9e64,
    syn_fn: 0x7aa2f7,
    syn_com: 0x565f89,
    syn_punct: 0x89ddff,
};

pub const DRACULA: Roles = Roles {
    bg: 0x282a36,
    surface: 0x21222c,
    elevated: 0x343746,
    line: 0x44475a,
    line_soft: 0x343746,
    text: 0xf8f8f2,
    muted: 0xa8add0,
    faint: 0x6272a4,
    accent: 0xbd93f9,
    accent_soft: (0xbd93f9, 0.14),
    on_accent: 0x21222c,
    known: 0x50fa7b,
    pending: 0xf1fa8c,
    syn_key: 0xff79c6,
    syn_str: 0xf1fa8c,
    syn_num: 0xbd93f9,
    syn_fn: 0x50fa7b,
    syn_com: 0x6272a4,
    syn_punct: 0xf8f8f2,
};

pub const ROSE_PINE: Roles = Roles {
    bg: 0x191724,
    surface: 0x1f1d2e,
    elevated: 0x26233a,
    line: 0x403d52,
    line_soft: 0x26233a,
    text: 0xe0def4,
    muted: 0x908caa,
    faint: 0x6e6a86,
    accent: 0xebbcba,
    accent_soft: (0xebbcba, 0.14),
    on_accent: 0x191724,
    known: 0x9ccfd8,
    pending: 0xf6c177,
    syn_key: 0x31748f,
    syn_str: 0xf6c177,
    syn_num: 0xc4a7e7,
    syn_fn: 0xebbcba,
    syn_com: 0x6e6a86,
    syn_punct: 0x908caa,
};

/// Leaf typography and card geometry constants.
pub mod leaf {
    /// The note column's width at 1.0x scale.
    pub const COLUMN_WIDTH: f32 = 680.0;
    /// The page's top padding.
    pub const TOP_PADDING: f32 = 120.0;
    /// Breathing space at the narrow window's edges.
    pub const NARROW_GAP: f32 = 48.0;

    /// Serif prose: 17px / 1.72.
    pub const BODY_SIZE: f32 = 17.0;
    pub const BODY_LINE_HEIGHT: f32 = 1.72;
    /// The h1 the frame shows: 42px, regular weight.
    pub const H1_SIZE: f32 = 42.0;
    /// h2: 23px, italic, regular.
    pub const H2_SIZE: f32 = 23.0;
    /// Prose blocks' vertical rhythm: the frame's `margin-top: 22px`, h2's 40.
    pub const BLOCK_GAP: f32 = 22.0;
    pub const H2_GAP: f32 = 40.0;

    /// The eyebrow above the note: mono 12px, upper-case, tracked.
    pub const EYEBROW_SIZE: f32 = 12.0;
    /// Raw source and formatted fences: mono 15px / 1.7.
    pub const RAW_SIZE: f32 = 15.0;
    pub const RAW_LINE_HEIGHT: f32 = 1.7;
    /// The active/fence card: `padding: 13px 19px`, a 2px accent left border,
    /// square corners, `--color-elevated` ground.
    pub const CARD_PAD_Y: f32 = 13.0;
    pub const CARD_PAD_X: f32 = 19.0;
    pub const CARD_BORDER: f32 = 2.0;

    /// Task rows: 17px, the 9×9 box.
    pub const TASK_SIZE: f32 = 17.0;
    pub const TASK_LINE_HEIGHT: f32 = 1.72;
    pub const CHECKBOX: f32 = 9.0;

    /// Status line: 30px tall, mono 13px, on `--color-surface`.
    pub const STATUS_HEIGHT: f32 = 30.0;
    pub const STATUS_SIZE: f32 = 13.0;
    /// The save dot: 5×5, `--color-known` when flushed, amber (`--color-pending`) when dirty.
    pub const SAVE_DOT: f32 = 5.0;

    /// Subtle rounded edges (`--radius-glass` = 6px) for modals, cards, and frames.
    pub const GLASS_RADIUS: f32 = 6.0;
    pub const CONTROL_RADIUS: f32 = 4.0;
    pub const CHECKBOX_RADIUS: f32 = 2.0;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gruvbox_matches_the_canvas_token_table() {
        // The values the canvas's own token export shows for gruvbox.
        let r = GRUVBOX;
        assert_eq!(r.bg, 0x282828);
        assert_eq!(r.surface, 0x1d2021);
        assert_eq!(
            r.accent, 0xb8bb26,
            "the v2 spec's green accent, never the v1 yellow"
        );
        assert_eq!(r.pending, 0xd79921, "the only amber in the app");
        assert_eq!(r.syn_key, 0xfb4934);
        assert_eq!(r.syn_num, 0xd3869b);
        assert_eq!(r.syn_com, 0x928374);
        assert_eq!(r.accent_soft, (0xb8bb26, 0.14));
    }

    #[test]
    fn all_themes_are_distinct_and_separate_surfaces() {
        assert_eq!(ALL.len(), 7);
        for (i, id) in ALL.iter().enumerate() {
            assert_eq!(id.position(), i);
            assert_eq!(ThemeId::from_name(id.name()), Some(*id));
            let r = id.roles();
            assert_ne!(r.bg, r.surface);
            assert_ne!(r.surface, r.elevated);
            assert_ne!(r.elevated, r.line);
            assert_ne!(r.text, r.muted);
            assert_ne!(r.muted, r.faint);
            assert_ne!(r.pending, r.accent);
            assert_eq!(r.accent_soft.0, r.accent);
            for other in ALL {
                if other != id {
                    assert_ne!(r.accent, other.roles().accent);
                    if *id != ThemeId::Noctalia && *other != ThemeId::Noctalia {
                        assert_ne!(r.bg, other.roles().bg);
                    }
                }
            }
        }
        assert_eq!(ThemeId::from_name("unknown"), None);
        assert_eq!(ThemeId::default(), ThemeId::Gruvbox);
    }
}
