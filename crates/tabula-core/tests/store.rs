//! The store harness: every tabula-core store test opens a real SQLite database in a fresh
//! temp directory — the same shape the app's XDG data home gives it, never a mock (spec,
//! "Testing Decisions").

use tabula_core::{NoteId, Store};
use tempfile::TempDir;

/// The passphrase every test store here is sealed with.
const PASSPHRASE: &str = "wax and lanterns";

/// A store backed by `notes.db` in a private temp directory that outlives the store.
fn harness() -> (TempDir, Store) {
    let dir = TempDir::new().expect("a fresh temp directory");
    let store = Store::open(dir.path().join("notes.db"), PASSPHRASE).expect("the store opens");
    (dir, store)
}

/// A fixed clock (unix seconds) so recency ranking is deterministic.
const NOW: f64 = 1_700_000_000.0;

#[test]
fn opening_creates_one_database_file_and_nothing_else() {
    let (dir, _store) = harness();
    let entries: Vec<_> = std::fs::read_dir(dir.path())
        .expect("the temp directory is readable")
        .collect();
    assert_eq!(entries.len(), 1, "the store is exactly one file");
    assert!(
        dir.path().join("notes.db").is_file(),
        "the SQLite database itself"
    );
}

#[test]
fn a_saved_note_round_trips_its_source_verbatim() {
    let (_dir, store) = harness();
    let id: NoteId = store
        .save_note(
            "---\ntitle: wax\ntags: [capture, quick]\n---\n\n# first thought\n",
            NOW,
        )
        .expect("the note saves");
    assert_eq!(store.note_count().expect("the count reads"), 1);
    assert_eq!(
        store.note_source(id).expect("the source reads"),
        "---\ntitle: wax\ntags: [capture, quick]\n---\n\n# first thought\n",
        "frontmatter and body come back byte for byte"
    );
}

#[test]
fn an_updated_note_keeps_one_row_and_round_trips_its_new_source() {
    let (_dir, store) = harness();
    let id = store
        .save_note("first thought\n", NOW)
        .expect("the note saves");
    store
        .update_note(
            id,
            "---\ntitle: wax\ntags: [capture]\n---\n\nrewritten\n",
            NOW + 60.0,
        )
        .expect("the update writes");
    assert_eq!(
        store.note_count().expect("the count reads"),
        1,
        "an update never adds a row"
    );
    assert_eq!(
        store.note_source(id).expect("the source reads"),
        "---\ntitle: wax\ntags: [capture]\n---\n\nrewritten\n"
    );
}

#[test]
fn search_finds_a_note_by_title_body_and_tag() {
    let (_dir, store) = harness();
    store
        .save_note(
            "---\ntitle: wax tablets\ntags: [capture]\n---\n\nwipe, write, wipe\n",
            NOW,
        )
        .expect("the note saves");
    store
        .save_note("# harbor lights\n\nships after dark\n", NOW)
        .expect("the note saves");

    let find = |query: &str| -> Vec<String> {
        store
            .search(query, 10, NOW)
            .expect("search runs")
            .into_iter()
            .map(|hit| hit.title)
            .collect()
    };
    assert_eq!(find("tablets"), ["wax tablets"], "by frontmatter title");
    assert_eq!(find("wipe"), ["wax tablets"], "by body");
    assert_eq!(find("capture"), ["wax tablets"], "by tag");
    assert_eq!(find("harbor"), ["harbor lights"], "by derived title");
    assert!(
        find("harbor").iter().all(|t| t != "wax tablets"),
        "the other note stays out"
    );
}

