//! OAuth client registration for `auth login` (MCP 2026-07-28
//! "Client Registration").
//!
//! Priority order, as the specification recommends:
//!
//! 1. **Pre-registered** credentials from `auth.clients.<issuer>` — bound
//!    to that exact issuer (SEP-2352), never offered to another server.
//! 2. **Client ID Metadata Document** (SEP-991) — when the authorization
//!    server advertises `client_id_metadata_document_supported: true` and
//!    `auth.client_metadata_url` is configured; the URL *is* the client id.
//! 3. **Dynamic Client Registration** (deprecated, RFC 7591) — when the
//!    server has a `registration_endpoint`. Registrations are persisted per
//!    issuer and reused; a different issuer always gets its own.
//! 4. Otherwise an error explaining how to configure a client.
//!
//! Everything here is pure (no network) except [`bind_redirect`], which
//! binds the loopback callback listener.

use std::net::{IpAddr, Ipv4Addr, TcpListener};

use anyhow::{Result, anyhow};
use jiff::Timestamp;
use serde::Serialize;
use url::Url;

use crate::config::AuthConfig;
use crate::runtime::StoredClientRegistration;

/// Default path of the loopback redirect URI.
pub const DEFAULT_CALLBACK_PATH: &str = "/callback";

/// How `auth login` will identify itself to the authorization server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientChoice {
    /// `auth.clients.<issuer>` from config.
    PreRegistered {
        client_id: String,
        client_secret: Option<String>,
        redirect_uri: Option<String>,
    },
    /// Client ID Metadata Document: `client_id` is the document URL.
    MetadataDocument { client_id: String },
    /// A DCR registration persisted from an earlier login at this issuer.
    StoredDynamic(StoredClientRegistration),
    /// Register a new client at the issuer's registration endpoint.
    RegisterDynamic { registration_endpoint: String },
}

impl ClientChoice {
    pub fn method(&self) -> &'static str {
        match self {
            Self::PreRegistered { .. } => "pre_registered",
            Self::MetadataDocument { .. } => "client_id_metadata_document",
            Self::StoredDynamic(_) | Self::RegisterDynamic { .. } => "dynamic_client_registration",
        }
    }
}

/// The authorization-server capabilities registration depends on.
#[derive(Debug, Clone, Copy, Default)]
pub struct RegistrationSupport<'a> {
    pub client_id_metadata_document_supported: bool,
    pub registration_endpoint: Option<&'a str>,
}

/// Pick the client registration mechanism for authorization server `issuer`.
pub fn choose_client(
    issuer: &str,
    auth: &AuthConfig,
    support: RegistrationSupport<'_>,
    stored: Option<StoredClientRegistration>,
    now: Timestamp,
) -> Result<ClientChoice> {
    // 1. Pre-registered credentials, keyed by exact issuer string.
    if let Some(client) = auth.clients.get(issuer) {
        return Ok(ClientChoice::PreRegistered {
            client_id: client.client_id.clone(),
            client_secret: client.resolve_secret()?,
            redirect_uri: client.redirect_uri.clone(),
        });
    }

    // 2. Client ID Metadata Document.
    if support.client_id_metadata_document_supported
        && let Some(url) = &auth.client_metadata_url
    {
        return Ok(ClientChoice::MetadataDocument {
            client_id: url.clone(),
        });
    }

    // 3. Dynamic Client Registration (deprecated, still supported).
    if let Some(endpoint) = support.registration_endpoint {
        if let Some(stored) = stored.filter(|stored| !registration_expired(stored, now)) {
            return Ok(ClientChoice::StoredDynamic(stored));
        }
        return Ok(ClientChoice::RegisterDynamic {
            registration_endpoint: endpoint.to_owned(),
        });
    }

    // 4. Nothing usable — tell the user how to configure a client.
    let mut message = format!(
        "authorization server {issuer} offers no client registration this CLI can use \
         (no registration_endpoint"
    );
    if support.client_id_metadata_document_supported {
        message.push_str(
            "; it supports Client ID Metadata Documents but auth.client_metadata_url is not set)",
        );
    } else {
        message.push_str(", no client_id_metadata_document_supported)");
    }
    message.push_str(&format!(
        ". Register an OAuth client with the server's operator and add it to the config:\n\n  \
         auth:\n    clients:\n      \"{issuer}\":\n        client_id: <your-client-id>\n        \
         # client_secret_env: MY_CLIENT_SECRET   # confidential clients only\n"
    ));
    if !auth.clients.is_empty() {
        let configured: Vec<&str> = auth.clients.keys().map(String::as_str).collect();
        message.push_str(&format!(
            "\nauth.clients has entries only for: {} — pre-registered credentials are bound to \
             their issuer and are not reused for {issuer}.",
            configured.join(", ")
        ));
    }
    Err(anyhow!(message))
}

