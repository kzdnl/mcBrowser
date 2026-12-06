use crate::browser::BrowserEngineProvider;
use std::path::{Path, PathBuf};

#[cfg(target_os = "macos")]
static FIRST_KEYCHAIN_LAUNCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[cfg(target_os = "macos")]
pub(super) struct KeychainInitialization {
  service: &'static str,
  _launch: tokio::sync::MutexGuard<'static, ()>,
}

#[cfg(target_os = "macos")]
impl KeychainInitialization {
  pub(super) async fn begin(browser: ChromiumBrowser) -> Option<Self> {
    let service = match browser {
      ChromiumBrowser::Chromium => "Chromium Safe Storage",
      ChromiumBrowser::Chrome => "Chrome Safe Storage",
      _ => return None,
    };
    // Two fresh instances can try to create the same Keychain item. Wait for
    // the browser to create it before launching another instance.
    let launch = FIRST_KEYCHAIN_LAUNCH.lock().await;
    let setup = Self {
      service,
      _launch: launch,
    };
    (!setup.entry_exists().await).then_some(setup)
  }

  async fn entry_exists(&self) -> bool {
    let mut command = tokio::process::Command::new("/usr/bin/security");
    command
      .args(["find-generic-password", "-s", self.service])
      .stdin(std::process::Stdio::null())
      .stdout(std::process::Stdio::null())
      .stderr(std::process::Stdio::null())
      .kill_on_drop(true);
    tokio::time::timeout(std::time::Duration::from_secs(2), command.status())
      .await
      .is_ok_and(|status| status.is_ok_and(|status| status.success()))
  }

  pub(super) async fn wait(self) {
    use std::time::Duration;
    let _ = tokio::time::timeout(Duration::from_secs(10), async {
      while !self.entry_exists().await {
        tokio::time::sleep(Duration::from_millis(250)).await;
      }
    })
    .await;
  }
}

#[cfg(windows)]
async fn grant_sandbox_read_access(runtime: &Path) -> Result<(), super::Error> {
  let system_root = std::env::var_os("SystemRoot").ok_or("Cannot find the Windows system tools")?;
  let icacls = PathBuf::from(system_root).join("System32/icacls.exe");
  super::checked(
    tokio::process::Command::new(icacls)
      .arg(runtime)
      .args([
        "/grant",
        "*S-1-15-2-1:(OI)(CI)(RX)",
        "*S-1-15-2-2:(OI)(CI)(RX)",
      ])
      .creation_flags(0x0800_0000),
  )
  .await
}

#[derive(Clone, Copy, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ChromiumBrowser {
  Chromium,
  Chrome,
  Edge,
  Brave,
  Yandex,
  Vivaldi,
}

impl ChromiumBrowser {
  pub const ALL: [Self; 6] = [
    Self::Chromium,
    Self::Chrome,
    Self::Edge,
    Self::Brave,
    Self::Yandex,
    Self::Vivaldi,
  ];

  pub fn from_id(id: &str) -> Option<Self> {
    Self::ALL.into_iter().find(|browser| browser.id() == id)
  }

