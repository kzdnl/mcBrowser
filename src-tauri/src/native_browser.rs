//! Local interactive browsers with a separate on-disk directory per profile.
pub mod chromium;
pub mod network;
use crate::browser::BrowserEngineProvider;
use crate::profile::{clear_on_close, BrowserProfile, ProfileManager};
use chromium::ChromiumBrowser;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tauri::Manager;
#[cfg(target_os = "linux")]
use tokio::io::AsyncWriteExt;

type Error = Box<dyn std::error::Error + Send + Sync>;
static INSTALL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(serde::Deserialize)]
struct Distribution {
  archive: String,
  sha256: String,
  #[cfg(target_os = "linux")]
  url: String,
}

#[derive(serde::Deserialize)]
struct Packages {
  #[serde(rename = "firefoxVersion")]
  version: String,
  #[cfg_attr(target_os = "macos", serde(rename = "darwin"))]
  #[cfg_attr(target_os = "windows", serde(rename = "win32"))]
  #[cfg_attr(target_os = "linux", serde(rename = "linux"))]
  firefox: Distribution,
  #[cfg(not(target_os = "linux"))]
  #[serde(rename = "chromiumVersion")]
  chromium_version: String,
  #[cfg(not(target_os = "linux"))]
  #[cfg_attr(target_os = "macos", serde(rename = "chromiumMac"))]
  #[cfg_attr(windows, serde(rename = "chromiumWindows"))]
  chromium: Distribution,
}

static PACKAGES: std::sync::LazyLock<Packages> = std::sync::LazyLock::new(|| {
  serde_json::from_str(include_str!("../../packaging/desktop-runtimes.json"))
    .expect("valid pinned browser distributions")
});

#[cfg(target_os = "macos")]
const EXECUTABLE: &str = "Firefox.app/Contents/MacOS/firefox";
#[cfg(target_os = "windows")]
const EXECUTABLE: &str = "firefox.exe";
#[cfg(target_os = "linux")]
const EXECUTABLE: &str = "firefox";