#[test]
fn search_matches_prefixes_and_multiple_terms_across_columns() {
    let (_dir, store) = harness();
    store
        .save_note(
            "---\ntitle: wax tablets\ntags: [capture]\n---\n\nwipe, write, wipe\n",
            NOW,
        )
        .expect("the note saves");
    store
        .save_note("# harbor lights\n\nships after dark\n", NOW)
        .expect("the note saves");

    let find = |query: &str| -> Vec<String> {
        store
            .search(query, 10, NOW)
            .expect("search runs")
            .into_iter()
            .map(|hit| hit.title)
            .collect()
    };
    assert_eq!(
        find("wax tab"),
        ["wax tablets"],
        "prefix terms across title words"
    );
    assert_eq!(
        find("wipe capture"),
        ["wax tablets"],
        "terms may span body and tags"
    );
    assert!(
        find("wax harbor").is_empty(),
        "a note must match every term"
    );
}

#[test]
fn an_empty_query_matches_nothing() {
    let (_dir, store) = harness();
    store.save_note("a thought\n", NOW).expect("the note saves");
    assert!(
        store.search("", 10, NOW).expect("search runs").is_empty(),
        "the Palette opens on an empty query with nothing listed"
    );
}

#[test]
fn a_title_match_outranks_a_body_match_however_new_the_body_is() {
    let (_dir, store) = harness();
    // The title match is a day old; the body match is being written right now.
    store
        .save_note(
            "---\ntitle: needle\n---\n\nunrelated prose\n",
            NOW - 86_400.0,
        )
        .expect("the note saves");
    store
        .save_note(
            "# prose\n\nmany words many words many words needle many words\n",
            NOW,
        )
        .expect("the note saves");
    let hits = store.search("needle", 10, NOW).expect("search runs");
    assert_eq!(hits[0].title, "needle", "relevance outranks recency");
}

#[test]
fn equally_relevant_hits_rank_the_newest_note_first() {
    let (_dir, store) = harness();
    let same_source = "the same thought twice\n";
    store
        .save_note(same_source, NOW - 30.0 * 86_400.0)
        .expect("the older note saves");
    let newer = store
        .save_note(same_source, NOW)
        .expect("the newer note saves");
    let hits = store.search("thought", 10, NOW).expect("search runs");
    assert_eq!(hits[0].id, newer, "recency favors the newer note");
    assert_eq!(hits.len(), 2);
}

#[test]
fn search_respects_the_limit() {
    let (_dir, store) = harness();
    for i in 0..5 {
        store
            .save_note(&format!("thought number {i}\n"), NOW + i as f64)
            .expect("the note saves");
    }
    assert_eq!(
        store.search("thought", 3, NOW).expect("search runs").len(),
        3
    );
}

#[test]
fn an_updated_note_is_searched_by_its_new_text_not_its_old() {
    let (_dir, store) = harness();
    let id = store
        .save_note("first thought\n", NOW)
        .expect("the note saves");
    store
        .update_note(id, "rewritten thought\n", NOW + 1.0)
        .expect("the update writes");
    assert!(
        store
            .search("first", 10, NOW)
            .expect("search runs")
            .is_empty(),
        "the old text no longer matches"
    );
    assert_eq!(
        store.search("rewritten", 10, NOW).expect("search runs")[0].id,
        id
    );
}

/// The All Notes list's unfiltered rows: every note, most recently updated first — an update
/// moves its note back to the top.
#[test]
fn list_notes_orders_most_recently_updated_first() {
    let (_dir, store) = harness();
    store
        .save_note("# oldest\n", NOW - 2.0 * 86_400.0)
        .expect("the note saves");
    let moved = store
        .save_note("# middle\n", NOW - 86_400.0)
        .expect("the note saves");
    store.save_note("# newest\n", NOW).expect("the note saves");
    store
        .update_note(moved, "# middle rewritten\n", NOW)
        .expect("the update writes");

    let titles: Vec<String> = store
        .list_notes()
        .expect("the list reads")
        .into_iter()
        .map(|note| note.title)
        .collect();
    assert_eq!(
        titles,
        ["middle rewritten", "newest", "oldest"],
        "an update makes its note the most recent one again"
    );
}

