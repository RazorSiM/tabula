//! The seal's suite: the store is opaque at rest, unlocked at open
//! by its passphrase, and its backups are sealed the same way. Every test opens real
//! sealed databases in fresh temp directories — never a mock (spec, "Testing Decisions"),
//! and what is on disk is what is asserted.

use std::path::Path;

use tabula_core::{Store, StoreError};
use tempfile::TempDir;

/// The passphrase every store here is sealed with.
const PASSPHRASE: &str = "wax and lanterns";

/// A passphrase that opens nothing here.
const OTHER_PASSPHRASE: &str = "another hand entirely";

/// A fixed clock (unix seconds) so names and ranks are deterministic.
const NOW: f64 = 1_700_000_000.0;

/// The note whose text every opacity assertion hunt for: distinctive, and nowhere a
/// database's own machinery would put it.
const NOTE: &str = "# harbor lights\n\nships after dark keep their own weather.\n";

/// The store file's bytes at rest.
fn file_bytes(path: &Path) -> Vec<u8> {
    std::fs::read(path).expect("the store file reads")
}

/// The database file at rest holds no plaintext note content: the note's every
/// word is absent from the file, which is not even a SQLite database — nothing readable
/// about it but the seal's own header.
#[test]
fn the_database_file_at_rest_holds_no_plaintext_note_content() {
    let dir = TempDir::new().expect("a fresh temp directory");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("the store opens");
    store.save_note(NOTE, NOW).expect("the note saves");
    drop(store);

    let bytes = file_bytes(&db);
    let text = String::from_utf8_lossy(&bytes);
    for word in ["harbor lights", "ships after dark", "weather"] {
        assert!(
            !text.contains(word),
            "the file at rest never holds {word:?}"
        );
    }
    assert!(
        !bytes.starts_with(b"SQLite format 3\x00"),
        "the file is not even a readable SQLite database"
    );
    assert!(Store::sealed(&db), "the file knows itself as sealed");
}

/// A sealed store unlocks with its passphrase: every note reads back verbatim,
/// and the FTS mirror every search reads survived the seal with it.
#[test]
fn a_sealed_store_unlocks_with_its_passphrase() {
    let dir = TempDir::new().expect("a fresh temp directory");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("the store opens");
    let id = store.save_note(NOTE, NOW).expect("the note saves");
    drop(store);

    let store = Store::open(&db, PASSPHRASE).expect("the passphrase opens the store");
    assert_eq!(store.note_count().expect("the count reads"), 1);
    assert_eq!(store.note_source(id).expect("the source reads"), NOTE);
    let hits = store.search("harbor", 10, NOW).expect("search runs");
    assert_eq!(hits.len(), 1, "the FTS mirror came back through the seal");
    assert_eq!(hits[0].id, id);
}

/// A wrong passphrase refuses cleanly: the open is an error of its own kind,
/// the file at rest is byte for byte what it was, and the right passphrase still opens.
#[test]
fn a_wrong_passphrase_refuses_cleanly_and_the_store_stays_sealed() {
    let dir = TempDir::new().expect("a fresh temp directory");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("the store opens");
    store.save_note(NOTE, NOW).expect("the note saves");
    drop(store);

    let before = file_bytes(&db);
    match Store::open(&db, OTHER_PASSPHRASE) {
        Ok(_) => panic!("the wrong passphrase opens nothing"),
        Err(e @ StoreError::WrongPassphrase) => {
            assert_eq!(e.to_string(), "the passphrase does not open this store");
        }
        Err(e) => panic!("the refusal is its own clean kind, not {e:?}"),
    }
    assert_eq!(file_bytes(&db), before, "the refusal wrote nothing");
    assert!(
        Store::open(&db, PASSPHRASE).is_ok(),
        "the right passphrase still opens"
    );
}

