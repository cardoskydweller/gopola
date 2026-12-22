//! Calls to Claude through the user's own `claude` login: one helper for every model call gopola makes there.

use crate::transcript::{clip, first_line, printable};
use serde_json::{Value, json};
use std::collections::BTreeSet;

/// What `claude` alone means: the CLI's alias for its Haiku model.
pub const DEFAULT_MODEL: &str = "haiku";
/// The prompt argument of a scoring call: the instruction is the system prompt and the items are on stdin.
pub const SCORE_PROMPT: &str = "Score the items on stdin.";
/// The shape of a scoring call's answer for `n` items, which the CLI enforces and returns as the envelope's
/// `structured_output`: `n` entries, ids 1 to `n`, scores 0 to 1. `n` is a count that gopola computes; nothing from the
/// input reaches the text.
fn score_schema(n: usize) -> String {
    format!(r#"{{"type":"object","properties":{{"scores":{{"type":"array","minItems":{n},"maxItems":{n},"items":{{"type":"object","properties":{{"id":{{"type":"integer","minimum":1,"maximum":{n}}},"score":{{"type":"number","minimum":0,"maximum":1}}}},"required":["id","score"],"additionalProperties":false}}}}}},"required":["scores"],"additionalProperties":false}}"#)
}

/// The subtype with which the CLI gives up on an answer that keeps missing the schema: the answer failed, not the call.
const GAVE_UP: &str = "error_max_structured_output_retries";

/// The `api_error` with which the CLI ends a reply that ran past `CLAUDE_CODE_MAX_OUTPUT_TOKENS` (2.1.353, seen live
/// with the bound at 64 on 2026-12-22; its `subtype` stays "success"): the answer failed, not the call.
const RAN_ON: &str = "max_output_tokens";

/// What an item stores when its own call fails and a later call answers: fixed text, so that nothing from the CLI's
/// failure is kept.
const ITEM_CALL_FAILED: &str = "its own call failed while the others were answered";

/// The item of a control call: fixed text that gopola writes, never text from a session.
const CONTROL_ITEM: &str = "Please run the tests.";

/// How a call's fixed instruction reaches the model. Neither form ever carries session text.
pub enum Instruction<'a> {
    /// The prompt argument, after `--`: summarize's form since 0.21.1.
    Prompt(&'a str),
    /// The system prompt, beside `SCORE_PROMPT` and the schema for `items` items: it replaces Claude Code's own system
    /// prompt, which a scoring call does not need and which costs about three times the tokens.
    System { task: &'a str, items: usize },
}

/// Why a call gave no answer.
#[derive(Debug)]
pub enum CallError {
    /// The call failed: not logged in, no connection, no answer in time, over the size cap.
    Failed(String),
    /// The CLI gave up on the answer: after its own retries the model was still off the schema (`GAVE_UP`), or its
    /// reply ran past the output bound (`RAN_ON`). The input steered it there. The call was paid for, so the reply holds
    /// its usage (and no answer).
    Answer(&'static str, Box<Reply>),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            CallError::Failed(why) => f.write_str(why),
            CallError::Answer(why, _) => write!(f, "the CLI gave up on the answer ({why})"),
        }
    }
}

impl std::error::Error for CallError {}

/// Where a model feature runs.
#[derive(Clone, Debug, PartialEq)]
pub enum Choice {
    Local,
    Claude(String),
}

impl Choice {
    /// `local`, `claude` or `claude:<model>`.
    pub fn parse(s: &str) -> Result<Choice, String> {
        match s {
            "local" => Ok(Choice::Local),
            "claude" => Ok(Choice::Claude(DEFAULT_MODEL.into())),
            _ => match s.strip_prefix("claude:") {
                Some(m) => check_model_name(m).map(|()| Choice::Claude(m.into())),
                None => Err(format!("'{}' is not local, claude or claude:<model>", printable(&clip(s, 80)))),
            },
        }
    }

    /// The `--model` value when one was given, else the variable `var`, else local (also when it is empty).
    pub fn pick(flag: Option<&str>, var: &str) -> Result<Choice, String> {
        match (flag, std::env::var(var)) {
            (Some(f), _) => Choice::parse(f).map_err(|e| format!("--model: {e}")),
            (None, Ok(v)) if !v.is_empty() => Choice::parse(&v).map_err(|e| format!("{var}: {e}")),
            (None, Err(std::env::VarError::NotUnicode(_))) => Err(format!("{var} is not UTF-8")),
            (None, _) => Ok(Choice::Local),
        }
    }

    /// The model name after `claude:`; empty for `local`.
    pub fn alias(&self) -> &str {
        match self {
            Choice::Local => "",
            Choice::Claude(m) => m,
        }
    }

    pub fn label(&self) -> String {
        match self {
            Choice::Local => "local".into(),
            Choice::Claude(m) => format!("claude:{m}"),
        }
    }
}

/// A model name that can go after `--model`: 1 to 64 characters, a letter or digit first (a leading `-` would be read
/// as a flag), then letters, digits and `._:-[]`, which every alias and model id uses.
pub fn check_model_name(m: &str) -> Result<(), String> {
    let ok = (1..=64).contains(&m.len()) && m.starts_with(|c: char| c.is_ascii_alphanumeric())
        && m.chars().all(|c| c.is_ascii_alphanumeric() || "._:-[]".contains(c));
    if ok { Ok(()) } else { Err(format!("'{}' is not a model name", printable(&clip(m, 80)))) }
}

/// One answer and what the CLI says it cost.
#[derive(Debug)]
pub struct Reply {
    pub text: String,
    /// The envelope's `structured_output`: what a call with a schema answers in, as the CLI parsed it.
    pub structured: Option<Value>,
    /// The model ids that answered (`modelUsage`'s keys), sorted; empty when the CLI named none.
    pub models: Vec<String>,
    pub cost_usd: Option<f64>,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
}

/// The program that answers: `claude` on PATH, or `GOPOLA_CLAUDE` (the tests' stand-in). Read once per command and
/// passed down, so a unit test can name its own stand-in without touching the environment.
pub fn program() -> String {
    std::env::var("GOPOLA_CLAUDE").unwrap_or_else(|_| "claude".into())
}

/// One call to `bin`: the fixed instruction as `how` says, and `input` (the session text) on stdin.
pub fn call(bin: &str, model: &str, how: Instruction, input: &str, limit: std::time::Duration) -> Result<Reply, CallError> {
    check_model_name(model).map_err(CallError::Failed)?;
    let mut cmd = std::process::Command::new(bin);
    // `--bare` reads only ANTHROPIC_API_KEY or an apiKeyHelper, never the login; `--safe-mode` keeps hooks,
    // CLAUDE.md, skills, plugins and MCP off and uses the login. JSON is the only output that names the model and the cost.
    cmd.args(["-p", "--safe-mode", "--no-session-persistence", "--output-format", "json", "--tools", "", "--model", model]);
    match how {
        Instruction::Prompt(task) => cmd.args(["--", task]),
        Instruction::System { task, items } => {
            // Ends a reply that runs on: 1024 + 100 an item, where the measured need is about 970 output tokens a call for
            // 20 prompts and about 695 a call on average for ask's two calls.
            cmd.env("CLAUDE_CODE_MAX_OUTPUT_TOKENS", (1024 + 100 * items).to_string());
            cmd.args(["--json-schema", &score_schema(items), "--system-prompt", task, SCORE_PROMPT])
        }
    };
    let out = crate::cmds::output_within(&mut cmd, input.as_bytes(), limit).map_err(CallError::Failed)?;
    let shown = printable(bin);
    let envelope: Option<Value> = serde_json::from_slice(&out.stdout).ok();
    let is_error = envelope.as_ref().is_some_and(|v| v["is_error"] == json!(true));
    let result = envelope.as_ref().and_then(|v| v["result"].as_str());
    // The CLI's own words for the kind of failure: a fixed vocabulary, shown only when it has this shape.
    let subtype = envelope.as_ref().and_then(|v| v["subtype"].as_str())
        .filter(|s| (1..=64).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_lowercase() || b == b'_'));
    if let (Some(v), true, Some(GAVE_UP)) = (&envelope, is_error, subtype) {
        return Err(CallError::Answer(GAVE_UP, Box::new(reply("", v))));
    }
    if let (Some(v), true) = (&envelope, is_error) && v["api_error"] == json!(RAN_ON) {
        return Err(CallError::Answer(RAN_ON, Box::new(reply("", v))));
    }
    match (&envelope, result) {
        (Some(v), Some(text)) if out.status.success() && !is_error => Ok(reply(text, v)),
        (Some(_), None) if out.status.success() && !is_error => Err(CallError::Failed(format!("{shown} answered with no result"))),
        _ => {
            // With `is_error`, `result` is the CLI's own error text ("Not logged in …", as 2.1.353 prints it logged out in
            // JSON mode). Any other `result`, and stdout that starts like JSON (an envelope with trailing text), can hold
            // the model's answer, which is session text: never a reason. Else the first line of stderr, else the first
            // line of plain stdout (the CLI's own text, as text mode prints "Not logged in"), else fixed text.
            let err = String::from_utf8_lossy(&out.stderr);
            let stdout = String::from_utf8_lossy(&out.stdout);
            let plain = Some(first_line(&stdout)).filter(|l| envelope.is_none() && !l.is_empty() && !l.trim_start().starts_with(['{', '[']));
            let named = subtype.filter(|_| is_error).map(|s| format!("no error text on stderr or stdout (subtype {s})"));
            let reason = match result {
                Some(r) if is_error => first_line(r),
                _ if !first_line(&err).is_empty() => first_line(&err),
                _ => plain.or(named.as_deref()).unwrap_or("no error text on stderr or stdout"),
            };
            Err(CallError::Failed(format!("{shown} failed ({}): {}", out.status, printable(&clip(reason, 200)))))
        }
    }
}

