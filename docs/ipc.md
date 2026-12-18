# Local IPC & Plugin Protocol

`tabula` exposes a shell-agnostic local IPC interface over a user-private Unix domain socket plus a CLI wrapper (`tabula ctl`) so desktop shells, bars, launchers, compositors, and idle hooks can integrate with `tabula` without touching `notes.db` directly.

## Transport & Security

- **Socket path**: `$TABULA_SOCKET`, else `$XDG_RUNTIME_DIR/tabula/ipc.sock`, else `/tmp/tabula-<uid>/ipc.sock`.
- **Permissions**: parent directory `0700`, socket `0600`, Linux `SO_PEERCRED` peer UID verification (`cred.uid == geteuid()`).
- **Framing**: newline-delimited JSON (**NDJSON**), `protocol_version = 1`.
- **Store mode only**: File-mode windows (`tabula <path>`) do not bind the Store-mode socket.
- **No passphrase over IPC**: unlocking happens strictly inside Tabula's Unlock prompt.
- **Opt-out**: set `ipc = false` in `$XDG_CONFIG_HOME/tabula/config` to disable the socket.

## Wire Format

Request:
```json
{"id": 1, "op": "notes.search", "params": {"query": "noctalia", "limit": 8}}
```

Success response:
```json
{"id": 1, "ok": true, "result": {"hits": [{"id": 12, "title": "Noctalia", "snippet": "...", "tags": ["shell"], "updated_at": 1766060000.0, "score": 9.4}]}}
```

Error response:
```json
{"id": 1, "ok": false, "error": {"code": "locked", "message": "store is sealed"}}
```

Error codes and `tabula ctl` exit codes:

| `error.code` | Exit code | Meaning |
| --- | --- | --- |
| *(success)* | `0` | Operation succeeded |
| `invalid_params`, `unsupported_in_file_mode`, `internal` | `1` | Usage/parameter/internal error |
| `not_running` | `2` | `tabula` is not running (and cold fallback unavailable/disabled) |
| `locked` | `3` | Store is sealed (or keyring unavailable/locked in cold mode) |
| `not_found` | `4` | Note id does not exist |
| `conflict` | `5` | `expected_updated_at` mismatch or external sync conflict snapshot |

## Operations

### Always Available (even while locked)
- `system.hello` — `{ protocol_version, app_version, pid, capabilities }`
- `store.status` — `{ running, state: "locked" | "unlocked" | "file" | "stopped", active_note, note_count, theme, glass, glass_opacity }`
- `store.lock` — flushes, seals, **evicts OS keyring entry**, emits `store.locked`, and shows Unlock prompt
- `ui.appearance` — `{ theme?, glass?, glass_opacity? }`
- `window.focus` — activates/raises the Tabula window
- `window.quit` — flushes, seals, and closes Tabula

### Store Operations (require unlocked store)
- `notes.list` — `{ limit?, offset?, tag?, query? }` → `{ notes: [...] }`
- `notes.search` — `{ query, limit? }` → `{ hits: [...] }`
- `notes.get` — `{ id: i64 | "active", include_source?, include_headings? }`
- `notes.open` — `{ id: i64 | "active", heading?, focus_window? }`
- `notes.create` — `{ title?, content?, tags?, open?, focus_window? }`
- `notes.append` / `notes.prepend` — `{ id: i64 | "active", text, newline? }`
- `notes.update` — `{ id: i64 | "active", source, expected_updated_at? }`
- `notes.delete` — `{ id: i64 | "active", confirm: true }`
- `notes.export` — `{ id: i64 | "active", format: "markdown" | "md" | "pdf", dest_path }`

### UI Overlays & Events
- `ui.overlay` — `{ show: "palette" | "all_notes" | "outline" | "theme" | "export" | "keymap" | "find" | "none", focus_window? }`
- `events.subscribe` — replies `{ ok: true, result: { subscribed: true } }` then streams NDJSON `Event` objects:
  - `store.locked`, `store.unlocked`
  - `note.opened`, `note.created`, `note.saved`, `note.deleted`
  - `ui.appearance_changed`, `app.closing`

## CLI (`tabula ctl`) & Cold Keyring Fallback

```sh
tabula ctl status --json
tabula ctl search "meeting" --limit 8 --json
tabula ctl open 12
tabula ctl new --title "Quick thought" --content - <<< "Capture from stdin"
tabula ctl append active "- [ ] Follow up"
tabula ctl lock
tabula ctl events --json
```

When `tabula` is closed and `keyring = true` (default), `tabula ctl` data commands (`list`, `search`, `get`, `new`, `append`, `prepend`, `update`, `delete`, `export`) unlock `notes.db` directly using the OS Secret Service (`org.freedesktop.secrets`). Pass `--no-cold` to require a running instance.

## Desktop Integration Examples

- **Noctalia v5**: see [plugins/noctalia/tabula/README.md](../plugins/noctalia/tabula/README.md) for the reference bar widget, `/tb` launcher provider, side panel, and Control Center shortcut.
- **`hypridle` / `swayidle`**: lock Tabula automatically when the screen locks:
  ```sh
  tabula ctl lock
  ```
- **Waybar** custom module:
  ```json
  "custom/tabula": {
    "exec": "tabula ctl status --json | jq -c '{text: (.active_note.title // .state), class: .state}'",
    "interval": 2,
    "return-type": "json",
    "on-click": "tabula ctl focus",
    "on-click-right": "tabula ctl lock"
  }
  ```
