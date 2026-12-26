use super::*;

// ---------------------------------------------------------------------------
// Category selection.
// ---------------------------------------------------------------------------

pub(super) fn code_family(code: &JsString) -> Option<&'static str> {
    for (codes, category) in [
        (&AUTH_CODES[..], "authentication_permission"),
        (&BILLING_CODES[..], "billing_quota"),
        (&RATE_CODES[..], "rate_limit"),
        (&PROVIDER_TRANSIENT_CODES[..], "provider_transient"),
        (&CONTEXT_CODES[..], "context_token_limit"),
        (&TOOL_CODES[..], "tool_protocol"),
        (&CONFIG_CODES[..], "adapter_configuration"),
        (&NETWORK_CODES[..], "network"),
        (&TIMEOUT_CODES[..], "timeout"),
    ] {
        if code_in(codes, code) {
            return Some(category);
        }
    }
    None
}

pub(super) fn status_number(status: &Option<JsValue>) -> Option<f64> {
    match status {
        Some(JsValue::Number(number)) => Some(*number),
        _ => None,
    }
}

pub(super) fn status_eq(status: &Option<JsValue>, value: f64) -> bool {
    status_number(status).is_some_and(|number| number == value)
}

pub(super) fn status_in(status: &Option<JsValue>, values: &[f64]) -> bool {
    status_number(status).is_some_and(|number| values.contains(&number))
}

pub(super) fn structured_category(
    status: &Option<JsValue>,
    code: &JsString,
    raw_category: &JsValue,
) -> Option<&'static str> {
    if let JsValue::String(text) = raw_category {
        if let Some(found) = CATEGORIES.iter().find(|category| text == **category) {
            return Some(found);
        }
    }
    if crate::provider_error::LOCAL_CANCELLATION_CODES
        .iter()
        .any(|entry| code == *entry)
    {
        return Some("cancel_shutdown");
    }
    if SDK_STARTUP_FAILURE_LABELS
        .iter()
        .any(|(name, _)| code == *name)
    {
        return Some("adapter_configuration");
    }
    if let Some(category) = code_family(code) {
        return Some(category);
    }
    if status_eq(status, 401.0) || status_eq(status, 403.0) {
        return Some("authentication_permission");
    }
    if status_eq(status, 402.0) {
        return Some("billing_quota");
    }
    if status_eq(status, 429.0) {
        return Some("rate_limit");
    }
    if status_in(status, &[500.0, 502.0, 503.0, 504.0, 529.0]) {
        return Some("provider_transient");
    }
    if status_in(status, &[400.0, 404.0, 409.0, 422.0]) {
        return Some("invalid_request_model");
    }
    None
}

pub(super) fn text_fallback_category(message: &JsValue) -> &'static str {
    let text = string_or_empty(&Some(message.clone())).to_lowercase();
    static MODEL: OnceLock<Vec<Regex>> = OnceLock::new();
    static QUOTA: OnceLock<Vec<Regex>> = OnceLock::new();
    static AUTH: OnceLock<Regex> = OnceLock::new();
    static RATE: OnceLock<Regex> = OnceLock::new();
    static CONTEXT: OnceLock<Regex> = OnceLock::new();
    static TOOL: OnceLock<Regex> = OnceLock::new();
    static CANCEL: OnceLock<Regex> = OnceLock::new();
    static INVALID_SESSION: OnceLock<Regex> = OnceLock::new();
    static NO_SESSION: OnceLock<Regex> = OnceLock::new();
    static AGY_NO_CONVERSATION: OnceLock<Regex> = OnceLock::new();
    static CODEX_NO_ROLLOUT: OnceLock<Regex> = OnceLock::new();
    static SESSION_BUSY: OnceLock<Regex> = OnceLock::new();
    static CONFIG: OnceLock<Regex> = OnceLock::new();
    static TIMEOUT: OnceLock<Regex> = OnceLock::new();
    static NETWORK: OnceLock<Regex> = OnceLock::new();
    static TRANSIENT: OnceLock<Regex> = OnceLock::new();
    static INVALID: OnceLock<Regex> = OnceLock::new();
    let view = to_unit_view(&text);
    if any_match(compiled(&MODEL, &MODEL_ENTITLEMENT, false), &text)
        || any_match(compiled(&QUOTA, &QUOTA_EXHAUSTION, false), &text)
    {
        return "billing_quota";
    }
    let test = |cell: &'static OnceLock<Regex>, source: &str| {
        cell.get_or_init(|| compile(source, false)).is_match(&view)
    };
    if test(&AUTH, TEXT_FALLBACK_AUTH_SOURCE) {
        return "authentication_permission";
    }
    if test(&RATE, TEXT_FALLBACK_RATE_SOURCE) {
        return "rate_limit";
    }
    if test(&CONTEXT, TEXT_FALLBACK_CONTEXT_SOURCE) {
        return "context_token_limit";
    }
    if test(&TOOL, TEXT_FALLBACK_TOOL_SOURCE) {
        return "tool_protocol";
    }
    if test(&CANCEL, TEXT_FALLBACK_CANCEL_SOURCE) {
        return "cancel_shutdown";
    }
    if test(&INVALID_SESSION, TEXT_FALLBACK_INVALID_SESSION_SOURCE)
        || test(&NO_SESSION, TEXT_FALLBACK_NO_SESSION_SOURCE)
        || test(
            &AGY_NO_CONVERSATION,
            TEXT_FALLBACK_AGY_NO_CONVERSATION_SOURCE,
        )
        || test(&CODEX_NO_ROLLOUT, TEXT_FALLBACK_CODEX_NO_ROLLOUT_SOURCE)
        || test(&SESSION_BUSY, TEXT_FALLBACK_SESSION_BUSY_SOURCE)
        || test(&CONFIG, TEXT_FALLBACK_CONFIG_SOURCE)
    {
        return "adapter_configuration";
    }
    if test(&TIMEOUT, TEXT_FALLBACK_TIMEOUT_SOURCE) {
        return "timeout";
    }
    if test(&NETWORK, TEXT_FALLBACK_NETWORK_SOURCE) {
        return "network";
    }
    if test(&TRANSIENT, TEXT_FALLBACK_TRANSIENT_SOURCE) {
        return "provider_transient";
    }
    if test(&INVALID, TEXT_FALLBACK_INVALID_SOURCE) {
        return "invalid_request_model";
    }
    "unknown"
}

