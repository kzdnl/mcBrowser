//! Provider lists are a single sealed snapshot. Only the user's preview can
//! introduce a URL. An update can replace servers but never the update URL.
use crate::{
  browser::ProxySettings,
  proxy_manager::{now_secs, StoredProxy},
  sync::config_entities::{self, ConfigEntity, ConfigKind, ConfigStore},
  xray,
};
use base64::{
  engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD},
  Engine as _,
};
use rand::RngExt;
use reqwest::{header, Client, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};
use url::Url;
use uuid::Uuid;

const LIMIT: usize = 2 * 1024 * 1024;
const INTERVAL_SECS: u64 = 6 * 60 * 60;
const MAX_URL: usize = 8192;
const VAULT_ERROR: &str = "vault";
static STORE: ConfigStore<Subscription> = ConfigStore::new("network-subscriptions.vault");
static PREVIEW: Mutex<Option<(Instant, Subscription)>> = Mutex::new(None);
static FAILURES: LazyLock<Mutex<HashMap<String, String>>> = LazyLock::new(Default::default);

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
struct Server {
  label: String,
  settings: ProxySettings,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
struct Source {
  url: String,
  etag: Option<String>,
  modified: Option<String>,
}

#[derive(Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct Subscription {
  id: String,
  name: String,
  source: Option<Source>,
  identity_key: [u8; 32],
  servers: Vec<Server>,
  base64: bool,
  updated_at: u64,
  checked_at: u64,
}

impl ConfigEntity for Subscription {
  const KIND: ConfigKind = ConfigKind::Subscription;
  fn id(&self) -> &str {
    &self.id
  }
  fn updated_at(&self) -> u64 {
    self.updated_at
  }
  fn store() -> &'static ConfigStore<Self> {
    &STORE
  }

  fn pending_delete(&self) -> bool {
    self.servers.is_empty()
  }

  fn valid_update(&self, previous: Option<&Self>) -> bool {
    if let Some(old) = previous {
      if old.pending_delete()
        || old.updated_at > self.updated_at
        || old.identity_key != self.identity_key
        || old.source.as_ref().map(|s| &s.url) != self.source.as_ref().map(|s| &s.url)
      {
        return false;
      }
    }
    Uuid::parse_str(&self.id).is_ok_and(|id| id.to_string() == self.id)
      && valid_name(&self.name)
      && self.source.as_ref().is_none_or(|source| {
        checked_url(&source.url).is_ok()
          && [&source.etag, &source.modified]
            .into_iter()
            .flatten()
            .all(|v| v.len() <= MAX_URL && header::HeaderValue::from_str(v).is_ok())
      })
      && !self.servers.is_empty()
      && self.servers.iter().all(|server| {
        let link = crate::proxy_manager::ProxyManager::build_proxy_url(&server.settings);
        valid_name(&server.label)
          && parse_server(&link).is_ok_and(|parsed| parsed.settings == server.settings)
      })
  }
}

// Never serialize Source, full share links or userinfo to the WebView.
#[derive(Serialize)]
pub(crate) struct Summary {
  id: String,
  name: String,
  remote: bool,
  base64: bool,
  checked_at: u64,
  servers: Vec<StoredProxy>,
  error: Option<String>,
}

impl Subscription {
  fn server_id(&self, server: &Server) -> String {
    // A name, list index or just host:port is not a route identity. Keying
    // the digest prevents using a public profile id to guess passwords.
    let bytes = serde_json::to_vec(&server.settings).expect("serializable proxy settings");
    let hash = blake3::keyed_hash(&self.identity_key, &bytes);
    format!("sub-{}-{}", self.id, &hash.to_hex()[..32])
  }

