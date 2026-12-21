//! What `ask` reads: the text behind each search hit, split into the sentences that can be offered as an answer.
//!
//! Two checks guard the model file before llama.cpp loads it, and each guards something the other cannot.
//! `check_model_file` reads the header: llama.cpp trusts a header's counts and can abort the process on a bad one.
//! `check_stamp` proves the file is the one `ask --setup` hashed: hashing 639 MB costs about 2 s, so setup does it once
//! and records the file's size, mtime and inode, and every later load compares those and never hashes.

use crate::cmds::short_id;
use crate::embed::Hit;
use crate::transcript::read_capped;
use rusqlite::{Connection, OptionalExtension, params};
use std::io::Read;
use std::path::{Path, PathBuf};
#[cfg(target_os = "macos")]
use crate::cmds::{Opts, Res};
#[cfg(target_os = "macos")]
use crate::rerank::Scorer;

/// The reranker model, pinned to one Hugging Face commit: `ask --setup` downloads exactly these bytes.
pub const MODEL_FILE: &str = "qwen3-reranker-0.6b-q8_0.gguf";
pub const MODEL_SIZE: u64 = 639_153_184;
pub const MODEL_SHA256: &str = "22c9979ce4fbcdc5acdc310c6641c32797eff1aa980b8f7a2db8a8ea23429a48";
pub const MODEL_URL: &str = "https://huggingface.co/ggml-org/Qwen3-Reranker-0.6B-Q8_0-GGUF/resolve/a02f48bb4f057028298c21fa033da2b30d7742d5/qwen3-reranker-0.6b-q8_0.gguf";

/// Beside the database, so `GOPOLA_DB` moves the model with it.
pub fn model_path() -> PathBuf {
    crate::db::db_path().with_file_name(MODEL_FILE)
}

/// Whether `path` can be the model: present, the pinned size, a GGUF version 3 header. llama.cpp trusts a file's
/// header counts and can abort the process on a bad one, so every caller checks here before it loads the file. A
/// header says nothing about the rest of the bytes: `check_stamp` is what ties the file to the pinned hash.
pub fn check_model_file(path: &Path) -> Result<(), String> {
    let shown = path.display();
    let again = "run `gopola ask --setup` again";
    let size = match std::fs::metadata(path) {
        Ok(m) => m.len(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound =>
            return Err("the reranker model is not set up: run `gopola ask --setup` (downloads 639 MB from Hugging Face)".into()),
        Err(e) => return Err(format!("{shown}: {e}")),
    };
    if size != MODEL_SIZE {
        return Err(format!("{shown} is {size} bytes, not {MODEL_SIZE}: {again}"));
    }
    let mut header = [0u8; 8];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut header)).map_err(|e| format!("{shown}: {e}"))?;
    if header != *b"GGUF\x03\0\0\0" {
        return Err(format!("{shown} is not a GGUF version 3 file: {again}"));
    }
    Ok(())
}

/// Beside the model: the stamp that `ask --setup` writes once it has checked the file's sha256.
pub fn stamp_path(model: &Path) -> PathBuf {
    let mut name = model.file_name().unwrap_or_default().to_os_string();
    name.push(".checked");
    model.with_file_name(name)
}

/// A file's size, mtime (to the nanosecond) and inode: what moves when the file is rewritten or replaced.
fn stamp_text(m: &std::fs::Metadata) -> String {
    use std::os::unix::fs::MetadataExt;
    format!("size {} mtime {}.{:09} inode {}\n", m.size(), m.mtime(), m.mtime_nsec(), m.ino())
}

/// The stamp of whatever file is at `model` now.
fn stamp_of(model: &Path) -> Result<String, String> {
    std::fs::metadata(model).map(|m| stamp_text(&m)).map_err(|e| format!("{}: {e}", model.display()))
}

/// Writes `stamp` beside `model`: the stamp that `sha256_of` took from the file it hashed.
fn write_stamp(model: &Path, stamp: &str) -> Result<(), String> {
    let path = stamp_path(model);
    std::fs::write(&path, stamp).map_err(|e| format!("{}: {e}", path.display()))
}

/// Refuses a model that `ask --setup` has not checked, or that has changed since. It reads one small file and does one
/// `stat`; it never hashes. A change in place that keeps the mtime is not caught.
pub fn check_stamp(model: &Path) -> Result<(), String> {
    let stamp = stamp_path(model);
    if !stamp.exists() {
        return Err("the reranker model has not been checked by this version of gopola: run `gopola ask --setup` (it checks the file you have, about 2 s; nothing is downloaded when it is right)".into());
    }
    match read_capped(&stamp, 256) {
        Ok(have) if have == stamp_of(model)? => Ok(()),
        _ => Err(format!("{} changed since `gopola ask --setup` checked it: run `gopola ask --setup` again", model.display())),
    }
}

/// Stamps the file when its sha256 is `sha256`; says whether it did.
#[cfg(target_os = "macos")]
fn hash_and_stamp(model: &Path, sha256: &str) -> Result<bool, String> {
    let file = std::fs::File::open(model).map_err(|e| format!("{}: {e}", model.display()))?;
    let (hash, stamp) = sha256_of(file, model)?;
    if hash != sha256 {
        // A file just proved wrong keeps no stamp from an earlier check.
        match std::fs::remove_file(stamp_path(model)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(format!("{}: {e}", stamp_path(model).display())),
            _ => return Ok(false),
        }
    }
    write_stamp(model, &stamp)?;
    Ok(true)
}

