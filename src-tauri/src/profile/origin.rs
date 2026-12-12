//! How a profile came to this device: made here, cloned, imported, or
//! downloaded by sync. Kept per device in the profile's `.mcbrowser-sync` folder,
//! which sync never uploads, because the same profile has a different origin
//! on each device. Profiles from before this record read `unknown`.

use super::types::{BrowserProfile, SyncMode};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Origin {
  Created,
  Cloned,
  Imported,
  SyncedDown,
}

impl Origin {
  fn label(self) -> &'static str {
    match self {
      Self::Created => "created",
      Self::Cloned => "cloned",
      Self::Imported => "imported",
      Self::SyncedDown => "synced_down",
    }
  }
}

fn origin_file(profile_dir: &Path) -> PathBuf {
  profile_dir.join(".mcbrowser-sync").join("origin")
}

/// Note where the profile in `profile_dir` (`<profiles dir>/<id>`) came
/// from. Written when the profile appears here, over any record a copied
/// directory brought along.
pub fn record_in(profile_dir: &Path, origin: Origin) {
  let file = origin_file(profile_dir);
  if let Some(parent) = file.parent() {
    let _ = std::fs::create_dir_all(parent);
  }
  let _ = std::fs::write(file, origin.label());
}

/// Only for newly created local IDs. Updating an existing profile must never
/// opt it back in after the user has disabled sync.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Enrollment {
  Local,
  Pending,
  Encrypted,
}

impl Enrollment {
  pub(crate) async fn current() -> Self {
    if !crate::sync::account_vault::unlocked() {
      Self::Pending
    } else if crate::sync::account_vault::own_account().await {
      Self::Encrypted
    } else {
      Self::Local
    }
  }

  pub(super) fn for_clone(self, source: &BrowserProfile, dir: &Path) -> Self {
    // A copy includes the original browser data. Keep an existing exclusion.
    if source.ephemeral
      || source.temporary
      || source.created_by_id.is_some()
      || source.is_cross_os()
      || (!source.is_sync_enabled()
        && crate::app_dirs::settings_dir()
          .join("account-catalog-enrolled")
          .is_file()
        && !pending_account_sync(dir).is_file())
    {
      Self::Local
    } else {
      self
    }
  }

  pub(super) fn prepare(self, profile: &mut BrowserProfile) -> Self {
    if profile.ephemeral
      || profile.temporary
      || profile.created_by_id.is_some()
      || profile.is_cross_os()
    {
      return Self::Local;
    }
    if self == Self::Encrypted {
      profile.sync_mode = SyncMode::Encrypted;
      profile.encryption_salt = Some(crate::sync::encryption::generate_salt());
    }
    self
  }

  pub(super) fn record(self, dir: &Path, origin: Origin) {
    record_in(dir, origin);
    let marker = pending_account_sync(dir);
    // A clone may carry over the source's pending flag.
    let result = if self == Self::Pending {
      std::fs::write(marker, b"1")
    } else if marker.is_file() {
      std::fs::remove_file(marker)
    } else {
      Ok(())
    };
    if let Err(error) = result {
      log::warn!("Could not record pending account sync: {error}");
    }
  }
}

pub fn pending_account_sync(profile_dir: &Path) -> PathBuf {
  profile_dir
    .join(".mcbrowser-sync")
    .join("pending-account-sync")
}

pub fn read_in(profile_dir: &Path) -> &'static str {
  match std::fs::read_to_string(origin_file(profile_dir))
    .unwrap_or_default()
    .trim()
  {
    "created" => "created",
    "cloned" => "cloned",
    "imported" => "imported",
    "synced_down" => "synced_down",
    _ => "unknown",
  }
}

pub fn read(profile_id: &uuid::Uuid) -> &'static str {
  read_in(&crate::app_dirs::profiles_dir().join(profile_id.to_string()))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn new_personal_profiles_get_independent_salts_but_temporary_and_team_profiles_stay_local() {
    let mut profile = BrowserProfile::default();
    let mut copy = profile.clone();
    for p in [&mut profile, &mut copy] {
      assert_eq!(Enrollment::Encrypted.prepare(p), Enrollment::Encrypted);
      assert!(p.is_encrypted_sync() && p.encryption_salt.is_some());
    }
    assert_ne!(profile.encryption_salt, copy.encryption_salt);
    for mut local in [
      BrowserProfile {
        ephemeral: true,
        ..Default::default()
      },
      BrowserProfile {
        temporary: true,
        ..Default::default()
      },
      BrowserProfile {
        created_by_id: Some("team".into()),
        ..Default::default()
      },
    ] {
      for mode in [Enrollment::Encrypted, Enrollment::Pending] {
        assert_eq!(mode.prepare(&mut local), Enrollment::Local);
        assert!(!local.is_sync_enabled());
      }
    }
  }

  #[test]
  fn clones_keep_an_exclusion_but_follow_their_source_into_the_first_unlock() {
    let root = tempfile::tempdir().unwrap();
    let _guard = crate::app_dirs::set_test_data_dir(root.path().to_owned());
    let dir = root.path().join("source");
    let source = BrowserProfile::default();
    let settings = crate::app_dirs::settings_dir();
    std::fs::create_dir_all(&settings).unwrap();
    std::fs::write(settings.join("account-catalog-enrolled"), b"1").unwrap();
    for mode in [Enrollment::Encrypted, Enrollment::Pending] {
      assert_eq!(mode.for_clone(&source, &dir), Enrollment::Local);
    }
    Enrollment::Pending.record(&dir, Origin::Created);
    assert_eq!(
      Enrollment::Pending.for_clone(&source, &dir),
      Enrollment::Pending
    );
    Enrollment::Encrypted.record(&dir, Origin::Cloned);
    assert!(!pending_account_sync(&dir).exists());
  }

  #[test]
  fn reads_unknown_without_a_record_and_the_latest_record_with_one() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(read_in(dir.path()), "unknown");
    record_in(dir.path(), Origin::SyncedDown);
    assert_eq!(read_in(dir.path()), "synced_down");
    record_in(dir.path(), Origin::Cloned);
    assert_eq!(read_in(dir.path()), "cloned");
  }

  #[test]
  fn the_record_is_outside_what_sync_uploads() {
    let dir = tempfile::tempdir().unwrap();
    record_in(dir.path(), Origin::Imported);
    let mut cache = crate::sync::manifest::HashCache::default();
    let manifest = crate::sync::manifest::generate_manifest("p", dir.path(), &mut cache).unwrap();
    assert!(manifest.files.is_empty());
  }
}
