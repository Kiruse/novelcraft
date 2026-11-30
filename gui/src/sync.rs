//! Save sync: stories are uploaded to the account's three server-side save
//! slots as **end-to-end-encrypted** blobs. The AES-128-GCM key is derived
//! locally with PBKDF2 from the account password and the account creation
//! time (returned by every auth token endpoint) — the server only ever
//! sees ciphertext, never the password, the key, or story content.
//!
//! The derived key is persisted next to the refresh token (`auth.json`)
//! and mirrored into the [`crate::auth::AUTH`] signal, so a login survives
//! restarts. Sessions restored from before the feature existed have no
//! stored key: every sync operation fails with a "please log in again"
//! error (deriving again requires the password, which is never kept).

use aes_gcm::aead::Aead;
use aes_gcm::{Aes128Gcm, Key, KeyInit, Nonce};
use chrono::{DateTime, Utc};
use log::warn;
use novelcraft_engine::game::session::SessionV2;
use sha2::{Digest, Sha256};

use crate::api::{SaveMeta, client};
use crate::config::GuiConfig;
use crate::error::GuiError;

/// The AES-128 key length in bytes.
const KEY_LEN: usize = 16;
/// PBKDF2-HMAC-SHA256 rounds. Slow by design — the key is derived only on
/// login/registration, not per request.
const KDF_ROUNDS: u32 = 600_000;
/// Domain separator prepended to the salt, so the derived key is specific
/// to this purpose and cannot be reused across protocols.
const SALT_DOMAIN: &[u8] = b"NovelCraft save sync v1";
/// Blob magic + format version of save blobs: `NCS1` = NovelCraft sync,
/// format 1.
const MAGIC_SAVES: &[u8; 4] = b"NCS1";
/// Blob magic + format version of settings blobs: `NCT1` = NovelCraft
/// seTtings sync, format 1. Distinct from [`MAGIC`], so a settings blob
/// never decodes as a save and vice versa.
const MAGIC_SETTINGS: &[u8; 4] = b"NCT1";
/// AES-GCM nonce length in bytes.
const NONCE_LEN: usize = 12;
/// AES-GCM authentication tag length in bytes.
const TAG_LEN: usize = 16;

/// The canonical error for a missing sync key — surfaced as-is by every
/// sync operation and rendered verbatim in the UI.
pub const MISSING_KEY: &str = "Cloud sync is unavailable — please log in again.";

// ---- Key handling ----

/// Derive the save-sync key from the account's creation time and password.
///
/// PBKDF2-HMAC-SHA256 over a salt of [`SALT_DOMAIN`] plus the account
/// creation instant. The timestamp is parsed and re-encoded as a fixed
/// integer, so server-side timestamp serialization can never silently
/// change the salt. Deterministic across devices: the same password always
/// yields the same key, and different accounts (different creation times)
/// yield different salts.
pub fn derive_key(created_at: &str, password: &str) -> Result<[u8; KEY_LEN], GuiError> {
  let instant = DateTime::parse_from_rfc3339(created_at.trim())
    .map_err(|_| GuiError::Config("invalid account creation timestamp".to_string()))?;
  let millis = instant.timestamp_millis().to_be_bytes();

  let mut hasher = Sha256::new();
  hasher.update(SALT_DOMAIN);
  hasher.update(millis);
  let salt = hasher.finalize();

  Ok(pbkdf2::pbkdf2_hmac_array::<Sha256, KEY_LEN>(
    password.as_bytes(),
    &salt,
    KDF_ROUNDS,
  ))
}

/// `derive_key` off the main thread where a thread pool exists (the
/// ~600k-round KDF is CPU-bound); inline on wasm, which has none.
pub(crate) async fn derive_key_async(
  created_at: String,
  password: String,
) -> Result<[u8; KEY_LEN], GuiError> {
  #[cfg(target_arch = "wasm32")]
  {
    derive_key(&created_at, &password)
  }
  #[cfg(not(target_arch = "wasm32"))]
  {
    tokio::task::spawn_blocking(move || derive_key(&created_at, &password))
      .await
      .map_err(|err| GuiError::Config(format!("key derivation failed: {err}")))?
  }
}