/// One All Notes row carries everything the row shows: title, tags, the clock it was last
/// updated, and a snippet of its prose past the title.
#[test]
fn one_listed_note_carries_title_tags_clock_and_snippet() {
    let (_dir, store) = harness();
    store
        .save_note(
            "---\ntitle: wax\ntags: [capture, quick]\n---\n\nwipe, write, wipe\n",
            NOW - 90.0,
        )
        .expect("the note saves");

    let listed = store.list_notes().expect("the list reads");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].title, "wax");
    assert_eq!(listed[0].tags, "capture quick");
    assert_eq!(listed[0].updated_at, NOW - 90.0);
    assert_eq!(listed[0].snippet, "wipe, write, wipe");
    assert!(
        store.note_source(listed[0].id).is_ok(),
        "the row's id opens its note"
    );
}

/// The All Notes filter narrows by title, body and tag through the same FTS the Palette
/// searches, and an empty filter matches nothing — the unfiltered list is `list_notes`
/// Ordered most-recently-updated first.
#[test]
fn the_all_notes_filter_narrows_by_title_body_and_tag() {
    let (_dir, store) = harness();
    store
        .save_note(
            "---\ntitle: wax tablets\ntags: [capture]\n---\n\nwipe, write, wipe\n",
            NOW,
        )
        .expect("the note saves");
    store
        .save_note("# harbor lights\n\nships after dark\n", NOW - 60.0)
        .expect("the note saves");

    let matches = |query: &str| -> Vec<String> {
        store
            .filter_notes(query, 10, NOW)
            .expect("the filter runs")
            .into_iter()
            .map(|note| note.title)
            .collect()
    };
    assert_eq!(matches("wax"), ["wax tablets"], "by title");
    assert_eq!(matches("wipe"), ["wax tablets"], "by body");
    assert_eq!(matches("capture"), ["wax tablets"], "by tag");
    assert!(
        store
            .filter_notes("", 10, NOW)
            .expect("the filter runs")
            .is_empty(),
        "an empty filter matches nothing — the unfiltered list is list_notes"
    );
    let filtered = store
        .filter_notes("wipe", 10, NOW)
        .expect("the filter runs");
    assert_eq!(
        filtered[0].snippet, "wipe, write, wipe",
        "a filtered row carries its snippet too"
    );
    assert_eq!(
        filtered[0].updated_at, NOW,
        "and the clock it was last updated"
    );
}

/// The All Notes filter respects its limit, like the Palette's search does.
#[test]
fn the_all_notes_filter_respects_the_limit() {
    let (_dir, store) = harness();
    for i in 0..5 {
        store
            .save_note(&format!("thought number {i}\n"), NOW + i as f64)
            .expect("the note saves");
    }
    assert_eq!(
        store
            .filter_notes("thought", 3, NOW)
            .expect("the filter runs")
            .len(),
        3
    );
}

/// Delete: the note's row and its FTS mirror leave together — search
/// and the list no longer find it, the other notes keep their rows, and both stay findable.
#[test]
fn a_deleted_note_is_gone_from_search_and_the_list_while_the_others_survive() {
    let (_dir, store) = harness();
    let wax = store
        .save_note(
            "---\ntitle: wax tablets\ntags: [capture]\n---\n\nwipe, write, wipe\n",
            NOW,
        )
        .expect("the note saves");
    store
        .save_note("# harbor lights\n\nships after dark\n", NOW + 1.0)
        .expect("the note saves");

    assert!(
        store.delete_note(wax).expect("the delete writes"),
        "a note the store holds is removed"
    );
    assert_eq!(
        store.note_count().expect("the count reads"),
        1,
        "the row is gone"
    );
    assert!(
        store
            .search("wipe", 10, NOW)
            .expect("search runs")
            .is_empty(),
        "the FTS mirror went with the row"
    );
    let titles: Vec<String> = store
        .list_notes()
        .expect("the list reads")
        .into_iter()
        .map(|note| note.title)
        .collect();
    assert_eq!(
        titles,
        ["harbor lights"],
        "the other note survives the list"
    );
    assert_eq!(
        store.search("harbor", 10, NOW).expect("search runs").len(),
        1,
        "and stays searchable"
    );
}

