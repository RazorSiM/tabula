//! `tabula ctl` — shell-friendly CLI client over the local IPC socket, with a cold
//! OS-keyring fallback when `tabula` is closed.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use tabula_core::ipc::{
    ClientError, ErrorCode, IpcClient, StatusResult, default_socket_path, execute_store_op,
    round_opacity,
};

use crate::config;
use crate::keyring;

fn now_secs() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64()
}

#[derive(Parser)]
#[command(
    name = "tabula ctl",
    about = "Control a running tabula instance (or sealed store via OS keyring)",
    next_help_heading = "Global Options"
)]
struct CtlCli {
    /// Emit machine-readable JSON.
    #[arg(long, global = true)]
    json: bool,
    /// Override IPC socket path (default: $XDG_RUNTIME_DIR/tabula/ipc.sock).
    #[arg(long, global = true)]
    socket: Option<PathBuf>,
    /// Socket timeout in milliseconds.
    #[arg(long, global = true, default_value_t = 2000)]
    timeout: u64,
    /// Do not fall back to OS keyring when tabula is not running.
    #[arg(long, global = true)]
    no_cold: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Protocol version and capabilities.
    Hello,
    /// Running/lock state, active note, note count, appearance.
    Status,
    /// Seal store, evict keyring entry, show Unlock prompt.
    Lock,
    /// Activate/focus the tabula window.
    Focus,
    /// Flush, seal, and close tabula.
    Quit,
    /// List notes.
    List {
        /// Maximum number of notes to return.
        #[arg(long)]
        limit: Option<u64>,
        /// Number of notes to skip.
        #[arg(long)]
        offset: Option<u64>,
        /// Filter by tag.
        #[arg(long)]
        tag: Option<String>,
        /// Optional FTS5 filter query.
        #[arg(long)]
        query: Option<String>,
    },
    /// FTS5 search.
    Search {
        query: String,
        /// Maximum number of hits to return.
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Get note metadata (and optionally source/headings).
    Get {
        id: String,
        /// Include raw Markdown source.
        #[arg(long)]
        source: bool,
        /// Include parsed headings.
        #[arg(long)]
        headings: bool,
    },
    /// Open note in editor.
    Open {
        id: String,
        /// Jump to the first heading matching this substring.
        #[arg(long)]
        heading: Option<String>,
        /// Do not focus the window.
        #[arg(long, conflicts_with = "focus")]
        no_focus: bool,
        #[arg(long, hide = true)]
        focus: bool,
    },
    /// Create a new note.
    New {
        /// Note title heading.
        #[arg(long)]
        title: Option<String>,
        /// Note body (use '-' to read stdin).
        #[arg(long)]
        content: Option<String>,
        /// Frontmatter tag (repeatable).
        #[arg(long = "tag")]
        tags: Vec<String>,
        /// Open the newly created note in the editor.
        #[arg(long)]
        open: bool,
        /// Focus the window after creating.
        #[arg(long)]
        focus: bool,
    },
    /// Append text to a note (use '-' to read stdin).
    Append {
        id: String,
        text: String,
        /// Do not insert a separating newline.
        #[arg(long)]
        no_newline: bool,
    },
    /// Prepend text to a note (use '-' to read stdin).
    Prepend {
        id: String,
        text: String,
        /// Do not insert a separating newline.
        #[arg(long)]
        no_newline: bool,
    },
    /// Replace note source (use '-' to read stdin).
    Update {
        id: String,
        source: String,
        /// Fail with conflict (exit 5) if note's updated_at differs.
        #[arg(long)]
        expected_updated_at: Option<f64>,
    },
    /// Permanently delete a note.
    Delete {
        id: String,
        /// Required confirmation flag.
        #[arg(long)]
        confirm: bool,
    },
    /// Export a note as Markdown or PDF.
    Export {
        id: String,
        /// Export format: markdown|md|pdf.
        #[arg(long, default_value = "markdown")]
        format: String,
        /// Destination file path.
        #[arg(long)]
        out: String,
    },
    /// Show an editor overlay.
    Overlay {
        show: String,
        /// Focus the window after showing the overlay.
        #[arg(long)]
        focus: bool,
    },
    /// Get or set appearance settings.
    Appearance {
        /// Theme name (e.g. noctalia, gruvbox, nord).
        #[arg(long)]
        theme: Option<String>,
        /// Enable or disable Wayland glass blur.
        #[arg(long)]
        glass: Option<bool>,
        /// Glass opacity (0.35–0.95).
        #[arg(long)]
        opacity: Option<f64>,
    },
    /// Stream live NDJSON events.
    Events,
}

struct GlobalOpts {
    json: bool,
    socket: PathBuf,
    explicit_socket: bool,
    timeout: Duration,
    no_cold: bool,
}

fn write_stdout_line(line: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    writeln!(out, "{line}")?;
    out.flush()
}

fn write_stdout_str(s: &str) -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(s.as_bytes())?;
    out.flush()
}

