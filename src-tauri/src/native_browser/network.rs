//! A browser sees only the loopback relay. Upstream credentials stay with
//! the worker, and a failed route never becomes a system-network launch.
use super::{BrowserProfile, Error, ProfileManager};
use crate::browser_runner::{BrowserRunner, LaunchRoute};
use crate::proxy_manager::PROXY_MANAGER;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, Mutex};

#[derive(Clone, serde::Serialize)]
pub struct RouteCheck {
  proxy_id: Option<String>,
  vpn_id: Option<String>,
  ip: Option<String>,
  country: Option<String>,
  latency_ms: u64,
  timestamp: u64,
  error: Option<String>,
}

// One launch receipt per profile, not per upstream. Two profiles assigned to
// the same server can have different DNS policies and different exits.
type CheckKey = (std::path::PathBuf, uuid::Uuid);
static CHECKS: LazyLock<Mutex<HashMap<CheckKey, RouteCheck>>> = LazyLock::new(Default::default);

fn publish(profile: &BrowserProfile, receipt: Option<RouteCheck>) {
  let key = (crate::app_dirs::profiles_dir(), profile.id);
  if let Ok(mut checks) = CHECKS.lock() {
    if let Some(receipt) = receipt {
      checks.insert(key, receipt);
    } else if checks.remove(&key).is_none() {
      return;
    }
  }
  let _ = crate::events::emit("profile-route-checked", profile.id);
}

#[tauri::command]
pub fn profile_route_check(profile_id: String) -> Option<RouteCheck> {
  let profile = ProfileManager::instance().find_profile(&profile_id).ok()?;
  CHECKS
    .lock()
    .ok()?
    .get(&(crate::app_dirs::profiles_dir(), profile.id))
    .filter(|check| check.proxy_id == profile.proxy_id && check.vpn_id == profile.vpn_id)
    .cloned()
}

async fn check(profile: &BrowserProfile, port: u16) -> Result<(), String> {
  let url = format!("socks5h://127.0.0.1:{port}");
  let started = std::time::Instant::now();
  let result = crate::ip_utils::fetch_routed_ip(&url, &profile.proxy_bypass_rules).await;
  let latency_ms = started.elapsed().as_millis() as u64;
  let error = result
    .as_ref()
    .err()
    .map(|e| crate::backend_error(crate::proxy_manager::route_failure_code(&e.to_string())));
  let ip = result.ok();
  let country = ip
    .as_deref()
    .and_then(|ip| crate::geolocation::lookup_place(ip).1);
  let receipt = RouteCheck {
    proxy_id: profile.proxy_id.clone(),
    vpn_id: profile.vpn_id.clone(),
    ip,
    country,
    latency_ms,
    timestamp: crate::proxy_manager::now_secs(),
    error: error.clone(),
  };
  publish(profile, Some(receipt));
  error.map_or(Ok(()), Err)
}

pub(super) fn same_launch(a: &BrowserProfile, b: &BrowserProfile) -> bool {
  a.id == b.id
    && a.browser == b.browser
    && a.version == b.version
    && a.host_os == b.host_os
    && a.proxy_id == b.proxy_id
    && a.vpn_id == b.vpn_id
    && a.dns_server == b.dns_server
    && a.dns_blocklist == b.dns_blocklist
    && a.proxy_bypass_rules == b.proxy_bypass_rules
    && a.password_protected == b.password_protected
    && a.password_salt == b.password_salt
    && a.encryption_salt == b.encryption_salt
    && a.ephemeral == b.ephemeral
    && a.sync_mode == b.sync_mode
    && a.launch_hook == b.launch_hook
    && a.extension_group_id == b.extension_group_id
    && a.clear_on_close == b.clear_on_close
    && a.start_urls == b.start_urls
}