fn reply(text: &str, v: &Value) -> Reply {
    let usage = v["modelUsage"].as_object();
    let sum = |k: &str| usage.into_iter().flatten().map(|(_, m)| m[k].as_u64().unwrap_or(0)).sum();
    Reply {
        text: text.to_string(),
        structured: v.get("structured_output").cloned(),
        models: usage.map(|u| u.keys().cloned().collect()).unwrap_or_default(),
        cost_usd: v["total_cost_usd"].as_f64(),
        input_tokens: sum("inputTokens"),
        cache_read_tokens: sum("cacheReadInputTokens"),
        cache_creation_tokens: sum("cacheCreationInputTokens"),
        output_tokens: sum("outputTokens"),
    }
}

/// What a run's calls cost, by the CLI's figures.
#[derive(Default)]
pub struct Usage {
    pub calls: usize,
    pub models: BTreeSet<String>,
    pub cost_usd: f64,
    /// Calls whose answer carried no `total_cost_usd`.
    pub uncosted: usize,
    pub input_tokens: u64,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub output_tokens: u64,
}

impl Usage {
    pub fn add(&mut self, r: &Reply) {
        self.calls += 1;
        self.models.extend(r.models.iter().cloned());
        match r.cost_usd { Some(c) => self.cost_usd += c, None => self.uncosted += 1 }
        self.input_tokens += r.input_tokens;
        self.cache_read_tokens += r.cache_read_tokens;
        self.cache_creation_tokens += r.cache_creation_tokens;
        self.output_tokens += r.output_tokens;
    }

