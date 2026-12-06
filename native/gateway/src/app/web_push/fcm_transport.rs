//! Direct FCM HTTP v1 transport using Google OAuth2 service-account JWTs.
//!
//! Port of `src/push/fcm-transport.js`:
//! - Loads service-account credentials from `MULTICC_FCM_CREDENTIALS` (JSON file).
//! - Validates `type == "service_account"`, `project_id` (`^[a-z][a-z0-9-]{4,62}$`),
//!   `client_email`, and RSA private key PEM (PKCS#8 with PKCS#1 DER fallback).
//! - Signs RS256 JWT assertions with `ring`, exchanges them at the fixed Google
//!   OAuth2 token endpoint, and caches the bearer token with a 60s expiry margin
//!   behind a `tokio::sync::Mutex` so concurrent sends reuse one refresh.
//! - Sends data-only HIGH-priority Android messages to the fixed FCM v1 endpoint
//!   with redirects disabled and a 10s timeout.
//! - Invalidates the cached OAuth token on HTTP 401 and detects
//!   `FcmError` / `UNREGISTERED` responses so callers can prune stale tokens.

use std::{
    collections::BTreeMap,
    fs,
    path::Path,
    sync::{Arc, OnceLock},
    time::Duration,
};

use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use ring::{
    rand::SystemRandom,
    signature::{RsaKeyPair, RSA_PKCS1_SHA256},
};
use serde_json::{json, Value};

const CREDENTIALS_ENV: &str = "MULTICC_FCM_CREDENTIALS";
const OAUTH_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const FCM_BASE_URL: &str = "https://fcm.googleapis.com/v1/projects";
const FCM_SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const FCM_ERROR_TYPE: &str = "type.googleapis.com/google.firebase.fcm.v1.FcmError";
const TOKEN_REFRESH_MARGIN_MS: i64 = 60_000;
const HTTP_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FcmSendStatus {
    Accepted,
    NotConfigured,
    Unregistered,
    Rejected,
    Unavailable,
}

impl FcmSendStatus {
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Accepted => "accepted",
            Self::NotConfigured => "not_configured",
            Self::Unregistered => "unregistered",
            Self::Rejected => "rejected",
            Self::Unavailable => "unavailable",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct FcmSendResult {
    #[allow(dead_code)]
    pub(crate) ok: bool,
    pub(crate) status: FcmSendStatus,
}

impl FcmSendResult {
    pub(crate) const fn accepted() -> Self {
        Self {
            ok: true,
            status: FcmSendStatus::Accepted,
        }
    }

    pub(crate) const fn not_configured() -> Self {
        Self {
            ok: false,
            status: FcmSendStatus::NotConfigured,
        }
    }

    pub(crate) const fn unregistered() -> Self {
        Self {
            ok: false,
            status: FcmSendStatus::Unregistered,
        }
    }

    pub(crate) const fn rejected() -> Self {
        Self {
            ok: false,
            status: FcmSendStatus::Rejected,
        }
    }

    pub(crate) const fn unavailable() -> Self {
        Self {
            ok: false,
            status: FcmSendStatus::Unavailable,
        }
    }
}

pub(crate) struct ServiceAccountCredentials {
    pub(crate) project_id: String,
    pub(crate) client_email: String,
    key_pair: RsaKeyPair,
}

/// Validates Firebase / GCP `project_id` against `^[a-z][a-z0-9-]{4,62}$`.
pub(crate) fn valid_project_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    (5..=63).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..]
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-')
}

/// Parse a PEM-encoded RSA private key (PKCS#8 `PRIVATE KEY` with fallback to
/// PKCS#1 `RSA PRIVATE KEY` DER).
pub(crate) fn parse_rsa_private_key(pem: &str) -> Result<RsaKeyPair, String> {
    let normalized = pem.replace("\\n", "\n");
    let mut b64 = String::with_capacity(normalized.len());
    for line in normalized.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("-----") {
            continue;
        }
        b64.push_str(trimmed);
    }
    if b64.is_empty() {
        return Err("empty PEM private key".into());
    }
    let der = STANDARD
        .decode(b64.as_bytes())
        .map_err(|e| format!("invalid base64 in PEM private key: {e}"))?;
    RsaKeyPair::from_pkcs8(&der)
        .or_else(|_| RsaKeyPair::from_der(&der))
        .map_err(|_| "invalid RSA private key DER (expected PKCS#8 or PKCS#1)".into())
}

