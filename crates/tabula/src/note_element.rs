//! The note surface: a custom GPUI [`Element`] that lays out and paints
//! Leaf's Focus mode straight from the source ranges — the block holding the
//! caret renders as raw source on a framed card, every other block renders
//! formatted, and every decoration (cards, checkboxes, selection bands, caret,
//! IME preedit underline) is driven from byte ranges of the one authoritative
//! buffer.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use comrak::nodes::{AstNode, NodeValue};
use comrak::{Arena, Options as ComrakOptions};
use gpui::{
    App, Bounds, Element, ElementId, Entity, GlobalElementId, Hsla, LayoutId, PaintQuad, Pixels,
    Point, RenderImage, SharedString, Size, StrikethroughStyle, TextAlign, TextRun, UnderlineStyle,
    Window, fill, point, px, quad, rgb, size,
};

use crate::editor::{Editor, Overlay};
use crate::model::{
    BlockKind, BlockSpan, EditorModel, is_foldable, is_task_prefix, ordered_prefix_len,
    parse_quote_prefix, parse_standalone_image, section_of,
};
use crate::syntax::{Role, highlight_block};
use crate::theme::{Roles, leaf};
use crate::{hex_alpha, scaled_px};

/// Cached decoded image ready for GPUI painting.
#[derive(Clone, Debug)]
pub enum CachedImage {
    Loaded {
        image: Arc<RenderImage>,
        width: f32,
        height: f32,
    },
    Error(String),
}

/// A clickable link span inside a laid-out line (display UTF-8 byte range + URL).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LinkSpan {
    pub display_range: Range<usize>,
    pub url: String,
}

/// An image laid out inside a block in content coordinates.
#[derive(Clone, Debug)]
pub struct LaidOutImage {
    pub bounds: Bounds<Pixels>,
    pub image: Arc<RenderImage>,
}

/// The whole laid-out note, in content coordinates (y grows from the top of
/// the element, before the scroll offset is applied). Kept on the editor
/// after every paint for hit-testing, caret motion and tests.
#[derive(Debug)]
pub struct NoteLayout {
    pub column_x: Pixels,
    pub column_w: Pixels,
    eyebrow: Option<gpui::WrappedLine>,
    eyebrow_line_height: Pixels,
    pub blocks: Vec<LaidOutBlock>,
    pub content_height: Pixels,
    pub viewport: Size<Pixels>,
}

#[derive(Debug)]
pub struct LaidOutBlock {
    pub span: BlockSpan,
    pub active: bool,
    /// Outer bounds (content coords) used for hit-testing.
    pub bounds: Bounds<Pixels>,
    /// The card rect (elevated ground + accent left border), when the block
    /// paints on one.
    pub card: Option<Bounds<Pixels>>,
    pub line_height: Pixels,
    pub lines: Vec<LaidOutLine>,
    pub checkboxes: Vec<Checkbox>,
    /// Decorative rules/rails `(bounds, rgb_hex)` (blockquote left rail, horizontal rule, table dividers).
    pub rails: Vec<(Bounds<Pixels>, u32)>,
    /// Gutter markers for bullet/ordered lists: `(shaped, content_pos, line_height)`.
    pub gutter_labels: Vec<(gpui::WrappedLine, Point<Pixels>, Pixels)>,
    /// Framed card bounds for image borders and missing-image cards.
    pub frame_cards: Vec<Bounds<Pixels>>,
    /// Decoded images painted in content coordinates.
    pub images: Vec<LaidOutImage>,
    /// The `▾` / `▸` beside a heading with a section to fold (GLOSSARY: Fold): a click there
    /// folds it or opens it.
    pub fold_marker: Option<Bounds<Pixels>>,
}

#[derive(Debug)]
pub struct Checkbox {
    pub bounds: Bounds<Pixels>,
    pub done: bool,
    pub line_source_start: usize,
}

/// One logical display line. When `source_map` is `None`, `text` is verbatim
/// `source[source_start..source_start + text.len()]`; when `Some(map)`,
/// `map[idx]` maps each display UTF-8 byte index to its exact source byte offset.
#[derive(Debug)]
pub struct LaidOutLine {
    pub text: SharedString,
    pub shaped: Option<gpui::WrappedLine>,
    pub rows: usize,
    /// Source byte offset of `text[0]`.
    pub source_start: usize,
    /// Optional display-byte -> source-byte map (`len == text.len() + 1`).
    pub source_map: Option<Vec<usize>>,
    /// Top of the line's first row (content coords).
    pub y: Pixels,
    /// X offset from the column's left edge where the line's text starts.
    pub x: Pixels,
    /// Clickable link spans within `text`.
    pub links: Vec<LinkSpan>,
}

impl LaidOutLine {
    pub fn display_to_source(&self, idx: usize) -> usize {
        if let Some(map) = &self.source_map {
            map.get(idx)
                .copied()
                .unwrap_or_else(|| *map.last().unwrap_or(&self.source_start))
        } else {
            self.source_start + idx.min(self.text.len())
        }
    }

    pub fn source_to_display(&self, offset: usize) -> usize {
        if let Some(map) = &self.source_map {
            if offset >= *map.last().unwrap_or(&self.source_start) {
                return self.text.len();
            }
            let mut best = 0;
            for (i, _) in self.text.char_indices() {
                if map[i] <= offset {
                    best = i;
                } else {
                    break;
                }
            }
            best
        } else {
            offset
                .saturating_sub(self.source_start)
                .min(self.text.len())
        }
    }

    /// Source byte range and x origin of a visual row in the unwrapped line.
    fn row_geometry(&self, row: usize) -> (Range<usize>, Pixels) {
        let Some(shaped) = &self.shaped else {
            return (self.source_start..self.source_start, px(0.));
        };
        let boundaries = shaped.wrap_boundaries();
        let glyph_at = |index: usize| {
            boundaries
                .get(index)
                .map(|boundary| &shaped.runs()[boundary.run_ix].glyphs[boundary.glyph_ix])
        };
        let start = row.checked_sub(1).and_then(glyph_at);
        let start_index = start.map_or(0, |glyph| glyph.index);
        let end_index = glyph_at(row).map_or(self.text.len(), |glyph| glyph.index);
        (
            self.display_to_source(start_index)..self.display_to_source(end_index),
            start.map_or(px(0.), |glyph| glyph.position.x),
        )
    }
}

/// One segment of styled text while composing a block's runs.
#[derive(Clone, Debug)]
struct Segment {
    len: usize,
    color: Hsla,
    underline: bool,
}

/// The element itself: `NoteElement(entity)`.
pub struct NoteElement(pub Entity<Editor>);

impl Element for NoteElement {
    type RequestLayoutState = ();
    type PrepaintState = NotePrepaint;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = gpui::Style::default();
        style.size.width = gpui::relative(1.).into();
        style.size.height = gpui::relative(1.).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let editor = self.0.read(cx);
        let roles = editor.active_roles();
        let focused = editor.focus_handle.is_focused(window);
        let layout = Rc::new(build_layout(
            &editor.model,
            &editor.image_cache,
            &roles,
            bounds.size,
            editor.font_scale,
            editor.folding,
            window,
        ));

        // Keep the caret inside the viewport (the spec's live check: the
        // caret stays visible when switching blocks near the edge).
        let mut scroll_y = editor.scroll_y;
        let max_scroll = (layout.content_height - bounds.size.height).max(px(0.));
        scroll_y = scroll_y.clamp(px(0.), max_scroll);
        if focused
            && editor.reveal_caret
            && let Some((caret_y, caret_h)) = caret_row(&layout, &editor.model)
        {
            let margin = px(8.);
            if caret_y - scroll_y < margin {
                scroll_y = (caret_y - margin).max(px(0.));
            } else if caret_y + caret_h - scroll_y > bounds.size.height - margin {
                scroll_y = (caret_y + caret_h + margin - bounds.size.height).min(max_scroll);
            }
        }
        let caret_quads = caret_quads(
            &layout,
            &editor.model,
            &roles,
            focused && editor.caret_visible,
        );
        let find_quads = match &editor.overlay {
            Overlay::Find(f) => find_quads(&layout, &f.matches, f.current, &roles),
            _ => Vec::new(),
        };
        let selection_quads = selection_quads(&layout, &editor.model, &roles);
        NotePrepaint {
            layout,
            scroll_y,
            caret_quads,
            find_quads,
            selection_quads,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&gpui::InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.0.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            gpui::ElementInputHandler::new(bounds, self.0.clone()),
            cx,
        );

        let layout = prepaint.layout.clone();
        let origin = point(
            bounds.origin.x.round(),
            (bounds.origin.y - prepaint.scroll_y).round(),
        );
        let (roles, glass, glass_opacity) = {
            let editor = self.0.read(cx);
            (editor.active_roles(), editor.glass, editor.glass_opacity)
        };
        let (card_hex, card_alpha) = roles.card_bg(glass, glass_opacity);
        let (edge_hex, edge_alpha) = roles.edge(glass);

        // Ground cards, with 6px rounded corners and a crisp inset accent bar when active.
        for block in &layout.blocks {
            if let Some(card) = block.card {
                let card_rect = card + origin;
                window.paint_quad(quad(
                    card_rect,
                    px(leaf::GLASS_RADIUS),
                    hex_alpha(card_hex, card_alpha),
                    gpui::Edges::all(px(1.)),
                    hex_alpha(edge_hex, edge_alpha),
                    gpui::BorderStyle::Solid,
                ));
                if block.active {
                    let bar_h = (card_rect.size.height - px(10.)).max(px(4.));
                    window.paint_quad(quad(
                        Bounds::new(
                            card_rect.origin + point(px(1.), px(5.)),
                            size(px(leaf::CARD_BORDER), bar_h),
                        ),
                        px(1.),
                        rgb(roles.accent),
                        gpui::Edges::default(),
                        gpui::transparent_black(),
                        gpui::BorderStyle::Solid,
                    ));
                }
            }
        }

        // Find match bands and selection bands, under the text.
        for band in &prepaint.find_quads {
            let mut band = band.clone();
            band.bounds = band.bounds + origin;
            window.paint_quad(band);
        }
        for band in &prepaint.selection_quads {
            let mut band = band.clone();
            band.bounds = band.bounds + origin;
            window.paint_quad(band);
        }

        if let Some(eyebrow) = &layout.eyebrow {
            eyebrow
                .paint(
                    point(origin.x + layout.column_x, origin.y + px(leaf::TOP_PADDING)),
                    layout.eyebrow_line_height,
                    TextAlign::Left,
                    None,
                    window,
                    cx,
                )
                .ok();
        }

        // Decorative rails (blockquotes, horizontal rules, table dividers) and image frames.
        for block in &layout.blocks {
            for &card_bounds in &block.frame_cards {
                window.paint_quad(quad(
                    card_bounds + origin,
                    px(leaf::GLASS_RADIUS),
                    hex_alpha(card_hex, card_alpha),
                    gpui::Edges::all(px(1.)),
                    hex_alpha(edge_hex, edge_alpha),
                    gpui::BorderStyle::Solid,
                ));
            }
            for &(rail_bounds, color) in &block.rails {
                window.paint_quad(fill(rail_bounds + origin, rgb(color)));
            }
            for img in &block.images {
                let dest = img.bounds + origin;
                let _ = window.paint_image(
                    dest,
                    dest,
                    gpui::Corners::all(px(leaf::GLASS_RADIUS)),
                    img.image.clone(),
                    0,
                    false,
                );
            }
        }