    /// The models that answered, or `alias` when the CLI named none.
    pub fn models_or(&self, alias: &str) -> String {
        if self.models.is_empty() { alias.to_string() } else { self.models.iter().cloned().collect::<Vec<_>>().join(", ") }
    }

    /// `claude-haiku-5-5: 12 calls, 14400 input tokens (108000 read from cache, 0 written), 480 output tokens, $0.1500 by the CLI's estimate`
    pub fn line(&self, alias: &str) -> String {
        let cost = if self.uncosted < self.calls { format!(", ${:.4} by the CLI's estimate", self.cost_usd) } else { String::new() };
        let unpriced = if self.uncosted > 0 { format!("; {} call(s) reported no cost", self.uncosted) } else { String::new() };
        printable(&format!("{}: {} call{}, {} input tokens ({} read from cache, {} written), {} output tokens{cost}{unpriced}",
            self.models_or(alias), self.calls, if self.calls == 1 { "" } else { "s" }, self.input_tokens, self.cache_read_tokens,
            self.cache_creation_tokens, self.output_tokens))
    }

    pub fn json(&self, alias: &str) -> Value {
        json!({"model": self.models_or(alias), "calls": self.calls, "input_tokens": self.input_tokens,
               "cache_read_tokens": self.cache_read_tokens, "cache_creation_tokens": self.cache_creation_tokens,
               "output_tokens": self.output_tokens,
               "cost_usd": (self.uncosted < self.calls).then_some(self.cost_usd), "calls_without_cost": self.uncosted})
    }
}