/// Parse and validate a Google service-account JSON document.
pub(crate) fn parse_credentials_json(raw: &str) -> Result<ServiceAccountCredentials, String> {
    let doc: Value = serde_json::from_str(raw).map_err(|e| format!("invalid JSON: {e}"))?;
    if doc.get("type").and_then(Value::as_str) != Some("service_account") {
        return Err("credentials type must be service_account".into());
    }
    let project_id = doc
        .get("project_id")
        .and_then(Value::as_str)
        .filter(|id| valid_project_id(id))
        .ok_or_else(|| "invalid or missing project_id".to_string())?
        .to_owned();
    let client_email = doc
        .get("client_email")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "missing client_email".to_string())?
        .to_owned();
    let private_key = doc
        .get("private_key")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| "missing private_key".to_string())?;
    let key_pair = parse_rsa_private_key(private_key)?;
    Ok(ServiceAccountCredentials {
        project_id,
        client_email,
        key_pair,
    })
}

pub(crate) fn load_credentials_from_file(path: &Path) -> Option<ServiceAccountCredentials> {
    let raw = fs::read_to_string(path).ok()?;
    parse_credentials_json(&raw).ok()
}

/// Build and RS256-sign a Google OAuth2 JWT bearer assertion.
pub(crate) fn sign_jwt(
    creds: &ServiceAccountCredentials,
    now_secs: i64,
    audience: &str,
) -> Result<String, String> {
    let header = URL_SAFE_NO_PAD.encode(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = URL_SAFE_NO_PAD.encode(
        json!({
            "iss": creds.client_email,
            "scope": FCM_SCOPE,
            "aud": audience,
            "iat": now_secs,
            "exp": now_secs + 3600,
        })
        .to_string(),
    );
    let signing_input = format!("{header}.{claims}");
    let rng = SystemRandom::new();
    let mut signature = vec![0u8; creds.key_pair.public().modulus_len()];
    creds
        .key_pair
        .sign(
            &RSA_PKCS1_SHA256,
            &rng,
            signing_input.as_bytes(),
            &mut signature,
        )
        .map_err(|_| "RS256 JWT signing failed".to_string())?;
    let sig_b64 = URL_SAFE_NO_PAD.encode(&signature);
    Ok(format!("{signing_input}.{sig_b64}"))
}

/// Detect FCM v1 `UNREGISTERED` error detail in a JSON error response body.
pub(crate) fn is_unregistered_error(body: &Value) -> bool {
    body.get("error")
        .and_then(|err| err.get("details"))
        .and_then(Value::as_array)
        .is_some_and(|details| {
            details.iter().any(|detail| {
                detail.get("@type").and_then(Value::as_str) == Some(FCM_ERROR_TYPE)
                    && detail.get("errorCode").and_then(Value::as_str) == Some("UNREGISTERED")
            })
        })
}

struct CachedToken {
    token: String,
    expires_at_ms: i64,
}

pub(crate) struct FcmTransport {
    credentials: OnceLock<Option<Arc<ServiceAccountCredentials>>>,
    token_cache: tokio::sync::Mutex<Option<CachedToken>>,
    client: OnceLock<reqwest::Client>,
    oauth_url: String,
    fcm_base_url: String,
}

impl Default for FcmTransport {
    fn default() -> Self {
        Self {
            credentials: OnceLock::new(),
            token_cache: tokio::sync::Mutex::new(None),
            client: OnceLock::new(),
            oauth_url: OAUTH_TOKEN_URL.to_owned(),
            fcm_base_url: FCM_BASE_URL.to_owned(),
        }
    }
}

impl FcmTransport {
    #[allow(dead_code)]
    pub(crate) fn from_credentials(creds: Option<ServiceAccountCredentials>) -> Self {
        let cell = OnceLock::new();
        let _ = cell.set(creds.map(Arc::new));
        Self {
            credentials: cell,
            ..Self::default()
        }
    }

    #[allow(dead_code)]
    pub(crate) fn from_credentials_file(path: &Path) -> Self {
        Self::from_credentials(load_credentials_from_file(path))
    }

    fn creds(&self) -> Option<&Arc<ServiceAccountCredentials>> {
        self.credentials
            .get_or_init(|| {
                let path = std::env::var(CREDENTIALS_ENV).ok()?;
                let trimmed = path.trim();
                if trimmed.is_empty() {
                    return None;
                }
                load_credentials_from_file(Path::new(trimmed)).map(Arc::new)
            })
            .as_ref()
    }

    fn http_client(&self) -> &reqwest::Client {
        self.client.get_or_init(|| {
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(HTTP_TIMEOUT)
                .build()
                .unwrap_or_else(|_| reqwest::Client::new())
        })
    }

    pub(crate) fn is_configured(&self) -> bool {
        self.creds().is_some()
    }

    pub(crate) fn project_id(&self) -> Option<&str> {
        self.creds().map(|c| c.project_id.as_str())
    }

    async fn access_token(&self, creds: &ServiceAccountCredentials) -> Result<String, ()> {
        let mut cache = self.token_cache.lock().await;
        let now_ms = crate::app::now_ms();
        if let Some(cached) = cache.as_ref() {
            if cached.expires_at_ms > now_ms + TOKEN_REFRESH_MARGIN_MS {
                return Ok(cached.token.clone());
            }
        }
        let assertion = sign_jwt(creds, now_ms / 1000, &self.oauth_url).map_err(|_| ())?;
        // `assertion` only contains base64url characters and '.', so no escaping is needed.
        let form_body = format!(
            "grant_type=urn%3Aietf%3Aparams%3Aoauth%3Agrant-type%3Ajwt-bearer&assertion={assertion}"
        );
        let response = self
            .http_client()
            .post(&self.oauth_url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(form_body)
            .send()
            .await
            .map_err(|_| ())?;
        if !response.status().is_success() {
            return Err(());
        }
        let body: Value = response.json().await.map_err(|_| ())?;
        let token = body
            .get("access_token")
            .and_then(Value::as_str)
            .filter(|t| !t.is_empty())
            .ok_or(())?
            .to_owned();
        let expires_in_secs = body
            .get("expires_in")
            .and_then(Value::as_i64)
            .filter(|&v| v > 0)
            .unwrap_or(3600)
            .min(3600);
        let refreshed_at_ms = crate::app::now_ms();
        *cache = Some(CachedToken {
            token: token.clone(),
            expires_at_ms: refreshed_at_ms.saturating_add(expires_in_secs.saturating_mul(1000)),
        });
        Ok(token)
    }

    /// Send a data-only FCM v1 message to `token`.
    pub(crate) async fn send(&self, token: &str, data: &BTreeMap<String, String>) -> FcmSendResult {
        let Some(creds) = self.creds() else {
            return FcmSendResult::not_configured();
        };
        let Ok(bearer) = self.access_token(creds).await else {
            return FcmSendResult::unavailable();
        };
        let url = format!("{}/{}/messages:send", self.fcm_base_url, creds.project_id);
        let payload = json!({
            "message": {
                "token": token,
                "data": data,
                "android": {
                    "priority": "HIGH",
                    "ttl": "3600s",
                }
            }
        });
        let Ok(response) = self
            .http_client()
            .post(&url)
            .header("Authorization", format!("Bearer {bearer}"))
            .header("Content-Type", "application/json")
            .json(&payload)
            .send()
            .await
        else {
            return FcmSendResult::unavailable();
        };
        let status = response.status();
        let Ok(body) = response.json::<Value>().await else {
            if status == reqwest::StatusCode::UNAUTHORIZED {
                *self.token_cache.lock().await = None;
            }
            return FcmSendResult::unavailable();
        };
        if status.is_success() && body.get("name").and_then(Value::as_str).is_some() {
            return FcmSendResult::accepted();
        }
        if status == reqwest::StatusCode::UNAUTHORIZED {
            *self.token_cache.lock().await = None;
        }
        if is_unregistered_error(&body) {
            return FcmSendResult::unregistered();
        }
        FcmSendResult::rejected()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ring::signature::{KeyPair, UnparsedPublicKey, RSA_PKCS1_2048_8192_SHA256};

    use rsa::pkcs8::{EncodePrivateKey, LineEnding};
    use std::sync::OnceLock;

    fn test_pkcs8_pem() -> &'static str {
        static KEY: OnceLock<String> = OnceLock::new();
        KEY.get_or_init(|| {
            rsa::RsaPrivateKey::new(&mut rand_core::OsRng, 2048)
                .expect("generate an ephemeral RSA test key")
                .to_pkcs8_pem(LineEnding::LF)
                .expect("encode the test key as PKCS#8")
                .to_string()
        })
    }

    #[test]
    fn validates_project_id_and_credentials_json() {
        assert!(valid_project_id("my-app-123"));
        assert!(valid_project_id("abcde"));
        assert!(!valid_project_id("abcd")); // too short (4 < 5)
        assert!(!valid_project_id("1abcde")); // starts with digit
        assert!(!valid_project_id("My-App")); // uppercase
        assert!(!valid_project_id("my_app")); // underscore
        assert!(!valid_project_id(&"a".repeat(64))); // too long (> 63)

        let good_json = json!({
            "type": "service_account",
            "project_id": "multicc-prod-01",
            "client_email": "fcm@multicc-prod-01.iam.gserviceaccount.com",
            "private_key": test_pkcs8_pem(),
        })
        .to_string();
        let creds = parse_credentials_json(&good_json).expect("valid credentials");
        assert_eq!(creds.project_id, "multicc-prod-01");
        assert_eq!(
            creds.client_email,
            "fcm@multicc-prod-01.iam.gserviceaccount.com"
        );

        let wrong_type = json!({
            "type": "authorized_user",
            "project_id": "multicc-prod-01",
            "client_email": "fcm@multicc-prod-01.iam.gserviceaccount.com",
            "private_key": test_pkcs8_pem(),
        })
        .to_string();
        assert!(parse_credentials_json(&wrong_type).is_err());

        let bad_project = json!({
            "type": "service_account",
            "project_id": "../evil",
            "client_email": "fcm@multicc-prod-01.iam.gserviceaccount.com",
            "private_key": test_pkcs8_pem(),
        })
        .to_string();
        assert!(parse_credentials_json(&bad_project).is_err());

        let empty_email = json!({
            "type": "service_account",
            "project_id": "multicc-prod-01",
            "client_email": "   ",
            "private_key": test_pkcs8_pem(),
        })
        .to_string();
        assert!(parse_credentials_json(&empty_email).is_err());

        let bad_pem = json!({
            "type": "service_account",
            "project_id": "multicc-prod-01",
            "client_email": "fcm@multicc-prod-01.iam.gserviceaccount.com",
            "private_key": "-----BEGIN INVALID-----\nnotvalid\n-----END INVALID-----",
        })
        .to_string();
        assert!(parse_credentials_json(&bad_pem).is_err());
    }

    #[test]
    fn parses_pem_and_signs_verifiable_rs256_jwt() {
        let good_json = json!({
            "type": "service_account",
            "project_id": "multicc-prod-01",
            "client_email": "fcm@multicc-prod-01.iam.gserviceaccount.com",
            "private_key": test_pkcs8_pem(),
        })
        .to_string();
        let creds = parse_credentials_json(&good_json).expect("credentials");
        let jwt = sign_jwt(&creds, 1_700_000_000, OAUTH_TOKEN_URL).expect("sign jwt");
        let parts: Vec<&str> = jwt.split('.').collect();
        assert_eq!(parts.len(), 3);

        let header: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[0]).expect("header b64"))
                .expect("header json");
        assert_eq!(header["alg"], "RS256");
        assert_eq!(header["typ"], "JWT");

        let claims: Value =
            serde_json::from_slice(&URL_SAFE_NO_PAD.decode(parts[1]).expect("claims b64"))
                .expect("claims json");
        assert_eq!(claims["iss"], "fcm@multicc-prod-01.iam.gserviceaccount.com");
        assert_eq!(claims["scope"], FCM_SCOPE);
        assert_eq!(claims["aud"], OAUTH_TOKEN_URL);
        assert_eq!(claims["iat"], 1_700_000_000);
        assert_eq!(claims["exp"], 1_700_003_600);

        let sig = URL_SAFE_NO_PAD.decode(parts[2]).expect("sig b64");
        let signing_input = format!("{}.{}", parts[0], parts[1]);
        let public = UnparsedPublicKey::new(
            &RSA_PKCS1_2048_8192_SHA256,
            creds.key_pair.public_key().as_ref(),
        );
        public
            .verify(signing_input.as_bytes(), &sig)
            .expect("RS256 signature must verify against public key");
    }

    #[test]
    fn detects_fcm_unregistered_error_details() {
        let unregistered = json!({
            "error": {
                "code": 404,
                "message": "Requested entity was not found.",
                "status": "NOT_FOUND",
                "details": [
                    {
                        "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                        "errorCode": "UNREGISTERED"
                    }
                ]
            }
        });
        assert!(is_unregistered_error(&unregistered));

        let other_fcm_error = json!({
            "error": {
                "details": [
                    {
                        "@type": "type.googleapis.com/google.firebase.fcm.v1.FcmError",
                        "errorCode": "INVALID_ARGUMENT"
                    }
                ]
            }
        });
        assert!(!is_unregistered_error(&other_fcm_error));

        let wrong_type = json!({
            "error": {
                "details": [
                    {
                        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
                        "errorCode": "UNREGISTERED"
                    }
                ]
            }
        });
        assert!(!is_unregistered_error(&wrong_type));
        assert!(!is_unregistered_error(&json!({})));
    }

    #[tokio::test]
    async fn unconfigured_transport_fails_closed_without_network() {
        let transport = FcmTransport::from_credentials(None);
        assert!(!transport.is_configured());
        assert_eq!(transport.project_id(), None);
        let mut data = BTreeMap::new();
        data.insert("title".into(), "MultiCC".into());
        let res = transport.send("some-device-token-1234567890", &data).await;
        assert!(!res.ok);
        assert_eq!(res.status, FcmSendStatus::NotConfigured);
        assert_eq!(res.status.code(), "not_configured");
    }
}
