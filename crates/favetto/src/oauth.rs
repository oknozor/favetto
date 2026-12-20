//! OAuth/OIDC authentication via an external identity provider (e.g. PocketId).
//!
//! When `[auth.oauth].enabled = true`, the daemon exposes:
//! - `GET /auth/oauth/login` — redirects to the provider's authorization endpoint
//! - `GET /auth/oauth/callback` — handles the OAuth callback, exchanges the code
//!   for tokens, and returns the ID token
//!
//! The daemon validates OIDC ID tokens presented as bearer tokens on the `/rpc`
//! and `/worker` endpoints, in addition to the existing static token and
//! username/password login.

use std::collections::HashMap;
use std::sync::Arc;

use axum::extract::{Query, State as AxumState};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::get;
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::RwLock;
use tracing::{debug, error, info, warn};

use favetto_core::config::OAuthSettings;

use crate::state::State;

/// OIDC discovery document.
#[derive(Debug, Clone, Deserialize)]
pub struct OidcDiscovery {
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub jwks_uri: String,
    #[serde(default)]
    pub userinfo_endpoint: Option<String>,
    #[serde(default)]
    pub end_session_endpoint: Option<String>,
}

/// JSON Web Key Set.
#[derive(Debug, Clone, Deserialize)]
pub struct Jwks {
    pub keys: Vec<Jwk>,
}

/// JSON Web Key.
#[derive(Debug, Clone, Deserialize)]
pub struct Jwk {
    pub kty: String,
    #[serde(rename = "use")]
    pub key_use: Option<String>,
    pub kid: Option<String>,
    pub alg: Option<String>,
    #[serde(default)]
    pub n: Option<String>,
    #[serde(default)]
    pub e: Option<String>,
    #[serde(default)]
    pub crv: Option<String>,
    #[serde(default)]
    pub x: Option<String>,
    #[serde(default)]
    pub y: Option<String>,
}

/// OIDC ID token claims.
#[derive(Debug, Clone, serde::Serialize, Deserialize)]
pub struct IdTokenClaims {
    pub sub: String,
    pub iss: String,
    pub aud: serde_json::Value,
    pub exp: usize,
    pub iat: usize,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub email_verified: Option<bool>,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub groups: Option<Vec<String>>,
    #[serde(flatten)]
    pub additional: HashMap<String, serde_json::Value>,
}

/// OAuth token response from the token endpoint.
#[derive(Debug, Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub id_token: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

/// OIDC client for interacting with the identity provider.
pub struct OAuthClient {
    settings: OAuthSettings,
    discovery: OidcDiscovery,
    http_client: reqwest::Client,
}

impl OAuthClient {
    /// Discover the OIDC provider and build a client.
    pub async fn new(settings: OAuthSettings) -> anyhow::Result<Self> {
        let issuer = settings
            .issuer
            .clone()
            .ok_or_else(|| anyhow::anyhow!("OAuth issuer URL is required"))?;

        let http_client = reqwest::ClientBuilder::new()
            .redirect(reqwest::redirect::Policy::none())
            .build()?;

        // Discover OIDC configuration.
        let discovery_url = format!(
            "{}/.well-known/openid-configuration",
            issuer.trim_end_matches('/')
        );
        debug!(url = %discovery_url, "fetching OIDC discovery document");

        let discovery: OidcDiscovery = http_client
            .get(&discovery_url)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("OIDC discovery request failed: {e}"))?
            .json()
            .await
            .map_err(|e| anyhow::anyhow!("failed to parse OIDC discovery document: {e}"))?;

        info!(issuer = %discovery.issuer, "OAuth/OIDC client initialized");

