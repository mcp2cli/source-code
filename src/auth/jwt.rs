//! `private_key_jwt` client assertions (RFC 7523 §2.2, OpenID Connect Core
//! §9) for authenticating at the token endpoint without a shared secret.
//!
//! The assertion is a short-lived JWT signed with the client's private key:
//! `iss` and `sub` are the client id, `aud` is the authorization server's
//! issuer identifier (RFC 7523bis), and a fresh `jti` prevents replay.
//! Keys are PEM-encoded PKCS#8; the algorithm follows from the key (P-256 →
//! ES256, P-384 → ES384, RSA → RS256, Ed25519 → EdDSA) unless configured.

use anyhow::{Result, anyhow};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use ring::rand::SystemRandom;
use ring::signature::{self, EcdsaKeyPair, Ed25519KeyPair, RsaKeyPair};
use rustls_pki_types::{PrivateKeyDer, PrivatePkcs8KeyDer, pem::PemObject};
use serde_json::json;

/// `client_assertion_type` for a JWT bearer client assertion.
pub const CLIENT_ASSERTION_TYPE: &str = "urn:ietf:params:oauth:client-assertion-type:jwt-bearer";

/// How long an assertion stays valid.
const ASSERTION_LIFETIME_SECS: i64 = 300;

/// A client's signing key and the settings for its assertions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssertionKey {
    /// PEM-encoded PKCS#8 private key.
    pub private_key_pem: String,
    /// JWS `alg`; `None` derives it from the key.
    pub alg: Option<String>,
    /// The `aud` claim: the authorization server's issuer identifier.
    pub audience: String,
}

/// Build and sign a client assertion for `client_id`.
pub fn client_assertion(client_id: &str, key: &AssertionKey) -> Result<String> {
    let now = jiff::Timestamp::now().as_second();
    let claims = json!({
        "iss": client_id,
        "sub": client_id,
        "aud": key.audience,
        "iat": now,
        "exp": now + ASSERTION_LIFETIME_SECS,
        "jti": uuid::Uuid::new_v4().to_string(),
    });
    sign(&claims, key)
}

fn sign(claims: &serde_json::Value, key: &AssertionKey) -> Result<String> {
    let pkcs8 = pkcs8_der(&key.private_key_pem)?;
    let signer = Signer::from_pkcs8(pkcs8.secret_pkcs8_der(), key.alg.as_deref())?;
    let header = json!({ "alg": signer.alg(), "typ": "JWT" });
    let signing_input = format!(
        "{}.{}",
        URL_SAFE_NO_PAD.encode(header.to_string()),
        URL_SAFE_NO_PAD.encode(claims.to_string())
    );
    let signature = signer.sign(signing_input.as_bytes())?;
    Ok(format!(
        "{signing_input}.{}",
        URL_SAFE_NO_PAD.encode(signature)
    ))
}

fn pkcs8_der(pem: &str) -> Result<PrivatePkcs8KeyDer<'static>> {
    if let Ok(key) = PrivatePkcs8KeyDer::from_pem_slice(pem.as_bytes()) {
        return Ok(key);
    }
    match PrivateKeyDer::from_pem_slice(pem.as_bytes()) {
        Ok(PrivateKeyDer::Pkcs1(_) | PrivateKeyDer::Sec1(_)) => Err(anyhow!(
            "the private key must be PKCS#8 (\"BEGIN PRIVATE KEY\"); convert it with `openssl pkcs8 -topk8 -nocrypt -in key.pem -out key.p8.pem`"
        )),
        _ => Err(anyhow!(
            "the private key is not a PEM-encoded PKCS#8 key (\"BEGIN PRIVATE KEY\")"
        )),
    }
}

enum Signer {
    Ecdsa(EcdsaKeyPair, &'static str),
    Rsa(
        RsaKeyPair,
        &'static dyn signature::RsaEncoding,
        &'static str,
    ),
    Ed25519(Ed25519KeyPair),
}

impl Signer {
    fn from_pkcs8(der: &[u8], alg: Option<&str>) -> Result<Self> {
        let rng = SystemRandom::new();
        let ec = |algorithm, name| {
            EcdsaKeyPair::from_pkcs8(algorithm, der, &rng).map(|key| Self::Ecdsa(key, name))
        };
        let rsa = |encoding: &'static dyn signature::RsaEncoding, name| {
            RsaKeyPair::from_pkcs8(der).map(|key| Self::Rsa(key, encoding, name))
        };
        let ed = || Ed25519KeyPair::from_pkcs8_maybe_unchecked(der).map(Self::Ed25519);
        let mismatch = |alg: &str, error: ring::error::KeyRejected| {
            anyhow!("the private key cannot sign {alg}: {error}")
        };
        match alg {
            Some("ES256") => ec(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, "ES256")
                .map_err(|e| mismatch("ES256", e)),
            Some("ES384") => ec(&signature::ECDSA_P384_SHA384_FIXED_SIGNING, "ES384")
                .map_err(|e| mismatch("ES384", e)),
            Some("RS256") => {
                rsa(&signature::RSA_PKCS1_SHA256, "RS256").map_err(|e| mismatch("RS256", e))
            }
            Some("PS256") => {
                rsa(&signature::RSA_PSS_SHA256, "PS256").map_err(|e| mismatch("PS256", e))
            }
            Some("EdDSA") => ed().map_err(|e| mismatch("EdDSA", e)),
            Some(other) => Err(anyhow!(
                "unsupported signing_alg '{other}'; use ES256, ES384, RS256, PS256 or EdDSA"
            )),
            None => ec(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, "ES256")
                .or_else(|_| ec(&signature::ECDSA_P384_SHA384_FIXED_SIGNING, "ES384"))
                .or_else(|_| rsa(&signature::RSA_PKCS1_SHA256, "RS256"))
                .or_else(|_| ed())
                .map_err(|_| {
                    anyhow!(
                        "unsupported private key type; use an EC P-256/P-384, RSA or Ed25519 key"
                    )
                }),
        }
    }

