//! The `tabula` GPUI editor model: one authoritative Markdown source buffer,
//! one logical selection and one edit history that span every block.
//!
//! Pure Rust: no GPUI types, so every rule here is testable without a window.
//! All offsets are UTF-8 byte offsets into [`EditorModel::source`] and always
//! sit on `char` boundaries. Block structure comes from `tabula-core`
//! (`split_blocks`/`merge_blocks`), whose `content + tail` partitions the
//! source byte-exactly — spans here are derived from those lengths, never
//! stored separately, so they cannot drift from the bytes.

use std::ops::Range;

use tabula_core::split_blocks;

/// Undo history cap.
pub const UNDO_STEPS: usize = 256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditGroupKind {
    InsertWord,
    InsertSpace,
    Backspace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct EditGroup {
    kind: EditGroupKind,
    caret: usize,
}

/// One entry of the single, cross-block edit history: the whole source plus
/// the caret and selection anchor that went with it. Moving the caret or
/// switching the active block never produces one — only edits do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Snapshot {
    pub source: String,
    pub caret: usize,
    pub anchor: usize,
}

/// A top-level block of the source, as a byte range plus the kind the
/// presentation layer renders it as. `content` excludes the block's tail —
/// the separator bytes belong to no block's visible text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockSpan {
    /// Byte range of the block's content (what `split_blocks` put in `content`).
    pub content: Range<usize>,
    /// Byte range of the separator that follows (what it put in `tail`).
    pub tail: Range<usize>,
    pub kind: BlockKind,
}

/// The top-level Markdown block kinds Leaf renders.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockKind {
    Heading(u8),
    Paragraph,
    TaskList,
    BulletList,
    OrderedList,
    Blockquote,
    Rule,
    Table,
    Fence,
    Frontmatter,
    Image,
    FootnoteDef,
}

/// A standalone Markdown image block (`![alt](url)` or `![alt](url "title")`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StandaloneImage {
    pub alt: String,
    pub url: String,
    pub title: Option<String>,
}

/// Parses a single-line standalone image block `![alt](url)` (with optional `<url>` or `"title"`).
pub fn parse_standalone_image(content: &str) -> Option<StandaloneImage> {
    if content.contains('\n') {
        return None;
    }
    let t = content.trim();
    let rest = t.strip_prefix("![")?;
    let close_alt = rest.find("](")?;
    let alt = rest[..close_alt].to_owned();
    let after = rest[close_alt + 2..].strip_suffix(')')?.trim();
    if after.is_empty() {
        return None;
    }
    let (url, title) = if let Some(inner) = after.strip_prefix('<') {
        let end_angle = inner.find('>')?;
        let url = inner[..end_angle].trim().to_owned();
        let rem = inner[end_angle + 1..].trim();
        let title = parse_image_title(rem);
        (url, title)
    } else if let Some(sp) = after.find(|c: char| c.is_whitespace()) {
        let url = after[..sp].to_owned();
        let rem = after[sp..].trim();
        let title = parse_image_title(rem);
        (url, title)
    } else {
        (after.to_owned(), None)
    };
    if url.is_empty() {
        return None;
    }
    Some(StandaloneImage { alt, url, title })
}

fn parse_image_title(rem: &str) -> Option<String> {
    if rem.is_empty() {
        return None;
    }
    if let Some(s) = rem.strip_prefix('"').and_then(|r| r.strip_suffix('"')) {
        return Some(s.to_owned());
    }
    if let Some(s) = rem.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        return Some(s.to_owned());
    }
    None
}

impl BlockKind {
    pub fn detect(content: &str) -> Self {
        let stripped = content.strip_prefix('\u{feff}').unwrap_or(content);
        let mut lines = stripped.lines();
        if let Some(first) = lines.next()
            && first.trim_end() == "---"
            && let Some(last) = lines.last()
            && last.trim_end() == "---"
        {
            return BlockKind::Frontmatter;
        }
        Self::detect_non_frontmatter(content)
    }

    fn detect_non_frontmatter(content: &str) -> Self {
        if is_rule_block(content) {
            return BlockKind::Rule;
        }
        if let Some(heading) = tabula_core::heading(content) {
            return BlockKind::Heading(heading.level);
        }
        if content
            .lines()
            .next()
            .is_some_and(|first| tabula_core::fence_opener(first).is_some())
        {
            return BlockKind::Fence;
        }
        if parse_standalone_image(content).is_some() {
            return BlockKind::Image;
        }
        if content.starts_with("[^")
            && let Some(close) = content.find("]:")
            && close > 2
        {
            return BlockKind::FootnoteDef;
        }
        if let Some(first) = content.lines().next() {
            let trimmed = first.trim_start();
            if is_task_prefix(trimmed).is_some() {
                return BlockKind::TaskList;
            }
            if trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ") {
                return BlockKind::BulletList;
            }
            if ordered_prefix_len(trimmed).is_some() {
                return BlockKind::OrderedList;
            }
            if trimmed == ">" || trimmed.starts_with("> ") || trimmed.starts_with(">>") {
                return BlockKind::Blockquote;
            }
        }
        if is_table_block(content) {
            return BlockKind::Table;
        }
        BlockKind::Paragraph
    }
}

