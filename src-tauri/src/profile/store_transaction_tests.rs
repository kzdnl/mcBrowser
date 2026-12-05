use super::*;
use crate::profile::encryption::{
  decrypt_profile_dir, encrypt_profile_dir, fresh_salt, reencrypt_changed_files,
  verify_key_against_dir,
};
use crate::profile::password::change_profile_password;
use crate::sync::encryption::derive_profile_key;
use std::process::Command;
use std::time::{Duration, Instant};
use uuid::Uuid;

const BEFORE: &str = "before-scratch-password";
const AFTER: &str = "after-scratch-password";

pub(super) fn stop_at(live: &Path, point: &str) {
  if std::env::var("MCBROWSER_TEST_STORE_POINT").as_deref() == Ok(point)
    && std::env::var_os("MCBROWSER_TEST_STORE_PATH").as_deref() == Some(live.as_os_str())
  {
    fs::write(live.with_file_name("test-ready"), point).unwrap();
    loop {
      std::thread::park();
    }
  }
}

fn save_fixture(data: &Path, id: Uuid, salt: &str, plaintext: &Path, key: &[u8; 32]) -> PathBuf {
  let profile = BrowserProfile {
    id,
    name: "protected fixture".into(),
    password_protected: true,
    // This is the on-disk format from before password_salt existed.
    encryption_salt: Some(salt.into()),
    ..Default::default()
  };
  let dir = data.join("profiles").join(id.to_string());
  fs::create_dir_all(&dir).unwrap();
  fs::write(
    dir.join("metadata.json"),
    serde_json::to_vec(&profile).unwrap(),
  )
  .unwrap();
  let live = dir.join("profile");
  encrypt_profile_dir(key, plaintext, &live, &[]).unwrap();
  live
}

fn interrupt_child(live: &Path, operation: &str) {
  let _manager = crate::app_dirs::lock_data_dir(&crate::app_dirs::data_dir()).unwrap();
  let profile: BrowserProfile =
    serde_json::from_slice(&fs::read(live.with_file_name("metadata.json")).unwrap()).unwrap();
  if operation == "password" {
    tokio::runtime::Runtime::new()
      .unwrap()
      .block_on(change_profile_password(
        profile.id.to_string(),
        BEFORE.into(),
        AFTER.into(),
      ))
      .unwrap();
  } else {
    let key = derive_profile_key(BEFORE, profile.encryption_salt.as_deref().unwrap()).unwrap();
    let plain = live.with_file_name("working-copy");
    let baseline = decrypt_profile_dir(&key, live, &plain).unwrap().baseline;
    fs::write(plain.join("one"), b"new first file").unwrap();
    fs::write(plain.join("two"), b"new second file").unwrap();
    reencrypt_changed_files(&key, &plain, live, &[], &baseline).unwrap();
  }
  panic!("child passed the requested interruption point");
}