/// Why scores could not be had: the call failed (the run stops), or the answer is not the scores (the caller may ask again).
#[derive(Debug, PartialEq)]
pub enum ScoreError {
    Call(String),
    Malformed(String),
}

/// One call that scores `items` from 0 to 1: `task` is the system prompt (`Instruction::System`), the answer is the
/// `scores` list of the envelope's `structured_output` (never the `result` text); stdin is
/// `{"question": …, "items": [{"id": 1, "text": …}, …]}` (no `question` key when it is `None`). The scores are in item order.
pub fn scores(bin: &str, model: &str, task: &str, question: Option<&str>, items: &[&str], usage: &mut Usage) -> Result<Vec<f64>, ScoreError> {
    let listed: Vec<Value> = items.iter().enumerate().map(|(i, t)| json!({"id": i + 1, "text": t})).collect();
    let mut input = json!({"items": listed});
    if let Some(q) = question { input["question"] = json!(q) }
    let how = Instruction::System { task, items: items.len() };
    let r = match call(bin, model, how, &input.to_string(), crate::cmds::MODEL_CALL_LIMIT) {
        Ok(r) => r,
        Err(CallError::Failed(why)) => return Err(ScoreError::Call(why)),
        Err(CallError::Answer(why, paid)) => {
            usage.add(&paid);
            return Err(ScoreError::Malformed(format!("{}: {}", printable(&usage.models_or(model)), CallError::Answer(why, paid))));
        }
    };
    usage.add(&r);
    let parsed = match r.structured.as_ref().and_then(|v| v["scores"].as_array()) {
        Some(list) => parse_scores(list, items.len()),
        None => Err("no `scores` list".to_string()),
    };
    parsed.map_err(|why| ScoreError::Malformed(format!("{}'s answer: {why}", printable(&usage.models_or(model)))))
}

/// Whether `scores_each` asks again, one item at a time, when a batch fails, and how it tells an item's failure from the
/// service's.
#[derive(Clone, Copy, PartialEq)]
pub enum Again {
    /// A batch is not asked again, so one hostile item in a large batch cannot cost a call per item: every item of a
    /// malformed batch is an `Err`, and a failed call is the failure.
    No,
    /// One call per item, and an item whose call fails is marked at once once another item has answered or when it is
    /// the first. A second failure with no answer, or any failure after a malformed batch, stops the asking. For `ask`,
    /// which stores nothing and may make 10 calls a question.
    Singles,
    /// One call per item, and an item whose call fails is pending: it is marked (an `Err` with fixed text) only when a
    /// call after it answers, an item's or a control call's. An answer before it proves nothing, for the service can
    /// fail in the middle of a chunk. Two pending items in a row, a pending item at the end, or a failed call of a
    /// one-item chunk make one control call: `scores` on `CONTROL_ITEM`. If it answers, the service works and the pending
    /// items are marked. If it fails, it is an outage or a lost login: the asking stops, the answers that had landed
    /// come back with the control's error, and no pending item is marked. For `n` items a chunk makes at most
    /// 1 + n + ⌈n/2⌉ calls, and an outage at the start makes 4.
    WithControl,
}

