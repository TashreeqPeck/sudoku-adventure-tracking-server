//! OIDC login, signed session cookies, and public URL resolution.

use std::path::Path;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::Context;
use axum::extract::FromRequestParts;
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum_extra::extract::cookie::{Cookie, SameSite};
use base64::Engine;
use cookie::time::Duration as CookieDuration;
use hmac::{Hmac, Mac};
use openidconnect::core::{CoreAuthenticationFlow, CoreClient, CoreProviderMetadata};
use openidconnect::{
    AuthorizationCode, ClientId, ClientSecret, CsrfToken, IssuerUrl, Nonce, PkceCodeChallenge,
    PkceCodeVerifier, RedirectUrl, Scope,
};
use rand::RngCore;
use sha2::Sha256;
use crate::AppState;

pub const AUTH_CALLBACK_PATH: &str = "/api/auth/callback";
pub const SESSION_COOKIE: &str = "sa_session";
pub const OAUTH_STATE_COOKIE: &str = "sa_oauth_state";
pub const OAUTH_PKCE_COOKIE: &str = "sa_oauth_pkce";
pub const OAUTH_NONCE_COOKIE: &str = "sa_oauth_nonce";

const SESSION_DAYS: i64 = 30;
const SESSION_KEY_FILE: &str = "session_secret";

type HmacSha256 = Hmac<Sha256>;

#[derive(Clone)]
pub struct AuthConfig {
    pub public_url: Option<String>,
    pub session_key: Arc<[u8; 32]>,
    pub oidc: OidcConfig,
}

#[derive(Clone)]
pub struct OidcConfig {
    client_id: ClientId,
    client_secret: ClientSecret,
    metadata: Arc<CoreProviderMetadata>,
    pub redirect_uri: RedirectUrl,
}

#[derive(Clone, Copy, Debug)]
pub struct SessionUser {
    pub user_id: i64,
}

impl AuthConfig {
    pub async fn from_env(data_dir: &Path) -> anyhow::Result<Self> {
        let session_key = Arc::new(load_session_key(data_dir)?);
        let public_url = std::env::var("PUBLIC_URL").ok();

        let issuer_url = std::env::var("OIDC_ISSUER_URL").context("OIDC_ISSUER_URL is required")?;
        let client_id = std::env::var("OIDC_CLIENT_ID").context("OIDC_CLIENT_ID is required")?;
        let client_secret =
            std::env::var("OIDC_CLIENT_SECRET").context("OIDC_CLIENT_SECRET is required")?;

        let issuer = IssuerUrl::new(normalize_issuer_url(&issuer_url))?;
        let http_client = reqwest::Client::builder()
            .user_agent("sa-tracker/1.0")
            .build()?;
        let metadata = CoreProviderMetadata::discover_async(issuer, &http_client).await?;

        let origin = public_url
            .as_deref()
            .map(|s| s.trim_end_matches('/').to_string())
            .unwrap_or_else(|| "http://localhost:3840".to_string());
        let redirect_uri = RedirectUrl::new(format!("{origin}{AUTH_CALLBACK_PATH}"))?;

        Ok(Self {
            public_url,
            session_key,
            oidc: OidcConfig {
                client_id: ClientId::new(client_id),
                client_secret: ClientSecret::new(client_secret),
                metadata: Arc::new(metadata),
                redirect_uri,
            },
        })
    }
}

/// Match the issuer string from discovery (Keycloak omits a trailing slash).
fn normalize_issuer_url(raw: &str) -> String {
    raw.trim().trim_end_matches('/').to_string()
}

pub fn load_session_key(data_dir: &Path) -> anyhow::Result<[u8; 32]> {
    if let Ok(raw) = std::env::var("SESSION_SECRET") {
        return decode_session_secret(&raw).context("invalid SESSION_SECRET env");
    }

    let path = data_dir.join(SESSION_KEY_FILE);
    if path.is_file() {
        let bytes = std::fs::read(&path).context("read session_secret")?;
        if bytes.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            return Ok(key);
        }
        anyhow::bail!("session_secret file must be exactly 32 bytes");
    }

    let mut key = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut key);
    std::fs::write(&path, &key).context("write session_secret")?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    }
    tracing::info!(path = %path.display(), "created session signing key");
    Ok(key)
}

