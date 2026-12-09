//! File mode round-trip: Markdown bytes must survive the whole edit/save cycle
//! byte-for-byte without touching the sealed SQLite store.
//! trip — read into the editor's single source buffer, edited, saved back
//! through `tabula-core`'s atomic save — byte for byte, with no SQLite and
//! no temp residue.

use std::fs;

use tabula::model::EditorModel;
use tabula_core::file_mode::{read_source, save_source};

const FIXTURE: &str = "# Harbor lights\n\nThe café beside the harbor keeps its light on after dark. 🧭\n\n- [ ] Check the tide\n- [x] Mark the route\n\n```rust\nfn main() {\n    println!(\"harbor\");\n}\n```\n\nThe harbor is quiet again.\n";

#[test]
fn markdown_bytes_round_trip_through_file_mode() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("harbor.md");
    fs::write(&path, FIXTURE).expect("write fixture");

    // Read → model → edit → save.
    let source = read_source(&path).expect("read_source");
    assert_eq!(source, FIXTURE);

    let mut model = EditorModel::new(source);
    let tasks_start = model.spans()[2].content.start;
    model.set_caret(tasks_start);
    model.insert("done ");
    model.undo();
    assert_eq!(model.source, FIXTURE, "the edit unwound byte-exactly");
    model.redo();

    save_source(&path, &model.source).expect("save_source");

    // The file on disk is byte-identical to the model's buffer.
    let reread = read_source(&path).expect("re-read");
    assert_eq!(reread, model.source);
    assert_eq!(fs::read(&path).unwrap(), model.source.as_bytes());

    // Atomic save leaves no residue.
    let siblings: Vec<_> = fs::read_dir(dir.path())
        .expect("readdir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(
        siblings.iter().all(|name| name == "harbor.md"),
        "no temp file left: {siblings:?}"
    );
}

#[test]
fn file_mode_untouched_by_caret_and_block_switches() {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("harbor.md");
    fs::write(&path, FIXTURE).expect("write fixture");

    let source = read_source(&path).expect("read_source");
    let mut model = EditorModel::new(source);
    // Walk the caret across every block and back.
    for _ in 0..60 {
        model.right(false);
    }
    for _ in 0..60 {
        model.left(false);
    }
    assert_eq!(model.source, read_source(&path).unwrap());
    assert!(model.undo.is_empty());
}
