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

fn profile_id(raw: &str) -> Api<Uuid> {
    let id = Uuid::parse_str(raw).map_err(|_| invalid())?;
    if id.get_version_num() != 4 || id.get_variant() != Variant::RFC4122 {
        return Err(invalid());
    }
    Ok(id)
}

pub(super) async fn read(
    State(app): State<App>,
    headers: HeaderMap,
    Path(profile): Path<String>,
) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let row: Option<(i64, Vec<u8>)> = sqlx::query_as(
        "SELECT revision, sealed FROM profile_vaults WHERE user_id = $1 AND profile_id = $2",
    )
    .bind(c.sub)
    .bind(profile_id(&profile)?)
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
    let id = profile_id(&profile)?;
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
    let next: Option<i64> = if input.revision == 0 {
        sqlx::query_scalar(
            "INSERT INTO profile_vaults(user_id, profile_id, revision, sealed)
             SELECT user_id, $2, 1, $3 FROM account_vaults WHERE user_id = $1
             ON CONFLICT DO NOTHING RETURNING revision",
        )
        .bind(c.sub)
        .bind(id)
        .bind(sealed)
        .fetch_optional(&app.db)
        .await?
    } else {
        sqlx::query_scalar(
            "UPDATE profile_vaults SET revision = revision + 1, sealed = $3
             WHERE user_id = $1 AND profile_id = $2 AND revision = $4 RETURNING revision",
        )
        .bind(c.sub)
        .bind(id)
        .bind(sealed)
        .bind(input.revision)
        .fetch_optional(&app.db)
        .await?
    };
    let revision = next.ok_or(Error(StatusCode::CONFLICT, "VAULT_CONFLICT"))?;
    Ok(Json(json!({"revision":revision})))
}
