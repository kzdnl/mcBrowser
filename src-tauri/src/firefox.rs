//! Interactive, unmodified Firefox with a separate native profile for each mcBrowser profile.
use crate::browser::BrowserEngineProvider;
use crate::profile::{BrowserProfile, ProfileManager};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::AsyncWriteExt;

type Error = Box<dyn std::error::Error + Send + Sync>;
pub const VERSION: &str = "161.0.1";
static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(target_os = "macos")]
const DIST: (&str, &str, &str) = (
  "mac/ru/Firefox%20161.0.1.dmg",
  "4b2560c9d6df50228b4dde0f9c72a36db3ea0f73e90e69f1573f955a6879bdf9",
  "Firefox.app/Contents/MacOS/firefox",
);
#[cfg(target_os = "windows")]
const DIST: (&str, &str, &str) = (
  "win64/ru/Firefox%20Setup%20161.0.1.exe",
  "316a87f2bfb5a1c1e64d58c7befcd0b671eabc793db76243a474b533c6c97592",
  "firefox.exe",
);
#[cfg(target_os = "linux")]
const DIST: (&str, &str, &str) = (
  "linux-x86_64/ru/firefox-161.0.1.tar.xz",
  "256847d98c4f140154646621d6543c9d5df9fe883fc6d831b22d5bd61a9b327d",
  "firefox",
);

fn system_binary() -> Option<PathBuf> {
  #[cfg(target_os = "macos")]
  let paths = vec![PathBuf::from(
    "/Applications/Firefox.app/Contents/MacOS/firefox",
  )];
  #[cfg(target_os = "windows")]
  let paths: Vec<_> = ["ProgramW6432", "ProgramFiles", "ProgramFiles(x86)"]
    .iter()
    .filter_map(std::env::var_os)
    .map(|p| PathBuf::from(p).join("Mozilla Firefox/firefox.exe"))
    .collect();
  #[cfg(target_os = "linux")]
  let paths = vec![
    PathBuf::from("/usr/bin/firefox"),
    PathBuf::from("/usr/bin/firefox-esr"),
  ];
  paths.into_iter().find(|p| p.is_file())
}

pub struct Firefox;
impl BrowserEngineProvider for Firefox {
  fn get_executable_path(&self, dir: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    system_binary()
      .or_else(|| {
        let bin = dir.join(DIST.2);
        bin.is_file().then_some(bin)
      })
      .ok_or_else(|| "Firefox is not installed yet".into())
  }
  fn is_version_downloaded(&self, _: &str, _: &Path) -> bool {
    self
      .get_executable_path(
        &crate::app_dirs::data_dir()
          .join("mozilla-firefox")
          .join(VERSION),
      )
      .is_ok()
  }
  fn prepare_executable(&self, _: &Path) -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
  }
}

async fn checked(command: &mut tokio::process::Command) -> Result<(), Error> {
  let output = command.output().await?;
  if !output.status.success() {
    return Err(
      format!(
        "Firefox installation failed ({}): {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
      )
      .into(),
    );
  }
  Ok(())
}

#[cfg(target_os = "macos")]
async fn unpack(archive: &Path, _: &Path, stage: &Path) -> Result<(), Error> {
  #[derive(serde::Deserialize)]
  struct Image {
    #[serde(rename = "system-entities")]
    entities: Vec<Entity>,
  }
  #[derive(serde::Deserialize)]
  struct Entity {
    #[serde(rename = "mount-point")]
    mount: Option<PathBuf>,
  }
  let attached = tokio::process::Command::new("/usr/bin/hdiutil")
    .args(["attach", "-readonly", "-nobrowse", "-plist"])
    .arg(archive)
    .output()
    .await?;
  if !attached.status.success() {
    return Err(
      format!(
        "Firefox disk image could not mount: {}",
        String::from_utf8_lossy(&attached.stderr)
      )
      .into(),
    );
  }
  let image: Image = plist::from_bytes(&attached.stdout)?;
  let mount = image
    .entities
    .into_iter()
    .find_map(|e| e.mount)
    .ok_or("The Firefox disk image did not mount a volume")?;
  let app = stage.join("Firefox.app");
  let copy = checked(
    tokio::process::Command::new("/usr/bin/ditto")
      .arg(mount.join("Firefox.app"))
      .arg(&app),
  )
  .await;
  let detach = checked(
    tokio::process::Command::new("/usr/bin/hdiutil")
      .arg("detach")
      .arg(&mount),
  )
  .await;
  copy?;
  detach?;
  checked(
    tokio::process::Command::new("/usr/bin/codesign")
      .args(["--verify", "--deep", "--strict"])
      .arg(app),
  )
  .await
}

