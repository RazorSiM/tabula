# <img src="crates/tabula/assets/icons/tabula.svg" width="32" height="32" align="absmiddle" alt="" /> tabula

A chromeless, keyboard-first Wayland note taker written in Rust with [GPUI](https://www.gpui.rs/).
Notes render inline while you read and reveal raw Markdown only for the block holding your cursor, stored either in one passphrase-sealed SQLite database or in standalone `.md` files.

![Inline-render Markdown editor](docs/screenshots/editor.png)

## What it does

- **Inline-render Markdown**: CommonMark + GFM (headings, tables, strikethrough, task checkboxes, footnotes, inline images, and 150+ language syntax highlighting via `syntect` + `two-face`).
- **Single sealed store**: notes, FTS5 search indexes, and pasted/dropped images live in `$XDG_DATA_HOME/tabula/notes.db`, encrypted at rest with Argon2id + XChaCha20-Poly1305. Includes an advisory single-instance lock, sync-conflict snapshot protection, optional OS keyring auto-unlock (`org.freedesktop.secrets`, evicted on `Ctrl+L`), passphrase re-keying, orphaned asset GC, and bulk Markdown import/export.
- **Desktop IPC & CLI (`tabula ctl`)**: Store-mode instances expose a user-private Unix socket (`$XDG_RUNTIME_DIR/tabula/ipc.sock`) for bars, launchers, panels, and idle hooks, with a `tabula ctl` CLI (including cold keyring fallback and `events` streaming) plus a reference [Noctalia v5 plugin](plugins/noctalia/tabula/README.md).
- **File mode**: pass a path (`tabula path/to/note.md`) to edit a standalone Markdown file directly without opening the store.
- **Self-contained PDF export**: compiles notes and embedded images to PDF in-process via Typst using bundled `Source Serif 4` and `JetBrains Mono` fonts.
- **Themes & glass**: syncs with a live Noctalia desktop palette or switches between 6 built-in dark themes (Gruvbox, Catppuccin Mocha, Nord, Tokyo Night, Dracula, Rose Pine), with optional Wayland backdrop blur.

## Views

**Command & note palette (`Ctrl+P`)**

![Command and note palette](docs/screenshots/palette.png)

**All Notes (`Ctrl+O`)**

![All Notes table](docs/screenshots/all-notes.png)

**Outline (`Ctrl+B`) and Find in note (`Ctrl+F`)**

![Outline pane and Find bar](docs/screenshots/outline-find.png)

## Install & Run

### NixOS (flake)

Add `tabula` to your NixOS `flake.nix` inputs and install the default package (`x86_64-linux`, includes `tabula.desktop`):

```nix
{
  inputs.tabula.url = "github:RazorSiM/tabula";

  # In your system or Home Manager configuration:
  environment.systemPackages = [
    inputs.tabula.packages.${pkgs.stdenv.hostPlatform.system}.default
  ];
}
```

Or run/build directly from a checkout:

```sh
nix run
nix build
```

### Prebuilt binaries

Tagged releases publish `x86_64-linux` binaries, a tarball (with `tabula.desktop`), and `SHA256SUMS.txt` on GitHub Releases.

### From source (Cargo)

Requires `libxkbcommon-dev` (plus Wayland/Vulkan runtime libraries on the host) and `RUST_FONTCONFIG_DLOPEN=1`:

```sh
RUST_FONTCONFIG_DLOPEN=1 cargo build --release --locked -p tabula
RUST_FONTCONFIG_DLOPEN=1 cargo test --workspace --locked
```

CI checks formatting and lints all Rust workspace targets. Run the same checks locally with

```sh
cargo fmt --all -- --check
RUST_FONTCONFIG_DLOPEN=1 cargo clippy --workspace --all-targets --locked -- -D warnings
```

Use `cargo fmt --all` to apply formatting.

## Key shortcuts

| Chord | Action |
| --- | --- |
| `Ctrl+N` | New note |
| `Ctrl+P` | Palette (notes, commands, import/export, re-key, lock, delete) |
| `Ctrl+O` | All Notes |
| `Ctrl+F` | Find in note (`F3` / `Shift+F3` or `Enter` / `Shift+Enter`) |
| `Ctrl+Shift+O` / `Ctrl+B` | Toggle Outline pane |
| `Ctrl+.` | Fold or unfold the section under a heading |
| `Ctrl+Shift+I` | Insert image (or paste `Ctrl+V` / drag-and-drop) |
| `Ctrl+T` | Theme picker (`G` toggles glass) |
| `Ctrl+E` | Export Markdown or PDF |
| `Ctrl+L` | Lock sealed store |
| `Ctrl+/` or `F1` | Full keymap overlay |

See [docs/features.md](docs/features.md) for the complete list of shortcuts and editor behavior.

## Scope & disclosure

- **Targets `x86_64` Linux on Wayland only** (no X11, macOS, or Windows support; local-first with no built-in sync).
- **AI-assisted development**: this application was built with AI coding agents under human direction, review, and testing.

## Documentation

- [Architecture](docs/architecture.md)
- [Features & Shortcuts](docs/features.md)
- [Local IPC & Plugin Protocol](docs/ipc.md)
- [Noctalia v5 Plugin](plugins/noctalia/tabula/README.md)
- [Domain Glossary](GLOSSARY.md)
- [Security & Threat Model](SECURITY.md)

## License

Code is licensed under the [MIT License](LICENSE).
Bundled `Source Serif 4` and `JetBrains Mono` typefaces in [crates/tabula/assets/fonts/](crates/tabula/assets/fonts/) are licensed under the SIL Open Font License 1.1.