#[test]
fn process_death_preserves_a_complete_profile_and_matching_password() {
  if let Some(live) = std::env::var_os("MCBROWSER_TEST_STORE_PATH") {
    interrupt_child(
      Path::new(&live),
      &std::env::var("MCBROWSER_TEST_STORE_OP").unwrap(),
    );
    return;
  }
  let scratch = tempfile::tempdir().unwrap();
  let plaintext = scratch.path().join("input");
  fs::create_dir(&plaintext).unwrap();
  fs::write(plaintext.join("one"), b"first").unwrap();
  fs::write(plaintext.join("two"), b"second").unwrap();
  let salt = fresh_salt();
  let old = derive_profile_key(BEFORE, &salt).unwrap();
  for (operation, point, committed) in [
    ("password", "prepared", false),
    ("password", "previous", false),
    ("password", "installed", false),
    ("password", "committed", true),
    ("seal", "prepared", false),
    ("seal", "previous", false),
    ("seal", "installed", true),
  ] {
    let data = tempfile::tempdir_in(scratch.path()).unwrap();
    let live = save_fixture(data.path(), Uuid::new_v4(), &salt, &plaintext, &old);
    let mut child = Command::new(std::env::current_exe().unwrap())
      .args(["--exact", "profile::store_transaction::tests::process_death_preserves_a_complete_profile_and_matching_password", "--nocapture"])
      .env("MCBROWSER_DATA_DIR", data.path())
      .env("MCBROWSER_EPHEMERAL_ROOT", data.path().join("ram"))
      .env("MCBROWSER_TEST_STORE_PATH", &live)
      .env("MCBROWSER_TEST_STORE_OP", operation)
      .env("MCBROWSER_TEST_STORE_POINT", point)
      .spawn().unwrap();
    let ready = live.with_file_name("test-ready");
    let started = Instant::now();
    while !ready.exists() && started.elapsed() < Duration::from_secs(30) {
      assert!(
        child.try_wait().unwrap().is_none(),
        "{operation} exited before {point}"
      );
      std::thread::sleep(Duration::from_millis(20));
    }
    let locked = crate::app_dirs::lock_data_dir(data.path())
      .is_err_and(|e| e.kind() == io::ErrorKind::WouldBlock);
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(
      locked,
      "a second manager must not enter the profile directory"
    );
    let _restarted = crate::app_dirs::lock_data_dir(data.path()).unwrap();
    assert!(ready.exists(), "{operation} never reached {point}");

    for _ in 0..2 {
      recover_at_startup(&data.path().join("profiles")).unwrap();
    }
    assert!(!work_dir(&live).unwrap().exists());
    let saved: BrowserProfile =
      serde_json::from_slice(&fs::read(live.with_file_name("metadata.json")).unwrap()).unwrap();
    assert_eq!(saved.encryption_salt.as_deref(), Some(salt.as_str()));
    let key = if operation == "password" && committed {
      assert!(verify_key_against_dir(&old, &live).is_err());
      derive_profile_key(AFTER, saved.password_salt.as_deref().unwrap()).unwrap()
    } else {
      assert!(saved.password_salt.is_none());
      old
    };
    let out = data.path().join("restored");
    let restored = decrypt_profile_dir(&key, &live, &out).unwrap();
    assert_eq!(restored.unreadable, 0);
    assert_eq!(restored.baseline.len(), 2);
    let pair = (
      fs::read_to_string(out.join("one")).unwrap(),
      fs::read_to_string(out.join("two")).unwrap(),
    );
    if operation == "seal" && committed {
      assert_eq!(pair, ("new first file".into(), "new second file".into()));
    } else {
      assert_eq!(pair, ("first".into(), "second".into()));
    }
  }
}

