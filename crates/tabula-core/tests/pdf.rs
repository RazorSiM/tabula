//! PDF export end to end: the note's markdown converts to
//! Typst source, Typst embedded as a library compiles it, and the PDF that comes out holds
//! the note's own text — extract-and-assert, the ticket's core box. The fonts are the same
//! faces the app embeds (`crates/tabula/assets/fonts`), so what this test typesets is what
//! the app exports.

use tabula_core::pdf;

const SERIF: &[u8] = include_bytes!("../../tabula/assets/fonts/SourceSerif4-Regular.ttf");
const MONO: &[u8] = include_bytes!("../../tabula/assets/fonts/JetBrainsMono-Regular.ttf");

/// The note's exported bytes: markdown to Typst to PDF, over the app's own faces, with the
/// text a reader can select — never an image of a page.
/// rejection of the PNG-wrapping path).
#[test]
fn the_exported_pdf_holds_the_notes_own_text() {
    let source = "\
# harbor lights

ships after dark keep their own weather.

- [ ] chart the pier
- [x] warm the lantern

| port | notes |
| ---- | ----- |
| pier | lanterns |

```rust
println!(\"harbor\");
```

[the tide](https://example.com/tide)
";
    let bytes = pdf::compile(source, &[SERIF, MONO]).expect("the note compiles to a PDF");
    assert!(bytes.starts_with(b"%PDF-"), "the bytes are a PDF");

    let text = pdf_extract::extract_text_from_mem(&bytes).expect("the PDF's text extracts");
    assert!(
        text.contains("harbor lights"),
        "the heading's text is in the PDF"
    );
    assert!(
        text.contains("ships after dark keep their own weather."),
        "the paragraph's text is in the PDF"
    );
    assert!(
        text.contains("chart the pier"),
        "the open task's text is in the PDF"
    );
    assert!(
        text.contains("warm the lantern"),
        "the done task's text is in the PDF"
    );
    assert!(text.contains("port"), "the table's header is in the PDF");
    assert!(
        text.contains("lanterns"),
        "the table's cells are in the PDF"
    );
    // Typst highlights raw code token by token, so extractors re-space it; the characters
    // themselves are what proves the code is real, selectable text.
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(
        compact.contains("println!(\"harbor\");"),
        "the fenced code is in the PDF"
    );
    assert!(text.contains("the tide"), "the link's text is in the PDF");
}

/// The export is self-contained: the compiled bytes carry their own
/// font — the app's embedded face, subset — so the PDF opens with nothing else installed.
#[test]
fn the_export_carries_its_own_font() {
    let bytes = pdf::compile("# harbor lights\n", &[SERIF, MONO]).expect("the note compiles");
    let embedded = String::from_utf8_lossy(&bytes);
    assert!(
        embedded.contains("/FontFile2"),
        "the PDF embeds its font program"
    );
}

/// The same note exports to the same bytes every time it is asked — the export carries no
/// clock, so a re-export is a byte-identical copy, not a second opinion.
#[test]
fn the_same_note_exports_to_the_same_bytes() {
    let source = "# wax tablets\n\nwipe, write, wipe.\n";
    let first = pdf::compile(source, &[SERIF, MONO]).expect("the first export");
    let second = pdf::compile(source, &[SERIF, MONO]).expect("the second export");
    assert_eq!(
        first, second,
        "no clock, no metadata churn: the bytes agree"
    );
}

#[test]
fn pdf_export_embeds_in_memory_images_and_footnotes() {
    // 1x1 valid PNG (67 bytes).
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let mut assets = std::collections::HashMap::new();
    assets.insert("tabula-asset://tiny.png".to_owned(), TINY_PNG.to_vec());
    let source = "# Harbor\n\nText with note[^1].\n\n![pixel](tabula-asset://tiny.png)\n\n[^1]: Footnote body.\n";
    let bytes = pdf::compile_with_assets(source, &[SERIF, MONO], &assets).expect("pdf compiles");
    assert!(bytes.starts_with(b"%PDF-"));
    let text = pdf_extract::extract_text_from_mem(&bytes).expect("extracts text");
    assert!(
        text.contains("Footnote body."),
        "footnote renders into PDF: {text}"
    );
}

#[test]
fn inline_code_with_typst_syntax_and_backticks_compiles_and_extracts() {
    let source = "Use `#set [x]` and ``code with `tick`` inline.\n";
    let bytes = pdf::compile(source, &[SERIF, MONO]).expect("inline code compiles");
    let text = pdf_extract::extract_text_from_mem(&bytes).expect("extracts text");
    let compact: String = text.chars().filter(|ch| !ch.is_whitespace()).collect();
    assert!(
        compact.contains("#set[x]"),
        "typst-like inline code preserved: {text}"
    );
    assert!(
        compact.contains("codewith`tick"),
        "backtick inline code preserved: {text}"
    );
}

#[test]
fn multi_asset_pdf_compilation_is_deterministic() {
    const TINY_PNG: &[u8] = &[
        0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44,
        0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f,
        0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49,
        0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
    ];
    let mut assets_a = std::collections::HashMap::new();
    assets_a.insert("tabula-asset://a.png".to_owned(), TINY_PNG.to_vec());
    assets_a.insert("tabula-asset://b.png".to_owned(), TINY_PNG.to_vec());
    let mut assets_b = std::collections::HashMap::new();
    assets_b.insert("tabula-asset://b.png".to_owned(), TINY_PNG.to_vec());
    assets_b.insert("tabula-asset://a.png".to_owned(), TINY_PNG.to_vec());

    let source = "![a](tabula-asset://a.png)\n\n![b](tabula-asset://b.png)\n";
    let pdf_a = pdf::compile_with_assets(source, &[SERIF, MONO], &assets_a).expect("pdf a");
    let pdf_b = pdf::compile_with_assets(source, &[SERIF, MONO], &assets_b).expect("pdf b");
    assert_eq!(pdf_a, pdf_b, "multi-asset PDF output must be deterministic");
}
