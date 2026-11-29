//! Token store — cached bearer tokens and OAuth refresh material.
//!
//! Backs the `auth login/logout/status` commands in
//! [`crate::apps::bridge`] and the bearer-token injection in the
//! streamable-HTTP transport ([`crate::mcp::client`]). Tokens are
//! keyed by config name so multiple MCP server bindings can each hold
//! their own credentials.
//!
//! Storage is a JSON file under the runtime data dir; access is
//! a read-modify-write of the whole file, replaced atomically via
//! rename. File permissions are tightened to `0600` on Unix at write
//! time. OAuth tokens carry their refresh material (refresh token,
//! absolute expiry, scopes, issuer, token endpoint, client id, resource)
//! so the transport can refresh them; DCR client registrations are kept
//! per authorization-server issuer (SEP-2352).

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};

/// A stored credential for one config.
///
/// Only `bearer_token`, `account` and `updated_at` existed in early
/// versions of the store; every OAuth field added since is optional and
/// skipped when absent, so token files written by older releases still
/// load (and tokens captured with `--input-json`/stdin stay minimal).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredToken {
    pub bearer_token: String,
    pub account: Option<String>,
    pub updated_at: Timestamp,
    /// OAuth refresh token, when the authorization server issued one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refresh_token: Option<String>,
    /// Absolute expiry of `bearer_token` (from the token response's `expires_in`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<Timestamp>,
    /// Space-separated scopes the authorization server granted (the
    /// token response's `scope`, or the requested scopes when it omitted it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    /// Space-separated scopes the client asked for at authorization time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requested_scope: Option<String>,
    /// Issuer identifier of the authorization server that minted the token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    /// Token endpoint used for refresh-token grants.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint: Option<String>,
    /// OAuth `client_id` the token was issued to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_id: Option<String>,
    /// RFC 8707 `resource` (canonical MCP server URI) the token is bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<String>,
    /// How the client authenticates at the token endpoint
    /// (`none`, `client_secret_basic`, `client_secret_post`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint_auth_method: Option<String>,
}

impl StoredToken {
    /// A plain bearer token with no OAuth refresh material.
    pub fn bearer(bearer_token: String, account: Option<String>) -> Self {
        Self {
            bearer_token,
            account,
            updated_at: Timestamp::now(),
            ..Self::default()
        }
    }
}

/// Client credentials obtained through Dynamic Client Registration,
/// persisted per authorization server (SEP-2352: credentials are bound to
/// the issuer that minted them and are never presented to another one).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct StoredClientRegistration {
    pub client_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret: Option<String>,
    /// RFC 7591 `client_secret_expires_at` (0 / absent = never).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub client_secret_expires_at: Option<i64>,
    #[serde(default)]
    pub redirect_uris: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token_endpoint_auth_method: Option<String>,
    pub registered_at: Timestamp,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct TokenStoreData {
    #[serde(default)]
    tokens: BTreeMap<String, StoredToken>,
    /// config name → issuer → DCR registration.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    registrations: BTreeMap<String, BTreeMap<String, StoredClientRegistration>>,
}

/// JSON-file-backed token store. All operations read and rewrite the
/// whole (small) file; the async methods simply wrap the blocking ones so
/// both the async runtime and the blocking OAuth flow can share it.
#[derive(Debug, Clone)]
pub struct TokenStore {
    path: PathBuf,
}

impl TokenStore {
    pub fn new(path: PathBuf) -> Self {
        Self { path }
    }

    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    pub async fn get(&self, config_name: &str) -> Result<Option<StoredToken>> {
        self.get_blocking(config_name)
    }

    pub async fn put(&self, config_name: &str, token: StoredToken) -> Result<()> {
        self.put_blocking(config_name, token)
    }

    /// Remove the stored token for `config_name`. DCR client registrations
    /// are kept: they belong to the client, not to the user session, and
    /// reusing them avoids piling up registrations at the server.
    pub async fn remove(&self, config_name: &str) -> Result<()> {
        self.remove_blocking(config_name)
    }