/// The sha256 of an open file, as `/usr/bin/shasum` prints it, and the stamp of that same file, taken from its handle
/// before the bytes are read: a file swapped into the path meanwhile is not the one that was hashed. The file goes in on
/// stdin: given a path, shasum escapes a name that holds a backslash or a newline and puts a `\` before the hash.
/// `path` names the file in messages.
#[cfg(target_os = "macos")]
fn sha256_of(file: std::fs::File, path: &Path) -> Result<(String, String), String> {
    let stamp = stamp_text(&file.metadata().map_err(|e| format!("{}: {e}", path.display()))?);
    let out = std::process::Command::new("/usr/bin/shasum").args(["-a", "256", "-"]).stdin(file).output()
        .map_err(|e| format!("could not run /usr/bin/shasum: {e}"))?;
    let text = String::from_utf8_lossy(&out.stdout);
    match text.split_whitespace().next() {
        Some(h) if out.status.success() && h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()) => Ok((h.to_ascii_lowercase(), stamp)),
        _ => Err(format!("/usr/bin/shasum gave no sha256 for {}: {}", path.display(), String::from_utf8_lossy(&out.stderr).trim())),
    }
}

/// Moves a finished download to `dest` when it has the pinned size and hash; otherwise removes it and installs nothing.
#[cfg(target_os = "macos")]
fn verify_and_place(part: &Path, dest: &Path, size: u64, sha256: &str) -> Result<(), String> {
    let refuse = |why: String| { let _ = std::fs::remove_file(part); Err(format!("{why}; nothing was installed")) };
    // One handle gives the size, the hash and the stamp: the file that was checked is the file that is stamped.
    let opened = std::fs::File::open(part).and_then(|f| f.metadata().map(|m| (f, m.len())));
    let (file, got) = match opened {
        Ok(opened) => opened,
        Err(e) => return refuse(format!("{}: {e}", part.display())),
    };
    if got != size {
        return refuse(format!("{} is {got} bytes, not {size}", part.display()));
    }
    let (hash, stamp) = match sha256_of(file, part) {
        Ok(hashed) => hashed,
        Err(e) => return refuse(e),
    };
    if hash != sha256 {
        return refuse(format!("{} has sha256 {hash}, not {sha256}", part.display()));
    }
    std::fs::rename(part, dest).or_else(|e| refuse(format!("could not move {} to {}: {e}", part.display(), dest.display())))?;
    write_stamp(dest, &stamp)
}

/// `ask --setup`: downloads the pinned model beside the database, and checks size and sha256 before it is placed. A
/// file already there is hashed once and stamped, so every later `ask` can compare the stamp instead.
#[cfg(target_os = "macos")]
pub fn setup(o: &Opts) -> Res {
    use crate::transcript::json_text;
    let path = model_path();
    let report = |downloaded: bool| if o.json {
        println!("{}", json_text(&serde_json::json!({"model": path.display().to_string(), "bytes": MODEL_SIZE, "sha256": MODEL_SHA256, "downloaded": downloaded})));
    };
    if check_model_file(&path).is_ok() && hash_and_stamp(&path, MODEL_SHA256)? {
        report(false);
        if !o.json { println!("reranker already set up: {}", crate::transcript::printable(&path.display().to_string())) }
        return Ok(());
    }
    if let Some(dir) = path.parent() { std::fs::create_dir_all(dir)? }
    let mut part = path.clone().into_os_string();
    part.push(".part");
    let part = PathBuf::from(part);
    let status = std::process::Command::new("/usr/bin/curl")
        .args(["-q", "--fail", "--location", "--show-error", "--progress-bar", "--proto", "=https", "--proto-redir", "=https",
            "--max-redirs", "5", "--max-filesize", &MODEL_SIZE.to_string(), "--output"])
        .arg(&part).arg(MODEL_URL)
        .stdin(std::process::Stdio::null())
        .status().map_err(|e| format!("could not run /usr/bin/curl: {e}"))?;
    if !status.success() {
        let _ = std::fs::remove_file(&part);
        return Err(format!("curl exited {}; nothing was installed", status.code().map_or("by a signal".into(), |c| c.to_string())).into());
    }
    verify_and_place(&part, &path, MODEL_SIZE, MODEL_SHA256)?;
    report(true);
    if !o.json { println!("reranker ready: {} (639 MB, sha256 {}…)", crate::transcript::printable(&path.display().to_string()), &MODEL_SHA256[..8]) }
    Ok(())
}

/// How many search hits `ask` reads.
pub const HITS: usize = 8;
/// The most characters of a turn's prompt, and of its closing block, that go to the reranker.
pub const CLIP: usize = 600;
/// The most sentences taken from one document.
pub const MAX_SENTENCES: usize = 300;