  pub fn id(self) -> &'static str {
    match self {
      Self::Chromium => "chromium",
      Self::Chrome => "chrome",
      Self::Edge => "edge",
      Self::Brave => "brave",
      Self::Yandex => "yandex",
      Self::Vivaldi => "vivaldi",
    }
  }

  pub fn name(self) -> &'static str {
    match self {
      Self::Chromium => "Chromium",
      Self::Chrome => "Google Chrome",
      Self::Edge => "Microsoft Edge",
      Self::Brave => "Brave",
      Self::Yandex => "Yandex Browser",
      Self::Vivaldi => "Vivaldi",
    }
  }

  pub fn installed(self) -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    {
      let relative = match self {
        Self::Chromium => "Chromium.app/Contents/MacOS/Chromium",
        Self::Chrome => "Google Chrome.app/Contents/MacOS/Google Chrome",
        Self::Edge => "Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        Self::Brave => "Brave Browser.app/Contents/MacOS/Brave Browser",
        Self::Yandex => "Yandex.app/Contents/MacOS/Yandex",
        Self::Vivaldi => "Vivaldi.app/Contents/MacOS/Vivaldi",
      };
      std::iter::once(PathBuf::from("/Applications"))
        .chain(directories::BaseDirs::new().map(|dirs| dirs.home_dir().join("Applications")))
        .map(|dir| dir.join(relative))
        .find(|file| file.is_file())
    }
    #[cfg(windows)]
    {
      let relative = match self {
        Self::Chromium => "Chromium/Application/chrome.exe",
        Self::Chrome => "Google/Chrome/Application/chrome.exe",
        Self::Edge => "Microsoft/Edge/Application/msedge.exe",
        Self::Brave => "BraveSoftware/Brave-Browser/Application/brave.exe",
        Self::Yandex => "Yandex/YandexBrowser/Application/browser.exe",
        Self::Vivaldi => "Vivaldi/Application/vivaldi.exe",
      };
      [
        "LOCALAPPDATA",
        "ProgramW6432",
        "ProgramFiles",
        "ProgramFiles(x86)",
      ]
      .into_iter()
      .filter_map(std::env::var_os)
      .map(|p| PathBuf::from(p).join(relative))
      .find(|file| file.is_file())
    }
    #[cfg(target_os = "linux")]
    {
      let names: &[&str] = match self {
        Self::Chromium => &["chromium", "chromium-browser"],
        Self::Chrome => &["google-chrome-stable", "google-chrome"],
        Self::Edge => &["microsoft-edge-stable", "microsoft-edge"],
        Self::Brave => &["brave-browser", "brave-browser-stable"],
        Self::Yandex => &["yandex-browser-stable"],
        Self::Vivaldi => &["vivaldi-stable", "vivaldi"],
      };
      names
        .iter()
        .map(|name| Path::new("/usr/bin").join(name))
        .find(|file| file.is_file())
    }
  }

  pub fn bundled(self) -> bool {
    #[cfg(target_os = "macos")]
    {
      self == Self::Chromium && objc2::available!(macos = 13.0)
    }
    #[cfg(not(target_os = "macos"))]
    {
      self == Self::Chromium && cfg!(windows)
    }
  }

  #[cfg(not(target_os = "linux"))]
  fn bundled_exe(self) -> PathBuf {
    #[cfg(target_os = "macos")]
    const RELATIVE: &str = "chrome-mac/Chromium.app/Contents/MacOS/Chromium";
    // The Windows ZIP extractor flattens the upstream chrome-win directory.
    #[cfg(windows)]
    const RELATIVE: &str = "chrome.exe";
    crate::app_dirs::data_dir()
      .join("chromium")
      .join(&super::PACKAGES.chromium_version)
      .join(RELATIVE)
  }

  pub async fn executable(self, resources: &Path) -> Result<PathBuf, super::Error> {
    #[cfg(not(target_os = "linux"))]
    if self.bundled() {
      let _install = super::INSTALL.lock().await;
      let exe = self.bundled_exe();
      if exe.is_file() {
        return Ok(exe);
      }
      let pins = &super::PACKAGES;
      let source = resources
        .join("runtime/chromium")
        .join(&pins.chromium.archive);
      #[cfg(windows)]
      let checksum = &pins.chromium.sha256;
      #[cfg(target_os = "macos")]
      let checksum =
        option_env!("MCBROWSER_CHROMIUM_SHA256").ok_or("Missing packaged Chromium seal")?;
      super::verify_archive(&source, checksum).await?;
      let parent = crate::app_dirs::data_dir().join("chromium");
      tokio::fs::create_dir_all(&parent).await?;
      let stage = tempfile::Builder::new()
        .prefix(".install-")
        .tempdir_in(&parent)?;
      let version_dir = parent.join(&pins.chromium_version);
      #[cfg(target_os = "macos")]
      super::checked(
        tokio::process::Command::new("/usr/bin/ditto")
          .args(["-x", "-k"])
          .arg(&source)
          .arg(stage.path()),
      )
      .await?;
      #[cfg(target_os = "macos")]
      super::checked(
        tokio::process::Command::new("/usr/bin/codesign")
          .args(["--verify", "--deep", "--strict"])
          .arg(stage.path().join("chrome-mac/Chromium.app")),
      )
      .await?;
      #[cfg(windows)]
      {
        crate::extraction::Extractor::instance()
          .extract_zip(&source, stage.path(), None)
          .await?;
        // AppContainer processes need to load the engine's binaries. Profile
        // data lives outside this directory and keeps its existing permissions.
        grant_sandbox_read_access(stage.path()).await?;
      }
      let relative = exe.strip_prefix(&version_dir)?;
      if !stage.path().join(relative).is_file() {
        return Err("Missing Chromium executable in the verified package".into());
      }
      tokio::fs::rename(stage.path(), version_dir).await?;
      return Ok(exe);
    }
    let _ = resources;
    self.installed().ok_or_else(|| {
      crate::backend_error_with_detail("PROFILE_BROWSER_UNAVAILABLE", self.name()).into()
    })
  }
}

impl BrowserEngineProvider for ChromiumBrowser {
  fn get_executable_path(&self, _: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
    #[cfg(not(target_os = "linux"))]
    if self.bundled() {
      let path = self.bundled_exe();
      return path
        .is_file()
        .then_some(path)
        .ok_or_else(|| "Chromium has not been unpacked yet".into());
    }
    self
      .installed()
      .ok_or_else(|| "The selected browser is unavailable".into())
  }
  fn is_version_downloaded(&self, _: &str, _: &Path) -> bool {
    self.bundled() || self.installed().is_some()
  }
  fn prepare_executable(&self, _: &Path) -> Result<(), Box<dyn std::error::Error>> {
    Ok(())
  }
}