/// Backup snapshots are sealed equivalently: the snapshot's bytes hold no
/// plaintext and are no SQLite database; it opens as a store in its own right under the
/// same passphrase, integrity-checked; and the wrong passphrase refuses it too.
#[test]
fn backups_are_sealed_equivalently() {
    let dir = TempDir::new().expect("a fresh temp directory");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("the store opens");
    let id = store.save_note(NOTE, NOW).expect("the note saves");
    let snapshot = store.backup(NOW + 60.0).expect("the backup writes");
    drop(store);

    let bytes = file_bytes(&snapshot);
    let text = String::from_utf8_lossy(&bytes);
    for word in ["harbor lights", "ships after dark", "weather"] {
        assert!(
            !text.contains(word),
            "the snapshot never holds {word:?} in the clear"
        );
    }
    assert!(
        !bytes.starts_with(b"SQLite format 3\x00"),
        "the snapshot is no readable database"
    );
    assert!(
        Store::sealed(&snapshot),
        "the snapshot knows itself as sealed"
    );

    let copy = Store::open(&snapshot, PASSPHRASE).expect("the snapshot opens as a store");
    assert!(copy.integrity_ok().expect("the integrity check runs"));
    assert_eq!(copy.note_count().expect("the count reads"), 1);
    assert_eq!(copy.note_source(id).expect("the source reads"), NOTE);
    drop(copy);
    assert!(
        matches!(
            Store::open(&snapshot, OTHER_PASSPHRASE),
            Err(StoreError::WrongPassphrase)
        ),
        "the wrong passphrase refuses the snapshot like the live store"
    );
}

/// A store from before encryption is adopted: the passphrase chosen at its
/// next open seals it in place — its notes survive verbatim — and the file on disk is
/// opaque from that moment on.
#[test]
fn a_store_from_before_encryption_is_adopted_and_sealed_in_place() {
    let dir = TempDir::new().expect("a fresh temp directory");
    let db = dir.path().join("notes.db");
    legacy_store(&db);
    assert!(db.is_file());

    let store = Store::open(&db, PASSPHRASE).expect("the legacy store is adopted");
    assert_eq!(store.note_count().expect("the count reads"), 1);
    assert_eq!(
        store.note_source(1).expect("the source reads"),
        "# harbor lights\n"
    );
    let hits = store.search("harbor", 10, NOW).expect("search runs");
    assert_eq!(
        hits.len(),
        1,
        "adopted legacy notes are immediately FTS-indexed"
    );
    drop(store);

    let bytes = file_bytes(&db);
    assert!(
        !bytes.starts_with(b"SQLite format 3\x00"),
        "the adopted store is sealed in place"
    );
    assert!(Store::sealed(&db));
    assert!(
        !String::from_utf8_lossy(&bytes).contains("harbor lights"),
        "no plaintext survived the adoption"
    );
    assert!(
        matches!(
            Store::open(&db, OTHER_PASSPHRASE),
            Err(StoreError::WrongPassphrase)
        ),
        "from here on it is the passphrase's store"
    );
}

/// A file that is no store at all — neither sealed nor a database from before encryption —
/// is refused as exactly that, and is never touched.
#[test]
fn a_file_that_is_no_store_refuses_as_itself() {
    let dir = TempDir::new().expect("a fresh temp directory");
    let db = dir.path().join("notes.db");
    std::fs::write(&db, b"neither a seal nor a database").expect("the file is written");
    let before = file_bytes(&db);

    match Store::open(&db, PASSPHRASE) {
        Ok(_) => panic!("no store opens"),
        Err(e @ StoreError::NotAStore) => {
            assert_eq!(e.to_string(), "the file is not a tabula store");
        }
        Err(e) => panic!("the refusal is its own clean kind, not {e:?}"),
    }
    assert_eq!(file_bytes(&db), before, "the refusal wrote nothing");
}

