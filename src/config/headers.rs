//! Custom HTTP request headers for Streamable HTTP servers (`server.headers`).
//!
//! Some servers need extra headers on every request: a gateway API key, a
//! tenant id, or routing hints such as JetBrains IDEA's
//! `IJ_MCP_SERVER_PROJECT_PATH` (which project of several open ones a call
//! targets). They come from three places, later ones winning per header
//! (names are case-insensitive):
//!
//! 1. `server.headers` in the config file;
//! 2. `MCP2CLI_SERVER__HEADERS__<NAME>=<value>` environment overrides;
//! 3. `--header 'Name: value'` on an ad-hoc `mcp2cli --url …` invocation, or
//!    stored into a config by `mcp2cli config init --header …`.
//!
//! Values may reference the environment, resolved when the client connects:
//! `${VAR}` (an error when unset), `${VAR:-default}` (default when unset or
//! empty), and `$$` for a literal `$`. A `$` not followed by `{` or `$` is
//! kept as-is. So `IJ_MCP_SERVER_PROJECT_PATH: ${PWD}` follows the directory
//! the CLI runs in, and `X-Api-Key: ${ACME_API_KEY}` keeps the secret out of
//! the file.
//!
//! Headers mcp2cli manages for the protocol (`Content-Type`, `Accept`,
//! `Mcp-*`, `Last-Event-ID`, hop-by-hop headers) cannot be overridden. A
//! custom `Authorization` header is allowed and replaces OAuth: no bearer
//! token is sent and no login is attempted for that server.

use std::collections::BTreeMap;

use anyhow::{Result, anyhow};
use http::{HeaderName, HeaderValue};

/// Headers the client owns; a config cannot set them.
const RESERVED: &[&str] = &[
    "accept",
    "connection",
    "content-length",
    "content-type",
    "host",
    "keep-alive",
    "last-event-id",
    "proxy-connection",
    "te",
    "trailer",
    "transfer-encoding",
    "upgrade",
];

/// Deserialize `server.headers`, taking any scalar value as text. Env
/// overrides are parsed by figment, so `MCP2CLI_SERVER__HEADERS__X_ID=42`
/// arrives as a number (and `true` as a bool); a header value is text.
pub fn deserialize<'de, D>(deserializer: D) -> Result<BTreeMap<String, String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    use serde::Deserialize;

    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Scalar {
        Text(String),
        Unsigned(u64),
        Signed(i64),
        Float(f64),
        Bool(bool),
    }

    let raw = BTreeMap::<String, Scalar>::deserialize(deserializer)?;
    Ok(raw
        .into_iter()
        .map(|(name, value)| {
            let value = match value {
                Scalar::Text(text) => text,
                Scalar::Unsigned(n) => n.to_string(),
                Scalar::Signed(n) => n.to_string(),
                Scalar::Float(n) => n.to_string(),
                Scalar::Bool(b) => b.to_string(),
            };
            (name, value)
        })
        .collect())
}

/// Check a header name: a valid HTTP token mcp2cli does not manage itself.
pub fn validate_name(name: &str) -> Result<()> {
    let parsed = HeaderName::from_bytes(name.trim().as_bytes())
        .map_err(|_| anyhow!("server.headers: '{name}' is not a valid HTTP header name"))?;
    let lower = parsed.as_str();
    if RESERVED.contains(&lower) || lower.starts_with("mcp-") {
        return Err(anyhow!(
            "server.headers: '{name}' is managed by mcp2cli and cannot be set"
        ));
    }
    Ok(())
}

/// Validate a header map's names and value syntax without reading the
/// environment (that happens at connect time, in [`resolve`]).
pub fn validate(headers: &BTreeMap<String, String>) -> Result<()> {
    let mut seen = BTreeMap::new();
    for (name, value) in headers {
        validate_name(name)?;
        if let Some(previous) = seen.insert(name.trim().to_ascii_lowercase(), name) {
            return Err(anyhow!(
                "server.headers sets '{previous}' and '{name}', which are the same header"
            ));
        }
        expand(value, &|_| Some("set".to_owned()))
            .map_err(|error| anyhow!("server.headers.{name}: {error}"))?;
    }
    Ok(())
}

