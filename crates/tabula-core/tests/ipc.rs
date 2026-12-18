use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixListener;
use std::time::Duration;

use tabula_core::Store;
use tabula_core::ipc::{
    CreateParams, ErrorCode, Event, IpcClient, PROTOCOL_VERSION, Request, Response, bind_socket,
    build_new_note_source, execute_store_op, verify_peer_uid,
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
fn bind_socket_cleans_stale_socket_and_refuses_regular_file_or_live_listener() {
    let dir = TempDir::new().expect("tempdir");
    let sock_path = dir.path().join("tabula").join("ipc.sock");

    // Must never unlink a regular file.
    std::fs::create_dir_all(sock_path.parent().unwrap()).expect("mkdir");
    std::fs::write(&sock_path, b"important").expect("write regular file");
    let reg_err = bind_socket(&sock_path).expect_err("must refuse regular file");
    assert_eq!(reg_err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(&sock_path).unwrap(), b"important");
    std::fs::remove_file(&sock_path).unwrap();

    // Dead Unix socket should be cleaned up and rebound cleanly.
    let dead = UnixListener::bind(&sock_path).expect("bind dead");
    drop(dead);
    let listener = bind_socket(&sock_path).expect("binds over stale socket");
    let err = bind_socket(&sock_path).expect_err("refuses live listener");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrInUse);
    drop(listener);
}

#[test]
fn notes_list_handles_u64_max_offset_query_plus_tag_and_yaml_escaping() {
    let dir = TempDir::new().expect("tempdir");
    let store = Store::open(dir.path().join("notes.db"), "pw").expect("open");
    let now = 1_700_000_000.0;

    // 5 notes matching "alpha"; only the oldest has tag "target".
    store
        .save_note("---\ntags: [target]\n---\n\n# alpha 1\n", now)
        .unwrap();
    for i in 2..=5 {
        store
            .save_note(&format!("# alpha {i}\n"), now + f64::from(i))
            .unwrap();
    }

    // query + tag with limit=1 must still find the tagged note ranked past limit.
    let res = execute_store_op(
        &store,
        "notes.list",
        &serde_json::json!({ "query": "alpha", "tag": "target", "limit": 1 }),
        None,
        now + 10.0,
        &[],
    )
    .expect("query+tag list");
    assert_eq!(res["notes"].as_array().unwrap().len(), 1);
    assert_eq!(res["notes"][0]["title"], "alpha 1");

    // u64::MAX offset must not panic or overflow.
    let empty = execute_store_op(
        &store,
        "notes.list",
        &serde_json::json!({ "query": "alpha", "offset": u64::MAX, "limit": 10 }),
        None,
        now + 10.0,
        &[],
    )
    .expect("u64::MAX offset");
    assert!(empty["notes"].as_array().unwrap().is_empty());

    // Special tag characters are YAML-escaped and existing frontmatter is preserved.
    let src = build_new_note_source(&CreateParams {
        title: Some("Tagged".to_owned()),
        content: "Body".to_owned(),
        tags: vec!["a, b".to_owned(), "c:d".to_owned()],
        ..Default::default()
    });
    assert!(src.contains("\"a, b\""));
    assert!(src.contains("\"c:d\""));

    let fm_src = build_new_note_source(&CreateParams {
        content: "---\ntags: [keep]\n---\n\nHello".to_owned(),
        tags: vec!["extra".to_owned()],
        ..Default::default()
    });
    assert_eq!(fm_src.matches("---\n").count(), 2);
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
