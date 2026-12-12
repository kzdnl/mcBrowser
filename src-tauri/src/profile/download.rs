//! Publish the verified browser directory and its matching metadata in one
//! generation. The old directory is the rollback record until the final rename.
use super::{manager, BrowserProfile};
use std::fs;
use std::io;
use std::path::Path;
use uuid::Uuid;

const INCOMING: &str = ".mcbrowser-download";

fn directory(path: &Path) -> io::Result<bool> {
  match fs::symlink_metadata(path) {
    Ok(m) if m.is_dir() && !crate::sync::manifest::linked(&m) => Ok(true),
    Ok(_) => Err(io::Error::other("Expected a private directory")),
    Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
    Err(e) => Err(e),
  }
}

pub(crate) fn stage(profiles: &Path) -> io::Result<tempfile::TempDir> {
  let inbox = profiles.join(INCOMING);
  fs::create_dir_all(&inbox)?;
  directory(&inbox)?;
  let mut builder = tempfile::Builder::new();
  builder.prefix("incoming-");
  #[cfg(unix)]
  {
    use std::os::unix::fs::PermissionsExt;
    builder.permissions(fs::Permissions::from_mode(0o700));
  }
  builder.tempdir_in(inbox)
}

fn recover(profiles: &Path, id: Uuid) -> io::Result<()> {
  let previous = profiles.join(INCOMING).join(id.to_string());
  let live = profiles.join(id.to_string());
  if directory(&previous)? {
    if directory(&live)? {
      // Only a completed installation can put a directory back at this path.
      if !live.join("metadata.json").is_file() {
        return Err(io::Error::other(
          "Ambiguous profile state; previous copy retained",
        ));
      }
      fs::remove_dir_all(previous)?;
    } else {
      fs::rename(previous, live)?;
    }
  }
  Ok(())
}

pub(crate) fn recover_at_startup(profiles: &Path) -> io::Result<()> {
  let inbox = profiles.join(INCOMING);
  if directory(&inbox)? {
    for entry in fs::read_dir(&inbox)? {
      let entry = entry?;
      let name = entry.file_name();
      let name = name.to_string_lossy();
      if let Ok(id) = Uuid::parse_str(&name) {
        recover(profiles, id)?;
      } else if name.starts_with("incoming-") && directory(&entry.path())? {
        fs::remove_dir_all(entry.path())?;
      }
    }
  }
  Ok(())
}

// A site storage repair quarantines a directory beside the live database.
// It belongs to this device and must survive a cloud restore.
fn copy_backups(source: &Path, target: &Path, inside: bool) -> io::Result<()> {
  for entry in fs::read_dir(source)? {
    let entry = entry?;
    let name = entry.file_name();
    let keep = inside || name.to_string_lossy().contains(".mcbrowser-backup-");
    let path = entry.path();
    let metadata = fs::symlink_metadata(&path)?;
    if crate::sync::manifest::linked(&metadata) {
      if keep {
        return Err(io::Error::other("Linked backup cannot be replaced"));
      }
      continue;
    }
    let to = target.join(&name);
    if metadata.is_dir() {
      if keep {
        fs::create_dir_all(&to)?;
      }
      copy_backups(&path, &to, keep)?;
    } else if keep {
      if !metadata.is_file() {
        return Err(io::Error::other("Unsupported backup file"));
      }
      fs::create_dir_all(target)?;
      let mut file = fs::File::create_new(to)?;
      std::io::copy(&mut fs::File::open(&path)?, &mut file)?;
      file.sync_all()?;
    }
  }
  Ok(())
}

fn preserve_local(live: &Path, stage: &Path) -> io::Result<()> {
  for name in [
    "profile.encrypting",
    "profile.decrypting",
    "profile.plaintext-backup",
    "profile.encrypted-backup",
  ] {
    if live.join(name).try_exists()? {
      return Err(io::Error::other("Pending profile recovery"));
    }
  }
  if directory(&live.join("profile"))? {
    copy_backups(&live.join("profile"), &stage.join("profile"), false)?;
  }
  if directory(&live.join(".mcbrowser-sync"))? {
    let origin = live.join(".mcbrowser-sync/origin");
    if fs::symlink_metadata(&origin)
      .is_ok_and(|m| m.is_file() && !crate::sync::manifest::linked(&m))
    {
      fs::create_dir_all(stage.join(".mcbrowser-sync"))?;
      fs::copy(origin, stage.join(".mcbrowser-sync/origin"))?;
    }
  }
  Ok(())
}

