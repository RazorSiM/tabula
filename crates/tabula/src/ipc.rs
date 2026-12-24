//! GPUI-side Unix socket IPC server, event bus, and request dispatcher.

use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gpui::{Context, Window, WindowBackgroundAppearance};
use serde_json::{Value, json};
use tabula_core::ipc::{
    ActiveNoteSummary, AppearanceDto, AppearanceParams, AppendParams, CreateParams, DeleteParams,
    ErrorCode, Event, OpenParams, OverlayParams, PROTOCOL_VERSION, Request, Response,
    SUPPORTED_OPS, StatusResult, UpdateParams, apply_append_or_prepend, bind_socket,
    build_new_note_source, execute_store_op, map_store_error, parse_params, round_opacity,
    verify_peer_uid,
};

use crate::config;
use crate::editor::{BufferMode, Editor, FindState, Overlay, PaletteState};
use crate::theme::ThemeId;

const MAX_LINE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_CONCURRENT_CLIENTS: usize = 32;
const EVENT_CHANNEL_CAPACITY: usize = 64;
const CLIENT_READ_TIMEOUT: Duration = Duration::from_secs(30);

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

/// Thread-safe fan-out bus for pushing [`Event`]s to `events.subscribe` clients.
#[derive(Clone, Default)]
pub struct IpcEventBus {
    subscribers: Arc<Mutex<Vec<mpsc::SyncSender<Event>>>>,
}

impl IpcEventBus {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn subscribe(&self) -> mpsc::Receiver<Event> {
        let (tx, rx) = mpsc::sync_channel(EVENT_CHANNEL_CAPACITY);
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.push(tx);
        }
        rx
    }

    pub fn emit(&self, event: impl Into<String>, data: Value) {
        let ev = Event {
            event: event.into(),
            ts: now_secs(),
            data,
        };
        if let Ok(mut subs) = self.subscribers.lock() {
            subs.retain(|tx| match tx.try_send(ev.clone()) {
                Ok(()) => true,
                Err(mpsc::TrySendError::Full(_)) | Err(mpsc::TrySendError::Disconnected(_)) => {
                    false
                }
            });
        }
    }
}

/// One request queued from a socket client for execution on the GPUI main thread.
pub struct PendingRequest {
    pub req: Request,
    pub reply: mpsc::SyncSender<Response>,
}

/// Owns the bound Unix socket and its background accept thread.
pub struct IpcServer {
    socket_path: PathBuf,
    events: IpcEventBus,
    shutdown: Arc<AtomicBool>,
}

impl IpcServer {
    pub fn start(
        socket_path: PathBuf,
    ) -> std::io::Result<(Self, IpcEventBus, async_channel::Receiver<PendingRequest>)> {
        let listener = bind_socket(&socket_path)?;
        let (tx, rx) = async_channel::unbounded::<PendingRequest>();
        let events = IpcEventBus::new();
        let shutdown = Arc::new(AtomicBool::new(false));

        let thread_events = events.clone();
        let thread_shutdown = Arc::clone(&shutdown);
        std::thread::Builder::new()
            .name("tabula-ipc".to_owned())
            .spawn(move || accept_loop(listener, tx, thread_events, thread_shutdown))
            .map_err(std::io::Error::other)?;

        let server = Self {
            socket_path,
            events: events.clone(),
            shutdown,
        };
        Ok((server, events, rx))
    }

    pub fn shutdown_and_cleanup(&self) {
        if !self.shutdown.swap(true, Ordering::SeqCst) {
            self.events.emit("app.closing", json!({}));
            // Wake the blocking `accept()` in `accept_loop`, then remove the socket file.
            let _ = UnixStream::connect(&self.socket_path);
            let _ = std::fs::remove_file(&self.socket_path);
        }
    }
}

impl Drop for IpcServer {
    fn drop(&mut self) {
        self.shutdown_and_cleanup();
    }
}

