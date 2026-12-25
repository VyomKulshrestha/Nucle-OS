//! # Passphrase-protected envelope encryption for pool state at rest
//!
//! Encrypts `pool_dir/state.json` -- the file holding the actual pool
//! (every stored file's DNA strands) and catalog -- so it's no longer
//! recoverable in the clear by anyone who can read the pool directory.
//! Deliberately scoped to just that file: `audit.log` and `config.json`
//! remain plaintext (filenames/timestamps, not file content), a real and
//! documented limitation rather than a silent gap.
//!
//! **Envelope encryption, not direct passphrase encryption.** A random
//! 256-bit data-encryption key (DEK) actually encrypts `state.json`
//! (via ChaCha20-Poly1305, a fresh random nonce per write); the DEK
//! itself is wrapped by a key derived from your passphrase (via
//! Argon2id, a deliberately slow, memory-hard KDF) and stored in
//! `pool_dir/key.json`. This split matters for more than architectural
//! taste: the slow KDF only has to run once, when a pool is unlocked
//! (`NucleOS::open_encrypted`), not on every single `persist()` call a
//! `store`/`retrieve`/`migrate` triggers -- direct passphrase encryption
//! would otherwise add real, noticeable per-command latency.
//!
//! **Honest about what this does and doesn't protect against.** A wrong
//! passphrase and a corrupted key file deliberately produce the same
//! generic error (`unlock_key_file`) -- distinguishing them would leak
//! information a real system shouldn't. Forgetting the passphrase means
//! permanent data loss: there is no recovery mechanism, by design, since
//! adding one would be a backdoor. This protects data *at rest* (a
//! stolen disk, a copied `pool_dir`) -- it does not protect data while a
//! pool is open in memory during a command, and it does not protect
//! `audit.log`/`config.json`.
//!
//! **A state in plain text is not the pool's.** Whoever can write to the
//! directory can put one there, and the owner's key would open a stranger's
//! pool. Only while a pool is being encrypted or decrypted is there one that
//! belongs to it, and before that `key.json` is given the hash of just that
//! state, encrypted with the data key (`plain_states`). Nobody can
//! add to it without the key, and it is taken out when the change is done. The
//! whole directory can still be replaced by that of a pool without a key.

use chacha20poly1305::aead::{Aead, Generate, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce};
use crate::syscall::{under_lock, STATE_FILE_NAME};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;

const KEY_FILE_NAME: &str = "key.json";
pub const DEK_LEN: usize = 32;
const SALT_LEN: usize = 16;
const NONCE_LEN: usize = 12;

/// Raw, in-memory data-encryption key for one unlocked pool.
pub type Dek = [u8; DEK_LEN];

#[derive(Debug, Serialize, Deserialize)]
struct KeyFile {
    /// Random salt fed into Argon2id alongside the passphrase.
    salt: Vec<u8>,
    /// Nonce used for the one AEAD call that wraps the DEK below.
    wrap_nonce: Vec<u8>,
    /// The DEK, encrypted under the passphrase-derived wrapping key.
    wrapped_dek: Vec<u8>,
    /// Which states may be in the pool in plain text, while it is encrypted or
    /// decrypted: [`PLAIN_STATES`] and their fingerprints, encrypted under the
    /// DEK. Releases up to v0.1.98 do not write this, and skip it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    plain_states: Vec<u8>,
}

/// What the list of them starts with, so that nothing else that was encrypted
/// with the key passes for one.
const PLAIN_STATES: &str = "plain states:";

/// True if `pool_dir` has been set up for encryption (`key.json` exists).
/// A pool with no key file is a plain, unencrypted pool -- today's
/// unchanged default behavior.
///
/// Where only the key's copy is left, the state tells. Releases up to v0.1.98
/// do not know the copy, so one of them that decrypts a pool leaves it
/// behind, and the state is plain text.
pub fn is_encrypted(pool_dir: &Path) -> bool {
    let key = pool_dir.join(KEY_FILE_NAME);
    let state = pool_dir.join(STATE_FILE_NAME);
    let state = if state.exists() { state } else { nucle_durable::previous_path(&state) };
    key.exists() || (nucle_durable::previous_path(&key).exists() && !is_plain_state(&head(&state)))
}

