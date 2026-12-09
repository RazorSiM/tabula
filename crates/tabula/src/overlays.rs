//! Overlays, lock prompt, status line, Outline pane, and All Notes surface.

use gpui::{Context, CursorStyle, MouseButton, SharedString, div, prelude::*, px, rgb};

use crate::editor::{
    AllNotesState, BACKUP_COMMAND, DELETE_COMMAND, EXPORT_ALL_COMMAND, Editor, ExportKind,
    FOLDING_COMMAND, FindState, GLASS_COMMAND, IMAGE_COMMAND, IMPORT_COMMAND, KEYMAP, LOCK_COMMAND,
    LockPrompt, LockRefusal, NEW_COMMAND, Overlay, PaletteCommand, PaletteState, REKEY_COMMAND,
    TABLE_FOLD_WIDTH, now_secs,
};
use crate::model::EditorModel;
use crate::theme::{self, Roles, ThemeId, leaf};
use crate::{hex_alpha, scaled_px};

const OUTLINE_WIDTH: f32 = 240.0;

fn modal_shadow(glass: bool) -> Vec<gpui::BoxShadow> {
    vec![
        gpui::BoxShadow::new(
            px(0.),
            px(16.),
            hex_alpha(0x000000, if glass { 0.45 } else { 0.35 }).into(),
        )
        .blur_radius(px(40.)),
    ]
}

pub(crate) fn passphrase_surface(
    lock: &LockPrompt,
    caret_visible: bool,
    scale: f32,
    glass: bool,
    opacity: f32,
    roles: Roles,
) -> impl gpui::IntoElement {
    let eyebrow = if lock.rekey {
        "tabula · change passphrase"
    } else if lock.choosing {
        "tabula · first launch"
    } else {
        "tabula · sealed"
    };
    let want = if lock.rekey {
        "choose a new passphrase"
    } else if lock.choosing {
        "choose a passphrase"
    } else {
        "unlock the store"
    };
    let acts = if !lock.choosing {
        if lock.cancellable {
            "↵ unlock · esc cancels"
        } else {
            "↵ unlock"
        }
    } else if lock.again.is_some() {
        if lock.rekey {
            "↵ update passphrase"
        } else {
            "↵ seal the store"
        }
    } else if lock.cancellable {
        "↵ next · esc cancels"
    } else {
        "↵ next"
    };

    let first_mask = "•".repeat(lock.first.chars().count());
    let first_active = lock.again.is_none();
    let mut first_row = div()
        .flex()
        .items_center()
        .w_full()
        .h(px(46.))
        .font_family("JetBrains Mono")
        .text_size(scaled_px(24.0, scale))
        .text_color(rgb(if first_active {
            roles.text
        } else {
            roles.muted
        }));
    if !first_mask.is_empty() {
        first_row = first_row.child(first_mask);
    } else if first_active {
        first_row = first_row.child(
            div()
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::RAW_SIZE, scale))
                .text_color(rgb(roles.faint))
                .child("passphrase"),
        );
    }
    if first_active && caret_visible {
        first_row = first_row.child(div().w(px(1.5)).h(px(26.)).bg(rgb(roles.accent)));
    }

    let (bg_hex, bg_alpha) = roles.ground_bg(glass, opacity);
    let (modal_hex, modal_alpha) = roles.modal_bg(glass, opacity);
    let (edge_hex, edge_alpha) = roles.edge_accent(glass);
    let (line_hex, line_alpha) = roles.edge(glass);

    let mut col = div()
        .w_full()
        .max_w(px(460.))
        .p(px(28.))
        .rounded(px(leaf::GLASS_RADIUS))
        .bg(hex_alpha(modal_hex, modal_alpha))
        .border_1()
        .border_color(hex_alpha(edge_hex, edge_alpha))
        .shadow(modal_shadow(glass))
        .flex()
        .flex_col()
        .gap(px(18.))
        .child(
            div()
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.muted))
                .child(eyebrow),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .w_full()
                .child(first_row)
                .child(div().w_full().h(px(1.)).bg(hex_alpha(line_hex, line_alpha))),
        );

    if let Some(second) = &lock.again {
        let second_mask = "•".repeat(second.chars().count());
        let mut second_row = div()
            .flex()
            .items_center()
            .w_full()
            .h(px(46.))
            .font_family("JetBrains Mono")
            .text_size(scaled_px(24.0, scale))
            .text_color(rgb(roles.text));
        if second_mask.is_empty() {
            if caret_visible {
                second_row = second_row.child(div().w(px(1.5)).h(px(26.)).bg(rgb(roles.accent)));
            }
            second_row = second_row.child(
                div()
                    .ml(px(6.))
                    .text_size(scaled_px(leaf::RAW_SIZE, scale))
                    .text_color(rgb(roles.muted))
                    .child("type it again"),
            );
        } else {
            second_row = second_row.child(second_mask);
            if caret_visible {
                second_row = second_row.child(div().w(px(1.5)).h(px(26.)).bg(rgb(roles.accent)));
            }
        }
        col = col
            .child(
                div()
                    .font_family("JetBrains Mono")
                    .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                    .text_color(rgb(roles.muted))
                    .child("once more"),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .w_full()
                    .child(second_row)
                    .child(div().w_full().h(px(1.)).bg(hex_alpha(line_hex, line_alpha))),
            );
    } else if let Some(why) = lock.refused {
        let msg = match why {
            LockRefusal::Wrong => "that passphrase does not open this store",
            LockRefusal::Empty => "a passphrase is needed",
            LockRefusal::Mismatch => "the two passphrases do not match",
            LockRefusal::Locked => "this store is already open in another window",
        };
        col = col.child(
            div()
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.pending))
                .child(msg),
        );
    }

    col = col.child(
        div()
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .font_family("JetBrains Mono")
            .text_size(scaled_px(leaf::STATUS_SIZE, scale))
            .text_color(rgb(roles.muted))
            .child(want)
            .child(acts),
    );

    div()
        .flex()
        .items_center()
        .justify_center()
        .px(px(24.))
        .size_full()
        .bg(hex_alpha(bg_hex, bg_alpha))
        .child(col)
}

