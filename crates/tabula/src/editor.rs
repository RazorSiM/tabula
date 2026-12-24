//! The editor entity: GPUI input plumbing around the pure
//! [`EditorModel`](crate::model::EditorModel). One authoritative buffer,
//! one selection, one history — the model owns the rules, this file owns
//! the platform: actions, keymap, mouse, clipboard, IME (via
//! [`EntityInputHandler`], the seam Wayland's zwp_text_input_v3 drives)
//! and File-mode saves.

use std::collections::HashMap;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use comrak::nodes::NodeValue;
use comrak::{Arena, Options as ComrakOptions};
use gpui::{
    App, ClipboardEntry, ClipboardItem, Context, CursorStyle, EntityInputHandler, FocusHandle,
    Focusable, ImageFormat, KeyBinding, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent,
    PathPromptOptions, Pixels, Point, ScrollDelta, ScrollEvent, SharedString, Task, UTF16Selection,
    Window, actions, div, point, prelude::*, px,
};

use crate::config;
use crate::fonts;
use crate::hex_alpha;
use crate::model::{
    BlockKind, EditorModel, find_matches, offset_from_utf16, offset_to_utf16,
    parse_standalone_image, prev_word_boundary, word_range_at,
};
use crate::note_element::{CachedImage, NoteElement, NoteLayout};
use crate::overlays;
use crate::theme::{self, Roles, ThemeId, leaf};

/// The fixed keymap, listed verbatim by the keymap overlay.
pub const KEYMAP: &[(&str, &str)] = &[
    ("Ctrl+N", "create a new note"),
    ("Ctrl+P", "open the Palette"),
    ("Ctrl+O", "open the All Notes list"),
    ("Ctrl+F", "find in the current note (F3 / Shift+F3)"),
    ("Ctrl+L", "lock the sealed store"),
    ("Ctrl+Shift+O / Ctrl+B", "toggle the Outline pane"),
    ("Ctrl+.", "fold or unfold the section under a heading"),
    ("Ctrl+Shift+I", "insert an image from disk"),
    ("Ctrl+T", "pick theme or toggle glass (G)"),
    ("Ctrl+[ / Ctrl+]", "more / less glass translucency"),
    ("Ctrl+E", "export the note as markdown or PDF"),
    ("Ctrl++ / Ctrl- / Ctrl+0", "adjust or reset font size"),
    ("Tab / Shift+Tab", "indent / outdent line or list"),
    ("PgUp / PgDn", "page up / page down (+Shift to select)"),
    ("Ctrl+← / Ctrl+→", "move word by word (Alt+B / Alt+F)"),
    ("Ctrl+↑ / Ctrl+↓", "jump block by block"),
    ("Ctrl+Home / End", "jump to start or end of note"),
    (
        "Ctrl+W / Ctrl+K / Ctrl+U",
        "delete word / kill to line end or start",
    ),
    ("Ctrl+S", "save the note now"),
    ("Ctrl+Z / Ctrl+Y", "undo / redo the last edit"),
    ("Ctrl+/ / F1", "toggle this keymap"),
    ("Esc", "close the active overlay, find bar, or Outline pane"),
];

const AUTOSAVE_DEBOUNCE: Duration = Duration::from_millis(500);
const CARET_BLINK_INTERVAL: Duration = Duration::from_millis(530);
const NOCTALIA_POLL_INTERVAL: Duration = Duration::from_secs(2);
const PALETTE_LIMIT: usize = 8;
const ALL_NOTES_LIMIT: usize = 200;
pub(crate) const TABLE_FOLD_WIDTH: f32 = 640.0;
pub(crate) const NEW_COMMAND: &str = "new note";
pub(crate) const IMAGE_COMMAND: &str = "insert image";
pub(crate) const GLASS_COMMAND: &str = "toggle glass";
pub(crate) const FOLDING_COMMAND: &str = "toggle folding";
pub(crate) const BACKUP_COMMAND: &str = "backup";
pub(crate) const IMPORT_COMMAND: &str = "import markdown";
pub(crate) const EXPORT_ALL_COMMAND: &str = "export all";
pub(crate) const REKEY_COMMAND: &str = "change passphrase";
pub(crate) const LOCK_COMMAND: &str = "lock";
pub(crate) const DELETE_COMMAND: &str = "delete";

