//! Clear-on-close: wipe a profile's browsing data when the browser exits,
//! keeping extensions and bookmarks (and the settings files Chromium needs to
//! keep those working). The middle ground between a fully persistent profile
//! and a RAM-backed ephemeral one.

mod native;
use std::fs;
use std::path::Path;

use crate::profile::types::BrowserProfile;

/// Entries kept inside a Chromium profile directory (one with `Preferences`).
/// Everything else — cookies, History, caches, storage, sessions, autofill,
/// saved logins — is browsing data and gets removed.
const PROFILE_KEEP: &[&str] = &[
  "Bookmarks",
  "Bookmarks.bak",
  "Extensions",
  "Extension State",
  "Extension Rules",
  "Extension Scripts",
  "Extension Cookies",
  "Local Extension Settings",
  // Backs chrome.storage.sync for every extension. Without a Chrome Sync
  // account this directory is the only copy of that data, so wiping it resets
  // every extension to defaults on each close.
  "Sync Extension Settings",
  "Managed Extension Settings",
  // Preferences hold the extension registry + user settings; deleting them
  // disables every installed extension, so they stay.
  "Preferences",
  "Secure Preferences",
];

/// Entries kept at the user-data-dir top level (outside profile subdirs).
/// `os_crypt_key` and `Local State` hold the key the kept extension data is
/// encrypted with; without them that data cannot be read.
const TOP_KEEP: &[&str] = &["Local State", "os_crypt_key", "First Run"];

fn is_kept(name: &str) -> bool {
  PROFILE_KEEP.contains(&name) || TOP_KEEP.contains(&name)
}

/// Whether a top-level entry name is one of Chromium's profile directories.
///
/// Identity must not rest on `Preferences` existing. Chromium writes it lazily,
/// so a crash — or a user deleting a corrupt copy, a standard troubleshooting
/// step since it regenerates — leaves a populated `Default/` without it. Such a
/// directory would then be treated as stale and removed wholesale, destroying the
/// Extensions and Bookmarks this feature exists to preserve.
pub(crate) fn is_profile_dir_name(name: &str) -> bool {
  matches!(name, "Default" | "Guest Profile" | "System Profile")
    || name
      .strip_prefix("Profile ")
      .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()))
}

fn remove_entry(path: &Path) {
  let result = if path.is_dir() {
    fs::remove_dir_all(path)
  } else {
    fs::remove_file(path)
  };
  if let Err(e) = result {
    log::warn!(
      "Clear-on-close removal failed path=\"{}\" err=\"{e}\"",
      path.display()
    );
  }
}

/// Wipe browsing data inside a Chromium profile dir, keeping `PROFILE_KEEP`
/// (and `TOP_KEEP`, harmless at this level).
fn clear_chromium_profile_dir(profile_dir: &Path) -> usize {
  let mut cleared = 0usize;
  let Ok(entries) = fs::read_dir(profile_dir) else {
    return 0;
  };
  for entry in entries.flatten() {
    let name = entry.file_name();
    let Some(name) = name.to_str() else { continue };
    if is_kept(name) {
      continue;
    }
    remove_entry(&entry.path());
    cleared += 1;
  }
  cleared
}

/// Clear browsing data in a Wayfern user-data directory. Handles both
/// layouts: profile content at the root (imported profiles copy a Chromium
/// profile dir directly) and the standard `Default` / `Profile N` subdirs
/// Chromium creates itself. Top-level cache dirs (ShaderCache, GrShaderCache,
/// component_crx_cache, …) are removed; `Local State` and `os_crypt_key` stay
/// because they hold the key extensions' encrypted data needs.
pub fn clear_user_data_dir(user_data_dir: &Path) -> usize {
  if !user_data_dir.exists() {
    return 0;
  }

  // Root itself is a profile dir (legacy/imported layout).
  if user_data_dir.join("Preferences").exists() {
    return clear_chromium_profile_dir(user_data_dir);
  }

  let mut cleared = 0usize;
  let Ok(entries) = fs::read_dir(user_data_dir) else {
    return 0;
  };
  for entry in entries.flatten() {
    let name = entry.file_name();
    let Some(name) = name.to_str() else { continue };
    if is_kept(name) {
      continue;
    }
    let path = entry.path();
    if path.is_dir() && (path.join("Preferences").exists() || is_profile_dir_name(name)) {
      // A profile subdir (Default / Profile N) — clear inside, keep the dir.
      cleared += clear_chromium_profile_dir(&path);
    } else {
      remove_entry(&path);
      cleared += 1;
    }
  }
  cleared
}