/// How a state that is not encrypted begins.
const STATE_START: &[u8] = b"{\n  \"";

/// The first 4 KB of a file; nothing if it cannot be read.
fn head(path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = std::fs::File::open(path).map(|file| file.take(4096).read_to_end(&mut bytes));
    bytes
}

/// Whether a file in an encrypted pool is there and holds something other
/// than ciphertext, whole or damaged. Half the bytes of ciphertext are 128 or
/// more; those of a state in JSON are ASCII, but for a few in file names.
pub(crate) fn is_plain_file(path: &Path) -> bool {
    is_plain(&head(path))
}

fn is_plain(bytes: &[u8]) -> bool {
    let head = &bytes[..bytes.len().min(4096)];
    !head.is_empty() && head.iter().filter(|&&b| b >= 128).count() * 4 < head.len()
}

/// Whether these bytes are a state that is not encrypted, whole or damaged. By
/// chance ciphertext starts like one in a file of 2^40.
pub(crate) fn is_plain_state(bytes: &[u8]) -> bool {
    // Or in another layout, if another program has written it anew.
    let text = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    let is_object = || text.strip_prefix(b"{").is_some_and(|rest| rest.trim_ascii_start().starts_with(b"\"")) && is_plain(text);
    bytes.starts_with(STATE_START) || is_object()
}

/// Whether a file holds what looks like ciphertext: half its bytes are 128 or
/// more, which neither JSON nor zeros are.
fn looks_encrypted(path: &Path) -> bool {
    let head = head(path);
    let high = head.iter().filter(|&&b| b >= 128).count();
    head.len() > NONCE_LEN && !is_plain_state(&head) && (head.len() / 3..=head.len() * 2 / 3).contains(&high)
}

/// What to say of a pool that is encrypted and has neither `key.json` nor its
/// copy any more, or `None` if that is not so.
pub fn key_is_gone(pool_dir: &Path) -> Option<String> {
    let key = pool_dir.join(KEY_FILE_NAME);
    let copy = nucle_durable::previous_path(&key);
    let state = pool_dir.join(STATE_FILE_NAME);
    let mut states = [nucle_durable::previous_path(&state), state].into_iter().filter(|path| path.exists()).peekable();
    let gone = !key.exists() && !copy.exists() && states.peek().is_some() && states.all(|path| looks_encrypted(&path));
    gone.then(|| {
        format!(
            "its state is encrypted, and its key is missing: neither '{}' nor its copy '{}' is there. Put one of them back from a backup; nothing \
             else opens the pool, the passphrase included",
            key.display(),
            copy.display()
        )
    })
}

/// Leaves nothing in plain text beside the state of a pool that was encrypted
/// and saved as `saved`: a copy of the save before it is replaced by that one,
/// what is left of interrupted saves is removed, and a damaged state is encrypted.
pub(crate) fn encrypt_what_is_beside(state: &Path, saved: &[u8], dek: &Dek) -> Result<(), String> {
    let previous = nucle_durable::previous_path(state);
    let left = |path: &Path, e: std::io::Error| format!("'{}' still holds plain text and could not be cleared: {e}", path.display());
    if is_plain_file(&previous) {
        nucle_durable::write_atomic(&previous, saved).map_err(|e| left(&previous, e))?;
    }
    for path in nucle_durable::unfinished(state).iter().filter(|path| is_plain_file(path)) {
        std::fs::remove_file(path).map_err(|e| left(path, e))?;
    }
    if nucle_durable::leftovers(state).iter().any(|path| is_plain_file(path)) {
        rewrite_the_damaged(state, Some(dek), Some(dek))?;
    }
    Ok(())
}

