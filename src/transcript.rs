//! Parsing of Claude Code transcript lines into the few events gopola cares about.
//! Record shapes were quoted from real files on 2026-09-22 (Claude Code 2.1.278).

use serde_json::Value;

#[derive(Debug, PartialEq)]
pub enum Event {
    /// A human prompt: `type == "user"`, string content, not meta.
    Prompt { ts: String, cwd: Option<String>, branch: Option<String>, text: String, entrypoint: Option<String> },
    /// An assistant record: every text block of the record, joined by a blank line (if any), the files it edited or
    /// wrote, and what it ran
    /// (Bash commands, and skills as `Skill <name> <args>`).
    Reply { ts: String, text: Option<String>, files: Vec<String>, tools: Vec<String>, reads: Vec<String>, commands: Vec<String> },
    /// Claude Code's own title for the session (`{"type":"ai-title","aiTitle":"…"}`), written per turn.
    Title(String),
    /// A Copilot or Codex session's first record: where it launched, which CLI wrote it, and whether the record itself
    /// says the run was scripted (Codex's `exec`; Copilot's start record does not say, so `None`). Claude's `classify`
    /// never returns it.
    Start { cwd: Option<String>, branch: Option<String>, version: Option<String>, scripted: Option<bool> },
}

/// Titles Claude Code emits when it has nothing to say about the session.
pub fn is_generic_title(t: &str) -> bool {
    matches!(t.trim(), "" | "Continue session" | "New session" | "Untitled")
}

/// Tags whose whole block is removed before storage. `private` leaves a marker; the others are harness
/// plumbing (the same list claude-mem strips) and leave nothing.
const STRIPPED_TAGS: &[(&str, &str)] = &[
    ("private", "[private]"),
    ("system-reminder", ""),
    ("task-notification", ""),
    ("persisted-output", ""),
    ("system_instruction", ""),
    ("system-instruction", ""),
    ("claude-mem-context", ""),
];

fn strip_tag(text: &str, tag: &str, marker: &str) -> String {
    let (open, close) = (format!("<{tag}>"), format!("</{tag}>"));
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut pos = 0;
    while let Some(start) = lower[pos..].find(&open) {
        let s = pos + start;
        out.push_str(&text[pos..s]);
        out.push_str(marker);
        match lower[s..].find(&close) {
            Some(end) => pos = s + end + close.len(),
            None => pos = text.len(),
        }
    }
    out.push_str(&text[pos..]);
    out
}

/// Remove `<private>…</private>` (leaving `[private]`) and harness tag blocks, then redact secrets.
pub fn strip_private(text: &str) -> String {
    let mut t = text.to_string();
    for (tag, marker) in STRIPPED_TAGS {
        if t.to_ascii_lowercase().contains(&format!("<{tag}>")) {
            t = strip_tag(&t, tag, marker);
        }
    }
    redact_secrets(&t)
}

