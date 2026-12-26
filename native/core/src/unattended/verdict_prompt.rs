use super::*;

// ── buildVerdictPrompt ──────────────────────────────────────────────────────

pub(super) fn append_recent(out: &mut String, recent: Option<&Value>) {
    let Some(items) = recent.and_then(Value::as_array) else {
        return;
    };
    let start = items.len().saturating_sub(MAX_RECENT_MESSAGES);
    for item in &items[start..] {
        let role = value_text(field(item, "role"));
        if role != "user" && role != "assistant" {
            continue;
        }
        let text = clamp_text(
            &value_text(field(item, "content")),
            MAX_RECENT_MESSAGE_CHARS,
        );
        if text.is_empty() {
            continue;
        }
        out.push_str(&format!("{role}: {text}\n"));
    }
}

pub(super) fn append_history(out: &mut String, history: Option<&Value>) {
    let Some(items) = history.and_then(Value::as_array) else {
        return;
    };
    let start = items.len().saturating_sub(MAX_PROMPT_HISTORY);
    for (index, item) in items[start..].iter().enumerate() {
        let verdict = value_text(field(item, "verdict"));
        let reason = clamp_text(&value_text(field(item, "reason")), 300);
        out.push_str(&format!(
            "{}. {} — {}\n",
            index + 1,
            if verdict.is_empty() { "?" } else { &verdict },
            if reason.is_empty() {
                "(no reason)"
            } else {
                &reason
            }
        ));
    }
}

pub(super) fn append_pending_question(out: &mut String, pending: Option<&Value>) {
    let Some(pending) = pending.filter(|value| !value.is_null()) else {
        return;
    };
    let question = clamp_text(&value_text(field(pending, "question")), 2000);
    if question.is_empty() {
        return;
    }
    out.push_str("\nThe turn ended on a pending user-input question:\n");
    out.push_str(&format!("question: {question}\n"));
    if let Some(options) = field(pending, "options").and_then(Value::as_array) {
        let mut rendered = Vec::new();
        for option in options.iter().take(MAX_PENDING_OPTIONS) {
            let text = clamp_text(&value_text(Some(option)), MAX_PENDING_OPTION_CHARS);
            if !text.is_empty() {
                rendered.push(format!("- {text}"));
            }
        }
        if !rendered.is_empty() {
            out.push_str("options:\n");
            out.push_str(&rendered.join("\n"));
            out.push('\n');
        }
    }
    out.push_str(
        "You must answer this question yourself: pick the option (or write the answer) the goal implies \
         and put it in \"answer\". Only use needs_human when the answer is one of the human-only facts defined below.\n",
    );
}