  fn proxies(&self) -> Vec<StoredProxy> {
    let mut labels = HashSet::new();
    let mut duplicates = HashSet::new();
    for server in &self.servers {
      if !labels.insert(&server.label) {
        duplicates.insert(&server.label);
      }
    }
    self
      .servers
      .iter()
      .map(|server| {
        let settings = &server.settings;
        let id = self.server_id(server);
        let mut name = format!("{} · {}", self.name, server.label);
        if duplicates.contains(&server.label) {
          name.push_str(&format!(
            " · {}:{} ({})",
            settings.host,
            settings.port,
            &id[id.len() - 8..]
          ));
        }
        StoredProxy {
          id,
          name,
          proxy_settings: ProxySettings {
            proxy_type: settings.proxy_type.clone(),
            host: settings.host.clone(),
            port: settings.port,
            username: None,
            password: None,
            vless_uri: None,
          },
          sync_enabled: false,
          last_sync: None,
          updated_at: Some(self.updated_at),
          is_cloud_managed: false,
          is_cloud_derived: false,
          geo_country: None,
          geo_state: None,
          geo_region: None,
          geo_city: None,
          geo_isp: None,
          dynamic_proxy_url: None,
          dynamic_proxy_format: None,
          rotation_url: None,
        }
      })
      .collect()
  }

  fn summary(&self) -> Summary {
    Summary {
      id: self.id.clone(),
      name: self.name.clone(),
      remote: self.source.is_some(),
      base64: self.base64,
      checked_at: self.checked_at,
      servers: self.proxies(),
      error: FAILURES.lock().unwrap().get(&self.id).cloned(),
    }
  }
}

pub(crate) fn subscription_id(proxy_id: &str) -> Option<&str> {
  let (id, hash) = proxy_id.strip_prefix("sub-")?.rsplit_once('-')?;
  (hash.len() == 32 && hash.bytes().all(|b| b.is_ascii_hexdigit()) && Uuid::parse_str(id).is_ok())
    .then_some(id)
}

pub(crate) fn settings(proxy_id: &str) -> Option<ProxySettings> {
  let feed = STORE.get(subscription_id(proxy_id)?)?;
  feed
    .servers
    .iter()
    .find(|server| feed.server_id(server) == proxy_id)
    .map(|s| s.settings.clone())
}

pub(crate) fn proxies() -> Vec<StoredProxy> {
  STORE
    .list()
    .iter()
    .flat_map(Subscription::proxies)
    .collect()
}

fn valid_name(name: &str) -> bool {
  !name.trim().is_empty()
    && name.chars().count() <= 300
    && !name.chars().any(char::is_control)
    && !name.contains("://")
}

fn checked_url(raw: &str) -> Result<Url, String> {
  if raw.len() > MAX_URL || raw.chars().any(|c| c.is_control() || c.is_whitespace()) {
    return Err("https".into());
  }
  let mut url = Url::parse(raw).map_err(|_| "https")?;
  if url.scheme() != "https" || url.host().is_none() {
    return Err("https".into());
  }
  url.set_fragment(None);
  Ok(url)
}

fn decode(input: &str) -> Result<String, &'static str> {
  let compact: String = input.chars().filter(|c| !c.is_ascii_whitespace()).collect();
  [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
    .iter()
    .find_map(|engine| engine.decode(&compact).ok())
    .and_then(|bytes| String::from_utf8(bytes).ok())
    .ok_or("format")
}

fn unpack(input: &str) -> Result<std::borrow::Cow<'_, str>, &'static str> {
  for prefix in ["happ://add/", "incy://add/", "incy://import/"] {
    if let Some(data) = input.strip_prefix(prefix) {
      // Decode a percent-encoded wrapper exactly once. A verbatim inner URL
      // must keep its own escaped query, userinfo and path intact.
      if data.contains("://") {
        return Ok(data.into());
      }
      return urlencoding::decode(data).map_err(|_| "format");
    }
  }
  if input.starts_with("happ://") || input.starts_with("incy://") {
    return Err("format");
  }
  Ok(input.into())
}