/// Secret-shaped strings never reach the database. The transcript on disk still has them; this keeps
/// the searchable copy and any model digest clean. Conservative patterns, each with a kind marker.
pub fn redact_secrets(text: &str) -> String {
    use std::sync::OnceLock;
    static RULES: OnceLock<Vec<(regex::Regex, &'static str)>> = OnceLock::new();
    let rules = RULES.get_or_init(|| {
        [
            (r"-----BEGIN [A-Z ]*PRIVATE KEY-----[\s\S]*?-----END [A-Z ]*PRIVATE KEY-----", "private-key"),
            (r"\bAKIA[0-9A-Z]{16}\b", "aws-key"),
            (r"\bghp_[A-Za-z0-9]{30,}\b|\bgithub_pat_[A-Za-z0-9_]{30,}\b", "github-token"),
            (r"\bxox[abpr]-[A-Za-z0-9-]{10,}\b", "slack-token"),
            (r"\bsk-[A-Za-z0-9_-]{20,}\b", "api-key"),
            (r"\beyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\b", "jwt"),
            (r"(?i)\bbearer\s+[A-Za-z0-9._~+/=-]{20,}", "bearer"),
        ]
        .iter()
        .map(|(p, k)| (regex::Regex::new(p).expect("redaction regex"), *k))
        .collect()
    });
    let mut t = std::borrow::Cow::Borrowed(text);
    for (re, kind) in rules.iter() {
        if re.is_match(&t) {
            t = std::borrow::Cow::Owned(re.replace_all(&t, format!("[redacted:{kind}]")).into_owned());
        }
    }
    t.into_owned()
}

#[derive(Debug, PartialEq)]
pub enum Parsed {
    Event(Event),
    /// A record kind gopola ignores by design (attachments, tool results, meta, …).
    Ignored,
    /// A user or assistant record gopola expected to read and could not.
    Unreadable,
    /// A record type the reader does not know (its `type`); Claude's `classify` never returns it.
    Unknown(String),
}

/// Parse one transcript line. `None` for lines that are not JSON or not an event we keep.
#[cfg(test)]
pub fn parse_line(line: &str) -> Option<Event> {
    match classify(line) {
        Parsed::Event(e) => Some(e),
        _ => None,
    }
}

/// The words of a human prompt. The CLI writes a string. The VS Code extension writes a list of text blocks
/// marked `turnOrigin: "human"` (all 283 such prompts since 2026-10-01; its two "[Request interrupted by user]"
/// records are unmarked), sometimes with an `<ide_opened_file>` block, which is the editor's context, not the
/// user's words. Tool results are lists too, but never marked human.
fn prompt_raw(v: &Value) -> Option<String> {
    let content = v.get("message")?.get("content")?;
    if let Some(s) = content.as_str() {
        return Some(s.to_string());
    }
    if v.get("turnOrigin").and_then(Value::as_str) != Some("human") {
        return None;
    }
    let blocks = content.as_array()?;
    let kind = |b: &Value| b.get("type").and_then(Value::as_str).map(str::to_string);
    if blocks.iter().any(|b| kind(b).as_deref() == Some("tool_result")) {
        return None;
    }
    let words: Vec<&str> = blocks
        .iter()
        .filter(|b| kind(b).as_deref() == Some("text"))
        .filter_map(|b| b.get("text").and_then(Value::as_str))
        .filter(|t| !t.trim_start().starts_with("<ide_"))
        .collect();
    if words.is_empty() { None } else { Some(words.join("\n")) }
}

pub fn classify(line: &str) -> Parsed {
    let Ok(v) = serde_json::from_str::<Value>(line) else { return Parsed::Unreadable };
    let kind = v.get("type").and_then(Value::as_str).unwrap_or("");
    if kind == "ai-title" {
        return match v.get("aiTitle").and_then(Value::as_str) {
            Some(t) if !is_generic_title(t) => Parsed::Event(Event::Title(t.trim().to_string())),
            _ => Parsed::Ignored,
        };
    }
    if kind != "user" && kind != "assistant" {
        return Parsed::Ignored;
    }
    if kind == "user" {
        let meta = v.get("isMeta").and_then(Value::as_bool).unwrap_or(false);
        let Some(raw) = prompt_raw(&v) else { return Parsed::Ignored };
        if meta {
            return Parsed::Ignored;
        }
        // Harness-generated prompts (task notifications) and prompts that are entirely private are not turns.
        let head = raw.trim_start();
        if head.starts_with("<task-notification>") || head.starts_with("[SYSTEM NOTIFICATION") || strip_private(&raw).replace("[private]", "").trim().is_empty() {
            return Parsed::Ignored;
        }
    }
    match parse_event(&v, kind) {
        Some(e) => Parsed::Event(e),
        None => Parsed::Unreadable,
    }
}

fn parse_event(v: &Value, kind: &str) -> Option<Event> {
    let ts = v.get("timestamp")?.as_str()?.to_string();
    match kind {
        "user" => {
            let raw = prompt_raw(v)?;
            // Harness-generated prompts (task notifications) are not the user's words: not a turn at all.
            if raw.trim_start().starts_with("<task-notification>") || raw.trim_start().starts_with("[SYSTEM NOTIFICATION") {
                return None;
            }
            let text = strip_private(&raw);
            if text.trim().is_empty() {
                return None;
            }
            Some(Event::Prompt {
                ts,
                cwd: v.get("cwd").and_then(Value::as_str).map(str::to_string),
                branch: v.get("gitBranch").and_then(Value::as_str).map(str::to_string),
                text,
                entrypoint: v.get("entrypoint").and_then(Value::as_str).map(str::to_string),
            })
        }
        "assistant" => {
            let blocks = v.get("message")?.get("content")?.as_array()?;
            let mut texts = Vec::new();
            let mut files = Vec::new();
            let mut tools = Vec::new();
            let mut reads = Vec::new();
            let mut commands = Vec::new();
            for b in blocks {
                match b.get("type").and_then(Value::as_str) {
                    Some("text") => {
                        if let Some(t) = b.get("text").and_then(Value::as_str) {
                            if !t.trim().is_empty() {
                                texts.push(strip_private(t));
                            }
                        }
                    }
                    Some("tool_use") => {
                        let name = b.get("name").and_then(Value::as_str).unwrap_or("");
                        tools.push(name.to_string());
                        if name == "Read" {
                            if let Some(p) = b.get("input").and_then(|i| i.get("file_path")).and_then(Value::as_str) {
                                reads.push(p.to_string());
                            }
                        }
                        if name == "Edit" || name == "Write" {
                            if let Some(p) = b.get("input").and_then(|i| i.get("file_path")).and_then(Value::as_str) {
                                files.push(p.to_string());
                            }
                        }
                        let input = b.get("input");
                        let arg = |k: &str| input.and_then(|i| i.get(k)).and_then(Value::as_str);
                        if name == "Bash" && let Some(cmd) = arg("command") {
                            commands.push(strip_private(cmd));
                        }
                        if name == "Skill" && let Some(s) = arg("skill") {
                            commands.push(strip_private(format!("Skill {s} {}", arg("args").unwrap_or("")).trim()));
                        }
                    }
                    _ => {}
                }
            }
            let text = (!texts.is_empty()).then(|| texts.join("\n\n"));
            Some(Event::Reply { ts, text, files, tools, reads, commands })
        }
        _ => None,
    }
}

/// A prompt that carries no information about what the session was for.
pub fn is_throwaway_prompt(text: &str) -> bool {
    let t = text.trim();
    t.len() < 3 || t.starts_with("--") || t.starts_with('/') || t.starts_with("<command-name>")
}

pub fn first_line(text: &str) -> &str {
    text.lines().find(|l| !l.trim().is_empty()).unwrap_or("").trim()
}

/// Truncate to at most `n` characters, on a char boundary, with an ellipsis.
pub fn clip(text: &str, n: usize) -> String {
    let mut out: String = text.chars().take(n).collect();
    if text.chars().count() > n {
        out.push('…');
    }
    out
}

/// A character that can drive a terminal or hide text: a control character, a bidi control, an annotation mark
/// (U+FFF9–FFFB), or any Default_Ignorable_Code_Point (Unicode 16.0.0, DerivedCoreProperties.txt).
/// Left as they are: U+FE0E and U+FE0F, which pick an emoji's or a text glyph's form (❤️, keycaps); U+200C and U+200D,
/// which join emoji sequences (👩‍💻) and shape Persian and Indic words; and the soft hyphen U+00AD, which only marks
/// where a word may break. These carry data when they come in a run or after a blank (`marked`). The other selectors,
/// U+FE00–FE0D, are written out wherever they stand: they carry four bits each and only a few glyph variants use them.
fn hidden(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}' | '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}'
            | '\u{200b}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{3164}'
            | '\u{fe00}'..='\u{fe0d}' | '\u{feff}' | '\u{ffa0}' | '\u{fff0}'..='\u{fffb}' | '\u{1bca0}'..='\u{1bca3}' | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}')
}