fn decode_session_secret(raw: &str) -> anyhow::Result<[u8; 32]> {
    let trimmed = raw.trim();
    if let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(trimmed) {
        if bytes.len() == 32 {
            let mut key = [0u8; 32];
            key.copy_from_slice(&bytes);
            return Ok(key);
        }
    }
    if trimmed.len() == 64 && trimmed.chars().all(|c| c.is_ascii_hexdigit()) {
        let mut key = [0u8; 32];
        for i in 0..32 {
            key[i] = u8::from_str_radix(&trimmed[i * 2..i * 2 + 2], 16)?;
        }
        return Ok(key);
    }
    if trimmed.len() == 32 {
        let mut key = [0u8; 32];
        key.copy_from_slice(trimmed.as_bytes());
        return Ok(key);
    }
    anyhow::bail!("SESSION_SECRET must be 32 raw bytes, 64 hex chars, or base64 of 32 bytes");
}

pub fn sign_session(user_id: i64, key: &[u8; 32]) -> String {
    let exp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
        + (SESSION_DAYS as u64) * 24 * 3600;
    let payload = format!("{user_id}.{exp}");
    let mut mac = HmacSha256::new_from_slice(key).expect("hmac key");
    mac.update(payload.as_bytes());
    let sig = mac.finalize().into_bytes();
    format!(
        "{payload}.{}",
        base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(sig)
    )
}

pub fn verify_session(token: &str, key: &[u8; 32]) -> Option<i64> {
    let (payload, sig_b64) = token.rsplit_once('.')?;
    let mut mac = HmacSha256::new_from_slice(key).ok()?;
    mac.update(payload.as_bytes());
    let expected = mac.finalize().into_bytes();
    let actual = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(sig_b64)
        .ok()?;
    if actual.len() != expected.len() {
        return None;
    }
    let mut diff = 0u8;
    for (a, b) in actual.iter().zip(expected.iter()) {
        diff |= a ^ b;
    }
    if diff != 0 {
        return None;
    }
    let (user_id, exp) = payload.split_once('.')?;
    let exp: u64 = exp.parse().ok()?;
    let now = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_secs();
    if exp < now {
        return None;
    }
    user_id.parse().ok()
}

pub fn session_cookie(user_id: i64, key: &[u8; 32], secure: bool) -> Cookie<'static> {
    let mut c = Cookie::build((SESSION_COOKIE, sign_session(user_id, key)))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/")
        .max_age(CookieDuration::days(SESSION_DAYS));
    if secure {
        c = c.secure(true);
    }
    c.build()
}

pub fn clear_session_cookie(secure: bool) -> Cookie<'static> {
    let mut c = Cookie::build((SESSION_COOKIE, ""))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/")
        .max_age(CookieDuration::ZERO);
    if secure {
        c = c.secure(true);
    }
    c.build()
}

pub fn is_secure_request(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        == Some("https")
}

pub fn user_id_from_cookie(headers: &HeaderMap, auth: &AuthConfig) -> Option<i64> {
    let cookie_header = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    for part in cookie_header.split(';') {
        let part = part.trim();
        if let Some(val) = part.strip_prefix(&format!("{SESSION_COOKIE}=")) {
            if let Some(uid) = verify_session(val, auth.session_key.as_ref()) {
                return Some(uid);
            }
        }
    }
    None
}

impl FromRequestParts<AppState> for SessionUser {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &AppState) -> Result<Self, Self::Rejection> {
        let auth = &state.auth;
        if let Some(user_id) = user_id_from_cookie(&parts.headers, auth) {
            return Ok(SessionUser { user_id });
        }

        Err((
            StatusCode::UNAUTHORIZED,
            axum::Json(serde_json::json!({ "error": "Sign in required" })),
        )
            .into_response())
    }
}

