use std::io::{BufRead, BufReader, Write};
use std::time::Duration;

use tabula_core::ipc::{
    ErrorCode, Event, IpcClient, PROTOCOL_VERSION, Request, Response, bind_socket, verify_peer_uid,
};
use tempfile::TempDir;

#[test]
fn protocol_types_round_trip_json() {
    let req = Request {
        id: 7,
        op: "notes.search".to_owned(),
        params: serde_json::json!({"query": "noctalia", "limit": 8}),
    };
    let raw = serde_json::to_string(&req).expect("serialize req");
    let decoded: Request = serde_json::from_str(&raw).expect("deserialize req");
    assert_eq!(decoded, req);

    let err = Response::err(7, ErrorCode::Locked, "store is sealed");
    let err_raw = serde_json::to_string(&err).expect("serialize err");
    assert!(err_raw.contains("\"code\":\"locked\""));
    let err_dec: Response = serde_json::from_str(&err_raw).expect("deserialize err");
    assert_eq!(err_dec, err);
    assert_eq!(ErrorCode::Locked.exit_code(), 3);
    assert_eq!(ErrorCode::NotRunning.exit_code(), 2);
    assert_eq!(ErrorCode::NotFound.exit_code(), 4);
    assert_eq!(ErrorCode::Conflict.exit_code(), 5);

    let ev = Event {
        event: "store.locked".to_owned(),
        ts: 1_700_000_000.0,
        data: serde_json::json!({}),
    };
    let ev_raw = serde_json::to_string(&ev).expect("serialize event");
    let ev_dec: Event = serde_json::from_str(&ev_raw).expect("deserialize event");
    assert_eq!(ev_dec, ev);
}

#[test]
fn bind_socket_cleans_stale_and_refuses_live_listener() {
    let dir = TempDir::new().expect("tempdir");
    let sock_path = dir.path().join("tabula").join("ipc.sock");

    // Stale regular file / dead socket should be cleaned up and bound cleanly.
    std::fs::create_dir_all(sock_path.parent().unwrap()).expect("mkdir");
    std::fs::write(&sock_path, b"stale").expect("write stale file");

    let listener = bind_socket(&sock_path).expect("binds over stale path");
    let err = bind_socket(&sock_path).expect_err("refuses live listener");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    drop(listener);
}

#[test]
fn client_calls_and_subscribes_over_unix_socket() {
    let dir = TempDir::new().expect("tempdir");
    let sock_path = dir.path().join("ipc.sock");
    let listener = bind_socket(&sock_path).expect("bind");

    let server = std::thread::spawn(move || {
        // First connection: single request/response.
        let (stream, _) = listener.accept().expect("accept 1");
        verify_peer_uid(&stream).expect("peer uid matches");
        let mut reader = BufReader::new(stream.try_clone().expect("clone"));
        let mut writer = stream;
        let mut line = String::new();
        reader.read_line(&mut line).expect("read req");
        let req: Request = serde_json::from_str(&line).expect("parse req");
        let resp = Response::ok(
            req.id,
            serde_json::json!({"protocol_version": PROTOCOL_VERSION}),
        );
        let out = serde_json::to_string(&resp).expect("serialize resp");
        writeln!(writer, "{out}").expect("write resp");

        // Second connection: event stream.
        let (stream2, _) = listener.accept().expect("accept 2");
        let mut reader2 = BufReader::new(stream2.try_clone().expect("clone 2"));
        let mut writer2 = stream2;
        let mut sub_line = String::new();
        reader2.read_line(&mut sub_line).expect("read sub");
        let sub_req: Request = serde_json::from_str(&sub_line).expect("parse sub");
        assert_eq!(sub_req.op, "events.subscribe");
        let sub_resp = Response::ok(sub_req.id, serde_json::json!({"subscribed": true}));
        writeln!(writer2, "{}", serde_json::to_string(&sub_resp).unwrap()).unwrap();
        let ev = Event {
            event: "note.saved".to_owned(),
            ts: 123.0,
            data: serde_json::json!({"id": 42}),
        };
        writeln!(writer2, "{}", serde_json::to_string(&ev).unwrap()).unwrap();
    });

    let mut client = IpcClient::connect(&sock_path, Duration::from_secs(2)).expect("connect 1");
    let resp = client
        .call("system.hello", serde_json::json!({}))
        .expect("call");
    assert!(resp.ok);
    assert_eq!(
        resp.result.unwrap()["protocol_version"],
        serde_json::json!(PROTOCOL_VERSION)
    );
    drop(client);

    let sub_client = IpcClient::connect(&sock_path, Duration::from_secs(2)).expect("connect 2");
    let mut events = sub_client.subscribe().expect("subscribe");
    let ev = events.next().expect("event item").expect("valid event");
    assert_eq!(ev.event, "note.saved");
    assert_eq!(ev.data["id"], 42);

    server.join().expect("server thread");
}
