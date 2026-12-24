//! tabula — a chromeless, keyboard-first note taker built on GPUI.
//!
//! Reuses `tabula-core` for Markdown block handling, sealed SQLite storage,
//! File mode, and Typst PDF export. The editor keeps one authoritative Markdown
//! source buffer: the block holding the caret renders as source, every other
//! block renders formatted, and one logical selection plus one edit history
//! span all blocks.
//!
//! Module map:
//! - [`model`] — the pure editor model (buffer, selection, history, IME).
//! - [`editor`] — the GPUI entity: actions, keymap, mouse, clipboard, the
//!   `EntityInputHandler` seam, File-mode saves.
//! - [`note_element`] — the custom `Element`: Leaf's Focus-mode layout and
//!   paint, driven from source ranges.
//! - [`theme`] — the Leaf canvas's authored token rows and glass depth helpers.
//! - [`noctalia`] — live Noctalia desktop palette loader & fingerprint watcher.
//! - [`config`] — XDG app config (`theme`, `font_scale`, `glass`, `glass_opacity`, `folding`, `keyring`, `ipc`).
//! - [`ctl`] — `tabula ctl` CLI client with cold OS-keyring fallback.
//! - [`ipc`] — GPUI Unix socket IPC server, event bus, and request dispatcher.
//! - [`keyring`] — OS Secret Service (`org.freedesktop.secrets`) integration via `oo7`.
//! - [`syntax`] — authored fence colors (the canvas's `--color-syn-*` roles).

pub mod config;
pub mod ctl;
pub mod editor;
pub mod fonts;
pub mod ipc;
pub mod keyring;
pub mod model;
pub mod noctalia;
pub mod note_element;
mod overlays;
pub mod syntax;
pub mod theme;

pub(crate) fn hex_alpha(hex: u32, alpha: f32) -> gpui::Rgba {
    let a = (alpha.clamp(0.0, 1.0) * 255.0).round() as u32;
    gpui::rgba((hex << 8) | a)
}

pub(crate) fn scaled_px(base: f32, scale: f32) -> gpui::Pixels {
    gpui::px((base * scale).round().max(10.0))
}