/// Puts the damaged states that saves have kept into the form that the pool has
/// now, encrypted with `new` or in plain text, from that under `old`. Each can be all
/// that is left of a file, so none is removed. One that does not decrypt is damaged
/// as it was encrypted, and stays what it is.
pub(crate) fn rewrite_the_damaged(state: &Path, old: Option<&Dek>, new: Option<&Dek>) -> Result<(), String> {
    let failed = |path: &Path, e: std::io::Error| format!("'{}', a damaged state that was kept, could not be rewritten: {e}", path.display());
    // A save that was cut off had not given one its name yet.
    nucle_durable::finish_damaged(state).map_err(|e| failed(state, e))?;
    for kept in nucle_durable::damaged_paths(state) {
        let raw = std::fs::read(&kept).map_err(|e| failed(&kept, e))?;
        let opened = old.and_then(|dek| decrypt_bytes(dek, &raw).ok());
        let bytes = match (new, opened) {
            (Some(dek), None) => encrypt_bytes(dek, &raw)?,
            (None, Some(plain)) => plain,
            _ => continue,
        };
        nucle_durable::write_atomic(&kept, &bytes).map_err(|e| failed(&kept, e))?;
    }
    Ok(())
}

fn derive_wrapping_key(passphrase: &str, salt: &[u8]) -> Result<Key, String> {
    let mut key_bytes = [0u8; DEK_LEN];
    argon2::Argon2::default()
        .hash_password_into(passphrase.as_bytes(), salt, &mut key_bytes)
        .map_err(|e| format!("passphrase key derivation failed: {}", e))?;
    Ok(Key::from(key_bytes))
}

/// Generates a new random DEK, wraps it with a key derived from
/// `passphrase` (a fresh random salt each call, so encrypting the same
/// passphrase twice never produces the same wrapping key), and writes
/// `pool_dir/key.json` (atomic temp-file-then-rename, same convention as
/// `state.json`/`config.json`). Returns the raw DEK so the caller can
/// immediately re-encrypt an existing `state.json` with it.
pub fn create_key_file(pool_dir: &Path, passphrase: &str) -> Result<Dek, String> {
    create_key_file_for(pool_dir, passphrase, &[])
}

/// The same for a pool that has these states in plain text, which are its own
/// until they are encrypted.
pub(crate) fn create_key_file_for(pool_dir: &Path, passphrase: &str, plain: &[Vec<u8>]) -> Result<Dek, String> {
    std::fs::create_dir_all(pool_dir)
        .map_err(|e| format!("failed to create pool directory '{}': {}", pool_dir.display(), e))?;

    let dek: Dek = Generate::generate();
    let salt: [u8; SALT_LEN] = Generate::generate();

    let wrapping_key = derive_wrapping_key(passphrase, &salt)?;
    let cipher = ChaCha20Poly1305::new(&wrapping_key);
    let wrap_nonce = Nonce::generate();
    let wrapped_dek = cipher
        .encrypt(&wrap_nonce, dek.as_ref())
        .map_err(|e| format!("failed to wrap data key: {}", e))?;

    let key_file = KeyFile {
        salt: salt.to_vec(),
        wrap_nonce: wrap_nonce.to_vec(),
        wrapped_dek,
        plain_states: seal_plain_states(&dek, plain)?,
    };
    write_key_file(pool_dir, &key_file)?;
    Ok(dek)
}

fn seal_plain_states(dek: &Dek, states: &[Vec<u8>]) -> Result<Vec<u8>, String> {
    if states.is_empty() {
        return Ok(Vec::new());
    }
    let hashes: Vec<String> = states.iter().map(|state| nucle_durable::fingerprint(state)).collect();
    encrypt_bytes(dek, format!("{PLAIN_STATES}{}", hashes.join(" ")).as_bytes())
}

/// Lets these states, and no others, be in the pool in plain text.
pub(crate) fn allow_plain(pool_dir: &Path, dek: &Dek, states: &[Vec<u8>]) -> Result<(), String> {
    let mut key_file = read_key_file(pool_dir)?.value;
    if states.is_empty() && key_file.plain_states.is_empty() {
        return Ok(());
    }
    key_file.plain_states = seal_plain_states(dek, states)?;
    write_key_file(pool_dir, &key_file)
}