/// Saves and updates re-seal the whole file each time: a session's every write
/// is readable by the next one, through the passphrase alone.
#[test]
fn every_save_and_update_lands_sealed_for_the_next_session() {
    let dir = TempDir::new().expect("a fresh temp directory");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("the store opens");
    let id = store
        .save_note("first thought\n", NOW)
        .expect("the note saves");
    store
        .update_note(id, "rewritten thought\n", NOW + 1.0)
        .expect("the update writes");
    drop(store);

    let store = Store::open(&db, PASSPHRASE).expect("the passphrase opens the store");
    assert_eq!(store.note_count().expect("the count reads"), 1);
    assert_eq!(
        store.note_source(id).expect("the source reads"),
        "rewritten thought\n"
    );
    assert!(
        store
            .search("first", 10, NOW)
            .expect("search runs")
            .is_empty(),
        "the old text is gone"
    );
    assert_eq!(
        store
            .search("rewritten", 10, NOW)
            .expect("search runs")
            .len(),
        1
    );
}

/// A database from before encryption: a plaintext SQLite file with the v1
/// schema, written directly — no code path in the app writes one anymore.
fn legacy_store(path: &Path) {
    let conn = rusqlite::Connection::open(path).expect("the legacy database opens");
    conn.execute_batch(
        "CREATE TABLE notes (
            id INTEGER PRIMARY KEY,
            source TEXT NOT NULL,
            title TEXT NOT NULL,
            tags TEXT NOT NULL,
            created_at REAL NOT NULL,
            updated_at REAL NOT NULL
        );
        INSERT INTO notes (source, title, tags, created_at, updated_at)
        VALUES ('# harbor lights\n', 'harbor lights', '', 1.0, 1.0);",
    )
    .expect("the legacy schema and row are written");
}

#[test]
fn stored_assets_are_sealed_at_rest_and_reopen_verbatim() {
    let dir = tempfile::TempDir::new().unwrap();
    let db = dir.path().join("notes.db");
    let marker = b"PLAIN_ASSET_SECRET_BYTES_12345";
    let id = {
        let store = Store::open(&db, PASSPHRASE).expect("open");
        store
            .save_asset("image/png", "png", marker, 10.0)
            .expect("save asset")
    };
    let on_disk = std::fs::read(&db).expect("read db");
    assert!(
        !on_disk.windows(marker.len()).any(|w| w == marker),
        "raw asset bytes must not appear in sealed database file"
    );
    let reopened = Store::open(&db, PASSPHRASE).expect("reopen");
    assert_eq!(
        reopened
            .load_asset(&id)
            .expect("load")
            .expect("present")
            .bytes,
        marker
    );
}

#[test]
fn rekey_changes_passphrase_and_invalidates_old_one() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("notes.db");
    let mut store = Store::open(&db, PASSPHRASE).expect("open");
    let id = store.save_note(NOTE, NOW).expect("save");
    store.rekey(OTHER_PASSPHRASE).expect("rekey");
    drop(store);

    assert!(matches!(
        Store::open(&db, PASSPHRASE),
        Err(StoreError::WrongPassphrase)
    ));
    let reopened = Store::open(&db, OTHER_PASSPHRASE).expect("open with new passphrase");
    assert_eq!(reopened.note_source(id).expect("read"), NOTE);
}

#[test]
fn corrupted_seal_header_with_huge_argon2_params_refuses_cleanly() {
    let dir = TempDir::new().expect("tempdir");
    let db = dir.path().join("notes.db");
    let store = Store::open(&db, PASSPHRASE).expect("open");
    store.save_note(NOTE, NOW).expect("save");
    drop(store);

    let mut bytes = file_bytes(&db);
    // Magic is 12 bytes (`tabula-seal\x01`), salt is 16 bytes -> m_kib starts at byte 28.
    let huge_m_kib: u32 = u32::MAX;
    bytes[28..32].copy_from_slice(&huge_m_kib.to_le_bytes());
    std::fs::write(&db, &bytes).expect("rewrite header");

    assert!(
        matches!(Store::open(&db, PASSPHRASE), Err(StoreError::NotAStore)),
        "excessive Argon2 parameters must refuse as NotAStore, not OOM or panic"
    );
}