/// Matches a task list prefix (`- [ ]`, `* [x]`, `+ [X]`, etc.) at the start of a
/// trimmed line, returning `(done, prefix_bytes_including_trailing_space_if_any)`.
pub fn is_task_prefix(trimmed: &str) -> Option<(bool, usize)> {
    let b = trimmed.as_bytes();
    if b.len() < 5
        || !matches!(b[0], b'-' | b'*' | b'+')
        || b[1] != b' '
        || b[2] != b'['
        || b[4] != b']'
    {
        return None;
    }
    let done = match b[3] {
        b' ' => false,
        b'x' | b'X' => true,
        _ => return None,
    };
    if b.len() == 5 {
        Some((done, 5))
    } else if matches!(b[5], b' ' | b'\t') {
        Some((done, 6))
    } else {
        None
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WordClass {
    Whitespace,
    Word,
    Punct,
}

fn word_class(ch: char) -> WordClass {
    if ch.is_whitespace() {
        WordClass::Whitespace
    } else if ch.is_alphanumeric() || ch == '_' {
        WordClass::Word
    } else {
        WordClass::Punct
    }
}

pub fn prev_word_boundary(source: &str, offset: usize) -> usize {
    let mut i = offset.min(source.len());
    while i > 0 {
        let Some((pos, ch)) = source[..i].char_indices().next_back() else {
            break;
        };
        if word_class(ch) != WordClass::Whitespace {
            break;
        }
        i = pos;
    }
    let Some((_, first_ch)) = source[..i].char_indices().next_back() else {
        return 0;
    };
    let cls = word_class(first_ch);
    while i > 0 {
        let Some((pos, ch)) = source[..i].char_indices().next_back() else {
            break;
        };
        if word_class(ch) != cls {
            break;
        }
        i = pos;
    }
    i
}

pub fn next_word_boundary(source: &str, offset: usize) -> usize {
    let mut i = offset.min(source.len());
    while i < source.len() {
        let Some(ch) = source[i..].chars().next() else {
            break;
        };
        if word_class(ch) != WordClass::Whitespace {
            break;
        }
        i += ch.len_utf8();
    }
    let Some(first_ch) = source[i..].chars().next() else {
        return source.len();
    };
    let cls = word_class(first_ch);
    while i < source.len() {
        let Some(ch) = source[i..].chars().next() else {
            break;
        };
        if word_class(ch) != cls {
            break;
        }
        i += ch.len_utf8();
    }
    i
}

pub fn ordered_prefix_len(line: &str) -> Option<usize> {
    let digits = line.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits == 0 {
        return None;
    }
    let rest = &line[digits..];
    if rest.starts_with(". ") || rest.starts_with(") ") {
        Some(digits + 2)
    } else {
        None
    }
}

/// Parses leading blockquote `>` markers, returning `(depth, prefix_byte_len)`.
pub fn parse_quote_prefix(raw_line: &str) -> (usize, usize) {
    let mut depth = 0usize;
    let mut idx = 0usize;
    let bytes = raw_line.as_bytes();
    while idx < bytes.len() {
        while idx < bytes.len() && bytes[idx] == b' ' {
            idx += 1;
        }
        if idx < bytes.len() && bytes[idx] == b'>' {
            depth += 1;
            idx += 1;
            if idx < bytes.len() && bytes[idx] == b' ' {
                idx += 1;
            }
        } else {
            break;
        }
    }
    if depth == 0 { (0, 0) } else { (depth, idx) }
}

/// Returns the byte range of the contiguous word/whitespace/punctuation run containing `offset`.
pub fn word_range_at(source: &str, offset: usize) -> Range<usize> {
    if source.is_empty() {
        return 0..0;
    }
    let mut pos = offset.min(source.len());
    while pos > 0 && !source.is_char_boundary(pos) {
        pos -= 1;
    }
    if pos == source.len() {
        let Some((p, _)) = source.char_indices().next_back() else {
            return 0..0;
        };
        pos = p;
    }
    let Some(ch) = source[pos..].chars().next() else {
        return pos..pos;
    };
    let cls = word_class(ch);
    let mut start = pos;
    while start > 0 {
        let Some((p, c)) = source[..start].char_indices().next_back() else {
            break;
        };
        if word_class(c) != cls {
            break;
        }
        start = p;
    }
    let mut end = pos + ch.len_utf8();
    while end < source.len() {
        let Some(c) = source[end..].chars().next() else {
            break;
        };
        if word_class(c) != cls {
            break;
        }
        end += c.len_utf8();
    }
    start..end
}

/// Case-insensitive substring search returning exact UTF-8 byte ranges in `source`.
pub fn find_matches(source: &str, query: &str) -> Vec<Range<usize>> {
    if query.is_empty() || source.is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    if query.is_ascii() {
        let needle = query.as_bytes();
        let hay = source.as_bytes();
        let mut i = 0;
        while i + needle.len() <= hay.len() {
            if hay[i..i + needle.len()].eq_ignore_ascii_case(needle)
                && source.is_char_boundary(i)
                && source.is_char_boundary(i + needle.len())
            {
                out.push(i..i + needle.len());
                i += needle.len();
            } else {
                i += 1;
            }
        }
        return out;
    }

    let query_lower: Vec<char> = query.chars().flat_map(|c| c.to_lowercase()).collect();
    let mut pos = 0;
    while pos < source.len() {
        if let Some(end) = match_case_insensitive_at(source, pos, &query_lower) {
            out.push(pos..end);
            pos = end;
        } else {
            let Some(ch) = source[pos..].chars().next() else {
                break;
            };
            pos += ch.len_utf8();
        }
    }
    out
}

fn match_case_insensitive_at(source: &str, start: usize, query_lower: &[char]) -> Option<usize> {
    let mut qi = 0;
    for (rel, ch) in source[start..].char_indices() {
        let ch_end = start + rel + ch.len_utf8();
        for lc in ch.to_lowercase() {
            if qi >= query_lower.len() || lc != query_lower[qi] {
                return None;
            }
            qi += 1;
        }
        if qi == query_lower.len() {
            return Some(ch_end);
        }
    }
    None
}

fn is_rule_block(content: &str) -> bool {
    if content.contains('\n') {
        return false;
    }
    let trimmed = content.trim();
    let mut chars = trimmed.chars().filter(|c| !c.is_whitespace());
    let Some(first) = chars.next() else {
        return false;
    };
    if !matches!(first, '-' | '*' | '_') {
        return false;
    }
    let mut count = 1usize;
    for ch in chars {
        if ch != first {
            return false;
        }
        count += 1;
    }
    count >= 3
}

fn is_table_block(content: &str) -> bool {
    let mut lines = content.lines();
    let Some(header) = lines.next() else {
        return false;
    };
    let Some(sep) = lines.next() else {
        return false;
    };
    if !header.trim_start().starts_with('|') || !sep.trim_start().starts_with('|') {
        return false;
    }
    let inner = sep.trim().trim_matches('|');
    !inner.is_empty()
        && inner.split('|').all(|cell| {
            let c = cell.trim();
            !c.is_empty() && c.bytes().all(|b| matches!(b, b'-' | b':'))
        })
}

/// The section a Fold (GLOSSARY) of the heading at `index` hides, as indices into `spans`:
/// every span after the heading up to the next heading of the same or a higher level (as many
/// `#` or fewer), or the note's end. Empty when `index` is not a heading's span.
pub fn section_of(spans: &[BlockSpan], index: usize) -> Range<usize> {
    let Some(BlockKind::Heading(level)) = spans.get(index).map(|s| s.kind) else {
        return index..index;
    };
    let end = spans[index + 1..]
        .iter()
        .position(|s| matches!(s.kind, BlockKind::Heading(l) if l <= level))
        .map_or(spans.len(), |i| index + 1 + i);
    index + 1..end
}

/// Whether the span at `index` is a heading with something to fold: a block with content in its
/// section (blank blocks alone fold nothing).
pub fn is_foldable(spans: &[BlockSpan], index: usize) -> bool {
    spans[section_of(spans, index)]
        .iter()
        .any(|s| !s.content.is_empty())
}

/// The index of the heading span opening at `start` — what a Fold is keyed by.
fn heading_at(spans: &[BlockSpan], start: usize) -> Option<usize> {
    spans
        .iter()
        .position(|s| s.content.start == start && matches!(s.kind, BlockKind::Heading(_)))
}

/// The index of the block holding `offset` within `spans`. An offset in a block's tail (the
/// separator — unreachable through the model's motions, but a plain byte offset can land
/// there) counts as that block's end.
fn block_at(spans: &[BlockSpan], offset: usize) -> usize {
    for (i, span) in spans.iter().enumerate() {
        if offset >= span.content.start && offset <= span.content.end {
            return i;
        }
    }
    let mut index = spans.len().saturating_sub(1);
    for (i, span) in spans.iter().enumerate() {
        if offset < span.tail.end {
            index = i;
            break;
        }
    }
    index
}

/// What an edit changed between `old` and `new`: the range of `old` it replaced and how many
/// bytes `new` holds in its place — everything between the two sources' common prefix and
/// common suffix. Undo restores a whole source; this is the edit that restore amounts to.
fn changed_range(old: &str, new: &str) -> (Range<usize>, usize) {
    let prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let room = old.len().min(new.len()) - prefix;
    let suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take(room)
        .take_while(|(a, b)| a == b)
        .count();
    (prefix..old.len() - suffix, new.len() - prefix - suffix)
}

/// The authoritative buffer and everything that moves through it.
#[derive(Clone, Debug)]
pub struct EditorModel {
    pub source: String,
    /// Caret: UTF-8 byte offset, always on a `char` boundary.
    pub caret: usize,
    /// Selection anchor. Equal to `caret` when nothing is selected; the
    /// selection is `min(caret, anchor)..max(caret, anchor)` either way.
    pub anchor: usize,
    /// The single edit history, spanning every block.
    pub undo: Vec<Snapshot>,
    pub redo: Vec<Snapshot>,
    /// IME preedit range (UTF-8 byte offsets), while a composition is open.
    pub marked: Option<Range<usize>>,
    /// The pre-composition snapshot held aside while an IME composition is
    /// open. Pushed into `undo` only when the composition commits, dropped
    /// when it cancels — so a cancelled compose leaves history untouched.
    pending_compose: Option<Snapshot>,
    /// Tracks contiguous typing/backspacing for undo coalescing.
    last_edit: Option<EditGroup>,
    /// Folds (GLOSSARY): the content start of every folded heading. View state, never bytes —
    /// edits carry each one along with its heading ([`splice`](Self::splice),
    /// [`restore`](Self::restore)), and one that no longer opens a heading is gone.
    folds: Vec<usize>,
}

impl EditorModel {
    pub fn new(source: impl Into<String>) -> Self {
        Self::with_caret(source, 0)
    }

    /// A model with the caret at `caret` (clamped onto a `char` boundary and,
    /// when possible, out of any block tail).
    pub fn with_caret(source: impl Into<String>, caret: usize) -> Self {
        let mut model = EditorModel {
            source: source.into(),
            caret: 0,
            anchor: 0,
            undo: Vec::new(),
            redo: Vec::new(),
            marked: None,
            pending_compose: None,
            last_edit: None,
            folds: Vec::new(),
        };
        model.caret = model.snap_to_block_position(caret);
        model.anchor = model.caret;
        model
    }

    /// The block spans of the current source, derived (never stored) so they
    /// cannot disagree with the bytes.
    ///
    /// Splits ATX headings at their first newline (CommonMark) and projects
    /// an active empty line or empty block when the caret sits on trailing
    /// newlines inside a block's tail so pressing Enter visibly moves the
    /// caret immediately.
    pub fn spans(&self) -> Vec<BlockSpan> {
        let mut spans = Vec::new();
        Self::collect_raw_spans(&self.source, 0, &mut spans);

        let total = spans.len();
        let mut projected = Vec::with_capacity(total + 2);
        for (i, mut span) in spans.into_iter().enumerate() {
            let is_last = i + 1 == total;
            let in_tail = self.caret > span.content.end
                && (self.caret < span.tail.end || (self.caret == span.tail.end && is_last));
            if !in_tail {
                let keep = if span.content.is_empty() { 0 } else { 2 };
                Self::push_with_extra_blanks(&self.source, span, keep, &mut projected);
                continue;
            }
            let old_tail_end = span.tail.end;
            let nl_before = self.source[span.content.end..self.caret]
                .bytes()
                .filter(|&b| b == b'\n')
                .count();
            if span.content.is_empty() {
                Self::push_with_extra_blanks(
                    &self.source,
                    BlockSpan {
                        content: span.content,
                        tail: span.tail.start..self.caret,
                        kind: BlockKind::Paragraph,
                    },
                    0,
                    &mut projected,
                );
                Self::push_with_extra_blanks(
                    &self.source,
                    BlockSpan {
                        content: self.caret..self.caret,
                        tail: self.caret..old_tail_end,
                        kind: BlockKind::Paragraph,
                    },
                    2,
                    &mut projected,
                );
            } else if nl_before >= 2
                || (nl_before >= 1 && matches!(span.kind, BlockKind::Heading(_)))
            {
                Self::push_with_extra_blanks(
                    &self.source,
                    BlockSpan {
                        content: span.content,
                        tail: span.tail.start..self.caret,
                        kind: span.kind,
                    },
                    2,
                    &mut projected,
                );
                Self::push_with_extra_blanks(
                    &self.source,
                    BlockSpan {
                        content: self.caret..self.caret,
                        tail: self.caret..old_tail_end,
                        kind: BlockKind::Paragraph,
                    },
                    2,
                    &mut projected,
                );
            } else if nl_before == 1 {
                span.content.end = self.caret;
                span.tail.start = self.caret;
                Self::push_with_extra_blanks(&self.source, span, 2, &mut projected);
            } else {
                Self::push_with_extra_blanks(&self.source, span, 2, &mut projected);
            }
        }
        projected
    }

    fn push_with_extra_blanks(
        source: &str,
        mut span: BlockSpan,
        keep_sep: usize,
        out: &mut Vec<BlockSpan>,
    ) {
        let nl_ends: Vec<usize> = source[span.tail.clone()]
            .bytes()
            .enumerate()
            .filter_map(|(i, b)| (b == b'\n').then_some(span.tail.start + i + 1))
            .collect();
        if keep_sep == 0 {
            let mut cursor = span.tail.start;
            let tail_end = span.tail.end;
            let base_idx = out.len();
            for end in nl_ends {
                out.push(BlockSpan {
                    content: cursor..cursor,
                    tail: cursor..end,
                    kind: BlockKind::Paragraph,
                });
                cursor = end;
            }
            if cursor < tail_end {
                if out.len() > base_idx {
                    out.last_mut().unwrap().tail.end = tail_end;
                } else {
                    out.push(BlockSpan {
                        content: span.content,
                        tail: span.tail,
                        kind: span.kind,
                    });
                }
            }
            return;
        }

        if nl_ends.len() <= keep_sep {
            out.push(span);
            return;
        }

        let sep_end = nl_ends[keep_sep - 1];
        let tail_end = span.tail.end;
        span.tail.end = sep_end;
        out.push(span);

        let mut cursor = sep_end;
        for &end in &nl_ends[keep_sep..] {
            out.push(BlockSpan {
                content: cursor..cursor,
                tail: cursor..end,
                kind: BlockKind::Paragraph,
            });
            cursor = end;
        }
        if cursor < tail_end {
            out.last_mut().unwrap().tail.end = tail_end;
        }
    }

    fn collect_raw_spans(source: &str, base: usize, out: &mut Vec<BlockSpan>) {
        let mut offset = 0;
        for block in split_blocks(source) {
            let content_start = base + offset;
            let content_end = content_start + block.content.len();
            let tail_end = content_end + block.tail.len();
            let kind = if content_start == 0 {
                BlockKind::detect(&block.content)
            } else {
                BlockKind::detect_non_frontmatter(&block.content)
            };
            let is_atx_heading = matches!(kind, BlockKind::Heading(_))
                && block.content.trim_start_matches(' ').starts_with('#');
            if is_atx_heading && let Some(nl) = block.content.find('\n') {
                let split_at = content_start + nl;
                out.push(BlockSpan {
                    content: content_start..split_at,
                    tail: split_at..split_at + 1,
                    kind,
                });
                let rest_start = offset + nl + 1;
                let rest_end = offset + block.content.len() + block.tail.len();
                Self::collect_raw_spans(&source[rest_start..rest_end], base + rest_start, out);
            } else {
                out.push(BlockSpan {
                    content: content_start..content_end,
                    tail: content_end..tail_end,
                    kind,
                });
            }
            offset += block.content.len() + block.tail.len();
        }
    }

    /// The index of the block holding the caret within `spans` (see [`block_at`]).
    pub fn active_block_in(&self, spans: &[BlockSpan]) -> usize {
        block_at(spans, self.caret)
    }

    pub fn active_block(&self) -> usize {
        let spans = self.spans();
        self.active_block_in(&spans)
    }

    pub fn active_kind(&self) -> BlockKind {
        let spans = self.spans();
        spans
            .get(self.active_block_in(&spans))
            .map(|span| span.kind)
            .unwrap_or(BlockKind::Paragraph)
    }

    /// The logical selection, ordered.
    pub fn selection(&self) -> Range<usize> {
        self.caret.min(self.anchor)..self.caret.max(self.anchor)
    }

    pub fn has_selection(&self) -> bool {
        self.caret != self.anchor
    }

    /// The selected text, exactly as `copy` puts it on the clipboard —
    /// separator bytes included when the selection crosses blocks.
    pub fn selected_text(&self) -> String {
        self.source[self.selection()].to_owned()
    }

    pub fn word_count(&self) -> usize {
        self.source.split_whitespace().count()
    }

    // ---- Motions. None of these touch the bytes or the history. ----

    /// Places the caret (collapsing any selection) at `offset`, snapped to a
    /// `char` boundary and out of block tails.
    pub fn set_caret(&mut self, offset: usize) {
        self.caret = self.snap_to_block_position(offset);
        self.anchor = self.caret;
        self.last_edit = None;
    }

    /// Extends the selection to `offset` (the anchor stays put).
    pub fn extend_selection(&mut self, offset: usize) {
        self.caret = self.snap_to_block_position(offset);
        self.last_edit = None;
    }

    fn snap_to_block_position(&self, offset: usize) -> usize {
        let offset = self.snap_to_char(offset);
        // A position inside a block's tail is invisible: pin it to the end of
        // that block's content.
        for span in self.spans() {
            if offset > span.content.end && offset < span.tail.end {
                return span.content.end;
            }
        }
        offset
    }

    fn snap_to_char(&self, offset: usize) -> usize {
        let offset = offset.min(self.source.len());
        if self.source.is_char_boundary(offset) {
            return offset;
        }
        let mut down = offset;
        while !self.source.is_char_boundary(down) {
            down -= 1;
        }
        down
    }

    fn move_to(&mut self, target: usize, extend: bool) {
        let target = self.past_folds(target);
        if extend {
            self.extend_selection(target);
        } else {
            self.set_caret(target);
        }
    }

    /// Left across the buffer, skipping block separators: from a block's
    /// first position Left lands on the previous block's last position (and
    /// vice versa going [`right`](Self::right)) — the separator's two
    /// newlines are never rest stops. `extend` keeps the anchor where it is.
    pub fn left(&mut self, extend: bool) {
        let target = self.position_left_of(self.caret);
        self.move_to(target, extend);
    }

    pub fn right(&mut self, extend: bool) {
        let target = self.position_right_of(self.caret);
        self.move_to(target, extend);
    }

    /// The position Left lands on: the previous grapheme, or the previous
    /// block's content end when the caret opens a block.
    pub fn position_left_of(&self, offset: usize) -> usize {
        let spans = self.spans();
        if let Some((i, span)) = spans
            .iter()
            .enumerate()
            .find(|(_, s)| s.content.start == offset)
        {
            if i > 0 {
                return spans[i - 1].content.end;
            }
            return span.content.start;
        }
        prev_grapheme(&self.source, offset)
    }

    /// The position Right lands on: the next grapheme, or the next block's
    /// content start when the caret closes a block.
    pub fn position_right_of(&self, offset: usize) -> usize {
        let spans = self.spans();
        if let Some((i, span)) = spans
            .iter()
            .enumerate()
            .find(|(_, s)| s.content.end == offset)
        {
            if i + 1 < spans.len() {
                return spans[i + 1].content.start;
            }
            return span.content.end;
        }
        next_grapheme(&self.source, offset)
    }

    /// Moves to the start or end of the line (hard `\n`), crossing into the
    /// neighbouring block's edge positions at a fence's inner lines.
    pub fn line_start(&self, offset: usize) -> usize {
        let start = self.source[..offset]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        self.snap_to_block_position(start)
    }

    pub fn line_end(&self, offset: usize) -> usize {
        let end = self.source[offset..]
            .find('\n')
            .map(|i| offset + i)
            .unwrap_or(self.source.len());
        self.snap_to_block_position(end)
    }

    pub fn move_home(&mut self, extend: bool) {
        let target = self.line_start(self.caret);
        self.move_to(target, extend);
    }

    pub fn move_end(&mut self, extend: bool) {
        let target = self.line_end(self.caret);
        self.move_to(target, extend);
    }

    pub fn move_word_left(&mut self, extend: bool) {
        let raw = prev_word_boundary(&self.source, self.caret);
        let target = self.snap_to_block_position(raw);
        self.move_to(target, extend);
    }

    pub fn move_word_right(&mut self, extend: bool) {
        let raw = next_word_boundary(&self.source, self.caret);
        let target = self.snap_to_block_position(raw);
        self.move_to(target, extend);
    }

    pub fn move_block_up(&mut self, extend: bool) {
        let spans = self.spans();
        let cur = self.active_block_in(&spans);
        let target = if let Some(span) = spans.get(cur) {
            if self.caret > span.content.start {
                span.content.start
            } else if cur > 0 {
                spans[cur - 1].content.start
            } else {
                0
            }
        } else {
            0
        };
        self.move_to(target, extend);
    }

    pub fn move_block_down(&mut self, extend: bool) {
        let spans = self.spans();
        let cur = self.active_block_in(&spans);
        let target = if cur + 1 < spans.len() {
            spans[cur + 1].content.start
        } else {
            self.source.len()
        };
        self.move_to(target, extend);
    }

    pub fn move_doc_start(&mut self, extend: bool) {
        let target = self.snap_to_block_position(0);
        self.move_to(target, extend);
    }

    pub fn move_doc_end(&mut self, extend: bool) {
        let target = self.snap_to_block_position(self.source.len());
        self.move_to(target, extend);
    }

    // ---- Folds (GLOSSARY). View state over the bytes: none of these touch the source or the
    // history, and the caret is never out of sight. ----

    /// Whether the heading opening at `start` (its span's content start) is folded.
    pub fn is_folded(&self, start: usize) -> bool {
        self.folds.contains(&start)
    }

    /// Which of `spans` the folds hide: the section of every folded heading not itself hidden,
    /// unless that section holds the caret — a fold never hides it, whatever put it there (a
    /// jump, an edit, the IME), and folds the section again once it has left.
    pub fn hidden_in(&self, spans: &[BlockSpan]) -> Vec<bool> {
        let mut hidden = vec![false; spans.len()];
        if self.folds.is_empty() {
            return hidden;
        }
        let active = self.active_block_in(spans);
        for (i, span) in spans.iter().enumerate() {
            if hidden[i] || !self.is_folded(span.content.start) {
                continue;
            }
            let section = section_of(spans, i);
            if !section.contains(&active) {
                hidden[section].fill(true);
            }
        }
        hidden
    }

    /// Folds the section holding the caret — the one under the nearest heading at or above it —
    /// or opens it when it is folded (see [`toggle_fold_at`](Self::toggle_fold_at)). `false`
    /// when no heading owns the caret.
    pub fn toggle_fold(&mut self) -> bool {
        let spans = self.spans();
        let active = self.active_block_in(&spans);
        let Some(heading) = (0..spans.len().min(active + 1))
            .rev()
            .find(|&i| matches!(spans[i].kind, BlockKind::Heading(_)))
        else {
            return false;
        };
        self.toggle_fold_at(spans[heading].content.start)
    }

    /// Folds the section of the heading opening at `start`, or opens it when it is folded.
    /// Folding a section that holds the caret brings the caret up to the heading's end, so it
    /// stays in sight. `false` when `start` opens no heading with anything to fold.
    pub fn toggle_fold_at(&mut self, start: usize) -> bool {
        let before = self.folds.len();
        self.folds.retain(|&f| f != start);
        if self.folds.len() != before {
            return true;
        }
        let spans = self.spans();
        let Some(heading) = heading_at(&spans, start).filter(|&i| is_foldable(&spans, i)) else {
            return false;
        };
        self.folds.push(start);
        if section_of(&spans, heading).contains(&self.active_block_in(&spans)) {
            self.set_caret(spans[heading].content.end);
        }
        true
    }

    /// Opens every fold — what turning folding off leaves behind.
    pub fn unfold_all(&mut self) {
        self.folds.clear();
    }

    /// Where a motion bound for `target` comes to rest: `target` itself when it is in sight,
    /// else the near edge of the fold hiding it — past the folded section moving forward, back
    /// on its heading moving back (or when nothing follows the section). Motions step over a
    /// fold; a jump into one (Find, the Outline, undo) shows its section while the caret is
    /// there, and leaves it folded behind it.
    fn past_folds(&self, target: usize) -> usize {
        if self.folds.is_empty() {
            return target;
        }
        let spans = self.spans();
        let hidden = self.hidden_in(&spans);
        let at = block_at(&spans, target);
        if !hidden.get(at).copied().unwrap_or(false) {
            return target;
        }
        // The first span before a hidden run is the folded heading that hides it.
        let heading = (0..at).rev().find(|&i| !hidden[i]).unwrap_or(0);
        let after = (at + 1..spans.len()).find(|&i| !hidden[i]);
        match after {
            Some(i) if target > self.caret => spans[i].content.start,
            _ => spans[heading].content.end,
        }
    }

    /// Carries the folds across an edit that replaced `range` with `inserted` bytes: a fold
    /// before the edit stays, one after it moves with its heading, one the edit rewrote is
    /// gone — and so is any left not opening a heading once the bytes have settled.
    fn shift_folds(&mut self, range: Range<usize>, inserted: usize) {
        if self.folds.is_empty() {
            return;
        }
        self.folds.retain_mut(|f| {
            if *f < range.start {
                true
            } else if *f >= range.end {
                *f = *f - range.len() + inserted;
                true
            } else {
                false
            }
        });
        // Raw spans: the caret may not have caught up with the edit yet, and a heading opens
        // at the same byte with or without the caret's projected blank blocks.
        let mut spans = Vec::new();
        Self::collect_raw_spans(&self.source, 0, &mut spans);
        self.folds.retain(|&f| heading_at(&spans, f).is_some());
    }

    // ---- Edits. Every one pushes the single history. ----

    fn snapshot(&self) -> Snapshot {
        Snapshot {
            source: self.source.clone(),
            caret: self.caret,
            anchor: self.anchor,
        }
    }

    fn push_undo(&mut self) {
        self.undo.push(self.snapshot());
        if self.undo.len() > UNDO_STEPS {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Splices `range` (byte offsets) for `text`, pushing one history entry
    /// (coalescing contiguous single-character typing bursts), collapsing the
    /// selection after it and closing any composition.
    pub fn apply(&mut self, range: Range<usize>, text: &str) {
        let start = self.snap_to_char(range.start);
        let end = self.snap_to_char(range.end).max(start);
        let single_char_insert = start == end && text.chars().count() == 1 && !text.contains('\n');
        if single_char_insert {
            let ch = text.chars().next().expect("1 char");
            let kind = if ch.is_whitespace() {
                EditGroupKind::InsertSpace
            } else {
                EditGroupKind::InsertWord
            };
            let can_coalesce = self.last_edit.is_some_and(|prev| {
                prev.caret == start
                    && (prev.kind == kind
                        || (prev.kind == EditGroupKind::InsertWord
                            && kind == EditGroupKind::InsertSpace))
            });
            if !can_coalesce {
                self.push_undo();
            } else {
                self.redo.clear();
            }
            self.splice(start..end, text);
            self.caret = start + text.len();
            self.anchor = self.caret;
            self.marked = None;
            self.pending_compose = None;
            self.last_edit = Some(EditGroup {
                kind,
                caret: self.caret,
            });
            return;
        }
        self.push_undo();
        self.splice(start..end, text);
        self.caret = start + text.len();
        self.anchor = self.caret;
        self.marked = None;
        self.pending_compose = None;
        self.last_edit = None;
    }

    fn apply_backspace(&mut self, range: Range<usize>) {
        let start = self.snap_to_char(range.start);
        let end = self.snap_to_char(range.end).max(start);
        let deleted_has_nl = self.source[start..end].contains('\n');
        let can_coalesce = !deleted_has_nl
            && self
                .last_edit
                .is_some_and(|prev| prev.kind == EditGroupKind::Backspace && prev.caret == end);
        if !can_coalesce {
            self.push_undo();
        } else {
            self.redo.clear();
        }
        self.splice(start..end, "");
        self.caret = start;
        self.anchor = start;
        self.marked = None;
        self.pending_compose = None;
        self.last_edit = if deleted_has_nl {
            None
        } else {
            Some(EditGroup {
                kind: EditGroupKind::Backspace,
                caret: start,
            })
        };
    }

    fn splice(&mut self, range: Range<usize>, text: &str) {
        self.source.replace_range(range.clone(), text);
        self.shift_folds(range, text.len());
    }

    /// Types `text` over the selection (or at the caret).
    pub fn insert(&mut self, text: &str) {
        let range = if self.has_selection() {
            self.selection()
        } else {
            self.caret..self.caret
        };
        self.apply(range, text);
    }

    /// Replaces the entire buffer through the undoable edit path and places the caret at
    /// `caret` (clamped to a char boundary).
    pub fn replace_all(&mut self, text: &str, caret: usize) {
        let end = self.source.len();
        self.apply(0..end, text);
        self.set_caret(caret.min(self.source.len()));
    }

    /// Enter: continues list/task/blockquote markers on the current line (or exits an
    /// empty item), and inserts a plain newline elsewhere or inside fences/frontmatter.
    pub fn enter(&mut self) {
        if self.has_selection() {
            self.insert("\n");
            return;
        }
        let spans = self.spans();
        let active_kind = spans
            .get(self.active_block_in(&spans))
            .map(|s| s.kind)
            .unwrap_or(BlockKind::Paragraph);
        if matches!(active_kind, BlockKind::Fence | BlockKind::Frontmatter) {
            self.insert("\n");
            return;
        }
        let caret = self.caret.min(self.source.len());
        let line_start = self.source[..caret].rfind('\n').map(|i| i + 1).unwrap_or(0);
        let line_end = self.source[caret..]
            .find('\n')
            .map(|i| caret + i)
            .unwrap_or(self.source.len());
        let line = &self.source[line_start..line_end];
        let indent_len = line.len() - line.trim_start_matches([' ', '\t']).len();
        let indent_str = &line[..indent_len];
        let trimmed = &line[indent_len..];

        if let Some((_, prefix_len)) = is_task_prefix(trimmed)
            && caret - line_start >= indent_len + prefix_len
        {
            if trimmed[prefix_len..].trim().is_empty() && caret == line_end {
                self.apply(line_start..line_end, "");
            } else {
                let bullet = trimmed.as_bytes()[0] as char;
                self.insert(&format!("\n{indent_str}{bullet} [ ] "));
            }
            return;
        }
        if (trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ "))
            && caret - line_start >= indent_len + 2
        {
            if trimmed[2..].trim().is_empty() && caret == line_end {
                self.apply(line_start..line_end, "");
            } else {
                let bullet = trimmed.as_bytes()[0] as char;
                self.insert(&format!("\n{indent_str}{bullet} "));
            }
            return;
        }
        if let Some(olen) = ordered_prefix_len(trimmed)
            && caret - line_start >= indent_len + olen
        {
            if trimmed[olen..].trim().is_empty() && caret == line_end {
                self.apply(line_start..line_end, "");
            } else {
                let num_str = &trimmed[..olen - 2];
                let sep = &trimmed[olen - 2..olen];
                let next_num = num_str.parse::<u64>().map(|n| n + 1).unwrap_or(1);
                self.insert(&format!("\n{indent_str}{next_num}{sep}"));
            }
            return;
        }
        let (quote_depth, q_prefix_len) = parse_quote_prefix(line);
        if quote_depth > 0 && caret - line_start >= q_prefix_len {
            if line[q_prefix_len..].trim().is_empty() && caret == line_end {
                self.apply(line_start..line_end, "");
            } else {
                let prefix = line[..q_prefix_len].to_owned();
                self.insert(&format!("\n{prefix}"));
            }
            return;
        }
        self.insert("\n");
    }

    /// Indents the current line or all lines touched by the selection by 2 spaces.
    /// For a single non-list/non-quote line with no selection, inserts 2 spaces at the caret.
    pub fn indent_lines(&mut self) -> bool {
        let sel = self.selection();
        let line_start = self.source[..sel.start]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let line_end = self.source[sel.end..]
            .find('\n')
            .map(|i| sel.end + i)
            .unwrap_or(self.source.len());
        let first_line = &self.source[line_start..line_end];
        let trimmed = first_line.trim_start_matches([' ', '\t']);
        let is_structured = is_task_prefix(trimmed).is_some()
            || trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || trimmed.starts_with("+ ")
            || ordered_prefix_len(trimmed).is_some()
            || parse_quote_prefix(first_line).0 > 0;
        if !self.has_selection() && !is_structured {
            self.insert("  ");
            return true;
        }

        let region = self.source[line_start..line_end].to_owned();
        let mut new_region = String::with_capacity(region.len() + 16);
        let mut line_starts_rel = Vec::new();
        let mut rel = 0usize;
        for (idx, line) in region.split('\n').enumerate() {
            if idx > 0 {
                new_region.push('\n');
            }
            line_starts_rel.push(line_start + rel);
            new_region.push_str("  ");
            new_region.push_str(line);
            rel += line.len() + 1;
        }

        let old_caret = self.caret;
        let old_anchor = self.anchor;
        let shift = |pos: usize| -> usize {
            let added = line_starts_rel.iter().filter(|&&ls| ls <= pos).count() * 2;
            pos + added
        };
        self.push_undo();
        self.splice(line_start..line_end, &new_region);
        self.caret = shift(old_caret);
        self.anchor = shift(old_anchor);
        self.marked = None;
        self.pending_compose = None;
        self.last_edit = None;
        true
    }

    /// Outdents the current line or all lines touched by the selection by up to 2 spaces
    /// (or 1 tab). Returns `true` if any whitespace was removed.
    pub fn outdent_lines(&mut self) -> bool {
        let sel = self.selection();
        let line_start = self.source[..sel.start]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let line_end = self.source[sel.end..]
            .find('\n')
            .map(|i| sel.end + i)
            .unwrap_or(self.source.len());
        let region = self.source[line_start..line_end].to_owned();
        let mut new_region = String::with_capacity(region.len());
        let mut removed_ranges: Vec<(usize, usize)> = Vec::new();
        let mut rel = 0usize;
        for (idx, line) in region.split('\n').enumerate() {
            if idx > 0 {
                new_region.push('\n');
            }
            let remove_len = if line.starts_with("  ") {
                2
            } else if line.starts_with(' ') || line.starts_with('\t') {
                1
            } else {
                0
            };
            if remove_len > 0 {
                removed_ranges.push((line_start + rel, remove_len));
            }
            new_region.push_str(&line[remove_len..]);
            rel += line.len() + 1;
        }
        if removed_ranges.is_empty() {
            return false;
        }

        let old_caret = self.caret;
        let old_anchor = self.anchor;
        let shift = |pos: usize| -> usize {
            let mut delta = 0usize;
            for &(ls, rlen) in &removed_ranges {
                if pos > ls {
                    delta += (pos - ls).min(rlen);
                }
            }
            pos - delta
        };
        self.push_undo();
        self.splice(line_start..line_end, &new_region);
        self.caret = shift(old_caret);
        self.anchor = shift(old_anchor);
        self.marked = None;
        self.pending_compose = None;
        self.last_edit = None;
        true
    }

    /// Backspace: over a selection; at an empty block's start, deletes the
    /// single preceding newline; at a non-empty block's start, deletes the
    /// separator above (merging the blocks); otherwise the previous grapheme.
    /// Returns `true` if the buffer changed.
    pub fn backspace(&mut self) -> bool {
        if self.has_selection() {
            let selection = self.selection();
            self.apply(selection, "");
            return true;
        }
        let spans = self.spans();
        let active = self.active_block_in(&spans);
        let at_empty_block = spans
            .get(active)
            .is_some_and(|s| s.content.is_empty() && self.caret == s.content.start);
        if !at_empty_block && let Some(tail) = self.separator_above(self.caret) {
            self.apply(tail, "");
            return true;
        }
        let target = prev_grapheme(&self.source, self.caret);
        if target < self.caret {
            self.apply_backspace(target..self.caret);
            return true;
        }
        false
    }

    /// Delete: over a selection; at a block's last position, the separator
    /// below (pulling the next block up); otherwise the next grapheme.
    /// Returns `true` if the buffer changed.
    pub fn delete_forward(&mut self) -> bool {
        if self.has_selection() {
            let selection = self.selection();
            self.apply(selection, "");
            return true;
        }
        if let Some(tail) = self.separator_below(self.caret) {
            self.apply(tail, "");
            return true;
        }
        let target = self.position_right_of(self.caret);
        if target > self.caret {
            self.apply(self.caret..target, "");
            return true;
        }
        false
    }

    /// The separator tail directly above a block's first position.
    fn separator_above(&self, offset: usize) -> Option<Range<usize>> {
        let spans = self.spans();
        let (i, _span) = spans
            .iter()
            .enumerate()
            .find(|(_, s)| s.content.start == offset)?;
        if i == 0 {
            return None;
        }
        let tail = &spans[i - 1].tail;
        (tail.end > tail.start).then(|| tail.clone())
    }

    /// The separator tail directly below a block's last position.
    fn separator_below(&self, offset: usize) -> Option<Range<usize>> {
        let spans = self.spans();
        let (i, span) = spans
            .iter()
            .enumerate()
            .find(|(_, s)| s.content.end == offset)?;
        if i + 1 >= spans.len() {
            return None;
        }
        (span.tail.end > span.tail.start).then(|| span.tail.clone())
    }

    /// The separator tail above `offset`, for Backspace-at-block-start's merge.
    pub fn tail_above(&self, offset: usize) -> Option<Range<usize>> {
        self.separator_above(offset)
    }

    pub fn delete_word_left(&mut self) -> bool {
        if self.has_selection() {
            self.apply(self.selection(), "");
            return true;
        }
        let start = prev_word_boundary(&self.source, self.caret);
        if start < self.caret {
            self.apply(start..self.caret, "");
            return true;
        }
        false
    }

    pub fn delete_word_right(&mut self) -> bool {
        if self.has_selection() {
            self.apply(self.selection(), "");
            return true;
        }
        let end = next_word_boundary(&self.source, self.caret);
        if end > self.caret {
            self.apply(self.caret..end, "");
            return true;
        }
        false
    }

    /// Emacs `Ctrl+K`: kills from caret to the end of the current line (or kills
    /// the newline when already at the end of the line).
    pub fn kill_to_line_end(&mut self) -> bool {
        if self.has_selection() {
            self.apply(self.selection(), "");
            return true;
        }
        if self.caret >= self.source.len() {
            return false;
        }
        let line_end = self.source[self.caret..]
            .find('\n')
            .map(|i| self.caret + i)
            .unwrap_or(self.source.len());
        if self.caret == line_end && self.source[line_end..].starts_with('\n') {
            self.apply(self.caret..self.caret + 1, "");
            return true;
        } else if line_end > self.caret {
            self.apply(self.caret..line_end, "");
            return true;
        }
        false
    }

    /// Unix/Emacs `Ctrl+U`: kills from the start of the current line to caret.
    pub fn kill_to_line_start(&mut self) -> bool {
        if self.has_selection() {
            self.apply(self.selection(), "");
            return true;
        }
        let line_start = self.source[..self.caret]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        if line_start < self.caret {
            self.apply(line_start..self.caret, "");
            return true;
        }
        false
    }

    /// Toggles a task checkbox (`- [ ] ` ↔ `- [x] `, including leading indent, `- [X]`, `* [ ]`,
    /// `+ [ ]`, and empty-label tasks) at `line_start` without moving the caret out of its
    /// current block.
    pub fn toggle_task_at(&mut self, line_start: usize) -> bool {
        let Some(rest) = self.source.get(line_start..) else {
            return false;
        };
        let indent = rest.len() - rest.trim_start_matches([' ', '\t']).len();
        let trimmed = &rest[indent..];
        let Some((done, _prefix_len)) = is_task_prefix(trimmed) else {
            return false;
        };
        let bullet = trimmed.as_bytes()[0] as char;
        let replacement = if done {
            format!("{bullet} [ ]")
        } else {
            format!("{bullet} [x]")
        };
        let prev_caret = self.caret;
        let prev_anchor = self.anchor;
        let start = line_start + indent;
        self.apply(start..start + 5, &replacement);
        self.caret = prev_caret;
        self.anchor = prev_anchor;
        true
    }

    // ---- Undo / redo: one history, restored whole. ----

    pub fn undo(&mut self) -> bool {
        let Some(snapshot) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.snapshot());
        self.restore(snapshot);
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(snapshot) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.snapshot());
        self.restore(snapshot);
        true
    }

    fn restore(&mut self, snapshot: Snapshot) {
        let (changed, inserted) = changed_range(&self.source, &snapshot.source);
        self.source = snapshot.source;
        self.shift_folds(changed, inserted);
        self.caret = self.snap_to_char(snapshot.caret);
        self.anchor = self.snap_to_char(snapshot.anchor);
        self.marked = None;
        self.pending_compose = None;
        self.last_edit = None;
    }

    // ---- IME composition (zwp_text_input_v3 reaches these through the
    // InputHandler; the model keeps the rules so they are testable). ----

    /// Opens (or continues) a composition: replaces `range` (or the marked
    /// range, or the selection on the first preedit) and marks the result.
    /// The pre-composition snapshot is held aside — history is only touched
    /// when the composition commits.
    pub fn ime_replace_and_mark(&mut self, range: Option<Range<usize>>, text: &str) {
        if self.pending_compose.is_none() {
            self.pending_compose = Some(self.snapshot());
        }
        let range = match (range, self.marked.clone()) {
            (Some(range), _) => {
                let start = self.snap_to_char(range.start);
                let end = self.snap_to_char(range.end).max(start);
                start..end
            }
            (None, Some(marked)) => marked,
            (None, None) => {
                if self.has_selection() {
                    self.selection()
                } else {
                    self.caret..self.caret
                }
            }
        };
        let end = range.start + text.len();
        self.splice(range.clone(), text);
        self.marked = Some(range.start..end);
        self.caret = end;
    }

    /// Commits an open composition: the held snapshot becomes the one undo
    /// entry for the whole composition.
    pub fn ime_commit(&mut self) {
        if let Some(snapshot) = self.pending_compose.take() {
            self.undo.push(snapshot);
            if self.undo.len() > UNDO_STEPS {
                self.undo.remove(0);
            }
            self.redo.clear();
        }
        self.marked = None;
        self.anchor = self.caret;
        self.last_edit = None;
    }

    /// Cancels an open composition: the preedit text goes away, the caret and
    /// selection go back to where the composition found them, and the
    /// history is left exactly as it was.
    pub fn ime_cancel(&mut self) {
        if let Some(snapshot) = self.pending_compose.take() {
            self.restore(snapshot);
        }
        self.last_edit = None;
    }

    /// Replaces `range` (or the marked range / selection when `None`) with
    /// committed text — the path a Wayland `CommitString` takes. A commit
    /// into an open composition settles it with the held snapshot.
    pub fn replace_text(&mut self, range: Option<Range<usize>>, text: &str) {
        // Wayland clears a cancelled preedit by deleting the marked range.
        if text.is_empty() && range.is_some() && range == self.marked {
            self.ime_cancel();
            return;
        }

        let range = range
            .map(|range| self.snap_to_char(range.start)..self.snap_to_char(range.end))
            .or_else(|| self.marked.clone())
            .unwrap_or_else(|| {
                if self.has_selection() {
                    self.selection()
                } else {
                    self.caret..self.caret
                }
            });

        if self.marked.is_some() {
            // Commit into an open composition: the held snapshot settles it.
            self.splice(range.clone(), text);
            self.ime_commit();
            self.caret = range.start + text.len();
            self.anchor = self.caret;
            return;
        }
        self.apply(range, text);
    }
}

impl Default for EditorModel {
    fn default() -> Self {
        Self::new("")
    }
}

// ---- Free helpers (graphemes and UTF-16, over any source). ----

/// The previous grapheme boundary before `offset`.
pub fn prev_grapheme(source: &str, offset: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    source
        .grapheme_indices(true)
        .rev()
        .find_map(|(idx, _)| (idx < offset).then_some(idx))
        .unwrap_or(0)
}

/// The next grapheme boundary after `offset`.
pub fn next_grapheme(source: &str, offset: usize) -> usize {
    use unicode_segmentation::UnicodeSegmentation;
    source
        .grapheme_indices(true)
        .find_map(|(idx, _)| (idx > offset).then_some(idx))
        .unwrap_or(source.len())
}

/// UTF-8 byte offset → UTF-16 code unit offset (the platform text-input
/// coordinate system). `🧭` is the fixture's four-byte/two-unit case.
pub fn offset_to_utf16(source: &str, offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, ch) in source.char_indices() {
        if byte >= offset {
            break;
        }
        utf16 += ch.len_utf16();
    }
    utf16
}

/// UTF-16 code unit offset → UTF-8 byte offset.
pub fn offset_from_utf16(source: &str, offset: usize) -> usize {
    let mut utf16 = 0;
    for (byte, ch) in source.char_indices() {
        if utf16 >= offset {
            return byte;
        }
        utf16 += ch.len_utf16();
    }
    source.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn utf16_round_trip(source: &str, offset: usize) -> usize {
        offset_from_utf16(source, offset_to_utf16(source, offset))
    }

    fn spans_to_source(source: &str, spans: &[BlockSpan]) -> String {
        let mut blocks = Vec::new();
        for span in spans {
            blocks.push(tabula_core::Block {
                content: source[span.content.clone()].to_owned(),
                tail: source[span.tail.clone()].to_owned(),
            });
        }
        tabula_core::merge_blocks(&blocks)
    }

    const FIXTURE: &str = "# Harbor lights\n\nThe café beside the harbor keeps its light on after dark. 🧭\n\n- [ ] Check the tide\n- [x] Mark the route\n\n```rust\nfn main() {\n    println!(\"harbor\");\n}\n```\n\nThe harbor is quiet again.\n";

    #[test]
    fn spans_partition_the_source_byte_exactly() {
        let model = EditorModel::new(FIXTURE);
        let spans = model.spans();
        assert_eq!(
            spans.len(),
            5,
            "heading, prose, tasks, fence, closing prose"
        );
        assert_eq!(spans_to_source(FIXTURE, &spans), FIXTURE);
        // The spans cover every byte, in order, without overlap.
        let mut cursor = 0;
        for span in &spans {
            assert_eq!(span.content.start, cursor);
            cursor = span.content.end;
            assert_eq!(span.tail.start, cursor);
            cursor = span.tail.end;
        }
        assert_eq!(cursor, FIXTURE.len());
    }

    #[test]
    fn kinds_detect_the_fixture_blocks() {
        let model = EditorModel::new(FIXTURE);
        let kinds: Vec<BlockKind> = model.spans().iter().map(|s| s.kind).collect();
        assert_eq!(
            kinds,
            vec![
                BlockKind::Heading(1),
                BlockKind::Paragraph,
                BlockKind::TaskList,
                BlockKind::Fence,
                BlockKind::Paragraph,
            ]
        );
    }

    #[test]
    fn left_right_cross_block_boundaries_without_touching_history() {
        let mut model = EditorModel::new(FIXTURE);
        let prose_end = model.spans()[1].content.end;
        let tasks_start = model.spans()[2].content.start;

        // From the end of the prose block, Right skips the separator.
        model.set_caret(prose_end);
        model.right(false);
        assert_eq!(model.caret, tasks_start);
        assert!(model.undo.is_empty() && model.redo.is_empty());
        assert_eq!(model.source, FIXTURE);

        // From the start of the tasks block, Left skips back over it.
        model.left(false);
        assert_eq!(model.caret, prose_end);
        assert!(model.undo.is_empty() && model.redo.is_empty());
        assert_eq!(model.source, FIXTURE);
    }

    #[test]
    fn moving_the_caret_adds_no_history_entry() {
        let mut model = EditorModel::new(FIXTURE);
        for _ in 0..40 {
            model.right(false);
        }
        for _ in 0..40 {
            model.left(false);
        }
        model.move_home(false);
        model.move_end(false);
        assert_eq!(model.source, FIXTURE);
        assert!(model.undo.is_empty(), "focus moves leave undo empty");
        assert!(model.redo.is_empty());
    }

    #[test]
    fn selection_extends_across_blocks_including_separators() {
        let mut model = EditorModel::new(FIXTURE);
        let after_cafe = {
            let i = FIXTURE.find("café").unwrap() + "café".len();
            utf16_round_trip(FIXTURE, i)
        };
        let task_text_start = model.spans()[2].content.start + "- [ ] ".len();

        model.set_caret(after_cafe);
        model.extend_selection(task_text_start);
        let selection = model.selection();
        assert!(selection.start == after_cafe && selection.end == task_text_start);
        // The selected text includes both block's bytes and the separator.
        assert_eq!(
            model.selected_text(),
            " beside the harbor keeps its light on after dark. 🧭\n\n- [ ] "
        );
        assert!(model.undo.is_empty(), "selection is not an edit");
    }

    #[test]
    fn insert_over_cross_block_selection_and_undo_restores_bytes() {
        let source_before = FIXTURE.to_owned();
        let mut model = EditorModel::new(FIXTURE);
        let after_cafe = utf16_round_trip(FIXTURE, FIXTURE.find("café").unwrap() + "café".len());
        let task_line_end = {
            let start = model.spans()[2].content.start;
            start + FIXTURE[start..].find('\n').unwrap()
        };

        model.set_caret(after_cafe);
        model.extend_selection(task_line_end);
        model.insert("gone\n\n");
        assert!(model.source != source_before);
        assert!(!model.has_selection());

        assert!(model.undo());
        assert_eq!(
            model.source, source_before,
            "undo restores byte-exact source"
        );
        // Undo restores the whole pre-edit selection state: the anchor the
        // selection started from, the caret where it ended.
        assert_eq!(model.anchor, after_cafe, "undo restores the anchor");
        assert_eq!(model.caret, task_line_end, "undo restores the caret");

        assert!(model.redo());
        assert!(model.source != source_before);
        let mut expected = source_before;
        expected.replace_range(after_cafe..task_line_end, "gone\n\n");
        assert_eq!(model.source, expected);
    }

    #[test]
    fn undo_redo_after_edits_on_each_side_of_a_boundary() {
        let mut model = EditorModel::new(FIXTURE);
        let prose_end = model.spans()[1].content.end;
        let tasks_start = model.spans()[2].content.start;

        // Edit below the boundary, then above it.
        model.set_caret(tasks_start);
        model.insert("X");
        let after_first_edit = model.source.clone();
        model.set_caret(prose_end);
        model.insert("Y");

        assert!(model.undo());
        let after_first_undo = model.source.clone();
        assert_eq!(
            after_first_undo, after_first_edit,
            "the later edit (Y) unwinds first"
        );
        assert!(model.undo());
        assert_eq!(model.source, FIXTURE);
        assert!(model.redo());
        assert_eq!(model.source, after_first_undo);
        assert!(model.redo());
        assert_eq!(model.source.len(), FIXTURE.len() + 2);
    }

    #[test]
    fn backspace_at_block_start_merges_blocks() {
        let mut model = EditorModel::new(FIXTURE);
        let tasks_start = model.spans()[2].content.start;
        let separator_len = model.spans()[1].tail.len();

        model.set_caret(tasks_start);
        model.backspace();
        assert_eq!(model.source.len(), FIXTURE.len() - separator_len);
        assert_eq!(model.caret, tasks_start - separator_len);
        assert!(model.undo());
        assert_eq!(model.source, FIXTURE);
    }

    #[test]
    fn enter_inserts_newline_and_double_enter_starts_new_block() {
        let mut model = EditorModel::new(FIXTURE);
        let fence_span = model.spans()[3].clone();
        assert_eq!(fence_span.kind, BlockKind::Fence);

        // Inside the fence: one newline.
        let mid_fence = {
            let off = fence_span.content.start;
            off + FIXTURE[off..].find("fn main()").unwrap()
        };
        model.set_caret(mid_fence);
        model.enter();
        assert_eq!(model.source.len(), FIXTURE.len() + 1);
        assert!(model.undo());
        assert_eq!(model.source, FIXTURE);

        // At the end of prose: first Enter extends the active block with an
        // empty line; second Enter creates a visible empty Paragraph block.
        let prose_end = model.spans()[1].content.end;
        model.set_caret(prose_end);
        model.enter();
        assert_eq!(model.source.len(), FIXTURE.len() + 1);
        assert_eq!(model.active_block(), 1);
        assert_eq!(spans_to_source(&model.source, &model.spans()), model.source);
        assert!(model.source[model.spans()[1].content.clone()].ends_with('\n'));

        model.enter();
        assert_eq!(model.source.len(), FIXTURE.len() + 2);
        assert_eq!(model.active_block(), 2);
        assert!(model.spans()[2].content.is_empty());
        assert_eq!(spans_to_source(&model.source, &model.spans()), model.source);

        // Typing into the empty block turns it into a real paragraph.
        model.insert("Next");
        assert_eq!(model.active_block(), 2);
        assert_eq!(&model.source[model.spans()[2].content.clone()], "Next");
        assert_eq!(spans_to_source(&model.source, &model.spans()), model.source);
    }

    #[test]
    fn enter_after_heading_immediately_starts_paragraph_block() {
        let mut model = EditorModel::new("# Harbor lights");
        model.set_caret(model.source.len());
        model.enter();
        assert_eq!(model.source, "# Harbor lights\n");
        let spans = model.spans();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].kind, BlockKind::Heading(1));
        assert!(spans[1].content.is_empty());
        assert_eq!(model.active_block(), 1);
        assert_eq!(spans_to_source(&model.source, &spans), model.source);

        model.insert("hello");
        let spans = model.spans();
        assert_eq!(spans.len(), 2);
        assert_eq!(spans[0].kind, BlockKind::Heading(1));
        assert_eq!(&model.source[spans[0].content.clone()], "# Harbor lights");
        assert_eq!(spans[1].kind, BlockKind::Paragraph);
        assert_eq!(&model.source[spans[1].content.clone()], "hello");
        assert_eq!(spans_to_source(&model.source, &spans), model.source);
    }

    #[test]
    fn backspace_from_empty_block_steps_back_one_newline() {
        let mut model = EditorModel::new("hello");
        model.set_caret(5);
        model.enter();
        model.enter();
        assert_eq!(model.source, "hello\n\n");
        assert_eq!(model.active_block(), 1);

        model.backspace();
        assert_eq!(model.source, "hello\n");
        assert_eq!(model.caret, 6);
        assert_eq!(model.active_block(), 0);

        model.backspace();
        assert_eq!(model.source, "hello");
        assert_eq!(model.caret, 5);

        assert!(model.undo());
        assert_eq!(model.source, "hello\n");
        assert!(model.undo());
        assert_eq!(model.source, "hello\n\n");
    }

    #[test]
    fn multiple_enters_keep_adding_blank_lines_and_preserve_them_on_type() {
        let mut model = EditorModel::new("hello");
        model.set_caret(5);
        model.enter();
        assert_eq!(model.spans().len(), 1);
        model.enter();
        assert_eq!(model.spans().len(), 2);
        model.enter();
        assert_eq!(model.spans().len(), 3);
        assert_eq!(model.active_block(), 2);
        model.enter();
        assert_eq!(model.spans().len(), 4);
        assert_eq!(model.active_block(), 3);
        assert_eq!(spans_to_source(&model.source, &model.spans()), model.source);

        model.insert("world");
        let spans = model.spans();
        assert_eq!(spans.len(), 4);
        assert_eq!(&model.source[spans[0].content.clone()], "hello");
        assert!(spans[1].content.is_empty());
        assert!(spans[2].content.is_empty());
        assert_eq!(&model.source[spans[3].content.clone()], "world");
        assert_eq!(spans_to_source(&model.source, &spans), model.source);

        // From an empty document: pressing Enter 3 times creates 3 blank spans + active block.
        let mut empty = EditorModel::new("");
        empty.enter();
        empty.enter();
        empty.enter();
        assert_eq!(empty.source, "\n\n\n");
        let spans = empty.spans();
        assert_eq!(spans.len(), 4);
        assert_eq!(empty.active_block(), 3);
        assert_eq!(spans_to_source(&empty.source, &spans), empty.source);

        empty.insert("hi");
        assert_eq!(empty.source, "\n\n\nhi");
        assert_eq!(empty.spans().len(), 4);
        assert_eq!(empty.active_block(), 3);

        // Between two existing blocks: pressing Enter 4 times from end of "hello".
        let mut mid = EditorModel::new("hello\n\nworld");
        mid.set_caret(5);
        mid.enter();
        mid.enter();
        mid.enter();
        mid.enter();
        assert_eq!(mid.source, "hello\n\n\n\n\n\nworld");
        assert_eq!(spans_to_source(&mid.source, &mid.spans()), mid.source);
        assert!(mid.spans().len() >= 5);
    }

    #[test]
    fn ime_compose_commit_undo_and_cancel() {
        // Compose, commit, undo: one entry, restoring the pre-compose bytes.
        let mut model = EditorModel::new(FIXTURE);
        let at = model.spans()[1].content.start;
        model.set_caret(at);

        model.ime_replace_and_mark(None, "har");
        assert!(model.marked.is_some());
        assert!(model.undo.is_empty(), "no history while composing");
        model.ime_replace_and_mark(None, "harbor");
        model.ime_commit();
        assert!(model.marked.is_none());
        assert_eq!(model.undo.len(), 1, "the whole composition is one entry");
        assert!(model.undo());
        assert_eq!(model.source, FIXTURE);
        assert_eq!(model.caret, at);

        // Compose, cancel: bytes and history untouched.
        let mut model = EditorModel::new(FIXTURE);
        model.set_caret(at);
        model.ime_replace_and_mark(None, "xyz");
        assert!(model.marked.is_some());
        model.ime_cancel();
        assert_eq!(model.source, FIXTURE);
        assert!(model.undo.is_empty(), "a cancelled compose adds no entry");

        // Commit through replace_text (the Wayland CommitString path).
        let mut model = EditorModel::new(FIXTURE);
        model.set_caret(at);
        model.ime_replace_and_mark(None, "nø");
        assert!(model.marked.is_some());
        model.replace_text(None, "nø");
        assert!(model.marked.is_none());
        assert_eq!(model.undo.len(), 1);
        assert!(model.undo());
        assert_eq!(model.source, FIXTURE);
    }

    #[test]
    fn wayland_cancel_restores_the_selected_text_and_history() {
        let mut model = EditorModel::new("Harbor café");
        model.set_caret("Harbor ".len());
        model.extend_selection(model.source.len());
        let selection = model.selection();

        model.ime_replace_and_mark(None, "か");
        model.ime_replace_and_mark(None, "かな");
        model.replace_text(model.marked.clone(), "");

        assert_eq!(model.source, "Harbor café");
        assert_eq!(model.selection(), selection);
        assert!(model.marked.is_none());
        assert!(model.undo.is_empty());
    }

    #[test]
    fn utf16_helpers_agree_on_mixed_unicode() {
        // café's é is 2 bytes / 1 unit; 🧭 is 4 bytes / 2 units.
        let s = "café 🧭!";
        assert_eq!(s.len(), 11);
        assert_eq!(
            offset_to_utf16(s, "café".len()),
            4,
            "café is 4 UTF-16 units"
        );
        assert_eq!(offset_to_utf16(s, s.len()), 4 + 1 + 2 + 1);
        for (byte, _) in s.char_indices() {
            assert_eq!(utf16_round_trip(s, byte), byte);
        }
        // UTF-16 index 5 is 🧭's first unit; index 6 (inside it) clamps
        // forward to the next boundary — '!' at byte 10.
        assert_eq!(offset_from_utf16(s, 5), "café ".len());
        assert_eq!(offset_from_utf16(s, 6), "café ".len() + 4);
    }

    #[test]
    fn caret_positions_never_rest_inside_a_tail() {
        let model = EditorModel::new(FIXTURE);
        for span in model.spans() {
            let inside_tail = span.tail.start + 1;
            if span.tail.len() > 1 {
                let snapped = model.snap_to_block_position(inside_tail);
                assert_eq!(snapped, span.content.end);
            }
        }
    }

    #[test]
    fn detects_all_markdown_block_kinds() {
        assert_eq!(
            BlockKind::detect("---\ntitle: test\n---"),
            BlockKind::Frontmatter
        );
        assert_eq!(BlockKind::detect("---"), BlockKind::Rule);
        assert_eq!(BlockKind::detect("***"), BlockKind::Rule);
        assert_eq!(BlockKind::detect("- - -"), BlockKind::Rule);
        assert_eq!(
            BlockKind::detect("- item 1\n- item 2"),
            BlockKind::BulletList
        );
        assert_eq!(BlockKind::detect("* item"), BlockKind::BulletList);
        assert_eq!(
            BlockKind::detect("1. first\n2. second"),
            BlockKind::OrderedList
        );
        assert_eq!(BlockKind::detect("> quoted line"), BlockKind::Blockquote);
        assert_eq!(
            BlockKind::detect("| col | val |\n| --- | --- |\n| a | 1 |"),
            BlockKind::Table
        );
    }

    #[test]
    fn toggle_task_at_flips_checkbox_and_undoes_cleanly() {
        let mut model = EditorModel::new("Intro\n\n- [ ] Check\n- [x] Done");
        model.set_caret(2);
        let task_start = model.source.find("- [ ] Check").unwrap();
        assert!(model.toggle_task_at(task_start));
        assert_eq!(model.source, "Intro\n\n- [x] Check\n- [x] Done");
        assert_eq!(model.caret, 2);
        assert!(model.toggle_task_at(task_start));
        assert_eq!(model.source, "Intro\n\n- [ ] Check\n- [x] Done");
        assert!(model.undo());
        assert_eq!(model.source, "Intro\n\n- [x] Check\n- [x] Done");
    }

    #[test]
    fn detects_images_footnotes_setext_and_indented_tasks() {
        assert_eq!(
            BlockKind::detect("![alt](tabula-asset://abc.png)"),
            BlockKind::Image
        );
        assert_eq!(
            parse_standalone_image("![harbor](assets/img.png \"title\")"),
            Some(StandaloneImage {
                alt: "harbor".to_owned(),
                url: "assets/img.png".to_owned(),
                title: Some("title".to_owned()),
            })
        );
        assert_eq!(
            BlockKind::detect("[^1]: Footnote body."),
            BlockKind::FootnoteDef
        );
        assert_eq!(BlockKind::detect("Title\n==="), BlockKind::Heading(1));
        assert_eq!(BlockKind::detect("Sub\n---"), BlockKind::Heading(2));
        let setext_model = EditorModel::new("Setext Section\n---\n\nParagraph");
        let setext_spans = setext_model.spans();
        assert_eq!(setext_spans[0].kind, BlockKind::Heading(2));
        assert_eq!(
            &setext_model.source[setext_spans[0].content.clone()],
            "Setext Section\n---"
        );
        assert_eq!(BlockKind::detect("  - [X] Nested"), BlockKind::TaskList);

        let mut model = EditorModel::new("  - [ ] Nested");
        assert!(model.toggle_task_at(0));
        assert_eq!(model.source, "  - [x] Nested");
    }

    #[test]
    fn word_block_doc_navigation_and_emacs_kills() {
        let mut model = EditorModel::new("alpha beta.gamma\n\nsecond block");
        model.set_caret(model.source.len());
        model.move_word_left(false);
        assert_eq!(&model.source[model.caret..], "block");
        model.move_word_left(false);
        assert_eq!(&model.source[model.caret..], "second block");
        model.move_block_up(false);
        assert_eq!(model.caret, 0);
        model.move_block_down(false);
        assert_eq!(&model.source[model.caret..], "second block");
        model.move_doc_start(false);
        assert_eq!(model.caret, 0);
        model.move_word_right(false);
        assert_eq!(&model.source[model.caret..], " beta.gamma\n\nsecond block");
        model.move_doc_end(false);
        assert_eq!(model.caret, model.source.len());

        // Kill word left, kill to line start, kill to line end, undo.
        model.delete_word_left();
        assert_eq!(model.source, "alpha beta.gamma\n\nsecond ");
        model.kill_to_line_start();
        assert_eq!(model.source, "alpha beta.gamma\n\n");
        model.set_caret(6); // at "beta.gamma"
        model.kill_to_line_end();
        assert_eq!(model.source, "alpha \n\n");
        assert!(model.undo());
        assert_eq!(model.source, "alpha beta.gamma\n\n");
    }

    #[test]
    fn noop_edits_do_not_push_undo_or_clear_redo() {
        let mut model = EditorModel::new("abc");
        model.set_caret(3);
        model.insert("d");
        assert!(model.undo());
        assert_eq!(model.redo.len(), 1);
        model.set_caret(0);
        assert!(!model.backspace());
        assert!(!model.delete_word_left());
        assert!(!model.kill_to_line_start());
        assert_eq!(model.redo.len(), 1);

        model.set_caret(model.source.len());
        assert!(!model.delete_forward());
        assert!(!model.delete_word_right());
        assert!(!model.kill_to_line_end());
        assert_eq!(model.redo.len(), 1);
        assert!(model.undo.is_empty());
    }

    #[test]
    fn indented_fences_mid_doc_rules_and_plus_tasks_detect_cleanly() {
        assert_eq!(
            BlockKind::detect("  ```rust\nlet x = 1;\n  ```"),
            BlockKind::Fence
        );
        let mid_doc = EditorModel::new("intro\n\n---\nfoo\n---");
        let spans = mid_doc.spans();
        assert_ne!(spans[1].kind, BlockKind::Frontmatter);

        let mut plus_task = EditorModel::new("+ [ ] one");
        assert_eq!(plus_task.spans()[0].kind, BlockKind::TaskList);
        assert!(plus_task.toggle_task_at(0));
        assert_eq!(plus_task.source, "+ [x] one");
    }

    #[test]
    fn inverted_ime_range_does_not_panic() {
        let mut model = EditorModel::new("hello");
        model.ime_replace_and_mark(Some(Range { start: 4, end: 1 }), "X");
        assert_eq!(model.source, "hellXo");
    }

    #[test]
    fn typing_and_backspacing_coalesce_undo_groups() {
        let mut model = EditorModel::new("");
        for ch in ["h", "e", "l", "l", "o", " "] {
            model.insert(ch);
        }
        for ch in ["w", "o", "r", "l", "d"] {
            model.insert(ch);
        }
        assert_eq!(model.source, "hello world");
        assert_eq!(
            model.undo.len(),
            2,
            "two words coalesce into two undo steps"
        );

        assert!(model.undo());
        assert_eq!(model.source, "hello ");
        assert!(model.undo());
        assert_eq!(model.source, "");

        // Contiguous backspaces coalesce too.
        for ch in ["a", "b", "c", "d"] {
            model.insert(ch);
        }
        model.set_caret(4); // breaks insert group
        model.backspace();
        model.backspace();
        assert_eq!(model.source, "ab");
        assert!(model.undo());
        assert_eq!(model.source, "abcd");
    }

    #[test]
    fn smart_enter_continues_and_exits_lists_and_quotes() {
        let mut model = EditorModel::new("- first");
        model.set_caret(model.source.len());
        model.enter();
        assert_eq!(model.source, "- first\n- ");
        model.enter();
        assert_eq!(model.source, "- first\n");

        let mut task = EditorModel::new("- [x] done");
        task.set_caret(task.source.len());
        task.enter();
        assert_eq!(task.source, "- [x] done\n- [ ] ");

        let mut ord = EditorModel::new("1. one");
        ord.set_caret(ord.source.len());
        ord.enter();
        assert_eq!(ord.source, "1. one\n2. ");

        let mut quote = EditorModel::new("> quoted");
        quote.set_caret(quote.source.len());
        quote.enter();
        assert_eq!(quote.source, "> quoted\n> ");
        quote.enter();
        assert_eq!(quote.source, "> quoted\n");
    }

    #[test]
    fn indent_outdent_word_range_and_find_matches_work() {
        let mut model = EditorModel::new("- one\n- two");
        model.set_caret(2);
        assert!(model.indent_lines());
        assert_eq!(model.source, "  - one\n- two");
        assert_eq!(model.caret, 4);
        assert!(model.outdent_lines());
        assert_eq!(model.source, "- one\n- two");
        assert_eq!(model.caret, 2);

        model.set_caret(0);
        model.extend_selection(model.source.len());
        assert!(model.indent_lines());
        assert_eq!(model.source, "  - one\n  - two");

        let s = "Hello café CAFÉ world";
        let r = word_range_at(s, s.find("café").unwrap() + 1);
        assert_eq!(&s[r], "café");
        let hits = find_matches(s, "café");
        assert_eq!(hits.len(), 2);
        assert_eq!(&s[hits[0].clone()], "café");
        assert_eq!(&s[hits[1].clone()], "CAFÉ");
    }

    const SECTIONS: &str = "# Visit\n\nIntake notes.\n\n## History\n\nLow back pain, two weeks.\n\n### Earlier episodes\n\nTwo, both resolved.\n\n## Exam\n\nFlexion limited.\n";

    /// The content start of the span opening with `text`.
    fn start_of(model: &EditorModel, text: &str) -> usize {
        model.source.find(text).expect("fixture text")
    }

    /// The content of every span the folds hide, in note order.
    fn hidden_text(model: &EditorModel) -> Vec<String> {
        let spans = model.spans();
        let hidden = model.hidden_in(&spans);
        spans
            .iter()
            .zip(hidden)
            .filter(|(_, h)| *h)
            .map(|(s, _)| model.source[s.content.clone()].to_owned())
            .collect()
    }

    #[test]
    fn a_section_runs_to_the_next_heading_of_the_same_or_higher_level() {
        let spans = EditorModel::new(SECTIONS).spans();
        assert_eq!(section_of(&spans, 0), 1..8, "the h1 holds the whole note");
        assert_eq!(
            section_of(&spans, 2),
            3..6,
            "History runs through its h3, up to Exam"
        );
        assert_eq!(section_of(&spans, 4), 5..6, "the h3 stops at the next h2");
        assert_eq!(
            section_of(&spans, 6),
            7..8,
            "the last section runs to the note's end"
        );
        assert!(section_of(&spans, 1).is_empty(), "prose opens no section");
        assert!(section_of(&spans, 99).is_empty());
    }

    #[test]
    fn a_fold_hides_the_section_holding_the_caret_and_keeps_the_caret_in_sight() {
        let mut model = EditorModel::new(SECTIONS);
        model.set_caret(start_of(&model, "Two, both"));
        assert!(model.toggle_fold(), "the nearest heading above is the h3");
        assert_eq!(hidden_text(&model), vec!["Two, both resolved."]);
        let h3 = start_of(&model, "### Earlier");
        assert!(model.is_folded(h3));
        assert_eq!(
            model.caret,
            h3 + "### Earlier episodes".len(),
            "up to the heading's end"
        );

        // On the folded heading, the same chord opens it again.
        assert!(model.toggle_fold());
        assert!(hidden_text(&model).is_empty());

        model.set_caret(start_of(&model, "Low back"));
        assert!(model.toggle_fold());
        assert_eq!(
            hidden_text(&model),
            vec![
                "Low back pain, two weeks.",
                "### Earlier episodes",
                "Two, both resolved."
            ]
        );
        assert_eq!(model.source, SECTIONS, "a fold never touches the bytes");
        assert!(
            model.undo.is_empty() && model.redo.is_empty(),
            "nor the history"
        );
    }

    #[test]
    fn nothing_folds_without_a_heading_or_a_section() {
        let mut prose = EditorModel::new("Just prose.\n\nMore prose.");
        assert!(!prose.toggle_fold());
        let mut empty = EditorModel::new("## One\n\n## Two\n");
        assert!(!empty.toggle_fold(), "One's section is empty");
        assert!(!empty.is_folded(0));
        let blank = EditorModel::new("## Last\n\n\n\n");
        let spans = blank.spans();
        assert!(
            spans.len() > 1,
            "the trailing blank lines project blocks of their own"
        );
        assert!(
            !is_foldable(&spans, 0),
            "but blank blocks alone fold nothing"
        );
    }

    #[test]
    fn a_heading_folds_by_its_start_wherever_the_caret_is() {
        let mut model = EditorModel::new(SECTIONS);
        let history = start_of(&model, "## History");
        let exam = start_of(&model, "## Exam");
        model.set_caret(start_of(&model, "Flexion"));
        assert!(model.toggle_fold_at(history), "a click on History's marker");
        assert_eq!(
            model.caret,
            start_of(&model, "Flexion"),
            "the caret was not in History"
        );
        assert!(model.toggle_fold_at(exam));
        assert_eq!(
            model.caret,
            exam + "## Exam".len(),
            "but was in Exam: up on its heading"
        );
        assert!(
            model.toggle_fold_at(history) && !model.is_folded(history),
            "and back open"
        );
        assert!(
            !model.toggle_fold_at(start_of(&model, "Intake")),
            "prose has no marker"
        );
    }

    #[test]
    fn motions_step_over_a_fold_and_a_jump_shows_it_while_the_caret_is_there() {
        let mut model = EditorModel::new(SECTIONS);
        let history = start_of(&model, "## History");
        let history_end = history + "## History".len();
        let exam = start_of(&model, "## Exam");
        model.set_caret(history);
        assert!(model.toggle_fold());

        model.set_caret(history_end);
        model.right(false);
        assert_eq!(model.caret, exam, "Right steps over the folded section");
        model.left(false);
        assert_eq!(model.caret, history_end, "Left steps back onto the heading");
        model.move_block_down(false);
        assert_eq!(model.caret, exam);
        assert!(
            model.is_folded(history),
            "stepping over leaves the fold folded"
        );

        // Nothing follows Exam's section: a motion into it rests on the heading.
        model.set_caret(exam);
        assert!(model.toggle_fold());
        model.move_doc_end(false);
        assert_eq!(model.caret, exam + "## Exam".len());
        assert!(model.is_folded(exam));

        // A jump (Find, the Outline) into a folded section shows it while the caret is there…
        model.set_caret(start_of(&model, "Two, both"));
        assert_eq!(
            hidden_text(&model),
            vec!["Flexion limited."],
            "only Exam stays hidden"
        );
        // …and the section folds again once the caret has left it.
        model.set_caret(0);
        assert_eq!(
            hidden_text(&model),
            vec![
                "Low back pain, two weeks.",
                "### Earlier episodes",
                "Two, both resolved.",
                "Flexion limited.",
            ]
        );
        assert!(model.is_folded(history) && model.is_folded(exam));
    }

    #[test]
    fn edits_carry_a_fold_with_its_heading_through_undo_and_redo() {
        let mut model = EditorModel::new(SECTIONS);
        let exam = start_of(&model, "## Exam");
        model.set_caret(exam);
        assert!(model.toggle_fold());

        model.set_caret(start_of(&model, "Intake notes") + "Intake".len());
        model.insert(" and consent");
        assert!(
            model.is_folded(exam + " and consent".len()),
            "moved with its heading"
        );
        assert_eq!(hidden_text(&model), vec!["Flexion limited."]);

        assert!(model.undo());
        assert!(model.is_folded(exam), "undo moves it back");
        assert!(model.redo());
        assert!(
            model.is_folded(exam + " and consent".len()),
            "and redo forward again"
        );
    }

    #[test]
    fn rewriting_a_heading_forgets_its_fold() {
        let mut model = EditorModel::new(SECTIONS);
        let exam = start_of(&model, "## Exam");
        model.set_caret(exam);
        assert!(model.toggle_fold());
        model.insert("x");
        assert!(
            !model.is_folded(exam) && !model.is_folded(exam + 1),
            "x## Exam heads nothing"
        );
        assert!(hidden_text(&model).is_empty());
    }

    #[test]
    fn a_fold_never_hides_the_caret() {
        let mut model = EditorModel::new(SECTIONS);
        let history = start_of(&model, "## History");
        model.set_caret(history);
        assert!(model.toggle_fold());
        // A write that bypasses set_caret (the IME's selection range does) still shows the
        // section the caret is in.
        model.caret = start_of(&model, "Two, both");
        model.anchor = model.caret;
        assert!(hidden_text(&model).is_empty());
        assert!(
            model.is_folded(history),
            "the fold is remembered for when the caret leaves"
        );
    }

    #[test]
    fn changed_range_is_what_lies_between_the_common_prefix_and_suffix() {
        assert_eq!(changed_range("abcdef", "abXYef"), (2..4, 2));
        assert_eq!(changed_range("abc", "abc"), (3..3, 0));
        assert_eq!(
            changed_range("abc", "xabc"),
            (0..0, 1),
            "an insertion at the front"
        );
        assert_eq!(
            changed_range("aaa", "aa"),
            (2..3, 0),
            "the suffix never overlaps the prefix"
        );
    }
}