/// The mono status line (the canvas's 26px StatusLine: title, save dot,
/// optional `file` chip, word count, `?` cap).
#[allow(clippy::too_many_arguments)]
pub(crate) fn status_line(
    title: SharedString,
    words: usize,
    dirty: bool,
    is_file: bool,
    status_echo: Option<(String, String)>,
    scale: f32,
    glass: bool,
    opacity: f32,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let mut left = div().flex().min_w_0().items_center().gap(px(9.));
    if is_file {
        left = left.child(
            div()
                .flex_shrink_0()
                .border_1()
                .border_color(rgb(roles.line))
                .rounded(px(3.))
                .px(px(5.))
                .text_color(rgb(roles.text))
                .debug_selector(|| "file-chip".to_owned())
                .child("file"),
        );
    }
    left = left.child(div().min_w_0().truncate().child(title)).child(
        // The save dot: the only amber in the app when dirty.
        div()
            .flex_shrink_0()
            .size(px(leaf::SAVE_DOT))
            .rounded_full()
            .bg(rgb(if dirty { roles.pending } else { roles.known })),
    );
    if let Some((label, path)) = status_echo {
        left = left.child(
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(px(5.))
                .child(div().text_color(rgb(roles.accent)).child(label))
                .child(div().text_color(rgb(roles.faint)).child("·"))
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_color(rgb(roles.faint))
                        .child(path),
                ),
        );
    }

    let (surf_hex, surf_alpha) = roles.surface_bg(glass, opacity);
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);

    div()
        .flex()
        .items_center()
        .justify_between()
        .gap(px(9.))
        .flex_shrink_0()
        .h(scaled_px(leaf::STATUS_HEIGHT, scale))
        .px(px(13.))
        .border_t_1()
        .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
        .bg(hex_alpha(surf_hex, surf_alpha))
        .font_family("JetBrains Mono")
        .text_size(scaled_px(leaf::STATUS_SIZE, scale))
        .text_color(rgb(roles.muted))
        .child(left)
        .child(
            div()
                .flex()
                .items_center()
                .flex_shrink_0()
                .gap(px(9.))
                .debug_selector(|| "status-summary".to_owned())
                .child(format!("{words} words"))
                .child(
                    // The keymap hint cap: 3px radius, mono, clickable.
                    div()
                        .id("keycap")
                        .border_1()
                        .border_color(rgb(roles.line))
                        .rounded(px(3.))
                        .px(px(6.))
                        .cursor(CursorStyle::PointingHand)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                this.overlay = match this.overlay {
                                    Overlay::Keymap => Overlay::None,
                                    _ => Overlay::Keymap,
                                };
                                cx.notify();
                            }),
                        )
                        .child("?"),
                ),
        )
}

fn overlay_backdrop(
    glass: bool,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> gpui::Stateful<gpui::Div> {
    let (scrim_hex, scrim_alpha) = roles.scrim(glass);
    div()
        .id("overlay-backdrop")
        .absolute()
        .inset_0()
        .flex()
        .items_start()
        .justify_center()
        .pt(px(36.))
        .px(px(40.))
        .bg(hex_alpha(scrim_hex, scrim_alpha))
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.overlay = Overlay::None;
                cx.notify();
            }),
        )
}

fn overlay_head(
    title: &str,
    hint: &str,
    scale: f32,
    glass: bool,
    roles: Roles,
) -> impl gpui::IntoElement {
    let (edge_hex, edge_alpha) = roles.edge(glass);
    div()
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(hex_alpha(edge_hex, edge_alpha))
        .font_family("JetBrains Mono")
        .text_size(scaled_px(leaf::STATUS_SIZE, scale))
        .child(div().text_color(rgb(roles.text)).child(title.to_owned()))
        .child(div().text_color(rgb(roles.faint)).child(hint.to_owned()))
}

fn overlay_foot(left: &str, right: &str, scale: f32, roles: Roles) -> impl gpui::IntoElement {
    div()
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .px(px(12.))
        .py(px(6.))
        .font_family("JetBrains Mono")
        .text_size(scaled_px(leaf::STATUS_SIZE, scale))
        .text_color(rgb(roles.faint))
        .child(left.to_owned())
        .child(right.to_owned())
}