#[cfg(target_os = "windows")]
async fn unpack(archive: &Path, work: &Path, stage: &Path) -> Result<(), Error> {
  let extraction = work.join("extracted");
  // Mozilla reads this switch from the raw command line. Quoting the entire
  // switch for a path with spaces opens the interactive installer instead.
  let mut command = tokio::process::Command::new(archive);
  command
    .current_dir(work)
    .arg("/ExtractDir=extracted")
    .kill_on_drop(true);
  tokio::time::timeout(Duration::from_secs(300), checked(&mut command))
    .await
    .map_err(|_| "Firefox extraction timed out. Try opening the profile again.")??;
  let core = extraction.join("core");
  let payload = if core.join(DIST.2).is_file() {
    core
  } else {
    extraction
  };
  tokio::fs::rename(payload, stage).await?;
  Ok(())
}

#[cfg(target_os = "linux")]
async fn unpack(archive: &Path, _: &Path, stage: &Path) -> Result<(), Error> {
  checked(
    tokio::process::Command::new("tar")
      .arg("-xJf")
      .arg(archive)
      .arg("--strip-components=1")
      .arg("-C")
      .arg(stage),
  )
  .await
}

async fn executable() -> Result<PathBuf, Error> {
  let bins = crate::app_dirs::data_dir().join("mozilla-firefox");
  let installed = bins.join(VERSION);
  let _install = INSTALL.lock().await;
  if let Ok(path) = Firefox.get_executable_path(&installed) {
    return Ok(path);
  }
  if cfg!(target_os = "linux") && !cfg!(target_arch = "x86_64") {
    return Err("Install Mozilla Firefox for this architecture and restart the profile.".into());
  }
  tokio::fs::create_dir_all(&bins).await?;
  let work = tempfile::Builder::new()
    .prefix(".install-")
    .tempdir_in(&bins)?;
  let archive = work.path().join(if cfg!(windows) {
    "FirefoxSetup.exe"
  } else {
    "package"
  });
  let stage = work.path().join("browser");
  #[cfg(not(target_os = "windows"))]
  tokio::fs::create_dir(&stage).await?;
  let url = format!(
    "https://archive.mozilla.org/pub/firefox/releases/{VERSION}/{}",
    DIST.0
  );
  let mut response = reqwest::Client::builder()
    .https_only(true)
    .timeout(Duration::from_secs(600))
    .build()?
    .get(url)
    .send()
    .await?
    .error_for_status()?;
  let mut file = tokio::fs::File::create(&archive).await?;
  let mut size = 0usize;
  while let Some(bytes) = response.chunk().await? {
    size += bytes.len();
    if size > 300 * 1024 * 1024 {
      return Err("Firefox distribution exceeds its size limit".into());
    }
    file.write_all(&bytes).await?;
  }
  file.flush().await?;
  drop(file);
  let file_path = archive.clone();
  if tokio::task::spawn_blocking(move || crate::checksum::sha256_file(&file_path)).await?? != DIST.1
  {
    return Err("Mozilla Firefox distribution checksum mismatch".into());
  }
  unpack(&archive, work.path(), &stage).await?;
  if !stage.join(DIST.2).is_file() {
    return Err("The verified Firefox package did not contain its executable".into());
  }
  tokio::fs::rename(stage, &installed).await?;
  Ok(installed.join(DIST.2))
}

