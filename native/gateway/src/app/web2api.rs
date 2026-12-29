//! Gemini Web2API 只通过本机常驻插件读取额度。Provider 的地址仅用于识别线路，
//! 不用它构造管理请求，也不把线路密钥传给插件。
use super::{plugins::discovery, App};
use multicc_core::provider_catalog_snapshot::provider_base_url;
use serde_json::{json, Value};
use std::time::Duration;
use url::Url;

pub(crate) const ID: &str = "gemini-web2api";

/// 仅保留比对所需的路由名或端口，不在会话中保存原始 URL。
#[derive(Clone, Debug)]
pub(crate) enum Endpoint {
    Service(String),
    Direct(u16),
}

impl Endpoint {
    pub(crate) fn of(provider: &Value) -> Option<Self> {
        if provider["appType"] != "codex" {
            return None;
        }
        let base = provider_base_url(provider);
        let url = Url::parse(base.trim()).ok()?;
        if !matches!(url.scheme(), "http" | "https")
            || !matches!(url.host_str()?, "127.0.0.1" | "localhost" | "[::1]")
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return None;
        }
        let path = url.path().trim_end_matches('/');
        let path = path.strip_suffix("/v1").unwrap_or(path);
        if path.is_empty() {
            return url.port().map(Self::Direct);
        }
        let name = path.strip_prefix("/services/")?;
        (!name.is_empty() && !name.contains('/')).then(|| Self::Service(name.to_owned()))
    }

    fn matches(&self, config: &Value) -> bool {
        match self {
            Self::Service(name) => name == config["forwardRoute"].as_str().unwrap_or(ID),
            Self::Direct(port) => {
                // 无插件配置时不凭常用端口猜测其他本机模型服务的身份。
                config.is_object()
                    && (u64::from(*port) == config["port"].as_u64().unwrap_or(8083)
                        || (config["forwardEnabled"] == true
                            && u64::from(*port) == config["forwardPort"].as_u64().unwrap_or(18083)))
            }
        }
    }

    /// 在供应商读取任务中执行，聊天收尾使用异步文件读取。
    pub(super) fn configured(&self, app: &App) -> bool {
        let config = std::fs::read(config_path(app)).unwrap_or_default();
        self.matches(&serde_json::from_slice(&config).unwrap_or_default())
    }

    async fn configured_async(&self, app: &App) -> bool {
        let config = tokio::fs::read(config_path(app)).await.unwrap_or_default();
        self.matches(&serde_json::from_slice(&config).unwrap_or_default())
    }

    pub(crate) async fn annotate_usage(&self, app: &App, usage: &mut Value) {
        if self.configured_async(app).await {
            mark_estimate(usage);
        }
    }

    /// 当本机 Web2API 线路返回模糊的上游断流/空帧/代理熔断错误时，实时查询常驻插件的
    /// 真实额度窗口（若因代理熔断导致实时查询失败，则回退读取尚未重置的缓存快照），
    /// 把「no content frame (raw 215 bytes)」或连带触发的「proxy_unavailable」还原成
    /// 准确的额度耗尽或代理熔断诊断，避免误报「自动重试次数已用尽」。
    pub(crate) async fn diagnose_failure(
        &self,
        app: &std::sync::Arc<App>,
        provider_id: &str,
        detail: &str,
        now_ms: f64,
    ) -> Option<FailureDiagnosis> {
        if !looks_like_ambiguous_upstream_failure(detail) || !self.configured_async(app).await {
            return None;
        }
        let live_dto = tokio::time::timeout(Duration::from_secs(5), quota(app))
            .await
            .ok()
            .and_then(Result::ok)
            .flatten();
        if let Some(dto) = live_dto.as_ref() {
            return diagnose_failure_with_quota(detail, Some(dto), now_ms, true);
        }
        let cached_dto = super::provider_balance::cached_web2api_quota(app, provider_id).await;
        diagnose_failure_with_quota(detail, cached_dto.as_ref(), now_ms, false)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FailureDiagnosis {
    pub detail: String,
    pub code: Option<String>,
    pub quota_dto: Option<Value>,
}

fn looks_like_ambiguous_upstream_failure(detail: &str) -> bool {
    let lower = detail.to_ascii_lowercase();
    [
        "no content frame",
        "无内容帧",
        "proxy_unavailable",
        "circuit-breaker cooldown",
        "stream disconnected before completion",
        "upstream http 429",
        "rate_limited",
        "502",
        "bad gateway",
    ]
    .iter()
    .any(|needle| lower.contains(needle) || detail.contains(needle))
}

fn format_reset_wait_zh(reset_ms: i64, now_ms: f64) -> Option<String> {
    let diff_ms = reset_ms as f64 - now_ms;
    if !diff_ms.is_finite() || diff_ms <= 0.0 {
        return None;
    }
    let total_secs = (diff_ms / 1000.0).ceil() as i64;
    if total_secs <= 0 {
        return None;
    }
    if total_secs < 60 {
        return Some(format!("约 {total_secs} 秒后重置"));
    }
    let total_mins = (total_secs + 59) / 60;
    if total_mins < 60 {
        return Some(format!("约 {total_mins} 分钟后重置"));
    }
    let total_hours = total_mins / 60;
    let rem_mins = total_mins % 60;
    if total_hours < 24 {
        return if rem_mins > 0 {
            Some(format!("约 {total_hours} 小时 {rem_mins} 分钟后重置"))
        } else {
            Some(format!("约 {total_hours} 小时后重置"))
        };
    }
    let days = total_hours / 24;
    let rem_hours = total_hours % 24;
    if rem_hours > 0 {
        Some(format!("约 {days} 天 {rem_hours} 小时后重置"))
    } else {
        Some(format!("约 {days} 天后重置"))
    }
}

fn format_percent(used: f64) -> String {
    let rounded = (used * 10.0).round() / 10.0;
    if (rounded - rounded.round()).abs() < 1e-6 {
        format!("{:.0}%", rounded)
    } else {
        format!("{rounded:.1}%")
    }
}

fn diagnose_failure_with_quota(
    detail: &str,
    quota_dto: Option<&Value>,
    now_ms: f64,
    is_live: bool,
) -> Option<FailureDiagnosis> {
    if let Some(dto) = quota_dto {
        if let Some(windows) = dto["windows"].as_array() {
            let exhausted = ["5h", "1wk"].into_iter().find_map(|key| {
                windows.iter().find(|w| {
                    let pct_exhausted = w["window"] == key
                        && w["usedPercent"]
                            .as_f64()
                            .is_some_and(|pct| pct >= 99.9);
                    if !pct_exhausted {
                        return false;
                    }
                    // 缓存快照仅在重置时间尚未到达时采信，避免把已恢复的历史快照误报成仍耗尽。
                    is_live
                        || w["resetMs"]
                            .as_i64()
                            .is_some_and(|reset_ms| reset_ms as f64 > now_ms)
                })
            });
            if let Some(win) = exhausted {
                let win_key = win["window"].as_str().unwrap_or("5h");
                let win_label = if win_key == "5h" {
                    "5 小时额度"
                } else {
                    "周额度"
                };
                let mut parts = vec!["100%".to_owned()];
                if let Some(wait) = win["resetMs"]
                    .as_i64()
                    .and_then(|reset| format_reset_wait_zh(reset, now_ms))
                {
                    parts.push(wait);
                }
                let other_key = if win_key == "5h" { "1wk" } else { "5h" };
                let other_label = if other_key == "1wk" {
                    "周额度"
                } else {
                    "5 小时额度"
                };
                let other_note = windows
                    .iter()
                    .find(|w| w["window"] == other_key)
                    .and_then(|w| w["usedPercent"].as_f64())
                    .map(|pct| format!("；{other_label}已用 {}", format_percent(pct)))
                    .unwrap_or_default();
                let message = format!(
                    "Gemini Web2API {win_label}已用尽（{}{other_note}）",
                    parts.join("，")
                );
                return Some(FailureDiagnosis {
                    detail: message,
                    code: Some("usage_limit_exceeded".to_owned()),
                    quota_dto: is_live.then(|| dto.clone()),
                });
            }
        }
    }
    let lower = detail.to_ascii_lowercase();
    if lower.contains("proxy_unavailable") || lower.contains("circuit-breaker cooldown") {
        return Some(FailureDiagnosis {
            detail: "Gemini Web2API 出口代理处于熔断冷却中（proxy_unavailable），请稍候等待自动恢复或在 Web2API 插件面板检查代理池".to_owned(),
            code: Some("proxy_unavailable".to_owned()),
            quota_dto: is_live.then(|| quota_dto.cloned()).flatten(),
        });
    }
    None
}

fn config_path(app: &App) -> std::path::PathBuf {
    discovery::user_base(app).join("plugins-data/gemini-web2api/config.json")
}

fn mark_estimate(usage: &mut Value) {
    // Codex 会给缺失的缓存字段补零。Web2API 按完整 prompt 估算，无法从总量
    // 推断新增或命中。若将来有实际缓存读写数据，沿用标准的互斥分项。
    if (usage["input_tokens"].is_number() || usage["output_tokens"].is_number())
        && ![
            "cache_read_input_tokens",
            "cached_input_tokens",
            "cache_creation_input_tokens",
        ]
        .iter()
        .any(|key| usage[*key].as_u64().unwrap_or(0) > 0)
    {
        usage["usageSource"] = json!(ID);
        usage["breakdownKnown"] = json!(false);
    }
}

pub(super) async fn quota(app: &App) -> Result<Option<Value>, String> {
    let reply = app
        .channels
        .request(
            ID,
            json!({"command":"quota","input":{}}),
            "run",
            Duration::from_secs(18),
        )
        .await
        .map_err(|(_, message)| message.to_owned())?;
    if reply["ok"] != true {
        return Err("请检查 Gemini Web2API 插件版本与账号额度状态".into());
    }
    dto(&reply["data"])
        .map(Some)
        .ok_or_else(|| "Gemini 未返回可用的额度窗口".into())
}

fn dto(data: &Value) -> Option<Value> {
    let buckets = data["buckets"].as_array()?;
    let mut windows = Vec::new();
    for (key, window) in [("5h", "5h"), ("weekly", "1wk")] {
        let Some(bucket) = buckets.iter().find(|b| b["window"] == key) else {
            continue;
        };
        let Some(used) = bucket["used_percent"]
            .as_f64()
            .filter(|n| (0.0..=100.0).contains(n))
        else {
            continue;
        };
        let reset = bucket["resets_at"]
            .as_i64()
            .filter(|n| *n > 0)
            .and_then(|n| n.checked_mul(1000));
        windows.push(json!({"window":window, "usedPercent":used, "resetMs":reset}));
    }
    let main = windows.first()?;
    let worst = windows
        .iter()
        .filter_map(|w| w["usedPercent"].as_f64())
        .fold(0.0, f64::max);
    Some(json!({
        "kind":"window","provider":ID,
        "rateLimitType":if main["window"] == "5h" { "five_hour" } else { "weekly" },
        "status":super::provider_balance_adapters::status(worst),
        "utilization":main["usedPercent"].as_f64()?/100.0,
        "resetsAt":main["resetMs"].as_i64().map(|ms| ms/1000),
        "windows":windows, "fetchedAt":data["fetchedAt"].as_i64()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use multicc_core::{js, limit_cache_recorder, quota_bar_view};

    #[test]
    fn only_the_local_web2api_service_and_its_configured_ports_match() {
        let config = json!({"port":8083,"forwardPort":18083,"forwardEnabled":true});
        let matches = |base: &str, cfg: &Value| {
            let provider = json!({
                "appType":"codex","name":"Web2API","id":"opaque",
                "settingsConfig":{"config":format!("base_url = \"{base}\"")}
            });
            Endpoint::of(&provider).is_some_and(|endpoint| endpoint.matches(cfg))
        };
        assert!(matches(
            "http://127.0.0.1:3000/services/gemini-web2api/v1/",
            &config
        ));
        assert!(matches("http://localhost:8083/v1", &config));
        assert!(matches("http://127.0.0.1:18083/v1", &config));
        assert!(matches(
            "http://127.0.0.1:3000/services/my-route/v1",
            &json!({"forwardRoute":"my-route"})
        ));
        assert!(!matches("http://127.0.0.1:8083/v1", &Value::Null));
        assert!(!matches(
            "http://127.0.0.1:18083/v1",
            &json!({"forwardEnabled":false})
        ));
        for base in [
            "https://example.org/services/gemini-web2api/v1",
            "http://localhost.example.org:8083/v1",
            "http://127.0.0.1:12345/v1",
            "http://localhost:8083/codex-proxy/gemini-web2api",
            "http://localhost:3000/services/gemini-web2api-test/v1",
            "http://localhost:3000/services/gemini-web2api/other/v1",
        ] {
            assert!(!matches(base, &config), "{base}");
        }
    }

    #[test]
    fn web2api_windows_render_the_same_remaining_percentages_in_live_and_cached_bars() {
        let now = 1_800_000_000_000_i64;
        let data = json!({"fetchedAt":now,"buckets":[
            {"window":"weekly","used_percent":85,"resets_at":1_800_200_000},
            {"window":"overage_credits","remaining":12},
            {"window":"5h","used_percent":25,"resets_at":1_800_001_000}
        ]});
        let dto = dto(&data).unwrap();
        assert_eq!(dto["status"], "allowed_warning");
        assert_eq!(dto["windows"][0]["resetMs"], 1_800_001_000_000_i64);
        assert_eq!(dto["windows"].as_array().unwrap().len(), 2);
        let live = quota_bar_view::provider_balance(
            &ID.into(),
            &js::from_serde(&dto),
            &(now as f64).into(),
            now as f64,
        );
        let mut args = json!({"now":now,"dto":dto,"bar":js::to_serde(&live)});
        args["stage"] = js::to_serde(&limit_cache_recorder::request(
            "dtoPrepare",
            &js::from_serde(&args),
        ));
        let entry = limit_cache_recorder::request("dtoFinish", &js::from_serde(&args));
        assert_eq!(js::to_serde(&entry)["summary"]["provider"], ID);
        let cached = quota_bar_view::provider_limit(&entry, now as f64);
        for bar in [live, cached] {
            let bar = js::to_serde(&bar);
            let text = bar["text"].as_str().unwrap();
            assert!(
                text.contains("5h 75%") && text.contains("1wk 15%"),
                "{text}"
            );
            assert!(text.contains("{cd:1800001000000|5h}"));
            assert!(text.contains("{cd:1800200000000|1wk}"));
        }
    }

    #[test]
    fn web2api_never_invents_windows_or_cache_hits() {
        assert!(dto(&json!({"buckets":[{"window":"5h","used_percent":null},{"window":"overage_credits","remaining":0}]})).is_none());
        let weekly = dto(&json!({"buckets":[{"window":"weekly","used_percent":100}]})).unwrap();
        assert_eq!(weekly["rateLimitType"], "weekly");
        assert_eq!(weekly["status"], "rejected");
        let mut usage =
            json!({"input_tokens":103_000,"output_tokens":500,"cache_read_input_tokens":0});
        mark_estimate(&mut usage);
        assert_eq!(usage["input_tokens"], 103_000);
        assert_eq!(usage["breakdownKnown"], false);
        assert_eq!(usage["usageSource"], ID);
        for key in [
            "cached_input_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
        ] {
            let mut reported = json!({"input_tokens":400,"output_tokens":50,key:9300});
            let before = reported.clone();
            mark_estimate(&mut reported);
            assert_eq!(reported, before);
        }
    }

    #[test]
    fn diagnose_failure_turns_opaque_empty_frame_into_quota_exhausted_notice() {
        let now_ms = 1_798_520_872_000.0;
        let exhausted_dto = dto(&json!({
            "fetchedAt": 1_798_520_872_000_i64,
            "buckets": [
                {"window": "5h", "used_percent": 100.0, "resets_at": 1_798_529_102_i64},
                {"window": "weekly", "used_percent": 33.37, "resets_at": 1_798_802_702_i64}
            ]
        }))
        .unwrap();

        let diag = diagnose_failure_with_quota(
            "stream disconnected before completion: upstream returned no content frame (raw 215 bytes)",
            Some(&exhausted_dto),
            now_ms,
            true,
        )
        .expect("should diagnose 5h quota exhaustion");
        assert_eq!(diag.code.as_deref(), Some("usage_limit_exceeded"));
        assert!(diag.quota_dto.is_some());
        assert!(
            diag.detail.contains("Gemini Web2API 5 小时额度已用尽")
                && diag.detail.contains("约 2 小时 18 分钟后重置")
                && diag.detail.contains("周额度已用 33.4%"),
            "{}",
            diag.detail
        );

        // Second-turn proxy circuit-breaker while cached 5h window has not yet reset
        // still surfaces the true quota exhaustion cause without re-recording stale cache.
        let cached_diag = diagnose_failure_with_quota(
            "stream disconnected before completion: proxy_unavailable: all configured proxies are disabled or in circuit-breaker cooldown",
            Some(&exhausted_dto),
            now_ms,
            false,
        )
        .expect("should reuse unexpired cached quota during proxy cooldown");
        assert_eq!(cached_diag.code.as_deref(), Some("usage_limit_exceeded"));
        assert!(cached_diag.quota_dto.is_none());
        assert!(
            cached_diag.detail.contains("Gemini Web2API 5 小时额度已用尽"),
            "{}",
            cached_diag.detail
        );

        // Expired cached quota is ignored so proxy_unavailable reports proxy cooldown instead.
        let after_reset_ms = 1_798_529_200_000.0;
        let expired_cached = diagnose_failure_with_quota(
            "proxy_unavailable: all configured proxies are disabled or in circuit-breaker cooldown",
            Some(&exhausted_dto),
            after_reset_ms,
            false,
        )
        .expect("should fall back to proxy cooldown after reset time passed");
        assert_eq!(expired_cached.code.as_deref(), Some("proxy_unavailable"));
        assert!(
            expired_cached.detail.contains("出口代理处于熔断冷却中"),
            "{}",
            expired_cached.detail
        );

        // When quota is healthy, an opaque empty frame is not misattributed to quota.
        let healthy_dto = dto(&json!({
            "fetchedAt": 1_798_520_872_000_i64,
            "buckets": [
                {"window": "5h", "used_percent": 42.0, "resets_at": 1_798_529_102_i64},
                {"window": "weekly", "used_percent": 20.0, "resets_at": 1_798_802_702_i64}
            ]
        }))
        .unwrap();
        assert!(diagnose_failure_with_quota(
            "stream disconnected before completion: upstream returned no content frame (raw 215 bytes)",
            Some(&healthy_dto),
            now_ms,
            true,
        )
        .is_none());

        // Healthy quota + proxy circuit-breaker still produces an explicit proxy cooldown hint.
        let proxy_diag = diagnose_failure_with_quota(
            "proxy_unavailable: all configured proxies are disabled or in circuit-breaker cooldown",
            Some(&healthy_dto),
            now_ms,
            true,
        )
        .expect("should diagnose proxy cooldown");
        assert_eq!(proxy_diag.code.as_deref(), Some("proxy_unavailable"));
        assert!(
            proxy_diag.detail.contains("出口代理处于熔断冷却中"),
            "{}",
            proxy_diag.detail
        );
    }
}
