//! Versioned browser snapshots on the account service. The browser only sees
//! complete generations. The final encrypted index authenticates block order,
//! file sizes, paths, metadata and the revision to which they belong.
use super::engine::{
  checkpoint_sqlite_wal_files, mark_profile_synced, register_sync_cancel, SyncCancelGuard,
  SyncProgressTracker,
};
use super::manifest::{files_digest, generate_manifest, HashCache, SyncManifest};
use super::settings_history::{api, archive_key, base_url, check_account, chunk, digest, root};
use super::{encryption, profile_file, profile_sync_lock, SyncError, SyncResult};
use crate::profile::{download, BrowserProfile, ProfileManager};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use uuid::Uuid;

const BLOCK: usize = 4 * 1024 * 1024;
const MAX_BLOCKS: usize = 16384;

fn invalid() -> SyncError {
  SyncError::InvalidData("Incomplete or mismatched encrypted profile revision".into())
}
fn disk(e: impl std::fmt::Display) -> SyncError {
  SyncError::IoError(e.to_string())
}
fn cancelled(flag: &AtomicBool) -> SyncResult<()> {
  if flag.load(Ordering::Relaxed) {
    return Err(SyncError::Cancelled);
  }
  Ok(())
}

// Settings history already uses the profile's UUIDv4. UUIDv8 reserves a
// separate, reversible stream for its directory without changing existing IDs.
fn stream(id: Uuid) -> SyncResult<Uuid> {
  if id.get_version_num() != 4 {
    return Err(invalid());
  }
  let mut raw = id.into_bytes();
  raw[6] = 0x80 | (raw[6] & 15);
  Ok(Uuid::from_bytes(raw))
}
fn original(id: Uuid) -> Option<Uuid> {
  if id.get_version_num() != 8 {
    return None;
  }
  let mut raw = id.into_bytes();
  raw[6] = 0x40 | (raw[6] & 15);
  Some(Uuid::from_bytes(raw))
}

#[derive(Deserialize)]
pub(super) struct Head {
  pub profile: Uuid,
  pub head: Uuid,
  pub deleted: bool,
}
pub(super) async fn catalog() -> SyncResult<Vec<Head>> {
  check_account().await.map_err(SyncError::AuthError)?;
  let heads: Vec<Head> = api(Method::GET, format!("{}/profiles", base_url()), None)
    .await
    .map_err(SyncError::NetworkError)?;
  Ok(
    heads
      .into_iter()
      .filter_map(|mut row| {
        row.profile = original(row.profile)?;
        Some(row)
      })
      .collect(),
  )
}