pub(super) async fn prepare(
  app: &tauri::AppHandle,
  profile: &BrowserProfile,
  current: Option<u32>,
  gate: &crate::launch_gate::FingerprintGate,
) -> Result<(Option<u16>, Option<LaunchRoute>), Error> {
  if current.is_none() {
    publish(profile, None);
  }
  let assigned = profile.proxy_id.is_some() || profile.vpn_id.is_some();
  let settings = crate::settings_manager::SettingsManager::instance()
    .load_settings()
    .map_err(|e| e.to_string())?;
  if !assigned && current.is_none() {
    if settings.require_route_for_launch {
      return Err(crate::backend_error("PROFILE_ROUTE_REQUIRED").into());
    }
    if settings.ask_route_for_launch {
      let crate::launch_gate::FingerprintGate::Consented(token) = gate else {
        return Err(crate::backend_error("PROFILE_ROUTE_REQUIRED").into());
      };
      crate::launch_gate::redeem_consent(token, profile, crate::launch_gate::DIRECT_EXIT_IDENTITY)?;
    }
  }
  if !assigned && profile.dns_server.is_none() && profile.dns_blocklist.is_none() {
    return Ok((None, None));
  }
  if let Some(pid) = current {
    // The browser may exit between the process check and URL handoff. Pass
    // the same fixed proxy to the second launcher, never an unproxied fallback.
    let port = PROXY_MANAGER
      .resolve_proxy_id_for_profile(&profile.id.to_string())
      .and_then(|id| crate::proxy_storage::get_proxy_config(&id))
      .filter(|c| {
        c.browser_pid == Some(pid)
          && c.local_protocol_or_default() == "socks5"
          && (!assigned || c.upstream_url != "DIRECT")
      })
      .and_then(|c| c.local_port)
      .ok_or_else(|| crate::backend_error("PROFILE_ROUTE_UNAVAILABLE"))?;
    return Ok((Some(port), None));
  }
  let mut route = LaunchRoute::prepare(profile).await?;
  let blocklist = BrowserRunner::resolve_blocklist_file(profile).await?;
  let port = route.start_relay(app, profile, blocklist).await?;
  if assigned {
    check(profile, port).await?;
  }
  Ok((Some(port), Some(route)))
}

pub(super) fn chromium(command: &mut tokio::process::Command, port: u16) {
  // Let Chromium keep its built-in localhost protection. Proxying a trusted
  // loopback origin to an external server would grant it local privileges.
  command
    .arg(format!("--proxy-server=socks5://127.0.0.1:{port}"))
    .args([
      "--host-resolver-rules=MAP * ~NOTFOUND, EXCLUDE 127.0.0.1, EXCLUDE localhost",
      "--disable-quic",
      "--force-webrtc-ip-handling-policy=disable_non_proxied_udp",
    ]);
}

// The packaged Chromium 161 still emits STUN traffic with the command-line
// switch alone. Set the profile preference too, including on first launch.
// Keep a backup of these two keys only, never roll back other browser state.
pub(super) fn chromium_preferences(root: &Path, routed: bool) -> Result<(), Error> {
  use crate::profile::encryption::atomic_write;
  use serde_json::{json, Map, Value};
  if routed {
    std::fs::create_dir_all(root.join("Default"))?;
  }
  for entry in std::fs::read_dir(root)? {
    let entry = entry?;
    if !entry
      .file_name()
      .to_str()
      .is_some_and(crate::profile::clear_on_close::is_profile_dir_name)
    {
      continue;
    }
    let dir = entry.path();
    let meta = std::fs::symlink_metadata(&dir)?;
    if crate::sync::manifest::linked(&meta) || !meta.is_dir() {
      return Err("Invalid Chromium profile directory".into());
    }
    let backup = dir.join(".mcbrowser-rtc.json");
    let saved = read_optional(&backup)?;
    if !routed && saved.is_empty() {
      continue;
    }
    let path = dir.join("Preferences");
    let text = read_optional(&path)?;
    let mut prefs: Map<String, Value> = if text.is_empty() {
      Map::new()
    } else {
      serde_json::from_str(&text)?
    };
    let rtc = prefs
      .entry("webrtc")
      .or_insert_with(|| json!({}))
      .as_object_mut()
      .ok_or("Invalid Chromium WebRTC preferences")?;
    let policy = "ip_handling_policy";
    let overrides = "ip_handling_url";
    if routed {
      if saved.is_empty() {
        let previous =
          json!({ "ip_handling_policy": rtc.get(policy), "ip_handling_url": rtc.get(overrides) });
        atomic_write(&backup, &serde_json::to_vec(&previous)?)?;
      }
      if rtc.get(policy) == Some(&json!("disable_non_proxied_udp")) && !rtc.contains_key(overrides)
      {
        continue;
      }
      rtc.insert(policy.into(), json!("disable_non_proxied_udp"));
      rtc.remove(overrides);
    } else {
      let mut previous: Map<String, Value> = serde_json::from_str(&saved)?;
      for key in [policy, overrides] {
        match previous
          .remove(key)
          .ok_or("Invalid WebRTC settings backup")?
        {
          Value::Null => {
            rtc.remove(key);
          }
          value => {
            rtc.insert(key.into(), value);
          }
        }
      }
    }
    atomic_write(&path, &serde_json::to_vec(&prefs)?)?;
    if !routed {
      std::fs::remove_file(backup)?;
    }
  }
  Ok(())
}