        Ok(Self {
            settings,
            discovery,
            http_client,
        })
    }

    /// Build the authorization URL to redirect the user to.
    pub fn authorize_url(&self, state: &str, nonce: &str) -> anyhow::Result<url::Url> {
        let client_id = self
            .settings
            .client_id
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OAuth client_id is required"))?;
        let external_url = self
            .settings
            .external_url
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OAuth external_url is required"))?;

        let redirect_uri = format!("{}/auth/oauth/callback", external_url.trim_end_matches('/'));
        let scopes = if self.settings.scopes.is_empty() {
            "openid profile email".to_string()
        } else {
            self.settings.scopes.join(" ")
        };

        let mut url = url::Url::parse(&self.discovery.authorization_endpoint)
            .map_err(|e| anyhow::anyhow!("invalid authorization endpoint: {e}"))?;

        url.query_pairs_mut()
            .append_pair("client_id", client_id)
            .append_pair("redirect_uri", &redirect_uri)
            .append_pair("response_type", "code")
            .append_pair("scope", &scopes)
            .append_pair("state", state)
            .append_pair("nonce", nonce);

        Ok(url)
    }

    /// Exchange an authorization code for tokens.
    pub async fn exchange_code(&self, code: &str) -> anyhow::Result<TokenResponse> {
        let client_id = self
            .settings
            .client_id
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OAuth client_id is required"))?;
        let client_secret = self
            .settings
            .client_secret
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OAuth client_secret is required"))?;
        let external_url = self
            .settings
            .external_url
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("OAuth external_url is required"))?;

        let redirect_uri = format!("{}/auth/oauth/callback", external_url.trim_end_matches('/'));

        let params = [
            ("grant_type", "authorization_code"),
            ("code", code),
            ("redirect_uri", redirect_uri.as_str()),
            ("client_id", client_id.as_str()),
            ("client_secret", client_secret.as_str()),
        ];

        let response = self
            .http_client
            .post(&self.discovery.token_endpoint)
            .form(&params)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("token exchange request failed: {e}"))?;

        if !response.status().is_success() {
            let status = response.status();
            let body = response.text().await.unwrap_or_default();
            anyhow::bail!("token exchange failed with status {status}: {body}");
        }

        response
            .json::<TokenResponse>()
            .await
            .map_err(|e| anyhow::anyhow!("failed to parse token response: {e}"))
    }

    /// Fetch the JWKS from the provider.
    pub async fn fetch_jwks(&self) -> anyhow::Result<Jwks> {
        self.http_client
            .get(&self.discovery.jwks_uri)
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("JWKS request failed: {e}"))?
            .json::<Jwks>()
            .await
            .map_err(|e| anyhow::anyhow!("failed to parse JWKS: {e}"))
    }

    /// Validate an OIDC ID token (JWT) presented as a bearer token.
    pub async fn validate_id_token(&self, token: &str) -> anyhow::Result<IdTokenClaims> {
        let header = jsonwebtoken::decode_header(token)
            .map_err(|e| anyhow::anyhow!("invalid JWT header: {e}"))?;

        let kid = header
            .kid
            .ok_or_else(|| anyhow::anyhow!("JWT header missing kid"))?;

        let jwks = self.fetch_jwks().await?;

        let jwk = jwks
            .keys
            .iter()
            .find(|k| k.kid.as_deref() == Some(kid.as_str()))
            .ok_or_else(|| anyhow::anyhow!("no matching JWK found for kid: {kid}"))?;

        let decoding_key = match jwk.kty.as_str() {
            "RSA" => {
                let n = jwk
                    .n
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("RSA JWK missing n"))?;
                let e = jwk
                    .e
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("RSA JWK missing e"))?;
                jsonwebtoken::DecodingKey::from_rsa_components(n, e)
                    .map_err(|e| anyhow::anyhow!("invalid RSA key: {e}"))?
            }
            "EC" => {
                let x = jwk
                    .x
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("EC JWK missing x"))?;
                let y = jwk
                    .y
                    .as_ref()
                    .ok_or_else(|| anyhow::anyhow!("EC JWK missing y"))?;
                jsonwebtoken::DecodingKey::from_ec_components(x, y)
                    .map_err(|e| anyhow::anyhow!("invalid EC key: {e}"))?
            }
            kty => anyhow::bail!("unsupported JWK key type: {kty}"),
        };

        let audience = self
            .settings
            .audience
            .clone()
            .or_else(|| self.settings.client_id.clone())
            .ok_or_else(|| anyhow::anyhow!("OAuth audience or client_id is required"))?;

        let issuer = self
            .settings
            .issuer
            .clone()
            .ok_or_else(|| anyhow::anyhow!("OAuth issuer is required"))?;

        let alg = match header.alg {
            jsonwebtoken::Algorithm::RS256 => jsonwebtoken::Algorithm::RS256,
            jsonwebtoken::Algorithm::RS384 => jsonwebtoken::Algorithm::RS384,
            jsonwebtoken::Algorithm::RS512 => jsonwebtoken::Algorithm::RS512,
            jsonwebtoken::Algorithm::ES256 => jsonwebtoken::Algorithm::ES256,
            jsonwebtoken::Algorithm::ES384 => jsonwebtoken::Algorithm::ES384,
            _ => anyhow::bail!("unsupported JWT algorithm: {:?}", header.alg),
        };

        let mut validation = jsonwebtoken::Validation::new(alg);
        validation.set_audience(&[audience.as_str()]);
        validation.set_issuer(&[issuer.as_str()]);

        let token_data =
            jsonwebtoken::decode::<IdTokenClaims>(token, &decoding_key, &validation)
                .map_err(|e| anyhow::anyhow!("JWT validation failed: {e}"))?;

        Ok(token_data.claims)
    }

    /// Check if the claims satisfy the configured claim mappings.
    pub fn check_claim_mappings(&self, claims: &IdTokenClaims) -> bool {
        if self.settings.claim_mappings.is_empty() {
            return true;
        }

        for mapping in &self.settings.claim_mappings {
            let parts: Vec<&str> = mapping.splitn(2, ':').collect();
            if parts.len() != 2 {
                warn!(mapping = %mapping, "invalid claim mapping format, expected claim=value:role");
                continue;
            }
            let claim_part = parts[0];

            let kv: Vec<&str> = claim_part.splitn(2, '=').collect();
            if kv.len() != 2 {
                warn!(mapping = %mapping, "invalid claim mapping format, expected claim=value:role");
                continue;
            }
            let claim_name = kv[0];
            let claim_value = kv[1];

            let matches = match claim_name {
                "sub" => claims.sub == claim_value,
                "email" => claims.email.as_deref() == Some(claim_value),
                "name" => claims.name.as_deref() == Some(claim_value),
                "groups" => claims
                    .groups
                    .as_ref()
                    .map(|g| g.iter().any(|group| group == claim_value))
                    .unwrap_or(false),
                _ => claims
                    .additional
                    .get(claim_name)
                    .and_then(|v| v.as_str())
                    .map(|s| s == claim_value)
                    .unwrap_or(false),
            };

            if !matches {
                debug!(claim = %claim_name, expected = %claim_value, "claim mapping not satisfied");
                return false;
            }
        }

        true
    }
}