/// One hit's text. A turn hit carries its session and turn number and the prompt and closing block behind it; any other
/// hit (a commit, a summary) is its snippet. `ask` reads a turn's closing block, not its whole reply: with every text
/// block joined (0.21.1), the reranker and the key sentence lost to the narration before the answer (eval ask, rule A:
/// right first turn 17/60 and key sentence 9/27 on the whole reply, 20/60 and 17/29 on the closing block).
pub struct Doc {
    pub label: String,
    pub turn: Option<(String, i64)>,
    pub text: String,
    /// A turn's prompt, a space and its closing block, whole; empty for any other hit.
    pub full: String,
    /// A turn's closing block (its last text, else its reply); empty for any other hit.
    pub last: String,
}

pub fn docs(c: &Connection, rows: &[(Hit, &'static str)]) -> rusqlite::Result<Vec<Doc>> {
    rows.iter().map(|((kind, r, _, _, snippet), _)| {
        let turn = match (kind.as_str(), r.split_once(':')) {
            ("prompt" | "reply" | "command" | "turn", Some((id, n))) => n.parse::<i64>().ok().map(|n| (id.to_string(), n)),
            _ => None,
        };
        let row = match &turn {
            Some((id, n)) => c.query_row("select prompt, coalesce(last_text, reply) from turns where session_id = ?1 and n = ?2", params![id, n],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?.unwrap_or_default()))).optional()?,
            None => None,
        };
        Ok(match (turn, row) {
            (Some((id, n)), Some((prompt, last))) =>
                Doc { label: format!("{}:{n}", short_id(&id)), text: document(&prompt, &last), full: format!("{prompt} {last}"), last, turn: Some((id, n)) },
            _ => Doc { label: format!("{kind}-{}", r.chars().take(12).collect::<String>()), turn: None, text: snippet.clone(), full: String::new(), last: String::new() },
        })
    }).collect()
}

/// A turn as the reranker reads it: the prompt and the closing block, each cut to `CLIP` characters.
pub fn document(prompt: &str, closing: &str) -> String {
    let cut = |s: &str| s.chars().take(CLIP).collect::<String>();
    format!("User: {}\nAssistant: {}", cut(prompt), cut(closing))
}

/// Python's `str.isspace`: Unicode white space plus U+001C to U+001F.
fn space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// `re.split(r"(?<=[.!?])\s+|\n+", text)` with the parts trimmed and the empty ones dropped, at most `MAX_SENTENCES`.
/// The research scripts split this way; the `regex` crate has no look-behind.
pub fn sentences(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut start, mut skip_to, mut prev) = (0, 0, ' ');
    for (i, c) in text.char_indices() {
        if i >= skip_to {
            let run: Option<fn(char) -> bool> =
                if space(c) && ".!?".contains(prev) { Some(space) } else if c == '\n' { Some(|c| c == '\n') } else { None };
            if let Some(in_run) = run {
                skip_to = text[i..].find(|c| !in_run(c)).map_or(text.len(), |k| i + k);
                parts.push(&text[start..i]);
                start = skip_to;
            }
        }
        prev = c;
    }
    parts.push(&text[start..]);
    parts.into_iter().map(|p| p.trim_matches(space)).filter(|p| !p.is_empty()).take(MAX_SENTENCES).collect()
}

/// Which sentences of a document are offered to the reranker as an answer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Rule {
    /// 12 to 300 characters, and no double quote.
    QuoteFilter,
    /// 12 to 300 characters.
    Length,
    /// Every sentence.
    All,
}

pub const RULES: [Rule; 3] = [Rule::QuoteFilter, Rule::Length, Rule::All];

pub fn offered(s: &str, rule: Rule) -> bool {
    let long_enough = (12..=300).contains(&s.chars().count());
    match rule {
        Rule::QuoteFilter => long_enough && !s.contains(['"', '“', '”']),
        Rule::Length => long_enough,
        Rule::All => true,
    }
}

/// What `ask` does when the best hit is not a turn (a commit, a summary).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum NonTurn {
    /// The question has no answer in the history.
    NotFound,
    /// The best-scoring turn answers it.
    BestTurn,
}

/// The score a candidate turn must reach to answer: the cut that maximised right answers minus wrong citations on
/// the eval set, because a wrong citation costs more than not found.
pub const THRESHOLD: f32 = 0.99659204;
/// Offering every sentence scored 18 of 31 right, the same as the length filter and above the quote filter (13 of
/// 31); with a tie, the rule with no filter wins.
pub const RULE: Rule = Rule::All;
/// "Not found" when the best hit is not a turn: it left 42 good outcomes minus wrong first citations on the eval
/// set, against 39 for answering with the best turn.
pub const NON_TURN: NonTurn = NonTurn::NotFound;

/// What the reranker made of the hits. A `None` score is a text over one batch, which is not scored.
pub struct Ranked {
    /// One per doc, in doc order.
    pub scores: Vec<Option<f32>>,
    /// The best-scoring doc, and the best-scoring turn: the same doc whenever the top hit is a turn.
    pub top: Option<usize>,
    pub best_turn: Option<usize>,
    /// The sentences of the turn that `SentencesOf` named, each with its score; empty when it named none.
    pub sentences: Vec<(String, Option<f32>)>,
    pub rerank_secs: f64,
}

