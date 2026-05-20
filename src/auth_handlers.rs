use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::Json;
use openidconnect::{Nonce, PkceCodeVerifier};
use serde::Deserialize;
use serde_json::json;

use crate::auth::{
    self, clear_oauth_cookie, clear_session_cookie, exchange_code, is_secure_request, login_redirect,
    session_cookie, SessionUser, OAUTH_NONCE_COOKIE, OAUTH_PKCE_COOKIE,
    OAUTH_STATE_COOKIE,
};
use crate::db;
use crate::error::ApiError;
use crate::AppState;

#[derive(Debug, Deserialize)]
pub struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

pub async fn api_auth_login(
    State(st): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    let oidc = &st.auth.oidc;
    let secure = is_secure_request(&headers);
    let (redirect_to, cookies) = login_redirect(oidc, secure);

    let mut res = redirect_to.into_response();
    for c in cookies {
        res.headers_mut().append(
            axum::http::header::SET_COOKIE,
            c.to_string().parse().unwrap(),
        );
    }
    Ok(res)
}

pub async fn api_auth_callback(
    State(st): State<AppState>,
    headers: HeaderMap,
    Query(q): Query<CallbackQuery>,
) -> Result<Response, ApiError> {
    if let Some(err) = q.error {
        let msg = q
            .error_description
            .unwrap_or(err);
        return Err(ApiError::BadRequest(format!("OIDC error: {msg}")));
    }

    let code = q
        .code
        .ok_or_else(|| ApiError::BadRequest("Missing authorization code".into()))?;
    let state_param = q
        .state
        .ok_or_else(|| ApiError::BadRequest("Missing state".into()))?;

    let saved_state = auth::read_cookie(&headers, OAUTH_STATE_COOKIE)
        .ok_or_else(|| ApiError::BadRequest("Missing OAuth state cookie".into()))?;
    if saved_state != state_param {
        return Err(ApiError::BadRequest("Invalid OAuth state".into()));
    }

    let pkce_secret = auth::read_cookie(&headers, OAUTH_PKCE_COOKIE)
        .ok_or_else(|| ApiError::BadRequest("Missing PKCE cookie".into()))?;
    let nonce_secret = auth::read_cookie(&headers, OAUTH_NONCE_COOKIE)
        .ok_or_else(|| ApiError::BadRequest("Missing nonce cookie".into()))?;

    let secure = is_secure_request(&headers);
    let claims = exchange_code(
        &st.auth.oidc,
        &code,
        PkceCodeVerifier::new(pkce_secret),
        Nonce::new(nonce_secret),
    )
    .await
    .map_err(ApiError::Any)?;

    let user = db::upsert_user_from_oidc(
        &st.pool,
        &claims.sub,
        claims.email.as_deref(),
        claims.display_name.as_deref(),
    )
    .await
    .map_err(ApiError::Any)?;

    db::claim_legacy_data(&st.pool, user.id)
        .await
        .map_err(ApiError::Any)?;

    let session = session_cookie(user.id, st.auth.session_key.as_ref(), secure);
    let mut res = Redirect::to("/").into_response();
    res.headers_mut()
        .append(axum::http::header::SET_COOKIE, session.to_string().parse().unwrap());
    for name in [OAUTH_STATE_COOKIE, OAUTH_PKCE_COOKIE, OAUTH_NONCE_COOKIE] {
        let c = clear_oauth_cookie(name, secure);
        res.headers_mut()
            .append(axum::http::header::SET_COOKIE, c.to_string().parse().unwrap());
    }
    Ok(res)
}

pub async fn api_auth_logout(_headers: HeaderMap) -> Response {
    let mut res = (StatusCode::OK, Json(json!({ "ok": true }))).into_response();
    // Clear Secure and non-Secure variants (proto detection can differ between login and logout).
    for use_secure in [true, false] {
        let c = clear_session_cookie(use_secure);
        res.headers_mut()
            .append(axum::http::header::SET_COOKIE, c.to_string().parse().unwrap());
    }
    res
}

pub async fn api_auth_me(
    State(st): State<AppState>,
    user: SessionUser,
) -> Result<Json<serde_json::Value>, ApiError> {
    let record = db::get_user(&st.pool, user.user_id)
        .await
        .map_err(ApiError::Any)?
        .ok_or_else(|| ApiError::Unauthorized("User not found".into()))?;
    Ok(Json(json!({
        "id": record.id,
        "displayName": record.display_name,
        "email": record.email,
    })))
}

pub async fn api_auth_config(State(st): State<AppState>) -> Json<serde_json::Value> {
    Json(json!({
        "authRequired": true,
        "callbackPath": auth::AUTH_CALLBACK_PATH,
        "redirectUri": st.auth.oidc.redirect_uri.as_str(),
    }))
}