/// Session state stored between login and callback.
#[derive(Debug, Clone)]
pub struct OAuthSession {
    pub nonce: String,
    pub created_at: std::time::Instant,
}

/// In-memory store for OAuth session state.
pub type SessionStore = Arc<RwLock<HashMap<String, OAuthSession>>>;

/// OAuth login/callback routes.
pub fn routes() -> Router<Arc<State>> {
    Router::new()
        .route("/auth/oauth/login", get(oauth_login))
        .route("/auth/oauth/callback", get(oauth_callback))
}

#[derive(Deserialize)]
struct OAuthCallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
    error_description: Option<String>,
}

/// `GET /auth/oauth/login` — redirect to the OIDC provider.
async fn oauth_login(AxumState(state): AxumState<Arc<State>>) -> Response {
    let oauth_client = {
        let guard = state.oauth_client.read().await;
        match guard.as_ref() {
            Some(c) => c.clone(),
            None => {
                return (StatusCode::SERVICE_UNAVAILABLE, "OAuth is not configured")
                    .into_response();
            }
        }
    };

    let state_param = uuid::Uuid::new_v4().to_string();
    let nonce = uuid::Uuid::new_v4().to_string();

    // Store session state.
    {
        let mut store = state.oauth_sessions.write().await;
        store.insert(
            state_param.clone(),
            OAuthSession {
                nonce: nonce.clone(),
                created_at: std::time::Instant::now(),
            },
        );

        // Clean up old sessions (older than 10 minutes).
        store.retain(|_, s| s.created_at.elapsed() < std::time::Duration::from_secs(600));
    }

    match oauth_client.authorize_url(&state_param, &nonce) {
        Ok(url) => {
            debug!(auth_url = %url, "redirecting to OAuth provider");
            Redirect::temporary(url.as_str()).into_response()
        }
        Err(e) => {
            error!(error = %e, "failed to build authorization URL");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "failed to build authorization URL" })),
            )
                .into_response()
        }
    }
}

