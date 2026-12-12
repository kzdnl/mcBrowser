//! Only named browsing stores in a closed profile. In particular, History
//! contains downloads, Places contains bookmarks and site storage is also
//! used by extensions. None of those databases can be unlinked wholesale.

use crate::sync::manifest::linked;
use rusqlite::{config::DbConfig, Connection, OpenFlags};
use std::{fs, io, path::Path};

pub(super) fn clear(root: &Path, browser: &str) -> io::Result<()> {
  let parent = root.parent().ok_or(io::ErrorKind::InvalidInput)?;
  if !present(parent, true)? || !present(root, true)? {
    return Ok(());
  }
  if browser == "firefox" {
    return firefox(root);
  }
  if !crate::native_browser::supports(browser) {
    return Err(io::ErrorKind::Unsupported.into());
  }

  // Flat imports can coexist with a new Default created at first launch.
  chromium(root)?;
  for entry in fs::read_dir(root)? {
    let entry = entry?;
    if entry
      .file_name()
      .to_str()
      .is_some_and(super::is_profile_dir_name)
      && present(&entry.path(), true)?
    {
      chromium(&entry.path())?;
    }
  }
  Ok(())
}

fn present(path: &Path, directory: bool) -> io::Result<bool> {
  let meta = match fs::symlink_metadata(path) {
    Ok(meta) => meta,
    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
    Err(e) => return Err(e),
  };
  if linked(&meta) || (directory && !meta.is_dir()) || (!directory && !meta.is_file()) {
    return Err(io::ErrorKind::InvalidData.into());
  }
  Ok(true)
}

// In-place database writes must not change another profile's hard-linked file.
// Unlinking a regular file, by contrast, only removes the name in this profile.
fn database_file(path: &Path) -> io::Result<bool> {
  if !present(path, false)? {
    return Ok(false);
  }
  #[cfg(unix)]
  let multiple = std::os::unix::fs::MetadataExt::nlink(&fs::symlink_metadata(path)?) > 1;
  #[cfg(windows)]
  let multiple = {
    use std::os::windows::io::AsRawHandle;
    use windows::Win32::{
      Foundation::HANDLE,
      Storage::FileSystem::{GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION},
    };
    let file = fs::File::open(path)?;
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: file owns the live handle and info is writable for this call.
    unsafe { GetFileInformationByHandle(HANDLE(file.as_raw_handle()), &mut info) }
      .map_err(io::Error::other)?;
    info.nNumberOfLinks > 1
  };
  #[cfg(any(unix, windows))]
  if multiple {
    return Err(io::ErrorKind::InvalidData.into());
  }
  Ok(true)
}

fn files(dir: &Path, names: &[&str]) -> io::Result<()> {
  for name in names {
    let path = dir.join(name);
    if present(&path, false)? {
      fs::remove_file(path)?;
    }
  }
  Ok(())
}

fn directories(dir: &Path, names: &[&str]) -> io::Result<()> {
  for name in names {
    let path = dir.join(name);
    if present(&path, true)? {
      // remove_dir_all does not follow symlinks. Reject other Windows
      // reparse points as well, even inside browser-managed caches.
      #[cfg(windows)]
      {
        let mut pending = vec![path.clone()];
        while let Some(parent) = pending.pop() {
          for child in fs::read_dir(parent)? {
            let child = child?;
            let meta = fs::symlink_metadata(child.path())?;
            if linked(&meta) {
              return Err(io::ErrorKind::InvalidData.into());
            }
            if meta.is_dir() {
              pending.push(child.path());
            }
          }
        }
      }
      fs::remove_dir_all(path)?;
    }
  }
  Ok(())
}

const SIDECARS: &[&str] = &["-journal", "-wal", "-shm"];

fn discard_databases(dir: &Path, names: &[&str]) -> io::Result<()> {
  for name in names {
    files(dir, &[name])?;
    for suffix in SIDECARS {
      files(dir, &[&format!("{name}{suffix}")])?;
    }
  }
  Ok(())
}