fn emit_json_value(val: &Value) -> i32 {
    let Ok(line) = serde_json::to_string(val) else {
        return 1;
    };
    match write_stdout_line(&line) {
        Ok(()) => 0,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(_) => 1,
    }
}

/// Runs `tabula ctl <args...>` and returns the structured process exit code.
pub fn run<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<OsString>,
{
    let raw: Vec<OsString> = std::iter::once(OsString::from("tabula ctl"))
        .chain(args.into_iter().map(Into::into))
        .collect();
    let json_flag = raw
        .iter()
        .take_while(|a| a.as_os_str() != "--")
        .any(|a| a.as_os_str() == "--json");
    let cli = match CtlCli::try_parse_from(&raw) {
        Ok(c) => c,
        Err(e) => {
            use clap::error::ErrorKind;
            match e.kind() {
                ErrorKind::DisplayHelp | ErrorKind::DisplayVersion => {
                    let _ = e.print();
                    return 0;
                }
                _ => {
                    if json_flag {
                        let _ = emit_json_value(&json!({
                            "ok": false,
                            "error": { "code": ErrorCode::InvalidParams, "message": e.to_string().trim() }
                        }));
                    } else {
                        let _ = e.print();
                    }
                    return 1;
                }
            }
        }
    };

    let explicit_socket = cli.socket.is_some();
    let opts = GlobalOpts {
        json: cli.json,
        socket: cli.socket.unwrap_or_else(default_socket_path),
        explicit_socket,
        timeout: Duration::from_millis(cli.timeout),
        no_cold: cli.no_cold,
    };

    if matches!(cli.command, Command::Events) {
        return run_events(&opts);
    }

    let cmd_name = command_name(&cli.command);
    let mut rpc = match command_to_rpc(cli.command) {
        Ok(r) => r,
        Err(msg) => return print_err(&opts, ErrorCode::InvalidParams, &msg),
    };

    match IpcClient::connect(&opts.socket, opts.timeout) {
        Ok(mut client) => {
            if let Err(msg) = rpc.resolve_stdin() {
                return print_err(&opts, ErrorCode::InvalidParams, &msg);
            }
            match client.call(rpc.op, rpc.params) {
                Ok(resp) if resp.ok => {
                    let val = resp.result.unwrap_or_else(|| json!({}));
                    print_ok(&opts, cmd_name, &val)
                }
                Ok(resp) => {
                    let err = resp.error.unwrap_or(tabula_core::ipc::IpcError {
                        code: ErrorCode::Internal,
                        message: "unknown error".to_owned(),
                    });
                    print_err(&opts, err.code, &err.message)
                }
                Err(e) => print_err(&opts, ErrorCode::Internal, &e.to_string()),
            }
        }
        Err(ClientError::NotRunning(_)) => run_cold(&opts, cmd_name, rpc),
        Err(e) => print_err(&opts, ErrorCode::Internal, &e.to_string()),
    }
}

struct RpcCall {
    op: &'static str,
    params: Value,
    stdin_field: Option<&'static str>,
}

impl RpcCall {
    fn simple(op: &'static str, params: Value) -> Self {
        Self {
            op,
            params,
            stdin_field: None,
        }
    }

    fn with_stdin(op: &'static str, params: Value, field: &'static str) -> Self {
        Self {
            op,
            params,
            stdin_field: Some(field),
        }
    }

