//! PDF export engine: converts a note's Markdown to Typst markup and compiles
//! it in-process to a PDF whose text is selectable and searchable.
//!
//! Self-contained: everything runs in `tabula`'s own process over bundled
//! fonts and in-memory assets, with no external tools or host filesystem reads.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;

use comrak::nodes::{AstNode, ListType, NodeList, NodeTable, NodeValue, TableAlignment};
use comrak::{Arena, Options as ParseOptions};
use typst::diag::{FileError, FileResult, SourceDiagnostic};
use typst::foundations::{Bytes, Datetime, Duration};
use typst::syntax::{
    FileId, RootedPath, Source, VirtualPath, VirtualRoot, is_id_continue, is_id_start,
};
use typst::text::{Font, FontBook, FontFlags};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World, WorldExt};
use typst_layout::PagedDocument;
use typst_pdf::{PdfOptions, pdf as typst_pdf};

use crate::note::{derive_title, split_source};

/// A Note's source as Typst markup (the conversion half of the export): the frontmatter's
/// derived title names the document, the body's markdown constructs each translate to their
/// Typst counterpart, and every character the note wrote survives — as content, never as
/// markup of the PDF's own. The font faces are [`compile`]'s to set (it knows which bytes
/// it was handed), so this source alone is already honest Typst: a `.typ` file holding it
/// compiles.
pub fn typst_source(source: &str) -> String {
    typst_source_with_assets(source, &HashMap::new())
}

fn typst_source_with_assets(source: &str, url_to_vpath: &HashMap<String, String>) -> String {
    let mut out = String::new();
    let title = derive_title(source);
    if !title.is_empty() {
        out.push_str("#set document(title: ");
        typst_string(&title, &mut out);
        out.push_str(")\n");
    }
    let body = split_source(source).body;
    let arena = Arena::new();
    let root = comrak::parse_document(&arena, body, &parse_options());
    write_blocks(root.children(), url_to_vpath, &mut out);
    // The blocks each leave one blank line after them; the document ends where the note's
    // own last construct did.
    while out.ends_with('\n') {
        out.pop();
    }
    out.push('\n');
    out
}

