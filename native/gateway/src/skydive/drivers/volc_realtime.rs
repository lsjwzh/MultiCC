use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

pub async fn probe(model: &str, app_id: &str, access_key: &str) -> Result<u64, &'static str> {
    if app_id.trim().is_empty() || access_key.trim().is_empty() {
        return Err("missing_key");
    }
    let url = std::env::var("MULTICC_SKYDIVE_VOLC_URL")
        .unwrap_or_else(|_| "wss://openspeech.bytedance.com/api/v3/realtime/dialogue".into());
    let mut request = url.into_client_request().map_err(|_| "upstream_error")?;
    request
        .headers_mut()
        .insert("X-Api-App-Key", app_id.parse().map_err(|_| "invalid_key")?);
    request.headers_mut().insert(
        "X-Api-Access-Key",
        access_key.parse().map_err(|_| "invalid_key")?,
    );
    request.headers_mut().insert(
        "X-Api-Resource-Id",
        model.parse().map_err(|_| "invalid_key")?,
    );
    let started = std::time::Instant::now();
    let _ = tokio::time::timeout(
        Duration::from_secs(4),
        tokio_tungstenite::connect_async(request),
    )
    .await
    .map_err(|_| "network_timeout")?
    .map_err(|_| "upstream_error")?;
    Ok(started.elapsed().as_millis() as u64)
}
