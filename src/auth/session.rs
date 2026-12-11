//! Runtime OAuth session for the Streamable HTTP transport.
//!
//! Owns the access token the transport sends and reacts to the server's
//! authorization challenges:
//!
//! - **Expiry** — at client build time a token that is expired or within
//!   [`REFRESH_SKEW`] of expiry is refreshed once (SEP-2207). Tokens far
//!   from expiry, or with unknown expiry, are used as-is: no refresh per call.
//! - **HTTP 401** — the stored token is stale: refresh once and retry; if
//!   that is impossible or fails, fail with "run `auth login`".
//! - **HTTP 403 `insufficient_scope`** (step-up, SEP-835 / SEP-2350) —
//!   re-authorize interactively with the union of previously requested /
//!   granted scopes and the challenged scopes when a terminal is attached
//!   and `--non-interactive` is not set; otherwise fail with the exact
//!   `auth login --scope …` to run. Step-ups are capped per process.
//! - **`client_credentials` clients** (machine-to-machine) — when a
//!   refresh is impossible, a new token is requested with the client's
//!   credentials on expiry, 401 and `insufficient_scope`, with no browser.
//! - **`invalid_grant`** on refresh — the stored token is cleared (unless
//!   another process refreshed it meanwhile) and the user is told to log in.

use std::io::IsTerminal;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Result, anyhow};
use jiff::Timestamp;

use super::challenge::{BearerChallenge, union_scopes};
use super::token::{self, REFRESH_SKEW, TokenError};
use crate::config::{AuthConfig, ResolvedAppConfig};
use crate::runtime::{StoredToken, TokenStore};

/// Interactive step-up re-authorizations allowed per process.
pub const MAX_STEP_UPS: u32 = 2;

/// Retries of one request after auth recovery (one refresh + one step-up).
pub const MAX_AUTH_RETRIES: u32 = 2;

#[derive(Debug)]
pub struct AuthSession {
    config_name: String,
    /// The command users type, for "run `<cli> auth login`" hints.
    cli_name: String,
    store: TokenStore,
    auth: AuthConfig,
    endpoint: String,
    /// `server.headers`, for the OAuth probe of the endpoint.
    headers: std::collections::BTreeMap<String, String>,
    client_name: String,
    browser_open_command: Option<String>,
    timeout: Duration,
    state: Mutex<SessionState>,
}

#[derive(Debug, Default)]
struct SessionState {
    token: Option<StoredToken>,
    /// Why the token went away (e.g. refresh rejected), for the next error.
    notice: Option<String>,
    step_ups: u32,
}

/// What became of a refresh attempt.
enum RefreshOutcome {
    Refreshed,
    /// The refresh token is dead and the stored token was cleared.
    Revoked,
    /// Transient failure; the old token is kept.
    Failed(String),
}

impl AuthSession {
    /// Load the stored token for `config`, refreshing it first when it is
    /// expired or about to expire.
    pub async fn load(config: &ResolvedAppConfig, token_path: PathBuf) -> Arc<Self> {
        let cli_name = config
            .config
            .branding
            .as_ref()
            .and_then(|branding| branding.name.clone())
            .unwrap_or_else(|| config.name.clone());
        let client_name = match &config.config.branding {
            Some(_) => cli_name.clone(),
            None => format!("mcp2cli {}", config.name),
        };
        let store = TokenStore::new(token_path);
        let token = if store.path().exists() {
            match store.get_blocking(&config.name) {
                Ok(token) => token,
                Err(error) => {
                    tracing::warn!(
                        config = %config.name,
                        %error,
                        "failed to read token store for bearer auth; proceeding unauthenticated"
                    );
                    None
                }
            }
        } else {
            None
        };
        let session = Arc::new(Self {
            config_name: config.name.clone(),
            cli_name,
            store,
            auth: config.config.auth.clone(),
            endpoint: config.config.server.endpoint.clone().unwrap_or_default(),
            headers: config.config.server.headers.clone(),
            client_name,
            browser_open_command: config.config.auth.browser_open_command.clone(),
            timeout: Duration::from_secs(config.config.defaults.timeout_seconds.max(1)),
            state: Mutex::new(SessionState {
                token,
                ..SessionState::default()
            }),
        });
        if let Some(current) = session.current() {
            if token::can_refresh(&current)
                && token::needs_refresh(&current, Timestamp::now(), REFRESH_SKEW)
            {
                if let RefreshOutcome::Failed(error) = session.refresh(current).await {
                    tracing::warn!(config = %session.config_name, %error, "token refresh failed; using the stored token");
                }
            } else if session.uses_client_credentials()
                && token::expires_soon(&current, Timestamp::now(), REFRESH_SKEW)
                && let Err(error) = session.acquire_client_credentials(None).await
            {
                tracing::warn!(config = %session.config_name, %error, "client credentials token request failed; using the stored token");
            }
        }
        session
    }

