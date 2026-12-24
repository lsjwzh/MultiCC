use super::{fail, Error};
use base64::{engine::general_purpose::STANDARD, Engine};
use reqwest::{redirect::Policy, Client, Method, Url};
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    net::{IpAddr, SocketAddr},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

pub(super) const BODY_LIMIT: usize = 48 * 1024 * 1024;
/// One request deadline; the pooled client itself carries none so event
/// streams and short calls can share it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(90);
/// Rebuilding a client per request re-resolved DNS and redid the TLS handshake
/// on every proxied call, so each computer switch paid two full handshakes in
/// series. A pooled client keeps its connections alive between clicks; the TTL
/// plus connect-failure eviction below keep stale DNS from sticking.
const CLIENT_TTL: Duration = Duration::from_secs(600);

fn client_cache() -> &'static Mutex<HashMap<String, (Instant, Client)>> {
    static CACHE: OnceLock<Mutex<HashMap<String, (Instant, Client)>>> = OnceLock::new();
    CACHE.get_or_init(Default::default)
}

fn cache_key(url: &Url) -> String {
    url.origin().ascii_serialization()
}

async fn pooled_client(url: &Url) -> Result<Client, Error> {
    let key = cache_key(url);
    {
        let mut cache = client_cache().lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|_, (built_at, _)| built_at.elapsed() < CLIENT_TTL);
        if let Some((_, client)) = cache.get(&key) {
            return Ok(client.clone());
        }
    }
    let client = client_with(url).await?;
    client_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(key, (Instant::now(), client.clone()));
    Ok(client)
}

fn evict_client(url: &Url) {
    client_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&cache_key(url));
}

pub fn origin(raw: &str) -> Result<Url, Error> {
    let url = Url::parse(raw.trim())
        .map_err(|_| fail(400, "machine_origin_invalid", "请填写完整的电脑访问地址"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !matches!(url.path(), "" | "/")
    {
        return Err(fail(
            400,
            "machine_origin_invalid",
            "电脑地址只填写协议、主机和端口",
        ));
    }
    Ok(url)
}

fn allowed_address(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            !ip.is_unspecified() && !ip.is_multicast() && !ip.is_broadcast() && !ip.is_link_local()
        }
        IpAddr::V6(ip) => {
            !ip.is_unspecified()
                && !ip.is_multicast()
                && (ip.segments()[0] & 0xffc0 != 0xfe80)
                && ip
                    .to_ipv4_mapped()
                    .is_none_or(|ip| allowed_address(IpAddr::V4(ip)))
        }
    }
}

pub async fn addresses(url: &Url) -> Result<Vec<SocketAddr>, Error> {
    let hostname = url.host_str().unwrap().trim_matches(['[', ']']);
    let port = url.port_or_known_default().unwrap();
    let addresses: Vec<SocketAddr> = tokio::time::timeout(
        Duration::from_secs(8),
        tokio::net::lookup_host((hostname, port)),
    )
    .await
    .map_err(|_| fail(502, "machine_unreachable", "电脑地址解析超时"))?
    .map_err(|_| fail(502, "machine_unreachable", "无法解析这台电脑的访问地址"))?
    .collect();
    if addresses.is_empty() || addresses.iter().any(|a| !allowed_address(a.ip())) {
        return Err(fail(
            400,
            "machine_address_blocked",
            "此地址不能用于电脑连接",
        ));
    }
    Ok(addresses)
}

type Roots = Arc<Vec<reqwest::Certificate>>;

/// `reqwest` with `rustls-tls-native-roots` reloads and re-parses the OS root
/// store every time a client is built. On macOS that is one Security call per
/// root certificate, and stream clients are built per request, so the store is
/// read once per process instead and handed to every machine client.
static NATIVE_ROOTS: tokio::sync::OnceCell<Roots> = tokio::sync::OnceCell::const_new();

#[derive(Debug)]
struct RootsUnavailable;

fn roots_from(certs: Vec<reqwest::Certificate>) -> Result<Roots, RootsUnavailable> {
    // Same tolerance as reqwest: skip entries the parser rejects, and only
    // treat the store as unusable when nothing valid came back.
    if certs.is_empty() {
        return Err(RootsUnavailable);
    }
    Ok(Arc::new(certs))
}

fn load_native_roots() -> Result<Roots, RootsUnavailable> {
    roots_from(
        rustls_native_certs::load_native_certs()
            .certs
            .iter()
            .filter_map(|der| reqwest::Certificate::from_der(der.as_ref()).ok())
            .collect(),
    )
}