        // The text.
        for block in &layout.blocks {
            for (shaped, pos, lh) in &block.gutter_labels {
                shaped
                    .paint(*pos + origin, *lh, TextAlign::Left, None, window, cx)
                    .ok();
            }
            for line in &block.lines {
                if let Some(shaped) = &line.shaped {
                    shaped
                        .paint(
                            point(origin.x + layout.column_x + line.x, origin.y + line.y),
                            block.line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .ok();
                }
            }
        }

        // Checkboxes beside their labels.
        for block in &layout.blocks {
            for checkbox in &block.checkboxes {
                window.paint_quad(quad(
                    checkbox.bounds + origin,
                    px(leaf::CHECKBOX_RADIUS),
                    if checkbox.done {
                        rgb(roles.accent).into()
                    } else {
                        gpui::transparent_black()
                    },
                    gpui::Edges::all(px(1.)),
                    rgb(roles.line),
                    gpui::BorderStyle::Solid,
                ));
            }
        }

        // The caret.
        for caret in &prepaint.caret_quads {
            let mut caret = caret.clone();
            caret.bounds = caret.bounds + origin;
            window.paint_quad(caret);
        }

        self.0.update(cx, |editor, _| {
            editor.last_layout = Some(layout);
            editor.last_bounds = Some(bounds);
            editor.scroll_y = prepaint.scroll_y;
            editor.reveal_caret = false;
        });
    }
}

pub struct NotePrepaint {
    layout: Rc<NoteLayout>,
    scroll_y: Pixels,
    caret_quads: Vec<PaintQuad>,
    find_quads: Vec<PaintQuad>,
    selection_quads: Vec<PaintQuad>,
}

// ---- Layout ----

fn shape_segments(
    window: &mut Window,
    text: SharedString,
    font: gpui::Font,
    font_size: Pixels,
    segments: &[Segment],
    wrap: Option<Pixels>,
) -> Vec<gpui::WrappedLine> {
    let runs: Vec<TextRun> = segments
        .iter()
        .filter(|s| s.len > 0)
        .map(|s| TextRun {
            len: s.len,
            font: font.clone(),
            color: s.color,
            background_color: None,
            underline: s.underline.then_some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(s.color),
                wavy: false,
            }),
            strikethrough: None,
        })
        .collect();
    window
        .text_system()
        .shape_text(text, font_size, &runs, wrap, None)
        .unwrap_or_default()
        .into_iter()
        .collect()
}

fn rows_of(line: &gpui::WrappedLine, line_height: Pixels) -> usize {
    let height = line.size(line_height).height;
    (height / line_height).ceil().max(1.) as usize
}

fn snap_px(v: f32) -> Pixels {
    px(v.round())
}

struct LayoutCtx<'a> {
    model: &'a EditorModel,
    image_cache: &'a HashMap<String, CachedImage>,
    roles: &'a Roles,
    scale: f32,
    column_x: Pixels,
    column_w: Pixels,
    text_color: Hsla,
    raw_size: Pixels,
    raw_lh: Pixels,
    body_size: Pixels,
    body_lh: Pixels,
    task_size: Pixels,
    task_lh: Pixels,
}

fn fit_image_size(width: f32, height: f32, max_w: f32, max_h: f32, scale: f32) -> Size<Pixels> {
    let target_w = (width * scale).min(max_w).max(1.0);
    let ratio = (height * scale / (width * scale).max(1.0)).max(0.01);
    let mut draw_w = target_w;
    let mut draw_h = (draw_w * ratio).round().max(1.0);
    if draw_h > max_h {
        draw_h = max_h;
        draw_w = (draw_h / ratio).round().min(max_w).max(1.0);
    }
    size(snap_px(draw_w), snap_px(draw_h))
}

#[allow(clippy::too_many_arguments)]
fn shape_inline_line(
    raw_text: &str,
    source_start: usize,
    font: gpui::Font,
    font_size: Pixels,
    line_height: Pixels,
    wrap_w: Pixels,
    x: Pixels,
    y: Pixels,
    color: Hsla,
    roles: &Roles,
    window: &mut Window,
) -> LaidOutLine {
    let (display, runs, map, links) = parse_inline_runs(raw_text, source_start, font, color, roles);
    let (shaped_opt, rows) = if display.is_empty() {
        (None, 1)
    } else {
        let shaped = window
            .text_system()
            .shape_text(display.clone(), font_size, &runs, Some(wrap_w), None)
            .unwrap_or_default();
        if let Some(shaped_line) = shaped.into_iter().next() {
            let rows = rows_of(&shaped_line, line_height);
            (Some(shaped_line), rows)
        } else {
            (None, 1)
        }
    };
    LaidOutLine {
        text: display,
        shaped: shaped_opt,
        rows,
        source_start,
        source_map: Some(map),
        y,
        x,
        links,
    }
}

fn build_layout(
    model: &EditorModel,
    image_cache: &HashMap<String, CachedImage>,
    roles: &Roles,
    viewport: Size<Pixels>,
    scale: f32,
    folding: bool,
    window: &mut Window,
) -> NoteLayout {
    let target_col = (leaf::COLUMN_WIDTH * scale).round();
    let column_w = snap_px(
        (viewport.width.as_f32() - leaf::NARROW_GAP * 2.)
            .min(target_col)
            .max(120.0),
    );
    let column_x = snap_px(((viewport.width - column_w) / 2.).as_f32().max(0.0));
    let spans = model.spans();
    let active = model.active_block_in(&spans);
    let hidden = model.hidden_in(&spans);

    let eyebrow_text = "TABULA · FOCUS";
    let eyebrow_size = scaled_px(leaf::EYEBROW_SIZE, scale);
    let eyebrow_line_height = snap_px(eyebrow_size.as_f32() * 1.72);
    let eyebrow = shape_segments(
        window,
        eyebrow_text.into(),
        gpui::font("JetBrains Mono"),
        eyebrow_size,
        &[Segment {
            len: eyebrow_text.len(),
            color: rgb(roles.muted).into(),
            underline: false,
        }],
        None,
    )
    .into_iter()
    .next();

    let raw_size = scaled_px(leaf::RAW_SIZE, scale);
    let raw_lh = snap_px(raw_size.as_f32() * leaf::RAW_LINE_HEIGHT);
    let body_size = scaled_px(leaf::BODY_SIZE, scale);
    let body_lh = snap_px(body_size.as_f32() * leaf::BODY_LINE_HEIGHT);
    let task_size = scaled_px(leaf::TASK_SIZE, scale);
    let task_lh = snap_px(task_size.as_f32() * leaf::TASK_LINE_HEIGHT);

    let ctx = LayoutCtx {
        model,
        image_cache,
        roles,
        scale,
        column_x,
        column_w,
        text_color: rgb(roles.text).into(),
        raw_size,
        raw_lh,
        body_size,
        body_lh,
        task_size,
        task_lh,
    };

    let mut blocks: Vec<LaidOutBlock> = Vec::new();
    let mut y = snap_px(leaf::TOP_PADDING) + eyebrow_line_height + snap_px(leaf::BLOCK_GAP);

    if spans.is_empty() {
        // A fresh note: one empty active card to type into.
        let line_height = ctx.raw_lh;
        let pad_x = leaf::CARD_BORDER + leaf::CARD_PAD_X;
        let card = Bounds::new(
            point(column_x, y),
            size(column_w, px(leaf::CARD_PAD_Y * 2.) + line_height),
        );
        blocks.push(LaidOutBlock {
            span: BlockSpan {
                content: 0..0,
                tail: 0..0,
                kind: BlockKind::Paragraph,
            },
            active: true,
            bounds: card,
            card: Some(card),
            line_height,
            lines: vec![LaidOutLine {
                text: "".into(),
                shaped: None,
                rows: 1,
                source_start: 0,
                source_map: None,
                y: card.origin.y + px(leaf::CARD_PAD_Y),
                x: px(pad_x),
                links: Vec::new(),
            }],
            checkboxes: Vec::new(),
            rails: Vec::new(),
            gutter_labels: Vec::new(),
            frame_cards: Vec::new(),
            images: Vec::new(),
            fold_marker: None,
        });
        y += card.size.height;
    }

    for (i, span) in spans.iter().enumerate() {
        if hidden[i] {
            // Folded away: no row, no gap, nothing to hit.
            continue;
        }
        let content = &model.source[span.content.clone()];
        let is_active = i == active;
        let gap = match blocks.last() {
            None => px(0.),
            Some(prev) if prev.span.content.is_empty() => px(0.),
            Some(_) => match span.kind {
                BlockKind::Fence => px(leaf::H2_GAP - 12.),
                BlockKind::Heading(2..) => px(leaf::H2_GAP),
                _ => px(leaf::BLOCK_GAP),
            },
        };
        y += gap;

        let mut block = LaidOutBlock {
            span: span.clone(),
            active: is_active,
            bounds: Bounds::new(point(column_x, y), size(column_w, px(0.))),
            card: None,
            line_height: px(0.),
            lines: Vec::new(),
            checkboxes: Vec::new(),
            rails: Vec::new(),
            gutter_labels: Vec::new(),
            frame_cards: Vec::new(),
            images: Vec::new(),
            fold_marker: None,
        };

        if is_active {
            y += layout_active_block(&ctx, span, content, y, &mut block, window);
        } else {
            let h = match span.kind {
                BlockKind::Heading(level) => {
                    layout_heading(&ctx, span, content, level, y, &mut block, window)
                }
                BlockKind::TaskList | BlockKind::BulletList | BlockKind::OrderedList => {
                    layout_list(&ctx, span, content, y, &mut block, window)
                }
                BlockKind::Blockquote => {
                    layout_blockquote(&ctx, span, content, y, &mut block, window)
                }
                BlockKind::Rule => layout_rule(&ctx, span, y, &mut block),
                BlockKind::Table => layout_table(&ctx, span, content, y, &mut block, window),
                BlockKind::Fence => layout_fence(&ctx, span, content, y, &mut block, window),
                BlockKind::Image => layout_image(&ctx, span, content, y, &mut block, window),
                BlockKind::FootnoteDef => {
                    layout_footnote_def(&ctx, span, content, y, &mut block, window)
                }
                BlockKind::Frontmatter | BlockKind::Paragraph => {
                    layout_paragraph_or_frontmatter(&ctx, span, content, y, &mut block, window)
                }
            };
            y += h;
        }

        if folding && is_foldable(&spans, i) {
            let section = section_of(&spans, i);
            let folded = hidden[section.start];
            mark_fold(&ctx, &spans[section], folded, &mut block, window);
        }

        blocks.push(block);
    }

    y += px(leaf::BLOCK_GAP);

    NoteLayout {
        column_x,
        column_w,
        eyebrow,
        eyebrow_line_height,
        blocks,
        content_height: y,
        viewport,
    }
}

