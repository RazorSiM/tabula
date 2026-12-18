//! OS Keyring integration (`org.freedesktop.secrets` via `oo7`).
//!
//! Stores the store's passphrase in the desktop session's unlocked Secret Service
//! collection, scoped per canonical store path hash so multiple stores never collide.
//! Every operation is best-effort and bounded by [`KEYRING_TIMEOUT`]; if the keyring
//! daemon is absent, locked, or disabled via `TABULA_NO_KEYRING=1`, callers fall back
//! cleanly to the Unlock prompt (or exit code `3` in `tabula ctl`).

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use futures_lite::future;

const KEYRING_TIMEOUT: Duration = Duration::from_millis(1500);

/// Returns `true` when OS keyring access is suppressed by `TABULA_NO_KEYRING`.
pub fn is_disabled_by_env() -> bool {
    std::env::var("TABULA_NO_KEYRING")
        .map(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
        .unwrap_or(false)
}

/// Computes a stable, path-scoped identifier for `store_path` so dev/test/secondary
/// stores never collide with the user's primary store in the keyring.
pub fn store_account_id(store_path: &Path) -> String {
    let normalized = if let Some(parent) = store_path.parent().filter(|p| !p.as_os_str().is_empty())
    {
        if let Ok(canon) = std::fs::canonicalize(parent) {
            match store_path.file_name() {
                Some(name) => canon.join(name),
                None => canon,
            }
        } else {
            store_path.to_path_buf()
        }
    } else {
        store_path.to_path_buf()
    };
    let full = tabula_core::asset_id(normalized.as_os_str().as_encoded_bytes(), "store");
    full.strip_suffix(".store").unwrap_or(&full).to_owned()
}

fn attributes(store_path: &Path) -> HashMap<&'static str, String> {
    let mut map = HashMap::new();
    map.insert("application", "tabula".to_owned());
    map.insert("store_id", store_account_id(store_path));
    map
}

fn run_with_timeout<T, F>(fut: F) -> Result<T, String>
where
    F: std::future::Future<Output = Result<T, String>>,
{
    smol::block_on(future::or(fut, async {
        smol::Timer::after(KEYRING_TIMEOUT).await;
        Err("keyring operation timed out".to_owned())
    }))
}

/// Fetches the stored passphrase for `store_path` if the default Secret Service
/// collection is available and already unlocked. Never blocks on an interactive OS
/// unlock dialog.
pub fn load_passphrase(store_path: &Path) -> Option<String> {
    if is_disabled_by_env() {
        return None;
    }
    let attrs = attributes(store_path);
    run_with_timeout(async move {
        let service = oo7::dbus::Service::new().await.map_err(|e| e.to_string())?;
        let collection = service
            .default_collection()
            .await
            .map_err(|e| e.to_string())?;
        if collection.is_locked().await.map_err(|e| e.to_string())? {
            return Ok(None);
        }
        let items = collection
            .search_items(&attrs)
            .await
            .map_err(|e| e.to_string())?;
        let Some(item) = items.into_iter().next() else {
            return Ok(None);
        };
        if item.is_locked().await.map_err(|e| e.to_string())? {
            return Ok(None);
        }
        let secret = item.secret().await.map_err(|e| e.to_string())?;
        let text = String::from_utf8(secret.as_bytes().to_vec()).map_err(|e| e.to_string())?;
        Ok(Some(text))
    })
    .ok()
    .flatten()
}

/// Stores or replaces the passphrase for `store_path` in the default Secret Service
/// collection.
pub fn save_passphrase(store_path: &Path, passphrase: &str) -> Result<(), String> {
    if is_disabled_by_env() {
        return Ok(());
    }
    let attrs = attributes(store_path);
    let secret = passphrase.to_owned();
    run_with_timeout(async move {
        let service = oo7::dbus::Service::new().await.map_err(|e| e.to_string())?;
        let collection = service
            .default_collection()
            .await
            .map_err(|e| e.to_string())?;
        if collection.is_locked().await.map_err(|e| e.to_string())? {
            return Err("keyring collection is locked".to_owned());
        }
        collection
            .create_item(
                "Tabula Store Passphrase",
                &attrs,
                secret.as_bytes(),
                true,
                None,
            )
            .await
            .map_err(|e| e.to_string())?;
        Ok(())
    })
}

/// Removes any stored passphrase for `store_path` from the default Secret Service
/// collection (called on `Ctrl+L` / `store.lock` so manual lock is cryptographically real).
pub fn evict_passphrase(store_path: &Path) -> Result<(), String> {
    if is_disabled_by_env() {
        return Ok(());
    }
    let attrs = attributes(store_path);
    run_with_timeout(async move {
        let service = oo7::dbus::Service::new().await.map_err(|e| e.to_string())?;
        let collection = service
            .default_collection()
            .await
            .map_err(|e| e.to_string())?;
        if collection.is_locked().await.map_err(|e| e.to_string())? {
            return Ok(());
        }
        let items = collection
            .search_items(&attrs)
            .await
            .map_err(|e| e.to_string())?;
        for item in items {
            let _ = item.delete(None).await;
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_account_id_is_deterministic_and_distinct() {
        let a = store_account_id(Path::new("/tmp/tabula-a/notes.db"));
        let b = store_account_id(Path::new("/tmp/tabula-a/notes.db"));
        let c = store_account_id(Path::new("/tmp/tabula-b/notes.db"));
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_eq!(a.len(), 16);
    }
}
