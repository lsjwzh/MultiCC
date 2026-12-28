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

    pub(crate) async fn annotate_usage(&self, app: &App, usage: &mut Value) {
        let config = tokio::fs::read(config_path(app)).await.unwrap_or_default();
        if self.matches(&serde_json::from_slice(&config).unwrap_or_default()) {
            mark_estimate(usage);
        }
    }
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
}