// Outside the profile tree so neither import, clone nor remote restore can
// manufacture a pending local deletion. The browser ID binds the file layout.
fn marker_dir() -> std::path::PathBuf {
  crate::app_dirs::settings_dir().join("pending-browser-cleanup")
}

fn marker(profile: &BrowserProfile) -> std::path::PathBuf {
  marker_dir().join(profile.id.to_string())
}

fn pending_error() -> String {
  crate::backend_error("CLEAR_ON_CLOSE_PENDING")
}

pub(crate) fn ensure_finished(profile: &BrowserProfile) -> Result<(), String> {
  match marker(profile).try_exists() {
    Ok(false) => Ok(()),
    _ => Err(pending_error()),
  }
}

fn applies(profile: &BrowserProfile) -> bool {
  profile.clear_on_close
    && !profile.ephemeral
    && !profile.temporary
    && !profile.password_protected
    && !profile.is_cross_os()
    && crate::native_browser::supports(&profile.browser)
}

/// Called under the same lock as profile sync, immediately before spawn.
pub(crate) fn arm(profile: &BrowserProfile) -> Result<(), String> {
  if applies(profile) {
    super::encryption::atomic_write(&marker(profile), profile.browser.as_bytes())
      .map_err(|_| pending_error())?;
  }
  Ok(())
}

pub(crate) fn forget(id: &str) {
  if let Ok(id) = uuid::Uuid::parse_str(id) {
    let _ = fs::remove_file(marker_dir().join(id.to_string()));
  }
}

pub(crate) fn spawn_failed(profile: &BrowserProfile) {
  if applies(profile) {
    let _ = fs::remove_file(marker(profile));
  }
}

fn finish_closed(profile: &BrowserProfile) -> Result<(), String> {
  let path = marker(profile);
  let browser = match fs::read(&path) {
    Ok(bytes) => bytes,
    Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
    Err(_) => return Err(pending_error()),
  };
  if browser != profile.browser.as_bytes() || profile.is_cross_os() {
    return Err(pending_error());
  }
  if applies(profile) {
    let root = profile.get_profile_data_path(&super::ProfileManager::instance().get_profiles_dir());
    native::clear(&root, &profile.browser).map_err(|_| pending_error())?;
  }
  fs::remove_file(path).map_err(|_| pending_error())
}

/// The caller holds profile_sync_lock, excluding launches and snapshot uploads.
/// Re-read the current flags. An old exit notification must never clean a new session.
pub(crate) async fn finish_locked(profile: &BrowserProfile) -> Result<(), String> {
  if ensure_finished(profile).is_ok() {
    return Ok(());
  }
  let id = profile.id;
  tokio::task::spawn_blocking(move || {
    let current = super::ProfileManager::instance()
      .find_profile(&id.to_string())
      .map_err(|_| pending_error())?;
    if crate::native_browser::running(&current).is_some() {
      return Err(crate::backend_error("PROFILE_RUNNING"));
    }
    finish_closed(&current)
  })
  .await
  .map_err(|_| pending_error())?
}

pub(crate) async fn finish_native(profile: &BrowserProfile) -> Result<(), String> {
  if ensure_finished(profile).is_ok() {
    return Ok(());
  }
  let _lock = crate::sync::profile_sync_lock(&profile.id.to_string())
    .lock_owned()
    .await;
  finish_locked(profile).await
}

pub(crate) async fn recover() {
  let Ok(entries) = fs::read_dir(marker_dir()) else {
    return;
  };
  for entry in entries.flatten() {
    let Some(id) = entry
      .file_name()
      .to_str()
      .and_then(|v| uuid::Uuid::parse_str(v).ok())
    else {
      continue;
    };
    let profile = super::ProfileManager::instance()
      .lookup_profile(&id)
      .ok()
      .flatten();
    if let Some(profile) = profile.filter(|p| crate::native_browser::supports(&p.browser)) {
      clear_profile_browsing_data(&profile).await;
    }
  }
}

/// Clear a profile's browsing data if its `clear_on_close` flag is set.
/// No-ops for ephemeral (already wiped) and password-protected (dir is
/// re-encrypted; plaintext never persists) profiles. Runs the filesystem work
/// on a blocking thread.
pub async fn clear_profile_browsing_data(profile: &BrowserProfile) {
  if crate::native_browser::supports(&profile.browser) {
    if finish_native(profile).await.is_err() {
      log::warn!("Browser cleanup deferred profile={}", profile.id);
    }
    return;
  }
  if !profile.clear_on_close || profile.ephemeral || profile.password_protected {
    return;
  }

  let profiles_dir = crate::profile::ProfileManager::instance().get_profiles_dir();
  let user_data_dir = crate::ephemeral_dirs::get_effective_profile_path(profile, &profiles_dir);
  let started = std::time::Instant::now();

  let cleared = tokio::task::spawn_blocking(move || clear_user_data_dir(&user_data_dir))
    .await
    .unwrap_or(0);

  log::info!(
    "Browsing data cleared on close profile={} entries={cleared} elapsed_ms={}",
    profile.id,
    started.elapsed().as_millis()
  );
}