pub(crate) fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BufferMode {
    File(PathBuf),
    Store {
        note_id: Option<tabula_core::NoteId>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockRefusal {
    Empty,
    Wrong,
    Mismatch,
    Locked,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingSurface {
    FocusMode,
    Palette,
    AllNotes,
    NewNote,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportKind {
    Markdown,
    Pdf,
}

#[derive(Clone, Debug, PartialEq)]
pub struct AllNotesRow {
    pub id: tabula_core::NoteId,
    pub title: String,
    pub tags: String,
    pub updated_at: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct AllNotesState {
    pub query: String,
    pub rows: Vec<AllNotesRow>,
    pub total: usize,
    pub selected: usize,
    pub scroll_offset: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LockPrompt {
    pub choosing: bool,
    pub rekey: bool,
    pub first: String,
    pub again: Option<String>,
    pub refused: Option<LockRefusal>,
    pub cancellable: bool,
    pub then: PendingSurface,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PaletteHit {
    pub id: tabula_core::NoteId,
    pub title: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PaletteCommand {
    NewNote,
    InsertImage,
    ToggleGlass,
    ToggleFolding,
    Backup,
    ImportMarkdown,
    ExportAll,
    ChangePassphrase,
    Lock,
    Delete,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FindState {
    pub query: String,
    pub matches: Vec<Range<usize>>,
    pub current: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PaletteState {
    pub query: String,
    pub hits: Vec<PaletteHit>,
    pub commands: Vec<PaletteCommand>,
    pub create_query: bool,
    pub confirming_delete: bool,
    pub selected: usize,
    pub backup_notice: Option<String>,
}

impl PaletteState {
    pub fn has_command(&self, cmd: PaletteCommand) -> bool {
        self.commands.contains(&cmd)
    }

    fn command_count(&self) -> usize {
        self.commands.len()
    }

    pub(crate) fn total_rows(&self) -> usize {
        self.command_count() + self.hits.len() + self.create_query as usize
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Overlay {
    #[default]
    None,
    Keymap,
    ThemePicker {
        selected: usize,
    },
    Palette(PaletteState),
    AllNotes(AllNotesState),
    ExportPicker {
        selected: usize,
    },
    Find(FindState),
}

actions!(
    tabula_editor,
    [
        Left,
        Right,
        Up,
        Down,
        Home,
        End,
        SelectLeft,
        SelectRight,
        SelectUp,
        SelectDown,
        SelectHome,
        SelectEnd,
        WordLeft,
        WordRight,
        SelectWordLeft,
        SelectWordRight,
        BlockUp,
        BlockDown,
        SelectBlockUp,
        SelectBlockDown,
        DocStart,
        DocEnd,
        SelectDocStart,
        SelectDocEnd,
        DeleteWordLeft,
        DeleteWordRight,
        KillToLineEnd,
        KillToLineStart,
        SelectAll,
        Backspace,
        Delete,
        Enter,
        Copy,
        Cut,
        Paste,
        Undo,
        Redo,
        Save,
        Newline,
        Indent,
        Outdent,
        PageUp,
        PageDown,
        SelectPageUp,
        SelectPageDown,
        ToggleFind,
        FindNext,
        FindPrev,
        LockStore,
        NewNote,
        InsertImage,
        ToggleKeymap,
        ToggleThemePicker,
        TogglePalette,
        ToggleAllNotes,
        ToggleOutline,
        ToggleFold,
        ToggleExport,
        ZoomIn,
        ZoomOut,
        ZoomReset,
        GlassMore,
        GlassLess,
        Escape
    ]
);

/// The editor: model plus focus, layout cache, scroll, theme, overlays, store and File-mode state.
pub struct Editor {
    pub model: EditorModel,
    pub focus_handle: FocusHandle,
    pub buffer: BufferMode,
    pub store_path: Option<PathBuf>,
    pub store: Option<tabula_core::Store>,
    pub lock: Option<LockPrompt>,
    pub dirty: bool,
    pub sync_conflicted: bool,
    /// The note layout from the last paint — content coordinates. All mouse
    /// mapping, vertical motion and tests run on it.
    pub last_layout: Option<Rc<NoteLayout>>,
    pub last_bounds: Option<gpui::Bounds<Pixels>>,
    pub scroll_y: Pixels,
    pub reveal_caret: bool,
    pub caret_visible: bool,
    is_selecting: bool,
    /// The window title, derived once per edit.
    pub title: SharedString,
    pub theme: ThemeId,
    pub glass: bool,
    pub glass_opacity: f32,
    /// Whether headings fold (GLOSSARY: Fold); off, `Ctrl+.` does nothing and no fold is kept.
    pub folding: bool,
    pub noctalia: Option<crate::noctalia::NoctaliaPalette>,
    pub font_scale: f32,
    pub config_path: Option<PathBuf>,
    pub keyring_enabled: bool,
    pub ipc_enabled: bool,
    pub ipc_events: Option<crate::ipc::IpcEventBus>,
    pub ipc_server: Option<std::sync::Arc<crate::ipc::IpcServer>>,
    pub overlay: Overlay,
    pub outline_open: bool,
    pub status_echo: Option<(String, String)>,
    pub last_window_width: Pixels,
    pub last_window_height: Pixels,
    pub(crate) image_cache: HashMap<String, CachedImage>,
    autosave_task: Option<Task<()>>,
    blink_task: Option<Task<()>>,
    noctalia_watch_task: Option<Task<()>>,
}

impl Editor {
    #[allow(clippy::too_many_arguments)]
    fn build(
        source: String,
        buffer: BufferMode,
        store_path: Option<PathBuf>,
        store: Option<tabula_core::Store>,
        lock: Option<LockPrompt>,
        cfg: config::AppConfig,
        noctalia: Option<crate::noctalia::NoctaliaPalette>,
        config_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let model = EditorModel::new(source);
        let title = Self::derive_title(&model);
        Self {
            model,
            focus_handle: cx.focus_handle(),
            buffer,
            store_path,
            store,
            lock,
            dirty: false,
            sync_conflicted: false,
            last_layout: None,
            last_bounds: None,
            scroll_y: px(0.),
            reveal_caret: true,
            caret_visible: true,
            is_selecting: false,
            title,
            theme: cfg.theme,
            glass: cfg.glass,
            glass_opacity: cfg.glass_opacity,
            folding: cfg.folding,
            noctalia,
            font_scale: cfg.font_scale,
            config_path,
            keyring_enabled: cfg.keyring,
            ipc_enabled: cfg.ipc,
            ipc_events: None,
            ipc_server: None,
            overlay: Overlay::None,
            outline_open: false,
            status_echo: None,
            last_window_width: px(1440.),
            last_window_height: px(1080.),
            image_cache: HashMap::new(),
            autosave_task: None,
            blink_task: None,
            noctalia_watch_task: None,
        }
    }

    pub fn new(source: impl Into<String>, path: Option<PathBuf>, cx: &mut Context<Self>) -> Self {
        Self::with_theme(source, path, ThemeId::default(), None, cx)
    }

    pub fn with_theme(
        source: impl Into<String>,
        path: Option<PathBuf>,
        theme: ThemeId,
        config_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let (buffer, store) = match path {
            Some(p) => (BufferMode::File(p), None),
            None => (
                BufferMode::Store { note_id: None },
                tabula_core::Store::ephemeral().ok(),
            ),
        };
        let cfg = config::AppConfig {
            theme,
            keyring: false,
            ipc: false,
            ..config::AppConfig::default()
        };
        let mut editor = Self::build(
            source.into(),
            buffer,
            None,
            store,
            None,
            cfg,
            None,
            config_path,
            cx,
        );
        editor.sync_images(cx);
        editor.reset_caret_blink(cx);
        editor
    }

    /// App entry point constructor: opens File mode unlocked or Store mode
    /// behind the Leaf Unlock prompt.
    pub fn open_app(
        file_arg: Option<(String, PathBuf)>,
        store_path: Option<PathBuf>,
        theme: ThemeId,
        config_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::open_app_with_config(
            file_arg,
            store_path,
            config::AppConfig {
                theme,
                ..config::AppConfig::default()
            },
            config_path,
            cx,
        )
    }

    pub fn open_app_with_config(
        file_arg: Option<(String, PathBuf)>,
        store_path: Option<PathBuf>,
        cfg: config::AppConfig,
        config_path: Option<PathBuf>,
        cx: &mut Context<Self>,
    ) -> Self {
        let noctalia = crate::noctalia::load_noctalia();
        let (source, buffer, store, lock, status_echo) = match file_arg {
            Some((source, path)) => (source, BufferMode::File(path), None, None, None),
            None => {
                let sealed = store_path
                    .as_deref()
                    .is_some_and(tabula_core::Store::sealed);
                let mut unlocked_store = None;
                let mut lock_refused = None;
                let mut keyring_echo = None;
                if sealed
                    && cfg.keyring
                    && let Some(path) = store_path.as_deref()
                    && let Some(passphrase) = crate::keyring::load_passphrase(path)
                {
                    match tabula_core::Store::open(path, &passphrase) {
                        Ok(s) => unlocked_store = Some(s),
                        Err(tabula_core::StoreError::WrongPassphrase) => {
                            lock_refused = Some(LockRefusal::Wrong);
                            keyring_echo = Some((
                                "keyring".to_owned(),
                                "stored passphrase no longer matches".to_owned(),
                            ));
                        }
                        Err(tabula_core::StoreError::Locked) => {
                            lock_refused = Some(LockRefusal::Locked);
                        }
                        Err(_) => {}
                    }
                }
                let lock = if unlocked_store.is_some() {
                    None
                } else {
                    Some(LockPrompt {
                        choosing: !sealed,
                        rekey: false,
                        first: String::new(),
                        again: None,
                        refused: lock_refused,
                        cancellable: false,
                        then: PendingSurface::FocusMode,
                    })
                };
                (
                    String::new(),
                    BufferMode::Store { note_id: None },
                    unlocked_store,
                    lock,
                    keyring_echo,
                )
            }
        };
        let mut editor = Self::build(
            source,
            buffer,
            store_path,
            store,
            lock,
            cfg,
            noctalia,
            config_path,
            cx,
        );
        editor.status_echo = status_echo;
        editor.sync_images(cx);
        editor.reset_caret_blink(cx);
        editor.start_noctalia_watcher(cx);
        editor
    }

    pub(crate) fn emit_ipc_event(&self, event: &str, data: serde_json::Value) {
        if let Some(bus) = &self.ipc_events {
            bus.emit(event, data);
        }
    }

    pub(crate) fn emit_appearance_changed(&self) {
        self.emit_ipc_event(
            "ui.appearance_changed",
            serde_json::json!({
                "theme": self.theme.name(),
                "glass": self.glass,
                "glass_opacity": self.glass_opacity,
            }),
        );
    }

    pub fn active_roles(&self) -> Roles {
        if self.theme == ThemeId::Noctalia
            && let Some(n) = &self.noctalia
        {
            return n.roles;
        }
        self.theme.roles()
    }

    fn start_noctalia_watcher(&mut self, cx: &mut Context<Self>) {
        let mut last_fp = crate::noctalia::fingerprint_default();
        self.noctalia_watch_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(NOCTALIA_POLL_INTERVAL).await;
                let fp = crate::noctalia::fingerprint_default();
                if fp != last_fp {
                    last_fp = fp;
                    let reloaded = crate::noctalia::load_noctalia();
                    let ok = this.update(cx, |editor, cx| {
                        if editor.noctalia != reloaded {
                            editor.noctalia = reloaded;
                            cx.notify();
                        }
                    });
                    if ok.is_err() {
                        break;
                    }
                } else if this.upgrade().is_none() {
                    break;
                }
            }
        }));
    }

    pub fn reset_caret_blink(&mut self, cx: &mut Context<Self>) {
        self.caret_visible = true;
        self.blink_task = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(CARET_BLINK_INTERVAL).await;
                let ok = this.update(cx, |editor, cx| {
                    editor.caret_visible = !editor.caret_visible;
                    cx.notify();
                });
                if ok.is_err() {
                    break;
                }
            }
        }));
    }

    pub fn file_path(&self) -> Option<&Path> {
        match &self.buffer {
            BufferMode::File(p) => Some(p.as_path()),
            BufferMode::Store { .. } => None,
        }
    }

    pub(crate) fn derive_title(model: &EditorModel) -> SharedString {
        let title = tabula_core::derive_title(&model.source);
        if title.is_empty() {
            "untitled".into()
        } else {
            title.into()
        }
    }

    // ---- Geometry helpers (window ↔ source offsets, via the layout). ----

    /// A point in *window* coordinates for a source byte offset — the
    /// caret's position. Exposed for tests and `bounds_for_range`.
    pub fn point_for_offset(&self, offset: usize) -> Option<Point<Pixels>> {
        let layout = self.last_layout.as_ref()?;
        let bounds = self.last_bounds?;
        let local = layout.point_for_offset(offset)?;
        Some(point(
            bounds.origin.x + local.x,
            bounds.origin.y + local.y - self.scroll_y,
        ))
    }

    /// A source byte offset for a point in *window* coordinates — what
    /// every mouse handler runs on.
    pub fn index_for_point(&self, position: Point<Pixels>) -> Option<usize> {
        let layout = self.last_layout.as_ref()?;
        let bounds = self.last_bounds?;
        let local = point(
            position.x - bounds.origin.x,
            position.y - bounds.origin.y + self.scroll_y,
        );
        layout.index_for_point(&self.model, local)
    }

    /// The source offset under the caret, moved one visual row up/down.
    fn vertical_target(&self, down: bool) -> Option<usize> {
        let layout = self.last_layout.as_ref()?;
        layout.vertical_target(&self.model, down)
    }

    fn is_modal_active(&self) -> bool {
        self.lock.is_some() || self.overlay != Overlay::None
    }

    fn open_unlock_prompt(
        &mut self,
        cancellable: bool,
        then: PendingSurface,
        cx: &mut Context<Self>,
    ) {
        let choosing = !self
            .store_path
            .as_deref()
            .is_some_and(tabula_core::Store::sealed);
        self.lock = Some(LockPrompt {
            choosing,
            rekey: false,
            first: String::new(),
            again: None,
            refused: None,
            cancellable,
            then,
        });
        self.reset_caret_blink(cx);
        cx.notify();
    }

    pub(crate) fn load_buffer(
        &mut self,
        source: String,
        buffer: BufferMode,
        dirty: bool,
        caret_at_end: bool,
        cx: &mut Context<Self>,
    ) {
        self.autosave_task = None;
        let mut model = EditorModel::new(source);
        if caret_at_end {
            model.set_caret(model.source.len());
        }
        self.model = model;
        self.buffer = buffer;
        self.dirty = dirty;
        self.sync_conflicted = false;
        self.title = Self::derive_title(&self.model);
        self.scroll_y = px(0.);
        self.reveal_caret = true;
        self.status_echo = None;
        self.overlay = Overlay::None;
        if self.dirty {
            self.schedule_autosave(cx);
        }
        if let BufferMode::Store { note_id: Some(id) } = self.buffer {
            self.emit_ipc_event(
                "note.opened",
                serde_json::json!({ "id": id, "title": self.title.to_string() }),
            );
        }
        self.sync_images(cx);
        self.reset_caret_blink(cx);
        cx.notify();
    }

    /// Replaces the active buffer's text in place (preserving undo history, scroll, and
    /// overlays, without emitting `note.opened`).
    pub(crate) fn replace_buffer_in_place(
        &mut self,
        updated: String,
        caret: usize,
        cx: &mut Context<Self>,
    ) {
        self.autosave_task = None;
        self.model.replace_all(&updated, caret);
        self.dirty = false;
        self.sync_conflicted = false;
        self.title = Self::derive_title(&self.model);
        self.reveal_caret = true;
        self.sync_images(cx);
        self.reset_caret_blink(cx);
        cx.notify();
    }

    // ---- Actions (the keymap targets). ----

    fn left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if !self.model.has_selection() {
            self.model.left(false);
        } else {
            let start = self.model.selection().start;
            self.model.set_caret(start);
        }
        self.after_selection_change(window, cx);
    }

    fn right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if !self.model.has_selection() {
            self.model.right(false);
        } else {
            let end = self.model.selection().end;
            self.model.set_caret(end);
        }
        self.after_selection_change(window, cx);
    }

    fn up(&mut self, _: &Up, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        match &mut self.overlay {
            Overlay::ThemePicker { selected } => {
                let n = theme::ALL.len();
                *selected = (*selected + n - 1) % n;
                cx.notify();
                return;
            }
            Overlay::Palette(p) => {
                p.confirming_delete = false;
                let n = p.total_rows();
                if n > 0 {
                    p.selected = (p.selected + n - 1) % n;
                }
                cx.notify();
                return;
            }
            Overlay::AllNotes(a) => {
                let n = a.rows.len();
                if n > 0 {
                    a.selected = (a.selected + n - 1) % n;
                    self.sync_all_notes_scroll();
                }
                cx.notify();
                return;
            }
            Overlay::Find(_) => {
                self.step_find(false, window, cx);
                return;
            }
            Overlay::ExportPicker { selected } => {
                *selected = (*selected + 1) % 2;
                cx.notify();
                return;
            }
            Overlay::Keymap => return,
            Overlay::None => {}
        }
        if let Some(target) = self.vertical_target(false) {
            self.model.set_caret(target);
            self.after_selection_change(window, cx);
        }
    }

    fn down(&mut self, _: &Down, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        match &mut self.overlay {
            Overlay::ThemePicker { selected } => {
                *selected = (*selected + 1) % theme::ALL.len();
                cx.notify();
                return;
            }
            Overlay::Palette(p) => {
                p.confirming_delete = false;
                let n = p.total_rows();
                if n > 0 {
                    p.selected = (p.selected + 1) % n;
                }
                cx.notify();
                return;
            }
            Overlay::AllNotes(a) => {
                let n = a.rows.len();
                if n > 0 {
                    a.selected = (a.selected + 1) % n;
                    self.sync_all_notes_scroll();
                }
                cx.notify();
                return;
            }
            Overlay::Find(_) => {
                self.step_find(true, window, cx);
                return;
            }
            Overlay::ExportPicker { selected } => {
                *selected = (*selected + 1) % 2;
                cx.notify();
                return;
            }
            Overlay::Keymap => return,
            Overlay::None => {}
        }
        if let Some(target) = self.vertical_target(true) {
            self.model.set_caret(target);
            self.after_selection_change(window, cx);
        }
    }

    fn home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        self.model.move_home(false);
        self.after_selection_change(window, cx);
    }

    fn end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        self.model.move_end(false);
        self.after_selection_change(window, cx);
    }

    fn select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        self.model.left(true);
        self.after_selection_change(window, cx);
    }

    fn select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        self.model.right(true);
        self.after_selection_change(window, cx);
    }

    fn select_up(&mut self, _: &SelectUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if let Some(target) = self.vertical_target(false) {
            self.model.extend_selection(target);
            self.after_selection_change(window, cx);
        }
    }

    fn select_down(&mut self, _: &SelectDown, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if let Some(target) = self.vertical_target(true) {
            self.model.extend_selection(target);
            self.after_selection_change(window, cx);
        }
    }

    fn select_home(&mut self, _: &SelectHome, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        self.model.move_home(true);
        self.after_selection_change(window, cx);
    }

    fn select_end(&mut self, _: &SelectEnd, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        self.model.move_end(true);
        self.after_selection_change(window, cx);
    }

    fn word_left(&mut self, _: &WordLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_word_left(false);
        self.after_selection_change(window, cx);
    }

    fn word_right(&mut self, _: &WordRight, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_word_right(false);
        self.after_selection_change(window, cx);
    }

    fn select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_word_left(true);
        self.after_selection_change(window, cx);
    }

    fn select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_word_right(true);
        self.after_selection_change(window, cx);
    }

    fn block_up(&mut self, _: &BlockUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_block_up(false);
        self.after_selection_change(window, cx);
    }

    fn block_down(&mut self, _: &BlockDown, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_block_down(false);
        self.after_selection_change(window, cx);
    }

    fn select_block_up(&mut self, _: &SelectBlockUp, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_block_up(true);
        self.after_selection_change(window, cx);
    }

    fn select_block_down(
        &mut self,
        _: &SelectBlockDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_block_down(true);
        self.after_selection_change(window, cx);
    }

    fn doc_start(&mut self, _: &DocStart, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_doc_start(false);
        self.after_selection_change(window, cx);
    }

    fn doc_end(&mut self, _: &DocEnd, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_doc_end(false);
        self.after_selection_change(window, cx);
    }

    fn select_doc_start(
        &mut self,
        _: &SelectDocStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_doc_start(true);
        self.after_selection_change(window, cx);
    }

    fn select_doc_end(&mut self, _: &SelectDocEnd, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        self.model.move_doc_end(true);
        self.after_selection_change(window, cx);
    }

    fn delete_word_left(
        &mut self,
        _: &DeleteWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(lock) = &mut self.lock {
            lock.refused = None;
            let buf = lock.again.as_mut().unwrap_or(&mut lock.first);
            let cut = prev_word_boundary(buf, buf.len());
            buf.truncate(cut);
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::Palette(p) = &mut self.overlay {
            let cut = prev_word_boundary(&p.query, p.query.len());
            p.query.truncate(cut);
            p.backup_notice = None;
            self.refresh_palette();
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::AllNotes(a) = &mut self.overlay {
            let cut = prev_word_boundary(&a.query, a.query.len());
            a.query.truncate(cut);
            self.refresh_all_notes();
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::Find(f) = &mut self.overlay {
            let cut = prev_word_boundary(&f.query, f.query.len());
            f.query.truncate(cut);
            self.update_find_matches(window, cx);
            return;
        }
        if self.overlay != Overlay::None {
            return;
        }
        if self.model.delete_word_left() {
            self.after_edit(window, cx);
        }
    }

    fn delete_word_right(
        &mut self,
        _: &DeleteWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal_active() {
            return;
        }
        if self.model.delete_word_right() {
            self.after_edit(window, cx);
        }
    }

    fn kill_to_line_end(&mut self, _: &KillToLineEnd, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if self.model.kill_to_line_end() {
            self.after_edit(window, cx);
        }
    }

    fn kill_to_line_start(
        &mut self,
        _: &KillToLineStart,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(lock) = &mut self.lock {
            lock.refused = None;
            let buf = lock.again.as_mut().unwrap_or(&mut lock.first);
            buf.clear();
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::Palette(p) = &mut self.overlay {
            p.query.clear();
            p.backup_notice = None;
            self.refresh_palette();
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::AllNotes(a) = &mut self.overlay {
            a.query.clear();
            self.refresh_all_notes();
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::Find(f) = &mut self.overlay {
            f.query.clear();
            self.update_find_matches(window, cx);
            return;
        }
        if self.overlay != Overlay::None {
            return;
        }
        if self.model.kill_to_line_start() {
            self.after_edit(window, cx);
        }
    }

    fn select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        self.model.set_caret(0);
        self.model.extend_selection(self.model.source.len());
        self.after_selection_change(window, cx);
    }

    fn backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(lock) = &mut self.lock {
            lock.refused = None;
            if let Some(again) = &mut lock.again {
                again.pop();
            } else {
                lock.first.pop();
            }
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::Palette(p) = &mut self.overlay {
            if p.confirming_delete {
                p.confirming_delete = false;
                cx.notify();
                return;
            }
            p.query.pop();
            p.backup_notice = None;
            self.refresh_palette();
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::AllNotes(a) = &mut self.overlay {
            a.query.pop();
            self.refresh_all_notes();
            self.reset_caret_blink(cx);
            cx.notify();
            return;
        }
        if let Overlay::Find(f) = &mut self.overlay {
            f.query.pop();
            self.update_find_matches(window, cx);
            return;
        }
        if self.overlay != Overlay::None {
            return;
        }
        if self.model.backspace() {
            self.after_edit(window, cx);
        }
    }

    fn delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if self.model.delete_forward() {
            self.after_edit(window, cx);
        }
    }

    fn enter(&mut self, _: &Enter, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            self.submit_passphrase(cx);
            return;
        }
        match &self.overlay {
            Overlay::ThemePicker { selected } => {
                if let Some(&id) = theme::ALL.get(*selected) {
                    self.apply_theme(id, cx);
                }
                return;
            }
            Overlay::Palette(p) => {
                let row = p.selected;
                self.activate_palette_row(row, window, cx);
                return;
            }
            Overlay::AllNotes(a) => {
                let row = a.selected;
                self.open_all_notes_row(row, cx);
                return;
            }
            Overlay::ExportPicker { selected } => {
                let kind = if *selected == 0 {
                    ExportKind::Markdown
                } else {
                    ExportKind::Pdf
                };
                self.trigger_export(kind, cx);
                return;
            }
            Overlay::Find(_) => {
                self.step_find(true, window, cx);
                return;
            }
            Overlay::Keymap => return,
            Overlay::None => {}
        }
        self.model.enter();
        self.after_edit(window, cx);
    }

    /// Shift-Enter: a plain newline wherever the caret is (or step-prev inside Find).
    fn newline(&mut self, _: &Newline, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, Overlay::Find(_)) {
            self.step_find(false, window, cx);
            return;
        }
        if self.is_modal_active() {
            return;
        }
        self.model.insert("\n");
        self.after_edit(window, cx);
    }

    fn indent(&mut self, _: &Indent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if self.model.indent_lines() {
            self.after_edit(window, cx);
        }
    }

    fn outdent(&mut self, _: &Outdent, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if self.model.outdent_lines() {
            self.after_edit(window, cx);
        }
    }

    fn page_move(&mut self, down: bool, extend: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        if let Overlay::AllNotes(a) = &mut self.overlay {
            if !extend && !a.rows.is_empty() {
                let page =
                    overlays::all_notes_visible_rows(self.last_window_height, self.font_scale);
                if down {
                    a.selected = (a.selected + page).min(a.rows.len() - 1);
                } else {
                    a.selected = a.selected.saturating_sub(page);
                }
                self.sync_all_notes_scroll();
                cx.notify();
            }
            return;
        }
        if self.overlay != Overlay::None {
            return;
        }
        let Some(layout) = self.last_layout.as_ref() else {
            return;
        };
        let Some(caret_pt) = layout.point_for_offset(self.model.caret) else {
            return;
        };
        let step = (self.viewport_height() - px(leaf::BODY_SIZE * leaf::BODY_LINE_HEIGHT * 2.))
            .max(px(120.));
        let target_y = if down {
            caret_pt.y + step
        } else {
            (caret_pt.y - step).max(px(0.))
        };
        let Some(offset) = layout.index_for_point(&self.model, point(caret_pt.x, target_y)) else {
            return;
        };
        if extend {
            self.model.extend_selection(offset);
        } else {
            self.model.set_caret(offset);
        }
        self.after_selection_change(window, cx);
    }

    fn page_up(&mut self, _: &PageUp, window: &mut Window, cx: &mut Context<Self>) {
        self.page_move(false, false, window, cx);
    }

    fn page_down(&mut self, _: &PageDown, window: &mut Window, cx: &mut Context<Self>) {
        self.page_move(true, false, window, cx);
    }

    fn select_page_up(&mut self, _: &SelectPageUp, window: &mut Window, cx: &mut Context<Self>) {
        self.page_move(false, true, window, cx);
    }

    fn select_page_down(
        &mut self,
        _: &SelectPageDown,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.page_move(true, true, window, cx);
    }

    fn toggle_find(&mut self, _: &ToggleFind, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        if matches!(self.overlay, Overlay::Find(_)) {
            self.overlay = Overlay::None;
            cx.notify();
            return;
        }
        let initial_query = if self.model.has_selection() {
            let sel = self.model.selected_text();
            if sel.contains('\n') {
                String::new()
            } else {
                sel
            }
        } else {
            String::new()
        };
        self.overlay = Overlay::Find(FindState {
            query: initial_query,
            matches: Vec::new(),
            current: 0,
        });
        self.update_find_matches(window, cx);
    }

    fn find_next(&mut self, _: &FindNext, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, Overlay::Find(_)) {
            self.step_find(true, window, cx);
        }
    }

    fn find_prev(&mut self, _: &FindPrev, window: &mut Window, cx: &mut Context<Self>) {
        if matches!(self.overlay, Overlay::Find(_)) {
            self.step_find(false, window, cx);
        }
    }

    fn update_find_matches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let target = {
            let Overlay::Find(f) = &mut self.overlay else {
                return;
            };
            f.matches = find_matches(&self.model.source, &f.query);
            if f.matches.is_empty() {
                f.current = 0;
                None
            } else {
                let idx = f
                    .matches
                    .iter()
                    .position(|r| r.start >= self.model.caret)
                    .unwrap_or(0);
                f.current = idx;
                Some(f.matches[idx].start)
            }
        };
        if let Some(offset) = target {
            self.model.set_caret(offset);
            self.after_selection_change(window, cx);
        } else {
            self.reset_caret_blink(cx);
            cx.notify();
        }
    }

    pub(crate) fn step_find(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let target = {
            let Overlay::Find(f) = &mut self.overlay else {
                return;
            };
            if f.matches.is_empty() {
                None
            } else {
                let n = f.matches.len();
                f.current = if forward {
                    (f.current + 1) % n
                } else {
                    (f.current + n - 1) % n
                };
                Some(f.matches[f.current].start)
            }
        };
        if let Some(offset) = target {
            self.model.set_caret(offset);
            self.after_selection_change(window, cx);
        }
    }

    fn lock_store_action(&mut self, _: &LockStore, _window: &mut Window, cx: &mut Context<Self>) {
        self.lock_store(cx);
    }

    pub fn lock_store(&mut self, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.store.is_none() || self.store_path.is_none() {
            return;
        }
        self.flush_and_gc();
        self.autosave_task = None;
        self.image_cache.clear();
        self.store = None;
        if self.keyring_enabled
            && let Some(path) = self.store_path.clone()
        {
            cx.background_executor()
                .spawn(async move {
                    let _ = crate::keyring::evict_passphrase(&path);
                })
                .detach();
        }
        self.model = EditorModel::new("");
        self.buffer = BufferMode::Store { note_id: None };
        self.dirty = false;
        self.sync_conflicted = false;
        self.title = Self::derive_title(&self.model);
        self.scroll_y = px(0.);
        self.status_echo = None;
        self.overlay = Overlay::None;
        self.outline_open = false;
        self.emit_ipc_event("store.locked", serde_json::json!({}));
        self.open_unlock_prompt(false, PendingSurface::FocusMode, cx);
    }

    /// Synchronous lock variant used by IPC `store.lock` so locked-keyring eviction
    /// failures are surfaced cleanly to the caller.
    pub fn lock_store_sync(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        if self.lock.is_some() || self.store.is_none() || self.store_path.is_none() {
            return Ok(());
        }
        self.flush_and_gc();
        self.autosave_task = None;
        self.image_cache.clear();
        self.store = None;
        let evict_res = if self.keyring_enabled
            && let Some(path) = self.store_path.as_deref()
        {
            crate::keyring::evict_passphrase(path)
        } else {
            Ok(())
        };
        self.model = EditorModel::new("");
        self.buffer = BufferMode::Store { note_id: None };
        self.dirty = false;
        self.sync_conflicted = false;
        self.title = Self::derive_title(&self.model);
        self.scroll_y = px(0.);
        self.status_echo = None;
        self.overlay = Overlay::None;
        self.outline_open = false;
        self.emit_ipc_event("store.locked", serde_json::json!({}));
        self.open_unlock_prompt(false, PendingSurface::FocusMode, cx);
        evict_res
    }

    fn start_rekey(&mut self, cx: &mut Context<Self>) {
        if self.lock.is_some() || !self.store.as_ref().is_some_and(|s| s.path().is_some()) {
            return;
        }
        let _ = self.flush();
        self.overlay = Overlay::None;
        self.lock = Some(LockPrompt {
            choosing: true,
            rekey: true,
            first: String::new(),
            again: None,
            refused: None,
            cancellable: true,
            then: PendingSurface::FocusMode,
        });
        self.reset_caret_blink(cx);
        cx.notify();
    }

    fn toggle_keymap(&mut self, _: &ToggleKeymap, _window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        self.overlay = match self.overlay {
            Overlay::Keymap => Overlay::None,
            _ => Overlay::Keymap,
        };
        cx.notify();
    }

    fn toggle_theme_picker(
        &mut self,
        _: &ToggleThemePicker,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock.is_some() {
            return;
        }
        self.overlay = match self.overlay {
            Overlay::ThemePicker { .. } => Overlay::None,
            _ => Overlay::ThemePicker {
                selected: self.theme.position(),
            },
        };
        cx.notify();
    }

    fn toggle_palette(&mut self, _: &TogglePalette, _window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        if matches!(self.overlay, Overlay::Palette(_)) {
            self.overlay = Overlay::None;
            cx.notify();
            return;
        }
        if self.store.is_none() {
            self.open_unlock_prompt(true, PendingSurface::Palette, cx);
            return;
        }
        self.open_palette(cx);
    }

    fn toggle_all_notes(
        &mut self,
        _: &ToggleAllNotes,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.lock.is_some() {
            return;
        }
        if matches!(self.overlay, Overlay::AllNotes(_)) {
            self.overlay = Overlay::None;
            cx.notify();
            return;
        }
        if self.store.is_none() {
            self.open_unlock_prompt(true, PendingSurface::AllNotes, cx);
            return;
        }
        self.open_all_notes(cx);
    }

    fn toggle_outline(&mut self, _: &ToggleOutline, _window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        self.outline_open = !self.outline_open;
        cx.notify();
    }

    fn toggle_fold(&mut self, _: &ToggleFold, window: &mut Window, cx: &mut Context<Self>) {
        if !self.folding || self.is_modal_active() {
            return;
        }
        if self.model.toggle_fold() {
            self.after_selection_change(window, cx);
        }
    }

    fn toggle_export(&mut self, _: &ToggleExport, _window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        self.overlay = match self.overlay {
            Overlay::ExportPicker { .. } => Overlay::None,
            _ => Overlay::ExportPicker { selected: 0 },
        };
        cx.notify();
    }

    fn zoom_in(&mut self, _: &ZoomIn, _window: &mut Window, cx: &mut Context<Self>) {
        self.set_font_scale(self.font_scale + 0.1, cx);
    }

    fn zoom_out(&mut self, _: &ZoomOut, _window: &mut Window, cx: &mut Context<Self>) {
        self.set_font_scale(self.font_scale - 0.1, cx);
    }

    fn zoom_reset(&mut self, _: &ZoomReset, _window: &mut Window, cx: &mut Context<Self>) {
        self.set_font_scale(1.0, cx);
    }

    pub(crate) fn save_current_config(&self) {
        if let Some(path) = &self.config_path
            && let Err(err) = config::save_config(
                path,
                config::AppConfig {
                    theme: self.theme,
                    font_scale: self.font_scale,
                    glass: self.glass,
                    glass_opacity: self.glass_opacity,
                    folding: self.folding,
                    keyring: self.keyring_enabled,
                    ipc: self.ipc_enabled,
                },
            )
        {
            eprintln!("config save failed: {err}");
        }
    }

    fn set_font_scale(&mut self, scale: f32, cx: &mut Context<Self>) {
        let clamped = (scale * 10.0).round() / 10.0;
        self.font_scale = clamped.clamp(config::MIN_FONT_SCALE, config::MAX_FONT_SCALE);
        self.save_current_config();
        cx.notify();
    }

    fn escape(&mut self, _: &Escape, _window: &mut Window, cx: &mut Context<Self>) {
        if let Some(lock) = &self.lock {
            if lock.cancellable {
                self.lock = None;
                cx.notify();
            }
            return;
        }
        if self.overlay != Overlay::None {
            self.overlay = Overlay::None;
            cx.notify();
            return;
        }
        if self.outline_open {
            self.outline_open = false;
            cx.notify();
        }
    }

    fn new_note_action(&mut self, _: &NewNote, _window: &mut Window, cx: &mut Context<Self>) {
        self.create_new_note("", cx);
    }

    pub fn create_new_note(&mut self, initial_source: &str, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        if self.store.is_none() {
            let _ = self.flush();
            self.open_unlock_prompt(true, PendingSurface::NewNote, cx);
            return;
        }
        let _ = self.flush();
        self.load_buffer(
            initial_source.to_owned(),
            BufferMode::Store { note_id: None },
            !initial_source.is_empty(),
            true,
            cx,
        );
    }

    fn insert_image_action(
        &mut self,
        _: &InsertImage,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.prompt_insert_image(cx);
    }

    fn prompt_insert_image(&mut self, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        if matches!(self.buffer, BufferMode::Store { .. }) && self.store.is_none() {
            self.status_echo = Some((
                "locked".to_owned(),
                "unlock store before adding images".to_owned(),
            ));
            cx.notify();
            return;
        }
        self.overlay = Overlay::None;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Insert image".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |editor, cx| {
                    for path in paths {
                        editor.insert_image_file(&path, cx);
                    }
                });
            }
        })
        .detach();
        cx.notify();
    }

    pub(crate) fn sync_images(&mut self, cx: &mut Context<Self>) {
        let mut urls = Vec::new();
        for span in self.model.spans() {
            if matches!(span.kind, BlockKind::Image)
                && let Some(meta) = parse_standalone_image(&self.model.source[span.content])
            {
                urls.push(meta.url);
            }
        }
        if self.image_cache.len() > 64 {
            self.image_cache.retain(|k, _| urls.contains(k));
        }
        for url in urls {
            if let Some(existing) = self.image_cache.get(&url)
                && (!matches!(existing, CachedImage::Error(m) if m == "image locked · unlock store")
                    || self.store.is_none())
            {
                continue;
            }
            let cached = self.load_and_decode_image(&url, cx);
            self.image_cache.insert(url, cached);
        }
    }

    fn load_and_decode_image(&self, url: &str, cx: &mut Context<Self>) -> CachedImage {
        if let Some(id) = url.strip_prefix(tabula_core::ASSET_URI_PREFIX) {
            let Some(store) = &self.store else {
                return CachedImage::Error("image locked · unlock store".to_owned());
            };
            let asset = match store.load_asset(id) {
                Ok(Some(a)) => a,
                Ok(None) => return CachedImage::Error(format!("missing asset · {id}")),
                Err(err) => return CachedImage::Error(format!("asset error · {err}")),
            };
            let Some(format) = detect_image_format(id, &asset.bytes) else {
                return CachedImage::Error(format!("unsupported image · {id}"));
            };
            return decode_render_image(format, asset.bytes, cx);
        }
        if url.starts_with("http://") || url.starts_with("https://") {
            return CachedImage::Error(format!("remote image · {url}"));
        }
        let resolved = resolve_local_image_path(url, self.file_path());
        let bytes = match std::fs::read(&resolved) {
            Ok(b) => b,
            Err(err) => return CachedImage::Error(format!("missing image · {url} ({err})")),
        };
        let Some(format) = detect_image_format(url, &bytes) else {
            return CachedImage::Error(format!("unsupported image · {url}"));
        };
        decode_render_image(format, bytes, cx)
    }

    pub fn insert_image_file(&mut self, path: &Path, cx: &mut Context<Self>) {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(err) => {
                self.status_echo = Some(("image".to_owned(), format!("read failed · {err}")));
                cx.notify();
                return;
            }
        };
        let hint = path.to_string_lossy();
        let Some(format) = detect_image_format(&hint, &bytes) else {
            self.status_echo = Some(("image".to_owned(), "unsupported image format".to_owned()));
            cx.notify();
            return;
        };
        let alt = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("image")
            .to_owned();
        self.insert_image_bytes(&alt, format, bytes, cx);
    }

    pub fn insert_image_bytes(
        &mut self,
        alt: &str,
        format: ImageFormat,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        let (url, label) = match &self.buffer {
            BufferMode::File(note_path) => {
                let id = tabula_core::asset_id(&bytes, format.extension());
                let assets_dir = note_path
                    .parent()
                    .unwrap_or_else(|| Path::new("."))
                    .join("assets");
                if let Err(err) = std::fs::create_dir_all(&assets_dir) {
                    self.status_echo = Some(("image".to_owned(), format!("mkdir failed · {err}")));
                    cx.notify();
                    return;
                }
                let dest = assets_dir.join(&id);
                if let Err(err) = std::fs::write(&dest, &bytes) {
                    self.status_echo = Some(("image".to_owned(), format!("write failed · {err}")));
                    cx.notify();
                    return;
                }
                (format!("assets/{id}"), id)
            }
            BufferMode::Store { .. } => {
                let Some(store) = &mut self.store else {
                    self.status_echo = Some((
                        "locked".to_owned(),
                        "unlock store before adding images".to_owned(),
                    ));
                    cx.notify();
                    return;
                };
                match store.save_asset(format.mime_type(), format.extension(), &bytes, now_secs()) {
                    Ok(id) => (format!("{}{}", tabula_core::ASSET_URI_PREFIX, id), id),
                    Err(err) => {
                        self.status_echo =
                            Some(("image".to_owned(), format!("save failed · {err}")));
                        cx.notify();
                        return;
                    }
                }
            }
        };

        let cached = decode_render_image(format, bytes, cx);
        self.image_cache.insert(url.clone(), cached);

        let clean_alt = alt.replace(['[', ']', '\n', '\r'], " ").trim().to_owned();
        let caret = self.model.caret.min(self.model.source.len());
        let line_start = self.model.source[..caret]
            .rfind('\n')
            .map(|i| i + 1)
            .unwrap_or(0);
        let prefix = if !self.model.source[line_start..caret].trim().is_empty() {
            "\n\n"
        } else if line_start > 0 && !self.model.source[..line_start].ends_with("\n\n") {
            "\n"
        } else {
            ""
        };
        let snippet = format!("{prefix}![{clean_alt}]({url})\n\n");
        self.model.insert(&snippet);
        self.reveal_caret = true;
        self.dirty = true;
        self.title = Self::derive_title(&self.model);
        self.status_echo = Some(("image".to_owned(), label));
        self.schedule_autosave(cx);
        self.reset_caret_blink(cx);
        cx.notify();
    }

    pub(crate) fn apply_theme(&mut self, id: ThemeId, cx: &mut Context<Self>) {
        self.theme = id;
        if id == ThemeId::Noctalia && self.noctalia.is_none() {
            self.noctalia = crate::noctalia::load_noctalia();
        }
        self.overlay = Overlay::None;
        self.save_current_config();
        self.emit_appearance_changed();
        cx.notify();
    }

    pub(crate) fn toggle_glass_surface(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.glass = !self.glass;
        window.set_background_appearance(if self.glass {
            gpui::WindowBackgroundAppearance::Blurred
        } else {
            gpui::WindowBackgroundAppearance::Opaque
        });
        self.save_current_config();
        self.emit_appearance_changed();
        cx.notify();
    }

    /// Turns folding on or off, remembered in the config. Off opens every fold — none is left
    /// hiding a section the chord can no longer open.
    pub(crate) fn toggle_folding(&mut self, cx: &mut Context<Self>) {
        self.folding = !self.folding;
        if !self.folding {
            self.model.unfold_all();
        }
        self.save_current_config();
        cx.notify();
    }

    pub(crate) fn adjust_glass_opacity(
        &mut self,
        delta: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.glass && delta < 0.0 {
            self.glass = true;
            window.set_background_appearance(gpui::WindowBackgroundAppearance::Blurred);
        }
        let snapped = ((self.glass_opacity + delta) * 20.0).round() / 20.0;
        self.glass_opacity = snapped.clamp(config::MIN_GLASS_OPACITY, config::MAX_GLASS_OPACITY);
        if self.overlay == Overlay::None {
            let pct = (self.glass_opacity * 100.0).round() as i32;
            self.status_echo = Some(("glass".to_owned(), format!("{pct}%")));
        }
        self.save_current_config();
        self.emit_appearance_changed();
        cx.notify();
    }

    fn glass_more(&mut self, _: &GlassMore, window: &mut Window, cx: &mut Context<Self>) {
        self.adjust_glass_opacity(-0.05, window, cx);
    }

    fn glass_less(&mut self, _: &GlassLess, window: &mut Window, cx: &mut Context<Self>) {
        self.adjust_glass_opacity(0.05, window, cx);
    }

    fn submit_passphrase(&mut self, cx: &mut Context<Self>) {
        let Some(lock) = &mut self.lock else {
            return;
        };
        if lock.choosing {
            match &lock.again {
                None => {
                    if lock.first.is_empty() {
                        lock.refused = Some(LockRefusal::Empty);
                    } else {
                        lock.again = Some(String::new());
                        lock.refused = None;
                    }
                    cx.notify();
                    return;
                }
                Some(second) => {
                    if *second != lock.first {
                        lock.first.clear();
                        lock.again = None;
                        lock.refused = Some(LockRefusal::Mismatch);
                        cx.notify();
                        return;
                    }
                }
            }
        } else if lock.first.is_empty() {
            lock.refused = Some(LockRefusal::Empty);
            cx.notify();
            return;
        }

        let passphrase = crate::keyring::SecretPassphrase::new(lock.first.clone());
        let then = lock.then;
        let is_rekey = lock.rekey;
        if is_rekey {
            let rekey_res = match &mut self.store {
                Some(store) => store.rekey(&passphrase),
                None => return,
            };
            match rekey_res {
                Ok(()) => {
                    if self.keyring_enabled
                        && let Some(path) = self.store_path.clone()
                    {
                        let pw = crate::keyring::SecretPassphrase::new(passphrase.to_string());
                        cx.background_executor()
                            .spawn(async move {
                                let _ = crate::keyring::save_passphrase(&path, &pw);
                            })
                            .detach();
                    }
                    if let Some(lock) = &mut self.lock {
                        lock.first.clear();
                        if let Some(again) = &mut lock.again {
                            again.clear();
                        }
                    }
                    self.lock = None;
                    self.status_echo = Some(("passphrase".to_owned(), "updated".to_owned()));
                    self.reset_caret_blink(cx);
                    cx.notify();
                }
                Err(tabula_core::StoreError::SyncConflict { conflict_path }) => {
                    let name = conflict_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("conflict.db")
                        .to_owned();
                    if let Some(lock) = &mut self.lock {
                        lock.first.clear();
                        if let Some(again) = &mut lock.again {
                            again.clear();
                        }
                    }
                    self.lock = None;
                    self.sync_conflicted = true;
                    self.status_echo = Some((
                        "sync conflict".to_owned(),
                        format!("re-keyed snapshot saved to {name}"),
                    ));
                    self.reset_caret_blink(cx);
                    cx.notify();
                }
                Err(err) => {
                    eprintln!("store rekey failed: {err}");
                    if let Some(lock) = &mut self.lock {
                        lock.first.clear();
                        lock.again = None;
                        lock.refused = Some(LockRefusal::Wrong);
                    }
                    cx.notify();
                }
            }
            return;
        }
        let result = match &self.store_path {
            Some(path) => {
                if let Some(dir) = path.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                tabula_core::Store::open(path, &passphrase)
            }
            None => tabula_core::Store::ephemeral(),
        };
        match result {
            Ok(store) => {
                self.store = Some(store);
                self.sync_conflicted = false;
                if self.keyring_enabled
                    && let Some(path) = self.store_path.clone()
                {
                    let pw = crate::keyring::SecretPassphrase::new(passphrase.to_string());
                    cx.background_executor()
                        .spawn(async move {
                            let _ = crate::keyring::save_passphrase(&path, &pw);
                        })
                        .detach();
                }
                if let Some(lock) = &mut self.lock {
                    lock.first.clear();
                    if let Some(again) = &mut lock.again {
                        again.clear();
                    }
                }
                self.lock = None;
                self.emit_ipc_event("store.unlocked", serde_json::json!({}));
                self.sync_images(cx);
                match then {
                    PendingSurface::Palette => {
                        self.open_palette(cx);
                        return;
                    }
                    PendingSurface::AllNotes => {
                        self.open_all_notes(cx);
                        return;
                    }
                    PendingSurface::NewNote => {
                        self.create_new_note("", cx);
                        return;
                    }
                    PendingSurface::FocusMode => {}
                }
                self.reset_caret_blink(cx);
                cx.notify();
            }
            Err(tabula_core::store::Error::Locked) => {
                if let Some(lock) = &mut self.lock {
                    lock.first.clear();
                    lock.again = None;
                    lock.refused = Some(LockRefusal::Locked);
                }
                cx.notify();
            }
            Err(tabula_core::store::Error::WrongPassphrase)
            | Err(tabula_core::store::Error::NotAStore) => {
                if let Some(lock) = &mut self.lock {
                    lock.first.clear();
                    lock.again = None;
                    lock.refused = Some(LockRefusal::Wrong);
                }
                cx.notify();
            }
            Err(err) => {
                eprintln!("store open failed: {err}");
                if let Some(lock) = &mut self.lock {
                    lock.first.clear();
                    lock.again = None;
                    lock.refused = Some(LockRefusal::Wrong);
                }
                cx.notify();
            }
        }
    }

    fn open_palette(&mut self, cx: &mut Context<Self>) {
        self.overlay = Overlay::Palette(PaletteState::default());
        self.refresh_palette();
        cx.notify();
    }

    pub(crate) fn refresh_palette(&mut self) {
        let has_file_store = self.store.as_ref().is_some_and(|s| s.path().is_some());
        let has_store = self.store.is_some();
        let can_delete = matches!(self.buffer, BufferMode::Store { note_id: Some(_) });
        let Overlay::Palette(p) = &mut self.overlay else {
            return;
        };
        p.confirming_delete = false;
        let q = p.query.trim();
        p.commands.clear();
        if q.is_empty() || fuzzy_matches_command(q, NEW_COMMAND) {
            p.commands.push(PaletteCommand::NewNote);
        }
        if fuzzy_matches_command(q, IMAGE_COMMAND) {
            p.commands.push(PaletteCommand::InsertImage);
        }
        if fuzzy_matches_command(q, GLASS_COMMAND) {
            p.commands.push(PaletteCommand::ToggleGlass);
        }
        if fuzzy_matches_command(q, FOLDING_COMMAND) {
            p.commands.push(PaletteCommand::ToggleFolding);
        }
        if has_file_store && fuzzy_matches_command(q, BACKUP_COMMAND) {
            p.commands.push(PaletteCommand::Backup);
        }
        if has_store && fuzzy_matches_command(q, IMPORT_COMMAND) {
            p.commands.push(PaletteCommand::ImportMarkdown);
        }
        if has_store && fuzzy_matches_command(q, EXPORT_ALL_COMMAND) {
            p.commands.push(PaletteCommand::ExportAll);
        }
        if has_file_store && fuzzy_matches_command(q, REKEY_COMMAND) {
            p.commands.push(PaletteCommand::ChangePassphrase);
        }
        if has_file_store && fuzzy_matches_command(q, LOCK_COMMAND) {
            p.commands.push(PaletteCommand::Lock);
        }
        if can_delete && fuzzy_matches_command(q, DELETE_COMMAND) {
            p.commands.push(PaletteCommand::Delete);
        }
        p.hits = match &self.store {
            Some(store) => {
                if q.is_empty() {
                    store
                        .list_notes()
                        .unwrap_or_default()
                        .into_iter()
                        .take(PALETTE_LIMIT)
                        .map(|n| PaletteHit {
                            id: n.id,
                            title: n.title,
                        })
                        .collect()
                } else {
                    store
                        .search(q, PALETTE_LIMIT, now_secs())
                        .unwrap_or_default()
                        .into_iter()
                        .map(|h| PaletteHit {
                            id: h.id,
                            title: h.title,
                        })
                        .collect()
                }
            }
            None => Vec::new(),
        };
        p.create_query = !q.is_empty()
            && p.commands.is_empty()
            && !p.hits.iter().any(|h| h.title.eq_ignore_ascii_case(q));
        let total = p.total_rows();
        p.selected = if total == 0 {
            0
        } else {
            p.selected.min(total - 1)
        };
    }

    pub(crate) fn activate_palette_row(
        &mut self,
        row: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (confirming_delete, cmd, has_create_query, query, hit_id) = {
            let Overlay::Palette(p) = &self.overlay else {
                return;
            };
            let cmd = p.commands.get(row).copied();
            let hit_id = row
                .checked_sub(p.commands.len())
                .and_then(|idx| p.hits.get(idx))
                .map(|h| h.id);
            (
                p.confirming_delete,
                cmd,
                p.create_query,
                p.query.trim().to_owned(),
                hit_id,
            )
        };

        if confirming_delete {
            self.delete_open_note(cx);
            return;
        }
        if let Some(cmd) = cmd {
            match cmd {
                PaletteCommand::NewNote => self.create_new_note("", cx),
                PaletteCommand::InsertImage => self.prompt_insert_image(cx),
                PaletteCommand::ToggleGlass => {
                    self.overlay = Overlay::None;
                    self.toggle_glass_surface(window, cx);
                }
                PaletteCommand::ToggleFolding => {
                    self.overlay = Overlay::None;
                    self.toggle_folding(cx);
                }
                PaletteCommand::Backup => {
                    let _ = self.flush();
                    if let Some(store) = &self.store {
                        match store.backup(now_secs()) {
                            Ok(path) => {
                                let name = path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("backup");
                                if let Overlay::Palette(p) = &mut self.overlay {
                                    p.backup_notice = Some(format!("backup · written · {name}"));
                                }
                            }
                            Err(err) => {
                                if let Overlay::Palette(p) = &mut self.overlay {
                                    p.backup_notice = Some(format!("backup · failed · {err}"));
                                }
                            }
                        }
                    }
                    cx.notify();
                }
                PaletteCommand::ImportMarkdown => self.prompt_import_markdown(cx),
                PaletteCommand::ExportAll => self.prompt_export_all(cx),
                PaletteCommand::ChangePassphrase => self.start_rekey(cx),
                PaletteCommand::Lock => self.lock_store(cx),
                PaletteCommand::Delete => {
                    if let Overlay::Palette(p) = &mut self.overlay {
                        p.selected = row;
                        p.confirming_delete = true;
                    }
                    cx.notify();
                }
            }
            return;
        }
        if let Some(id) = hit_id {
            let _ = self.flush();
            if let Some(store) = &self.store
                && let Ok(source) = store.note_source(id)
            {
                self.load_buffer(
                    source,
                    BufferMode::Store { note_id: Some(id) },
                    false,
                    false,
                    cx,
                );
            }
            return;
        }
        if has_create_query && !query.is_empty() {
            let initial = format!("# {query}\n\n");
            self.create_new_note(&initial, cx);
        }
    }

    fn prompt_import_markdown(&mut self, cx: &mut Context<Self>) {
        if self.store.is_none() {
            return;
        }
        self.overlay = Overlay::None;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: true,
            multiple: true,
            prompt: Some("Import Markdown files or folder".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await {
                let _ = this.update(cx, |editor, cx| {
                    if let Some(store) = &editor.store {
                        match store.import_markdown_paths(&paths, now_secs()) {
                            Ok(n) => {
                                editor.status_echo =
                                    Some(("imported".to_owned(), format!("{n} notes")));
                            }
                            Err(err) => {
                                editor.status_echo =
                                    Some(("import failed".to_owned(), err.to_string()));
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn prompt_export_all(&mut self, cx: &mut Context<Self>) {
        if self.store.is_none() {
            return;
        }
        let _ = self.flush();
        self.overlay = Overlay::None;
        let rx = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose folder for bulk Markdown export".into()),
        });
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(paths))) = rx.await
                && let Some(dir) = paths.into_iter().next()
            {
                let _ = this.update(cx, |editor, cx| {
                    if let Some(store) = &editor.store {
                        match store.export_all_to_dir(&dir) {
                            Ok(n) => {
                                editor.status_echo = Some((
                                    "exported".to_owned(),
                                    format!("{n} notes → {}", dir.display()),
                                ));
                            }
                            Err(err) => {
                                editor.status_echo =
                                    Some(("export failed".to_owned(), err.to_string()));
                            }
                        }
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn delete_open_note(&mut self, cx: &mut Context<Self>) {
        if let BufferMode::Store { note_id: Some(id) } = self.buffer {
            if let Some(store) = &self.store {
                if let Err(err) = store.delete_note(id) {
                    self.status_echo = Some(("delete failed".to_owned(), err.to_string()));
                    self.overlay = Overlay::None;
                    cx.notify();
                    return;
                }
                let _ = store.gc_assets();
                self.emit_ipc_event("note.deleted", serde_json::json!({ "id": id }));
            }
            self.load_buffer(
                String::new(),
                BufferMode::Store { note_id: None },
                false,
                false,
                cx,
            );
        }
    }

    fn copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if self.model.has_selection() {
            let item = ClipboardItem::new_string(self.model.selected_text());
            cx.write_to_clipboard(item.clone());
            cx.write_to_primary(item);
        }
    }

    fn cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if self.model.has_selection() {
            let item = ClipboardItem::new_string(self.model.selected_text());
            cx.write_to_clipboard(item);
            self.model.apply(self.model.selection(), "");
            self.after_edit(window, cx);
        }
    }

    fn paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        let Some(item) = cx.read_from_clipboard() else {
            return;
        };
        if let Some(lock) = &mut self.lock {
            if let Some(text) = item.text() {
                let single_line = text.replace(['\r', '\n'], "");
                if !single_line.is_empty() {
                    lock.refused = None;
                    let buf = lock.again.as_mut().unwrap_or(&mut lock.first);
                    buf.push_str(&single_line);
                    self.reset_caret_blink(cx);
                    cx.notify();
                }
            }
            return;
        }
        if let Overlay::Palette(p) = &mut self.overlay {
            if let Some(text) = item.text() {
                let single_line = text.replace(['\r', '\n'], " ");
                if !single_line.is_empty() {
                    p.query.push_str(&single_line);
                    p.backup_notice = None;
                    self.refresh_palette();
                    self.reset_caret_blink(cx);
                    cx.notify();
                }
            }
            return;
        }
        if let Overlay::AllNotes(a) = &mut self.overlay {
            if let Some(text) = item.text() {
                let single_line = text.replace(['\r', '\n'], " ");
                if !single_line.is_empty() {
                    a.query.push_str(&single_line);
                    self.refresh_all_notes();
                    self.reset_caret_blink(cx);
                    cx.notify();
                }
            }
            return;
        }
        if let Overlay::Find(f) = &mut self.overlay {
            if let Some(text) = item.text() {
                let single_line = text.replace(['\r', '\n'], " ");
                if !single_line.is_empty() {
                    f.query.push_str(&single_line);
                    self.update_find_matches(window, cx);
                }
            }
            return;
        }
        if self.overlay != Overlay::None {
            return;
        }
        for entry in item.entries() {
            if let ClipboardEntry::Image(img) = entry {
                self.insert_image_bytes("image", img.format, img.bytes.clone(), cx);
                return;
            }
        }
        let mut inserted_path_image = false;
        for entry in item.entries() {
            if let ClipboardEntry::ExternalPaths(paths) = entry {
                for path in &paths.0 {
                    if is_image_extension(path) && path.is_file() {
                        self.insert_image_file(path, cx);
                        inserted_path_image = true;
                    }
                }
            }
        }
        if inserted_path_image {
            return;
        }
        if let Some(text) = item.text() {
            let text = text.replace("\r\n", "\n");
            self.model.insert(&text);
            self.after_edit(window, cx);
        }
    }

    fn undo(&mut self, _: &Undo, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if self.model.undo() {
            self.after_edit(window, cx);
        }
    }

    fn redo(&mut self, _: &Redo, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_modal_active() {
            return;
        }
        if self.model.redo() {
            self.after_edit(window, cx);
        }
    }

    /// Ctrl+S — atomic save (File mode or sealed Store mode).
    fn save(&mut self, _: &Save, _window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        self.autosave_task = None;
        let _ = self.flush();
        self.title = Self::derive_title(&self.model);
        cx.notify();
    }

    /// Flushes dirty buffer changes and prunes any unreferenced image blobs from the store.
    pub fn flush_and_gc(&mut self) {
        if self.flush().is_ok()
            && !self.dirty
            && matches!(self.buffer, BufferMode::Store { .. })
            && let Some(store) = &self.store
        {
            let _ = store.gc_assets();
        }
    }

    /// Flushes dirty buffer changes atomically to disk or the sealed store.
    pub fn flush(&mut self) -> Result<(), tabula_core::StoreError> {
        if !self.dirty {
            return Ok(());
        }
        match &mut self.buffer {
            BufferMode::File(path) => {
                match tabula_core::file_mode::save_source(path, &self.model.source) {
                    Ok(()) => {
                        self.dirty = false;
                        Ok(())
                    }
                    Err(err) => {
                        eprintln!("save failed: {err}");
                        self.status_echo = Some(("save failed".to_owned(), err.to_string()));
                        Err(tabula_core::StoreError::Io(err))
                    }
                }
            }
            BufferMode::Store { note_id } => {
                let Some(store) = &self.store else {
                    return Err(tabula_core::StoreError::Locked);
                };
                let now = now_secs();
                let mut saved_event = None;
                let res = match *note_id {
                    Some(id) => match store.update_note(id, &self.model.source, now) {
                        Ok(()) => {
                            self.dirty = false;
                            self.sync_conflicted = false;
                            saved_event = Some(("note.saved", id));
                            Ok(())
                        }
                        Err(tabula_core::StoreError::SyncConflict { conflict_path }) => {
                            self.sync_conflicted = true;
                            self.autosave_task = None;
                            let name = conflict_path
                                .file_name()
                                .and_then(|n| n.to_str())
                                .unwrap_or("conflict.db")
                                .to_owned();
                            self.status_echo = Some((
                                "sync conflict".to_owned(),
                                format!("saved snapshot to {name}"),
                            ));
                            Err(tabula_core::StoreError::SyncConflict { conflict_path })
                        }
                        Err(err) => {
                            eprintln!("store update failed: {err}");
                            self.status_echo = Some(("save failed".to_owned(), err.to_string()));
                            Err(err)
                        }
                    },
                    None if !self.model.source.is_empty() => {
                        match store.save_note(&self.model.source, now) {
                            Ok(id) => {
                                *note_id = Some(id);
                                self.dirty = false;
                                self.sync_conflicted = false;
                                saved_event = Some(("note.created", id));
                                Ok(())
                            }
                            Err(tabula_core::StoreError::SyncConflict { conflict_path }) => {
                                self.sync_conflicted = true;
                                self.autosave_task = None;
                                let name = conflict_path
                                    .file_name()
                                    .and_then(|n| n.to_str())
                                    .unwrap_or("conflict.db")
                                    .to_owned();
                                self.status_echo = Some((
                                    "sync conflict".to_owned(),
                                    format!("saved snapshot to {name}"),
                                ));
                                Err(tabula_core::StoreError::SyncConflict { conflict_path })
                            }
                            Err(err) => {
                                eprintln!("store save failed: {err}");
                                self.status_echo =
                                    Some(("save failed".to_owned(), err.to_string()));
                                Err(err)
                            }
                        }
                    }
                    None => {
                        self.dirty = false;
                        Ok(())
                    }
                };
                if let Some((ev, id)) = saved_event {
                    self.emit_ipc_event(
                        ev,
                        serde_json::json!({ "id": id, "title": self.title.to_string() }),
                    );
                }
                res
            }
        }
    }

    pub(crate) fn open_all_notes(&mut self, cx: &mut Context<Self>) {
        self.overlay = Overlay::AllNotes(AllNotesState::default());
        self.refresh_all_notes();
        self.reset_caret_blink(cx);
        cx.notify();
    }

    fn refresh_all_notes(&mut self) {
        let Overlay::AllNotes(a) = &mut self.overlay else {
            return;
        };
        match &self.store {
            Some(store) => {
                let q = a.query.trim();
                let listed = if q.is_empty() {
                    let all = store.list_notes().unwrap_or_default();
                    a.total = all.len();
                    all
                } else {
                    a.total = store.note_count().unwrap_or(0) as usize;
                    store
                        .filter_notes(q, ALL_NOTES_LIMIT, now_secs())
                        .unwrap_or_default()
                };
                a.rows = listed
                    .into_iter()
                    .map(|n| AllNotesRow {
                        id: n.id,
                        title: n.title,
                        tags: n.tags,
                        updated_at: n.updated_at,
                    })
                    .collect();
            }
            None => {
                a.total = 0;
                a.rows.clear();
            }
        }
        a.selected = if a.rows.is_empty() {
            0
        } else {
            a.selected.min(a.rows.len() - 1)
        };
        a.scroll_offset = 0;
        self.sync_all_notes_scroll();
    }

    fn sync_all_notes_scroll(&mut self) {
        let visible = overlays::all_notes_visible_rows(self.last_window_height, self.font_scale);
        let Overlay::AllNotes(a) = &mut self.overlay else {
            return;
        };
        if a.rows.is_empty() {
            a.scroll_offset = 0;
            return;
        }
        let max_offset = a.rows.len().saturating_sub(visible);
        if a.selected < a.scroll_offset {
            a.scroll_offset = a.selected;
        } else if a.selected >= a.scroll_offset + visible {
            a.scroll_offset = a.selected + 1 - visible;
        }
        a.scroll_offset = a.scroll_offset.min(max_offset);
    }

    pub(crate) fn open_all_notes_row(&mut self, row: usize, cx: &mut Context<Self>) {
        let id = {
            let Overlay::AllNotes(a) = &self.overlay else {
                return;
            };
            a.rows.get(row).map(|r| r.id)
        };
        let Some(id) = id else {
            return;
        };
        let _ = self.flush();
        if let Some(store) = &self.store
            && let Ok(source) = store.note_source(id)
        {
            self.load_buffer(
                source,
                BufferMode::Store { note_id: Some(id) },
                false,
                false,
                cx,
            );
        }
    }

    pub fn export_to_path(&mut self, kind: ExportKind, dest: &Path) -> Result<(), String> {
        let _ = self.flush();
        match kind {
            ExportKind::Markdown => {
                tabula_core::export::save(dest, &self.model.source).map_err(|e| e.to_string())
            }
            ExportKind::Pdf => {
                let mut assets = HashMap::new();
                for url in collect_image_urls(&self.model.source) {
                    if let Some(id) = url.strip_prefix(tabula_core::ASSET_URI_PREFIX) {
                        if let Some(store) = &self.store
                            && let Ok(Some(asset)) = store.load_asset(id)
                        {
                            assets.insert(url, asset.bytes);
                        }
                    } else if !url.starts_with("http://") && !url.starts_with("https://") {
                        let resolved = resolve_local_image_path(&url, self.file_path());
                        if let Ok(bytes) = std::fs::read(&resolved) {
                            assets.insert(url, bytes);
                        }
                    }
                }
                let bytes = tabula_core::pdf::compile_with_assets(
                    &self.model.source,
                    fonts::EMBEDDED_FONTS,
                    &assets,
                )
                .map_err(|e| e.to_string())?;
                tabula_core::export::save_pdf(dest, &bytes).map_err(|e| e.to_string())
            }
        }
    }

    pub(crate) fn trigger_export(&mut self, kind: ExportKind, cx: &mut Context<Self>) {
        self.overlay = Overlay::None;
        let _ = self.flush();
        if kind == ExportKind::Markdown
            && let BufferMode::File(path) = &self.buffer
        {
            let dest = path.clone();
            if let Err(err) = self.export_to_path(ExportKind::Markdown, &dest) {
                eprintln!("export failed: {err}");
                self.status_echo = Some(("export failed".to_owned(), err));
            } else {
                self.status_echo = Some(("in place".to_owned(), dest.display().to_string()));
            }
            cx.notify();
            return;
        }
        let suggested = match kind {
            ExportKind::Markdown => tabula_core::export::file_name(&self.model.source),
            ExportKind::Pdf => tabula_core::export::pdf_file_name(&self.model.source),
        };
        let dir = self
            .file_path()
            .and_then(|p| p.parent())
            .map(Path::to_path_buf)
            .or_else(|| std::env::current_dir().ok())
            .unwrap_or_else(|| PathBuf::from("."));
        let rx = cx.prompt_for_new_path(&dir, Some(&suggested));
        cx.spawn(async move |this, cx| {
            if let Ok(Ok(Some(dest))) = rx.await {
                let _ = this.update(cx, |editor, cx| {
                    if let Err(err) = editor.export_to_path(kind, &dest) {
                        eprintln!("export failed: {err}");
                        editor.status_echo = Some(("export failed".to_owned(), err));
                    } else {
                        editor.status_echo =
                            Some(("written".to_owned(), dest.display().to_string()));
                    }
                    cx.notify();
                });
            }
        })
        .detach();
        cx.notify();
    }

    fn schedule_autosave(&mut self, cx: &mut Context<Self>) {
        if self.sync_conflicted {
            return;
        }
        if matches!(self.buffer, BufferMode::File(_)) || self.store.is_some() {
            self.autosave_task = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(AUTOSAVE_DEBOUNCE).await;
                this.update(cx, |editor, cx| {
                    let _ = editor.flush();
                    cx.notify();
                })
                .ok();
            }));
        }
    }

    fn after_edit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_caret = true;
        self.dirty = true;
        self.status_echo = None;
        self.title = Self::derive_title(&self.model);
        if self.model.source.contains("![") {
            self.sync_images(cx);
        }
        self.reset_caret_blink(cx);
        self.schedule_autosave(cx);
        window.notify_text_input_changed(&self.focus_handle);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    pub(crate) fn after_selection_change(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reveal_caret = true;
        self.reset_caret_blink(cx);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    // ---- Mouse. ----

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay != Overlay::None {
            return;
        }
        if let (Some(layout), Some(bounds)) = (&self.last_layout, self.last_bounds) {
            let local = point(
                event.position.x - bounds.origin.x,
                event.position.y - bounds.origin.y + self.scroll_y,
            );
            if (event.modifiers.control || event.modifiers.platform)
                && let Some(url) = link_at_point(layout, local)
            {
                cx.open_url(&url);
                return;
            }
            for block in &layout.blocks {
                if let Some(marker) = block.fold_marker {
                    // The same tolerance as a checkbox: the glyph alone is a small target.
                    let hit = gpui::Bounds::new(
                        marker.origin - point(px(3.), px(3.)),
                        marker.size + gpui::size(px(6.), px(6.)),
                    );
                    if hit.contains(&local) {
                        if self.model.toggle_fold_at(block.span.content.start) {
                            self.after_selection_change(window, cx);
                        }
                        return;
                    }
                }
                for cb in &block.checkboxes {
                    // Slight hit tolerance around the 9×9 checkbox.
                    let hit = gpui::Bounds::new(
                        cb.bounds.origin - point(px(3.), px(3.)),
                        cb.bounds.size + gpui::size(px(6.), px(6.)),
                    );
                    if hit.contains(&local) {
                        let line_start = cb.line_source_start;
                        if self.model.toggle_task_at(line_start) {
                            self.after_edit(window, cx);
                        }
                        return;
                    }
                }
            }
        }
        self.is_selecting = true;
        if let Some(index) = self.index_for_point(event.position) {
            if event.modifiers.shift {
                self.model.extend_selection(index);
            } else if event.click_count == 2 {
                let range = word_range_at(&self.model.source, index);
                self.model.set_caret(range.start);
                self.model.extend_selection(range.end);
            } else if event.click_count >= 3 {
                let start = self.model.line_start(index);
                let end = self.model.line_end(index);
                self.model.set_caret(start);
                self.model.extend_selection(end);
            } else {
                self.model.set_caret(index);
            }
            self.after_selection_change(window, cx);
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal_active() {
            self.is_selecting = false;
            return;
        }
        if self.is_selecting
            && let Some(index) = self.index_for_point(event.position)
        {
            self.model.extend_selection(index);
            self.after_selection_change(window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }

    /// Wheel scroll: scrolls All Notes when open, or the note column viewport.
    fn on_scroll(&mut self, event: &ScrollEvent, _window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() {
            return;
        }
        let line = px(leaf::BODY_SIZE * leaf::BODY_LINE_HEIGHT);
        let dy = match event.delta {
            ScrollDelta::Pixels(delta) => delta.y,
            ScrollDelta::Lines(delta) => delta.y * line,
        };
        if let Overlay::AllNotes(a) = &mut self.overlay {
            let visible =
                overlays::all_notes_visible_rows(self.last_window_height, self.font_scale);
            let max_offset = a.rows.len().saturating_sub(visible);
            let rows_delta = (-dy.as_f32() / 36.0).round() as isize;
            let step = if rows_delta != 0 {
                rows_delta
            } else if dy < px(0.) {
                1
            } else if dy > px(0.) {
                -1
            } else {
                0
            };
            let next = (a.scroll_offset as isize + step).clamp(0, max_offset as isize) as usize;
            if next != a.scroll_offset {
                a.scroll_offset = next;
                cx.notify();
            }
            return;
        }
        if !matches!(self.overlay, Overlay::None | Overlay::Find(_)) {
            return;
        }
        let max = self
            .last_layout
            .as_ref()
            .map(|layout| (layout.content_height - self.viewport_height()).max(px(0.)))
            .unwrap_or(px(0.));
        self.reveal_caret = false;
        self.scroll_y = (self.scroll_y - dy).clamp(px(0.), max);
        cx.notify();
    }

    fn viewport_height(&self) -> Pixels {
        self.last_bounds.map(|b| b.size.height).unwrap_or(px(0.))
    }

    // ---- Keymap. ----

    /// Binds all editor chords under the `Editor` key context. Called once
    /// per app (main, and every test's app).
    pub fn bind_keys(cx: &mut App) {
        let context = Some("Editor");
        cx.bind_keys([
            KeyBinding::new("left", Left, context),
            KeyBinding::new("right", Right, context),
            KeyBinding::new("up", Up, context),
            KeyBinding::new("down", Down, context),
            KeyBinding::new("home", Home, context),
            KeyBinding::new("end", End, context),
            KeyBinding::new("shift-left", SelectLeft, context),
            KeyBinding::new("shift-right", SelectRight, context),
            KeyBinding::new("shift-up", SelectUp, context),
            KeyBinding::new("shift-down", SelectDown, context),
            KeyBinding::new("shift-home", SelectHome, context),
            KeyBinding::new("shift-end", SelectEnd, context),
            KeyBinding::new("ctrl-left", WordLeft, context),
            KeyBinding::new("alt-left", WordLeft, context),
            KeyBinding::new("alt-b", WordLeft, context),
            KeyBinding::new("ctrl-right", WordRight, context),
            KeyBinding::new("alt-right", WordRight, context),
            KeyBinding::new("alt-f", WordRight, context),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, context),
            KeyBinding::new("alt-shift-left", SelectWordLeft, context),
            KeyBinding::new("ctrl-shift-right", SelectWordRight, context),
            KeyBinding::new("alt-shift-right", SelectWordRight, context),
            KeyBinding::new("ctrl-up", BlockUp, context),
            KeyBinding::new("alt-up", BlockUp, context),
            KeyBinding::new("ctrl-down", BlockDown, context),
            KeyBinding::new("alt-down", BlockDown, context),
            KeyBinding::new("ctrl-shift-up", SelectBlockUp, context),
            KeyBinding::new("alt-shift-up", SelectBlockUp, context),
            KeyBinding::new("ctrl-shift-down", SelectBlockDown, context),
            KeyBinding::new("alt-shift-down", SelectBlockDown, context),
            KeyBinding::new("ctrl-home", DocStart, context),
            KeyBinding::new("cmd-up", DocStart, context),
            KeyBinding::new("ctrl-end", DocEnd, context),
            KeyBinding::new("cmd-down", DocEnd, context),
            KeyBinding::new("ctrl-shift-home", SelectDocStart, context),
            KeyBinding::new("cmd-shift-up", SelectDocStart, context),
            KeyBinding::new("ctrl-shift-end", SelectDocEnd, context),
            KeyBinding::new("cmd-shift-down", SelectDocEnd, context),
            KeyBinding::new("ctrl-backspace", DeleteWordLeft, context),
            KeyBinding::new("alt-backspace", DeleteWordLeft, context),
            KeyBinding::new("ctrl-w", DeleteWordLeft, context),
            KeyBinding::new("ctrl-delete", DeleteWordRight, context),
            KeyBinding::new("alt-d", DeleteWordRight, context),
            KeyBinding::new("ctrl-k", KillToLineEnd, context),
            KeyBinding::new("ctrl-u", KillToLineStart, context),
            KeyBinding::new("ctrl-d", Delete, context),
            KeyBinding::new("ctrl-h", Backspace, context),
            KeyBinding::new("enter", Enter, context),
            KeyBinding::new("backspace", Backspace, context),
            KeyBinding::new("delete", Delete, context),
            // Platform chords, both spellings: ctrl-* for Linux/Windows,
            // cmd-* for macOS (gpui maps cmd to the platform primary).
            KeyBinding::new("ctrl-a", SelectAll, context),
            KeyBinding::new("cmd-a", SelectAll, context),
            KeyBinding::new("ctrl-c", Copy, context),
            KeyBinding::new("cmd-c", Copy, context),
            KeyBinding::new("ctrl-x", Cut, context),
            KeyBinding::new("cmd-x", Cut, context),
            KeyBinding::new("ctrl-v", Paste, context),
            KeyBinding::new("cmd-v", Paste, context),
            KeyBinding::new("ctrl-z", Undo, context),
            KeyBinding::new("cmd-z", Undo, context),
            KeyBinding::new("ctrl-y", Redo, context),
            KeyBinding::new("cmd-shift-z", Redo, context),
            KeyBinding::new("ctrl-s", Save, context),
            KeyBinding::new("cmd-s", Save, context),
            KeyBinding::new("shift-enter", Newline, context),
            KeyBinding::new("tab", Indent, context),
            KeyBinding::new("shift-tab", Outdent, context),
            KeyBinding::new("pageup", PageUp, context),
            KeyBinding::new("pagedown", PageDown, context),
            KeyBinding::new("shift-pageup", SelectPageUp, context),
            KeyBinding::new("shift-pagedown", SelectPageDown, context),
            KeyBinding::new("ctrl-f", ToggleFind, context),
            KeyBinding::new("cmd-f", ToggleFind, context),
            KeyBinding::new("f3", FindNext, context),
            KeyBinding::new("shift-f3", FindPrev, context),
            KeyBinding::new("ctrl-l", LockStore, context),
            KeyBinding::new("cmd-l", LockStore, context),
            KeyBinding::new("ctrl-n", NewNote, context),
            KeyBinding::new("cmd-n", NewNote, context),
            KeyBinding::new("ctrl-shift-i", InsertImage, context),
            KeyBinding::new("cmd-shift-i", InsertImage, context),
            KeyBinding::new("ctrl-/", ToggleKeymap, context),
            KeyBinding::new("cmd-/", ToggleKeymap, context),
            KeyBinding::new("f1", ToggleKeymap, context),
            KeyBinding::new("ctrl-t", ToggleThemePicker, context),
            KeyBinding::new("cmd-t", ToggleThemePicker, context),
            KeyBinding::new("ctrl-p", TogglePalette, context),
            KeyBinding::new("cmd-p", TogglePalette, context),
            KeyBinding::new("ctrl-o", ToggleAllNotes, context),
            KeyBinding::new("cmd-o", ToggleAllNotes, context),
            KeyBinding::new("ctrl-shift-o", ToggleOutline, context),
            KeyBinding::new("cmd-shift-o", ToggleOutline, context),
            KeyBinding::new("ctrl-b", ToggleOutline, context),
            KeyBinding::new("cmd-b", ToggleOutline, context),
            KeyBinding::new("ctrl-.", ToggleFold, context),
            KeyBinding::new("cmd-.", ToggleFold, context),
            KeyBinding::new("ctrl-e", ToggleExport, context),
            KeyBinding::new("cmd-e", ToggleExport, context),
            KeyBinding::new("ctrl-=", ZoomIn, context),
            KeyBinding::new("ctrl-+", ZoomIn, context),
            KeyBinding::new("cmd-=", ZoomIn, context),
            KeyBinding::new("cmd-+", ZoomIn, context),
            KeyBinding::new("ctrl--", ZoomOut, context),
            KeyBinding::new("cmd--", ZoomOut, context),
            KeyBinding::new("ctrl-0", ZoomReset, context),
            KeyBinding::new("cmd-0", ZoomReset, context),
            KeyBinding::new("ctrl-[", GlassMore, context),
            KeyBinding::new("cmd-[", GlassMore, context),
            KeyBinding::new("ctrl-]", GlassLess, context),
            KeyBinding::new("cmd-]", GlassLess, context),
            KeyBinding::new("escape", Escape, context),
        ]);
    }
}

fn fuzzy_matches_command(query: &str, name: &str) -> bool {
    let mut rest = name.chars();
    'query: for q in query.chars() {
        for c in rest.by_ref() {
            if c.eq_ignore_ascii_case(&q) {
                continue 'query;
            }
        }
        return false;
    }
    !query.is_empty()
}

fn image_format_from_extension(ext: &str) -> Option<ImageFormat> {
    match ext.to_ascii_lowercase().as_str() {
        "png" => Some(ImageFormat::Png),
        "jpg" | "jpeg" => Some(ImageFormat::Jpeg),
        "webp" => Some(ImageFormat::Webp),
        "gif" => Some(ImageFormat::Gif),
        "svg" => Some(ImageFormat::Svg),
        "bmp" => Some(ImageFormat::Bmp),
        "tif" | "tiff" => Some(ImageFormat::Tiff),
        "ico" => Some(ImageFormat::Ico),
        _ => None,
    }
}

fn detect_image_format(hint: &str, bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return Some(ImageFormat::Png);
    }
    if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::Webp);
    }
    if bytes.starts_with(b"BM") {
        return Some(ImageFormat::Bmp);
    }
    let prefix = String::from_utf8_lossy(&bytes[..bytes.len().min(256)]);
    let trimmed = prefix.trim_start();
    if trimmed.starts_with("<svg") || (trimmed.starts_with("<?xml") && trimmed.contains("<svg")) {
        return Some(ImageFormat::Svg);
    }
    Path::new(hint)
        .extension()
        .and_then(|e| e.to_str())
        .and_then(image_format_from_extension)
}

