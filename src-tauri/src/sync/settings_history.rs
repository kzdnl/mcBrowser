//! Encrypted revision history for portable manager settings. All updates to a
//! local profile go through the manager's metadata lock and atomic write.
use crate::cloud_auth::{ACCOUNT_CODES, CLOUD_API_URL, CLOUD_AUTH};
use crate::profile::{BrowserProfile, ProfileManager};
use reqwest::Method;
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
struct Settings {
  version: u8,
  profile: Uuid,
  name: String,
  tags: Vec<String>,
  note: Option<String>,
  color: Option<String>,
  start_urls: Vec<String>,
}

impl From<&BrowserProfile> for Settings {
  fn from(p: &BrowserProfile) -> Self {
    Self {
      version: 1,
      profile: p.id,
      name: p.name.clone(),
      tags: p.tags.clone(),
      note: p.note.clone(),
      color: p.window_color.clone(),
      start_urls: p.start_urls.clone(),
    }
  }
}

#[derive(Deserialize, Serialize)]
pub struct Revision {
  id: Uuid,
  at: String,
  conflict: bool,
  deleted: bool,
}
#[derive(Deserialize)]
struct Granted {
  fence: i64,
}
#[derive(Deserialize)]
struct Published {
  id: Uuid,
  conflict: bool,
}
#[derive(Deserialize)]
struct Manifest {
  chunks: Vec<String>,
  deleted: bool,
}

fn failed() -> String {
  crate::backend_error("CLOUD_REQUEST_FAILED")
}
pub(super) fn base_url() -> String {
  format!("{CLOUD_API_URL}/api/archives")
}
pub(super) fn root(id: Uuid) -> String {
  format!("{}/profiles/{id}", base_url())
}
fn base_path(id: Uuid) -> std::path::PathBuf {
  // A separate state file never participates in a browser-file upload.
  crate::app_dirs::settings_dir()
    .join("settings-history")
    .join(id.to_string())
}
fn base(id: Uuid) -> Result<Option<Uuid>, String> {
  match std::fs::read_to_string(base_path(id)) {
    Ok(value) => Uuid::parse_str(&value).map(Some).map_err(|_| failed()),
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
    Err(_) => Err(failed()),
  }
}
fn remember(id: Uuid, revision: Uuid) -> Result<(), String> {
  let path = base_path(id);
  std::fs::create_dir_all(path.parent().ok_or_else(failed)?).map_err(|_| failed())?;
  crate::profile::encryption::atomic_write(&path, revision.to_string().as_bytes())
    .map_err(|_| failed())
}
pub(super) async fn api<T: DeserializeOwned>(
  method: Method,
  url: String,
  body: Option<Value>,
) -> Result<T, String> {
  crate::cloud_api::call(method, url, body, ACCOUNT_CODES)
    .await
    .map_err(|e| e.to_error_json())
}
pub(super) async fn check_account() -> Result<(), String> {
  if !super::account_vault::own_account().await {
    return Err(crate::backend_error("CLOUD_NOT_SIGNED_IN"));
  }
  if !super::account_vault::unlocked() {
    return Err(crate::backend_error("NO_E2E_PASSWORD_SET"));
  }
  Ok(())
}
fn key(id: Uuid) -> Result<[u8; 32], String> {
  archive_key(id, "settings")
}
pub(super) fn archive_key(id: Uuid, purpose: &str) -> Result<[u8; 32], String> {
  use base64::{engine::general_purpose::STANDARD, Engine};
  use ring::hmac;
  let local = super::encryption::load_e2e_password()?.ok_or_else(failed)?;
  let raw = STANDARD.decode(local).map_err(|_| failed())?;
  if raw.len() != 32 {
    return Err(failed());
  }
  let tag = hmac::sign(
    &hmac::Key::new(hmac::HMAC_SHA256, &raw),
    format!("mcBrowser {purpose} v1/{id}").as_bytes(),
  );
  tag.as_ref().try_into().map_err(|_| failed())
}
pub(super) fn digest(data: &[u8]) -> String {
  use sha2::{Digest, Sha256};
  Sha256::digest(data)
    .iter()
    .map(|b| format!("{b:02x}"))
    .collect()
}
fn profile(id: Uuid) -> Result<BrowserProfile, String> {
  let profile = ProfileManager::instance()
    .lookup_profile(&id)
    .map_err(|_| failed())?
    .ok_or_else(|| crate::backend_error("PROFILE_NOT_FOUND"))?;
  if profile.ephemeral || profile.temporary {
    return Err(crate::backend_error("SYNC_EPHEMERAL_PROFILE"));
  }
  Ok(profile)
}
pub(super) async fn chunk(hash: &str, upload: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
  if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
    return Err(failed());
  }
  let url = format!("{}/chunks/{hash}", base_url());
  let response = CLOUD_AUTH
    .authorized_request(|client, token| {
      let request = if let Some(bytes) = &upload {
        client.put(&url).body(bytes.clone())
      } else {
        client.get(&url)
      };
      // A 4 MiB block can take longer than the ordinary JSON request timeout.
      request
        .timeout(std::time::Duration::from_secs(90))
        .bearer_auth(token)
    })
    .await
    .map_err(|_| failed())?;
  if !response.status().is_success() {
    return Err(failed());
  }
  let mut response = response;
  let mut data = Vec::new();
  while let Some(bytes) = response.chunk().await.map_err(|_| failed())? {
    if data.len() + bytes.len() > 4 * 1024 * 1024 + 28 {
      return Err(failed());
    }
    data.extend_from_slice(&bytes);
  }
  if upload.is_none() && digest(&data) != hash {
    return Err(failed());
  }
  Ok(data)
}

