# Features & Shortcuts

## Modes

- **Store mode** (`tabula`): opens behind the Unlock prompt (`$XDG_DATA_HOME/tabula/notes.db`). On first launch, enter your passphrase twice to create and seal the store. With `keyring = true` (default), the passphrase is stored in your OS Secret Service (`org.freedesktop.secrets`) for automatic unlock on future launches; `Ctrl+L` (or `tabula ctl lock`) evicts the keyring entry and returns to the Unlock prompt.
- **File mode** (`tabula <path>`): edits a `.md` file directly without touching the sealed store. Pressing `Ctrl+P`, `Ctrl+O`, or `Ctrl+N` offers a cancellable Unlock prompt to jump into Store mode.
- **Desktop IPC (`tabula ctl`)**: running Store-mode instances expose a user-private Unix socket (`$XDG_RUNTIME_DIR/tabula/ipc.sock`) for shell bars, launchers, panels, and idle hooks (`ipc = true` default). See [ipc.md](ipc.md).

## Inline-Render Markdown (CommonMark + GFM)

Every block renders formatted when inactive and reveals its raw Markdown source when the caret enters it:

- **Headings**: ATX (`#`–`######`) and Setext (`===` / `---`)
- **Inline styles**: `**bold**`, `__bold__`, `*italic*`, `_italic_`, `***bold italic***`, `~~strikethrough~~`, `` `inline code` ``, `[label](url)` + autolinks (`Ctrl+Click` to open), backslash escapes, and `[^footnote]` references
- **Lists**: nested bullet (`-`, `*`, `+`), ordered (`1.`, `1)`), and clickable task lists (`- [ ]` / `- [x]`)
- **Blockquotes**: single and nested (`>`, `>>`, …)
- **Tables**: GFM pipe tables with column alignment (`:---`, `:---:`, `---:`) and inline formatting inside cells
- **Code fences**: 150+ languages highlighted via `syntect` + `two-face` with language badges
- **Footnotes & rules**: `[^id]: ...` definitions and `---` / `***` / `___` thematic breaks

## Images

- **Add images** via:
  1. Clipboard paste (`Ctrl+V`) of image data or copied image files
  2. Drag & drop image files onto the window
  3. File picker (`Ctrl+Shift+I` or Palette `› insert image`)
- **Storage**: Store mode saves content-hashed assets inside the sealed SQLite database (`tabula-asset://<hash>.<ext>`); File mode writes to `<note_dir>/assets/<hash>.<ext>`. Both render inline and embed into PDF exports.

## Folds

- **Markers**: every heading with a section carries a faint `▾` in the gutter
- **Fold a section** (`Ctrl+.` or a click on `▾`): hides everything under the heading, up to the next heading of the same or a higher level; the marker turns `▸` and a faint block count appears at the column's edge. `Ctrl+.` on the heading or a click on `▸` opens it
- **Navigation**: arrow, word, block and document motions step over a folded section; a jump into one (Find, the Outline, undo) shows it while the caret is there
- **View state only**: the source, Markdown and PDF exports, and the undo history are untouched; folds last for the session and follow their heading through edits
- **On by default**: Palette `› toggle folding` turns it off (persisted as `folding` to `$XDG_CONFIG_HOME/tabula/config`): the markers go and every fold opens

## Overlays & Chrome

- **New Note** (`Ctrl+N`, Palette `› new note`, or All Notes `+ new`)
- **Palette** (`Ctrl+P`): fuzzy search over notes, `› new note`, `› insert image`, `› toggle glass`, `› toggle folding`, `› backup`, `› import markdown`, `› export all`, `› change passphrase`, `› lock`, and `! delete` (confirmed in place)
- **All Notes** (`Ctrl+O`): scrollable full-window table sorted by recency with live filter, tags, and dates
- **Find in Note** (`Ctrl+F`): floating top-right match bar with live highlights and `Enter` / `Shift+Enter` (`F3` / `Shift+F3`) navigation
- **Outline** (`Ctrl+Shift+O` or `Ctrl+B`): scrollable collapsible heading tree tracking the active section
- **Theme Picker** (`Ctrl+T`): `noctalia` (live desktop theme synced from host Noctalia palette files) plus `gruvbox`, `catppuccin-mocha`, `nord`, `tokyo-night`, `dracula`, `rose-pine`; press `G` in `Ctrl+T` (or run Palette `› toggle glass`) to switch between frosted Wayland glassmorphism (`70%` default ground / `6px` rounded edges) and solid opaque mode, and adjust translucency live with `Ctrl+[` / `Ctrl+]` (`35%`–`95%`, persisted as `glass_opacity` to `$XDG_CONFIG_HOME/tabula/config`)
- **Font Zoom** (`Ctrl+=` / `Ctrl++`, `Ctrl+-`, `Ctrl+0`): scales prose, code, and overlays (`0.7x`–`1.8x`, persisted)
- **Export** (`Ctrl+E`): verbatim `.md` or self-contained `.pdf`

## Keyboard Shortcuts

| Chord | Action |
| --- | --- |
| `Ctrl+N` | Create a new note |
| `Ctrl+P` | Open the Palette |
| `Ctrl+O` | Open All Notes |
| `Ctrl+F` | Find in current note (`F3` / `Shift+F3`) |
| `Ctrl+L` | Lock the sealed store |
| `Ctrl+Shift+O` / `Ctrl+B` | Toggle Outline pane |
| `Ctrl+.` | Fold or unfold the section under a heading |
| `Ctrl+Shift+I` | Insert image from disk |
| `Ctrl+T` | Pick theme or toggle glass (`G`) |
| `Ctrl+[` / `Ctrl+]` | Increase / decrease glass translucency |
| `Ctrl+E` | Export as Markdown or PDF |
| `Ctrl+=` / `Ctrl+-` / `Ctrl+0` | Zoom in / out / reset font size |
| `Tab` / `Shift+Tab` | Indent / outdent line or list |
| `PgUp` / `PgDn` | Page up / down (`+Shift` to select) |
| `Ctrl+S` | Save immediately (autosave runs every 500ms) |
| `Ctrl+Z` / `Ctrl+Y` | Undo / Redo (coalesced typing bursts) |
| `Ctrl+/` / `F1` | Toggle keymap overlay |
| `Ctrl+←` / `Ctrl+→` (`Alt+B` / `Alt+F`) | Move word by word (`+Shift` to select) |
| `Ctrl+↑` / `Ctrl+↓` | Jump block by block (`+Shift` to select) |
| `Ctrl+Home` / `Ctrl+End` | Jump to start or end of note (`+Shift` to select) |
| `Ctrl+W` / `Ctrl+Backspace` | Delete word left |
| `Ctrl+Delete` / `Alt+D` | Delete word right |
| `Ctrl+K` / `Ctrl+U` | Kill to line end / line start |
| `Ctrl+D` / `Ctrl+H` | Delete forward / backspace |
| `Esc` | Close active overlay or Outline pane |