/// The index of the highest score, the first of equals; unscored entries never win.
fn argmax(scores: impl Iterator<Item = Option<f32>>) -> Option<usize> {
    scores.enumerate().filter_map(|(i, s)| s.map(|s| (i, s)))
        .fold(None, |best, (i, s)| match best { Some((_, b)) if s <= b => best, _ => Some((i, s)) })
        .map(|(i, _)| i)
}

/// The best-scoring doc and the best-scoring turn.
fn tops(scores: &[Option<f32>], docs: &[Doc]) -> (Option<usize>, Option<usize>) {
    (argmax(scores.iter().copied()),
     argmax(docs.iter().zip(scores).map(|(d, s)| if d.turn.is_some() { *s } else { None })))
}

/// Which turn's sentences are scored after the hits.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SentencesOf {
    /// The best-scoring turn, whatever its score: the eval measures it.
    BestTurn,
    /// The turn `ask` cites, when there is one: a turn that is not cited has no sentence printed.
    Answer,
}

/// A turn's sentences as offered to the reranker: the first `MAX_SENTENCES`, except that when the cap may have cut the
/// text, the closing block's sentences replace the last ones kept, so the closing block is never dropped.
pub fn offered_sentences<'a>(full: &'a str, last: &'a str) -> Vec<&'a str> {
    let mut s = sentences(full);
    if s.len() == MAX_SENTENCES {
        let tail = sentences(last);
        s.truncate(MAX_SENTENCES - tail.len());
        s.extend(tail);
    }
    s
}

/// Scores each hit's text with `score`, then the sentences of the turn that `of` names.
pub fn rank_with(mut score: impl FnMut(&str) -> Result<Option<f32>, String>, docs: &[Doc], of: SentencesOf) -> Result<Ranked, String> {
    let start = std::time::Instant::now();
    let scores = docs.iter().map(|d| score(&d.text)).collect::<Result<Vec<_>, _>>()?;
    let (top, best_turn) = tops(&scores, docs);
    let mut r = Ranked { scores, top, best_turn, sentences: Vec::new(), rerank_secs: 0.0 };
    let target = match of {
        SentencesOf::BestTurn => r.best_turn,
        SentencesOf::Answer => answer_index(&r, NON_TURN, THRESHOLD),
    };
    if let Some(i) = target {
        r.sentences = offered_sentences(&docs[i].full, &docs[i].last).into_iter().map(|t| Ok((t.to_string(), score(t)?))).collect::<Result<_, String>>()?;
    }
    r.rerank_secs = start.elapsed().as_secs_f64();
    Ok(r)
}

#[cfg(target_os = "macos")]
pub fn rank(s: &mut Scorer, q: &str, docs: &[Doc], of: SentencesOf) -> Result<Ranked, String> {
    rank_with(|t| s.score(q, t), docs, of)
}

/// The turn that may answer: the top hit when it is a turn, else what the non-turn rule says.
pub fn candidate(r: &Ranked, rule: NonTurn) -> Option<usize> {
    if r.top == r.best_turn { r.top } else if rule == NonTurn::BestTurn { r.best_turn } else { None }
}

/// The candidate, when its score reaches the threshold.
pub fn answer_index(r: &Ranked, rule: NonTurn, threshold: f32) -> Option<usize> {
    candidate(r, rule).filter(|&i| r.scores[i].is_some_and(|s| s >= threshold))
}

/// The best-scoring sentence the rule offers.
pub fn best_sentence(r: &Ranked, rule: Rule) -> Option<&str> {
    argmax(r.sentences.iter().map(|(t, s)| if offered(t, rule) { *s } else { None })).map(|i| r.sentences[i].0.as_str())
}

/// What `ask` prints: the cited turn as `(ref, session, turn)` with the key sentence, or "not found" when there is
/// none. Everything that came from a transcript goes through `printable`, so the output holds no control byte.
pub fn render(answer: Option<(&str, &str, i64)>, sentence: Option<&str>, score: Option<f32>, json: bool) -> String {
    use crate::transcript::printable;
    let sentence = sentence.map(printable);
    match (answer, json) {
        (Some((label, session, n)), true) => serde_json::json!({"found": true, "ref": printable(label), "session": printable(session),
            "turn": n, "sentence": sentence, "score": score}).to_string(),
        (None, true) => serde_json::json!({"found": false, "ref": null, "session": null, "turn": null, "sentence": null, "score": score}).to_string(),
        (Some((label, ..)), false) => match sentence {
            Some(s) => format!("{}  {s}", printable(label)),
            None => printable(label),
        },
        (None, false) => "not found".into(),
    }
}

