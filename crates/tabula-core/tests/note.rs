//! The Note model's own behavior: frontmatter splitting, title derivation and tag indexing,
//! all as a plain library (spec, "Testing Decisions").

use tabula_core::{derive_title, frontmatter_tags, relative_date, snippet, split_source};

#[test]
fn a_note_with_frontmatter_splits_into_block_and_body_verbatim() {
    let source = "---\ntitle: wax\ntags: [capture]\n---\n\nfirst thought\n";
    let split = split_source(source);
    // comrak's block carries the blank line that separates it from the body, when there is one.
    assert_eq!(
        split.frontmatter,
        Some("---\ntitle: wax\ntags: [capture]\n---\n\n")
    );
    assert_eq!(split.body, "first thought\n");
    // The split is a pure borrow: frontmatter and body reassemble into the source exactly.
    let rejoined = format!("{}{}", split.frontmatter.unwrap_or(""), split.body);
    assert_eq!(rejoined, source);
}

#[test]
fn a_frontmatter_block_abutting_its_body_ends_at_the_closer() {
    let split = split_source("---\ntitle: wax\n---\nfirst thought");
    assert_eq!(split.frontmatter, Some("---\ntitle: wax\n---\n"));
    assert_eq!(split.body, "first thought");
}

#[test]
fn a_note_without_frontmatter_is_all_body() {
    let split = split_source("# wax tablets\n\nwipe, write, wipe\n");
    assert_eq!(split.frontmatter, None);
    assert_eq!(split.body, "# wax tablets\n\nwipe, write, wipe\n");
}

#[test]
fn an_unclosed_frontmatter_block_is_not_frontmatter() {
    let split =
        split_source("---\ntitle: wax\n\nno closing delimiter, so this is a rule and prose\n");
    assert_eq!(
        split.frontmatter, None,
        "comrak only treats a closed block as frontmatter"
    );
    assert_eq!(
        split.body,
        "---\ntitle: wax\n\nno closing delimiter, so this is a rule and prose\n"
    );
}

#[test]
fn the_title_derives_from_the_first_line_with_heading_markers_stripped() {
    assert_eq!(derive_title("# wax tablets\n\nwipe\n"), "wax tablets");
    assert_eq!(derive_title("## wax tablets\n"), "wax tablets");
    assert_eq!(derive_title("wax tablets\n"), "wax tablets");
    assert_eq!(derive_title("first thought"), "first thought");
}

#[test]
fn the_title_skips_blank_lines_to_the_first_written_line() {
    assert_eq!(derive_title("\n\n# wax tablets\n\nwipe\n"), "wax tablets");
}

#[test]
fn a_blank_note_has_no_title() {
    assert_eq!(derive_title(""), "");
    assert_eq!(derive_title("\n\n"), "");
}

#[test]
fn a_frontmatter_title_wins_over_the_first_line() {
    let source = "---\ntitle: wax tablets\n---\n\n# something else entirely\n";
    assert_eq!(derive_title(source), "wax tablets");
}

#[test]
fn a_quoted_frontmatter_title_reads_back_unquoted() {
    assert_eq!(
        derive_title("---\ntitle: \"wax tablets\"\n---\n\nbody\n"),
        "wax tablets"
    );
}

#[test]
fn tags_read_from_an_inline_list_and_from_a_block_list() {
    assert_eq!(
        frontmatter_tags("---\ntags: [capture, quick]\n---\n\nbody\n"),
        ["capture", "quick"]
    );
    assert_eq!(
        frontmatter_tags("---\ntags:\n  - capture\n  - quick\n---\n\nbody\n"),
        ["capture", "quick"]
    );
    assert_eq!(
        frontmatter_tags("---\ntags: [capture]\n---\n\nbody\n"),
        ["capture"]
    );
}

#[test]
fn a_note_without_a_tags_key_has_no_tags() {
    assert!(frontmatter_tags("# wax tablets\n").is_empty());
    assert!(frontmatter_tags("---\ntitle: wax\n---\n\nbody\n").is_empty());
}

#[test]
fn tags_under_another_list_belonging_to_a_different_key_are_not_read() {
    let source = "---\nrelated:\n  - wax\n  - harbor\ntitle: wax\n---\n\nbody\n";
    assert!(
        frontmatter_tags(source).is_empty(),
        "the reader only follows the tags key's own list"
    );
    assert_eq!(derive_title(source), "wax");
}

#[test]
fn a_snippet_is_the_first_prose_past_the_titles_own_line() {
    // A body-titled Note: the first line is the title's own, so the snippet starts past it.
    assert_eq!(
        snippet("# wax tablets\n\nwipe, write, wipe."),
        "wipe, write, wipe."
    );
    // A frontmatter-titled Note: the body's first line is already past the title.
    assert_eq!(
        snippet("---\ntitle: wax\n---\n\nfirst prose line\n"),
        "first prose line"
    );
    // Heading markers strip off a snippet line, as they do off a title.
    assert_eq!(snippet("# t\n\n## sub heading"), "sub heading");
    // Blank lines between never reach the snippet, whatever the title's source.
    assert_eq!(
        snippet("\n\n# t\n\n\nprose past a blank run"),
        "prose past a blank run"
    );
}

#[test]
fn a_note_with_nothing_past_its_title_has_no_snippet() {
    assert_eq!(snippet(""), "");
    assert_eq!(snippet("# only a title"), "");
    assert_eq!(snippet("---\ntitle: wax\n---\n"), "");
}

#[test]
fn a_long_snippet_line_cuts_at_its_last_whole_character() {
    let long = format!("# t\n\n{}", "x".repeat(200));
    let shown = snippet(&long);
    assert_eq!(
        shown.chars().count(),
        121,
        "120 characters and the ellipsis"
    );
    assert!(shown.ends_with('\u{2026}'));
    assert!(shown.trim_end_matches('\u{2026}').chars().all(|c| c == 'x'));
    // A line inside the limit keeps every character, ellipsis or not.
    assert_eq!(
        snippet(&format!("# t\n\n{}", "x".repeat(120))),
        "x".repeat(120)
    );
}

#[test]
fn relative_dates_label_the_recent_past() {
    assert_eq!(relative_date(0.0), "just now");
    assert_eq!(relative_date(59.9), "just now");
    assert_eq!(relative_date(60.0), "1 min ago");
    assert_eq!(relative_date(90.0), "1 min ago");
    assert_eq!(relative_date(59.0 * 60.0), "59 min ago");
    assert_eq!(relative_date(3_600.0), "1 h ago");
    assert_eq!(relative_date(7.5 * 3_600.0), "7 h ago");
    assert_eq!(relative_date(2.5 * 86_400.0), "2 d ago");
    // A clock that reads before the Note's own stamp (skew) is the present, never the future.
    assert_eq!(relative_date(-5.0), "just now");
}