/// Resolve configured headers into wire-ready pairs, expanding `${VAR}`
/// references from the process environment.
pub fn resolve(headers: &BTreeMap<String, String>) -> Result<Vec<(HeaderName, HeaderValue)>> {
    resolve_with(headers, &|var| std::env::var(var).ok())
}

fn resolve_with(
    headers: &BTreeMap<String, String>,
    lookup: &dyn Fn(&str) -> Option<String>,
) -> Result<Vec<(HeaderName, HeaderValue)>> {
    validate(headers)?;
    headers
        .iter()
        .map(|(name, raw)| {
            let value =
                expand(raw, lookup).map_err(|error| anyhow!("server.headers.{name}: {error}"))?;
            let name = HeaderName::from_bytes(name.trim().as_bytes())
                .map_err(|_| anyhow!("'{name}' is not a valid HTTP header name"))?;
            // Never echo the value: it is often a credential.
            // `from_bytes`, not `from_str`: the latter refuses non-ASCII text,
            // and a value can be a path such as `/home/josé/app` (sent as UTF-8).
            let value = HeaderValue::from_bytes(value.trim().as_bytes()).map_err(|_| {
                anyhow!("server.headers.{name}: value contains characters not allowed in an HTTP header (e.g. a newline)")
            })?;
            Ok((name, value))
        })
        .collect()
}

/// Whether the headers carry their own `Authorization` (which replaces OAuth).
pub fn has_authorization(headers: &BTreeMap<String, String>) -> bool {
    headers
        .keys()
        .any(|name| name.trim().eq_ignore_ascii_case("authorization"))
}

/// Parse a `--header` argument: `Name: value` or `Name=value`.
pub fn parse_flag(raw: &str) -> Result<(String, String)> {
    let split = match (raw.find(':'), raw.find('=')) {
        (Some(colon), Some(equals)) => Some(colon.min(equals)),
        (Some(at), None) | (None, Some(at)) => Some(at),
        (None, None) => None,
    };
    let Some(at) = split else {
        return Err(anyhow!(
            "--header '{raw}' must look like 'Name: value' or 'Name=value'"
        ));
    };
    let name = raw[..at].trim();
    let value = raw[at + 1..].trim();
    if name.is_empty() {
        return Err(anyhow!("--header '{raw}' has no header name"));
    }
    validate_name(name)?;
    Ok((name.to_owned(), value.to_owned()))
}

/// Merge `extra` into `headers`, replacing any existing entry with the same
/// (case-insensitive) name.
pub fn merge(
    headers: &mut BTreeMap<String, String>,
    extra: impl IntoIterator<Item = (String, String)>,
) {
    for (name, value) in extra {
        headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
        headers.insert(name, value);
    }
}