/// Whether a DCR registration's `client_secret` has expired
/// (`client_secret_expires_at`, 0 = never).
pub fn registration_expired(registration: &StoredClientRegistration, now: Timestamp) -> bool {
    registration.client_secret.is_some()
        && registration
            .client_secret_expires_at
            .is_some_and(|at| at != 0 && at <= now.as_second())
}

/// RFC 7591 registration request body. Per MCP 2026-07-28 the client
/// declares `application_type: "native"` (SEP-837: a CLI on a loopback
/// redirect is a native app; OIDC servers default to `web` otherwise) and
/// lists `refresh_token` among its grant types (SEP-2207).
#[derive(Debug, Serialize)]
pub struct ClientRegistrationRequest {
    pub redirect_uris: Vec<String>,
    pub client_name: String,
    pub application_type: &'static str,
    pub grant_types: Vec<&'static str>,
    pub response_types: Vec<&'static str>,
    pub token_endpoint_auth_method: &'static str,
}

pub fn dcr_request(redirect_uri: &str, client_name: &str) -> ClientRegistrationRequest {
    ClientRegistrationRequest {
        redirect_uris: vec![redirect_uri.to_owned()],
        client_name: client_name.to_owned(),
        application_type: "native",
        grant_types: vec!["authorization_code", "refresh_token"],
        response_types: vec!["code"],
        token_endpoint_auth_method: "none",
    }
}

/// How to authenticate at the token endpoint. Public clients send only
/// `client_id`; confidential ones prefer `client_secret_basic` (the RFC 8414
/// default when the server lists nothing) and fall back to
/// `client_secret_post`.
pub fn token_endpoint_auth_method(has_secret: bool, supported: &[String]) -> &'static str {
    if !has_secret {
        return "none";
    }
    let supports = |method: &str| supported.iter().any(|m| m == method);
    if supported.is_empty() || supports("client_secret_basic") {
        "client_secret_basic"
    } else if supports("client_secret_post") {
        "client_secret_post"
    } else {
        "client_secret_basic"
    }
}

/// Validate a Client ID Metadata Document URL
/// (draft-ietf-oauth-client-id-metadata-document §3): `https`, a path other
/// than `/`, no userinfo, no fragment, no dot segments.
pub fn validate_client_metadata_url(raw: &str) -> Result<Url> {
    let url = Url::parse(raw).map_err(|error| anyhow!("invalid URL '{raw}': {error}"))?;
    if url.scheme() != "https" {
        return Err(anyhow!("client metadata URL must use https: {raw}"));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(anyhow!(
            "client metadata URL must not contain userinfo: {raw}"
        ));
    }
    if url.fragment().is_some() {
        return Err(anyhow!(
            "client metadata URL must not contain a fragment: {raw}"
        ));
    }
    let path = url.path();
    if path.is_empty() || path == "/" {
        return Err(anyhow!(
            "client metadata URL must have a path (e.g. https://example.com/mcp2cli/client.json): {raw}"
        ));
    }
    // `Url` resolves dot segments on parse, so compare against the raw input.
    if raw
        .split(['?', '#'])
        .next()
        .unwrap_or(raw)
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err(anyhow!(
            "client metadata URL must not contain . or .. path segments: {raw}"
        ));
    }
    Ok(url)
}

/// A loopback redirect URI (RFC 8252 §7.3) the callback listener can serve.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LoopbackRedirect {
    /// Host as written (`127.0.0.1`, `localhost`, `[::1]`).
    pub host: String,
    pub ip: IpAddr,
    /// Explicit port, or `None` when any port is acceptable.
    pub port: Option<u16>,
    pub path: String,
}