#[cfg(test)]
mod tests {
  use super::*;
  use tempfile::TempDir;

  #[test]
  fn native_cleanup_is_per_launch_and_resumes_only_for_the_original_browser() {
    let tmp = TempDir::new().unwrap();
    let _guard = crate::app_dirs::set_test_data_dir(tmp.path().to_path_buf());
    let mut profile = BrowserProfile {
      id: uuid::Uuid::new_v4(),
      browser: "chromium".into(),
      ..Default::default()
    };
    let mut neighbour = profile.clone();
    neighbour.id = uuid::Uuid::new_v4();
    let path = |p: &BrowserProfile| {
      p.get_profile_data_path(&crate::app_dirs::profiles_dir())
        .join("Default")
    };
    for p in [&profile, &neighbour] {
      fs::create_dir_all(path(p).join("Network")).unwrap();
      touch(&path(p), "Network/Cookies");
      touch(&path(p), "Bookmarks");
    }
    arm(&profile).unwrap();
    ensure_finished(&profile).unwrap();
    profile.clear_on_close = true;
    finish_closed(&profile).unwrap();
    let cookie = path(&profile).join("Network/Cookies");
    assert!(cookie.exists());
    arm(&profile).unwrap();
    spawn_failed(&profile);
    ensure_finished(&profile).unwrap();
    assert!(cookie.exists());

    arm(&profile).unwrap();
    assert_eq!(ensure_finished(&profile), Err(pending_error()));
    profile.browser = "firefox".into();
    assert_eq!(finish_closed(&profile), Err(pending_error()));
    assert!(cookie.exists());
    assert!(ensure_finished(&profile).is_err());
    profile.browser = "chromium".into();
    finish_closed(&profile).unwrap();
    ensure_finished(&profile).unwrap();
    assert!(!cookie.exists());
    assert!(path(&profile).join("Bookmarks").exists());
    assert!(path(&neighbour).join("Network/Cookies").exists());

    // A delayed second notification cannot remove the next session.
    touch(&path(&profile), "Network/Cookies");
    finish_closed(&profile).unwrap();
    assert!(cookie.exists());
    profile.password_protected = true;
    arm(&profile).unwrap();
    ensure_finished(&profile).unwrap();
    profile.password_protected = false;
    profile.ephemeral = true;
    arm(&profile).unwrap();
    ensure_finished(&profile).unwrap();
  }

  fn touch(dir: &Path, name: &str) {
    fs::write(dir.join(name), "x").unwrap();
  }

  fn mkdir(dir: &Path, name: &str) {
    fs::create_dir_all(dir.join(name)).unwrap();
  }

  /// The per-extension settings stores. Wiping any of them resets every
  /// installed extension to its defaults on the next launch.
  const EXTENSION_STORES: [&str; 3] = [
    "Local Extension Settings",
    "Sync Extension Settings",
    "Managed Extension Settings",
  ];

  fn seed_extension_stores(dir: &Path) {
    for store in EXTENSION_STORES {
      let store_dir = dir.join(store).join("abcdefghijklmnop");
      fs::create_dir_all(&store_dir).unwrap();
      fs::write(store_dir.join("000003.ldb"), "settings").unwrap();
    }
  }

  fn assert_extension_stores_survived(dir: &Path) {
    for store in EXTENSION_STORES {
      let file = dir.join(store).join("abcdefghijklmnop").join("000003.ldb");
      assert_eq!(
        fs::read_to_string(&file).ok().as_deref(),
        Some("settings"),
        "{store} must survive clear-on-close"
      );
    }
  }

  #[test]
  fn clears_root_profile_layout_keeping_extensions_and_bookmarks() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    touch(dir, "Preferences");
    touch(dir, "Secure Preferences");
    touch(dir, "Bookmarks");
    touch(dir, "History");
    touch(dir, "Web Data");
    touch(dir, "Login Data");
    mkdir(dir, "Extensions");
    seed_extension_stores(dir);
    mkdir(dir, "Cache");
    mkdir(dir, "Network");
    touch(&dir.join("Network"), "Cookies");
    mkdir(dir, "Local Storage");