const MANAGED: &str = "// mcBrowser network preferences v1 ";
const FIREFOX: &[(&str, &str)] = &[
  ("network.proxy.type", "1"),
  ("network.proxy.http", "\"\""),
  ("network.proxy.ssl", "\"\""),
  ("network.proxy.socks", "\"127.0.0.1\""),
  ("network.proxy.socks_port", ""),
  ("network.proxy.socks_version", "5"),
  ("network.proxy.socks5_remote_dns", "true"),
  ("network.proxy.no_proxies_on", "\"\""),
  ("network.proxy.failover_direct", "false"),
  ("network.proxy.allow_bypass", "false"),
  ("network.proxy.allow_hijacking_localhost", "false"),
  ("network.dns.disablePrefetch", "true"),
  ("network.trr.mode", "5"),
  ("network.http.http3.enable", "false"),
  ("media.peerconnection.enabled", "false"),
];

fn managed_pref(line: &str) -> bool {
  line
    .trim_start()
    .strip_prefix("user_pref(\"")
    .and_then(|s| s.split_once("\","))
    .is_some_and(|(key, _)| FIREFOX.iter().any(|(setting, _)| *setting == key))
}

// A synced backup must contain exactly one literal assignment per line.
fn valid_saved_pref(line: &str) -> bool {
  if !managed_pref(line) || line.contains(['\n', '\r']) {
    return false;
  }
  let Some((_, value)) = line
    .trim()
    .strip_suffix(");")
    .and_then(|s| s.split_once("\","))
  else {
    return false;
  };
  use serde_json::Value;
  matches!(
    serde_json::from_str::<Value>(value),
    Ok(Value::Bool(_) | Value::Number(_) | Value::String(_))
  )
}

fn read_optional(path: &Path) -> std::io::Result<String> {
  match std::fs::symlink_metadata(path) {
    Ok(meta) if meta.is_file() && !crate::sync::manifest::linked(&meta) => {
      std::fs::read_to_string(path)
    }
    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
    Err(error) => Err(error),
    _ => Err(std::io::Error::other(
      "Expected a regular browser preferences file",
    )),
  }
}

fn firefox_network_file(original: &[String], port: u16) -> Result<String, Error> {
  let mut block = format!("{MANAGED}{}\n", serde_json::to_string(&(port, original))?);
  let port = port.to_string();
  for (name, value) in FIREFOX {
    let value = if value.is_empty() { &port } else { *value };
    block.push_str(&format!("user_pref(\"{name}\", {value});\n"));
  }
  Ok(block)
}