/// Parse an `http://` loopback redirect URI.
pub fn parse_loopback_redirect(raw: &str) -> Result<LoopbackRedirect> {
    let url = Url::parse(raw).map_err(|error| anyhow!("invalid redirect URI '{raw}': {error}"))?;
    if url.scheme() != "http" {
        return Err(anyhow!(
            "redirect URI must be an http loopback URI (http://127.0.0.1/…): {raw}"
        ));
    }
    let (host, ip) = match url.host() {
        Some(url::Host::Ipv4(ip)) if ip.is_loopback() => (ip.to_string(), IpAddr::V4(ip)),
        Some(url::Host::Ipv6(ip)) if ip.is_loopback() => (format!("[{ip}]"), IpAddr::V6(ip)),
        Some(url::Host::Domain(domain)) if domain.eq_ignore_ascii_case("localhost") => {
            ("localhost".to_owned(), IpAddr::V4(Ipv4Addr::LOCALHOST))
        }
        _ => {
            return Err(anyhow!(
                "redirect URI must point at the loopback interface (127.0.0.1, [::1] or localhost): {raw}"
            ));
        }
    };
    if url.fragment().is_some() {
        return Err(anyhow!("redirect URI must not contain a fragment: {raw}"));
    }
    let path = match url.path() {
        "" => "/".to_owned(),
        path => path.to_owned(),
    };
    Ok(LoopbackRedirect {
        host,
        ip,
        port: url.port(),
        path,
    })
}

/// The bound callback listener and the exact redirect URI to send.
#[derive(Debug)]
pub struct BoundRedirect {
    pub listener: TcpListener,
    pub redirect_uri: String,
    pub path: String,
}

/// Bind the loopback callback listener.
///
/// `candidates` are the redirect URIs the client is registered with (a
/// pre-registered `redirect_uri`, a Client ID Metadata Document's
/// `redirect_uris`, or a stored DCR registration's). Non-loopback entries
/// are skipped. A candidate with an explicit port is bound on exactly that
/// port and sent verbatim (exact-match servers accept it); a port-less
/// candidate gets `fixed_port` or an ephemeral one, relying on the
/// loopback "any port" rule of RFC 8252 §7.3 / OAuth 2.1 §8.4.2 that
/// CIMD servers apply. With no candidates the default
/// `http://127.0.0.1:<port>/callback` is used.
///
/// Returns `Ok(None)` when candidates were given but none could be bound
/// (e.g. the registered port is busy).
pub fn bind_redirect(
    candidates: &[String],
    fixed_port: Option<u16>,
) -> Result<Option<BoundRedirect>> {
    if candidates.is_empty() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let listener = TcpListener::bind((ip, fixed_port.unwrap_or(0))).map_err(|error| {
            anyhow!(
                "failed to bind local OAuth callback listener on 127.0.0.1:{}: {error}",
                fixed_port.unwrap_or(0)
            )
        })?;
        let port = listener.local_addr()?.port();
        return Ok(Some(BoundRedirect {
            listener,
            redirect_uri: format!("http://127.0.0.1:{port}{DEFAULT_CALLBACK_PATH}"),
            path: DEFAULT_CALLBACK_PATH.to_owned(),
        }));
    }

    for candidate in candidates {
        let Ok(redirect) = parse_loopback_redirect(candidate) else {
            continue;
        };
        let port = redirect.port.or(fixed_port).unwrap_or(0);
        let Ok(listener) = TcpListener::bind((redirect.ip, port)) else {
            continue;
        };
        let redirect_uri = if redirect.port.is_some() {
            candidate.clone()
        } else {
            let bound = listener.local_addr()?.port();
            format!("http://{}:{bound}{}", redirect.host, redirect.path)
        };
        return Ok(Some(BoundRedirect {
            listener,
            redirect_uri,
            path: redirect.path,
        }));
    }
    Ok(None)
}

