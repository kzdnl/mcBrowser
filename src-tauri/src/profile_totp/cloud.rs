//! Per-device opt-in. The local .dat stays readable by older mcBrowser versions.
//! A separate sealed file records consent and deletions, never the keys.
use super::{file_for, profile, read, write, StoredEntry, TotpKey, EDIT, MAX_LABEL_CHARS};
use crate::profile::BrowserProfile;
use crate::sync::{self, SyncError, SyncResult};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const MAGIC: &[u8; 6] = b"MCTFA\x01";
const MAX_SEALED: usize = 512 * 1024;

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(super) struct Consent {
  owner: Uuid,
  pub(super) enabled: bool,
  revision: u64,
  pub(super) removed: BTreeSet<String>,
}

#[derive(Serialize)]
pub struct Status {
  enabled: bool,
  available: bool,
}

#[derive(Serialize, Deserialize, Default, PartialEq, Eq)]
struct Keys {
  entries: BTreeMap<String, StoredEntry>,
  removed: BTreeSet<String>,
}

#[derive(Serialize, Deserialize)]
struct Payload {
  owner: Uuid,
  profile: Uuid,
  revision: u64,
  keys: Keys,
}

#[derive(Deserialize)]
struct Envelope {
  revision: u64,
  sealed: String,
}

pub(super) fn failed() -> String {
  crate::backend_error("CLOUD_REQUEST_FAILED")
}

fn invalid() -> SyncError {
  SyncError::InvalidData("Invalid encrypted 2FA vault".into())
}

pub(super) fn load(id: &str) -> Result<Option<Consent>, String> {
  let path = file_for(id)?.with_extension("sync");
  if !path.try_exists().map_err(|_| failed())? {
    return Ok(None);
  }
  let raw = crate::vault::open(&path, MAGIC)?.ok_or_else(failed)?;
  serde_json::from_str(&raw).map(Some).map_err(|_| failed())
}

pub(super) fn save(id: &str, state: &Consent) -> Result<(), String> {
  crate::vault::seal(
    &file_for(id)?.with_extension("sync"),
    MAGIC,
    &serde_json::to_string(state).map_err(|_| failed())?,
  )
}

fn eligible(p: &BrowserProfile) -> bool {
  p.is_encrypted_sync() && !p.ephemeral && !p.temporary && p.created_by_id.is_none()
}

async fn owner(p: &BrowserProfile) -> Option<Uuid> {
  if !eligible(p) || !sync::account_vault::unlocked() || !sync::account_vault::own_account().await {
    return None;
  }
  let session = crate::cloud_auth::CLOUD_AUTH.get_user().await?;
  let id = Uuid::parse_str(&session.user.id).ok()?;
  let marker = std::fs::read(crate::app_dirs::settings_dir().join("cloud-catalog-owner")).ok()?;
  (marker == id.as_bytes()).then_some(id)
}

pub(super) fn queue(id: &str) {
  if !load(id).ok().flatten().is_some_and(|s| s.enabled) {
    return;
  }
  if let Some(scheduler) = sync::get_global_scheduler() {
    let id = id.to_owned();
    tauri::async_runtime::spawn(async move {
      scheduler.queue_profile_sync_immediate(id).await;
    });
  }
}

#[tauri::command]
pub async fn get_profile_totp_sync(profile_id: String) -> Result<Status, String> {
  let p = profile(&profile_id)?;
  let state = load(&profile_id)?;
  let current = owner(&p).await;
  Ok(Status {
    enabled: state.as_ref().is_some_and(|s| s.enabled),
    available: current.is_some_and(|id| state.is_none_or(|s| s.owner == id)),
  })
}