fn layout_active_block(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let line_height = ctx.raw_lh;
    block.line_height = line_height;
    let pad_x = leaf::CARD_BORDER + leaf::CARD_PAD_X;
    let text_w = ctx.column_w - px(pad_x * 2.);
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for raw_line in content.split('\n') {
        let source_start = span.content.start + offset;
        if raw_line.is_empty() {
            lines.push(LaidOutLine {
                text: "".into(),
                shaped: None,
                rows: 1,
                source_start,
                source_map: None,
                y: px(0.),
                x: px(pad_x),
                links: Vec::new(),
            });
        } else {
            let display: SharedString = raw_line.into();
            let segments =
                raw_source_segments(raw_line, span.kind, ctx.model, source_start, ctx.roles);
            let shaped = shape_segments(
                window,
                display.clone(),
                gpui::font("JetBrains Mono"),
                ctx.raw_size,
                &segments,
                Some(text_w),
            );
            if let Some(shaped_line) = shaped.into_iter().next() {
                let rows = rows_of(&shaped_line, line_height);
                lines.push(LaidOutLine {
                    text: display,
                    shaped: Some(shaped_line),
                    rows,
                    source_start,
                    source_map: None,
                    y: px(0.),
                    x: px(pad_x),
                    links: Vec::new(),
                });
            }
        }
        offset += raw_line.len() + 1;
    }
    let height = px(leaf::CARD_PAD_Y * 2.)
        + line_height * lines.iter().map(|l| l.rows).sum::<usize>() as f32;
    let card = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    block.card = Some(card);
    let mut line_y = card.origin.y + px(leaf::CARD_PAD_Y);
    for line in &mut lines {
        line.y = line_y;
        line_y += line_height * line.rows as f32;
    }
    block.lines = lines;
    let mut total_h = height;
    if matches!(span.kind, BlockKind::Image)
        && let Some(img_meta) = parse_standalone_image(content)
        && let Some(CachedImage::Loaded {
            image,
            width,
            height: ih,
        }) = ctx.image_cache.get(&img_meta.url)
    {
        let sz = fit_image_size(
            *width,
            *ih,
            ctx.column_w.as_f32(),
            (160.0 * ctx.scale).round(),
            ctx.scale,
        );
        let preview_bounds = Bounds::new(point(ctx.column_x, y + height + px(6.)), sz);
        block.frame_cards.push(preview_bounds);
        block.images.push(LaidOutImage {
            bounds: preview_bounds,
            image: image.clone(),
        });
        total_h += px(6.) + sz.height;
    }
    block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, total_h));
    total_h
}

fn layout_heading(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    level: u8,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let heading_text = tabula_core::heading(content)
        .map(|h| h.text)
        .unwrap_or_else(|| content.to_owned());
    let font_size = scaled_px(
        match level {
            1 => leaf::H1_SIZE,
            2 => leaf::H2_SIZE,
            3 => 17.5,
            _ => leaf::BODY_SIZE,
        },
        ctx.scale,
    );
    let line_height = snap_px(font_size.as_f32() * 1.3);
    block.line_height = line_height;
    let source_start = span.content.start + content.find(&heading_text).unwrap_or(0);
    let mut font = gpui::font("Source Serif 4");
    if level == 2 {
        font = font.italic();
    } else if level >= 3 {
        font.weight = gpui::FontWeight::SEMIBOLD;
    }
    let color: Hsla = if level == 2 || level >= 4 {
        rgb(ctx.roles.muted).into()
    } else {
        ctx.text_color
    };
    let line = shape_inline_line(
        &heading_text,
        source_start,
        font,
        font_size,
        line_height,
        ctx.column_w,
        px(0.),
        y,
        color,
        ctx.roles,
        window,
    );
    let height = line_height * line.rows as f32;
    block.lines.push(line);
    block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    height
}

/// Marks a heading with a section to fold (`section`, the spans under it): in the gutter beside
/// its first row, a faint `▾` while the section shows or a `▸` once it is folded away — the
/// click that folds or opens it. Folded, how many blocks the fold holds sits faint at the
/// column's right edge, like a fence's language badge.
fn mark_fold(
    ctx: &LayoutCtx<'_>,
    section: &[BlockSpan],
    folded: bool,
    block: &mut LaidOutBlock,
    window: &mut Window,
) {
    let Some(row_y) = block.lines.first().map(|l| l.y) else {
        return;
    };
    let line_height = block.line_height;
    let mut shape = |text: String, font_size: f32, role: u32| {
        let len = text.len();
        shape_segments(
            window,
            text.into(),
            gpui::font("JetBrains Mono"),
            scaled_px(font_size, ctx.scale),
            &[Segment {
                len,
                color: rgb(role).into(),
                underline: false,
            }],
            None,
        )
        .into_iter()
        .next()
    };
    let (glyph, role) = if folded {
        ("▸", ctx.roles.muted)
    } else {
        ("▾", ctx.roles.faint)
    };
    if let Some(marker) = shape(glyph.to_owned(), leaf::RAW_SIZE, role) {
        let width = marker.size(line_height).width;
        let origin = point(ctx.column_x - width - px(10.), row_y);
        block.fold_marker = Some(Bounds::new(origin, size(width, line_height)));
        block.gutter_labels.push((marker, origin, line_height));
    }
    if !folded {
        return;
    }
    let count = section.iter().filter(|s| !s.content.is_empty()).count();
    let badge = if count == 1 {
        "1 block".to_owned()
    } else {
        format!("{count} blocks")
    };
    if let Some(badge) = shape(badge, leaf::STATUS_SIZE, ctx.roles.faint) {
        let width = badge.size(line_height).width;
        let origin = point(ctx.column_x + ctx.column_w - width - px(10.), row_y);
        block.gutter_labels.push((badge, origin, line_height));
    }
}

fn layout_list(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let default_task = matches!(span.kind, BlockKind::TaskList);
    let line_height = if default_task {
        ctx.task_lh
    } else {
        ctx.body_lh
    };
    let text_size = if default_task {
        ctx.task_size
    } else {
        ctx.body_size
    };
    block.line_height = line_height;
    let mut checkboxes = Vec::new();
    let mut lines = Vec::new();
    let mut gutter_labels = Vec::new();
    let mut offset = 0usize;
    let mut line_y = y;

    for raw_line in content.split('\n') {
        let line_source_start = span.content.start + offset;
        let indent_cols: usize = raw_line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .map(|b| if b == b'\t' { 2 } else { 1 })
            .sum();
        let leading_bytes = raw_line
            .bytes()
            .take_while(|b| *b == b' ' || *b == b'\t')
            .count();
        let depth = (indent_cols / 2).min(6);
        let indent_px = depth as f32 * 20.0;
        let trimmed = &raw_line[leading_bytes..];

        if let Some((done, prefix_len)) = is_task_prefix(trimmed) {
            let label = &trimmed[prefix_len..];
            let label_x = indent_px + leaf::CHECKBOX + 9.;
            let text_w = (ctx.column_w - px(label_x)).max(px(60.));
            let color: Hsla = if done {
                rgb(ctx.roles.faint).into()
            } else {
                ctx.text_color
            };
            let source_start = line_source_start + leading_bytes + prefix_len;
            let laid_out = shape_inline_line(
                label,
                source_start,
                gpui::font("Source Serif 4"),
                text_size,
                line_height,
                text_w,
                px(label_x),
                line_y,
                color,
                ctx.roles,
                window,
            );
            let rows = laid_out.rows;
            lines.push(laid_out);
            let box_y = line_y + px((line_height.as_f32() - leaf::CHECKBOX) / 2. - 1.);
            checkboxes.push(Checkbox {
                bounds: Bounds::new(
                    point(ctx.column_x + px(indent_px), box_y),
                    size(px(leaf::CHECKBOX), px(leaf::CHECKBOX)),
                ),
                done,
                line_source_start,
            });
            line_y += line_height * rows as f32;
        } else {
            let ordered_len = ordered_prefix_len(trimmed);
            let bullet_len = if trimmed.starts_with("- ")
                || trimmed.starts_with("* ")
                || trimmed.starts_with("+ ")
            {
                Some(2usize)
            } else {
                None
            };
            let prefix_len = ordered_len.or(bullet_len).unwrap_or(0);
            let label_x = indent_px + if ordered_len.is_some() { 24.0 } else { 18.0 };
            let text_w = (ctx.column_w - px(label_x)).max(px(60.));
            let item_text = &trimmed[prefix_len..];
            let source_start = line_source_start + leading_bytes + prefix_len;
            let laid_out = shape_inline_line(
                item_text,
                source_start,
                gpui::font("Source Serif 4"),
                text_size,
                line_height,
                text_w,
                px(label_x),
                line_y,
                ctx.text_color,
                ctx.roles,
                window,
            );
            let rows = laid_out.rows;
            if prefix_len > 0 {
                let marker: SharedString = if let Some(olen) = ordered_len {
                    trimmed[..olen].trim_end().to_owned().into()
                } else {
                    ["•", "◦", "▪"][depth % 3].into()
                };
                let m_runs = [TextRun {
                    len: marker.len(),
                    font: gpui::font("JetBrains Mono"),
                    color: rgb(ctx.roles.muted).into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }];
                if let Some(m_shaped) = window
                    .text_system()
                    .shape_text(marker, ctx.raw_size, &m_runs, None, None)
                    .unwrap_or_default()
                    .into_iter()
                    .next()
                {
                    gutter_labels.push((
                        m_shaped,
                        point(ctx.column_x + px(indent_px), line_y),
                        line_height,
                    ));
                }
            }
            lines.push(laid_out);
            line_y += line_height * rows as f32;
        }
        offset += raw_line.len() + 1;
    }

    let height = (line_y - y).max(line_height);
    block.lines = lines;
    block.checkboxes = checkboxes;
    block.gutter_labels = gutter_labels;
    block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    height
}

fn layout_blockquote(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let line_height = ctx.body_lh;
    block.line_height = line_height;
    let mut lines = Vec::new();
    let mut rails = Vec::new();
    let mut offset = 0usize;
    let mut line_y = y;

    for raw_line in content.split('\n') {
        let line_source_start = span.content.start + offset;
        let (quote_depth, prefix_len) = parse_quote_prefix(raw_line);
        let depth = quote_depth.clamp(1, 5);
        let pad_x = depth as f32 * 14.0 + 4.0;
        let text_w = (ctx.column_w - px(pad_x)).max(px(60.));
        let quote_text = &raw_line[prefix_len..];
        let source_start = line_source_start + prefix_len;
        let laid_out = shape_inline_line(
            quote_text,
            source_start,
            gpui::font("Source Serif 4").italic(),
            ctx.body_size,
            line_height,
            text_w,
            px(pad_x),
            line_y,
            rgb(ctx.roles.muted).into(),
            ctx.roles,
            window,
        );
        let row_h = line_height * laid_out.rows as f32;
        for d in 0..depth {
            rails.push((
                Bounds::new(
                    point(ctx.column_x + px(d as f32 * 10.0), line_y + px(2.)),
                    size(px(2.), row_h - px(4.)),
                ),
                ctx.roles.line,
            ));
        }
        lines.push(laid_out);
        line_y += row_h;
        offset += raw_line.len() + 1;
    }

    let height = (line_y - y).max(line_height);
    block.rails = rails;
    block.lines = lines;
    block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    height
}

