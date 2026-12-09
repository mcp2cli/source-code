//! Token-endpoint requests (authorization-code exchange and refresh-token
//! grant) and the refresh policy (SEP-2207).
//!
//! - Refresh only when the stored access token is expired or within
//!   [`REFRESH_SKEW`] of expiry — never on every call.
//! - Send the RFC 8707 `resource` with every refresh.
//! - Keep the previous refresh token when the response omits one (no
//!   rotation); never assume a refresh token is issued at all.
//! - `invalid_grant` means the refresh token is dead: the caller clears
//!   the stored token and asks the user to `auth login` again.

use std::time::Duration;

use anyhow::anyhow;
use base64::{Engine, engine::general_purpose::STANDARD};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use url::form_urlencoded;

use super::jwt::{self, AssertionKey};
use crate::runtime::StoredToken;

/// Refresh this long before the recorded expiry, to absorb clock skew and
/// request latency.
pub const REFRESH_SKEW: Duration = Duration::from_secs(60);

/// How the client authenticates at the token endpoint.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClientAuth {
    pub client_id: String,
    pub client_secret: Option<String>,
    /// `none`, `client_secret_basic`, `client_secret_post`, or
    /// `private_key_jwt`.
    pub method: String,
    /// Signing key for `private_key_jwt` client assertions.
    pub assertion: Option<AssertionKey>,
}