fn parse_server(line: &str) -> Result<Server, &'static str> {
  if line.len() > 16384 || line.chars().any(char::is_control) {
    return Err("malformed");
  }
  let (name, settings) = if xray::XrayProtocol::from_share_link(line).is_some() {
    let parsed = xray::parse_share_link(line).map_err(|e| e.reason_code())?;
    let uri = xray::export_share_link(&parsed.config, None).map_err(|e| e.reason_code())?;
    (
      parsed.name,
      ProxySettings {
        proxy_type: parsed.config.protocol().proxy_type().to_string(),
        host: parsed.config.address,
        port: parsed.config.port,
        username: None,
        password: None,
        vless_uri: Some(uri),
      },
    )
  } else {
    let url = Url::parse(line).map_err(|_| "format")?;
    let protocol = match url.scheme() {
      "socks" | "socks5" => "socks5",
      "http" if !url.username().is_empty() => "http",
      "ss" => "ss",
      _ => return Err("format"),
    };
    if url.query().is_some() || !matches!(url.path(), "" | "/") {
      return Err("parameter");
    }
    let unescape = |s: &str| {
      urlencoding::decode(s)
        .map(|s| s.into_owned())
        .map_err(|_| "malformed")
    };
    let mut username = (!url.username().is_empty())
      .then(|| unescape(url.username()))
      .transpose()?;
    let mut password = url.password().map(unescape).transpose()?;
    if protocol == "ss" {
      let field = username.as_deref().ok_or("malformed")?;
      if password.is_none() {
        let decoded = decode(field)?;
        let (cipher, pass) = decoded.split_once(':').ok_or("malformed")?;
        username = Some(cipher.to_owned());
        password = Some(pass.to_owned());
      }
      username
        .as_deref()
        .unwrap_or_default()
        .parse::<shadowsocks::crypto::CipherKind>()
        .map_err(|_| "encryption")?;
    }
    if username.is_some() != password.is_some()
      || [&username, &password]
        .into_iter()
        .flatten()
        .any(|value| value.is_empty() || value.chars().any(char::is_control))
    {
      return Err("malformed");
    }
    let port = url
      .port_or_known_default()
      .filter(|port| *port > 0)
      .ok_or("malformed")?;
    let host = crate::proxy_storage::bare_host(url.host_str().ok_or("malformed")?).to_string();
    (
      url.fragment().map(unescape).transpose()?,
      ProxySettings {
        proxy_type: protocol.into(),
        host,
        port,
        username,
        password,
        vless_uri: None,
      },
    )
  };
  let label = name
    .filter(|s| valid_name(s))
    .unwrap_or_else(|| format!("{}:{}", settings.host, settings.port));
  if !valid_name(&label) {
    return Err("malformed");
  }
  Ok(Server { label, settings })
}

fn parse_body(body: &str) -> Result<(Vec<Server>, bool), String> {
  if body.len() > LIMIT {
    return Err("size".into());
  }
  let body = body.trim_start_matches('\u{feff}').trim();
  let decoded;
  let base64 = !body.contains("://");
  let list = if base64 {
    decoded = decode(body)?;
    &decoded[..]
  } else {
    body
  };
  let mut servers = Vec::new();
  let mut seen = HashSet::new();
  for (index, line) in list.trim_start_matches('\u{feff}').lines().enumerate() {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
      continue;
    }
    let server = unpack(line)
      .and_then(|uri| parse_server(&uri))
      .map_err(|reason| format!("{}:{reason}", index + 1))?;
    if seen.insert(crate::proxy_manager::ProxyManager::build_proxy_url(
      &server.settings,
    )) {
      servers.push(server);
    }
  }
  if servers.is_empty() {
    return Err("format".into());
  }
  Ok((servers, base64))
}

struct Download {
  servers: Vec<Server>,
  base64: bool,
  source: Source,
}

