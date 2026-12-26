use super::*;

// ── candidate ──────────────────────────────────────────────────────────────

pub(super) struct CandidateOutcome {
    pub(super) ok: bool,
    pub(super) value: Value,
    pub(super) trust_domain: Option<&'static str>,
    pub(super) protocol: Option<String>,
}

pub(super) struct Pending {
    pub(super) index: usize,
    pub(super) descriptor: Value,
}

#[derive(Clone)]
pub(super) struct Catalog {
    pub(super) app_type: Value,
    pub(super) lane: String,
    pub(super) providers: Vec<Value>,
    pub(super) by_id: HashMap<String, usize>,
}

pub(super) struct Flags {
    pub(super) usable: bool,
    pub(super) has_provider_supports_cli: bool,
    pub(super) has_model_valid_for_provider: bool,
}

pub(super) fn flags_from(value: Option<&Value>) -> Flags {
    Flags {
        usable: value.is_some_and(|value| truthy_opt(get(value, "usable"))),
        has_provider_supports_cli: value
            .is_some_and(|value| truthy_opt(get(value, "hasProviderSupportsCli"))),
        has_model_valid_for_provider: value
            .is_some_and(|value| truthy_opt(get(value, "hasModelValidForProvider"))),
    }
}

pub(super) struct Run {
    pub(super) facts: Facts,
    pub(super) flags: Flags,
    pub(super) answers: Vec<Value>,
    pub(super) probe_seq: usize,
    pub(super) catalogs: HashMap<String, Option<Catalog>>,
    pub(super) home_cli: Option<String>,
}

impl Run {
    pub(super) fn probe(&mut self, descriptor: Value) -> Result<Value, Pending> {
        let index = self.probe_seq;
        self.probe_seq += 1;
        if let Some(answer) = self.answers.get(index) {
            Ok(answer.clone())
        } else {
            Err(Pending { index, descriptor })
        }
    }

    pub(super) fn lane_catalog(&mut self, cli: Option<&str>) -> Result<Option<Catalog>, Pending> {
        if !self.flags.usable {
            return Ok(None);
        }
        let key = cli
            .filter(|text| !text.is_empty())
            .map(str::to_string)
            .or_else(|| self.home_cli.clone())
            .unwrap_or_default();
        if let Some(cached) = self.catalogs.get(&key) {
            return Ok(cached.clone());
        }
        let answer = self.probe(json!({ "kind": "catalog", "cli": key }))?;
        let catalog = catalog_from_answer(&answer, &key);
        self.catalogs.insert(key, catalog.clone());
        Ok(catalog)
    }
}

pub(super) fn catalog_from_answer(answer: &Value, key: &str) -> Option<Catalog> {
    let catalog = answer.get("catalog").filter(|value| !value.is_null())?;
    let app_type = catalog.get("appType").cloned().unwrap_or(Value::Null);
    let lane = catalog
        .get("cli")
        .and_then(Value::as_str)
        .unwrap_or(key)
        .to_string();
    let providers: Vec<Value> = catalog
        .get("providers")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut by_id = HashMap::new();
    for (index, provider) in providers.iter().enumerate() {
        by_id.insert(js_member_string(provider, "id"), index);
    }
    Some(Catalog {
        app_type,
        lane,
        providers,
        by_id,
    })
}

pub(super) struct CandidateContext<'a> {
    pub(super) protocol: Option<&'a str>,
    pub(super) home_cli: Option<&'a str>,
    pub(super) cross_cli: bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn candidate_value(
    provider_id: &str,
    model: &Option<String>,
    priority: i64,
    enabled: bool,
    tier: &Option<String>,
    cli: &Option<String>,
    auto_model: bool,
) -> Value {
    let mut value = Map::new();
    value.insert(
        "providerId".to_string(),
        Value::String(provider_id.to_string()),
    );
    value.insert(
        "model".to_string(),
        model.clone().map_or(Value::Null, Value::String),
    );
    value.insert("priority".to_string(), json!(priority));
    value.insert("enabled".to_string(), Value::Bool(enabled));
    if let Some(tier) = tier {
        value.insert("tier".to_string(), Value::String(tier.clone()));
    }
    if let Some(cli) = cli {
        value.insert("cli".to_string(), Value::String(cli.clone()));
    }
    if auto_model {
        value.insert("autoModel".to_string(), Value::Bool(true));
    }
    Value::Object(value)
}

pub(super) fn candidate_failure(message: String) -> CandidateOutcome {
    CandidateOutcome {
        ok: false,
        value: fail_with_code(message, "invalid_provider_candidate"),
        trust_domain: None,
        protocol: None,
    }
}