/// `GET /auth/oauth/callback` — handle the OAuth callback.
async fn oauth_callback(
    AxumState(state): AxumState<Arc<State>>,
    Query(query): Query<OAuthCallbackQuery>,
) -> Response {
    // Check for errors from the provider.
    if let Some(error) = query.error {
        warn!(error = %error, description = ?query.error_description, "OAuth provider returned an error");
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": error,
                "error_description": query.error_description,
            })),
        )
            .into_response();
    }

    let code = match query.code {
        Some(c) => c,
        None => {
            return (StatusCode::BAD_REQUEST, "missing authorization code").into_response();
        }
    };

    let state_param = match query.state {
        Some(s) => s,
        None => {
            return (StatusCode::BAD_REQUEST, "missing state parameter").into_response();
        }
    };

    let oauth_client = {
        let guard = state.oauth_client.read().await;
        match guard.as_ref() {
            Some(c) => c.clone(),
            None => {
                return (StatusCode::SERVICE_UNAVAILABLE, "OAuth is not configured")
                    .into_response();
            }
        }
    };

    // Retrieve and validate session state.
    let session = {
        let mut store = state.oauth_sessions.write().await;
        store.remove(&state_param)
    };

    let _session = match session {
        Some(s) => s,
        None => {
            warn!(state = %state_param, "invalid or expired OAuth state");
            return (StatusCode::BAD_REQUEST, "invalid or expired state").into_response();
        }
    };

    // Exchange the authorization code for tokens.
    let token_response = match oauth_client.exchange_code(&code).await {
        Ok(r) => r,
        Err(e) => {
            error!(error = %e, "failed to exchange authorization code");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "token exchange failed" })),
            )
                .into_response();
        }
    };

    // Validate the ID token.
    let id_token = match token_response.id_token {
        Some(t) => t,
        None => {
            error!("token response missing id_token");
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "no id_token in response" })),
            )
                .into_response();
        }
    };

    let claims = match oauth_client.validate_id_token(&id_token).await {
        Ok(c) => c,
        Err(e) => {
            error!(error = %e, "ID token validation failed");
            return (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "ID token validation failed" })),
            )
                .into_response();
        }
    };

    // Check claim mappings.
    if !oauth_client.check_claim_mappings(&claims) {
        warn!(sub = %claims.sub, "user does not satisfy claim mappings");
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "access denied by claim mappings" })),
        )
            .into_response();
    }

    info!(sub = %claims.sub, email = ?claims.email, "OAuth login successful");

    // Return the ID token to the client. The client can then use this token
    // as a bearer token on the /rpc and /worker endpoints.
    (
        StatusCode::OK,
        Json(json!({
            "id_token": id_token,
            "access_token": token_response.access_token,
            "token_type": token_response.token_type,
            "expires_in": token_response.expires_in,
            "claims": {
                "sub": claims.sub,
                "email": claims.email,
                "name": claims.name,
            }
        })),
    )
        .into_response()
}

/// Initialize the OAuth client from settings and store it in the state.
pub async fn initialize_oauth_client(state: &Arc<State>) -> bool {
    let settings = &state.config.auth.oauth;
    if !settings.enabled {
        return false;
    }

    match OAuthClient::new(settings.clone()).await {
        Ok(client) => {
            info!("OAuth/OIDC authentication enabled");
            let mut guard = state.oauth_client.write().await;
            *guard = Some(Arc::new(client));
            true
        }
        Err(e) => {
            error!(error = %e, "failed to initialize OAuth client");
            false
        }
    }
}

/// Validate a bearer token, checking both the static token and OAuth ID tokens.
/// Returns true if the token is valid.
pub async fn validate_bearer_token(state: &State, token: &str) -> bool {
    // First check the static token.
    if state.token.verify(token) {
        return true;
    }

    // Then check OAuth ID token if configured.
    let oauth_client = {
        let guard = state.oauth_client.read().await;
        guard.as_ref().cloned()
    };

    if let Some(client) = oauth_client {
        if let Ok(claims) = client.validate_id_token(token).await {
            return client.check_claim_mappings(&claims);
        }
    }

    false
}
