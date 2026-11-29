//! `WWW-Authenticate: Bearer …` challenge parsing (RFC 6750 §3, RFC 9728 §5.1)
//! and OAuth scope-set helpers shared by login, refresh, and step-up.

use std::collections::BTreeMap;

/// The parameters of a `Bearer` challenge an MCP server sent with a 401/403.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct BearerChallenge {
    /// `error` — e.g. `invalid_token`, `insufficient_scope`.
    pub error: Option<String>,
    pub error_description: Option<String>,
    /// `scope` — the scopes the current operation requires.
    pub scope: Option<String>,
    /// `resource_metadata` — the RFC 9728 Protected Resource Metadata URL.
    pub resource_metadata: Option<String>,
}

impl BearerChallenge {
    /// Parse the `Bearer` challenge out of a `WWW-Authenticate` header value.
    /// Returns `None` when the header carries no `Bearer` challenge.
    pub fn parse(header: &str) -> Option<Self> {
        let params = parse_bearer_params(header)?;
        Some(Self {
            error: params.get("error").cloned(),
            error_description: params.get("error_description").cloned(),
            scope: params.get("scope").cloned(),
            resource_metadata: params.get("resource_metadata").cloned(),
        })
    }

    pub fn is_insufficient_scope(&self) -> bool {
        self.error.as_deref() == Some("insufficient_scope")
    }
}

/// Parse the auth-params of the `Bearer` challenge in a `WWW-Authenticate`
/// header (RFC 9110 §11.6.1). Parameter names are lowercased; quoted-string
/// values are unescaped and may contain commas. Other challenges in the same
/// header (e.g. `Basic realm=…, Bearer …`) are skipped.
fn parse_bearer_params(header: &str) -> Option<BTreeMap<String, String>> {
    let b = header.as_bytes();
    let len = b.len();
    let is_ws = |c: u8| c == b' ' || c == b'\t';
    let mut i = 0;
    let mut in_bearer = false;
    let mut found_bearer = false;
    let mut params = BTreeMap::new();

    loop {
        while i < len && (is_ws(b[i]) || b[i] == b',') {
            i += 1;
        }
        if i >= len {
            break;
        }
        let start = i;
        while i < len && !is_ws(b[i]) && b[i] != b',' && b[i] != b'=' {
            i += 1;
        }
        let token = &header[start..i];
        let mut k = i;
        while k < len && is_ws(b[k]) {
            k += 1;
        }
        if k < len && b[k] == b'=' {
            // auth-param: name = ( token / quoted-string )
            i = k + 1;
            while i < len && is_ws(b[i]) {
                i += 1;
            }
            let mut value = String::new();
            if i < len && b[i] == b'"' {
                i += 1;
                let mut chars = header[i..].char_indices();
                let mut consumed = header.len() - i;
                while let Some((offset, c)) = chars.next() {
                    match c {
                        '\\' => {
                            if let Some((_, escaped)) = chars.next() {
                                value.push(escaped);
                            }
                        }
                        '"' => {
                            consumed = offset + 1;
                            break;
                        }
                        other => value.push(other),
                    }
                }
                i += consumed;
            } else {
                let value_start = i;
                while i < len && !is_ws(b[i]) && b[i] != b',' {
                    i += 1;
                }
                value.push_str(&header[value_start..i]);
            }
            if in_bearer && !token.is_empty() {
                params.entry(token.to_ascii_lowercase()).or_insert(value);
            }
        } else {
            // A bare token starts a new challenge (auth-scheme).
            in_bearer = token.eq_ignore_ascii_case("bearer");
            found_bearer |= in_bearer;
        }
    }

    found_bearer.then_some(params)
}

/// Split a space-delimited OAuth scope string (RFC 6749 §3.3). Commas are
/// accepted as separators too, for user input like `--scope a,b`.
pub fn split_scopes(scope: &str) -> Vec<String> {
    scope
        .split(|c: char| c.is_whitespace() || c == ',')
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

/// Union of several scope strings, preserving first-seen order and dropping
/// duplicates. Returns `None` when the union is empty.
pub fn union_scopes<'a>(sets: impl IntoIterator<Item = Option<&'a str>>) -> Option<String> {
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for scope in sets.into_iter().flatten().flat_map(split_scopes) {
        if seen.insert(scope.clone()) {
            out.push(scope);
        }
    }
    (!out.is_empty()).then(|| out.join(" "))
}

/// Whether every scope in `required` is present in `held`.
pub fn scopes_cover(held: Option<&str>, required: &str) -> bool {
    let held: std::collections::HashSet<String> = held
        .map(split_scopes)
        .unwrap_or_default()
        .into_iter()
        .collect();
    split_scopes(required)
        .iter()
        .all(|scope| held.contains(scope))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_resource_metadata_and_scope_from_bearer_challenge() {
        let header = r#"Bearer resource_metadata="https://logdeck.example/.well-known/oauth-protected-resource", scope="mcp:read""#;
        let challenge = BearerChallenge::parse(header).unwrap();
        assert_eq!(
            challenge.resource_metadata.as_deref(),
            Some("https://logdeck.example/.well-known/oauth-protected-resource")
        );
        assert_eq!(challenge.scope.as_deref(), Some("mcp:read"));
        assert!(!challenge.is_insufficient_scope());
    }

    #[test]
    fn parses_insufficient_scope_with_commas_in_description() {
        let header = r#"Bearer error="insufficient_scope", scope="files:read files:write", error_description="needs write, sorry", resource_metadata="https://mcp.example/.well-known/oauth-protected-resource""#;
        let challenge = BearerChallenge::parse(header).unwrap();
        assert!(challenge.is_insufficient_scope());
        assert_eq!(challenge.scope.as_deref(), Some("files:read files:write"));
        assert_eq!(
            challenge.error_description.as_deref(),
            Some("needs write, sorry")
        );
        assert!(challenge.resource_metadata.is_some());
    }

    #[test]
    fn skips_other_schemes_and_handles_tokens_and_escapes() {
        let header = r#"Basic realm="x, y", Bearer error=invalid_token, error_description="a \"quoted\" word""#;
        let challenge = BearerChallenge::parse(header).unwrap();
        assert_eq!(challenge.error.as_deref(), Some("invalid_token"));
        assert_eq!(
            challenge.error_description.as_deref(),
            Some(r#"a "quoted" word"#)
        );
        assert!(BearerChallenge::parse(r#"Basic realm="x""#).is_none());
        assert_eq!(
            BearerChallenge::parse("Bearer"),
            Some(BearerChallenge::default())
        );
    }

    #[test]
    fn scope_union_preserves_order_and_dedupes() {
        assert_eq!(
            union_scopes([Some("a b"), None, Some("b c"), Some("a,d")]).as_deref(),
            Some("a b c d")
        );
        assert_eq!(union_scopes([None, Some("  ")]), None);
    }

    #[test]
    fn scopes_cover_checks_every_required_scope() {
        assert!(scopes_cover(Some("a b c"), "c a"));
        assert!(!scopes_cover(Some("a b"), "a z"));
        assert!(!scopes_cover(None, "a"));
        assert!(scopes_cover(None, ""));
    }
}