pub(super) fn candidate_problem(value: Value) -> CandidateOutcome {
    CandidateOutcome {
        ok: false,
        value,
        trust_domain: None,
        protocol: None,
    }
}

pub(super) fn validate_candidate(
    run: &mut Run,
    raw: &Value,
    index: usize,
    context: &CandidateContext<'_>,
) -> Result<CandidateOutcome, Pending> {
    let display_index = index + 1;
    if !truthy(raw) || !is_js_object(raw) {
        return Ok(candidate_failure(format!(
            "candidate {display_index} must be an object"
        )));
    }
    let provider_id = match get(raw, "providerId") {
        Some(value) if truthy(value) => js_string(value),
        _ => String::new(),
    };
    let provider_id = js_trim(&provider_id).to_string();
    if !local_regex(PROVIDER_ID_PATTERN).is_match(&provider_id)
        || local_regex(AUTO_PROVIDER_ID_PATTERN).is_match(&provider_id)
    {
        return Ok(candidate_failure(format!(
            "candidate {display_index} has an invalid providerId"
        )));
    }
    let model = match get(raw, "model") {
        None => None,
        Some(value) if value.is_null() => None,
        Some(value) => {
            let text = js_trim(&js_string(value)).to_string();
            if text.is_empty() {
                None
            } else {
                Some(text)
            }
        }
    };
    if let Some(model) = &model {
        if !local_regex(MODEL_ID_PATTERN).is_match(model) {
            return Ok(candidate_failure(format!(
                "candidate {display_index} has an invalid model"
            )));
        }
    }
    let priority = match get(raw, "priority") {
        None => (index + 1) as f64,
        Some(value) if value.is_null() => (index + 1) as f64,
        Some(value) => js_number(value),
    };
    if !is_safe_integer(priority) || priority < 1.0 || priority > MAX_CANDIDATE_PRIORITY as f64 {
        return Ok(candidate_failure(format!(
            "candidate {display_index} priority must be an integer from 1 to {MAX_CANDIDATE_PRIORITY}"
        )));
    }
    let tier = match get(raw, "tier") {
        None => None,
        Some(value) if value.is_null() || value_is_empty_string(Some(value)) => None,
        Some(value) => Some(js_trim(&js_string(value)).to_string()),
    };
    if let Some(tier) = &tier {
        if !local_regex(TIER_KEY_PATTERN).is_match(tier) {
            return Ok(candidate_failure(format!(
                "candidate {display_index} has an invalid tier"
            )));
        }
    }
    let enabled = !value_is(get(raw, "enabled"), &Value::Bool(false));
    let cli = match get(raw, "cli") {
        None => None,
        Some(value) if value.is_null() || value_is_empty_string(Some(value)) => None,
        Some(value) => Some(js_trim(&js_string(value)).to_string()),
    };
    if let Some(cli) = &cli {
        if !AUTO_CLIS.contains(&cli.as_str()) {
            return Ok(candidate_failure(format!(
                "candidate {display_index} has an unsupported cli"
            )));
        }
    }
    let auto_model = value_is(get(raw, "autoModel"), &Value::Bool(true));
    if auto_model && model.is_some() {
        return Ok(candidate_failure(format!(
            "candidate {display_index} cannot pin a model and pick one automatically"
        )));
    }

    // OpenCode's own providers: named, never looked up.
    if let Some(native_id) = provider_id.strip_prefix(&run.facts.native_opencode_prefix) {
        let native_id = native_id.to_string();
        if !run.facts.native_opencode_id.is_match(&native_id) {
            return Ok(candidate_failure(format!(
                "candidate {display_index} has an invalid OpenCode provider id"
            )));
        }
        let lane = cli
            .clone()
            .filter(|text| !text.is_empty())
            .or_else(|| context.home_cli.map(str::to_string));
        if lane.as_deref() != Some("opencode") {
            return Ok(candidate_failure(format!(
                "candidate {display_index} names an OpenCode native provider, which is only usable on the opencode cli"
            )));
        }
        if let Some(model) = &model {
            if !model.starts_with(&format!("{native_id}/")) {
                return Ok(candidate_failure(format!(
                    "candidate {display_index} model must start with \"{native_id}/\""
                )));
            }
        }
        return Ok(CandidateOutcome {
            ok: true,
            value: candidate_value(
                &provider_id,
                &model,
                priority as i64,
                enabled,
                &tier,
                &cli,
                auto_model,
            ),
            trust_domain: Some("user-managed"),
            protocol: None,
        });
    }

    // Vendor-native lines: one synthetic line per lane.
    if let Some((vendor_cli, vendor_id)) = native_vendor_of(&run.facts, &provider_id) {
        if !run.facts.native_vendor_id.is_match(&vendor_id) || vendor_id != vendor_cli {
            return Ok(candidate_failure(format!(
                "candidate {display_index} has an invalid vendor-native provider id"
            )));
        }
        if !run.facts.vendor_native_clis.contains(&vendor_cli) {
            return Ok(candidate_failure(format!(
                "candidate {display_index} names an unknown vendor-native lane"
            )));
        }
        let lane = cli
            .clone()
            .filter(|text| !text.is_empty())
            .or_else(|| context.home_cli.map(str::to_string));
        if lane.as_deref() != Some(vendor_cli.as_str()) {
            return Ok(candidate_failure(format!(
                "candidate {display_index} names a {vendor_cli} native line, which is only usable on the {vendor_cli} cli"
            )));
        }
        if let Some(model) = &model {
            if !run.facts.native_vendor_model.is_match(model) {
                return Ok(candidate_failure(format!(
                    "candidate {display_index} has an invalid vendor-native model"
                )));
            }
        }
        return Ok(CandidateOutcome {
            ok: true,
            value: candidate_value(
                &provider_id,
                &model,
                priority as i64,
                enabled,
                &tier,
                &cli,
                auto_model,
            ),
            trust_domain: Some("user-managed"),
            protocol: None,
        });
    }

    let mut trust_domain = None;
    let mut protocol = None;
    let catalog = if context.cross_cli {
        run.lane_catalog(cli.as_deref())?
    } else {
        run.lane_catalog(None)?
    };
    if let Some(catalog) = catalog {
        let Some(provider_index) = catalog.by_id.get(&provider_id).copied() else {
            return Ok(candidate_problem(fail_with_code(
                format!("provider {provider_id} was not found"),
                "provider_not_found",
            )));
        };
        let provider = catalog.providers[provider_index].clone();
        let lane_value = Value::String(catalog.lane.clone());
        let supports = if run.flags.has_provider_supports_cli {
            let answer = run.probe(json!({
                "kind": "supportsCli",
                "provider": provider,
                "cli": catalog.lane,
            }))?;
            truthy_opt(answer.get("value"))
        } else {
            match get(&provider, "compatibleClis") {
                Some(Value::Array(items)) => includes_value(items, &lane_value),
                _ => false,
            }
        };
        if !supports {
            return Ok(candidate_problem(fail_with_code(
                format!("provider {provider_id} does not support {}", catalog.lane),
                "provider_cli_mismatch",
            )));
        }
        protocol = protocol_of_value(&provider);
        if !context.cross_cli
            && !MULTI_PROTOCOL_CLIS.contains(&catalog.lane.as_str())
            && context.protocol.is_some()
            && protocol.as_deref() != context.protocol
        {
            return Ok(candidate_problem(fail_with_code(
                format!(
                    "provider {provider_id} does not use {}",
                    context.protocol.unwrap_or_default()
                ),
                "provider_protocol_mismatch",
            )));
        }
        if let Some(model) = &model {
            if run.flags.has_model_valid_for_provider {
                let app_type = match get(&provider, "appType") {
                    Some(value) if truthy(value) => value.clone(),
                    _ => catalog.app_type.clone(),
                };
                let answer = run.probe(json!({
                    "kind": "modelValid",
                    "appType": app_type,
                    "providerId": provider_id,
                    "model": model,
                }))?;
                if !truthy_opt(answer.get("value")) {
                    return Ok(candidate_problem(fail_with_code(
                        format!("model {model} is not available for provider {provider_id}"),
                        "provider_model_mismatch",
                    )));
                }
            }
        }
        trust_domain = Some(trust_domain_of_value(&provider));
    }
    Ok(CandidateOutcome {
        ok: true,
        value: candidate_value(
            &provider_id,
            &model,
            priority as i64,
            enabled,
            &tier,
            &cli,
            auto_model,
        ),
        trust_domain,
        protocol,
    })
}

pub(super) fn native_vendor_of(facts: &Facts, value: &str) -> Option<(String, String)> {
    let at = value.find(&facts.native_vendor_suffix)?;
    if at == 0 {
        return None;
    }
    let cli = &value[..at];
    if !facts.vendor_native_clis.contains(cli) {
        return None;
    }
    Some((
        cli.to_string(),
        value[at + facts.native_vendor_suffix.len()..].to_string(),
    ))
}