fn is_image_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|e| e.to_str())
        .and_then(image_format_from_extension)
        .is_some()
}

fn resolve_local_image_path(url: &str, note_path: Option<&Path>) -> PathBuf {
    let decoded = url.replace("%20", " ");
    if let Some(rest) = decoded.strip_prefix("~/")
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(rest);
    }
    let p = PathBuf::from(&decoded);
    if p.is_absolute() {
        return p;
    }
    if let Some(base) = note_path.and_then(|n| n.parent()) {
        return base.join(p);
    }
    p
}

fn decode_render_image(format: ImageFormat, bytes: Vec<u8>, cx: &App) -> CachedImage {
    let img = gpui::Image::from_bytes(format, bytes);
    match img.to_image_data(cx.svg_renderer()) {
        Ok(render_image) => {
            let sz = render_image.size(0);
            let w = (sz.width.0 as f32).max(1.0);
            let h = (sz.height.0 as f32).max(1.0);
            CachedImage::Loaded {
                image: render_image,
                width: w,
                height: h,
            }
        }
        Err(err) => CachedImage::Error(format!("decode failed · {err}")),
    }
}

pub(crate) fn collect_image_urls(source: &str) -> Vec<String> {
    let mut urls = Vec::new();
    let mut options = ComrakOptions::default();
    options.extension.table = true;
    options.extension.tasklist = true;
    options.extension.strikethrough = true;
    options.extension.footnotes = true;
    let arena = Arena::new();
    let root = comrak::parse_document(&arena, source, &options);
    for node in root.descendants() {
        if let NodeValue::Image(img) = &node.data.borrow().value
            && !urls.contains(&img.url)
        {
            urls.push(img.url.clone());
        }
    }
    urls
}