fn edit(
  dir: &Path,
  name: &str,
  operation: impl FnOnce(&Connection) -> rusqlite::Result<()>,
) -> io::Result<()> {
  let path = dir.join(name);
  if !database_file(&path)? {
    return Ok(());
  }
  for suffix in SIDECARS {
    database_file(&dir.join(format!("{name}{suffix}")))?;
  }
  let update = || -> rusqlite::Result<()> {
    let mut db = Connection::open_with_flags(
      path,
      OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    // Imported profiles may contain triggers or foreign keys targeting unrelated tables.
    db.set_db_config(DbConfig::SQLITE_DBCONFIG_ENABLE_TRIGGER, false)?;
    db.execute_batch(
      "PRAGMA trusted_schema=OFF; PRAGMA foreign_keys=OFF; PRAGMA secure_delete=ON;",
    )?;
    let tx = db.transaction()?;
    operation(&tx)?;
    tx.commit()
  };
  update().map_err(io::Error::other)
}

fn empty_tables(db: &Connection, names: &[&str]) -> rusqlite::Result<()> {
  for name in names {
    if db.table_exists(None, *name)? {
      db.execute(&format!("DELETE FROM {name}"), [])?;
    }
  }
  Ok(())
}

fn places(db: &Connection) -> rusqlite::Result<()> {
  empty_tables(
    db,
    &[
      "moz_inputhistory",
      "moz_places_metadata",
      "moz_places_metadata_search_queries",
    ],
  )?;
  // Firefox displays downloaded files through TRANSITION_DOWNLOAD visits.
  db.execute("DELETE FROM moz_historyvisits WHERE visit_type <> 7", [])?;
  if db.table_exists(None, "moz_historyvisits_extra")? {
    db.execute("DELETE FROM moz_historyvisits_extra WHERE visit_id NOT IN (SELECT id FROM moz_historyvisits)", [])?;
  }
  db.execute_batch(
    "DELETE FROM moz_places WHERE foreign_count = 0
       AND (visit_count <> 0 OR last_visit_date IS NOT NULL OR typed <> 0)
       AND id NOT IN (SELECT fk FROM moz_bookmarks WHERE fk IS NOT NULL)
       AND id NOT IN (SELECT place_id FROM moz_historyvisits WHERE place_id IS NOT NULL)
       AND id NOT IN (SELECT place_id FROM moz_annos WHERE place_id IS NOT NULL)
       AND id NOT IN (SELECT place_id FROM moz_keywords WHERE place_id IS NOT NULL);
     UPDATE moz_places SET visit_count=0, last_visit_date=NULL, typed=0, frecency=-1
       WHERE visit_count <> 0 OR last_visit_date IS NOT NULL OR typed <> 0;",
  )?;
  for table in ["moz_places_extra", "moz_newtab_shortcuts_interaction"] {
    if db.table_exists(None, table)? {
      db.execute(
        &format!("DELETE FROM {table} WHERE place_id NOT IN (SELECT id FROM moz_places)"),
        [],
      )?;
    }
  }
  if db.column_exists(None, "moz_origins", "block_until_ms")? {
    db.execute(
      "DELETE FROM moz_origins WHERE block_until_ms IS NULL AND block_pages_until_ms IS NULL
       AND id NOT IN (SELECT origin_id FROM moz_places WHERE origin_id IS NOT NULL)",
      [],
    )?;
  }
  Ok(())
}

fn firefox(dir: &Path) -> io::Result<()> {
  edit(dir, "places.sqlite", places)?;
  discard_databases(
    dir,
    &["cookies.sqlite", "bounce-tracking-protection.sqlite"],
  )?;
  files(
    dir,
    &[
      "sessionstore.jsonlz4",
      "sessionstore.js",
      "sessionstore.bak",
      "sessionCheckpoints.json",
    ],
  )?;
  directories(
    dir,
    &[
      "sessionstore-backups",
      "cache2",
      "Cache",
      "OfflineCache",
      "thumbnails",
    ],
  )?;

  // Gecko stores both LocalStorage and IndexedDB below the origin. Leave
  // moz-extension+++*, browser-internal origins and unknown layouts alone.
  let storage = dir.join("storage");
  if present(&storage, true)? {
    for repo in ["default", "temporary", "permanent"] {
      let parent = storage.join(repo);
      if present(&parent, true)? {
        for entry in fs::read_dir(&parent)? {
          let name = entry?.file_name();
          if let Some(name) = name
            .to_str()
            .filter(|n| n.starts_with("https+++") || n.starts_with("http+++"))
          {
            directories(&parent, &[name])?;
          }
        }
      }
    }
    edit(&storage, "ls-archive.sqlite", old_firefox_storage)?;
  }
  edit(dir, "webappsstore.sqlite", old_firefox_storage)?;
  edit(dir, "storage.sqlite", |db| {
    if db.table_exists(None, "origin")? {
      db.execute(
        "DELETE FROM origin WHERE origin LIKE 'https://%' OR origin LIKE 'http://%'",
        [],
      )?;
      db.execute("UPDATE cache SET valid=0", [])?;
    }
    Ok(())
  })
}

fn old_firefox_storage(db: &Connection) -> rusqlite::Result<()> {
  if db.table_exists(None, "webappsstore2")? {
    db.execute(
      "DELETE FROM webappsstore2 WHERE originKey LIKE '%:http:%' OR originKey LIKE '%:https:%'",
      [],
    )?;
  }
  Ok(())
}

fn chromium(dir: &Path) -> io::Result<()> {
  edit(dir, "History", |db| {
    empty_tables(
      db,
      &[
        "urls",
        "visits",
        "visited_links",
        "visit_source",
        "keyword_search_terms",
        "segments",
        "segment_usage",
        "content_annotations",
        "context_annotations",
        "clusters",
        "clusters_and_visits",
        "cluster_keywords",
        "cluster_visit_duplicates",
        "journey_history_entries",
        "journey_continuation_queries",
      ],
    )
  })?;

  let network = dir.join("Network");
  for parent in [dir, network.as_path()] {
    if present(parent, true)? {
      discard_databases(
        parent,
        &["Cookies", "Device Bound Sessions", "Trust Tokens"],
      )?;
    }
  }
  discard_databases(
    dir,
    &[
      "SessionStorage",
      "Top Sites",
      "Shortcuts",
      "Network Action Predictor",
    ],
  )?;
  files(
    dir,
    &[
      "Current Session",
      "Current Tabs",
      "Last Session",
      "Last Tabs",
      "Visited Links",
    ],
  )?;
  directories(
    dir,
    &[
      "Sessions",
      "Sessions_Encrypted",
      "Session Storage",
      "Cache",
      "Code Cache",
      "GPUCache",
      "DawnWebGPUCache",
      "ShaderCache",
      "GrShaderCache",
      "GraphiteDawnCache",
      "GPUPersistentCache",
    ],
  )?;
  edit(dir, "LocalStorage", |db| {
    db.execute_batch(
      "DELETE FROM map_entries WHERE map_id IN (
         SELECT row_id FROM maps WHERE CAST(storage_key AS TEXT) LIKE 'https://%'
                                OR CAST(storage_key AS TEXT) LIKE 'http://%');
       DELETE FROM maps WHERE CAST(storage_key AS TEXT) LIKE 'https://%'
                           OR CAST(storage_key AS TEXT) LIKE 'http://%';",
    )
  })?;
  for subdir in ["IndexedDB", "Local Storage"] {
    let parent = dir.join(subdir);
    if present(&parent, true)? {
      for entry in fs::read_dir(&parent)? {
        let name = entry?.file_name();
        let Some(name) = name.to_str() else { continue };
        if name.starts_with("https_") || name.starts_with("http_") {
          if subdir == "IndexedDB" {
            directories(&parent, &[name])?;
          } else if name.ends_with(".localstorage") {
            discard_databases(&parent, &[name])?;
          }
        }
      }
      if subdir == "Local Storage" {
        old_chromium_storage(&parent.join("leveldb"))?;
      }
    }
  }
  chromium_buckets(dir)
}