#[tauri::command]
pub async fn cloud_settings_history(profile_id: Uuid) -> Result<Vec<Revision>, String> {
  check_account().await?;
  api(Method::GET, format!("{}/revisions", root(profile_id)), None).await
}

#[tauri::command]
pub async fn cloud_save_settings_revision(profile_id: Uuid) -> Result<bool, String> {
  check_account().await?;
  let record = Settings::from(&profile(profile_id)?);
  save_record(profile_id, &record).await
}

async fn save_record(profile_id: Uuid, record: &Settings) -> Result<bool, String> {
  let ciphertext = super::encryption::encrypt_bytes(
    &key(profile_id)?,
    &serde_json::to_vec(record).map_err(|_| failed())?,
  )?;
  let hash = digest(&ciphertext);
  chunk(&hash, Some(ciphertext)).await?;
  let expected = base(profile_id)?;
  let url = root(profile_id);
  let grant: Granted = api(Method::POST, format!("{url}/lease"), Some(json!({}))).await?;
  let write = api::<Published>(
    Method::POST,
    format!("{url}/revisions"),
    Some(json!({
      "id":Uuid::new_v4(),"base":expected,"fence":grant.fence,"deleted":false,"chunks":[hash]
    })),
  )
  .await;
  let _: Result<(), String> = api(
    Method::DELETE,
    format!("{url}/lease"),
    Some(json!({"fence":grant.fence})),
  )
  .await;
  let result = write?;
  if !result.conflict {
    remember(profile_id, result.id)?;
  }
  Ok(result.conflict)
}

#[tauri::command]
pub async fn cloud_restore_settings_revision(
  profile_id: Uuid,
  revision_id: Uuid,
) -> Result<(), String> {
  check_account().await?;
  let before = profile(profile_id)?;
  let manifest: Manifest = api(
    Method::GET,
    format!("{}/revisions/{revision_id}", root(profile_id)),
    None,
  )
  .await?;
  let [hash] = manifest.chunks.as_slice() else {
    return Err(failed());
  };
  if manifest.deleted {
    return Err(failed());
  }
  let bytes = chunk(hash, None).await?;
  let plain = super::encryption::decrypt_bytes(&key(profile_id)?, &bytes).map_err(|_| failed())?;
  let record: Settings = serde_json::from_slice(&plain).map_err(|_| failed())?;
  if record.profile != profile_id || record.version != 1 {
    return Err(failed());
  }
  // Preserve all other profile fields, including runtime and device-specific settings.
  let current = Settings::from(&before);
  if current != record {
    save_record(profile_id, &current).await?;
  }
  let mut after = before.clone();
  after.name = record.name;
  after.tags = record.tags;
  after.note = record.note;
  after.window_color = record.color;
  after.start_urls = record.start_urls;
  after.updated_at = Some(crate::proxy_manager::now_secs());
  if !ProfileManager::instance()
    .save_profile_unchanged(&before, &after)
    .map_err(|_| failed())?
  {
    return Err(failed());
  }
  remember(profile_id, revision_id)?;
  let _ = crate::events::emit("profiles-changed", ());
  Ok(())
}
