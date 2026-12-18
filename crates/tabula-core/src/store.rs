//! The single SQLite note store: every Note — markdown source, YAML frontmatter,
//! app metadata, and binary image assets — lives in one database file.
//! The file is sealed at rest: one passphrase unlocks it, the decrypted database
//! lives only in an in-process connection, and every save re-seals the whole file atomically.
//! Notes keep raw source verbatim plus derived columns (title, tags, timestamps) for
//! indexing, and an FTS5 virtual table mirrors each Note for the Palette and All Notes
//! search, ranked with recency favored. Delete is explicit, never automatic.

use std::cell::Cell;
use std::collections::HashSet;
use std::fs::TryLockError;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, MAIN_DB, OptionalExtension, params};
use sha2::{Digest, Sha256};

use crate::note;
use crate::seal;

/// URI prefix for images and binary assets stored inside the sealed SQLite database.
pub const ASSET_URI_PREFIX: &str = "tabula-asset://";

/// Computes a content-addressed asset id (`<16-hex-sha256>.<ext>`).
pub fn asset_id(bytes: &[u8], ext: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    let clean_ext: String = ext
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let clean_ext = if clean_ext.is_empty() {
        "bin".to_owned()
    } else {
        clean_ext
    };
    format!("{hex}.{clean_ext}")
}

/// One binary asset (image) stored inside the sealed SQLite database.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Asset {
    pub id: String,
    pub mime: String,
    pub bytes: Vec<u8>,
}

/// A note's row id in the store.
pub type NoteId = i64;

/// Everything using the store can fail with. The two refusals the launch's passphrase
/// prompt answers are their own kinds, never a generic error string.
#[derive(Debug)]
pub enum Error {
    Sqlite(rusqlite::Error),
    Io(std::io::Error),
    /// The passphrase does not open this store — the prompt's clean refusal.
    WrongPassphrase,
    /// The file at the path is not a store this app can open: neither a sealed store nor a
    /// database from before encryption to seal.
    NotAStore,
    /// The store has no file of its own — an in-memory store, with nothing to back up
    /// beside and nothing to seal.
    NoFile,
    /// A backup's snapshot file already exists: a backup never overwrites what it may have
    /// been made from.
    ExistingSnapshot,
    /// Another `tabula` process or window already holds an exclusive lock on this store file.
    Locked,
    /// The sealed store file on disk was modified externally (e.g., by file sync) since it was
    /// opened or last saved; local changes were written to `conflict_path` instead of overwriting.
    SyncConflict {
        conflict_path: PathBuf,
    },
}

impl Error {
    /// Returns `true` when a query found no matching row (e.g. missing note id).
    pub fn is_not_found(&self) -> bool {
        matches!(self, Error::Sqlite(rusqlite::Error::QueryReturnedNoRows))
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Sqlite(e) => write!(f, "{e}"),
            Error::Io(e) => write!(f, "{e}"),
            Error::WrongPassphrase => write!(f, "the passphrase does not open this store"),
            Error::NotAStore => write!(f, "the file is not a tabula store"),
            Error::NoFile => write!(f, "the store has no database file of its own"),
            Error::ExistingSnapshot => write!(f, "a snapshot by this name already exists"),
            Error::Locked => write!(f, "this store is already open in another tabula window"),
            Error::SyncConflict { conflict_path } => write!(
                f,
                "store changed on disk; saved conflict snapshot to {}",
                conflict_path.display()
            ),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Error::Sqlite(e) => Some(e),
            Error::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(e: rusqlite::Error) -> Error {
        Error::Sqlite(e)
    }
}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Error {
        Error::Io(e)
    }
}

/// A store result: [`Error`] is the failure.
pub type Result<T> = std::result::Result<T, Error>;

/// One search hit as the Palette shows it: the Note's row id, its display title, and the
/// score that ranked it (higher first).
pub struct SearchHit {
    pub id: NoteId,
    pub title: String,
    pub score: f64,
}