fn link_at_point(layout: &NoteLayout, local: Point<Pixels>) -> Option<String> {
    for block in &layout.blocks {
        if block.active {
            continue;
        }
        for line in &block.lines {
            if line.links.is_empty() {
                continue;
            }
            let Some(shaped) = &line.shaped else {
                continue;
            };
            let line_h = block.line_height * line.rows as f32;
            let line_top = line.y;
            if local.y < line_top || local.y > line_top + line_h {
                continue;
            }
            let rel = point(local.x - (layout.column_x + line.x), local.y - line_top);
            if let Ok(idx) = shaped.index_for_position(rel, block.line_height) {
                for link in &line.links {
                    if link.display_range.contains(&idx) {
                        return Some(link.url.clone());
                    }
                }
            }
        }
    }
    None
}

impl Focusable for Editor {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl gpui::Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        let vp = window.viewport_size();
        self.last_window_width = vp.width;
        self.last_window_height = vp.height;
        let roles = self.active_roles();
        let glass = self.glass;
        let opacity = self.glass_opacity;
        let (bg_hex, bg_alpha) = roles.ground_bg(glass, opacity);
        let words = self.model.word_count();
        let dirty = self.dirty;
        let is_file = self.file_path().is_some();
        let title = self.title.clone();
        let caret_visible = self.caret_visible;
        let status_echo = self.status_echo.clone();
        let scale = self.font_scale;