/// Whether [`allow_plain`] was told of just this state, by someone with the key.
pub(crate) fn is_allowed_plain(pool_dir: &Path, dek: &Dek, state: &[u8]) -> bool {
    let list = read_key_file(pool_dir).ok().and_then(|key| decrypt_bytes(dek, &key.value.plain_states).ok()).and_then(|list| String::from_utf8(list).ok());
    let hash = nucle_durable::fingerprint(state);
    list.as_deref().and_then(|list| list.strip_prefix(PLAIN_STATES)).is_some_and(|hashes| hashes.split(' ').any(|allowed| allowed == hash))
}

/// The states of a pool, its own and the copy, that are in plain text.
pub(crate) fn plain_states_in(pool_dir: &Path) -> Vec<Vec<u8>> {
    let state = pool_dir.join(STATE_FILE_NAME);
    let states = [nucle_durable::previous_path(&state), state].into_iter().filter_map(|path| std::fs::read(path).ok());
    states.filter(|bytes| is_plain(bytes)).collect()
}

/// Writes the key file, flushed, and a second copy beside it. Everything in
/// the pool is unreadable without it and it never changes, so the previous
/// copy is the same key.
fn write_key_file(pool_dir: &Path, key_file: &KeyFile) -> Result<(), String> {
    let json = serde_json::to_string_pretty(key_file)
        .map_err(|e| format!("failed to serialize key file: {}", e))?;
    let path = pool_dir.join(KEY_FILE_NAME);
    let bytes = nucle_durable::seal(&json);
    nucle_durable::write_atomic(&nucle_durable::previous_path(&path), &bytes)
        .and_then(|()| nucle_durable::write_atomic(&path, &bytes))
        .map_err(|e| format!("failed to write key file '{}': {}", path.display(), e))
}

/// Reads `pool_dir/key.json` and unwraps the DEK using `passphrase`. A
/// wrong passphrase and a corrupted/tampered key file both surface as
/// this same generic error (an AEAD authentication failure) -- see this
/// module's own doc comment for why that's deliberate, not an omission.
pub fn unlock_key_file(pool_dir: &Path, passphrase: &str) -> Result<Dek, String> {
    unlock(pool_dir, passphrase).map(|(dek, _)| dek)
}

fn read_key_file(pool_dir: &Path) -> Result<nucle_durable::Loaded<KeyFile>, String> {
    let path = pool_dir.join(KEY_FILE_NAME);
    let rewrite = |text: &[u8]| Some(nucle_durable::seal(&serde_json::to_string_pretty(&serde_json::from_slice::<KeyFile>(text).ok()?).ok()?));
    nucle_durable::load_rewritten(&path, rewrite, |bytes| Ok(serde_json::from_slice(bytes).map_err(|e| format!("it does not parse as a key file: {e}"))?))
        .map_err(|e| format!("failed to read the pool's key: {e}"))?
        .ok_or_else(|| format!("failed to read the pool's key: there is no '{}'", path.display()))
}

/// [`unlock_key_file`], and what was wrong with `key.json` if the key came
/// from its copy.
pub(crate) fn unlock(pool_dir: &Path, passphrase: &str) -> Result<(Dek, Option<String>), String> {
    let loaded = read_key_file(pool_dir)?;
    let key_file = loaded.value;
    let problem = match loaded.problem {
        Some(nucle_durable::Problem::Previous(why)) => Some(why),
        _ => None,
    };

    let wrapping_key = derive_wrapping_key(passphrase, &key_file.salt)?;
    let cipher = ChaCha20Poly1305::new(&wrapping_key);
    let nonce = Nonce::try_from(key_file.wrap_nonce.as_slice())
        .map_err(|_| "failed to unlock pool: key file has a malformed nonce".to_string())?;
    let dek_vec = cipher
        .decrypt(&nonce, key_file.wrapped_dek.as_ref())
        .map_err(|_| "failed to unlock pool: wrong passphrase, or a corrupted key file".to_string())?;

    let dek = Dek::try_from(dek_vec.as_slice())
        .map_err(|_| "failed to unlock pool: key file has an unexpected key length".to_string())?;
    Ok((dek, problem))
}