/// Compiles a Note's source into a PDF's bytes (the typesetting half of the export):
/// `fonts` are the faces the PDF renders text in — embedded, `'static` font data the app
/// already carries (the same faces every surface renders with), so nothing on the host
/// machine is ever read. The first face names the prose family, the first monospaced one
/// the code family, and Typst lays the converted source out over them. The bytes hold
/// selectable text in a tagged structure — a real document a reader can search and copy
/// from, never an image of one.
pub fn compile(source: &str, fonts: &[&'static [u8]]) -> Result<Vec<u8>, CompileError> {
    compile_with_assets(source, fonts, &HashMap::new())
}

/// Compiles a Note's source into a PDF's bytes, serving in-memory image assets (`url -> bytes`)
/// to Typst via [`NoteWorld::file`] without touching the host filesystem.
pub fn compile_with_assets(
    source: &str,
    fonts: &[&'static [u8]],
    assets: &HashMap<String, Vec<u8>>,
) -> Result<Vec<u8>, CompileError> {
    let faces: Vec<Font> = fonts
        .iter()
        .filter_map(|bytes| Font::new(Bytes::new(*bytes), 0))
        .collect();
    if faces.is_empty() {
        return Err(CompileError(
            "the export has no font to typeset with".to_owned(),
        ));
    }

    let prose = faces[0].info().family.clone();
    let mono = faces
        .iter()
        .find(|font| font.info().flags.contains(FontFlags::MONOSPACE))
        .map_or_else(|| prose.clone(), |font| font.info().family.clone());

    let mut url_to_vpath = HashMap::new();
    let mut files = HashMap::new();
    let mut sorted_assets: Vec<(&String, &Vec<u8>)> = assets.iter().collect();
    sorted_assets.sort_by(|(a, _), (b, _)| a.cmp(b));
    for (idx, (url, bytes)) in sorted_assets.into_iter().enumerate() {
        let ext = url
            .rsplit('.')
            .next()
            .filter(|e| e.len() <= 5 && e.chars().all(|c| c.is_ascii_alphanumeric()))
            .unwrap_or("png")
            .to_ascii_lowercase();
        let vpath = format!("assets/asset_{idx}.{ext}");
        url_to_vpath.insert(url.clone(), vpath.clone());
        files.insert(vpath, Bytes::new(bytes.clone()));
    }

    let mut markup = String::new();
    markup.push_str("#set text(font: ");
    typst_string(&prose, &mut markup);
    markup.push_str(")\n");
    if mono != prose {
        markup.push_str("#show raw: set text(font: ");
        typst_string(&mono, &mut markup);
        markup.push_str(")\n");
    }
    markup.push_str(&typst_source_with_assets(source, &url_to_vpath));

    let world = NoteWorld::new(&faces, markup, files);
    let compiled = typst::compile::<PagedDocument>(&world);
    let document = compiled
        .output
        .map_err(|errors| CompileError(describe_all(&world, &errors)))?;
    typst_pdf(&document, &PdfOptions::default())
        .map_err(|errors| CompileError(describe_all(&world, &errors)))
}

/// Every diagnostic a compile or export left, one per line, each with the bytes of the
/// source it names.
fn describe_all(world: &NoteWorld, diagnostics: &[SourceDiagnostic]) -> String {
    diagnostics
        .iter()
        .map(|diagnostic| match world.range(diagnostic.span) {
            Some(range) => format!(
                "{} (bytes {}–{})",
                diagnostic.message, range.start, range.end
            ),
            None => diagnostic.message.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// A compile's failure, spelled the way its cause was: the Typst diagnostics' messages with
/// the byte ranges of the source they name, or the one-line reason no compile could start.
#[derive(Debug)]
pub struct CompileError(String);

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for CompileError {}

/// The parser options the conversion parses with: the GFM extensions the app's own rendered
/// blocks honor — tables, task lists, strikethrough — plus autolinks, over the note's body
/// alone (frontmatter is [`split_source`]'s to take).
fn parse_options() -> ParseOptions<'static> {
    let mut options = ParseOptions::default();
    options.extension.table = true;
    options.extension.tasklist = true;
    options.extension.strikethrough = true;
    options.extension.autolink = true;
    options.extension.footnotes = true;
    options
}

/// The one file Typst typesets: the note's converted source, the fonts it renders with,
/// and any in-memory image assets passed to `compile_with_assets` — no host file is ever
/// read.
struct NoteWorld {
    library: LazyHash<Library>,
    book: LazyHash<FontBook>,
    fonts: Vec<Font>,
    main: FileId,
    source: Source,
    files: HashMap<String, Bytes>,
}

impl NoteWorld {
    fn new(fonts: &[Font], markup: String, files: HashMap<String, Bytes>) -> NoteWorld {
        let vpath = VirtualPath::new("main.typ").expect("main.typ is a valid virtual path");
        let main = FileId::new(RootedPath::new(VirtualRoot::Project, vpath));
        NoteWorld {
            library: LazyHash::new(Library::default()),
            book: LazyHash::new(FontBook::from_fonts(fonts)),
            fonts: fonts.to_vec(),
            main,
            source: Source::new(main, markup),
            files,
        }
    }
}

impl World for NoteWorld {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }

    fn book(&self) -> &LazyHash<FontBook> {
        &self.book
    }

    fn main(&self) -> FileId {
        self.main
    }

    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main {
            Ok(self.source.clone())
        } else {
            Err(FileError::NotFound(PathBuf::from("main.typ")))
        }
    }

    fn file(&self, id: FileId) -> FileResult<Bytes> {
        let key = id.vpath().get_without_slash().replace('\\', "/");
        if let Some(bytes) = self.files.get(&key) {
            return Ok(bytes.clone());
        }
        // Any other path is refused: no host file is ever read.
        Err(FileError::AccessDenied)
    }

    fn font(&self, index: usize) -> Option<Font> {
        self.fonts.get(index).cloned()
    }

    /// `None`: the PDF's date metadata stays unset, so one note exports to the same bytes
    /// every time it is asked to (a test's export and a re-export agree, byte for byte).
    fn today(&self, _: Option<Duration>) -> Option<Datetime> {
        None
    }
}

/// Writes the note's top-level blocks, each leaving a blank line after it — Typst's own
/// paragraph rhythm, the same one markdown keeps.
fn write_blocks<'a>(
    blocks: impl Iterator<Item = &'a AstNode<'a>>,
    assets: &HashMap<String, String>,
    out: &mut String,
) {
    for node in blocks {
        write_block(node, assets, out);
    }
}

/// One block's Typst counterpart.
fn write_block<'a>(node: &'a AstNode<'a>, assets: &HashMap<String, String>, out: &mut String) {
    let value = node.data.borrow().value.clone();
    match value {
        NodeValue::Heading(heading) => {
            out.push_str(&"=".repeat(heading.level as usize));
            out.push(' ');
            write_inlines(node.children(), assets, out);
            out.push_str("\n\n");
        }
        NodeValue::Paragraph => {
            write_inlines(node.children(), assets, out);
            out.push_str("\n\n");
        }
        NodeValue::List(list) => {
            write_list(node, &list, 0, assets, out);
            out.push('\n');
        }
        NodeValue::BlockQuote => {
            out.push_str("#quote[\n");
            write_blocks(node.children(), assets, out);
            out.push_str("]\n\n");
        }
        NodeValue::CodeBlock(code) => {
            write_code_block(&code.literal, &code.info, out);
        }
        NodeValue::ThematicBreak(_) => {
            out.push_str("#line(length: 100%)\n\n");
        }
        NodeValue::Table(table) => {
            write_table(node, &table, assets, out);
        }
        NodeValue::FootnoteDefinition(def) => {
            out.push_str("*[");
            escape_text(&def.name, out);
            out.push_str("]*: ");
            write_blocks(node.children(), assets, out);
        }
        NodeValue::HtmlBlock(html) => {
            // Raw HTML has no Typst counterpart; its literal text rides along as prose,
            // so nothing the note wrote is lost on the way to the PDF.
            escape_text(&html.literal, out);
            out.push_str("\n\n");
        }
        _ => {}
    }
}