    /// The access token to send, if any.
    pub fn access_token(&self) -> Option<String> {
        self.current().map(|token| token.bearer_token)
    }

    fn current(&self) -> Option<StoredToken> {
        self.lock().token.clone()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, SessionState> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// React to an HTTP response's status / `WWW-Authenticate`.
    ///
    /// `attempt` counts retries already made for this request. Returns
    /// `Ok(true)` when the request should be retried with the (new) token,
    /// `Ok(false)` when the response is not an auth challenge this session
    /// handles, and an error with user-facing instructions otherwise.
    pub async fn recover(
        &self,
        status: u16,
        www_authenticate: Option<&str>,
        attempt: u32,
    ) -> Result<bool> {
        let challenge = www_authenticate.and_then(BearerChallenge::parse);
        match status {
            401 => self
                .recover_unauthorized(challenge, attempt)
                .await
                .map(|()| true),
            403 => match challenge {
                Some(challenge) if challenge.is_insufficient_scope() => {
                    self.step_up(challenge, attempt).await.map(|()| true)
                }
                _ => Ok(false),
            },
            _ => Ok(false),
        }
    }

    async fn recover_unauthorized(
        &self,
        challenge: Option<BearerChallenge>,
        attempt: u32,
    ) -> Result<()> {
        let current = self.current();
        if attempt == 0
            && let Some(current) = current.clone()
            && token::can_refresh(&current)
        {
            match self.refresh(current).await {
                RefreshOutcome::Refreshed => return Ok(()),
                RefreshOutcome::Revoked => {}
                RefreshOutcome::Failed(error) => {
                    self.lock().notice = Some(format!("token refresh failed: {error}"));
                }
            }
        }
        // A machine-to-machine client gets a new token without the user.
        if attempt == 0 && self.uses_client_credentials() {
            match self.acquire_client_credentials(None).await {
                Ok(()) => return Ok(()),
                Err(error) => {
                    self.lock().notice = Some(format!(
                        "client credentials token request failed: {error:#}"
                    ));
                }
            }
        }
        let detail = challenge
            .as_ref()
            .and_then(|c| c.error_description.clone().or_else(|| c.error.clone()))
            .map(|detail| format!(": {detail}"))
            .unwrap_or_default();
        let notice = self
            .lock()
            .notice
            .take()
            .map(|notice| format!(" ({notice})"))
            .unwrap_or_default();
        let message = if self.current().is_some() {
            format!(
                "the MCP server rejected the stored access token (HTTP 401{detail}){notice}. Run `{} auth login` to sign in again.",
                self.cli_name
            )
        } else {
            format!(
                "the MCP server requires authorization (HTTP 401{detail}){notice}. Run `{} auth login` to sign in.",
                self.cli_name
            )
        };
        Err(anyhow!(message))
    }

    async fn step_up(&self, challenge: BearerChallenge, attempt: u32) -> Result<()> {
        let required = challenge.scope.clone().unwrap_or_default();
        let current = self.current();
        let union = union_scopes([
            current.as_ref().and_then(|t| t.requested_scope.as_deref()),
            current.as_ref().and_then(|t| t.scope.as_deref()),
            Some(required.as_str()),
        ])
        .unwrap_or_default();
        let detail = challenge
            .error_description
            .as_deref()
            .map(|d| format!(" — {d}"))
            .unwrap_or_default();
        let instructions = format!("Run `{} auth login --scope \"{union}\"`", self.cli_name);

        if required.trim().is_empty() {
            return Err(anyhow!(
                "the MCP server denied the request for insufficient scope (HTTP 403{detail}) without naming the scopes it needs. {instructions} with the scopes the server documents."
            ));
        }
        let step_ups = self.lock().step_ups;
        if step_ups >= MAX_STEP_UPS || attempt >= MAX_AUTH_RETRIES {
            return Err(anyhow!(
                "the MCP server still requires scope(s) \"{required}\" after re-authorization (HTTP 403 insufficient_scope{detail}); giving up. The authorization server may not grant them to this account."
            ));
        }
        if self.uses_client_credentials() {
            self.lock().step_ups += 1;
            return self
                .acquire_client_credentials(Some(required.clone()))
                .await
                .map_err(|error| {
                    error.context(format!(
                        "requesting a token with scope(s) \"{required}\" failed (HTTP 403 insufficient_scope{detail})"
                    ))
                });
        }
        if !interactive() {
            return Err(anyhow!(
                "the MCP server requires additional scope(s) \"{required}\" for this operation (HTTP 403 insufficient_scope{detail}). {instructions} to re-authorize."
            ));
        }

        self.lock().step_ups += 1;
        eprintln!(
            "The server requires additional scope(s) \"{required}\"; starting browser re-authorization…"
        );
        let mut options = crate::auth::oauth::OAuthLoginOptions::new(
            self.endpoint.clone(),
            self.client_name.clone(),
            self.timeout,
        );
        options.browser_open_command = self.browser_open_command.clone();
        options.auth = self.auth.clone();
        options.headers = self.headers.clone();
        options.registration_store = Some((self.store.clone(), self.config_name.clone()));
        options.extra_scopes = Some(required.clone());
        options.previous = current;
        let result = tokio::task::spawn_blocking(move || crate::auth::oauth::login(options))
            .await
            .map_err(|error| anyhow!("re-authorization task failed: {error}"))?
            .map_err(|error| {
                error.context(format!(
                    "step-up re-authorization failed. {instructions} to retry."
                ))
            })?;
        self.store
            .put_blocking(&self.config_name, result.token.clone())?;
        self.lock().token = Some(result.token);
        Ok(())
    }

    /// Whether a pre-registered client uses the `client_credentials` grant,
    /// so tokens can be (re-)acquired without the user.
    fn uses_client_credentials(&self) -> bool {
        self.auth
            .clients
            .values()
            .any(|client| client.is_client_credentials())
    }

    /// Request a new token with the `client_credentials` grant (no browser)
    /// and persist it. `extra_scopes` are added to the previous scopes.
    async fn acquire_client_credentials(&self, extra_scopes: Option<String>) -> Result<()> {
        let mut options = crate::auth::oauth::OAuthLoginOptions::new(
            self.endpoint.clone(),
            self.client_name.clone(),
            self.timeout,
        );
        options.auth = self.auth.clone();
        options.headers = self.headers.clone();
        options.extra_scopes = extra_scopes;
        options.previous = self.current();
        options.client_credentials_only = true;
        let result = tokio::task::spawn_blocking(move || crate::auth::oauth::login(options))
            .await
            .map_err(|error| anyhow!("token request task failed: {error}"))??;
        self.store
            .put_blocking(&self.config_name, result.token.clone())?;
        self.lock().token = Some(result.token);
        Ok(())
    }

    /// Run a refresh-token grant for `current` and persist the outcome.
    async fn refresh(&self, current: StoredToken) -> RefreshOutcome {
        let secret = self.client_secret_for(&current);
        let timeout = self.timeout;
        let previous = current.clone();
        let result =
            tokio::task::spawn_blocking(move || token::refresh(&previous, secret, timeout))
                .await
                .unwrap_or_else(|error| {
                    Err(TokenError::Other(anyhow!("refresh task failed: {error}")))
                });
        match result {
            Ok(refreshed) => {
                if let Err(error) = self
                    .store
                    .put_blocking(&self.config_name, refreshed.clone())
                {
                    tracing::warn!(%error, "failed to persist refreshed token");
                }
                self.lock().token = Some(refreshed);
                RefreshOutcome::Refreshed
            }
            Err(error) if error.is_invalid_grant() => {
                // Another process may have rotated the refresh token first;
                // adopt its result instead of discarding a good token.
                if let Ok(Some(stored)) = self.store.get_blocking(&self.config_name)
                    && stored != current
                    && !token::needs_refresh(&stored, Timestamp::now(), REFRESH_SKEW)
                {
                    self.lock().token = Some(stored);
                    return RefreshOutcome::Refreshed;
                }
                if let Err(error) = self.store.remove_blocking(&self.config_name) {
                    tracing::warn!(%error, "failed to clear revoked token");
                }
                let mut state = self.lock();
                state.token = None;
                state.notice = Some(
                    "the stored refresh token was rejected (invalid_grant) and has been cleared"
                        .to_owned(),
                );
                RefreshOutcome::Revoked
            }
            Err(error) => RefreshOutcome::Failed(error.to_string()),
        }
    }

    /// The client secret for a confidential client's refresh: from
    /// `auth.clients.<issuer>` or the stored DCR registration — only when
    /// it belongs to the same issuer and client id the token was minted for.
    fn client_secret_for(&self, token: &StoredToken) -> Option<String> {
        let issuer = token.issuer.as_deref()?;
        let client_id = token.client_id.as_deref()?;
        if let Some(client) = self.auth.clients.get(issuer)
            && client.client_id == client_id
        {
            return client.resolve_secret().ok().flatten();
        }
        self.store
            .registration_blocking(&self.config_name, issuer)
            .ok()
            .flatten()
            .filter(|registration| registration.client_id == client_id)
            .and_then(|registration| registration.client_secret)
    }
}

/// Whether a browser re-authorization may be started: a terminal is
/// attached and `--non-interactive` was not given.
fn interactive() -> bool {
    !crate::mcp::handler::interaction_config().non_interactive
        && std::io::stdin().is_terminal()
        && std::io::stderr().is_terminal()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    fn resolved(dir: &std::path::Path) -> (ResolvedAppConfig, PathBuf) {
        let mut config = AppConfig::default();
        config.server.endpoint = Some("http://127.0.0.1:9/mcp".to_owned());
        (
            ResolvedAppConfig {
                name: "work".to_owned(),
                path: dir.join("work.yaml"),
                config,
            },
            dir.join("tokens.json"),
        )
    }

    /// A token endpoint that answers every request with `status` / `body`
    /// and records request bodies.
    fn fake_token_endpoint(
        status: &'static str,
        body: &'static str,
    ) -> (String, Arc<Mutex<Vec<String>>>) {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let seen: Arc<Mutex<Vec<String>>> = Arc::default();
        let record = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut request = Vec::new();
                let mut buf = [0_u8; 4096];
                while let Ok(n) = stream.read(&mut buf) {
                    if n == 0 {
                        break;
                    }
                    request.extend_from_slice(&buf[..n]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some((head, rest)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                name.eq_ignore_ascii_case("content-length")
                                    .then(|| value.trim().parse::<usize>().ok())?
                            })
                            .unwrap_or(0);
                        if rest.len() >= length {
                            record.lock().unwrap().push(rest.to_owned());
                            break;
                        }
                    }
                }
                let response = format!(
                    "HTTP/1.1 {status}\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes());
            }
        });
        (url, seen)
    }

    fn refreshable(token_endpoint: &str, expires_at: Timestamp) -> StoredToken {
        StoredToken {
            refresh_token: Some("old-rt".to_owned()),
            expires_at: Some(expires_at),
            scope: Some("mcp".to_owned()),
            issuer: Some("https://as.example".to_owned()),
            token_endpoint: Some(token_endpoint.to_owned()),
            client_id: Some("cid".to_owned()),
            resource: Some("https://mcp.example/mcp".to_owned()),
            token_endpoint_auth_method: Some("none".to_owned()),
            ..StoredToken::bearer("old-at".to_owned(), None)
        }
    }

    fn in_seconds(seconds: i64) -> Timestamp {
        Timestamp::now()
            .checked_add(jiff::SignedDuration::from_secs(seconds))
            .unwrap()
    }

    #[tokio::test]
    async fn expired_token_is_refreshed_at_load_keeping_the_refresh_token() {
        let (endpoint, seen) = fake_token_endpoint(
            "200 OK",
            r#"{"access_token":"new-at","token_type":"Bearer","expires_in":3600}"#,
        );
        let dir = tempfile::TempDir::new().unwrap();
        let (config, path) = resolved(dir.path());
        let store = TokenStore::new(path.clone());
        store
            .put_blocking("work", refreshable(&endpoint, in_seconds(30)))
            .unwrap();

        let session = AuthSession::load(&config, path).await;
        assert_eq!(session.access_token().as_deref(), Some("new-at"));
        let bodies = seen.lock().unwrap().clone();
        assert_eq!(bodies.len(), 1);
        assert!(
            bodies[0].contains("grant_type=refresh_token"),
            "{}",
            bodies[0]
        );
        assert!(bodies[0].contains("refresh_token=old-rt"), "{}", bodies[0]);
        assert!(
            bodies[0].contains("resource=https%3A%2F%2Fmcp.example%2Fmcp"),
            "{}",
            bodies[0]
        );
        assert!(bodies[0].contains("client_id=cid"), "{}", bodies[0]);
        let stored = store.get_blocking("work").unwrap().unwrap();
        assert_eq!(stored.bearer_token, "new-at");
        assert_eq!(stored.refresh_token.as_deref(), Some("old-rt"));
        assert!(stored.expires_at.unwrap() > in_seconds(3000));
    }

    #[tokio::test]
    async fn fresh_token_is_not_refreshed() {
        let (endpoint, seen) = fake_token_endpoint("500 Internal Server Error", "{}");
        let dir = tempfile::TempDir::new().unwrap();
        let (config, path) = resolved(dir.path());
        TokenStore::new(path.clone())
            .put_blocking("work", refreshable(&endpoint, in_seconds(3600)))
            .unwrap();
        let session = AuthSession::load(&config, path).await;
        assert_eq!(session.access_token().as_deref(), Some("old-at"));
        assert!(seen.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn unauthorized_refreshes_once_then_retries() {
        let (endpoint, seen) = fake_token_endpoint(
            "200 OK",
            r#"{"access_token":"new-at","token_type":"Bearer","refresh_token":"new-rt"}"#,
        );
        let dir = tempfile::TempDir::new().unwrap();
        let (config, path) = resolved(dir.path());
        TokenStore::new(path.clone())
            .put_blocking("work", refreshable(&endpoint, in_seconds(3600)))
            .unwrap();
        let session = AuthSession::load(&config, path).await;
        assert!(
            session
                .recover(401, Some(r#"Bearer error="invalid_token""#), 0)
                .await
                .unwrap()
        );
        assert_eq!(session.access_token().as_deref(), Some("new-at"));
        assert_eq!(seen.lock().unwrap().len(), 1);
        // A second 401 for the same request is not retried again.
        let error = session
            .recover(401, Some(r#"Bearer error="invalid_token""#), 1)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("auth login"), "{error}");
        assert_eq!(seen.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn invalid_grant_clears_the_token_and_asks_for_login() {
        let (endpoint, _) = fake_token_endpoint(
            "400 Bad Request",
            r#"{"error":"invalid_grant","error_description":"revoked"}"#,
        );
        let dir = tempfile::TempDir::new().unwrap();
        let (config, path) = resolved(dir.path());
        let store = TokenStore::new(path.clone());
        store
            .put_blocking("work", refreshable(&endpoint, in_seconds(-10)))
            .unwrap();
        let session = AuthSession::load(&config, path).await;
        assert!(session.access_token().is_none());
        assert!(store.get_blocking("work").unwrap().is_none());
        let error = session.recover(401, None, 0).await.unwrap_err().to_string();
        assert!(error.contains("invalid_grant"), "{error}");
        assert!(error.contains("work auth login"), "{error}");
    }

    #[tokio::test]
    async fn unauthorized_without_token_tells_the_user_to_log_in() {
        let dir = tempfile::TempDir::new().unwrap();
        let (config, path) = resolved(dir.path());
        let session = AuthSession::load(&config, path).await;
        assert!(session.access_token().is_none());
        let error = session
            .recover(401, Some(r#"Bearer resource_metadata="x""#), 0)
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("work auth login"), "{error}");
        // Non-auth statuses and non-scope 403s pass through.
        assert!(!session.recover(500, None, 0).await.unwrap());
        assert!(
            !session
                .recover(403, Some("Bearer error=\"invalid_token\""), 0)
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn insufficient_scope_non_interactive_reports_the_scope_union() {
        let dir = tempfile::TempDir::new().unwrap();
        let (config, path) = resolved(dir.path());
        TokenStore::new(path.clone())
            .put_blocking(
                "work",
                StoredToken {
                    scope: Some("files:read".to_owned()),
                    requested_scope: Some("files:read mcp".to_owned()),
                    ..StoredToken::bearer("at".to_owned(), None)
                },
            )
            .unwrap();
        let session = AuthSession::load(&config, path).await;
        // Tests never run with a TTY on stdin+stderr, so this is the
        // non-interactive path.
        let error = session
            .recover(
                403,
                Some(r#"Bearer error="insufficient_scope", scope="files:write files:read""#),
                0,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(
            error.contains(r#"auth login --scope "files:read mcp files:write""#),
            "{error}"
        );
        // Retry limit.
        let error = session
            .recover(
                403,
                Some(r#"Bearer error="insufficient_scope", scope="files:write""#),
                MAX_AUTH_RETRIES,
            )
            .await
            .unwrap_err()
            .to_string();
        assert!(error.contains("giving up"), "{error}");
    }
}