        let mut root = div()
            .id("tabula-root")
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(gpui::transparent_black())
            .key_context("Editor")
            .track_focus(&self.focus_handle)
            .cursor(if self.lock.is_some() {
                CursorStyle::Arrow
            } else {
                CursorStyle::IBeam
            })
            .on_action(cx.listener(Self::left))
            .on_action(cx.listener(Self::right))
            .on_action(cx.listener(Self::up))
            .on_action(cx.listener(Self::down))
            .on_action(cx.listener(Self::home))
            .on_action(cx.listener(Self::end))
            .on_action(cx.listener(Self::select_left))
            .on_action(cx.listener(Self::select_right))
            .on_action(cx.listener(Self::select_up))
            .on_action(cx.listener(Self::select_down))
            .on_action(cx.listener(Self::select_home))
            .on_action(cx.listener(Self::select_end))
            .on_action(cx.listener(Self::word_left))
            .on_action(cx.listener(Self::word_right))
            .on_action(cx.listener(Self::select_word_left))
            .on_action(cx.listener(Self::select_word_right))
            .on_action(cx.listener(Self::block_up))
            .on_action(cx.listener(Self::block_down))
            .on_action(cx.listener(Self::select_block_up))
            .on_action(cx.listener(Self::select_block_down))
            .on_action(cx.listener(Self::doc_start))
            .on_action(cx.listener(Self::doc_end))
            .on_action(cx.listener(Self::select_doc_start))
            .on_action(cx.listener(Self::select_doc_end))
            .on_action(cx.listener(Self::delete_word_left))
            .on_action(cx.listener(Self::delete_word_right))
            .on_action(cx.listener(Self::kill_to_line_end))
            .on_action(cx.listener(Self::kill_to_line_start))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::backspace))
            .on_action(cx.listener(Self::delete))
            .on_action(cx.listener(Self::enter))
            .on_action(cx.listener(Self::newline))
            .on_action(cx.listener(Self::indent))
            .on_action(cx.listener(Self::outdent))
            .on_action(cx.listener(Self::page_up))
            .on_action(cx.listener(Self::page_down))
            .on_action(cx.listener(Self::select_page_up))
            .on_action(cx.listener(Self::select_page_down))
            .on_action(cx.listener(Self::toggle_find))
            .on_action(cx.listener(Self::find_next))
            .on_action(cx.listener(Self::find_prev))
            .on_action(cx.listener(Self::lock_store_action))
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::cut))
            .on_action(cx.listener(Self::paste))
            .on_action(cx.listener(Self::undo))
            .on_action(cx.listener(Self::redo))
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::new_note_action))
            .on_action(cx.listener(Self::insert_image_action))
            .on_action(cx.listener(Self::toggle_keymap))
            .on_action(cx.listener(Self::toggle_theme_picker))
            .on_action(cx.listener(Self::toggle_palette))
            .on_action(cx.listener(Self::toggle_all_notes))
            .on_action(cx.listener(Self::toggle_outline))
            .on_action(cx.listener(Self::toggle_fold))
            .on_action(cx.listener(Self::toggle_export))
            .on_action(cx.listener(Self::zoom_in))
            .on_action(cx.listener(Self::zoom_out))
            .on_action(cx.listener(Self::zoom_reset))
            .on_action(cx.listener(Self::glass_more))
            .on_action(cx.listener(Self::glass_less))
            .on_action(cx.listener(Self::escape));

        let input_canvas = |focus_handle: FocusHandle, entity: gpui::Entity<Editor>| {
            gpui::canvas(
                |_, _, _| {},
                move |bounds, _, window, cx| {
                    window.handle_input(
                        &focus_handle,
                        gpui::ElementInputHandler::new(bounds, entity.clone()),
                        cx,
                    );
                },
            )
            .absolute()
            .size_full()
        };

        if let Some(lock) = &self.lock {
            return root
                .child(input_canvas(self.focus_handle.clone(), cx.entity()))
                .child(overlays::passphrase_surface(
                    lock,
                    caret_visible,
                    scale,
                    glass,
                    opacity,
                    roles,
                ));
        }

        if let Overlay::AllNotes(a) = &self.overlay {
            return root
                .on_scroll(cx.listener(Self::on_scroll))
                .child(input_canvas(self.focus_handle.clone(), cx.entity()))
                .child(overlays::all_notes_surface(
                    a,
                    self.last_window_width,
                    self.last_window_height,
                    caret_visible,
                    scale,
                    glass,
                    opacity,
                    roles,
                    cx,
                ));
        }

        let mut body = div()
            .flex()
            .flex_row()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(hex_alpha(bg_hex, bg_alpha))
                    .child(NoteElement(cx.entity())),
            );
        if self.outline_open {
            body = body.child(overlays::outline_pane(
                &self.model,
                scale,
                glass,
                opacity,
                roles,
                cx,
            ));
        }

        root = root
            .on_drop(
                cx.listener(|this, paths: &gpui::ExternalPaths, _window, cx| {
                    if this.lock.is_some() {
                        return;
                    }
                    for path in &paths.0 {
                        if is_image_extension(path) && path.is_file() {
                            this.insert_image_file(path, cx);
                        }
                    }
                }),
            )
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_scroll(cx.listener(Self::on_scroll))
            .child(body)
            .child(overlays::status_line(
                title,
                words,
                dirty,
                is_file,
                status_echo,
                scale,
                glass,
                opacity,
                roles,
                cx,
            ));

        match &self.overlay {
            Overlay::None | Overlay::AllNotes(_) => {}
            Overlay::Keymap => {
                root = root.child(overlays::keymap_overlay(scale, glass, opacity, roles, cx));
            }
            Overlay::ThemePicker { selected } => {
                root = root.child(overlays::theme_picker_overlay(
                    *selected,
                    self.theme,
                    self.noctalia.as_ref(),
                    glass,
                    opacity,
                    scale,
                    roles,
                    cx,
                ));
            }
            Overlay::Palette(p) => {
                root = root.child(overlays::palette_overlay(
                    p,
                    caret_visible,
                    scale,
                    glass,
                    opacity,
                    self.folding,
                    roles,
                    cx,
                ));
            }
            Overlay::ExportPicker { selected } => {
                root = root.child(overlays::export_picker_overlay(
                    *selected,
                    &self.model.source,
                    scale,
                    glass,
                    opacity,
                    roles,
                    cx,
                ));
            }
            Overlay::Find(f) => {
                root = root.child(overlays::find_bar(
                    f,
                    caret_visible,
                    scale,
                    glass,
                    opacity,
                    roles,
                    cx,
                ));
            }
        }
        root
    }
}

