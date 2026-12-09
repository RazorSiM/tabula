//! File mode's IO (GLOSSARY: File mode): passthrough editing of a `.md` file given on the
//! command line. A file's whole bytes are the buffer — YAML frontmatter, body, trailing
//! newline, everything — read and written back byte for byte, so a version-control diff stays
//! clean (spec, "File mode"; user story 24). A save is atomic: the bytes land in a sibling
//! temporary first, then one rename replaces the file in place, so a reader never sees half a
//! note and a failed write leaves the old file whole. SQLite is never involved on this path.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Reads the `.md` file File mode opens: its whole source, byte for byte. A path that is
/// missing, unreadable or not UTF-8 is an error the caller surfaces — File mode never
/// fabricates a buffer for a file that would not read.
pub fn read_source(path: &Path) -> io::Result<String> {
    let bytes = fs::read(path)?;
    String::from_utf8(bytes).map_err(|_| io::Error::other(format!("{}: not UTF-8", path.display())))
}

/// Writes the buffer back to the file, atomically (spec, "File mode"): the bytes land in a
/// sibling temporary first, then one rename replaces the file in place — a reader (or a
/// version-control diff) never sees half a note, and a failed write leaves the old file whole.
pub fn save_source(path: &Path, source: &str) -> io::Result<()> {
    save_bytes(path, source.as_bytes())
}

/// Writes whole bytes back to the file, atomically — the same sibling-temp-then-rename a
/// source save performs, for bytes that are not the note's text (a compiled PDF export,
/// atomically via a sibling temp file. A reader never sees half a file, and a failed write leaves the old file whole.
pub fn save_bytes(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = sibling_temp(path);
    let written = (|| -> io::Result<()> {
        let mut file = fs::File::create(&tmp)?;
        io::Write::write_all(&mut file, bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, path)
    })();
    if written.is_err() {
        // The rename never happened or failed midway: whatever the temporary holds goes away,
        // and the note file itself is whatever it was.
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// The temporary a save writes before its rename: a sibling of the note file, so the rename
/// stays inside one directory (a cross-device rename is not atomic).
fn sibling_temp(path: &Path) -> PathBuf {
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let name = path.file_name().map_or_else(
        || "note.md".to_owned(),
        |n| n.to_string_lossy().into_owned(),
    );
    dir.join(format!(".{name}.tabula-save"))
}