/// `ask <question>`: the turn that answers it and its key sentence, or "not found".
#[cfg(target_os = "macos")]
pub fn ask(o: &Opts, q: &str) -> Res {
    let model = model_path();
    check_model_file(&model)?;
    check_stamp(&model)?;
    let reranker = crate::rerank::load(&model)?;
    let mut scorer = reranker.scorer()?;
    if !scorer.fits(q) {
        return Err("the question is too long to score".into());
    }
    let c = crate::db::open()?;
    let found = crate::cmds::search_rows(&c, &Opts { n: HITS, ..Default::default() }, q, o.project.as_deref().unwrap_or("all"),
        o.since.as_deref().unwrap_or(""), o.until.as_deref().unwrap_or("9999"))?;
    if let Some(note) = &found.note {
        eprintln!("{}", crate::transcript::printable(note));
    }
    let docs = docs(&c, &found.rows)?;
    let r = rank(&mut scorer, q, &docs, SentencesOf::Answer)?;
    let answer = answer_index(&r, NON_TURN, THRESHOLD).and_then(|i| docs[i].turn.as_ref().map(|t| (i, t)));
    let score = answer.map(|(i, _)| i).or(r.top).and_then(|i| r.scores[i]);
    let cited = answer.map(|(i, (session, n))| (docs[i].label.as_str(), session.as_str(), *n));
    println!("{}", render(cited, best_sentence(&r, RULE), score, o.json));
    crate::db::log_usage(&c, "ask", q, answer.is_some() as i64);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_split_as_the_research_scripts_split() {
        assert_eq!(sentences("Done. Next step?  Yes!\nok"), ["Done.", "Next step?", "Yes!", "ok"]);
        assert_eq!(sentences("a\n\n  b. c"), ["a", "b.", "c"]);
        assert_eq!(sentences("v1.2 is out.\u{a0}Then"), ["v1.2 is out.", "Then"]);
        assert_eq!(sentences("line one\nline two. \n\n three"), ["line one", "line two.", "three"]);
        assert_eq!(sentences("x.\u{1c}y"), ["x.", "y"]); // Python counts U+001C as whitespace
        assert_eq!(sentences("say \"hi\". e.g. this"), ["say \"hi\".", "e.g.", "this"]);
    }

    #[test]
    fn only_the_first_300_sentences_are_kept() {
        let text = "s.\n".repeat(400);
        let s = sentences(&text);
        assert_eq!(s.len(), MAX_SENTENCES);
        assert_eq!(s[0], "s.");
    }

    #[test]
    fn offered_follows_each_rule() {
        let rules = |s: &str| RULES.map(|r| offered(s, r));
        assert_eq!(rules("Yes."), [false, false, true]);
        assert_eq!(rules("say \"hi\" now"), [false, true, true]); // 12 chars, one quote
        assert_eq!(rules(&"a".repeat(301)), [false, false, true]);
        assert_eq!(rules("a plain sentence of exactly forty chars."), [true, true, true]);
    }

    #[test]
    fn document_cuts_on_chars() {
        let d = document(&"é".repeat(601), &"ü".repeat(601));
        assert_eq!(d, format!("User: {}\nAssistant: {}", "é".repeat(600), "ü".repeat(600)));
    }

    #[test]
    fn docs_label_turns_and_keep_other_hits_as_snippets() {
        let c = Connection::open_in_memory().unwrap();
        c.execute("create table turns (session_id text, n integer, prompt text, reply text, last_text text)", []).unwrap();
        c.execute("insert into turns values ('aaaaaaaa-0000-0000-0000-000000000001', 3, 'the prompt', NULL, NULL)", []).unwrap();
        let hit = |kind: &str, r: &str, snippet: &str| ((kind.into(), r.into(), "p".into(), "2026-01-01".into(), snippet.into()), "words");
        let rows = [
            hit("reply", "aaaaaaaa-0000-0000-0000-000000000001:00000003", "the [prompt]"),
            hit("commit", "0123456789abcdef", "fix [cookie]…"),
            hit("turn", "bbbbbbbb-0000-0000-0000-000000000002:00000001", "gone"),
            hit("observation", "42", "a note"),
        ];
        let d = docs(&c, &rows).unwrap();
        assert_eq!(d.iter().map(|d| d.label.as_str()).collect::<Vec<_>>(),
            ["aaaaaaaa:3", "commit-0123456789ab", "turn-bbbbbbbb-000", "observation-42"]);
        assert_eq!(d[0].turn, Some(("aaaaaaaa-0000-0000-0000-000000000001".into(), 3)));
        assert_eq!(d[0].text, "User: the prompt\nAssistant: ");
        assert_eq!(d[0].full, "the prompt ");
        assert_eq!((d[1].turn.clone(), d[1].text.as_str(), d[1].full.as_str(), d[1].last.as_str()), (None, "fix [cookie]…", "", ""));
        assert_eq!((d[2].turn.clone(), d[2].text.as_str()), (None, "gone"));
    }

    #[test]
    fn a_turns_closing_block_is_its_last_text_else_its_reply() {
        let c = Connection::open_in_memory().unwrap();
        c.execute("create table turns (session_id text, n integer, prompt text, reply text, last_text text)", []).unwrap();
        c.execute("insert into turns values ('aaaaaaaa-0000-0000-0000-000000000001', 1, 'p', 'the whole reply', 'the closing block')", []).unwrap();
        c.execute("insert into turns values ('aaaaaaaa-0000-0000-0000-000000000001', 2, 'p', 'only a reply', NULL)", []).unwrap();
        let hit = |n: &str| (("reply".into(), format!("aaaaaaaa-0000-0000-0000-000000000001:{n}"), "p".into(), "2026-01-01".into(), "s".into()), "words");
        let d = docs(&c, &[hit("1"), hit("2")]).unwrap();
        assert_eq!((d[0].last.as_str(), d[1].last.as_str()), ("the closing block", "only a reply"));
        assert_eq!((d[0].text.as_str(), d[0].full.as_str()), ("User: p\nAssistant: the closing block", "p the closing block"),
            "the reranker and the key sentence read the closing block, not the whole reply");
        assert_eq!((d[1].text.as_str(), d[1].full.as_str()), ("User: p\nAssistant: only a reply", "p only a reply"));
    }

    fn doc(turn: bool) -> Doc {
        Doc { label: String::new(), turn: turn.then(|| ("s".into(), 1)), text: String::new(), full: String::new(), last: String::new() }
    }

    fn ranked(scores: &[Option<f32>], top: Option<usize>, best_turn: Option<usize>) -> Ranked {
        Ranked { scores: scores.to_vec(), top, best_turn, sentences: Vec::new(), rerank_secs: 0.0 }
    }

    #[test]
    fn a_non_turn_top_follows_the_non_turn_rule() {
        // A commit scores 0.99 and the best turn 0.97.
        let r = ranked(&[Some(0.99), Some(0.97)], Some(0), Some(1));
        assert_eq!(candidate(&r, NonTurn::NotFound), None);
        assert_eq!(candidate(&r, NonTurn::BestTurn), Some(1));
        assert_eq!(answer_index(&r, NonTurn::NotFound, 0.95), None);
        assert_eq!(answer_index(&r, NonTurn::BestTurn, 0.95), Some(1));
        assert_eq!(answer_index(&r, NonTurn::BestTurn, 0.98), None);
        // A turn on top is the candidate under both rules.
        let r = ranked(&[Some(0.97), Some(0.99)], Some(1), Some(1));
        assert_eq!([NonTurn::NotFound, NonTurn::BestTurn].map(|n| candidate(&r, n)), [Some(1), Some(1)]);
        // No hit scored: nothing to answer with.
        let r = ranked(&[None], None, None);
        assert_eq!([NonTurn::NotFound, NonTurn::BestTurn].map(|n| answer_index(&r, n, 0.0)), [None, None]);
    }

    #[test]
    fn a_top_score_under_the_threshold_is_not_found() {
        let r = ranked(&[Some(0.94)], Some(0), Some(0));
        assert_eq!(answer_index(&r, NonTurn::NotFound, 0.95), None);
        let r = ranked(&[Some(0.95)], Some(0), Some(0));
        assert_eq!(answer_index(&r, NonTurn::NotFound, 0.95), Some(0), "a score equal to the threshold answers");
    }

    #[test]
    fn ties_go_to_the_first() {
        let docs = [doc(false), doc(true), doc(true)];
        assert_eq!(tops(&[Some(0.5), Some(0.5), Some(0.5)], &docs), (Some(0), Some(1)));
        assert_eq!(tops(&[Some(0.4), Some(0.9), Some(0.9)], &docs), (Some(1), Some(1)));
        assert_eq!(tops(&[None, None, None], &docs), (None, None));
        let mut r = ranked(&[], None, None);
        r.sentences = vec![("First one here.".into(), Some(0.8)), ("Second one here.".into(), Some(0.8))];
        assert_eq!(best_sentence(&r, Rule::All), Some("First one here."));
    }

    #[test]
    fn best_sentence_skips_unscored_and_unoffered() {
        let mut r = ranked(&[], None, None);
        r.sentences = vec![
            ("Too long to score at all.".into(), None),
            ("ok".into(), Some(0.99)),
            ("A sentence with a \"quote\" in it.".into(), Some(0.98)),
            ("A plain sentence is offered.".into(), Some(0.5)),
        ];
        assert_eq!(best_sentence(&r, Rule::All), Some("ok"));
        assert_eq!(best_sentence(&r, Rule::Length), Some("A sentence with a \"quote\" in it."));
        assert_eq!(best_sentence(&r, Rule::QuoteFilter), Some("A plain sentence is offered."));
        r.sentences.truncate(1);
        assert_eq!(best_sentence(&r, Rule::All), None);
    }

    #[test]
    fn render_prints_each_form() {
        let cited = Some(("cccccccc:1", "cccccccc-0000-0000-0000-000000000003", 1));
        assert_eq!(render(cited, Some("Use port 8095."), Some(0.999), false), "cccccccc:1  Use port 8095.");
        assert_eq!(render(cited, None, Some(0.999), false), "cccccccc:1");
        assert_eq!(render(None, Some("Use port 8095."), Some(0.5), false), "not found");
        let v = |s: String| serde_json::from_str::<serde_json::Value>(&s).unwrap();
        assert_eq!(v(render(cited, Some("Use port 8095."), Some(0.5), true)), serde_json::json!({"found": true, "ref": "cccccccc:1",
            "session": "cccccccc-0000-0000-0000-000000000003", "turn": 1, "sentence": "Use port 8095.", "score": 0.5}));
        assert_eq!(v(render(None, Some("Use port 8095."), None, true)), serde_json::json!({"found": false, "ref": null,
            "session": null, "turn": null, "sentence": null, "score": null}));
    }

    #[test]
    fn render_prints_an_escape_sequence_inert() {
        let cited = Some(("cc\u{1b}[31m:1", "cc\u{202e}cc", 1));
        let sentence = Some("Use port \u{1b}[2J8095\u{7} now.");
        for json in [false, true] {
            let out = render(cited, sentence, Some(0.9), json);
            assert!(!out.chars().any(|c| c.is_control() || c == '\u{202e}'), "json {json}: {out:?}");
            let text = if json { serde_json::from_str::<serde_json::Value>(&out).unwrap()["sentence"].as_str().unwrap().to_string() } else { out };
            assert!(text.contains("Use port \\u{1b}[2J8095\\u{7} now."), "json {json}: {text}");
        }
        assert!(render(cited, sentence, None, false).starts_with("cc\\u{1b}[31m:1  "));
        let json = serde_json::from_str::<serde_json::Value>(&render(cited, sentence, None, true)).unwrap();
        assert_eq!((json["ref"].as_str(), json["session"].as_str()), (Some("cc\\u{1b}[31m:1"), Some("cc\\u{202e}cc")));
    }

    /// Stamps the file that is at `model` now.
    fn stamp_now(model: &std::path::Path) {
        write_stamp(model, &stamp_of(model).unwrap()).unwrap();
    }

    /// A fresh, empty folder for one test.
    fn scratch(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("gopola-ask-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn model_file_checks() {
        let dir = scratch("model-file-checks");
        let again = "run `gopola ask --setup` again";
        let path = dir.join(MODEL_FILE);
        let shown = path.display();

        assert_eq!(check_model_file(&path), Err("the reranker model is not set up: run `gopola ask --setup` (downloads 639 MB from Hugging Face)".into()));

        std::fs::write(&path, b"GGUF").unwrap();
        assert_eq!(check_model_file(&path), Err(format!("{shown} is 4 bytes, not 639153184: {again}")));

        let sparse = std::fs::File::create(&path).unwrap();
        sparse.set_len(MODEL_SIZE).unwrap();
        assert_eq!(check_model_file(&path), Err(format!("{shown} is not a GGUF version 3 file: {again}")));

        std::fs::write(&path, b"GGUF\x03\0\0\0").unwrap();
        std::fs::OpenOptions::new().write(true).open(&path).unwrap().set_len(MODEL_SIZE).unwrap();
        assert_eq!(check_model_file(&path), Ok(()));

        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    fn shasum(path: &Path) -> String {
        let out = std::process::Command::new("/usr/bin/shasum").args(["-a", "256"]).arg(path).output().unwrap();
        String::from_utf8(out.stdout).unwrap().split_whitespace().next().unwrap().to_string()
    }

    /// A `.part` file of invented bytes beside a destination, and the hash `shasum` gives the bytes.
    #[cfg(target_os = "macos")]
    fn placement(name: &str) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf, String) {
        let dir = scratch(name);
        let (part, dest) = (dir.join("model.gguf.part"), dir.join("model.gguf"));
        std::fs::write(&part, b"invented model bytes").unwrap();
        let hash = shasum(&part);
        (dir, part, dest, hash)
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_good_file_is_placed() {
        let (dir, part, dest, hash) = placement("good-file");
        verify_and_place(&part, &dest, 20, &hash).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"invented model bytes");
        assert!(!part.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_wrong_hash_places_nothing() {
        let (dir, part, dest, hash) = placement("wrong-hash");
        let other = "0".repeat(64);
        let e = verify_and_place(&part, &dest, 20, &other).unwrap_err();
        assert!(e.contains(&hash) && e.contains(&other), "{e}");
        assert!(!dest.exists() && !part.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_wrong_size_places_nothing() {
        let (dir, part, dest, hash) = placement("wrong-size");
        let e = verify_and_place(&part, &dest, 21, &hash).unwrap_err();
        assert!(e.contains("is 20 bytes, not 21"), "{e}");
        assert!(!dest.exists() && !part.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_shasum_places_nothing_and_leaves_no_part() {
        use std::os::unix::fs::PermissionsExt;
        let (dir, part, dest, hash) = placement("shasum-fails");
        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o000)).unwrap(); // gopola cannot open it
        let e = verify_and_place(&part, &dest, 20, &hash).unwrap_err();
        assert!(e.contains("Permission denied") && e.ends_with("; nothing was installed"), "{e}");
        assert!(!dest.exists() && !part.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_failed_move_leaves_no_part() {
        let (dir, part, _, hash) = placement("move-fails");
        let dest = dir.join("no-such-folder").join("model.gguf");
        let e = verify_and_place(&part, &dest, 20, &hash).unwrap_err();
        assert!(e.contains("could not move") && e.ends_with("; nothing was installed"), "{e}");
        assert!(!dest.exists() && !part.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn sha256_of_reads_a_path_with_a_backslash_and_a_newline() {
        let dir = std::env::temp_dir().join(format!("gopola-sha-{}", std::process::id())).join("a\\b\nc");
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("model");
        std::fs::write(&f, "abc").unwrap();
        let hash = sha256_of(std::fs::File::open(&f).unwrap(), &f).map(|(hash, _)| hash);
        assert_eq!(hash.as_deref(), Ok("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        std::fs::remove_dir_all(dir.parent().unwrap()).unwrap(); // the test's own folder, never the temp root
    }

    /// The path is a name, not the file: a file renamed over it after the open is not the one that was hashed.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_stamp_describes_the_file_that_was_hashed_not_the_one_at_the_path() {
        let dir = scratch("stamp-handle");
        let (model, other) = (dir.join("model.gguf"), dir.join("other.gguf"));
        std::fs::write(&model, "abc").unwrap();
        let file = std::fs::File::open(&model).unwrap();
        std::fs::write(&other, "a longer file than abc").unwrap();
        std::fs::rename(&other, &model).unwrap();
        let (hash, stamp) = sha256_of(file, &model).unwrap();
        assert_eq!(hash, "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert!(stamp.starts_with("size 3 "), "{stamp}");
        assert_ne!(stamp, stamp_of(&model).unwrap(), "the file at the path now is another one");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Each change below moves one field of the stamp and nothing else, so each field is proven to count.
    #[test]
    fn a_stamp_holds_until_the_file_changes_or_is_replaced() {
        use std::io::Write;
        use std::time::{Duration, SystemTime, UNIX_EPOCH};
        let dir = scratch("stamp");
        let m = dir.join("model.gguf");
        std::fs::write(&m, b"model bytes").unwrap();
        assert!(check_stamp(&m).unwrap_err().contains("run `gopola ask --setup`"), "no stamp");
        stamp_now(&m);
        assert_eq!(check_stamp(&m), Ok(()));
        let changed = |why: &str| assert!(check_stamp(&m).is_err_and(|e| e.contains("changed since `gopola ask --setup` checked it")), "{why}");
        let mtime = |p: &std::path::Path| std::fs::metadata(p).unwrap().modified().unwrap();
        let set_mtime = |p: &std::path::Path, t: SystemTime| std::fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
        // The size alone: one byte more, the mtime put back, the same inode.
        let t0 = mtime(&m);
        std::fs::OpenOptions::new().append(true).open(&m).unwrap().write_all(b"x").unwrap();
        set_mtime(&m, t0);
        changed("size");
        // The seconds of the mtime alone.
        stamp_now(&m);
        set_mtime(&m, t0 + Duration::from_secs(5));
        changed("mtime seconds");
        // The nanoseconds alone: the same second, another nanosecond (a rewrite within one second).
        stamp_now(&m);
        let d = mtime(&m).duration_since(UNIX_EPOCH).unwrap();
        set_mtime(&m, UNIX_EPOCH + Duration::new(d.as_secs(), if d.subsec_nanos() == 7 { 8 } else { 7 }));
        changed("mtime nanoseconds");
        // The inode alone: a copy with the same size and mtime renamed over it.
        stamp_now(&m);
        let other = dir.join("other.gguf");
        std::fs::copy(&m, &other).unwrap();
        set_mtime(&other, mtime(&m));
        std::fs::rename(&other, &m).unwrap();
        changed("inode");
        // A stamp that is not one.
        stamp_now(&m);
        std::fs::write(stamp_path(&m), "x").unwrap();
        changed("not a stamp");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn setup_stamps_a_file_whose_hash_matches_and_only_then() {
        let (dir, part, dest, hash) = placement("stamped");
        verify_and_place(&part, &dest, 20, &hash).unwrap();
        assert_eq!(check_stamp(&dest), Ok(()), "a placed file is stamped");
        std::fs::remove_file(stamp_path(&dest)).unwrap();
        assert_eq!(hash_and_stamp(&dest, &"0".repeat(64)), Ok(false));
        assert!(!stamp_path(&dest).exists(), "no stamp for a wrong hash");
        stamp_now(&dest);
        assert_eq!(hash_and_stamp(&dest, &"0".repeat(64)), Ok(false));
        assert!(!stamp_path(&dest).exists(), "a wrong hash removes the stamp of an earlier check");
        assert_eq!(hash_and_stamp(&dest, &hash), Ok(true));
        assert_eq!(check_stamp(&dest), Ok(()), "the re-hash path stamps");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn ask_scores_sentences_only_of_the_turn_it_cites() {
        let doc = |n: i64| Doc { label: format!("aaaaaaaa:{n}"), turn: Some(("aaaaaaaa".into(), n)), text: format!("doc {n}"),
            full: "One sentence here. Two sentences here.".into(), last: "Two sentences here.".into() };
        let docs = [doc(1), doc(2)];
        for (doc_score, of, calls_want) in [(0.5, SentencesOf::Answer, 2), (0.999, SentencesOf::Answer, 4), (0.5, SentencesOf::BestTurn, 4)] {
            let mut calls = 0;
            let r = rank_with(|t| { calls += 1; Ok(Some(if t.starts_with("doc") { doc_score } else { 0.1 })) }, &docs, of).unwrap();
            assert_eq!(calls, calls_want, "{doc_score} {of:?}");
            assert_eq!(r.sentences.len(), calls_want - 2);
        }
    }

    #[test]
    fn the_sentence_cap_keeps_the_closing_block() {
        let full = format!("the prompt {}\n\nThe answer is port 8095.", "Working on it.\n".repeat(400));
        let s = offered_sentences(&full, "The answer is port 8095.");
        assert_eq!(s.len(), MAX_SENTENCES);
        assert_eq!((s[0], s[MAX_SENTENCES - 1]), ("the prompt Working on it.", "The answer is port 8095."));
        assert_eq!(offered_sentences("a. b.", "b."), ["a.", "b."], "under the cap nothing changes");
    }
}
