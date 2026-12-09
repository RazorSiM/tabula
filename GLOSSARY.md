# tabula

A keyboard-first, focus-mode note taker built with GPUI: quick capture, one SQLite file, no dangling files.

## Language

**Note**:
A markdown document with optional YAML frontmatter, stored in the SQLite database — never a loose file on disk.
_Avoid_: page, document, file

**Focus mode**:
The chromeless, text-first state the app opens into once the store is unlocked: no sidebars, no menus, one status line, one fresh note.
_Avoid_: zen mode, distraction-free mode

**Status line**:
The single strip of permanent chrome in focus mode.
_Avoid_: toolbar, footer

**Palette**:
The fuzzy finder over old notes and the app's few commands; the primary way back into anything not on screen right now.
_Avoid_: search bar, command bar

**Command row**:
A Palette row that runs one of the app's verbs instead of opening a note; set in mono and marked with `›`.
_Avoid_: menu item, action

**Delete**:
The one destructive verb: a note removed from the store for good from the Palette, confirmed in place. Never automatic, and never offered on a File note.
_Avoid_: trash, archive, purge, expire

**File mode**:
Passthrough editing of a `.md` file given on the command line: saves go to that file, SQLite is untouched.
_Avoid_: external note, linked note

**File note**:
A note whose buffer is the file handed to File mode; it is saved back to that path and has no row in the store.
_Avoid_: external note, loose note

**Unlock prompt**:
The launch's first screen while the store is sealed: the one field that unseals it, or — on a first launch — chooses the passphrase it will be sealed with.
_Avoid_: login, password dialog, gate

**Ephemeral**:
How a note was *used* — captured quickly, probably never opened again — never a retention property. Notes are never deleted automatically.
_Avoid_: scratch TTL, auto-expiring, disposable

**Inline render**:
The editing model: every block renders formatted except the one holding the cursor, which shows its markdown source.
_Avoid_: WYSIWYG, live preview, split pane

**Outline**:
The heading tree of the open note, shown in a collapsible side pane.
_Avoid_: TOC, sidebar

**Fold**:
A heading's section — everything under it up to the next heading of the same or a higher level — hidden from Focus mode; the heading's gutter marker turns from `▾` to `▸`. View state only: the note's bytes, its exports and its history never change, and the caret is never hidden.
_Avoid_: collapse, toggle heading, outline

**All Notes**:
The browsable list of every note — recent first, fuzzy-filterable — the Palette's big brother, opened with `Ctrl+O`.
_Avoid_: library, archive

**Sealed store**:
The note database at rest — encrypted whole under the passphrase, unlocked once per launch. No readable byte of any note is ever on disk.
_Avoid_: encrypted database, vault, keychain