#[tauri::command]
pub async fn set_profile_totp_sync(profile_id: String, enabled: bool) -> Result<(), String> {
  let p = profile(&profile_id)?;
  let current = owner(&p).await;
  let _edit = EDIT.lock().unwrap_or_else(|e| e.into_inner());
  let mut state = load(&profile_id)?;
  if enabled {
    let owner = current.ok_or_else(|| crate::backend_error("NO_E2E_PASSWORD_SET"))?;
    if state.as_ref().is_some_and(|s| s.owner != owner) {
      return Err(crate::backend_error("CLOUD_CATALOG_OWNER_MISMATCH"));
    }
    state.get_or_insert(Consent {
      owner,
      enabled,
      revision: 0,
      removed: BTreeSet::new(),
    });
  }
  if let Some(mut state) = state {
    state.enabled = enabled;
    save(&profile_id, &state)?;
    if enabled {
      queue(&profile_id);
    }
  }
  Ok(())
}

fn valid_id(id: &str) -> bool {
  Uuid::parse_str(id).is_ok_and(|v| v.get_version_num() == 4 && v.to_string() == id)
}

fn valid_entry(id: &str, entry: &StoredEntry) -> bool {
  let key = &entry.key;
  valid_id(id)
    && entry.id == id
    && !entry.label.trim().is_empty()
    && entry.label.chars().count() <= MAX_LABEL_CHARS
    && (6..=8).contains(&key.digits)
    && (1..=300).contains(&key.period)
    && key.issuer.as_ref().is_none_or(|s| s.len() <= 2048)
    && key.account.as_ref().is_none_or(|s| s.len() <= 2048)
    && TotpKey::parse(&key.secret).is_ok_and(|parsed| parsed.secret == key.secret)
}

impl Keys {
  // Entries have immutable UUIDs. Removing one dominates every offline copy,
  // while independent additions survive regardless of device clocks.
  fn merge(&mut self, local: &[StoredEntry], removed: &BTreeSet<String>) -> SyncResult<bool> {
    let mut changed = false;
    for id in removed {
      changed |= self.removed.insert(id.clone());
      changed |= self.entries.remove(id).is_some();
    }
    for entry in local {
      if self.removed.contains(&entry.id) {
        continue;
      }
      if !valid_entry(&entry.id, entry) {
        return Err(invalid());
      }
      match self.entries.get(&entry.id) {
        Some(old) if old != entry => return Err(invalid()),
        Some(_) => (),
        None => {
          self.entries.insert(entry.id.clone(), entry.clone());
          changed = true;
        }
      }
    }
    Ok(changed)
  }
}

impl Envelope {
  fn open(self, state: &Consent, profile: Uuid, key: &[u8; 32]) -> SyncResult<Payload> {
    if self.revision == 0
      || self.revision < state.revision
      || self.sealed.len() > MAX_SEALED.div_ceil(3) * 4
    {
      return Err(invalid());
    }
    let bytes = STANDARD.decode(self.sealed).map_err(|_| invalid())?;
    let plain = sync::encryption::decrypt_bytes(key, &bytes).map_err(|_| invalid())?;
    let value: Payload = serde_json::from_slice(&plain).map_err(|_| invalid())?;
    if value.profile != profile
      || value.owner != state.owner
      || value.revision != self.revision
      || value.keys.removed.iter().any(|id| !valid_id(id))
      || value
        .keys
        .entries
        .iter()
        .any(|(id, e)| !valid_entry(id, e) || value.keys.removed.contains(id))
    {
      return Err(invalid());
    }
    Ok(value)
  }
}

fn seal(payload: &Payload, key: &[u8; 32]) -> SyncResult<String> {
  let raw = serde_json::to_vec(payload).map_err(|_| invalid())?;
  let bytes = sync::encryption::encrypt_bytes(key, &raw).map_err(|_| invalid())?;
  if bytes.len() > MAX_SEALED {
    return Err(SyncError::AuthError(
      "(413) Profile vault is too large".into(),
    ));
  }
  Ok(STANDARD.encode(bytes))
}

async fn still_enabled(id: &str, state: &Consent) -> bool {
  let Ok(p) = profile(id) else {
    return false;
  };
  owner(&p).await == Some(state.owner) && load(id).ok().flatten().as_ref() == Some(state)
}