/// Deleting a note the store does not hold is a clean no-op: nothing is
/// removed, and the store's own file is byte for byte what it was.
#[test]
fn deleting_a_note_the_store_does_not_hold_is_a_clean_no_op() {
    let (dir, store) = harness();
    store.save_note("a thought\n", NOW).expect("the note saves");
    let before = std::fs::read(dir.path().join("notes.db")).expect("the store's file reads");

    assert!(
        !store.delete_note(99).expect("the delete runs"),
        "nothing was removed"
    );
    assert_eq!(store.note_count().expect("the count reads"), 1);
    assert_eq!(
        std::fs::read(dir.path().join("notes.db")).expect("the store's file reads"),
        before,
        "the store's file is byte for byte what it was"
    );
}

/// The Backup command's storage half: a snapshot taken at a fixed clock lands
/// in the backups directory beside the live database, its own name carrying that clock to
/// the millisecond and the live file's stem, and nothing else appears there.
#[test]
fn a_backup_lands_timestamped_beside_the_live_database() {
    let (dir, store) = harness();
    store.save_note("a thought\n", NOW).expect("the note saves");
    let snapshot = store.backup(NOW + 60.0).expect("the backup writes");

    let backups = dir.path().join("backups");
    assert_eq!(
        snapshot.parent(),
        Some(backups.as_path()),
        "the backups directory sits beside the live database"
    );
    assert!(snapshot.is_file(), "the snapshot exists");
    let name = snapshot.file_name().unwrap().to_string_lossy().into_owned();
    assert!(
        name.starts_with("notes-backup-"),
        "the snapshot's name carries the live file's stem: {name}"
    );
    assert!(
        name.ends_with(&format!("{}.db", ((NOW + 60.0) * 1000.0) as i64)),
        "and the clock the backup was taken at, to the millisecond: {name}"
    );
    let entries: Vec<_> = std::fs::read_dir(&backups)
        .expect("the backups directory is readable")
        .collect();
    assert_eq!(entries.len(), 1, "the one backup is the one file in it");
}

/// The Backup round-trip: the snapshot opens as a store in its own right, passes
/// SQLite's own integrity check, and holds exactly what the live one does — notes verbatim,
/// and the FTS mirror every search reads.
#[test]
fn a_backup_opens_as_a_valid_store_with_identical_content() {
    let (_dir, store) = harness();
    let wax = store
        .save_note(
            "---\ntitle: wax\ntags: [capture]\n---\n\nwipe, write, wipe\n",
            NOW,
        )
        .expect("the note saves");
    let harbor = store
        .save_note("# harbor lights\n\nships after dark\n", NOW + 1.0)
        .expect("the note saves");
    let snapshot = store.backup(NOW + 60.0).expect("the backup writes");

    let copy = Store::open(&snapshot, PASSPHRASE).expect("the snapshot opens as a store");
    assert!(
        copy.integrity_ok().expect("the integrity check runs"),
        "the snapshot is integrity-checked"
    );
    assert_eq!(copy.note_count().expect("the count reads"), 2);
    assert_eq!(
        copy.note_source(wax).expect("the source reads"),
        "---\ntitle: wax\ntags: [capture]\n---\n\nwipe, write, wipe\n",
        "frontmatter and body come back byte for byte"
    );
    assert_eq!(
        copy.note_source(harbor).expect("the source reads"),
        "# harbor lights\n\nships after dark\n"
    );
    let hits = copy
        .search("wipe", 10, NOW + 60.0)
        .expect("the search runs");
    assert_eq!(hits.len(), 1, "the FTS mirror came along");
    assert_eq!(hits[0].id, wax, "and finds the note it mirrors");
}