    fn resolve_stdin(&mut self) -> Result<(), String> {
        let Some(field) = self.stdin_field else {
            return Ok(());
        };
        if self.params.get(field).and_then(Value::as_str) == Some("-") {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .map_err(|e| format!("failed to read stdin: {e}"))?;
            if let Some(obj) = self.params.as_object_mut() {
                obj.insert(field.to_owned(), Value::String(buf));
            }
        }
        Ok(())
    }
}

fn command_name(cmd: &Command) -> &'static str {
    match cmd {
        Command::Hello => "hello",
        Command::Status => "status",
        Command::Lock => "lock",
        Command::Focus => "focus",
        Command::Quit => "quit",
        Command::List { .. } => "list",
        Command::Search { .. } => "search",
        Command::Get { .. } => "get",
        Command::Open { .. } => "open",
        Command::New { .. } => "new",
        Command::Append { .. } => "append",
        Command::Prepend { .. } => "prepend",
        Command::Update { .. } => "update",
        Command::Delete { .. } => "delete",
        Command::Export { .. } => "export",
        Command::Overlay { .. } => "overlay",
        Command::Appearance { .. } => "appearance",
        Command::Events => "events",
    }
}

fn parse_id_value(arg: &str) -> Result<Value, String> {
    if arg == "active" {
        return Ok(Value::String("active".to_owned()));
    }
    arg.parse::<i64>()
        .map(Value::from)
        .map_err(|_| format!("invalid note id '{arg}' (expected integer or 'active')"))
}

fn command_to_rpc(cmd: Command) -> Result<RpcCall, String> {
    match cmd {
        Command::Hello => Ok(RpcCall::simple("system.hello", json!({}))),
        Command::Status => Ok(RpcCall::simple("store.status", json!({}))),
        Command::Lock => Ok(RpcCall::simple("store.lock", json!({}))),
        Command::Focus => Ok(RpcCall::simple("window.focus", json!({}))),
        Command::Quit => Ok(RpcCall::simple("window.quit", json!({}))),
        Command::List {
            limit,
            offset,
            tag,
            query,
        } => Ok(RpcCall::simple(
            "notes.list",
            json!({ "limit": limit, "offset": offset, "tag": tag, "query": query }),
        )),
        Command::Search { query, limit } => Ok(RpcCall::simple(
            "notes.search",
            json!({ "query": query, "limit": limit }),
        )),
        Command::Get {
            id,
            source,
            headings,
        } => Ok(RpcCall::simple(
            "notes.get",
            json!({
                "id": parse_id_value(&id)?,
                "include_source": source,
                "include_headings": headings,
            }),
        )),
        Command::Open {
            id,
            heading,
            no_focus,
            focus: _,
        } => Ok(RpcCall::simple(
            "notes.open",
            json!({
                "id": parse_id_value(&id)?,
                "heading": heading,
                "focus_window": !no_focus,
            }),
        )),
        Command::New {
            title,
            content,
            tags,
            open,
            focus,
        } => {
            let needs_stdin = content.as_deref() == Some("-");
            let params = json!({
                "title": title,
                "content": content.unwrap_or_default(),
                "tags": tags,
                "open": open,
                "focus_window": focus,
            });
            Ok(if needs_stdin {
                RpcCall::with_stdin("notes.create", params, "content")
            } else {
                RpcCall::simple("notes.create", params)
            })
        }
        Command::Append {
            id,
            text,
            no_newline,
        } => {
            let needs_stdin = text == "-";
            let params = json!({
                "id": parse_id_value(&id)?,
                "text": text,
                "newline": !no_newline,
            });
            Ok(if needs_stdin {
                RpcCall::with_stdin("notes.append", params, "text")
            } else {
                RpcCall::simple("notes.append", params)
            })
        }
        Command::Prepend {
            id,
            text,
            no_newline,
        } => {
            let needs_stdin = text == "-";
            let params = json!({
                "id": parse_id_value(&id)?,
                "text": text,
                "newline": !no_newline,
            });
            Ok(if needs_stdin {
                RpcCall::with_stdin("notes.prepend", params, "text")
            } else {
                RpcCall::simple("notes.prepend", params)
            })
        }
        Command::Update {
            id,
            source,
            expected_updated_at,
        } => {
            if let Some(ts) = expected_updated_at
                && !ts.is_finite()
            {
                return Err("--expected-updated-at must be a finite number".to_owned());
            }
            let needs_stdin = source == "-";
            let params = json!({
                "id": parse_id_value(&id)?,
                "source": source,
                "expected_updated_at": expected_updated_at,
            });
            Ok(if needs_stdin {
                RpcCall::with_stdin("notes.update", params, "source")
            } else {
                RpcCall::simple("notes.update", params)
            })
        }
        Command::Delete { id, confirm } => Ok(RpcCall::simple(
            "notes.delete",
            json!({ "id": parse_id_value(&id)?, "confirm": confirm }),
        )),
        Command::Export { id, format, out } => Ok(RpcCall::simple(
            "notes.export",
            json!({
                "id": parse_id_value(&id)?,
                "format": format,
                "dest_path": out,
            }),
        )),
        Command::Overlay { show, focus } => Ok(RpcCall::simple(
            "ui.overlay",
            json!({ "show": show, "focus_window": focus }),
        )),
        Command::Appearance {
            theme,
            glass,
            opacity,
        } => {
            if let Some(op) = opacity
                && !op.is_finite()
            {
                return Err("--opacity must be a finite number".to_owned());
            }
            Ok(RpcCall::simple(
                "ui.appearance",
                json!({ "theme": theme, "glass": glass, "glass_opacity": opacity }),
            ))
        }
        Command::Events => unreachable!(),
    }
}