pub(crate) fn keymap_overlay(
    scale: f32,
    glass: bool,
    opacity: f32,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let (modal_hex, modal_alpha) = roles.modal_bg(glass, opacity);
    let (edge_hex, edge_alpha) = roles.edge_accent(glass);
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);
    let mut rows = div().flex().flex_col().w_full();
    for (chord, what) in KEYMAP {
        rows = rows.child(
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .w_full()
                .px(px(12.))
                .py(px(6.))
                .border_b_1()
                .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .child(
                    div()
                        .w(px((220.0 * scale).round()))
                        .flex_shrink_0()
                        .text_color(rgb(roles.text))
                        .child((*chord).to_owned()),
                )
                .child(
                    div()
                        .min_w_0()
                        .text_color(rgb(roles.muted))
                        .child((*what).to_owned()),
                ),
        );
    }

    overlay_backdrop(glass, roles, cx).child(
        div()
            .id("keymap-overlay")
            .w_full()
            .max_w(px((660.0 * scale).round()))
            .rounded(px(leaf::GLASS_RADIUS))
            .overflow_hidden()
            .bg(hex_alpha(modal_hex, modal_alpha))
            .border_1()
            .border_color(hex_alpha(edge_hex, edge_alpha))
            .shadow(modal_shadow(glass))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(overlay_head(
                "ctrl+/ · keymap",
                "esc closes",
                scale,
                glass,
                roles,
            ))
            .child(rows)
            .child(overlay_foot(
                "ctrl+/ toggles",
                &format!("{} chords", KEYMAP.len()),
                scale,
                roles,
            )),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn theme_picker_overlay(
    selected: usize,
    active: ThemeId,
    noctalia: Option<&crate::noctalia::NoctaliaPalette>,
    glass: bool,
    opacity: f32,
    scale: f32,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let (modal_hex, modal_alpha) = roles.modal_bg(glass, opacity);
    let (edge_hex, edge_alpha) = roles.edge_accent(glass);
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);
    let (sel_hex, sel_alpha) = roles.row_selected_bg(glass, opacity);
    let mut rows = div().flex().flex_col().w_full();
    for (i, &id) in theme::ALL.iter().enumerate() {
        let row_roles = if id == ThemeId::Noctalia
            && let Some(n) = noctalia
        {
            n.roles
        } else {
            id.roles()
        };
        let is_selected = i == selected;
        let is_active = id == active;
        let mut right = div()
            .flex()
            .items_center()
            .gap(px(5.))
            .child(
                div()
                    .size(px(12.))
                    .rounded(px(leaf::CHECKBOX_RADIUS))
                    .border_1()
                    .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                    .bg(rgb(row_roles.bg)),
            )
            .child(
                div()
                    .size(px(12.))
                    .rounded(px(leaf::CHECKBOX_RADIUS))
                    .bg(rgb(row_roles.text)),
            )
            .child(
                div()
                    .size(px(12.))
                    .rounded(px(leaf::CHECKBOX_RADIUS))
                    .bg(rgb(row_roles.accent)),
            )
            .child(
                div()
                    .size(px(12.))
                    .rounded(px(leaf::CHECKBOX_RADIUS))
                    .bg(rgb(row_roles.syn_str)),
            );
        if is_active {
            right = right.child(
                div()
                    .ml(px(10.))
                    .text_color(rgb(roles.accent))
                    .child("CURRENT"),
            );
        }

        let mut left = div().flex().flex_col().gap(px(2.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .when(id == ThemeId::Noctalia, |d| {
                    d.child(
                        div()
                            .size(px(6.))
                            .rounded_full()
                            .bg(rgb(if noctalia.is_some() {
                                roles.known
                            } else {
                                roles.faint
                            })),
                    )
                })
                .child(
                    div()
                        .text_color(rgb(if is_selected { roles.text } else { roles.muted }))
                        .child(id.name()),
                ),
        );
        if id == ThemeId::Noctalia {
            let sub = match noctalia {
                Some(n) => format!("{} · live", n.scheme_name),
                None => "fallback · no host palette".to_owned(),
            };
            left = left.child(
                div()
                    .text_size(px((10.0 * scale).round().max(9.0)))
                    .text_color(rgb(roles.faint))
                    .child(sub),
            );
        }

        let mut row = div()
            .id(("theme-row", i))
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .px(px(14.))
            .py(px(if id == ThemeId::Noctalia { 9. } else { 7. }))
            .border_b_1()
            .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
            .font_family("JetBrains Mono")
            .text_size(scaled_px(leaf::STATUS_SIZE, scale))
            .cursor(CursorStyle::PointingHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.apply_theme(id, cx);
                }),
            )
            .child(left)
            .child(right);
        if is_selected {
            row = row.bg(hex_alpha(sel_hex, sel_alpha));
        }
        rows = rows.child(row);
        if id == ThemeId::Noctalia {
            rows = rows.child(
                div()
                    .px(px(14.))
                    .py(px(5.))
                    .border_b_1()
                    .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                    .font_family("JetBrains Mono")
                    .text_size(px((9.5 * scale).round().max(9.0)))
                    .text_color(rgb(roles.faint))
                    .child("BUILT-IN PALETTES"),
            );
        }
    }

    let pct = (opacity * 100.0).round() as i32;
    let surface_bar = div()
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .px(px(14.))
        .py(px(8.))
        .border_b_1()
        .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
        .font_family("JetBrains Mono")
        .text_size(scaled_px(leaf::STATUS_SIZE, scale))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .child(div().text_color(rgb(roles.faint)).child("SURFACE"))
                .child(
                    div()
                        .id("surface-glass-btn")
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(leaf::CONTROL_RADIUS))
                        .cursor(CursorStyle::PointingHand)
                        .when(glass, |d| {
                            d.bg(hex_alpha(roles.accent, 0.16))
                                .border_1()
                                .border_color(hex_alpha(edge_hex, edge_alpha))
                                .text_color(rgb(roles.accent))
                        })
                        .when(!glass, |d| d.text_color(rgb(roles.faint)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                if !this.glass {
                                    this.toggle_glass_surface(window, cx);
                                }
                            }),
                        )
                        .child(format!("glass · {pct}%")),
                )
                .child(
                    div()
                        .id("glass-more-btn")
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(leaf::CONTROL_RADIUS))
                        .border_1()
                        .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                        .text_color(rgb(roles.muted))
                        .cursor(CursorStyle::PointingHand)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.adjust_glass_opacity(-0.05, window, cx);
                            }),
                        )
                        .child("-"),
                )
                .child(
                    div()
                        .id("glass-less-btn")
                        .px(px(6.))
                        .py(px(3.))
                        .rounded(px(leaf::CONTROL_RADIUS))
                        .border_1()
                        .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                        .text_color(rgb(roles.muted))
                        .cursor(CursorStyle::PointingHand)
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                this.adjust_glass_opacity(0.05, window, cx);
                            }),
                        )
                        .child("+"),
                )
                .child(
                    div()
                        .id("surface-solid-btn")
                        .px(px(8.))
                        .py(px(3.))
                        .rounded(px(leaf::CONTROL_RADIUS))
                        .cursor(CursorStyle::PointingHand)
                        .when(!glass, |d| {
                            d.bg(hex_alpha(roles.accent, 0.16))
                                .border_1()
                                .border_color(hex_alpha(edge_hex, edge_alpha))
                                .text_color(rgb(roles.accent))
                        })
                        .when(glass, |d| d.text_color(rgb(roles.faint)))
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|this, _, window, cx| {
                                cx.stop_propagation();
                                if this.glass {
                                    this.toggle_glass_surface(window, cx);
                                }
                            }),
                        )
                        .child("solid"),
                ),
        )
        .child(
            div()
                .text_color(rgb(roles.faint))
                .child("G toggle · [ ] opacity"),
        );

    overlay_backdrop(glass, roles, cx).child(
        div()
            .id("theme-picker")
            .w_full()
            .max_w(px(540.))
            .rounded(px(leaf::GLASS_RADIUS))
            .overflow_hidden()
            .bg(hex_alpha(modal_hex, modal_alpha))
            .border_1()
            .border_color(hex_alpha(edge_hex, edge_alpha))
            .shadow(modal_shadow(glass))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(overlay_head("ctrl+t · theme", "esc", scale, glass, roles))
            .child(rows)
            .child(surface_bar)
            .child(overlay_foot(
                "↑↓ move · ↵ apply",
                "ground · ink · accent · string",
                scale,
                roles,
            )),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn palette_overlay(
    p: &PaletteState,
    caret_visible: bool,
    scale: f32,
    glass: bool,
    opacity: f32,
    folding: bool,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let (modal_hex, modal_alpha) = roles.modal_bg(glass, opacity);
    let (edge_hex, edge_alpha) = roles.edge_accent(glass);
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);
    let (sel_hex, sel_alpha) = roles.row_selected_bg(glass, opacity);

    let mut query_row = div()
        .flex()
        .items_center()
        .w_full()
        .px(px(12.))
        .py(px(8.))
        .border_b_1()
        .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
        .font_family("Source Serif 4")
        .text_size(scaled_px(leaf::BODY_SIZE, scale))
        .text_color(rgb(roles.text));
    if p.query.is_empty() {
        if caret_visible {
            query_row = query_row.child(div().w(px(1.)).h(px(18.)).bg(rgb(roles.accent)));
        }
        query_row = query_row.child(
            div()
                .ml(px(6.))
                .text_color(rgb(roles.faint))
                .child("search notes or type a command…"),
        );
    } else {
        query_row = query_row.child(p.query.clone());
        if caret_visible {
            query_row = query_row.child(div().w(px(1.)).h(px(18.)).bg(rgb(roles.accent)));
        }
    }

    let mut rows = div().flex().flex_col().w_full();
    let mut row_idx = 0usize;

    for &cmd in &p.commands {
        let (glyph, label, hint, hint_color) = match cmd {
            PaletteCommand::NewNote => ("›", NEW_COMMAND, "ctrl+n", roles.faint),
            PaletteCommand::InsertImage => ("›", IMAGE_COMMAND, "ctrl+shift+i", roles.faint),
            PaletteCommand::ToggleGlass => {
                let pct = (opacity * 100.0).round() as i32;
                let glass_hint = if glass {
                    format!("on · {pct}%")
                } else {
                    "solid".to_owned()
                };
                rows = rows.child(palette_command_row(
                    row_idx,
                    "›",
                    GLASS_COMMAND,
                    &glass_hint,
                    roles.faint,
                    p.selected == row_idx,
                    scale,
                    glass,
                    opacity,
                    roles,
                    cx,
                ));
                row_idx += 1;
                continue;
            }
            PaletteCommand::ToggleFolding => {
                let hint = if folding { "on · ctrl+." } else { "off" };
                ("›", FOLDING_COMMAND, hint, roles.faint)
            }
            PaletteCommand::Backup => ("›", BACKUP_COMMAND, "run", roles.faint),
            PaletteCommand::ImportMarkdown => ("›", IMPORT_COMMAND, "files", roles.faint),
            PaletteCommand::ExportAll => ("›", EXPORT_ALL_COMMAND, "folder", roles.faint),
            PaletteCommand::ChangePassphrase => ("›", REKEY_COMMAND, "re-key", roles.faint),
            PaletteCommand::Lock => ("›", LOCK_COMMAND, "ctrl+l", roles.faint),
            PaletteCommand::Delete => {
                if p.confirming_delete {
                    (
                        "!",
                        "delete this note? no undo",
                        "↵ yes · esc keeps it",
                        roles.pending,
                    )
                } else {
                    ("!", DELETE_COMMAND, "confirm", roles.faint)
                }
            }
        };
        rows = rows.child(palette_command_row(
            row_idx,
            glyph,
            label,
            hint,
            hint_color,
            p.selected == row_idx,
            scale,
            glass,
            opacity,
            roles,
            cx,
        ));
        row_idx += 1;
    }

    for hit in &p.hits {
        let is_selected = p.selected == row_idx;
        let idx = row_idx;
        let title = if hit.title.is_empty() {
            "untitled".to_owned()
        } else {
            hit.title.clone()
        };
        let mut r = div()
            .id(("palette-row", idx))
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
            .font_family("Source Serif 4")
            .text_size(scaled_px(leaf::BODY_SIZE, scale))
            .cursor(CursorStyle::PointingHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.activate_palette_row(idx, window, cx);
                }),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_color(rgb(if is_selected { roles.text } else { roles.muted }))
                    .child(title),
            );
        if is_selected {
            r = r.bg(hex_alpha(sel_hex, sel_alpha));
        }
        rows = rows.child(r);
        row_idx += 1;
    }

    if p.create_query {
        let q = p.query.trim();
        rows = rows.child(palette_command_row(
            row_idx,
            "›",
            &format!("new note · \"{q}\""),
            "create",
            roles.faint,
            p.selected == row_idx,
            scale,
            glass,
            opacity,
            roles,
            cx,
        ));
    }

    if p.total_rows() == 0 {
        rows = rows.child(
            div()
                .px(px(12.))
                .py(px(10.))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.faint))
                .child("no matching notes"),
        );
    }

    let foot_left = p.backup_notice.as_deref().unwrap_or("↑↓ move · ↵ open");
    let foot_right = format!(
        "{} {}",
        p.hits.len(),
        if p.hits.len() == 1 { "hit" } else { "hits" }
    );

    overlay_backdrop(glass, roles, cx).child(
        div()
            .id("palette-overlay")
            .w_full()
            .max_w(px(540.))
            .rounded(px(leaf::GLASS_RADIUS))
            .overflow_hidden()
            .bg(hex_alpha(modal_hex, modal_alpha))
            .border_1()
            .border_color(hex_alpha(edge_hex, edge_alpha))
            .shadow(modal_shadow(glass))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(overlay_head("ctrl+p · palette", "esc", scale, glass, roles))
            .child(query_row)
            .child(rows)
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .w_full()
                    .px(px(12.))
                    .py(px(6.))
                    .font_family("JetBrains Mono")
                    .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                    .child(
                        div()
                            .text_color(rgb(if p.backup_notice.is_some() {
                                roles.accent
                            } else {
                                roles.faint
                            }))
                            .child(foot_left.to_owned()),
                    )
                    .child(div().text_color(rgb(roles.faint)).child(foot_right)),
            ),
    )
}