/// One Note as the All Notes list shows it (GLOSSARY: "each row showing title, date, snippet
/// and tags"): its row id, display title, indexed tags, the clock it was last updated, and a
/// snippet of its prose past the title.
pub struct ListedNote {
    pub id: NoteId,
    pub title: String,
    pub tags: String,
    pub updated_at: f64,
    pub snippet: String,
}

/// One SQLite database file holding every Note — sealed at rest, decrypted only
/// in the in-process connection it owns. The connection is not `Sync`; the app owns it on
/// one thread (autosave flushes there too).
pub struct Store {
    conn: Connection,
    /// The one file the store is sealed in — `None` for an in-memory store nothing
    /// persists.
    path: Option<PathBuf>,
    /// The passphrase's stretch the file is sealed under — derived once per
    /// session, the salt and parameters it came with held for every save's re-seal.
    seal: Option<seal::Sealed>,
    /// Advisory exclusive lock held while this store is open so two windows cannot
    /// overwrite each other's sealed file.
    _lock: Option<std::fs::File>,
    /// SHA-256 of the sealed file bytes at open / last successful write, used to detect
    /// external modifications (e.g., file sync) before overwriting `path`.
    last_disk_hash: Cell<Option<[u8; 32]>>,
}

impl Store {
    /// Opens (creating if absent, sealed) the single note store at `path` under
    /// `passphrase`, with the v1 schema applied. A sealed store is unsealed by the
    /// passphrase — a wrong one refuses cleanly ([`Error::WrongPassphrase`]); a database
    /// from before encryption is adopted, sealed in place under the passphrase given;
    /// anything else at the path is [`Error::NotAStore`]. The decrypted
    /// database lives only in memory: every save re-seals the whole file.
    pub fn open(path: impl AsRef<Path>, passphrase: &str) -> Result<Store> {
        let path = path.as_ref();
        let lock = acquire_store_lock(path)?;
        let file = match std::fs::read(path) {
            Ok(bytes) if !bytes.is_empty() => Some(bytes),
            // Absent or empty: the sealed store is created here, under this passphrase.
            Ok(_) => None,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let mut conn = Connection::open_in_memory()?;
        // What the passphrase is for: unsealing a store that already is one, or sealing one
        // that is being created (or adopted) — never both on the same file.
        let (sealed, fresh, adopted, initial_hash) = match file {
            Some(bytes) if seal::is_sealed(&bytes) => {
                let hash = sha256_bytes(&bytes);
                let (sealed, db) = match seal::unseal(passphrase, &bytes) {
                    Ok(sealed) => sealed,
                    Err(seal::Refusal::WrongPassphrase) => return Err(Error::WrongPassphrase),
                    Err(seal::Refusal::NotASeal) => return Err(Error::NotAStore),
                };
                conn.deserialize_read_exact(MAIN_DB, &db[..], db.len(), false)?;
                (sealed, false, false, Some(hash))
            }
            // A store from before encryption: adopted — the database reads as
            // it lies, and the passphrase chosen seals it in place before anything else.
            Some(bytes) if bytes.starts_with(seal::SQLITE_MAGIC) => {
                conn.deserialize_read_exact(MAIN_DB, &bytes[..], bytes.len(), false)?;
                (seal::seal_for(passphrase), true, true, None)
            }
            Some(_) => return Err(Error::NotAStore),
            None => (seal::seal_for(passphrase), true, false, None),
        };
        conn.execute_batch(SCHEMA)?;
        if adopted {
            conn.execute(
                "INSERT INTO notes_fts (note_id, title, tags, body) \
                 SELECT id, title, tags, source FROM notes \
                 WHERE id NOT IN (SELECT note_id FROM notes_fts)",
                [],
            )?;
        }
        let store = Store {
            conn,
            path: Some(path.to_owned()),
            seal: Some(sealed),
            _lock: Some(lock),
            last_disk_hash: Cell::new(initial_hash),
        };
        if fresh {
            store.persist()?;
        }
        Ok(store)
    }

    /// An in-memory store with no file of its own: nothing it holds persists, and nothing
    /// it could hold is ever sealed. The session's placeholder before its store is
    /// unlocked; the unlock replaces it with the real one.
    pub fn ephemeral() -> Result<Store> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        Ok(Store {
            conn,
            path: None,
            seal: None,
            _lock: None,
            last_disk_hash: Cell::new(None),
        })
    }

