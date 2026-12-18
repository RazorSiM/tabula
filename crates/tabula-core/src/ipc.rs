//! Shell-agnostic local IPC protocol and Unix domain socket transport.
//!
//! Speaks newline-delimited JSON (NDJSON) over a user-private Unix stream socket
//! (`$XDG_RUNTIME_DIR/tabula/ipc.sock` by default). All protocol types and the blocking
//! [`IpcClient`] live here in `tabula-core` so both the GUI server and CLI/test clients share
//! one exact schema.

use std::collections::{HashMap, HashSet};
use std::io::{self, BufRead, BufReader, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{DirBuilderExt, FileTypeExt, MetadataExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde::{Deserialize, Serialize, de::DeserializeOwned};

/// Current wire protocol version.
pub const PROTOCOL_VERSION: u32 = 1;

/// All operations supported by the `tabula` IPC server.
pub const SUPPORTED_OPS: &[&str] = &[
    "system.hello",
    "store.status",
    "store.lock",
    "window.focus",
    "window.quit",
    "notes.list",
    "notes.search",
    "notes.get",
    "notes.open",
    "notes.create",
    "notes.append",
    "notes.prepend",
    "notes.update",
    "notes.delete",
    "notes.export",
    "ui.overlay",
    "ui.appearance",
    "events.subscribe",
];

/// An incoming NDJSON request from a client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub id: u64,
    pub op: String,
    #[serde(default)]
    pub params: serde_json::Value,
}

/// An outgoing NDJSON response from the server.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub id: u64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<IpcError>,
}

impl Response {
    /// Builds a successful response carrying `result`.
    pub fn ok(id: u64, result: serde_json::Value) -> Self {
        Self {
            id,
            ok: true,
            result: Some(result),
            error: None,
        }
    }

    /// Builds a failure response with a stable [`ErrorCode`].
    pub fn err(id: u64, code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            id,
            ok: false,
            result: None,
            error: Some(IpcError {
                code,
                message: message.into(),
            }),
        }
    }
}

/// Machine-readable error codes returned by the IPC server and CLI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Locked,
    NotFound,
    Conflict,
    InvalidParams,
    UnsupportedInFileMode,
    NotRunning,
    Internal,
}

impl ErrorCode {
    /// Structured process exit code for `tabula ctl`.
    pub fn exit_code(self) -> i32 {
        match self {
            ErrorCode::NotRunning => 2,
            ErrorCode::Locked => 3,
            ErrorCode::NotFound => 4,
            ErrorCode::Conflict => 5,
            ErrorCode::InvalidParams | ErrorCode::UnsupportedInFileMode | ErrorCode::Internal => 1,
        }
    }
}

/// Structured error payload inside a failed [`Response`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IpcError {
    pub code: ErrorCode,
    pub message: String,
}

/// An asynchronous event pushed to `events.subscribe` clients.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    pub event: String,
    pub ts: f64,
    pub data: serde_json::Value,
}

/// Result of `system.hello`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HelloResult {
    pub protocol_version: u32,
    pub app_version: String,
    pub pid: u32,
    pub capabilities: Vec<String>,
}

/// Summary of the currently open note in the editor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ActiveNoteSummary {
    pub id: i64,
    pub title: String,
}

/// Rounds an `f32` opacity to two decimal places as `f64` for clean JSON serialization.
pub fn round_opacity(v: f32) -> f64 {
    ((f64::from(v)) * 100.0).round() / 100.0
}

/// Result of `store.status`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusResult {
    pub running: bool,
    pub state: String,
    pub active_note: Option<ActiveNoteSummary>,
    pub note_count: Option<u64>,
    pub theme: Option<String>,
    pub glass: Option<bool>,
    pub glass_opacity: Option<f64>,
}

/// Summary row returned by `notes.list`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteSummary {
    pub id: i64,
    pub title: String,
    pub tags: Vec<String>,
    pub updated_at: f64,
    pub snippet: String,
}

/// Search hit returned by `notes.search`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SearchHitDto {
    pub id: i64,
    pub title: String,
    pub snippet: String,
    pub tags: Vec<String>,
    pub updated_at: f64,
    pub score: f64,
}