#[allow(clippy::too_many_arguments)]
fn palette_command_row(
    idx: usize,
    glyph: &str,
    label: &str,
    hint: &str,
    hint_color: u32,
    is_selected: bool,
    scale: f32,
    glass: bool,
    opacity: f32,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);
    let (sel_hex, sel_alpha) = roles.row_selected_bg(glass, opacity);
    let mut r = div()
        .id(("palette-row", idx))
        .flex()
        .items_center()
        .justify_between()
        .w_full()
        .px(px(12.))
        .py(px(6.))
        .border_b_1()
        .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
        .font_family("JetBrains Mono")
        .text_size(scaled_px(leaf::RAW_SIZE, scale))
        .cursor(CursorStyle::PointingHand)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, _, window, cx| {
                cx.stop_propagation();
                this.activate_palette_row(idx, window, cx);
            }),
        )
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(div().text_color(rgb(roles.accent)).child(glyph.to_owned()))
                .child(div().text_color(rgb(roles.text)).child(label.to_owned())),
        )
        .child(
            div()
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(hint_color))
                .child(hint.to_owned()),
        );
    if is_selected {
        r = r.bg(hex_alpha(sel_hex, sel_alpha));
    }
    r
}

pub(crate) fn outline_pane(
    model: &EditorModel,
    scale: f32,
    glass: bool,
    opacity: f32,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let (surf_hex, surf_alpha) = roles.surface_bg(glass, opacity);
    let (edge_hex, edge_alpha) = roles.edge(glass);
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);
    let (sel_hex, sel_alpha) = roles.row_selected_bg(glass, opacity);
    let spans = model.spans();
    let active_block = model.active_block_in(&spans);
    let entries: Vec<(usize, usize, tabula_core::Heading)> = spans
        .iter()
        .enumerate()
        .filter_map(|(idx, span)| {
            tabula_core::heading(&model.source[span.content.clone()])
                .map(|h| (idx, span.content.start, h))
        })
        .collect();
    let current = entries.iter().rposition(|(idx, _, _)| *idx <= active_block);

    let mut list = div()
        .id("outline-list")
        .overflow_y_scroll()
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .gap(px(2.));
    if entries.is_empty() {
        list = list.child(
            div()
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.faint))
                .child("no headings"),
        );
    } else {
        for (i, (_, byte_start, h)) in entries.iter().enumerate() {
            let here = current == Some(i);
            let indent = (h.level.saturating_sub(1) as f32) * 12.0;
            let target = *byte_start;
            let mut row = div()
                .id(("outline-row", i))
                .debug_selector(move || format!("outline-row-{i}"))
                .w_full()
                .pl(px(8.0 + indent))
                .pr(px(8.0))
                .py(px(4.0))
                .font_family("Source Serif 4")
                .text_size(scaled_px(13.5, scale))
                .truncate()
                .cursor(CursorStyle::PointingHand)
                .text_color(rgb(if here { roles.accent } else { roles.muted }))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        cx.stop_propagation();
                        this.model.set_caret(target);
                        this.after_selection_change(window, cx);
                    }),
                )
                .child(h.text.clone());
            if here {
                row = row
                    .rounded(px(leaf::CONTROL_RADIUS))
                    .bg(hex_alpha(sel_hex, sel_alpha));
            }
            list = list.child(row);
        }
    }

    let count_label = format!(
        "{} {}",
        entries.len(),
        if entries.len() == 1 {
            "heading"
        } else {
            "headings"
        }
    );

    div()
        .id("outline-pane")
        .flex()
        .flex_col()
        .flex_shrink_0()
        .w(px(OUTLINE_WIDTH))
        .h_full()
        .bg(hex_alpha(surf_hex, surf_alpha))
        .border_l_1()
        .border_color(hex_alpha(edge_hex, edge_alpha))
        .px(px(14.))
        .py(px(18.))
        .gap(px(10.))
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.faint))
                .child("THIS NOTE"),
        )
        .child(list)
        .child(
            div()
                .pt(px(8.))
                .border_t_1()
                .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.faint))
                .child(count_label),
        )
}

