//! Block splitting behavior: a Note's source splits into top-level blocks,
//! and merging them back reproduces the source byte for byte — the invariant inline render
//! rests on, tested as a plain library (spec, "Testing Decisions").

use tabula_core::{Block, ends_in_open_fence, heading, headings, merge_blocks, split_blocks};

/// Splits `source`, asserts the split/merge round-trip, and hands the blocks back.
fn round_trip(source: &str) -> Vec<Block> {
    let blocks = split_blocks(source);
    assert_eq!(
        merge_blocks(&blocks),
        source,
        "split then merge reproduces the source byte for byte"
    );
    blocks
}

/// A note's prose paragraphs split at blank lines, separators and all.
#[test]
fn paragraphs_split_at_blank_lines_with_their_separators() {
    let blocks = round_trip("# wax tablets\n\nwipe, write, wipe.\n");
    assert_eq!(
        blocks,
        vec![
            Block {
                content: "# wax tablets".into(),
                tail: "\n\n".into()
            },
            Block {
                content: "wipe, write, wipe.".into(),
                tail: "\n".into()
            },
        ]
    );
}

/// A block's content keeps the lines between the blanks — a list, a table or a quote runs as
/// one block, multiple blank lines between blocks all land in the separator.
#[test]
fn contiguous_construct_lines_run_as_one_block() {
    let blocks = round_trip("- a\n- b\n\n| port | notes |\n| ---- | ----- |\n\n> quoted\n\n---\n");
    assert_eq!(
        blocks,
        vec![
            Block {
                content: "- a\n- b".into(),
                tail: "\n\n".into()
            },
            Block {
                content: "| port | notes |\n| ---- | ----- |".into(),
                tail: "\n\n".into()
            },
            Block {
                content: "> quoted".into(),
                tail: "\n\n".into()
            },
            Block {
                content: "---".into(),
                tail: "\n".into()
            },
        ]
    );

    let spaced = round_trip("first\n\n\n\nsecond");
    assert_eq!(
        spaced[0].tail, "\n\n\n\n",
        "every blank line between blocks is kept in the separator"
    );
}

/// Blank lines inside a fenced code block are code, not splits; the fence's own lines are part
/// of the block, and an unclosed fence runs to the source's end.
#[test]
fn fences_swell_their_blank_lines_and_run_unclosed_to_the_end() {
    let closed = round_trip("```rust\nfn main() {}\n\nprintln!(\"hi\");\n```\n\nafter\n");
    assert_eq!(
        closed,
        vec![
            Block {
                content: "```rust\nfn main() {}\n\nprintln!(\"hi\");\n```".into(),
                tail: "\n\n".into()
            },
            Block {
                content: "after".into(),
                tail: "\n".into()
            },
        ]
    );

    let open = round_trip("before\n\n```rust\nfn main() {}\n\nstill code\n");
    assert_eq!(open.len(), 2);
    assert_eq!(
        open[1].content, "```rust\nfn main() {}\n\nstill code\n",
        "an unclosed fence keeps its blank lines and its final newline as content"
    );
    assert_eq!(open[1].tail, "");
}

/// Tilde fences and indented fences work the same way, and a shorter marker run does not
/// close a longer fence.
#[test]
fn fence_markers_match_their_own_kind_and_length() {
    let blocks = round_trip("~~~\nplain\n~~~\n\n````\nhas ``` inside\n````\n");
    assert_eq!(blocks.len(), 2);
    assert_eq!(blocks[0].content, "~~~\nplain\n~~~");
    assert_eq!(blocks[1].content, "````\nhas ``` inside\n````");
}

/// The YAML frontmatter block is a block of its own: its closer ends its content, whatever
/// blank lines comrak left after it are the separator, and the body splits after it.
#[test]
fn frontmatter_is_its_own_block_and_the_body_follows() {
    let blocks = round_trip("---\ntitle: wax\ntags: [capture]\n---\n\nfirst thought\n\nsecond\n");
    assert_eq!(
        blocks,
        vec![
            Block {
                content: "---\ntitle: wax\ntags: [capture]\n---".into(),
                tail: "\n\n".into()
            },
            Block {
                content: "first thought".into(),
                tail: "\n\n".into()
            },
            Block {
                content: "second".into(),
                tail: "\n".into()
            },
        ]
    );
}

/// A source that opens with blank lines keeps them as an empty block's separator; one that
/// ends with them keeps them as the last block's separator. Nothing is invented or dropped.
#[test]
fn leading_and_trailing_blank_runs_are_kept_verbatim() {
    let leading = round_trip("\n\n\nfirst\n");
    assert_eq!(
        leading,
        vec![
            Block {
                content: String::new(),
                tail: "\n\n\n".into()
            },
            Block {
                content: "first".into(),
                tail: "\n".into()
            },
        ]
    );

    let trailing = round_trip("first\n\n\n\n");
    assert_eq!(
        trailing,
        vec![Block {
            content: "first".into(),
            tail: "\n\n\n\n".into()
        }]
    );
}

/// A blank note splits into no blocks; the app gives a fresh note its one empty block.
#[test]
fn a_blank_source_splits_into_no_blocks() {
    assert_eq!(split_blocks(""), Vec::<Block>::new());
}

/// Sources with no trailing newline, single lines, or a lone blank line all round-trip.
#[test]
fn edge_shapes_round_trip() {
    round_trip("only one line");
    round_trip("only one line\n");
    round_trip("\n");
    round_trip("\n\n");
    round_trip("# wax\n---\n\nsetext-styled noise\n| a | b |\n| - | - |\n");
}