/// One list as Typst list or enum items, `indent` columns in, nested lists indented under
/// the item that holds them.
fn write_list<'a>(
    list: &'a AstNode<'a>,
    meta: &NodeList,
    indent: usize,
    assets: &HashMap<String, String>,
    out: &mut String,
) {
    let marker = |out: &mut String| {
        out.push_str(&" ".repeat(indent));
        out.push_str(if meta.list_type == ListType::Ordered {
            "+ "
        } else {
            "- "
        });
    };
    let ordered = meta.list_type == ListType::Ordered;
    if ordered && meta.start != 1 {
        // The enum's own start, scoped to this list alone.
        out.push_str("#[\n#set enum(start: ");
        out.push_str(&meta.start.to_string());
        out.push_str(")\n");
    }
    for item in list.children() {
        let task = match item.data.borrow().value.clone() {
            NodeValue::TaskItem(task) => Some(task.symbol),
            _ => None,
        };
        marker(out);
        if let Some(symbol) = task {
            write_checkbox(symbol.is_some(), out);
            out.push(' ');
        }
        let mut first = true;
        for child in item.children() {
            let child_value = child.data.borrow().value.clone();
            match child_value {
                NodeValue::Paragraph => {
                    if !first {
                        out.push_str(&" ".repeat(indent + 2));
                    }
                    write_inlines(child.children(), assets, out);
                    out.push('\n');
                }
                NodeValue::List(nested) => {
                    write_list(child, &nested, indent + 2, assets, out);
                }
                _ => {
                    let mut piece = String::new();
                    write_block(child, assets, &mut piece);
                    for line in piece.lines() {
                        out.push_str(&" ".repeat(indent + 2));
                        out.push_str(line);
                        out.push('\n');
                    }
                }
            }
            first = false;
        }
    }
    if ordered && meta.start != 1 {
        out.push_str("#set enum(start: 1)\n]\n");
    }
}