struct ClientGuard(Arc<AtomicUsize>);

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn accept_loop(
    listener: UnixListener,
    tx: async_channel::Sender<PendingRequest>,
    events: IpcEventBus,
    shutdown: Arc<AtomicBool>,
) {
    let active_clients = Arc::new(AtomicUsize::new(0));
    for incoming in listener.incoming() {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        let Ok(stream) = incoming else {
            break;
        };
        if verify_peer_uid(&stream).is_err() {
            continue;
        }
        let prev = active_clients.fetch_add(1, Ordering::AcqRel);
        if prev >= MAX_CONCURRENT_CLIENTS {
            active_clients.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let guard = ClientGuard(Arc::clone(&active_clients));
        let tx = tx.clone();
        let events = events.clone();
        let shutdown = Arc::clone(&shutdown);
        std::thread::spawn(move || {
            let _guard = guard;
            handle_client(stream, tx, events, shutdown);
        });
    }
}

fn read_capped_line<R: BufRead>(reader: &mut R, buf: &mut String) -> std::io::Result<usize> {
    buf.clear();
    let mut limited = reader.take(MAX_LINE_BYTES + 1);
    let n = limited.read_line(buf)?;
    if n as u64 > MAX_LINE_BYTES {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "request line exceeds maximum size",
        ));
    }
    Ok(n)
}

