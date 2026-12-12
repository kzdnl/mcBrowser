mod archives;
mod profile_vault;
use mcbrowser_sync::store::{Store, StoreError};
use std::{env, fs, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chrono::{DateTime, Utc};
use jsonwebtoken::{Algorithm, DecodingKey, EncodingKey, Header, Validation, decode, encode};
use lettre::{
    Address, AsyncSmtpTransport, AsyncTransport, Message, Tokio1Executor, message::Mailbox,
};
use ring::{
    digest, hmac,
    rand::{SecureRandom, SystemRandom},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{PgPool, postgres::PgPoolOptions};
use uuid::Uuid;

type Api<T> = Result<T, Error>;
type App = Arc<Services>;

struct Services {
    db: PgPool,
    archives: mcbrowser_sync::s3::S3Store,
    archive_transfers: tokio::sync::Semaphore,
    mail: AsyncSmtpTransport<Tokio1Executor>,
    sender: Mailbox,
    otp_key: hmac::Key,
    signing: EncodingKey,
    verify: DecodingKey,
    issuer: String,
}

struct Error(StatusCode, &'static str);
impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"code":self.1}))).into_response()
    }
}
impl From<sqlx::Error> for Error {
    fn from(_: sqlx::Error) -> Self {
        Error(StatusCode::SERVICE_UNAVAILABLE, "ACCOUNT_STORE_UNAVAILABLE")
    }
}
fn invalid() -> Error {
    Error(StatusCode::UNAUTHORIZED, "INVALID_OR_EXPIRED")
}
fn unavailable() -> Error {
    Error(
        StatusCode::SERVICE_UNAVAILABLE,
        "ACCOUNT_SERVICE_UNAVAILABLE",
    )
}

#[derive(Serialize, Deserialize)]
struct Claims {
    iss: String,
    aud: String,
    sub: Uuid,
    sid: Uuid,
    exp: i64,
    scope: String,
}

fn mint(app: &Services, uid: Uuid, sid: Uuid, sync: bool) -> Api<String> {
    let (aud, scope, lifetime) = if sync {
        ("mcbrowser-sync", "sync", 300)
    } else {
        ("mcbrowser-accounts", "account", 1200)
    };
    let claims = Claims {
        iss: app.issuer.clone(),
        aud: aud.into(),
        scope: scope.into(),
        sub: uid,
        sid,
        exp: Utc::now().timestamp() + lifetime,
    };
    encode(&Header::new(Algorithm::RS256), &claims, &app.signing).map_err(|_| unavailable())
}

async fn session(app: &Services, headers: &HeaderMap) -> Api<Claims> {
    let bearer = headers
        .get("Authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .ok_or_else(invalid)?;
    let mut validation = Validation::new(Algorithm::RS256);
    validation.leeway = 0;
    validation.set_issuer(&[&app.issuer]);
    validation.set_audience(&["mcbrowser-accounts"]);
    let claims = decode::<Claims>(bearer, &app.verify, &validation)
        .map_err(|_| invalid())?
        .claims;
    if claims.scope != "account" {
        return Err(invalid());
    }
    let live: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM device_sessions WHERE id=$1 AND user_id=$2 AND revoked_at IS NULL AND expires_at>now())")
        .bind(claims.sid).bind(claims.sub).fetch_one(&app.db).await?;
    if !live {
        return Err(invalid());
    }
    Ok(claims)
}

#[derive(Deserialize)]
struct Email {
    email: String,
}

fn random<const N: usize>() -> Api<[u8; N]> {
    let mut bytes = [0; N];
    SystemRandom::new()
        .fill(&mut bytes)
        .map_err(|_| unavailable())?;
    Ok(bytes)
}
fn code_message(id: Uuid, code: &str) -> String {
    format!("{id}:{code}")
}
fn refresh_secret() -> Api<(String, Vec<u8>)> {
    let token = URL_SAFE_NO_PAD.encode(random::<32>()?);
    Ok((token.clone(), hash(&token)))
}
fn hash(s: &str) -> Vec<u8> {
    digest::digest(&digest::SHA256, s.as_bytes())
        .as_ref()
        .to_vec()
}

