//! `tabula ctl` — shell-friendly CLI client over the local IPC socket, with a cold
//! OS-keyring fallback when `tabula` is closed.

use std::io::Read;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use serde_json::{Value, json};
use tabula_core::ipc::{
    ClientError, ErrorCode, IpcClient, StatusResult, default_socket_path, execute_store_op,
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
    about = "Control a running tabula instance (or sealed store via OS keyring)"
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
        #[arg(long)]
        limit: Option<u64>,
        #[arg(long)]
        offset: Option<u64>,
        #[arg(long)]
        tag: Option<String>,
        #[arg(long)]
        query: Option<String>,
    },
    /// FTS5 search.
    Search {
        query: String,
        #[arg(long)]
        limit: Option<u64>,
    },
    /// Get note metadata (and optionally source/headings).
    Get {
        id: String,
        #[arg(long)]
        source: bool,
        #[arg(long)]
        headings: bool,
    },
    /// Open note in editor.
    Open {
        id: String,
        #[arg(long)]
        heading: Option<String>,
        #[arg(long)]
        no_focus: bool,
        #[arg(long, hide = true)]
        focus: bool,
    },
    /// Create a new note.
    New {
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        content: Option<String>,
        #[arg(long = "tag")]
        tags: Vec<String>,
        #[arg(long)]
        open: bool,
        #[arg(long)]
        focus: bool,
    },
    /// Append text to a note (use '-' to read stdin).
    Append {
        id: String,
        text: String,
        #[arg(long)]
        no_newline: bool,
    },
    /// Prepend text to a note (use '-' to read stdin).
    Prepend {
        id: String,
        text: String,
        #[arg(long)]
        no_newline: bool,
    },
    /// Replace note source (use '-' to read stdin).
    Update {
        id: String,
        source: String,
        #[arg(long)]
        expected_updated_at: Option<f64>,
    },
    /// Permanently delete a note.
    Delete {
        id: String,
        #[arg(long)]
        confirm: bool,
    },
    /// Export a note as Markdown or PDF.
    Export {
        id: String,
        #[arg(long, default_value = "markdown")]
        format: String,
        #[arg(long)]
        out: String,
    },
    /// Show an editor overlay.
    Overlay {
        show: String,
        #[arg(long)]
        focus: bool,
    },
    /// Get or set appearance settings.
    Appearance {
        #[arg(long)]
        theme: Option<String>,
        #[arg(long)]
        glass: Option<bool>,
        #[arg(long)]
        opacity: Option<f64>,
    },
    /// Stream live NDJSON events.
    Events,
}

struct GlobalOpts {
    json: bool,
    socket: PathBuf,
    timeout: Duration,
    no_cold: bool,
}

/// Runs `tabula ctl <args...>` and returns the structured process exit code.
pub fn run<I, S>(args: I) -> i32
where
    I: IntoIterator<Item = S>,
    S: Into<String>,
{
    let raw: Vec<String> = std::iter::once("tabula ctl".to_owned())
        .chain(args.into_iter().map(Into::into))
        .collect();
    let json_flag = raw.iter().any(|a| a == "--json");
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
                        println!(
                            "{}",
                            serde_json::to_string(&json!({
                                "ok": false,
                                "error": { "code": ErrorCode::InvalidParams, "message": e.to_string().trim() }
                            }))
                            .unwrap()
                        );
                    } else {
                        let _ = e.print();
                    }
                    return 1;
                }
            }
        }
    };

    let opts = GlobalOpts {
        json: cli.json,
        socket: cli.socket.unwrap_or_else(default_socket_path),
        timeout: Duration::from_millis(cli.timeout),
        no_cold: cli.no_cold,
    };

    if matches!(cli.command, Command::Events) {
        return run_events(&opts);
    }

    let cmd_name = command_name(&cli.command);
    let (op, params) = match command_to_rpc(cli.command) {
        Ok(pair) => pair,
        Err(msg) => return print_err(&opts, ErrorCode::InvalidParams, &msg),
    };

    match IpcClient::connect(&opts.socket, opts.timeout) {
        Ok(mut client) => match client.call(op, params) {
            Ok(resp) if resp.ok => {
                let val = resp.result.unwrap_or_else(|| json!({}));
                print_ok(&opts, cmd_name, &val);
                0
            }
            Ok(resp) => {
                let err = resp.error.unwrap_or(tabula_core::ipc::IpcError {
                    code: ErrorCode::Internal,
                    message: "unknown error".to_owned(),
                });
                print_err(&opts, err.code, &err.message)
            }
            Err(e) => print_err(&opts, ErrorCode::Internal, &e.to_string()),
        },
        Err(ClientError::NotRunning(_)) => run_cold(&opts, cmd_name, op, &params),
        Err(e) => print_err(&opts, ErrorCode::Internal, &e.to_string()),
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

fn read_text_or_stdin(arg: &str) -> Result<String, String> {
    if arg == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| format!("failed to read stdin: {e}"))?;
        Ok(buf)
    } else {
        Ok(arg.to_owned())
    }
}