pub(crate) fn all_notes_visible_rows(viewport_height: gpui::Pixels, scale: f32) -> usize {
    let chrome = 136.0 * scale;
    let row_h = (42.0 * scale).max(32.0);
    let avail = (viewport_height.as_f32() - chrome).max(row_h);
    (avail / row_h).floor().max(1.0) as usize
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn all_notes_surface(
    a: &AllNotesState,
    viewport_width: gpui::Pixels,
    viewport_height: gpui::Pixels,
    caret_visible: bool,
    scale: f32,
    glass: bool,
    opacity: f32,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let narrow = viewport_width < px(TABLE_FOLD_WIDTH);
    let visible_rows = all_notes_visible_rows(viewport_height, scale);
    let start = a
        .scroll_offset
        .min(a.rows.len().saturating_sub(visible_rows));
    let end = (start + visible_rows).min(a.rows.len());
    let now = now_secs();
    let (bg_hex, bg_alpha) = roles.ground_bg(glass, opacity);
    let (edge_hex, edge_alpha) = roles.edge(glass);
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);
    let (edge_acc_hex, edge_acc_alpha) = roles.edge_accent(glass);
    let (sel_hex, sel_alpha) = roles.row_selected_bg(glass, opacity);
    let (surf_hex, surf_alpha) = roles.surface_bg(glass, opacity);

    let mut filter_row = div()
        .flex()
        .items_center()
        .w_full()
        .px(px(16.))
        .py(px(10.))
        .border_b_1()
        .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
        .font_family("Source Serif 4")
        .text_size(scaled_px(leaf::BODY_SIZE, scale))
        .text_color(rgb(roles.text));
    if a.query.is_empty() {
        if caret_visible {
            filter_row = filter_row.child(div().w(px(1.)).h(px(18.)).bg(rgb(roles.accent)));
        }
        filter_row = filter_row.child(
            div()
                .ml(px(6.))
                .text_color(rgb(roles.faint))
                .child("filter all notes…"),
        );
    } else {
        filter_row = filter_row.child(a.query.clone());
        if caret_visible {
            filter_row = filter_row.child(div().w(px(1.)).h(px(18.)).bg(rgb(roles.accent)));
        }
    }

    let mut list = div().flex().flex_col().flex_1().min_h_0().overflow_hidden();
    if a.rows.is_empty() {
        list = list.child(
            div()
                .px(px(16.))
                .py(px(14.))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.faint))
                .child(if a.query.trim().is_empty() {
                    "no notes yet"
                } else {
                    "no matches"
                }),
        );
    } else {
        for (i, listed) in a.rows[start..end]
            .iter()
            .enumerate()
            .map(|(k, r)| (start + k, r))
        {
            let is_selected = i == a.selected;
            let rank = format!("{:02}", i + 1);
            let title = if listed.title.is_empty() {
                "untitled".to_owned()
            } else {
                listed.title.clone()
            };
            let tags: String = listed
                .tags
                .split_whitespace()
                .map(|t| format!("#{t}"))
                .collect::<Vec<_>>()
                .join(" ");
            let edited = if narrow {
                tabula_core::relative_date(now - listed.updated_at)
            } else {
                tabula_core::short_date(listed.updated_at)
            };

            let mut row = div()
                .id(("all-notes-row", i))
                .flex()
                .items_center()
                .w_full()
                .px(px(16.))
                .py(px(8.))
                .border_b_1()
                .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.open_all_notes_row(i, cx);
                    }),
                )
                .child(
                    div()
                        .w(px(36.))
                        .flex_shrink_0()
                        .font_family("JetBrains Mono")
                        .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                        .text_color(rgb(roles.faint))
                        .child(rank),
                );

            if narrow {
                let mut left_col = div().flex().flex_col().flex_1().min_w_0().child(
                    div()
                        .truncate()
                        .font_family("Source Serif 4")
                        .text_size(scaled_px(leaf::BODY_SIZE, scale))
                        .text_color(rgb(if is_selected {
                            roles.accent
                        } else {
                            roles.text
                        }))
                        .child(title),
                );
                if !tags.is_empty() {
                    left_col = left_col.child(
                        div()
                            .truncate()
                            .font_family("JetBrains Mono")
                            .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                            .text_color(rgb(roles.muted))
                            .child(tags),
                    );
                }
                row = row.child(left_col).child(
                    div()
                        .flex_shrink_0()
                        .ml(px(8.))
                        .font_family("JetBrains Mono")
                        .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                        .text_color(rgb(roles.faint))
                        .child(edited),
                );
            } else {
                row = row
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .pr(px(12.))
                            .font_family("Source Serif 4")
                            .text_size(scaled_px(leaf::BODY_SIZE, scale))
                            .text_color(rgb(if is_selected {
                                roles.accent
                            } else {
                                roles.text
                            }))
                            .child(title),
                    )
                    .child(
                        div()
                            .w(px(160.))
                            .flex_shrink_0()
                            .truncate()
                            .font_family("JetBrains Mono")
                            .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                            .text_color(rgb(roles.accent))
                            .child(tags),
                    )
                    .child(
                        div()
                            .w(px(80.))
                            .flex_shrink_0()
                            .flex()
                            .justify_end()
                            .font_family("JetBrains Mono")
                            .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                            .text_color(rgb(roles.faint))
                            .child(edited),
                    );
            }

            if is_selected {
                row = row.bg(hex_alpha(sel_hex, sel_alpha));
            }
            list = list.child(row);
        }
    }

    let foot_left = if a.rows.len() > visible_rows {
        format!(
            "{}–{} of {} ({} total) · typing filters, ↑↓/wheel scrolls",
            start + 1,
            end,
            a.rows.len(),
            a.total
        )
    } else {
        format!(
            "{} of {} · typing goes to the filter, ↓ drops into the rows",
            a.rows.len(),
            a.total
        )
    };

    div()
        .id("all-notes-surface")
        .flex_1()
        .min_h_0()
        .w_full()
        .flex()
        .flex_col()
        .bg(hex_alpha(bg_hex, bg_alpha))
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .px(px(16.))
                .py(px(10.))
                .border_b_1()
                .border_color(hex_alpha(edge_hex, edge_alpha))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .child(
                    div()
                        .text_color(rgb(roles.text))
                        .child("ctrl+o · all notes"),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(12.))
                        .child(
                            div()
                                .id("all-notes-new-btn")
                                .px(px(8.))
                                .py(px(3.))
                                .rounded(px(leaf::CONTROL_RADIUS))
                                .bg(hex_alpha(roles.accent, 0.16))
                                .border_1()
                                .border_color(hex_alpha(edge_acc_hex, edge_acc_alpha))
                                .text_color(rgb(roles.accent))
                                .cursor(CursorStyle::PointingHand)
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.create_new_note("", cx);
                                    }),
                                )
                                .child("+ new"),
                        )
                        .child(div().text_color(rgb(roles.faint)).child("esc")),
                ),
        )
        .child(filter_row)
        .child(list)
        .child(
            div()
                .flex()
                .items_center()
                .justify_between()
                .w_full()
                .px(px(16.))
                .py(px(8.))
                .bg(hex_alpha(surf_hex, surf_alpha))
                .border_t_1()
                .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.faint))
                .child(foot_left)
                .child("ctrl+n new · rank is recency"),
        )
}