fn layout_rule(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    y: Pixels,
    block: &mut LaidOutBlock,
) -> Pixels {
    let height = px(20.0);
    block.line_height = height;
    block.rails.push((
        Bounds::new(
            point(ctx.column_x, y + height / 2.),
            size(ctx.column_w, px(1.)),
        ),
        ctx.roles.line,
    ));
    block.lines.push(LaidOutLine {
        text: "".into(),
        shaped: None,
        rows: 1,
        source_start: span.content.start,
        source_map: None,
        y,
        x: px(0.),
        links: Vec::new(),
    });
    block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    height
}

fn layout_table(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let line_height = ctx.raw_lh;
    block.line_height = line_height;
    let raw_lines: Vec<&str> = content.split('\n').collect();
    let alignments = raw_lines
        .get(1)
        .map(|sep| parse_table_alignments(sep))
        .unwrap_or_default();
    let num_cols = alignments.len().max(1);
    let gap_w = 12.0;
    let col_w_f = ((ctx.column_w.as_f32() - gap_w * (num_cols.saturating_sub(1) as f32))
        / num_cols as f32)
        .max(48.0);
    let col_w = snap_px(col_w_f);

    let mut lines = Vec::new();
    let mut rails = Vec::new();
    let mut offset = 0usize;
    let mut line_y = y;

    for (row_idx, raw_line) in raw_lines.iter().enumerate() {
        let line_source_start = span.content.start + offset;
        if row_idx == 1 {
            offset += raw_line.len() + 1;
            continue;
        }
        let cells = split_table_cells(raw_line);
        let mut font = gpui::font("JetBrains Mono");
        if row_idx == 0 {
            font.weight = gpui::FontWeight::SEMIBOLD;
        }
        let mut max_rows = 1usize;
        for col_idx in 0..num_cols {
            let (cell_rel_start, cell_text) =
                cells.get(col_idx).cloned().unwrap_or((raw_line.len(), ""));
            let cell_source_start = line_source_start + cell_rel_start;
            let col_x_f = col_idx as f32 * (col_w.as_f32() + gap_w);
            let mut cell_line = shape_inline_line(
                cell_text,
                cell_source_start,
                font.clone(),
                ctx.raw_size,
                line_height,
                col_w,
                snap_px(col_x_f),
                line_y,
                ctx.text_color,
                ctx.roles,
                window,
            );
            if let Some(shaped_line) = &cell_line.shaped {
                max_rows = max_rows.max(cell_line.rows);
                let align = alignments.get(col_idx).copied().unwrap_or(TableAlign::Left);
                let text_w = shaped_line.size(line_height).width.as_f32();
                let extra_x = match align {
                    TableAlign::Left => 0.0,
                    TableAlign::Center => ((col_w.as_f32() - text_w) * 0.5).max(0.0),
                    TableAlign::Right => (col_w.as_f32() - text_w).max(0.0),
                };
                cell_line.x = snap_px(col_x_f + extra_x);
            }
            lines.push(cell_line);
        }
        line_y += line_height * max_rows as f32;
        rails.push((
            Bounds::new(point(ctx.column_x, line_y), size(ctx.column_w, px(1.))),
            if row_idx == 0 {
                ctx.roles.line
            } else {
                ctx.roles.line_soft
            },
        ));
        offset += raw_line.len() + 1;
    }
    let height = (line_y - y).max(line_height);
    block.lines = lines;
    block.rails = rails;
    block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    height
}

fn layout_fence(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let line_height = ctx.raw_lh;
    block.line_height = line_height;
    let pad_x = leaf::CARD_BORDER + leaf::CARD_PAD_X;
    let text_w = ctx.column_w - px(pad_x * 2.);
    let fence_lines: Vec<&str> = content.split('\n').collect();
    let opener = fence_lines
        .first()
        .and_then(|l| tabula_core::fence_opener(l));
    let lang = opener.map(|(_, _, info)| info).unwrap_or("");

    let mut line_offsets = Vec::with_capacity(fence_lines.len());
    let mut acc = 0usize;
    for l in &fence_lines {
        line_offsets.push(acc);
        acc += l.len() + 1;
    }

    let mut code_indices = Vec::new();
    let mut code_slices = Vec::new();
    for (i, &raw_line) in fence_lines.iter().enumerate() {
        let is_open = i == 0 && opener.is_some();
        let is_close = i > 0
            && i + 1 == fence_lines.len()
            && opener.is_some_and(|(m, n, _)| tabula_core::fence_closer(raw_line, m, n));
        if !is_open && !is_close {
            code_indices.push(i);
            code_slices.push(raw_line);
        }
    }

    let highlighted = highlight_block(lang, &code_slices);
    let mut lines = Vec::new();
    let mut rows_total = 0usize;
    for ((&i, &raw_line), spans_for_line) in
        code_indices.iter().zip(code_slices.iter()).zip(highlighted)
    {
        if raw_line.is_empty() {
            rows_total += 1;
            lines.push(LaidOutLine {
                text: "".into(),
                shaped: None,
                rows: 1,
                source_start: span.content.start + line_offsets[i],
                source_map: None,
                y: px(0.),
                x: px(pad_x),
                links: Vec::new(),
            });
            continue;
        }
        let display: SharedString = raw_line.into();
        let segments: Vec<Segment> = spans_for_line
            .into_iter()
            .map(|(range, role)| Segment {
                len: range.len(),
                color: role_color(role, ctx.roles),
                underline: false,
            })
            .collect();
        let shaped = shape_segments(
            window,
            display.clone(),
            gpui::font("JetBrains Mono"),
            ctx.raw_size,
            &segments,
            Some(text_w),
        );
        if let Some(shaped_line) = shaped.into_iter().next() {
            let rows = rows_of(&shaped_line, line_height);
            rows_total += rows;
            lines.push(LaidOutLine {
                text: display,
                shaped: Some(shaped_line),
                rows,
                source_start: span.content.start + line_offsets[i],
                source_map: None,
                y: px(0.),
                x: px(pad_x),
                links: Vec::new(),
            });
        }
    }
    let height = px(leaf::CARD_PAD_Y * 2.) + line_height * rows_total.max(1) as f32;
    let card = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    block.card = Some(card);
    let mut line_y = card.origin.y + px(leaf::CARD_PAD_Y);
    for line in &mut lines {
        line.y = line_y;
        line_y += line_height * line.rows as f32;
    }
    if !lang.is_empty() {
        let badge: SharedString = lang.to_owned().into();
        let badge_runs = [TextRun {
            len: badge.len(),
            font: gpui::font("JetBrains Mono"),
            color: rgb(ctx.roles.faint).into(),
            background_color: None,
            underline: None,
            strikethrough: None,
        }];
        if let Some(b_shaped) = window
            .text_system()
            .shape_text(
                badge,
                scaled_px(leaf::STATUS_SIZE, ctx.scale),
                &badge_runs,
                None,
                None,
            )
            .unwrap_or_default()
            .into_iter()
            .next()
        {
            let bw = b_shaped.size(line_height).width;
            block.gutter_labels.push((
                b_shaped,
                point(
                    ctx.column_x + ctx.column_w - bw - px(10.),
                    card.origin.y + px(6.),
                ),
                line_height,
            ));
        }
    }
    block.lines = lines;
    block.bounds = card;
    height
}

fn layout_image(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let Some(meta) = parse_standalone_image(content) else {
        return layout_paragraph_or_frontmatter(ctx, span, content, y, block, window);
    };
    match ctx.image_cache.get(&meta.url) {
        Some(CachedImage::Loaded {
            image,
            width,
            height: ih,
        }) => {
            let sz = fit_image_size(
                *width,
                *ih,
                ctx.column_w.as_f32(),
                (480.0 * ctx.scale).round(),
                ctx.scale,
            );
            let img_bounds = Bounds::new(point(ctx.column_x, y), sz);
            block.frame_cards.push(img_bounds);
            block.images.push(LaidOutImage {
                bounds: img_bounds,
                image: image.clone(),
            });
            let mut total_h = sz.height;
            if !meta.alt.is_empty() {
                let cap_lh = ctx.raw_lh;
                let cap_y = y + total_h + px(4.);
                let cap: SharedString = meta.alt.into();
                let cap_runs = [TextRun {
                    len: cap.len(),
                    font: gpui::font("Source Serif 4").italic(),
                    color: rgb(ctx.roles.muted).into(),
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                }];
                if let Some(shaped) = window
                    .text_system()
                    .shape_text(
                        cap.clone(),
                        ctx.raw_size,
                        &cap_runs,
                        Some(ctx.column_w),
                        None,
                    )
                    .unwrap_or_default()
                    .into_iter()
                    .next()
                {
                    let rows = rows_of(&shaped, cap_lh);
                    block.lines.push(LaidOutLine {
                        text: cap,
                        shaped: Some(shaped),
                        rows,
                        source_start: span.content.start,
                        source_map: None,
                        y: cap_y,
                        x: px(0.),
                        links: Vec::new(),
                    });
                    total_h += px(4.) + cap_lh * rows as f32;
                }
            }
            if block.lines.is_empty() {
                block.lines.push(LaidOutLine {
                    text: "".into(),
                    shaped: None,
                    rows: 1,
                    source_start: span.content.start,
                    source_map: None,
                    y,
                    x: px(0.),
                    links: Vec::new(),
                });
            }
            block.line_height = ctx.raw_lh;
            block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, total_h));
            total_h
        }
        other => {
            let msg: SharedString = match other {
                Some(CachedImage::Error(err)) => err.clone().into(),
                _ => format!("image · {}", meta.url).into(),
            };
            let line_height = ctx.raw_lh;
            block.line_height = line_height;
            let card_h = px(leaf::CARD_PAD_Y * 2.) + line_height;
            let card_bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, card_h));
            block.frame_cards.push(card_bounds);
            let runs = [TextRun {
                len: msg.len(),
                font: gpui::font("JetBrains Mono"),
                color: rgb(ctx.roles.muted).into(),
                background_color: None,
                underline: None,
                strikethrough: None,
            }];
            let shaped = window
                .text_system()
                .shape_text(
                    msg.clone(),
                    ctx.raw_size,
                    &runs,
                    Some(ctx.column_w - px(24.)),
                    None,
                )
                .unwrap_or_default()
                .into_iter()
                .next();
            block.lines.push(LaidOutLine {
                text: msg,
                shaped,
                rows: 1,
                source_start: span.content.start,
                source_map: None,
                y: y + px(leaf::CARD_PAD_Y),
                x: px(12.),
                links: Vec::new(),
            });
            block.bounds = card_bounds;
            card_h
        }
    }
}