/// A task item's checkbox, drawn rather than typed: a small square, hollow when the task is
/// open, filled when it is done — a shape any reader sees, never a glyph a font may lack.
fn write_checkbox(checked: bool, out: &mut String) {
    out.push_str("#box(square(size: 0.65em, stroke: 0.5pt, radius: 1.5pt");
    if checked {
        out.push_str(", fill: luma(20)");
    }
    out.push_str("))");
}

/// One fenced code block as a Typst raw block: the language tags it when it names a valid
/// one (Typst highlights by it in the PDF), and the fence always outlives any run of
/// backticks the code itself holds.
fn write_code_block(literal: &str, info: &str, out: &mut String) {
    let language = info
        .split_whitespace()
        .next()
        .filter(|tag| {
            let mut chars = tag.chars();
            chars.next().is_some_and(is_id_start) && chars.all(is_id_continue)
        })
        .unwrap_or("");
    let fence = "`".repeat(backtick_run(literal).max(2) + 1);
    out.push_str(&fence);
    out.push_str(language);
    out.push('\n');
    let code = literal.trim_end_matches('\n');
    out.push_str(code);
    if !code.is_empty() {
        out.push('\n');
    }
    out.push_str(&fence);
    out.push_str("\n\n");
}

/// The longest run of backticks a code span holds — the fence must outlive it to close the
/// block rather than the code.
fn backtick_run(text: &str) -> usize {
    text.chars()
        .fold((0usize, 0usize), |(run, best), ch| {
            if ch == '`' {
                (run + 1, best.max(run + 1))
            } else {
                (0, best)
            }
        })
        .1
}

/// One GFM table as a Typst table: the header row carries the table's own weight, each
/// column takes the alignment the note's delimiters asked for, and every cell is the
/// cell's inline content — the note's text, never its pipes.
fn write_table<'a>(
    table: &'a AstNode<'a>,
    meta: &NodeTable,
    assets: &HashMap<String, String>,
    out: &mut String,
) {
    out.push_str("#table(\n  columns: ");
    out.push_str(&meta.num_columns.max(1).to_string());
    out.push(',');
    let aligned: Vec<&str> = meta
        .alignments
        .iter()
        .map(|alignment| match alignment {
            TableAlignment::None => "auto",
            TableAlignment::Left => "left",
            TableAlignment::Center => "center",
            TableAlignment::Right => "right",
        })
        .collect();
    if aligned.iter().any(|alignment| *alignment != "auto") {
        out.push_str("\n  align: (");
        out.push_str(&aligned.join(", "));
        out.push_str("),");
    }
    for row in table.children() {
        let header = matches!(row.data.borrow().value, NodeValue::TableRow(ref r) if r.header);
        out.push_str(if header { "\n  table.header(" } else { "\n  " });
        let mut cells = row.children().peekable();
        while let Some(cell) = cells.next() {
            out.push('[');
            write_inlines(cell.children(), assets, out);
            out.push(']');
            if cells.peek().is_some() {
                out.push_str(", ");
            }
        }
        out.push_str(if header { ")," } else { "," });
    }
    out.push_str("\n)\n\n");
}