/// The locally stored sync key of the signed-in account.
pub fn current_key() -> Result<[u8; KEY_LEN], GuiError> {
  crate::auth::sync_key().ok_or_else(|| GuiError::Config(MISSING_KEY.to_string()))
}

/// The stored key as lowercase hex (for persisting into `auth.json`).
pub fn key_to_hex(key: &[u8; KEY_LEN]) -> String {
  let mut hex = String::with_capacity(KEY_LEN * 2);
  for byte in key {
    hex.push_str(&format!("{byte:02x}"));
  }
  hex
}

/// Decode a stored hex key; `None`-compatible for absent keys.
pub fn key_from_hex(hex: &str) -> Result<[u8; KEY_LEN], GuiError> {
  let bytes = decode_hex(hex).ok_or_else(|| GuiError::Config("corrupted sync key".to_string()))?;
  let mut key = [0u8; KEY_LEN];
  key.copy_from_slice(&bytes);
  Ok(key)
}

fn decode_hex(hex: &str) -> Option<Vec<u8>> {
  if !hex.len().is_multiple_of(2) {
    return None;
  }
  (0..hex.len() / 2)
    .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
    .collect()
}

// ---- Blob format ----

/// The decrypted occupant of a save slot.
#[derive(Debug, Clone, PartialEq)]
pub struct CloudSession {
  pub session_id: String,
  pub title: String,
  /// When the story was last modified locally before the upload — the
  /// "which side is newer" marker of a sync conflict.
  pub updated_at: DateTime<Utc>,
}

/// One save slot as seen by the client: either a decrypted cloud story or
/// an unreadable blob (uploaded under a different password, corrupted, or
/// vanished between listing and fetching).
#[derive(Debug, Clone, PartialEq)]
pub struct SlotInfo {
  pub slot: u8,
  pub save: Option<CloudSession>,
}

/// The account's cloud saves at fetch time.
#[derive(Debug, Clone, PartialEq)]
pub struct CloudSaves {
  /// When this snapshot was fetched — rendered as "Last synced …".
  pub fetched_at: DateTime<Utc>,
  pub slots: Vec<SlotInfo>,
  /// Stories this fetch materialized locally: they were absent on this
  /// device (or their local file was unreadable) or their local copy was
  /// older than the cloud one.
  pub pulled: Vec<String>,
}

impl CloudSaves {
  /// The slot currently holding the story with the given session id.
  pub fn slot_of(&self, session_id: &str) -> Option<u8> {
    self
      .slots
      .iter()
      .find(|slot| slot.save.as_ref().is_some_and(|save| save.session_id == session_id))
      .map(|slot| slot.slot)
  }
}

/// Encrypt a serialized session into an uploadable blob:
/// `MAGIC ‖ nonce ‖ AES-128-GCM ciphertext`.
pub fn encrypt_session(session: &SessionV2, key: &[u8; KEY_LEN]) -> Result<Vec<u8>, GuiError> {
  let plain = serde_json::to_vec(session)
    .map_err(|err| GuiError::Config(format!("failed to serialize the story: {err}")))?;
  seal(&plain, key, MAGIC_SAVES)
}

/// Decrypt a blob back into a session. Fails on foreign/corrupted blobs
/// and whenever the key differs from the one the blob was sealed with.
pub fn decrypt_session(blob: &[u8], key: &[u8; KEY_LEN]) -> Result<SessionV2, GuiError> {
  let plain = open(blob, key, MAGIC_SAVES)?;
  serde_json::from_slice(&plain)
    .map_err(|err| GuiError::Config(format!("save payload is not a valid story: {err}")))
}