// Storage Buckets also hold IndexedDB and Cache API entries. Bucket numbers
// are shared with extensions. Only use IDs associated with web origins, and
// keep the quota registry itself (other storage may refer to those IDs).
fn chromium_buckets(dir: &Path) -> io::Result<()> {
  let storage = dir.join("WebStorage");
  if !present(&storage, true)? {
    return Ok(());
  }
  let mut buckets = vec![];
  edit(&storage, "QuotaManager", |db| {
    if db.table_exists(None, "buckets")? {
      let mut query = db.prepare(
        "SELECT id, storage_key FROM buckets
         WHERE storage_key LIKE 'https://%' OR storage_key LIKE 'http://%'",
      )?;
      for row in query.query_map([], |row| {
        Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
      })? {
        buckets.push(row?);
      }
    }
    Ok(())
  })?;
  let worker = dir.join("Service Worker");
  let cache = worker.join("CacheStorage");
  let shared_cache = present(&worker, true)? && present(&cache, true)?;
  for (id, key) in buckets {
    let bucket = storage.join(id.to_string());
    if present(&bucket, true)? {
      directories(&bucket, &["IndexedDB", "CacheStorage"])?;
    }
    if shared_cache {
      // The unpartitioned default cache directory uses Chromium's disk
      // identifier (SHA-1 of scheme_host_port, with 0 for the default port).
      let Ok(url) = url::Url::parse(&key) else {
        continue;
      };
      let Some(host) = url.host_str() else { continue };
      let origin = format!(
        "{}_{}_{}",
        url.scheme(),
        host.replace(':', "_"),
        url.port().unwrap_or(0)
      );
      let hash = ring::digest::digest(&ring::digest::SHA1_FOR_LEGACY_USE_ONLY, origin.as_bytes());
      let name: String = hash.as_ref().iter().map(|b| format!("{b:02x}")).collect();
      directories(&cache, &[&name])?;
    }
  }
  Ok(())
}