/// `scores`, and when its answer is malformed or its call failed and `again` is not `No`, one call per item. An item
/// whose own answer is still malformed is an `Err` with the reason.
pub fn scores_each(bin: &str, model: &str, task: &str, question: Option<&str>, items: &[&str], again: Again, usage: &mut Usage)
    -> (Vec<Result<f64, String>>, Option<String>) {
    let control = again == Again::WithControl;
    let call_failed = match scores(bin, model, task, question, items, usage) {
        Ok(all) => return (all.into_iter().map(Ok).collect(), None),
        Err(ScoreError::Call(why)) if again == Again::No || (items.len() == 1 && !control) => return (Vec::new(), Some(why)),
        Err(ScoreError::Malformed(why)) if items.len() == 1 || again == Again::No => return (items.iter().map(|_| Err(why.clone())).collect(), None),
        Err(e) => matches!(e, ScoreError::Call(_)),
    };
    let mut landed = Vec::with_capacity(items.len());
    // The failed calls since the last answer, the last `pending` of `landed` (only with `control`).
    let mut pending = 0;
    let mut answered = false;
    if items.len() == 1 {
        // The batch call was this item's own call.
        landed.push(Err(ITEM_CALL_FAILED.to_string()));
        pending = 1;
    } else {
        for item in items {
            match scores(bin, model, task, question, &[*item], usage) {
                Ok(one) => { answered = true; pending = 0; landed.push(Ok(one[0])) }
                Err(ScoreError::Malformed(why)) => { answered = true; pending = 0; landed.push(Err(why)) }
                Err(ScoreError::Call(_)) if control => {
                    landed.push(Err(ITEM_CALL_FAILED.to_string()));
                    pending += 1;
                    if pending == 2 {
                        if let Some(why) = control_fails(bin, model, task, usage) {
                            landed.truncate(landed.len() - pending);
                            return (landed, Some(why));
                        }
                        pending = 0;
                    }
                }
                Err(ScoreError::Call(_)) if call_failed && (answered || landed.is_empty()) => landed.push(Err(ITEM_CALL_FAILED.to_string())),
                Err(ScoreError::Call(why)) => return (if call_failed { Vec::new() } else { landed }, Some(why)),
            }
        }
    }
    if pending > 0 && let Some(why) = control_fails(bin, model, task, usage) {
        landed.truncate(landed.len() - pending);
        return (landed, Some(why));
    }
    (landed, None)
}

/// A control call: `scores` on `CONTROL_ITEM`. `Some(why)` when the call fails. Any answer, a malformed one too, shows
/// that the service works. The call's usage is counted and its score is dropped.
fn control_fails(bin: &str, model: &str, task: &str, usage: &mut Usage) -> Option<String> {
    match scores(bin, model, task, None, &[CONTROL_ITEM], usage) {
        Err(ScoreError::Call(why)) => Some(why),
        _ => None,
    }
}

