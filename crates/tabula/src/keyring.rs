//! OS Keyring integration (`org.freedesktop.secrets` via `oo7`).
//!
//! Stores the store's passphrase in the desktop session's unlocked Secret Service
//! collection, scoped per canonical store path hash so multiple stores never collide.
//! Every operation is best-effort and bounded by [`KEYRING_TIMEOUT`]; if the keyring
//! daemon is absent, locked, or disabled via `TABULA_NO_KEYRING=1`, callers fall back
//! cleanly to the Unlock prompt (or exit code `3` in `tabula ctl`).

use std::collections::HashMap;
use std::ops::Deref;
use std::path::Path;
use std::time::Duration;

use futures_lite::future;

const KEYRING_TIMEOUT: Duration = Duration::from_millis(1500);

/// Passphrase buffer that zeroizes its heap bytes on drop.
pub struct SecretPassphrase(String);

impl SecretPassphrase {
    pub fn new(raw: String) -> Self {
        Self(raw)
    }
}

impl Deref for SecretPassphrase {
    type Target = str;

    fn deref(&self) -> &str {
        &self.0
    }
}

impl Drop for SecretPassphrase {
    fn drop(&mut self) {
        // SAFETY: zeroizing owned UTF-8 buffer bytes right before freeing.
        let bytes = unsafe { self.0.as_bytes_mut() };
        for byte in bytes {
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Returns `true` when OS keyring access is suppressed by `TABULA_NO_KEYRING`.
pub fn is_disabled_by_env() -> bool {
    std::env::var("TABULA_NO_KEYRING")
        .is_ok_and(|v| !v.is_empty() && v != "0" && !v.eq_ignore_ascii_case("false"))
}

/// Computes a stable, path-scoped identifier for `store_path` so dev/test/secondary
/// stores never collide with the user's primary store in the keyring.
pub fn store_account_id(store_path: &Path) -> String {
    tabula_core::store::canonical_store_id(store_path)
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
pub fn load_passphrase(store_path: &Path) -> Option<SecretPassphrase> {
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
        let mut raw = secret.as_bytes().to_vec();
        let text = match String::from_utf8(raw.clone()) {
            Ok(s) => s,
            Err(e) => {
                for b in &mut raw {
                    unsafe { std::ptr::write_volatile(b, 0) };
                }
                return Err(e.to_string());
            }
        };
        for b in &mut raw {
            unsafe { std::ptr::write_volatile(b, 0) };
        }
        Ok(Some(SecretPassphrase::new(text)))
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
    let secret = SecretPassphrase::new(passphrase.to_owned());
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
            return Err("keyring collection is locked".to_owned());
        }
        let items = collection
            .search_items(&attrs)
            .await
            .map_err(|e| e.to_string())?;
        for item in items {
            item.delete(None).await.map_err(|e| e.to_string())?;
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