// ---- Platform input: the InputHandler seam (IME commits, typed text). ----

impl EntityInputHandler for Editor {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return None;
        }
        let source = &self.model.source;
        let start = offset_from_utf16(source, range_utf16.start);
        let end = offset_from_utf16(source, range_utf16.end).max(start);
        adjusted_range.replace(offset_to_utf16(source, start)..offset_to_utf16(source, end));
        Some(source[start..end].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return None;
        }
        let source = &self.model.source;
        let selection = self.model.selection();
        Some(UTF16Selection {
            range: offset_to_utf16(source, selection.start)..offset_to_utf16(source, selection.end),
            reversed: self.model.caret < self.model.anchor,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return None;
        }
        let source = &self.model.source;
        self.model.marked.as_ref().map(|marked| {
            offset_to_utf16(source, marked.start)..offset_to_utf16(source, marked.end)
        })
    }

    fn unmark_text(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.lock.is_some() || self.overlay != Overlay::None {
            return;
        }
        if self.model.marked.is_some() {
            self.model.ime_commit();
            self.after_edit(window, cx);
        }
    }

    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(lock) = &mut self.lock {
            if !text.is_empty() {
                lock.refused = None;
                if let Some(again) = &mut lock.again {
                    again.push_str(text);
                } else {
                    lock.first.push_str(text);
                }
                cx.notify();
            }
            return;
        }
        if let Overlay::Palette(p) = &mut self.overlay {
            if p.confirming_delete {
                p.confirming_delete = false;
                cx.notify();
                return;
            }
            if !text.is_empty() {
                p.query.push_str(text);
                p.backup_notice = None;
                self.refresh_palette();
                self.reset_caret_blink(cx);
                cx.notify();
            }
            return;
        }
        if let Overlay::AllNotes(a) = &mut self.overlay {
            if !text.is_empty() {
                a.query.push_str(text);
                self.refresh_all_notes();
                self.reset_caret_blink(cx);
                cx.notify();
            }
            return;
        }
        if let Overlay::Find(f) = &mut self.overlay {
            if !text.is_empty() {
                f.query.push_str(text);
                self.update_find_matches(window, cx);
            }
            return;
        }
        if matches!(self.overlay, Overlay::ThemePicker { .. }) {
            if text.eq_ignore_ascii_case("g") {
                self.toggle_glass_surface(window, cx);
            } else if text == "[" || text == "-" {
                self.adjust_glass_opacity(-0.05, window, cx);
            } else if text == "]" || text == "+" || text == "=" {
                self.adjust_glass_opacity(0.05, window, cx);
            }
            return;
        }
        if self.overlay != Overlay::None {
            return;
        }
        let byte_range = range.map(|range| {
            let source = &self.model.source;
            let start = offset_from_utf16(source, range.start);
            let end = offset_from_utf16(source, range.end).max(start);
            start..end
        });
        let cancels_preedit =
            text.is_empty() && byte_range.is_some() && byte_range == self.model.marked;
        self.model.replace_text(byte_range, text);
        if cancels_preedit {
            window.notify_text_input_changed(&self.focus_handle);
            self.after_selection_change(window, cx);
        } else {
            self.after_edit(window, cx);
        }
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        new_text: &str,
        new_selected_range: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal_active() {
            return;
        }
        let byte_range = range.map(|range| {
            let source = &self.model.source;
            let start = offset_from_utf16(source, range.start);
            let end = offset_from_utf16(source, range.end).max(start);
            start..end
        });
        self.model.ime_replace_and_mark(byte_range, new_text);
        if let Some(selected) = new_selected_range {
            let marked_start = self
                .model
                .marked
                .as_ref()
                .map(|m| m.start)
                .unwrap_or(self.model.caret);
            self.model.anchor = marked_start + offset_from_utf16(new_text, selected.start);
            self.model.caret = marked_start + offset_from_utf16(new_text, selected.end);
        }
        window.notify_text_input_changed(&self.focus_handle);
        self.after_selection_change(window, cx);
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        _element_bounds: gpui::Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<gpui::Bounds<Pixels>> {
        let source = &self.model.source;
        let start = offset_from_utf16(source, range_utf16.start);
        let p = self.point_for_offset(start)?;
        Some(gpui::Bounds::new(
            p,
            gpui::size(px(1.), px(leaf::RAW_SIZE * 1.2)),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let index = self.index_for_point(point)?;
        let source = &self.model.source;
        Some(offset_to_utf16(source, index))
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal_active() {
            return;
        }
        let source = &self.model.source;
        let start = offset_from_utf16(source, range_utf16.start);
        let end = offset_from_utf16(source, range_utf16.end).max(start);
        self.model.anchor = start;
        self.model.caret = end;
        cx.notify();
    }

    fn text_length_utf16(
        &mut self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        let source = &self.model.source;
        Some(offset_to_utf16(source, source.len()))
    }

    fn accepts_text_input(&self, _window: &mut Window, _cx: &mut Context<Self>) -> bool {
        self.lock.is_some()
            || matches!(
                self.overlay,
                Overlay::None | Overlay::Palette(_) | Overlay::AllNotes(_) | Overlay::Find(_)
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Modifiers, TestAppContext, size};
    use tempfile::TempDir;

    #[gpui::test]
    fn question_mark_types_into_note_and_ctrl_slash_toggles_keymap(cx: &mut TestAppContext) {
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new("hello", None, cx);
            editor.model.set_caret(5);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_input("?");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.source, "hello?");
            assert_eq!(e.overlay, Overlay::None);
        });

        cx.simulate_keystrokes("ctrl-/");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |e, _| assert_eq!(e.overlay, Overlay::Keymap));

        cx.simulate_keystrokes("escape");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |e, _| assert_eq!(e.overlay, Overlay::None));
    }

    #[gpui::test]
    fn first_launch_passphrase_setup_mismatch_and_unlock(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        cx.update(Editor::bind_keys);

        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |e, _| {
            assert!(e.lock.as_ref().unwrap().choosing);
        });

        // Empty passphrase is refused.
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.lock.as_ref().unwrap().refused, Some(LockRefusal::Empty));
        });

        // Mismatch resets back to first field.
        cx.simulate_input("secret");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("wrong");
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            let l = e.lock.as_ref().unwrap();
            assert_eq!(l.refused, Some(LockRefusal::Mismatch));
            assert!(l.again.is_none());
            assert!(l.first.is_empty());
        });

        // Matching passphrases seal the store and land on a blank leaf.
        cx.simulate_input("secret");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("secret");
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            assert!(e.lock.is_none());
            assert!(e.store.is_some());
            assert!(e.model.source.is_empty());
        });
        assert!(tabula_core::Store::sealed(&db));

        // Lock the first window's store before opening a second window on the same file.
        cx.simulate_keystrokes("ctrl-l");
        editor.read_with(cx, |e, _| assert!(e.store.is_none()));

        // Re-opening against the sealed store prompts to unlock (not choosing).
        let (editor2, cx2) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx2.simulate_resize(size(px(800.), px(600.)));
        cx2.update(|window, cx| window.draw(cx).clear(cx));
        editor2.read_with(cx2, |e, _| {
            assert!(!e.lock.as_ref().unwrap().choosing);
        });

        cx2.simulate_input("nope");
        cx2.simulate_keystrokes("enter");
        editor2.read_with(cx2, |e, _| {
            assert_eq!(e.lock.as_ref().unwrap().refused, Some(LockRefusal::Wrong));
        });

        cx2.simulate_input("secret");
        cx2.simulate_keystrokes("enter");
        editor2.read_with(cx2, |e, _| {
            assert!(e.lock.is_none());
            assert!(e.store.is_some());
        });
    }

    #[gpui::test]
    fn file_mode_defers_unlock_until_palette_and_escape_cancels(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        let file = dir.path().join("note.md");
        std::fs::write(&file, "file content").unwrap();
        cx.update(Editor::bind_keys);

        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(
                Some(("file content".into(), file.clone())),
                Some(db.clone()),
                ThemeId::Gruvbox,
                None,
                cx,
            );
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |e, _| assert!(e.lock.is_none()));
        cx.simulate_keystrokes("ctrl-p");
        editor.read_with(cx, |e, _| {
            let l = e.lock.as_ref().unwrap();
            assert!(l.cancellable);
            assert_eq!(l.then, PendingSurface::Palette);
        });

        cx.simulate_keystrokes("escape");
        editor.read_with(cx, |e, _| {
            assert!(e.lock.is_none());
            assert_eq!(e.model.source, "file content");
        });
    }

    #[gpui::test]
    fn palette_searches_opens_backups_and_deletes_with_confirm(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        let store = tabula_core::Store::open(&db, "pw").unwrap();
        let _id1 = store
            .save_note("# Harbor lights\n\nBoats in the fog.", 100.0)
            .unwrap();
        let id2 = store
            .save_note("# Mountain trail\n\nPine trees.", 200.0)
            .unwrap();
        drop(store);

        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Unlock store.
        cx.simulate_input("pw");
        cx.simulate_keystrokes("enter");

        // Fresh unsaved note: delete is NOT offered.
        cx.simulate_keystrokes("ctrl-p");
        cx.simulate_input("delete");
        editor.read_with(cx, |e, _| {
            let Overlay::Palette(p) = &e.overlay else {
                panic!("palette expected");
            };
            assert!(!p.has_command(PaletteCommand::Delete));
        });

        // Search for "harbor" and open it.
        cx.simulate_keystrokes("escape ctrl-p");
        cx.simulate_input("harbor");
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert!(e.model.source.starts_with("# Harbor lights"));
            assert!(matches!(e.buffer, BufferMode::Store { note_id: Some(_) }));
        });

        // Backup command creates a snapshot file beside notes.db.
        cx.simulate_keystrokes("ctrl-p");
        cx.simulate_input("backup");
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            let Overlay::Palette(p) = &e.overlay else {
                panic!("palette stays open after backup");
            };
            assert!(
                p.backup_notice
                    .as_deref()
                    .is_some_and(|n| n.starts_with("backup · written · "))
            );
        });

        // Delete command: first Enter stands confirm, non-Enter cancels, confirming Enter deletes.
        cx.simulate_keystrokes("escape ctrl-p");
        cx.simulate_input("delete");
        editor.read_with(cx, |e, _| {
            let Overlay::Palette(p) = &e.overlay else {
                panic!();
            };
            assert!(p.has_command(PaletteCommand::Delete));
            assert!(!p.confirming_delete);
        });
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            let Overlay::Palette(p) = &e.overlay else {
                panic!();
            };
            assert!(p.confirming_delete);
        });
        // Non-Enter cancels confirm without deleting.
        cx.simulate_input("x");
        editor.read_with(cx, |e, _| {
            let Overlay::Palette(p) = &e.overlay else {
                panic!();
            };
            assert!(!p.confirming_delete);
        });
        // Confirming Enter deletes and lands on a blank leaf.
        cx.simulate_keystrokes("enter enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert!(e.model.source.is_empty());
            assert_eq!(e.buffer, BufferMode::Store { note_id: None });
            assert_eq!(e.store.as_ref().unwrap().note_count().unwrap(), 1);
            assert!(e.store.as_ref().unwrap().note_source(id2).is_ok());
        });
    }

    #[gpui::test]
    fn theme_picker_navigates_applies_and_persists(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("config");
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::with_theme("hello", None, ThemeId::Gruvbox, Some(cfg.clone()), cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_keystrokes("ctrl-t");
        editor.read_with(cx, |e, _| {
            assert_eq!(
                e.overlay,
                Overlay::ThemePicker {
                    selected: ThemeId::Gruvbox.position()
                }
            );
        });

        cx.simulate_keystrokes("down enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert_eq!(e.theme, ThemeId::CatppuccinMocha);
        });
        assert_eq!(config::load_config(&cfg).theme, ThemeId::CatppuccinMocha);

        // Pressing 'g' inside ThemePicker toggles glass surface and persists it.
        cx.simulate_keystrokes("ctrl-t g escape");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert!(!e.glass);
        });
        assert!(!config::load_config(&cfg).glass);

        // Adjusting glass opacity with Ctrl+[ and Ctrl+] persists it.
        cx.simulate_keystrokes("ctrl-[");
        editor.read_with(cx, |e, _| {
            assert!(e.glass);
            assert!((e.glass_opacity - (config::DEFAULT_GLASS_OPACITY - 0.05)).abs() < 0.01);
        });
        assert!(
            (config::load_config(&cfg).glass_opacity - (config::DEFAULT_GLASS_OPACITY - 0.05))
                .abs()
                < 0.01
        );
        cx.simulate_keystrokes("ctrl-]");
        editor.read_with(cx, |e, _| {
            assert!((e.glass_opacity - config::DEFAULT_GLASS_OPACITY).abs() < 0.01);
        });

        // Opening and pressing Esc leaves theme unchanged.
        cx.simulate_keystrokes("ctrl-t down escape");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert_eq!(e.theme, ThemeId::CatppuccinMocha);
        });
    }

    #[gpui::test]
    fn clicking_task_checkbox_toggles_without_opening_raw_source(cx: &mut TestAppContext) {
        let source = "Intro\n\n- [ ] Check the tide\n- [x] Mark the route";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new(source, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let cb_center = editor.read_with(cx, |e, _| {
            let layout = e.last_layout.as_ref().unwrap();
            let cb = &layout.blocks[1].checkboxes[0];
            assert!(!cb.done);
            cb.bounds.center()
        });

        cx.simulate_click(cb_center, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |e, _| {
            assert_eq!(
                e.model.source,
                "Intro\n\n- [x] Check the tide\n- [x] Mark the route"
            );
            assert_eq!(e.model.active_block(), 0);
        });

        cx.simulate_keystrokes("ctrl-z");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.source, source);
        });
    }

    #[gpui::test]
    fn file_chip_and_debounced_autosave(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("note.md");
        std::fs::write(&file, "hello").unwrap();
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new("hello", Some(file.clone()), cx);
            editor.model.set_caret(5);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        if cfg!(debug_assertions) {
            assert!(cx.debug_bounds("file-chip").is_some());
        }

        cx.simulate_input("!");
        editor.read_with(cx, |e, _| assert!(e.dirty));
        cx.executor()
            .advance_clock(AUTOSAVE_DEBOUNCE + Duration::from_millis(50));
        cx.run_until_parked();

        editor.read_with(cx, |e, _| assert!(!e.dirty));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "hello!");
    }

    #[gpui::test]
    fn zoom_in_out_reset_persists_font_scale(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("config");
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app_with_config(
                Some(("hello".into(), dir.path().join("n.md"))),
                None,
                config::AppConfig::default(),
                Some(cfg.clone()),
                cx,
            );
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let lh_base = editor.read_with(cx, |e, _| {
            e.last_layout.as_ref().unwrap().blocks[0].line_height
        });

        cx.simulate_keystrokes("ctrl-= ctrl-=");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let lh_zoomed = editor.read_with(cx, |e, _| {
            assert!((e.font_scale - 1.2).abs() < 0.01);
            e.last_layout.as_ref().unwrap().blocks[0].line_height
        });
        assert!(lh_zoomed > lh_base);
        assert!((config::load_config(&cfg).font_scale - 1.2).abs() < 0.01);

        cx.simulate_keystrokes("ctrl--");
        editor.read_with(cx, |e, _| assert!((e.font_scale - 1.1).abs() < 0.01));

        cx.simulate_keystrokes("ctrl-0");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |e, _| {
            assert_eq!(e.font_scale, 1.0);
            assert_eq!(
                e.last_layout.as_ref().unwrap().blocks[0].line_height,
                lh_base
            );
        });
    }

    #[gpui::test]
    fn caret_blink_toggles_visibility_and_resets_on_input(cx: &mut TestAppContext) {
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new("hello", None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |e, _| assert!(e.caret_visible));
        cx.executor()
            .advance_clock(CARET_BLINK_INTERVAL + Duration::from_millis(10));
        cx.run_until_parked();
        editor.read_with(cx, |e, _| assert!(!e.caret_visible));

        cx.simulate_input("!");
        editor.read_with(cx, |e, _| assert!(e.caret_visible));
    }

    #[gpui::test]
    fn all_notes_filters_selects_and_opens_note(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        let store = tabula_core::Store::open(&db, "pw").unwrap();
        store
            .save_note("---\ntags: [wax]\n---\n# Wax note\n\nBody", 100.0)
            .unwrap();
        store.save_note("# Harbor note\n\nWater", 200.0).unwrap();
        drop(store);

        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_input("pw");
        cx.simulate_keystrokes("enter");

        cx.simulate_keystrokes("ctrl-o");
        editor.read_with(cx, |e, _| {
            let Overlay::AllNotes(a) = &e.overlay else {
                panic!("all notes expected");
            };
            assert_eq!(a.total, 2);
            assert_eq!(a.rows.len(), 2);
        });

        cx.simulate_input("wax");
        editor.read_with(cx, |e, _| {
            let Overlay::AllNotes(a) = &e.overlay else {
                panic!();
            };
            assert_eq!(a.rows.len(), 1);
            assert_eq!(a.rows[0].title, "Wax note");
        });

        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert!(e.model.source.contains("# Wax note"));
        });
    }

    #[gpui::test]
    fn outline_pane_tracks_active_heading_and_jumps_on_click(cx: &mut TestAppContext) {
        let source = "# First\n\nBody one\n\n## Second\n\nBody two";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new(source, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(960.), px(640.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_keystrokes("ctrl-shift-o");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |e, _| assert!(e.outline_open));

        if cfg!(debug_assertions) {
            let row = cx.debug_bounds("outline-row-1").unwrap();
            cx.simulate_click(row.center(), Modifiers::default());
            editor.read_with(cx, |e, _| {
                assert_eq!(e.model.caret, source.find("## Second").unwrap());
            });
        }

        cx.simulate_keystrokes("escape");
        editor.read_with(cx, |e, _| assert!(!e.outline_open));
    }

    const FOLD_SOURCE: &str = "# Visit\n\nIntake notes.\n\n## History\n\nLow back pain, two weeks.\n\n## Exam\n\nFlexion limited.";

    /// The source text of every block the last paint laid out, in note order.
    fn laid_out_text(e: &Editor) -> Vec<String> {
        let layout = e.last_layout.as_ref().unwrap();
        layout
            .blocks
            .iter()
            .map(|b| e.model.source[b.span.content.clone()].to_owned())
            .collect()
    }

    /// The source of every laid-out block that carries a fold marker, in note order.
    fn marked_headings(e: &Editor) -> Vec<String> {
        let layout = e.last_layout.as_ref().unwrap();
        layout
            .blocks
            .iter()
            .filter(|b| b.fold_marker.is_some())
            .map(|b| e.model.source[b.span.content.clone()].to_owned())
            .collect()
    }

    #[gpui::test]
    fn every_heading_with_a_section_carries_a_marker_that_folds_it(cx: &mut TestAppContext) {
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(FOLD_SOURCE, None, cx);
            editor
                .model
                .set_caret(FOLD_SOURCE.find("Low back").unwrap());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(960.), px(640.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let history = FOLD_SOURCE.find("## History").unwrap();

        // Unfolded, every heading with a section already carries its ▾, and nothing else does.
        editor.read_with(cx, |e, _| {
            assert_eq!(marked_headings(e), vec!["# Visit", "## History", "## Exam"]);
            let layout = e.last_layout.as_ref().unwrap();
            let marker = layout.blocks[2].fold_marker.unwrap();
            assert!(
                marker.origin.x < layout.column_x,
                "the marker sits in the gutter"
            );
            assert_eq!(
                layout.blocks[2].gutter_labels.len(),
                1,
                "no count while open"
            );
        });

        cx.simulate_keystrokes("ctrl-.");
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let marker = editor.read_with(cx, |e, _| {
            assert_eq!(
                e.model.caret,
                history + "## History".len(),
                "up on the heading"
            );
            assert_eq!(e.model.source, FOLD_SOURCE, "folding writes nothing");
            assert_eq!(
                laid_out_text(e),
                vec![
                    "# Visit",
                    "Intake notes.",
                    "## History",
                    "## Exam",
                    "Flexion limited."
                ]
            );
            assert_eq!(marked_headings(e), vec!["# Visit", "## History", "## Exam"]);
            let heading = &e.last_layout.as_ref().unwrap().blocks[2];
            assert_eq!(heading.gutter_labels.len(), 2, "the ▸ and the block count");
            heading.fold_marker.unwrap().center()
        });

        // A click on the marker opens the fold, and the marker stays for the next one.
        cx.simulate_click(marker, Modifiers::default());
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |e, _| {
            assert!(!e.model.is_folded(history));
            assert_eq!(laid_out_text(e).len(), 6, "the section is back");
            assert_eq!(marked_headings(e), vec!["# Visit", "## History", "## Exam"]);
        });
        cx.simulate_click(marker, Modifiers::default());
        editor.read_with(cx, |e, _| assert!(e.model.is_folded(history)));
    }

    #[gpui::test]
    fn folding_turned_off_from_the_palette_opens_every_fold(cx: &mut TestAppContext) {
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(FOLD_SOURCE, None, cx);
            editor.model.set_caret(FOLD_SOURCE.find("## Exam").unwrap());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(960.), px(640.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_keystrokes("ctrl-.");
        let exam = FOLD_SOURCE.find("## Exam").unwrap();
        editor.read_with(cx, |e, _| assert!(e.folding && e.model.is_folded(exam)));

        cx.simulate_keystrokes("ctrl-p");
        cx.simulate_input("folding");
        editor.read_with(cx, |e, _| {
            let Overlay::Palette(p) = &e.overlay else {
                panic!("palette expected");
            };
            assert!(p.has_command(PaletteCommand::ToggleFolding));
        });
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert!(!e.folding);
            assert!(!e.model.is_folded(exam), "off leaves no fold behind");
        });

        // Off, no heading carries a marker and the chord folds nothing.
        cx.update(|window, cx| window.draw(cx).clear(cx));
        editor.read_with(cx, |e, _| assert!(marked_headings(e).is_empty()));
        cx.simulate_keystrokes("ctrl-.");
        editor.read_with(cx, |e, _| assert!(!e.model.is_folded(exam)));

        cx.simulate_keystrokes("ctrl-p");
        cx.simulate_input("folding");
        cx.simulate_keystrokes("enter ctrl-.");
        editor.read_with(cx, |e, _| assert!(e.folding && e.model.is_folded(exam)));
    }

    #[gpui::test]
    fn export_markdown_verbatim_in_place_for_file_note_and_pdf_to_path(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("note.md");
        let source = "# Harbor lights\n\nCalm sea.";
        std::fs::write(&file, source).unwrap();

        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new(source, Some(file.clone()), cx);
            editor.model.set_caret(source.len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_input("!");
        cx.simulate_keystrokes("ctrl-e");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::ExportPicker { selected: 0 });
        });
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert_eq!(
                e.status_echo.as_ref().map(|(l, _)| l.as_str()),
                Some("in place")
            );
        });
        assert_eq!(
            std::fs::read_to_string(&file).unwrap(),
            format!("{source}!")
        );

        let pdf_dest = dir.path().join("out.pdf");
        editor.update(cx, |e, _| {
            e.export_to_path(ExportKind::Pdf, &pdf_dest).unwrap();
        });
        let pdf_bytes = std::fs::read(&pdf_dest).unwrap();
        assert!(pdf_bytes.starts_with(b"%PDF-"));
    }

    #[gpui::test]
    fn ctrl_n_and_palette_create_new_notes(cx: &mut TestAppContext) {
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // Unlock / create store.
        cx.simulate_input("pw");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("pw");
        cx.simulate_keystrokes("enter");

        // Write Note 1 and press Ctrl+N.
        cx.simulate_input("# Note one\n\nBody one.");
        cx.simulate_keystrokes("ctrl-n");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.source, "");
            assert_eq!(e.buffer, BufferMode::Store { note_id: None });
            assert_eq!(e.store.as_ref().unwrap().note_count().unwrap(), 1);
        });

        // Create Note 2 from Palette query.
        cx.simulate_keystrokes("ctrl-p");
        cx.simulate_input("Harbor sketch");
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert_eq!(e.model.source, "# Harbor sketch\n\n");
        });
    }

    #[gpui::test]
    fn pasting_image_stores_sealed_asset_and_renders_image(cx: &mut TestAppContext) {
        const TINY_PNG: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        let dir = tempfile::TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_input("pw");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("pw");
        cx.simulate_keystrokes("enter");

        let clip_img = gpui::Image {
            format: ImageFormat::Png,
            bytes: TINY_PNG.to_vec(),
            id: 42,
        };
        cx.write_to_clipboard(ClipboardItem::new_image(&clip_img));
        cx.simulate_keystrokes("ctrl-v");
        cx.update(|window, cx| window.draw(cx).clear(cx));

        editor.read_with(cx, |e, _| {
            assert!(e.model.source.contains("![image](tabula-asset://"));
            assert_eq!(e.store.as_ref().unwrap().list_asset_ids().unwrap().len(), 1);
            let layout = e.last_layout.as_ref().unwrap();
            let img_block = layout
                .blocks
                .iter()
                .find(|b| b.span.kind == BlockKind::Image)
                .expect("image block laid out");
            assert_eq!(img_block.images.len(), 1);
        });
    }

    #[gpui::test]
    fn emacs_and_word_shortcuts_work_in_editor_and_palette(cx: &mut TestAppContext) {
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new("one two three", None, cx);
            editor.model.set_caret("one two three".len());
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_keystrokes("ctrl-left");
        editor.read_with(cx, |e, _| {
            assert_eq!(&e.model.source[e.model.caret..], "three");
        });
        cx.simulate_keystrokes("ctrl-k");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.source, "one two ");
        });
        cx.simulate_keystrokes("ctrl-w");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.source, "one ");
        });
        cx.simulate_keystrokes("ctrl-u");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.source, "");
        });
    }

    #[gpui::test]
    fn modal_and_lock_isolate_editor_actions_and_support_paste(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        let store = tabula_core::Store::open(&db, "pw").unwrap();
        store.save_note("# Harbor note\n\nBody", 100.0).unwrap();
        drop(store);

        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            editor.model.source = "keep me".to_owned();
            editor.model.set_caret(4);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        // While LockPrompt is open, Ctrl+A / Ctrl+X / Left / Right must not touch the buffer.
        cx.simulate_keystrokes("ctrl-a ctrl-x left right");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.source, "keep me");
            assert_eq!(e.model.caret, 4);
        });

        // Pasting passphrase into LockPrompt unlocks the store.
        cx.write_to_clipboard(ClipboardItem::new_string("pw\n".to_owned()));
        cx.simulate_keystrokes("ctrl-v enter");
        editor.read_with(cx, |e, _| {
            assert!(e.lock.is_none());
            assert!(e.store.is_some());
        });

        // Open Palette: Ctrl+A / Ctrl+X must not touch underlying buffer; whitespace query
        // keeps showing hits; pasting appends single-line query.
        cx.simulate_keystrokes("ctrl-p");
        cx.simulate_keystrokes("ctrl-a ctrl-x");
        cx.simulate_input("   ");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.source, "keep me");
            let Overlay::Palette(p) = &e.overlay else {
                panic!("palette expected");
            };
            assert_eq!(p.hits.len(), 1);
        });
        cx.write_to_clipboard(ClipboardItem::new_string("Harbor\n".to_owned()));
        cx.simulate_keystrokes("ctrl-v");
        editor.read_with(cx, |e, _| {
            let Overlay::Palette(p) = &e.overlay else {
                panic!("palette expected");
            };
            assert!(p.query.contains("Harbor"));
            assert!(!p.query.contains('\n'));
        });
    }

    #[gpui::test]
    fn noop_backspace_and_undo_do_not_mark_buffer_dirty(cx: &mut TestAppContext) {
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new("hello", None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_keystrokes("backspace ctrl-z");
        editor.read_with(cx, |e, _| {
            assert!(!e.dirty);
            assert_eq!(e.model.source, "hello");
        });
    }

    #[gpui::test]
    fn find_bar_highlights_and_steps_through_matches(cx: &mut TestAppContext) {
        let source = "Harbor one\n\nTwo harbors\n\nThree HARBOR";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new(source, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_keystrokes("ctrl-f");
        cx.simulate_input("harbor");
        editor.read_with(cx, |e, _| {
            let Overlay::Find(f) = &e.overlay else {
                panic!("find bar expected");
            };
            assert_eq!(f.matches.len(), 3);
            assert_eq!(f.current, 0);
            assert_eq!(e.model.caret, 0);
        });

        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            let Overlay::Find(f) = &e.overlay else {
                panic!();
            };
            assert_eq!(f.current, 1);
            assert_eq!(e.model.caret, source.find("harbors").unwrap());
        });

        cx.simulate_keystrokes("shift-enter");
        editor.read_with(cx, |e, _| {
            let Overlay::Find(f) = &e.overlay else {
                panic!();
            };
            assert_eq!(f.current, 0);
            assert_eq!(e.model.caret, 0);
        });

        cx.simulate_keystrokes("escape");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.overlay, Overlay::None);
            assert_eq!(e.model.caret, 0);
        });
    }

    #[gpui::test]
    fn tab_outdent_and_smart_enter_work_in_editor(cx: &mut TestAppContext) {
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let mut editor = Editor::new("- first", None, cx);
            editor.model.set_caret(7);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| assert_eq!(e.model.source, "- first\n- "));
        cx.simulate_keystrokes("tab");
        editor.read_with(cx, |e, _| assert_eq!(e.model.source, "- first\n  - "));
        cx.simulate_keystrokes("shift-tab");
        editor.read_with(cx, |e, _| assert_eq!(e.model.source, "- first\n- "));
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| assert_eq!(e.model.source, "- first\n"));
    }

    #[gpui::test]
    fn double_and_triple_click_select_word_and_line(cx: &mut TestAppContext) {
        let source = "alpha beta gamma";
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::new(source, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        let beta_pt = editor.read_with(cx, |e, _| {
            e.point_for_offset(source.find("beta").unwrap() + 1)
                .unwrap()
                + point(px(0.), px(2.))
        });
        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: beta_pt,
            click_count: 2,
            ..Default::default()
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: beta_pt,
            click_count: 2,
            ..Default::default()
        });
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.selected_text(), "beta");
        });

        cx.simulate_event(MouseDownEvent {
            button: MouseButton::Left,
            position: beta_pt,
            click_count: 3,
            ..Default::default()
        });
        cx.simulate_event(MouseUpEvent {
            button: MouseButton::Left,
            position: beta_pt,
            click_count: 3,
            ..Default::default()
        });
        editor.read_with(cx, |e, _| {
            assert_eq!(e.model.selected_text(), "alpha beta gamma");
        });
    }

    #[gpui::test]
    fn lock_store_rekey_and_delete_asset_gc_work_end_to_end(cx: &mut TestAppContext) {
        const TINY_PNG: &[u8] = &[
            0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00,
            0x00, 0x1f, 0x15, 0xc4, 0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78,
            0x9c, 0x63, 0x00, 0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00,
            0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae, 0x42, 0x60, 0x82,
        ];
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(600.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_input("pw1");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("pw1");
        cx.simulate_keystrokes("enter");

        // Paste an image, save the note, then delete it -> asset is GC'd automatically.
        let clip_img = gpui::Image {
            format: ImageFormat::Png,
            bytes: TINY_PNG.to_vec(),
            id: 7,
        };
        cx.write_to_clipboard(ClipboardItem::new_image(&clip_img));
        cx.simulate_keystrokes("ctrl-v ctrl-s");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.store.as_ref().unwrap().list_asset_ids().unwrap().len(), 1);
        });
        cx.simulate_keystrokes("ctrl-p");
        cx.simulate_input("delete");
        cx.simulate_keystrokes("enter enter");
        editor.read_with(cx, |e, _| {
            assert_eq!(e.store.as_ref().unwrap().list_asset_ids().unwrap().len(), 0);
        });

        // Re-key via Palette `change passphrase`.
        cx.simulate_keystrokes("ctrl-p");
        cx.simulate_input("change passphrase");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("pw2");
        cx.simulate_keystrokes("enter");
        cx.simulate_input("pw2");
        cx.simulate_keystrokes("enter");

        // Lock store via Ctrl+L, then unlock with the new passphrase.
        cx.simulate_keystrokes("ctrl-l");
        editor.read_with(cx, |e, _| {
            assert!(e.store.is_none());
            assert!(e.lock.is_some());
        });
        cx.simulate_input("pw2");
        cx.simulate_keystrokes("enter");
        editor.read_with(cx, |e, _| {
            assert!(e.store.is_some());
            assert!(e.lock.is_none());
        });
    }

    #[gpui::test]
    fn all_notes_scrolls_selection_into_view(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let db = dir.path().join("notes.db");
        let store = tabula_core::Store::open(&db, "pw").unwrap();
        for i in 0..30 {
            store
                .save_note(&format!("# Note {i:02}\n\nBody"), 100.0 + i as f64)
                .unwrap();
        }
        drop(store);

        cx.update(Editor::bind_keys);
        let (editor, cx) = cx.add_window_view(|window, cx| {
            let editor = Editor::open_app(None, Some(db.clone()), ThemeId::Gruvbox, None, cx);
            window.focus(&editor.focus_handle, cx);
            editor
        });
        cx.simulate_resize(size(px(800.), px(420.)));
        cx.update(|window, cx| window.draw(cx).clear(cx));

        cx.simulate_input("pw");
        cx.simulate_keystrokes("enter ctrl-o");
        for _ in 0..15 {
            cx.simulate_keystrokes("down");
        }
        editor.read_with(cx, |e, _| {
            let Overlay::AllNotes(a) = &e.overlay else {
                panic!("all notes expected");
            };
            assert_eq!(a.selected, 15);
            assert!(
                a.scroll_offset > 0,
                "scroll_offset must advance with selection"
            );
        });
    }
}