fn request(client: &Client, url: Url, source: &Source) -> reqwest::RequestBuilder {
  let mut request = client.get(url);
  if let Some(etag) = &source.etag {
    request = request.header(header::IF_NONE_MATCH, etag);
  }
  if let Some(modified) = &source.modified {
    request = request.header(header::IF_MODIFIED_SINCE, modified);
  }
  request
}

async fn read_response(
  mut response: reqwest::Response,
  source: &Source,
) -> Result<Option<Download>, String> {
  match response.status() {
    StatusCode::NOT_MODIFIED if source.etag.is_some() || source.modified.is_some() => {
      return Ok(None)
    }
    StatusCode::OK => {}
    _ => return Err("network".into()),
  }
  if response
    .content_length()
    .is_some_and(|len| len > LIMIT as u64)
  {
    return Err("size".into());
  }
  let validator = |name| {
    response
      .headers()
      .get(name)
      .and_then(|v| v.to_str().ok())
      .filter(|v| v.len() <= MAX_URL)
      .map(str::to_string)
  };
  let next = Source {
    url: source.url.clone(),
    etag: validator(header::ETAG),
    modified: validator(header::LAST_MODIFIED),
  };
  let mut bytes = Vec::new();
  while let Some(chunk) = response.chunk().await.map_err(|_| "network")? {
    if bytes.len() + chunk.len() > LIMIT {
      return Err("size".into());
    }
    bytes.extend_from_slice(&chunk);
  }
  let (servers, base64) = parse_body(std::str::from_utf8(&bytes).map_err(|_| "format")?)?;
  Ok(Some(Download {
    servers,
    base64,
    source: next,
  }))
}

async fn download(source: &Source) -> Result<Option<Download>, String> {
  let url = checked_url(&source.url)?;
  let client = Client::builder()
    .https_only(true)
    .redirect(reqwest::redirect::Policy::none())
    .connect_timeout(Duration::from_secs(8))
    .timeout(Duration::from_secs(20))
    .build()
    .map_err(|_| "network")?;
  let response = request(&client, url, source)
    .send()
    .await
    .map_err(|_| "network")?;
  read_response(response, source).await
}

#[tauri::command]
pub(crate) async fn preview_network_subscription(
  input: String,
  name: String,
) -> Result<Summary, String> {
  if input.len() > LIMIT {
    return Err("size".into());
  }
  let name = name.trim().to_owned();
  if !valid_name(&name) {
    return Err("name".into());
  }
  let data = unpack(input.trim())?;
  let (source, servers, base64) =
    if !data.contains(['\n', '\r']) && data.to_ascii_lowercase().starts_with("https://") {
      let source = Source {
        url: checked_url(&data)?.into(),
        ..Source::default()
      };
      let result = download(&source).await?.ok_or("network")?;
      (Some(result.source), result.servers, result.base64)
    } else {
      let (servers, base64) = parse_body(&data)?;
      (None, servers, base64)
    };
  let now = now_secs();
  let subscription = Subscription {
    id: Uuid::new_v4().to_string(),
    name,
    source,
    servers,
    base64,
    identity_key: rand::rng().random(),
    updated_at: now,
    checked_at: now,
  };
  let summary = subscription.summary();
  *PREVIEW.lock().unwrap() = Some((Instant::now(), subscription));
  Ok(summary)
}

#[tauri::command]
pub(crate) async fn save_network_subscription(id: String) -> Result<(), String> {
  let (_, subscription) = PREVIEW
    .lock()
    .unwrap()
    .take_if(|(at, feed)| feed.id == id && at.elapsed() < Duration::from_secs(600))
    .ok_or("stale")?;
  STORE
    .mutate(|items| {
      if items.iter().any(|s| {
        s.name.eq_ignore_ascii_case(&subscription.name)
          || subscription.source.as_ref().is_some_and(|url| {
            s.source
              .as_ref()
              .is_some_and(|existing| existing.url == url.url)
          })
      }) {
        return Err("duplicate".into());
      }
      items.push(subscription);
      Ok(())
    })
    .map_err(|e| {
      if e == "duplicate" {
        e
      } else {
        VAULT_ERROR.into()
      }
    })?;
  config_entities::changed_locally::<Subscription>(&id);
  Ok(())
}

