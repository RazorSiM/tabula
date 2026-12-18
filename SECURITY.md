# Security

## Threat model

Tabula's sealed store (`$XDG_DATA_HOME/tabula/notes.db`) is designed to protect notes and embedded images **at rest** on disk:

- **Key derivation**: passphrases are stretched with Argon2id; header parameters are validated and bounded on open to reject malformed or resource-exhaustion headers.
- **Encryption**: the SQLite database file is authenticated and encrypted as a whole with XChaCha20-Poly1305, and re-sealed atomically via temp-file write + `fsync` + rename on save, backup, and passphrase re-keying.
- **Concurrency & Sync**: an advisory `flock` lock (`$TMPDIR/tabula-store-<hex>.lock`) prevents two instances from opening or overwriting the same store concurrently, and an optimistic SHA-256 disk-hash check writes a sealed `.conflict-<ts>.db` snapshot rather than overwriting external sync changes.
- **Local IPC & OS Keyring**: the IPC socket (`$XDG_RUNTIME_DIR/tabula/ipc.sock`) is `0600` inside a `0700` directory with `SO_PEERCRED` UID verification, never accepts passphrases, and fails closed when sealed. When `keyring = true` (default), the passphrase is stored in `org.freedesktop.secrets` scoped by store path and is evicted on `Ctrl+L` / `store.lock` (opt out via `keyring = false` or `TABULA_NO_KEYRING=1`; disable IPC via `ipc = false`).

**Out of scope / limitations**:

- While unlocked, decrypted note content resides in process memory (and may be written to swap if the host OS swaps). Use `Ctrl+L` (or Palette `› lock`) when stepping away.
- **File mode** (`tabula <path>`) edits plain Markdown files and writes sidecar assets to `<note_dir>/assets/` unencrypted.
- This project has not undergone an independent third-party cryptographic audit.

## Reporting a vulnerability

If you find a security issue, please report it privately using GitHub's **Security Advisories** ("Report a vulnerability") on `RazorSiM/tabula` rather than opening a public issue.
