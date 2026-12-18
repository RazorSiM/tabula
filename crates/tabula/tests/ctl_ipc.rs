use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use serde_json::json;
use tabula_core::ipc::{ErrorCode, PROTOCOL_VERSION, Request, Response, bind_socket};
use tempfile::TempDir;

#[test]
fn ctl_returns_exit_2_when_socket_absent_and_no_cold() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("missing.sock");
    let code = tabula::ctl::run([
        "--socket",
        sock.to_str().unwrap(),
        "--no-cold",
        "--json",
        "list",
    ]);
    assert_eq!(code, ErrorCode::NotRunning.exit_code());

    // `--no-cold lock` and `--socket <custom> lock` must not touch the keyring or claim cold lock.
    let lock_code = tabula::ctl::run([
        "--socket",
        sock.to_str().unwrap(),
        "--no-cold",
        "--json",
        "lock",
    ]);
    assert_eq!(lock_code, ErrorCode::NotRunning.exit_code());

    let custom_sock_lock = tabula::ctl::run(["--socket", sock.to_str().unwrap(), "--json", "lock"]);
    assert_eq!(custom_sock_lock, ErrorCode::NotRunning.exit_code());
}

#[test]
fn ctl_rejects_non_finite_floats() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("missing.sock");
    assert_eq!(
        tabula::ctl::run([
            "--socket",
            sock.to_str().unwrap(),
            "--json",
            "appearance",
            "--opacity",
            "NaN",
        ]),
        ErrorCode::InvalidParams.exit_code()
    );
    assert_eq!(
        tabula::ctl::run([
            "--socket",
            sock.to_str().unwrap(),
            "--json",
            "update",
            "1",
            "body",
            "--expected-updated-at",
            "inf",
        ]),
        ErrorCode::InvalidParams.exit_code()
    );
}

#[test]
fn ctl_talks_to_live_unix_socket_and_maps_exit_codes() {
    let dir = TempDir::new().unwrap();
    let sock = dir.path().join("ipc.sock");
    let listener = bind_socket(&sock).expect("bind");

    let srv = std::thread::spawn(move || {
        for _ in 0..3 {
            let (stream, _) = listener.accept().expect("accept");
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut writer = stream;
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let req: Request = serde_json::from_str(&line).unwrap();
            let resp = match req.op.as_str() {
                "system.hello" => Response::ok(
                    req.id,
                    json!({ "protocol_version": PROTOCOL_VERSION, "pid": 1 }),
                ),
                "notes.list" => Response::err(req.id, ErrorCode::Locked, "store is sealed"),
                "notes.get" => Response::err(req.id, ErrorCode::NotFound, "note not found"),
                _ => Response::err(req.id, ErrorCode::InvalidParams, "unexpected"),
            };
            writeln!(writer, "{}", serde_json::to_string(&resp).unwrap()).unwrap();
        }
    });

    // Give listener a moment; bind_socket is already listening.
    std::thread::sleep(Duration::from_millis(10));

    let sock_str = sock.to_str().unwrap();
    assert_eq!(
        tabula::ctl::run(["--socket", sock_str, "--json", "hello"]),
        0
    );
    assert_eq!(
        tabula::ctl::run(["--socket", sock_str, "--json", "list"]),
        ErrorCode::Locked.exit_code()
    );
    assert_eq!(
        tabula::ctl::run(["--socket", sock_str, "--json", "get", "999"]),
        ErrorCode::NotFound.exit_code()
    );

    srv.join().unwrap();
}