#[derive(Deserialize)]
struct Granted {
  fence: i64,
  head: Option<Uuid>,
}
#[derive(Deserialize)]
struct Published {
  id: Uuid,
  conflict: bool,
}
#[derive(Deserialize)]
struct Revision {
  id: Uuid,
  chunks: Vec<String>,
  deleted: bool,
}
#[derive(Serialize, Deserialize)]
struct Index {
  format: u8,
  revision: Uuid,
  profile: BrowserProfile,
  manifest: SyncManifest,
  blocks: Vec<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct State {
  base: Option<Uuid>,
  fingerprint: String,
  // Local plaintext block hashes are never sent to the server.
  blocks: std::collections::HashMap<String, String>,
  conflict: bool,
}
fn state_file(id: Uuid) -> PathBuf {
  crate::app_dirs::settings_dir()
    .join("browser-revisions")
    .join(id.to_string())
}
fn read_state(id: Uuid) -> SyncResult<State> {
  match fs::read(state_file(id)) {
    Ok(raw) => serde_json::from_slice(&raw).map_err(|_| invalid()),
    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(State::default()),
    Err(e) => Err(disk(e)),
  }
}
fn remember(id: Uuid, state: &State) -> SyncResult<()> {
  let path = state_file(id);
  fs::create_dir_all(path.parent().unwrap()).map_err(disk)?;
  crate::profile::encryption::atomic_write(
    &path,
    &serde_json::to_vec(state).map_err(|_| invalid())?,
  )
  .map_err(disk)
}
fn portable(profile: &BrowserProfile) -> BrowserProfile {
  let mut copy = profile.clone();
  copy.process_id = None;
  copy.last_launch = None;
  copy.last_sync = None;
  copy
}
fn fingerprint(profile: &BrowserProfile, files: &SyncManifest) -> SyncResult<String> {
  Ok(digest(
    &serde_json::to_vec(&(portable(profile), files_digest(files))).map_err(|_| invalid())?,
  ))
}

fn valid_path(path: &str) -> bool {
  path.starts_with("profile/")
    && !path.contains(['\\', ':', '\0'])
    && path.split('/').all(|part| !matches!(part, "" | "." | ".."))
}
fn validate(index: &Index, id: Uuid, revision: Uuid, blocks: &[String]) -> SyncResult<u64> {
  let profile = &index.profile;
  let manifest = &index.manifest;
  if index.format != 1
    || index.revision != revision
    || profile.id != id
    || profile.ephemeral
    || profile.temporary
    || profile.process_id.is_some()
    || profile.created_by_id.is_some()
    || !profile.is_encrypted_sync()
    || manifest.profile_id != id.to_string()
    || !manifest.encrypted
    || manifest.version != 1
    || index.blocks != blocks
    || blocks.len() >= MAX_BLOCKS
    || manifest.files.windows(2).any(|p| p[0].path >= p[1].path)
  {
    return Err(invalid());
  }
  let mut size = 0u64;
  for file in &manifest.files {
    if !valid_path(&file.path) || file.hash.len() != 64 {
      return Err(invalid());
    }
    size = size.checked_add(file.size).ok_or_else(invalid)?;
  }
  if size.div_ceil(BLOCK as u64) != blocks.len() as u64 {
    return Err(invalid());
  }
  Ok(size)
}

fn closed(profile: &BrowserProfile) -> SyncResult<()> {
  crate::profile::clear_on_close::ensure_finished(profile).map_err(SyncError::IoError)?;
  if profile.ephemeral || profile.temporary || !profile.is_encrypted_sync() {
    return Err(invalid());
  }
  if profile.process_id.is_some()
    || (crate::native_browser::supports(&profile.browser)
      && crate::native_browser::running(profile).is_some())
    || (profile.password_protected
      && crate::ephemeral_dirs::get_ephemeral_dir(&profile.id.to_string()).is_some())
  {
    return Err(SyncError::ConflictError("Profile still in use".into()));
  }
  Ok(())
}

fn manifest(id: Uuid, dir: &Path) -> SyncResult<SyncManifest> {
  checkpoint_sqlite_wal_files(dir)?;
  // Avoid accepting a same-size SQLite change hidden by a coarse file timestamp.
  let mut m = generate_manifest(&id.to_string(), dir, &mut HashCache::default())?;
  m.files
    .retain(|entry| entry.path.starts_with("profile/") && entry.path != "profile/os_crypt_key");
  m.encrypted = true;
  Ok(m)
}

async fn block_upload(key: &[u8; 32], plain: &[u8]) -> SyncResult<String> {
  if plain.len() > BLOCK {
    return Err(invalid());
  }
  let bytes = encryption::encrypt_bytes(key, plain).map_err(SyncError::InvalidData)?;
  let hash = digest(&bytes);
  chunk(&hash, Some(bytes))
    .await
    .map_err(SyncError::NetworkError)?;
  Ok(hash)
}
async fn block_download(key: &[u8; 32], hash: &str) -> SyncResult<Vec<u8>> {
  let data = chunk(hash, None).await.map_err(SyncError::NetworkError)?;
  encryption::decrypt_bytes(key, &data).map_err(SyncError::InvalidData)
}

async fn fetch(id: Uuid, revision: Uuid) -> SyncResult<Option<Index>> {
  let record: Revision = api(
    Method::GET,
    format!("{}/revisions/{revision}", root(stream(id)?)),
    None,
  )
  .await
  .map_err(SyncError::NetworkError)?;
  if record.id != revision || record.chunks.len() > MAX_BLOCKS {
    return Err(invalid());
  }
  if record.deleted && record.chunks.is_empty() {
    return Ok(None);
  }
  let (hash, blocks) = record.chunks.split_last().ok_or_else(invalid)?;
  let key = archive_key(id, "browser index").map_err(SyncError::AuthError)?;
  let index: Index =
    serde_json::from_slice(&block_download(&key, hash).await?).map_err(|_| invalid())?;
  validate(&index, id, revision, blocks)?;
  Ok(Some(index))
}

// Hold the server fence across the whole transfer, including long uploads.
async fn with_lease<T, F: std::future::Future<Output = SyncResult<T>> + Send>(
  id: Uuid,
  work: impl FnOnce(i64, Option<Uuid>) -> F + Send,
) -> SyncResult<T> {
  let url = format!("{}/lease", root(stream(id)?));
  let grant: Granted = api(Method::POST, url.clone(), Some(json!({})))
    .await
    .map_err(SyncError::NetworkError)?;
  let renew = json!({"fence":grant.fence});
  let endpoint = url.clone();
  let body = renew.clone();
  let fence = grant.fence;
  let result = maintain_lease(
    work(fence, grant.head),
    std::time::Duration::from_secs(40),
    move || {
      let request = api::<Granted>(Method::POST, endpoint.clone(), Some(body.clone()));
      async move { matches!(request.await, Ok(g) if g.fence == fence) }
    },
  )
  .await;
  let _: Result<(), String> = api(Method::DELETE, url, Some(renew)).await;
  result
}

// Hashing a large profile or flushing SQLite can occupy the transfer's worker
// longer than the lease. Renew independently, even during synchronous disk I/O.
async fn maintain_lease<T, F: std::future::Future<Output = bool> + Send>(
  transfer: impl std::future::Future<Output = SyncResult<T>>,
  period: std::time::Duration,
  heartbeat: impl Fn() -> F + Send + 'static,
) -> SyncResult<T> {
  let (stop, mut stopped) = tokio::sync::oneshot::channel();
  let mut renewal = tokio::spawn(async move {
    loop {
      tokio::select! {
        biased;
        _ = &mut stopped => return,
        _ = tokio::time::sleep(period) => {}
      }
      if !heartbeat().await {
        return;
      }
    }
  });
  tokio::select! {
    result = transfer => {
      // Let an in-flight credential refresh finish before releasing the lease.
      let _ = stop.send(());
      let _ = renewal.await;
      result
    },
    _ = &mut renewal => Err(SyncError::ConflictError("Profile lease expired".into())),
  }
}

async fn commit(
  id: Uuid,
  revision: Uuid,
  base: Option<Uuid>,
  fence: i64,
  chunks: &[String],
) -> SyncResult<bool> {
  let published: Published = api(
    Method::POST,
    format!("{}/revisions", root(stream(id)?)),
    Some(
      json!({"id":revision,"base":base,"fence":fence,"deleted":chunks.is_empty(),"chunks":chunks}),
    ),
  )
  .await
  .map_err(SyncError::NetworkError)?;
  if published.id != revision {
    return Err(invalid());
  }
  Ok(published.conflict)
}

fn tracker(index: &Index, phase: &str) -> SyncProgressTracker {
  SyncProgressTracker::new(
    index.profile.id.to_string(),
    index.profile.name.clone(),
    phase,
    index.manifest.files.len() as u64,
    index.manifest.files.iter().map(|f| f.size).sum(),
  )
}

async fn upload(
  profile: &BrowserProfile,
  files: SyncManifest,
  imported: Option<&Path>,
  state: &State,
  fence: i64,
  flag: &AtomicBool,
) -> SyncResult<State> {
  let id = profile.id;
  let local = crate::app_dirs::profiles_dir().join(id.to_string());
  let dir = imported.unwrap_or(&local);
  let key = archive_key(id, "browser data").map_err(SyncError::AuthError)?;
  let mut index = Index {
    format: 1,
    revision: Uuid::new_v4(),
    profile: portable(profile),
    manifest: files,
    blocks: vec![],
  };
  let progress = tracker(&index, "uploading");
  let mut buffer = Vec::with_capacity(BLOCK);
  let mut reuse = std::collections::HashMap::new();
  for file in &index.manifest.files {
    cancelled(flag)?;
    if !valid_path(&file.path) {
      return Err(invalid());
    }
    let mut source = fs::File::open(profile_file(dir, &file.path)?).map_err(disk)?;
    let mut checksum = blake3::Hasher::new();
    let mut remaining = file.size;
    while remaining > 0 {
      cancelled(flag)?;
      let start = buffer.len();
      let count = remaining.min((BLOCK - start) as u64) as usize;
      buffer.resize(start + count, 0);
      source.read_exact(&mut buffer[start..]).map_err(disk)?;
      checksum.update(&buffer[start..]);
      remaining -= count as u64;
      if buffer.len() == BLOCK {
        let local = blake3::hash(&buffer).to_hex().to_string();
        let hash = match state.blocks.get(&local) {
          Some(hash) => hash.clone(),
          None => block_upload(&key, &buffer).await?,
        };
        reuse.insert(local, hash.clone());
        index.blocks.push(hash);
        if index.blocks.len() >= MAX_BLOCKS {
          return Err(invalid());
        }
        buffer.clear();
      }
    }
    if source.read(&mut [0]).map_err(disk)? != 0
      || checksum.finalize().to_hex().as_str() != file.hash
    {
      return Err(SyncError::ConflictError(
        "Profile changed while uploading".into(),
      ));
    }
    progress.record_success(file.size);
  }
  if !buffer.is_empty() {
    let local = blake3::hash(&buffer).to_hex().to_string();
    let hash = match state.blocks.get(&local) {
      Some(hash) => hash.clone(),
      None => block_upload(&key, &buffer).await?,
    };
    reuse.insert(local, hash.clone());
    index.blocks.push(hash);
  }
  validate(&index, id, index.revision, &index.blocks)?;
  let key = archive_key(id, "browser index").map_err(SyncError::AuthError)?;
  let signature = block_upload(&key, &serde_json::to_vec(&index).map_err(|_| invalid())?).await?;
  let mut chunks = index.blocks;
  chunks.push(signature);
  cancelled(flag)?;
  let expected = fingerprint(profile, &index.manifest)?;
  if imported.is_none() {
    let current = ProfileManager::instance()
      .lookup_profile(&id)
      .map_err(disk)?
      .ok_or_else(invalid)?;
    closed(&current)?;
    if fingerprint(&current, &manifest(id, dir)?)? != expected {
      return Err(SyncError::ConflictError(
        "Profile changed before publication".into(),
      ));
    }
  }
  cancelled(flag)?;
  let conflict = commit(id, index.revision, state.base, fence, &chunks).await?;
  progress.emit_final();
  Ok(State {
    base: if conflict {
      state.base
    } else {
      Some(index.revision)
    },
    fingerprint: expected,
    blocks: reuse,
    conflict,
  })
}

async fn restore(
  index: &Index,
  before: Option<&BrowserProfile>,
  expected: Option<&str>,
  promote: Option<(i64, Option<Uuid>)>,
  flag: &AtomicBool,
) -> SyncResult<()> {
  let id = index.profile.id;
  crate::profile::clear_on_close::ensure_finished(&index.profile).map_err(SyncError::IoError)?;
  let profiles = crate::app_dirs::profiles_dir();
  let dir = profiles.join(id.to_string());
  let stage = download::stage(&profiles).map_err(disk)?;
  let mut after = index.profile.clone();
  after.last_launch = before.and_then(|p| p.last_launch);
  after.last_sync = Some(super::conflicts::synced_at(after.updated_at));
  let mut state = State {
    base: Some(index.revision),
    fingerprint: fingerprint(&after, &index.manifest)?,
    ..Default::default()
  };
  if !after.is_cross_os() {
    let key = archive_key(id, "browser data").map_err(SyncError::AuthError)?;
    let progress = tracker(index, "downloading");
    let mut blocks = index.blocks.iter().peekable();
    let mut bytes = io::Cursor::new(Vec::new());
    fs::create_dir(stage.path().join("profile")).map_err(disk)?;
    for file in &index.manifest.files {
      cancelled(flag)?;
      let path = profile_file(stage.path(), &file.path)?;
      fs::create_dir_all(path.parent().ok_or_else(invalid)?).map_err(disk)?;
      let mut target = fs::File::create_new(path).map_err(disk)?;
      let mut remaining = file.size;
      let mut checksum = blake3::Hasher::new();
      while remaining > 0 {
        cancelled(flag)?;
        if bytes.position() == bytes.get_ref().len() as u64 {
          let hash = blocks.next().ok_or_else(invalid)?;
          let plain = block_download(&key, hash).await?;
          if plain.is_empty() || (blocks.peek().is_some() && plain.len() != BLOCK) {
            return Err(invalid());
          }
          state
            .blocks
            .insert(blake3::hash(&plain).to_hex().to_string(), hash.clone());
          bytes = io::Cursor::new(plain);
        }
        let start = bytes.position() as usize;
        let count = remaining.min((bytes.get_ref().len() - start) as u64) as usize;
        let slice = &bytes.get_ref()[start..start + count];
        target.write_all(slice).map_err(disk)?;
        checksum.update(slice);
        remaining -= count as u64;
        bytes.set_position((start + count) as u64);
      }
      if checksum.finalize().to_hex().as_str() != file.hash {
        return Err(invalid());
      }
      target.sync_all().map_err(disk)?;
      progress.record_success(file.size);
    }
    if bytes.position() != bytes.get_ref().len() as u64
      || blocks.next().is_some()
      || files_digest(&manifest(id, stage.path())?) != files_digest(&index.manifest)
    {
      return Err(invalid());
    }
    progress.emit_final();
  }
  cancelled(flag)?;
  if let Some(old) = before {
    closed(old)?;
    if old.browser != after.browser || old.is_cross_os() != after.is_cross_os() {
      return Err(invalid());
    }
    if expected != Some(&fingerprint(old, &manifest(id, &dir)?)?) {
      return Err(SyncError::ConflictError(
        "Profile changed while downloading".into(),
      ));
    }
    if after.is_cross_os() && dir.join("profile").exists() {
      return Err(SyncError::ConflictError(
        "This device has a local profile for another operating system".into(),
      ));
    }
  }
  crate::profile::origin::record_in(stage.path(), crate::profile::origin::Origin::SyncedDown);
  cancelled(flag)?;
  check_account().await.map_err(SyncError::AuthError)?;
  if let Some((fence, head)) = promote {
    let mut copy = Index {
      format: index.format,
      profile: index.profile.clone(),
      manifest: index.manifest.clone(),
      revision: Uuid::new_v4(),
      blocks: index.blocks.clone(),
    };
    let key = archive_key(id, "browser index").map_err(SyncError::AuthError)?;
    let hash = block_upload(&key, &serde_json::to_vec(&copy).map_err(|_| invalid())?).await?;
    copy.blocks.push(hash);
    if commit(id, copy.revision, head, fence, &copy.blocks).await? {
      return Err(conflict(&after));
    }
    state.base = Some(copy.revision);
  }
  download::install(&profiles, stage, before, &after).map_err(disk)?;
  remember(id, &state)?;
  let _ = crate::events::emit("profiles-changed", ());
  Ok(())
}

#[derive(PartialEq, Debug)]
enum Direction {
  Current,
  Upload,
  Download,
  Conflict,
}
fn direction(state: &State, head: Option<Uuid>, local: &str, remote: Option<&str>) -> Direction {
  if Some(local) == remote {
    return Direction::Current;
  }
  if state.conflict && state.fingerprint == local {
    return Direction::Conflict;
  }
  if state.base == head {
    return Direction::Upload;
  }
  if state.fingerprint == local && head.is_some() {
    return Direction::Download;
  }
  // Publishing against our last known base forks a conflicting version
  // server-side. Never rebase local databases just because their mtime is newer.
  Direction::Upload
}

fn conflict(profile: &BrowserProfile) -> SyncError {
  let _ = crate::events::emit(
    "sync-conflict",
    json!({
      "entity":"profile", "id":profile.id, "name":profile.name, "kept":"both",
      "at":crate::proxy_manager::now_secs()
    }),
  );
  SyncError::ConflictError("Both profile revisions retained".into())
}

// Import a previous release's encrypted manifest without ever editing its source.
// A divergent local copy will become a separate revision, never a file-wise merge.
async fn migrate(
  engine: &super::SyncEngine,
  app: &tauri::AppHandle,
  id: Uuid,
  local: &SyncManifest,
  fence: i64,
  flag: &std::sync::Arc<AtomicBool>,
) -> SyncResult<Option<State>> {
  let manifest_key = format!("profiles/{id}/manifest.json");
  if engine
    .client
    .stat(&format!("tombstones/profiles/{id}.json"))
    .await?
    .exists
  {
    return Err(SyncError::ConflictError(
      "Profile deleted on another device".into(),
    ));
  }
  if !engine.client.stat(&manifest_key).await?.exists {
    return Ok(None);
  }
  let profile = engine
    .download_profile_metadata(&format!("profiles/{id}/metadata.json"))
    .await?;
  if profile.id != id
    || profile.ephemeral
    || profile.temporary
    || profile.is_cross_os()
    || !profile.is_encrypted_sync()
  {
    return Err(invalid());
  }
  let key = engine.profile_encryption_key(&profile)?;
  let mut old = engine
    .download_manifest(&manifest_key, key.as_ref())
    .await?
    .ok_or_else(invalid)?;
  old
    .files
    .retain(|entry| entry.path != "profile/os_crypt_key");
  if old.profile_id != id.to_string() || old.files.iter().any(|f| !valid_path(&f.path)) {
    return Err(invalid());
  }
  let profiles = crate::app_dirs::profiles_dir();
  let dir = profiles.join(id.to_string());
  let difference = super::manifest::changed_since_sync(&dir, local, &old);
  let temp = download::stage(&profiles).map_err(disk)?;
  engine
    .download_profile_files(
      app,
      &id.to_string(),
      &profile.name,
      temp.path(),
      &old.files,
      key.as_ref(),
      "",
      flag,
    )
    .await?;
  let verified = manifest(id, temp.path())?;
  if files_digest(&verified) != files_digest(&old) {
    return Err(invalid());
  }
  let mut state = upload(
    &profile,
    verified,
    Some(temp.path()),
    &State::default(),
    fence,
    flag,
  )
  .await?;
  if state.conflict {
    return Err(conflict(&profile));
  }
  if matches!(
    difference,
    super::manifest::Changed::Both | super::manifest::Changed::Unknown
  ) && files_digest(local) != files_digest(&old)
    && !local.files.is_empty()
  {
    state.base = None;
  }
  Ok(Some(state))
}

fn move_to_trash(profile: &BrowserProfile) -> SyncResult<()> {
  let _lock = crate::profile::trash::mutation_lock();
  let current = ProfileManager::instance()
    .lookup_profile(&profile.id)
    .map_err(disk)?
    .ok_or_else(invalid)?;
  closed(&current)?;
  if serde_json::to_value(profile).ok() != serde_json::to_value(&current).ok() {
    return Err(invalid());
  }
  crate::profile::trash::trash_profile(
    &crate::app_dirs::profiles_dir(),
    &crate::profile::trash::trash_dir(),
    profile,
    crate::proxy_manager::now_secs(),
    crate::profile::trash::retention_days(),
  )
  .map_err(disk)?;
  crate::profile::encryption::drop_cached_key(&profile.id);
  let _ = crate::events::emit_empty("profiles-changed");
  let _ = crate::events::emit_empty("trash-changed");
  Ok(())
}

/// Called with the profile sync lock held. The same lock gates a native launch.
pub(super) async fn sync(
  engine: &super::SyncEngine,
  app: &tauri::AppHandle,
  profile: &BrowserProfile,
) -> SyncResult<()> {
  check_account().await.map_err(SyncError::AuthError)?;
  closed(profile)?;
  let id = profile.id;
  let dir = crate::app_dirs::profiles_dir().join(id.to_string());
  let flag = register_sync_cancel(&id.to_string());
  let _cancel = SyncCancelGuard(id.to_string());
  let local = tokio::task::spawn_blocking(move || manifest(id, &dir))
    .await
    .map_err(disk)??;
  let local_hash = fingerprint(profile, &local)?;
  let mut state = read_state(id)?;
  with_lease(id, |fence, mut head| async move {
    let mut migrating = false;
    if head.is_none() {
      if state.base.is_some() {
        return Err(invalid());
      }
      if let Some(adopted) = migrate(engine, app, id, &local, fence, &flag).await? {
        head = adopted.base;
        state = adopted;
        if head.is_none() {
          state = upload(profile, local, None, &state, fence, &flag).await?;
          remember(id, &state)?;
          return Err(conflict(profile));
        }
        migrating = true;
      }
    }
    if head.is_some() && state.base == head && state.fingerprint == local_hash && !state.conflict {
      remember(id, &state)?;
      if profile.last_sync.is_none() {
        mark_profile_synced(profile)?;
      }
      return Ok(());
    }
    let previous = match head {
      Some(revision) => fetch(id, revision).await?,
      None => None,
    };
    let remote = previous
      .as_ref()
      .map(|idx| fingerprint(&idx.profile, &idx.manifest))
      .transpose()?;
    let mut plan = direction(&state, head, &local_hash, remote.as_deref());
    if let Some(idx) = previous.as_ref() {
      if (migrating
        && local.files.is_empty()
        && !idx.manifest.files.is_empty()
        && profile.updated_at.unwrap_or_default() <= idx.profile.updated_at.unwrap_or_default())
        || (migrating
          && super::manifest::changed_since_sync(
            &crate::app_dirs::profiles_dir().join(id.to_string()),
            &local,
            &idx.manifest,
          ) == super::manifest::Changed::Remote)
      {
        plan = Direction::Download;
      }
      if migrating
        && files_digest(&local) == files_digest(&idx.manifest)
        && profile.updated_at.unwrap_or_default() < idx.profile.updated_at.unwrap_or_default()
      {
        plan = Direction::Download;
      }
    }
    match plan {
      Direction::Current => {
        if state.base != head {
          state.blocks.clear();
        }
        state.base = head;
        state.fingerprint = local_hash;
        state.conflict = false;
      }
      Direction::Conflict => return Err(conflict(profile)),
      Direction::Download => {
        if let Some(idx) = previous {
          return restore(&idx, Some(profile), Some(&local_hash), None, &flag).await;
        }
        return move_to_trash(profile);
      }
      Direction::Upload => {
        state = upload(profile, local, None, &state, fence, &flag).await?;
      }
    }
    remember(id, &state)?;
    if state.conflict {
      return Err(conflict(profile));
    }
    mark_profile_synced(profile)?;
    let _ = crate::events::emit_empty("profiles-changed");
    Ok(())
  })
  .await
}

async fn discover_one(row: &Head) -> SyncResult<bool> {
  let id = row.profile;
  let pid = id.to_string();
  let Ok(_lock) = profile_sync_lock(&pid).try_lock_owned() else {
    return Ok(false);
  };
  if super::pending_deletes::list()
    .iter()
    .any(|p| p.profile_id == pid)
  {
    return Ok(false);
  }
  if let Some(profile) = ProfileManager::instance()
    .lookup_profile(&id)
    .map_err(disk)?
  {
    if !profile.is_encrypted_sync() || profile.created_by_id.is_some() {
      return Ok(false);
    }
    let state = read_state(id)?;
    if state.base != Some(row.head) && !state.conflict {
      if let Some(scheduler) = super::get_global_scheduler() {
        scheduler.queue_profile_sync(pid).await;
      }
    }
    return Ok(false);
  }
  if row.deleted || crate::profile::trash::trash_dir().join(&pid).exists() {
    return Ok(false);
  }
  let index = fetch(id, row.head).await?.ok_or_else(invalid)?;
  let flag = register_sync_cancel(&pid);
  let _cancel = SyncCancelGuard(pid);
  restore(&index, None, None, None, &flag).await?;
  Ok(true)
}

pub(super) async fn discover(rows: &[Head]) -> SyncResult<Vec<String>> {
  let mut downloaded = Vec::new();
  for row in rows {
    check_account().await.map_err(SyncError::AuthError)?;
    match discover_one(row).await {
      Ok(true) => downloaded.push(row.profile.to_string()),
      Ok(false) => {}
      Err(SyncError::AuthError(e)) => return Err(SyncError::AuthError(e)),
      Err(error) => {
        super::scheduler::log_sync_failure("revision", &row.profile.to_string(), &error)
      }
    }
  }
  Ok(downloaded)
}

// On the other OS only the catalog entry can change. Never turn its absent
// local browser directory into a new, empty cloud generation.
pub(super) async fn refresh_catalog_entry(profile: &BrowserProfile) -> SyncResult<bool> {
  check_account().await.map_err(SyncError::AuthError)?;
  closed(profile)?;
  let id = profile.id;
  let Some(row) = catalog().await?.into_iter().find(|r| r.profile == id) else {
    return Ok(false);
  };
  let state = read_state(id)?;
  if state.base == Some(row.head) {
    return Ok(true);
  }
  let local = crate::app_dirs::profiles_dir().join(id.to_string());
  if local.join("profile").try_exists().map_err(disk)?
    || state.conflict
    || profile.updated_at.unwrap_or_default() > profile.last_sync.unwrap_or_default()
  {
    return Err(SyncError::ConflictError(
      "Local copy belongs to a different operating system".into(),
    ));
  }
  let Some(index) = fetch(id, row.head).await? else {
    move_to_trash(profile)?;
    return Ok(true);
  };
  if !index.profile.is_cross_os() || profile.browser != index.profile.browser {
    return Err(invalid());
  }
  let mut after = index.profile;
  after.last_launch = profile.last_launch;
  after.last_sync = Some(super::conflicts::synced_at(after.updated_at));
  if !ProfileManager::instance()
    .save_profile_unchanged(profile, &after)
    .map_err(disk)?
  {
    return Err(invalid());
  }
  remember(
    id,
    &State {
      base: Some(row.head),
      fingerprint: fingerprint(&after, &index.manifest)?,
      ..Default::default()
    },
  )?;
  let _ = crate::events::emit_empty("profiles-changed");
  Ok(true)
}

pub(super) async fn remove(id: Uuid) -> SyncResult<()> {
  let _lock = profile_sync_lock(&id.to_string()).lock_owned().await;
  check_account().await.map_err(SyncError::AuthError)?;
  with_lease(id, |fence, head| async move {
    let state = read_state(id)?;
    if let Some(revision) = head {
      if fetch(id, revision).await?.is_none() {
        return remember(
          id,
          &State {
            base: head,
            ..Default::default()
          },
        );
      }
    }
    if state.base != head {
      return Err(SyncError::ConflictError(
        "Remote profile changed before deletion".into(),
      ));
    }
    let revision = Uuid::new_v4();
    if commit(id, revision, state.base, fence, &[]).await? {
      return Err(invalid());
    }
    remember(
      id,
      &State {
        base: Some(revision),
        ..Default::default()
      },
    )
  })
  .await
}

pub(super) async fn reenable(id: Uuid) -> SyncResult<()> {
  let _lock = profile_sync_lock(&id.to_string()).lock_owned().await;
  if let Some(row) = catalog()
    .await?
    .into_iter()
    .find(|r| r.profile == id && r.deleted)
  {
    // Only an explicit user restore/enable may start a branch from a tombstone.
    remember(
      id,
      &State {
        base: Some(row.head),
        ..Default::default()
      },
    )?;
  }
  Ok(())
}

#[tauri::command]
pub async fn cloud_browser_history(
  profile_id: Uuid,
) -> Result<Option<Vec<super::settings_history::Revision>>, String> {
  if !super::account_vault::own_account().await {
    return Ok(None);
  }
  check_account().await?;
  let url = format!(
    "{}/revisions",
    root(stream(profile_id).map_err(|e| e.to_code_json())?)
  );
  api(Method::GET, url, None).await.map(Some)
}

#[tauri::command]
pub async fn cloud_restore_browser_revision(
  profile_id: Uuid,
  revision_id: Uuid,
) -> Result<(), String> {
  check_account().await?;
  let _lock = profile_sync_lock(&profile_id.to_string())
    .lock_owned()
    .await;
  let profile = ProfileManager::instance()
    .lookup_profile(&profile_id)
    .map_err(|_| crate::backend_error("PROFILE_NOT_FOUND"))?
    .ok_or_else(|| crate::backend_error("PROFILE_NOT_FOUND"))?;
  if profile.is_cross_os() {
    return Err(crate::backend_error("SYNC_CROSS_OS_PROFILE"));
  }
  closed(&profile).map_err(|_| crate::backend_error("PROFILE_RUNNING"))?;
  let flag = register_sync_cancel(&profile_id.to_string());
  let _cancel = SyncCancelGuard(profile_id.to_string());
  with_lease(profile_id, |fence, mut head| async move {
    let selected = fetch(profile_id, revision_id).await?.ok_or_else(invalid)?;
    let dir = crate::app_dirs::profiles_dir().join(profile_id.to_string());
    let local = manifest(profile_id, &dir)?;
    let local_hash = fingerprint(&profile, &local)?;
    let state = read_state(profile_id)?;
    // An unsent local change is a revision too, even if a different device
    // has since advanced the head and this one becomes a conflict.
    if state.fingerprint != local_hash {
      let saved = upload(&profile, local, None, &state, fence, &flag).await?;
      if !saved.conflict {
        head = saved.base;
      }
      remember(profile_id, &saved)?;
    }
    restore(
      &selected,
      Some(&profile),
      Some(&local_hash),
      Some((fence, head)),
      &flag,
    )
    .await
  })
  .await
  .map_err(|e| e.to_code_json())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::profile::types::SyncMode;

  #[tokio::test]
  async fn a_heartbeat_waiting_for_a_token_does_not_suspend_its_owner() {
    use std::time::Duration;
    let refresh = std::sync::Arc::new(tokio::sync::Mutex::new(()));
    let guard = refresh.clone().lock_owned().await;
    let started = std::sync::Arc::new(tokio::sync::Notify::new());
    let signalled = started.clone();
    let transfer = async {
      signalled.notified().await;
      drop(guard);
      Ok(42)
    };
    let work = maintain_lease(transfer, Duration::from_millis(1), move || {
      started.notify_one();
      let refresh = refresh.clone();
      async move {
        let _guard = refresh.lock().await;
        true
      }
    });
    let result = tokio::time::timeout(Duration::from_secs(3), work)
      .await
      .unwrap();
    assert_eq!(result.unwrap(), 42);
    let expired = maintain_lease(
      std::future::pending::<SyncResult<()>>(),
      Duration::ZERO,
      || async { false },
    )
    .await;
    assert!(matches!(expired, Err(SyncError::ConflictError(_))));
  }

  #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
  async fn a_blocked_file_scan_does_not_suspend_lease_renewal() {
    use std::time::Duration;
    let (observed, beats) = std::sync::mpsc::channel();
    let scan = async {
      // Deliberately do not yield between heartbeats, like a synchronous file walk.
      for _ in 0..2 {
        beats.recv_timeout(Duration::from_secs(5)).unwrap();
      }
      Ok(())
    };
    maintain_lease(scan, Duration::from_millis(5), move || {
      observed.send(()).unwrap();
      std::future::ready(true)
    })
    .await
    .unwrap();
    beats.try_iter().for_each(drop);
    assert!(matches!(
      beats.recv_timeout(Duration::from_secs(1)),
      Err(std::sync::mpsc::RecvTimeoutError::Disconnected)
    ));
  }

  #[test]
  fn settings_and_directory_revisions_cannot_be_confused() {
    let original_id = Uuid::new_v4();
    let stream_id = stream(original_id).unwrap();
    assert_eq!(original(stream_id), Some(original_id));
    assert_ne!(stream_id, original_id);
    assert_eq!(original(original_id), None);
    assert!(stream(stream_id).is_err());
  }

  #[test]
  fn both_changed_uses_the_old_base_and_never_replaces_the_local_branch() {
    let first = Some(Uuid::new_v4());
    let latest = Some(Uuid::new_v4());
    let mut state = State {
      base: first,
      fingerprint: "initial".into(),
      ..Default::default()
    };
    assert_eq!(
      direction(&state, latest, "initial", Some("new")),
      Direction::Download
    );
    assert_eq!(
      direction(&state, latest, "local", Some("new")),
      Direction::Upload
    );
    assert_ne!(state.base, latest);
    assert_eq!(direction(&state, latest, "local", None), Direction::Upload);
    assert_eq!(
      direction(&state, latest, "initial", None),
      Direction::Download
    );
    state.fingerprint = "local".into();
    state.conflict = true;
    assert_eq!(
      direction(&state, latest, "local", Some("new")),
      Direction::Conflict
    );
    assert_eq!(
      direction(&state, latest, "local", Some("local")),
      Direction::Current
    );
  }

  #[test]
  fn index_binds_identity_order_size_and_profile_paths() {
    let root = tempfile::tempdir().unwrap();
    fs::create_dir(root.path().join("profile")).unwrap();
    fs::write(root.path().join("profile/store"), vec![2; BLOCK + 1]).unwrap();
    let id = Uuid::new_v4();
    let revision = Uuid::new_v4();
    let hashes = vec![digest(b"one"), digest(b"two")];
    let mut index = Index {
      format: 1,
      revision,
      profile: BrowserProfile {
        id,
        sync_mode: SyncMode::Encrypted,
        ..Default::default()
      },
      manifest: manifest(id, root.path()).unwrap(),
      blocks: hashes.clone(),
    };
    assert_eq!(
      validate(&index, id, revision, &hashes).unwrap(),
      BLOCK as u64 + 1
    );
    assert!(validate(&index, Uuid::new_v4(), revision, &hashes).is_err());
    assert!(validate(&index, id, Uuid::new_v4(), &hashes).is_err());
    assert!(validate(&index, id, revision, &hashes[..1]).is_err());
    let mut reversed = hashes.clone();
    reversed.reverse();
    assert!(validate(&index, id, revision, &reversed).is_err());
    index.profile.ephemeral = true;
    assert!(validate(&index, id, revision, &hashes).is_err());
    index.profile.ephemeral = false;
    for path in [
      "metadata.json",
      "profile/../metadata.json",
      "profile/C:/dir",
      "profile//dir",
      "profile/./dir",
      "profile/a\\b",
    ] {
      index.manifest.files[0].path = path.into();
      assert!(validate(&index, id, revision, &hashes).is_err(), "{path}");
    }
  }
}
