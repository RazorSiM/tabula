//! `tabula` entry point.
//!
//! ```sh
//! nix develop -c cargo run --locked -p tabula -- [path]
//! ```
//!
//! With a path argument the buffer is that file (File mode: Ctrl+S saves
//! back to it, atomically, through `tabula-core`, with the store left sealed);
//! without one the app opens the Leaf Unlock prompt for the sealed SQLite store.

use std::path::PathBuf;
use std::process::exit;

use gpui::{
    App, AppContext, Bounds, TextRenderingMode, TitlebarOptions, WindowBackgroundAppearance,
    WindowBounds, WindowOptions, px, size,
};
use gpui_platform::application;

use tabula::editor::Editor;

fn main() {
    let mut args = std::env::args_os().skip(1).peekable();
    if args.peek().is_some_and(|a| a == "ctl") {
        args.next();
        exit(tabula::ctl::run(args));
    }
    if args.peek().is_some_and(|a| a == "--help" || a == "-h") {
        println!(
            "tabula {}\n\nUSAGE:\n  tabula [path]\n  tabula ctl <SUBCOMMAND>\n\nRun `tabula ctl --help` for IPC and CLI subcommands.",
            env!("CARGO_PKG_VERSION")
        );
        return;
    }
    if args.peek().is_some_and(|a| a == "--version" || a == "-V") {
        println!("tabula {}", env!("CARGO_PKG_VERSION"));
        return;
    }

    // File mode: a single path argument is the document, byte-verbatim.
    let file_arg = match (args.next(), args.next()) {
        (None, _) => None,
        (Some(arg), None) => {
            let path = PathBuf::from(arg);
            let source = tabula_core::file_mode::read_source(&path).unwrap_or_else(|err| {
                eprintln!("tabula: cannot open {}: {err}", path.display());
                exit(1);
            });
            Some((source, path))
        }
        (Some(_), Some(_)) => {
            eprintln!("tabula: too many arguments\nusage: tabula [path] | tabula ctl <subcommand>");
            exit(1);
        }
    };

    application().run(move |cx: &mut App| {
        tabula::fonts::load_fonts(cx);
        cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
        Editor::bind_keys(cx);
        let config_path = tabula::config::default_config_path();
        let store_path = tabula::config::default_store_path();
        let cfg = config_path
            .as_deref()
            .map(tabula::config::load_config)
            .unwrap_or_default();

        let initial_bg = if cfg.glass {
            WindowBackgroundAppearance::Blurred
        } else {
            WindowBackgroundAppearance::Opaque
        };

        let ipc_started = if file_arg.is_none() && cfg.ipc {
            match tabula::ipc::IpcServer::start(tabula_core::ipc::default_socket_path()) {
                Ok(started) => Some(started),
                Err(err) => {
                    eprintln!("tabula: ipc disabled ({err})");
                    None
                }
            }
        } else {
            None
        };
        let (ipc_server, ipc_events, ipc_rx) = match ipc_started {
            Some((srv, bus, rx)) => (Some(std::sync::Arc::new(srv)), Some(bus), Some(rx)),
            None => (None, None, None),
        };
        let ipc_server_loop = ipc_server.clone();

        let bounds = Bounds::centered(None, size(px(1440.), px(1080.)), cx);
        let window = cx
            .open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    titlebar: Some(TitlebarOptions {
                        title: Some("tabula".into()),
                        ..Default::default()
                    }),
                    window_background: initial_bg,
                    focus: true,
                    window_min_size: Some(size(px(420.), px(360.))),
                    app_id: Some("tabula".to_owned()),
                    ..Default::default()
                },
                move |window, cx| {
                    let srv_close = ipc_server.clone();
                    let editor = cx.new(|cx| {
                        let mut ed = Editor::open_app_with_config(
                            file_arg,
                            store_path,
                            cfg,
                            config_path,
                            cx,
                        );
                        ed.ipc_events = ipc_events;
                        ed.ipc_server = ipc_server;
                        ed
                    });
                    let weak = editor.downgrade();
                    window.on_window_should_close(cx, move |_, cx| {
                        let _ = weak.update(cx, |e, _| e.flush_and_gc());
                        if let Some(srv) = &srv_close {
                            srv.shutdown_and_cleanup();
                        }
                        true
                    });
                    editor
                },
            )
            .expect("failed to open window");

        if let Some(rx) = ipc_rx {
            let win_handle = window;
            cx.spawn(async move |cx| {
                while let Ok(pending) = rx.recv().await {
                    let req_id = pending.req.id;
                    let (resp, should_quit) = win_handle
                        .update(cx, |editor, window, cx| {
                            tabula::ipc::dispatch_request(editor, window, cx, &pending.req)
                        })
                        .unwrap_or_else(|err| {
                            (
                                tabula_core::ipc::Response::err(
                                    req_id,
                                    tabula_core::ipc::ErrorCode::Internal,
                                    err.to_string(),
                                ),
                                false,
                            )
                        });
                    let _ = pending.reply.send(resp);
                    if should_quit {
                        if let Some(srv) = &ipc_server_loop {
                            srv.shutdown_and_cleanup();
                        }
                        cx.update(|cx| cx.quit());
                        break;
                    }
                }
            })
            .detach();
        }

        window
            .update(cx, |editor, window, cx| {
                window.set_background_appearance(initial_bg);
                let handle = editor.focus_handle.clone();
                window.focus(&handle, cx);
                cx.activate(true);
            })
            .expect("failed to focus window");
    });
}