pub fn read_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let cookie_header = headers.get(axum::http::header::COOKIE)?.to_str().ok()?;
    let prefix = format!("{name}=");
    for part in cookie_header.split(';') {
        let part = part.trim();
        if let Some(val) = part.strip_prefix(&prefix) {
            return Some(val.to_string());
        }
    }
    None
}

pub fn oauth_pending_cookies(
    csrf: &str,
    pkce: &str,
    nonce: &str,
    secure: bool,
) -> [Cookie<'static>; 3] {
    let max_age = CookieDuration::minutes(10);
    let mk = |name: &'static str, value: String| {
        let mut c = Cookie::build((name, value))
            .http_only(true)
            .same_site(SameSite::Lax)
            .path("/")
            .max_age(max_age);
        if secure {
            c = c.secure(true);
        }
        c.build()
    };
    [
        mk(OAUTH_STATE_COOKIE, csrf.to_string()),
        mk(OAUTH_PKCE_COOKIE, pkce.to_string()),
        mk(OAUTH_NONCE_COOKIE, nonce.to_string()),
    ]
}

pub fn clear_oauth_cookie(name: &'static str, secure: bool) -> Cookie<'static> {
    let mut c = Cookie::build((name, ""))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/")
        .max_age(CookieDuration::ZERO);
    if secure {
        c = c.secure(true);
    }
    c.build()
}

pub struct OidcClaims {
    pub sub: String,
    pub email: Option<String>,
    pub display_name: Option<String>,
}

pub async fn exchange_code(
    cfg: &OidcConfig,
    code: &str,
    pkce_verifier: PkceCodeVerifier,
    nonce: Nonce,
) -> anyhow::Result<OidcClaims> {
    let client = CoreClient::from_provider_metadata(
        (*cfg.metadata).clone(),
        cfg.client_id.clone(),
        Some(cfg.client_secret.clone()),
    )
    .set_redirect_uri(cfg.redirect_uri.clone());
    let http = reqwest::Client::builder()
        .user_agent("sa-tracker/1.0")
        .build()?;

    let token = client
        .exchange_code(AuthorizationCode::new(code.to_string()))?
        .set_pkce_verifier(pkce_verifier)
        .request_async(&http)
        .await?;

    let id_token = token
        .extra_fields()
        .id_token()
        .context("missing id_token in token response")?;
    let verifier = client.id_token_verifier();
    let claims = id_token.claims(&verifier, &nonce)?;

    let sub = claims.subject().to_string();
    let email = claims.email().map(|e| e.to_string());
    let display_name = claims
        .name()
        .and_then(|n| n.get(None).map(|x| x.to_string()))
        .or_else(|| claims.preferred_username().map(|s| s.to_string()));

    Ok(OidcClaims {
        sub,
        email,
        display_name,
    })
}

pub fn login_redirect(
    cfg: &OidcConfig,
    secure: bool,
) -> (Redirect, [Cookie<'static>; 3]) {
    let client = CoreClient::from_provider_metadata(
        (*cfg.metadata).clone(),
        cfg.client_id.clone(),
        Some(cfg.client_secret.clone()),
    )
    .set_redirect_uri(cfg.redirect_uri.clone());

    let (pkce_challenge, pkce_verifier) = PkceCodeChallenge::new_random_sha256();
    let (auth_url, csrf, nonce) = client
        .authorize_url(
            CoreAuthenticationFlow::AuthorizationCode,
            CsrfToken::new_random,
            Nonce::new_random,
        )
        .add_scope(Scope::new("openid".to_string()))
        .add_scope(Scope::new("profile".to_string()))
        .add_scope(Scope::new("email".to_string()))
        .set_pkce_challenge(pkce_challenge)
        .url();

    let cookies = oauth_pending_cookies(csrf.secret(), pkce_verifier.secret(), nonce.secret(), secure);
    (Redirect::to(auth_url.as_str()), cookies)
}