    /// Whether the store at `path` is sealed — the launch's one question before
    /// it prompts: a sealed store unlocks, anything else chooses a passphrase. An absent
    /// file chooses one too.
    pub fn sealed(path: impl AsRef<Path>) -> bool {
        match std::fs::read(path.as_ref()) {
            Ok(bytes) => seal::is_sealed(&bytes),
            Err(_) => false,
        }
    }

    /// Saves a new Note whose source is `source` (frontmatter + body, verbatim) and returns
    /// its id. The display title derives from the source; `tags` index from frontmatter;
    /// `now` is the clock (unix seconds) both timestamps take. The whole file is re-sealed
    /// at rest on the way out.
    pub fn save_note(&self, source: &str, now: f64) -> Result<NoteId> {
        let title = note::derive_title(source);
        let tags = note::frontmatter_tags(source).join(" ");
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO notes (source, title, tags, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
            params![source, title, tags, now],
        )?;
        let id = tx.last_insert_rowid();
        index_in(&tx, id, source, &title, &tags)?;
        self.commit_or_conflict(tx)?;
        Ok(id)
    }

    /// Overwrites a saved Note (autosave's update path, `Ctrl+S` included): raw source verbatim,
    /// derived columns and the FTS mirror recomputed, `updated_at` moved to `now` — and the
    /// whole file re-sealed at rest on the way out.
    pub fn update_note(&self, id: NoteId, source: &str, now: f64) -> Result<()> {
        let title = note::derive_title(source);
        let tags = note::frontmatter_tags(source).join(" ");
        let tx = self.conn.unchecked_transaction()?;
        let changed = tx.execute(
            "UPDATE notes SET source = ?2, title = ?3, tags = ?4, updated_at = ?5 WHERE id = ?1",
            params![id, source, title, tags, now],
        )?;
        if changed == 0 {
            return Err(rusqlite::Error::QueryReturnedNoRows.into());
        }
        tx.execute("DELETE FROM notes_fts WHERE note_id = ?1", [id])?;
        index_in(&tx, id, source, &title, &tags)?;
        self.commit_or_conflict(tx)?;
        Ok(())
    }

    /// Deletes the Note `id`: the note's row and its FTS mirror leave together in one
    /// transaction, and the whole file re-seals at rest on the way out. Returns whether
    /// anything was removed: a note the store does not hold is a clean no-op.
    pub fn delete_note(&self, id: NoteId) -> Result<bool> {
        let tx = self.conn.unchecked_transaction()?;
        if tx.execute("DELETE FROM notes WHERE id = ?1", [id])? == 0 {
            // Nothing was removed: the transaction rolls back as it drops, and the file is
            // never re-sealed over it.
            return Ok(false);
        }
        tx.execute("DELETE FROM notes_fts WHERE note_id = ?1", [id])?;
        self.commit_or_conflict(tx)?;
        Ok(true)
    }

    /// A note's raw source, frontmatter and body exactly as saved.
    pub fn note_source(&self, id: NoteId) -> Result<String> {
        Ok(self
            .conn
            .query_row("SELECT source FROM notes WHERE id = ?1", [id], |row| {
                row.get(0)
            })?)
    }

    /// A note's `updated_at` timestamp (unix seconds), or `None` if no row has `id`.
    pub fn note_updated_at(&self, id: NoteId) -> Result<Option<f64>> {
        Ok(self
            .conn
            .query_row("SELECT updated_at FROM notes WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .optional()?)
    }

    /// Metadata summary for a single note, or `None` if no row has `id`.
    pub fn note_summary(&self, id: NoteId) -> Result<Option<ListedNote>> {
        Ok(self
            .conn
            .query_row(
                "SELECT id, title, tags, updated_at, source FROM notes WHERE id = ?1",
                [id],
                listed_note,
            )
            .optional()?)
    }

    /// How many notes the store holds.
    pub fn note_count(&self) -> Result<u64> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM notes", [], |row| row.get::<_, i64>(0))?
            as u64)
    }

