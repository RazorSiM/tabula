//! The construct-mixture round-trip suite: the shapes inline render's blocks take
//! when a note is *edited* mid-flight, not just authored — a construct whose source was edited
//! into another construct, a merge that glued two constructs into one block, an empty block the
//! app wrote between content, a fence left unclosed at the end of the file. Every shape splits
//! into blocks that merge back byte for byte, and re-splitting what a merge produced is
//! idempotent — the invariants that keep mid-note editing from ever corrupting the block model
//! (spec, "Testing Decisions": a plain-library seam, no UI).

use tabula_core::{Block, merge_blocks, split_blocks};

/// The shapes a real editing session leaves behind: a paragraph mid-note, a paragraph whose
/// source gained a list marker, a list item whose marker was deleted, a task list, a GFM table
/// with an edited cell, a closed fence that grew a line, a quote, a rule, and a fence left
/// unclosed at the end of the file.
const EDITED_SHAPES: &[&str] = &[
    // A paragraph, the shape everything starts as.
    "plain words\n",
    // A paragraph becomes a list: its source gained a marker; the block is still one block.
    "- plain words\n",
    // A list item becomes a paragraph: its marker was deleted from the same source.
    "plain words again\n",
    // A task list typed item by item.
    "- [ ] chart the pier\n- [x] warm the lantern\n",
    // A GFM table whose last cell an edit grew.
    "| port | notes |\n| ---- | ----- |\n| pier | lanterns by night |\n",
    // A table still taking rows, as the editor holds it between Enters.
    "| a | b |\n| - | - |\n| c | d |\n",
    // A closed fence that an edit gave another line of code.
    "```rust\nfn a() {}\nfn b() {}\n```\n",
    // A fence left unclosed at the end of the file, trailing newline and all.
    "para\n\n```rust\ncode\n",
    // A quote and a rule.
    "> the tide keeps its own list.\n\n---\n",
    // Frontmatter rides along untouched above any of it.
    "---\ntitle: wax\ntags: [capture]\n---\n\nfirst\n\n- item\n",
    // An empty block the app wrote between content: merge_blocks of "a", "", "b".
    "a\n\n\n\nb\n",
    // The empty note itself.
    "",
];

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

/// Every edited shape round-trips byte for byte, and re-splitting it is idempotent: whatever
/// the blocks hold, splitting the merged source again yields the same blocks — editing a
/// construct's source can move its bytes but never lose them.
#[test]
fn edited_shapes_round_trip_and_re_split_idempotently() {
    for &source in EDITED_SHAPES {
        let blocks = round_trip(source);
        let again = split_blocks(&merge_blocks(&blocks));
        assert_eq!(
            again, blocks,
            "re-splitting the merged source of {source:?} yields the same blocks"
        );
    }
}

/// The transitions the ticket names: a paragraph becomes a list when its source gains a
/// marker, a list item becomes a paragraph when its marker is deleted — the block's bytes are
/// all still there, only the construct reading them changed.
#[test]
fn construct_transitions_keep_every_byte_of_the_block() {
    // Paragraph → list: the same text, one marker richer.
    let paragraph = round_trip("chart the pier\n");
    let list = round_trip("- chart the pier\n");
    assert_eq!(paragraph.len(), 1);
    assert_eq!(list.len(), 1, "a marker does not split the block");
    assert_eq!(
        list[0].content.trim_start_matches("- "),
        paragraph[0].content,
        "the transition's text survives the marker"
    );

    // List → paragraph: the marker deleted from the same source.
    let unlisted = round_trip("warm the lantern\n");
    assert_eq!(unlisted.len(), 1);
    assert_eq!(unlisted[0].content, "warm the lantern");
}

/// A merge glues two constructs into one block — the block above's content, the separator
/// that followed it, then the block below's content, nothing rewritten. Re-splitting that
/// merged source takes it apart again into the same two constructs, byte for byte: constructs
/// split and merge correctly under mid-note editing.
#[test]
fn a_merged_block_re_splits_into_the_same_two_constructs() {
    // What Backspace at a list's first byte writes when a paragraph sits above it.
    let merged = "ships after dark.\n\n- [ ] chart the pier\n- [x] warm the lantern";
    let blocks = round_trip(merged);
    assert_eq!(
        blocks,
        vec![
            Block {
                content: "ships after dark.".into(),
                tail: "\n\n".into()
            },
            Block {
                content: "- [ ] chart the pier\n- [x] warm the lantern".into(),
                tail: String::new()
            },
        ],
        "the merged source re-splits into paragraph and task list"
    );

    // The same holds for every pair of neighbors in a construct mixture.
    let mixture = round_trip(
        "# harbor lights\n\nships after dark.\n\n- chart the pier\n\n| port | notes |\n| ---- | ----- |\n\n```rust\nfn main() {}\n```\n\n> quoted\n\n---\n",
    );
    assert_eq!(mixture.len(), 7, "each construct is its own block");
    assert_eq!(mixture[0].content, "# harbor lights");
    assert_eq!(mixture[1].content, "ships after dark.");
    assert_eq!(mixture[2].content, "- chart the pier");
    assert_eq!(mixture[3].content, "| port | notes |\n| ---- | ----- |");
    assert_eq!(mixture[4].content, "```rust\nfn main() {}\n```");
    assert_eq!(mixture[5].content, "> quoted");
    assert_eq!(mixture[6].content, "---");
}