/// Encrypt the serialized config (settings incl. character profiles) into
/// an uploadable blob:
/// `MAGIC_SETTINGS ‖ nonce ‖ AES-128-GCM ciphertext`.
pub fn encrypt_settings(config: &GuiConfig, key: &[u8; KEY_LEN]) -> Result<Vec<u8>, GuiError> {
  let plain = serde_json::to_vec(config)
    .map_err(|err| GuiError::Config(format!("failed to serialize the settings: {err}")))?;
  seal(&plain, key, MAGIC_SETTINGS)
}

/// Decrypt a settings blob back into a config. Fails on foreign/corrupted
/// blobs and whenever the key differs from the one the blob was sealed
/// with.
pub fn decrypt_settings(blob: &[u8], key: &[u8; KEY_LEN]) -> Result<GuiConfig, GuiError> {
  let plain = open(blob, key, MAGIC_SETTINGS)?;
  serde_json::from_slice(&plain)
    .map_err(|err| GuiError::Config(format!("settings payload is not a valid config: {err}")))
}

fn seal(
  plain: &[u8],
  key: &[u8; KEY_LEN],
  magic: &[u8; 4],
) -> Result<Vec<u8>, GuiError> {
  let cipher = Aes128Gcm::new(Key::<Aes128Gcm>::from_slice(key));
  let mut nonce = [0u8; NONCE_LEN];
  getrandom::fill(&mut nonce)
    .map_err(|err| GuiError::Config(format!("nonce generation failed: {err}")))?;
  let ciphertext = cipher
    .encrypt(Nonce::from_slice(&nonce), plain)
    .map_err(|_| GuiError::Config("encryption failed".to_string()))?;

  let mut blob = Vec::with_capacity(magic.len() + NONCE_LEN + ciphertext.len());
  blob.extend_from_slice(magic);
  blob.extend_from_slice(&nonce);
  blob.extend_from_slice(&ciphertext);
  Ok(blob)
}

fn open(blob: &[u8], key: &[u8; KEY_LEN], magic: &[u8; 4]) -> Result<Vec<u8>, GuiError> {
  let header = magic.len() + NONCE_LEN;
  if blob.len() < header + TAG_LEN || !blob.starts_with(magic) {
    return Err(GuiError::Config("not a NovelCraft sync blob".to_string()));
  }
  let cipher = Aes128Gcm::new(Key::<Aes128Gcm>::from_slice(key));
  cipher
    .decrypt(Nonce::from_slice(&blob[magic.len()..header]), &blob[header..])
    .map_err(|_| {
      GuiError::Config(
        "This blob could not be decrypted — the account password likely changed since it was uploaded."
          .to_string(),
      )
    })
}

/// `GET /sync/saves` + download & decrypt every occupied slot into
/// slot→story metadata, auto-syncing on the way: a decrypted story that is
/// absent
/// locally — or whose cloud copy is younger than the local one — is
/// written to disk and reported in [`CloudSaves::pulled`]. Pass the engine's
/// active session id in `skip_pull` to leave its file alone (the engine
/// owns that state; the cloud icon pulls it explicitly). Individual slots
/// that cannot be fetched or decrypted degrade to `SlotInfo { save: None }`
/// instead of failing the whole fetch.
pub async fn fetch_cloud_saves(skip_pull: Option<String>) -> Result<CloudSaves, GuiError> {
  let key = current_key()?;
  let response = client().list_saves().await?;

  let mut slots = Vec::with_capacity(response.saves.len());
  let mut pulled = Vec::new();
  for SaveMeta { slot, .. } in response.saves {
    let save = match client().save_blob(slot).await {
      Ok(blob) => match decrypt_session(&blob, &key) {
        Ok(session) => {
          if skip_pull.as_ref() != Some(&session.id) && pull_if_newer(&session).await {
            pulled.push(session.id.clone());
          }
          Some(CloudSession {
            session_id: session.id.clone(),
            title: session.title.clone(),
            updated_at: session.updated_at,
          })
        }
        Err(_) => None,
      },
      Err(_) => None,
    };
    slots.push(SlotInfo { slot, save });
  }

  Ok(CloudSaves {
    fetched_at: Utc::now(),
    slots,
    pulled,
  })
}