#[test]
fn a_concurrent_metadata_edit_aborts_password_publication() {
  let data = tempfile::tempdir().unwrap();
  let _location = crate::app_dirs::set_test_data_dir(data.path().into());
  let before = BrowserProfile {
    id: Uuid::new_v4(),
    name: "original".into(),
    ..Default::default()
  };
  let mut after = before.clone();
  after.password_salt = Some(fresh_salt());
  after.password_protected = true;
  let live = before.get_profile_data_path(&data.path().join("profiles"));
  fs::create_dir_all(&live).unwrap();
  let metadata = live.with_file_name("metadata.json");
  fs::write(&metadata, serde_json::to_vec(&before).unwrap()).unwrap();
  fs::write(live.join("version"), "old").unwrap();
  let result = replace(&live, Some((&before, &after)), |next| {
    fs::write(next.join("version"), "new").unwrap();
    let mut edited = before.clone();
    edited.name = "renamed".into();
    fs::write(&metadata, serde_json::to_vec(&edited).unwrap()).unwrap();
    Ok(())
  });
  assert!(result.is_err());
  assert_eq!(fs::read_to_string(live.join("version")).unwrap(), "old");
  let saved: BrowserProfile = serde_json::from_slice(&fs::read(metadata).unwrap()).unwrap();
  assert_eq!(saved.name, "renamed");
  assert!(!saved.password_protected);
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "requires MCBROWSER_SMALL_TEST_VOLUME on a dedicated disk image of at most 64 MiB"]
fn full_volume_preserves_the_previous_seal_and_password() {
  use std::io::Write;
  let volume =
    PathBuf::from(std::env::var_os("MCBROWSER_SMALL_TEST_VOLUME").expect("dedicated test volume"));
  let df = Command::new("df")
    .args(["-k", "-P"])
    .arg(&volume)
    .output()
    .unwrap();
  assert!(df.status.success());
  let df = String::from_utf8(df.stdout).unwrap();
  let kib: usize = df
    .lines()
    .last()
    .unwrap()
    .split_whitespace()
    .nth(1)
    .unwrap()
    .parse()
    .unwrap();
  assert!(
    (8192..=65536).contains(&kib),
    "the test requires a dedicated 8–64 MiB volume"
  );
  let data = tempfile::tempdir_in(volume).unwrap();
  let _location = crate::app_dirs::set_test_data_dir(data.path().into());
  let plain = tempfile::tempdir().unwrap();
  let original = vec![0x51; 2 * 1024 * 1024];
  fs::write(plain.path().join("document"), &original).unwrap();
  let id = Uuid::new_v4();
  let salt = fresh_salt();
  let key = derive_profile_key(BEFORE, &salt).unwrap();
  let live = save_fixture(data.path(), id, &salt, plain.path(), &key);
  let copy = tempfile::tempdir().unwrap();
  let baseline = decrypt_profile_dir(&key, &live, copy.path())
    .unwrap()
    .baseline;
  let modified = vec![0x62; 3 * 1024 * 1024];
  fs::write(copy.path().join("document"), &modified).unwrap();

  let filler = data.path().join("fill");
  let mut file = fs::File::create_new(&filler).unwrap();
  let block = [0x43; 64 * 1024];
  let error = loop {
    if let Err(e) = file.write_all(&block).and_then(|_| file.sync_all()) {
      break e;
    }
  };
  assert_eq!(error.raw_os_error(), Some(libc::ENOSPC));
  // Leave room for the journal and directory entries but not the new snapshot.
  file
    .set_len(file.metadata().unwrap().len() - 512 * 1024)
    .unwrap();
  file.sync_all().unwrap();
  drop(file);
  let out_of_space = std::io::Error::from_raw_os_error(libc::ENOSPC).to_string();
  let seal = reencrypt_changed_files(&key, copy.path(), &live, &[], &baseline).unwrap_err();
  assert!(seal.to_string().contains(&out_of_space), "{seal}");
  let rt = tokio::runtime::Runtime::new().unwrap();
  let rotate = || change_profile_password(id.to_string(), BEFORE.into(), AFTER.into());
  let err = rt.block_on(rotate()).unwrap_err();
  assert!(err.contains(&out_of_space), "{err}");
  let restored = tempfile::tempdir().unwrap();
  assert_eq!(
    decrypt_profile_dir(&key, &live, restored.path())
      .unwrap()
      .unreadable,
    0
  );
  assert_eq!(
    fs::read(restored.path().join("document")).unwrap(),
    original
  );

  fs::remove_file(filler).unwrap();
  reencrypt_changed_files(&key, copy.path(), &live, &[], &baseline).unwrap();
  rt.block_on(rotate()).unwrap();
  let saved: BrowserProfile =
    serde_json::from_slice(&fs::read(live.with_file_name("metadata.json")).unwrap()).unwrap();
  assert_eq!(saved.encryption_salt.as_deref(), Some(salt.as_str()));
  let new_key = derive_profile_key(AFTER, saved.password_salt.as_deref().unwrap()).unwrap();
  assert_eq!(
    decrypt_profile_dir(&new_key, &live, restored.path())
      .unwrap()
      .unreadable,
    0
  );
  assert_eq!(
    fs::read(restored.path().join("document")).unwrap(),
    modified
  );
}