#[tauri::command]
pub(crate) async fn list_network_subscriptions() -> Result<Vec<Summary>, String> {
  Ok(
    STORE
      .try_list()
      .map_err(|_| VAULT_ERROR)?
      .iter()
      .filter(|feed| !feed.pending_delete())
      .map(Subscription::summary)
      .collect(),
  )
}

fn apply_refresh(current: &Subscription, result: Option<Download>) -> Result<(), String> {
  STORE
    .mutate(|items| {
      let feed = items
        .iter_mut()
        .find(|item| item.id == current.id)
        .ok_or("stale")?;
      // A concurrent refresh, sync or deletion wins over a late HTTP response.
      if feed != current {
        return Err("stale".into());
      }
      let now = now_secs();
      if let Some(update) = result {
        feed.servers = update.servers;
        feed.base64 = update.base64;
        feed.source = Some(update.source);
        feed.updated_at = now.max(feed.updated_at.saturating_add(1));
      }
      feed.checked_at = now;
      Ok(())
    })
    .map_err(|e| if e == "stale" { e } else { VAULT_ERROR.into() })?;
  FAILURES.lock().unwrap().remove(&current.id);
  config_entities::changed_locally::<Subscription>(&current.id);
  Ok(())
}

#[tauri::command]
pub(crate) async fn refresh_network_subscription(id: String) -> Result<(), String> {
  let feed = STORE.get(&id).ok_or("stale")?;
  let source = feed.source.as_ref().ok_or("format")?;
  match download(source).await {
    Ok(result) => apply_refresh(&feed, result),
    Err(error) => {
      FAILURES.lock().unwrap().insert(id, error.clone());
      let _ = crate::events::emit_empty("stored-proxies-changed");
      Err(error)
    }
  }
}

#[tauri::command]
pub(crate) async fn delete_network_subscription(id: String) -> Result<(), String> {
  let profiles = crate::profile::ProfileManager::instance()
    .list_profiles()
    .map_err(|_| VAULT_ERROR)?;
  if profiles
    .iter()
    .any(|p| p.proxy_id.as_deref().and_then(subscription_id) == Some(id.as_str()))
  {
    return Err("inUse".into());
  }
  STORE.mutate(|items| {
    let feed = items
      .iter_mut()
      .find(|feed| feed.id == id && !feed.pending_delete())
      .ok_or("stale")?;
    // Drop all credentials now. Keep only a deletion marker so an offline
    // delete survives restart and cannot be undone by a late download.
    feed.servers.clear();
    feed.source = None;
    feed.identity_key = [0; 32];
    feed.name.clear();
    Ok(())
  })?;
  FAILURES.lock().unwrap().remove(&id);
  config_entities::changed_locally::<Subscription>(&id);
  Ok(())
}

