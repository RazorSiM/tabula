//! The store's seal: one passphrase stretched by Argon2id,
//! sealing the whole database file under XChaCha20-Poly1305. The file at rest is a small
//! header — magic, salt, the Argon2id parameters, a fresh nonce per write — and the
//! database's ciphertext; the decrypted database lives only in memory, so no plaintext
//! byte ever sits on disk, not even transiently. A wrong passphrase and a corrupt file
//! are the same clean refusal: the seal's authentication is the only verdict.

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::rand_core::RngCore;
use chacha20poly1305::aead::{Aead, AeadCore, OsRng};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305};

/// The sealed store's magic: the file at rest starts with it, and nothing else the app
/// writes does. Its last byte is the seal's format version.
const MAGIC: &[u8] = b"tabula-seal\x01";

/// The salt length, in bytes.
const SALT_LEN: usize = 16;

/// The Argon2id parameters a fresh seal stretches its passphrase with, chosen per OWASP:
/// 19 MiB of memory, two passes, one lane. They are recorded in the sealed file's header,
/// so they can strengthen later without a new format.
const ARGON2_M_KIB: u32 = 19_456;
const ARGON2_T: u32 = 2;
const ARGON2_P: u32 = 1;

/// Upper bounds on Argon2id header parameters accepted during [`unseal`], preventing a
/// corrupted or hostile header from triggering multi-gigabyte allocations or long hangs.
const MAX_ARGON2_M_KIB: u32 = 1_048_576; // 1 GiB
const MAX_ARGON2_T: u32 = 64;
const MAX_ARGON2_P: u32 = 16;

/// The sealed file's header, in bytes: the magic, the salt, the three Argon2id
/// parameters, and the nonce the ciphertext under them was sealed with.
const HEADER_LEN: usize = MAGIC.len() + SALT_LEN + 3 * 4 + 24;

/// The SQLite database's own magic — a store from before encryption starts with it
/// Whether the bytes at rest are an unsealed SQLite database file.
pub(crate) const SQLITE_MAGIC: &[u8] = b"SQLite format 3\x00";

/// Why unsealing refused: the passphrase does not open these bytes, or they are not a
/// sealed store at all.
#[derive(Debug)]
pub(crate) enum Refusal {
    /// The passphrase does not open this store — the launch prompt's clean refusal.
    WrongPassphrase,
    /// These bytes are not a sealed store.
    NotASeal,
}

/// One passphrase's stretch over one store: the key Argon2id derived, the salt and the
/// parameters that derived it. Every save seals the file under it — the key is derived
/// once per session, never per save.
pub(crate) struct Sealed {
    key: [u8; 32],
    salt: [u8; SALT_LEN],
    m_kib: u32,
    t: u32,
    p: u32,
}

impl Drop for Sealed {
    fn drop(&mut self) {
        for byte in &mut self.key {
            // Volatile write + fence prevents the compiler from eliding the zeroization.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// A fresh seal for `passphrase`: a new random salt, the chosen parameters, the key they
/// stretch the passphrase to.
pub(crate) fn seal_for(passphrase: &str) -> Sealed {
    let mut salt = [0u8; SALT_LEN];
    OsRng.fill_bytes(&mut salt);
    let key = stretch(passphrase, &salt, ARGON2_M_KIB, ARGON2_T, ARGON2_P)
        .expect("the seal's own Argon2id parameters are valid");
    Sealed {
        key,
        salt,
        m_kib: ARGON2_M_KIB,
        t: ARGON2_T,
        p: ARGON2_P,
    }
}

/// Seals `db` — the database's bytes — under `sealed`: the header, and the ciphertext
/// under a fresh random nonce, so no two writes ever reuse one.
pub(crate) fn seal(sealed: &Sealed, db: &[u8]) -> Vec<u8> {
    let cipher = XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&sealed.key));
    let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
    let mut file = Vec::with_capacity(HEADER_LEN + db.len() + 16);
    file.extend_from_slice(MAGIC);
    file.extend_from_slice(&sealed.salt);
    file.extend_from_slice(&sealed.m_kib.to_le_bytes());
    file.extend_from_slice(&sealed.t.to_le_bytes());
    file.extend_from_slice(&sealed.p.to_le_bytes());
    file.extend_from_slice(&nonce);
    file.extend(
        cipher
            .encrypt(&nonce, db)
            .expect("the database seals under its derived key"),
    );
    file
}

/// Unseals the store file `file` under `passphrase`: the seal it was sealed with — so the
/// session's saves re-seal under the same salt and parameters — and the database's bytes.
/// Authentication failure is the wrong-passphrase refusal: a corrupt file and a
/// wrong passphrase are the same clean "will not open").
pub(crate) fn unseal(passphrase: &str, file: &[u8]) -> Result<(Sealed, Vec<u8>), Refusal> {
    if file.len() < HEADER_LEN || &file[..MAGIC.len()] != MAGIC {
        return Err(Refusal::NotASeal);
    }
    let at = |from: usize, len: usize| &file[from..from + len];
    let salt: [u8; SALT_LEN] = at(MAGIC.len(), SALT_LEN)
        .try_into()
        .expect("the salt is 16 bytes");
    let m_kib = u32::from_le_bytes(at(MAGIC.len() + SALT_LEN, 4).try_into().expect("4 bytes"));
    let t = u32::from_le_bytes(
        at(MAGIC.len() + SALT_LEN + 4, 4)
            .try_into()
            .expect("4 bytes"),
    );
    let p = u32::from_le_bytes(
        at(MAGIC.len() + SALT_LEN + 8, 4)
            .try_into()
            .expect("4 bytes"),
    );
    if m_kib > MAX_ARGON2_M_KIB || t > MAX_ARGON2_T || p > MAX_ARGON2_P {
        return Err(Refusal::NotASeal);
    }
    let nonce = at(MAGIC.len() + SALT_LEN + 12, 24);
    let key = stretch(passphrase, &salt, m_kib, t, p)?;
    let cipher = XChaCha20Poly1305::new(chacha20poly1305::Key::from_slice(&key));
    let db = cipher
        .decrypt(
            chacha20poly1305::XNonce::from_slice(nonce),
            &file[HEADER_LEN..],
        )
        .map_err(|_| Refusal::WrongPassphrase)?;
    Ok((
        Sealed {
            key,
            salt,
            m_kib,
            t,
            p,
        },
        db,
    ))
}

/// Whether the bytes at rest are a sealed store — the launch's one question
/// before it prompts: a sealed file unlocks, anything else chooses the passphrase.
pub(crate) fn is_sealed(file: &[u8]) -> bool {
    file.starts_with(MAGIC)
}

/// Argon2id: the stretch of `passphrase` over `salt` with the given parameters — the key
/// the seal holds. Parameters a sealed file's header carries but Argon2id will not take
/// make the file not a seal this app knows, never a panic.
fn stretch(passphrase: &str, salt: &[u8], m_kib: u32, t: u32, p: u32) -> Result<[u8; 32], Refusal> {
    let params = Params::new(m_kib, t, p, Some(32)).map_err(|_| Refusal::NotASeal)?;
    let mut key = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, &mut key)
        .map_err(|_| Refusal::NotASeal)?;
    Ok(key)
}