    pub fn get_blocking(&self, config_name: &str) -> Result<Option<StoredToken>> {
        Ok(self.load()?.tokens.get(config_name).cloned())
    }

    pub fn put_blocking(&self, config_name: &str, token: StoredToken) -> Result<()> {
        let mut data = self.load()?;
        data.tokens.insert(config_name.to_owned(), token);
        self.save(&data)
    }

    pub fn remove_blocking(&self, config_name: &str) -> Result<()> {
        let mut data = self.load()?;
        if data.tokens.remove(config_name).is_none() && !self.path.exists() {
            return Ok(());
        }
        self.save(&data)
    }

    /// The DCR registration for `config_name` at authorization server `issuer`.
    pub fn registration_blocking(
        &self,
        config_name: &str,
        issuer: &str,
    ) -> Result<Option<StoredClientRegistration>> {
        Ok(self
            .load()?
            .registrations
            .get(config_name)
            .and_then(|by_issuer| by_issuer.get(issuer))
            .cloned())
    }

    /// Store (`Some`) or forget (`None`) the DCR registration for
    /// `config_name` at authorization server `issuer`.
    pub fn set_registration_blocking(
        &self,
        config_name: &str,
        issuer: &str,
        registration: Option<StoredClientRegistration>,
    ) -> Result<()> {
        let mut data = self.load()?;
        match registration {
            Some(registration) => {
                data.registrations
                    .entry(config_name.to_owned())
                    .or_default()
                    .insert(issuer.to_owned(), registration);
            }
            None => {
                if let Some(by_issuer) = data.registrations.get_mut(config_name) {
                    by_issuer.remove(issuer);
                    if by_issuer.is_empty() {
                        data.registrations.remove(config_name);
                    }
                }
            }
        }
        self.save(&data)
    }

    fn load(&self) -> Result<TokenStoreData> {
        if !self.path.exists() {
            return Ok(TokenStoreData::default());
        }
        let bytes = std::fs::read(&self.path)
            .with_context(|| format!("failed to read token store: {}", self.path.display()))?;
        serde_json::from_slice(&bytes)
            .with_context(|| format!("failed to parse token store: {}", self.path.display()))
    }