pub(super) fn agy_unspecified_not_found(message: &JsValue) -> bool {
    let text = string_or_empty(&Some(message.clone()))
        .to_string_lossy()
        .to_ascii_lowercase();
    text.lines().any(|line| {
        let Some((_, suffix)) = line.split_once("not_found (code 404)") else {
            return false;
        };
        matches!(
            suffix.trim().trim_end_matches('.'),
            "" | ": requested entity was not found"
        )
    })
}

pub(super) fn model_entitlement_text(message: &JsValue) -> bool {
    let text = string_or_empty(&Some(message.clone())).to_lowercase();
    static COMPILED: OnceLock<Vec<Regex>> = OnceLock::new();
    any_match(compiled(&COMPILED, &MODEL_ENTITLEMENT, false), &text)
}

// ---------------------------------------------------------------------------
// User action and route identity.
// ---------------------------------------------------------------------------

pub(super) fn user_action(
    category: &str,
    code: &str,
    retry_after_ms: Option<f64>,
    rejection: &JsValue,
) -> String {
    if category == "billing_quota" && truthy_value(rejection) {
        let kind = get(rejection, "kind");
        let scope = get(rejection, "scope");
        if strict_string(&kind, "entitlement") {
            return "当前账号的套餐不包含这个模型（需开通 usage credits / extra usage）：请换一个模型，或换用有该模型权限的账号".to_string();
        }
        if strict_string(&kind, "window") && strict_string(&scope, "model") {
            return "该账号这个模型的额度窗口已满：可以先换其他模型继续，或等待重置".to_string();
        }
        if strict_string(&kind, "billing") {
            return "充值、调整花费上限或换用其他线路".to_string();
        }
    }
    match category {
        "authentication_permission" => {
            "重新登录、更新 API 凭据或补足权限后重试（官方账号可在「模型线路」面板点「重新登录」）"
        }
        "billing_quota" => {
            if retry_after_ms.is_some() {
                "等待额度重置后重试"
            } else {
                "检查账单、额度或用量上限"
            }
        }
        "rate_limit" => "等待服务端限流窗口结束",
        "context_token_limit" => "压缩或裁剪上下文，或开启新会话",
        "invalid_request_model" => "修正请求参数、模型名称或 Provider 配置",
        "tool_protocol" => "修正工具参数或协议结构",
        "adapter_configuration" => {
            // `spawn <path> ENOENT` is not a config typo: the lane's executable
            // (or its sibling helper, e.g. multicc-gateway next to the Rust addon)
            // is gone from disk. Tell the user to rebuild instead of sending them
            // hunting through CLI/Provider settings.
            if code == crate::mutagen_runtime::AGY_WORKSPACE_SYNC_ERROR {
                "按错误详情检查借道工作区同步状态后重试"
            } else if code == "enoent" || code == "spawn_enoent" {
                "启动的本地可执行文件不存在（spawn ENOENT）：请确认对应 CLI 已安装且路径正确；源码部署时在仓库根目录重新执行 ./multicc start 自动重建 Rust 前门与原生模块"
            } else {
                "检查 CLI、Provider 和适配器配置"
            }
        }
        "cancel_shutdown" => "无需操作；如有需要可重新发起",
        "provider_transient" | "network" | "timeout" => "可稍后手动继续，或切换到其他模型线路",
        _ => "检查错误详情后决定是否手动重试",
    }
    .to_string()
}

pub(super) fn route_identity_text(
    value: &Option<JsValue>,
    fallback: Option<JsString>,
    max_length: usize,
) -> Option<JsString> {
    let text = match value {
        None | Some(JsValue::Null) | Some(JsValue::Undefined) => JsString::new(),
        Some(item) => js_to_string(item).trim(),
    };
    if !text.is_empty() {
        Some(text.truncate_units(max_length))
    } else {
        fallback
    }
}

pub(super) fn route_identity_number(value: &Option<JsValue>) -> Option<f64> {
    let number = js_to_number(value.as_ref()?);
    if number.is_finite()
        && number.fract() == 0.0
        && number.abs() <= 9_007_199_254_740_991.0
        && number > 0.0
    {
        Some(number)
    } else {
        None
    }
}