/// Build the Aux verdict prompt. Input:
/// `{goal, criteria, lastOutput, recent, history, pendingQuestion, rounds}`.
/// `rounds` is informational only — there is no round budget to enforce.
pub fn build_verdict_prompt(input: &str) -> Result<String, String> {
    let value: Value = crate::json_lenient::from_str(input)
        .map_err(|error| format!("unattended_invalid_input: {error}"))?;
    let goal = clamp_text(&value_text(field(&value, "goal")), MAX_GOAL_CHARS);
    let rounds = int_value(field(&value, "rounds")).unwrap_or(0).max(0);
    let last_output = clamp_text(
        &value_text(field(&value, "lastOutput")),
        MAX_LAST_OUTPUT_CHARS,
    );
    let mut criteria = String::new();
    if let Some(items) = field(&value, "criteria").and_then(Value::as_array) {
        for (index, item) in items.iter().take(MAX_CRITERIA).enumerate() {
            let text = clamp_text(&value_text(Some(item)), MAX_CRITERION_CHARS);
            if !text.is_empty() {
                criteria.push_str(&format!("{}. {text}\n", index + 1));
            }
        }
    }
    if criteria.is_empty() {
        criteria.push_str("(none given; judge against the goal text itself)\n");
    }
    let mut recent = String::new();
    append_recent(&mut recent, field(&value, "recent"));
    if recent.is_empty() {
        recent.push_str("(no recent transcript)\n");
    }
    let mut history = String::new();
    append_history(&mut history, field(&value, "history"));
    if history.is_empty() {
        history.push_str("(no previous verdicts)\n");
    }
    let mut prompt = String::new();
    prompt.push_str(
        "You are the supervisor of an unattended autonomous coding agent. After every finished agent turn \
         you decide whether the goal was reached, whether the agent should continue on its own, or whether \
         a human is really required.\n\n",
    );
    prompt.push_str(&format!("GOAL (what the user wants):\n{goal}\n\n"));
    prompt.push_str(&format!("ACCEPTANCE CRITERIA:\n{criteria}\n"));
    prompt.push_str(&format!(
        "AUTO FOLLOW-UPS SENT SO FAR: {rounds} (an informational count; there is no round limit)\n\n",
    ));
    prompt.push_str(&format!(
        "LAST ASSISTANT OUTPUT (truncated):\n<<<\n{last_output}\n>>>\n\n",
    ));
    prompt.push_str(&format!("RECENT TRANSCRIPT:\n<<<\n{recent}>>>\n\n"));
    prompt.push_str(&format!("PREVIOUS VERDICTS (oldest first):\n{history}\n"));
    append_pending_question(&mut prompt, field(&value, "pendingQuestion"));
    prompt.push_str(
        "\nDecide one verdict:\n\
         - \"achieved\": the goal is reached and the acceptance criteria hold, judged from concrete evidence in \
         the transcript (files changed, commands run, results observed) — not from the agent merely saying it is done.\n\
         - \"continue\": the goal is not reached yet and the agent can make progress by itself. Put the single next \
         instruction in \"nextInstruction\" (imperative, self-contained, no greetings). Never repeat the same \
         instruction you already gave if it produced no progress.\n\
         - \"needs_human\": a human is really required. This is ONLY for:\n\
           * credentials, secrets, CAPTCHA, two-factor codes, payment or account authorisation;\n\
           * physical-world actions (touching hardware, signing papers, going somewhere);\n\
           * an irreversible or destructive approval the goal did not authorise (delete data, force-push, pay money, \
         publish to production);\n\
           * facts only the user knows (their personal preference, an external decision, information that exists \
         nowhere in the workspace);\n\
           * a blocker the agent demonstrably cannot overcome (missing access, a failing third-party service).\n\
           Everything else you must decide yourself: wording, style, naming, file layout, scope trade-offs, which \
         test to write, which plausible option to pick. When the turn ended on a question or options from the agent, \
         choose the answer yourself and return it in \"answer\". Do not hand routine decisions back to the user.\n\n\
         Reply with a single JSON object and nothing else (no markdown fences, no prose):\n\
         {\"verdict\":\"achieved|continue|needs_human\",\"reason\":\"one or two sentences of evidence\",\
         \"nextInstruction\":\"required only for continue\",\"humanReason\":\"required only for needs_human: \
         which human-only fact blocks the agent and what exactly the human must do\",\
         \"answer\":\"only when the turn ended on a question: the answer or the chosen option text\"}\n",
    );
    Ok(json!({ "prompt": prompt }).to_string())
}

// ── parseVerdict ────────────────────────────────────────────────────────────

pub(super) fn extract_object(text: &str) -> Option<Value> {
    if let Ok(value) = serde_json::from_str::<Value>(js_trim(text)) {
        if value.is_object() {
            return Some(value);
        }
    }
    let start = text.find('{')?;
    let end = text.rfind('}')?;
    if end <= start {
        return None;
    }
    serde_json::from_str::<Value>(&text[start..=end]).ok()
}

/// Parse the Aux reply. Tolerant of code fences and leading/trailing prose, and
/// it never fails the call: an unusable reply is reported as `{ok:false}`.
pub fn parse_verdict(text: &str) -> Result<String, String> {
    if let Some(value) = extract_object(text) {
        if let Some(verdict) = parse_verdict_from_value(&value) {
            let mut out = Map::new();
            out.insert("ok".to_string(), Value::Bool(true));
            out.insert("verdict".to_string(), verdict);
            return Ok(Value::Object(out).to_string());
        }
    }
    Ok(json!({
        "ok": false,
        "error": "unparseable_verdict",
        "raw": clamp_text(text, 500),
    })
    .to_string())
}