/// Two backups never overwrite one another: the second clock's snapshot is its own
/// file, and the first stays exactly what it was.
#[test]
fn two_backups_are_two_files_and_neither_overwrites_the_other() {
    let (dir, store) = harness();
    store.save_note("a thought\n", NOW).expect("the note saves");
    let first = store.backup(NOW).expect("the first backup writes");
    let before = std::fs::read(&first).expect("the first snapshot reads");
    let second = store.backup(NOW + 1.0).expect("the second backup writes");
    assert_ne!(first, second, "each backup is its own timestamped file");
    assert_eq!(
        std::fs::read(&first).expect("the first snapshot reads"),
        before,
        "the second backup never touched the first"
    );
    let entries: Vec<_> = std::fs::read_dir(dir.path().join("backups"))
        .expect("the backups directory is readable")
        .collect();
    assert_eq!(entries.len(), 2, "both snapshots are kept");
}

/// A backup never touches the live store's own file: the bytes before are the bytes after.
#[test]
fn a_backup_leaves_the_live_database_byte_for_byte_what_it_was() {
    let (dir, store) = harness();
    store.save_note("a thought\n", NOW).expect("the note saves");
    let before = std::fs::read(dir.path().join("notes.db")).expect("the live database reads");
    store.backup(NOW + 60.0).expect("the backup writes");
    assert_eq!(
        std::fs::read(dir.path().join("notes.db")).expect("the live database reads"),
        before,
        "the live database is unchanged by its own backup"
    );
}

/// A store with nothing in it backs up too: the empty snapshot opens as a valid store holding
/// nothing (spec, Backup: full backup is one verb, whatever the store holds).
#[test]
fn an_empty_store_backs_up_to_an_empty_valid_snapshot() {
    let (_dir, store) = harness();
    let snapshot = store.backup(NOW).expect("the backup writes");
    let copy = Store::open(&snapshot, PASSPHRASE).expect("the snapshot opens as a store");
    assert!(copy.integrity_ok().expect("the integrity check runs"));
    assert_eq!(copy.note_count().expect("the count reads"), 0);
}

#[test]
fn assets_save_deduplicate_by_hash_and_survive_backups() {
    let (dir, store) = harness();
    let payload = b"\x89PNG\r\n\x1a\nfake-image-bytes";
    let id1 = store
        .save_asset("image/png", "png", payload, NOW)
        .expect("asset saves");
    let before = std::fs::read(dir.path().join("notes.db")).expect("read sealed db");
    let id2 = store
        .save_asset("image/png", "png", payload, NOW + 1.0)
        .expect("dedups");
    assert_eq!(id1, id2);
    assert!(id1.ends_with(".png"));
    assert_eq!(
        std::fs::read(dir.path().join("notes.db")).expect("read sealed db"),
        before,
        "duplicate save_asset must not re-seal the store on disk"
    );

    let loaded = store.load_asset(&id1).expect("query").expect("exists");
    assert_eq!(loaded.mime, "image/png");
    assert_eq!(loaded.bytes, payload);
    assert_eq!(store.list_asset_ids().expect("list"), vec![id1.clone()]);

    let snapshot = store.backup(NOW + 2.0).expect("backup");
    let copy = Store::open(&snapshot, PASSPHRASE).expect("reopen backup");
    assert_eq!(
        copy.load_asset(&id1).expect("query").expect("exists").bytes,
        payload
    );
    drop(dir);
}

#[test]
fn backup_at_identical_timestamp_returns_existing_snapshot() {
    let (_dir, store) = harness();
    store.save_note("a thought\n", NOW).expect("save");
    store.backup(NOW).expect("first backup");
    assert!(matches!(
        store.backup(NOW),
        Err(tabula_core::StoreError::ExistingSnapshot)
    ));
}

