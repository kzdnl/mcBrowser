//! One opaque current value per account and profile, separate from revision history.
use super::{Api, App, Error, session};
use axum::{
    Json,
    body::{Body, to_bytes},
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::{Uuid, Variant};

const SEALED_LIMIT: usize = 512 * 1024;
const JSON_LIMIT: usize = SEALED_LIMIT.div_ceil(3) * 4 + 1024;

fn invalid() -> Error {
    Error(StatusCode::BAD_REQUEST, "INVALID_VAULT")
}

fn browser_stream(raw: &str) -> Api<Uuid> {
    let id = Uuid::parse_str(raw).map_err(|_| invalid())?;
    if id.get_version_num() != 4 || id.get_variant() != Variant::RFC4122 {
        return Err(invalid());
    }
    // Match desktop sync::snapshots::stream. UUIDv4 revisions contain only
    // settings and cannot authorize access after the browser was deleted.
    let mut bytes = id.into_bytes();
    bytes[6] = 0x80 | (bytes[6] & 15);
    Ok(Uuid::from_bytes(bytes))
}

pub(super) async fn read(
    State(app): State<App>,
    headers: HeaderMap,
    Path(profile): Path<String>,
) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT v.revision, v.sealed FROM profile_vaults v
         JOIN archive_profiles p ON (p.owner, p.profile) = (v.user_id, v.profile_id)
         JOIN archive_revisions r ON (r.owner, r.profile, r.id) = (p.owner, p.profile, p.head)
         WHERE p.owner = $1 AND p.profile = $2 AND NOT r.deleted",
    )
    .bind(c.sub)
    .bind(browser_stream(&profile)?)
    .fetch_optional(&app.db)
    .await?;
    Ok(Json(match row {
        Some((revision, sealed)) => json!({"revision":revision,"sealed":STANDARD.encode(sealed)}),
        None => Value::Null,
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Write {
    revision: i64,
    sealed: String,
}

pub(super) async fn write(
    State(app): State<App>,
    headers: HeaderMap,
    Path(profile): Path<String>,
    body: Body,
) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let id = browser_stream(&profile)?;
    // Authenticate before buffering the larger payload. Keep parse errors opaque.
    let bytes = to_bytes(body, JSON_LIMIT)
        .await
        .map_err(|_| Error(StatusCode::PAYLOAD_TOO_LARGE, "INVALID_VAULT"))?;
    let input: Write = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
    let sealed = STANDARD.decode(input.sealed).map_err(|_| invalid())?;
    // The client includes a 12-byte AES-GCM nonce and a 16-byte tag.
    if input.revision < 0 || !(28..=SEALED_LIMIT).contains(&sealed.len()) {
        return Err(invalid());
    }
    // Archive commits take FOR UPDATE on p. Keep the current head live through
    // the revision check and write. A tombstone hides the vault until restore.
    let next: Option<i64> = sqlx::query_scalar(
        "WITH live AS (
             SELECT p.owner, p.profile FROM archive_profiles p
             JOIN archive_revisions r ON (r.owner, r.profile, r.id) = (p.owner, p.profile, p.head)
             JOIN account_vaults a ON a.user_id = p.owner
             WHERE p.owner = $1 AND p.profile = $2 AND NOT r.deleted
             FOR SHARE OF p
         ), created AS (
             INSERT INTO profile_vaults(user_id, profile_id, revision, sealed)
             SELECT owner, profile, 1, $3 FROM live WHERE $4::bigint = 0
             ON CONFLICT DO NOTHING RETURNING revision
         ), updated AS (
             UPDATE profile_vaults v SET revision = v.revision + 1, sealed = $3
             FROM live WHERE (v.user_id, v.profile_id) = (live.owner, live.profile)
               AND $4 > 0 AND v.revision = $4 RETURNING v.revision
         )
         SELECT revision FROM created UNION ALL SELECT revision FROM updated",
    )
    .bind(c.sub)
    .bind(id)
    .bind(sealed)
    .bind(input.revision)
    .fetch_optional(&app.db)
    .await?;
    let revision = next.ok_or(Error(StatusCode::CONFLICT, "VAULT_CONFLICT"))?;
    Ok(Json(json!({"revision":revision})))
}
