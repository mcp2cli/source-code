//! OAuth support for `auth login` and the Streamable HTTP transport
//! (MCP 2026-07-28 authorization).
//!
//! - [`oauth`] — the browser login flow (discovery, registration, PKCE,
//!   loopback callback, code exchange) and the `client_credentials` grant.
//! - [`registration`] — client registration priority (pre-registered →
//!   Client ID Metadata Document → DCR) and loopback redirect binding.
//! - [`token`] — token-endpoint requests and the refresh policy.
//! - [`jwt`] — `private_key_jwt` client assertions (RFC 7523).
//! - [`session`] — the runtime token holder the transport consults on
//!   401 / 403 `insufficient_scope`.
//! - [`challenge`] — `WWW-Authenticate` parsing and scope-set helpers.

pub mod challenge;
pub mod jwt;
pub mod oauth;
pub mod registration;
pub mod session;
pub mod token;