fn data_path(profile: &BrowserProfile) -> PathBuf {
  crate::ephemeral_dirs::get_effective_profile_path(
    profile,
    &ProfileManager::instance().get_profiles_dir(),
  )
}

fn is_main_process(name: &OsStr, args: &[std::ffi::OsString], path: &Path) -> bool {
  let name = name.to_string_lossy().to_ascii_lowercase();
  matches!(name.as_str(), "firefox" | "firefox.exe" | "firefox-esr")
    && !args.iter().any(|a| a == "-contentproc")
    && args
      .windows(2)
      .any(|p| (p[0] == "-profile" || p[0] == "--profile") && Path::new(&p[1]) == path)
}

pub fn running(profile: &BrowserProfile) -> Option<u32> {
  use sysinfo::{ProcessRefreshKind, RefreshKind, UpdateKind};
  let path = data_path(profile);
  let system = crate::proxy_storage::process_table(
    RefreshKind::nothing().with_processes(
      ProcessRefreshKind::nothing()
        .with_cmd(UpdateKind::OnlyIfNotSet)
        .without_tasks(),
    ),
  );
  system
    .processes()
    .iter()
    .find(|(_, proc)| is_main_process(proc.name(), proc.cmd(), &path))
    .map(|(pid, _)| pid.as_u32())
}

async fn started_pid(
  child: &mut tokio::process::Child,
  _profile: &BrowserProfile,
) -> Result<u32, Error> {
  let pid = child.id().ok_or("Firefox did not return a process ID")?;
  #[cfg(windows)]
  if let Ok(status) = tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
    // The Windows launcher exits after handing this profile to the browser.
    if !status?.success() {
      return Err("Firefox could not start the selected profile".into());
    }
    return tokio::time::timeout(Duration::from_secs(20), async {
      loop {
        if let Some(browser_pid) = running(_profile) {
          return browser_pid;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
      }
    })
    .await
    .map_err(|_| "Firefox did not open the selected profile".into());
  }
  Ok(pid)
}

fn emit_state(profile: &BrowserProfile) {
  let _ = crate::events::emit("profile-updated", profile);
  let _ = crate::events::emit(
    "profile-running-changed",
    serde_json::json!({"id": profile.id, "is_running": profile.process_id.is_some()}),
  );
}