impl ClientAuth {
    pub fn public(client_id: impl Into<String>) -> Self {
        Self {
            client_id: client_id.into(),
            client_secret: None,
            method: "none".to_owned(),
            assertion: None,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct TokenResponse {
    pub access_token: String,
    pub token_type: String,
    #[serde(default)]
    pub expires_in: Option<u64>,
    #[serde(default)]
    pub refresh_token: Option<String>,
    #[serde(default)]
    pub scope: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OAuthErrorBody {
    error: String,
    #[serde(default)]
    error_description: Option<String>,
}

/// A token-endpoint failure.
#[derive(Debug, thiserror::Error)]
pub enum TokenError {
    /// The server answered with an RFC 6749 §5.2 error body.
    #[error("token endpoint returned {error}{}", description.as_deref().map(|d| format!(": {d}")).unwrap_or_default())]
    OAuth {
        error: String,
        description: Option<String>,
    },
    #[error(transparent)]
    Other(#[from] anyhow::Error),
}

impl TokenError {
    pub fn is_invalid_grant(&self) -> bool {
        matches!(self, Self::OAuth { error, .. } if error == "invalid_grant")
    }
    pub fn is_invalid_client(&self) -> bool {
        matches!(self, Self::OAuth { error, .. } if error == "invalid_client" || error == "unauthorized_client")
    }
}

/// POST a form to the token endpoint, authenticating as `client`.
pub fn token_request(
    agent: &ureq::Agent,
    token_endpoint: &str,
    mut form: Vec<(&'static str, String)>,
    client: &ClientAuth,
) -> Result<TokenResponse, TokenError> {
    let mut request = agent
        .post(token_endpoint)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json");
    match (client.method.as_str(), &client.client_secret) {
        ("client_secret_basic", Some(secret)) => {
            // RFC 6749 §2.3.1: form-urlencode id and secret before base64.
            let encode =
                |value: &str| form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>();
            let credentials =
                STANDARD.encode(format!("{}:{}", encode(&client.client_id), encode(secret)));
            request = request.header("authorization", &format!("Basic {credentials}"));
        }
        ("client_secret_post", Some(secret)) => {
            form.push(("client_id", client.client_id.clone()));
            form.push(("client_secret", secret.clone()));
        }
        ("private_key_jwt", _) => {
            let key = client.assertion.as_ref().ok_or_else(|| {
                TokenError::Other(anyhow!("private_key_jwt needs a configured private key"))
            })?;
            let assertion = jwt::client_assertion(&client.client_id, key).map_err(|error| {
                TokenError::Other(error.context("failed to build the client assertion"))
            })?;
            form.push(("client_id", client.client_id.clone()));
            form.push((
                "client_assertion_type",
                jwt::CLIENT_ASSERTION_TYPE.to_owned(),
            ));
            form.push(("client_assertion", assertion));
        }
        _ => form.push(("client_id", client.client_id.clone())),
    }
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in &form {
        serializer.append_pair(key, value);
    }
    let body = serializer.finish();

    let response = request.send(&body).map_err(|error| {
        TokenError::Other(anyhow!("token request to {token_endpoint} failed: {error}"))
    })?;
    let status = response.status();
    let mut body = response.into_body();
    let text = body
        .read_to_string()
        .map_err(|error| TokenError::Other(anyhow!("failed to read token response: {error}")))?;
    if !status.is_success() {
        if let Ok(error) = serde_json::from_str::<OAuthErrorBody>(&text) {
            return Err(TokenError::OAuth {
                error: error.error,
                description: error.error_description,
            });
        }
        return Err(TokenError::Other(anyhow!(
            "token endpoint returned HTTP {}: {text}",
            status.as_u16()
        )));
    }
    let token: TokenResponse = serde_json::from_str(&text)
        .map_err(|error| TokenError::Other(anyhow!("failed to parse token response: {error}")))?;
    if !token.token_type.eq_ignore_ascii_case("bearer") {
        return Err(TokenError::Other(anyhow!(
            "authorization server returned unsupported token_type {}",
            token.token_type
        )));
    }
    Ok(token)
}

/// Absolute expiry for an `expires_in` relative to `now`.
pub fn expires_at(now: Timestamp, expires_in: Option<u64>) -> Option<Timestamp> {
    let seconds = i64::try_from(expires_in?).ok()?;
    now.checked_add(SignedDuration::from_secs(seconds)).ok()
}

/// Whether `token` should be refreshed before use: it has a refresh token
/// and a known expiry that is past, or within `skew` of, `now`.
pub fn needs_refresh(token: &StoredToken, now: Timestamp, skew: Duration) -> bool {
    if token.refresh_token.is_none() {
        return false;
    }
    let Some(expires_at) = token.expires_at else {
        return false;
    };
    let skew = SignedDuration::try_from(skew).unwrap_or(SignedDuration::ZERO);
    match expires_at.checked_sub(skew) {
        Ok(refresh_at) => refresh_at <= now,
        Err(_) => true,
    }
}

/// Whether `token` has a known expiry that is past, or within `skew` of,
/// `now` (refresh token or not).
pub fn expires_soon(token: &StoredToken, now: Timestamp, skew: Duration) -> bool {
    let Some(expires_at) = token.expires_at else {
        return false;
    };
    let skew = SignedDuration::try_from(skew).unwrap_or(SignedDuration::ZERO);
    expires_at.checked_sub(skew).is_ok_and(|at| at <= now) || expires_at <= now
}

/// Whether `token` carries everything a refresh-token grant needs.
pub fn can_refresh(token: &StoredToken) -> bool {
    token.refresh_token.is_some() && token.token_endpoint.is_some() && token.client_id.is_some()
}

/// Merge a refresh response into the stored token: new access token and
/// expiry, the rotated refresh token if one was issued (else the old one
/// is kept), and the granted scope (else the previous scope).
pub fn apply_refresh(
    previous: &StoredToken,
    response: TokenResponse,
    now: Timestamp,
) -> StoredToken {
    StoredToken {
        bearer_token: response.access_token,
        updated_at: now,
        expires_at: expires_at(now, response.expires_in),
        refresh_token: response
            .refresh_token
            .or_else(|| previous.refresh_token.clone()),
        scope: response.scope.or_else(|| previous.scope.clone()),
        ..previous.clone()
    }
}

/// Run a refresh-token grant for `token` (blocking).
pub fn refresh(
    token: &StoredToken,
    client_secret: Option<String>,
    timeout: Duration,
) -> Result<StoredToken, TokenError> {
    let (Some(refresh_token), Some(token_endpoint), Some(client_id)) = (
        &token.refresh_token,
        &token.token_endpoint,
        &token.client_id,
    ) else {
        return Err(TokenError::Other(anyhow!(
            "stored token has no refresh token / token endpoint / client id"
        )));
    };
    let mut form = vec![
        ("grant_type", "refresh_token".to_owned()),
        ("refresh_token", refresh_token.clone()),
    ];
    if let Some(resource) = &token.resource {
        form.push(("resource", resource.clone()));
    }
    let method = match (&client_secret, token.token_endpoint_auth_method.as_deref()) {
        (None, _) => "none".to_owned(),
        (Some(_), Some(method)) if method != "none" => method.to_owned(),
        (Some(_), _) => "client_secret_basic".to_owned(),
    };
    let client = ClientAuth {
        client_id: client_id.clone(),
        client_secret,
        method,
        assertion: None,
    };
    let agent = crate::tls::http_agent(timeout, None);
    let response = token_request(&agent, token_endpoint, form, &client)?;
    Ok(apply_refresh(token, response, Timestamp::now()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn token(expires_at: Option<Timestamp>, refresh: bool) -> StoredToken {
        StoredToken {
            bearer_token: "old-at".to_owned(),
            refresh_token: refresh.then(|| "old-rt".to_owned()),
            expires_at,
            scope: Some("a b".to_owned()),
            token_endpoint: Some("https://as.example/token".to_owned()),
            client_id: Some("cid".to_owned()),
            resource: Some("https://mcp.example/mcp".to_owned()),
            ..StoredToken::default()
        }
    }

    fn at(seconds: i64) -> Timestamp {
        Timestamp::from_second(seconds).unwrap()
    }

    #[test]
    fn refreshes_only_when_expired_or_within_skew() {
        let now = at(1_000_000);
        let skew = Duration::from_secs(60);
        // Far from expiry → no refresh.
        assert!(!needs_refresh(
            &token(Some(at(1_000_000 + 3600)), true),
            now,
            skew
        ));
        // Inside the skew window → refresh.
        assert!(needs_refresh(
            &token(Some(at(1_000_000 + 30)), true),
            now,
            skew
        ));
        // Exactly at the window edge → refresh.
        assert!(needs_refresh(
            &token(Some(at(1_000_000 + 60)), true),
            now,
            skew
        ));
        // Already expired → refresh.
        assert!(needs_refresh(&token(Some(at(999_000)), true), now, skew));
        // No refresh token, or unknown expiry → never proactively.
        assert!(!needs_refresh(&token(Some(at(999_000)), false), now, skew));
        assert!(!needs_refresh(&token(None, true), now, skew));
    }

    #[test]
    fn refresh_keeps_old_refresh_token_when_not_rotated() {
        let now = at(2_000_000);
        let previous = token(Some(at(1_000_000)), true);
        let refreshed = apply_refresh(
            &previous,
            TokenResponse {
                access_token: "new-at".to_owned(),
                token_type: "Bearer".to_owned(),
                expires_in: Some(300),
                refresh_token: None,
                scope: None,
            },
            now,
        );
        assert_eq!(refreshed.bearer_token, "new-at");
        assert_eq!(refreshed.refresh_token.as_deref(), Some("old-rt"));
        assert_eq!(refreshed.expires_at, Some(at(2_000_300)));
        assert_eq!(refreshed.scope.as_deref(), Some("a b"));
        assert_eq!(refreshed.resource, previous.resource);
        assert_eq!(refreshed.client_id, previous.client_id);
    }

    #[test]
    fn refresh_adopts_rotated_refresh_token_and_granted_scope() {
        let refreshed = apply_refresh(
            &token(None, true),
            TokenResponse {
                access_token: "new-at".to_owned(),
                token_type: "bearer".to_owned(),
                expires_in: None,
                refresh_token: Some("new-rt".to_owned()),
                scope: Some("a".to_owned()),
            },
            at(5),
        );
        assert_eq!(refreshed.refresh_token.as_deref(), Some("new-rt"));
        assert_eq!(refreshed.scope.as_deref(), Some("a"));
        assert_eq!(refreshed.expires_at, None);
    }

    #[test]
    fn token_errors_classify_invalid_grant() {
        let error = TokenError::OAuth {
            error: "invalid_grant".to_owned(),
            description: None,
        };
        assert!(error.is_invalid_grant());
        assert!(!error.is_invalid_client());
    }
}
