//! How a line is paid for, and the money a reading reports. Facts only: nothing
//! here ranks lines. The Aux table prints them and the scorer reads them.
use super::*;

/// How using a line is charged.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Billing {
    /// A plan paid per period. What is left is window quota (5h / weekly /
    /// monthly), not money, and unused quota does not carry over.
    Subscription,
    /// Charged per token, out of a prepaid balance or against a postpaid key.
    PayAsYouGo,
    /// Nothing on record says which of the two it is.
    #[default]
    Unknown,
}

impl Billing {
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "subscription" | "plan" => Some(Self::Subscription),
            "pay_as_you_go" | "pay-as-you-go" | "balance" | "metered" => Some(Self::PayAsYouGo),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Subscription => "subscription",
            Self::PayAsYouGo => "pay_as_you_go",
            Self::Unknown => "unknown",
        }
    }

    pub fn zh_label(self) -> &'static str {
        match self {
            Self::Subscription => "套餐",
            Self::PayAsYouGo => "按量",
            Self::Unknown => "未知",
        }
    }
}

/// Money left on a line charged per token.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Balance {
    pub amount: f64,
    #[serde(default)]
    pub currency: String,
}

impl Balance {
    /// `¥12.21`, `$3.50`, or `12.21 EUR` for a currency without a symbol here.
    pub fn display(&self) -> String {
        let symbol = match self.currency.trim().to_ascii_uppercase().as_str() {
            "CNY" | "RMB" => "¥",
            "USD" => "$",
            "EUR" => "€",
            "GBP" => "£",
            "JPY" => "¥",
            "" => "",
            other => return format!("{} {other}", amount_text(self.amount)),
        };
        format!("{symbol}{}", amount_text(self.amount))
    }
}

fn amount_text(amount: f64) -> String {
    if !amount.is_finite() {
        return "0".to_string();
    }
    let amount = amount.abs();
    if amount < 1.0 {
        format!("{amount:.4}")
    } else if amount < 100.0 {
        format!("{amount:.2}")
    } else {
        format!("{amount:.0}")
    }
}

/// The money a balance reading reports: `available` is the amount when it is a
/// number; some adapters write a boolean there and put the amount in `total`.
pub(super) fn summary_balance(summary: &serde_json::Map<String, Value>) -> Option<Balance> {
    let currency = summary
        .get("currency")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    let number = |key: &str| {
        summary
            .get(key)
            .and_then(Value::as_f64)
            .filter(|n| n.is_finite() && *n >= 0.0)
    };
    let balance = |amount: f64| Some(Balance { amount, currency });
    match summary.get("available") {
        Some(Value::Number(_)) => number("available").and_then(balance),
        Some(Value::Bool(true)) => number("total").and_then(balance),
        _ => None,
    }
}

/// What the quota reading alone says about billing.
fn reading_billing(limit_entry: Option<&Value>) -> Option<Billing> {
    let summary = limit_entry?.get("summary")?;
    if let Some(stated) = summary
        .get("billing")
        .and_then(Value::as_str)
        .and_then(Billing::parse)
    {
        return Some(stated);
    }
    match summary.get("kind").and_then(Value::as_str) {
        Some("balance") => Some(Billing::PayAsYouGo),
        // An availability park records a failure, not a reading: it says nothing.
        Some("availability") | None => None,
        Some(_) => {
            let windows = |key: &str| {
                summary
                    .get(key)
                    .and_then(Value::as_array)
                    .is_some_and(|rows| !rows.is_empty())
            };
            (windows("windows") || windows("groups"))
                .then_some(Billing::Subscription)
                .or_else(|| {
                    summary
                        .get("usedPercentage")
                        .and_then(Value::as_f64)
                        .is_some_and(|n| n.is_finite())
                        .then_some(Billing::Subscription)
                })
        }
    }
}

/// What a line's own id says about billing. `None` only when the id is not a
/// native line at all: a native line whose plan cannot be known from its id
/// (Pi runs whatever its own configuration names; an OpenCode provider the user
/// installed) answers `Unknown`, so the pool's "official" flag does not turn it
/// into a plan.
fn line_billing(provider_id: &str) -> Option<Billing> {
    use crate::provider_registry::NativeProviderLine;
    match NativeProviderLine::parse(provider_id)? {
        // Zen sells prepaid tokens; Go is the plan with rolling / weekly /
        // monthly caps.
        NativeProviderLine::OpenCode(id) => match id {
            "opencode" => Some(Billing::PayAsYouGo),
            "opencodego" | "opencode-go" => Some(Billing::Subscription),
            _ => Some(Billing::Unknown),
        },
        NativeProviderLine::Vendor("pi") => Some(Billing::Unknown),
        NativeProviderLine::Vendor(_) => Some(Billing::Subscription),
    }
}

/// A direct API endpoint identifies the billing source even before the
/// balance adapter returns. A relay offering the same model may charge differently.
pub fn provider_billing_hint(provider: &Value) -> Option<Billing> {
    let base = crate::provider_catalog_snapshot::provider_base_url(provider);
    match crate::provider_balance_target::strategy_for_base_url(&base) {
        Some("deepseek-balance") => Some(Billing::PayAsYouGo),
        _ => None,
    }
}