/// `s` with every hidden character written as `\u{..}`: printed raw, it acts on the terminal or disguises what is shown.
pub fn printable(s: &str) -> String {
    written_out(s, &[])
}

/// `printable` for text of several lines: newlines and tabs stay.
pub fn printable_lines(s: &str) -> String {
    written_out(s, &['\n', '\t'])
}

/// `v` as compact JSON in which every hidden character is a `\uXXXX` escape (a surrogate pair above U+FFFF):
/// serde_json escapes only below U+0020, and a reader that prints the JSON would pass the rest to the terminal.
/// The document stays valid and decodes to the same strings.
pub fn json_text(v: &Value) -> String {
    let mut out = String::new();
    for (c, written) in marked(&v.to_string()) {
        if written {
            let mut units = [0u16; 2];
            for u in c.encode_utf16(&mut units) {
                out.push_str(&format!("\\u{u:04x}"));
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn written_out(s: &str, keep: &[char]) -> String {
    marked(s).map(|(c, written)| if written && !keep.contains(&c) { c.escape_unicode().to_string() } else { c.to_string() }).collect()
}

/// Each character of `s` with whether it is written out: `hidden` ones, and the kept groups where they carry data.
/// - A joiner (U+200C, U+200D), variation selector (U+FE00–FE0F) or soft hyphen (U+00AD) that directly follows another
///   of them is written out: one alone shapes text, a run carries hidden data (a bit per joiner, four per selector),
///   and a soft hyphen between them would otherwise break the run. A joiner right after a selector that was kept
///   stays, as in real emoji sequences (❤️‍🔥).
/// - A joiner that directly follows an ASCII character, a whitespace character or U+2800 (a braille blank) is written
///   out: it means nothing there (an emoji joiner follows an emoji, a Persian non-joiner a Persian letter), and one
///   after each space would carry a bit per space. The selectors U+FE00–FE0D are `hidden` everywhere; only U+FE0E and
///   U+FE0F stay (keycaps, text and emoji presentation).
fn marked(s: &str) -> impl Iterator<Item = (char, bool)> + '_ {
    let (mut after_shaping, mut after_kept_selector, mut after_blank) = (false, false, false);
    s.chars().map(move |c| {
        let shaping = matches!(c, '\u{ad}' | '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}');
        let no_meaning = after_blank && matches!(c, '\u{200c}' | '\u{200d}');
        let written = hidden(c) || no_meaning || (shaping && after_shaping && !(c == '\u{200d}' && after_kept_selector));
        (after_shaping, after_kept_selector, after_blank) =
            (shaping, matches!(c, '\u{fe0e}' | '\u{fe0f}') && !written, c.is_ascii() || c.is_whitespace() || c == '\u{2800}');
        (c, written)
    })
}

/// `println!` for a line that holds stored text (a prompt, a reply, a command, a commit subject, a file's line, a
/// report): every hidden character written out, newlines and tabs kept.
macro_rules! say {
    ($($t:tt)*) => { println!("{}", $crate::transcript::printable_lines(&format!($($t)*))) };
}
pub(crate) use say;

/// The largest file a command reads whole: 8 MiB.
pub const MAX_INPUT_BYTES: u64 = 8 << 20;

/// A file's text, read through `take(limit + 1)` so a huge file is never held: more than `limit` bytes is refused,
/// and nothing is parsed.
pub fn read_capped(path: &std::path::Path, limit: u64) -> Result<String, String> {
    use std::io::Read;
    let io = |e: std::io::Error| format!("{}: {e}", path.display());
    let mut bytes = Vec::new();
    std::fs::File::open(path).map_err(io)?.take(limit + 1).read_to_end(&mut bytes).map_err(io)?;
    if bytes.len() as u64 > limit {
        return Err(format!("{} is over {limit} bytes", path.display()));
    }
    String::from_utf8(bytes).map_err(|_| format!("{} is not UTF-8", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    // Fixture lines copied from a real transcript on 2026-09-22 and redacted.
    const PROMPT: &str = r#"{"parentUuid":"3ad6d2f9","isSidechain":false,"promptId":"dfe16434","type":"user","message":{"role":"user","content":"the flutter sdk"},"uuid":"0a544b77","timestamp":"2026-09-21T12:09:44.110Z","permissionMode":"auto","origin":{"kind":"human"},"promptSource":"typed","entrypoint":"cli","cwd":"/Users/x/repos/demo-app","sessionId":"2860f747","version":"2.1.278","gitBranch":"main"}"#;
    const META: &str = r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"Base directory for this skill: /x"}]},"timestamp":"2026-09-21T12:09:45.000Z","cwd":"/Users/x/repos/demo-app"}"#;
    const TOOL_RESULT: &str = r#"{"type":"user","message":{"role":"user","content":[{"tool_use_id":"toolu_01","type":"tool_result","content":"ok"}]},"timestamp":"2026-09-21T12:09:46.000Z","cwd":"/Users/x/repos/demo-app"}"#;
    const REPLY: &str = r#"{"type":"assistant","timestamp":"2026-09-21T12:10:48.388Z","uuid":"4a8f2e8e","message":{"model":"claude-opus-5","role":"assistant","content":[{"type":"text","text":"I've read the ground.\nSecond line."},{"type":"tool_use","id":"toolu_02","name":"Edit","input":{"file_path":"/Users/x/repos/demo-app/docs/board.md","old_string":"a","new_string":"b"}},{"type":"tool_use","id":"toolu_03","name":"Bash","input":{"command":"ls"}}]}}"#;
    const ATTACHMENT: &str = r#"{"type":"attachment","attachment":{"type":"hook_success"},"timestamp":"2026-09-21T12:10:49.000Z"}"#;

    #[test]
    fn prompt_is_parsed_with_cwd_and_branch() {
        assert_eq!(
            parse_line(PROMPT),
            Some(Event::Prompt {
                ts: "2026-09-21T12:09:44.110Z".into(),
                cwd: Some("/Users/x/repos/demo-app".into()),
                branch: Some("main".into()),
                text: "the flutter sdk".into(),
                entrypoint: Some("cli".into()),
            })
        );
    }

    #[test]
    fn meta_and_tool_result_user_records_are_not_prompts() {
        assert_eq!(parse_line(META), None);
        assert_eq!(parse_line(TOOL_RESULT), None);
    }

    #[test]
    fn reply_keeps_last_text_edited_files_and_commands() {
        assert_eq!(
            parse_line(REPLY),
            Some(Event::Reply {
                ts: "2026-09-21T12:10:48.388Z".into(),
                text: Some("I've read the ground.\nSecond line.".into()),
                files: vec!["/Users/x/repos/demo-app/docs/board.md".into()],
                tools: vec!["Edit".into(), "Bash".into()],
                reads: vec![],
                commands: vec!["ls".into()],
            })
        );
    }

    #[test]
    fn vscode_prompts_are_text_block_lists_marked_human() {
        // Shapes from a3bc4bcd (a client Flutter app, VS Code extension, 2026-10-13).
        let prompt = r#"{"type":"user","entrypoint":"claude-vscode","promptSource":"sdk","turnOrigin":"human","timestamp":"2026-10-13T14:20:00.000Z","cwd":"/x","message":{"role":"user","content":[{"type":"text","text":"<ide_opened_file>The user opened the file /x/lib/a.dart</ide_opened_file>"},{"type":"text","text":"check the PROJ board for tickets assigned to me"}]}}"#;
        match classify(prompt) {
            Parsed::Event(Event::Prompt { text, entrypoint, .. }) => {
                assert_eq!(text, "check the PROJ board for tickets assigned to me");
                assert_eq!(entrypoint.as_deref(), Some("claude-vscode"));
            }
            other => panic!("{other:?}"),
        }
        let interrupted = r#"{"type":"user","entrypoint":"claude-vscode","timestamp":"2026-10-13T14:21:00.000Z","message":{"role":"user","content":[{"type":"text","text":"[Request interrupted by user]"}]}}"#;
        assert_eq!(classify(interrupted), Parsed::Ignored);
        let result = r#"{"type":"user","turnOrigin":"human","timestamp":"2026-10-13T14:22:00.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"t","content":"ok"},{"type":"text","text":"x"}]}}"#;
        assert_eq!(classify(result), Parsed::Ignored);
    }

    #[test]
    fn commands_are_bash_and_skills_with_secrets_redacted() {
        let r = r#"{"type":"assistant","timestamp":"2026-10-13T14:30:00.000Z","message":{"role":"assistant","content":[{"type":"tool_use","id":"a","name":"Bash","input":{"command":"TWG_CONFIG_DIR=~/.config/twg-acme twg login --site acme","description":"log in"}},{"type":"tool_use","id":"b","name":"Skill","input":{"skill":"building-cli-tools"}},{"type":"tool_use","id":"c","name":"Skill","input":{"skill":"gopola","args":"search twg"}},{"type":"tool_use","id":"d","name":"Bash","input":{"command":"curl -H 'Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345' x"}},{"type":"tool_use","id":"e","name":"Grep","input":{"pattern":"twg"}}]}}"#;
        match classify(r) {
            Parsed::Event(Event::Reply { commands, .. }) => assert_eq!(commands, vec![
                "TWG_CONFIG_DIR=~/.config/twg-acme twg login --site acme",
                "Skill building-cli-tools",
                "Skill gopola search twg",
                "curl -H 'Authorization: [redacted:bearer]' x",
            ]),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn other_records_and_garbage_are_skipped() {
        assert_eq!(classify(ATTACHMENT), Parsed::Ignored);
        assert_eq!(classify(META), Parsed::Ignored);
        assert_eq!(classify(TOOL_RESULT), Parsed::Ignored);
        assert_eq!(classify("not json"), Parsed::Unreadable);
        assert_eq!(classify(r#"{"type":"assistant","message":{"content":"legacy string"}}"#), Parsed::Unreadable);
        assert_eq!(parse_line(""), None);
    }

    #[test]
    fn titles_and_private_spans() {
        assert_eq!(classify(r#"{"type":"ai-title","aiTitle":"Reverse engineering platform version","sessionId":"x"}"#),
            Parsed::Event(Event::Title("Reverse engineering platform version".into())));
        assert_eq!(classify(r#"{"type":"ai-title","aiTitle":"Continue session","sessionId":"x"}"#), Parsed::Ignored);
        assert_eq!(strip_private("key <private>hunter2</private> done"), "key [private] done");
        assert_eq!(strip_private("a <PRIVATE>x\ny</PRIVATE> b <private>unterminated"), "a [private] b [private]");
        assert_eq!(strip_private("nothing here"), "nothing here");
        let p = r#"{"type":"user","message":{"role":"user","content":"token <private>abc</private>"},"timestamp":"2026-09-21T12:09:44.110Z"}"#;
        match classify(p) { Parsed::Event(Event::Prompt { text, .. }) => assert_eq!(text, "token [private]"), other => panic!("{other:?}") }
    }

    #[test]
    fn harness_tags_and_secrets() {
        assert_eq!(strip_private("do x <system-reminder>\nnoise\n</system-reminder> now"), "do x  now");
        assert_eq!(classify(r#"{"type":"user","message":{"role":"user","content":"<task-notification>\n<task-id>x</task-id>\n</task-notification>"},"timestamp":"2026-09-21T12:09:44.110Z"}"#), Parsed::Ignored);
        assert_eq!(classify(r#"{"type":"user","message":{"role":"user","content":"<private>all of it</private>"},"timestamp":"2026-09-21T12:09:44.110Z"}"#), Parsed::Ignored);
        assert_eq!(redact_secrets("key AKIAIOSFODNN7EXAMPLE and ghp_abcdefghijklmnopqrstuvwxyz0123456789 ok"), "key [redacted:aws-key] and [redacted:github-token] ok");
        assert_eq!(redact_secrets("Authorization: Bearer abcdefghijklmnopqrstuvwxyz012345"), "Authorization: [redacted:bearer]");
        assert_eq!(redact_secrets("demo-app-dev-key stays; sk-short stays"), "demo-app-dev-key stays; sk-short stays");
        let r = r#"{"type":"assistant","timestamp":"2026-09-21T12:10:48.388Z","message":{"role":"assistant","content":[{"type":"text","text":"read it"},{"type":"tool_use","id":"t","name":"Read","input":{"file_path":"/x/a.rs"}}]}}"#;
        match classify(r) { Parsed::Event(Event::Reply { reads, files, .. }) => { assert_eq!(reads, vec!["/x/a.rs"]); assert!(files.is_empty()); } other => panic!("{other:?}") }
    }

    #[test]
    fn throwaway_prompts() {
        assert!(is_throwaway_prompt("--continue"));
        assert!(is_throwaway_prompt("/clear"));
        assert!(is_throwaway_prompt("ok"));
        assert!(!is_throwaway_prompt("the flutter sdk"));
    }

    #[test]
    fn clip_respects_char_boundaries() {
        assert_eq!(clip("héllo wörld", 5), "héllo…");
        assert_eq!(clip("hi", 5), "hi");
    }

    #[test]
    fn printable_escapes_controls_and_bidi() {
        assert_eq!(printable("a\u{1b}[2Jb\u{202e}c\u{9b}d\te\u{61c}f"), "a\\u{1b}[2Jb\\u{202e}c\\u{9b}d\\u{9}e\\u{61c}f");
        assert_eq!(printable("naïve 🦀"), "naïve 🦀");
    }

    #[test]
    fn printable_writes_out_invisible_characters_and_keeps_the_ones_that_shape_text() {
        assert_eq!(printable("a\u{200b}b\u{e0041}c\u{e0100}d\u{3164}e"), "a\\u{200b}b\\u{e0041}c\\u{e0100}d\\u{3164}e");
        for added in ['\u{180b}', '\u{180f}', '\u{2065}', '\u{206a}', '\u{fff0}', '\u{1bca0}', '\u{1d173}', '\u{e0080}', '\u{e0fff}'] {
            assert_eq!(printable(&added.to_string()), added.escape_unicode().to_string());
        }
        for kept in ["❤\u{fe0f}", "👩\u{200d}💻", "\u{200c}", "\u{ad}"] {
            assert_eq!(printable(kept), kept);
        }
        assert_eq!(printable_lines("a\n\tb\u{1b}"), "a\n\tb\\u{1b}");
    }

    #[test]
    fn a_run_of_joiners_or_selectors_is_written_out_but_real_emoji_sequences_stay() {
        for kept in ["👨\u{200d}👩\u{200d}👧", "1\u{fe0f}\u{20e3}", "❤\u{fe0f}", "❤\u{fe0f}\u{200d}🔥", "👁\u{fe0f}\u{200d}🗨\u{fe0f}", "🏳\u{fe0f}\u{200d}🌈",
            "می\u{200c}خواهم", "co\u{ad}operate", "1\u{fe0e}", "\u{fe0f}"] {
            assert_eq!(printable(kept), kept);
            assert_eq!(json_text(&serde_json::json!(kept)), serde_json::json!(kept).to_string(), "{kept}");
        }
        assert_eq!(printable("a\u{200d}\u{200d}\u{200d}b"), "a\\u{200d}\\u{200d}\\u{200d}b", "after ASCII none stays");
        assert_eq!(printable("\u{fe0f}\u{fe0f}"), "\u{fe0f}\\u{fe0f}");
        // U+FE00–FE0D are written out wherever they stand, glyph variants included; U+FE0E and U+FE0F stay.
        assert_eq!(printable("😀\u{fe00}\u{fe01}\u{fe02}"), "😀\\u{fe00}\\u{fe01}\\u{fe02}");
        assert_eq!(printable("∩\u{fe00}艹\u{fe00}"), "∩\\u{fe00}艹\\u{fe00}");
        // A joiner after a selector that was kept stays; one after a selector inside a run does not, so a payload
        // that alternates the two leaks no more than the real pair.
        assert_eq!(printable("❤\u{fe0f}\u{200d}\u{fe0f}\u{200d}\u{fe0f}"), "❤\u{fe0f}\u{200d}\\u{fe0f}\\u{200d}\\u{fe0f}");
        assert_eq!(json_text(&serde_json::json!("a\u{200d}\u{200d}b")), "\"a\\u200d\\u200db\"");
    }

    /// Hidden data in the kept groups: a soft hyphen between the joiners or selectors of a run, a selector or joiner after
    /// each ASCII letter, a selector after each Cyrillic letter, and a selector or joiner after each blank (a no-break
    /// space, a braille blank). Nothing is left raw.
    #[test]
    fn soft_hyphens_and_selectors_after_ascii_carry_no_hidden_data() {
        let invisible = |c: char| matches!(c, '\u{ad}' | '\u{200c}' | '\u{200d}' | '\u{fe00}'..='\u{fe0f}');
        let raw = |s: &str| s.chars().filter(|&c| invisible(c)).count();
        for text in [
            "a\u{200c}\u{ad}\u{200d}\u{ad}\u{200c}\u{ad}\u{200d}b",                      // joiners split by soft hyphens
            "😀\u{fe01}\u{ad}\u{fe02}\u{ad}\u{fe03}\u{ad}\u{fe04}",                      // selectors split by soft hyphens
            "h\u{fe01}e\u{fe0a}l\u{fe03}l\u{fe0c}o\u{fe05}",                             // a selector after each ASCII letter
            "h\u{200d}e\u{200c}l\u{200d}l\u{200c}o",                                      // a joiner after each ASCII letter
            "x\u{a0}\u{fe01}\u{a0}\u{fe0a}\u{a0}\u{fe03}\u{a0}\u{fe0c}",                  // a selector after each no-break space
            "x\u{2800}\u{fe01}\u{2800}\u{fe0a}\u{2800}\u{fe03}",                          // after each braille blank
            "п\u{fe01}р\u{fe0a}и\u{fe03}",                                                // after each Cyrillic letter
            "x\u{a0}\u{200d}\u{a0}\u{200c}\u{a0}\u{200d}",                                // a joiner after each no-break space
        ] {
            assert_eq!(raw(&printable(text)), 0, "{text:?}");
            assert_eq!(raw(&json_text(&serde_json::json!(text))), 0, "{text:?}");
        }
        assert_eq!(printable("😀\u{fe01}\u{ad}\u{fe02}"), "😀\\u{fe01}\\u{ad}\\u{fe02}");
    }

    #[test]
    fn json_text_escapes_hidden_characters_and_decodes_to_the_same_strings() {
        let stored = "a\u{7f}b\u{9b}c\u{202e}d\u{e0041}e \"q\" \\ \n 👩\u{200d}💻 é";
        let v = serde_json::json!({stored: [stored, 1, null]});
        let text = json_text(&v);
        let bs = '\\';
        assert!(!text.chars().any(hidden), "{text}");
        assert!(text.contains(&format!("a{bs}u007fb{bs}u009bc{bs}u202ed{bs}udb40{bs}udc41e")), "{text}");
        assert!(text.contains("👩\u{200d}💻 é"), "visible characters stay as they are: {text}");
        assert_eq!(serde_json::from_str::<Value>(&text).unwrap(), v);
    }

    #[test]
    fn read_capped_refuses_a_file_over_the_limit() {
        let dir = std::env::temp_dir().join(format!("gopola-read-capped-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let text = dir.join("text");
        std::fs::write(&text, "0123456789a").unwrap();
        assert!(read_capped(&text, 10).unwrap_err().contains("is over 10 bytes"));
        assert_eq!(read_capped(&text, 11).unwrap(), "0123456789a");
        let bad = dir.join("bad");
        std::fs::write(&bad, [0xff, 0xfe]).unwrap();
        assert!(read_capped(&bad, 10).unwrap_err().contains("is not UTF-8"));
        assert!(read_capped(&dir.join("missing"), 10).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