/// A failed or empty load is not cached: that client falls back to reqwest's
/// own store, and the next one tries the shared load again.
async fn shared_roots_from(
    cell: &'static tokio::sync::OnceCell<Roots>,
    load: fn() -> Result<Roots, RootsUnavailable>,
) -> Option<Roots> {
    cell.get_or_try_init(|| async {
        match tokio::task::spawn_blocking(load).await {
            Ok(Ok(roots)) => Ok(roots),
            _ => Err(RootsUnavailable),
        }
    })
    .await
    .ok()
    .cloned()
}

async fn native_roots() -> Option<Roots> {
    shared_roots_from(&NATIVE_ROOTS, load_native_roots).await
}

/// Where a machine client's trust anchors come from.
#[derive(Debug, Clone)]
struct Trust {
    built_in_webpki_certs: bool,
    built_in_native_certs: bool,
    shared_roots: Option<Roots>,
}

impl Trust {
    /// Redirects are disabled, so plain HTTP never speaks TLS and loads nothing.
    fn plain_http() -> Self {
        Self {
            built_in_webpki_certs: false,
            built_in_native_certs: false,
            shared_roots: None,
        }
    }

    /// HTTPS trusts Mozilla's webpki bundle plus the shared copy of the OS root
    /// store. Without a shared OS copy, reqwest loads the OS store itself.
    fn https(shared_roots: Option<Roots>) -> Self {
        Self {
            built_in_webpki_certs: true,
            built_in_native_certs: shared_roots.is_none(),
            shared_roots,
        }
    }

    fn apply(&self, builder: reqwest::ClientBuilder) -> reqwest::ClientBuilder {
        let builder = builder
            .tls_built_in_webpki_certs(self.built_in_webpki_certs)
            .tls_built_in_native_certs(self.built_in_native_certs);
        match &self.shared_roots {
            Some(roots) => roots
                .iter()
                .cloned()
                .fold(builder, |builder, root| builder.add_root_certificate(root)),
            None => builder,
        }
    }
}

async fn client_with(url: &Url) -> Result<Client, Error> {
    let addresses = addresses(url).await?;
    let trust = match url.scheme() {
        // The first HTTPS client pays the one-time OS root store read, off
        // the async workers; every later client only pins DNS.
        "http" => Trust::plain_http(),
        _ => Trust::https(native_roots().await),
    };
    let builder = Client::builder()
        .redirect(Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(8))
        .resolve_to_addrs(url.host_str().unwrap().trim_matches(['[', ']']), &addresses);
    trust
        .apply(builder)
        .build()
        .map_err(|_| fail(503, "machine_transport_unavailable", "电脑连接暂时不可用"))
}

/// Event streams must not inherit the request deadline: idle gaps are normal.
/// They share the pooled client so every stream request does not rebuild the
/// TLS configuration (which parses every root anchor) from scratch.
pub async fn stream_client(url: &Url) -> Result<Client, Error> {
    pooled_client(url).await
}

pub(crate) fn has_certificate_error(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(error) = current {
        let text = error.to_string().to_ascii_lowercase();
        if text.contains("certificate")
            || text.contains("unknownissuer")
            || text.contains("unknown issuer")
        {
            return true;
        }
        current = error.source();
    }
    false
}

pub fn transport_error(error: &reqwest::Error, message: &'static str) -> Error {
    if has_certificate_error(error) {
        return fail(502, "machine_certificate_untrusted", "目标电脑的 HTTPS 证书不受信任（暂不支持自签证书），请改用受信任证书、Tailscale 地址或局域网 http 地址");
    }
    if error.is_timeout() {
        return fail(502, "machine_unreachable", "连接这台电脑超时");
    }
    fail(502, "machine_unreachable", message)
}

pub fn api_path(path: &str) -> bool {
    if path.len() > 16384
        || !path.starts_with("/api/")
        || (path.contains(['\\', '#']) || path.chars().any(char::is_control))
    {
        return false;
    }
    let encoded = path.split('?').next().unwrap_or("").to_ascii_lowercase();
    if encoded.contains('%') || encoded.split('/').any(|p| p == "." || p == "..") {
        return false;
    }
    !(encoded.starts_with("/api/machines")
        && !matches!(
            encoded.as_str(),
            "/api/machines/self" | "/api/machines/connection"
        ))
        && !encoded.starts_with("/api/auth/exchange")
}

pub fn ws_path(path: &str) -> bool {
    let pathname = path.split('?').next().unwrap_or("");
    if path.len() > 8192
        || (path.contains(['\\', '#']) || path.chars().any(char::is_control))
        || pathname.contains('%')
    {
        return false;
    }
    matches!(
        pathname,
        "/" | "/ws/chat"
            | "/ws/workspace"
            | "/ws/meta"
            | "/ws/aux"
            | "/ws/voice"
            | "/ws/tts"
            | "/ws/remote-screen"
    )
}

