# Architecture

`tabula` is split into two crates so storage, cryptography, Markdown block splitting, and PDF generation stay UI-free and independently testable.

## Crate Split

- **`crates/tabula-core`** — Pure Rust core library:
  - **Blocks & Note metadata** (`blocks.rs`, `note.rs`): splits a Markdown source into `Block { content, tail }` spans that round-trip byte-for-byte (`merge_blocks`), extracts ATX/Setext headings, derives titles, and parses YAML frontmatter tags.
  - **Sealed SQLite Store** (`store.rs`, `seal.rs`): keeps all notes, FTS5 search indexes, and binary image assets (`assets` table) inside a single SQLite database file (`$XDG_DATA_HOME/tabula/notes.db`). The database lives decrypted only in an in-memory SQLite connection; every write serializes the database, verifies the on-disk file hash to prevent silent sync overwrites (writing a sealed `.conflict-<ts>.db` snapshot on external change), and seals it atomically using Argon2id key stretching + XChaCha20-Poly1305.
  - **IPC Protocol & Client** (`ipc.rs`): pure-Rust NDJSON protocol v1, user-private Unix socket helpers (`SO_PEERCRED` peer UID verification), and blocking `IpcClient` / `EventStream`.
  - **File mode** (`file_mode.rs`): passthrough editing of a standalone `.md` file on disk via atomic temp-file rename, leaving the SQLite store untouched.
  - **Exports** (`export.rs`, `pdf.rs`): exports verbatim Markdown or compiles a self-contained PDF using embedded Typst (`typst` + `typst-pdf`) and bundled fonts/in-memory image assets with zero external runtime tools or host filesystem access.

- **`crates/tabula`** — Chromeless Wayland desktop UI built with GPUI (`gpui-pre` / `gpui-pre-platform`):
  - **Editor model** (`model.rs`): pure-Rust buffer, cross-block selection, single 128-step undo/redo history, IME composition range, word/block/document motion, Emacs kill commands, and heading Folds (view state keyed by each heading's byte offset and carried through every edit and undo).
  - **Inline-render element** (`note_element.rs`): custom GPUI `Element` laying out Focus mode directly from source byte offsets. The block holding the caret renders raw Markdown source inside a framed card; all other blocks render formatted via `comrak` (CommonMark + GFM) with exact byte-level `source_map` hit-testing; a folded section lays out nothing, and every heading with a section gets a `▾`/`▸` gutter marker (plus a block count when folded).
  - **Syntax highlighting** (`syntax.rs`): stateful multi-line TextMate highlighting via `syntect` + `two-face` mapped onto Leaf's 7 authored syntax roles.
  - **Editor entity & overlays** (`editor.rs`): keybindings, mouse selection, clipboard/drag-and-drop/picker image insertion, 500ms debounced autosave, blinking caret, and overlays (Unlock prompt, Palette, All Notes, Outline, Theme picker, Export picker, Keymap).
  - **IPC Server, Keyring & CLI** (`ipc.rs`, `keyring.rs`, `ctl.rs`): GPUI-dispatched Unix socket server with live `IpcEventBus`, OS Secret Service integration via `oo7` (with `Ctrl+L` eviction), and `tabula ctl` CLI with cold keyring fallback.
  - **Config, Themes & Noctalia** (`config.rs`, `theme.rs`, `noctalia.rs`, `fonts.rs`): XDG config (`theme`, `font_scale`, `glass`, `glass_opacity`, `folding`, `keyring`, `ipc`), live Noctalia palette loader + file watcher (`umbriel/noctalia.toml`, `ghostty/themes/noctalia`, `noctalia/config.toml`, `noctalia/colors.json`), 6 authored static dark themes, Wayland `WindowBackgroundAppearance::Blurred` glass depth helpers (`6px` rounded edges), and bundled `Source Serif 4` + `JetBrains Mono` faces.

## PDF Export vs. Screen Rendering

Markdown export writes the stored source verbatim. PDF export compiles via embedded Typst so text remains selectable and searchable:

- **Shared**: prose text, headings, nested lists, task checkboxes, aligned tables, fenced code, links, footnotes, embedded fonts, and in-memory images.
- **Different by design**: PDF output uses A4 pagination, print ink on white paper, and Typst's print typography rather than the active dark UI theme.