#[test]
fn concurrent_open_on_same_store_returns_locked_until_dropped() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("first open");
    assert!(matches!(
        Store::open(&db, PASSPHRASE),
        Err(tabula_core::StoreError::Locked)
    ));
    drop(store);
    assert!(Store::open(&db, PASSPHRASE).is_ok());
}

#[test]
fn gc_assets_prunes_unreferenced_blobs_and_keeps_referenced() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("open");
    let used_id = store
        .save_asset("image/png", "png", b"used-png", NOW)
        .expect("save used");
    let orphan_id = store
        .save_asset("image/png", "png", b"orphan-png", NOW)
        .expect("save orphan");
    store
        .save_note(&format!("![keep](tabula-asset://{used_id})\n"), NOW)
        .expect("save note");

    assert_eq!(store.gc_assets().expect("gc"), 1);
    assert_eq!(store.list_asset_ids().expect("list"), vec![used_id.clone()]);
    assert!(store.load_asset(&orphan_id).expect("query").is_none());
    drop(store);

    let reopened = Store::open(&db, PASSPHRASE).expect("reopen");
    assert_eq!(reopened.list_asset_ids().expect("list"), vec![used_id]);
}

#[test]
fn export_all_and_import_markdown_paths_round_trip() {
    let dir = TempDir::new().expect("tempdir");
    let db1 = dir.path().join("store1.db");
    let store1 = Store::open(&db1, PASSPHRASE).expect("open1");
    let asset_id = store1
        .save_asset("image/png", "png", b"png-data", NOW)
        .expect("asset");
    store1.save_note("# Harbor\n\nFirst.", NOW).expect("n1");
    store1
        .save_note("# Harbor\n\nSecond.", NOW + 1.0)
        .expect("n2");
    store1
        .save_note(&format!("![pic](tabula-asset://{asset_id})\n"), NOW + 2.0)
        .expect("n3");

    let out_dir = dir.path().join("export");
    assert_eq!(store1.export_all_to_dir(&out_dir).expect("export_all"), 3);
    assert!(out_dir.join("harbor.md").is_file());
    assert!(out_dir.join("harbor-2.md").is_file());
    assert!(out_dir.join("assets").join(&asset_id).is_file());

    let db2 = dir.path().join("store2.db");
    let store2 = Store::open(&db2, PASSPHRASE).expect("open2");
    assert_eq!(
        store2
            .import_markdown_paths(&[out_dir], NOW + 3.0)
            .expect("import"),
        3
    );
    assert_eq!(store2.note_count().expect("count"), 3);
}

#[test]
fn sequential_saves_succeed_and_external_modification_writes_conflict_snapshot() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("open");
    let id1 = store.save_note("# First\n", NOW).expect("first save");
    store
        .update_note(id1, "# First\n\nEdited.", NOW + 1.0)
        .expect("sequential update succeeds");

    // Simulate an external sync (e.g. Syncthing) replacing notes.db on disk.
    let external_bytes = b"externally-synced-payload";
    std::fs::write(&db, external_bytes).expect("external write");

    let err = store
        .save_note("# Unsaved Local\n", NOW + 2.0)
        .expect_err("sync conflict must be detected");
    let conflict_path = match err {
        tabula_core::StoreError::SyncConflict { conflict_path } => conflict_path,
        other => panic!("expected SyncConflict, got {other:?}"),
    };
    assert_eq!(
        std::fs::read(&db).expect("read db"),
        external_bytes,
        "external file on disk must not be overwritten"
    );
    assert!(conflict_path.is_file(), "conflict snapshot was written");
    assert_eq!(
        store.note_count().expect("note count"),
        1,
        "in-memory store must roll back on conflict rather than diverging"
    );

    drop(store);
    let recovered = Store::open(&conflict_path, PASSPHRASE).expect("conflict snapshot opens");
    let titles: Vec<_> = recovered
        .list_notes()
        .expect("list")
        .into_iter()
        .map(|n| n.title)
        .collect();
    assert!(titles.contains(&"Unsaved Local".to_owned()));
}