pub struct Firefox;
impl BrowserEngineProvider for Firefox {
  fn get_executable_path(&self, dir: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    #[cfg(target_os = "linux")]
    for path in ["/usr/bin/firefox", "/usr/bin/firefox-esr"] {
      if Path::new(path).is_file() {
        return Ok(PathBuf::from(path));
      }
    }
    let bin = dir.join(EXECUTABLE);
    if bin.is_file() {
      Ok(bin)
    } else {
      Err("The profile browser has not been unpacked yet".into())
    }
  }
  fn is_version_downloaded(&self, _: &str, _: &Path) -> bool {
    self
      .get_executable_path(
        &crate::app_dirs::data_dir()
          .join("mozilla-firefox")
          .join(&PACKAGES.version),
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
  let app = crate::extraction::Extractor::instance()
    .extract_dmg(archive, stage, None)
    .await?;
  if app != stage.join("Firefox.app") {
    return Err("The verified disk image did not contain Firefox.app".into());
  }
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
  let payload = if core.join(EXECUTABLE).is_file() {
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

#[cfg(target_os = "linux")]
async fn download_linux_archive(archive: &Path) -> Result<(), Error> {
  let mut response = reqwest::Client::builder()
    .https_only(true)
    .timeout(Duration::from_secs(600))
    .build()?
    .get(&PACKAGES.firefox.url)
    .send()
    .await?
    .error_for_status()?;
  let mut file = tokio::fs::File::create(archive).await?;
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
  Ok(())
}

async fn executable(resources: &Path) -> Result<PathBuf, Error> {
  let bins = crate::app_dirs::data_dir().join("mozilla-firefox");
  let installed = bins.join(&PACKAGES.version);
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
  let stage = work.path().join("browser");
  #[cfg(not(target_os = "windows"))]
  tokio::fs::create_dir(&stage).await?;
  #[cfg(target_os = "linux")]
  let archive = {
    let _ = resources;
    let file = work.path().join(&PACKAGES.firefox.archive);
    download_linux_archive(&file).await?;
    file
  };
  #[cfg(not(target_os = "linux"))]
  let archive = resources
    .join("runtime/firefox")
    .join(&PACKAGES.firefox.archive);
  verify_archive(&archive, &PACKAGES.firefox.sha256).await?;
  unpack(&archive, work.path(), &stage).await?;
  if !stage.join(EXECUTABLE).is_file() {
    return Err("The verified Firefox package did not contain its executable".into());
  }
  tokio::fs::rename(stage, &installed).await?;
  Ok(installed.join(EXECUTABLE))
}

async fn verify_archive(archive: &Path, expected: &str) -> Result<(), Error> {
  let file = archive.to_path_buf();
  if tokio::task::spawn_blocking(move || crate::checksum::sha256_file(&file)).await?? != expected {
    return Err("The bundled browser distribution failed its checksum check".into());
  }
  Ok(())
}

pub fn supports(id: &str) -> bool {
  id == "firefox" || ChromiumBrowser::from_id(id).is_some()
}

#[derive(serde::Serialize)]
pub struct BrowserChoice {
  id: &'static str,
  name: &'static str,
  bundled: bool,
}

#[tauri::command]
pub fn available_profile_browsers() -> Vec<BrowserChoice> {
  let mut result = vec![BrowserChoice {
    id: "firefox",
    name: "Firefox",
    bundled: !cfg!(target_os = "linux"),
  }];
  result.extend(
    ChromiumBrowser::ALL
      .into_iter()
      .filter(|browser| browser.bundled() || browser.installed().is_some())
      .map(|browser| BrowserChoice {
        id: browser.id(),
        name: browser.name(),
        bundled: browser.bundled(),
      }),
  );
  result
}

fn data_path(profile: &BrowserProfile) -> PathBuf {
  crate::ephemeral_dirs::get_effective_profile_path(
    profile,
    &ProfileManager::instance().get_profiles_dir(),
  )
}

fn is_main_process(browser: &str, name: &OsStr, args: &[std::ffi::OsString], path: &Path) -> bool {
  if ChromiumBrowser::from_id(browser).is_some() {
    // All Chromium children carry --type. Some also inherit the profile directory.
    let mut profile_arg = std::ffi::OsString::from("--user-data-dir=");
    profile_arg.push(path);
    return args.contains(&profile_arg)
      && !args
        .iter()
        .any(|arg| arg.to_string_lossy().starts_with("--type="))
      && name
        .to_string_lossy()
        .to_ascii_lowercase()
        .contains(match browser {
          "edge" => {
            if cfg!(target_os = "macos") {
              "edge"
            } else {
              "msedge"
            }
          }
          "brave" => "brave",
          "yandex" => {
            if cfg!(windows) {
              "browser"
            } else {
              "yandex"
            }
          }
          "vivaldi" => "vivaldi",
          "chromium" if cfg!(target_os = "macos") => "chromium",
          "chromium" if cfg!(target_os = "linux") => "chrom",
          _ => "chrome",
        });
  }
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
    .find(|(_, proc)| is_main_process(&profile.browser, proc.name(), proc.cmd(), &path))
    .map(|(pid, _)| pid.as_u32())
}

/// Raise the local window belonging to this profile's actual browser process.
pub async fn show_window(
  _handle: &tauri::AppHandle,
  profile: &BrowserProfile,
) -> Result<(), String> {
  let pid = running(profile).ok_or_else(|| crate::backend_error("PROFILE_NOT_RUNNING"))?;
  #[cfg(target_os = "macos")]
  let raised = {
    use objc2_app_kit::{NSApplication, NSApplicationActivationOptions, NSRunningApplication};
    let (result, raised) = tokio::sync::oneshot::channel();
    _handle
      .run_on_main_thread(move || {
        let focused = NSRunningApplication::runningApplicationWithProcessIdentifier(pid as i32)
          .is_some_and(|target| {
            target.unhide();
            let options = NSApplicationActivationOptions::ActivateAllWindows;
            if target.isActive() {
              return true;
            }
            if objc2::available!(macos = 14.0) {
              let main = objc2::MainThreadMarker::new().expect("AppKit main thread");
              NSApplication::sharedApplication(main).yieldActivationToApplication(&target);
              target.activateFromApplication_options(
                &NSRunningApplication::currentApplication(),
                options,
              )
            } else {
              target.activateWithOptions(options)
            }
          });
        let _ = result.send(focused);
      })
      .map_err(|_| crate::backend_error("PROFILE_WINDOW_UNAVAILABLE"))?;
    raised.await.unwrap_or(false)
  };
  #[cfg(windows)]
  let raised = raise_windows_window(pid);
  #[cfg(target_os = "linux")]
  let raised = tokio::process::Command::new("xdotool")
    .args([
      "search",
      "--onlyvisible",
      "--pid",
      &pid.to_string(),
      "windowactivate",
    ])
    .status()
    .await
    .is_ok_and(|status| status.success());
  raised
    .then_some(())
    .ok_or_else(|| crate::backend_error("PROFILE_WINDOW_UNAVAILABLE"))
}

#[cfg(windows)]
fn raise_windows_window(pid: u32) -> bool {
  use windows::core::BOOL;
  use windows::Win32::Foundation::{HWND, LPARAM};
  use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetLastActivePopup, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SetForegroundWindow, ShowWindow, SW_RESTORE,
  };
  struct Search {
    pid: u32,
    window: Option<HWND>,
  }
  unsafe extern "system" fn visit(window: HWND, data: LPARAM) -> BOOL {
    // EnumWindows calls back synchronously while the stack search is alive.
    let search = unsafe { &mut *(data.0 as *mut Search) };
    let mut owner = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
    if owner == search.pid && unsafe { IsWindowVisible(window) }.as_bool() {
      search.window = Some(window);
      return false.into();
    }
    true.into()
  }
  let mut search = Search { pid, window: None };
  unsafe {
    let _ = EnumWindows(Some(visit), LPARAM((&mut search as *mut Search) as isize));
    search.window.is_some_and(|window| {
      if IsIconic(window).as_bool() {
        let _ = ShowWindow(window, SW_RESTORE);
      }
      let popup = GetLastActivePopup(window);
      let target = if IsWindowVisible(popup).as_bool() {
        popup
      } else {
        window
      };
      SetForegroundWindow(target).as_bool()
    })
  }
}

async fn started_pid(
  child: &mut tokio::process::Child,
  _profile: &BrowserProfile,
) -> Result<u32, Error> {
  let pid = child
    .id()
    .ok_or("The browser did not return a process ID")?;
  #[cfg(windows)]
  if let Ok(status) = tokio::time::timeout(Duration::from_secs(2), child.wait()).await {
    // The Windows launcher exits after handing this profile to the browser.
    if !status?.success() {
      return Err("The browser could not start the selected profile".into());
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
    .map_err(|_| "The browser did not open the selected profile".into());
  }
  Ok(pid)
}

fn emit_state(profile: &BrowserProfile) {
  let _ = crate::events::emit("profile-updated", profile);
  let _ = crate::events::emit_empty("profiles-changed");
  let _ = crate::events::emit(
    "profile-running-changed",
    serde_json::json!({"id": profile.id, "is_running": profile.process_id.is_some()}),
  );
}

pub async fn launch(
  app: &tauri::AppHandle,
  profile: &BrowserProfile,
  url: Option<String>,
  gate: &crate::launch_gate::FingerprintGate,
) -> Result<BrowserProfile, Error> {
  let manager = ProfileManager::instance();
  let id = profile.id.to_string();
  let sync = crate::sync::profile_sync_lock(&id).lock_owned().await;
  let stored = manager
    .find_profile(&id)
    .map_err(|_| crate::backend_error("PROFILE_NOT_FOUND"))?;
  if !network::same_launch(profile, &stored) {
    return Err(crate::backend_error("LAUNCH_CANCELLED").into());
  }
  let profile = &stored;
  if profile.launch_hook.is_some() || profile.extension_group_id.is_some() {
    return Err("Remove the launch hook or extension group in the profile settings before opening this browser.".into());
  }
  let explicit = url.is_some();
  let pages = crate::profile::manager::checked_start_urls(
    url
      .map(|u| vec![u])
      .unwrap_or_else(|| profile.start_urls.clone()),
  )?;
  let resources = app.path().resource_dir()?;
  let chromium = ChromiumBrowser::from_id(&profile.browser);
  let binary = match chromium {
    Some(engine) => engine.executable(&resources).await?,
    None => executable(&resources).await?,
  };
  let current = running(profile);
  if current.is_some() && !explicit {
    return manager.find_profile(&id).map_err(|e| e.to_string().into());
  }
  if current.is_none() {
    clear_on_close::finish_locked(profile).await?;
  }
  let (port, mut route) = network::prepare(app, profile, current, gate).await?;
  let latest = manager
    .find_profile(&id)
    .map_err(|_| crate::backend_error("PROFILE_NOT_FOUND"))?;
  if !network::same_launch(profile, &latest) || crate::browser_runner::launch_cancelled(&id) {
    return Err(crate::backend_error("LAUNCH_CANCELLED").into());
  }
  let path = if current.is_none() && profile.password_protected {
    let protected = profile.clone();
    tokio::task::spawn_blocking(move || crate::profile::password::prepare_for_launch(&protected))
      .await??
  } else if current.is_none() && profile.ephemeral {
    let key = id.clone();
    tokio::task::spawn_blocking(move || crate::ephemeral_dirs::create_ephemeral_dir(&key)).await??
  } else {
    data_path(profile)
  };
  let mut command = tokio::process::Command::new(&binary);
  if chromium.is_some() {
    let mut profile_dir = std::ffi::OsString::from("--user-data-dir=");
    profile_dir.push(&path);
    command.arg(profile_dir).args([
      "--no-first-run",
      "--no-default-browser-check",
      "--disable-background-mode",
    ]);
    if let Some(port) = port {
      network::chromium(&mut command, port);
    }
    if current.is_some() {
      command.args(&pages);
    }
  } else {
    if current.is_none() {
      command.arg("-new-instance");
    }
    command.arg("-profile").arg(&path);
    for page in &pages {
      command.arg("-url").arg(page);
    }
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
      return Err("The browser could not open the link in this profile".into());
    }
    return manager.find_profile(&id).map_err(|e| e.to_string().into());
  }
  #[cfg(target_os = "macos")]
  let keychain_setup = if let Some(engine) = chromium {
    chromium::KeychainInitialization::begin(engine).await
  } else {
    None
  };
  let started = async {
    tokio::fs::create_dir_all(&path).await?;
    #[cfg(windows)]
    let first_run = if let Some(engine) = chromium.filter(|engine| engine.bundled()) {
      let init = chromium::FirstRun::begin(
        engine,
        profile,
        &path,
        binary.parent().ok_or("Missing Chromium directory")?,
        port.is_some(),
      )
      .await?;
      if init.is_some() {
        command.arg("--force-first-run");
      }
      init
    } else {
      None
    };
    if chromium.is_some() {
      command.args(&pages);
    }
    tokio::task::spawn_blocking(move || {
      if chromium.is_some() {
        network::chromium_preferences(&path, port.is_some())
      } else {
        network::firefox(&path, port)
      }
    })
    .await??;
    clear_on_close::arm(profile)?;
    let mut child = command
      .spawn()
      .inspect_err(|_| clear_on_close::spawn_failed(profile))?;
    let pid = started_pid(&mut child, profile).await?;
    #[cfg(windows)]
    if let Some(init) = first_run {
      if let Err(error) = init.wait().await {
        let _ = terminate(profile, pid).await;
        return Err(error.into());
      }
    }
    if let Some(route) = &mut route {
      if let Err(error) = route.bind(&id, pid) {
        let _ = terminate(profile, pid).await;
        return Err(error.into());
      }
    }
    Ok::<_, Error>((child, pid))
  }
  .await;
  let (mut child, pid) = match started {
    Ok(started) => started,
    Err(error) => {
      drop(sync);
      if running(profile).is_some() {
        return Err(error);
      }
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
      let _ = terminate(profile, pid).await;
      drop(sync);
      if running(profile).is_none() {
        if profile.password_protected {
          crate::profile::password::complete_after_quit_and_wait(profile).await;
        } else if profile.ephemeral {
          crate::ephemeral_dirs::remove_ephemeral_dir(&id);
        }
      }
      return Err(e.into());
    }
  };
  drop(sync);
  #[cfg(target_os = "macos")]
  if let Some(setup) = keychain_setup {
    tauri::async_runtime::spawn(setup.wait());
  }
  // A short-lived window can disappear before the status poll sees its PID.
  let cleanup = saved.clear_on_close.then(|| saved.clone());
  tauri::async_runtime::spawn(async move {
    if child.wait().await.is_ok() {
      if let Some(profile) = cleanup {
        clear_on_close::clear_profile_browsing_data(&profile).await;
      }
    }
  });
  crate::profile::activity::launched(&id);
  crate::browser_runner::BROWSER_STARTED.notify_one();
  emit_state(&saved);
  Ok(saved)
}

async fn terminate(profile: &BrowserProfile, pid: u32) -> Result<(), Error> {
  #[cfg(target_os = "macos")]
  {
    let app = objc2_app_kit::NSRunningApplication::runningApplicationWithProcessIdentifier(
      i32::try_from(pid)?,
    )
    .ok_or("The browser process is no longer available")?;
    if !app.terminate() {
      return Err("Close the browser window to finish saving this profile.".into());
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
        "The browser is still saving the profile. Close the browser window and retry.".into(),
      );
    }
    tokio::time::sleep(Duration::from_millis(200)).await;
  }
  crate::proxy_manager::PROXY_MANAGER
    .stop_worker_of_exited_browser(pid)
    .await;
  Ok(())
}

pub async fn stop(profile: &BrowserProfile) -> Result<(), Error> {
  if let Some(pid) = running(profile) {
    terminate(profile, pid).await?;
  }
  let saved = ProfileManager::instance()
    .update_stored(&profile.id, |p| p.process_id.take().is_some())
    .map_err(|e| e.to_string())?;
  if saved.password_protected {
    crate::profile::password::complete_after_quit_and_wait(&saved).await;
  } else if saved.ephemeral {
    crate::ephemeral_dirs::remove_ephemeral_dir(&saved.id.to_string());
  }
  let cleanup = clear_on_close::finish_native(&saved).await;
  crate::profile::activity::stopped(&saved.id.to_string());
  emit_state(&saved);
  cleanup.map_err(Into::into)
}

#[cfg(test)]
mod tests {
  use super::is_main_process;
  use std::{
    ffi::{OsStr, OsString},
    path::Path,
  };

  #[test]
  fn matches_only_the_main_process_of_the_selected_profile() {
    let path = Path::new("/data/mc/first");
    let args = ["--user-data-dir=/data/mc/first"].map(OsString::from);
    assert!(is_main_process("chrome", OsStr::new("Chrome"), &args, path));
    assert!(!is_main_process(
      "chrome",
      OsStr::new("Chrome"),
      &args,
      Path::new("/data/mc/other")
    ));
    let child = ["--type=renderer", "--user-data-dir=/data/mc/first"].map(OsString::from);
    assert!(!is_main_process(
      "chrome",
      OsStr::new("Chrome"),
      &child,
      path
    ));
    let firefox = ["-profile", "/data/mc/first"].map(OsString::from);
    assert!(is_main_process(
      "firefox",
      OsStr::new("firefox"),
      &firefox,
      path
    ));
    assert!(!is_main_process(
      "firefox",
      OsStr::new("firefox"),
      &firefox,
      Path::new("/data/mc/other")
    ));
  }
}