/// Makes `key.json` and its copy the same file again, once the key has opened
/// the pool: from the copy if `from_copy`, else the copy from it. An older
/// release makes a key without a copy, or beside the copy of an earlier key.
pub(crate) fn keep_two_keys(pool_dir: &Path, from_copy: bool, lock_held: bool) -> Result<(), String> {
    let key = pool_dir.join(KEY_FILE_NAME);
    let copy = nucle_durable::previous_path(&key);
    let (good, other) = if from_copy { (copy, key) } else { (key, copy) };
    let same = || std::fs::read(&good).is_ok_and(|bytes| std::fs::read(&other).is_ok_and(|there| there == bytes));
    if same() {
        return Ok(());
    }
    under_lock(pool_dir, lock_held, || {
        // Another process may have decrypted the pool in the meantime.
        if !is_encrypted(pool_dir) || same() {
            return Ok(());
        }
        std::fs::read(&good)
            .and_then(|bytes| nucle_durable::write_atomic(&other, &bytes))
            .map_err(|e| format!("failed to write '{}': {e}", other.display()))
    })
}

/// Removes the copy of the key of a pool that is saved in plain text and has
/// no `key.json`.
pub(crate) fn forget_the_copy(pool_dir: &Path) {
    let key = pool_dir.join(KEY_FILE_NAME);
    if !key.exists() {
        let _ = std::fs::remove_file(nucle_durable::previous_path(&key));
    }
}

/// Removes `pool_dir/key.json`, turning off encryption for this pool.
/// A missing key file is not an error -- encryption is already off.
pub fn remove_key_file(pool_dir: &Path) -> Result<(), String> {
    let path = pool_dir.join(KEY_FILE_NAME);
    for copy in [nucle_durable::previous_path(&path), path] {
        match std::fs::remove_file(&copy) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                return Err(format!("failed to remove key file at '{}': {}", copy.display(), e));
            }
            _ => {}
        }
    }
    Ok(())
}