fn layout_footnote_def(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let line_height = ctx.body_lh;
    block.line_height = line_height;
    let close = content.find("]:").unwrap_or(0);
    let label: SharedString = content[..close + 1].to_owned().into();
    let body = content[close + 2..].trim_start();
    let body_offset = content.len() - body.len();
    let source_start = span.content.start + body_offset;
    let pad_x = 56.0;
    let text_w = (ctx.column_w - px(pad_x)).max(px(60.));
    let l_runs = [TextRun {
        len: label.len(),
        font: gpui::font("JetBrains Mono"),
        color: rgb(ctx.roles.accent).into(),
        background_color: None,
        underline: None,
        strikethrough: None,
    }];
    if let Some(l_shaped) = window
        .text_system()
        .shape_text(label, ctx.raw_size, &l_runs, None, None)
        .unwrap_or_default()
        .into_iter()
        .next()
    {
        block
            .gutter_labels
            .push((l_shaped, point(ctx.column_x, y), line_height));
    }
    let laid_out = shape_inline_line(
        body,
        source_start,
        gpui::font("Source Serif 4"),
        ctx.body_size,
        line_height,
        text_w,
        px(pad_x),
        y,
        rgb(ctx.roles.muted).into(),
        ctx.roles,
        window,
    );
    let height = line_height * laid_out.rows as f32;
    block.lines.push(laid_out);
    block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    height
}

fn layout_paragraph_or_frontmatter(
    ctx: &LayoutCtx<'_>,
    span: &BlockSpan,
    content: &str,
    y: Pixels,
    block: &mut LaidOutBlock,
    window: &mut Window,
) -> Pixels {
    let is_frontmatter = matches!(span.kind, BlockKind::Frontmatter);
    if !is_frontmatter && content.is_empty() {
        let line_height = ctx.raw_lh;
        block.line_height = line_height;
        block.lines.push(LaidOutLine {
            text: "".into(),
            shaped: None,
            rows: 1,
            source_start: span.content.start,
            source_map: None,
            y,
            x: px(0.),
            links: Vec::new(),
        });
        block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, line_height));
        return line_height;
    }

    let (font_family, font_size, line_height, color): (&str, Pixels, Pixels, Hsla) =
        if is_frontmatter {
            (
                "JetBrains Mono",
                ctx.raw_size,
                ctx.raw_lh,
                rgb(ctx.roles.muted).into(),
            )
        } else {
            ("Source Serif 4", ctx.body_size, ctx.body_lh, ctx.text_color)
        };
    block.line_height = line_height;
    let mut lines = Vec::new();
    let mut offset = 0usize;
    for raw_line in content.split('\n') {
        let source_start = span.content.start + offset;
        if raw_line.is_empty() {
            lines.push(LaidOutLine {
                text: "".into(),
                shaped: None,
                rows: 1,
                source_start,
                source_map: None,
                y: px(0.),
                x: px(0.),
                links: Vec::new(),
            });
        } else if is_frontmatter {
            let display: SharedString = raw_line.into();
            let segments = vec![Segment {
                len: display.len(),
                color,
                underline: false,
            }];
            let shaped = shape_segments(
                window,
                display.clone(),
                gpui::font(font_family),
                font_size,
                &segments,
                Some(ctx.column_w),
            );
            if let Some(shaped_line) = shaped.into_iter().next() {
                let rows = rows_of(&shaped_line, line_height);
                lines.push(LaidOutLine {
                    text: display,
                    shaped: Some(shaped_line),
                    rows,
                    source_start,
                    source_map: None,
                    y: px(0.),
                    x: px(0.),
                    links: Vec::new(),
                });
            }
        } else {
            lines.push(shape_inline_line(
                raw_line,
                source_start,
                gpui::font(font_family),
                font_size,
                line_height,
                ctx.column_w,
                px(0.),
                px(0.),
                color,
                ctx.roles,
                window,
            ));
        }
        offset += raw_line.len() + 1;
    }
    let height = line_height * lines.iter().map(|l| l.rows).sum::<usize>() as f32;
    let mut line_y = y;
    for line in &mut lines {
        line.y = line_y;
        line_y += line_height * line.rows as f32;
    }
    block.lines = lines;
    block.bounds = Bounds::new(point(ctx.column_x, y), size(ctx.column_w, height));
    height
}

// ---- Raw-source and syntax segments ----

/// Styled segments for one raw source line: markdown markers accented,
/// and any active IME preedit underlined.
fn raw_source_segments(
    raw_line: &str,
    kind: BlockKind,
    model: &EditorModel,
    line_source_start: usize,
    roles: &Roles,
) -> Vec<Segment> {
    let marker_len = match kind {
        BlockKind::Heading(_) => {
            let indent = raw_line.len() - raw_line.trim_start_matches(' ').len();
            let marked = &raw_line[indent..];
            let marks = marked.bytes().take_while(|&b| b == b'#').count();
            if indent <= 3 && (1..=6).contains(&marks) {
                let rest = &marked[marks..];
                if rest.is_empty() {
                    indent + marks
                } else if rest.starts_with([' ', '\t']) {
                    indent + marks + 1
                } else {
                    0
                }
            } else if indent <= 3
                && !marked.trim().is_empty()
                && marked.trim_end().bytes().all(|b| b == b'=' || b == b'-')
            {
                raw_line.len()
            } else {
                0
            }
        }
        BlockKind::TaskList => {
            let trimmed = raw_line.trim_start();
            let indent = raw_line.len() - trimmed.len();
            if let Some((_, prefix_len)) = is_task_prefix(trimmed) {
                indent + prefix_len
            } else {
                0
            }
        }
        BlockKind::BulletList => {
            let trimmed = raw_line.trim_start();
            let indent = raw_line.len() - trimmed.len();
            if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
                indent + 2
            } else {
                0
            }
        }
        BlockKind::OrderedList => {
            let trimmed = raw_line.trim_start();
            let indent = raw_line.len() - trimmed.len();
            ordered_prefix_len(trimmed).map(|l| indent + l).unwrap_or(0)
        }
        BlockKind::Blockquote => parse_quote_prefix(raw_line).1,
        BlockKind::Rule => raw_line.len(),
        BlockKind::Image => {
            if raw_line.starts_with("![") {
                2
            } else {
                0
            }
        }
        BlockKind::FootnoteDef => raw_line.find("]:").map(|i| i + 2).unwrap_or(0),
        BlockKind::Fence => {
            let trimmed = raw_line.trim_start_matches(' ');
            let indent = raw_line.len() - trimmed.len();
            if indent <= 3 && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
                raw_line.len()
            } else {
                0
            }
        }
        _ => 0,
    };
    let accent: Hsla = rgb(roles.accent).into();
    let body: Hsla = rgb(roles.text).into();
    let mut segments = Vec::new();
    let line_end = line_source_start + raw_line.len();
    let mut pos = 0usize;
    let mut push = |segments: &mut Vec<Segment>, end: usize, color: Hsla, underline: bool| {
        let end = end.min(raw_line.len());
        if end > pos {
            segments.push(Segment {
                len: end - pos,
                color,
                underline,
            });
        }
        pos = end;
    };
    // Marker first.
    push(&mut segments, marker_len, accent, false);
    // Then the body, split by the IME preedit range if it crosses us.
    if let Some(marked) = &model.marked {
        let start = marked.start.max(line_source_start);
        let end = marked.end.min(line_end);
        if start < end {
            push(&mut segments, start - line_source_start, body, false);
            push(&mut segments, end - line_source_start, body, true);
        }
    }
    push(&mut segments, raw_line.len(), body, false);
    let missing = raw_line.len().saturating_sub(pos);
    if missing > 0 {
        if let Some(last) = segments.last_mut() {
            last.len += missing;
        } else {
            segments.push(Segment {
                len: missing,
                color: body,
                underline: false,
            });
        }
    }
    segments
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TableAlign {
    Left,
    Center,
    Right,
}

fn parse_table_alignments(sep_line: &str) -> Vec<TableAlign> {
    split_table_cells(sep_line)
        .into_iter()
        .map(|(_, cell)| {
            let left = cell.starts_with(':');
            let right = cell.ends_with(':');
            match (left, right) {
                (true, true) => TableAlign::Center,
                (false, true) => TableAlign::Right,
                _ => TableAlign::Left,
            }
        })
        .collect()
}

/// Splits a GFM table row on unescaped `|` into `(byte_offset_in_line, trimmed_cell_str)`.
fn split_table_cells(raw_line: &str) -> Vec<(usize, &str)> {
    let mut pipe_positions = Vec::new();
    let bytes = raw_line.as_bytes();
    let mut escaped = false;
    for (i, &b) in bytes.iter().enumerate() {
        if escaped {
            escaped = false;
            continue;
        }
        if b == b'\\' {
            escaped = true;
            continue;
        }
        if b == b'|' {
            pipe_positions.push(i);
        }
    }

    let trimmed = raw_line.trim();
    let has_leading_pipe = trimmed.starts_with('|');
    let has_trailing_pipe = trimmed.ends_with('|') && pipe_positions.len() >= 2;

    let mut boundaries: Vec<(usize, usize)> = Vec::new();
    let mut start = if has_leading_pipe {
        pipe_positions[0] + 1
    } else {
        0
    };
    let iter_pipes = if has_leading_pipe {
        &pipe_positions[1..]
    } else {
        &pipe_positions[..]
    };
    let last_pipe_idx = iter_pipes.len().saturating_sub(1);
    for (idx, &p) in iter_pipes.iter().enumerate() {
        boundaries.push((start, p));
        start = p + 1;
        if has_trailing_pipe && idx == last_pipe_idx {
            break;
        }
    }
    if !has_trailing_pipe && start <= raw_line.len() {
        boundaries.push((start, raw_line.len()));
    }

    boundaries
        .into_iter()
        .map(|(s, e)| {
            let slice = &raw_line[s..e];
            let trim_start = slice.len() - slice.trim_start().len();
            let cell = slice.trim();
            (s + trim_start, cell)
        })
        .collect()
}

#[derive(Clone, Debug)]
struct InlineStyle {
    bold: bool,
    italic: bool,
    strike: bool,
    link: Option<String>,
}