/// The periodic poll and edits share a lock separate from browser launch. Never expose a
/// decrypted key through the settings command, events, or diagnostic logs.
pub(crate) async fn sync_if_enabled(p: &BrowserProfile) -> SyncResult<()> {
  let id = p.id.to_string();
  let Ok(_lock) = sync::profile_sync_lock(&format!("totp/{id}")).try_lock_owned() else {
    return Ok(());
  };
  let Some(mut state) = load(&id).map_err(SyncError::IoError)?.filter(|s| s.enabled) else {
    return Ok(());
  };
  if owner(p).await != Some(state.owner) {
    return Ok(());
  }
  let url = format!(
    "{}/api/auth/vault/profiles/{id}",
    crate::cloud_auth::CLOUD_API_URL
  );
  let key =
    sync::settings_history::archive_key(p.id, "profile totp").map_err(SyncError::AuthError)?;
  let remote: Option<Envelope> = crate::cloud_api::call(
    Method::GET,
    url.clone(),
    None,
    crate::cloud_auth::ACCOUNT_CODES,
  )
  .await
  .map_err(|e| SyncError::NetworkError(e.to_error_json()))?;
  let mut payload = match remote {
    Some(v) => v.open(&state, p.id, &key)?,
    None if state.revision == 0 => Payload {
      owner: state.owner,
      profile: p.id,
      revision: 0,
      keys: Keys::default(),
    },
    None => return Err(invalid()),
  };
  if !still_enabled(&id, &state).await {
    return Ok(());
  }
  let local = read(&id).map_err(SyncError::IoError)?;
  if payload.keys.merge(&local, &state.removed)? {
    let base = payload.revision;
    payload.revision = base.checked_add(1).ok_or_else(invalid)?;
    let sealed = seal(&payload, &key)?;
    if !still_enabled(&id, &state).await {
      return Ok(());
    }
    let answer: serde_json::Value = crate::cloud_api::call(
      Method::PUT,
      url,
      Some(serde_json::json!({"revision":base,"sealed":sealed})),
      crate::cloud_auth::ACCOUNT_CODES,
    )
    .await
    .map_err(|e| SyncError::NetworkError(e.to_error_json()))?;
    if answer["revision"].as_u64() != Some(payload.revision) {
      return Err(invalid());
    }
  }
  // A local key can be missing after an edit while sync was turned off.
  // After merging immutable IDs, equal sets are enough to skip the write.
  if payload.revision == state.revision
    && payload.keys.removed == state.removed
    && payload.keys.entries.len() == local.len()
    && local
      .iter()
      .all(|e| payload.keys.entries.contains_key(&e.id))
  {
    return Ok(());
  }
  if !still_enabled(&id, &state).await {
    return Ok(());
  }
  let _edit = EDIT.lock().unwrap_or_else(|e| e.into_inner());
  if load(&id).map_err(SyncError::IoError)?.as_ref() != Some(&state)
    || read(&id).map_err(SyncError::IoError)? != local
  {
    // A concurrent edit has queued a fresh pass.
    return Ok(());
  }
  let mut entries = local;
  entries.retain(|e| !payload.keys.removed.contains(&e.id));
  for e in &entries {
    payload.keys.entries.remove(&e.id);
  }
  entries.extend(payload.keys.entries.into_values());
  write(&id, &entries).map_err(SyncError::IoError)?;
  state.revision = payload.revision;
  state.removed = payload.keys.removed;
  save(&id, &state).map_err(SyncError::IoError)?;
  let _ = crate::events::emit("profile-totp-changed", id);
  Ok(())
}