pub async fn launch(
  profile: &BrowserProfile,
  url: Option<String>,
) -> Result<BrowserProfile, Error> {
  let settings = crate::settings_manager::SettingsManager::instance()
    .load_settings()
    .map_err(|e| e.to_string())?;
  if settings.require_route_for_launch || settings.ask_route_for_launch {
    return Err("The connection policy requires a managed route or a route confirmation. Firefox uses the system connection.".into());
  }
  if profile.proxy_id.is_some()
    || profile.vpn_id.is_some()
    || profile.dns_server.is_some()
    || profile.dns_blocklist.is_some()
    || !profile.proxy_bypass_rules.is_empty()
    || profile.launch_hook.is_some()
    || profile.clear_on_close
    || profile.extension_group_id.is_some()
  {
    return Err("Firefox uses its native network, extension and history settings. Remove incompatible profile overrides before opening it.".into());
  }
  let explicit = url.is_some();
  let pages = crate::profile::manager::checked_start_urls(
    url
      .map(|u| vec![u])
      .unwrap_or_else(|| profile.start_urls.clone()),
  )?;
  let binary = executable().await?;
  let current = running(profile);
  let manager = ProfileManager::instance();
  let id = profile.id.to_string();
  if current.is_some() && !explicit {
    return manager.find_profile(&id).map_err(|e| e.to_string().into());
  }
  let path = if current.is_none() && profile.password_protected {
    let _sync = crate::sync::profile_sync_lock(&id).lock_owned().await;
    let protected = profile.clone();
    tokio::task::spawn_blocking(move || crate::profile::password::prepare_for_launch(&protected))
      .await??
  } else if current.is_none() && profile.ephemeral {
    let key = id.clone();
    tokio::task::spawn_blocking(move || crate::ephemeral_dirs::create_ephemeral_dir(&key)).await??
  } else {
    data_path(profile)
  };
  tokio::fs::create_dir_all(&path).await?;
  let mut command = tokio::process::Command::new(binary);
  if current.is_none() {
    // An ordinary launch must not hand the URL to another profile's window.
    command.arg("-new-instance");
  }
  command.arg("-profile").arg(&path);
  for page in pages {
    command.arg("-url").arg(page);
  }
  command
    .stdin(Stdio::null())
    .stdout(Stdio::null())
    .stderr(Stdio::null());
  if current.is_some() {
    if !tokio::time::timeout(Duration::from_secs(15), command.status())
      .await??
      .success()
    {
      return Err("Firefox could not open the link in this profile".into());
    }
    return manager.find_profile(&id).map_err(|e| e.to_string().into());
  }
  let started = async {
    let mut child = command.spawn()?;
    let pid = started_pid(&mut child, profile).await?;
    Ok::<_, Error>((child, pid))
  }
  .await;
  let (mut child, pid) = match started {
    Ok(started) => started,
    Err(error) => {
      if profile.password_protected {
        crate::profile::password::complete_after_quit_and_wait(profile).await;
      } else if profile.ephemeral {
        crate::ephemeral_dirs::remove_ephemeral_dir(&id);
      }
      return Err(error);
    }
  };
  let saved = manager
    .update_stored(&profile.id, |p| {
      p.process_id = Some(pid);
      p.last_launch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|t| t.as_secs());
      true
    })
    .map_err(|e| e.to_string());
  let saved = match saved {
    Ok(p) => p,
    Err(e) => {
      let _ = child.kill().await;
      return Err(e.into());
    }
  };
  tauri::async_runtime::spawn(async move {
    let _ = child.wait().await;
  });
  crate::profile::activity::launched(&id);
  crate::browser_runner::BROWSER_STARTED.notify_one();
  emit_state(&saved);
  Ok(saved)
}

pub async fn stop(profile: &BrowserProfile) -> Result<(), Error> {
  if let Some(pid) = running(profile) {
    #[cfg(target_os = "macos")]
    {
      let app = objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(
        i32::try_from(pid)?,
      )
      .ok_or("The Firefox process is no longer available")?;
      if !app.terminate() {
        return Err("Close the Firefox window to finish saving this profile.".into());
      }
    }
    #[cfg(target_os = "linux")]
    nix::sys::signal::kill(
      nix::unistd::Pid::from_raw(i32::try_from(pid)?),
      nix::sys::signal::Signal::SIGTERM,
    )?;
    #[cfg(windows)]
    checked(tokio::process::Command::new("taskkill").args(["/PID", &pid.to_string()])).await?;
    let until = tokio::time::Instant::now() + Duration::from_secs(20);
    while running(profile) == Some(pid) {
      if tokio::time::Instant::now() >= until {
        return Err(
          "Firefox is still saving the profile. Close the browser window and retry.".into(),
        );
      }
      tokio::time::sleep(Duration::from_millis(200)).await;
    }
  }
  let saved = ProfileManager::instance()
    .update_stored(&profile.id, |p| p.process_id.take().is_some())
    .map_err(|e| e.to_string())?;
  if saved.password_protected {
    crate::profile::password::complete_after_quit_and_wait(&saved).await;
  } else if saved.ephemeral {
    crate::ephemeral_dirs::remove_ephemeral_dir(&saved.id.to_string());
  }
  crate::profile::activity::stopped(&saved.id.to_string());
  emit_state(&saved);
  Ok(())
}