fn run_events(opts: &GlobalOpts) -> i32 {
    let client = match IpcClient::connect(&opts.socket, opts.timeout) {
        Ok(c) => c,
        Err(ClientError::NotRunning(_)) => {
            return print_err(opts, ErrorCode::NotRunning, "tabula is not running");
        }
        Err(e) => return print_err(opts, ErrorCode::Internal, &e.to_string()),
    };
    let stream = match client.subscribe() {
        Ok(s) => s,
        Err(e) => return print_err(opts, ErrorCode::Internal, &e.to_string()),
    };
    for item in stream {
        match item {
            Ok(ev) => {
                let line = if opts.json {
                    match serde_json::to_string(&ev) {
                        Ok(s) => s,
                        Err(e) => return print_err(opts, ErrorCode::Internal, &e.to_string()),
                    }
                } else {
                    format!("{} {}", ev.event, ev.data)
                };
                match write_stdout_line(&line) {
                    Ok(()) => {}
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => return 0,
                    Err(e) => return print_err(opts, ErrorCode::Internal, &e.to_string()),
                }
            }
            Err(e) => return print_err(opts, ErrorCode::Internal, &e.to_string()),
        }
    }
    0
}

fn run_cold(opts: &GlobalOpts, cmd: &str, mut rpc: RpcCall) -> i32 {
    let cfg = config::default_config_path()
        .as_deref()
        .map(config::load_config)
        .unwrap_or_default();
    let Some(store_path) = config::default_store_path() else {
        return print_err(opts, ErrorCode::NotRunning, "tabula is not running");
    };

    if cmd == "status" {
        let status = StatusResult {
            running: false,
            state: "stopped".to_owned(),
            active_note: None,
            note_count: None,
            theme: Some(cfg.theme.name().to_owned()),
            glass: Some(cfg.glass),
            glass_opacity: Some(round_opacity(cfg.glass_opacity)),
        };
        return match serde_json::to_value(status) {
            Ok(v) => print_ok(opts, cmd, &v),
            Err(e) => print_err(opts, ErrorCode::Internal, &e.to_string()),
        };
    }

    if opts.no_cold || !cfg.keyring || opts.explicit_socket {
        return print_err(opts, ErrorCode::NotRunning, "tabula is not running");
    }

    if cmd == "lock" {
        return match keyring::evict_passphrase(&store_path) {
            Ok(()) => print_ok(opts, cmd, &json!({ "locked": true, "cold": true })),
            Err(e) => print_err(opts, ErrorCode::Internal, &e),
        };
    }

    match rpc.op {
        "notes.list" | "notes.search" | "notes.get" | "notes.create" | "notes.append"
        | "notes.prepend" | "notes.update" | "notes.delete" | "notes.export" => {}
        _ => return print_err(opts, ErrorCode::NotRunning, "tabula is not running"),
    }

    if !store_path.exists() {
        return print_err(opts, ErrorCode::Locked, "store is not initialized");
    }
    let Some(passphrase) = keyring::load_passphrase(&store_path) else {
        return print_err(
            opts,
            ErrorCode::Locked,
            "store is sealed (keyring locked or empty)",
        );
    };
    let store = match tabula_core::Store::open(&store_path, &passphrase) {
        Ok(s) => s,
        Err(tabula_core::StoreError::WrongPassphrase) => {
            return print_err(
                opts,
                ErrorCode::Locked,
                "stored keyring passphrase rejected",
            );
        }
        Err(tabula_core::StoreError::Locked) => {
            return print_err(
                opts,
                ErrorCode::Conflict,
                "store is locked by another process",
            );
        }
        Err(e) => return print_err(opts, ErrorCode::Internal, &e.to_string()),
    };

    if let Err(msg) = rpc.resolve_stdin() {
        return print_err(opts, ErrorCode::InvalidParams, &msg);
    }

    match execute_store_op(
        &store,
        rpc.op,
        &rpc.params,
        None,
        now_secs(),
        crate::fonts::EMBEDDED_FONTS,
    ) {
        Ok(val) => print_ok(opts, cmd, &val),
        Err((code, msg)) => print_err(opts, code, &msg),
    }
}