/// The note's inline content: text, emphasis, strength, struck spans, code spans, links,
/// footnotes, images and breaks, each in Typst's own spelling.
fn write_inlines<'a>(
    inlines: impl Iterator<Item = &'a AstNode<'a>>,
    assets: &HashMap<String, String>,
    out: &mut String,
) {
    for node in inlines {
        let value = node.data.borrow().value.clone();
        match value {
            NodeValue::Text(text) => escape_text(&text, out),
            NodeValue::SoftBreak => out.push('\n'),
            NodeValue::LineBreak => out.push_str("#linebreak()"),
            NodeValue::Code(code) => {
                let literal = code.literal.as_str();
                if backtick_run(literal) == 0 {
                    // Typst only treats a single backtick pair as inline raw delimiters;
                    // ` `` ` in Typst is always an empty raw element, never a 2-tick fence.
                    out.push('`');
                    out.push_str(literal);
                    out.push('`');
                } else {
                    out.push_str("#raw(");
                    typst_string(literal, out);
                    out.push_str(", block: false)");
                }
            }
            NodeValue::Emph(_) => {
                out.push('_');
                write_inlines(node.children(), assets, out);
                out.push('_');
            }
            NodeValue::Strong(_) => {
                out.push('*');
                write_inlines(node.children(), assets, out);
                out.push('*');
            }
            NodeValue::Strikethrough(_) => {
                out.push_str("#strike[");
                write_inlines(node.children(), assets, out);
                out.push(']');
            }
            NodeValue::Link(link) => {
                out.push_str("#link(");
                typst_string(&link.url, out);
                out.push_str(")[");
                write_inlines(node.children(), assets, out);
                out.push(']');
            }
            NodeValue::FootnoteReference(ref_node) => {
                out.push_str("#super[[");
                escape_text(&ref_node.name, out);
                out.push_str("]]");
            }
            NodeValue::Image(img) => {
                if let Some(vpath) = assets.get(&img.url) {
                    out.push_str("#image(");
                    typst_string(vpath, out);
                    out.push_str(", width: 100%)");
                } else {
                    write_inlines(node.children(), assets, out);
                }
            }
            NodeValue::HtmlInline(html) => escape_text(&html, out),
            _ => write_inlines(node.children(), assets, out),
        }
    }
}

/// The note's own text, escaped so it can only ever be text in the PDF: every ASCII
/// punctuation character rides behind a backslash — Typst's escape for exactly the
/// characters its markup would otherwise read — while letters, digits and every other
/// script's characters ride as themselves.
fn escape_text(text: &str, out: &mut String) {
    for ch in text.chars() {
        if ch.is_ascii_punctuation() {
            out.push('\\');
        }
        out.push(ch);
    }
}