    fn alg(&self) -> &'static str {
        match self {
            Self::Ecdsa(_, name) | Self::Rsa(_, _, name) => name,
            Self::Ed25519(_) => "EdDSA",
        }
    }

    fn sign(&self, message: &[u8]) -> Result<Vec<u8>> {
        let rng = SystemRandom::new();
        match self {
            Self::Ecdsa(key, _) => key
                .sign(&rng, message)
                .map(|signature| signature.as_ref().to_vec())
                .map_err(|_| anyhow!("failed to sign the client assertion")),
            Self::Rsa(key, encoding, _) => {
                let mut signature = vec![0; key.public().modulus_len()];
                key.sign(*encoding, &rng, message, &mut signature)
                    .map_err(|_| anyhow!("failed to sign the client assertion"))?;
                Ok(signature)
            }
            Self::Ed25519(key) => Ok(key.sign(message).as_ref().to_vec()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::KeyPair;

    fn pem(der: &[u8]) -> String {
        let body = base64::engine::general_purpose::STANDARD.encode(der);
        let lines: Vec<&str> = body
            .as_bytes()
            .chunks(64)
            .map(|chunk| std::str::from_utf8(chunk).unwrap())
            .collect();
        format!(
            "-----BEGIN PRIVATE KEY-----\n{}\n-----END PRIVATE KEY-----\n",
            lines.join("\n")
        )
    }

    fn decode(part: &str) -> serde_json::Value {
        serde_json::from_slice(&URL_SAFE_NO_PAD.decode(part).unwrap()).unwrap()
    }

    #[test]
    fn es256_assertion_verifies_and_carries_the_claims() {
        let rng = SystemRandom::new();
        let der = EcdsaKeyPair::generate_pkcs8(&signature::ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .unwrap();
        let key = AssertionKey {
            private_key_pem: pem(der.as_ref()),
            alg: None,
            audience: "https://auth.example.com".to_owned(),
        };
        let jwt = client_assertion("client-1", &key).unwrap();
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);
        assert_eq!(decode(parts[0])["alg"], "ES256");
        let claims = decode(parts[1]);
        assert_eq!(claims["iss"], "client-1");
        assert_eq!(claims["sub"], "client-1");
        assert_eq!(claims["aud"], "https://auth.example.com");
        assert!(claims["exp"].as_i64() > claims["iat"].as_i64());

        let pair = EcdsaKeyPair::from_pkcs8(
            &signature::ECDSA_P256_SHA256_FIXED_SIGNING,
            der.as_ref(),
            &rng,
        )
        .unwrap();
        let public = signature::UnparsedPublicKey::new(
            &signature::ECDSA_P256_SHA256_FIXED,
            pair.public_key().as_ref(),
        );
        public
            .verify(
                format!("{}.{}", parts[0], parts[1]).as_bytes(),
                &URL_SAFE_NO_PAD.decode(parts[2]).unwrap(),
            )
            .expect("signature verifies");
    }

    #[test]
    fn ed25519_keys_sign_eddsa_and_mismatched_alg_is_refused() {
        let der = Ed25519KeyPair::generate_pkcs8(&SystemRandom::new()).unwrap();
        let mut key = AssertionKey {
            private_key_pem: pem(der.as_ref()),
            alg: None,
            audience: "https://as".to_owned(),
        };
        let jwt = client_assertion("c", &key).unwrap();
        assert_eq!(decode(jwt.split('.').next().unwrap())["alg"], "EdDSA");
        key.alg = Some("ES256".to_owned());
        assert!(client_assertion("c", &key).is_err());
    }

    #[test]
    fn non_pem_keys_are_rejected() {
        let key = AssertionKey {
            private_key_pem: "not a key".to_owned(),
            alg: None,
            audience: "https://as".to_owned(),
        };
        assert!(client_assertion("c", &key).is_err());
    }
}