fn print_ok(opts: &GlobalOpts, cmd: &str, val: &Value) -> i32 {
    if opts.json {
        return emit_json_value(val);
    }
    let res = match cmd {
        "status" => {
            let state = val["state"].as_str().unwrap_or("unknown");
            let running = val["running"].as_bool().unwrap_or(false);
            if let Some(title) = val["active_note"]["title"].as_str() {
                write_stdout_line(&format!("{state} (running={running}) — {title}"))
            } else {
                write_stdout_line(&format!("{state} (running={running})"))
            }
        }
        "list" | "search" => {
            let key = if cmd == "list" { "notes" } else { "hits" };
            let mut out = Ok(());
            if let Some(arr) = val[key].as_array() {
                for row in arr {
                    out = write_stdout_line(&format!(
                        "{}\t{}",
                        row["id"].as_i64().unwrap_or(0),
                        row["title"].as_str().unwrap_or("")
                    ));
                    if out.is_err() {
                        break;
                    }
                }
            }
            out
        }
        "get" => {
            if let Some(src) = val["source"].as_str() {
                write_stdout_str(src)
            } else {
                let mut res = write_stdout_line(&format!(
                    "{}\t{}",
                    val["id"].as_i64().unwrap_or(0),
                    val["title"].as_str().unwrap_or("")
                ));
                if res.is_ok()
                    && let Some(headings) = val["headings"].as_array()
                {
                    for h in headings {
                        let lvl = h["level"].as_u64().unwrap_or(1) as usize;
                        let text = h["text"].as_str().unwrap_or("");
                        res = write_stdout_line(&format!("{} {text}", "#".repeat(lvl)));
                        if res.is_err() {
                            break;
                        }
                    }
                }
                res
            }
        }
        _ => match serde_json::to_string_pretty(val) {
            Ok(s) => write_stdout_line(&s),
            Err(e) => return print_err(opts, ErrorCode::Internal, &e.to_string()),
        },
    };
    match res {
        Ok(()) => 0,
        Err(e) if e.kind() == io::ErrorKind::BrokenPipe => 0,
        Err(e) => print_err(opts, ErrorCode::Internal, &e.to_string()),
    }
}

fn print_err(opts: &GlobalOpts, code: ErrorCode, message: &str) -> i32 {
    if opts.json {
        let _ = emit_json_value(&json!({
            "ok": false,
            "error": { "code": code, "message": message }
        }));
    } else {
        eprintln!("tabula ctl: {message}");
    }
    code.exit_code()
}