    /// Saves a binary asset (image) inside the sealed SQLite database, deduplicated by content
    /// hash, re-sealing the store atomically when new, and returns its asset id (`<hash>.<ext>`).
    pub fn save_asset(&self, mime: &str, ext: &str, bytes: &[u8], now: f64) -> Result<String> {
        let id = asset_id(bytes, ext);
        let tx = self.conn.unchecked_transaction()?;
        let changed = tx.execute(
            "INSERT OR IGNORE INTO assets (id, mime, bytes, created_at) VALUES (?1, ?2, ?3, ?4)",
            params![id, mime, bytes, now],
        )?;
        if changed > 0 {
            self.commit_or_conflict(tx)?;
        }
        Ok(id)
    }

    /// Loads a binary asset by id from the sealed store.
    pub fn load_asset(&self, id: &str) -> Result<Option<Asset>> {
        let asset = self
            .conn
            .query_row(
                "SELECT id, mime, bytes FROM assets WHERE id = ?1",
                params![id],
                |row| {
                    Ok(Asset {
                        id: row.get(0)?,
                        mime: row.get(1)?,
                        bytes: row.get(2)?,
                    })
                },
            )
            .optional()?;
        Ok(asset)
    }

    /// Lists all stored asset ids in insertion order.
    pub fn list_asset_ids(&self) -> Result<Vec<String>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id FROM assets ORDER BY created_at ASC, id ASC")?;
        let rows = stmt.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Removes stored assets no longer referenced by any note's `tabula-asset://` URI,
    /// vacuums the in-memory database, and re-seals the store if anything was pruned.
    pub fn gc_assets(&self) -> Result<usize> {
        let asset_ids = self.list_asset_ids()?;
        if asset_ids.is_empty() {
            return Ok(0);
        }
        let mut referenced = HashSet::new();
        let mut stmt = self.conn.prepare("SELECT source FROM notes")?;
        let sources = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for source in sources {
            let source = source?;
            collect_referenced_asset_ids(&source, &mut referenced);
        }
        let orphans: Vec<String> = asset_ids
            .into_iter()
            .filter(|id| !referenced.contains(id))
            .collect();
        if orphans.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.unchecked_transaction()?;
        for id in &orphans {
            tx.execute("DELETE FROM assets WHERE id = ?1", [id])?;
        }
        if self.disk_changed()? {
            self.write_conflict_snapshot(None)?;
            unreachable!()
        }
        tx.commit()?;
        self.conn.execute_batch("VACUUM;")?;
        self.persist()?;
        Ok(orphans.len())
    }

    /// Re-seals the store on disk under `new_passphrase` with a fresh salt and nonce.
    /// The old key is zeroized when replaced, only after the new sealed file is written.
    pub fn rekey(&mut self, new_passphrase: &str) -> Result<()> {
        let Some(path) = self.path.as_deref() else {
            return Err(Error::NoFile);
        };
        let new_seal = seal::seal_for(new_passphrase);
        let data = self.conn.serialize(MAIN_DB)?;
        let bytes = seal::seal(&new_seal, &data);
        if self.disk_changed()? {
            let conflict_path = conflict_snapshot_path(path);
            crate::file_mode::save_bytes(&conflict_path, &bytes)?;
            return Err(Error::SyncConflict { conflict_path });
        }
        crate::file_mode::save_bytes(path, &bytes)?;
        self.last_disk_hash.set(Some(sha256_bytes(&bytes)));
        self.seal = Some(new_seal);
        Ok(())
    }