/// Encrypts `plaintext` under `dek` with a fresh random 96-bit nonce
/// (prepended to the returned ciphertext) -- safe to call repeatedly
/// with the same key, since nonce reuse across any realistic number of
/// `persist()` calls is astronomically unlikely.
pub fn encrypt_bytes(dek: &Dek, plaintext: &[u8]) -> Result<Vec<u8>, String> {
    let cipher = ChaCha20Poly1305::new(&Key::from(*dek));
    let nonce = Nonce::generate();
    let ciphertext = cipher
        .encrypt(&nonce, plaintext)
        .map_err(|e| format!("failed to encrypt pool state: {}", e))?;
    let mut out = nonce.to_vec();
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

/// Reverses [`encrypt_bytes`]: splits the leading nonce back off and
/// decrypts the remainder under `dek`.
pub fn decrypt_bytes(dek: &Dek, data: &[u8]) -> Result<Vec<u8>, String> {
    if data.len() < NONCE_LEN {
        return Err("encrypted pool state is truncated (shorter than one nonce)".to_string());
    }
    let (nonce_bytes, ciphertext) = data.split_at(NONCE_LEN);
    let cipher = ChaCha20Poly1305::new(&Key::from(*dek));
    let nonce = Nonce::try_from(nonce_bytes)
        .map_err(|_| "encrypted pool state has a malformed nonce".to_string())?;
    cipher
        .decrypt(&nonce, ciphertext)
        .map_err(|_| "failed to decrypt pool state: wrong key, or corrupted/tampered data".to_string())
}


#[cfg(test)]
mod tests {
    use super::*;

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("nucle_vfs_crypto_test_{}_{}", name, std::process::id()))
    }

    #[test]
    fn a_fresh_pool_dir_is_not_encrypted() {
        let dir = scratch_dir("fresh");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(!is_encrypted(&dir));
    }

    #[test]
    fn create_then_unlock_with_the_right_passphrase_recovers_the_same_dek() {
        let dir = scratch_dir("roundtrip");
        let _ = std::fs::remove_dir_all(&dir);

        let dek = create_key_file(&dir, "correct horse battery staple").unwrap();
        assert!(is_encrypted(&dir));

        let unlocked = unlock_key_file(&dir, "correct horse battery staple").unwrap();
        assert_eq!(dek, unlocked);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn unlocking_with_the_wrong_passphrase_fails_clearly() {
        let dir = scratch_dir("wrong_passphrase");
        let _ = std::fs::remove_dir_all(&dir);

        create_key_file(&dir, "correct horse battery staple").unwrap();
        let result = unlock_key_file(&dir, "not the right passphrase");
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("wrong passphrase"));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_key_files_for_the_same_passphrase_are_not_identical() {
        // Different random salt/nonce each call -- proves the salt is
        // actually random, not a fixed/reused value.
        let dir_a = scratch_dir("salt_a");
        let dir_b = scratch_dir("salt_b");
        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);

        create_key_file(&dir_a, "same passphrase").unwrap();
        create_key_file(&dir_b, "same passphrase").unwrap();

        let a = std::fs::read_to_string(dir_a.join(KEY_FILE_NAME)).unwrap();
        let b = std::fs::read_to_string(dir_b.join(KEY_FILE_NAME)).unwrap();
        assert_ne!(a, b);

        let _ = std::fs::remove_dir_all(&dir_a);
        let _ = std::fs::remove_dir_all(&dir_b);
    }

    #[test]
    fn remove_key_file_turns_off_encryption() {
        let dir = scratch_dir("remove");
        let _ = std::fs::remove_dir_all(&dir);

        create_key_file(&dir, "a passphrase").unwrap();
        assert!(is_encrypted(&dir));

        remove_key_file(&dir).unwrap();
        assert!(!is_encrypted(&dir));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn removing_a_key_file_that_does_not_exist_is_not_an_error() {
        let dir = scratch_dir("remove_missing");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(remove_key_file(&dir).is_ok());
    }

    #[test]
    fn encrypt_then_decrypt_bytes_roundtrips() {
        let dek: Dek = Generate::generate();
        let plaintext = b"a whole pool's worth of DNA strand data, imagine it's bigger";

        let ciphertext = encrypt_bytes(&dek, plaintext).unwrap();
        assert_ne!(ciphertext, plaintext.to_vec());

        let decrypted = decrypt_bytes(&dek, &ciphertext).unwrap();
        assert_eq!(decrypted, plaintext.to_vec());
    }

    #[test]
    fn decrypting_with_the_wrong_dek_fails_clearly() {
        let dek_a: Dek = Generate::generate();
        let dek_b: Dek = Generate::generate();
        let ciphertext = encrypt_bytes(&dek_a, b"secret pool state").unwrap();

        let result = decrypt_bytes(&dek_b, &ciphertext);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("wrong key"));
    }

    #[test]
    fn decrypting_truncated_data_fails_clearly_instead_of_panicking() {
        let dek: Dek = Generate::generate();
        let result = decrypt_bytes(&dek, &[1, 2, 3]);
        assert!(result.is_err());
        assert!(result.unwrap_err().contains("truncated"));
    }

    #[test]
    fn two_encryptions_of_the_same_plaintext_produce_different_ciphertext() {
        // Proves the nonce is actually fresh/random per call, not reused.
        let dek: Dek = Generate::generate();
        let a = encrypt_bytes(&dek, b"same plaintext").unwrap();
        let b = encrypt_bytes(&dek, b"same plaintext").unwrap();
        assert_ne!(a, b);
    }
}