fn clamp_char_boundary(s: &str, mut idx: usize) -> usize {
    idx = idx.min(s.len());
    while idx > 0 && !s.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

/// Parses inline CommonMark + GFM spans (`**bold**`, `__bold__`, `*italic*`,
/// `_italic_`, `~~strike~~`, `` `code` ``, `[label](url)`, autolinks, escapes,
/// footnotes, inline images) into display text, GPUI `TextRun`s, a byte-exact
/// `source_map`, and clickable `LinkSpan`s.
fn parse_inline_runs(
    raw_line: &str,
    base_source: usize,
    base_font: gpui::Font,
    base_color: Hsla,
    roles: &Roles,
) -> (SharedString, Vec<TextRun>, Vec<usize>, Vec<LinkSpan>) {
    let mut display = String::with_capacity(raw_line.len());
    let mut runs: Vec<TextRun> = Vec::new();
    let mut map: Vec<usize> = Vec::with_capacity(raw_line.len() + 1);
    let mut links: Vec<LinkSpan> = Vec::new();

    if raw_line.is_empty() {
        map.push(base_source);
        return ("".into(), runs, map, links);
    }

    let mut options = ComrakOptions::default();
    options.extension.strikethrough = true;
    options.extension.autolink = true;
    options.extension.table = true;
    options.extension.tasklist = true;
    options.extension.footnotes = true;

    let arena = Arena::new();
    let root = comrak::parse_document(&arena, raw_line, &options);

    let first_child = root.first_child();
    let is_plain_paragraph = first_child
        .map(|n| {
            matches!(n.data.borrow().value, NodeValue::Paragraph) && n.next_sibling().is_none()
        })
        .unwrap_or(false);

    if !is_plain_paragraph {
        // Fallback when raw_line alone parses as a block construct (e.g. `---` or `#`):
        // preserve verbatim text so nothing disappears.
        for (rel, ch) in raw_line.char_indices() {
            for b in 0..ch.len_utf8() {
                map.push(base_source + rel + b);
            }
        }
        display.push_str(raw_line);
        runs.push(TextRun {
            len: raw_line.len(),
            font: base_font,
            color: base_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        });
        map.push(base_source + raw_line.len());
        return (display.into(), runs, map, links);
    }

    let para = first_child.unwrap();
    let style = InlineStyle {
        bold: false,
        italic: false,
        strike: false,
        link: None,
    };

    #[allow(clippy::too_many_arguments)]
    fn push_slice(
        raw_line: &str,
        base_source: usize,
        display: &mut String,
        runs: &mut Vec<TextRun>,
        map: &mut Vec<usize>,
        slice: &str,
        raw_range: Range<usize>,
        font: gpui::Font,
        color: Hsla,
        bg: Option<Hsla>,
        underline: bool,
        strike: bool,
    ) {
        if slice.is_empty() {
            return;
        }
        let rs = clamp_char_boundary(raw_line, raw_range.start);
        let re = clamp_char_boundary(raw_line, raw_range.end).max(rs);
        let span_len = re - rs;
        let slice_len = slice.len();
        for (rel, ch) in slice.char_indices() {
            let mapped = if span_len == slice_len {
                rs + rel
            } else {
                let approx = rs + (rel * span_len) / slice_len;
                clamp_char_boundary(raw_line, approx).clamp(rs, re)
            };
            for b in 0..ch.len_utf8() {
                let off = if span_len == slice_len {
                    mapped + b
                } else {
                    mapped
                };
                map.push(base_source + off.min(raw_line.len()));
            }
        }
        display.push_str(slice);
        runs.push(TextRun {
            len: slice.len(),
            font,
            color,
            background_color: bg,
            underline: underline.then_some(UnderlineStyle {
                thickness: px(1.0),
                color: Some(color),
                wavy: false,
            }),
            strikethrough: strike.then_some(StrikethroughStyle {
                thickness: px(1.0),
                color: Some(color),
            }),
        });
    }

    #[allow(clippy::too_many_arguments)]
    fn walk<'a>(
        node: &'a AstNode<'a>,
        raw_line: &str,
        base_source: usize,
        base_font: &gpui::Font,
        base_color: Hsla,
        roles: &Roles,
        style: &InlineStyle,
        display: &mut String,
        runs: &mut Vec<TextRun>,
        map: &mut Vec<usize>,
        links: &mut Vec<LinkSpan>,
    ) {
        let data = node.data.borrow();
        let sp = data.sourcepos;
        let raw_start = sp.start.column.saturating_sub(1).min(raw_line.len());
        let raw_end = sp.end.column.min(raw_line.len()).max(raw_start);
        match &data.value {
            NodeValue::Text(t) => {
                let mut font = base_font.clone();
                if style.bold {
                    font.weight = gpui::FontWeight::SEMIBOLD;
                }
                if style.italic {
                    font = font.italic();
                }
                let color: Hsla = if style.link.is_some() {
                    rgb(roles.accent).into()
                } else {
                    base_color
                };
                let start_disp = display.len();
                push_slice(
                    raw_line,
                    base_source,
                    display,
                    runs,
                    map,
                    t,
                    raw_start..raw_end,
                    font,
                    color,
                    None,
                    style.link.is_some(),
                    style.strike,
                );
                if let Some(url) = &style.link
                    && display.len() > start_disp
                {
                    links.push(LinkSpan {
                        display_range: start_disp..display.len(),
                        url: url.clone(),
                    });
                }
            }
            NodeValue::SoftBreak | NodeValue::LineBreak => {
                push_slice(
                    raw_line,
                    base_source,
                    display,
                    runs,
                    map,
                    " ",
                    raw_start..raw_end,
                    base_font.clone(),
                    base_color,
                    None,
                    false,
                    style.strike,
                );
            }
            NodeValue::Code(c) => {
                let mut font = gpui::font("JetBrains Mono");
                if style.bold {
                    font.weight = gpui::FontWeight::SEMIBOLD;
                }
                if style.italic {
                    font = font.italic();
                }
                let inner_start = raw_start.saturating_add(1).min(raw_end);
                let inner_end = raw_end.saturating_sub(1).max(inner_start);
                push_slice(
                    raw_line,
                    base_source,
                    display,
                    runs,
                    map,
                    &c.literal,
                    inner_start..inner_end,
                    font,
                    rgb(roles.text).into(),
                    Some(rgb(roles.elevated).into()),
                    style.link.is_some(),
                    style.strike,
                );
            }
            NodeValue::Strong(_) => {
                let mut next = style.clone();
                next.bold = true;
                for child in node.children() {
                    walk(
                        child,
                        raw_line,
                        base_source,
                        base_font,
                        base_color,
                        roles,
                        &next,
                        display,
                        runs,
                        map,
                        links,
                    );
                }
            }
            NodeValue::Emph(_) => {
                let mut next = style.clone();
                next.italic = true;
                for child in node.children() {
                    walk(
                        child,
                        raw_line,
                        base_source,
                        base_font,
                        base_color,
                        roles,
                        &next,
                        display,
                        runs,
                        map,
                        links,
                    );
                }
            }
            NodeValue::Strikethrough(_) => {
                let mut next = style.clone();
                next.strike = true;
                for child in node.children() {
                    walk(
                        child,
                        raw_line,
                        base_source,
                        base_font,
                        base_color,
                        roles,
                        &next,
                        display,
                        runs,
                        map,
                        links,
                    );
                }
            }
            NodeValue::Link(l) => {
                let mut next = style.clone();
                next.link = Some(l.url.clone());
                for child in node.children() {
                    walk(
                        child,
                        raw_line,
                        base_source,
                        base_font,
                        base_color,
                        roles,
                        &next,
                        display,
                        runs,
                        map,
                        links,
                    );
                }
            }
            NodeValue::FootnoteReference(f) => {
                let label = format!("[{}]", f.name);
                push_slice(
                    raw_line,
                    base_source,
                    display,
                    runs,
                    map,
                    &label,
                    raw_start..raw_end,
                    gpui::font("JetBrains Mono"),
                    rgb(roles.accent).into(),
                    None,
                    false,
                    false,
                );
            }
            NodeValue::Image(_) => {
                let mut alt = String::new();
                for child in node.children() {
                    if let NodeValue::Text(t) = &child.data.borrow().value {
                        alt.push_str(t);
                    }
                }
                let tag = if alt.is_empty() {
                    "[img]".to_owned()
                } else {
                    format!("[img: {alt}]")
                };
                push_slice(
                    raw_line,
                    base_source,
                    display,
                    runs,
                    map,
                    &tag,
                    raw_start..raw_end,
                    gpui::font("JetBrains Mono"),
                    rgb(roles.muted).into(),
                    Some(rgb(roles.elevated).into()),
                    false,
                    false,
                );
            }
            NodeValue::HtmlInline(html) => {
                push_slice(
                    raw_line,
                    base_source,
                    display,
                    runs,
                    map,
                    html,
                    raw_start..raw_end,
                    gpui::font("JetBrains Mono"),
                    rgb(roles.muted).into(),
                    None,
                    false,
                    style.strike,
                );
            }
            _ => {
                for child in node.children() {
                    walk(
                        child,
                        raw_line,
                        base_source,
                        base_font,
                        base_color,
                        roles,
                        style,
                        display,
                        runs,
                        map,
                        links,
                    );
                }
            }
        }
    }

    for child in para.children() {
        walk(
            child,
            raw_line,
            base_source,
            &base_font,
            base_color,
            roles,
            &style,
            &mut display,
            &mut runs,
            &mut map,
            &mut links,
        );
    }

    map.push(base_source + raw_line.len());
    (display.into(), runs, map, links)
}

fn role_color(role: Role, roles: &Roles) -> Hsla {
    match role {
        Role::Plain => rgb(roles.text).into(),
        Role::Key => rgb(roles.syn_key).into(),
        Role::Str => rgb(roles.syn_str).into(),
        Role::Num => rgb(roles.syn_num).into(),
        Role::Fn => rgb(roles.syn_fn).into(),
        Role::Com => rgb(roles.syn_com).into(),
        Role::Punct => rgb(roles.syn_punct).into(),
    }
}

// ---- Caret and selection, from source ranges ----

/// The caret's (y, height) in content coords, when it sits in a laid-out
/// line.
fn caret_row(layout: &NoteLayout, model: &EditorModel) -> Option<(Pixels, Pixels)> {
    let block = layout
        .blocks
        .get(layout.blocks.iter().position(|b| b.active)?)?;
    let line = caret_line(block, model)?;
    let index = line.source_to_display(model.caret);
    let pos = match &line.shaped {
        Some(shaped) => shaped.position_for_index(index, block.line_height)?,
        None => point(px(0.), px(0.)),
    };
    Some((line.y + pos.y, block.line_height))
}

fn caret_line<'a>(block: &'a LaidOutBlock, model: &EditorModel) -> Option<&'a LaidOutLine> {
    if block.lines.is_empty() {
        return None;
    }
    for line in &block.lines {
        if model.caret <= line.display_to_source(line.text.len()) {
            return Some(line);
        }
    }
    block.lines.last()
}

fn caret_quads(
    layout: &NoteLayout,
    model: &EditorModel,
    roles: &Roles,
    focused: bool,
) -> Vec<PaintQuad> {
    if !focused {
        return Vec::new();
    }
    let active_ix = layout.blocks.iter().position(|b| b.active);
    let Some(block) = active_ix.and_then(|ix| layout.blocks.get(ix)) else {
        return Vec::new();
    };
    let caret_h = snap_px(block.line_height.as_f32() * 0.72);
    if block.lines.is_empty() {
        // An empty active block: the caret sits on the card's first row.
        if let Some(card) = block.card {
            return vec![fill(
                Bounds::new(
                    point(
                        card.origin.x + px(leaf::CARD_BORDER + leaf::CARD_PAD_X),
                        card.origin.y + px(leaf::CARD_PAD_Y),
                    ),
                    size(px(1.), caret_h),
                ),
                rgb(roles.accent),
            )];
        }
        return Vec::new();
    }
    let Some(line) = caret_line(block, model) else {
        return Vec::new();
    };
    let index = line.source_to_display(model.caret);
    let pos = match &line.shaped {
        Some(shaped) => {
            let Some(pos) = shaped.position_for_index(index, block.line_height) else {
                return Vec::new();
            };
            pos
        }
        None => point(px(0.), px(0.)),
    };
    let x = layout.column_x + line.x + pos.x;
    let y = line.y + pos.y + px((block.line_height.as_f32() - caret_h.as_f32()) / 2.);
    vec![fill(
        Bounds::new(point(x, y), size(px(1.), caret_h)),
        rgb(roles.accent),
    )]
}

