//! Browser OAuth login (MCP 2026-07-28 authorization): Protected Resource
//! Metadata discovery, authorization-server metadata discovery with
//! issuer validation, client registration (pre-registered → Client ID
//! Metadata Document → DCR, see [`super::registration`]), scope
//! selection, authorization code + PKCE S256 on a loopback redirect with
//! RFC 9207 `iss` validation, and the code exchange.

use std::{
    io::{Read, Write},
    net::TcpListener,
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use jiff::Timestamp;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use url::Url;
use uuid::Uuid;

use super::challenge::{BearerChallenge, split_scopes, union_scopes};
use super::jwt::AssertionKey;
use super::registration::{
    self, BoundRedirect, ClientChoice, RegistrationSupport, bind_redirect, choose_client,
};
use super::token::{ClientAuth, TokenError, TokenResponse, expires_at, token_request};
use crate::config::{AuthConfig, OAuthClientConfig};
use crate::runtime::{StoredClientRegistration, StoredToken, TokenStore};

#[derive(Debug, Clone)]
pub struct OAuthLoginOptions {
    pub endpoint: String,
    pub browser_open_command: Option<String>,
    pub timeout: Duration,
    pub client_name: String,
    /// Pre-registered clients, Client ID Metadata Document URL, redirect port.
    pub auth: AuthConfig,
    /// Where DCR registrations are persisted per issuer (`None` = don't).
    pub registration_store: Option<(TokenStore, String)>,
    /// Scopes to request on top of the default selection (`auth login
    /// --scope`, or the scopes of a runtime `insufficient_scope` challenge).
    pub extra_scopes: Option<String>,
    /// The token being replaced, so re-authorization keeps its scopes.
    pub previous: Option<StoredToken>,
    /// Only a `client_credentials` grant may be used: fail instead of
    /// starting a browser login (runtime re-acquisition).
    pub client_credentials_only: bool,
    /// `server.headers`, sent on the unauthenticated probe of the MCP
    /// endpoint (a gateway may route or admit requests by them).
    pub headers: std::collections::BTreeMap<String, String>,
}

impl OAuthLoginOptions {
    pub fn new(endpoint: String, client_name: String, timeout: Duration) -> Self {
        Self {
            endpoint,
            browser_open_command: None,
            timeout,
            client_name,
            auth: AuthConfig::default(),
            registration_store: None,
            extra_scopes: None,
            previous: None,
            client_credentials_only: false,
            headers: std::collections::BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct OAuthLoginResult {
    pub access_token: String,
    pub account: Option<String>,
    pub issuer: String,
    pub expires_in: Option<u64>,
    /// The token record to persist (refresh material included).
    pub token: StoredToken,
    /// `pre_registered`, `client_id_metadata_document`, or
    /// `dynamic_client_registration`.
    pub client_registration: &'static str,
}

#[derive(Debug, Deserialize)]
struct ProtectedResourceMetadata {
    #[serde(default)]
    resource: Option<String>,
    #[serde(default)]
    authorization_servers: Vec<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct AuthorizationServerMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    #[serde(default)]
    registration_endpoint: Option<String>,
    #[serde(default)]
    scopes_supported: Vec<String>,
    #[serde(default)]
    code_challenge_methods_supported: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
    #[serde(default)]
    client_id_metadata_document_supported: bool,
    #[serde(default)]
    authorization_response_iss_parameter_supported: bool,
}

#[derive(Debug, Deserialize)]
struct ClientRegistrationResponse {
    client_id: String,
    #[serde(default)]
    client_secret: Option<String>,
    #[serde(default)]
    client_secret_expires_at: Option<i64>,
    #[serde(default)]
    redirect_uris: Vec<String>,
    #[serde(default)]
    token_endpoint_auth_method: Option<String>,
}

struct CallbackData {
    code: String,
}

/// What the loopback callback must look like to be accepted.
#[derive(Debug, Clone)]
struct CallbackExpectation {
    /// Path of the redirect URI (`/callback` by default).
    path: String,
    state: String,
    /// Issuer recorded from validated AS metadata before redirecting.
    issuer: String,
    /// AS metadata `authorization_response_iss_parameter_supported`.
    iss_required: bool,
}

/// The client identity resolved for this login.
struct ResolvedClient {
    auth: ClientAuth,
    redirect: BoundRedirect,
    method: &'static str,
    /// Set when the client came from (or was just written to) the DCR cache,
    /// so a rejected registration can be forgotten.
    dynamic: bool,
}

pub fn login(options: OAuthLoginOptions) -> Result<OAuthLoginResult> {
    let endpoint_url = Url::parse(&options.endpoint)
        .with_context(|| format!("invalid MCP endpoint URL: {}", options.endpoint))?;
    // Trust the bundled webpki roots plus any SSL_CERT_FILE override (see
    // crate::tls), so OAuth discovery and token exchange work behind the
    // same corporate TLS-inspection proxies the MCP transport does.
    let agent = crate::tls::http_agent(options.timeout, None);

    let probe_headers = crate::config::headers::resolve(&options.headers)?;
    let challenge = probe_challenge(&agent, endpoint_url.as_str(), &probe_headers)?;
    let (protected, metadata) = match discover_protected_resource(
        &agent,
        &endpoint_url,
        challenge.as_ref(),
    ) {
        Ok(protected) => {
            if let Some(resource) = &protected.resource {
                validate_resource(resource, &endpoint_url)?;
            }
            let auth_server_url = select_authorization_server(&protected, &options.auth)?;
            let metadata = discover_authorization_server(&agent, &auth_server_url)?;
            (protected, metadata)
        }
        // MCP 2025-03-26 predates Protected Resource Metadata: the MCP
        // server's origin is its own authorization server. Only taken when
        // no metadata location was advertised — a challenge that names one
        // must be honored, not bypassed.
        Err(error)
            if challenge
                .as_ref()
                .is_none_or(|c| c.resource_metadata.is_none()) =>
        {
            let origin = url_origin(&endpoint_url);
            eprintln!(
                "note: no protected resource metadata ({error:#}); treating {origin} as its own authorization server (MCP 2025-03-26)"
            );
            let protected = ProtectedResourceMetadata {
                resource: None,
                authorization_servers: vec![origin.clone()],
                scopes_supported: Vec::new(),
            };
            let metadata = discover_authorization_server(&agent, &origin)
                .unwrap_or_else(|_| default_endpoints_2025_03_26(&origin));
            (protected, metadata)
        }
        Err(error) => return Err(error),
    };

    let resource = protected
        .resource
        .clone()
        .unwrap_or_else(|| options.endpoint.clone());
    let previous_scope = options
        .previous
        .as_ref()
        .filter(|previous| {
            previous
                .issuer
                .as_deref()
                .is_none_or(|issuer| issuer == metadata.issuer)
        })
        .and_then(|previous| {
            union_scopes([
                previous.requested_scope.as_deref(),
                previous.scope.as_deref(),
            ])
        });
    let scopes = select_scopes(
        challenge.as_ref().and_then(|c| c.scope.as_deref()),
        &protected.scopes_supported,
        &metadata.scopes_supported,
        previous_scope.as_deref(),
        options.extra_scopes.as_deref(),
    );

    // Machine-to-machine clients skip the browser entirely.
    if let Some(client) = options
        .auth
        .clients
        .get(&metadata.issuer)
        .filter(|client| client.is_client_credentials())
    {
        return client_credentials(&agent, &metadata, client, resource, scopes);
    }
    if options.client_credentials_only {
        return Err(anyhow!(
            "auth.clients has no client_credentials client for authorization server {}",
            metadata.issuer
        ));
    }

    // PKCE S256 is mandatory: refuse servers that do not advertise it
    // (absent `code_challenge_methods_supported` included).
    if !metadata
        .code_challenge_methods_supported
        .iter()
        .any(|method| method == "S256")
    {
        return Err(anyhow!(
            "authorization server {} does not advertise PKCE S256 support (code_challenge_methods_supported); refusing to authorize",
            metadata.issuer
        ));
    }

    let client = resolve_client(&agent, &options, &metadata)?;
    eprintln!(
        "Using OAuth client {} ({}) at {}",
        client.auth.client_id,
        client.method.replace('_', " "),
        metadata.issuer
    );

    let verifier = pkce_verifier();
    let challenge_value = pkce_challenge(&verifier);
    let state = Uuid::new_v4().to_string();
    let redirect_uri = client.redirect.redirect_uri.clone();
    let authorization_url = authorization_url(
        &metadata.authorization_endpoint,
        &client.auth.client_id,
        &redirect_uri,
        &challenge_value,
        &state,
        &resource,
        scopes.as_deref(),
    )?;

    eprintln!("Open this URL to authorize {}:", options.client_name);
    eprintln!("{}", authorization_url);
    if let Err(error) = open_browser(&authorization_url, options.browser_open_command.as_deref()) {
        eprintln!("Could not open browser automatically: {error}");
        eprintln!("Open the URL above manually, then complete the login in your browser.");
    }

    let expectation = CallbackExpectation {
        path: client.redirect.path.clone(),
        state,
        issuer: metadata.issuer.clone(),
        iss_required: metadata.authorization_response_iss_parameter_supported,
    };
    let callback = wait_for_callback(client.redirect.listener, &expectation, options.timeout)?;

    let form = vec![
        ("grant_type", "authorization_code".to_owned()),
        ("code", callback.code),
        ("redirect_uri", redirect_uri),
        ("code_verifier", verifier),
        ("resource", resource.clone()),
    ];
    let token = match token_request(&agent, &metadata.token_endpoint, form, &client.auth) {
        Ok(token) => token,
        Err(error) => {
            if error.is_invalid_client()
                && client.dynamic
                && let Some((store, config_name)) = &options.registration_store
            {
                // The server no longer knows this registration; forget it
                // so the next login registers afresh.
                let _ = store.set_registration_blocking(config_name, &metadata.issuer, None);
                return Err(anyhow!(
                    "{error}; the stored dynamic client registration was discarded — run `auth login` again to re-register"
                ));
            }
            return Err(token_error(error, "failed to exchange authorization code"));
        }
    };

    Ok(login_result(
        token,
        &metadata,
        &client.auth,
        resource,
        scopes,
        client.method,
    ))
}

/// The `client_credentials` grant (OAuth 2.1 §4.2; the MCP OAuth client
/// credentials extension, SEP-1046): the pre-registered client
/// authenticates at the token endpoint with its secret or a
/// `private_key_jwt` assertion, and no user or browser is involved.
fn client_credentials(
    agent: &ureq::Agent,
    metadata: &AuthorizationServerMetadata,
    client: &OAuthClientConfig,
    resource: String,
    scopes: Option<String>,
) -> Result<OAuthLoginResult> {
    let secret = client.resolve_secret()?;
    let private_key = client.resolve_private_key()?;
    let method = match &client.token_endpoint_auth_method {
        Some(method) => method.clone(),
        None if private_key.is_some() => "private_key_jwt".to_owned(),
        None => registration::token_endpoint_auth_method(
            secret.is_some(),
            &metadata.token_endpoint_auth_methods_supported,
        )
        .to_owned(),
    };
    let auth = ClientAuth {
        client_id: client.client_id.clone(),
        client_secret: secret,
        method,
        assertion: private_key.map(|private_key_pem| AssertionKey {
            private_key_pem,
            alg: client.signing_alg.clone(),
            audience: metadata.issuer.clone(),
        }),
    };
    tracing::debug!(
        client_id = %auth.client_id,
        method = %auth.method,
        issuer = %metadata.issuer,
        "requesting a client_credentials token"
    );
    let mut form = vec![
        ("grant_type", "client_credentials".to_owned()),
        ("resource", resource.clone()),
    ];
    if let Some(scope) = &scopes {
        form.push(("scope", scope.clone()));
    }
    let token = token_request(agent, &metadata.token_endpoint, form, &auth)
        .map_err(|error| token_error(error, "client credentials token request failed"))?;
    Ok(login_result(
        token,
        metadata,
        &auth,
        resource,
        scopes,
        "pre_registered",
    ))
}

fn login_result(
    token: TokenResponse,
    metadata: &AuthorizationServerMetadata,
    client: &ClientAuth,
    resource: String,
    scopes: Option<String>,
    client_registration: &'static str,
) -> OAuthLoginResult {
    let now = Timestamp::now();
    let granted_scope = token.scope.clone().or_else(|| scopes.clone());
    let stored = StoredToken {
        bearer_token: token.access_token.clone(),
        account: Some(format!("oauth:{}", metadata.issuer)),
        updated_at: now,
        refresh_token: token.refresh_token.clone(),
        expires_at: expires_at(now, token.expires_in),
        scope: granted_scope,
        requested_scope: scopes,
        issuer: Some(metadata.issuer.clone()),
        token_endpoint: Some(metadata.token_endpoint.clone()),
        client_id: Some(client.client_id.clone()),
        resource: Some(resource),
        token_endpoint_auth_method: Some(client.method.clone()),
    };
    OAuthLoginResult {
        access_token: token.access_token,
        account: stored.account.clone(),
        issuer: metadata.issuer.clone(),
        expires_in: token.expires_in,
        token: stored,
        client_registration,
    }
}

fn token_error(error: TokenError, context: &str) -> anyhow::Error {
    match error {
        TokenError::Other(error) => error.context(context.to_owned()),
        other => anyhow!("{context}: {other}"),
    }
}

/// Pick the authorization server from Protected Resource Metadata: one we
/// hold pre-registered credentials for, else the first listed.
fn select_authorization_server(
    protected: &ProtectedResourceMetadata,
    auth: &AuthConfig,
) -> Result<String> {
    protected
        .authorization_servers
        .iter()
        .find(|server| auth.clients.contains_key(server.as_str()))
        .or_else(|| protected.authorization_servers.first())
        .cloned()
        .ok_or_else(|| anyhow!("protected resource metadata did not include authorization_servers"))
}

/// Resolve the client identity and bind the loopback redirect for it.
fn resolve_client(
    agent: &ureq::Agent,
    options: &OAuthLoginOptions,
    metadata: &AuthorizationServerMetadata,
) -> Result<ResolvedClient> {
    let issuer = metadata.issuer.as_str();
    let stored = match &options.registration_store {
        Some((store, config_name)) => store
            .registration_blocking(config_name, issuer)
            .unwrap_or_else(|error| {
                tracing::warn!(%error, "failed to read stored client registration");
                None
            }),
        None => None,
    };
    if !options.auth.clients.is_empty() && !options.auth.clients.contains_key(issuer) {
        eprintln!(
            "note: auth.clients has no entry for authorization server {issuer}; pre-registered credentials are bound to their issuer and will not be used"
        );
    }
    let choice = choose_client(
        issuer,
        &options.auth,
        RegistrationSupport {
            client_id_metadata_document_supported: metadata.client_id_metadata_document_supported,
            registration_endpoint: metadata.registration_endpoint.as_deref(),
        },
        stored,
        Timestamp::now(),
    )?;
    let method = choice.method();
    let redirect_port = options.auth.redirect_port;

    match choice {
        ClientChoice::PreRegistered {
            client_id,
            client_secret,
            redirect_uri,
        } => {
            let candidates: Vec<String> = redirect_uri.into_iter().collect();
            let redirect = bind_redirect(&candidates, redirect_port)?.ok_or_else(|| {
                anyhow!(
                    "could not listen on the pre-registered redirect URI {} (port in use?)",
                    candidates.join(", ")
                )
            })?;
            let auth_method = registration::token_endpoint_auth_method(
                client_secret.is_some(),
                &metadata.token_endpoint_auth_methods_supported,
            );
            Ok(ResolvedClient {
                auth: ClientAuth {
                    client_id,
                    client_secret,
                    method: auth_method.to_owned(),
                    assertion: None,
                },
                redirect,
                method,
                dynamic: false,
            })
        }
        ClientChoice::MetadataDocument { client_id } => {
            // The document is read only to learn which redirect URIs it
            // registers; the authorization server fetches it itself. When it
            // cannot be read from here (offline, split-horizon DNS), fall
            // back to the loopback default — a document that lists it keeps
            // working, and one that does not is rejected by the server with
            // a clear redirect_uri error.
            let candidates = match get_json::<serde_json::Value>(agent, &client_id) {
                Ok(document) => registration::metadata_document_redirects(&document, &client_id)?,
                Err(error) => {
                    eprintln!(
                        "note: could not read the client metadata document {client_id} ({error:#}); using the default loopback redirect URI"
                    );
                    Vec::new()
                }
            };
            let redirect = bind_redirect(&candidates, redirect_port)?.ok_or_else(|| {
                anyhow!(
                    "could not listen on any redirect URI from the client metadata document ({}); ports in use?",
                    candidates.join(", ")
                )
            })?;
            Ok(ResolvedClient {
                auth: ClientAuth::public(client_id),
                redirect,
                method,
                dynamic: false,
            })
        }
        ClientChoice::StoredDynamic(stored) => {
            if let Some(redirect) = bind_redirect(&stored.redirect_uris, None)? {
                let auth_method = stored
                    .token_endpoint_auth_method
                    .clone()
                    .unwrap_or_else(|| {
                        registration::token_endpoint_auth_method(
                            stored.client_secret.is_some(),
                            &metadata.token_endpoint_auth_methods_supported,
                        )
                        .to_owned()
                    });
                return Ok(ResolvedClient {
                    auth: ClientAuth {
                        client_id: stored.client_id,
                        client_secret: stored.client_secret,
                        method: auth_method,
                        assertion: None,
                    },
                    redirect,
                    method,
                    dynamic: true,
                });
            }
            // The registered loopback port is taken: register again.
            let endpoint = metadata
                .registration_endpoint
                .clone()
                .ok_or_else(|| anyhow!("authorization server lost its registration_endpoint"))?;
            register_dynamic(agent, options, metadata, &endpoint, method)
        }
        ClientChoice::RegisterDynamic {
            registration_endpoint,
        } => register_dynamic(agent, options, metadata, &registration_endpoint, method),
    }
}

fn register_dynamic(
    agent: &ureq::Agent,
    options: &OAuthLoginOptions,
    metadata: &AuthorizationServerMetadata,
    registration_endpoint: &str,
    method: &'static str,
) -> Result<ResolvedClient> {
    let redirect = bind_redirect(&[], options.auth.redirect_port)?
        .ok_or_else(|| anyhow!("failed to bind local OAuth callback listener"))?;
    let request = registration::dcr_request(&redirect.redirect_uri, &options.client_name);
    let response: ClientRegistrationResponse = agent
        .post(registration_endpoint)
        .send_json(serde_json::to_value(request)?)
        .map_err(ureq_error)
        .and_then(read_json_response)
        .with_context(|| {
            format!(
                "dynamic client registration at {registration_endpoint} failed (if the server rejects native loopback redirect URIs, configure a pre-registered client under auth.clients instead)"
            )
        })?;
    let auth_method = response
        .token_endpoint_auth_method
        .clone()
        .filter(|method| response.client_secret.is_some() || method == "none")
        .unwrap_or_else(|| {
            registration::token_endpoint_auth_method(
                response.client_secret.is_some(),
                &metadata.token_endpoint_auth_methods_supported,
            )
            .to_owned()
        });
    if let Some((store, config_name)) = &options.registration_store {
        let redirect_uris = if response.redirect_uris.is_empty() {
            vec![redirect.redirect_uri.clone()]
        } else {
            response.redirect_uris.clone()
        };
        let stored = StoredClientRegistration {
            client_id: response.client_id.clone(),
            client_secret: response.client_secret.clone(),
            client_secret_expires_at: response.client_secret_expires_at,
            redirect_uris,
            token_endpoint_auth_method: Some(auth_method.clone()),
            registered_at: Timestamp::now(),
        };
        if let Err(error) =
            store.set_registration_blocking(config_name, &metadata.issuer, Some(stored))
        {
            tracing::warn!(%error, "failed to persist dynamic client registration");
        }
    }
    Ok(ResolvedClient {
        auth: ClientAuth {
            client_id: response.client_id,
            client_secret: response.client_secret,
            method: auth_method,
            assertion: None,
        },
        redirect,
        method,
        dynamic: true,
    })
}

/// Probe the MCP endpoint unauthenticated and return its `Bearer` challenge
/// (if it answered with one) — the source of `resource_metadata` and of the
/// initial `scope`.
///
/// The probe is a real MCP request — a `POST` of `server/discover` — because
/// Streamable HTTP servers commonly serve nothing else at the endpoint, so a
/// `GET` can answer `404`/`405` without the challenge. A server that
/// challenges only `GET` is still covered by the fallback.
fn probe_challenge(
    agent: &ureq::Agent,
    endpoint: &str,
    headers: &[(http::HeaderName, http::HeaderValue)],
) -> Result<Option<BearerChallenge>> {
    let version = crate::mcp::protocol::MCP_PROTOCOL_VERSION_MODERN;
    let probe = serde_json::json!({
        "jsonrpc": "2.0",
        "id": "mcp2cli-auth-probe",
        "method": "server/discover",
        "params": { "_meta": { "io.modelcontextprotocol/protocolVersion": version } },
    });
    let mut post = agent.post(endpoint);
    for (name, value) in headers {
        post = post.header(name, value);
    }
    let posted = post
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", version)
        .header("mcp-method", "server/discover")
        .send_json(probe);
    match posted {
        Ok(response) => {
            if let Some(challenge) = bearer_challenge(&response) {
                return Ok(Some(challenge));
            }
        }
        Err(error) => {
            return Err(anyhow!(
                "failed to probe MCP endpoint for auth challenge: {error}"
            ));
        }
    }
    let mut get = agent.get(endpoint);
    for (name, value) in headers {
        get = get.header(name, value);
    }
    match get.header("accept", "text/event-stream").call() {
        Ok(response) => Ok(bearer_challenge(&response)),
        Err(error) => Err(anyhow!(
            "failed to probe MCP endpoint for auth challenge: {error}"
        )),
    }
}

/// The `Bearer` challenge of an unsuccessful response, if it carries one.
fn bearer_challenge<B>(response: &http::Response<B>) -> Option<BearerChallenge> {
    if response.status().is_success() {
        return None;
    }
    response
        .headers()
        .get_all("www-authenticate")
        .iter()
        .filter_map(|header| header.to_str().ok())
        .find_map(BearerChallenge::parse)
}

/// Check that the Protected Resource Metadata describes the server being
/// accessed (RFC 9728 §3.3; MCP authorization "Resource Parameter").
///
/// The advertised `resource` must share the endpoint's origin, and its path
/// must be the endpoint's path or a parent of it on a segment boundary — so
/// `https://mcp.example.com` and `https://mcp.example.com/mcp` both cover
/// `https://mcp.example.com/mcp`, while `https://evil.example.com/mcp` or
/// `https://mcp.example.com/mcpx` do not. A metadata document that claims a
/// different resource would have the token minted for someone else.
fn validate_resource(resource: &str, endpoint: &Url) -> Result<()> {
    let mismatch = || {
        anyhow!(
            "protected resource metadata names resource '{resource}', which does not cover the MCP server {endpoint}; refusing to authorize a token for another resource"
        )
    };
    let advertised = Url::parse(resource).map_err(|_| mismatch())?;
    if advertised.scheme() != endpoint.scheme()
        || advertised.host_str() != endpoint.host_str()
        || advertised.port_or_known_default() != endpoint.port_or_known_default()
    {
        return Err(mismatch());
    }
    let parent = advertised.path().trim_end_matches('/');
    let path = endpoint.path().trim_end_matches('/');
    let covered = path == parent
        || (path.starts_with(parent) && path.as_bytes().get(parent.len()) == Some(&b'/'));
    if covered { Ok(()) } else { Err(mismatch()) }
}

fn discover_protected_resource(
    agent: &ureq::Agent,
    endpoint_url: &Url,
    challenge: Option<&BearerChallenge>,
) -> Result<ProtectedResourceMetadata> {
    if let Some(metadata_url) = challenge.and_then(|c| c.resource_metadata.as_deref()) {
        return get_json(agent, metadata_url).with_context(|| {
            format!("failed to fetch protected resource metadata from {metadata_url}")
        });
    }

    let mut last_error = None;
    for candidate in protected_resource_metadata_candidates(endpoint_url) {
        match get_json(agent, &candidate) {
            Ok(metadata) => return Ok(metadata),
            Err(error) => last_error = Some(error),
        }
    }

    Err(anyhow!(
        "failed to discover protected resource metadata{}",
        last_error
            .map(|error| format!(": {error}"))
            .unwrap_or_default()
    ))
}

/// Fetch authorization-server metadata from the well-known candidates in
/// spec order, accepting only a document whose `issuer` is identical to the
/// issuer identifier the URL was built from (RFC 8414 §3.3).
fn discover_authorization_server(
    agent: &ureq::Agent,
    issuer: &str,
) -> Result<AuthorizationServerMetadata> {
    let auth_url = Url::parse(issuer)
        .with_context(|| format!("invalid authorization server URL: {issuer}"))?;
    let mut last_error = None;
    let mut mismatch = None;
    for candidate in authorization_server_metadata_candidates(&auth_url) {
        match get_json::<AuthorizationServerMetadata>(agent, &candidate) {
            Ok(metadata) => match validate_issuer(&metadata.issuer, issuer) {
                Ok(()) => return Ok(metadata),
                Err(error) => {
                    mismatch.get_or_insert(error.context(format!("metadata from {candidate}")));
                }
            },
            Err(error) => last_error = Some(error),
        }
    }

    // A document that answered with the wrong issuer is the more telling
    // failure than a later candidate's 404.
    if let Some(error) = mismatch {
        return Err(error.context("failed to discover authorization server metadata"));
    }
    Err(anyhow!(
        "failed to discover authorization server metadata{}",
        last_error
            .map(|error| format!(": {error:#}"))
            .unwrap_or_default()
    ))
}

/// MCP 2025-03-26 "Fallbacks for Servers without Metadata Discovery": the
/// default endpoint paths at the server's origin. That revision required
/// PKCE, so S256 is assumed.
fn default_endpoints_2025_03_26(origin: &str) -> AuthorizationServerMetadata {
    eprintln!(
        "note: {origin} publishes no authorization server metadata; using the MCP 2025-03-26 default endpoints"
    );
    AuthorizationServerMetadata {
        issuer: origin.to_owned(),
        authorization_endpoint: format!("{origin}/authorize"),
        token_endpoint: format!("{origin}/token"),
        registration_endpoint: Some(format!("{origin}/register")),
        scopes_supported: Vec::new(),
        code_challenge_methods_supported: vec!["S256".to_owned()],
        token_endpoint_auth_methods_supported: Vec::new(),
        client_id_metadata_document_supported: false,
        authorization_response_iss_parameter_supported: false,
    }
}

/// The metadata `issuer` must be byte-for-byte the issuer identifier that
/// was used to build the well-known URL — no normalization.
fn validate_issuer(metadata_issuer: &str, expected: &str) -> Result<()> {
    if metadata_issuer == expected {
        Ok(())
    } else {
        Err(anyhow!(
            "authorization server metadata issuer '{metadata_issuer}' does not match the expected issuer '{expected}'; refusing to use it"
        ))
    }
}

fn authorization_url(
    authorization_endpoint: &str,
    client_id: &str,
    redirect_uri: &str,
    code_challenge: &str,
    state: &str,
    resource: &str,
    scope: Option<&str>,
) -> Result<String> {
    let mut url = Url::parse(authorization_endpoint)
        .with_context(|| format!("invalid authorization endpoint: {authorization_endpoint}"))?;
    {
        let mut pairs = url.query_pairs_mut();
        pairs.append_pair("response_type", "code");
        pairs.append_pair("client_id", client_id);
        pairs.append_pair("redirect_uri", redirect_uri);
        pairs.append_pair("code_challenge", code_challenge);
        pairs.append_pair("code_challenge_method", "S256");
        pairs.append_pair("state", state);
        pairs.append_pair("resource", resource);
        if let Some(scope) = scope.filter(|scope| !scope.trim().is_empty()) {
            pairs.append_pair("scope", scope);
        }
    }
    Ok(url.to_string())
}

/// How long an accepted loopback connection may take to send its request line.
const CALLBACK_REQUEST_TIMEOUT: Duration = Duration::from_secs(5);

fn wait_for_callback(
    listener: TcpListener,
    expected: &CallbackExpectation,
    timeout: Duration,
) -> Result<CallbackData> {
    listener
        .set_nonblocking(true)
        .context("failed to set OAuth callback listener nonblocking")?;
    let deadline = Instant::now() + timeout;

    loop {
        // Checked here as well as on WouldBlock: a run of stray connections
        // would otherwise keep the loop from ever looking at the clock.
        if Instant::now() >= deadline {
            return Err(anyhow!("timed out waiting for OAuth browser callback"));
        }
        match listener.accept() {
            Ok((mut stream, _addr)) => {
                // The listener is non-blocking so this loop can poll its
                // deadline. On BSD-derived stacks (macOS) an accepted socket
                // *inherits* that flag — on Linux it never does — and a
                // non-blocking read fails with WouldBlock whenever the
                // request bytes have not arrived yet, which is a race the
                // browser usually, but not always, wins. Read blocking, with
                // a bound so a connection that never speaks cannot stall the
                // login either.
                if stream.set_nonblocking(false).is_err()
                    || stream
                        .set_read_timeout(Some(CALLBACK_REQUEST_TIMEOUT))
                        .is_err()
                {
                    continue;
                }
                // Anything that is not a well-formed GET is as stray as a GET
                // for the wrong path, and gets the same treatment: it must not
                // abort an in-flight login.
                let Ok(request_path) = read_request_path(&mut stream) else {
                    continue;
                };
                let (path, query) = request_path.split_once('?').unwrap_or((&request_path, ""));

                // Ignore anything that isn't the redirect URI's own path —
                // a stray probe on the ephemeral loopback port (browser
                // preflight, local port scanner) must not abort an
                // in-flight login; keep listening for the real callback.
                if path != expected.path {
                    write_response_status(&mut stream, "404 Not Found", "")?;
                    continue;
                }

                let callback_url = Url::parse(&format!("http://127.0.0.1?{query}"))
                    .context("failed to parse OAuth callback request")?;
                let params: std::collections::HashMap<_, _> =
                    callback_url.query_pairs().into_owned().collect();

                match validate_callback_params(&params, expected) {
                    Ok(code) => {
                        write_callback_response(&mut stream, true)?;
                        return Ok(CallbackData { code });
                    }
                    Err(error) => {
                        write_callback_response(&mut stream, false)?;
                        return Err(error);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err(anyhow!("timed out waiting for OAuth browser callback"));
                }
                thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(anyhow!("failed to accept OAuth callback: {error}")),
        }
    }
}

/// Validate the OAuth callback's query parameters and return the
/// authorization code on success. Pure (no I/O) so it can be tested
/// without a real socket.
///
/// RFC 9207 §2.4 as profiled by MCP 2026-07-28 (SEP-2468), applied
/// *before* anything else — including error responses, whose `error` /
/// `error_description` must not be acted on or displayed on mismatch:
///
/// | `authorization_response_iss_parameter_supported` | `iss` | action |
/// |---|---|---|
/// | true | present | exact string compare with the recorded issuer |
/// | true | absent | reject |
/// | false/absent | present | exact string compare |
/// | false/absent | absent | proceed |
///
/// Then `state` must be present and match exactly (CSRF protection).
fn validate_callback_params(
    params: &std::collections::HashMap<String, String>,
    expected: &CallbackExpectation,
) -> Result<String> {
    validate_iss(params.get("iss").map(String::as_str), expected)?;

    let state = params
        .get("state")
        .ok_or_else(|| anyhow!("OAuth callback missing state"))?;
    if *state != expected.state {
        return Err(anyhow!("OAuth callback state did not match"));
    }

    if let Some(error) = params.get("error") {
        let description = params
            .get("error_description")
            .map(String::as_str)
            .unwrap_or("");
        return Err(anyhow!(
            "authorization server returned error: {error} {description}"
        ));
    }

    params
        .get("code")
        .filter(|code| !code.is_empty())
        .map(ToOwned::to_owned)
        .ok_or_else(|| anyhow!("OAuth callback missing code"))
}

/// The RFC 9207 `iss` rule table above. Simple string comparison: no case
/// folding, default-port elision, trailing-slash or percent-encoding
/// normalization.
fn validate_iss(iss: Option<&str>, expected: &CallbackExpectation) -> Result<()> {
    match iss {
        Some(iss) if iss == expected.issuer => Ok(()),
        Some(iss) => Err(anyhow!(
            "OAuth callback iss '{iss}' did not match the discovered issuer '{}'; the response was discarded",
            expected.issuer
        )),
        None if expected.iss_required => Err(anyhow!(
            "OAuth callback is missing the iss parameter, which authorization server '{}' advertises (authorization_response_iss_parameter_supported); the response was discarded",
            expected.issuer
        )),
        None => Ok(()),
    }
}

fn read_request_path(stream: &mut std::net::TcpStream) -> Result<String> {
    let mut buf = [0_u8; 8192];
    let n = stream
        .read(&mut buf)
        .context("failed to read OAuth callback request")?;
    let request = String::from_utf8_lossy(&buf[..n]);
    let first_line = request
        .lines()
        .next()
        .ok_or_else(|| anyhow!("OAuth callback request was empty"))?;
    let mut parts = first_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let path = parts.next().unwrap_or_default();
    if method != "GET" || !path.starts_with('/') {
        return Err(anyhow!(
            "unexpected OAuth callback request line: {first_line}"
        ));
    }
    Ok(path.to_owned())
}

fn write_callback_response(stream: &mut std::net::TcpStream, ok: bool) -> Result<()> {
    let (status, body) = if ok {
        (
            "200 OK",
            "OAuth login completed. You can close this browser tab and return to the terminal.",
        )
    } else {
        (
            "400 Bad Request",
            "OAuth login failed. Return to the terminal for details.",
        )
    };
    write_response_status(stream, status, body)
}

/// Write a minimal `text/plain` HTTP response, used both for the OAuth
/// callback outcome and for rejecting stray requests on the loopback port
/// (anything that isn't the registered `/callback` path) without
/// terminating the login attempt.
fn write_response_status(stream: &mut std::net::TcpStream, status: &str, body: &str) -> Result<()> {
    let response = format!(
        "HTTP/1.1 {status}\r\ncontent-type: text/plain; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    stream
        .write_all(response.as_bytes())
        .context("failed to write OAuth response")?;

    // Drain any bytes still unread in this socket's receive buffer
    // before the caller drops the connection. On some platforms,
    // closing a socket with unread inbound data pending sends a hard
    // RST instead of a graceful FIN — which can discard the response
    // just written from the peer's perspective, even though
    // write_all() above already handed it to the kernel. The request
    // this replies to is a single small HTTP request line the caller
    // read with one read() call, so there's normally nothing left; this
    // is a bounded, best-effort safety net in case any is.
    let _ = stream.set_read_timeout(Some(Duration::from_millis(50)));
    let mut discard = [0_u8; 4096];
    while matches!(stream.read(&mut discard), Ok(n) if n > 0) {}
    Ok(())
}

fn get_json<T: for<'de> Deserialize<'de>>(agent: &ureq::Agent, url: &str) -> Result<T> {
    agent
        .get(url)
        .call()
        .map_err(ureq_error)
        .and_then(read_json_response)
        .with_context(|| format!("failed to parse JSON from {url}"))
}

/// Decode a JSON body from a 2xx response; any other status becomes an
/// `HTTP <status>: <body>` error so OAuth server error payloads stay visible.
fn read_json_response<T: for<'de> Deserialize<'de>>(
    response: http::Response<ureq::Body>,
) -> Result<T> {
    let status = response.status();
    let mut body = response.into_body();
    if !status.is_success() {
        let message = body
            .read_to_string()
            .unwrap_or_else(|_| "<failed to read response body>".to_owned());
        return Err(anyhow!("HTTP {}: {message}", status.as_u16()));
    }
    body.read_json().map_err(|error| anyhow!("{error}"))
}

fn ureq_error(error: ureq::Error) -> anyhow::Error {
    anyhow!("{error}")
}

/// Scopes for the authorization request (MCP "Scope Selection Strategy").
///
/// Base set: the `scope` of the 401 `WWW-Authenticate` challenge, else the
/// Protected Resource Metadata `scopes_supported`, else nothing (omit
/// `scope`). The authorization server's own `scopes_supported` is *not* a
/// fallback. On top of that: the previous token's scopes (re-authorization
/// keeps what was granted) and any extra scopes (`--scope`, or a runtime
/// `insufficient_scope` challenge). `offline_access` is added — so a
/// refresh token can be issued — only when the AS lists it in
/// `scopes_supported` and some other scope is being requested.
fn select_scopes(
    challenge_scope: Option<&str>,
    prm_scopes_supported: &[String],
    as_scopes_supported: &[String],
    previous: Option<&str>,
    extra: Option<&str>,
) -> Option<String> {
    let prm_default = (!prm_scopes_supported.is_empty()).then(|| prm_scopes_supported.join(" "));
    let base = challenge_scope
        .filter(|scope| !scope.trim().is_empty())
        .map(ToOwned::to_owned)
        .or(prm_default);
    let selected = union_scopes([base.as_deref(), previous, extra])?;
    if as_scopes_supported.iter().any(|s| s == "offline_access")
        && !split_scopes(&selected)
            .iter()
            .any(|s| s == "offline_access")
    {
        return Some(format!("{selected} offline_access"));
    }
    Some(selected)
}

fn protected_resource_metadata_candidates(endpoint_url: &Url) -> Vec<String> {
    let origin = url_origin(endpoint_url);
    let mut candidates = Vec::new();
    let path = endpoint_url
        .path()
        .trim_start_matches('/')
        .trim_end_matches('/');
    if !path.is_empty() {
        candidates.push(format!(
            "{origin}/.well-known/oauth-protected-resource/{path}"
        ));
    }
    candidates.push(format!("{origin}/.well-known/oauth-protected-resource"));
    candidates
}

fn authorization_server_metadata_candidates(auth_url: &Url) -> Vec<String> {
    let origin = url_origin(auth_url);
    let path = auth_url
        .path()
        .trim_start_matches('/')
        .trim_end_matches('/');
    let mut candidates = Vec::new();
    if !path.is_empty() {
        candidates.push(format!(
            "{origin}/.well-known/oauth-authorization-server/{path}"
        ));
        candidates.push(format!("{origin}/.well-known/openid-configuration/{path}"));
        candidates.push(format!(
            "{}/.well-known/openid-configuration",
            auth_url.as_str().trim_end_matches('/')
        ));
    } else {
        candidates.push(format!("{origin}/.well-known/oauth-authorization-server"));
        candidates.push(format!("{origin}/.well-known/openid-configuration"));
    }
    candidates
}

fn url_origin(url: &Url) -> String {
    let host = url.host_str().unwrap_or_default();
    match url.port() {
        Some(port) => format!("{}://{}:{}", url.scheme(), host, port),
        None => format!("{}://{}", url.scheme(), host),
    }
}

fn pkce_verifier() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn pkce_challenge(verifier: &str) -> String {
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest)
}

/// The URL a browser may be started with: `http` or `https` with a host, and
/// nothing else.
///
/// The URL comes from the server (an authorization endpoint, an elicitation),
/// and the platform openers start whatever it names: `rundll32
/// url.dll,FileProtocolHandler` runs `file:` and UNC paths to programs, and
/// `open` / `xdg-open` hand other schemes to whichever app registered them.
/// The URL is passed on as `Url` serializes it, so it has no spaces or quotes.
pub(crate) fn browser_url(url: &str) -> Result<Url> {
    let parsed = Url::parse(url).with_context(|| format!("not a valid URL: {url}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(anyhow!(
            "refusing to open a {}: URL in a browser; only http and https URLs are opened",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none_or(str::is_empty) {
        return Err(anyhow!("refusing to open a URL without a host: {url}"));
    }
    Ok(parsed)
}

pub(crate) fn open_browser(url: &str, configured_command: Option<&str>) -> Result<()> {
    let url = browser_url(url)?;
    let mut parts: Vec<String> = configured_command
        .map(|command| command.split_whitespace().map(str::to_owned).collect())
        .unwrap_or_default();
    if parts.is_empty() {
        parts.push(default_browser_command()?);
        #[cfg(windows)]
        parts.push("url.dll,FileProtocolHandler".to_owned());
    }
    let command = parts.remove(0);
    Command::new(&command)
        .args(parts)
        .arg(url.as_str())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("failed to launch browser command {command}"))?;
    Ok(())
}

fn default_browser_command() -> Result<String> {
    #[cfg(target_os = "macos")]
    {
        Ok("open".to_owned())
    }
    #[cfg(target_os = "linux")]
    {
        Ok("xdg-open".to_owned())
    }
    #[cfg(target_os = "windows")]
    {
        Ok(crate::runtime::windows_system_program("rundll32.exe"))
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        Err(anyhow!("no default browser command for this platform"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::sync::{Arc, Mutex};

    #[test]
    fn only_http_and_https_urls_reach_the_browser() {
        for url in [
            "https://auth.example.com/authorize?x=1",
            "http://127.0.0.1:8080/cb",
        ] {
            assert!(browser_url(url).is_ok(), "{url}");
        }
        for url in [
            "file:///C:/Users/me/Downloads/x.exe",
            r"\\attacker\share\update.exe",
            "C:\\Windows\\System32\\calc.exe",
            "javascript:alert(1)",
            "ms-settings:privacy",
            "smb://attacker/share/x.exe",
            "data:text/html,<script>1</script>",
            "https://",
            "not a url",
        ] {
            assert!(browser_url(url).is_err(), "{url} must be refused");
        }
    }

    #[test]
    fn a_refused_url_starts_no_program() {
        // The command would fail to start; the error must be the refusal.
        let error = open_browser("file:///etc/passwd", Some("/nonexistent/browser")).unwrap_err();
        assert!(error.to_string().contains("refusing"), "{error}");
    }

    #[test]
    fn the_url_is_passed_on_without_spaces_or_quotes() {
        let url = browser_url("https://example.com/a b?q=\"x\" y").unwrap();
        assert!(!url.as_str().contains([' ', '"']), "{url}");
    }

    #[test]
    fn pkce_challenge_matches_rfc7636_vector() {
        let verifier = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(
            pkce_challenge(verifier),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn protected_resource_candidates_include_logdeck_root_fallback() {
        let endpoint = Url::parse("http://localhost:8080/mcp").unwrap();
        assert_eq!(
            protected_resource_metadata_candidates(&endpoint),
            vec![
                "http://localhost:8080/.well-known/oauth-protected-resource/mcp",
                "http://localhost:8080/.well-known/oauth-protected-resource",
            ]
        );
    }

    #[test]
    fn authorization_server_discovery_order_for_issuer_with_path() {
        let issuer = Url::parse("https://auth.example.com/tenant1").unwrap();
        assert_eq!(
            authorization_server_metadata_candidates(&issuer),
            vec![
                "https://auth.example.com/.well-known/oauth-authorization-server/tenant1",
                "https://auth.example.com/.well-known/openid-configuration/tenant1",
                "https://auth.example.com/tenant1/.well-known/openid-configuration",
            ]
        );
    }

    #[test]
    fn authorization_server_discovery_order_for_issuer_without_path() {
        let issuer = Url::parse("https://auth.example.com").unwrap();
        assert_eq!(
            authorization_server_metadata_candidates(&issuer),
            vec![
                "https://auth.example.com/.well-known/oauth-authorization-server",
                "https://auth.example.com/.well-known/openid-configuration",
            ]
        );
    }

    #[test]
    fn resource_must_cover_the_endpoint() {
        let endpoint = Url::parse("https://mcp.example.com/mcp").unwrap();
        for ok in [
            "https://mcp.example.com",
            "https://mcp.example.com/",
            "https://mcp.example.com/mcp",
            "https://mcp.example.com:443/mcp/",
        ] {
            assert!(
                validate_resource(ok, &endpoint).is_ok(),
                "{ok} should cover {endpoint}"
            );
        }
        for bad in [
            "https://evil.example.com/mcp",
            "http://mcp.example.com/mcp",
            "https://mcp.example.com:8443/mcp",
            "https://mcp.example.com/mcpx",
            "https://mcp.example.com/other",
            "https://mcp.example.com/mcp/deeper",
            "not a url",
        ] {
            assert!(
                validate_resource(bad, &endpoint).is_err(),
                "{bad} must not cover {endpoint}"
            );
        }
    }

    #[test]
    fn metadata_issuer_must_match_exactly() {
        assert!(validate_issuer("https://as.example", "https://as.example").is_ok());
        // No normalization: trailing slash, case, default port all differ.
        for other in [
            "https://as.example/",
            "https://AS.example",
            "https://as.example:443",
            "https://attacker.example",
        ] {
            assert!(
                validate_issuer(other, "https://as.example").is_err(),
                "{other}"
            );
        }
    }

    #[test]
    fn scope_selection_prefers_challenge_then_prm_and_never_as_metadata() {
        let prm = vec!["mcp:read".to_owned(), "mcp:write".to_owned()];
        let as_scopes = vec!["openid".to_owned(), "mcp:admin".to_owned()];
        // Challenge scope wins over PRM scopes_supported.
        assert_eq!(
            select_scopes(Some("files:read"), &prm, &as_scopes, None, None).as_deref(),
            Some("files:read")
        );
        // No challenge scope → PRM scopes_supported.
        assert_eq!(
            select_scopes(None, &prm, &as_scopes, None, None).as_deref(),
            Some("mcp:read mcp:write")
        );
        // Neither → omit scope (AS scopes_supported is not a fallback).
        assert_eq!(select_scopes(None, &[], &as_scopes, None, None), None);
    }

    #[test]
    fn scope_selection_unions_previous_and_extra_scopes() {
        assert_eq!(
            select_scopes(
                Some("files:read"),
                &[],
                &[],
                Some("files:read mcp"),
                Some("files:write")
            )
            .as_deref(),
            Some("files:read mcp files:write")
        );
    }

    #[test]
    fn offline_access_only_when_the_as_supports_it() {
        let with_offline = vec!["mcp".to_owned(), "offline_access".to_owned()];
        assert_eq!(
            select_scopes(Some("mcp"), &[], &with_offline, None, None).as_deref(),
            Some("mcp offline_access")
        );
        assert_eq!(
            select_scopes(Some("mcp"), &[], &["mcp".to_owned()], None, None).as_deref(),
            Some("mcp")
        );
        // Never the only requested scope, and never duplicated.
        assert_eq!(select_scopes(None, &[], &with_offline, None, None), None);
        assert_eq!(
            select_scopes(Some("offline_access mcp"), &[], &with_offline, None, None).as_deref(),
            Some("offline_access mcp")
        );
    }

    fn params(pairs: &[(&str, &str)]) -> std::collections::HashMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    fn expect(iss_required: bool) -> CallbackExpectation {
        CallbackExpectation {
            path: "/callback".to_owned(),
            state: "s1".to_owned(),
            issuer: "https://issuer.example".to_owned(),
            iss_required,
        }
    }

    fn expect_state(state: &str) -> CallbackExpectation {
        CallbackExpectation {
            state: state.to_owned(),
            ..expect(false)
        }
    }

    #[test]
    fn callback_validation_accepts_matching_state_with_no_iss() {
        let code =
            validate_callback_params(&params(&[("state", "s1"), ("code", "abc")]), &expect(false))
                .expect("callback should validate");
        assert_eq!(code, "abc");
    }

    #[test]
    fn callback_validation_accepts_matching_iss() {
        for required in [false, true] {
            let code = validate_callback_params(
                &params(&[
                    ("state", "s1"),
                    ("code", "abc"),
                    ("iss", "https://issuer.example"),
                ]),
                &expect(required),
            )
            .expect("callback should validate");
            assert_eq!(code, "abc");
        }
    }

    #[test]
    fn callback_validation_rejects_mismatched_iss() {
        // RFC 9207 / SEP-2468: a present `iss` MUST match the discovered
        // issuer before the code is redeemed — this is what stops an
        // authorization-server mix-up (confused deputy) attack.
        for required in [false, true] {
            let error = validate_callback_params(
                &params(&[
                    ("state", "s1"),
                    ("code", "abc"),
                    ("iss", "https://attacker.example"),
                ]),
                &expect(required),
            )
            .expect_err("mismatched iss must be rejected");
            assert!(error.to_string().contains("iss"), "{error}");
        }
        // Simple string comparison: a trailing slash is a mismatch.
        assert!(
            validate_callback_params(
                &params(&[
                    ("state", "s1"),
                    ("code", "abc"),
                    ("iss", "https://issuer.example/"),
                ]),
                &expect(false),
            )
            .is_err()
        );
    }

    #[test]
    fn callback_validation_rejects_absent_iss_when_the_as_advertises_it() {
        let error =
            validate_callback_params(&params(&[("state", "s1"), ("code", "abc")]), &expect(true))
                .expect_err("absent iss must be rejected when advertised");
        assert!(
            error
                .to_string()
                .contains("authorization_response_iss_parameter_supported"),
            "{error}"
        );
    }

    #[test]
    fn callback_iss_checks_apply_to_error_responses_before_the_error_is_shown() {
        // Mismatched iss on an error response: the error must not be surfaced.
        let error = validate_callback_params(
            &params(&[
                ("error", "access_denied"),
                ("error_description", "attacker text"),
                ("state", "s1"),
                ("iss", "https://attacker.example"),
            ]),
            &expect(false),
        )
        .unwrap_err()
        .to_string();
        assert!(!error.contains("attacker text"), "{error}");
        assert!(!error.contains("access_denied"), "{error}");
        // Missing iss on an error response when advertised: rejected too.
        let error = validate_callback_params(
            &params(&[("error", "access_denied"), ("state", "s1")]),
            &expect(true),
        )
        .unwrap_err()
        .to_string();
        assert!(!error.contains("access_denied"), "{error}");
    }

    #[test]
    fn callback_validation_rejects_mismatched_state() {
        let error = validate_callback_params(
            &params(&[("state", "wrong"), ("code", "abc")]),
            &expect(false),
        )
        .expect_err("mismatched state must be rejected");
        assert!(error.to_string().contains("state"), "{error}");
    }

    #[test]
    fn callback_validation_surfaces_authorization_server_errors() {
        let error = validate_callback_params(
            &params(&[
                ("error", "access_denied"),
                ("state", "s1"),
                ("iss", "https://issuer.example"),
            ]),
            &expect(true),
        )
        .expect_err("an error callback must be rejected");
        assert!(error.to_string().contains("access_denied"), "{error}");
    }

    /// Regression: the callback listener is non-blocking, and on macOS an
    /// accepted socket inherits that flag. The server then read the request
    /// without waiting for it, got WouldBlock, and aborted the login — a race
    /// decided by whether the browser's bytes beat the read. Sending the
    /// request only after the server has certainly accepted makes the server
    /// lose that race every time, on every platform that has it.
    #[test]
    fn callback_that_arrives_after_the_connection_is_accepted_still_completes() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            wait_for_callback(
                listener,
                &expect_state("expected-state"),
                Duration::from_secs(10),
            )
        });

        let mut browser = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        // Longer than the accept loop's 100 ms poll, so the read comes first.
        thread::sleep(Duration::from_millis(400));
        browser
            .write_all(
                b"GET /callback?code=slow-code&state=expected-state HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
            )
            .unwrap();
        let mut response = String::new();
        browser.set_read_timeout(Some(Duration::from_secs(5))).ok();
        std::io::Read::read_to_string(&mut browser, &mut response).ok();
        assert!(response.starts_with("HTTP/1.1 200"), "{response}");

        let callback = handle.join().unwrap().expect("login should complete");
        assert_eq!(callback.code, "slow-code");
    }

    #[test]
    fn a_connection_that_is_not_a_valid_request_does_not_abort_the_login() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let handle = thread::spawn(move || {
            wait_for_callback(
                listener,
                &expect_state("expected-state"),
                Duration::from_secs(10),
            )
        });

        // A port scanner's probe, or a TLS ClientHello sent to a plain port.
        let mut probe = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        probe.write_all(b"\x16\x03\x01\x00\xa5\x01\x00").unwrap();
        drop(probe);

        let mut real = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        real.write_all(
            b"GET /callback?code=real-code&state=expected-state HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .unwrap();
        let callback = handle.join().unwrap().expect("login should complete");
        assert_eq!(callback.code, "real-code");
    }

    #[test]
    fn stray_request_on_loopback_port_does_not_abort_the_login_attempt() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();

        let handle = thread::spawn(move || {
            wait_for_callback(
                listener,
                &expect_state("expected-state"),
                Duration::from_secs(5),
            )
        });

        // A stray request to a path other than /callback (e.g. a browser
        // preflight or a local port probe) must be answered and ignored,
        // not treated as the OAuth callback.
        let mut stray = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        stray
            .write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .unwrap();
        // Generous bound: this only needs to be short in the failure
        // case (a real hang); a busy CI runner can occasionally take a
        // beat to schedule the server thread's accept/read/reply, which
        // has nothing to do with what this test verifies.
        let mut response = String::new();
        stray.set_read_timeout(Some(Duration::from_secs(5))).ok();
        std::io::Read::read_to_string(&mut stray, &mut response).ok();
        assert!(response.starts_with("HTTP/1.1 404"), "{response}");

        // The real callback must still complete the login.
        let mut real = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
        real.write_all(
            b"GET /callback?code=real-code&state=expected-state HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n",
        )
        .unwrap();

        let result = handle.join().unwrap().expect("callback should complete");
        assert_eq!(result.code, "real-code");
    }

    // -----------------------------------------------------------------
    // In-process fake MCP server + authorization server
    // -----------------------------------------------------------------

    /// Knobs for the fake authorization server. JSON fragments may use
    /// `{base}` for the server's own origin.
    #[cfg(unix)]
    #[derive(Clone)]
    struct FakeAs {
        /// Extra AS metadata members (a JSON fragment starting with `,`).
        metadata_extra: &'static str,
        /// Override the metadata `issuer` (for the mix-up test).
        metadata_issuer: Option<&'static str>,
        registration: bool,
        /// Body served at `/client.json` (CIMD), if any.
        client_document: Option<&'static str>,
        /// Add `iss` to the authorization response.
        callback_iss: bool,
        token_body: &'static str,
    }

    #[cfg(unix)]
    impl Default for FakeAs {
        fn default() -> Self {
            Self {
                metadata_extra: "",
                metadata_issuer: None,
                registration: true,
                client_document: None,
                callback_iss: false,
                token_body: r#"{"access_token":"logdeck-token","token_type":"Bearer","expires_in":86400}"#,
            }
        }
    }

    /// Everything the fake server saw, as raw HTTP requests.
    #[cfg(unix)]
    type Requests = Arc<Mutex<Vec<String>>>;

    #[cfg(unix)]
    fn requests_to(requests: &Requests, path: &str) -> Vec<String> {
        requests
            .lock()
            .unwrap()
            .iter()
            .filter(|request| {
                request
                    .split_whitespace()
                    .nth(1)
                    .is_some_and(|p| p.split('?').next() == Some(path))
            })
            .cloned()
            .collect()
    }

    #[cfg(unix)]
    fn body_of(request: &str) -> &str {
        request.split("\r\n\r\n").nth(1).unwrap_or("")
    }

    /// Start the fake server on a detached thread; returns its base URL.
    #[cfg(unix)]
    fn start_fake_as(fake: FakeAs) -> (String, Requests) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let requests: Requests = Arc::default();
        let seen = Arc::clone(&requests);
        let server_base = base.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let request = read_test_request(&mut stream);
                seen.lock().unwrap().push(request.clone());
                let first_line = request.lines().next().unwrap_or_default();
                let path = first_line
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or("/")
                    .to_owned();
                let b = &server_base;
                let json = [("content-type", "application/json")];
                match path.split('?').next().unwrap_or(&path) {
                    "/mcp" => write_response(
                        &mut stream,
                        "401 Unauthorized",
                        &[(
                            "www-authenticate",
                            &format!(
                                "Bearer resource_metadata=\"{b}/.well-known/oauth-protected-resource\", scope=\"mcp:read\""
                            ),
                        )],
                        "",
                    ),
                    "/.well-known/oauth-protected-resource" => write_response(
                        &mut stream,
                        "200 OK",
                        &json,
                        &format!(
                            r#"{{"resource":"{b}/mcp","authorization_servers":["{b}"],"scopes_supported":["mcp:read"]}}"#
                        ),
                    ),
                    "/.well-known/oauth-authorization-server" => {
                        let issuer = fake
                            .metadata_issuer
                            .map(str::to_owned)
                            .unwrap_or_else(|| b.clone());
                        let registration = if fake.registration {
                            format!(r#","registration_endpoint":"{b}/oauth/register""#)
                        } else {
                            String::new()
                        };
                        write_response(
                            &mut stream,
                            "200 OK",
                            &json,
                            &format!(
                                r#"{{"issuer":"{issuer}","authorization_endpoint":"{b}/oauth/authorize","token_endpoint":"{b}/oauth/token"{registration},"response_types_supported":["code"],"code_challenge_methods_supported":["S256"],"scopes_supported":["mcp:read","offline_access"]{}}}"#,
                                fake.metadata_extra.replace("{base}", b)
                            ),
                        )
                    }
                    "/client.json" => match fake.client_document {
                        Some(doc) => {
                            write_response(&mut stream, "200 OK", &json, &doc.replace("{base}", b))
                        }
                        None => write_response(&mut stream, "404 Not Found", &[], ""),
                    },
                    "/oauth/register" => write_response(
                        &mut stream,
                        "201 Created",
                        &json,
                        r#"{"client_id":"test-client","redirect_uris":[]}"#,
                    ),
                    "/oauth/authorize" => {
                        let url = Url::parse(&format!("{b}{path}")).unwrap();
                        let params: std::collections::HashMap<_, _> =
                            url.query_pairs().into_owned().collect();
                        let redirect_uri = params.get("redirect_uri").unwrap();
                        let state = params.get("state").unwrap();
                        let mut location = format!("{redirect_uri}?code=test-code&state={state}");
                        if fake.callback_iss {
                            location.push_str(&format!(
                                "&iss={}",
                                url::form_urlencoded::byte_serialize(b.as_bytes())
                                    .collect::<String>()
                            ));
                        }
                        write_response(&mut stream, "302 Found", &[("location", &location)], "");
                    }
                    "/oauth/token" => write_response(&mut stream, "200 OK", &json, fake.token_body),
                    _ => write_response(&mut stream, "404 Not Found", &[], ""),
                }
            }
        });
        (base, requests)
    }

    /// Run `login()` against `base`, playing the browser: the configured
    /// "browser" script records the authorization URL, which the test then
    /// follows (authorize → 302 → loopback callback).
    #[cfg(unix)]
    fn run_login(
        base: &str,
        configure: impl FnOnce(&mut OAuthLoginOptions),
    ) -> Result<OAuthLoginResult> {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::TempDir::new().unwrap();
        let opened_url_path = dir.path().join("opened-url");
        let browser_script = dir.path().join("open-url.sh");
        std::fs::write(
            &browser_script,
            format!(
                "#!/bin/sh\nprintf '%s' \"$1\" > {}\n",
                opened_url_path.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&browser_script, std::fs::Permissions::from_mode(0o700)).unwrap();

        let mut options = OAuthLoginOptions::new(
            format!("{base}/mcp"),
            "mcp2cli test".to_owned(),
            Duration::from_secs(5),
        );
        options.browser_open_command = Some(browser_script.to_string_lossy().to_string());
        configure(&mut options);
        let login_thread = thread::spawn(move || login(options));

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if let Ok(value) = std::fs::read_to_string(&opened_url_path)
                && !value.is_empty()
            {
                let _ = ureq::get(value.trim()).call();
                break;
            }
            if login_thread.is_finished() || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        login_thread.join().unwrap()
    }

    #[cfg(unix)]
    fn authorize_params(requests: &Requests) -> std::collections::HashMap<String, String> {
        let request = requests_to(requests, "/oauth/authorize")
            .pop()
            .expect("authorize request");
        let path = request.split_whitespace().nth(1).unwrap().to_owned();
        Url::parse(&format!("http://x{path}"))
            .unwrap()
            .query_pairs()
            .into_owned()
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn login_completes_against_logdeck_shaped_oauth_server() {
        let (base, requests) = start_fake_as(FakeAs {
            token_body: r#"{"access_token":"logdeck-token","token_type":"Bearer","expires_in":86400,"refresh_token":"rt-1"}"#,
            ..FakeAs::default()
        });
        let dir = tempfile::TempDir::new().unwrap();
        let store = TokenStore::new(dir.path().join("tokens.json"));
        let login_store = store.clone();
        let result = run_login(&base, |options| {
            options.registration_store = Some((login_store, "work".to_owned()));
        })
        .unwrap();

        assert_eq!(result.access_token, "logdeck-token");
        assert_eq!(result.issuer, base);
        assert_eq!(result.expires_in, Some(86400));
        assert_eq!(result.client_registration, "dynamic_client_registration");

        // DCR body: native application, refresh_token grant (SEP-837/2207).
        let register = requests_to(&requests, "/oauth/register");
        assert_eq!(register.len(), 1);
        let body: serde_json::Value = serde_json::from_str(body_of(&register[0])).unwrap();
        assert_eq!(body["application_type"], "native");
        assert_eq!(
            body["grant_types"],
            serde_json::json!(["authorization_code", "refresh_token"])
        );

        // Authorization request: S256, resource, challenge scope + offline_access.
        let params = authorize_params(&requests);
        assert_eq!(
            params.get("client_id").map(String::as_str),
            Some("test-client")
        );
        assert_eq!(
            params.get("code_challenge_method").map(String::as_str),
            Some("S256")
        );
        assert_eq!(
            params.get("resource").map(String::as_str),
            Some(format!("{base}/mcp").as_str())
        );
        assert_eq!(
            params.get("scope").map(String::as_str),
            Some("mcp:read offline_access")
        );

        // Token request carries resource; token record has refresh material.
        let token_request = requests_to(&requests, "/oauth/token").pop().unwrap();
        assert!(body_of(&token_request).contains("resource="));
        assert!(body_of(&token_request).contains("client_id=test-client"));
        let token = &result.token;
        assert_eq!(token.refresh_token.as_deref(), Some("rt-1"));
        assert!(token.expires_at.is_some());
        assert_eq!(token.issuer.as_deref(), Some(base.as_str()));
        assert_eq!(token.client_id.as_deref(), Some("test-client"));
        assert_eq!(token.token_endpoint, Some(format!("{base}/oauth/token")));
        assert_eq!(token.resource, Some(format!("{base}/mcp")));
        assert_eq!(token.scope.as_deref(), Some("mcp:read offline_access"));

        // The registration is persisted under the issuer and reused.
        let stored = store.registration_blocking("work", &base).unwrap().unwrap();
        assert_eq!(stored.client_id, "test-client");
        let login_store = store.clone();
        run_login(&base, |options| {
            options.registration_store = Some((login_store, "work".to_owned()));
        })
        .unwrap();
        assert_eq!(
            requests_to(&requests, "/oauth/register").len(),
            1,
            "second login must reuse the stored DCR registration"
        );
    }

    #[cfg(unix)]
    #[test]
    fn dcr_registration_from_another_issuer_is_never_reused() {
        let (base, requests) = start_fake_as(FakeAs::default());
        let dir = tempfile::TempDir::new().unwrap();
        let store = TokenStore::new(dir.path().join("tokens.json"));
        store
            .set_registration_blocking(
                "work",
                "https://old-as.example",
                Some(StoredClientRegistration {
                    client_id: "old-client".to_owned(),
                    registered_at: Timestamp::now(),
                    ..StoredClientRegistration::default()
                }),
            )
            .unwrap();
        let login_store = store.clone();
        run_login(&base, |options| {
            options.registration_store = Some((login_store, "work".to_owned()));
        })
        .unwrap();
        assert_eq!(requests_to(&requests, "/oauth/register").len(), 1);
        assert_eq!(
            authorize_params(&requests)
                .get("client_id")
                .map(String::as_str),
            Some("test-client")
        );
    }

    #[cfg(unix)]
    #[test]
    fn pre_registered_client_skips_registration_and_authenticates_with_its_secret() {
        let (base, requests) = start_fake_as(FakeAs {
            metadata_extra: r#","token_endpoint_auth_methods_supported":["client_secret_post"],"client_id_metadata_document_supported":true"#,
            ..FakeAs::default()
        });
        let issuer = base.clone();
        let result = run_login(&base, move |options| {
            options.auth.client_metadata_url = Some("https://cli.example/client.json".to_owned());
            options.auth.clients.insert(
                issuer,
                crate::config::OAuthClientConfig {
                    client_id: "pre-client".to_owned(),
                    client_secret: Some("pre-secret".to_owned()),
                    ..Default::default()
                },
            );
        })
        .unwrap();
        assert_eq!(result.client_registration, "pre_registered");
        assert!(requests_to(&requests, "/oauth/register").is_empty());
        assert_eq!(
            authorize_params(&requests)
                .get("client_id")
                .map(String::as_str),
            Some("pre-client")
        );
        let token_request = requests_to(&requests, "/oauth/token").pop().unwrap();
        assert!(body_of(&token_request).contains("client_secret=pre-secret"));
        assert_eq!(
            result.token.token_endpoint_auth_method.as_deref(),
            Some("client_secret_post")
        );
    }

    #[cfg(unix)]
    #[test]
    fn client_id_metadata_document_is_used_when_the_as_supports_it() {
        let (base, requests) = start_fake_as(FakeAs {
            metadata_extra: r#","client_id_metadata_document_supported":true"#,
            client_document: Some(
                r#"{"client_id":"{base}/client.json","client_name":"mcp2cli","redirect_uris":["http://127.0.0.1/oauth/cb"]}"#,
            ),
            ..FakeAs::default()
        });
        let document_url = format!("{base}/client.json");
        let url = document_url.clone();
        let result = run_login(&base, move |options| {
            options.auth.client_metadata_url = Some(url);
        })
        .unwrap();
        assert_eq!(result.client_registration, "client_id_metadata_document");
        assert!(requests_to(&requests, "/oauth/register").is_empty());
        let params = authorize_params(&requests);
        assert_eq!(params.get("client_id"), Some(&document_url));
        // The document's port-less loopback redirect, on the bound port.
        let redirect = params.get("redirect_uri").unwrap();
        assert!(
            redirect.starts_with("http://127.0.0.1:") && redirect.ends_with("/oauth/cb"),
            "{redirect}"
        );
        assert_eq!(result.token.client_id, Some(document_url));
    }

    #[cfg(unix)]
    #[test]
    fn login_rejects_metadata_whose_issuer_does_not_match() {
        let (base, requests) = start_fake_as(FakeAs {
            metadata_issuer: Some("https://honest.example"),
            ..FakeAs::default()
        });
        let error = run_login(&base, |_| {}).unwrap_err();
        assert!(format!("{error:#}").contains("does not match"), "{error:#}");
        assert!(requests_to(&requests, "/oauth/authorize").is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn login_enforces_advertised_iss_parameter() {
        // AS advertises iss support but omits it → rejected, code never redeemed.
        let (base, requests) = start_fake_as(FakeAs {
            metadata_extra: r#","authorization_response_iss_parameter_supported":true"#,
            ..FakeAs::default()
        });
        let error = run_login(&base, |_| {}).unwrap_err();
        assert!(error.to_string().contains("iss"), "{error}");
        assert!(requests_to(&requests, "/oauth/token").is_empty());

        // With iss present it completes.
        let (base, _) = start_fake_as(FakeAs {
            metadata_extra: r#","authorization_response_iss_parameter_supported":true"#,
            callback_iss: true,
            ..FakeAs::default()
        });
        run_login(&base, |_| {}).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn login_without_any_registration_option_explains_configuration() {
        let (base, _) = start_fake_as(FakeAs {
            registration: false,
            ..FakeAs::default()
        });
        let error = run_login(&base, |_| {}).unwrap_err().to_string();
        assert!(
            error.contains("auth:") && error.contains("clients:"),
            "{error}"
        );
    }

    #[cfg(unix)]
    #[test]
    fn step_up_login_requests_the_union_of_previous_and_challenged_scopes() {
        let (base, requests) = start_fake_as(FakeAs::default());
        let issuer = base.clone();
        run_login(&base, move |options| {
            options.extra_scopes = Some("files:write".to_owned());
            options.previous = Some(StoredToken {
                issuer: Some(issuer),
                scope: Some("mcp:read files:read".to_owned()),
                ..StoredToken::default()
            });
        })
        .unwrap();
        assert_eq!(
            authorize_params(&requests).get("scope").map(String::as_str),
            Some("mcp:read files:read files:write offline_access")
        );
    }

    #[cfg(unix)]
    fn write_response(
        stream: &mut std::net::TcpStream,
        status: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) {
        let mut response = format!(
            "HTTP/1.1 {status}\r\ncontent-length: {}\r\nconnection: close\r\n",
            body.len()
        );
        for (name, value) in headers {
            response.push_str(name);
            response.push_str(": ");
            response.push_str(value);
            response.push_str("\r\n");
        }
        response.push_str("\r\n");
        response.push_str(body);
        let _ = stream.write_all(response.as_bytes());
    }

    #[cfg(unix)]
    fn read_test_request(stream: &mut std::net::TcpStream) -> String {
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        let mut request = Vec::new();
        let mut buf = [0_u8; 4096];
        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            request.extend_from_slice(&buf[..n]);
            if has_complete_http_request(&request) {
                break;
            }
        }
        String::from_utf8_lossy(&request).to_string()
    }

    #[cfg(unix)]
    fn has_complete_http_request(request: &[u8]) -> bool {
        let Some(header_end) = request.windows(4).position(|window| window == b"\r\n\r\n") else {
            return false;
        };
        let headers = String::from_utf8_lossy(&request[..header_end]);
        let content_length = headers
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())
                    .flatten()
            })
            .unwrap_or(0);
        request.len() >= header_end + 4 + content_length
    }
}