/// A string as Typst string syntax, for the names and URLs the generated code hands Typst
/// as values rather than as markup.
fn typst_string(text: &str, out: &mut String) {
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One representative prose face for compile tests.
    const SERIF: &[u8] = include_bytes!("../../tabula/assets/fonts/SourceSerif4-Regular.ttf");

    /// Every construct converts: headings, lists including task lists,
    /// GFM tables, fenced code and links, over one representative note.
    #[test]
    fn every_construct_converts_to_typst() {
        let source = "\
# harbor lights

ships after dark keep their own weather.

- chart the pier
- warm the lantern

- [ ] chart the pier
- [x] warm the lantern

| port | notes |
|:-----|:-----:|
| pier | fog |

```
fn main() {}
```

[the tide](https://example.com/tide)
";
        let typst = typst_source(source);
        assert!(
            typst.starts_with("#set document(title: \"harbor lights\")\n"),
            "the derived title names the document"
        );
        assert!(typst.contains("= harbor lights\n"), "a heading converts");
        assert!(
            typst.contains("\nships after dark keep their own weather\\.\n"),
            "a paragraph converts, its punctuation escaped"
        );
        assert!(
            typst.contains("\n- chart the pier\n- warm the lantern\n"),
            "a plain list converts"
        );
        assert!(
            typst.contains(
                "- #box(square(size: 0.65em, stroke: 0.5pt, radius: 1.5pt)) chart the pier\n"
            ),
            "an unchecked task draws a hollow square"
        );
        assert!(
            typst.contains("- #box(square(size: 0.65em, stroke: 0.5pt, radius: 1.5pt, fill: luma(20))) warm the lantern\n"),
            "a checked task draws a filled square"
        );
        assert!(
            typst.contains("#table(\n  columns: 2,\n  align: (left, center),"),
            "the table converts with its column alignments"
        );
        assert!(
            typst.contains("table.header([port], [notes])"),
            "the header row carries the table's weight"
        );
        assert!(typst.contains("[pier], [fog]"), "the body cells convert");
        assert!(
            typst.contains("```\nfn main() {}\n```\n"),
            "a fenced code block converts"
        );
        assert!(
            typst.contains("#link(\"https://example.com/tide\")[the tide]"),
            "a link converts with its text"
        );
    }

    /// The note's own markup characters arrive as text, never as the PDF's markup: a
    /// heading-shaped line inside a paragraph stays a paragraph (comrak read the line as
    /// prose — its own emphasis included — before Typst ever sees it), and the source still
    /// compiles, the escapes holding.
    #[test]
    fn the_notes_own_markup_arrives_as_text() {
        let typst = typst_source("a #set text(size: 100pt) *lie*\n");
        assert!(
            typst.contains("\\#set text\\(size\\: 100pt\\)"),
            "the markup-shaped characters are escaped"
        );
        assert!(
            typst.contains("_lie_"),
            "what comrak read as emphasis converts as emphasis"
        );
        assert!(
            compile("a #set text(size: 100pt) *lie*\n", &[SERIF]).is_ok(),
            "the escaped source compiles — it was only ever text"
        );
    }

    /// Frontmatter is the document's title, not the PDF's content; the body alone converts.
    #[test]
    fn frontmatter_titles_the_document_and_leaves_the_body() {
        let source = "---\ntitle: harbor lights\nauthor: raz\n---\n\nships after dark.\n";
        let typst = typst_source(source);
        assert!(typst.contains("#set document(title: \"harbor lights\")"));
        assert!(
            !typst.contains("author"),
            "no other frontmatter key leaks into the PDF"
        );
        assert!(typst.contains("ships after dark\\."));
    }

    /// A fenced block whose code holds backticks keeps a fence that outlives them, and an
    /// inline code span holding its own backticks keeps a span that outlives them too.
    #[test]
    fn fences_outlive_the_backticks_their_own_code_holds() {
        let typst = typst_source("````\n```\n````\n");
        assert!(
            typst.contains("````\n```\n````\n"),
            "the block's fence outlives the code's run"
        );
        let inline_src = "a ``code with `tick`` b\n";
        let typst = typst_source(inline_src);
        assert!(
            typst.contains("a #raw(\"code with `tick\", block: false) b"),
            "inline spans containing backticks emit #raw(..., block: false): {typst}"
        );
        assert!(
            compile(inline_src, &[SERIF]).is_ok(),
            "inline code containing backticks compiles cleanly"
        );
    }

    /// An ordered list starting past one carries its start into the PDF, scoped to itself.
    #[test]
    fn an_ordered_list_keeps_its_start() {
        let typst = typst_source("3. three\n4. four\n");
        assert!(
            typst.contains("#[\n#set enum(start: 3)\n+ three\n+ four\n#set enum(start: 1)\n]\n"),
            "the enum carries its start and only its start"
        );
    }

    /// A nested list stays nested in the PDF, indented under the item that holds it.
    #[test]
    fn a_nested_list_stays_nested() {
        let typst = typst_source("- pier\n  - lanterns\n- quay\n");
        assert!(
            typst.contains("\n- pier\n  - lanterns\n- quay\n"),
            "the nested list indents under its item"
        );
    }

    /// A note with nothing in it compiles to a PDF all the same — a blank page, real bytes.
    #[test]
    fn an_empty_note_compiles() {
        assert!(compile("", &[SERIF]).is_ok());
    }

    /// A compile with no font to typeset with is a clean error, never a panic.
    #[test]
    fn a_compile_with_no_fonts_is_a_clean_error() {
        assert!(compile("", &[]).is_err());
    }
}