pub(super) fn candidate_billing(c: &SmartCandidateInput) -> Billing {
    if let Some(billing) = reading_billing(c.limit_entry.as_ref()) {
        return billing;
    }
    // The native picker also exposes models charged outside the plan.
    if !c.auto_model {
        if let (Some(crate::provider_registry::NativeProviderLine::Vendor(lane)), Some(model)) = (
            crate::provider_registry::NativeProviderLine::parse(&c.provider_id),
            c.model.as_deref(),
        ) {
            if lane == c.cli && crate::lane_models::billed_separately(lane, model.trim()) {
                return Billing::PayAsYouGo;
            }
        }
    }
    c.billing_hint
        .unwrap_or_else(|| billing_of(&c.cli, &c.provider_id, c.is_official, None))
}

/// How a line is charged, most reliable source first: what its quota reading
/// says, then what its id names (a Zen line is pay-as-you-go even though the
/// pool flags every native line as official), then the official flag.
pub fn billing_of(
    cli: &str,
    provider_id: &str,
    is_official: bool,
    limit_entry: Option<&Value>,
) -> Billing {
    reading_billing(limit_entry)
        .or_else(|| line_billing(provider_id))
        .or_else(|| {
            (matches!(cli, "agy" | "agy_account_only") || is_official)
                .then_some(Billing::Subscription)
        })
        .unwrap_or(Billing::Unknown)
}

/// `billing_of` without the line's id: all a reading and the official flag say.
pub(super) fn billing_without_id(
    is_agy: bool,
    is_official: bool,
    limit_entry: Option<&Value>,
) -> Billing {
    reading_billing(limit_entry)
        .or_else(|| (is_agy || is_official).then_some(Billing::Subscription))
        .unwrap_or(Billing::Unknown)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(summary: Value) -> Value {
        json!({ "fetchedAt": 1.0, "status": "ok", "summary": summary })
    }

    #[test]
    fn balance_display_uses_the_currency_symbol() {
        assert_eq!(
            Balance {
                amount: 12.21,
                currency: "CNY".into()
            }
            .display(),
            "¥12.21"
        );
        assert_eq!(
            Balance {
                amount: 1234.5,
                currency: "usd".into()
            }
            .display(),
            "$1234"
        );
        assert_eq!(
            Balance {
                amount: 0.0032,
                currency: "".into()
            }
            .display(),
            "0.0032"
        );
        assert_eq!(
            Balance {
                amount: 3.5,
                currency: "EUR".into()
            }
            .display(),
            "€3.50"
        );
        assert_eq!(
            Balance {
                amount: 3.5,
                currency: "HKD".into()
            }
            .display(),
            "3.50 HKD"
        );
    }

    #[test]
    fn balance_reading_accepts_both_shapes_of_available() {
        let numeric = json!({"available": 4.5, "total": 20.0, "currency": "USD"});
        let boolean = json!({"available": true, "total": 12.21, "currency": "CNY"});
        assert_eq!(
            summary_balance(numeric.as_object().unwrap()),
            Some(Balance {
                amount: 4.5,
                currency: "USD".into()
            })
        );
        assert_eq!(
            summary_balance(boolean.as_object().unwrap()),
            Some(Balance {
                amount: 12.21,
                currency: "CNY".into()
            })
        );
        let empty = json!({"available": false, "total": null});
        assert_eq!(summary_balance(empty.as_object().unwrap()), None);
        let negative = json!({"available": -3.0});
        assert_eq!(summary_balance(negative.as_object().unwrap()), None);
    }

    #[test]
    fn billing_reads_the_reading_before_the_line() {
        let balance =
            entry(json!({"kind":"balance","provider":"deepseek","available":true,"total":12.21}));
        assert_eq!(
            billing_of("claude", "api-1", false, Some(&balance)),
            Billing::PayAsYouGo
        );
        // A reading outranks the `is_official` flag.
        assert_eq!(
            billing_of("claude", "api-1", true, Some(&balance)),
            Billing::PayAsYouGo
        );

        let windows = entry(
            json!({"kind":"window","provider":"glm","windows":[{"window":"5h","usedPercent":6}]}),
        );
        assert_eq!(
            billing_of("claude", "api-2", false, Some(&windows)),
            Billing::Subscription
        );
        let stated = entry(json!({"kind":"zhipu","billing":"pay_as_you_go"}));
        assert_eq!(
            billing_of("claude", "api-3", false, Some(&stated)),
            Billing::PayAsYouGo
        );

        // A park is a failure record, not a reading.
        let park = entry(json!({"kind":"availability","status":"rejected","blockedUntilMs":5.0}));
        assert_eq!(
            billing_of("claude", "api-4", false, Some(&park)),
            Billing::Unknown
        );
    }

    #[test]
    fn billing_falls_back_to_what_the_line_is() {
        assert_eq!(
            billing_of("claude", "official-1", true, None),
            Billing::Subscription
        );
        assert_eq!(
            billing_of("agy", "agy-native:agy", false, None),
            Billing::Subscription
        );
        assert_eq!(
            billing_of("opencode", "opencode-native:opencode-go", true, None),
            Billing::Subscription
        );
        assert_eq!(
            billing_of("opencode", "opencode-native:opencode", true, None),
            Billing::PayAsYouGo
        );
        // The pool flags every native line official; the id still tells Zen from Go.
        assert_eq!(
            billing_of("commandcode", "commandcode-native:commandcode", false, None),
            Billing::Subscription
        );
        // The pool flags every native line official; that alone makes no plan.
        assert_eq!(
            billing_of("pi", "pi-native:pi", true, None),
            Billing::Unknown
        );
        assert_eq!(
            billing_of("opencode", "opencode-native:my-provider", true, None),
            Billing::Unknown
        );
        assert_eq!(
            billing_of("claude", "2e7e5d6b-api", false, None),
            Billing::Unknown
        );
    }
}
