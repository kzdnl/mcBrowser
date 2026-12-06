//! Password changes rewrap a random data key. Profile ciphertext stays readable
//! across an email login or a change of the vault password.
use super::encryption::{decrypt_bytes, derive_profile_key, encrypt_bytes, generate_salt};
use base64::{engine::general_purpose::STANDARD, Engine};
use rand::RngExt;
use ring::hmac;
use serde::Deserialize;

#[derive(Deserialize)]
struct Envelope {
  revision: i64,
  salt: String,
  wrapped: String,
}

fn decrypt(envelope: &Envelope, password: &str) -> Result<[u8; 32], String> {
  let key = derive_profile_key(password, &envelope.salt)?;
  let encrypted = STANDARD
    .decode(&envelope.wrapped)
    .map_err(|_| crate::backend_error("CLOUD_REQUEST_FAILED"))?;
  decrypt_bytes(&key, &encrypted)
    .and_then(|b| b.try_into().map_err(|_| "invalid wrapped key".into()))
    .map_err(|_| crate::backend_error("INCORRECT_PASSWORD"))
}

pub(crate) async fn own_account() -> bool {
  crate::cloud_auth::CLOUD_AUTH
    .get_user()
    .await
    .is_some_and(|s| s.user.plan == "mcbrowser")
    && !super::account_server::self_hosted_picked().await
    && super::account_server::configured().await.is_none()
}

async fn fetch() -> Result<Option<Envelope>, String> {
  crate::cloud_api::call(
    reqwest::Method::GET,
    format!("{}/api/auth/vault", crate::cloud_auth::CLOUD_API_URL),
    None,
    crate::cloud_auth::ACCOUNT_CODES,
  )
  .await
  .map_err(|e| e.to_error_json())
}

#[tauri::command]
pub async fn cloud_account_vault_state() -> Result<&'static str, String> {
  if !own_account().await {
    return Err(crate::backend_error("CLOUD_NOT_SIGNED_IN"));
  }
  if unlocked() {
    return Ok("ready");
  }
  Ok(if fetch().await?.is_some() {
    "locked"
  } else {
    "new"
  })
}

pub(crate) async fn verify(password: &str) -> Result<bool, String> {
  let envelope = fetch()
    .await?
    .ok_or_else(|| crate::backend_error("NO_E2E_PASSWORD_SET"))?;
  Ok(decrypt(&envelope, password).is_ok())
}

pub(crate) fn unlocked() -> bool {
  super::encryption::has_e2e_password()
    && crate::app_dirs::settings_dir()
      .join("account-vault-unlocked")
      .is_file()
}

pub(crate) async fn unlock(password: &str) -> Result<(), String> {
  let envelope = fetch().await?;
  let master: [u8; 32] = match &envelope {
    Some(v) => match decrypt(v, password) {
      Ok(master) => return remember(&master),
      Err(e) if !unlocked() => return Err(e),
      Err(_) => {
        // Only an already unlocked device has the rotation capability.
        let local = super::encryption::load_e2e_password()?
          .ok_or_else(|| crate::backend_error("NO_E2E_PASSWORD_SET"))?;
        STANDARD
          .decode(local)
          .ok()
          .and_then(|v| v.try_into().ok())
          .ok_or_else(|| crate::backend_error("CLOUD_REQUEST_FAILED"))?
      }
    },
    None => rand::rng().random(),
  };
  let salt = generate_salt();
  let key = derive_profile_key(password, &salt)?;
  let wrapped = STANDARD.encode(encrypt_bytes(&key, &master)?);
  let rotation = STANDARD.encode(
    hmac::sign(
      &hmac::Key::new(hmac::HMAC_SHA256, &master),
      b"mcBrowser vault rewrap v1",
    )
    .as_ref(),
  );
  let revision = envelope.as_ref().map_or(0, |v| v.revision);
  crate::cloud_api::call::<serde_json::Value>(
    reqwest::Method::PUT,
    format!("{}/api/auth/vault", crate::cloud_auth::CLOUD_API_URL),
    Some(
      serde_json::json!({"revision":revision,"salt":salt,"wrapped":wrapped,"rotation":rotation}),
    ),
    crate::cloud_auth::ACCOUNT_CODES,
  )
  .await
  .map_err(|e| e.to_error_json())?;
  remember(&master)
}

fn remember(master: &[u8; 32]) -> Result<(), String> {
  super::encryption::store_e2e_password(&STANDARD.encode(master))?;
  std::fs::write(
    crate::app_dirs::settings_dir().join("account-vault-unlocked"),
    b"1",
  )
  .map_err(|_| crate::backend_error("CLOUD_REQUEST_FAILED"))
}

#[cfg(test)]
mod tests {
  use super::*;

  #[test]
  fn second_device_recovers_the_same_data_key_after_a_rewrap() {
    let master: [u8; 32] = rand::rng().random();
    let sample = encrypt_bytes(&master, b"saved bookmarks").unwrap();
    for password in ["initial local passphrase", "replacement local passphrase"] {
      let salt = generate_salt();
      let wrapping_key = derive_profile_key(password, &salt).unwrap();
      let envelope = Envelope {
        revision: 1,
        salt,
        wrapped: STANDARD.encode(encrypt_bytes(&wrapping_key, &master).unwrap()),
      };
      assert!(decrypt(&envelope, "wrong passphrase").is_err());
      let recovered = decrypt(&envelope, password).unwrap();
      assert_eq!(
        decrypt_bytes(&recovered, &sample).unwrap(),
        b"saved bookmarks"
      );
    }
  }
}