/// The caller holds the profile sync lock from the initial read through publication.
pub(crate) fn install(
  profiles: &Path,
  stage: tempfile::TempDir,
  before: Option<&BrowserProfile>,
  after: &BrowserProfile,
) -> io::Result<()> {
  let id = after.id;
  let live = profiles.join(id.to_string());
  let previous = profiles.join(INCOMING).join(id.to_string());
  let file = live.join("metadata.json");
  if stage.path().parent() != previous.parent() || after.process_id.is_some() {
    return Err(io::ErrorKind::InvalidInput.into());
  }
  super::encryption::atomic_write(
    &stage.path().join("metadata.json"),
    &serde_json::to_vec_pretty(after)?,
  )?;
  if before.is_some() && directory(&live)? {
    preserve_local(&live, stage.path())?;
  }
  let _trash = super::trash::mutation_lock();
  let _write = manager::METADATA_WRITES
    .lock()
    .unwrap_or_else(|e| e.into_inner());
  recover(profiles, id)?;
  if let Some(expected) = before {
    if expected.id != id
      || expected.process_id.is_some()
      || !directory(&live)?
      || !manager::holds_profile(&fs::read_to_string(&file)?, expected)?
    {
      return Err(io::Error::other("Profile changed during download"));
    }
    fs::rename(&live, &previous)?;
  } else if directory(&live)? {
    return Err(io::ErrorKind::AlreadyExists.into());
  }
  let installed = fs::rename(stage.path(), &live);
  manager::forget_metadata(&file);
  if let Err(error) = installed {
    recover(profiles, id)?;
    return Err(error);
  }
  // Release metadata writers before cleaning up a potentially large directory.
  drop(_write);
  if let Some(expected) = before {
    if expected.password_protected {
      super::encryption::drop_cached_key(&id);
    }
    if let Err(e) = fs::remove_dir_all(previous) {
      log::warn!("Previous profile cleanup deferred profile={id} error={e}");
    }
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;
  fn prepared(root: &Path, data: &[u8]) -> tempfile::TempDir {
    let dir = stage(root).unwrap();
    fs::create_dir(dir.path().join("profile")).unwrap();
    fs::write(dir.path().join("profile/one"), data).unwrap();
    fs::write(dir.path().join("profile/two"), data).unwrap();
    dir
  }
  #[test]
  fn local_backups_survive_an_install_and_pending_recovery_blocks_it() {
    let root = tempfile::tempdir().unwrap();
    let profile = BrowserProfile {
      id: Uuid::new_v4(),
      ..Default::default()
    };
    let dir = root.path().join(profile.id.to_string());
    install(root.path(), prepared(root.path(), b"old"), None, &profile).unwrap();
    let backup = dir.join("profile/Default/db.mcbrowser-backup-1");
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join("data"), b"local").unwrap();
    install(
      root.path(),
      prepared(root.path(), b"new"),
      Some(&profile),
      &profile,
    )
    .unwrap();
    assert_eq!(fs::read(backup.join("data")).unwrap(), b"local");
    fs::create_dir(dir.join("profile.encrypted-backup")).unwrap();
    assert!(install(
      root.path(),
      prepared(root.path(), b"other"),
      Some(&profile),
      &profile
    )
    .is_err());
    assert_eq!(fs::read(dir.join("profile/one")).unwrap(), b"new");
  }

  #[test]
  fn interrupted_swap_and_racing_edit_keep_the_previous_generation() {
    let scratch = tempfile::tempdir().unwrap();
    let root = scratch.path();
    let mut profile = BrowserProfile {
      id: Uuid::new_v4(),
      name: "original".into(),
      ..Default::default()
    };
    let id = profile.id.to_string();
    let live = root.join(&id);
    let backup = root.join(INCOMING).join(&id);
    install(root, prepared(root, b"old"), None, &profile).unwrap();
    let next = prepared(root, b"incomplete").keep();
    fs::rename(&live, &backup).unwrap();
    recover_at_startup(root).unwrap();
    assert!(!next.exists());
    assert_eq!(fs::read(live.join("profile/one")).unwrap(), b"old");
    let previous = profile.clone();
    profile.name = "edited".into();
    fs::write(
      live.join("metadata.json"),
      serde_json::to_vec(&profile).unwrap(),
    )
    .unwrap();
    assert!(install(root, prepared(root, b"lost"), Some(&previous), &previous).is_err());
    assert_eq!(fs::read(live.join("profile/two")).unwrap(), b"old");
    install(root, prepared(root, b"new"), Some(&profile), &profile).unwrap();
    assert_eq!(fs::read(live.join("profile/one")).unwrap(), b"new");
    assert_eq!(fs::read(live.join("profile/two")).unwrap(), b"new");
    assert!(!backup.exists());
  }
}