pub(crate) async fn run_periodic_checks() {
  loop {
    for feed in STORE.list() {
      if feed.pending_delete() {
        config_entities::queue_upload::<Subscription>(&feed.id);
      } else if feed.source.is_some() && now_secs().saturating_sub(feed.checked_at) >= INTERVAL_SECS
      {
        let _ = refresh_network_subscription(feed.id).await;
      }
    }
    tokio::time::sleep(Duration::from_secs(15 * 60)).await;
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  const ONE: &str =
    "vless://6d6e21a1-4829-4d2b-bc7f-1b25707b61e4@one.example:443?security=tls#Alpha";
  const TWO: &str = "trojan://synthetic-secret@two.example:443?security=tls#Beta";

  #[test]
  fn open_wrappers_lists_and_rejected_lines() {
    let list = format!("#profile-title: test\n{ONE}\nincy://add/{TWO}\n{ONE}");
    let (a, encoded) = parse_body(&list).unwrap();
    assert_eq!(a.len(), 2);
    assert!(!encoded);
    for engine in [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD] {
      let b64 = engine.encode(&list);
      let (b, encoded) = parse_body(&b64).unwrap();
      assert!(encoded && a == b);
    }
    for prefix in ["happ://add/", "incy://add/", "incy://import/"] {
      let raw = "https://updates.example/xyz%2F123?token=redacted%3D";
      assert_eq!(unpack(&format!("{prefix}{raw}")).unwrap(), raw);
      assert_eq!(
        unpack(&format!("{prefix}{}", urlencoding::encode(raw))).unwrap(),
        raw
      );
    }
    let ss = URL_SAFE_NO_PAD.encode("aes-256-gcm:synthetic-secret");
    let raw = format!(
      "ss://{ss}@ss.example:8080#Example\nsocks://u:pw@socks.example:1234\nhttp://u:pw@http.example:8080"
    );
    let (servers, _) = parse_body(&raw).unwrap();
    assert_eq!(servers.len(), 3);
    assert_eq!(servers[0].settings.username.as_deref(), Some("aes-256-gcm"));
    assert_eq!(servers[1].settings.proxy_type, "socks5");
    for invalid in [
      "# no servers",
      "happ://crypt5/token",
      "incy://crypt1/private",
      "incy://routing/add/123",
      "{\"outbounds\":[]}",
      "http://example.test/updates",
      "ss://invalid@host:33",
      "socks://host:0",
      "",
    ] {
      assert!(parse_body(invalid).is_err());
    }
    let bad = format!("{ONE}\n{TWO}&private");
    let bad = bad.replace("#Beta&private", "&secret-param=private");
    assert_eq!(parse_body(&bad).err().as_deref(), Some("2:parameter"));
    assert!(checked_url("http://updates.example/token").is_err());
    assert!(checked_url("https://updates.example/token\nsecond").is_err());
    assert_eq!(
      parse_body(&"a".repeat(LIMIT + 1)).err().as_deref(),
      Some("size")
    );
  }

  fn response(body: impl Into<reqwest::Body>, status: u16) -> reqwest::Response {
    tauri::http::Response::builder()
      .status(status)
      .header("etag", "\"abc\"")
      .header("Last-Modified", "Tue, 10 Oct 2023 08:00:00 GMT")
      .body(body.into())
      .unwrap()
      .into()
  }

  #[tokio::test]
  async fn conditional_requests_reject_partial_or_unusable_updates() {
    let source = Source {
      url: "https://updates.example/token".into(),
      ..Source::default()
    };
    let next = read_response(response(ONE, 200), &source)
      .await
      .unwrap()
      .unwrap();
    let req = request(
      &Client::new(),
      checked_url(&source.url).unwrap(),
      &next.source,
    )
    .build()
    .unwrap();
    assert_eq!(req.headers()[header::IF_NONE_MATCH], "\"abc\"");
    assert_eq!(
      req.headers()[header::IF_MODIFIED_SINCE],
      "Tue, 10 Oct 2023 08:00:00 GMT"
    );
    assert!(read_response(response("", 304), &next.source)
      .await
      .unwrap()
      .is_none());
    for (status, body) in [
      (304, ""),
      (302, ""),
      (206, ONE),
      (400, ""),
      (200, "<html>bad</html>"),
      (200, ""),
    ] {
      assert!(read_response(response(body, status), &source)
        .await
        .is_err());
    }
    let too_large = response(vec![0u8; LIMIT + 1], 200);
    assert_eq!(
      read_response(too_large, &source).await.err().as_deref(),
      Some("size")
    );
  }

  #[tokio::test]
  async fn snapshot_is_sealed_and_identity_is_not_a_name_or_position() {
    let dir = tempfile::tempdir().unwrap();
    let _guard = crate::app_dirs::set_test_data_dir(dir.path().into());
    let preview =
      preview_network_subscription(format!("happ://add/{ONE}\n{TWO}"), "Example".into())
        .await
        .unwrap();
    let id = preview.id.clone();
    let a = preview.servers[0].id.clone();
    let b = preview.servers[1].id.clone();
    assert!(proxies().is_empty());
    assert!(save_network_subscription("not-the-preview".into())
      .await
      .is_err());
    save_network_subscription(id.clone()).await.unwrap();
    assert!(save_network_subscription(id.clone()).await.is_err());
    let saved = STORE.get(&id).unwrap();
    assert!(saved.valid_update(None));
    let mut duplicate_label = saved.clone();
    duplicate_label.servers[1].label = saved.servers[0].label.clone();
    let choices = duplicate_label.proxies();
    assert_ne!(choices[0].name, choices[1].name);
    assert_eq!(choices[0].id, a);
    assert!(settings(&a)
      .unwrap()
      .vless_uri
      .unwrap()
      .contains("@one.example:443"));
    assert!(settings(&b)
      .unwrap()
      .vless_uri
      .unwrap()
      .contains("synthetic-secret"));
    let reordered = format!("{TWO}\n{}", ONE.replace("Alpha", "Renamed"));
    let source = Source {
      url: "https://updates.example/synthetic-token".into(),
      ..Source::default()
    };
    let update = read_response(response(reordered, 200), &source)
      .await
      .unwrap();
    apply_refresh(&saved, update).unwrap();
    let new_feed = STORE.get(&id).unwrap();
    assert_eq!(new_feed.proxies()[0].id, b);
    assert_eq!(new_feed.proxies()[1].id, a);
    assert!(new_feed.proxies()[1].name.contains("Renamed"));
    let meta = serde_json::to_string(&list_network_subscriptions().await.unwrap()).unwrap();
    let path = crate::app_dirs::data_subdir().join("network-subscriptions.vault");
    let raw = std::fs::read(&path).unwrap();
    assert!(raw.starts_with(b"MCSUB\x01"));
    for secret in [
      "synthetic-token",
      "synthetic-secret",
      "6d6e21a1",
      "updates.example",
    ] {
      assert!(!meta.contains(secret));
      assert!(!String::from_utf8_lossy(&raw).contains(secret));
    }
    assert!(apply_refresh(&saved, None).is_err());
    assert!(read_response(
      response(format!("{ONE}\nincy://crypt1/secret"), 200),
      &source
    )
    .await
    .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), raw);
    let next = read_response(
      response(ONE.replace("one.example", "three.example"), 200),
      &source,
    )
    .await
    .unwrap();
    apply_refresh(&new_feed, next).unwrap();
    assert!(settings(&a).is_none());
    assert!(settings(&b).is_none());
    assert_ne!(proxies()[0].id, a);
    let latest = STORE.get(&id).unwrap();
    let mut redirected = latest.clone();
    redirected.source.as_mut().unwrap().url = "https://different.example/".into();
    assert!(!redirected.valid_update(Some(&latest)));
    assert!(delete_network_subscription("invalid".into()).await.is_err());
    delete_network_subscription(id.clone()).await.unwrap();
    assert!(list_network_subscriptions().await.unwrap().is_empty());
    assert!(proxies().is_empty());
    let deleted = STORE.get(&id).unwrap();
    assert!(deleted.pending_delete());
    assert!(deleted.source.is_none());
    assert!(!latest.valid_update(Some(&deleted)));
    assert!(apply_refresh(&latest, None).is_err());
    std::fs::write(&path, b"broken").unwrap();
    assert!(list_network_subscriptions().await.is_err());
    assert!(STORE.mutate(|_| Ok(())).is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"broken");
  }
}