fn old_chromium_storage(dir: &Path) -> io::Result<()> {
  use rusty_leveldb::{CompressorId, LdbIterator, Options, WriteBatch, DB};
  if !present(dir, true)? || !database_file(&dir.join("CURRENT"))? {
    return Ok(());
  }
  for entry in fs::read_dir(dir)? {
    database_file(&entry?.path())?;
  }
  // CURRENT is joined to the database path by the LevelDB reader.
  let current = dir.join("CURRENT");
  if fs::symlink_metadata(&current)?.len() > 32 {
    return Err(io::ErrorKind::InvalidData.into());
  }
  let current = fs::read_to_string(current)?;
  if !current
    .strip_prefix("MANIFEST-")
    .and_then(|v| v.strip_suffix('\n'))
    .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()))
  {
    return Err(io::ErrorKind::InvalidData.into());
  }
  let mut db = DB::open(
    dir,
    Options {
      create_if_missing: false,
      paranoid_checks: true,
      compressor: rusty_leveldb::compressor::SnappyCompressor::ID,
      ..Options::default()
    },
  )
  .map_err(io::Error::other)?;
  let mut iter = db.new_iter().map_err(io::Error::other)?;
  let mut batch = WriteBatch::default();
  while iter.advance() {
    let (key, _) = iter.current().ok_or(io::ErrorKind::InvalidData)?;
    if [b"_".as_slice(), b"META:", b"METAACCESS:"]
      .iter()
      .any(|prefix| {
        key
          .strip_prefix(*prefix)
          .is_some_and(|v| v.starts_with(b"https://") || v.starts_with(b"http://"))
      })
    {
      batch.delete(&key);
    }
  }
  drop(iter);
  if batch.count() != 0 {
    db.write(batch, true).map_err(io::Error::other)?;
  }
  db.close().map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
  use super::*;

  fn seed(root: &Path, names: &[&str]) {
    for name in names {
      let path = root.join(name);
      fs::create_dir_all(path.parent().unwrap()).unwrap();
      fs::write(path, b"fixture").unwrap();
    }
  }

  fn verify(root: &Path, removed: &[&str], kept: &[&str]) {
    for name in removed {
      assert!(!root.join(name).try_exists().unwrap(), "{name}");
    }
    for name in kept {
      assert_eq!(fs::read(root.join(name)).unwrap(), b"fixture", "{name}");
    }
  }

  fn count(path: &Path, table: &str) -> i64 {
    Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)
      .unwrap()
      .query_row(&format!("SELECT count(*) FROM {table}"), [], |r| r.get(0))
      .unwrap()
  }

  #[test]
  fn chromium_preserves_downloads_passwords_extensions_and_unknown_files() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let kept = [
      "Preferences",
      "Local State",
      "Default/Bookmarks",
      "Default/Bookmarks.bak",
      "Default/Login Data",
      "Default/Secure Preferences",
      "Default/Extension State/item",
      "Default/Local Extension Settings/key",
      "Default/IndexedDB/chrome-extension_abc_0.indexeddb.leveldb/value",
      "Default/.mcbrowser-rtc.json",
      "Default/downloads/file",
      "Default/Network/unknown",
      "Unrelated/Cookies",
    ];
    let removed = [
      "Cookies",
      "Default/Network/Cookies",
      "Default/Network/Cookies-wal",
      "Default/Cookies-journal",
      "Default/Cache/item",
      "Default/IndexedDB/https_example.org_0/db",
      "Default/IndexedDB/http_example.org_0.indexeddb.leveldb/item",
      "Profile 3/Sessions/session",
      "Default/Sessions_Encrypted/tab",
      "Default/Session Storage/item",
      "Profile 3/Local Storage/http_example.org_0.localstorage",
      "Profile 3/Current Tabs",
    ];
    seed(&dir, &kept);
    seed(&dir, &removed);
    let history = dir.join("Default/History");
    Connection::open(&history)
      .unwrap()
      .execute_batch(
        "CREATE TABLE urls(id); INSERT INTO urls VALUES(1);
       CREATE TABLE visits(id); INSERT INTO visits VALUES(1);
       CREATE TABLE downloads(id); INSERT INTO downloads VALUES(1);
       CREATE TRIGGER unrelated AFTER DELETE ON visits BEGIN DELETE FROM downloads; END;",
      )
      .unwrap();
    let storage = dir.join("Default/LocalStorage");
    Connection::open(&storage).unwrap().execute_batch(
      "CREATE TABLE maps(row_id, storage_key);
       INSERT INTO maps VALUES(1, CAST('https://example.org/' AS BLOB)),(2, 'chrome-extension://abc/');
       CREATE TABLE map_entries(map_id); INSERT INTO map_entries VALUES(1),(2);"
    ).unwrap();
    for browser in ["chromium", "chrome"] {
      clear(&dir, browser).unwrap();
    }
    verify(&dir, &removed, &kept);
    assert_eq!(count(&history, "visits"), 0);
    assert_eq!(count(&history, "urls"), 0);
    assert_eq!(count(&history, "downloads"), 1);
    assert_eq!(count(&storage, "maps WHERE row_id=2"), 1);
    assert_eq!(count(&storage, "map_entries"), 1);
  }

  #[test]
  fn firefox_keeps_bookmarked_places_and_downloads_but_no_browsing_history() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let kept = [
      "prefs.js",
      "user.js",
      "logins.db",
      "key4.db",
      "extensions/addon",
      "storage/default/moz-extension+++abc/idb/data",
      "storage/default/unknown/data",
      "bookmarkbackups/bookmarks",
      "Downloads/file",
    ];
    let removed = [
      "storage/default/https+++example.org/ls/data.sqlite",
      "storage/default/http+++example.org+1234/idb/db",
      "cookies.sqlite",
      "cookies.sqlite-wal",
      "sessionstore.jsonlz4",
      "sessionstore-backups/recovery.jsonlz4",
      "cache2/entries/cached",
    ];
    seed(&dir, &kept);
    seed(&dir, &removed);
    let history = dir.join("places.sqlite");
    Connection::open(&history).unwrap().execute_batch(
      "PRAGMA journal_mode=WAL;
       CREATE TABLE moz_places(id, foreign_count, visit_count, last_visit_date, typed, frecency);
       INSERT INTO moz_places VALUES(1,0,1,1,1,100),(2,0,1,1,1,100),(3,0,0,1,0,0);
       CREATE TABLE moz_bookmarks(fk); INSERT INTO moz_bookmarks VALUES(1),(NULL);
       CREATE TABLE moz_keywords(place_id);
       CREATE TABLE moz_annos(place_id);
       CREATE TABLE moz_historyvisits(id, place_id, visit_type);
       INSERT INTO moz_historyvisits VALUES(10,1,1),(11,2,1),(12,3,7);
       CREATE TABLE moz_historyvisits_extra(visit_id); INSERT INTO moz_historyvisits_extra VALUES(11),(12);
       CREATE TABLE moz_newtab_shortcuts_interaction(place_id); INSERT INTO moz_newtab_shortcuts_interaction VALUES(1),(2);"
    ).unwrap();
    clear(&dir, "firefox").unwrap();
    verify(&dir, &removed, &kept);
    assert_eq!(
      count(&history, "moz_historyvisits WHERE visit_type <> 7"),
      0
    );
    assert_eq!(count(&history, "moz_historyvisits_extra"), 1);
    assert_eq!(count(&history, "moz_newtab_shortcuts_interaction"), 1);
    assert_eq!(count(&history, "moz_places WHERE id=2"), 0);
    assert_eq!(
      count(
        &history,
        "moz_bookmarks JOIN moz_places ON fk=id WHERE visit_count = 0 AND last_visit_date IS NULL"
      ),
      1
    );
    assert_eq!(count(&history, "moz_historyvisits WHERE visit_type=7"), 1);
  }

  #[test]
  fn unknown_places_schema_rolls_back_without_deleting_bookmarks_or_visits() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let history = dir.join("places.sqlite");
    Connection::open(&history)
      .unwrap()
      .execute_batch(
        "CREATE TABLE moz_historyvisits(visit_type); INSERT INTO moz_historyvisits VALUES(1);
       CREATE TABLE moz_bookmarks(fk); INSERT INTO moz_bookmarks VALUES(1);",
      )
      .unwrap();
    assert!(clear(&dir, "firefox").is_err());
    assert_eq!(count(&history, "moz_historyvisits"), 1);
    assert_eq!(count(&history, "moz_bookmarks"), 1);
  }

  #[test]
  fn bucket_and_cache_cleanup_is_scoped_to_web_origins() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let kept = [
      "WebStorage/2/IndexedDB/data",
      "WebStorage/3/another-file",
      "Service Worker/Database/key",
      "Service Worker/CacheStorage/unknown/item",
    ];
    let removed = [
      "WebStorage/3/IndexedDB/data",
      "WebStorage/3/CacheStorage/data",
      "Service Worker/CacheStorage/f60f8a0f9b311a7e122e3085bb8fa41e439ba7fc/index.txt",
    ];
    seed(&dir, &kept);
    seed(&dir, &removed);
    Connection::open(dir.join("WebStorage/QuotaManager"))
      .unwrap()
      .execute_batch(
        "CREATE TABLE buckets(id, storage_key);
       INSERT INTO buckets VALUES(2, 'chrome-extension://abc/'),(3, 'http://127.0.0.1:51389/');",
      )
      .unwrap();
    clear(&dir, "chromium").unwrap();
    verify(&dir, &removed, &kept);
  }

  #[test]
  fn legacy_leveldb_keeps_extension_local_storage() {
    use rusty_leveldb::{Options, DB};
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let store = dir.join("Default/Local Storage/leveldb");
    fs::create_dir_all(&store).unwrap();
    let site = b"_https://example.org\0key";
    let addon = b"_chrome-extension://abc\0key";
    let meta = b"META:https://example.org";
    {
      let mut db = DB::open(&store, Options::default()).unwrap();
      for key in [site.as_slice(), addon, meta] {
        db.put(key, b"fixture").unwrap();
      }
      db.close().unwrap();
    }
    clear(&dir, "edge").unwrap();
    let mut db = DB::open(&store, Options::default()).unwrap();
    assert!(db.get(site).is_none());
    assert!(db.get(meta).is_none());
    assert!(db.get(addon).is_some());
  }

  #[cfg(unix)]
  #[test]
  fn linked_parents_stores_and_database_sidecars_never_reach_another_profile() {
    use std::os::unix::fs::symlink;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let target = dir.join("safe");
    seed(&target, &["profile/Cookies", "Cookies", "History"]);
    for location in [
      "uuid",
      "uuid/profile",
      "uuid/profile/Default",
      "uuid/profile/Network",
      "uuid/profile/Cache",
      "uuid/profile/History-wal",
    ] {
      let link = dir.join(location);
      fs::create_dir_all(link.parent().unwrap()).unwrap();
      symlink(&target, &link).unwrap();
      if location.ends_with("-wal") {
        Connection::open(dir.join("uuid/profile/History")).unwrap();
      }
      assert!(
        clear(&dir.join("uuid/profile"), "chrome").is_err(),
        "{location}"
      );
      fs::remove_file(link).unwrap();
    }
    verify(&target, &[], &["profile/Cookies", "Cookies", "History"]);
  }

  #[test]
  fn sqlite_update_cannot_follow_a_hard_link_to_another_profile() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap();
    let target = dir.join("unrelated");
    Connection::open(&target)
      .unwrap()
      .execute_batch("CREATE TABLE urls(id); INSERT INTO urls VALUES(1)")
      .unwrap();
    fs::hard_link(&target, dir.join("History")).unwrap();
    assert!(clear(&dir, "chromium").is_err());
    assert_eq!(count(&target, "urls"), 1);
  }
}