    let cleared = clear_user_data_dir(dir);
    assert!(
      cleared >= 5,
      "should clear History/WebData/Login/Cache/Network/LocalStorage, got {cleared}"
    );

    assert!(dir.join("Preferences").exists());
    assert!(dir.join("Bookmarks").exists());
    assert!(dir.join("Extensions").exists());
    assert_extension_stores_survived(dir);
    assert!(!dir.join("History").exists());
    assert!(!dir.join("Web Data").exists());
    assert!(!dir.join("Login Data").exists());
    assert!(!dir.join("Cache").exists());
    assert!(!dir.join("Network").exists(), "Network/Cookies must go");
    assert!(!dir.join("Local Storage").exists());
  }

  #[test]
  fn clears_standard_user_data_layout() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    touch(dir, "Local State");
    touch(dir, "os_crypt_key");
    mkdir(dir, "ShaderCache");
    mkdir(dir, "Default");
    let default = dir.join("Default");
    touch(&default, "Preferences");
    touch(&default, "Bookmarks");
    touch(&default, "History");
    mkdir(&default, "Extensions");
    seed_extension_stores(&default);
    mkdir(&default, "IndexedDB");

    clear_user_data_dir(dir);

    assert!(dir.join("Local State").exists());
    assert!(dir.join("os_crypt_key").exists());
    assert!(!dir.join("ShaderCache").exists());
    assert!(default.join("Preferences").exists());
    assert!(default.join("Bookmarks").exists());
    assert!(default.join("Extensions").exists());
    assert_extension_stores_survived(&default);
    assert!(!default.join("History").exists());
    assert!(!default.join("IndexedDB").exists());
  }

  #[test]
  fn profile_subdir_without_preferences_keeps_extensions_and_bookmarks() {
    // Chromium writes Preferences lazily, so a crash (or a user removing a
    // corrupt copy) can leave a populated Default/ without it. Identifying
    // profile dirs by Preferences alone would delete the whole directory.
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    touch(dir, "Local State");
    mkdir(dir, "Default");
    let default = dir.join("Default");
    touch(&default, "Bookmarks");
    touch(&default, "History");
    mkdir(&default, "Extensions");
    seed_extension_stores(&default);
    mkdir(&default, "IndexedDB");

    clear_user_data_dir(dir);

    assert!(default.exists(), "the profile dir must survive");
    assert!(default.join("Bookmarks").exists());
    assert!(default.join("Extensions").exists());
    assert_extension_stores_survived(&default);
    // Browsing data inside it is still cleared.
    assert!(!default.join("History").exists());
    assert!(!default.join("IndexedDB").exists());
  }

  #[test]
  fn numbered_profile_dirs_are_recognised() {
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    mkdir(dir, "Profile 2");
    let p2 = dir.join("Profile 2");
    touch(&p2, "Bookmarks");
    touch(&p2, "History");
    seed_extension_stores(&p2);

    clear_user_data_dir(dir);

    assert!(p2.join("Bookmarks").exists());
    assert_extension_stores_survived(&p2);
    assert!(!p2.join("History").exists());
  }

  #[test]
  fn non_profile_dirs_are_still_removed_wholesale() {
    // The permissive branch must not turn into "never delete a directory":
    // top-level caches are browsing data and have to go.
    let tmp = TempDir::new().unwrap();
    let dir = tmp.path();
    mkdir(dir, "ShaderCache");
    mkdir(dir, "component_crx_cache");
    mkdir(dir, "Profileless");

    clear_user_data_dir(dir);

    assert!(!dir.join("ShaderCache").exists());
    assert!(!dir.join("component_crx_cache").exists());
    assert!(
      !dir.join("Profileless").exists(),
      "a name that merely starts with 'Profile' is not a profile dir"
    );
  }

  #[test]
  fn profile_dir_name_matching() {
    assert!(is_profile_dir_name("Default"));
    assert!(is_profile_dir_name("Profile 1"));
    assert!(is_profile_dir_name("Profile 42"));
    assert!(is_profile_dir_name("Guest Profile"));
    assert!(is_profile_dir_name("System Profile"));
    assert!(!is_profile_dir_name("Profile"));
    assert!(!is_profile_dir_name("Profile "));
    assert!(!is_profile_dir_name("Profile abc"));
    assert!(!is_profile_dir_name("ShaderCache"));
  }

  #[test]
  fn missing_dir_is_a_noop() {
    let tmp = TempDir::new().unwrap();
    assert_eq!(clear_user_data_dir(&tmp.path().join("nope")), 0);
  }
}