pub(crate) fn allowed_response_header(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    matches!(
        lower.as_str(),
        "content-type"
            | "etag"
            | "last-modified"
            | "content-disposition"
            | "content-range"
            | "accept-ranges"
            | "x-request-id"
            | "x-correlation-id"
    ) || lower.starts_with("x-screen-")
        || lower.starts_with("x-region-")
}

pub async fn request(
    origin: &str,
    path: &str,
    method: &str,
    credential: (&str, &str),
    body: Option<Vec<u8>>,
    input: &Value,
) -> Result<Value, Error> {
    let base = self::origin(origin)?;
    let url = base
        .join(path)
        .map_err(|_| fail(400, "machine_path_invalid", "电脑请求地址无效"))?;
    if url.origin() != base.origin() {
        return Err(fail(400, "machine_path_invalid", "电脑请求地址无效"));
    }
    let method = match method {
        "GET" => Method::GET,
        "POST" => Method::POST,
        "PUT" => Method::PUT,
        "PATCH" => Method::PATCH,
        "DELETE" => Method::DELETE,
        "HEAD" => Method::HEAD,
        _ => return Err(fail(400, "machine_method_invalid", "不支持此请求方式")),
    };
    if let Some(body) = body.as_ref() {
        if body.len() > BODY_LIMIT {
            return Err(fail(
                413,
                "machine_body_too_large",
                "电脑请求内容过大，超过 48MB 的文件请在目标电脑上直接打开或下载",
            ));
        }
    }
    let forwarded: Vec<(&str, &str)> = [
        "content-type",
        "accept",
        "if-none-match",
        "if-modified-since",
        "range",
    ]
    .into_iter()
    .filter_map(|name| input["headers"][name].as_str().map(|value| (name, value)))
    .collect();
    let build = |client: &Client| {
        let mut request = client
            .request(method.clone(), url.clone())
            .timeout(REQUEST_TIMEOUT)
            .header(credential.0, credential.1);
        for (name, value) in &forwarded {
            request = request.header(*name, *value);
        }
        if let Some(body) = body.as_ref() {
            request = request.body(body.clone());
        }
        request
    };
    let mut response = None;
    for attempt in 0..2 {
        let client = pooled_client(&base).await?;
        match build(&client).send().await {
            Ok(reply) => {
                response = Some(reply);
                break;
            }
            // The pooled client pins DNS at build time; a stale address shows
            // up as a connect failure. Evict once so the retry re-resolves.
            Err(e) if attempt == 0 && e.is_connect() => evict_client(&base),
            Err(e) => {
                return Err(transport_error(
                    &e,
                    "暂时连接不上这台电脑，请检查网络或访问地址",
                ))
            }
        }
    }
    let mut response = response.ok_or_else(|| {
        fail(
            502,
            "machine_unreachable",
            "暂时连接不上这台电脑，请检查网络或访问地址",
        )
    })?;
    let status = response.status().as_u16();
    if response.status().is_redirection() && response.status() != reqwest::StatusCode::NOT_MODIFIED
    {
        return Err(fail(
            502,
            "machine_redirect_rejected",
            "电脑地址发生跳转，请填写最终访问地址后重新连接",
        ));
    }
    let mut headers = serde_json::Map::new();
    for (name, value) in response.headers() {
        let lower = name.as_str();
        if !allowed_response_header(lower) || headers.contains_key(lower) {
            continue;
        }
        if let Ok(value) = value.to_str() {
            headers.insert(lower.to_string(), json!(value));
        }
    }
    let headers = Value::Object(headers);
    if response
        .content_length()
        .is_some_and(|size| size > BODY_LIMIT as u64)
    {
        return Err(fail(
            502,
            "machine_response_too_large",
            "这台电脑返回的内容过大，超过 48MB 的文件请在目标电脑上直接打开或下载",
        ));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| {
        fail(
            502,
            "machine_response_incomplete",
            "电脑响应中断，请刷新后重试",
        )
    })? {
        if bytes.len() + chunk.len() > BODY_LIMIT {
            return Err(fail(
                502,
                "machine_response_too_large",
                "这台电脑返回的内容过大，超过 48MB 的文件请在目标电脑上直接打开或下载",
            ));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(json!({ "status": status, "headers": headers, "body": STANDARD.encode(&bytes) }))
}

/// Pairing uses the access password, not a grant: 401/403 means that password
/// was rejected or none is configured, never that a stored grant expired.
pub fn response_json_pairing(response: &Value) -> Result<Value, Error> {
    if matches!(response["status"].as_u64(), Some(401 | 403)) {
        return Err(fail(
            403,
            "machine_password_invalid",
            "目标电脑访问密码不正确，或目标电脑尚未设置访问密码",
        ));
    }
    response_json(response)
}

pub fn response_json(response: &Value) -> Result<Value, Error> {
    if response["status"]
        .as_u64()
        .is_none_or(|status| !(200..300).contains(&status))
    {
        return Err(match response["status"].as_u64() {
            Some(401 | 403) => fail(
                403,
                "machine_authorization_required",
                "电脑访问授权已失效，请重新连接",
            ),
            Some(404) => fail(
                409,
                "machine_version_unsupported",
                "目标电脑尚不支持多电脑连接，请先更新并手动重启目标服务",
            ),
            _ => fail(502, "machine_remote_error", "这台电脑暂时无法完成请求"),
        });
    }
    let bytes = STANDARD
        .decode(response["body"].as_str().unwrap_or(""))
        .map_err(|_| fail(502, "machine_response_invalid", "电脑响应无效"))?;
    crate::json_lenient::from_slice(&bytes).map_err(|_| {
        fail(
            502,
            "machine_response_invalid",
            "目标地址没有返回有效的电脑数据",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn certificate() -> reqwest::Certificate {
        reqwest::Certificate::from_der(&[1, 2, 3]).unwrap()
    }

    #[tokio::test]
    async fn shared_roots_are_loaded_once_and_handed_out_as_one_copy() {
        static CELL: tokio::sync::OnceCell<Roots> = tokio::sync::OnceCell::const_new();
        static LOADS: AtomicUsize = AtomicUsize::new(0);
        fn load() -> Result<Roots, RootsUnavailable> {
            LOADS.fetch_add(1, Ordering::SeqCst);
            roots_from(vec![certificate()])
        }

        let (first, second) = tokio::join!(
            shared_roots_from(&CELL, load),
            shared_roots_from(&CELL, load)
        );
        let first = first.unwrap();
        assert!(Arc::ptr_eq(&first, &second.unwrap()));
        assert!(Arc::ptr_eq(
            &first,
            &shared_roots_from(&CELL, load).await.unwrap()
        ));
        assert_eq!(LOADS.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn failed_or_empty_root_load_is_not_cached_and_keeps_reqwest_fallback() {
        static FAILED: tokio::sync::OnceCell<Roots> = tokio::sync::OnceCell::const_new();
        static EMPTY: tokio::sync::OnceCell<Roots> = tokio::sync::OnceCell::const_new();
        static LOADS: AtomicUsize = AtomicUsize::new(0);
        fn fail() -> Result<Roots, RootsUnavailable> {
            LOADS.fetch_add(1, Ordering::SeqCst);
            Err(RootsUnavailable)
        }
        fn empty() -> Result<Roots, RootsUnavailable> {
            LOADS.fetch_add(1, Ordering::SeqCst);
            roots_from(Vec::new())
        }

        assert!(shared_roots_from(&FAILED, fail).await.is_none());
        assert!(shared_roots_from(&FAILED, fail).await.is_none());
        assert!(shared_roots_from(&EMPTY, empty).await.is_none());
        assert!(shared_roots_from(&EMPTY, empty).await.is_none());
        assert_eq!(LOADS.load(Ordering::SeqCst), 4);

        // Without a shared copy, HTTPS keeps trusting webpki + reqwest's own OS store.
        let fallback = Trust::https(None);
        assert!(fallback.built_in_webpki_certs);
        assert!(fallback.built_in_native_certs);
        assert!(fallback.shared_roots.is_none());
    }

    #[test]
    fn https_clients_trust_the_shared_roots_and_http_clients_load_none() {
        let roots: Roots = Arc::new(vec![certificate()]);
        let https = Trust::https(Some(roots.clone()));
        assert!(https.built_in_webpki_certs);
        assert!(!https.built_in_native_certs);
        assert!(https
            .shared_roots
            .is_some_and(|shared| Arc::ptr_eq(&shared, &roots)));

        let http = Trust::plain_http();
        assert!(!http.built_in_webpki_certs);
        assert!(!http.built_in_native_certs);
        assert!(http.shared_roots.is_none());
    }

    #[tokio::test]
    async fn client_with_builds_http_and_https_clients() {
        for raw in ["http://127.0.0.1:3000", "https://127.0.0.1:3000"] {
            assert!(
                client_with(&origin(raw).unwrap()).await.is_ok(),
                "{raw} client was not built"
            );
        }
    }
}