    fn save(&self, data: &TokenStoreData) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            std::fs::create_dir_all(parent).with_context(|| {
                format!(
                    "failed to create token store directory: {}",
                    parent.display()
                )
            })?;
        }
        let bytes =
            serde_json::to_vec_pretty(data).context("failed to serialize token store data")?;
        // Write to a sibling temp file and rename so a concurrent reader
        // (another mcp2cli process refreshing the same token) never sees a
        // half-written file. Permissions are tightened before the rename.
        let tmp = self
            .path
            .with_extension(format!("tmp-{}", std::process::id()));
        std::fs::write(&tmp, &bytes)
            .with_context(|| format!("failed to write token store: {}", tmp.display()))?;
        // Bearer tokens / OAuth material must not be world- or group-readable.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600)).with_context(
                || {
                    format!(
                        "failed to tighten token store permissions: {}",
                        tmp.display()
                    )
                },
            )?;
        }
        std::fs::rename(&tmp, &self.path)
            .with_context(|| format!("failed to write token store: {}", self.path.display()))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[tokio::test]
    async fn round_trips_token() {
        let dir = TempDir::new().unwrap();
        let store = TokenStore::new(dir.path().join("tokens.json"));

        assert!(store.get("work").await.unwrap().is_none());

        let token = StoredToken {
            bearer_token: "tok-abc".to_owned(),
            account: Some("user@example.com".to_owned()),
            updated_at: Timestamp::now(),
            ..StoredToken::default()
        };
        store.put("work", token.clone()).await.unwrap();

        let loaded = store.get("work").await.unwrap().unwrap();
        assert_eq!(loaded.bearer_token, "tok-abc");
        assert_eq!(loaded.account.as_deref(), Some("user@example.com"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn put_tightens_file_permissions_to_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("tokens.json");
        let store = TokenStore::new(path.clone());
        store
            .put(
                "work",
                StoredToken {
                    bearer_token: "secret".to_owned(),
                    account: None,
                    updated_at: Timestamp::now(),
                    ..StoredToken::default()
                },
            )
            .await
            .unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600, "token store must be owner-only");
    }

    #[tokio::test]
    async fn remove_clears_token() {
        let dir = TempDir::new().unwrap();
        let store = TokenStore::new(dir.path().join("tokens.json"));

        store
            .put(
                "work",
                StoredToken {
                    bearer_token: "tok-abc".to_owned(),
                    account: None,
                    updated_at: Timestamp::now(),
                    ..StoredToken::default()
                },
            )
            .await
            .unwrap();
        store.remove("work").await.unwrap();

        assert!(store.get("work").await.unwrap().is_none());
    }

    #[tokio::test]
    async fn loads_token_files_written_before_oauth_refresh_fields_existed() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("tokens.json");
        std::fs::write(
            &path,
            r#"{"tokens":{"work":{"bearer_token":"legacy","account":null,"updated_at":"2025-01-02T03:04:05Z"}}}"#,
        )
        .unwrap();
        let store = TokenStore::new(path.clone());
        let token = store.get("work").await.unwrap().unwrap();
        assert_eq!(token.bearer_token, "legacy");
        assert!(token.refresh_token.is_none());
        assert!(token.expires_at.is_none());
        assert!(token.issuer.is_none());

        // A plain bearer token round-trips without growing new keys, so
        // older releases can still read files this one writes.
        store
            .put("work", StoredToken::bearer("plain".to_owned(), None))
            .await
            .unwrap();
        let raw: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let entry = raw["tokens"]["work"].as_object().unwrap();
        let mut keys: Vec<_> = entry.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["account", "bearer_token", "updated_at"]);
        assert!(raw.get("registrations").is_none());
    }

    #[tokio::test]
    async fn round_trips_oauth_refresh_material() {
        let dir = TempDir::new().unwrap();
        let store = TokenStore::new(dir.path().join("tokens.json"));
        let token = StoredToken {
            bearer_token: "at".to_owned(),
            refresh_token: Some("rt".to_owned()),
            expires_at: Some(Timestamp::from_second(1_900_000_000).unwrap()),
            scope: Some("files:read offline_access".to_owned()),
            requested_scope: Some("files:read offline_access".to_owned()),
            issuer: Some("https://as.example".to_owned()),
            token_endpoint: Some("https://as.example/token".to_owned()),
            client_id: Some("cid".to_owned()),
            resource: Some("https://mcp.example/mcp".to_owned()),
            token_endpoint_auth_method: Some("none".to_owned()),
            ..StoredToken::bearer(String::new(), None)
        };
        store.put("work", token.clone()).await.unwrap();
        assert_eq!(store.get("work").await.unwrap().unwrap(), token);
    }

    #[test]
    fn registrations_are_keyed_by_issuer_and_survive_logout() {
        let dir = TempDir::new().unwrap();
        let store = TokenStore::new(dir.path().join("tokens.json"));
        let registration = StoredClientRegistration {
            client_id: "dcr-a".to_owned(),
            redirect_uris: vec!["http://127.0.0.1:5000/callback".to_owned()],
            registered_at: Timestamp::now(),
            ..StoredClientRegistration::default()
        };
        store
            .set_registration_blocking("work", "https://a.example", Some(registration.clone()))
            .unwrap();
        assert_eq!(
            store
                .registration_blocking("work", "https://a.example")
                .unwrap(),
            Some(registration)
        );
        // Never handed out for a different authorization server.
        assert!(
            store
                .registration_blocking("work", "https://b.example")
                .unwrap()
                .is_none()
        );
        store
            .put_blocking("work", StoredToken::bearer("t".to_owned(), None))
            .unwrap();
        store.remove_blocking("work").unwrap();
        assert!(
            store
                .registration_blocking("work", "https://a.example")
                .unwrap()
                .is_some()
        );
        store
            .set_registration_blocking("work", "https://a.example", None)
            .unwrap();
        assert!(
            store
                .registration_blocking("work", "https://a.example")
                .unwrap()
                .is_none()
        );
    }
}
