//! Publish a whole profile directory, keeping the previous copy until its password
//! metadata is committed. Work is on the profiles volume, outside all synced profiles.
use super::{BrowserProfile, ProfileManager};
use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

const TRANSACTIONS: &str = ".mcbrowser-protection";

#[derive(Serialize, Deserialize, PartialEq)]
struct Protection {
  password_protected: bool,
  #[serde(default)]
  password_salt: Option<String>,
}

impl From<&BrowserProfile> for Protection {
  fn from(profile: &BrowserProfile) -> Self {
    Self {
      password_protected: profile.password_protected,
      password_salt: profile.password_salt.clone(),
    }
  }
}

#[derive(Serialize, Deserialize)]
struct Change {
  before: Protection,
  after: Protection,
}

fn work_dir(live: &Path) -> io::Result<PathBuf> {
  let profile = live.parent().ok_or(io::ErrorKind::InvalidInput)?;
  let profiles = profile.parent().ok_or(io::ErrorKind::InvalidInput)?;
  let name = profile.file_name().ok_or(io::ErrorKind::InvalidInput)?;
  Ok(profiles.join(TRANSACTIONS).join(name))
}

fn real_dir(path: &Path) -> io::Result<bool> {
  match fs::symlink_metadata(path) {
    Ok(meta) if meta.is_dir() && !crate::sync::manifest::linked(&meta) => Ok(true),
    Ok(_) => Err(io::Error::other("Expected a regular profile directory")),
    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
    Err(e) => Err(e),
  }
}

fn private_dir(path: &Path) -> io::Result<()> {
  let mut dir = fs::DirBuilder::new();
  #[cfg(unix)]
  {
    use std::os::unix::fs::DirBuilderExt;
    dir.mode(0o700);
  }
  match dir.create(path) {
    Err(e) if e.kind() == io::ErrorKind::AlreadyExists && real_dir(path)? => Ok(()),
    result => result,
  }
}

fn missing_live() -> io::Error {
  io::Error::other("Profile data is missing; the recovery files have been kept")
}

/// During a password change metadata.json decides which complete copy to keep.
/// For a regular seal the rename of the new directory is the commit point.
pub(super) fn recover(live: &Path) -> io::Result<()> {
  let work = work_dir(live)?;
  if !real_dir(work.parent().unwrap())? || !real_dir(&work)? {
    return Ok(());
  }
  if !real_dir(live.parent().ok_or(io::ErrorKind::InvalidInput)?)? {
    return Err(missing_live());
  }
  let previous = work.join("previous");
  let next = work.join("next");
  let live_exists = real_dir(live)?;
  if real_dir(&previous)? {
    let rollback = match fs::read(work.join("change.json")) {
      Ok(bytes) => {
        let change: Change = serde_json::from_slice(&bytes)?;
        let metadata = fs::read(live.with_file_name("metadata.json"))?;
        let current: Protection = serde_json::from_slice(&metadata)?;
        if current == change.after {
          false
        } else if current == change.before {
          true
        } else {
          return Err(io::Error::other(
            "Password settings changed; both profile copies have been kept",
          ));
        }
      }
      Err(e) if e.kind() == io::ErrorKind::NotFound => !live_exists,
      Err(e) => return Err(e),
    };
    if rollback {
      if live_exists {
        if real_dir(&next)? {
          return Err(io::Error::other(
            "Unexpected profile copies; recovery files have been kept",
          ));
        }
        fs::rename(live, next)?;
      }
      fs::rename(previous, live)?;
    } else {
      if !live_exists {
        return Err(missing_live());
      }
      // Remove the obsolete copy before its journal. Recovery can retry a partial cleanup.
      fs::remove_dir_all(previous)?;
    }
  } else if !live_exists {
    return Err(missing_live());
  }
  fs::remove_dir_all(work)
}

pub(crate) fn recover_at_startup(profiles: &Path) -> io::Result<()> {
  let root = profiles.join(TRANSACTIONS);
  if real_dir(&root)? {
    for entry in fs::read_dir(root)? {
      let name = entry?.file_name();
      if name
        .to_str()
        .and_then(|s| uuid::Uuid::parse_str(s).ok())
        .is_some()
      {
        recover(&profiles.join(name).join("profile"))?;
      }
    }
  }
  Ok(())
}

/// The caller holds the profile's write lock. A build may fail at any point
/// without changing live files. The callback receives an empty private directory.
pub(super) fn replace<T>(
  live: &Path,
  change: Option<(&BrowserProfile, &BrowserProfile)>,
  build: impl FnOnce(&Path) -> Result<T, String>,
) -> Result<T, String> {
  let io_err = |e: io::Error| e.to_string();
  recover(live).map_err(io_err)?;
  if !real_dir(live).map_err(io_err)? {
    return Err(missing_live().to_string());
  }
  let work = work_dir(live).map_err(io_err)?;
  private_dir(work.parent().unwrap()).map_err(io_err)?;
  private_dir(&work).map_err(io_err)?;
  let next = work.join("next");
  let result = (|| {
    private_dir(&next).map_err(io_err)?;
    let value = build(&next)?;
    if let Some((before, after)) = change {
      let change = Change {
        before: before.into(),
        after: after.into(),
      };
      let bytes = serde_json::to_vec(&change).map_err(|e| e.to_string())?;
      super::encryption::atomic_write(&work.join("change.json"), &bytes).map_err(io_err)?;
    }
    #[cfg(test)]
    tests::stop_at(live, "prepared");
    fs::rename(live, work.join("previous")).map_err(io_err)?;
    #[cfg(test)]
    tests::stop_at(live, "previous");
    fs::rename(next, live).map_err(io_err)?;
    #[cfg(test)]
    tests::stop_at(live, "installed");
    if let Some((before, after)) = change {
      if !ProfileManager::instance()
        .save_profile_unchanged(before, after)
        .map_err(|e| e.to_string())?
      {
        return Err("Profile settings changed during password update; retry the operation".into());
      }
      super::encryption::drop_cached_key(&before.id);
      #[cfg(test)]
      tests::stop_at(live, "committed");
    }
    Ok(value)
  })();
  if let Err(e) = recover(live) {
    return Err(format!("Profile recovery is pending: {e}"));
  }
  result
}

#[cfg(test)]
#[path = "store_transaction_tests.rs"]
mod tests;
