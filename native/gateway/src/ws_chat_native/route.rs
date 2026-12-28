use multicc_core::{
    auth_runtime,
    js::{JsString, JsValue as V},
    provider_attempt_identity, quota_guard,
};

use super::{optional_text, property, provider::Provider};

pub(super) struct Route {
    pub scope: V,
    pub model: V,
    pub provider_name: V,
    pub local_endpoint: Option<crate::app::web2api::Endpoint>,
    /// 本轮智能判定出的任务档位（非智能路由时为 `None`）。落进
    /// `autoProviderLastRoute.tier` 后，下一轮的极短延续指令靠它继承会话难度。
    pub smart_tier: Option<String>,
    /// 本轮实际跑的推理强度。落进 `autoProviderLastRoute.effort`，下一轮升档时
    /// 据此判断「严格更强」（agy 的强度在型号名里，这里为空）。
    pub effort: Option<String>,
    protocol: &'static str,
}

impl Route {
    /// 线上帧里的模型字段：codex 的「没显式选模型」用 `_default_` 哨兵占位，两端
    /// 都按哨兵丢弃（Web 的 visibleProviderModel / App 的 ModelAttribution）。
    fn wire_model(&self) -> V {
        if self.protocol == "openai_responses" && self.model.is_nullish() {
            V::from("_default_")
        } else {
            self.model.clone()
        }
    }

    /// init 帧里的 `providerRoute` 快照。身份字段（`scope`）之外**必须**带上本轮
    /// 真正在跑的线路名与模型：两端读的都是这一份，缺了就各自回落到别处 ——
    /// Web 回落到 `autoProvider.model`（上一轮定稿的模型），App 回落到拿
    /// providerId 当线路名显示。切线后刷新/重连就会拼出「新线路 + 旧模型」这种
    /// 从未存在过的组合（2026-12-14：Claude 账号 + glm-5.4）。
    pub fn init_snapshot(&self) -> V {
        let mut snapshot = self.scope.clone();
        quota_guard::set(&mut snapshot, "providerName", self.provider_name.clone());
        quota_guard::set(&mut snapshot, "model", self.wire_model());
        snapshot
    }

    pub fn model_attribution(&self) -> V {
        let model = if self.protocol == "openai_responses" && self.model.is_nullish() {
            V::Undefined
        } else {
            self.model.clone()
        };
        V::object(vec![
            ("cli", property(&self.scope, "cli")),
            ("providerId", property(&self.scope, "providerId")),
            ("providerName", self.provider_name.clone()),
            ("model", model),
        ])
    }

    pub fn new_attempt(
        epoch: &str,
        turn: &str,
        attempt: &str,
        generation: u64,
        attempt_no: u32,
        record: &V,
        provider: Option<&Provider>,
    ) -> Self {
        let cli = super::store::cli(record);
        let (protocol, native_id, native_name): (&'static str, String, String) =
            if super::store::is_codex(record) {
                (
                    "openai_responses",
                    super::codex::DEFAULT_PROVIDER_ID.to_owned(),
                    super::codex::DEFAULT_PROVIDER_NAME.to_owned(),
                )
            } else if super::store::is_claude(record) {
                (
                    "anthropic",
                    "claude-official".to_owned(),
                    "Claude".to_owned(),
                )
            } else {
                let canonical = multicc_core::cli_capability::name_of(&cli);
                let protocol = multicc_core::cli_capability::capability_of(&canonical).protocol;
                let display = super::store::display_name(&canonical);
                (protocol, format!("{canonical}-native:{canonical}"), display)
            };
        let (provider_id, provider_name, model, revision) = match provider {
            Some(provider) => (
                provider.id.as_str(),
                provider.name.as_str(),
                provider.model.clone(),
                provider.revision.clone(),
            ),
            None => {
                let model = optional_text(record, "model");
                let revision = provider_attempt_identity::provider_revision(
                    &JsString::from_rust_str(&format!(
                        "{cli}:{protocol}:{native_id}:{}",
                        model.as_deref().unwrap_or_default(),
                    )),
                );
                (native_id.as_str(), native_name.as_str(), model, revision)
            }
        };
        let scope = V::object(vec![
            ("providerRouteProtocolVersion", V::Number(1.0)),
            ("providerRouteScope", V::from("attempt")),
            ("cli", V::from(cli)),
            ("runtimeEpoch", V::from(epoch)),
            ("turnId", V::from(turn)),
            ("decisionId", V::from(turn)),
            ("routeAttemptId", V::from(attempt)),
            ("routeGeneration", V::Number(generation as f64)),
            ("attemptNo", V::Number(attempt_no.max(1) as f64)),
            ("providerId", V::from(provider_id)),
            ("providerRevision", V::from(revision)),
        ]);
        Self {
            scope,
            model: model.map_or(V::Null, V::from),
            provider_name: V::from(provider_name),
            local_endpoint: provider.and_then(Provider::local_endpoint),
            smart_tier: provider.and_then(|p| p.smart_route.as_ref()?.tier.clone()),
            effort: provider.and_then(|p| p.effort()).map(ToOwned::to_owned),
            protocol,
        }
    }

    pub fn tag(&self, mut frame: V) -> V {
        if let V::Object(fields) = &self.scope {
            for (key, value) in fields {
                quota_guard::set(&mut frame, &key.as_str_lossy(), value.clone());
            }
        }
        frame
    }

    pub fn event(&self, session: &str, phase: &str, fence: &str) -> V {
        let field = |name| property(&self.scope, name);
        let model = self.wire_model();
        V::object(vec![
            ("type", V::from("provider_route_event")),
            ("version", V::Number(1.0)),
            ("providerRouteScope", field("providerRouteScope")),
            ("runtimeEpoch", field("runtimeEpoch")),
            ("routePhase", V::from(phase)),
            ("sessionId", V::from(session)),
            ("turnId", field("turnId")),
            ("cli", field("cli")),
            ("decisionId", field("decisionId")),
            ("routeAttemptId", field("routeAttemptId")),
            ("routeGeneration", field("routeGeneration")),
            ("attemptNo", field("attemptNo")),
            ("providerId", field("providerId")),
            ("providerName", self.provider_name.clone()),
            ("protocol", V::from(self.protocol)),
            ("model", model),
            ("providerRevision", field("providerRevision")),
            ("replayFence", V::from(fence)),
            ("safeToReplay", V::Bool(fence == "none")),
            ("ts", V::Number(auth_runtime::now_ms())),
        ])
    }
}