/// Expand `${VAR}`, `${VAR:-default}` and `$$` in `raw`.
fn expand(raw: &str, lookup: &dyn Fn(&str) -> Option<String>) -> Result<String> {
    let mut out = String::with_capacity(raw.len());
    let mut rest = raw;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(tail) = after.strip_prefix('$') {
            out.push('$');
            rest = tail;
        } else if let Some(body) = after.strip_prefix('{') {
            let end = body
                .find('}')
                .ok_or_else(|| anyhow!("unclosed '${{' in value"))?;
            let reference = &body[..end];
            let (var, default) = match reference.split_once(":-") {
                Some((var, default)) => (var, Some(default)),
                None => (reference, None),
            };
            if var.is_empty() || !var.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                return Err(anyhow!(
                    "'${{{reference}}}' is not a valid variable reference"
                ));
            }
            match (lookup(var).filter(|v| !v.is_empty()), default) {
                (Some(value), _) => out.push_str(&value),
                (None, Some(default)) => out.push_str(default),
                (None, None) => {
                    return Err(anyhow!(
                        "environment variable {var} is not set (use ${{{var}:-default}} for a fallback)"
                    ));
                }
            }
            rest = &body[end + 1..];
        } else {
            out.push('$');
            rest = after;
        }
    }
    out.push_str(rest);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(var: &str) -> Option<String> {
        match var {
            "PROJECT" => Some("/work/app".to_owned()),
            "EMPTY" => Some(String::new()),
            _ => None,
        }
    }

    fn map(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    }

    #[test]
    fn expands_variables_defaults_and_escapes() {
        assert_eq!(expand("${PROJECT}", &env).unwrap(), "/work/app");
        assert_eq!(expand("p=${PROJECT}/x", &env).unwrap(), "p=/work/app/x");
        assert_eq!(expand("${MISSING:-fallback}", &env).unwrap(), "fallback");
        assert_eq!(expand("${EMPTY:-fallback}", &env).unwrap(), "fallback");
        assert_eq!(expand("${PROJECT:-unused}", &env).unwrap(), "/work/app");
        assert_eq!(expand("cost $$5 and $x", &env).unwrap(), "cost $5 and $x");
        assert_eq!(expand("plain", &env).unwrap(), "plain");
    }

    #[test]
    fn expansion_errors_name_the_problem() {
        let missing = expand("${MISSING}", &env).unwrap_err().to_string();
        assert!(missing.contains("MISSING is not set"), "{missing}");
        assert!(expand("${OPEN", &env).is_err());
        assert!(expand("${BAD-NAME}", &env).is_err());
        assert!(expand("${}", &env).is_err());
    }

    #[test]
    fn resolves_headers_for_the_wire() {
        let headers = map(&[
            ("IJ_MCP_SERVER_PROJECT_PATH", "${PROJECT}"),
            ("X-Tenant", "acme"),
        ]);
        let resolved = resolve_with(&headers, &env).unwrap();
        assert_eq!(resolved.len(), 2);
        assert_eq!(resolved[0].0.as_str(), "ij_mcp_server_project_path");
        assert_eq!(resolved[0].1, "/work/app");
        assert_eq!(resolved[1].1, "acme");
    }

    #[test]
    fn rejects_reserved_invalid_and_duplicate_names() {
        for name in [
            "Content-Type",
            "accept",
            "Mcp-Session-Id",
            "mcp-param-x",
            "Host",
        ] {
            let error = validate(&map(&[(name, "v")])).unwrap_err().to_string();
            assert!(error.contains("managed by mcp2cli"), "{name}: {error}");
        }
        assert!(validate(&map(&[("bad name", "v")])).is_err());
        assert!(validate(&map(&[("X-A", "1"), ("x-a", "2")])).is_err());
        assert!(validate(&map(&[("Authorization", "Bearer k")])).is_ok());
    }

    #[test]
    fn newline_in_a_value_is_refused_without_echoing_it() {
        let error = resolve_with(&map(&[("X-Key", "secret\nInjected: 1")]), &env)
            .unwrap_err()
            .to_string();
        assert!(!error.contains("secret"), "{error}");
    }

    #[test]
    fn a_non_ascii_value_is_sent_as_utf8() {
        let headers = map(&[("IJ_MCP_SERVER_PROJECT_PATH", "/home/josé/app")]);
        let resolved = resolve_with(&headers, &env).unwrap();
        assert_eq!(resolved[0].1.as_bytes(), "/home/josé/app".as_bytes());
    }

    #[test]
    fn parses_header_flags() {
        assert_eq!(
            parse_flag("X-Api-Key: abc").unwrap(),
            ("X-Api-Key".to_owned(), "abc".to_owned())
        );
        assert_eq!(
            parse_flag("IJ_MCP_SERVER_PROJECT_PATH=/a=b").unwrap(),
            ("IJ_MCP_SERVER_PROJECT_PATH".to_owned(), "/a=b".to_owned())
        );
        assert_eq!(
            parse_flag("X-Url: http://h:1").unwrap().1,
            "http://h:1".to_owned()
        );
        assert!(parse_flag("novalue").is_err());
        assert!(parse_flag(": v").is_err());
        assert!(parse_flag("Accept: x").is_err());
    }

    #[test]
    fn merge_replaces_case_insensitively() {
        let mut headers = map(&[("X-Tenant", "a")]);
        merge(&mut headers, [("x-tenant".to_owned(), "b".to_owned())]);
        assert_eq!(headers, map(&[("x-tenant", "b")]));
        assert!(has_authorization(&map(&[("authorization", "x")])));
    }
}