/// Heading entry returned inside [`NoteDetail`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeadingDto {
    pub level: u8,
    pub text: String,
    pub offset: usize,
}

/// Detailed note payload returned by `notes.get`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteDetail {
    pub id: i64,
    pub title: String,
    pub tags: Vec<String>,
    pub updated_at: f64,
    pub snippet: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub headings: Option<Vec<HeadingDto>>,
}

/// Appearance settings returned/updated by `ui.appearance`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AppearanceDto {
    pub theme: String,
    pub glass: bool,
    pub glass_opacity: f64,
}

/// Target note identifier (`i64` id or `"active"`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(untagged)]
pub enum NoteTarget {
    Id(i64),
    Keyword(String),
}

impl NoteTarget {
    pub fn resolve(&self, active_id: Option<i64>) -> Result<i64, (ErrorCode, String)> {
        match self {
            NoteTarget::Id(id) => Ok(*id),
            NoteTarget::Keyword(s) if s == "active" => active_id
                .ok_or_else(|| (ErrorCode::NotFound, "no active note in buffer".to_owned())),
            NoteTarget::Keyword(_) => Err((
                ErrorCode::InvalidParams,
                "'id' must be an integer or \"active\"".to_owned(),
            )),
        }
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct ListParams {
    pub limit: Option<u64>,
    pub offset: Option<u64>,
    pub tag: Option<String>,
    pub query: Option<String>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct SearchParams {
    pub query: String,
    pub limit: Option<u64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct GetParams {
    pub id: NoteTarget,
    #[serde(default)]
    pub include_source: bool,
    #[serde(default)]
    pub include_headings: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OpenParams {
    pub id: NoteTarget,
    pub heading: Option<String>,
    #[serde(default = "default_true")]
    pub focus_window: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct CreateParams {
    pub title: Option<String>,
    #[serde(default)]
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub open: bool,
    #[serde(default)]
    pub focus_window: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct AppendParams {
    pub id: NoteTarget,
    pub text: String,
    #[serde(default = "default_true")]
    pub newline: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct UpdateParams {
    pub id: NoteTarget,
    pub source: String,
    pub expected_updated_at: Option<f64>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct DeleteParams {
    pub id: NoteTarget,
    #[serde(default)]
    pub confirm: bool,
}

#[derive(Clone, Debug, Deserialize)]
pub struct ExportParams {
    pub id: NoteTarget,
    #[serde(default = "default_markdown")]
    pub format: String,
    pub dest_path: String,
}

#[derive(Clone, Debug, Deserialize)]
pub struct OverlayParams {
    pub show: String,
    #[serde(default)]
    pub focus_window: bool,
}

#[derive(Clone, Debug, Default, Deserialize)]
pub struct AppearanceParams {
    pub theme: Option<String>,
    pub glass: Option<bool>,
    pub glass_opacity: Option<f32>,
}

fn default_true() -> bool {
    true
}

fn default_markdown() -> String {
    "markdown".to_owned()
}

/// Deserializes typed operation parameters, mapping errors to [`ErrorCode::InvalidParams`].
pub fn parse_params<T: DeserializeOwned>(
    params: &serde_json::Value,
) -> Result<T, (ErrorCode, String)> {
    T::deserialize(params).map_err(|e| (ErrorCode::InvalidParams, e.to_string()))
}

/// Maps a [`crate::StoreError`] to an IPC [`ErrorCode`] + human message.
pub fn map_store_error(err: crate::StoreError) -> (ErrorCode, String) {
    if err.is_not_found() {
        return (ErrorCode::NotFound, "note not found".to_owned());
    }
    match err {
        crate::StoreError::SyncConflict { conflict_path } => (
            ErrorCode::Conflict,
            format!(
                "store changed on disk; saved conflict snapshot to {}",
                conflict_path.display()
            ),
        ),
        other => (ErrorCode::Internal, other.to_string()),
    }
}

fn format_yaml_tag(raw: &str) -> Option<String> {
    let clean = raw.replace(['\r', '\n'], " ");
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        return None;
    }
    let needs_quote = trimmed.chars().any(|c| {
        c.is_whitespace() || matches!(c, ',' | '[' | ']' | '{' | '}' | ':' | '#' | '"' | '\'')
    });
    if needs_quote {
        let escaped = trimmed.replace('\\', "\\\\").replace('"', "\\\"");
        Some(format!("\"{escaped}\""))
    } else {
        Some(trimmed.to_owned())
    }
}

/// Builds raw Markdown source from [`CreateParams`].
pub fn build_new_note_source(params: &CreateParams) -> String {
    let tags: Vec<String> = params
        .tags
        .iter()
        .filter_map(|s| format_yaml_tag(s))
        .collect();
    let has_frontmatter =
        params.content.starts_with("---\n") || params.content.starts_with("---\r\n");
    let mut out = String::new();
    if !tags.is_empty() && !has_frontmatter {
        out.push_str("---\ntags: [");
        out.push_str(&tags.join(", "));
        out.push_str("]\n---\n\n");
    }
    if let Some(title) = params
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        out.push_str("# ");
        out.push_str(title);
        out.push_str("\n\n");
    }
    out.push_str(&params.content);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// Appends or prepends `text` to `existing`, inserting a newline separator when `newline` is true.
pub fn apply_append_or_prepend(existing: &str, text: &str, newline: bool, prepend: bool) -> String {
    if prepend {
        let mut out = String::with_capacity(text.len() + existing.len() + 2);
        out.push_str(text);
        if newline && !text.is_empty() && !text.ends_with('\n') && !existing.is_empty() {
            out.push('\n');
        }
        out.push_str(existing);
        out
    } else {
        let mut out = String::with_capacity(existing.len() + text.len() + 2);
        out.push_str(existing);
        if newline && !existing.is_empty() && !existing.ends_with('\n') && !text.is_empty() {
            out.push('\n');
        }
        out.push_str(text);
        out
    }
}

/// Exports a note's source as Markdown or self-contained Typst PDF.
pub fn export_note(
    store: &crate::Store,
    source: &str,
    format: &str,
    dest: &Path,
    pdf_fonts: &[&'static [u8]],
) -> Result<(), (ErrorCode, String)> {
    if let Some(parent) = dest.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent).map_err(|e| (ErrorCode::Internal, e.to_string()))?;
    }
    match format {
        "markdown" | "md" => {
            crate::export::save(dest, source).map_err(|e| (ErrorCode::Internal, e.to_string()))
        }
        "pdf" => {
            let mut ids = HashSet::new();
            crate::store::collect_referenced_asset_ids(source, &mut ids);
            let mut assets = HashMap::new();
            for id in ids {
                if let Some(asset) = store.load_asset(&id).map_err(map_store_error)? {
                    let url = format!("{}{id}", crate::ASSET_URI_PREFIX);
                    assets.insert(url, asset.bytes);
                }
            }
            let bytes = crate::pdf::compile_with_assets(source, pdf_fonts, &assets)
                .map_err(|e| (ErrorCode::Internal, e.to_string()))?;
            crate::export::save_pdf(dest, &bytes).map_err(|e| (ErrorCode::Internal, e.to_string()))
        }
        other => Err((
            ErrorCode::InvalidParams,
            format!("unsupported format '{other}'"),
        )),
    }
}

fn split_tags(tags: &str) -> Vec<String> {
    tags.split_whitespace().map(str::to_owned).collect()
}

/// Executes a pure-store IPC operation (`notes.*`) directly against `store`.
///
/// Used by both the live GPUI dispatcher (for non-UI-buffered store ops) and `tabula ctl`'s
/// cold keyring fallback.
pub fn execute_store_op(
    store: &crate::Store,
    op: &str,
    params: &serde_json::Value,
    active_note_id: Option<i64>,
    now: f64,
    pdf_fonts: &[&'static [u8]],
) -> Result<serde_json::Value, (ErrorCode, String)> {
    match op {
        "notes.list" => {
            let p: ListParams = parse_params(params)?;
            let limit = usize::try_from(p.limit.unwrap_or(100).min(1000)).unwrap_or(1000);
            let offset = usize::try_from(p.offset.unwrap_or(0)).unwrap_or(usize::MAX);
            let tag_filter = p.tag.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let query = p.query.as_deref().map(str::trim).filter(|s| !s.is_empty());
            let rows = match query {
                Some(q) => {
                    let fetch_limit = if tag_filter.is_some() {
                        usize::MAX
                    } else {
                        limit.saturating_add(offset)
                    };
                    store.filter_notes(q, fetch_limit, now)
                }
                None => store.list_notes(),
            }
            .map_err(map_store_error)?;
            let notes: Vec<NoteSummary> = rows
                .into_iter()
                .filter(|n| {
                    tag_filter.is_none_or(|t| {
                        n.tags.split_whitespace().any(|x| x.eq_ignore_ascii_case(t))
                    })
                })
                .skip(offset)
                .take(limit)
                .map(|n| NoteSummary {
                    id: n.id,
                    title: n.title,
                    tags: split_tags(&n.tags),
                    updated_at: n.updated_at,
                    snippet: n.snippet,
                })
                .collect();
            Ok(serde_json::json!({ "notes": notes }))
        }
        "notes.search" => {
            let p: SearchParams = parse_params(params)?;
            let limit = usize::try_from(p.limit.unwrap_or(20).min(200)).unwrap_or(200);
            let hits = store
                .search_detailed(&p.query, limit, now)
                .map_err(map_store_error)?;
            let out: Vec<SearchHitDto> = hits
                .into_iter()
                .map(|(s, score)| SearchHitDto {
                    id: s.id,
                    title: s.title,
                    snippet: s.snippet,
                    tags: split_tags(&s.tags),
                    updated_at: s.updated_at,
                    score,
                })
                .collect();
            Ok(serde_json::json!({ "hits": out }))
        }
        "notes.get" => {
            let p: GetParams = parse_params(params)?;
            let id = p.id.resolve(active_note_id)?;
            let summary = store
                .note_summary(id)
                .map_err(map_store_error)?
                .ok_or((ErrorCode::NotFound, "note not found".to_owned()))?;
            let raw = if p.include_source || p.include_headings {
                Some(store.note_source(id).map_err(map_store_error)?)
            } else {
                None
            };
            let headings = if p.include_headings {
                raw.as_deref().map(|src| {
                    let blocks = crate::split_blocks(src);
                    crate::headings(&blocks)
                        .into_iter()
                        .map(|(offset, h)| HeadingDto {
                            level: h.level,
                            text: h.text,
                            offset,
                        })
                        .collect()
                })
            } else {
                None
            };
            let detail = NoteDetail {
                id: summary.id,
                title: summary.title,
                tags: split_tags(&summary.tags),
                updated_at: summary.updated_at,
                snippet: summary.snippet,
                source: if p.include_source { raw } else { None },
                headings,
            };
            serde_json::to_value(detail).map_err(|e| (ErrorCode::Internal, e.to_string()))
        }
        "notes.create" => {
            let p: CreateParams = parse_params(params)?;
            let source = build_new_note_source(&p);
            let id = store.save_note(&source, now).map_err(map_store_error)?;
            Ok(serde_json::json!({ "id": id, "title": crate::derive_title(&source) }))
        }
        "notes.append" | "notes.prepend" => {
            let p: AppendParams = parse_params(params)?;
            let id = p.id.resolve(active_note_id)?;
            let existing = store.note_source(id).map_err(map_store_error)?;
            let updated =
                apply_append_or_prepend(&existing, &p.text, p.newline, op == "notes.prepend");
            store
                .update_note(id, &updated, now)
                .map_err(map_store_error)?;
            Ok(serde_json::json!({ "id": id, "title": crate::derive_title(&updated) }))
        }
        "notes.update" => {
            let p: UpdateParams = parse_params(params)?;
            let id = p.id.resolve(active_note_id)?;
            if let Some(expected) = p.expected_updated_at {
                match store.note_updated_at(id).map_err(map_store_error)? {
                    Some(actual) if (actual - expected).abs() > 1e-6 => {
                        return Err((
                            ErrorCode::Conflict,
                            format!(
                                "note {id} updated_at mismatch (expected {expected}, got {actual})"
                            ),
                        ));
                    }
                    None => return Err((ErrorCode::NotFound, "note not found".to_owned())),
                    _ => {}
                }
            }
            store
                .update_note(id, &p.source, now)
                .map_err(map_store_error)?;
            Ok(serde_json::json!({ "id": id, "title": crate::derive_title(&p.source) }))
        }
        "notes.delete" => {
            let p: DeleteParams = parse_params(params)?;
            if !p.confirm {
                return Err((
                    ErrorCode::InvalidParams,
                    "notes.delete requires confirm: true".to_owned(),
                ));
            }
            let id = p.id.resolve(active_note_id)?;
            if !store.delete_note(id).map_err(map_store_error)? {
                return Err((ErrorCode::NotFound, "note not found".to_owned()));
            }
            let _ = store.gc_assets();
            Ok(serde_json::json!({ "deleted": true, "id": id }))
        }
        "notes.export" => {
            let p: ExportParams = parse_params(params)?;
            let id = p.id.resolve(active_note_id)?;
            let source = store.note_source(id).map_err(map_store_error)?;
            export_note(
                store,
                &source,
                &p.format,
                Path::new(&p.dest_path),
                pdf_fonts,
            )?;
            Ok(serde_json::json!({ "path": p.dest_path }))
        }
        _ => Err((ErrorCode::InvalidParams, format!("unknown store op '{op}'"))),
    }
}

/// Resolves the default IPC socket path (`$TABULA_SOCKET`, `$XDG_RUNTIME_DIR/tabula/ipc.sock`,
/// or `/tmp/tabula-<uid>/ipc.sock`).
pub fn default_socket_path() -> PathBuf {
    if let Some(overridden) = std::env::var_os("TABULA_SOCKET").filter(|v| !v.is_empty()) {
        return PathBuf::from(overridden);
    }
    if let Some(runtime) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return PathBuf::from(runtime).join("tabula").join("ipc.sock");
    }
    // SAFETY: `geteuid` is always safe and thread-safe on POSIX.
    let uid = unsafe { libc::geteuid() };
    std::env::temp_dir()
        .join(format!("tabula-{uid}"))
        .join("ipc.sock")
}

/// Binds a user-private (`0700` dir, `0600` socket) Unix listener at `path`.
///
/// If a Unix socket already exists at `path`, probes it with `connect()`: if a live
/// instance answers, returns [`io::ErrorKind::AddrInUse`]; otherwise removes the stale
/// socket and binds cleanly. Non-socket files at `path` are never unlinked.
pub fn bind_socket(path: &Path) -> io::Result<UnixListener> {
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(parent)?;
        let meta = std::fs::symlink_metadata(parent)?;
        // SAFETY: `geteuid` is always safe.
        let my_uid = unsafe { libc::geteuid() };
        if meta.uid() != my_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "socket directory {} is not owned by uid {my_uid}",
                    parent.display()
                ),
            ));
        }
        std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))?;
    }
    match std::fs::symlink_metadata(path) {
        Ok(meta) => {
            if !meta.file_type().is_socket() {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    format!("refusing to remove non-socket path {}", path.display()),
                ));
            }
            match UnixStream::connect(path) {
                Ok(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::AddrInUse,
                        format!("another tabula instance is listening at {}", path.display()),
                    ));
                }
                Err(_) => {
                    std::fs::remove_file(path)?;
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let listener = UnixListener::bind(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

/// Verifies via `SO_PEERCRED` that the connected Unix socket peer runs under the same
/// effective UID as this process.
pub fn verify_peer_uid(stream: &UnixStream) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        let mut cred = libc::ucred {
            pid: 0,
            uid: 0,
            gid: 0,
        };
        let mut len = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
        // SAFETY: `cred` is properly aligned and sized for `SO_PEERCRED` on Linux.
        let rc = unsafe {
            libc::getsockopt(
                stream.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_PEERCRED,
                (&raw mut cred).cast(),
                &raw mut len,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `geteuid` is always safe.
        let my_uid = unsafe { libc::geteuid() };
        if cred.uid != my_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("peer uid {} does not match uid {my_uid}", cred.uid),
            ));
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = stream;
        return Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "peer uid verification requires Linux SO_PEERCRED",
        ));
    }
    #[cfg(target_os = "linux")]
    Ok(())
}