    /// Exports every note as a verbatim `.md` file into `dir` (deduplicating colliding titles)
    /// and writes any stored assets into `dir/assets/`.
    pub fn export_all_to_dir(&self, dir: &Path) -> Result<usize> {
        std::fs::create_dir_all(dir)?;
        let mut stmt = self
            .conn
            .prepare("SELECT source FROM notes ORDER BY id ASC")?;
        let sources = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut used_names = HashSet::new();
        let mut count = 0usize;
        for source in sources {
            let source = source?;
            let base_name = crate::export::file_name(&source);
            let name = unique_markdown_name(&base_name, &mut used_names);
            crate::file_mode::save_source(&dir.join(name), &source)?;
            count += 1;
        }
        let mut asset_stmt = self
            .conn
            .prepare("SELECT id, bytes FROM assets ORDER BY created_at ASC, id ASC")?;
        let asset_rows = asset_stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, Vec<u8>>(1)?))
        })?;
        let mut assets_dir_created = false;
        for row in asset_rows {
            let (id, bytes) = row?;
            if !assets_dir_created {
                std::fs::create_dir_all(dir.join("assets"))?;
                assets_dir_created = true;
            }
            crate::file_mode::save_bytes(&dir.join("assets").join(id), &bytes)?;
        }
        Ok(count)
    }

    /// Imports `.md` files (expanding any directory entries non-recursively) into the store
    /// inside a single transaction and re-seals once at the end.
    pub fn import_markdown_paths(&self, paths: &[PathBuf], now: f64) -> Result<usize> {
        let mut md_files = Vec::new();
        for p in paths {
            if p.is_dir() {
                let mut dir_files = Vec::new();
                for entry in std::fs::read_dir(p)? {
                    let entry = entry?;
                    let ep = entry.path();
                    if ep.is_file()
                        && ep
                            .extension()
                            .and_then(|e| e.to_str())
                            .is_some_and(|e| e.eq_ignore_ascii_case("md"))
                    {
                        dir_files.push(ep);
                    }
                }
                dir_files.sort();
                md_files.extend(dir_files);
            } else if p.is_file() {
                md_files.push(p.clone());
            }
        }
        if md_files.is_empty() {
            return Ok(0);
        }
        let mut sources = Vec::with_capacity(md_files.len());
        for path in &md_files {
            sources.push(crate::file_mode::read_source(path)?);
        }
        let tx = self.conn.unchecked_transaction()?;
        for source in &sources {
            let title = note::derive_title(source);
            let tags = note::frontmatter_tags(source).join(" ");
            tx.execute(
                "INSERT INTO notes (source, title, tags, created_at, updated_at) VALUES (?1, ?2, ?3, ?4, ?4)",
                params![source, title, tags, now],
            )?;
            let id = tx.last_insert_rowid();
            index_in(&tx, id, source, &title, &tags)?;
        }
        self.commit_or_conflict(tx)?;
        Ok(sources.len())
    }

    /// Fuzzy search over every Note: title, body and tags through FTS5, every term a prefix,
    /// ranked by relevance with recency favored, at most `limit` hits. `now` (unix seconds) is
    /// the clock recency is measured against; an empty query matches nothing.
    pub fn search(&self, query: &str, limit: usize, now: f64) -> Result<Vec<SearchHit>> {
        Ok(self
            .ranked_notes(query, limit, now)?
            .into_iter()
            .map(|r| SearchHit {
                id: r.id,
                title: r.title,
                score: r.score,
            })
            .collect())
    }

    /// Single-query detailed FTS5 search returning full [`ListedNote`] metadata and score.
    pub fn search_detailed(
        &self,
        query: &str,
        limit: usize,
        now: f64,
    ) -> Result<Vec<(ListedNote, f64)>> {
        Ok(self
            .ranked_notes(query, limit, now)?
            .into_iter()
            .map(|r| {
                let snippet = note::snippet(&r.source);
                (
                    ListedNote {
                        id: r.id,
                        title: r.title,
                        tags: r.tags,
                        updated_at: r.updated_at,
                        snippet,
                    },
                    r.score,
                )
            })
            .collect())
    }

    /// The All Notes list's unfiltered rows (GLOSSARY: "recent first"): every Note, most
    /// recently updated first. An update moves its Note to the top, as an edited note is the
    /// most recent one again.
    pub fn list_notes(&self) -> Result<Vec<ListedNote>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, title, tags, updated_at, source FROM notes ORDER BY updated_at DESC",
        )?;
        let rows = stmt.query_map([], listed_note)?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// The All Notes list's fuzzy filter (GLOSSARY: "fuzzy-filterable" — the Palette's big
    /// brother): the same FTS5 over title, body and tags, ranked the same way, at most `limit`
    /// rows. An empty query matches nothing — the unfiltered list is [`Store::list_notes`].
    pub fn filter_notes(&self, query: &str, limit: usize, now: f64) -> Result<Vec<ListedNote>> {
        Ok(self
            .ranked_notes(query, limit, now)?
            .into_iter()
            .map(|r| ListedNote {
                id: r.id,
                title: r.title,
                tags: r.tags,
                updated_at: r.updated_at,
                snippet: note::snippet(&r.source),
            })
            .collect())
    }

    /// The one file this store lives in, as it was opened — the place its backups land
    /// beside (spec, Backup). `None` only for a store with no file at all.
    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    /// A complete backup of the store: the database's own serialized image,
    /// sealed exactly as the live file is, written as one new timestamped file in the
    /// `backups` directory beside the live database, and the snapshot's path returned.
    /// `now` (unix seconds) is the clock the snapshot's name carries, to the millisecond,
    /// so snapshots taken moments apart are their own files. The snapshot is itself a
    /// complete store — [`Store::open`] takes it back — and an existing file by the same
    /// name is an error, never an overwrite: a backup never destroys what it may have been
    /// made from.
    pub fn backup(&self, now: f64) -> Result<PathBuf> {
        let file = self.path().ok_or(Error::NoFile)?.to_owned();
        let sealed = self.seal.as_ref().ok_or(Error::NoFile)?;
        let dir = file
            .parent()
            .unwrap_or_else(|| Path::new(""))
            .join(BACKUPS_DIR);
        std::fs::create_dir_all(&dir)?;
        let stem = file
            .file_stem()
            .and_then(std::ffi::OsStr::to_str)
            .unwrap_or("notes");
        let snapshot = dir.join(format!("{stem}-backup-{}.db", (now * 1000.0) as i64));
        let mut out = match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&snapshot)
        {
            Ok(f) => f,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
                return Err(Error::ExistingSnapshot);
            }
            Err(e) => return Err(e.into()),
        };
        let data = self.conn.serialize(MAIN_DB)?;
        let bytes = seal::seal(sealed, &data);
        let write_res = (|| -> std::io::Result<()> {
            std::io::Write::write_all(&mut out, &bytes)?;
            out.sync_all()
        })();
        if let Err(e) = write_res {
            let _ = std::fs::remove_file(&snapshot);
            return Err(e.into());
        }
        Ok(snapshot)
    }

    /// Whether the database passes SQLite's own `PRAGMA integrity_check` — the validity proof
    /// a backup snapshot carries when it opens back up as a store.
    pub fn integrity_ok(&self) -> Result<bool> {
        let report: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |row| row.get(0))?;
        Ok(report == "ok")
    }

    fn disk_changed(&self) -> Result<bool> {
        let (Some(path), Some(expected)) = (&self.path, self.last_disk_hash.get()) else {
            return Ok(false);
        };
        let Some(actual) = sha256_file(path)? else {
            return Ok(false);
        };
        Ok(actual != expected)
    }

    fn write_conflict_snapshot(&self, override_seal: Option<&seal::Sealed>) -> Result<()> {
        let Some(path) = self.path.as_deref() else {
            return Err(Error::NoFile);
        };
        let Some(sealed) = override_seal.or(self.seal.as_ref()) else {
            return Err(Error::NoFile);
        };
        let data = self.conn.serialize(MAIN_DB)?;
        let bytes = seal::seal(sealed, &data);
        let conflict_path = conflict_snapshot_path(path);
        crate::file_mode::save_bytes(&conflict_path, &bytes)?;
        Err(Error::SyncConflict { conflict_path })
    }

    fn commit_or_conflict(&self, tx: rusqlite::Transaction<'_>) -> Result<()> {
        if self.disk_changed()? {
            let err = self.write_conflict_snapshot(None);
            let _ = tx.rollback();
            return err;
        }
        tx.commit()?;
        self.persist()?;
        Ok(())
    }

    /// Seals the whole database and atomically replaces the file at rest: the
    /// decrypted database lives only in this connection, so every save re-seals it — a
    /// fresh nonce every write — through a sibling temp file renamed over, so a store is
    /// never left half-written. An in-memory store has nothing to seal and writes nothing.
    fn persist(&self) -> Result<()> {
        let (Some(path), Some(sealed)) = (&self.path, &self.seal) else {
            return Ok(());
        };
        let data = self.conn.serialize(MAIN_DB)?;
        let bytes = seal::seal(sealed, &data);
        crate::file_mode::save_bytes(path, &bytes)?;
        self.last_disk_hash.set(Some(sha256_bytes(&bytes)));
        Ok(())
    }

    /// The FTS join every fuzzy search reads (the Palette's and the All Notes list's filter),
    /// with each hit's score: relevance (bm25's mirror) scaled by a factor that halves over a
    /// day and closes on 1 — recent and relevant first (spec: "ranked so recent and relevant
    /// notes surface first"), at most `limit` hits, highest score first.
    fn ranked_notes(&self, query: &str, limit: usize, now: f64) -> Result<Vec<RankedNote>> {
        let terms: Vec<String> = query
            .split_whitespace()
            .map(|term| format!("\"{}\"*", term.replace('"', " ")))
            .collect();
        if terms.is_empty() || limit == 0 {
            return Ok(Vec::new());
        }
        let mut stmt = self.conn.prepare(
            "SELECT f.note_id, n.title, n.tags, n.updated_at, n.source, bm25(notes_fts, 10.0, 5.0, 1.0) \
             FROM notes_fts f JOIN notes n ON n.id = f.note_id \
             WHERE notes_fts MATCH ?1",
        )?;
        let rows = stmt.query_map(params![terms.join(" ")], |row| {
            let updated_at: f64 = row.get(3)?;
            // FTS5's bm25 is negative, better matches more negative: relevance is its mirror.
            let relevance = -row.get::<_, f64>(5)?;
            // Recency favored: a hit's relevance is scaled by a factor that halves over a day
            // and closes on 1.
            let age_days = ((now - updated_at) / 86_400.0).max(0.0);
            let score = relevance * (1.0 + 1.0 / (1.0 + age_days));
            Ok(RankedNote {
                id: row.get(0)?,
                title: row.get(1)?,
                tags: row.get(2)?,
                updated_at,
                source: row.get(4)?,
                score,
            })
        })?;
        let mut hits: Vec<RankedNote> = rows.collect::<rusqlite::Result<_>>()?;
        hits.sort_by(|a, b| b.score.total_cmp(&a.score));
        hits.truncate(limit);
        Ok(hits)
    }
}

fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    hasher.finalize().into()
}

fn sha256_file(path: &Path) -> std::io::Result<Option<[u8; 32]>> {
    let mut file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut hasher = Sha256::new();
    std::io::copy(&mut file, &mut hasher)?;
    Ok(Some(hasher.finalize().into()))
}

fn conflict_snapshot_path(path: &Path) -> PathBuf {
    let dir = path.parent().unwrap_or_else(|| Path::new(""));
    let stem = path
        .file_stem()
        .and_then(std::ffi::OsStr::to_str)
        .unwrap_or("notes");
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let mut candidate = dir.join(format!("{stem}.conflict-{now_ms}.db"));
    let mut idx = 2usize;
    while candidate.exists() {
        candidate = dir.join(format!("{stem}.conflict-{now_ms}-{idx}.db"));
        idx += 1;
    }
    candidate
}

/// Mirrors one Note into the FTS table. The `body` column carries the whole raw source, so
/// any text a Note holds — other frontmatter keys included — is findable, not just the
/// three indexed columns.
fn index_in(conn: &Connection, id: NoteId, source: &str, title: &str, tags: &str) -> Result<()> {
    conn.execute(
        "INSERT INTO notes_fts (note_id, title, tags, body) VALUES (?1, ?2, ?3, ?4)",
        params![id, title, tags, source],
    )?;
    Ok(())
}