fn range_quads(
    layout: &NoteLayout,
    range: Range<usize>,
    band: gpui::Rgba,
    quads: &mut Vec<PaintQuad>,
) {
    if range.is_empty() {
        return;
    }
    for block in &layout.blocks {
        for line in &block.lines {
            let Some(shaped) = &line.shaped else {
                continue;
            };
            for row in 0..line.rows {
                let (row_range, row_x) = line.row_geometry(row);
                let overlap_start = range.start.max(row_range.start);
                let overlap_end = range.end.min(row_range.end);
                if overlap_start >= overlap_end {
                    continue;
                }
                let x_at = |offset| {
                    shaped
                        .unwrapped_layout
                        .x_for_index(line.source_to_display(offset))
                        - row_x
                };
                let start = x_at(overlap_start);
                let end = x_at(overlap_end);
                let x_start = start.min(end);
                let x_end = start.max(end);
                quads.push(fill(
                    Bounds::new(
                        point(
                            layout.column_x + line.x + x_start,
                            line.y + block.line_height * row as f32,
                        ),
                        size((x_end - x_start).max(px(1.)), block.line_height),
                    ),
                    band,
                ));
            }
        }
    }
}

fn find_quads(
    layout: &NoteLayout,
    matches: &[Range<usize>],
    current: usize,
    roles: &Roles,
) -> Vec<PaintQuad> {
    let mut quads = Vec::new();
    let other_band = hex_alpha(roles.pending, 0.22);
    let active_band = hex_alpha(roles.accent, 0.35);
    for (i, m) in matches.iter().enumerate() {
        let band = if i == current {
            active_band
        } else {
            other_band
        };
        range_quads(layout, m.clone(), band, &mut quads);
    }
    quads
}

fn selection_quads(layout: &NoteLayout, model: &EditorModel, roles: &Roles) -> Vec<PaintQuad> {
    let selection = model.selection();
    if selection.is_empty() {
        return Vec::new();
    }
    let band = hex_alpha(roles.accent_soft.0, roles.accent_soft.1);
    let mut quads = Vec::new();
    range_quads(layout, selection, band, &mut quads);
    quads
}

// ---- Hit testing (used by the editor's mouse handlers and tests) ----

impl NoteLayout {
    /// Maps a point in element-local coordinates to a source byte offset.
    pub fn index_for_point(&self, _model: &EditorModel, local: Point<Pixels>) -> Option<usize> {
        if self.blocks.is_empty() {
            return Some(0);
        }
        let first = self.blocks.first()?;
        if local.y < first.bounds.origin.y {
            return Some(first.span.content.start);
        }
        for block in &self.blocks {
            if local.y < block.bounds.origin.y + block.bounds.size.height {
                return Some(self.index_in_block(block, local));
            }
        }
        let last = self.blocks.last()?;
        Some(last.span.content.end)
    }

    fn index_in_block(&self, block: &LaidOutBlock, local: Point<Pixels>) -> usize {
        if block.lines.is_empty() {
            return block.span.content.end;
        }
        let Some(hit_band) = block
            .lines
            .iter()
            .find(|line| local.y < line.y + block.line_height * line.rows as f32)
        else {
            return block.span.content.end;
        };
        let row_y = hit_band.y;
        let line = block
            .lines
            .iter()
            .filter(|l| l.y == row_y)
            .rfind(|l| self.column_x + l.x <= local.x)
            .unwrap_or(hit_band);
        let Some(shaped) = &line.shaped else {
            return line.source_start;
        };
        let p = point(local.x - self.column_x - line.x, local.y - line.y);
        let index = match shaped.closest_index_for_position(p, block.line_height) {
            Ok(index) | Err(index) => index,
        };
        line.display_to_source(index.min(line.text.len()))
    }

    pub fn vertical_target(&self, model: &EditorModel, down: bool) -> Option<usize> {
        let caret = self.point_for_offset(model.caret)?;
        let mut previous = None;
        for block in &self.blocks {
            for line in &block.lines {
                for row in 0..line.rows {
                    let top = line.y + block.line_height * row as f32;
                    let center = point(caret.x, top + block.line_height / 2.);
                    if down && top > caret.y {
                        return Some(self.index_in_block(block, center));
                    }
                    if !down && top >= caret.y {
                        return previous;
                    }
                    previous = Some(self.index_in_block(block, center));
                }
            }
        }
        None
    }

