//! The block model behind inline render: a Note's source split into top-level
//! blocks. Every block carries its raw content lines and the separator that follows them, and
//! nothing is rewritten on the way — [`merge_blocks`] reassembles the source byte for byte, so
//! the store's "raw source verbatim" promise holds through every split and merge.
//!
//! Blocks split at blank lines outside fenced code: a paragraph, list, GFM table, quote, rule
//! or fence runs as one block, and a fence swallows the blank lines inside it. The optional
//! frontmatter block (note.rs's split) is a block of its own. One boundary is accepted for now:
//! a blank line then an indented continuation (a loose list's second half) starts a new block
//! like any other line — construct fidelity under mid-note editing is the next inline-render
//! ticket's ground, not this one's.

use crate::note::split_source;

/// One top-level block of a Note's source: the raw lines that make it, and the separator that
/// follows. `content + tail` partitions the source — every byte of it is in exactly one
/// block's `content` or `tail`, which is what makes [`merge_blocks`] exact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    /// The block's raw source: its first line through the end of its last non-blank line. Empty
    /// only for the blank run a source opens with — never mid-source.
    pub content: String,
    /// Everything between this block's content and the next block's (or the source's end): the
    /// newline ending the content's last line, the blank lines after it, or nothing.
    pub tail: String,
}

/// Splits a Note's source (frontmatter and body) into top-level blocks. A source with nothing
/// in it splits into no blocks; the app gives a fresh note the one empty block it types into.
pub fn split_blocks(source: &str) -> Vec<Block> {
    let split = split_source(source);
    let mut blocks = Vec::new();
    if let Some(raw) = split.frontmatter {
        // comrak's block may carry the blank line after its closer; the closer's own line ends
        // the content and the rest is the separator.
        let end = content_end(raw);
        blocks.push(Block {
            content: raw[..end].to_owned(),
            tail: raw[end..].to_owned(),
        });
    }
    blocks.extend(split_body(split.body));
    blocks
}

/// Merges blocks back into a Note's source — byte-identical to what [`split_blocks`] took
/// apart, whatever the blocks hold now.
pub fn merge_blocks(blocks: &[Block]) -> String {
    let mut source = String::new();
    for b in blocks {
        source.push_str(&b.content);
        source.push_str(&b.tail);
    }
    source
}

/// One heading of a Note's source, as the Outline pane (GLOSSARY) lists it: the ATX level
/// and the heading's text, markers and closing sequence stripped.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heading {
    /// The heading's level: 1 through 6, the count of `#` that opened it.
    pub level: u8,
    /// The heading's text: what the `#` run and the line's closing `#` run left.
    pub text: String,
}

/// The heading a block's source opens with, if it opens with one: an ATX heading — up to
/// three spaces of indent, one to six `#`, then a space, a tab or the line's end — with the
/// line's closing `#` sequence stripped. A heading is a construct of a block's own (the
/// frontmatter block opens with a delimiter, a fence with its marker), so the first line is
/// the whole question, and `#has-no-space`, a seven-`#` run or an indented code line never
/// is one.
pub fn heading(content: &str) -> Option<Heading> {
    let first = content.lines().next()?;
    let indent = first.len() - first.trim_start_matches(' ').len();
    if indent <= 3 {
        let marked = &first[indent..];
        let marks = marked.bytes().take_while(|&b| b == b'#').count();
        if (1..=6).contains(&marks) {
            let rest = &marked[marks..];
            if rest.is_empty() || rest.starts_with([' ', '\t']) {
                let text = strip_closing(rest.trim());
                return Some(Heading {
                    level: marks as u8,
                    text: text.to_owned(),
                });
            }
        }
    }

    // Setext heading: 2+ lines, first line is not frontmatter, a fence opener, a quote, or a
    // list item, and the last line is a non-empty run of `=` (level 1) or `-` (level 2) after
    // up to 3 spaces.
    let lines: Vec<&str> = content.lines().collect();
    if lines.len() >= 2 && is_setext_paragraph_start(first) && opens_fence(first).is_none() {
        let Some(&last) = lines.last() else {
            return None;
        };
        let last_indent = last.len() - last.trim_start_matches(' ').len();
        if last_indent <= 3 {
            let underline = last[last_indent..].trim_end();
            let level = if !underline.is_empty() && underline.bytes().all(|b| b == b'=') {
                Some(1)
            } else if !underline.is_empty() && underline.bytes().all(|b| b == b'-') {
                Some(2)
            } else {
                None
            };
            if let Some(level) = level {
                let text: Vec<&str> = lines[..lines.len() - 1]
                    .iter()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .collect();
                if !text.is_empty() {
                    return Some(Heading {
                        level,
                        text: text.join(" "),
                    });
                }
            }
        }
    }
    None
}

/// Whether `first` can open a Setext heading paragraph rather than another block construct
/// (thematic break / frontmatter delimiter, blockquote, or list item).
fn is_setext_paragraph_start(first: &str) -> bool {
    let trimmed = first.trim_start();
    if trimmed == "---"
        || trimmed.starts_with('>')
        || trimmed.starts_with("- ")
        || trimmed.starts_with("* ")
        || trimmed.starts_with("+ ")
    {
        return false;
    }
    let digits = trimmed.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits > 0 {
        let rest = &trimmed[digits..];
        if rest.starts_with(". ") || rest.starts_with(") ") {
            return false;
        }
    }
    true
}