/// Write the cloud copy to disk when it is the newest state: the session
/// is materialized when it is absent locally (or the local file is
/// unreadable, which the pull then self-heals), or when its `updated_at`
/// beats the local copy's — last-write-wins, keyed on the story's local
/// modification time. Returns whether anything was written.
async fn pull_if_newer(cloud: &SessionV2) -> bool {
  let restore = match SessionV2::load_metadata(&cloud.id).await {
    Ok(local) => cloud.updated_at > local.updated_at,
    Err(_) => true,
  };
  if !restore { return false; }
  match cloud.save().await {
    Ok(()) => true,
    Err(err) => {
      warn!("Failed to persist the pulled story {}: {err}", cloud.id);
      false
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn key_derivation_is_deterministic_and_input_sensitive() {
    let a = derive_key("2026-01-01T00:00:00Z", "hunter2").unwrap();
    assert_eq!(a, derive_key("2026-01-01T00:00:00Z", "hunter2").unwrap());

    // Equivalent timestamps must normalize to the same salt.
    assert_eq!(
      a,
      derive_key("2026-01-01T00:00:00.000Z", "hunter2").unwrap()
    );

    // Different passwords and accounts must not collide.
    assert_ne!(a, derive_key("2026-01-01T00:00:00Z", "hunter3").unwrap());
    assert_ne!(a, derive_key("2027-01-01T00:00:00Z", "hunter2").unwrap());
  }

  #[test]
  fn rejects_unparseable_timestamps() {
    assert!(derive_key("not a date", "hunter2").is_err());
  }

  #[test]
  fn hex_roundtrip() {
    let key = [0u8, 1, 0xAB, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 42];
    assert_eq!(key_from_hex(&key_to_hex(&key)).unwrap(), key);
    assert!(key_from_hex("zz").is_err());
    assert!(key_from_hex("abc").is_err());
  }

  #[test]
  fn blob_roundtrip() {
    let session = SessionV2::default();
    let key = derive_key("2026-01-01T00:00:00Z", "hunter2").unwrap();
    let blob = encrypt_session(&session, &key).unwrap();
    let restored = decrypt_session(&blob, &key).unwrap();
    assert_eq!(restored.id, session.id);
    assert_eq!(restored.title, session.title);
  }

  #[test]
  fn tampered_and_foreign_blobs_are_rejected() {
    let session = SessionV2::default();
    let key = derive_key("2026-01-01T00:00:00Z", "hunter2").unwrap();
    let wrong_key = derive_key("2026-01-01T00:00:00Z", "hunter3").unwrap();

    let mut blob = encrypt_session(&session, &key).unwrap();
    assert!(decrypt_session(&blob, &wrong_key).is_err());

    let last = blob.len() - 1;
    blob[last] ^= 0xFF;
    assert!(decrypt_session(&blob, &key).is_err());
    assert!(decrypt_session(&blob[..blob.len() - 1], &key).is_err());

    assert!(decrypt_session(b"garbage", &key).is_err());
    assert!(decrypt_session(&[], &key).is_err());
  }

  #[test]
  fn settings_roundtrip() {
    let config = GuiConfig::default();
    let key = derive_key("2026-01-01T00:00:00Z", "hunter2").unwrap();
    let blob = encrypt_settings(&config, &key).unwrap();
    let restored = decrypt_settings(&blob, &key).unwrap();
    assert_eq!(restored.base.system_prompt, config.base.system_prompt);
    assert_eq!(restored.base.profiles, config.base.profiles);
    assert_eq!(restored.onboarded, config.onboarded);
  }

  #[test]
  fn settings_and_save_blobs_are_not_interchangeable() {
    let config = GuiConfig::default();
    let session = SessionV2::default();
    let key = derive_key("2026-01-01T00:00:00Z", "hunter2").unwrap();
    assert!(decrypt_session(&encrypt_settings(&config, &key).unwrap(), &key).is_err());
    assert!(decrypt_settings(&encrypt_session(&session, &key).unwrap(), &key).is_err());
  }
}