/// From a Client ID Metadata Document, check its `client_id` matches the
/// document URL exactly and return its loopback `redirect_uris`.
pub fn metadata_document_redirects(
    document: &serde_json::Value,
    document_url: &str,
) -> Result<Vec<String>> {
    let client_id = document
        .get("client_id")
        .and_then(serde_json::Value::as_str)
        .ok_or_else(|| anyhow!("client metadata document at {document_url} has no client_id"))?;
    if client_id != document_url {
        return Err(anyhow!(
            "client metadata document client_id '{client_id}' does not match its URL '{document_url}' exactly"
        ));
    }
    let redirects: Vec<String> = document
        .get("redirect_uris")
        .and_then(serde_json::Value::as_array)
        .map(|uris| {
            uris.iter()
                .filter_map(serde_json::Value::as_str)
                .filter(|uri| parse_loopback_redirect(uri).is_ok())
                .map(ToOwned::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if redirects.is_empty() {
        return Err(anyhow!(
            "client metadata document at {document_url} lists no loopback redirect_uris; add one \
             such as \"http://127.0.0.1/callback\" (any port) or \"http://127.0.0.1:33418/callback\""
        ));
    }
    Ok(redirects)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::OAuthClientConfig;

    const ISSUER: &str = "https://as.example";

    fn support(cimd: bool, dcr: bool) -> RegistrationSupport<'static> {
        RegistrationSupport {
            client_id_metadata_document_supported: cimd,
            registration_endpoint: dcr.then_some("https://as.example/register"),
        }
    }

    fn config_with_everything() -> AuthConfig {
        let mut auth = AuthConfig {
            client_metadata_url: Some("https://cli.example/client.json".to_owned()),
            ..AuthConfig::default()
        };
        auth.clients.insert(
            ISSUER.to_owned(),
            OAuthClientConfig {
                client_id: "pre".to_owned(),
                client_secret: Some("s3cret".to_owned()),
                ..OAuthClientConfig::default()
            },
        );
        auth
    }

    fn stored(client_id: &str) -> StoredClientRegistration {
        StoredClientRegistration {
            client_id: client_id.to_owned(),
            redirect_uris: vec!["http://127.0.0.1:4100/callback".to_owned()],
            registered_at: Timestamp::now(),
            ..StoredClientRegistration::default()
        }
    }

    #[test]
    fn pre_registered_client_wins_over_cimd_and_dcr() {
        let choice = choose_client(
            ISSUER,
            &config_with_everything(),
            support(true, true),
            Some(stored("dcr")),
            Timestamp::now(),
        )
        .unwrap();
        assert_eq!(
            choice,
            ClientChoice::PreRegistered {
                client_id: "pre".to_owned(),
                client_secret: Some("s3cret".to_owned()),
                redirect_uri: None,
            }
        );
    }

    #[test]
    fn pre_registered_client_is_bound_to_its_issuer() {
        // Same config, but the server now points at a different AS: the
        // pre-registered credentials must not be reused (SEP-2352).
        let choice = choose_client(
            "https://other-as.example",
            &config_with_everything(),
            support(true, true),
            None,
            Timestamp::now(),
        )
        .unwrap();
        assert_eq!(
            choice,
            ClientChoice::MetadataDocument {
                client_id: "https://cli.example/client.json".to_owned()
            }
        );
    }

    #[test]
    fn cimd_requires_server_support_and_a_configured_url() {
        let mut auth = config_with_everything();
        auth.clients.clear();
        // Server does not advertise CIMD → DCR.
        assert!(matches!(
            choose_client(ISSUER, &auth, support(false, true), None, Timestamp::now()).unwrap(),
            ClientChoice::RegisterDynamic { .. }
        ));
        // Server advertises CIMD but no URL configured → DCR.
        auth.client_metadata_url = None;
        assert!(matches!(
            choose_client(ISSUER, &auth, support(true, true), None, Timestamp::now()).unwrap(),
            ClientChoice::RegisterDynamic { .. }
        ));
    }

    #[test]
    fn stored_dcr_registration_is_reused_unless_its_secret_expired() {
        let auth = AuthConfig::default();
        let choice = choose_client(
            ISSUER,
            &auth,
            support(false, true),
            Some(stored("dcr-1")),
            Timestamp::now(),
        )
        .unwrap();
        assert_eq!(
            choice,
            ClientChoice::StoredDynamic(stored_eq("dcr-1", &choice))
        );

        let mut expired = stored("dcr-1");
        expired.client_secret = Some("x".to_owned());
        expired.client_secret_expires_at = Some(1);
        assert!(matches!(
            choose_client(
                ISSUER,
                &auth,
                support(false, true),
                Some(expired),
                Timestamp::now()
            )
            .unwrap(),
            ClientChoice::RegisterDynamic { .. }
        ));
    }

    fn stored_eq(client_id: &str, choice: &ClientChoice) -> StoredClientRegistration {
        match choice {
            ClientChoice::StoredDynamic(reg) if reg.client_id == client_id => reg.clone(),
            other => panic!("unexpected choice {other:?}"),
        }
    }

    #[test]
    fn no_registration_option_explains_how_to_configure_a_client() {
        let mut auth = AuthConfig::default();
        auth.clients.insert(
            "https://elsewhere.example".to_owned(),
            OAuthClientConfig {
                client_id: "x".to_owned(),
                ..OAuthClientConfig::default()
            },
        );
        let error = choose_client(ISSUER, &auth, support(false, false), None, Timestamp::now())
            .unwrap_err()
            .to_string();
        assert!(error.contains("auth:"), "{error}");
        assert!(error.contains("client_id"), "{error}");
        assert!(error.contains("https://elsewhere.example"), "{error}");

        let error = choose_client(ISSUER, &auth, support(true, false), None, Timestamp::now())
            .unwrap_err()
            .to_string();
        assert!(error.contains("client_metadata_url"), "{error}");
    }

    #[test]
    fn dcr_body_declares_native_app_and_refresh_grant() {
        let body = serde_json::to_value(dcr_request(
            "http://127.0.0.1:5555/callback",
            "mcp2cli work",
        ))
        .unwrap();
        assert_eq!(body["application_type"], "native");
        assert_eq!(
            body["grant_types"],
            serde_json::json!(["authorization_code", "refresh_token"])
        );
        assert_eq!(body["response_types"], serde_json::json!(["code"]));
        assert_eq!(body["token_endpoint_auth_method"], "none");
        assert_eq!(
            body["redirect_uris"],
            serde_json::json!(["http://127.0.0.1:5555/callback"])
        );
    }

    #[test]
    fn validates_client_metadata_urls() {
        assert!(validate_client_metadata_url("https://cli.example/client.json").is_ok());
        for bad in [
            "http://cli.example/client.json",
            "https://cli.example",
            "https://cli.example/",
            "https://user@cli.example/client.json",
            "https://cli.example/client.json#frag",
            "https://cli.example/a/../client.json",
            "not a url",
        ] {
            assert!(validate_client_metadata_url(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn parses_loopback_redirects_only() {
        let redirect = parse_loopback_redirect("http://localhost:3000/cb").unwrap();
        assert_eq!(redirect.host, "localhost");
        assert_eq!(redirect.port, Some(3000));
        assert_eq!(redirect.path, "/cb");
        let redirect = parse_loopback_redirect("http://[::1]/callback").unwrap();
        assert_eq!(redirect.host, "[::1]");
        assert_eq!(redirect.port, None);
        assert!(parse_loopback_redirect("https://127.0.0.1/callback").is_err());
        assert!(parse_loopback_redirect("http://example.com/callback").is_err());
    }

    #[test]
    fn cimd_redirects_require_matching_client_id_and_loopback_uris() {
        let url = "https://cli.example/client.json";
        let doc = serde_json::json!({
            "client_id": url,
            "client_name": "cli",
            "redirect_uris": ["https://cli.example/web", "http://127.0.0.1/callback"],
        });
        assert_eq!(
            metadata_document_redirects(&doc, url).unwrap(),
            vec!["http://127.0.0.1/callback"]
        );
        let mismatched = serde_json::json!({"client_id": "https://cli.example/other.json", "redirect_uris": ["http://127.0.0.1/callback"]});
        assert!(metadata_document_redirects(&mismatched, url).is_err());
        let no_loopback =
            serde_json::json!({"client_id": url, "redirect_uris": ["https://cli.example/web"]});
        assert!(
            metadata_document_redirects(&no_loopback, url)
                .unwrap_err()
                .to_string()
                .contains("loopback")
        );
    }

    #[test]
    fn bind_redirect_keeps_explicit_ports_and_fills_portless_ones() {
        // Port-less candidate → ephemeral port, path preserved.
        let bound = bind_redirect(&["http://127.0.0.1/oauth/cb".to_owned()], None)
            .unwrap()
            .unwrap();
        let port = bound.listener.local_addr().unwrap().port();
        assert_eq!(
            bound.redirect_uri,
            format!("http://127.0.0.1:{port}/oauth/cb")
        );
        assert_eq!(bound.path, "/oauth/cb");

        // Explicit port that is busy → next candidate.
        let busy = TcpListener::bind("127.0.0.1:0").unwrap();
        let busy_port = busy.local_addr().unwrap().port();
        let candidates = vec![
            format!("http://127.0.0.1:{busy_port}/callback"),
            "http://localhost/callback".to_owned(),
        ];
        let bound = bind_redirect(&candidates, None).unwrap().unwrap();
        assert!(
            bound.redirect_uri.starts_with("http://localhost:"),
            "{}",
            bound.redirect_uri
        );

        // Only a busy explicit port → None (caller re-registers / errors).
        let only_busy = vec![format!("http://127.0.0.1:{busy_port}/callback")];
        assert!(bind_redirect(&only_busy, None).unwrap().is_none());

        // No candidates → default /callback path.
        let bound = bind_redirect(&[], None).unwrap().unwrap();
        assert!(bound.redirect_uri.ends_with("/callback"));
    }

    #[test]
    fn token_endpoint_auth_method_selection() {
        assert_eq!(token_endpoint_auth_method(false, &[]), "none");
        assert_eq!(token_endpoint_auth_method(true, &[]), "client_secret_basic");
        assert_eq!(
            token_endpoint_auth_method(true, &["client_secret_post".to_owned()]),
            "client_secret_post"
        );
    }
}