    /// Maps a source byte offset to a point in element-local coordinates —
    /// the caret's position, and the exact inverse of
    /// [`Self::index_for_point`] for offsets inside laid-out lines.
    pub fn point_for_offset(&self, offset: usize) -> Option<Point<Pixels>> {
        for block in &self.blocks {
            if !(block.span.content.start <= offset && offset <= block.span.content.end) {
                continue;
            }
            for line in &block.lines {
                if offset <= line.display_to_source(line.text.len()) {
                    let index = line.source_to_display(offset);
                    let pos = match &line.shaped {
                        Some(shaped) => shaped.position_for_index(index, block.line_height)?,
                        None => point(px(0.), px(0.)),
                    };
                    return Some(point(self.column_x + line.x + pos.x, line.y + pos.y));
                }
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::GRUVBOX;
    use gpui::{Modifiers, ScrollDelta, ScrollEvent, TestAppContext};

    #[gpui::test]
    fn wrapped_prose_and_task_share_one_selection_and_history(cx: &mut TestAppContext) {
        let source = "# Harbor lights\n\nThe café beside the harbor keeps its light on after dark. From the last table you can see the returning ferries, the tide shifting against the pier, and the windows opening one by one across the quay. Bring a notebook when the forecast says rain. 🧭\n\n- [ ] Check the tide\n- [x] Mark the route\n\n```rust\nfn main() {\n    println!(\"harbor\");\n}\n```\n\nThe harbor is quiet again.\n";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new(source, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(420.), px(900.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            assert!(layout.eyebrow.is_some());
            let tasks = layout
                .blocks
                .iter()
                .find(|block| block.span.kind == BlockKind::TaskList)
                .unwrap();
            assert_eq!(tasks.checkboxes.len(), 2);
            assert!(tasks.checkboxes[0].bounds.origin.y < tasks.checkboxes[1].bounds.origin.y);
        });

        let after_cafe = source.find("café").unwrap() + "café".len();
        let task_end = source.find("Check the tide").unwrap() + "Check the tide".len();
        let later_prose = source.find("returning ferries").unwrap();
        let click = editor.read_with(cx, |editor, _| {
            let point = editor.point_for_offset(later_prose).unwrap();
            let first = editor.point_for_offset(after_cafe).unwrap();
            assert!(point.y > first.y, "prose wraps at the narrow width");
            point + gpui::point(px(0.), px(2.))
        });
        cx.simulate_click(click, Modifiers::default());
        assert_eq!(
            editor.read_with(cx, |editor, _| editor.model.caret),
            later_prose
        );

        cx.update(|window, cx| window.draw(cx).clear(cx));
        let prose_click = editor.read_with(cx, |editor, _| {
            editor.point_for_offset(after_cafe).unwrap() + point(px(0.), px(2.))
        });
        cx.simulate_click(prose_click, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let task_click = editor.read_with(cx, |editor, _| {
            editor.point_for_offset(task_end).unwrap() + point(px(0.), px(2.))
        });
        cx.simulate_click(
            task_click,
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.selection(), after_cafe..task_end);
            assert!(editor.model.undo.is_empty());
            let layout = editor.last_layout.as_ref().unwrap();
            let bands = selection_quads(layout, &editor.model, &GRUVBOX);
            let task = layout.blocks.iter().find(|block| block.active).unwrap();
            assert!(
                bands
                    .iter()
                    .any(|band| task.bounds.contains(&band.bounds.origin))
            );
            assert!(
                bands
                    .iter()
                    .any(|band| band.bounds.origin.y < task.bounds.origin.y)
            );
        });

        cx.simulate_keystrokes("ctrl-c");
        assert_eq!(
            cx.read_from_clipboard().unwrap().text().as_deref(),
            Some(&source[after_cafe..task_end])
        );
        cx.simulate_keystrokes("ctrl-v ctrl-z");
        editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.source, source);
            assert_eq!(editor.model.selection(), after_cafe..task_end);
        });
    }

    #[gpui::test]
    fn wheel_scroll_can_leave_the_caret_outside_the_viewport(cx: &mut TestAppContext) {
        let source = "A long title that must leave room for the word count and help key while this note scrolls.\n\n".repeat(50);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new(source, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(420.), px(360.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        if cfg!(debug_assertions) {
            let summary = cx.debug_bounds("status-summary").unwrap();
            assert!(summary.origin.x + summary.size.width <= px(420.));
        }
        cx.simulate_event(ScrollEvent {
            position: point(px(200.), px(150.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-520.))),
            ..Default::default()
        });
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |editor, _| {
            assert_eq!(editor.scroll_y, px(520.));
            assert!(editor.point_for_offset(0).unwrap().y < px(0.));
        });
    }

    #[gpui::test]
    fn enter_at_end_of_paragraph_immediately_moves_caret_to_new_line(cx: &mut TestAppContext) {
        let source = "First paragraph";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let before = editor.read_with(cx, |editor, _| {
            editor.point_for_offset(editor.model.caret).unwrap()
        });

        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let after_one = editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.source, "First paragraph\n");
            assert_eq!(editor.model.active_block(), 0);
            editor.point_for_offset(editor.model.caret).unwrap()
        });
        assert!(
            after_one.y > before.y,
            "single Enter must move caret down immediately ({before:?} -> {after_one:?})"
        );

        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let after_two = editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.source, "First paragraph\n\n");
            assert_eq!(editor.model.active_block(), 1);
            let layout = editor.last_layout.as_ref().unwrap();
            assert_eq!(layout.blocks.len(), 2);
            assert!(layout.blocks[1].active);
            editor.point_for_offset(editor.model.caret).unwrap()
        });
        assert!(after_two.y > after_one.y);

        cx.simulate_keystrokes("N e x t");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.source, "First paragraph\n\nNext");
            assert_eq!(editor.model.active_block(), 1);
        });

        cx.simulate_keystrokes("ctrl-z ctrl-z ctrl-z ctrl-z ctrl-z ctrl-z");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.source, source);
        });
    }

    #[gpui::test]
    fn enter_after_heading_creates_visible_paragraph_below_formatted_heading(
        cx: &mut TestAppContext,
    ) {
        let source = "# Harbor lights";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let heading_y = editor.read_with(cx, |editor, _| {
            editor.last_layout.as_ref().unwrap().blocks[0]
                .bounds
                .origin
                .y
        });

        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.source, "# Harbor lights\n");
            let layout = editor.last_layout.as_ref().unwrap();
            assert_eq!(layout.blocks.len(), 2);
            assert!(!layout.blocks[0].active);
            assert!(layout.blocks[1].active);
            let p = editor.point_for_offset(editor.model.caret).unwrap();
            assert!(p.y > heading_y);
        });
    }

    #[gpui::test]
    fn enter_inside_fence_renders_empty_line_with_caret(cx: &mut TestAppContext) {
        let source = "```rust\nfn main() {}\n```";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            let pos = source.find("fn main() {}").unwrap() + "fn main() {}".len();
            editor.model.set_caret(pos);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let (height_before, caret_before) = editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            (
                layout.blocks[0].bounds.size.height,
                editor.point_for_offset(editor.model.caret).unwrap(),
            )
        });

        cx.simulate_keystrokes("enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            let height_after = layout.blocks[0].bounds.size.height;
            let caret_after = editor.point_for_offset(editor.model.caret).unwrap();
            assert!(height_after > height_before);
            assert!(caret_after.y > caret_before.y);
        });
    }

    #[gpui::test]
    fn shift_enter_moves_caret_to_new_line(cx: &mut TestAppContext) {
        let source = "First line";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let before = editor.read_with(cx, |editor, _| {
            editor.point_for_offset(editor.model.caret).unwrap()
        });
        cx.simulate_keystrokes("shift-enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let after = editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.source, "First line\n");
            editor.point_for_offset(editor.model.caret).unwrap()
        });
        assert!(after.y > before.y);
    }

    #[gpui::test]
    fn multiline_paragraph_renders_all_lines_when_inactive(cx: &mut TestAppContext) {
        let source = "line one\nline two\nline three";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_keystrokes("enter enter");
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let line_three_click = editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            assert_eq!(layout.blocks.len(), 2);
            let block = &layout.blocks[0];
            assert!(!block.active);
            assert_eq!(block.lines.len(), 3);
            assert_eq!(block.lines[0].text, "line one");
            assert_eq!(block.lines[1].text, "line two");
            assert_eq!(block.lines[2].text, "line three");
            assert!(block.lines[0].y < block.lines[1].y);
            assert!(block.lines[1].y < block.lines[2].y);

            let off = source.find("three").unwrap();
            editor.point_for_offset(off).unwrap() + point(px(0.), px(2.))
        });

        cx.simulate_click(line_three_click, Modifiers::default());
        editor.read_with(cx, |editor, _| {
            let off = source.find("three").unwrap();
            assert!(
                editor.model.caret >= source.find("line three").unwrap(),
                "clicking line three places caret on line three, got {}",
                editor.model.caret
            );
            assert!((editor.model.caret as isize - off as isize).abs() <= 2);
        });
    }

    #[gpui::test]
    fn multiple_enters_keep_moving_caret_down_without_jumping_on_type(cx: &mut TestAppContext) {
        let source = "hello";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let y0 = editor.read_with(cx, |editor, _| {
            editor.point_for_offset(editor.model.caret).unwrap().y
        });

        let mut prev_y = y0;
        for step in 1..=4 {
            cx.simulate_keystrokes("enter");
            cx.update(|window, cx| window.draw(cx).clear(cx));
            let next_y = editor.read_with(cx, |editor, _| {
                editor.point_for_offset(editor.model.caret).unwrap().y
            });
            assert!(
                next_y > prev_y,
                "Enter #{step} must move caret down ({prev_y:?} -> {next_y:?})"
            );
            prev_y = next_y;
        }

        cx.simulate_keystrokes("w");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let after_type_y = editor.read_with(cx, |editor, _| {
            assert_eq!(editor.model.source, "hello\n\n\n\nw");
            editor.point_for_offset(editor.model.caret).unwrap().y
        });
        assert_eq!(
            after_type_y, prev_y,
            "typing after multiple Enters must not jump"
        );

        // Also from an empty document: 3 Enters strictly advance caret y each time.
        let (empty_ed, cx2) = cx.add_window_view(|window, cx| {
            let editor = Editor::new("", None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx2.simulate_resize(size(px(800.), px(600.)));
        cx2.update(|window, cx| window.draw(cx).clear(cx));
        let mut ey = empty_ed.read_with(cx2, |editor, _| {
            editor.point_for_offset(editor.model.caret).unwrap().y
        });
        for step in 1..=3 {
            cx2.simulate_keystrokes("enter");
            cx2.update(|window, cx| window.draw(cx).clear(cx));
            let next_y = empty_ed.read_with(cx2, |editor, _| {
                editor.point_for_offset(editor.model.caret).unwrap().y
            });
            assert!(
                next_y > ey,
                "Empty doc Enter #{step} must move caret down ({ey:?} -> {next_y:?})"
            );
            ey = next_y;
        }
    }

    #[gpui::test]
    fn inline_formatted_paragraph_maps_clicks_to_exact_source_bytes(cx: &mut TestAppContext) {
        let source = "Start **bold** and `code` and [link](https://example.com) end\n\nSecond";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let code_click = editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            assert!(!layout.blocks[0].active);
            assert_eq!(
                layout.blocks[0].lines[0].text,
                "Start bold and code and link end"
            );
            let off = source.find("code").unwrap();
            editor.point_for_offset(off).unwrap() + point(px(0.), px(2.))
        });

        cx.simulate_click(code_click, Modifiers::default());
        editor.read_with(cx, |editor, _| {
            let off = source.find("code").unwrap();
            assert!((editor.model.caret as isize - off as isize).abs() <= 1);
        });
    }

    #[gpui::test]
    fn renders_bullet_ordered_blockquote_rule_and_table_blocks(cx: &mut TestAppContext) {
        let source = "- one\n- two\n\n1. first\n2. second\n\n> quoted\n\n---\n\n| A | B |\n| --- | --- |\n| 1 | 2 |\n\ntail";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(900.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            assert_eq!(layout.blocks[0].span.kind, BlockKind::BulletList);
            assert_eq!(layout.blocks[0].gutter_labels.len(), 2);
            assert_eq!(layout.blocks[1].span.kind, BlockKind::OrderedList);
            assert_eq!(layout.blocks[1].gutter_labels.len(), 2);
            assert_eq!(layout.blocks[2].span.kind, BlockKind::Blockquote);
            assert_eq!(layout.blocks[2].rails.len(), 1);
            assert_eq!(layout.blocks[3].span.kind, BlockKind::Rule);
            assert_eq!(layout.blocks[3].rails.len(), 1);
            assert_eq!(layout.blocks[4].span.kind, BlockKind::Table);
            assert_eq!(layout.blocks[4].lines.len(), 4);
            let cell_texts: Vec<&str> = layout.blocks[4]
                .lines
                .iter()
                .map(|l| l.text.as_ref())
                .collect();
            assert_eq!(cell_texts, vec!["A", "B", "1", "2"]);
            assert_eq!(layout.blocks[4].rails.len(), 2);
        });
    }

    #[gpui::test]
    fn renders_full_gfm_strikethrough_nested_styles_and_links(cx: &mut TestAppContext) {
        let source = "Plain **bold *both* ~~struck~~** `code` [link](https://example.com) [^1] \\*esc\n\n[^1]: Note.\n\ncaret";
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            let para = &layout.blocks[0];
            assert!(!para.active);
            let line = &para.lines[0];
            assert!(line.text.contains("struck"));
            assert!(line.text.contains("*esc"));
            assert!(!line.text.contains("~~"));
            assert_eq!(line.links.len(), 1);
            assert_eq!(line.links[0].url, "https://example.com");

            // Check that `parse_inline_runs` produces a strikethrough run on `struck`.
            let (_, runs, _, _) = parse_inline_runs(
                "~~struck~~",
                0,
                gpui::font("Source Serif 4"),
                rgb(0xebdbb2).into(),
                &editor.theme.roles(),
            );
            assert!(runs.iter().any(|r| r.strikethrough.is_some()));

            // FootnoteDef block rendered cleanly.
            assert_eq!(layout.blocks[1].span.kind, BlockKind::FootnoteDef);
            assert_eq!(layout.blocks[1].gutter_labels.len(), 1);
        });
    }

    #[gpui::test]
    fn renders_nested_lists_blockquotes_and_multilang_fences(cx: &mut TestAppContext) {
        let source = "- top\n  - nested\n    - [ ] sub task\n\n> outer\n>> inner\n\n```typescript\nconst x: number = 1;\n```\n\n![missing](missing.png)\n\ncaret";
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(900.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            assert_eq!(layout.blocks[0].span.kind, BlockKind::BulletList);
            assert_eq!(layout.blocks[0].checkboxes.len(), 1);
            assert!(layout.blocks[0].checkboxes[0].bounds.origin.x > layout.column_x);

            assert_eq!(layout.blocks[1].span.kind, BlockKind::Blockquote);
            assert!(layout.blocks[1].rails.len() >= 3);

            assert_eq!(layout.blocks[2].span.kind, BlockKind::Fence);
            assert_eq!(
                layout.blocks[2].gutter_labels.len(),
                1,
                "language badge shown"
            );

            assert_eq!(layout.blocks[3].span.kind, BlockKind::Image);
            assert_eq!(
                layout.blocks[3].frame_cards.len(),
                1,
                "fallback card for missing image"
            );
        });
    }

    #[gpui::test]
    fn clicking_second_column_of_table_places_caret_in_second_column(cx: &mut TestAppContext) {
        let source = "| Left | Right |\n| --- | --- |\n| one | two |\n\ncaret";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, None, cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let right_col_click = editor.read_with(cx, |editor, _| {
            let off = source.find("two").unwrap();
            editor.point_for_offset(off).unwrap() + point(px(2.), px(4.))
        });
        cx.simulate_click(right_col_click, Modifiers::default());
        editor.read_with(cx, |editor, _| {
            let two_start = source.find("two").unwrap();
            let two_end = two_start + "two".len();
            assert!(
                (two_start..=two_end).contains(&editor.model.caret),
                "expected caret in 'two' ({two_start}..={two_end}), got {}",
                editor.model.caret
            );
        });
    }

    #[gpui::test]
    fn indented_and_unclosed_fences_render_code_lines_cleanly(cx: &mut TestAppContext) {
        let source = "intro\n\n  ```rust\n  let x = 1;\n  ```\n\n```rust\nlet open = 2;";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new(source, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |editor, _| {
            let layout = editor.last_layout.as_ref().unwrap();
            assert_eq!(layout.blocks[1].span.kind, BlockKind::Fence);
            assert_eq!(layout.blocks[1].lines.len(), 1);
            assert_eq!(layout.blocks[1].lines[0].text, "  let x = 1;");
            assert_eq!(layout.blocks[2].span.kind, BlockKind::Fence);
            assert_eq!(layout.blocks[2].lines.len(), 1);
            assert_eq!(layout.blocks[2].lines[0].text, "let open = 2;");
        });
    }
}
