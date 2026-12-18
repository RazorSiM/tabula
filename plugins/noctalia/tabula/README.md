# Tabula Noctalia Plugin

Reference **Noctalia v5** (`plugin_api = 17`) plugin built on `tabula ctl`:

- **Bar widget** (`widget.luau`): shows lock/active-note status; left-click toggles the side panel, right-click locks Tabula (`tabula ctl lock`).
- **Launcher provider** (`launcher.luau`): `/tb` lists recent notes, `/tb <query>` runs FTS5 search, `/tb + <text>` quick-creates a note, and Enter focuses/opens the note in Tabula.
- **Side panel** (`panel.luau`): Focus/Launch, New Note, Lock, and clickable recent notes.
- **Control Center shortcut** (`shortcut.luau`): quick toggle to focus or launch Tabula.

## Install

Ensure `tabula` is on your `PATH`, then either register this directory as a dev plugin source:

```sh
noctalia msg plugins source add tabula path /path/to/tabula/plugins/noctalia
noctalia msg plugins enable tabula/tabula
```

Or symlink it into `$XDG_DATA_HOME/noctalia/plugins/tabula`:

```sh
ln -s /path/to/tabula/plugins/noctalia/tabula "${XDG_DATA_HOME:-$HOME/.local/share}/noctalia/plugins/tabula"
```