/// A source ends inside an open fence exactly when its last fence has no closer.
#[test]
fn ends_in_open_fence_tracks_the_last_fence() {
    assert!(ends_in_open_fence("```rust\nfn main() {}"));
    assert!(ends_in_open_fence("```\ncode\n```\nafter\n~~~\nstill open"));
    assert!(ends_in_open_fence("~~~sh\necho hi"));
    assert!(!ends_in_open_fence("```rust\nfn main() {}\n```"));
    assert!(!ends_in_open_fence("````\nhas ``` inside\n````"));
    assert!(!ends_in_open_fence("no fences at all"));
    assert!(!ends_in_open_fence(
        "indented code is not a fence\n    ```\n"
    ));
}

/// A block that opens with an ATX heading reads back as one: its level is the `#` count and
/// its text is the line stripped of the markers and the closing `#` run (the Outline pane's
/// row, GLOSSARY). The forms that are not headings — `#has-no-space`, a seven-`#` run, an
/// indented code line, the frontmatter's delimiter, a fence's marker — never are.
#[test]
fn a_block_that_opens_with_a_heading_reads_back_as_one() {
    let reads = |content: &str, level: u8, text: &str| {
        assert_eq!(
            heading(content),
            Some(tabula_core::Heading {
                level,
                text: text.to_owned()
            }),
            "{content:?} is a level-{level} heading reading {text:?}"
        );
    };
    reads("# wax tablets", 1, "wax tablets");
    reads("## the pier ##", 2, "the pier");
    reads("### lantern check ###", 3, "lantern check");
    reads("#### quay    ", 4, "quay");
    reads("   ## indented", 2, "indented");
    reads("###### six", 6, "six");
    reads("#", 1, "");
    reads("## tag ##nospace", 2, "tag ##nospace");
    reads("# first line only\n- not a list", 1, "first line only");

    for not in [
        "#has-no-space",
        "####### seven",
        "    # indented code",
        "---\ntitle: wax\n---",
        "```rust\nfn main() {}\n```",
        "- a list item",
        "plain prose",
        "",
    ] {
        assert_eq!(heading(not), None, "{not:?} is not a heading");
    }
}

/// The open note's headings list in note order, each carrying its block's index — the Outline
/// pane's click target. Blocks without headings are simply skipped, frontmatter and fences
/// included, and a note without headings lists none.
#[test]
fn the_notes_headings_list_in_note_order_with_their_block_indices() {
    let source = "---\ntitle: wax\n---\n\n# harbor lights\n\nships after dark.\n\n## the pier\n\n- [ ] chart it\n\n### lantern check\n\n```rust\n# not a heading\n```\n";
    let pairs = headings(&split_blocks(source));
    let as_expected: Vec<(usize, u8, &str)> = pairs
        .iter()
        .map(|(i, h)| (*i, h.level, h.text.as_str()))
        .collect();
    assert_eq!(
        as_expected,
        vec![
            (1, 1, "harbor lights"),
            (3, 2, "the pier"),
            (5, 3, "lantern check")
        ],
        "each heading carries the block it lives in; nothing else lists"
    );

    assert_eq!(
        headings(&split_blocks("plain prose\n\nstill plain\n")),
        Vec::<(usize, tabula_core::Heading)>::new()
    );
    assert_eq!(
        headings(&split_blocks("")),
        Vec::<(usize, tabula_core::Heading)>::new()
    );
}

#[test]
fn setext_headings_are_recognized_without_breaking_thematic_breaks() {
    assert_eq!(
        heading("Harbor lights\n====="),
        Some(tabula_core::Heading {
            level: 1,
            text: "Harbor lights".to_owned()
        })
    );
    assert_eq!(
        heading("The pier\n---"),
        Some(tabula_core::Heading {
            level: 2,
            text: "The pier".to_owned()
        })
    );
    assert_eq!(
        heading("---"),
        None,
        "single thematic break is not a setext heading"
    );
    assert_eq!(
        heading("---\ntitle: wax\n---"),
        None,
        "frontmatter is not a setext heading"
    );
    assert_eq!(
        heading("- item\n---"),
        None,
        "list item followed by rule is not a setext heading"
    );
    assert_eq!(
        heading("> quote\n---"),
        None,
        "blockquote followed by rule is not a setext heading"
    );
    assert_eq!(
        heading("1. item\n---"),
        None,
        "ordered item followed by rule is not a setext heading"
    );
}

#[test]
fn fence_opener_and_closer_handle_indents_and_info_strings() {
    assert_eq!(
        tabula_core::fence_opener("  ```rust "),
        Some((b'`', 3, "rust"))
    );
    assert_eq!(tabula_core::fence_opener("~~~sh"), Some((b'~', 3, "sh")));
    assert_eq!(tabula_core::fence_opener("    ```rust"), None);
    assert_eq!(tabula_core::fence_opener("```a`b"), None);
    assert!(tabula_core::fence_closer("  ```  ", b'`', 3));
    assert!(!tabula_core::fence_closer("  ``  ", b'`', 3));
    assert!(!tabula_core::fence_closer("  ```rust  ", b'`', 3));
}

#[test]
fn bom_prefixed_sources_round_trip_through_split_and_merge() {
    round_trip("\u{feff}# harbor\n\nbody\n");
    round_trip("\u{feff}---\ntitle: harbor\n---\n\nbody\n");
}