/// The open note's headings, as the Outline pane lists them: one per block that opens with
/// a heading, in note order, each carrying its block's index — the pane's click target, where
/// the cursor jumps to. A note without headings lists none.
pub fn headings(blocks: &[Block]) -> Vec<(usize, Heading)> {
    blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| heading(&b.content).map(|h| (i, h)))
        .collect()
}

/// The heading text's closing sequence: a run of `#` at the line's end, preceded by a space
/// or a tab, is the heading's own decoration and goes; anything else stays verbatim.
fn strip_closing(text: &str) -> &str {
    let trimmed = text.trim_end();
    let cut = trimmed.trim_end_matches('#').len();
    if cut == trimmed.len() {
        return trimmed;
    }
    let before = &trimmed[..cut];
    if before.ends_with([' ', '\t']) {
        before.trim_end()
    } else {
        trimmed
    }
}

/// Whether `source` ends inside an open fenced code block — an unclosed ``` or ~~~ fence. The
/// editor's Enter keeps breaking lines while it does (the fence is still taking code).
pub fn ends_in_open_fence(source: &str) -> bool {
    let mut fence: Option<(u8, usize)> = None;
    for_each_line(source, |_, line| match fence {
        Some((ch, len)) => {
            if closes_fence(line, ch, len) {
                fence = None;
            }
        }
        None => fence = opens_fence(line),
    });
    fence.is_some()
}

/// Splits a frontmatter-less source into blocks at blank lines outside fences.
fn split_body(body: &str) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut block_start = 0;
    // Where the current block's content ends: the end of its last non-blank line's text.
    let mut content_through = 0;
    // Set once a blank line ends the current block's content.
    let mut closed_at: Option<usize> = None;
    let mut fence: Option<(u8, usize)> = None;

    for_each_line(body, |at, line| {
        if let Some((ch, len)) = fence {
            // Inside a fence every line is code, blank ones included.
            content_through = at + line.len();
            if closes_fence(line, ch, len) {
                fence = None;
            }
        } else if line.trim().is_empty() {
            closed_at.get_or_insert(content_through);
        } else {
            // A non-blank line after the content ended starts the next block.
            if let Some(end) = closed_at.take() {
                blocks.push(Block {
                    content: body[block_start..end].to_owned(),
                    tail: body[end..at].to_owned(),
                });
                block_start = at;
            }
            content_through = at + line.len();
            if let Some(opened) = opens_fence(line) {
                fence = Some(opened);
            }
        }
    });

    match fence {
        // The source ends inside an open fence: everything past the last block is its code,
        // the blank lines and the final newline included.
        Some(_) => blocks.push(Block {
            content: body[block_start..].to_owned(),
            tail: String::new(),
        }),
        None => {
            // The last block's content runs to its last non-blank line — a blank line's end or
            // the source's — and everything after it is its separator.
            let end = closed_at.unwrap_or(content_through);
            if block_start < end || end < body.len() {
                blocks.push(Block {
                    content: body[block_start..end].to_owned(),
                    tail: body[end..].to_owned(),
                });
            }
        }
    }
    blocks
}

/// The byte just after the last non-blank line of `s` (the line's own trailing spaces kept, its
/// newline not): where a block's content ends when nothing interrupts it.
fn content_end(s: &str) -> usize {
    let mut end = 0;
    for_each_line(s, |at, line| {
        if !line.trim().is_empty() {
            end = at + line.len();
        }
    });
    end
}

/// Calls `f(at, line)` for every line of `s` — `at` its byte offset, `line` the line without
/// its newline. A trailing newline ends the last line; there is no empty line after it.
fn for_each_line(s: &str, mut f: impl FnMut(usize, &str)) {
    let mut at = 0;
    while at < s.len() {
        let line_end = s[at..].find('\n').map_or(s.len(), |i| at + i);
        f(at, &s[at..line_end]);
        at = if line_end < s.len() {
            line_end + 1
        } else {
            break;
        };
    }
}

/// The fence a line opens, as `(marker, markers, info)`: up to three spaces of indent,
/// then three or more backticks or tildes, followed by the trimmed info string — a backtick
/// fence's info string holding a backtick opens nothing.
pub fn fence_opener(line: &str) -> Option<(u8, usize, &str)> {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return None;
    }
    let t = &line[indent..];
    let first = *t.as_bytes().first()?;
    if first != b'`' && first != b'~' {
        return None;
    }
    let run = t.as_bytes().iter().take_while(|&&b| b == first).count();
    if run < 3 || (first == b'`' && t[run..].contains('`')) {
        return None;
    }
    Some((first, run, t[run..].trim()))
}

/// Whether a line closes the fence `(marker, markers)`: up to three spaces of indent, that many
/// or more of the same marker, and nothing but space after.
pub fn fence_closer(line: &str, marker: u8, markers: usize) -> bool {
    let indent = line.len() - line.trim_start_matches(' ').len();
    if indent > 3 {
        return false;
    }
    let t = line[indent..].trim_end();
    let b = t.as_bytes();
    b.len() >= markers && b.iter().all(|&x| x == marker)
}

fn opens_fence(line: &str) -> Option<(u8, usize)> {
    fence_opener(line).map(|(marker, run, _)| (marker, run))
}

fn closes_fence(line: &str, marker: u8, markers: usize) -> bool {
    fence_closer(line, marker, markers)
}
