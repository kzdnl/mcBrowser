//! Closed-profile archives. S3 holds immutable encrypted chunks. PostgreSQL
//! publishes the complete ordered chunk list and its new head in one commit.
use super::{Api, App, Claims, Error, session};
use axum::{
    Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    routing::{get, post},
};
use chrono::{DateTime, Utc};
use mcbrowser_sync::store::{Store, StoreError, collect};
use serde::Deserialize;
use serde_json::{Value, json};
use uuid::Uuid;

const CHUNK_LIMIT: usize = 4 * 1024 * 1024 + 28;
const MAX_CHUNKS: usize = 16384;

pub(super) fn routes() -> Router<App> {
    Router::new()
        .route("/api/archives/profiles", get(catalog))
        .route(
            "/api/archives/profiles/{profile}/lease",
            post(lease).delete(release),
        )
        .route(
            "/api/archives/profiles/{profile}/revisions",
            get(history).post(commit),
        )
        .route(
            "/api/archives/profiles/{profile}/revisions/{id}",
            get(revision),
        )
        .route("/api/archives/chunks/{digest}", get(chunk).put(put_chunk))
        .layer(DefaultBodyLimit::max(CHUNK_LIMIT))
}

fn bad() -> Error {
    Error(StatusCode::BAD_REQUEST, "INVALID_ARCHIVE")
}
fn missing() -> Error {
    Error(StatusCode::NOT_FOUND, "ARCHIVE_NOT_FOUND")
}
fn lost() -> Error {
    Error(StatusCode::CONFLICT, "ARCHIVE_LEASE_LOST")
}
fn storage(error: StoreError) -> Error {
    match error {
        StoreError::NotFound => missing(),
        _ => Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "ARCHIVE_STORAGE_UNAVAILABLE",
        ),
    }
}

fn blob_key(c: &Claims, hash: &str) -> Api<String> {
    if hash.len() != 64
        || !hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return Err(bad());
    }
    Ok(format!("{}/{hash}", c.sub))
}