// The browser revision can stay unchanged while keys change on another device.
pub(crate) async fn refresh_enabled(uuid: Uuid) {
  let id = uuid.to_string();
  if !load(&id).ok().flatten().is_some_and(|s| s.enabled) {
    return;
  }
  if let Ok(p) = profile(&id) {
    if sync_if_enabled(&p).await.is_err() {
      queue(&id);
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn entry(label: &str) -> StoredEntry {
    StoredEntry {
      id: Uuid::new_v4().to_string(),
      label: label.to_string(),
      key: TotpKey::parse("JBSWY3DPEHPK3PXP").unwrap(),
    }
  }

  fn first() -> Consent {
    Consent {
      owner: Uuid::new_v4(),
      enabled: true,
      revision: 0,
      removed: BTreeSet::new(),
    }
  }

  #[test]
  fn merges_independent_changes_without_resurrecting_deleted_keys() {
    let a = entry("a");
    let b = entry("b");
    let mut keys = Keys::default();
    let empty = BTreeSet::new();
    assert!(keys.merge(std::slice::from_ref(&a), &empty).unwrap());
    assert!(keys.merge(std::slice::from_ref(&b), &empty).unwrap());
    assert_eq!(keys.entries.len(), 2);
    assert!(keys.merge(&[], &BTreeSet::from([a.id.clone()])).unwrap());
    assert!(!keys.merge(&[a], &empty).unwrap());
    assert_eq!(keys.entries.len(), 1);
    assert!(keys.entries.contains_key(&b.id));
    let mut switched = b;
    switched.label = "reassigned".into();
    assert!(keys.merge(&[switched], &empty).is_err());
  }

  #[test]
  fn rejects_substitution_replay_tampering_and_invalid_codes() {
    let state = first();
    let profile = Uuid::new_v4();
    let mut payload = Payload {
      owner: state.owner,
      profile,
      revision: 1,
      keys: Keys::default(),
    };
    payload
      .keys
      .merge(&[entry("private label")], &BTreeSet::new())
      .unwrap();
    let key = [47; 32];
    let sealed = seal(&payload, &key).unwrap();
    let raw = STANDARD.decode(&sealed).unwrap();
    assert!(!String::from_utf8_lossy(&raw).contains("private label"));
    let envelope = || Envelope {
      revision: 1,
      sealed: sealed.clone(),
    };
    assert!(envelope().open(&state, profile, &key).unwrap().keys == payload.keys);
    assert!(envelope().open(&first(), profile, &key).is_err());
    assert!(envelope().open(&state, Uuid::new_v4(), &key).is_err());
    assert!(envelope().open(&state, profile, &[48; 32]).is_err());
    let mut later = state.clone();
    later.revision = 2;
    assert!(envelope().open(&later, profile, &key).is_err());
    let mut forged = envelope();
    forged.revision = 2;
    assert!(forged.open(&state, profile, &key).is_err());
    let mut damaged = raw;
    damaged[15] ^= 1;
    assert!(Envelope {
      revision: 1,
      sealed: STANDARD.encode(damaged)
    }
    .open(&state, profile, &key)
    .is_err());
    payload.keys.entries.values_mut().next().unwrap().key.period = 0;
    assert!(Envelope {
      revision: 1,
      sealed: seal(&payload, &key).unwrap()
    }
    .open(&state, profile, &key)
    .is_err());
  }

  #[test]
  fn guest_and_unenrolled_devices_keep_the_legacy_file_private() {
    let dir = tempfile::tempdir().unwrap();
    let _root = crate::app_dirs::set_test_data_dir(dir.path().to_path_buf());
    let id = Uuid::new_v4().to_string();
    let local = entry("synthetic");
    write(&id, std::slice::from_ref(&local)).unwrap();
    assert!(load(&id).unwrap().is_none());
    let path = file_for(&id).unwrap();
    let original = std::fs::read(&path).unwrap();
    let mut state = first();
    save(&id, &state).unwrap();
    assert_eq!(original, std::fs::read(&path).unwrap());
    assert!(state == load(&id).unwrap().unwrap());
    state.removed.insert(local.id);
    save(&id, &state).unwrap();
    assert!(read(&id).unwrap().is_empty());
    super::super::forget_profile(&id);
    assert!(!path.exists() && !path.with_extension("sync").exists());
  }

  #[test]
  fn only_private_encrypted_persistent_profiles_can_enroll() {
    use crate::profile::types::SyncMode;
    let mut p = BrowserProfile::default();
    assert!(!eligible(&p));
    p.sync_mode = SyncMode::Encrypted;
    assert!(eligible(&p));
    p.temporary = true;
    assert!(!eligible(&p));
    p.temporary = false;
    p.ephemeral = true;
    assert!(!eligible(&p));
    p.ephemeral = false;
    p.created_by_id = Some("team".into());
    assert!(!eligible(&p));
  }
}