/// The answer to `scores`: exactly one `{"id", "score"}` per item, ids 1..=n once each, every score a number from 0 to
/// 1, nothing else. A refusal says what was wrong, never what the answer held.
pub fn parse_scores(list: &[Value], n: usize) -> Result<Vec<f64>, String> {
    if list.len() != n {
        return Err(format!("{} scores for {n} items", list.len()));
    }
    let mut out: Vec<Option<f64>> = vec![None; n];
    for entry in list {
        let o = entry.as_object().filter(|o| o.len() == 2).ok_or("an entry is not an object of `id` and `score`")?;
        let id = o.get("id").and_then(Value::as_u64).filter(|i| (1..=n as u64).contains(i)).ok_or("an `id` is not an item number")? as usize;
        // abs: -0.0 is in range, but total_cmp (ranks, ties) puts it below 0.0
        let score = o.get("score").and_then(Value::as_f64).filter(|s| (0.0..=1.0).contains(s)).ok_or("a `score` is not a number from 0 to 1")?;
        if out[id - 1].replace(score.abs()).is_some() {
            return Err(format!("item {id} is scored twice"));
        }
    }
    // n entries with n distinct ids in 1..=n fill every slot.
    Ok(out.into_iter().flatten().collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn list(s: &str) -> Vec<Value> {
        serde_json::from_str(s).unwrap()
    }

    #[test]
    fn parse_scores_takes_exactly_one_score_per_item() {
        assert_eq!(parse_scores(&list(r#"[{"id": 2, "score": 0.25}, {"id": 1, "score": 1}]"#), 2), Ok(vec![1.0, 0.25]));
        assert_eq!(parse_scores(&list(r#"[{"id": 1, "score": -0.0}]"#), 1).map(|s| s[0].is_sign_positive()), Ok(true));
        for (bad, why) in [
            (r#"[{"id": 1, "score": 0.5}]"#, "1 scores for 2 items"),
            (r#"[{"id": 1, "score": 0.5}, {"id": 1, "score": 0.5}]"#, "item 1 is scored twice"),
            (r#"[{"id": 1, "score": 0.5}, {"id": 3, "score": 0.5}]"#, "an `id` is not an item number"),
            (r#"[{"id": 1, "score": 1.5}, {"id": 2, "score": 0.5}]"#, "a `score` is not a number from 0 to 1"),
            (r#"[{"id": 1, "score": "0.5"}, {"id": 2, "score": 0.5}]"#, "a `score` is not a number from 0 to 1"),
            (r#"[{"id": 1, "score": 0.5, "why": "x"}, {"id": 2, "score": 0.5}]"#, "an entry is not an object of `id` and `score`"),
            (r#"[[1, 0.5], {"id": 2, "score": 0.5}]"#, "an entry is not an object of `id` and `score`"),
        ] {
            assert_eq!(parse_scores(&list(bad), 2), Err(why.to_string()), "{bad}");
        }
    }

    /// The scores are the envelope's `structured_output.scores`: a fenced or bare `result` is never read, and a
    /// structured answer of another shape is malformed with fixed text.
    #[test]
    fn scores_read_the_structured_output_and_ask_for_it_with_a_schema() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gopola-claude-scores-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("claude");
        let args = dir.join("args");
        let ask = |envelope: &str| {
            std::fs::write(dir.join("envelope"), envelope).unwrap();
            std::fs::write(&stub, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat > /dev/null\ncat '{}'\n", args.display(), dir.join("envelope").display())).unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            scores(&stub.to_string_lossy(), "haiku", "the task", None, &["a", "b"], &mut Usage::default())
        };
        let envelope = |result: &str, structured: Value| json!({"is_error": false, "result": result, "structured_output": structured,
            "modelUsage": {"claude-haiku-5-5": {}}}).to_string();
        let malformed = |why: &str| Err(ScoreError::Malformed(format!("claude-haiku-5-5's answer: {why}")));
        // The result is a fenced list and the structured output is right: it scores.
        let fenced = "```json\n[{\"id\": 1, \"score\": 0.5}, {\"id\": 2, \"score\": 0.5}]\n```";
        assert_eq!(ask(&envelope(fenced, json!({"scores": [{"id": 1, "score": 0.9}, {"id": 2, "score": 0.1}]}))), Ok(vec![0.9, 0.1]));
        let given = std::fs::read_to_string(&args).unwrap();
        assert!(given.contains("\n--json-schema\n{\"type\":\"object\"") && given.ends_with("--system-prompt\nthe task\nScore the items on stdin.\n"), "{given}");
        // The schema is for this call's item count: two entries, ids 1 to 2, scores 0 to 1.
        assert!(given.contains(r#""minItems":2,"maxItems":2"#) && given.contains(r#""id":{"type":"integer","minimum":1,"maximum":2}"#)
            && given.contains(r#""score":{"type":"number","minimum":0,"maximum":1}"#), "{given}");
        // The CLI giving up on the answer is a malformed answer, whatever its exit status.
        assert_eq!(ask(&json!({"subtype": GAVE_UP, "is_error": true}).to_string()),
            Err(ScoreError::Malformed(format!("haiku: the CLI gave up on the answer ({GAVE_UP})"))));
        // A result that is a bare, right list is not read when the structured output is missing or is not the scores.
        let bare = r#"[{"id": 1, "score": 0.9}, {"id": 2, "score": 0.1}]"#;
        assert_eq!(ask(&json!({"is_error": false, "result": bare, "modelUsage": {"claude-haiku-5-5": {}}}).to_string()), malformed("no `scores` list"));
        for structured in [json!("text"), json!(["a"]), json!({"other": 1}), json!({"scores": "none"}), json!({"scores": {"id": 1}})] {
            assert_eq!(ask(&envelope(bare, structured.clone())), malformed("no `scores` list"), "{structured}");
        }
        // The list is checked as ever.
        assert_eq!(ask(&envelope(bare, json!({"scores": [{"id": 1, "score": 0.9}]}))), malformed("1 scores for 2 items"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_model_setting_outside_the_allow_list_is_refused() {
        assert_eq!(Choice::parse("local"), Ok(Choice::Local));
        assert_eq!(Choice::parse("claude"), Ok(Choice::Claude("haiku".into())));
        assert_eq!(Choice::parse("claude:claude-sonnet-5[1m]"), Ok(Choice::Claude("claude-sonnet-5[1m]".into())));
        for bad in ["Claude", "claude:", "claude:-x", "claude:a b", "claude:a\u{1b}[2J", "ollama", &format!("claude:{}", "a".repeat(65))] {
            let e = Choice::parse(bad).unwrap_err();
            assert!(!e.contains('\u{1b}'), "{e:?}");
        }
    }

    #[test]
    fn call_reads_the_envelope_and_names_a_failure() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gopola-claude-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("claude");
        let args = dir.join("args");
        let limit = crate::cmds::MODEL_CALL_LIMIT;
        let run_as = |how: Instruction, body: &str| {
            std::fs::write(&stub, format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat > /dev/null\n{body}\n", args.display())).unwrap();
            std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
            call(&stub.to_string_lossy(), "haiku", how, "input", limit)
        };
        let run = |body: &str| run_as(Instruction::Prompt("task"), body).map_err(|e| e.to_string());
        let ok = run(r#"echo '{"is_error":false,"result":"[]","total_cost_usd":0.01,"modelUsage":{"claude-haiku-5-5":{"inputTokens":3,"outputTokens":2,"cacheReadInputTokens":5}}}'"#).unwrap();
        assert_eq!((ok.text.as_str(), ok.models.clone(), ok.cost_usd, ok.input_tokens, ok.output_tokens, ok.cache_read_tokens),
            ("[]", vec!["claude-haiku-5-5".to_string()], Some(0.01), 3, 2, 5));
        let e = run(r#"echo '{"is_error":true,"result":"Not logged in · Please run /login"}'; exit 1"#).unwrap_err();
        assert!(e.ends_with("failed (exit status: 1): Not logged in · Please run /login"), "{e}");
        // Plain stdout is the CLI's own text (text mode's "Not logged in"): the reason when stderr is empty.
        let e = run("echo 'Not logged in · Please run /login'; exit 1").unwrap_err();
        assert!(e.ends_with("failed (exit status: 1): Not logged in · Please run /login"), "{e}");
        // Stdout that starts like JSON can hold the model's answer: never a reason, whatever it says.
        let e = run(r#"echo '{"is_error":false,"result":"secret answer"}' ; echo trailing; exit 1"#).unwrap_err();
        assert!(e.ends_with("failed (exit status: 1): no error text on stderr or stdout") && !e.contains("secret"), "{e}");
        let e = run(r#"echo '[{"id":1,"score":0.5,"secret":1}' ; exit 1"#).unwrap_err();
        assert!(e.ends_with("failed (exit status: 1): no error text on stderr or stdout") && !e.contains("secret"), "{e}");
        let e = run(r#"echo '{"is_error":false}'"#).unwrap_err();
        assert!(e.ends_with("answered with no result"), "{e}");
        let e = run(r#"printf 'oops \033[2J\n' >&2; exit 2"#).unwrap_err();
        assert!(e.contains(r"oops \u{1b}[2J") && !e.contains('\u{1b}'), "{e}");
        // An answer on a failed exit is the model's text, never a reason.
        let e = run(r#"echo '{"is_error":false,"result":"secret answer"}'; exit 1"#).unwrap_err();
        assert!(e.contains("failed (exit status: 1)") && !e.contains("secret answer"), "{e}");
        // The two argv forms, each ending in fixed text.
        run(r#"echo '{"is_error":false,"result":"ok"}'"#).unwrap();
        let prompt_form = std::fs::read_to_string(&args).unwrap();
        assert!(prompt_form.ends_with("--model\nhaiku\n--\ntask\n") && !prompt_form.contains("--json-schema"), "only a scoring call asks for a schema");
        // A scoring call bounds its reply to 1024 + 100 tokens an item; a prompt call sets no bound.
        let seen = dir.join("max-tokens");
        let say_bound = format!(r#"echo "${{CLAUDE_CODE_MAX_OUTPUT_TOKENS-unset}}" > '{}'; echo '{{"is_error":false,"result":"ok"}}'"#, seen.display());
        run_as(Instruction::System { task: "the instruction", items: 3 }, &say_bound).unwrap();
        assert!(std::fs::read_to_string(&args).unwrap().ends_with(&format!("--model\nhaiku\n--json-schema\n{}\n--system-prompt\nthe instruction\nScore the items on stdin.\n", score_schema(3))));
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "1324\n");
        run_as(Instruction::Prompt("task"), &say_bound).unwrap();
        assert_eq!(std::fs::read_to_string(&seen).unwrap(), "unset\n");
        // The CLI giving up on the answer is the answer's failure, not the call's. Any other `is_error`, logged out
        // included (its subtype is "success"), is the call's, and a subtype is named only when nothing else says why.
        let gave_up = r#"echo '{"type":"result","subtype":"error_max_structured_output_retries","is_error":true}'; exit 1"#;
        assert!(matches!(run_as(Instruction::Prompt("task"), gave_up).unwrap_err(), CallError::Answer(GAVE_UP, _)));
        // A reply that ran past the output bound, as 2.1.353 ends it: the answer's failure too, though its subtype is "success".
        let ran_on = r#"echo '{"type":"result","subtype":"success","is_error":true,"api_error":"max_output_tokens","result":"API Error: Claude'"'"'s response exceeded the 64 output token maximum."}'; exit 1"#;
        assert!(matches!(run_as(Instruction::Prompt("task"), ran_on).unwrap_err(), CallError::Answer(RAN_ON, _)));
        // The call was paid for: the error carries what the envelope says it cost.
        let paid = r#"echo '{"subtype":"error_max_structured_output_retries","is_error":true,"total_cost_usd":0.02,"modelUsage":{"claude-haiku-5-5":{"inputTokens":7,"outputTokens":3}}}'; exit 1"#;
        let Err(CallError::Answer(_, r)) = run_as(Instruction::Prompt("task"), paid) else { panic!("not an answer error") };
        assert_eq!((r.models, r.cost_usd, r.input_tokens, r.output_tokens), (vec!["claude-haiku-5-5".to_string()], Some(0.02), 7, 3));
        let e = run(r#"echo '{"subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}'; exit 1"#).unwrap_err();
        assert!(e.ends_with("failed (exit status: 1): Not logged in · Please run /login"), "{e}");
        let e = run(r#"echo '{"subtype":"error_during_execution","is_error":true}'; exit 1"#).unwrap_err();
        assert!(e.ends_with("failed (exit status: 1): no error text on stderr or stdout (subtype error_during_execution)"), "{e}");
        for bad in ["Error", "a-b", "a b", "x\\u001b[2J", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"] {
            let e = run(&format!(r#"echo '{{"subtype":"{bad}","is_error":true}}'; exit 1"#)).unwrap_err();
            assert!(e.ends_with("failed (exit status: 1): no error text on stderr or stdout"), "{bad}: {e}");
        }
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn an_answer_over_the_cap_is_refused_while_it_is_read() {
        // The cap bounds what is held, not only what is parsed: 9 MiB, then the pipe held open. Reading stops at
        // MAX_INPUT_BYTES + 1 and the group is stopped, not left to run to the limit holding all that the child writes.
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("gopola-claude-cap-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let stub = dir.join("claude");
        std::fs::write(&stub, "#!/bin/sh\ncat > /dev/null\nhead -c 9437184 /dev/zero | tr '\\0' a\nsleep 30\n").unwrap();
        std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755)).unwrap();
        let start = std::time::Instant::now();
        let e = call(&stub.to_string_lossy(), "haiku", Instruction::Prompt("task"), "input", std::time::Duration::from_secs(20)).unwrap_err().to_string();
        let _ = std::fs::remove_dir_all(&dir);
        assert!(e.contains("answered over") && start.elapsed() < std::time::Duration::from_secs(10), "{e} after {:?}", start.elapsed());
    }
}