fn handle_client(
    stream: UnixStream,
    tx: async_channel::Sender<PendingRequest>,
    events: IpcEventBus,
    shutdown: Arc<AtomicBool>,
) {
    let _ = stream.set_read_timeout(Some(CLIENT_READ_TIMEOUT));
    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    loop {
        if shutdown.load(Ordering::SeqCst) {
            break;
        }
        match read_capped_line(&mut reader, &mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::InvalidData => {
                let resp = Response::err(0, ErrorCode::InvalidParams, e.to_string());
                let _ = write_json_line(&mut writer, &resp);
                break;
            }
            Err(_) => break,
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let req: Request = match serde_json::from_str(trimmed) {
            Ok(r) => r,
            Err(err) => {
                let resp =
                    Response::err(0, ErrorCode::InvalidParams, format!("invalid json: {err}"));
                if write_json_line(&mut writer, &resp).is_err() {
                    break;
                }
                continue;
            }
        };

        if req.op == "events.subscribe" {
            let rx = events.subscribe();
            let ack = Response::ok(req.id, json!({"subscribed": true}));
            if write_json_line(&mut writer, &ack).is_err() {
                break;
            }
            for ev in rx {
                if write_json_line(&mut writer, &ev).is_err() || ev.event == "app.closing" {
                    break;
                }
            }
            break;
        }

        let req_id = req.id;
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if tx
            .send_blocking(PendingRequest {
                req,
                reply: reply_tx,
            })
            .is_err()
        {
            let resp = Response::err(req_id, ErrorCode::Internal, "editor shutting down");
            let _ = write_json_line(&mut writer, &resp);
            break;
        }
        let resp = reply_rx.recv().unwrap_or_else(|_| {
            Response::err(req_id, ErrorCode::Internal, "editor dropped request")
        });
        if write_json_line(&mut writer, &resp).is_err() {
            break;
        }
    }
}

fn write_json_line<T: serde::Serialize>(writer: &mut UnixStream, value: &T) -> std::io::Result<()> {
    let mut raw = serde_json::to_string(value).map_err(std::io::Error::other)?;
    raw.push('\n');
    writer.write_all(raw.as_bytes())?;
    writer.flush()
}

fn active_note_id(editor: &Editor) -> Option<i64> {
    match editor.buffer {
        BufferMode::Store { note_id } => note_id,
        BufferMode::File(_) => None,
    }
}

fn result_or_err(id: u64, res: Result<Value, (ErrorCode, String)>) -> Response {
    match res {
        Ok(val) => Response::ok(id, val),
        Err((code, msg)) => Response::err(id, code, msg),
    }
}

/// Dispatches one IPC [`Request`] against the live [`Editor`] on the GPUI main thread.
///
/// Returns `(response, should_quit)` so the caller can send the response to the socket
/// client before exiting the GPUI event loop.
pub fn dispatch_request(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
    req: &Request,
) -> (Response, bool) {
    let id = req.id;
    let params = &req.params;
    match req.op.as_str() {
        "system.hello" => (
            Response::ok(
                id,
                json!({
                    "protocol_version": PROTOCOL_VERSION,
                    "app_version": env!("CARGO_PKG_VERSION"),
                    "pid": std::process::id(),
                    "capabilities": SUPPORTED_OPS,
                }),
            ),
            false,
        ),
        "store.status" => (
            result_or_err(
                id,
                serde_json::to_value(build_status(editor))
                    .map_err(|e| (ErrorCode::Internal, e.to_string())),
            ),
            false,
        ),
        "store.lock" => match editor.lock_store_sync(cx) {
            Ok(()) => (Response::ok(id, json!({"locked": true})), false),
            Err(msg) => (Response::err(id, ErrorCode::Internal, msg), false),
        },
        "window.focus" => {
            window.activate_window();
            cx.activate(true);
            (Response::ok(id, json!({"focused": true})), false)
        }
        "window.quit" => {
            editor.flush_and_gc();
            window.remove_window();
            (Response::ok(id, json!({"quitting": true})), true)
        }
        "ui.appearance" => (
            result_or_err(id, handle_appearance(editor, window, cx, params)),
            false,
        ),
        _ => {
            if matches!(editor.buffer, BufferMode::File(_)) && editor.store.is_none() {
                return (
                    Response::err(
                        id,
                        ErrorCode::UnsupportedInFileMode,
                        "operation requires Store mode",
                    ),
                    false,
                );
            }
            if editor.lock.is_some() || editor.store.is_none() {
                return (
                    Response::err(id, ErrorCode::Locked, "store is sealed"),
                    false,
                );
            }
            let res = match req.op.as_str() {
                "notes.list" | "notes.search" | "notes.get" | "notes.export" => {
                    editor.flush().map_err(map_store_error).and_then(|()| {
                        let store = editor.store.as_ref().unwrap();
                        execute_store_op(
                            store,
                            &req.op,
                            params,
                            active_note_id(editor),
                            now_secs(),
                            crate::fonts::EMBEDDED_FONTS,
                        )
                    })
                }
                "notes.open" => handle_notes_open(editor, window, cx, params),
                "notes.create" => handle_notes_create(editor, window, cx, params),
                "notes.append" => handle_notes_append(editor, cx, params, false),
                "notes.prepend" => handle_notes_append(editor, cx, params, true),
                "notes.update" => handle_notes_update(editor, cx, params),
                "notes.delete" => handle_notes_delete(editor, cx, params),
                "ui.overlay" => handle_overlay(editor, window, cx, params),
                _ => Err((ErrorCode::InvalidParams, format!("unknown op '{}'", req.op))),
            };
            (result_or_err(id, res), false)
        }
    }
}

fn build_status(editor: &Editor) -> StatusResult {
    let state = if matches!(editor.buffer, BufferMode::File(_)) && editor.store.is_none() {
        "file"
    } else if editor.lock.is_some() || editor.store.is_none() {
        "locked"
    } else {
        "unlocked"
    };
    let active_note = if state == "unlocked" {
        active_note_id(editor).map(|id| ActiveNoteSummary {
            id,
            title: editor.title.to_string(),
        })
    } else {
        None
    };
    let note_count = if state == "unlocked" {
        editor.store.as_ref().and_then(|s| s.note_count().ok())
    } else {
        None
    };
    StatusResult {
        running: true,
        state: state.to_owned(),
        active_note,
        note_count,
        theme: Some(editor.theme.name().to_owned()),
        glass: Some(editor.glass),
        glass_opacity: Some(round_opacity(editor.glass_opacity)),
    }
}

fn handle_notes_open(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
    params: &Value,
) -> Result<Value, (ErrorCode, String)> {
    let p: OpenParams = parse_params(params)?;
    let note_id = p.id.resolve(active_note_id(editor))?;
    editor.flush().map_err(map_store_error)?;
    let source = editor
        .store
        .as_ref()
        .ok_or((ErrorCode::Locked, "store is sealed".to_owned()))?
        .note_source(note_id)
        .map_err(map_store_error)?;
    let target_offset = p.heading.as_deref().and_then(|q| {
        let q_lower = q.trim().to_lowercase();
        let blocks = tabula_core::split_blocks(&source);
        tabula_core::headings(&blocks)
            .into_iter()
            .find(|(_, h)| h.text.to_lowercase().contains(&q_lower))
            .map(|(offset, _)| offset)
    });
    editor.load_buffer(
        source,
        BufferMode::Store {
            note_id: Some(note_id),
        },
        false,
        false,
        cx,
    );
    if let Some(offset) = target_offset {
        editor.model.set_caret(offset);
        editor.reveal_caret = true;
        cx.notify();
    }
    if p.focus_window {
        window.activate_window();
        cx.activate(true);
    }
    Ok(json!({ "id": note_id, "title": editor.title.to_string() }))
}

fn handle_notes_create(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
    params: &Value,
) -> Result<Value, (ErrorCode, String)> {
    let p: CreateParams = parse_params(params)?;
    if p.open {
        editor.flush().map_err(map_store_error)?;
    }
    let source = build_new_note_source(&p);
    let new_id = editor
        .store
        .as_ref()
        .ok_or((ErrorCode::Locked, "store is sealed".to_owned()))?
        .save_note(&source, now_secs())
        .map_err(map_store_error)?;
    let title = tabula_core::derive_title(&source);
    editor.emit_ipc_event("note.created", json!({ "id": new_id, "title": title }));

    if p.open {
        editor.load_buffer(
            source,
            BufferMode::Store {
                note_id: Some(new_id),
            },
            false,
            true,
            cx,
        );
    }
    if p.focus_window {
        window.activate_window();
        cx.activate(true);
    }
    Ok(json!({ "id": new_id, "title": title }))
}

fn handle_notes_append(
    editor: &mut Editor,
    cx: &mut Context<Editor>,
    params: &Value,
    prepend: bool,
) -> Result<Value, (ErrorCode, String)> {
    let p: AppendParams = parse_params(params)?;
    let active = active_note_id(editor);
    let note_id = p.id.resolve(active)?;
    if active == Some(note_id) {
        let updated = apply_append_or_prepend(&editor.model.source, &p.text, p.newline, prepend);
        let store = editor
            .store
            .as_ref()
            .ok_or((ErrorCode::Locked, "store is sealed".to_owned()))?;
        store
            .update_note(note_id, &updated, now_secs())
            .map_err(map_store_error)?;
        let caret = if prepend { 0 } else { updated.len() };
        editor.replace_buffer_in_place(updated, caret, cx);
        let val = json!({ "id": note_id, "title": editor.title.to_string() });
        editor.emit_ipc_event("note.saved", val.clone());
        return Ok(val);
    }

    let op = if prepend {
        "notes.prepend"
    } else {
        "notes.append"
    };
    let val = execute_store_op(
        editor.store.as_ref().unwrap(),
        op,
        params,
        active,
        now_secs(),
        crate::fonts::EMBEDDED_FONTS,
    )?;
    editor.emit_ipc_event("note.saved", val.clone());
    Ok(val)
}

fn handle_notes_update(
    editor: &mut Editor,
    cx: &mut Context<Editor>,
    params: &Value,
) -> Result<Value, (ErrorCode, String)> {
    let p: UpdateParams = parse_params(params)?;
    let active = active_note_id(editor);
    let note_id = p.id.resolve(active)?;
    if active == Some(note_id) {
        editor.flush().map_err(map_store_error)?;
    }
    let val = execute_store_op(
        editor.store.as_ref().unwrap(),
        "notes.update",
        params,
        active,
        now_secs(),
        crate::fonts::EMBEDDED_FONTS,
    )?;
    if active == Some(note_id) {
        editor.replace_buffer_in_place(p.source, 0, cx);
    }
    editor.emit_ipc_event("note.saved", val.clone());
    Ok(val)
}

fn handle_notes_delete(
    editor: &mut Editor,
    cx: &mut Context<Editor>,
    params: &Value,
) -> Result<Value, (ErrorCode, String)> {
    let p: DeleteParams = parse_params(params)?;
    let active = active_note_id(editor);
    let note_id = p.id.resolve(active)?;
    let val = execute_store_op(
        editor.store.as_ref().unwrap(),
        "notes.delete",
        params,
        active,
        now_secs(),
        crate::fonts::EMBEDDED_FONTS,
    )?;
    editor.emit_ipc_event("note.deleted", json!({ "id": note_id }));
    if active == Some(note_id) {
        editor.load_buffer(
            String::new(),
            BufferMode::Store { note_id: None },
            false,
            false,
            cx,
        );
    }
    Ok(val)
}

fn handle_overlay(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
    params: &Value,
) -> Result<Value, (ErrorCode, String)> {
    let p: OverlayParams = parse_params(params)?;
    match p.show.as_str() {
        "none" => {
            editor.overlay = Overlay::None;
            editor.outline_open = false;
            cx.notify();
        }
        "palette" => {
            editor.overlay = Overlay::Palette(PaletteState::default());
            editor.refresh_palette();
            cx.notify();
        }
        "all_notes" => editor.open_all_notes(cx),
        "outline" => {
            editor.outline_open = true;
            cx.notify();
        }
        "theme" => {
            editor.overlay = Overlay::ThemePicker {
                selected: editor.theme.position(),
            };
            cx.notify();
        }
        "export" => {
            editor.overlay = Overlay::ExportPicker { selected: 0 };
            cx.notify();
        }
        "keymap" => {
            editor.overlay = Overlay::Keymap;
            cx.notify();
        }
        "find" => {
            editor.overlay = Overlay::Find(FindState::default());
            cx.notify();
        }
        other => {
            return Err((
                ErrorCode::InvalidParams,
                format!("unknown overlay '{other}'"),
            ));
        }
    }
    if p.focus_window {
        window.activate_window();
        cx.activate(true);
    }
    Ok(json!({ "overlay": p.show }))
}

fn handle_appearance(
    editor: &mut Editor,
    window: &mut Window,
    cx: &mut Context<Editor>,
    params: &Value,
) -> Result<Value, (ErrorCode, String)> {
    let p: AppearanceParams = parse_params(params)?;
    let mut changed = false;
    if let Some(theme_name) = p.theme.as_deref() {
        let Some(theme_id) = ThemeId::from_name(theme_name) else {
            return Err((
                ErrorCode::InvalidParams,
                format!("unknown theme '{theme_name}'"),
            ));
        };
        editor.theme = theme_id;
        if theme_id == ThemeId::Noctalia && editor.noctalia.is_none() {
            editor.noctalia = crate::noctalia::load_noctalia();
        }
        changed = true;
    }
    if let Some(glass) = p.glass {
        editor.glass = glass;
        window.set_background_appearance(if glass {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Opaque
        });
        changed = true;
    }
    if let Some(opacity) = p.glass_opacity {
        if !opacity.is_finite() {
            return Err((
                ErrorCode::InvalidParams,
                "glass_opacity must be finite".to_owned(),
            ));
        }
        editor.glass_opacity = opacity.clamp(config::MIN_GLASS_OPACITY, config::MAX_GLASS_OPACITY);
        changed = true;
    }
    if changed {
        editor.save_current_config();
        editor.emit_appearance_changed();
        cx.notify();
    }
    let dto = AppearanceDto {
        theme: editor.theme.name().to_owned(),
        glass: editor.glass,
        glass_opacity: round_opacity(editor.glass_opacity),
    };
    serde_json::to_value(dto).map_err(|e| (ErrorCode::Internal, e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use tempfile::TempDir;

    fn call(
        editor: &gpui::Entity<Editor>,
        cx: &mut gpui::VisualTestContext,
        op: &str,
        params: Value,
    ) -> Response {
        editor
            .update_in(cx, |ed, window, cx| {
                dispatch_request(
                    ed,
                    window,
                    cx,
                    &Request {
                        id: 1,
                        op: op.to_owned(),
                        params,
                    },
                )
            })
            .0
    }

    #[gpui::test]
    fn ipc_dispatcher_handles_full_note_lifecycle_and_lock(cx: &mut TestAppContext) {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join("notes.db");
        let store = tabula_core::Store::open(&db_path, "pw").unwrap();

        let bus = IpcEventBus::new();
        let ev_rx = bus.subscribe();

        let (editor, cx) = cx.add_window_view(|_window, cx| {
            let mut ed = Editor::new("", None, cx);
            ed.store_path = Some(db_path.clone());
            ed.store = Some(store);
            ed.buffer = BufferMode::Store { note_id: None };
            ed.keyring_enabled = false;
            ed.ipc_events = Some(bus.clone());
            ed
        });

        let hello = call(&editor, cx, "system.hello", json!({}));
        assert!(hello.ok);
        assert_eq!(hello.result.unwrap()["protocol_version"], PROTOCOL_VERSION);

        let created = call(
            &editor,
            cx,
            "notes.create",
            json!({
                "title": "Noctalia",
                "content": "Initial body",
                "tags": ["shell"],
                "open": true
            }),
        );
        assert!(created.ok);
        let note_id = created.result.unwrap()["id"].as_i64().unwrap();

        let listed = call(&editor, cx, "notes.list", json!({ "tag": "shell" }));
        assert_eq!(listed.result.unwrap()["notes"].as_array().unwrap().len(), 1);

        let hits = call(&editor, cx, "notes.search", json!({ "query": "Noctalia" }));
        assert_eq!(hits.result.unwrap()["hits"][0]["id"], note_id);

        // Appending to the active note updates the live EditorModel buffer, preserves undo,
        // and does not emit a spurious `note.opened`.
        while ev_rx.try_recv().is_ok() {}
        let appended = call(
            &editor,
            cx,
            "notes.append",
            json!({ "id": "active", "text": "Second line" }),
        );
        assert!(appended.ok);
        editor.update(cx, |ed, _| {
            assert!(ed.model.source.contains("Second line"));
            assert!(ed.model.undo(), "undo history preserved after IPC append");
            assert!(!ed.model.source.contains("Second line"));
        });
        let emitted: Vec<_> = ev_rx.try_iter().map(|e| e.event).collect();
        assert_eq!(emitted, vec!["note.saved"]);

        // Optimistic concurrency conflict on notes.update.
        let conflict = call(
            &editor,
            cx,
            "notes.update",
            json!({
                "id": note_id,
                "source": "# Replaced\n",
                "expected_updated_at": 1.0
            }),
        );
        assert!(!conflict.ok);
        assert_eq!(conflict.error.unwrap().code, ErrorCode::Conflict);

        // Delete requires confirm: true.
        let denied = call(&editor, cx, "notes.delete", json!({ "id": note_id }));
        assert!(!denied.ok);
        assert_eq!(denied.error.unwrap().code, ErrorCode::InvalidParams);

        let deleted = call(
            &editor,
            cx,
            "notes.delete",
            json!({ "id": note_id, "confirm": true }),
        );
        assert!(deleted.ok);

        // Lock blocks subsequent note operations.
        let locked = call(&editor, cx, "store.lock", json!({}));
        assert!(locked.ok);
        let blocked = call(&editor, cx, "notes.list", json!({}));
        assert!(!blocked.ok);
        assert_eq!(blocked.error.unwrap().code, ErrorCode::Locked);
    }
}
