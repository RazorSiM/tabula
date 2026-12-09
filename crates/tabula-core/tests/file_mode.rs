//! File mode's IO (GLOSSARY) as a plain library (spec, "Testing Decisions" seam 2): a
//! `.md` file's source reads and writes back byte for byte — YAML frontmatter, odd keys,
//! trailing newline and all — a save replaces the file atomically without leaving a temporary
//! behind, and a missing path is an error, never a fabricated buffer.

use std::fs;
use std::io::ErrorKind;

use tabula_core::file_mode;
use tempfile::TempDir;

/// A note file's worth of source: frontmatter with keys the app never interprets, body
/// constructs, a trailing newline — the bytes a version-control diff must see unchanged.
const SOURCE: &str = "\
---
title: wax tablets
tags: [capture, wax]
author: raz
weather: fog on the water
---

# harbor lights

ships after dark keep their own weather.

```rust
fn main() {
    println!(\"harbor\");
}
```
";

/// A file's source reads back byte for byte, frontmatter and all.
#[test]
fn a_files_source_reads_back_byte_for_byte() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("note.md");
    fs::write(&path, SOURCE).unwrap();

    assert_eq!(file_mode::read_source(&path).unwrap(), SOURCE);
}

/// A save writes the buffer back byte for byte, replacing what the file held — and the
/// directory keeps exactly the one note file: no temporary is left behind.
#[test]
fn a_save_replaces_the_file_byte_for_byte_and_leaves_no_temporary() {
    let dir = TempDir::new().unwrap();
    let path = dir.path().join("note.md");
    fs::write(&path, "the old contents, about to be replaced\n").unwrap();

    file_mode::save_source(&path, SOURCE).unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        SOURCE,
        "the save replaced the file's bytes"
    );
    assert_eq!(
        fs::read_dir(dir.path()).unwrap().count(),
        1,
        "the directory holds only the note file — the temporary went away with the rename"
    );

    // And the replaced source still reads back whole.
    assert_eq!(file_mode::read_source(&path).unwrap(), SOURCE);
}

/// A failed save leaves the old file whole: writing into a directory that does not exist
/// errors, and nothing — neither the note file nor a temporary — appears at the destination.
#[test]
fn a_failed_save_leaves_the_old_file_whole() {
    let dir = TempDir::new().unwrap();
    let missing_parent = dir.path().join("no-such-dir").join("note.md");

    let err = file_mode::save_source(&missing_parent, SOURCE).unwrap_err();
    assert_eq!(
        err.kind(),
        ErrorKind::NotFound,
        "a missing parent directory errors"
    );
    assert!(
        !dir.path().join("no-such-dir").exists(),
        "nothing was created on the way"
    );
}

/// A missing path is an error the caller surfaces; File mode never opens a buffer for a file
/// that would not read.
#[test]
fn a_missing_path_is_an_error_never_a_buffer() {
    let dir = TempDir::new().unwrap();
    let missing = dir.path().join("no-such-note.md");

    let err = file_mode::read_source(&missing).unwrap_err();
    assert_eq!(err.kind(), ErrorKind::NotFound);
}
