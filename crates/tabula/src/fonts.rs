//! Embedded typefaces shared by GPUI text shaping and Typst PDF export.

use std::borrow::Cow;

use gpui::App;

pub const SOURCE_SERIF_REGULAR: &[u8] = include_bytes!("../assets/fonts/SourceSerif4-Regular.ttf");
pub const SOURCE_SERIF_ITALIC: &[u8] = include_bytes!("../assets/fonts/SourceSerif4-Italic.ttf");
pub const SOURCE_SERIF_SEMIBOLD: &[u8] =
    include_bytes!("../assets/fonts/SourceSerif4-SemiBold.ttf");
pub const JETBRAINS_MONO_REGULAR: &[u8] =
    include_bytes!("../assets/fonts/JetBrainsMono-Regular.ttf");
pub const JETBRAINS_MONO_MEDIUM: &[u8] = include_bytes!("../assets/fonts/JetBrainsMono-Medium.ttf");

/// All embedded TTF slices for `tabula_core::pdf::compile`.
pub const EMBEDDED_FONTS: &[&[u8]] = &[
    SOURCE_SERIF_REGULAR,
    SOURCE_SERIF_ITALIC,
    SOURCE_SERIF_SEMIBOLD,
    JETBRAINS_MONO_REGULAR,
    JETBRAINS_MONO_MEDIUM,
];

/// Registers Tabula's bundled fonts with GPUI's text system.
pub fn load_fonts(cx: &mut App) {
    let fonts: Vec<Cow<'static, [u8]>> = EMBEDDED_FONTS.iter().map(|&b| b.into()).collect();
    cx.text_system()
        .add_fonts(fonts)
        .expect("failed to register tabula's fonts");
}