/// Tables and fences edit as source without breaking their neighbors: an edited cell or an
/// added line of code stays inside the one block that holds the construct, and the blocks
/// around it keep their own bytes.
#[test]
fn tables_and_fences_edit_inside_their_own_block() {
    let table = round_trip("| port | notes |\n| ---- | ----- |\n| pier | lanterns by night |\n");
    assert_eq!(table.len(), 1, "the edited table is still one block");
    assert!(table[0].content.starts_with("| port |"));
    assert!(table[0].content.ends_with("lanterns by night |"));

    let fence = round_trip("intro\n\n```rust\nfn a() {}\nfn b() {}\n```\n\noutro\n");
    assert_eq!(fence.len(), 3, "the fence keeps its neighbors apart");
    assert_eq!(fence[0].content, "intro");
    assert_eq!(fence[1].content, "```rust\nfn a() {}\nfn b() {}\n```");
    assert_eq!(fence[2].content, "outro");
}

/// The edge shapes of an editing session stay clean: the empty note splits into nothing, an
/// empty block between content merges into the separator and re-splits without inventing or
/// dropping a byte, and a fence left unclosed at the end of the file swallows everything
/// past it as code.
#[test]
fn edge_shapes_never_corrupt_the_model() {
    // The empty note.
    assert_eq!(split_blocks(""), Vec::<Block>::new());

    // An empty block the app wrote between content ("a", "", "b" merged): re-splitting keeps
    // every byte — the empty block's blank run lands in the separator above.
    let with_empty = round_trip("a\n\n\n\nb");
    assert_eq!(
        with_empty,
        vec![
            Block {
                content: "a".into(),
                tail: "\n\n\n\n".into()
            },
            Block {
                content: "b".into(),
                tail: String::new()
            },
        ]
    );

    // An unclosed fence at the end of the file: the block runs to the end, trailing newline
    // and blank lines as code, and merging it back changes nothing.
    let open = round_trip("para\n\n```rust\ncode\n\nstill code\n");
    assert_eq!(open.len(), 2);
    assert_eq!(open[1].content, "```rust\ncode\n\nstill code\n");
    assert_eq!(open[1].tail, "");

    // Enter at a fence block's end while it is unclosed: the blank line the newline wrote is
    // still code, and the block stays one block.
    let growing = round_trip("```rust\ncode\n\n");
    assert_eq!(growing.len(), 1);
    assert_eq!(growing[0].content, "```rust\ncode\n\n");
}

/// The note the editing session ends with — frontmatter, every construct, an unclosed fence
/// at the very end — round-trips whole, and every block of it survives its own round-trip
/// alone: any single block, merged and re-split, comes back to itself.
#[test]
fn a_whole_edited_note_round_trips_and_so_does_every_block_of_it() {
    let note = "---\ntitle: harbor\ntags: [pier, fog]\n---\n\
                # harbor lights\n\n\
                ships after dark keep their own weather.\n\n\
                - [ ] chart the pier\n- [x] warm the lantern\n\n\
                | port | notes |\n| ---- | ----- |\n| pier | lanterns |\n\n\
                ```rust\nfn main() {\n    println!(\"harbor\");\n}\n```\n\n\
                > the tide keeps its own list.\n\n\
                ---\n\n\
                ```rust\nnever closed\n";
    let blocks = round_trip(note);
    assert_eq!(
        blocks.len(),
        9,
        "frontmatter, seven constructs and the open fence"
    );
    for (i, b) in blocks.iter().enumerate() {
        let lone = round_trip(&merge_blocks(std::slice::from_ref(b)));
        assert_eq!(lone.len(), 1, "block {i} re-splits as one block");
        assert_eq!(
            &lone[0], b,
            "block {i} survives its own round-trip unchanged"
        );
    }

    // And the whole note re-splits idempotently, whatever the session did to it.
    let again = split_blocks(&merge_blocks(&blocks));
    assert_eq!(
        again, blocks,
        "re-splitting the whole edited note changes nothing"
    );
}