pub(crate) fn export_picker_overlay(
    selected: usize,
    source: &str,
    scale: f32,
    glass: bool,
    opacity: f32,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let (modal_hex, modal_alpha) = roles.modal_bg(glass, opacity);
    let (edge_hex, edge_alpha) = roles.edge_accent(glass);
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);
    let (sel_hex, sel_alpha) = roles.row_selected_bg(glass, opacity);
    let kinds = [
        (
            ExportKind::Markdown,
            "markdown",
            "raw markdown source verbatim — frontmatter only if you wrote it",
        ),
        (
            ExportKind::Pdf,
            "PDF",
            "self-contained Typst PDF with selectable text and embedded images",
        ),
    ];

    let mut rows = div().flex().flex_col().w_full();
    for (i, (kind, name, desc)) in kinds.into_iter().enumerate() {
        let is_selected = i == selected;
        let mut row = div()
            .id(("export-row", i))
            .flex()
            .items_center()
            .justify_between()
            .w_full()
            .px(px(12.))
            .py(px(8.))
            .border_b_1()
            .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
            .cursor(CursorStyle::PointingHand)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.trigger_export(kind, cx);
                }),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.))
                    .child(
                        div()
                            .font_family("Source Serif 4")
                            .text_size(scaled_px(leaf::BODY_SIZE, scale))
                            .text_color(rgb(if is_selected { roles.text } else { roles.muted }))
                            .child(name),
                    )
                    .child(
                        div()
                            .font_family("Source Serif 4")
                            .text_size(scaled_px(14.0, scale))
                            .text_color(rgb(roles.muted))
                            .child(desc),
                    ),
            );
        if is_selected {
            row = row.bg(hex_alpha(sel_hex, sel_alpha)).child(
                div()
                    .font_family("JetBrains Mono")
                    .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                    .text_color(rgb(roles.accent))
                    .child("selected"),
            );
        }
        rows = rows.child(row);
    }

    let file = if selected == 0 {
        tabula_core::export::file_name(source)
    } else {
        tabula_core::export::pdf_file_name(source)
    };
    let words = source.split_whitespace().count();
    let kb = source.len().div_ceil(1024);
    let count = format!("{words} words · {kb} KB · ↵ write");

    overlay_backdrop(glass, roles, cx).child(
        div()
            .id("export-picker")
            .w_full()
            .max_w(px(520.))
            .rounded(px(leaf::GLASS_RADIUS))
            .overflow_hidden()
            .bg(hex_alpha(modal_hex, modal_alpha))
            .border_1()
            .border_color(hex_alpha(edge_hex, edge_alpha))
            .shadow(modal_shadow(glass))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(overlay_head("ctrl+e · export", "esc", scale, glass, roles))
            .child(rows)
            .child(overlay_foot(&file, &count, scale, roles)),
    )
}