/// Computes a deterministic 16-hex-char identifier for `path` (normalized via
/// `canonicalize` + `current_dir()` fallback) so lock files and OS keyring entries
/// scope consistently per store file.
pub fn canonical_store_id(path: &Path) -> String {
    let normalized = if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        if let Ok(canon) = std::fs::canonicalize(parent) {
            match path.file_name() {
                Some(name) => canon.join(name),
                None => canon,
            }
        } else if path.is_relative() {
            std::env::current_dir()
                .map(|cwd| cwd.join(path))
                .unwrap_or_else(|_| path.to_path_buf())
        } else {
            path.to_path_buf()
        }
    } else if path.is_relative() {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    } else {
        path.to_path_buf()
    };
    let mut hasher = Sha256::new();
    hasher.update(normalized.as_os_str().as_encoded_bytes());
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(16);
    for b in &digest[..8] {
        use std::fmt::Write as _;
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

fn acquire_store_lock(path: &Path) -> Result<std::fs::File> {
    let hex = canonical_store_id(path);
    let lock_path = std::env::temp_dir().join(format!("tabula-store-{hex}.lock"));
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(Error::Locked),
        Err(TryLockError::Error(e)) => Err(Error::Io(e)),
    }
}

pub(crate) fn collect_referenced_asset_ids(source: &str, out: &mut HashSet<String>) {
    let mut rest = source;
    while let Some(pos) = rest.find(ASSET_URI_PREFIX) {
        let after = &rest[pos + ASSET_URI_PREFIX.len()..];
        let end = after
            .find(|c: char| c.is_whitespace() || matches!(c, ')' | '"' | '\'' | '>' | ']'))
            .unwrap_or(after.len());
        if end > 0 {
            out.insert(after[..end].to_owned());
        }
        rest = &after[end..];
    }
}