fn command_to_rpc(cmd: Command) -> Result<(&'static str, Value), String> {
    match cmd {
        Command::Hello => Ok(("system.hello", json!({}))),
        Command::Status => Ok(("store.status", json!({}))),
        Command::Lock => Ok(("store.lock", json!({}))),
        Command::Focus => Ok(("window.focus", json!({}))),
        Command::Quit => Ok(("window.quit", json!({}))),
        Command::List {
            limit,
            offset,
            tag,
            query,
        } => Ok((
            "notes.list",
            json!({ "limit": limit, "offset": offset, "tag": tag, "query": query }),
        )),
        Command::Search { query, limit } => {
            Ok(("notes.search", json!({ "query": query, "limit": limit })))
        }
        Command::Get {
            id,
            source,
            headings,
        } => Ok((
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
            focus,
        } => Ok((
            "notes.open",
            json!({
                "id": parse_id_value(&id)?,
                "heading": heading,
                "focus_window": if no_focus { false } else { focus || !no_focus },
            }),
        )),
        Command::New {
            title,
            content,
            tags,
            open,
            focus,
        } => {
            let content = content.as_deref().map(read_text_or_stdin).transpose()?;
            Ok((
                "notes.create",
                json!({
                    "title": title,
                    "content": content.unwrap_or_default(),
                    "tags": tags,
                    "open": open,
                    "focus_window": focus,
                }),
            ))
        }
        Command::Append {
            id,
            text,
            no_newline,
        } => Ok((
            "notes.append",
            json!({
                "id": parse_id_value(&id)?,
                "text": read_text_or_stdin(&text)?,
                "newline": !no_newline,
            }),
        )),
        Command::Prepend {
            id,
            text,
            no_newline,
        } => Ok((
            "notes.prepend",
            json!({
                "id": parse_id_value(&id)?,
                "text": read_text_or_stdin(&text)?,
                "newline": !no_newline,
            }),
        )),
        Command::Update {
            id,
            source,
            expected_updated_at,
        } => Ok((
            "notes.update",
            json!({
                "id": parse_id_value(&id)?,
                "source": read_text_or_stdin(&source)?,
                "expected_updated_at": expected_updated_at,
            }),
        )),
        Command::Delete { id, confirm } => Ok((
            "notes.delete",
            json!({ "id": parse_id_value(&id)?, "confirm": confirm }),
        )),
        Command::Export { id, format, out } => Ok((
            "notes.export",
            json!({
                "id": parse_id_value(&id)?,
                "format": format,
                "dest_path": out,
            }),
        )),
        Command::Overlay { show, focus } => {
            Ok(("ui.overlay", json!({ "show": show, "focus_window": focus })))
        }
        Command::Appearance {
            theme,
            glass,
            opacity,
        } => Ok((
            "ui.appearance",
            json!({ "theme": theme, "glass": glass, "glass_opacity": opacity }),
        )),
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
                if opts.json {
                    println!("{}", serde_json::to_string(&ev).unwrap());
                } else {
                    println!("{} {}", ev.event, ev.data);
                }
            }
            Err(e) => return print_err(opts, ErrorCode::Internal, &e.to_string()),
        }
    }
    0
}

fn run_cold(opts: &GlobalOpts, cmd: &str, op: &str, params: &Value) -> i32 {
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
            glass_opacity: Some(cfg.glass_opacity),
        };
        print_ok(opts, cmd, &serde_json::to_value(status).unwrap());
        return 0;
    }

    if cmd == "lock" {
        let _ = keyring::evict_passphrase(&store_path);
        print_ok(opts, cmd, &json!({ "locked": true, "cold": true }));
        return 0;
    }

    if opts.no_cold || !cfg.keyring {
        return print_err(opts, ErrorCode::NotRunning, "tabula is not running");
    }

    match op {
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

    match execute_store_op(
        &store,
        op,
        params,
        None,
        now_secs(),
        crate::fonts::EMBEDDED_FONTS,
    ) {
        Ok(val) => {
            print_ok(opts, cmd, &val);
            0
        }
        Err((code, msg)) => print_err(opts, code, &msg),
    }
}

fn print_ok(opts: &GlobalOpts, cmd: &str, val: &Value) {
    if opts.json {
        println!("{}", serde_json::to_string(val).unwrap());
        return;
    }
    match cmd {
        "status" => {
            let state = val["state"].as_str().unwrap_or("unknown");
            let running = val["running"].as_bool().unwrap_or(false);
            if let Some(title) = val["active_note"]["title"].as_str() {
                println!("{state} (running={running}) — {title}");
            } else {
                println!("{state} (running={running})");
            }
        }
        "list" | "search" => {
            let key = if cmd == "list" { "notes" } else { "hits" };
            if let Some(arr) = val[key].as_array() {
                for row in arr {
                    println!(
                        "{}\t{}",
                        row["id"].as_i64().unwrap_or(0),
                        row["title"].as_str().unwrap_or("")
                    );
                }
            }
        }
        "get" => {
            if let Some(src) = val["source"].as_str() {
                print!("{src}");
            } else {
                println!(
                    "{}\t{}",
                    val["id"].as_i64().unwrap_or(0),
                    val["title"].as_str().unwrap_or("")
                );
            }
        }
        _ => println!("{}", serde_json::to_string_pretty(val).unwrap()),
    }
}

fn print_err(opts: &GlobalOpts, code: ErrorCode, message: &str) -> i32 {
    if opts.json {
        println!(
            "{}",
            serde_json::to_string(&json!({
                "ok": false,
                "error": { "code": code, "message": message }
            }))
            .unwrap()
        );
    } else {
        eprintln!("tabula ctl: {message}");
    }
    code.exit_code()
}