pub(crate) fn find_bar(
    f: &FindState,
    caret_visible: bool,
    scale: f32,
    glass: bool,
    opacity: f32,
    roles: Roles,
    cx: &mut Context<Editor>,
) -> impl gpui::IntoElement {
    let (modal_hex, modal_alpha) = roles.modal_bg(glass, opacity);
    let (edge_hex, edge_alpha) = roles.edge_accent(glass);
    let (edge_soft_hex, edge_soft_alpha) = roles.edge_soft(glass);
    let count_label = if f.query.is_empty() {
        "find".to_owned()
    } else if f.matches.is_empty() {
        "0 matches".to_owned()
    } else {
        format!("{} / {}", f.current + 1, f.matches.len())
    };

    let mut query_box = div()
        .flex()
        .items_center()
        .flex_1()
        .min_w_0()
        .overflow_hidden()
        .font_family("JetBrains Mono")
        .text_size(scaled_px(leaf::STATUS_SIZE, scale))
        .text_color(rgb(roles.text));
    if f.query.is_empty() {
        if caret_visible {
            query_box = query_box.child(div().w(px(1.)).h(px(15.)).bg(rgb(roles.accent)));
        }
        query_box = query_box.child(
            div()
                .ml(px(4.))
                .text_color(rgb(roles.faint))
                .child("find in note…"),
        );
    } else {
        query_box = query_box.child(f.query.clone());
        if caret_visible {
            query_box = query_box.child(div().w(px(1.)).h(px(15.)).bg(rgb(roles.accent)));
        }
    }

    div()
        .id("find-bar")
        .absolute()
        .top(px(16.))
        .right(px(20.))
        .w(px(340.))
        .rounded(px(leaf::GLASS_RADIUS))
        .bg(hex_alpha(modal_hex, modal_alpha))
        .border_1()
        .border_color(hex_alpha(edge_hex, edge_alpha))
        .shadow(modal_shadow(glass))
        .px(px(10.))
        .py(px(7.))
        .flex()
        .items_center()
        .gap(px(8.))
        .cursor(CursorStyle::Arrow)
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(query_box)
        .child(
            div()
                .flex_shrink_0()
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(if f.matches.is_empty() && !f.query.is_empty() {
                    roles.pending
                } else {
                    roles.faint
                }))
                .child(count_label),
        )
        .child(
            div()
                .id("find-prev-btn")
                .px(px(4.))
                .rounded(px(leaf::CONTROL_RADIUS))
                .border_1()
                .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.muted))
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.step_find(false, window, cx);
                    }),
                )
                .child("↑"),
        )
        .child(
            div()
                .id("find-next-btn")
                .px(px(4.))
                .rounded(px(leaf::CONTROL_RADIUS))
                .border_1()
                .border_color(hex_alpha(edge_soft_hex, edge_soft_alpha))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.muted))
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        cx.stop_propagation();
                        this.step_find(true, window, cx);
                    }),
                )
                .child("↓"),
        )
        .child(
            div()
                .id("find-close-btn")
                .px(px(4.))
                .font_family("JetBrains Mono")
                .text_size(scaled_px(leaf::STATUS_SIZE, scale))
                .text_color(rgb(roles.faint))
                .cursor(CursorStyle::PointingHand)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.overlay = Overlay::None;
                        cx.notify();
                    }),
                )
                .child("×"),
        )
}