async fn request_code(State(app): State<App>, Json(input): Json<Email>) -> Api<Json<Value>> {
    let email = input.email.trim().to_ascii_lowercase();
    let address = email
        .parse::<Address>()
        .map_err(|_| Error(StatusCode::BAD_REQUEST, "INVALID_EMAIL"))?;
    if email.len() > 254 {
        return Err(Error(StatusCode::BAD_REQUEST, "INVALID_EMAIL"));
    }
    let id = Uuid::new_v4();
    let code = format!("{:08}", u64::from_be_bytes(random()?) % 100_000_000);
    let mac = hmac::sign(&app.otp_key, code_message(id, &code).as_bytes());
    let saved = sqlx::query("INSERT INTO email_challenges(email,challenge_id,code_mac) VALUES($1,$2,$3) ON CONFLICT(email) DO UPDATE SET challenge_id=EXCLUDED.challenge_id,code_mac=EXCLUDED.code_mac,attempts=0,sent_at=now(),expires_at=EXCLUDED.expires_at WHERE email_challenges.sent_at < now()-interval '60 seconds'")
        .bind(&email).bind(id).bind(mac.as_ref()).execute(&app.db).await?;
    if saved.rows_affected() == 0 {
        return Err(Error(StatusCode::TOO_MANY_REQUESTS, "RESEND_LATER"));
    }
    let message = Message::builder()
        .from(app.sender.clone())
        .to(Mailbox::new(None, address))
        .subject("Код входа в mcBrowser")
        .body(format!(
            "Ваш код входа в mcBrowser — {code}. Он действует 10 минут."
        ))
        .map_err(|_| unavailable())?;
    if app.mail.send(message).await.is_err() {
        sqlx::query("DELETE FROM email_challenges WHERE challenge_id=$1")
            .bind(id)
            .execute(&app.db)
            .await?;
        return Err(Error(StatusCode::SERVICE_UNAVAILABLE, "MAIL_UNAVAILABLE"));
    }
    Ok(Json(json!({"challengeId":id})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Verify {
    challenge_id: Uuid,
    code: String,
    device_name: Option<String>,
}

async fn verify_code(State(app): State<App>, Json(input): Json<Verify>) -> Api<Json<Value>> {
    let mut tx = app.db.begin().await?;
    let (email, mac): (String, Vec<u8>) = sqlx::query_as("SELECT email,code_mac FROM email_challenges WHERE challenge_id=$1 AND expires_at>now() AND attempts<5 FOR UPDATE")
        .bind(input.challenge_id).fetch_optional(&mut *tx).await?.ok_or_else(invalid)?;
    if hmac::verify(
        &app.otp_key,
        code_message(input.challenge_id, &input.code).as_bytes(),
        &mac,
    )
    .is_err()
    {
        sqlx::query("UPDATE email_challenges SET attempts=attempts+1 WHERE challenge_id=$1")
            .bind(input.challenge_id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        return Err(invalid());
    }
    // Keep the cooldown after a successful sign-in; the challenge is spent.
    sqlx::query("UPDATE email_challenges SET attempts=5 WHERE challenge_id=$1")
        .bind(input.challenge_id)
        .execute(&mut *tx)
        .await?;
    let uid: Uuid = sqlx::query_scalar("INSERT INTO account_users(id,email) VALUES($1,$2) ON CONFLICT(email) DO UPDATE SET email=EXCLUDED.email RETURNING id")
        .bind(Uuid::new_v4()).bind(&email).fetch_one(&mut *tx).await?;
    let sid = Uuid::new_v4();
    let (refresh, hash) = refresh_secret()?;
    let name: String = input
        .device_name
        .as_deref()
        .unwrap_or("mcBrowser")
        .chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect();
    sqlx::query("INSERT INTO device_sessions(id,user_id,label,refresh_hash) VALUES($1,$2,$3,$4)")
        .bind(sid)
        .bind(uid)
        .bind(name)
        .bind(hash)
        .execute(&mut *tx)
        .await?;
    let access = mint(&app, uid, sid, false)?;
    tx.commit().await?;
    Ok(Json(
        json!({"user":user_info(uid,&email),"accessToken":access,"refreshToken":refresh}),
    ))
}

fn user_info(id: Uuid, email: &str) -> Value {
    json!({"id":id,"email":email,"plan":"mcbrowser","subscriptionStatus":"active","profileLimit":0,"cloudProfilesUsed":0,"proxyBandwidthLimitMb":0,"proxyBandwidthUsedMb":0,"entitlements":{"active":true,"cloudBackup":true}})
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Refresh {
    refresh_token: String,
}

async fn rotate(State(app): State<App>, Json(input): Json<Refresh>) -> Api<Json<Value>> {
    let (next, new_hash) = refresh_secret()?;
    let mut tx = app.db.begin().await?;
    let (uid,sid):(Uuid,Uuid)=sqlx::query_as("UPDATE device_sessions SET refresh_hash=$2,last_used=now() WHERE refresh_hash=$1 AND revoked_at IS NULL AND expires_at>now() RETURNING user_id,id")
        .bind(hash(&input.refresh_token)).bind(new_hash).fetch_optional(&mut *tx).await?.ok_or_else(invalid)?;
    let access = mint(&app, uid, sid, false)?;
    tx.commit().await?;
    Ok(Json(json!({"accessToken":access,"refreshToken":next})))
}

#[derive(Deserialize)]
struct VaultWrite {
    revision: i64,
    salt: String,
    wrapped: String,
    rotation: String,
}

async fn vault_read(State(app): State<App>, headers: HeaderMap) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let row: Option<(i64, String, String)> =
        sqlx::query_as("SELECT revision,salt,wrapped FROM account_vaults WHERE user_id=$1")
            .bind(c.sub)
            .fetch_optional(&app.db)
            .await?;
    Ok(Json(row.map(|(revision,salt,wrapped)|json!({ "revision":revision,"salt":salt,"wrapped":wrapped })).unwrap_or(Value::Null)))
}

async fn vault_write(
    State(app): State<App>,
    headers: HeaderMap,
    Json(v): Json<VaultWrite>,
) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let standard = base64::engine::general_purpose::STANDARD;
    if standard.decode(&v.salt).map_or(true, |v| v.len() != 16)
        || standard.decode(&v.wrapped).map_or(true, |v| v.len() != 60)
        || standard.decode(&v.rotation).map_or(true, |v| v.len() != 32)
        || v.revision < 0
    {
        return Err(Error(StatusCode::BAD_REQUEST, "INVALID_VAULT"));
    }
    let proof = hash(&v.rotation);
    let revision: Option<i64> = if v.revision == 0 {
        sqlx::query_scalar("INSERT INTO account_vaults(user_id,revision,salt,wrapped,rotation_hash) VALUES($1,1,$2,$3,$4) ON CONFLICT DO NOTHING RETURNING revision")
          .bind(c.sub).bind(&v.salt).bind(&v.wrapped).bind(proof).fetch_optional(&app.db).await?
    } else {
        sqlx::query_scalar("UPDATE account_vaults SET revision=revision+1,salt=$2,wrapped=$3 WHERE user_id=$1 AND revision=$4 AND rotation_hash=$5 RETURNING revision")
          .bind(c.sub).bind(&v.salt).bind(&v.wrapped).bind(v.revision).bind(proof).fetch_optional(&app.db).await?
    };
    Ok(Json(
        json!({"revision":revision.ok_or(Error(StatusCode::CONFLICT,"VAULT_CONFLICT"))?}),
    ))
}

async fn me(State(app): State<App>, headers: HeaderMap) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let email: String = sqlx::query_scalar("SELECT email FROM account_users WHERE id=$1")
        .bind(c.sub)
        .fetch_one(&app.db)
        .await?;
    Ok(Json(user_info(c.sub, &email)))
}
async fn sync_token(State(app): State<App>, headers: HeaderMap) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    Ok(Json(json!({"syncToken":mint(&app,c.sub,c.sid,true)?})))
}
async fn devices(State(app): State<App>, headers: HeaderMap) -> Api<Json<Value>> {
    let c = session(&app, &headers).await?;
    let rows: Vec<(Uuid,String,DateTime<Utc>,DateTime<Utc>)>=sqlx::query_as("SELECT id,label,created_at,last_used FROM device_sessions WHERE user_id=$1 AND expires_at>now() AND revoked_at IS NULL ORDER BY created_at,id")
        .bind(c.sub).fetch_all(&app.db).await?;
    Ok(Json(json!(rows.into_iter().map(|(id,name,created,last)|json!({"id":id,"name":name,"createdAt":created,"lastUsed":last,"current":id==c.sid})).collect::<Vec<_>>())))
}
async fn revoke_device(app: &Services, user: Uuid, device: Option<Uuid>) -> Api<StatusCode> {
    let r=sqlx::query("UPDATE device_sessions SET revoked_at=COALESCE(revoked_at,now()) WHERE user_id=$1 AND ($2::uuid IS NULL OR id=$2)")
        .bind(user).bind(device).execute(&app.db).await?;
    if device.is_some() && r.rows_affected() == 0 {
        return Err(Error(StatusCode::NOT_FOUND, "DEVICE_NOT_FOUND"));
    }
    Ok(StatusCode::NO_CONTENT)
}
async fn revoke(
    State(app): State<App>,
    headers: HeaderMap,
    Path(device): Path<Uuid>,
) -> Api<StatusCode> {
    let c = session(&app, &headers).await?;
    revoke_device(&app, c.sub, Some(device)).await
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Logout {
    refresh_token: Option<String>,
}

async fn logout(
    State(app): State<App>,
    headers: HeaderMap,
    input: Option<Json<Logout>>,
) -> Api<StatusCode> {
    match session(&app, &headers).await {
        Ok(c) => revoke_device(&app, c.sub, Some(c.sid)).await,
        Err(Error(StatusCode::UNAUTHORIZED, _)) => {
            let token = input.and_then(|v| v.0.refresh_token).ok_or_else(invalid)?;
            let changed = sqlx::query("UPDATE device_sessions SET revoked_at=now() WHERE refresh_hash=$1 AND revoked_at IS NULL")
                .bind(hash(&token)).execute(&app.db).await?;
            if changed.rows_affected() == 0 {
                return Err(invalid());
            }
            Ok(StatusCode::NO_CONTENT)
        }
        Err(e) => Err(e),
    }
}
async fn logout_all(State(app): State<App>, headers: HeaderMap) -> Api<StatusCode> {
    let c = session(&app, &headers).await?;
    revoke_device(&app, c.sub, None).await
}
async fn ready(State(app): State<App>) -> Api<StatusCode> {
    sqlx::query("SELECT 1").execute(&app.db).await?;
    app.archives
        .head_bucket()
        .await
        .map_err(|_| unavailable())?;
    Ok(StatusCode::OK)
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    if env::args().nth(1).as_deref() == Some("--check") {
        use std::io::{BufRead, BufReader, Write};
        let address: std::net::SocketAddr = env::var("ACCOUNT_LISTEN")
            .unwrap_or_else(|_| "127.0.0.1:18461".into())
            .parse()?;
        let limit = Duration::from_secs(3);
        let mut connection = std::net::TcpStream::connect_timeout(&address, limit)?;
        connection.set_read_timeout(Some(limit))?;
        connection.set_write_timeout(Some(limit))?;
        connection
            .write_all(b"GET /readyz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")?;
        let mut status = String::new();
        BufReader::new(connection).read_line(&mut status)?;
        return if status.split_whitespace().nth(1) == Some("200") {
            Ok(())
        } else {
            Err("account API is not ready".into())
        };
    }
    let db = PgPoolOptions::new()
        .max_connections(12)
        .connect(&env::var("DATABASE_URL")?)
        .await?;
    sqlx::migrate!().run(&db).await?;
    let pepper = fs::read(env::var("OTP_KEY_FILE")?)?;
    if pepper.len() < 32 {
        return Err("OTP_KEY_FILE must contain at least 32 random bytes".into());
    }
    // The local outbound relay lives on the same host as this service.
    let mail = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous("127.0.0.1")
        .port(
            env::var("SMTP_LOCAL_PORT")
                .unwrap_or_else(|_| "25".into())
                .parse()?,
        )
        .timeout(Some(Duration::from_secs(10)))
        .build();
    let archive_store = mcbrowser_sync::raw_store(&mcbrowser_sync::config::Config::from_env())?;
    match archive_store.head_bucket().await {
        Ok(()) => {}
        Err(StoreError::NotFound) => archive_store.create_bucket().await?,
        Err(e) => return Err(e.into()),
    }
    let state = Arc::new(Services {
        archives: archive_store,
        archive_transfers: tokio::sync::Semaphore::new(8),
        db,
        mail,
        sender: env::var("MAIL_FROM")?.parse()?,
        otp_key: hmac::Key::new(hmac::HMAC_SHA256, &pepper),
        signing: EncodingKey::from_rsa_pem(&fs::read(env::var("JWT_PRIVATE_KEY_FILE")?)?)?,
        verify: DecodingKey::from_rsa_pem(&fs::read(env::var("JWT_PUBLIC_KEY_FILE")?)?)?,
        issuer: env::var("SYNC_JWT_ISSUER")?,
    });
    let app = Router::new()
        .route("/health", get(|| async { StatusCode::OK }))
        .route("/readyz", get(ready))
        .route("/api/auth/email/request", post(request_code))
        .route("/api/auth/email/verify", post(verify_code))
        .route("/api/auth/token/refresh", post(rotate))
        .route("/api/auth/me", get(me))
        .route("/api/auth/vault", get(vault_read).put(vault_write))
        .route("/api/auth/sync-token", post(sync_token))
        .route("/api/auth/devices", get(devices))
        .route("/api/auth/devices/{device}", delete(revoke))
        .route("/api/auth/logout", post(logout))
        .route("/api/auth/logout-all", post(logout_all))
        .layer(DefaultBodyLimit::max(4096))
        .route(
            "/api/auth/vault/profiles/{profile}",
            get(profile_vault::read).put(profile_vault::write),
        )
        .merge(archives::routes())
        .with_state(state);
    let addr = env::var("ACCOUNT_LISTEN").unwrap_or_else(|_| "127.0.0.1:18461".into());
    axum::serve(tokio::net::TcpListener::bind(addr).await?, app).await?;
    Ok(())
}