// Firefox merges user.js into prefs.js. Restore just the affected preferences
// when the route is removed, preserving unrelated browser settings.
pub(super) fn firefox(path: &Path, port: Option<u16>) -> Result<(), Error> {
  use crate::profile::encryption::atomic_write;
  let user = path.join("user.js");
  let prefs = path.join("prefs.js");
  let existing = read_optional(&user)?;
  let managed = existing.strip_prefix(MANAGED);
  if managed.is_none() && port.is_none() {
    return Ok(());
  }
  let contents = read_optional(&prefs)?;
  let original = match managed {
    Some(block) => {
      let (previous_port, original): (u16, Vec<String>) =
        serde_json::from_str(block.lines().next().unwrap_or_default())?;
      if existing != firefox_network_file(&original, previous_port)? {
        return Err("The Firefox user.js file has been edited. Preserve your changes before reconnecting.".into());
      }
      original
    }
    None if existing.is_empty() => contents.lines().filter(|line| managed_pref(line)).map(str::to_owned).collect(),
    None => return Err(
      "Firefox has a custom user.js. Move it out of this profile before assigning a managed connection.".into(),
    ),
  };
  if original.iter().any(|line| !valid_saved_pref(line)) {
    return Err("Invalid Firefox network preferences backup".into());
  }
  if let Some(port) = port {
    atomic_write(&user, firefox_network_file(&original, port)?.as_bytes())?;
  } else {
    let mut restored: String = contents
      .split_inclusive('\n')
      .filter(|line| !managed_pref(line))
      .collect();
    if !original.is_empty() {
      restored.push('\n');
      restored.push_str(&original.join("\n"));
      restored.push('\n');
    }
    atomic_write(&prefs, restored.as_bytes())?;
    std::fs::remove_file(user)?;
  }
  Ok(())
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn chromium_routes_to_one_fixed_loopback_endpoint() {
    let mut command = tokio::process::Command::new("browser");
    chromium(&mut command, 12345);
    let args: Vec<_> = command
      .as_std()
      .get_args()
      .filter_map(|s| s.to_str())
      .collect();
    assert!(args.contains(&"--proxy-server=socks5://127.0.0.1:12345"));
    assert!(args.contains(&"--disable-quic"));
    assert!(!args
      .iter()
      .any(|a| a.contains("direct://") || a.contains('@')));
  }

  #[test]
  fn chromium_routes_fresh_and_existing_subprofiles_and_restores_only_webrtc() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let dir = root.join("Profile 1");
    std::fs::create_dir(&dir).unwrap();
    let path = dir.join("Preferences");
    let old = serde_json::json!({"webrtc":{"ip_handling_policy":"default","ip_handling_url":[{"url":"https://example.test"}]},"session":{"restore_on_startup":1}});
    std::fs::write(&path, old.to_string()).unwrap();
    chromium_preferences(root, true).unwrap();
    let read = |file: &Path| {
      serde_json::from_str::<serde_json::Value>(&std::fs::read_to_string(file).unwrap()).unwrap()
    };
    let default = root.join("Default/Preferences");
    for file in [&path, &default] {
      let rtc = &read(file)["webrtc"];
      assert_eq!(rtc["ip_handling_policy"], "disable_non_proxied_udp");
      assert!(rtc.get("ip_handling_url").is_none());
    }
    let mut current = read(&path);
    assert_eq!(current["session"], old["session"]);
    current["change"] = true.into();
    std::fs::write(&path, current.to_string()).unwrap();
    chromium_preferences(root, true).unwrap();
    chromium_preferences(root, false).unwrap();
    assert_eq!(read(&path)["webrtc"], old["webrtc"]);
    assert_eq!(read(&path)["change"], true);
    assert!(read(&default)["webrtc"].get("ip_handling_policy").is_none());
  }

  #[test]
  fn firefox_routing_restores_native_preferences_without_rolling_back_other_changes() {
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path();
    let prefs = dir.join("prefs.js");
    let user = dir.join("user.js");
    std::fs::write(&prefs, "user_pref(\"network.proxy.type\", 2);\n").unwrap();
    firefox(dir, Some(12345)).unwrap();
    let managed = std::fs::read_to_string(&user).unwrap();
    assert!(managed.contains("\"network.proxy.socks_port\", 12345"));
    assert!(managed.contains("\"network.proxy.socks5_remote_dns\", true"));
    assert!(managed.contains("\"network.proxy.failover_direct\", false"));
    assert!(managed.contains("\"network.http.http3.enable\", false"));
    std::fs::write(&prefs, "user_pref(\"network.proxy.type\", 1);\nuser_pref(\"network.proxy.socks_port\", 12345);\nuser_pref(\"unrelated\", true);\n").unwrap();
    firefox(dir, Some(54321)).unwrap();
    assert!(std::fs::read_to_string(&user)
      .unwrap()
      .contains("\"network.proxy.socks_port\", 54321"));
    firefox(dir, None).unwrap();
    assert!(!user.exists());
    let restored = std::fs::read_to_string(prefs).unwrap();
    assert!(restored.contains("\"network.proxy.type\", 2"));
    assert!(restored.contains("\"unrelated\", true"));
    assert!(!restored.contains("network.proxy.socks_port"));
  }

  #[test]
  fn rejects_extra_preferences_in_a_synced_backup() {
    let temp = tempfile::tempdir().unwrap();
    let user = temp.path().join("user.js");
    let prefs = temp.path().join("prefs.js");
    let original = vec![r#"user_pref("network.proxy.type", 2); user_pref("other", true);"#.into()];
    std::fs::write(&user, firefox_network_file(&original, 12345).unwrap()).unwrap();
    assert!(firefox(temp.path(), None).is_err());
    assert!(user.exists());
    assert!(!prefs.exists());
  }

  #[test]
  fn never_clobbers_custom_firefox_configuration() {
    let temp = tempfile::tempdir().unwrap();
    let user = temp.path().join("user.js");
    std::fs::write(&user, "// existing user preferences").unwrap();
    assert!(firefox(temp.path(), Some(12345)).is_err());
    firefox(temp.path(), None).unwrap();
    assert_eq!(
      std::fs::read_to_string(user).unwrap(),
      "// existing user preferences"
    );
  }

  #[test]
  fn preserves_manual_edits_to_a_managed_firefox_file() {
    let temp = tempfile::tempdir().unwrap();
    let user = temp.path().join("user.js");
    firefox(temp.path(), Some(12345)).unwrap();
    let changed = std::fs::read_to_string(&user).unwrap() + "// edited\n";
    std::fs::write(&user, &changed).unwrap();
    assert!(firefox(temp.path(), None).is_err());
    assert_eq!(std::fs::read_to_string(user).unwrap(), changed);
  }

  #[test]
  fn stale_route_or_password_prevents_launch() {
    let mut current = BrowserProfile::default();
    let original = current.clone();
    current.note = Some("unrelated metadata".into());
    assert!(same_launch(&original, &current));
    current.proxy_id = Some("another-route".into());
    assert!(!same_launch(&original, &current));
    current.proxy_id = None;
    current.password_protected = true;
    assert!(!same_launch(&original, &current));
  }

  #[tokio::test]
  async fn a_bypassed_ip_check_is_never_sent_direct() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy = format!("socks5h://{}", listener.local_addr().unwrap());
    assert!(crate::ip_utils::fetch_routed_ip(&proxy, &[".*".to_owned()])
      .await
      .is_err());
    assert!(
      tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
        .await
        .is_err()
    );
  }

  #[test]
  #[ignore = "requires MCBROWSER_TEST_FIREFOX, MCBROWSER_TEST_CHROMIUM and built workers"]
  fn bundled_route_isolation() {
    let temp = tempfile::tempdir().unwrap();
    firefox(temp.path(), Some(12345)).unwrap();
    chromium_preferences(temp.path(), true).unwrap();
    let mut command = tokio::process::Command::new("browser");
    chromium(&mut command, 12345);
    let result = std::process::Command::new("python3")
      .arg("../scripts/verify-native-routes.py")
      .arg(temp.path().join("user.js"))
      .arg(temp.path().join("Default/Preferences"))
      .args(command.as_std().get_args())
      .status()
      .unwrap();
    assert!(result.success());
  }
}