fn unique_markdown_name(base_name: &str, used: &mut HashSet<String>) -> String {
    if used.insert(base_name.to_ascii_lowercase()) {
        return base_name.to_owned();
    }
    let stem = base_name.strip_suffix(".md").unwrap_or(base_name);
    let mut idx = 2usize;
    loop {
        let candidate = format!("{stem}-{idx}.md");
        if used.insert(candidate.to_ascii_lowercase()) {
            return candidate;
        }
        idx += 1;
    }
}

/// One row of the FTS join every fuzzy search reads, with the score that ranked it.
struct RankedNote {
    id: NoteId,
    title: String,
    tags: String,
    updated_at: f64,
    source: String,
    score: f64,
}

/// One row of the All Notes list's own query, as a [`ListedNote`].
fn listed_note(row: &rusqlite::Row<'_>) -> rusqlite::Result<ListedNote> {
    let source: String = row.get(4)?;
    Ok(ListedNote {
        id: row.get(0)?,
        title: row.get(1)?,
        tags: row.get(2)?,
        updated_at: row.get(3)?,
        snippet: note::snippet(&source),
    })
}

/// Where backups land (spec, Backup): the directory a snapshot is written into, beside the
/// live database file itself.
const BACKUPS_DIR: &str = "backups";

/// The v1 schema: raw source plus the derived columns that index it, and the FTS5 mirror every
/// search reads. Encryption seals the whole file.
const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS notes (
    id INTEGER PRIMARY KEY,
    source TEXT NOT NULL,
    title TEXT NOT NULL,
    tags TEXT NOT NULL,
    created_at REAL NOT NULL,
    updated_at REAL NOT NULL
);
CREATE VIRTUAL TABLE IF NOT EXISTS notes_fts USING fts5(title, tags, body, note_id UNINDEXED);
CREATE TABLE IF NOT EXISTS assets (
    id TEXT PRIMARY KEY,
    mime TEXT NOT NULL,
    bytes BLOB NOT NULL,
    created_at REAL NOT NULL
);
";