async fn put_chunk(
    State(app): State<App>,
    headers: HeaderMap,
    Path(hash): Path<String>,
    body: axum::body::Body,
) -> Api<StatusCode> {
    let c = session(&app, &headers).await?;
    let key = blob_key(&c, &hash)?;
    let _slot = app
        .archive_transfers
        .try_acquire()
        .map_err(|_| Error(StatusCode::TOO_MANY_REQUESTS, "ARCHIVE_BUSY"))?;
    let bytes = axum::body::to_bytes(body, CHUNK_LIMIT)
        .await
        .map_err(|_| bad())?;
    if bytes.len() < 28 || mcbrowser_sync::sigv4::sha256_hex(&bytes) != hash {
        return Err(bad());
    }
    let size = bytes.len() as i32;
    app.archives
        .put_object(&key, bytes.to_vec(), "application/octet-stream", &[])
        .await
        .map_err(storage)?;
    // A digest only enters this index after a successful durable S3 write.
    sqlx::query("INSERT INTO archive_blobs(owner,digest,size_bytes) VALUES($1,$2,$3) ON CONFLICT DO NOTHING")
        .bind(c.sub).bind(&hash).bind(size).execute(&app.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn chunk(State(app): State<App>, headers: HeaderMap, Path(hash): Path<String>) -> Api<Bytes> {
    let c = session(&app, &headers).await?;
    let key = blob_key(&c, &hash)?;
    let blob = app.archives.get_object(&key).await.map_err(storage)?;
    let ciphertext = collect(blob.body).await.map_err(storage)?;
    if mcbrowser_sync::sigv4::sha256_hex(&ciphertext) != hash {
        return Err(Error(StatusCode::BAD_GATEWAY, "ARCHIVE_INTEGRITY"));
    }
    Ok(Bytes::from(ciphertext))
}

#[derive(Deserialize)]
struct LeaseInput {
    fence: Option<i64>,
}

async fn lease(
    State(app): State<App>,
    headers: HeaderMap,
    Path(profile): Path<Uuid>,
    Json(input): Json<LeaseInput>,
) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let granted: Option<(i64, DateTime<Utc>, Option<Uuid>)> = if let Some(fence) = input.fence {
        sqlx::query_as("UPDATE archive_profiles SET lease_until=now()+interval '120 seconds' WHERE owner=$1 AND profile=$2 AND holder=$3 AND fence=$4 AND lease_until>now() RETURNING fence,lease_until,head")
            .bind(c.sub).bind(profile).bind(c.sid).bind(fence).fetch_optional(&app.db).await?
    } else {
        sqlx::query_as("INSERT INTO archive_profiles(owner,profile,holder,fence,lease_until) VALUES($1,$2,$3,1,now()+interval '120 seconds') ON CONFLICT(owner,profile) DO UPDATE SET holder=$3, fence=archive_profiles.fence+1,lease_until=EXCLUDED.lease_until WHERE archive_profiles.lease_until<=now() OR archive_profiles.holder=$3 RETURNING fence,lease_until,head")
            .bind(c.sub).bind(profile).bind(c.sid).fetch_optional(&app.db).await?
    };
    let (fence, until, head) = granted.ok_or_else(lost)?;
    Ok(Json(json!({"fence":fence,"expiresAt":until,"head":head})))
}

async fn release(
    State(app): State<App>,
    headers: HeaderMap,
    Path(profile): Path<Uuid>,
    Json(input): Json<LeaseInput>,
) -> Api<StatusCode> {
    let c = session(&app, &headers).await?;
    sqlx::query("UPDATE archive_profiles SET holder=NULL,lease_until='-infinity' WHERE owner=$1 AND profile=$2 AND holder=$3 AND fence=$4")
        .bind(c.sub).bind(profile).bind(c.sid).bind(input.fence.ok_or_else(bad)?).execute(&app.db).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct Commit {
    id: Uuid,
    base: Option<Uuid>,
    fence: i64,
    deleted: bool,
    chunks: Vec<String>,
}

async fn commit(
    State(app): State<App>,
    headers: HeaderMap,
    Path(profile): Path<Uuid>,
    Json(input): Json<Commit>,
) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    if input.chunks.len() > MAX_CHUNKS || input.chunks.is_empty() != input.deleted {
        return Err(bad());
    }
    for hash in &input.chunks {
        blob_key(&c, hash)?;
    }
    let mut tx = app.db.begin().await?;
    let row: Option<(Option<Uuid>,bool)> = sqlx::query_as("SELECT head, COALESCE(holder=$3 AND fence=$4 AND lease_until>clock_timestamp(),false) FROM archive_profiles WHERE owner=$1 AND profile=$2 FOR UPDATE")
        .bind(c.sub).bind(profile).bind(c.sid).bind(input.fence).fetch_optional(&mut *tx).await?;
    let (head, granted) = row.ok_or_else(lost)?;
    let existing: Option<(bool,bool)> = sqlx::query_as("SELECT conflict, (device=$4 AND base IS NOT DISTINCT FROM $5 AND deleted=$6 AND chunks=$7) FROM archive_revisions WHERE owner=$1 AND profile=$2 AND id=$3")
        .bind(c.sub).bind(profile).bind(input.id).bind(c.sid).bind(input.base).bind(input.deleted).bind(&input.chunks).fetch_optional(&mut *tx).await?;
    if let Some((conflict, same)) = existing {
        if !same {
            return Err(Error(StatusCode::CONFLICT, "ARCHIVE_ID_REUSED"));
        }
        return Ok(Json(json!({"id":input.id,"head":head,"conflict":conflict})));
    }
    if !granted {
        return Err(lost());
    }
    let complete: bool = sqlx::query_scalar("SELECT NOT EXISTS(SELECT unnest($2::text[]) EXCEPT SELECT digest FROM archive_blobs WHERE owner=$1 AND digest=ANY($2))")
        .bind(c.sub).bind(&input.chunks).fetch_one(&mut *tx).await?;
    if !complete {
        return Err(Error(StatusCode::CONFLICT, "ARCHIVE_INCOMPLETE"));
    }
    if let Some(base) = input.base {
        let known: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM archive_revisions WHERE owner=$1 AND profile=$2 AND id=$3)")
            .bind(c.sub).bind(profile).bind(base).fetch_one(&mut *tx).await?;
        if !known {
            return Err(bad());
        }
    }
    let conflict = input.base != head;
    sqlx::query("INSERT INTO archive_revisions(owner,profile,id,base,device,conflict,deleted,chunks) VALUES($1,$2,$3,$4,$5,$6,$7,$8)")
        .bind(c.sub).bind(profile).bind(input.id).bind(input.base).bind(c.sid).bind(conflict).bind(input.deleted).bind(&input.chunks).execute(&mut *tx).await?;
    let current = if conflict {
        head
    } else {
        sqlx::query("UPDATE archive_profiles SET head=$3 WHERE owner=$1 AND profile=$2")
            .bind(c.sub)
            .bind(profile)
            .bind(input.id)
            .execute(&mut *tx)
            .await?;
        Some(input.id)
    };
    tx.commit().await?;
    Ok(Json(
        json!({"id":input.id,"head":current,"conflict":conflict}),
    ))
}

async fn catalog(State(app): State<App>, headers: HeaderMap) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let rows: Vec<(Uuid,Uuid,bool)> = sqlx::query_as("SELECT p.profile,r.id,r.deleted FROM archive_profiles p JOIN archive_revisions r ON (p.owner,p.profile,p.head)=(r.owner,r.profile,r.id) WHERE p.owner=$1 ORDER BY p.profile")
        .bind(c.sub).fetch_all(&app.db).await?;
    Ok(Json(json!(
        rows.into_iter()
            .map(
                |(profile, head, deleted)| json!({"profile":profile,"head":head,"deleted":deleted})
            )
            .collect::<Vec<_>>()
    )))
}

#[derive(sqlx::FromRow, serde::Serialize)]
struct RevisionSummary {
    id: Uuid,
    base: Option<Uuid>,
    at: DateTime<Utc>,
    conflict: bool,
    deleted: bool,
}

async fn history(
    State(app): State<App>,
    headers: HeaderMap,
    Path(profile): Path<Uuid>,
) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let rows: Vec<RevisionSummary> = sqlx::query_as("SELECT id,base,created_at AS at,conflict,deleted FROM archive_revisions WHERE owner=$1 AND profile=$2 ORDER BY created_at DESC")
        .bind(c.sub).bind(profile).fetch_all(&app.db).await?;
    Ok(Json(json!(rows)))
}

async fn revision(
    State(app): State<App>,
    headers: HeaderMap,
    Path((profile, id)): Path<(Uuid, Uuid)>,
) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let row: (Vec<String>, bool) = sqlx::query_as(
        "SELECT chunks,deleted FROM archive_revisions WHERE owner=$1 AND profile=$2 AND id=$3",
    )
    .bind(c.sub)
    .bind(profile)
    .bind(id)
    .fetch_optional(&app.db)
    .await?
    .ok_or_else(missing)?;
    Ok(Json(json!({"id":id,"chunks":row.0,"deleted":row.1})))
}