/// Failure returned by [`IpcClient`].
#[derive(Debug)]
pub enum ClientError {
    NotRunning(io::Error),
    Io(io::Error),
    Json(serde_json::Error),
    Protocol(String),
}

impl std::fmt::Display for ClientError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ClientError::NotRunning(e) => write!(f, "tabula is not running ({e})"),
            ClientError::Io(e) => write!(f, "ipc i/o error: {e}"),
            ClientError::Json(e) => write!(f, "ipc json error: {e}"),
            ClientError::Protocol(msg) => write!(f, "ipc protocol error: {msg}"),
        }
    }
}

impl std::error::Error for ClientError {}

/// Blocking NDJSON client for `tabula`'s Unix socket.
pub struct IpcClient {
    reader: BufReader<UnixStream>,
    writer: UnixStream,
    next_id: u64,
}

impl IpcClient {
    /// Connects to `path` and configures read/write timeouts.
    pub fn connect(path: &Path, timeout: Duration) -> Result<Self, ClientError> {
        let stream = UnixStream::connect(path).map_err(|e| match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused => {
                ClientError::NotRunning(e)
            }
            _ => ClientError::Io(e),
        })?;
        stream
            .set_read_timeout(Some(timeout))
            .map_err(ClientError::Io)?;
        stream
            .set_write_timeout(Some(timeout))
            .map_err(ClientError::Io)?;
        let writer = stream.try_clone().map_err(ClientError::Io)?;
        Ok(Self {
            reader: BufReader::new(stream),
            writer,
            next_id: 1,
        })
    }

    /// Sends one request and waits for its matching [`Response`].
    pub fn call(
        &mut self,
        op: impl Into<String>,
        params: serde_json::Value,
    ) -> Result<Response, ClientError> {
        let id = self.next_id;
        self.next_id += 1;
        let req = Request {
            id,
            op: op.into(),
            params,
        };
        let mut line = serde_json::to_string(&req).map_err(ClientError::Json)?;
        line.push('\n');
        self.writer
            .write_all(line.as_bytes())
            .map_err(ClientError::Io)?;
        self.writer.flush().map_err(ClientError::Io)?;

        let mut resp_line = String::new();
        let n = self
            .reader
            .read_line(&mut resp_line)
            .map_err(ClientError::Io)?;
        if n == 0 {
            return Err(ClientError::Protocol("server closed connection".to_owned()));
        }
        let resp: Response = serde_json::from_str(&resp_line).map_err(ClientError::Json)?;
        if resp.id != id {
            return Err(ClientError::Protocol(format!(
                "response id mismatch: expected {id}, got {}",
                resp.id
            )));
        }
        Ok(resp)
    }

    /// Subscribes to the server's push event stream, clearing the read timeout so the
    /// returned [`EventStream`] can wait indefinitely for events.
    pub fn subscribe(mut self) -> Result<EventStream, ClientError> {
        let resp = self.call("events.subscribe", serde_json::json!({}))?;
        if !resp.ok {
            let msg = resp
                .error
                .map_or_else(|| "subscribe failed".to_owned(), |e| e.message);
            return Err(ClientError::Protocol(msg));
        }
        self.reader
            .get_ref()
            .set_read_timeout(None)
            .map_err(ClientError::Io)?;
        Ok(EventStream {
            reader: self.reader,
        })
    }
}

/// Blocking iterator over NDJSON [`Event`] lines from `events.subscribe`.
pub struct EventStream {
    reader: BufReader<UnixStream>,
}

impl Iterator for EventStream {
    type Item = Result<Event, ClientError>;

    fn next(&mut self) -> Option<Self::Item> {
        let mut line = String::new();
        loop {
            line.clear();
            match self.reader.read_line(&mut line) {
                Ok(0) => return None,
                Ok(_) => {
                    let trimmed = line.trim();
                    if trimmed.is_empty() {
                        continue;
                    }
                    return Some(serde_json::from_str::<Event>(trimmed).map_err(ClientError::Json));
                }
                Err(e) => return Some(Err(ClientError::Io(e))),
            }
        }
    }
}
