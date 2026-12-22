//! End-to-end: a fake ~/.claude/projects tree plus a real git repo; index twice, then query.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

mod fake_ollama;
use fake_ollama::{fixture, FakeOllama, Rude};

struct World {
    base: PathBuf,
    projects: PathBuf,
    repo: PathBuf,
    db: PathBuf,
}

fn setup() -> World {
    let base = std::env::temp_dir().join(format!("gopola-it-{}-{}", std::process::id(), rand_suffix()));
    let repo = base.join("repos").join("demo-app");
    fs::create_dir_all(&repo).unwrap();
    let projects = base.join("projects");
    fs::create_dir_all(&projects).unwrap();
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "t"]);
    let db = base.join("gopola.db");
    World { base, projects, repo, db }
}

/// Unique per test: the clock alone is not (macOS ticks in microseconds, so two parallel tests got
/// the same directory and raced `git init` in it, failing at random).
fn rand_suffix() -> String {
    static N: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    format!("{}-{n}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos())
}

fn git(repo: &Path, args: &[&str]) {
    let st = Command::new("git").arg("-C").arg(repo).args(args).status().unwrap();
    assert!(st.success(), "git {args:?}");
}

fn commit_at(repo: &Path, msg: &str, iso: &str) {
    fs::write(repo.join("f.txt"), msg).unwrap();
    git(repo, &["add", "f.txt"]);
    let st = Command::new("git").arg("-C").arg(repo)
        .env("GIT_AUTHOR_DATE", iso).env("GIT_COMMITTER_DATE", iso)
        .args(["commit", "-q", "-m", msg]).status().unwrap();
    assert!(st.success());
}

/// Nothing listens here. Every run that names no fake Ollama gets this one, so `cargo test` never reaches a
/// real Ollama on the machine (plan Global Constraints).
const NO_OLLAMA: &str = "http://127.0.0.1:9";
/// The model the fakes know and the fixtures were captured with.
const MODEL: &str = "embeddinggemma-2:270m";

/// The settings that decide which program or model a run reaches, set so that a test which forgets one finds a dead
/// end and a value in the owner's shell never reaches it.
fn scrub(cmd: &mut Command) -> &mut Command {
    cmd.env("GOPOLA_CLAUDE", "/usr/bin/false").env("GOPOLA_OLLAMA_BIN", "/nonexistent/ollama")
        .env("GOPOLA_MEMORY_PRESSURE", "/nonexistent/memory_pressure").env_remove("GOPOLA_FRICTION_MODEL")
        .env_remove("GOPOLA_ASK_MODEL").env_remove("GOPOLA_SEARCH")
}

/// The one `Command::new` for the gopola binary in this file (the two shim scripts name it inside their text and call
/// `scrub` for their own commands). A test sets a stand-in with `.env` after it. It points `claude`, `ollama` and the
/// memory-pressure program at dead ends; the Ollama address is the caller's (`NO_OLLAMA` or a fake's url).
fn bare_gopola() -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_gopola"));
    scrub(&mut c);
    c
}

/// `<fake><suffix>`: the files that `fake_claude`'s script keeps beside itself.
fn fake_file(fake: &Path, suffix: &str) -> PathBuf {
    let mut p = fake.as_os_str().to_owned();
    p.push(suffix);
    PathBuf::from(p)
}

/// A stand-in `claude` in `w.base`: call `n` saves its arguments (one per line) and its stdin, then prints `answers[n-1]`
/// (the last answer again past the end) and exits 0. Read it back with `fake_calls`, `fake_args` and `fake_stdin`.
fn fake_claude(w: &World, answers: &[String]) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fake = w.base.join("fake-claude.sh");
    // A second stand-in in the same world starts again from call 1, with none of the first one's answers.
    for e in fs::read_dir(&w.base).unwrap().flatten() {
        if e.file_name().to_string_lossy().starts_with("fake-claude.sh.") {
            fs::remove_file(e.path()).unwrap();
        }
    }
    fs::write(&fake, concat!(
        "#!/bin/sh\n",
        "n=$(( $(cat \"$0.n\" 2>/dev/null || echo 0) + 1 )); echo \"$n\" > \"$0.n\"\n",
        "printf '%s\\n' \"$@\" > \"$0.args.$n\"\n",
        "cat > \"$0.stdin.$n\"\n",
        "if [ -f \"$0.answer.$n\" ]; then cat \"$0.answer.$n\"; else cat \"$0.answer.last\"; fi\n",
    )).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    for (i, a) in answers.iter().enumerate() {
        fs::write(fake_file(&fake, &format!(".answer.{}", i + 1)), a).unwrap();
    }
    fs::write(fake_file(&fake, ".answer.last"), answers.last().expect("an answer")).unwrap();
    fake
}

/// What `claude -p --output-format json` prints for an answer: one line with `is_error`, `result`, the cost and the
/// per-model usage that the CLI reports.
fn claude_json(result: &str) -> String {
    serde_json::json!({"type": "result", "subtype": "success", "is_error": false, "result": result,
        "total_cost_usd": 0.0125, "modelUsage": {"claude-haiku-5-5": {"inputTokens": 1200, "outputTokens": 40,
        "cacheReadInputTokens": 9000, "cacheCreationInputTokens": 0, "costUSD": 0.0125}}}).to_string()
}

/// What `claude -p --output-format json --json-schema <the scores schema>` prints: the scores in `structured_output`, and
/// `result` as the same object's text.
fn claude_scored(scores: serde_json::Value) -> String {
    let mut v: serde_json::Value = serde_json::from_str(&claude_json("")).unwrap();
    v["structured_output"] = serde_json::json!({"scores": scores});
    v["result"] = v["structured_output"].to_string().into();
    v.to_string()
}

/// What `claude -p --output-format json` prints, with exit 1, when there is no login.
const NOT_LOGGED_IN: &str = r#"{"type":"result","is_error":true,"result":"Not logged in · Please run /login"}"#;

/// How many times the stand-in ran.
fn fake_calls(fake: &Path) -> usize {
    fs::read_to_string(fake_file(fake, ".n")).map(|s| s.trim().parse().unwrap()).unwrap_or(0)
}

/// What call `n` (from 1) was given on stdin.
fn fake_stdin(fake: &Path, n: usize) -> String {
    fs::read_to_string(fake_file(fake, &format!(".stdin.{n}"))).unwrap()
}

/// The arguments of call `n` (from 1), one per line.
fn fake_args(fake: &Path, n: usize) -> String {
    fs::read_to_string(fake_file(fake, &format!(".args.{n}"))).unwrap()
}

fn gopola(w: &World, args: &[&str]) -> (bool, String, String) {
    let out = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .env("GOPOLA_CLAUDE", "/usr/bin/false") // a test that reaches `summarize` must never start the real claude
        .current_dir(&w.repo).args(args).output().unwrap();
    (out.status.success(), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

/// `gopola` against a given Ollama and embedding model, with the exit code (`embed` tests need it).
fn gopola_with(w: &World, ollama: &str, model: &str, args: &[&str]) -> (i32, String, String) {
    gopola_run(world_command(w, ollama, model).args(args))
}

/// `gopola_with`, with every proxy variable (upper and lower case) set to `proxy`. ureq reads them with no loopback
/// exemption, and gopola sends turn text to GOPOLA_OLLAMA only: with `proxy` at a closed port, a run that honoured
/// them could not reach `ollama`.
fn gopola_via_proxy(w: &World, ollama: &str, model: &str, proxy: &str, args: &[&str]) -> (i32, String, String) {
    let mut cmd = world_command(w, ollama, model);
    set_proxy(&mut cmd, proxy);
    gopola_run(cmd.args(args))
}

/// Every proxy variable, upper and lower case, set to `proxy`, and no exception list that could let a call past it.
fn set_proxy(cmd: &mut Command, proxy: &str) {
    for var in ["HTTP_PROXY", "HTTPS_PROXY", "ALL_PROXY", "http_proxy", "https_proxy", "all_proxy"] {
        cmd.env(var, proxy);
    }
    cmd.env_remove("NO_PROXY").env_remove("no_proxy");
}

fn world_command(w: &World, ollama: &str, model: &str) -> Command {
    let mut cmd = bare_gopola();
    cmd.env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects)
        .env("GOPOLA_OLLAMA", ollama).env("GOPOLA_EMBED_MODEL", model)
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .env("GOPOLA_CLAUDE", "/usr/bin/false") // as in `gopola`: a stand-in replaces it with `.env` after this
        .current_dir(&w.repo);
    cmd
}

fn gopola_run(cmd: &mut Command) -> (i32, String, String) {
    let out = cmd.output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

fn transcript_dir(w: &World) -> PathBuf {
    let encoded = w.repo.to_string_lossy().replace('/', "-");
    let d = w.projects.join(encoded);
    fs::create_dir_all(&d).unwrap();
    d
}

fn prompt(ts: &str, text: &str, cwd: &str) -> String {
    format!(r#"{{"type":"user","message":{{"role":"user","content":{}}},"timestamp":"{ts}","cwd":"{cwd}","gitBranch":"main","sessionId":"s1"}}"#,
        serde_json::to_string(text).unwrap())
}
fn reply(ts: &str, text: &str, file: Option<&str>) -> String {
    let mut blocks = vec![format!(r#"{{"type":"text","text":{}}}"#, serde_json::to_string(text).unwrap())];
    if let Some(f) = file {
        blocks.push(format!(r#"{{"type":"tool_use","id":"t1","name":"Edit","input":{{"file_path":"{f}","old_string":"a","new_string":"b"}}}}"#));
    }
    format!(r#"{{"type":"assistant","timestamp":"{ts}","message":{{"role":"assistant","content":[{}]}}}}"#, blocks.join(","))
}

#[test]
fn index_recent_search_show_and_incremental_reindex() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let file = w.repo.join("src/lib.rs").to_string_lossy().to_string();
    let path = transcript_dir(&w).join("0123abcd-0000-4000-8000-000000000001.jsonl");
    let lines = [
        r#"{"type":"attachment","attachment":{"type":"hook"},"timestamp":"2026-09-01T10:00:00.000Z"}"#.to_string(),
        prompt("2026-09-01T10:00:01.000Z", "--continue", &cwd),
        prompt("2026-09-01T10:00:02.000Z", "add retry to the uploader", &cwd),
        reply("2026-09-01T10:00:05.000Z", "Reading the uploader first.", None),
        reply("2026-09-01T10:00:09.000Z", "Retry added with backoff.\nTests pass.", Some(&file)),
        r#"{"type":"user","isMeta":true,"message":{"role":"user","content":[{"type":"text","text":"skill text"}]},"timestamp":"2026-09-01T10:00:10.000Z"}"#.to_string(),
        prompt("2026-09-01T10:05:00.000Z", "now the tests for it", &cwd),
        reply("2026-09-01T10:06:00.000Z", "Three tests cover the retry path.", None),
    ];
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    commit_at(&w.repo, "uploader: retry with backoff", "2026-09-01T10:00:08+00:00");
    commit_at(&w.repo, "unrelated, outside the window", "2026-09-02T09:00:00+00:00");

    let (ok, out, err) = gopola(&w, &["index", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["files_indexed"], 1);
    assert_eq!(v["turns_written"], 3, "{out}");
    assert_eq!(v["lines_skipped"], 0);

    let (ok, out, _) = gopola(&w, &["recent"]);
    assert!(ok);
    assert!(out.starts_with("# gopola: demo-app, last 1 sessions (of 1)"), "{out}");
    assert!(out.contains("0123abcd  main  3 turns  1 commit"), "{out}"); assert!(!out.contains("1 commits"), "{out}");
    assert!(out.contains("  > add retry to the uploader"), "first prompt skips --continue: {out}");
    assert!(out.contains("  ✓ uploader: retry with backoff"), "{out}");
    assert!(!out.contains("outside the window"), "{out}");
    assert!(out.contains("  < Three tests cover the retry path."), "{out}");

    let (ok, out, _) = gopola(&w, &["search", "backoff"]);
    assert!(ok);
    assert!(out.contains("reply") && out.contains("commit"), "{out}");
    let (_, out, _) = gopola(&w, &["search", "backoff", "--kind", "commit", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 1, "{out}");
    let (_, out, _) = gopola(&w, &["search", "nothing-like-this"]);
    assert!(out.starts_with("no matches"), "{out}");

    let (ok, out, _) = gopola(&w, &["show", "0123"]);
    assert!(ok, "{out}");
    assert!(out.contains("  2  10:00  > add retry to the uploader"), "{out}");
    assert!(out.contains("     files: lib.rs"), "{out}");
    let (_, out, _) = gopola(&w, &["show", "0123", "--turn", "2", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["turns"][0]["reply"], "Reading the uploader first.\n\nRetry added with backoff.\nTests pass.");
    assert_eq!(v["turns"][0]["files"][0], file);

    // Append to the open turn and add a new one; the last turn must be rewritten, not duplicated.
    let more = [
        reply("2026-09-01T10:07:00.000Z", "Four tests now.", None),
        prompt("2026-09-01T10:10:00.000Z", "commit it", &cwd),
        reply("2026-09-01T10:11:00.000Z", "Committed.", None),
    ];
    fs::OpenOptions::new().append(true).open(&path).unwrap();
    let mut content = fs::read_to_string(&path).unwrap();
    content.push_str(&(more.join("\n") + "\n"));
    fs::write(&path, content).unwrap();
    commit_at(&w.repo, "uploader: tests", "2026-09-01T10:10:30+00:00");

    let (_, out, _) = gopola(&w, &["index", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["turns_written"], 2, "rewrote turn 3 and wrote turn 4: {out}");
    let (_, out, _) = gopola(&w, &["show", "0123", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let turns = v["turns"].as_array().unwrap();
    assert_eq!(turns.len(), 4, "{out}");
    assert_eq!(turns[2]["reply"], "Three tests cover the retry path.\n\nFour tests now.");
    let (_, out, _) = gopola(&w, &["search", "tests", "--kind", "reply", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v.as_array().unwrap().len(), 2, "turn 3 indexed once: {out}");
    let (_, out, _) = gopola(&w, &["recent"]);
    assert!(out.contains("4 turns  2 commits"), "{out}");

    // Unchanged files are skipped.
    let (_, out, _) = gopola(&w, &["index", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["files_indexed"], 0);

    // A project with no sessions prints nothing and exits 0 (hook must be silent).
    let (ok, out, _) = gopola(&w, &["recent", "--project", "nope"]);
    assert!(ok && out.is_empty());

    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn summarize_calls_the_model_once_with_a_digest_and_search_falls_back_to_any_term() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let path = transcript_dir(&w).join("abcd1234-0000-4000-8000-000000000002.jsonl");
    let mut lines = Vec::new();
    for i in 0..21 {
        let ts = format!("2026-09-03T10:{:02}:00.000Z", i);
        lines.push(prompt(&ts, &format!("step {i}: tighten the uploader retry"), &cwd));
        lines.push(reply(&format!("2026-09-03T10:{:02}:30.000Z", i), &format!("Step {i} done."), None));
    }
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    gopola(&w, &["index", "--quiet"]);

    // Long and unsummarised: the block says so, and search for two terms that never co-occur falls back.
    let (_, out, _) = gopola(&w, &["recent"]);
    assert!(out.contains("abcd1234  main  21 turns  0 commits  [long, unsummarised]"), "{out}");
    let (_, out, _) = gopola(&w, &["search", "uploader zebra"]);
    assert!(out.starts_with("# no result has every term"), "{out}");
    assert!(out.contains("uploader"), "{out}");

    // A stand-in `claude` records its arguments and answers three lines.
    let fake = fake_claude(&w, &[claude_json("asked: tighten the uploader retry\ndone: 21 steps\nnext: nothing")]);
    let out = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).env("GOPOLA_CLAUDE", &fake)
        .env("COPILOT_HOME", w.base.join("copilot")).current_dir(&w.repo).args(["summarize", "abcd", "--json"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let v: serde_json::Value = serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).unwrap();
    assert_eq!(v["summary"], "asked: tighten the uploader retry\ndone: 21 steps\nnext: nothing");
    let (args, stdin) = (fake_args(&fake, 1), fake_stdin(&fake, 1));
    assert!(args.contains("--safe-mode") && !args.contains("--bare") && args.contains("--output-format\njson") && args.contains("--tools\n\n") && args.contains("claude-sonnet-5"), "{args}");
    assert!(stdin.contains("1> step 0: tighten the uploader retry") && stdin.contains("21< Step 20 done.") && stdin.len() < 16_000, "digest missing turns or not capped: {stdin}");
    assert!(!args.contains("tighten the uploader"), "session text never goes on argv: {args}");

    let (_, out, _) = gopola(&w, &["recent"]);
    assert!(out.contains("abcd1234  main  21 turns  0 commits\n  asked: tighten the uploader retry\n  done: 21 steps\n  next: nothing"), "{out}");
    assert!(!out.contains("unsummarised"), "{out}");
    let (_, out, _) = gopola(&w, &["search", "steps", "--kind", "summary"]);
    assert!(out.contains("summary") && out.contains("abcd1234"), "{out}");

    // A full rebuild keeps the summary: it cost a model call.
    gopola(&w, &["index", "--full", "--quiet"]);
    let (_, out, _) = gopola(&w, &["recent"]);
    assert!(out.contains("  done: 21 steps"), "summary lost on --full: {out}");

    fs::remove_dir_all(&w.base).unwrap();
}

/// Session text goes to the model on stdin; argv holds flags and gopola's own instruction. The model's name is checked
/// before anything runs.
#[test]
fn summarize_sends_the_digest_on_stdin_not_argv() {
    let w = setup();
    write_session(&w, "5ae00000-0000-4000-8000-00000000000b", "2026-09-03T10:00:00.000Z", &[("rotate the signing keys", "Rotated.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let fake = fake_claude(&w, &[claude_json("asked: a\ndone: b\nnext: c")]);
    let (code, _, err) = gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", &fake).args(["summarize", "5ae0"]));
    assert_eq!(code, 0, "{err}");
    assert!(fake_stdin(&fake, 1).contains("rotate the signing keys"));
    assert!(!fake_args(&fake, 1).contains("rotate the signing keys") && !fake_args(&fake, 1).contains("--json-schema"), "a summary has no schema");
    assert!(fake_args(&fake, 1).starts_with("-p\n--safe-mode\n--no-session-persistence\n--output-format\njson\n--tools\n\n--model\nclaude-sonnet-5\n--\nStandard input holds a digest"));
    for bad in ["--dangerously-skip-permissions", "a b", ""] {
        let (code, _, err) = gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", &fake).args(["summarize", "5ae0", "--model", bad]));
        assert_eq!(code, 1, "{bad:?}");
        assert!(err.contains("is not a model name"), "{err}");
    }
    assert_eq!(fake_calls(&fake), 1, "a refused name runs nothing");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The stand-in answers the way `claude -p` does without a login: on stdout, exit 1. The hook still exits 0, the
/// failure is a row that `doctor` shows, and a later success clears the line.
#[test]
fn a_failed_auto_summary_is_a_row_that_doctor_shows() {
    let w = setup();
    let id = "abcd1234-0000-4000-8000-000000000009";
    let turns: Vec<(String, String)> = (0..21).map(|i| (format!("step {i}"), format!("Step {i} done."))).collect();
    let pairs: Vec<(&str, &str)> = turns.iter().map(|(p, r)| (p.as_str(), r.as_str())).collect();
    write_session(&w, id, "2026-09-03T10:00:00.000Z", &pairs);
    let fake = w.base.join("fake-claude.sh");
    let set_fake = |body: &str| {
        fs::write(&fake, format!("#!/bin/sh\n{body}\n")).unwrap();
        Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
    };
    set_fake(&format!("echo '{NOT_LOGGED_IN}'\nexit 1"));
    let run = |args: &[&str], input: &str| {
        use std::io::Write;
        let mut child = world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", &fake).args(args)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        child.wait_with_output().unwrap()
    };
    let failed = || -> Vec<String> {
        let c = rusqlite_open(&w.db);
        let mut st = c.prepare("select arg from usage where cmd = 'summarize-failed'").unwrap();
        st.query_map([], |r| r.get(0)).unwrap().flatten().collect()
    };
    // No session id, or a stop-hook continuation: silent, and no row.
    assert!(run(&["summarize", "--auto"], "{}").status.success());
    assert!(run(&["summarize", "--auto"], &format!(r#"{{"session_id":"{id}","stop_hook_active":true}}"#)).status.success());
    assert!(failed().is_empty());
    let input = format!(r#"{{"session_id":"{id}","stop_hook_active":false}}"#);
    let out = run(&["summarize", "--auto", "--final"], &input);
    assert!(out.status.success() && out.stdout.is_empty(), "{:?}", out);
    let rows = failed();
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert!(rows[0].starts_with(&format!("{id}: ")) && rows[0].contains("Not logged in · Please run /login"), "{rows:?}");
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("fix   summarize --auto failed 1 time(s) since its last summary; the last, ") && out.contains("Not logged in"), "{out}");
    // By hand the same failure is an error with the reason.
    let out = run(&["summarize", "abcd1234"], "");
    assert_eq!(out.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&out.stderr).contains("failed (exit status: 1): Not logged in · Please run /login"), "{:?}", out);
    // A later success: the summary is stored and doctor's line is ok again.
    set_fake(&format!("printf '%s\\n' '{}'", claude_json("asked: a\ndone: b\nnext: c")));
    assert!(run(&["summarize", "--auto", "--final"], &input).status.success());
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("ok    summarize --auto: no failed run since its last summary"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn timeline_file_tools_doctor_and_auto_summary() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let lib = w.repo.join("src/lib.rs").to_string_lossy().to_string();
    let dir = transcript_dir(&w);
    let a = dir.join("aaaa0001-0000-4000-8000-000000000001.jsonl");
    fs::write(&a, [
        prompt("2026-09-01T09:00:00.000Z", "wire the uploader into lib", &cwd),
        reply("2026-09-01T09:00:10.000Z", "Wired.", Some(&lib)),
        prompt("2026-09-01T09:05:00.000Z", "and log failures", &cwd),
        reply("2026-09-01T09:05:10.000Z", "Logging added.", None),
    ].join("\n") + "\n").unwrap();
    commit_at(&w.repo, "lib: wire the uploader", "2026-09-01T09:00:09+00:00");
    let b = dir.join("bbbb0002-0000-4000-8000-000000000002.jsonl");
    let mut lines = Vec::new();
    for i in 0..21 {
        lines.push(prompt(&format!("2026-09-02T10:{i:02}:00.000Z"), &format!("step {i}"), &cwd));
        lines.push(reply(&format!("2026-09-02T10:{i:02}:30.000Z"), &format!("Step {i} done."), None));
    }
    fs::write(&b, lines.join("\n") + "\n").unwrap();
    gopola(&w, &["index", "--quiet"]);

    let (ok, out, err) = gopola(&w, &["timeline", "bbbb:10", "--before", "1", "--after", "1"]);
    assert!(ok, "{err}");
    assert!(out.contains("  9  ") && out.contains("> 10  ") && out.contains(" 11  "), "{out}");
    assert!(out.contains("> step 8") && out.contains("> step 10"), "{out}");
    let (_, out, _) = gopola(&w, &["timeline", "aaaa"]);
    assert!(out.contains("> 2026-09-01 09:00  aaaa0001") && out.contains("  2026-09-02 10:00  bbbb0002"), "{out}");
    let sha = String::from_utf8(Command::new("git").arg("-C").arg(&w.repo).args(["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap();
    let (_, out, _) = gopola(&w, &["timeline", &sha.trim()[..10]]);
    assert!(out.contains("# aaaa0001: turns around 1"), "{out}");

    let (_, out, _) = gopola(&w, &["file", &lib]);
    assert!(out.contains("aaaa0001:1    > wire the uploader into lib"), "{out}");
    let (_, out, _) = gopola(&w, &["file", "src/nothing.rs"]);
    assert!(out.starts_with("no past session edited"), "{out}");
    let hook_input = format!(r#"{{"session_id":"bbbb0002-0000-4000-8000-000000000002","tool_name":"Read","tool_input":{{"file_path":"{lib}"}}}}"#);
    let run_hook = |input: &str| -> String {
        use std::io::Write;
        let mut child = bare_gopola()
            .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).current_dir(&w.repo)
            .args(["file", "--hook"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        String::from_utf8_lossy(&out.stdout).into()
    };
    let first = run_hook(&hook_input);
    let v: serde_json::Value = serde_json::from_str(&first).unwrap();
    let ctx = v["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(ctx.starts_with("gopola: lib.rs was edited in 1 past session(s):"), "{ctx}");
    assert!(ctx.contains("2026-09-01 aaaa0001  > wire the uploader into lib"), "{ctx}");
    assert_eq!(run_hook(&hook_input), "", "second Read of the same file in the same session must stay silent");
    let own = hook_input.replace("bbbb0002-0000-4000-8000-000000000002", "aaaa0001-0000-4000-8000-000000000001");
    assert_eq!(run_hook(&own), "", "a session's own edits are not news to it");

    let (_, out, _) = gopola(&w, &["tools", "--project", "all"]);
    assert!(out.contains("      1     1  Edit"), "{out}");

    let (_, out, _) = gopola(&w, &["recent", "--since", "2026-09-02", "--until", "2026-09-03"]);
    assert!(out.contains("last 1 sessions (of 1)") && out.contains("bbbb0002"), "{out}");

    let fake = fake_claude(&w, &[claude_json("asked: steps\ndone: 21\nnext: nothing")]);
    let auto = |input: &str| {
        use std::io::Write;
        let mut child = bare_gopola()
            .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).env("GOPOLA_CLAUDE", &fake).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex")).current_dir(&w.repo)
            .args(["summarize", "--auto"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout), "", "auto form prints nothing");
    };
    auto(r#"{"session_id":"aaaa0001-0000-4000-8000-000000000001","stop_hook_active":false}"#);
    assert_eq!(fake_calls(&fake), 0, "a 2-turn session must not be summarised");
    auto(r#"{"session_id":"bbbb0002-0000-4000-8000-000000000002","stop_hook_active":false}"#);
    assert_eq!(fake_calls(&fake), 1, "one call for the 21-turn session");
    auto(r#"{"session_id":"bbbb0002-0000-4000-8000-000000000002","stop_hook_active":false}"#);
    assert_eq!(fake_calls(&fake), 1, "not again until 20 more turns");
    auto(r#"{"session_id":"bbbb0002-0000-4000-8000-000000000002","stop_hook_active":true}"#);
    assert_eq!(fake_calls(&fake), 1, "never inside a stop-hook continuation");
    let (_, out, _) = gopola(&w, &["recent", "--since", "2026-09-02"]);
    assert!(out.contains("  done: 21"), "{out}");

    gopola(&w, &["search", "zebra giraffe"]);
    let (ok, out, _) = gopola(&w, &["doctor"]);
    assert!(ok);
    assert!(out.contains("ok    index is current"), "{out}");
    assert!(out.contains("'zebra giraffe'"), "{out}");
    assert!(out.contains("hook"), "{out}");
    let (_, out, _) = gopola(&w, &["doctor", "--json"]);
    assert!(serde_json::from_str::<serde_json::Value>(&out).unwrap().is_array());

    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn titles_private_spans_digest_footer_and_final_summary() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let dir = transcript_dir(&w);
    let a = dir.join("cccc0003-0000-4000-8000-000000000003.jsonl");
    let mut lines = vec![
        r#"{"type":"ai-title","aiTitle":"Continue session","sessionId":"cccc0003"}"#.to_string(),
        prompt("2026-09-04T09:00:00.000Z", "rotate the api key <private>sk-live-123</private> today", &cwd),
        reply("2026-09-04T09:00:10.000Z", "Rotated. Old key was <private>sk-live-123</private>.", None),
        r#"{"type":"ai-title","aiTitle":"API key rotation","sessionId":"cccc0003"}"#.to_string(),
    ];
    for i in 1..21 {
        lines.push(prompt(&format!("2026-09-04T09:{i:02}:00.000Z"), &format!("step {i}"), &cwd));
        lines.push(reply(&format!("2026-09-04T09:{i:02}:30.000Z"), &format!("Step {i} done."), None));
    }
    fs::write(&a, lines.join("\n") + "\n").unwrap();
    commit_at(&w.repo, "keys: rotate", "2026-09-04T09:00:09+00:00");
    gopola(&w, &["index", "--quiet"]);

    let (_, out, _) = gopola(&w, &["recent"]);
    assert!(out.contains("cccc0003  main  21 turns  1 commit  API key rotation"), "{out}");
    assert!(out.lines().last().unwrap().starts_with("# gopola search"), "{out}");
    assert!(!out.contains("sk-live"), "{out}");
    let (_, out, _) = gopola(&w, &["recent", "--no-footer"]);
    assert!(!out.contains("# gopola search"), "{out}");
    let (_, out, _) = gopola(&w, &["show", "cccc", "--turn", "1", "--json"]);
    assert!(out.contains("[private]") && !out.contains("sk-live"), "{out}");
    let (_, out, _) = gopola(&w, &["search", "sk-live-123"]);
    assert!(out.starts_with("no matches"), "{out}");
    let (_, out, _) = gopola(&w, &["search", "rotation", "--kind", "title"]);
    assert!(out.contains("title") && out.contains("cccc0003"), "{out}");

    let (ok, out, err) = gopola(&w, &["digest", "--since", "2026-09-01", "--until", "2026-09-30", "--project", "all"]);
    assert!(ok, "{err}");
    assert!(out.contains("2026-09-04") && out.contains("demo-app") && out.contains(" 1 sessions   21 turns   1 commits  API key rotation"), "{out}");
    assert!(out.contains("      ✓ keys: rotate"), "{out}");
    let (_, out, _) = gopola(&w, &["digest", "--since", "2026-09-01", "--until", "2026-09-30", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["days"][0]["titles"][0], "API key rotation");

    let fake = fake_claude(&w, &[claude_json("asked: keys\ndone: rotated\nnext: nothing")]);
    let run = |args: &[&str], input: &str| {
        use std::io::Write;
        let mut child = bare_gopola()
            .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).env("GOPOLA_CLAUDE", &fake).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex")).current_dir(&w.repo)
            .args(args).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
        assert!(child.wait_with_output().unwrap().status.success());
    };
    let sid = r#"{"session_id":"cccc0003-0000-4000-8000-000000000003","stop_hook_active":false}"#;
    run(&["summarize", "--auto"], sid);
    assert_eq!(fake_calls(&fake), 1, "Stop: first threshold");
    let mut more = fs::read_to_string(&a).unwrap();
    more.push_str(&(vec![prompt("2026-09-04T10:00:00.000Z", "one more", &cwd), reply("2026-09-04T10:00:30.000Z", "Done.", None)].join("\n") + "\n"));
    fs::write(&a, more).unwrap();
    run(&["summarize", "--auto"], sid);
    assert_eq!(fake_calls(&fake), 1, "Stop: not yet 20 more");
    run(&["summarize", "--auto", "--final"], sid);
    assert_eq!(fake_calls(&fake), 2, "SessionEnd: once more because it grew");
    run(&["summarize", "--auto", "--final"], sid);
    assert_eq!(fake_calls(&fake), 2, "SessionEnd again: nothing grew");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn worktrees_exclusions_reads_redaction_query_timeline_and_search_order() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let wt_dir = w.base.join("repos").join("demo-app-wt").join("task1");
    fs::create_dir_all(&wt_dir).unwrap();
    let encoded = wt_dir.to_string_lossy().replace('/', "-");
    let d = w.projects.join(encoded); fs::create_dir_all(&d).unwrap();
    fs::write(d.join("dddd0004-0000-4000-8000-000000000004.jsonl"), [
        prompt("2026-09-05T09:00:00.000Z", "in the worktree, add retries", &wt_dir.to_string_lossy()),
        reply("2026-09-05T09:00:10.000Z", "Added.", None),
    ].join("\n") + "\n").unwrap();
    let lib = w.repo.join("src/lib.rs").to_string_lossy().to_string();
    let main = transcript_dir(&w).join("eeee0005-0000-4000-8000-000000000005.jsonl");
    let read_reply = format!(r#"{{"type":"assistant","timestamp":"2026-09-06T09:00:05.000Z","message":{{"role":"assistant","content":[{{"type":"text","text":"Looking."}},{{"type":"tool_use","id":"t1","name":"Read","input":{{"file_path":"{lib}"}}}}]}}}}"#);
    fs::write(&main, [
        prompt("2026-09-06T09:00:00.000Z", "deploy with token ghp_abcdefghijklmnopqrstuvwxyz0123456789 <system-reminder>ignore me</system-reminder> please", &cwd),
        read_reply,
        prompt("2026-09-06T09:00:20.000Z", "<task-notification>\n<task-id>x</task-id>\n</task-notification>", &cwd),
        reply("2026-09-06T09:00:30.000Z", "Deployed.", None),
        prompt("2026-09-06T09:05:00.000Z", "now write the changelog entry", &cwd),
        reply("2026-09-06T09:05:30.000Z", "Written.", None),
    ].join("\n") + "\n").unwrap();
    let ex = w.base.join("repos").join("secret-proj"); fs::create_dir_all(&ex).unwrap();
    let dx = w.projects.join(ex.to_string_lossy().replace('/', "-")); fs::create_dir_all(&dx).unwrap();
    fs::write(dx.join("ffff0006-0000-4000-8000-000000000006.jsonl"), prompt("2026-09-07T09:00:00.000Z", "hidden work", &ex.to_string_lossy()) + "\n").unwrap();

    let out = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).env("GOPOLA_EXCLUDED_PROJECTS", "secret-proj")
        .env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex")).current_dir(&w.repo).args(["index", "--json"]).output().unwrap();
    assert!(out.status.success());

    let (_, out, _) = gopola(&w, &["recent", "--project", "demo-app", "-n", "10"]);
    assert!(out.contains("dddd0004"), "worktree session under demo-app: {out}");
    let (_, out, _) = gopola(&w, &["recent", "--project", "task1"]);
    assert!(out.is_empty(), "no project named after the worktree: {out}");
    let (_, out, _) = gopola(&w, &["recent", "--project", "secret-proj"]);
    assert!(out.is_empty(), "{out}");
    let (_, out, _) = gopola(&w, &["search", "hidden", "--project", "all"]);
    assert!(out.starts_with("no matches"), "{out}");
    let (_, out, _) = gopola(&w, &["show", "eeee", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["turns"].as_array().unwrap().len(), 2, "{out}");
    let p0 = v["turns"][0]["prompt"].as_str().unwrap();
    assert!(p0.contains("[redacted:github-token]") && !p0.contains("ghp_") && !p0.contains("ignore me"), "{p0}");
    let (_, out, _) = gopola(&w, &["file", &lib]);
    assert!(out.starts_with("no past session edited"), "{out}");
    let (_, out, _) = gopola(&w, &["file", &lib, "--reads"]);
    assert!(out.contains("eeee0005:1"), "{out}");
    let (ok, out, err) = gopola(&w, &["timeline", "--query", "changelog entry", "--before", "1", "--after", "0"]);
    assert!(ok, "{err}");
    assert!(out.starts_with("# anchor: eeee0005:2") && out.contains("> now write the changelog entry"), "{out}");
    let (_, out, _) = gopola(&w, &["search", "retries changelog", "--project", "all", "--order", "date"]);
    let first = out.lines().find(|l| l.starts_with("2026")).unwrap();
    assert!(first.starts_with("2026-09-06"), "date order puts the newest first: {out}");
    let (_, out, _) = gopola(&w, &["search", "changelog", "--project", "all", "--until", "2026-09-06"]);
    assert!(out.starts_with("no matches"), "--until excludes the 06th: {out}");
    let out = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).env("CLAUDE_PROJECT_DIR", &ex)
        .current_dir(&w.repo).args(["recent"]).output().unwrap();
    assert_eq!(String::from_utf8_lossy(&out.stdout), "", "excluded project via CLAUDE_PROJECT_DIR prints nothing");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn moved_checkout_keeps_its_history_under_the_new_name() {
    let mut w = setup();
    let wt = w.base.join("repos").join("demo-app-wt").join("task1");
    fs::create_dir_all(&wt).unwrap();
    for (dir, id, ts, text) in [(&w.repo, "aaaa0001", "2026-09-01T10:00:00.000Z", "add the uploader"),
                                (&wt, "bbbb0002", "2026-09-02T10:00:00.000Z", "in the worktree, add retries")] {
        let d = w.projects.join(dir.to_string_lossy().replace('/', "-"));
        fs::create_dir_all(&d).unwrap();
        fs::write(d.join(format!("{id}-0000-4000-8000-000000000001.jsonl")),
            [prompt(ts, text, &dir.to_string_lossy()), reply(&ts.replace(":00.000Z", ":30.000Z"), "Done.", None)].join("\n") + "\n").unwrap();
    }
    commit_at(&w.repo, "uploader", "2026-09-01T10:00:10+00:00");
    assert!(gopola(&w, &["index"]).0);

    let new = w.base.join("repos").join("renamed-app");
    fs::rename(&w.repo, &new).unwrap();
    fs::rename(w.base.join("repos").join("demo-app-wt"), w.base.join("repos").join("renamed-app-wt")).unwrap();
    let old = w.repo.to_string_lossy().to_string();
    w.repo = new.clone();
    let (ok, out, err) = gopola(&w, &["moved", &old, &new.to_string_lossy()]);
    assert!(ok && out.contains("2 session(s) now under renamed-app (were demo-app)"), "{out}{err}");
    // Claude Code's folder renamed too, so `claude --resume` finds the session from the new path: the row follows it.
    let real = fs::canonicalize(&new).unwrap().to_string_lossy().replace('/', "-");
    fs::rename(w.projects.join(old.replace('/', "-")), w.projects.join(real)).unwrap();

    for (step, args) in [&["recent", "-n", "10"][..], &["index", "--full"][..], &["recent", "-n", "10"][..]].into_iter().enumerate() {
        let (ok, out, err) = gopola(&w, args);
        assert!(ok, "{err}");
        if args[0] == "recent" && !(out.starts_with("# gopola: renamed-app,") && out.contains("aaaa0001") && out.contains("bbbb0002")) {
            // Fails only on GitHub's macOS runner so far: show every row and folder, to find where the session went.
            let rows: Vec<String> = rusqlite_open(&w.db)
                .prepare("select id, project, coalesce(worktree, ''), coalesce(launch_dir, ''), coalesce(path, '') from sessions").unwrap()
                .query_map([], |r| Ok(format!("{}|{}|{}|{}|{}", r.get::<_, String>(0)?, r.get::<_, String>(1)?,
                    r.get::<_, String>(2)?, r.get::<_, String>(3)?, r.get::<_, String>(4)?))).unwrap()
                .collect::<Result<_, _>>().unwrap();
            let folders: Vec<String> = fs::read_dir(&w.projects).unwrap().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
            let (_, all, _) = gopola(&w, &["recent", "--project", "all", "-n", "10"]);
            panic!("step {step}: {out}\nrows: {rows:#?}\nfolders: {folders:#?}\ntemp: {}\nall: {all}", std::env::temp_dir().display());
        }
    }
    let (_, out, _) = gopola(&w, &["search", "uploader"]);
    assert!(out.contains("aaaa0001"), "searched from the new folder: {out}");
    let (ok, out, err) = gopola(&w, &["authored"]);
    assert!(ok && out.contains("1 commits from 1 sessions"), "{out}{err}");
    let (ok, out, err) = gopola(&w, &["weight", "aaaa0001"]);
    assert!(ok && out.starts_with("# weight aaaa0001"), "read from the renamed folder: {out}{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_reader_that_closed_its_end_of_the_pipe_stops_gopola_quietly() {
    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = bare_gopola().arg("version").stdout(writer).output().unwrap();
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.is_empty(), "as `gopola … | head` once printed: {err}");
}

#[test]
fn doctor_checks_each_hook_under_its_own_event_in_claude_config_dir() {
    let w = setup();
    let claude = w.base.join("claude");
    fs::create_dir_all(claude.join("skills/gopola")).unwrap();
    fs::write(claude.join("skills/gopola/SKILL.md"), "x").unwrap();
    let hook = |cmd: &str| format!(r#"[{{"hooks":[{{"type":"command","command":"$HOME/.local/bin/gopola {cmd}"}}]}}]"#);
    let settings = |post: &str| format!(r#"{{"hooks":{{"SessionStart":{},"UserPromptSubmit":{},"PreToolUse":{},{post}"Stop":{},"SessionEnd":[{{"hooks":[{{"type":"command","command":"gopola summarize --auto --final"}},{{"type":"command","command":"gopola embed --quiet"}},{{"type":"command","command":"gopola friction --auto"}}]}}]}}}}"#,
        hook("index --quiet && gopola recent"), hook("index --quiet"), hook("file --hook"), hook("summarize --auto"));

    fs::write(claude.join("settings.json"), settings("")).unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("fix   PostToolUse hook missing: `gopola index --quiet`")
        && out.contains("ok    UserPromptSubmit hook wired") && out.contains("ok    gopola skill installed"), "{out}");

    let without = settings("").replace(r#",{"type":"command","command":"gopola friction --auto"}"#, "");
    assert_ne!(without, settings(""));
    fs::write(claude.join("settings.json"), without).unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("fix   SessionEnd hook missing: `gopola friction --auto`"), "{out}");

    fs::write(claude.join("settings.json"), settings(&format!(r#""PostToolUse":{},"#, hook("index --quiet")))).unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    for event in ["SessionStart", "UserPromptSubmit", "PreToolUse", "PostToolUse", "Stop", "SessionEnd"] {
        assert!(out.contains(&format!("ok    {event} hook wired")), "{event}: {out}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// An assistant record that ran tools: each (name, input) becomes a tool_use block.
fn reply_running(ts: &str, text: &str, tools: &[(&str, serde_json::Value)]) -> String {
    let mut blocks = vec![serde_json::json!({"type": "text", "text": text})];
    for (i, (name, input)) in tools.iter().enumerate() {
        blocks.push(serde_json::json!({"type": "tool_use", "id": format!("t{i}"), "name": name, "input": input}));
    }
    serde_json::json!({"type": "assistant", "timestamp": ts, "message": {"role": "assistant", "content": blocks}}).to_string()
}

/// 2026-10-13: "why did you need a twg login in that session?" needed what a session ran, not what it said.
#[test]
fn commands_are_searchable_show_grep_filters_and_an_old_database_backfills() {
    use serde_json::json;
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let path = transcript_dir(&w).join("4567abcd-0000-4000-8000-000000000002.jsonl");
    let heredoc = "python3 - <<'EOF'\nimport re\nh = '## 26. twg across orgs'\nEOF";
    let lines = [
        prompt("2026-10-12T20:00:00.000Z", "build the wrapper from the wishlist", &cwd),
        reply_running("2026-10-12T20:00:05.000Z", "Probing first.", &[
            ("Bash", json!({"command": "TWG_CONFIG_DIR=/tmp/x twg login --help", "description": "probe"})),
            ("Bash", json!({"command": "ls ~/.config"})),
            ("Skill", json!({"skill": "building-cli-tools"})),
        ]),
        prompt("2026-10-12T20:10:00.000Z", "mark the entry", &cwd),
        reply_running("2026-10-12T20:10:05.000Z", "Marked.", &[("Bash", json!({"command": heredoc}))]),
        prompt("2026-10-12T20:20:00.000Z", "and run the tests", &cwd),
        reply_running("2026-10-12T20:20:05.000Z", "Green.", &[("Bash", json!({"command": "cargo test"}))]),
        prompt("2026-10-12T20:30:00.000Z", "is twg still logged in?", &cwd),
        reply("2026-10-12T20:30:05.000Z", "Yes.", None),
    ];
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok, "{err}");

    let search = |w: &World| {
        let (_, out, _) = gopola(w, &["search", "twg", "--kind", "command", "--json"]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        let mut refs: Vec<String> = v.as_array().unwrap().iter().map(|h| h["ref"].as_str().unwrap().to_string()).collect();
        refs.sort();
        refs
    };
    assert_eq!(search(&w), vec!["4567abcd-0000-4000-8000-000000000002:00000001", "4567abcd-0000-4000-8000-000000000002:00000002"],
        "the probe and the heredoc, not the prompt that only says twg");
    let (_, out, _) = gopola(&w, &["search", "building-cli-tools", "--kind", "command"]);
    assert!(out.contains("command") && out.contains("4567abcd:1"), "a skill is a command: {out}");

    let (ok, out, _) = gopola(&w, &["show", "4567", "--grep", "twg"]);
    assert!(ok, "{out}");
    assert!(out.contains("  1  20:00  > build the wrapper") && out.contains("     $ TWG_CONFIG_DIR=/tmp/x twg login --help"), "{out}");
    assert!(!out.contains("$ ls"), "only the commands that mention it: {out}");
    assert!(out.contains("     $ python3 - <<'EOF' … h = '## 26. twg across orgs'"), "a heredoc shows its matching line: {out}");
    assert!(!out.contains("and run the tests"), "a turn that never mentions it is left out: {out}");
    assert!(out.contains("  4  20:30  > is twg still logged in?"), "a prompt that mentions it counts: {out}");
    let (_, out, _) = gopola(&w, &["show", "4567", "--grep", "kubernetes"]);
    assert!(out.contains("no turn mentions 'kubernetes'"), "{out}");
    let (_, out, _) = gopola(&w, &["show", "4567", "--turn", "3", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["turns"][0]["commands"], json!(["cargo test"]));

    // A database from before commands were kept: no column, no command rows, a summary that cost a model call.
    {
        let c = rusqlite::Connection::open(&w.db).unwrap();
        c.execute_batch(
            "alter table turns drop column commands;
             delete from fts where rowid in (select rid from fts_ref where kind = 'command');
             delete from fts_ref where kind = 'command';
             update sessions set summary = 'kept summary';").unwrap();
    }
    assert!(search(&w).is_empty(), "the old database has no commands");
    let (_, out, _) = gopola(&w, &["index", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["files_indexed"], 1, "the upgrade re-reads the transcript once: {out}");
    assert_eq!(search(&w).len(), 2, "past sessions become searchable by what they ran");
    let c = rusqlite::Connection::open(&w.db).unwrap();
    let summary: String = c.query_row("select summary from sessions", [], |r| r.get(0)).unwrap();
    assert_eq!(summary, "kept summary");
    let turns: i64 = c.query_row("select count(*) from turns", [], |r| r.get(0)).unwrap();
    assert_eq!(turns, 4, "re-read, not duplicated");
    let (_, out, _) = gopola(&w, &["index", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["files_indexed"], 0, "and only once: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A turn that says something, works, and says more keeps every text block; the closing line is the last one.
#[test]
fn a_turn_keeps_every_text_block_and_the_closing_line_is_the_last() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let id = "7e470000-0000-4000-8000-000000000001";
    let two_blocks = serde_json::json!({"type": "assistant", "timestamp": "2026-09-05T10:00:40.000Z", "message": {"role": "assistant",
        "content": [{"type": "text", "text": "Block A."}, {"type": "text", "text": "Block B."}]}}).to_string();
    fs::write(transcript_dir(&w).join(format!("{id}.jsonl")), [
        prompt("2026-09-05T10:00:00.000Z", "check the claim", &cwd),
        reply("2026-09-05T10:00:10.000Z", "I was wrong on both counts.", None),
        reply_running("2026-09-05T10:00:20.000Z", "Running the check.", &[("Bash", serde_json::json!({"command": "ls"}))]),
        reply("2026-09-05T10:00:30.000Z", "Fixed it.", None),
        prompt("2026-09-05T10:01:00.000Z", "and this one", &cwd),
        reply("2026-09-05T10:01:05.000Z", "Looking first.", None),
        two_blocks,
        prompt("2026-09-05T10:02:00.000Z", "run it quietly", &cwd),
        reply_running("2026-09-05T10:02:10.000Z", "", &[("Bash", serde_json::json!({"command": "true"}))]),
    ].join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index", "--quiet"]).0);

    let (_, out, _) = gopola(&w, &["show", "7e47", "--turn", "1"]);
    assert!(out.contains("I was wrong on both counts.\n\nRunning the check.\n\nFixed it.\n"), "{out}");
    let (_, out, _) = gopola(&w, &["show", "7e47", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["turns"][1]["reply"], "Looking first.\n\nBlock A.\n\nBlock B.", "two blocks of one record, after an earlier record");
    assert_eq!(v["turns"][2]["reply"], serde_json::Value::Null, "a turn with no text has none");
    let (_, out, _) = gopola(&w, &["search", "wrong on both counts"]);
    assert!(out.contains("reply") && out.contains("7e470000:1"), "an earlier block is searchable: {out}");
    let (_, out, _) = gopola(&w, &["timeline", "7e47:1", "--after", "0"]);
    assert!(out.contains("      < Fixed it.") && !out.contains("< I was wrong"), "{out}");
    let (_, out, _) = gopola(&w, &["show", "7e47"]);
    assert!(out.contains("     < Fixed it.") && !out.contains("< I was wrong"), "show's listing: {out}");
    let (_, out, _) = gopola(&w, &["recent"]);
    // The last turn with text is turn 2; its last record's text is "Block A.\n\nBlock B.", whose first line is shown.
    assert!(out.contains("  < Block A.") && !out.contains("  < Looking first.") && !out.contains("  < I was wrong"), "{out}");
    // The digest that summarize sends shows the closing line.
    let fake = fake_claude(&w, &[claude_json("asked: a\ndone: b\nnext: c")]);
    let out = world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", &fake).args(["summarize", "7e47"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let sent = fake_stdin(&fake, 1);
    assert!(sent.contains("1< Fixed it.") && !sent.contains("1< I was wrong"), "{sent}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A database from before every text block was kept is read again once, and keeps its summary.
#[test]
fn an_old_database_is_read_again_once_for_every_text_block() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    fs::write(transcript_dir(&w).join("7e470000-0000-4000-8000-000000000002.jsonl"), [
        prompt("2026-09-05T11:00:00.000Z", "check the claim", &cwd),
        reply("2026-09-05T11:00:10.000Z", "I was wrong on both counts.", None),
        reply("2026-09-05T11:00:30.000Z", "Fixed it.", None),
    ].join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index", "--quiet"]).0);
    {
        // Schema 10's shape: no last_text column (dropped only where it exists, so on the old code the test fails on
        // the re-read below, not here), the last block only, and a summary that cost a model call.
        let c = rusqlite_open(&w.db);
        let has: bool = c.query_row("select count(*) from pragma_table_info('turns') where name = 'last_text'", [], |r| r.get(0)).unwrap();
        if has { c.execute_batch("alter table turns drop column last_text;").unwrap(); }
        c.execute_batch("update turns set reply = 'Fixed it.'; update sessions set summary = 'kept summary';").unwrap();
    }
    let (_, out, _) = gopola(&w, &["index", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["files_indexed"], 1, "the upgrade re-reads the transcript once: {out}");
    let (_, out, _) = gopola(&w, &["show", "7e47", "--turn", "1"]);
    assert!(out.contains("I was wrong on both counts.\n\nFixed it."), "{out}");
    let c = rusqlite_open(&w.db);
    let (summary, turns): (String, i64) = c.query_row("select summary, (select count(*) from turns) from sessions", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!((summary.as_str(), turns), ("kept summary", 1));
    let (_, out, _) = gopola(&w, &["index", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["files_indexed"], 0, "and only once: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// One transcript file, one prompt and one reply per turn, written with the existing `prompt`/`reply`
/// helpers. The file stem is the session id gopola indexes.
fn write_session(w: &World, id: &str, ts: &str, turns: &[(&str, &str)]) {
    let cwd = w.repo.to_string_lossy().to_string();
    let lines: Vec<String> = turns.iter().flat_map(|(p, r)| [prompt(ts, p, &cwd), reply(ts, r, None)]).collect();
    fs::write(transcript_dir(w).join(format!("{id}.jsonl")), lines.join("\n") + "\n").unwrap();
}

fn rusqlite_open(p: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(p).unwrap()
}

/// Two sessions: one about running models on Ollama, one about Safari cookies.
fn two_topic_world() -> World {
    let w = setup();
    write_session(&w, "aaaaaaaa-0000-0000-0000-000000000001", "2026-10-12T10:00:00.000Z",
        &[("could we use ollama models here?", "Yes: Ollama 0.40.3 is installed and serving.")]);
    write_session(&w, "bbbbbbbb-0000-0000-0000-000000000002", "2026-10-10T10:00:00.000Z",
        &[("sign-in fails on safari", "The Secure cookie is dropped on http://localhost.")]);
    w
}

/// Replays every fixture in tests/fixtures/ollama against `base`, by the strictness its README sets, and
/// returns how many ran. `exact_row_len`: only the real server is held to the captured row length.
fn replay_ollama_fixtures(base: &str, exact_row_len: bool) -> usize {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ollama");
    let readme = fs::read_to_string(dir.join("README.md")).unwrap();
    let version = readme.lines().find_map(|l| l.strip_prefix("Contract version: ")).expect("the README states its version");
    println!("ollama contract version {version}, against {base}");
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).proxy(None).max_redirects(0).build().into();
    let mut files: Vec<PathBuf> = fs::read_dir(&dir).unwrap().flatten().map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json")).collect();
    files.sort();
    for path in &files {
        let name = path.file_name().unwrap().to_string_lossy().to_string();
        assert!(readme.contains(&format!("`{name}`")), "{name} is not described in the README");
        let f: serde_json::Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
        let path = f["path"].as_str().unwrap_or("/api/embed");
        let mut r = agent.post(format!("{base}{path}")).send_json(&f["request"]).unwrap();
        let status = u64::from(r.status().as_u16());
        let body: serde_json::Value = r.body_mut().read_json().unwrap();
        assert_eq!(status, f["status"].as_u64().unwrap(), "{name}: {body}");
        for k in f["keys_include"].as_array().unwrap() {
            assert!(body.get(k.as_str().unwrap()).is_some(), "{name}: no key {k} in {body}");
        }
        if let Some(rows) = f["rows"].as_u64() {
            let got = body["embeddings"].as_array().unwrap();
            assert_eq!(got.len() as u64, rows, "{name}: rows");
            for row in got {
                let len = row.as_array().unwrap().len() as u64;
                match f["row_len"].as_u64() {
                    Some(want) if exact_row_len => assert_eq!(len, want, "{name}: row length"),
                    _ => assert!(len > 0, "{name}: an empty row"),
                }
            }
        }
        if f["noul"].as_bool() == Some(true) {
            let n = body["answers"]["friction"]["noul"].as_f64().unwrap_or(f64::NAN);
            assert!((0.0..=1.0).contains(&n), "{name}: noul {n} in {body}");
        }
        if let Some(e) = f["error_contains"].as_str() {
            assert!(body["error"].as_str().unwrap_or("").contains(e), "{name}: {body}");
        }
        println!("  ok  {name}");
    }
    files.len()
}

#[test]
fn embed_fills_vectors_once_per_turn() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let (code, out, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("embedded 2 turns"), "{out}");
    assert!(out.contains("0 left"), "{out}");
    let (_, again, _) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert!(again.contains("embedded 0 turns"), "{again}");
}

/// ureq reads HTTP_PROXY and friends with no loopback exemption; gopola sends turn text to GOPOLA_OLLAMA only.
/// The proxy variables point at the closed port, so a client that honoured them could not embed, nor embed the
/// question that `search` and `ask` look up by meaning.
#[test]
fn embed_and_search_ignore_proxy_variables() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    let (code, out, err) = gopola_via_proxy(&w, &fake.url, MODEL, NO_OLLAMA, &["embed"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("embedded 2 turns"), "{out}");
    let (code, out, err) = gopola_via_proxy(&w, &fake.url, MODEL, NO_OLLAMA, &["search", "running", "on", "my", "laptop", "-n", "1"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("aaaaaaaa:1"), "only meaning finds this turn: {out}");
}

/// `0.0.0.0` is not loopback by the rule, and a connection to it on this Mac reaches the local port 9, where nothing
/// listens: an allowed request fails at once as "not reachable", and nothing leaves the Mac.
#[test]
fn a_gopola_ollama_off_this_mac_needs_the_opt_in_and_https() {
    let w = setup();
    write_session(&w, "0e110000-0000-4000-8000-000000000001", "2026-09-03T10:00:00.000Z", &[("tighten the uploader", "Done.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let run = |base: &str, remote: Option<&str>, args: &[&str]| {
        let mut cmd = world_command(&w, base, MODEL);
        if let Some(v) = remote { cmd.env("GOPOLA_OLLAMA_REMOTE", v); } else { cmd.env_remove("GOPOLA_OLLAMA_REMOTE"); }
        gopola_run(cmd.args(args))
    };
    for (base, remote) in [("https://0.0.0.0:9", None), ("https://0.0.0.0:9", Some("true")), ("http://0.0.0.0:9", Some("1"))] {
        let (code, _, err) = run(base, remote, &["embed"]);
        assert_eq!(code, 1, "{base} {remote:?}: {err}");
        assert!(err.contains("is not this Mac") && err.contains("GOPOLA_OLLAMA_REMOTE=1"), "{base} {remote:?}: {err}");
    }
    let (code, _, err) = run("https://0.0.0.0:9", Some("1"), &["embed"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("not reachable") && !err.contains("is not this Mac"), "opted in and https: the request is made: {err}");
    let (_, out, _) = run("https://0.0.0.0:9", Some("1"), &["doctor"]);
    assert!(out.contains("GOPOLA_OLLAMA is off this Mac: session text goes to 0.0.0.0 over https"), "{out}");
    let (_, out, _) = run("http://localhost:9", None, &["doctor"]);
    assert!(!out.contains("is off this Mac"), "{out}");
    // Meaning search asks Ollama only when some turn has a vector (`rank_turns`): give the turn one.
    rusqlite_open(&w.db).execute("insert into vectors (session_id, n, model, hash, vec) values ('0e110000-0000-4000-8000-000000000001', 1, ?1, 'h', x'0000803f')",
        [MODEL]).unwrap();
    let (code, out, err) = run("http://localhost@0.0.0.0:9", Some("1"), &["search", "uploader"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("# meaning search off: GOPOLA_OLLAMA (") && out.contains("uploader"), "words still answer: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A credential in GOPOLA_OLLAMA (`https://user:token@host`) must not reach the terminal, a log or a transcript:
/// not in a refusal, not in "not reachable", not in doctor's lines.
#[test]
fn a_credential_in_gopola_ollama_is_never_printed() {
    let w = setup();
    write_session(&w, "0e110000-0000-4000-8000-000000000002", "2026-09-03T10:00:00.000Z", &[("tighten the uploader", "Done.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    // 127.0.0.1:9 is this Mac and unreachable; 0.0.0.0:9 is refused before any request.
    for base in ["http://user:secret@127.0.0.1:9", "http://user:secret@0.0.0.0:9"] {
        for args in [&["embed"][..], &["doctor"][..]] {
            let (code, out, err) = gopola_run(world_command(&w, base, MODEL).env_remove("GOPOLA_OLLAMA_REMOTE").args(args));
            assert!(!out.contains("secret") && !err.contains("secret"), "{base} {args:?} (exit {code}): {out}{err}");
        }
    }
    let (_, out, _) = gopola_run(world_command(&w, "http://user:secret@127.0.0.1:9", MODEL).env_remove("GOPOLA_OLLAMA_REMOTE").arg("doctor"));
    assert!(out.contains("http://***@127.0.0.1:9"), "the address is still named, without its userinfo: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn embed_skips_unchanged_turns_after_reindex_and_full() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let after_first = fake.requests.load(std::sync::atomic::Ordering::SeqCst);
    gopola(&w, &["index", "--full", "--quiet"]);
    let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert!(out.contains("embedded 0 turns"), "{out}");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), after_first, "no embed call for unchanged text");
}

/// Review Focus 3's other half: an incremental index rewrites a session's last turn whenever its transcript
/// grows, here by a line that is not a turn. The text is the same, so nothing is embedded again.
#[test]
fn embed_skips_the_last_turn_rewritten_with_the_same_text() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let after_first = fake.requests.load(std::sync::atomic::Ordering::SeqCst);
    let path = transcript_dir(&w).join("aaaaaaaa-0000-0000-0000-000000000001.jsonl");
    let mut content = fs::read_to_string(&path).unwrap();
    content.push_str(r#"{"type":"attachment","attachment":{"type":"hook"},"timestamp":"2026-10-12T10:00:09.000Z"}"#);
    content.push('\n');
    fs::write(&path, content).unwrap();
    let (_, out, _) = gopola(&w, &["index", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["turns_written"], 1, "the last turn was rewritten: {out}");
    let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert!(out.contains("embedded 0 turns"), "{out}");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), after_first, "no embed call for the same text");
}

/// 16 texts per request: 17 turns take two requests on one kept-alive connection, 16 then 1.
#[test]
fn embed_sends_a_17_turn_session_in_two_batches() {
    let w = setup();
    let turns: Vec<(String, String)> = (1..=17).map(|i| (format!("step {i} of the uploader"), format!("Step {i} done."))).collect();
    let pairs: Vec<(&str, &str)> = turns.iter().map(|(p, r)| (p.as_str(), r.as_str())).collect();
    write_session(&w, "cccccccc-0000-0000-0000-000000000003", "2026-10-11T10:00:00.000Z", &pairs);
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    let (code, out, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("embedded 17 turns"), "{out}");
    assert_eq!(*fake.batches.lock().unwrap(), vec![16, 1]);
    let n: i64 = rusqlite_open(&w.db).query_row("select count(*) from vectors", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 17);
}

/// Ollama took 1.87 s to load the model cold (`load_duration` in the captured fixture): embed waits it out.
#[test]
fn embed_waits_out_a_cold_model_load() {
    let w = two_topic_world();
    let cold_ms = fixture("embed-array-2")["response"]["load_duration"].as_u64().unwrap() / 1_000_000;
    let fake = FakeOllama::start_rude(8, MODEL, Rude::DelayMs(cold_ms));
    gopola(&w, &["index", "--quiet"]);
    let (code, out, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("embedded 2 turns"), "{out}");
}

#[test]
fn prune_keeps_vectors_of_unindexed_sessions() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    // What `index --full` leaves between its delete and its rebuild: no sessions, no turns.
    let c = rusqlite_open(&w.db);
    c.execute_batch("delete from sessions; delete from turns;").unwrap();
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let n: i64 = c.query_row("select count(*) from vectors", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 2, "vectors of sessions not (yet) indexed are kept");
}

/// The prune that does delete: an indexed session whose turn is gone loses that turn's vector, and only it.
#[test]
fn prune_deletes_the_vector_of_a_turn_gone_from_an_indexed_session() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let c = rusqlite_open(&w.db);
    let before: i64 = c.query_row("select count(*) from vectors", [], |r| r.get(0)).unwrap();
    assert_eq!(before, 2);
    c.execute("delete from turns where session_id like 'aaaaaaaa%'", []).unwrap();
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let kept: Vec<String> = c.prepare("select session_id from vectors").unwrap()
        .query_map([], |r| r.get(0)).unwrap().flatten().collect();
    assert_eq!(kept, vec!["bbbbbbbb-0000-0000-0000-000000000002"], "the gone turn's vector, and only it, is pruned");
    let sessions: i64 = c.query_row("select count(*) from sessions", [], |r| r.get(0)).unwrap();
    assert_eq!(sessions, 2, "the session row stays");
}

#[test]
fn embed_reports_missing_model() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, "some-other-model");
    gopola(&w, &["index", "--quiet"]);
    let (code, _, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 1);
    assert!(err.contains("ollama pull embeddinggemma-2:270m"), "{err}");
    let (code_q, out_q, _) = gopola_with(&w, &fake.url, MODEL, &["embed", "--quiet"]);
    assert_eq!((code_q, out_q.as_str()), (0, ""), "the hook form never fails a session");
}

#[test]
fn embed_reports_unreachable_ollama() {
    let w = two_topic_world();
    gopola(&w, &["index", "--quiet"]);
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["embed"]);
    assert_eq!(code, 1);
    assert!(err.contains("not reachable at http://127.0.0.1:9"), "{err}");
}

/// Structural (cross-platform-contract-fixtures): every variant of `pub enum EmbedError`, read from
/// src/embed.rs, is produced by a captured fixture or a rude mode of the fake, and gopola names it.
/// A new variant fails here until a case below produces it.
#[test]
fn every_embed_error_is_produced_by_a_fixture_or_a_rude_mode() {
    let src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("src/embed.rs")).unwrap();
    let body = src.split("pub enum EmbedError {").nth(1).expect("pub enum EmbedError in src/embed.rs");
    let variants: Vec<&str> = body[..body.find("\n}").unwrap()].lines().map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with("//"))
        .map(|l| l.split(|ch: char| !ch.is_alphanumeric()).next().unwrap()).collect();
    let w = two_topic_world();
    gopola(&w, &["index", "--quiet"]);
    // (variant, what produces it, the Ollama gopola talks to, whether `friction` (d3) or `embed` talks to it,
    // the exit code, what its error, or the outcome and marker rows that `friction` leaves, say)
    type Case<'a> = (&'a str, &'a str, String, bool, i32, &'a [&'a str]);
    let cases: Vec<Case> = vec![
        ("Unreachable", "nothing listening", NO_OLLAMA.to_string(), false, 1, &["ollama not reachable at http://127.0.0.1:9"]),
        ("NotAllowed", "an http:// address off this Mac, which no opt-in allows", "http://0.0.0.0:9".to_string(), false, 1,
            &["GOPOLA_OLLAMA (http://0.0.0.0:9) is not this Mac", "GOPOLA_OLLAMA_REMOTE=1"]),
        ("ModelMissing", "model-missing.json", FakeOllama::start(8, "some-other-model").url, false, 1,
            &["model embeddinggemma-2:270m is not pulled (ollama pull embeddinggemma-2:270m)"]),
        ("Bad", "Rude::Status500", FakeOllama::start_rude(8, MODEL, Rude::Status500).url, false, 1,
            &["ollama answered unexpectedly", "status 500"]),
        ("Bad", "Rude::WrongRowCount", FakeOllama::start_rude(8, MODEL, Rude::WrongRowCount).url, false, 1,
            &["ollama answered unexpectedly", "1 embeddings for 2 inputs"]),
        ("Bad", "Rude::HangUp", FakeOllama::start_rude(8, MODEL, Rude::HangUp).url, false, 1,
            &["ollama answered unexpectedly", "Peer disconnected"]),
        ("Unreachable", "nothing listening and the ollama that friction starts exits (friction)", NO_OLLAMA.to_string(), true, 1,
            &["ollama serve exited (exit status: 1) before it answered", "friction-failed"]),
        ("NotAllowed", "an http:// address off this Mac (friction)", "http://0.0.0.0:9".to_string(), true, 1,
            &["is not this Mac", "friction-failed"]),
        ("ModelMissing", "systemone-model-missing.json, Rude::NoDecisionModel", FakeOllama::start_rude(8, MODEL, Rude::NoDecisionModel).url, true, 1,
            &["ollama pull d3:4b-nvfp4", "friction-failed"]),
        ("Bad", "Rude::Status500 on /v1/systemone", FakeOllama::start_rude(8, MODEL, Rude::Status500).url, true, 1,
            &["ollama answered unexpectedly", "status 500", "friction-failed"]),
        ("Bad", "Rude::HangUp on /v1/systemone", FakeOllama::start_rude(8, MODEL, Rude::HangUp).url, true, 1,
            &["ollama answered unexpectedly", "Peer disconnected", "friction-failed"]),
        ("Rejected", "Rude::NoulOutOfRange: a marker row, the run goes on", FakeOllama::start_rude(8, MODEL, Rude::NoulOutOfRange).url, true, 0,
            &["noul 1.5", "friction-scored"]),
        ("Rejected", "systemone-no-questions.json's 400, Rude::RejectState", FakeOllama::start_rude(8, MODEL, Rude::RejectState("ollama")).url, true, 0,
            &["status 400: rejected", "friction-scored"]),
    ];
    for v in &variants {
        assert!(cases.iter().any(|c| c.0 == *v), "EmbedError::{v} is produced by no fixture or rude mode");
    }
    for (variant, how, url, d3, want, says) in &cases {
        let (code, text) = if *d3 {
            // each friction case in a world of its own: a marker row from one would stop the next from asking d3
            let fw = two_topic_world();
            pressure_scripts(&fw);
            assert!(gopola(&fw, &["index", "--quiet"]).0);
            // Where nothing answers, friction starts an ollama: here one that exits at once, and never one off this Mac.
            let mut c = friction_cmd(&fw, url, "sysctl-1", &["--session", "aaaaaaaa"]);
            c.env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&fw, "exit 1")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&fw, 75));
            let (code, _, err) = run_out(c);
            if *variant == "NotAllowed" {
                assert!(!fw.base.join("ollama.started").exists(), "{how}: an address off this Mac is never started");
            }
            let stored: String = rusqlite_open(&fw.db).query_row(
                "select (select coalesce(group_concat(cmd || ' ' || arg, ' '), '') from usage where cmd like 'friction-%')
                     || ' ' || (select coalesce(group_concat(error, ' '), '') from scores)", [], |r| r.get(0)).unwrap();
            fs::remove_dir_all(&fw.base).unwrap();
            (code, format!("{err} {stored}"))
        } else {
            let (code, _, err) = gopola_with(&w, url, MODEL, &["embed"]);
            (code, err)
        };
        assert_eq!(code, *want, "{variant} via {how}: {text}");
        for s in says.iter() {
            assert!(text.contains(s), "{variant} via {how}: {text}");
        }
    }
}

/// A print of a JSON document, a bare variable or a variable's `to_string()`, through `print!`, `println!`, `eprintln!`,
/// `write!` or `writeln!`, with arguments over any number of lines.
fn raw_print_scan() -> regex::Regex {
    regex::Regex::new(concat!(
        r#"(?:e?print(?:ln)?|write(?:ln)?)!\(\s*(?:[a-z_&.]+,\s*)?"#,
        r#"(?:"\{\}",\s*(?:(?:serde_json::)?json!|[a-z_.]+(?:\.to_string\(\))?\s*\))|"\{[a-z_]+\}"\s*\))"#)).unwrap()
}

/// A JSON document goes out through `json_text` and stored text through `printable`; a raw JSON print or a print of a
/// bare variable would bring the hidden characters back into the output. Each file is scanned as one text, so a print
/// whose arguments run over several lines is seen too; `print!`, `eprintln!` and `writeln!` count as prints.
#[test]
fn no_print_in_src_writes_json_or_a_bare_variable_raw() {
    let raw = raw_print_scan();
    let mut found = Vec::new();
    for entry in fs::read_dir(Path::new(env!("CARGO_MANIFEST_DIR")).join("src")).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_some_and(|e| e == "rs") {
            let text = fs::read_to_string(&path).unwrap();
            for m in raw.find_iter(&text) {
                let line = text[..m.start()].matches('\n').count() + 1;
                found.push(format!("{}:{line}: {}", path.display(), m.as_str().split_whitespace().collect::<Vec<_>>().join(" ")));
            }
        }
    }
    assert!(found.is_empty(), "print through json_text or printable instead:\n{}", found.join("\n"));
}

/// The hooks' JSON answers are read by a harness that prints or feeds them on: every hidden character is an escape.
#[test]
fn the_hook_answers_write_hidden_characters_as_escapes() {
    use std::io::Write;
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let lib = w.repo.join("src/lib.rs").to_string_lossy().to_string();
    fs::write(transcript_dir(&w).join("aaaa0001-0000-4000-8000-000000000001.jsonl"), [
        prompt("2026-09-01T10:00:02.000Z", "wire it \u{1b}[2J\u{202e}x\u{e0041}", &cwd),
        reply("2026-09-01T10:00:09.000Z", "Wired.", Some(&lib)),
    ].join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let mut child = world_command(&w, NO_OLLAMA, MODEL).args(["file", "--hook"])
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
    let input = serde_json::json!({"session_id": "other", "tool_name": "Read", "tool_input": {"file_path": lib}});
    child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    let file_hook = String::from_utf8_lossy(&out.stdout).into_owned();
    let copilot = copilot_hook(&w, &w.db, "copilot --resume").1;
    let codex = codex_hook(&w, &w.db, "codex", &codex_start(&w, "startup")).1;
    for (hook, answer) in [("file --hook", &file_hook), ("copilot-hook", &copilot), ("codex-hook", &codex)] {
        assert!(answer.contains("wire it") && !answer.contains(HIDDEN), "{hook}: {answer:?}");
        assert!(answer.contains("u{1b}") || answer.contains("u001b"), "{hook}: {answer:?}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// The scan above finds what it is written to find: each form that a print can take.
#[test]
fn the_raw_print_scan_sees_each_form_of_print() {
    let raw = raw_print_scan();
    for hit in [r#"println!("{}", json!({"a": 1}))"#, "print!(\"{}\", text)", r#"eprintln!("{}", v.to_string())"#, r#"writeln!(out, "{}", json!(x))"#,
        r#"println!("{text}")"#, "println!(\n    \"{}\",\n    serde_json::json!({\"a\": 1}),\n)", "println!(\n    \"{}\", text\n)"] {
        assert!(raw.is_match(hit), "{hit}");
    }
    for clean in [r#"println!("{}", json_text(&v))"#, r#"println!("{}", printable(&x))"#, r#"eprintln!("gopola: {e}")"#, r#"println!("{n} turns")"#] {
        assert!(!raw.is_match(clean), "{clean}");
    }
}

#[test]
fn every_embed_request_asks_ollama_to_keep_the_model_30_minutes() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    gopola_with(&w, &fake.url, MODEL, &["search", "laptop"]);
    let bodies = fake.bodies.lock().unwrap();
    assert!(bodies.len() >= 2, "embed and search each send one: {bodies:?}");
    assert!(bodies.iter().all(|b| b["keep_alive"] == "30m"), "{bodies:?}");
}

#[test]
fn ollama_fixtures_hold_for_the_fake() {
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(replay_ollama_fixtures(&fake.url, false), 8);
}

/// What the fake does beyond the captured answers: d3's noul by the state's words, the rude modes that only
/// touch `/v1/systemone`, and the unload counter. The friction loop's tests rely on each of these.
#[test]
fn the_fake_answers_d3_by_state_and_counts_unloads() {
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).proxy(None).max_redirects(0).build().into();
    let ask = |url: &str, model: &str, state: &str| -> (u16, serde_json::Value) {
        let q = fixture("systemone-noul")["request"]["questions"].clone();
        let mut r = agent.post(format!("{url}/v1/systemone"))
            .send_json(serde_json::json!({"model": model, "state": state, "questions": q})).unwrap();
        (r.status().as_u16(), r.body_mut().read_json().unwrap())
    };
    let noul = |b: &serde_json::Value| b["answers"]["friction"]["noul"].as_f64().unwrap();
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(noul(&ask(&fake.url, fake_ollama::DECISION_MODEL, "No, that is WRONG").1), 0.9);
    assert_eq!(noul(&ask(&fake.url, fake_ollama::DECISION_MODEL, "I told you twice").1), 0.9);
    assert_eq!(noul(&ask(&fake.url, fake_ollama::DECISION_MODEL, "please add a test").1), 0.1);
    let (status, body) = ask(&fake.url, "other:1b", "x");
    assert_eq!((status, body["error"].as_str().unwrap()), (404, "model 'other:1b' not found"));
    assert_eq!(fake.systemone.lock().unwrap().len(), 4);
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), 0, "systemone is not an embed request");

    let out_of_range = FakeOllama::start_rude(8, MODEL, Rude::NoulOutOfRange);
    assert_eq!(noul(&ask(&out_of_range.url, fake_ollama::DECISION_MODEL, "x").1), 1.5);
    let no_model = FakeOllama::start_rude(8, MODEL, Rude::NoDecisionModel);
    assert_eq!(ask(&no_model.url, fake_ollama::DECISION_MODEL, "x").0, 404);

    let unload = |url: &str| agent.post(format!("{url}/api/generate"))
        .send_json(serde_json::json!({"model": fake_ollama::DECISION_MODEL, "keep_alive": 0})).unwrap().status().as_u16();
    assert_eq!(unload(&fake.url), 200);
    assert_eq!(fake.unloads.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[test]
#[ignore = "needs a real Ollama with embeddinggemma-2:270m and d3:4b-nvfp4; run by hand. The d3 replay loads d3 (about 4 GB, held 30 s); unload-d3.json runs after systemone-noul.json (files run in name order) and unloads it"]
fn ollama_contract_real_server() {
    // The same fixtures, against the real server, with the captured row length held exactly.
    let base = std::env::var("GOPOLA_OLLAMA").unwrap_or_else(|_| "http://localhost:11434".into());
    let agent: ureq::Agent = ureq::Agent::config_builder().http_status_as_error(false).proxy(None).max_redirects(0).build().into();
    let version = agent.get(format!("{base}/api/version")).call().unwrap().body_mut().read_to_string().unwrap();
    println!("ollama at {base}: {version}");
    assert_eq!(replay_ollama_fixtures(&base, true), 8);
    // And gopola end to end against it.
    let w = two_topic_world();
    gopola(&w, &["index", "--quiet"]);
    let (code, out, err) = gopola_with(&w, &base, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("embedded 2 turns"), "{out}");
    let len: i64 = rusqlite_open(&w.db).query_row("select length(vec) from vectors limit 1", [], |r| r.get(0)).unwrap();
    assert_eq!(len, 768 * 4);
    let (code404, _, err404) = gopola_with(&w, &base, "nope:1b", &["embed"]);
    assert_eq!(code404, 1);
    assert!(err404.contains("ollama pull nope:1b"), "{err404}");
}

/// What 0.3.0 (81f1665) printed for `gopola search safari cookie` on `two_topic_world()`, captured on
/// 2026-10-13 from a build of that commit. `--words` must print exactly this (plan Global Constraints).
const SAFARI_COOKIE_030: &str = "# no result has every term; these match some of 'safari cookie'\n\
2026-10-10  prompt      bbbbbbbb:1     sign-in fails on [safari]\n\
2026-10-10  reply       bbbbbbbb:1     The Secure [cookie] is dropped on http://localhost.\n";

#[test]
fn search_finds_by_meaning_what_words_miss() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let (_, words, _) = gopola_with(&w, &fake.url, MODEL, &["search", "running", "on", "my", "laptop", "--words", "-n", "1"]);
    assert!(!words.contains("aaaaaaaa"), "words alone cannot find it: {words}");
    let (code, out, _) = gopola_with(&w, &fake.url, MODEL, &["search", "running", "on", "my", "laptop", "-n", "1"]);
    assert_eq!(code, 0);
    assert!(out.contains("aaaaaaaa:1"), "meaning finds the ollama turn: {out}");
    assert!(out.contains("turn"), "a meaning-only hit is kind `turn`: {out}");
}

#[test]
fn search_words_flag_is_exactly_the_old_search() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["search", "safari", "cookie", "--words"]);
    assert_eq!(out, SAFARI_COOKIE_030);
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), 1, "only embed's request: --words asks Ollama nothing");
}

#[test]
fn gopola_search_words_never_contacts_ollama() {
    let w = two_topic_world();
    gopola(&w, &["index", "--quiet"]);
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(gopola_with(&w, &fake.url, MODEL, &["embed"]).0, 0);
    let before = fake.requests.load(std::sync::atomic::Ordering::SeqCst);
    let words = gopola_with(&w, &fake.url, MODEL, &["search", "safari", "cookie", "--words"]);
    let out = gopola_run(world_command(&w, &fake.url, MODEL).env("GOPOLA_SEARCH", "words").args(["search", "safari", "cookie"]));
    assert_eq!(out, words, "the variable is exactly --words");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), before, "no request to Ollama");
    // --meaning on the command line wins over the variable.
    let (code, _, err) = gopola_run(world_command(&w, &fake.url, MODEL).env("GOPOLA_SEARCH", "words").args(["search", "safari", "--meaning"]));
    assert_eq!(code, 0, "{err}");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), before + 1);
    // Anything else is refused, inert.
    let (code, _, err) = gopola_run(world_command(&w, &fake.url, MODEL).env("GOPOLA_SEARCH", "both\u{1b}[2J").args(["search", "safari"]));
    assert_eq!(code, 1);
    assert!(err.contains(r"GOPOLA_SEARCH is 'both\u{1b}[2J'") && !err.contains('\u{1b}'), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn doctor_names_the_model_and_search_settings() {
    let w = setup();
    let doctor = |envs: &[(&str, &str)]| {
        let mut c = world_command(&w, NO_OLLAMA, MODEL);
        for (k, v) in envs { c.env(k, v); }
        gopola_run(c.arg("doctor")).1
    };
    assert!(doctor(&[]).contains("info  models: friction local (d3 and the classifier, through Ollama); ask local (the reranker); search words and meaning"));
    let out = doctor(&[("GOPOLA_FRICTION_MODEL", "claude"), ("GOPOLA_ASK_MODEL", "claude:claude-sonnet-5"), ("GOPOLA_SEARCH", "words")]);
    assert!(out.contains("info  models: friction claude:haiku through your claude login; ask claude:claude-sonnet-5 through your claude login; search words only"), "{out}");
    let out = doctor(&[("GOPOLA_ASK_MODEL", "--yolo")]);
    assert!(out.contains("fix   GOPOLA_ASK_MODEL: '--yolo' is not local, claude or claude:<model>"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn search_exact_words_still_rank_first() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["search", "Secure", "cookie", "--json"]);
    let hits: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(hits[0]["ref"].as_str().unwrap().starts_with("bbbbbbbb"), "{out}");
    assert!(["words", "both"].contains(&hits[0]["via"].as_str().unwrap()), "{out}");
}

#[test]
fn search_falls_back_to_words_when_ollama_is_down() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    // Vectors exist and Ollama is gone: one line says why, then the word results.
    let (code, out, _) = gopola_with(&w, NO_OLLAMA, MODEL, &["search", "safari"]);
    assert_eq!(code, 0);
    assert!(out.starts_with("# meaning search off: ollama not reachable at http://127.0.0.1:9"), "{out}");
    assert!(out.contains("bbbbbbbb"), "{out}");
}

#[test]
fn search_falls_back_to_words_when_model_missing() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let other = FakeOllama::start(8, "some-other-model");
    let (_, out, _) = gopola_with(&w, &other.url, MODEL, &["search", "safari"]);
    assert!(out.starts_with("# meaning search off: model embeddinggemma-2:270m is not pulled (ollama pull embeddinggemma-2:270m); words only\n"), "{out}");
    assert!(out.contains("bbbbbbbb"), "{out}");
}

#[test]
fn search_kind_filter_uses_words_only() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let before = fake.requests.load(std::sync::atomic::Ordering::SeqCst);
    let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["search", "laptop", "--kind", "prompt"]);
    assert!(!out.contains("aaaaaaaa"), "{out}");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), before, "no query embedding under --kind");
}

/// Nothing embedded for the model: meaning has nothing to add, so search asks Ollama nothing and prints no
/// note; `doctor` and the SessionEnd hook are where a missing embed shows.
#[test]
fn search_without_vectors_makes_no_ollama_call_and_no_note() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["search", "safari"]);
    assert!(out.contains("bbbbbbbb") && !out.starts_with('#'), "{out}");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), 0, "no query embedding without vectors");
    let (_, down, _) = gopola_with(&w, NO_OLLAMA, MODEL, &["search", "safari"]);
    assert!(!down.contains("meaning search off"), "{down}");
}

/// `--order date` on the fused ranking: relevance picks the n hits, date orders them, newest first.
#[test]
fn search_order_date_sorts_the_fused_top_n_by_date() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let refs = |n: &str| -> Vec<String> {
        let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["search", "cookie", "dropped", "--order", "date", "-n", n, "--json"]);
        serde_json::from_str::<serde_json::Value>(&out).unwrap().as_array().unwrap().iter()
            .map(|h| h["ref"].as_str().unwrap()[..8].to_string()).collect()
    };
    assert_eq!(refs("1"), ["bbbbbbbb"], "the word hit is the most relevant, though aaaaaaaa is newer");
    assert_eq!(refs("2"), ["aaaaaaaa", "bbbbbbbb"], "both, newest first");
}

#[test]
fn usage_logs_word_hits_not_fused_hits() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    gopola_with(&w, &fake.url, MODEL, &["search", "zebra", "crossing"]);
    let c = rusqlite_open(&w.db);
    let hits: i64 = c.query_row("select hits from usage where cmd = 'search' order by rowid desc limit 1", [], |r| r.get(0)).unwrap();
    assert_eq!(hits, 0, "doctor must still see that no words matched");
}

/// With --json the note goes to stderr, so stdout stays one valid JSON document (R18).
#[test]
fn search_json_keeps_stdout_valid_when_meaning_is_off() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["search", "safari", "--json"]);
    assert_eq!(code, 0);
    let hits: serde_json::Value = serde_json::from_str(&out).unwrap_or_else(|e| panic!("stdout is not JSON ({e}): {out}"));
    assert!(!hits.as_array().unwrap().is_empty(), "{out}");
    assert!(err.contains("# meaning search off: ollama not reachable"), "note on stderr: {err}");
}

#[test]
fn doctor_reports_meaning_search_coverage() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    let (_, before, _) = gopola_with(&w, &fake.url, MODEL, &["doctor"]);
    assert!(before.contains("2 turn(s) have no vector for embeddinggemma-2:270m"), "{before}");
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let (_, after, _) = gopola_with(&w, &fake.url, MODEL, &["doctor"]);
    assert!(after.contains("meaning search: 2 of 2 turns embedded with embeddinggemma-2:270m"), "{after}");
    assert!(after.contains(&format!("ollama answers at {} with embeddinggemma-2:270m", fake.url)), "{after}");
    assert_eq!(after.matches("SessionEnd hook").count(), 1, "one SessionEnd line for both of its hooks: {after}");
    let (_, down, _) = gopola_with(&w, NO_OLLAMA, MODEL, &["doctor"]);
    assert!(down.contains("ollama not reachable at http://127.0.0.1:9"), "{down}");
}

/// A hung Ollama must not stall search: the query embedding gives up after 10 s (embed batches keep 120 s),
/// says so in the usual note, and the word results still print.
#[test]
fn search_gives_up_on_a_hung_ollama_and_prints_word_results() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let slow = FakeOllama::start_rude(8, MODEL, Rude::DelayMs(14_000));
    let t = std::time::Instant::now();
    let (code, out, _) = gopola_with(&w, &slow.url, MODEL, &["search", "safari"]);
    assert!(t.elapsed().as_secs() < 13, "gave up at 10 s, took {:?}", t.elapsed());
    assert_eq!(code, 0);
    assert!(out.starts_with("# meaning search off: "), "{out}");
    assert!(out.contains("answered too slowly") && out.contains("; words only\n"), "{out}");
    assert!(out.contains("bbbbbbbb"), "{out}");
}

/// The same 10 s for doctor's Ollama probe.
#[test]
fn doctor_probe_gives_up_on_a_hung_ollama() {
    let w = two_topic_world();
    gopola(&w, &["index", "--quiet"]);
    let slow = FakeOllama::start_rude(8, MODEL, Rude::DelayMs(14_000));
    let t = std::time::Instant::now();
    let (_, out, _) = gopola_with(&w, &slow.url, MODEL, &["doctor"]);
    assert!(t.elapsed().as_secs() < 13, "gave up at 10 s, took {:?}", t.elapsed());
    assert!(out.contains("answered too slowly"), "{out}");
}

/// Words found nothing and meaning found something: say so, as 0.3.0 said "no matches" (stderr with --json).
#[test]
fn search_marks_a_meaning_only_answer() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["search", "laptop"]);
    let mut lines = out.lines();
    assert_eq!(lines.next(), Some("# no result has every word; nearest by meaning"), "{out}");
    assert!(lines.next().unwrap().contains("aaaaaaaa:1"), "{out}");
    let (_, jout, jerr) = gopola_with(&w, &fake.url, MODEL, &["search", "laptop", "--json"]);
    assert!(serde_json::from_str::<serde_json::Value>(&jout).is_ok(), "{jout}");
    assert!(jerr.contains("# no result has every word; nearest by meaning"), "{jerr}");
    let (_, with_words, _) = gopola_with(&w, &fake.url, MODEL, &["search", "safari"]);
    assert!(!with_words.contains("nearest by meaning"), "{with_words}");
}

/// Sessions still open are embedded by their SessionEnd hook, so doctor must not tell you to run `gopola embed`.
#[test]
fn doctor_does_not_count_open_sessions_as_unembedded() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    let c = rusqlite_open(&w.db);
    c.execute("update sessions set ended_at = strftime('%Y-%m-%dT%H:%M:%fZ','now') where id like 'aaaaaaaa%'", []).unwrap();
    let (_, one, _) = gopola_with(&w, &fake.url, MODEL, &["doctor"]);
    assert!(one.contains("1 turn(s) have no vector for embeddinggemma-2:270m") && one.contains("1 in a session still open"), "{one}");
    c.execute("update sessions set ended_at = strftime('%Y-%m-%dT%H:%M:%fZ','now')", []).unwrap();
    let (_, both, _) = gopola_with(&w, &fake.url, MODEL, &["doctor"]);
    assert!(!both.contains("have no vector"), "{both}");
    assert!(both.contains("meaning search: 0 of 2 turns embedded") && both.contains("2 in a session still open"), "{both}");
}

/// `--meaning` that cannot be honoured says so, once.
#[test]
fn search_meaning_flag_says_why_it_was_not_used() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    let (_, none, _) = gopola_with(&w, &fake.url, MODEL, &["search", "safari", "--meaning"]);
    assert!(none.starts_with("# meaning not used: no turn has a vector for embeddinggemma-2:270m"), "{none}");
    assert!(none.contains("bbbbbbbb"), "{none}");
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    let (_, kind, _) = gopola_with(&w, &fake.url, MODEL, &["search", "safari", "--meaning", "--kind", "prompt"]);
    assert!(kind.starts_with("# meaning not used: --kind searches words only"), "{kind}");
    let (_, plain, _) = gopola_with(&w, &fake.url, MODEL, &["search", "safari", "--meaning"]);
    assert!(!plain.contains("meaning not used"), "{plain}");
}

/// A vector of another length (a re-pulled model tag) is skipped, never compared on its first dimensions.
#[test]
fn search_skips_vectors_of_another_length() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    gopola(&w, &["index", "--quiet"]);
    gopola_with(&w, &fake.url, MODEL, &["embed"]);
    rusqlite_open(&w.db).execute(
        "update vectors set vec = x'0000803f000000000000000000000000' where session_id like 'aaaaaaaa%'", []).unwrap();
    let (_, out, _) = gopola_with(&w, &fake.url, MODEL, &["search", "laptop", "--meaning", "--json"]);
    assert!(!out.contains("aaaaaaaa"), "the 4-float vector must not be ranked: {out}");
    assert!(out.contains("bbbbbbbb"), "{out}");
}

/// The SessionEnd hook indexes first, so the session's last turn is embedded by the hook that follows it.
#[test]
fn embed_indexes_first() {
    let w = two_topic_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = gopola_with(&w, &fake.url, MODEL, &["embed", "--quiet"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "");
    let n: i64 = rusqlite_open(&w.db).query_row("select count(*) from vectors", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 2, "embed --quiet embeds turns no earlier `index` had seen");
}

// handback: a subagent's last report, read from the parent transcript. Fixtures keep the real records'
// keys and carry synthetic text.

/// A parent transcript beside empty subagent files, in the layout Claude Code writes.
fn handback_world(w: &World, agents: &[&str], parent: &[serde_json::Value]) {
    handback_session(w, "5e55-0000", agents, parent)
}

fn handback_session(w: &World, session: &str, agents: &[&str], parent: &[serde_json::Value]) {
    let dir = transcript_dir(w);
    let subs = dir.join(session).join("subagents");
    fs::create_dir_all(&subs).unwrap();
    for a in agents {
        fs::write(subs.join(format!("agent-{a}.jsonl")), "{}\n").unwrap();
        fs::write(subs.join(format!("agent-{a}.meta.json")), r#"{"description":"synthetic","toolUseId":"toolu_x"}"#).unwrap();
    }
    let lines: Vec<String> = parent.iter().map(|v| v.to_string()).collect();
    fs::write(dir.join(format!("{session}.jsonl")), lines.join("\n") + "\n").unwrap();
}

/// What the harness sends: a frame, and the report with every line indented by two spaces.
fn peer_frame(id: &str, report: &str) -> String {
    let body: Vec<String> = report.lines().map(|l| format!("  {l}")).collect();
    format!("<agent-message from=\"{id}\">\n[Subagent hand-back] Synthetic preamble. The report follows:\n{}\n</agent-message>\n", body.join("\n"))
}

fn handback(w: &World, prefix: &str) -> (i32, String, String) {
    gopola_with(w, NO_OLLAMA, MODEL, &["handback", prefix])
}

#[test]
fn handback_prints_a_peer_message_without_its_frame_and_the_last_one_of_a_resumed_agent() {
    let w = setup();
    let user = |text: String| serde_json::json!({"type":"user","isMeta":true,"turnOrigin":"peer","message":{"role":"user","content":text}});
    handback_world(&w, &["a1peer0001"], &[
        user(format!("Another Claude session sent a message:\n{}", peer_frame("a1peer0001", "DONE\nfirst round"))),
        user(format!("Another Claude session sent a message:\n{}", peer_frame("a1peer0001", "DONE\n\n  indented line\nsecond round"))),
    ]);
    let (code, out, err) = handback(&w, "a1peer");
    assert_eq!((code, out.as_str()), (0, "DONE\n\n  indented line\nsecond round\n"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn handback_since_prints_every_report_from_that_time_oldest_first() {
    let w = setup();
    let user = |ts: &str, text: &str| serde_json::json!({"type":"user","timestamp":ts,"message":{"role":"user",
        "content":format!("Another Claude session sent a message:\n{}", peer_frame("a3since001", text))}});
    // written out of order: the order printed is the records' time
    handback_world(&w, &["a3since001"], &[
        user("2026-11-14T06:32:37.100Z", "DONE\nfollow-up"),
        user("2026-11-14T06:29:23.400Z", "DONE\nthe wave"),
        user("2026-11-14T06:10:00.000Z", "DONE\nan earlier round"),
    ]);
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["handback", "a3since", "--since", "2026-11-14T06:19:22Z"]);
    assert_eq!((code, out.as_str()), (0, "--- hand-back 2026-11-14T06:29:23.400Z ---\nDONE\nthe wave\n\n--- hand-back 2026-11-14T06:32:37.100Z ---\nDONE\nfollow-up\n"), "{err}");
    let (code, out, _) = gopola_with(&w, NO_OLLAMA, MODEL, &["handback", "a3since", "--since", "2026-11-14T07:00:00Z"]);
    assert_eq!((code, out.as_str()), (1, ""));
    // a hand-back within the --since second counts; --json lists each
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["handback", "a3since", "--since", "2026-11-14T06:32:37Z", "--json"]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["agent"].as_str(), v["handbacks"][0]["ts"].as_str(), v["handbacks"][0]["text"].as_str()),
        (Some("a3since001"), Some("2026-11-14T06:32:37.100Z"), Some("DONE\nfollow-up")));
    assert_eq!(v["handbacks"].as_array().map(Vec::len), Some(1));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn handback_reads_a_queued_command_attachment() {
    let w = setup();
    handback_world(&w, &["a2queued01"], &[serde_json::json!({"type":"attachment",
        "attachment":{"type":"queued_command","prompt":peer_frame("a2queued01", "DONE\nreached during a turn"),"commandMode":"prompt"}})]);
    let (code, out, err) = handback(&w, "a2que");
    assert_eq!((code, out.as_str()), (0, "DONE\nreached during a turn\n"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn handback_reads_the_result_of_a_task_notification_and_ignores_a_later_pointer() {
    let w = setup();
    let note = |result: &str| serde_json::json!({"type":"user","turnOrigin":"task_notification","message":{"role":"user","content":
        format!("<task-notification>\n<task-id>a3notice01</task-id>\n<status>completed</status>\n<summary>Agent \"x\" finished</summary>\n<result>{result}</result>\n<usage></usage>\n</task-notification>")}});
    handback_world(&w, &["a3notice01"], &[
        note("Findings: none.\nSecond line."),
        note("This agent's report was delivered to you as a message from \"a3notice01\" (its SubagentHandback call). Read it there.\n"),
    ]);
    let (code, out, err) = handback(&w, "a3notice");
    assert_eq!((code, out.as_str()), (0, "Findings: none.\nSecond line.\n"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The harness sends this while an agent waits on its own background work; the report comes later, or not yet.
#[test]
fn handback_skips_the_notice_that_the_agent_has_not_reported_yet() {
    let w = setup();
    let note = |ts: &str, result: &str| serde_json::json!({"type":"user","timestamp":ts,"turnOrigin":"task_notification","message":{"role":"user","content":
        format!("<task-notification>\n<task-id>a6notyet01</task-id>\n<status>completed</status>\n<result>{result}</result>\n</task-notification>")}});
    const NOT_YET: &str = "This agent has not reported yet: it is waiting on its own background work and will deliver its report through SubagentHandback.";
    handback_world(&w, &["a6notyet01"], &[note("2026-11-16T17:21:57.000Z", NOT_YET)]);
    let (code, out, err) = handback(&w, "a6notyet");
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    handback_world(&w, &["a6notyet01"], &[
        note("2026-11-16T17:21:57.000Z", NOT_YET),
        serde_json::json!({"type":"user","timestamp":"2026-11-16T17:40:00.000Z","message":{"role":"user",
            "content":format!("Another Claude session sent a message:\n{}", peer_frame("a6notyet01", "DONE\nthe report"))}}),
        note("2026-11-16T17:45:00.000Z", NOT_YET),
    ]);
    let (code, out, err) = handback(&w, "a6notyet");
    assert_eq!((code, out.as_str()), (0, "DONE\nthe report\n"), "a later notice does not replace the report: {err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn handback_reads_the_result_of_a_foreground_agent_call() {
    let w = setup();
    handback_world(&w, &["a4fore0001"], &[serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_x","content":[{"type":"text","text":"Verdict: fine."}]}]},
        "toolUseResult":{"status":"completed","agentId":"a4fore0001","agentType":"general-purpose","content":[{"type":"text","text":"Verdict: fine."}]}})]);
    let (code, out, err) = handback(&w, "a4fore");
    assert_eq!((code, out.as_str()), (0, "Verdict: fine.\n"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// 2026-11-05 (a real session): resuming a session's stopped builders needed their briefs and which of them had
/// handed back; a `jq` over the transcript was written for it twice.
#[test]
fn dispatches_lists_each_agent_and_message_with_its_agent_and_whether_a_hand_back_came() {
    use serde_json::json;
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let path = transcript_dir(&w).join("d15b0000-0000-4000-8000-000000000003.jsonl");
    let (a1, a2) = ("a1aaaaaaaaaaaaaaa", "a2bbbbbbbbbbbbbbb");
    let call = |ts: &str, id: &str, name: &str, input: serde_json::Value| json!({"type":"assistant","timestamp":ts,
        "message":{"role":"assistant","content":[{"type":"tool_use","id":id,"name":name,"input":input}]}}).to_string();
    let result = |ts: &str, id: &str, text: &str, r: serde_json::Value| json!({"type":"user","timestamp":ts,
        "message":{"role":"user","content":[{"type":"tool_result","tool_use_id":id,"content":[{"type":"text","text":text}]}]},"toolUseResult":r}).to_string();
    let user = |ts: &str, text: String| json!({"type":"user","timestamp":ts,"message":{"role":"user","content":text}}).to_string();
    let lines = [
        prompt("2026-11-05T06:00:00.000Z", "resume the builders", &cwd),
        call("2026-11-05T06:01:00.000Z", "u1", "Agent", json!({"description":"Build x","prompt":"Brief one.\nSecond line.","model":"sonnet","run_in_background":true})),
        result("2026-11-05T06:01:01.000Z", "u1", "Async agent launched", json!({"status":"async_launched","agentId":a1})),
        call("2026-11-05T06:02:00.000Z", "u2", "Agent", json!({"description":"Build y","prompt":"Brief two."})),
        result("2026-11-05T06:02:01.000Z", "u2", &format!("Async agent launched successfully.\nagentId: {a2} (internal ID)"), serde_json::Value::Null),
        call("2026-11-05T06:03:00.000Z", "u3", "Agent", json!({"description":"Build z","prompt":"Brief three."})),
        result("2026-11-05T06:03:01.000Z", "u3", "denied", json!("Permission for this action was denied by the auto mode classifier.")),
        user("2026-11-05T06:05:00.000Z", format!("<task-notification>\n<task-id>{a1}</task-id>\n<status>completed</status>\n<result>This agent has not reported yet: it is waiting on its own background work.</result>\n</task-notification>")),
        user("2026-11-05T06:10:00.000Z", format!("Another Claude session sent a message:\n{}", peer_frame(a1, "DONE\nbuilt x"))),
        user("2026-11-05T06:11:00.000Z", format!("<task-notification>\n<task-id>{a2}</task-id>\n<status>killed</status>\n<result>I'll start by reading.</result>\n</task-notification>")),
        call("2026-11-05T06:20:00.000Z", "u4", "SendMessage", json!({"to":a2,"recipient":a2,"recipient_kind":"agent","type":"message","message":"Fix round 1: carry on.\nMore.","content":"Fix round 1: carry on.…"})),
        result("2026-11-05T06:20:01.000Z", "u4", "sent", json!({"success":true,"resumedAgentId":a2})),
        call("2026-11-05T06:21:00.000Z", "u5", "SendMessage", json!({"to":"demo-app-ce","recipient":"demo-app-ce","recipient_kind":"name","summary":"Ask demo-app","type":"message","message":"Which repos?","content":"Which repos?"})),
        result("2026-11-05T06:21:01.000Z", "u5", "sent", json!({"success":true})),
    ];
    fs::write(&path, lines.join("\n") + "\n").unwrap();
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok, "{err}");

    let (ok, out, err) = gopola(&w, &["dispatches", "d15b"]);
    assert!(ok, "{err}");
    assert!(out.starts_with("# dispatches d15b0000: 3 Agent call(s), 2 SendMessage call(s); a hand-back after 2 of the 3 that reached an agent\n"), "{out}");
    assert!(out.contains(&format!("2026-11-05 06:01:00Z  Agent  \"Build x\"  → agent {a1} (sonnet, background)  async launched  hand-back: returned 06:10:00Z\nBrief one.\nSecond line.\n")), "{out}");
    assert!(out.contains(&format!("Agent  \"Build y\"  → agent {a2}  async launched  hand-back: stopped 06:11:00Z\n")), "the id from the content line: {out}");
    assert!(out.contains("Agent  \"Build z\"  → no agent  refused: Permission for this action was denied"), "{out}");
    assert!(out.contains(&format!("SendMessage  \"Fix round 1: carry on.\"  → agent {a2} (agent)  sent  hand-back: none\nFix round 1: carry on.\nMore.\n")), "the whole message, not the cut copy: {out}");
    assert!(out.contains("SendMessage  \"Ask demo-app\"  → demo-app-ce (name)  sent  \n"), "{out}");

    let (_, out, _) = gopola(&w, &["dispatches", "d15b", "--grep", "Brief two", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let d = v["dispatches"].as_array().unwrap();
    assert_eq!(d.len(), 1, "{out}");
    assert_eq!((d[0]["agent"].as_str(), d[0]["handback"]["state"].as_str()), (Some(a2), Some("stopped")), "{out}");
    let (_, out, _) = gopola(&w, &["dispatches", "d15b", "--head", "1"]);
    assert!(out.contains("Brief one.\n… 1 more lines"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn handback_exits_1_while_the_agent_has_returned_nothing() {
    let w = setup();
    handback_world(&w, &["a5wait0001"], &[serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_x","content":[{"type":"text","text":"Async agent launched"}]}]},
        "toolUseResult":{"status":"async_launched","agentId":"a5wait0001","description":"synthetic"}})]);
    let (code, out, err) = handback(&w, "a5wait");
    assert_eq!((code, out.as_str()), (1, ""));
    assert!(err.contains("a5wait0001 has no hand-back in") && err.contains("5e55-0000.jsonl"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_session_prefix_is_text_not_a_like_pattern() {
    let w = setup();
    write_session(&w, "abcd1234-0000-4000-8000-000000000001", "2026-09-03T10:00:00.000Z", &[("one", "r")]);
    // An id with a backslash: the prefix `a\_` must not reach it if the doubling of `\` is lost.
    write_session(&w, "a\\xbcd234-0000-4000-8000-000000000002", "2026-09-03T11:00:00.000Z", &[("two", "r")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    for p in ["_bcd", "%", "ab%", "a\\_"] {
        let (ok, _, err) = gopola(&w, &["show", p]);
        assert!(!ok && err.contains(&format!("no session starting with '{p}'")), "show {p}: {err}");
        // A stand-in that is not Claude: a regression must never start the real CLI.
        let out = world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", "/usr/bin/false").args(["summarize", p]).output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(!out.status.success() && err.contains(&format!("no session starting with '{p}'")), "summarize {p}: {err}");
        let (ok, _, err) = gopola(&w, &["timeline", &format!("{p}:1")]);
        assert!(!ok && err.contains(&format!("no session starting with '{p}'")), "timeline {p}: {err}");
    }
    assert!(gopola(&w, &["show", "ABCD"]).0, "an upper-case prefix still resolves");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A transcript's file name is its session id, and a re-indexed session's search rows go by that id: a name that
/// holds `%` or `_` takes no other session's rows with it.
#[test]
fn indexing_a_wildcard_named_transcript_keeps_other_sessions_search_rows() {
    let w = setup();
    write_session(&w, "abcd1234-0000-4000-8000-000000000001", "2026-09-03T10:00:00.000Z", &[("wire the uploader", "Wired the uploader.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    for stem in ["%", "_bcd1234-0000-4000-8000-000000000001"] {
        write_session(&w, stem, "2026-09-04T10:00:00.000Z", &[("other words", "r")]);
        assert!(gopola(&w, &["index", "--quiet"]).0);
        for kind in ["prompt", "reply"] {
            let (ok, out, err) = gopola(&w, &["search", "uploader", "--kind", kind]);
            assert!(ok && out.contains("abcd1234"), "{kind} row after indexing {stem}: {out} {err}");
        }
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// A session id is a file name and may hold `:`: reading `abc` again leaves the rows of the session `abc:x` alone.
#[test]
fn indexing_a_session_keeps_the_search_rows_of_a_session_whose_id_it_prefixes() {
    let w = setup();
    let id = "abcd1234-0000-4000-8000-000000000001";
    write_session(&w, &format!("{id}:x"), "2026-09-04T10:00:00.000Z", &[("other words", "r")]);
    write_session(&w, id, "2026-09-03T10:00:00.000Z", &[("wire the uploader", "Wired the uploader.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    write_session(&w, id, "2026-09-03T10:00:00.000Z", &[("wire the uploader", "Wired the uploader."), ("then the tests", "Done.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    // A search that finds nothing prints the word too, so look for the bracketed hit.
    for (term, kind) in [("other", "prompt"), ("uploader", "reply"), ("tests", "prompt")] {
        let (ok, out, err) = gopola(&w, &["search", term, "--kind", kind]);
        assert!(ok && out.contains(&format!("[{term}]")), "{kind} row for {term}: {out} {err}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// A transcript names its session by its file and writes its own times: neither is trusted to be ASCII.
#[test]
fn a_multibyte_id_or_time_prints_without_a_panic() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let lib = w.repo.join("src/lib.rs").to_string_lossy().to_string();
    fs::write(transcript_dir(&w).join("aéééé-0000-4000-8000-000000000001.jsonl"), [
        prompt("2026-11-0é-01T10:00:00.000Z", "wire the uploader", &cwd),
        reply("2026-11-0é-01T10:00:10.000Z", "Wired.", Some(&lib)),
    ].join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index", "--quiet"]).0);
    for args in [&["recent", "--since", "2026"][..], &["search", "uploader"], &["file", lib.as_str()]] {
        let (ok, out, err) = gopola(&w, args);
        assert!(ok && !err.contains("panicked"), "{args:?}: {err}");
        assert!(out.contains("aéééé-00") || out.contains("2026-11-0é"), "{args:?}: {out}");
    }
    // `file --hook` cuts the time in its own line (src/insight.rs:140).
    use std::io::Write;
    let mut child = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).current_dir(&w.repo)
        .args(["file", "--hook"]).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(format!(r#"{{"session_id":"other","tool_name":"Read","tool_input":{{"file_path":"{lib}"}}}}"#).as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("2026-11-0é"), "{out:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn handback_exits_2_for_a_prefix_that_matches_two_agents_or_none_given() {
    let w = setup();
    handback_world(&w, &["a6twin0001", "a6twin0002"], &[]);
    let (code, _, err) = handback(&w, "a6");
    assert_eq!(code, 2);
    assert!(err.contains("a6twin0001") && err.contains("a6twin0002"), "{err}");
    let (code, _, _) = gopola_with(&w, NO_OLLAMA, MODEL, &["handback"]);
    assert_eq!(code, 2);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn help_and_version_are_words_after_the_command() {
    let w = setup();
    let (ok, out, err) = gopola(&w, &["search", "what", "version", "did", "we", "ship"]);
    assert!(ok && out.starts_with("no matches for 'what version did we ship'"), "{out}{err}");
    let (_, out, _) = gopola(&w, &["search", "help", "me"]);
    assert!(out.starts_with("no matches for 'help me'"), "{out}");
    let (ok, out, _) = gopola(&w, &["version"]);
    assert!(ok && out.starts_with("gopola "), "{out}");
    let (ok, out, _) = gopola(&w, &["help"]);
    assert!(ok && out.contains("gopola index [--full]"), "{out}");
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["search", "what", "about", "--label", "x"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("search does not take --label"), "{err}");
    let (ok, out, _) = gopola(&w, &["search", "--", "what", "about", "--label", "x"]);
    assert!(ok && out.starts_with("no matches for 'what about --label x'"), "{out}");
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "what", "about", "--label", "x"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("ask does not take --label"), "{err}");
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["search", "--setup", "foo"]);
    assert_eq!(code, 2, "{err}");
    assert!(err.contains("search does not take --setup"), "{err}");
    for (words, flag) in [(&["ask", "how", "did", "--full", "mode", "work"][..], "ask does not take --full"),
        (&["search", "foo", "--grep", "bar"][..], "search does not take --grep")] {
        let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, words);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains(flag), "{err}");
    }
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["search", "foo", "--", "--grep", "bar"]);
    assert!(code == 0 && out.starts_with("no matches for 'foo --grep bar'"), "{out}{err}");
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["search", "-p", "all", "--project", "all", "--since", "2000",
        "--until", "9999", "--kind", "turn", "--order", "date", "-n", "5", "--limit", "5", "--words", "--meaning", "--json", "foo"]);
    assert_eq!(code, 0, "{out}{err}");
    // ask's own flags pass the parser; it then stops at the missing model file (exit 1), never at the parser (exit 2).
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "-p", "all", "--project", "all", "--since", "2000",
        "--until", "9999", "--json", "foo"]);
    assert_ne!(code, 2, "{err}");
    // --setup is ask's own flag: with a question it meets ask's own "not both" rule, not the parser's refusal.
    if cfg!(target_os = "macos") {
        let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "--setup", "foo"]);
        assert_eq!(code, 2, "{err}");
        assert!(err.contains("not both"), "{err}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

fn queued_note(ts: &str, id: &str, result: &str) -> serde_json::Value {
    serde_json::json!({"type":"attachment","timestamp":ts,"attachment":{"type":"queued_command","commandMode":"task-notification",
        "prompt":format!("<task-notification>\n<task-id>{id}</task-id>\n<status>completed</status>\n<summary>Agent \"x\" finished</summary>\n<result>{result}</result>\n</task-notification>")}})
}

#[test]
fn handback_reads_a_task_notification_queued_during_a_turn() {
    let w = setup();
    handback_world(&w, &["a7qnote001"], &[queued_note("2026-09-01T10:00:00.000Z", "a7qnote001", "Queued note report.\nLine two.")]);
    let (code, out, err) = handback(&w, "a7qnote");
    assert_eq!((code, out.as_str()), (0, "Queued note report.\nLine two.\n"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn handback_prefers_a_later_queued_notification_to_an_earlier_report() {
    let w = setup();
    let early = serde_json::json!({"type":"user","timestamp":"2026-09-01T10:00:00.000Z","message":{"role":"user","content":
        format!("Another Claude session sent a message:\n{}", peer_frame("a8resume01", "first report"))}});
    handback_world(&w, &["a8resume01"], &[early, queued_note("2026-09-01T10:05:00.000Z", "a8resume01", "second report")]);
    let (code, out, err) = handback(&w, "a8resume");
    assert_eq!((code, out.as_str()), (0, "second report\n"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn handback_takes_the_latest_report_across_two_parent_sessions_of_one_agent() {
    let w = setup();
    handback_session(&w, "5e55-0001", &["a9twice001"], &[serde_json::json!({"type":"user","timestamp":"2026-09-01T10:00:00.000Z","message":{"role":"user","content":"nothing yet"}})]);
    handback_session(&w, "5e55-0002", &["a9twice001"], &[queued_note("2026-09-01T11:00:00.000Z", "a9twice001", "only in the second session")]);
    let (code, out, err) = handback(&w, "a9twice");
    assert_eq!((code, out.as_str()), (0, "only in the second session\n"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

// ---- authored / blame -------------------------------------------------------------------------------

fn git_out(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git").arg("-C").arg(repo).args(args).output().unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

/// git with both dates pinned (and another author when given), so a commit lands inside or outside the window.
fn git_at(repo: &Path, iso: &str, author: Option<(&str, &str)>, args: &[&str]) -> String {
    let mut cmd = Command::new("git");
    cmd.arg("-C").arg(repo).env("GIT_AUTHOR_DATE", iso).env("GIT_COMMITTER_DATE", iso);
    if let Some((name, email)) = author {
        cmd.env("GIT_AUTHOR_NAME", name).env("GIT_AUTHOR_EMAIL", email);
    }
    let st = cmd.args(args).status().unwrap();
    assert!(st.success(), "git {args:?}");
    git_out(repo, &["rev-parse", "HEAD"])
}

fn commit_files(repo: &Path, files: &[(&str, &str)], msg: &str, iso: &str, author: Option<(&str, &str)>) -> String {
    for (f, text) in files {
        let p = repo.join(f);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    git(repo, &["add", "-A"]);
    git_at(repo, iso, author, &["commit", "-q", "-m", msg])
}

/// One session, 10:00–10:10, and a history around it: commits on the ref by sha, a cherry-pick after the
/// session (patch-id), a rewrite with new content (subject), a pruned branch whose copy can only match by
/// subject, a teammate's commit inside the window, a branch that never lands, a merge and a version bump.
fn authored_world() -> (World, std::collections::HashMap<&'static str, String>) {
    let w = setup();
    let r = &w.repo;
    let mut sha = std::collections::HashMap::new();
    git(r, &["checkout", "-q", "-b", "dev"]);
    let base = commit_files(r, &[("src/app.txt", "one\ntwo\nthree\n"), ("VERSION", "1.0.0\n")], "base", "2026-09-01T09:00:00+00:00", None);
    sha.insert("beta", commit_files(r, &[("src/app.txt", "ONE\ntwo\nthree\n")], "feat: beta", "2026-09-01T10:01:00+00:00", None));
    sha.insert("gamma", commit_files(r, &[("src/app.txt", "ONE\ntwo\nTHREE\n")], "teammate: gamma", "2026-09-01T10:02:00+00:00",
        Some(("Other Person", "other@example.com"))));
    for (branch, file, text, msg, iso) in [
        ("work", "src/alpha.txt", "alpha\n", "feat: alpha", "2026-09-01T10:03:00+00:00"),
        ("side", "src/delta.txt", "delta draft\n", "feat: delta", "2026-09-01T10:04:00+00:00"),
        ("tmp", "src/eps.txt", "eps\n", "feat: epsilon", "2026-09-01T10:05:00+00:00"),
        ("wip", "src/wip.txt", "wip\n", "wip: never merged", "2026-09-01T10:06:00+00:00"),
        ("feature", "src/zeta.txt", "zeta\n", "feat: zeta", "2026-09-01T10:07:00+00:00"),
    ] {
        git(r, &["checkout", "-q", "-b", branch, &base]);
        sha.insert(msg, commit_files(r, &[(file, text)], msg, iso, None));
    }
    git(r, &["checkout", "-q", "dev"]);
    sha.insert("merge", git_at(r, "2026-09-01T10:08:00+00:00", None, &["merge", "-q", "--no-ff", "-m", "Merge branch 'feature'", "feature"]));
    sha.insert("bump", commit_files(r, &[("VERSION", "1.0.1\n")], "chore: bump version to 1.0.1", "2026-09-01T10:09:00+00:00", None));
    // After the session: the side branches reach dev rewritten, and someone edits by hand.
    sha.insert("alpha2", git_at(r, "2026-09-01T11:00:00+00:00", None, &["cherry-pick", "--allow-empty", &sha["feat: alpha"]]));
    sha.insert("delta2", commit_files(r, &[("src/delta.txt", "delta final\nsecond line\n")], "feat: delta", "2026-09-01T11:10:00+00:00", None));
    sha.insert("eps2", git_at(r, "2026-09-01T11:20:00+00:00", None, &["cherry-pick", &sha["feat: epsilon"]]));
    sha.insert("hand", commit_files(r, &[("src/app.txt", "ONE\nTWO\nTHREE\n")], "hand: outside the window", "2026-09-01T12:00:00+00:00", None));

    let cwd = w.repo.to_string_lossy().to_string();
    let lines = [prompt("2026-09-01T10:00:00.000Z", "build the features", &cwd), reply("2026-09-01T10:10:00.000Z", "Done.", None)];
    fs::write(transcript_dir(&w).join("0a0a0a0a-0000-4000-8000-000000000001.jsonl"), lines.join("\n") + "\n").unwrap();
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok, "{err}");
    // After indexing: a commit inside the window that the commits table never saw (only the live re-run
    // finds it), and the epsilon branch pruned, so its recorded sha has no object left.
    sha.insert("eta", commit_files(r, &[("src/eta.txt", "eta\n")], "feat: eta", "2026-09-01T10:09:30+00:00", None));
    git(r, &["branch", "-q", "-D", "tmp"]);
    git(r, &["reflog", "expire", "--expire=now", "--all"]);
    git(r, &["gc", "-q", "--prune=now"]);
    assert!(!Command::new("git").arg("-C").arg(r).args(["cat-file", "-e", &sha["feat: epsilon"]]).status().unwrap().success());
    (w, sha)
}

fn by_subject(v: &serde_json::Value) -> std::collections::BTreeMap<String, (String, String)> {
    v["commits"].as_array().unwrap().iter()
        .map(|c| (c["subject"].as_str().unwrap().to_string(), (c["sha"].as_str().unwrap().to_string(), c["match"].as_str().unwrap().to_string())))
        .collect()
}

#[test]
fn authored_follows_session_commits_onto_the_ref() {
    let (w, sha) = authored_world();
    let repo = w.repo.to_string_lossy().to_string();
    let (ok, out, err) = gopola(&w, &["authored", &repo, "--ref", "dev", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let got = by_subject(&v);
    let want = [
        ("feat: beta", "beta", "sha"), ("feat: alpha", "alpha2", "patch-id"), ("feat: delta", "delta2", "subject-only"),
        ("feat: epsilon", "eps2", "subject-only"), ("feat: zeta", "feat: zeta", "sha"), ("Merge branch 'feature'", "merge", "sha"),
        ("chore: bump version to 1.0.1", "bump", "sha"), ("feat: eta", "eta", "sha"),
    ];
    assert_eq!(got.len(), want.len(), "{out}");
    for (subject, key, kind) in want {
        assert_eq!(got.get(subject), Some(&(sha[key].clone(), kind.to_string())), "{subject}: {out}");
    }
    assert!(!got.contains_key("teammate: gamma") && !got.contains_key("hand: outside the window") && !got.contains_key("base"), "{out}");
    assert_eq!(v["not_counted"]["other_authors"]["Other Person"], 1, "{out}");
    assert_eq!(v["not_counted"]["other_author_commits"][0]["sha"], sha["gamma"].as_str(), "{out}");
    assert_eq!(v["not_counted"]["not_on_ref"], 1, "{out}");
    assert_eq!(v["not_counted"]["not_on_ref_commits"][0]["subject"], "wip: never merged", "{out}");
    assert_eq!(v["identity"], "t@example.com");
    assert_eq!(v["commits"][0]["sessions"][0], "0a0a0a0a-0000-4000-8000-000000000001", "{out}");

    // Merges and bumps go only when asked, and the output says how many.
    let (ok, out, _) = gopola(&w, &["authored", &repo, "--ref", "dev", "--no-merges", "--no-bumps"]);
    assert!(ok);
    assert!(out.contains("6 commits from 1 sessions"), "{out}");
    assert!(out.contains("1 merges (--no-merges) · 1 version bumps (--no-bumps)"), "{out}");
    assert!(out.contains("1 recorded by other authors (Other Person 1)"), "{out}");
    assert!(out.contains(&format!("{}  0a0a0a0a           patch-id", &sha["alpha2"][..9])), "{out}");

    // --path keeps the lines under it and counts the commits that change nothing there.
    let (ok, out, _) = gopola(&w, &["authored", &repo, "--ref", "dev", "--path", "src", "--json"]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["summary"]["commits"], 6, "{out}");
    assert_eq!((v["summary"]["added"].as_i64(), v["summary"]["deleted"].as_i64()), (Some(7), Some(1)), "{out}");
    assert_eq!(v["summary"]["files"], 6, "{out}");
    assert_eq!(v["summary"]["outside_path"], 2, "{out}");
    assert_eq!(v["summary"]["top_dirs"][0]["dir"], "src", "{out}");

    // A session that starts after --since has nothing.
    let (ok, out, _) = gopola(&w, &["authored", &repo, "--ref", "dev", "--since", "2026-09-02"]);
    assert!(ok);
    assert!(out.contains("0 commits from 0 sessions"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn blame_marks_the_lines_session_commits_wrote() {
    let (w, sha) = authored_world();
    let (ok, out, err) = gopola(&w, &["blame", "src/app.txt", "--ref", "dev"]);
    assert!(ok, "{err}");
    assert!(out.contains("# src/app.txt @ dev: 1 of 3 lines from Claude sessions (33.3%)"), "{out}");
    assert!(out.contains(&format!("    1 {} 0a0a0a0a   ONE", &sha["beta"][..9])), "{out}");
    assert!(out.contains(&format!("    2 {} -          TWO", &sha["hand"][..9])), "{out}");
    assert!(out.contains(&format!("    3 {} -          THREE", &sha["gamma"][..9])), "{out}");

    let (ok, out, _) = gopola(&w, &["blame", "src", "--ref", "dev", "--summary", "--json"]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["claude"].as_u64(), v["total"].as_u64()), (Some(7), Some(9)), "{out}");
    assert_eq!(v["files"][0]["file"], "src/delta.txt", "most Claude lines first: {out}");
    let app = v["files"].as_array().unwrap().iter().find(|f| f["file"] == "src/app.txt").unwrap();
    assert_eq!((app["claude"].as_u64(), app["total"].as_u64()), (Some(1), Some(3)), "{out}");

    // A file on the ref that is not on disk (another branch is checked out).
    git(&w.repo, &["checkout", "-q", "work"]);
    assert!(!w.repo.join("src/zeta.txt").exists());
    let (ok, out, err) = gopola(&w, &["blame", "src/zeta.txt", "--ref", "dev", "--summary"]);
    assert!(ok, "{err}");
    assert!(out.contains("# blame src/zeta.txt @ dev: 1 of 1 lines from Claude sessions (100.0%) in 1 of 1 files"), "{out}");
    let (ok, _, err) = gopola(&w, &["blame", "src/nowhere.txt", "--ref", "dev"]);
    assert!(!ok && err.contains("not on dev: src/nowhere.txt"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn blame_ignores_whitespace_by_default_and_prints_ranges() {
    let w = setup();
    let r = &w.repo;
    commit_files(r, &[("f.txt", "w\nx\ny\nz\nq\n")], "feat: session work", "2026-09-01T10:05:00+00:00", None);
    commit_files(r, &[("f.txt", "w\n  x\ny\n    z\nq\n")], "style: reindent", "2026-09-01T12:00:00+00:00", None);
    commit_files(r, &[("f.txt", "w\n  x\ny\n    z\nhand\n")], "hand: last line", "2026-09-01T12:30:00+00:00", None);
    let cwd = w.repo.to_string_lossy().to_string();
    let lines = [prompt("2026-09-01T10:00:00.000Z", "write it", &cwd), reply("2026-09-01T10:10:00.000Z", "Done.", None)];
    fs::write(transcript_dir(&w).join("0a0a0a0a-0000-4000-8000-000000000001.jsonl"), lines.join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);

    let (ok, out, err) = gopola(&w, &["blame", "f.txt", "--summary"]);
    assert!(ok, "{err}");
    assert!(out.contains("4 of 5 lines from Claude sessions (80.0%)"), "{out}");
    let (_, out, _) = gopola(&w, &["blame", "f.txt", "--summary", "--no-ignore-whitespace"]);
    assert!(out.contains("2 of 5 lines from Claude sessions (40.0%)"), "{out}");

    let (_, out, _) = gopola(&w, &["blame", "f.txt", "--ranges"]);
    assert!(out.contains("0a0a0a0a  1-4\n"), "{out}");
    let (_, out, _) = gopola(&w, &["blame", "f.txt", "--ranges", "--no-ignore-whitespace"]);
    assert!(out.contains("0a0a0a0a  1 3\n"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn two_clones_of_one_repo_are_two_projects() {
    let w = setup();
    let other = w.base.join("repos").join("Other").join("demo-app");
    fs::create_dir_all(&other).unwrap();
    for (dir, id, text) in [(&w.repo, "aaaa0001", "work in the first clone"), (&other, "bbbb0002", "work in the second clone")] {
        let d = w.projects.join(dir.to_string_lossy().replace('/', "-"));
        fs::create_dir_all(&d).unwrap();
        let cwd = dir.to_string_lossy().to_string();
        fs::write(d.join(format!("{id}-0000-4000-8000-000000000001.jsonl")),
            [prompt("2026-09-01T10:00:00.000Z", text, &cwd), reply("2026-09-01T10:00:10.000Z", "Done.", None)].join("\n") + "\n").unwrap();
    }
    assert!(gopola(&w, &["index"]).0);
    let from = |dir: &Path| {
        let out = bare_gopola().env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects)
            .env("GOPOLA_OLLAMA", NO_OLLAMA).current_dir(dir).args(["recent"]).output().unwrap();
        String::from_utf8_lossy(&out.stdout).to_string()
    };
    let (first, second) = (from(&w.repo), from(&other));
    assert!(first.contains("# gopola: demo-app,") && first.contains("first clone") && !first.contains("second clone"), "{first}");
    assert!(second.contains("# gopola: Other/demo-app,") && second.contains("second clone") && !second.contains("first clone"), "{second}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A transcript line with its `sessionId` (and `entrypoint`, when given) set.
fn as_session(line: String, id: &str, entrypoint: Option<&str>) -> String {
    let mut v: serde_json::Value = serde_json::from_str(&line).unwrap();
    v["sessionId"] = id.into();
    if let Some(e) = entrypoint { v["entrypoint"] = e.into(); }
    v.to_string()
}

#[test]
fn import_files_a_cloud_transcript_from_a_branch_or_a_file_under_this_repo() {
    let w = setup();
    // git names the checkout by its real path (/private/var/… on macOS); Claude Code's copy must name the same one.
    let repo = fs::canonicalize(&w.repo).unwrap();
    commit_at(&repo, "base", "2026-10-16T09:00:00+00:00");
    let cloud = [
        as_session(prompt("2026-10-16T14:22:30.000Z", "write the track 5 plan", "/home/user/demo-app"), "cloud-0001", Some("remote")),
        as_session(reply("2026-10-16T14:30:00.000Z", "The plan has 11 tasks.", None), "cloud-0001", None),
        as_session(prompt("2026-10-16T22:04:00.000Z", "shut the VM down", "/home/user/demo-app"), "cloud-0001", Some("remote")),
    ].join("\n") + "\n";
    // The export step in the README: one commit on its own branch, no checkout.
    fs::write(w.base.join("t.jsonl"), &cloud).unwrap();
    let run = |args: &[&str]| {
        let out = Command::new("git").arg("-C").arg(&repo).args(args).output().unwrap();
        assert!(out.status.success(), "git {args:?}");
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    let blob = run(&["hash-object", "-w", &w.base.join("t.jsonl").to_string_lossy()]);
    let tree = {
        let mut mk = Command::new("git").arg("-C").arg(&repo).arg("mktree")
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        use std::io::Write;
        mk.stdin.take().unwrap().write_all(format!("100644 blob {blob}\ttranscript.jsonl\n").as_bytes()).unwrap();
        String::from_utf8(mk.wait_with_output().unwrap().stdout).unwrap().trim().to_string()
    };
    let commit = run(&["commit-tree", &tree, "-m", "transcript"]);
    run(&["update-ref", "refs/heads/transcript/plan", &commit]);

    let (ok, out, err) = gopola(&w, &["import", "transcript/plan:transcript.jsonl"]);
    assert!(ok, "{err}");
    assert!(out.starts_with("imported cloud-00 into demo-app: 2 turns, 2026-10-16T14:22:30.000Z → 2026-10-16T22:04:00.000Z"), "{out}");
    let (ok, out, _) = gopola(&w, &["show", "cloud-0001"]);
    assert!(ok && out.contains("> write the track 5 plan") && out.contains("> shut the VM down"), "{out}");
    let (_, out, _) = gopola(&w, &["search", "VM", "--kind", "prompt", "--json"]);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap().as_array().unwrap().len(), 1, "{out}");
    let (ok, out, err) = gopola(&w, &["weight", "cloud-0001"]);
    assert!(ok && out.starts_with("# weight cloud-00"), "{out}{err}");

    // `claude -p --teleport` writes its copy under ~/.claude/projects marked sdk-cli, which index reads as nothing.
    let tp_dir = w.projects.join(repo.to_string_lossy().replace('/', "-"));
    fs::create_dir_all(&tp_dir).unwrap();
    let cwd = repo.to_string_lossy().to_string();
    let copy = [
        as_session(prompt("2026-10-17T08:00:00.000Z", "review the cookie probe", &cwd), "tp-0002", Some("sdk-cli")),
        as_session(reply("2026-10-17T08:05:00.000Z", "Safari keeps it.", None), "tp-0002", None),
    ].join("\n") + "\n";
    fs::write(tp_dir.join("tp-0002.jsonl"), &copy).unwrap();
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["show", "tp-0002", "--json"]);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["turns"].as_array().map(Vec::len), Some(0), "{out}");
    let (ok, out, err) = gopola(&w, &["import", &tp_dir.join("tp-0002.jsonl").to_string_lossy()]);
    assert!(ok && out.starts_with("imported tp-0002 into demo-app: 1 turns"), "{out}{err}");
    // The import keeps the session through later runs that see Claude Code's copy again (grown, too), and through --full.
    let grown = copy + &as_session(prompt("2026-10-17T09:00:00.000Z", "a later turn in the local copy", &cwd), "tp-0002", Some("sdk-cli")) + "\n";
    fs::write(tp_dir.join("tp-0002.jsonl"), grown).unwrap();
    for args in [&["index"][..], &["index", "--full"][..]] {
        assert!(gopola(&w, args).0);
        let (_, out, _) = gopola(&w, &["show", "tp-0002"]);
        assert!(out.contains("> review the cookie probe") && !out.contains("later turn"), "{args:?}: {out}");
        let (_, out, _) = gopola(&w, &["show", "cloud-0001"]);
        assert!(out.contains("> write the track 5 plan"), "{args:?}: {out}");
    }
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("index is current"), "Claude Code's copy is not stale: {out}");

    // Imported again from another repository: one copy remains, so later runs index nothing.
    let other = w.base.join("repos").join("other-app");
    fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q"]);
    let out = bare_gopola().env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects)
        .env("GOPOLA_OLLAMA", NO_OLLAMA).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex")).current_dir(&other).args(["import", &w.base.join("t.jsonl").to_string_lossy()]).output().unwrap();
    assert!(String::from_utf8_lossy(&out.stdout).starts_with("imported cloud-00 into other-app"), "{out:?}");
    for _ in 0..2 {
        let (_, out, _) = gopola(&w, &["index", "--json"]);
        assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["files_indexed"], 0, "{out}");
    }

    // Refusals.
    fs::write(w.base.join("not.jsonl"), "{\"type\":\"user\"}\n").unwrap();
    for (arg, says) in [
        ("no-such-file", "no such file, and not a <ref>:<path>"),
        ("transcript/plan:missing.jsonl", "git show transcript/plan:missing.jsonl:"),
        (&*w.base.join("not.jsonl").to_string_lossy(), "not a Claude Code transcript"),
    ] {
        let (ok, _, err) = gopola(&w, &["import", arg]);
        assert!(!ok && err.contains(says), "{arg}: {err}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// One transcript's records: a prompt and `calls` model calls of `ctx` tokens each. `chain` is the record's
/// `session_id`: after a `/clear`, Claude Code writes a new transcript whose records keep the first one's id there.
fn chain_part(id: &str, chain: &str, day: &str, calls: u64, ctx: u64) -> String {
    use serde_json::json;
    let mut lines = vec![json!({"type": "user", "sessionId": id, "session_id": chain, "turnOrigin": "human",
        "message": {"content": "go on"}, "timestamp": format!("{day}T10:00:00Z")}).to_string()];
    for i in 0..calls {
        lines.push(json!({"type": "assistant", "sessionId": id, "session_id": chain, "timestamp": format!("{day}T10:0{}:00Z", i + 1),
            "message": {"id": format!("{id}-m{i}"), "content": [], "usage": {"input_tokens": ctx}}}).to_string());
    }
    // The last records of a transcript carry no session_id.
    lines.push(json!({"type": "ai-title", "aiTitle": "a job", "sessionId": id}).to_string());
    lines.join("\n") + "\n"
}

/// 2026-10-28, a real job: `weight` showed only the transcript before the first `/clear`.
#[test]
fn weight_lists_every_transcript_of_a_clear_chain() {
    let w = setup();
    let (root, part, other) = ("aaaa1111-0000-4000-8000-000000000001", "bbbb2222-0000-4000-8000-000000000002", "cccc3333-0000-4000-8000-000000000003");
    let dir = transcript_dir(&w);
    // A job forked from an interactive session opens with that session's records.
    let forked = r#"{"type":"attachment","attachment":{"type":"x"},"session_id":"dddd4444-0000-4000-8000-000000000004","timestamp":"2026-10-24T09:00:00Z"}"#;
    fs::write(dir.join(format!("{root}.jsonl")), format!("{forked}\n{}", chain_part(root, root, "2026-10-24", 2, 1000))).unwrap();
    fs::write(dir.join(format!("{part}.jsonl")), chain_part(part, root, "2026-10-27", 3, 5000)).unwrap();
    fs::write(dir.join(format!("{other}.jsonl")), chain_part(other, other, "2026-10-25", 4, 9000)).unwrap();
    assert!(gopola(&w, &["index"]).0);
    for asked in ["aaaa1111", "bbbb2222"] {
        let (ok, out, err) = gopola(&w, &["weight", asked]);
        assert!(ok, "{err}");
        assert!(out.contains("chain aaaa1111: 2 transcripts"), "{asked}: {out}");
        let rows: Vec<&str> = out.lines().filter(|l| l.contains("2026-10-2")).filter(|l| l.trim_start().starts_with(['1', '2'])).collect();
        assert_eq!(rows.len(), 2, "{asked}: {out}");
        assert!(rows[0].contains("aaaa1111") && rows[0].contains("2026-10-24 09:00"), "{out}");
        assert!(rows[1].contains("bbbb2222") && rows[1].split_whitespace().any(|x| x == "3"), "the part's 3 calls: {out}");
        assert!(!out.contains("cccc3333"), "another session is not in the chain: {out}");
    }
    let (_, out, _) = gopola(&w, &["weight", "bbbb2222", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["chain"]["id"], root);
    assert_eq!(v["chain"]["parts"][1]["calls"], 3);
    assert_eq!(v["chain"]["parts"][1]["median"], 5000);
    let (_, out, _) = gopola(&w, &["weight", "cccc3333"]);
    assert!(!out.contains("chain"), "a session with no /clear prints no chain: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// 2026-11-13, software-factory add684fe: skill calls were counted with `search -n 1000 | rg -c`, which stops at 10 rows
/// without -n and also counts rows that only name the skill's path.
#[test]
fn skills_counts_skill_calls_by_name() {
    use serde_json::json;
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let dir = transcript_dir(&w);
    let skill = |ts: &str, calls: &[(&str, Option<&str>)]| reply_running(ts, "ok",
        &calls.iter().map(|(s, a)| ("Skill", json!({"skill": s, "args": a}))).collect::<Vec<_>>());
    let one = [
        prompt("2026-11-01T10:00:00Z", "wrap up", &cwd),
        skill("2026-11-01T10:00:01Z", &[("session-retro", None), ("session-retro", None)]),
        prompt("2026-11-02T10:00:00Z", "write a skill; read ~/.claude/skills/session-retro/SKILL.md", &cwd),
        skill("2026-11-02T10:00:01Z", &[("superpowers:writing-skills", None), ("session-retro", Some("live"))]),
    ];
    fs::write(dir.join("aaaa0001-0000-4000-8000-000000000001.jsonl"), one.join("\n") + "\n").unwrap();
    let two = [prompt("2026-11-03T10:00:00Z", "<command-message>session-retro</command-message>\n<command-name>/session-retro</command-name>", &cwd),
        reply("2026-11-03T10:00:01Z", "Retro done.", None)];
    fs::write(dir.join("bbbb0002-0000-4000-8000-000000000002.jsonl"), two.join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);

    let (ok, out, err) = gopola(&w, &["skills", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["project"], "all", "across projects unless --project names one");
    let row = |name: &str| v["skills"].as_array().unwrap().iter().find(|s| s["skill"] == name).cloned().unwrap_or_default();
    let r = row("session-retro");
    assert_eq!((r["calls"].as_u64(), r["sessions"].as_u64(), r["slash"].as_u64()), (Some(2), Some(1), Some(1)),
        "two turns call it (a repeated call in a turn is one); the path in a prompt is not a call; one /session-retro: {out}");
    assert_eq!((r["first"].as_str(), r["last"].as_str(), r["projects"].clone()), (Some("2026-11-01"), Some("2026-11-02"), json!(["demo-app"])));
    assert_eq!(row("superpowers:writing-skills")["calls"], 1);
    assert!(row("writing-skills").is_null(), "a plugin's name is its own: {out}");

    let (_, out, _) = gopola(&w, &["skills", "writing-skills", "session-retro"]);
    let lines: Vec<&str> = out.lines().filter(|l| l.contains("writing-skills") || l.contains("session-retro")).collect();
    assert_eq!(lines.len(), 2, "exactly the names asked: {out}");
    assert!(lines.iter().any(|l| l.starts_with("writing-skills") && l.split_whitespace().nth(1) == Some("0")), "a name asked for shows zeros: {out}");
    // 0.19.0's Opus review, S2: a row of zeros was logged as a hit.
    let hits = || rusqlite_open(&w.db).query_row("select hits from usage where cmd = 'skills' order by rowid desc limit 1", [], |r| r.get::<_, i64>(0)).unwrap();
    assert_eq!(hits(), 1, "only session-retro was called");
    gopola(&w, &["skills", "writing-skills"]);
    assert_eq!(hits(), 0, "a name with no call is no hit");
    fs::remove_dir_all(&w.base).unwrap();
}

/// 2026-11-12, copilot-orchestration 9c783c76: each agent's first call was read with a hand `jq` over
/// `subagents/agent-*.jsonl`, joined to `agent-*.meta.json`, because `weight` on a subagent file printed nothing.
#[test]
fn weight_agents_measures_each_subagent_transcript() {
    let w = setup();
    let id = "eeee7777-0000-4000-8000-000000000007";
    write_session(&w, id, "2026-11-12T10:00:00Z", &[("dispatch two", "Dispatched.")]);
    let sub = transcript_dir(&w).join(id).join("subagents");
    fs::create_dir_all(&sub).unwrap();
    let call = |ts: &str, mid: &str, ctx: u64| serde_json::json!({"type": "assistant", "isSidechain": true, "timestamp": ts,
        "message": {"id": mid, "content": [], "usage": {"input_tokens": 3, "cache_creation_input_tokens": ctx - 3, "cache_read_input_tokens": 0, "output_tokens": 7}}}).to_string();
    // The name order (a1, b2) is not the start order (b2, a1).
    for (agent, ty, desc, start, ctxs) in [("a1", "general-purpose", "Build the thing", "2026-11-12T10:05:00Z", [59862, 70000]),
        ("b2", "worker", "Review the thing", "2026-11-12T10:01:00Z", [48283, 52000])] {
        let lines = [call(start, &format!("{agent}m1"), ctxs[0]), call(start, &format!("{agent}m1"), ctxs[0]), call(start, &format!("{agent}m2"), ctxs[1])];
        fs::write(sub.join(format!("agent-{agent}.jsonl")), lines.join("\n") + "\n").unwrap();
        fs::write(sub.join(format!("agent-{agent}.meta.json")), serde_json::json!({"agentType": ty, "description": desc}).to_string()).unwrap();
    }
    assert!(gopola(&w, &["index"]).0);

    let (ok, out, err) = gopola(&w, &["weight", "eeee7777", "--agents", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let a = v["agents"].as_array().unwrap();
    let got: Vec<(&str, &str, u64, u64, u64)> = a.iter().map(|x| (x["agent"].as_str().unwrap(), x["type"].as_str().unwrap(),
        x["calls"].as_u64().unwrap(), x["first_context"].as_u64().unwrap(), x["max"].as_u64().unwrap())).collect();
    assert_eq!(got, [("b2", "worker", 2, 48283, 52000), ("a1", "general-purpose", 2, 59862, 70000)], "start order, one call per message id: {out}");
    assert_eq!((a[0]["description"].as_str(), a[0]["output_tokens"].as_u64()), (Some("Review the thing"), Some(14)));
    let (_, out, _) = gopola(&w, &["weight", "eeee7777", "--agents"]);
    assert!(out.lines().any(|l| l.contains("b2") && l.contains("worker") && l.contains("48283") && l.contains("Review the thing")), "{out}");
    let (_, plain, _) = gopola(&w, &["weight", "eeee7777", "--json"]);
    assert!(serde_json::from_str::<serde_json::Value>(&plain).unwrap().get("agents").is_none(), "only on request: {plain}");

    // A Workflow agent's transcript sits a folder deeper, and is all sidechain records too.
    let deeper = sub.join("workflows/wf_1");
    fs::create_dir_all(&deeper).unwrap();
    fs::copy(sub.join("agent-b2.jsonl"), deeper.join("agent-c3.jsonl")).unwrap();
    let (ok, out, err) = gopola(&w, &["weight", &deeper.join("agent-c3.jsonl").to_string_lossy()]);
    assert!(ok && out.contains("model calls  2") && out.contains("first 48k"), "a subagent file measures its own calls: {out}{err}");
    // 0.19.0's Opus review, S1 (owner, 2026-11-13: list them): --agents lists a Workflow's agents too.
    fs::write(deeper.join("agent-c3.meta.json"), serde_json::json!({"agentType": "workflow-subagent", "description": "verify:r1"}).to_string()).unwrap();
    let (_, out, _) = gopola(&w, &["weight", "eeee7777", "--agents", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let got: Vec<(&str, &str)> = v["agents"].as_array().unwrap().iter().map(|x| (x["agent"].as_str().unwrap(), x["type"].as_str().unwrap())).collect();
    assert_eq!(got, [("b2", "worker"), ("c3", "workflow-subagent"), ("a1", "general-purpose")], "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

fn bash_use(ts: &str, id: &str, name: &str, cmd: &str) -> String {
    serde_json::json!({"type": "assistant", "timestamp": ts, "message": {"role": "assistant",
        "content": [{"type": "tool_use", "id": id, "name": name, "input": {"command": cmd}}]}}).to_string()
}

/// Shapes from real Bash results (2026-11-05): content is a string; `is_error` with `Exit code N` first; the
/// varying keys sit in `toolUseResult`.
fn bash_result(ts: &str, id: &str, content: &str, is_error: bool, extra: serde_json::Value) -> String {
    serde_json::json!({"type": "user", "timestamp": ts, "toolUseResult": extra, "message": {"role": "user",
        "content": [{"type": "tool_result", "tool_use_id": id, "content": content, "is_error": is_error}]}}).to_string()
}

/// One session with four Bash calls and a Read, and one subagent with one Bash call.
fn commands_world() -> (World, String) {
    let w = setup();
    let id = "eeee5555-0000-4000-8000-000000000005";
    let cwd = w.repo.to_string_lossy().to_string();
    let dir = transcript_dir(&w);
    // Where Claude Code saves an output too large for the transcript.
    let full = dir.join(id).join("tool-results/b1.txt");
    fs::create_dir_all(full.parent().unwrap()).unwrap();
    let forty: Vec<String> = (1..=40).map(|i| format!("line {i}")).collect();
    fs::write(&full, forty.join("\n")).unwrap();
    let preview = "<persisted-output>\nOutput too large (1KB). Full output saved to: x\n\nPreview (first 2KB):\nline 1\n</persisted-output>";
    let lines = [
        prompt("2026-09-01T10:00:00Z", "start docker", &cwd),
        // "Docker" in the text passes the line filter, so only the exact match on the command leaves this call out.
        serde_json::json!({"type": "assistant", "timestamp": "2026-09-01T10:00:01Z", "message": {"role": "assistant", "content": [
            {"type": "text", "text": "Is Docker up?"}, {"type": "tool_use", "id": "b1", "name": "Bash", "input": {"command": "docker info"}}]}}).to_string(),
        bash_result("2026-09-01T10:00:04Z", "b1", "failed to connect to the docker API", false,
            serde_json::json!({"stdout": "failed to connect to the docker API", "stderr": "", "interrupted": false})),
        bash_use("2026-09-01T10:00:05Z", "b2", "Bash", "false; echo boom"),
        bash_result("2026-09-01T10:00:06Z", "b2", "Exit code 2\nboom", true, serde_json::json!("Error: Exit code 2\nboom")),
        bash_use("2026-09-01T10:00:07Z", "b3", "Bash", "open -a Docker; say \"hi\""),
        bash_result("2026-09-01T10:00:09Z", "b3", preview, false,
            serde_json::json!({"stdout": "line 1", "persistedOutputPath": full.to_string_lossy(), "interrupted": false})),
        serde_json::json!({"type": "assistant", "timestamp": "2026-09-01T10:00:10Z", "message": {"role": "assistant",
            "content": [{"type": "tool_use", "id": "r1", "name": "Read", "input": {"file_path": "/x"}}]}}).to_string(),
        bash_use("2026-09-01T10:00:11Z", "b4", "Bash", "sleep 999"),
        // A copy of a request, with no timestamp: 17,153 of these on 2026-11-05 hold earlier tool_use blocks again.
        serde_json::json!({"type": "api-request-blob", "hash": "h", "message": {"content": [
            {"type": "tool_use", "id": "b9", "name": "Bash", "input": {"command": "cd /x && docker info"}}]}}).to_string(),
    ];
    fs::write(dir.join(format!("{id}.jsonl")), lines.join("\n") + "\n").unwrap();
    let sub = dir.join(id).join("subagents");
    fs::create_dir_all(&sub).unwrap();
    let agent = [
        bash_use("2026-09-01T10:00:02Z", "a1", "bash", "cargo test"),
        bash_result("2026-09-01T10:00:03Z", "a1", "token ghp_abcdefghijklmnopqrstuvwxyz0123456789 ok", false, serde_json::Value::Null),
    ];
    fs::write(sub.join("agent-abc123.jsonl"), agent.join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);
    (w, id.to_string())
}

/// 2026-11-04, a real session: "how did session 8a089f5e start Docker" took `show --grep` (commands cut at about
/// 150 characters), `show --turn` (no commands) and two hand-written jq programs over the raw transcript.
#[test]
fn commands_lists_bash_calls_with_status_output_and_subagents() {
    let (w, _) = commands_world();
    let (ok, out, err) = gopola(&w, &["commands", "eeee5555", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let c = v["commands"].as_array().unwrap();
    let got: Vec<(&str, &str, &str)> = c.iter().map(|x| (x["command"].as_str().unwrap(), x["source"].as_str().unwrap(), x["status"].as_str().unwrap())).collect();
    assert_eq!(got, [("docker info", "session", "ok"), ("cargo test", "agent", "ok"), ("false; echo boom", "session", "exit 2"),
        ("open -a Docker; say \"hi\"", "session", "ok"), ("sleep 999", "session", "no result")], "time order, subagent included, no Read");
    assert_eq!(c[1]["agent"], "abc123");
    assert_eq!((c[0]["ts"].as_str(), c[0]["result_ts"].as_str()), (Some("2026-09-01T10:00:01Z"), Some("2026-09-01T10:00:04Z")));
    assert_eq!(c[2]["exit"], 2);
    assert_eq!(c[2]["output"], "boom", "the Exit code line is the status, not output");
    assert_eq!(c[3]["output"].as_str().unwrap().lines().count(), 40, "a persisted output is printed whole");
    assert_eq!(c[1]["output"], "token [redacted:github-token] ok");
    assert!(c[4]["result_ts"].is_null());

    let (_, out, _) = gopola(&w, &["commands", "eeee5555"]);
    assert!(out.contains("agent abc123") && out.contains("exit 2") && out.contains("$ open -a Docker; say \"hi\"") && out.contains("line 40"), "{out}");
    let (_, out, _) = gopola(&w, &["commands", "eeee5555", "--head", "1"]);
    assert!(out.contains("line 1\n") && !out.contains("line 2\n") && out.contains("… 39 more lines"), "cut only on request: {out}");
    // 2026-11-12, a client session: a command's output held storage keys, so only the command text could be kept.
    let (_, out, _) = gopola(&w, &["commands", "eeee5555", "--no-output"]);
    assert!(out.contains("$ open -a Docker") && out.contains("exit 2") && !out.contains("line 1") && !out.contains("more lines")
        && !out.contains("\nboom") && !out.contains("[redacted"), "{out}");
    let (_, out, _) = gopola(&w, &["commands", "eeee5555", "--no-output", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["commands"].as_array().unwrap().iter().all(|x| x.get("output").is_none() && x["command"].is_string()), "{out}");

    let exact = |g: &str| -> Vec<String> {
        let (_, out, _) = gopola(&w, &["commands", "eeee5555", "--grep", g, "--json"]);
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        v["commands"].as_array().unwrap().iter().map(|x| x["command"].as_str().unwrap().to_string()).collect()
    };
    assert_eq!(exact("Docker"), ["open -a Docker; say \"hi\""], "exact and case-sensitive");
    assert_eq!(exact("say \"hi\""), ["open -a Docker; say \"hi\""], "a quote in the needle");
    assert_eq!(exact("cargo"), ["cargo test"], "a subagent's command is searched too");
    // A Workflow's agent sits under subagents/workflows/wf_<run>/ (0.19.0's Opus review, S1; owner, 2026-11-13).
    let run = transcript_dir(&w).join("eeee5555-0000-4000-8000-000000000005/subagents/workflows/wf_1");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("agent-wf1.jsonl"), bash_use("2026-09-01T10:00:12Z", "w1", "Bash", "just test") + "\n").unwrap();
    let (_, out, _) = gopola(&w, &["commands", "eeee5555", "--grep", "just test", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["commands"][0]["command"].as_str(), v["commands"][0]["agent"].as_str()), (Some("just test"), Some("wf1")), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn commands_searches_sessions_by_exact_substring() {
    let (w, id) = commands_world();
    write_session(&w, "ffff6666-0000-4000-8000-000000000006", "2026-09-02T10:00:00Z", &[("other work", "done")]);
    assert!(gopola(&w, &["index"]).0);
    let (ok, out, err) = gopola(&w, &["commands", "--grep", "open -a Docker", "--project", "all", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let c = v["commands"].as_array().unwrap();
    assert_eq!(c.len(), 1, "{out}");
    assert_eq!(c[0]["session"], id.as_str());
    assert_eq!(c[0]["result_ts"], "2026-09-01T10:00:09Z");
    assert_eq!(v["sessions_read"], 2);
    let (_, out, _) = gopola(&w, &["commands", "--grep", "open -a Docker"]);
    assert!(out.contains("eeee5555") && out.contains("$ open -a Docker"), "the default project is this repo's: {out}");
    let (ok, _, err) = gopola(&w, &["commands"]);
    assert!(!ok && err.contains("commands needs a session or --grep"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

fn hook(ts: &str, a: serde_json::Value) -> String {
    serde_json::json!({"type": "attachment", "timestamp": ts, "attachment": a}).to_string()
}

/// 2026-11-09, session 49a0f556: the loop checks after the rename pulled a transcript's hook records out with
/// `rg -o … | sort | uniq -c`, twice. Shapes as counted over every transcript on 2026-11-10.
#[test]
fn hooks_lists_each_run_with_status_blocks_and_subagents() {
    let w = setup();
    let id = "abab7777-0000-4000-8000-000000000007";
    let cwd = w.repo.to_string_lossy().to_string();
    let dir = transcript_dir(&w);
    let lines = [
        prompt("2026-09-01T10:00:00Z", "PreToolUse:Bash hook error: [x]: a prompt that quotes a block", &cwd),
        hook("2026-09-01T10:00:01Z", serde_json::json!({"type": "hook_success", "hookName": "SessionStart:startup", "hookEvent": "SessionStart",
            "command": "gopola index --quiet", "exitCode": 0, "durationMs": 79, "stdout": "# gopola: one\ntwo", "stderr": "", "content": "# gopola: one\ntwo"})),
        hook("2026-09-01T10:00:02.000Z", serde_json::json!({"type": "hook_additional_context", "hookName": "SessionStart", "content": ["You have superpowers."]})),
        bash_use("2026-09-01T10:00:03Z", "b1", "Bash", "for t in $f; do :; done"),
        bash_result("2026-09-01T10:00:04Z", "b1", "PreToolUse:Bash hook error: [$HOME/.local/bin/zshguard hook]: zshguard refused this command", true,
            serde_json::json!("Error: PreToolUse:Bash hook error: …")),
        // A copy of a request repeats the block: not a run of its own.
        serde_json::json!({"type": "api-request-blob", "message": {"content": [{"type": "tool_result", "tool_use_id": "b1",
            "content": "PreToolUse:Bash hook error: [$HOME/.local/bin/zshguard hook]: zshguard refused this command", "is_error": true}]}}).to_string(),
        hook("2026-09-01T10:00:05Z", serde_json::json!({"type": "async_hook_response", "hookName": "PreToolUse:Bash", "hookEvent": "PreToolUse",
            "toolName": "Bash", "response": {}, "stdout": "", "stderr": "[Hook] bootstrap\n", "exitCode": 0})),
        hook("2026-09-01T10:00:06Z", serde_json::json!({"type": "hook_non_blocking_error", "hookName": "Stop", "hookEvent": "Stop",
            "stderr": "Failed with non-blocking status code: /bin/sh: planlint-docs-hook: not found", "stdout": "", "exitCode": 127, "command": "Checking the docs' claims", "durationMs": 12})),
        hook("2026-09-01T10:00:07Z", serde_json::json!({"type": "hook_cancelled", "hookName": "Stop", "hookEvent": "Stop", "command": "Checking the docs' claims",
            "durationMs": 60242, "timedOut": true, "timeoutMs": 60000})),
        hook("2026-09-01T10:00:08Z", serde_json::json!({"type": "hook_system_message", "hookName": "Stop", "hookEvent": "Stop", "content": "planlint: 85 stale claim(s)"})),
        serde_json::json!({"type": "user", "isMeta": true, "timestamp": "2026-09-01T10:00:09Z", "message": {"role": "user",
            "content": "Stop hook feedback:\n[~/.claude/stop-hook-git-check.sh]: There are untracked files"}}).to_string(),
    ];
    fs::write(dir.join(format!("{id}.jsonl")), lines.join("\n") + "\n").unwrap();
    let sub = dir.join(id).join("subagents");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("agent-abc123.jsonl"), hook("2026-09-01T10:00:02.500Z",serde_json::json!({"type": "hook_success", "hookName": "PreToolUse:Read",
        "command": "gopola file --hook", "exitCode": 0, "durationMs": 1500, "stdout": "", "stderr": ""})) + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);

    let (ok, out, err) = gopola(&w, &["hooks", "abab7777", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let h = v["hooks"].as_array().unwrap();
    let got: Vec<(&str, &str, &str)> = h.iter().map(|x| (x["hook"].as_str().unwrap(), x["status"].as_str().unwrap(), x["command"].as_str().unwrap())).collect();
    assert_eq!(got, [
        ("SessionStart:startup", "ok", "gopola index --quiet"),
        ("SessionStart", "context", ""),
        ("PreToolUse:Read", "ok", "gopola file --hook"),
        ("PreToolUse:Bash", "blocked", "$HOME/.local/bin/zshguard hook"),
        ("PreToolUse:Bash", "ok", ""),
        ("Stop", "exit 127", "Checking the docs' claims"),
        ("Stop", "timed out", "Checking the docs' claims"),
        ("Stop", "message", ""),
        ("Stop", "blocked", "~/.claude/stop-hook-git-check.sh"),
    ], "time order; the quoted prompt and the request copy are not runs");
    assert_eq!(h[2]["agent"], "abc123");
    assert_eq!(h[3]["message"], "zshguard refused this command");
    assert_eq!(h[6]["duration_ms"], 60242);

    let (_, out, _) = gopola(&w, &["hooks", "abab7777"]);
    assert!(out.contains("9 hook run(s), 1 by subagents, 4 not ok"), "{out}");
    assert!(out.contains("  ! zshguard refused this command") && out.contains("  ! There are untracked files") && out.contains("1.5s"), "{out}");
    assert!(!out.contains("# gopola: one"), "output only with --head: {out}");
    let (_, out, _) = gopola(&w, &["hooks", "abab7777", "--head", "1"]);
    assert!(out.contains("  > # gopola: one\n  … 1 more lines") && out.contains("  > You have superpowers."), "{out}");
    let (_, out, _) = gopola(&w, &["hooks", "abab7777", "--grep", "Stop", "--json"]);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["hooks"].as_array().unwrap().len(), 4, "--grep matches the hook name too");
    // A Workflow's agent (0.19.0's Opus review, S1; owner, 2026-11-13).
    let run = sub.join("workflows/wf_1");
    fs::create_dir_all(&run).unwrap();
    fs::write(run.join("agent-wf1.jsonl"), hook("2026-09-01T10:00:10Z", serde_json::json!({"type": "hook_success", "hookName": "PreToolUse:Bash",
        "command": "zshguard hook", "exitCode": 0, "durationMs": 5, "stdout": "", "stderr": ""})) + "\n").unwrap();
    let (_, out, _) = gopola(&w, &["hooks", "abab7777"]);
    assert!(out.contains("10 hook run(s), 2 by subagents, 4 not ok"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// Set a file's modification time `secs` seconds into the past, so `archive` sees it as quiet.
fn age(p: &Path, secs: u64) {
    let t = std::time::SystemTime::now() - std::time::Duration::from_secs(secs);
    fs::File::options().write(true).open(p).unwrap().set_modified(t).unwrap();
}

fn unzstd(p: &Path) -> Vec<u8> {
    zstd::decode_all(fs::File::open(p).unwrap()).unwrap()
}

/// Claude Code deletes transcripts after cleanupPeriodDays (default 30); on 2026-11-09 the index went back to
/// 2026-08-20 while the oldest transcript left was 2026-10-10.
#[test]
fn archive_copies_quiet_files_once_and_again_when_they_grow() {
    use std::io::Write;
    let w = setup();
    let id = "abab0000-0000-4000-8000-000000000001";
    write_session(&w, id, "2026-09-01T10:00:00Z", &[("keep this", "kept")]);
    write_session(&w, "f2e50000-0000-4000-8000-000000000002", "2026-09-01T10:00:00Z", &[("still going", "yes")]);
    let dir = transcript_dir(&w);
    let main = dir.join(format!("{id}.jsonl"));
    let sub = dir.join(id).join("subagents/agent-a1.jsonl");
    let out = dir.join(id).join("tool-results/b1.txt");
    let memory = dir.join("memory/MEMORY.md");
    for (p, text) in [(&sub, "{\"a\":1}\n"), (&out, "line 1\n"), (&memory, "- a note\n")] {
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, text).unwrap();
    }
    for p in [&main, &sub, &out, &memory] { age(p, 7200) }

    let archive = w.base.join("archive");
    let copy = |p: &Path| PathBuf::from(format!("{}.zst", archive.join(p.strip_prefix(&w.projects).unwrap()).display()));
    let (ok, o, err) = gopola(&w, &["archive", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&o).unwrap();
    assert_eq!(v["copied"], 3, "{o}");
    for p in [&main, &sub, &out] { assert!(copy(p).is_file(), "{}", p.display()) }
    assert!(!copy(&memory).exists(), "memory folders are not transcripts");
    assert!(!copy(&dir.join("f2e50000-0000-4000-8000-000000000002.jsonl")).exists(), "a file written in the last hour waits");
    assert_eq!(unzstd(&copy(&main)), fs::read(&main).unwrap());

    let (_, o, _) = gopola(&w, &["archive", "--json"]);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&o).unwrap()["copied"], 0, "{o}");
    fs::OpenOptions::new().append(true).open(&main).unwrap().write_all(b"{\"type\":\"x\"}\n").unwrap();
    age(&main, 7200);
    let (_, o, _) = gopola(&w, &["archive"]);
    assert!(o.starts_with("archived 1 file"), "{o}");
    assert_eq!(unzstd(&copy(&main)), fs::read(&main).unwrap());
    fs::remove_dir_all(&w.base).unwrap();
}

fn files_under(d: &Path, out: &mut Vec<PathBuf>) {
    for e in fs::read_dir(d).unwrap().flatten() {
        if e.path().is_dir() { files_under(&e.path(), out) } else { out.push(e.path()) }
    }
}

#[test]
fn readers_answer_from_the_archive_once_claude_code_deleted_the_originals() {
    let (w, _) = commands_world();
    let dir = transcript_dir(&w);
    let (root, part) = ("aaaa1111-0000-4000-8000-000000000001", "bbbb2222-0000-4000-8000-000000000002");
    fs::write(dir.join(format!("{root}.jsonl")), chain_part(root, root, "2026-10-24", 2, 1000)).unwrap();
    fs::write(dir.join(format!("{part}.jsonl")), chain_part(part, root, "2026-10-27", 3, 5000)).unwrap();
    handback_world(&w, &["a4fore0001"], &[serde_json::json!({"type":"user","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"toolu_x","content":[{"type":"text","text":"Verdict: fine."}]}]},
        "toolUseResult":{"status":"completed","agentId":"a4fore0001","agentType":"general-purpose","content":[{"type":"text","text":"Verdict: fine."}]}})]);
    assert!(gopola(&w, &["index"]).0);
    let mut files = Vec::new();
    files_under(&dir, &mut files);
    files.sort(); // the chain's first transcript is aged first, so its part stays the later one
    for f in &files { age(f, 7200) }

    let asks: [&[&str]; 3] = [&["commands", "eeee5555", "--json"], &["weight", "bbbb2222", "--json"], &["dispatches", "eeee5555", "--json"]];
    let answers = || -> Vec<String> {
        let mut v: Vec<String> = asks.iter().map(|a| { let (ok, out, err) = gopola(&w, a); assert!(ok, "{a:?}: {err}"); out }).collect();
        v.push(handback(&w, "a4fore").1);
        v
    };
    let before = answers();
    assert!(before[0].contains("line 40") && before[1].contains("\"chain\"") && before[3] == "Verdict: fine.\n", "{before:?}");
    assert!(gopola(&w, &["archive"]).0);
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(answers(), before);
    fs::remove_dir_all(&w.base).unwrap();
}

/// Roadmap gap 2: one `index --full` used to wipe every session whose transcript Claude Code had deleted.
#[test]
fn index_full_rebuilds_from_the_archive_and_keeps_sessions_it_cannot_reread() {
    let w = setup();
    let (a, b) = ("a1c00000-0000-4000-8000-000000000001", "b1c00000-0000-4000-8000-000000000002");
    write_session(&w, a, "2026-09-01T10:00:00Z", &[("archived prompt zebra", "ok")]);
    write_session(&w, b, "2026-09-02T10:00:00Z", &[("lost prompt walrus", "ok"), ("second one", "ok")]);
    assert!(gopola(&w, &["index"]).0);
    let dir = transcript_dir(&w);
    age(&dir.join(format!("{a}.jsonl")), 7200);
    assert!(gopola(&w, &["archive"]).0);
    // Claude Code's cleanup: a has a copy in the archive, b has none anywhere.
    fs::remove_file(dir.join(format!("{a}.jsonl"))).unwrap();
    fs::remove_file(dir.join(format!("{b}.jsonl"))).unwrap();

    let (ok, out, err) = gopola(&w, &["index", "--full", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["turns_written"], 1, "a is read again from its copy: {out}");
    let (_, out, _) = gopola(&w, &["recent", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let turns: Vec<(String, i64)> = v["sessions"].as_array().unwrap().iter()
        .map(|s| (s["id"].as_str().unwrap().to_string(), s["turns"].as_i64().unwrap())).collect();
    assert_eq!(turns, [(b.to_string(), 2), (a.to_string(), 1)], "{out}");
    for (word, id) in [("zebra", a), ("walrus", b)] {
        let (_, out, _) = gopola(&w, &["search", word]);
        assert!(out.contains(&id[..8]), "{word}: {out}");
    }
    let (_, out, _) = gopola(&w, &["index", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["files_indexed"].as_i64(), v["turns_written"].as_i64()), (Some(0), Some(0)), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

const CP: &str = "c1000000-0000-4000-8000-000000000001";

/// `<base>/copilot/session-state/<id>/` holding a Copilot fixture as `events.jsonl`, launched in the test repo.
fn copilot_dir(w: &World, id: &str, fixture: &str) -> PathBuf {
    copilot_dir_in(w, id, fixture, &w.repo)
}

fn copilot_dir_in(w: &World, id: &str, fixture: &str, cwd: &Path) -> PathBuf {
    let d = w.base.join("copilot/session-state").join(id);
    fs::create_dir_all(&d).unwrap();
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/copilot").join(fixture)).unwrap();
    fs::write(d.join("events.jsonl"), text.replace("/work/demo-app", &cwd.to_string_lossy())).unwrap();
    d
}

#[test]
fn copilot_session_is_indexed_in_the_same_project() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok && err.is_empty(), "{err}");
    let (_, out, _) = gopola(&w, &["recent", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["project"].as_str(), v["total"].as_i64()), (Some("demo-app"), Some(2)), "{out}");
    let s = &v["sessions"][0];
    assert_eq!((s["id"].as_str(), s["harness"].as_str(), s["title"].as_str(), s["turns"].as_i64(), s["scripted"].as_bool(), s["branch"].as_str()),
        (Some(CP), Some("copilot"), Some("Demo Sync Check"), Some(2), Some(false), Some("main")), "{out}");
    assert_eq!(v["sessions"][1]["harness"], "claude", "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_scripted_run_is_searchable() {
    let w = setup();
    // Two passes: the second starts at the prompt, past `session.start`, and keeps the version the first read.
    let f = copilot_dir(&w, CP, "scripted-1.0.107.jsonl").join("events.jsonl");
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, &full[..full.find("verdict: clean").unwrap()]).unwrap();
    assert!(gopola(&w, &["index"]).0);
    fs::write(&f, &full).unwrap();
    assert!(gopola(&w, &["index"]).0);
    for args in [&["search", "verdict clean", "--json"][..], &["search", "cargo test", "--kind", "command", "--json"]] {
        let (_, out, _) = gopola(&w, args);
        assert!(out.contains(&format!("\"ref\":\"{CP}:")), "{args:?}: {out}");
    }
    let (_, out, _) = gopola(&w, &["show", CP, "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["harness"].as_str(), v["scripted"].as_bool()), (Some("copilot"), Some(true)), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_file_finds_edits() {
    let w = setup();
    copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["file", &w.repo.join("README.md").to_string_lossy()]);
    assert!(out.contains(&CP[..8]), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_folder_without_events_is_skipped() {
    let w = setup();
    let d = w.base.join("copilot/session-state/f5000000-0000-4000-8000-000000000009");
    fs::create_dir_all(&d).unwrap();
    fs::write(d.join("workspace.yaml"), "id: f5000000-0000-4000-8000-000000000009\n").unwrap();
    copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    let (ok, out, err) = gopola(&w, &["index", "--json"]);
    assert!(ok && err.is_empty(), "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["files_indexed"], 1, "{out}");
    fs::remove_file(w.base.join("copilot/session-state").join(CP).join("events.jsonl")).unwrap();
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok && err.is_empty(), "an indexed session's file gone: {err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_partial_last_line_completes_next_pass() {
    let w = setup();
    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, &full[..full.find("added README.md").unwrap()]).unwrap();
    let show = || serde_json::from_str::<serde_json::Value>(&gopola(&w, &["show", CP, "--json"]).1).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(show()["turns"][1]["reply"], serde_json::Value::Null);
    fs::write(&f, &full).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(show()["turns"][1]["reply"], "added README.md");
    assert_eq!(show()["scripted"], false, "the title the first pass stored still counts");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_title_on_later_pass_clears_scripted() {
    let w = setup();
    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, &full[..full.find(r#"{"type":"model.message""#).unwrap()]).unwrap();
    let scripted = || serde_json::from_str::<serde_json::Value>(&gopola(&w, &["show", CP, "--json"]).1).unwrap()["scripted"].as_bool();
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(scripted(), Some(true));
    fs::write(&f, &full).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(scripted(), Some(false));
    fs::remove_dir_all(&w.base).unwrap();
}

/// A full index deletes the rows, so the launch dir comes from the file again, and must go through `moved` as Claude's do.
#[test]
fn copilot_session_of_a_moved_checkout_keeps_the_new_name_after_a_full_index() {
    let mut w = setup();
    copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    assert!(gopola(&w, &["index"]).0);
    let new = w.base.join("repos").join("renamed-app");
    fs::rename(&w.repo, &new).unwrap();
    let old = w.repo.to_string_lossy().to_string();
    w.repo = new.clone();
    assert!(gopola(&w, &["moved", &old, &new.to_string_lossy()]).0);
    assert!(gopola(&w, &["index", "--full"]).0);
    let (_, out, _) = gopola(&w, &["recent", "--project", "renamed-app", "--all", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["sessions"][0]["id"], CP, "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_old_version_is_not_scripted() {
    let w = setup();
    copilot_dir(&w, CP, "vscode-1.0.81.jsonl");
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["show", CP, "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["turns"].as_array().map(Vec::len), v["scripted"].as_bool()), (Some(2), Some(false)), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_subagent_session_writes_no_turns() {
    let w = setup();
    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    assert!(gopola(&w, &["index"]).0);
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, full + r#"{"type":"subagent.started","data":{},"id":"e0000099","timestamp":"2026-03-02T09:06:00.000Z","parentId":"e0000020"}"# + "\n").unwrap();
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok, "{err}");
    let (_, out, _) = gopola(&w, &["recent", "--all", "--json"]);
    assert!(!out.contains(CP), "{out}");
    let (_, out, _) = gopola(&w, &["search", "readme", "--json"]);
    assert!(!out.contains(CP), "the first pass's turns are gone: {out}");
    let (_, out, _) = gopola(&w, &["show", CP, "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["harness"].as_str(), v["turns"].as_array().map(Vec::len)), (Some("copilot"), Some(0)), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn tests_never_read_the_real_copilot_home() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["recent", "--project", "all", "--json"]);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["total"], 1, "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// Copilot's archive copies live beside the Claude mirror, not in it: a Claude checkout named `copilot` keeps its name.
#[test]
fn copilot_archive_copy_is_read_and_a_claude_project_named_copilot_keeps_its_name() {
    let w = setup();
    let checkout = w.base.join("repos").join("copilot");
    fs::create_dir_all(&checkout).unwrap();
    let cwd = checkout.to_string_lossy().to_string();
    let d = w.projects.join(cwd.replace('/', "-"));
    fs::create_dir_all(&d).unwrap();
    let id = "0123abcd-0000-4000-8000-000000000001";
    let ts = "2026-03-01T10:00:00.000Z";
    fs::write(d.join(format!("{id}.jsonl")), [prompt(ts, "fix the build", &cwd), reply(ts, "Fixed.", None)].join("\n") + "\n").unwrap();
    // The Copilot folder is gone; only gopola's copy is left, where the archive keeps Copilot sessions.
    let original = copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    let copy = w.base.join("archive-copilot").join(CP);
    fs::create_dir_all(&copy).unwrap();
    fs::write(copy.join("events.jsonl.zst"), zstd::bulk::compress(&fs::read(original.join("events.jsonl")).unwrap(), 3).unwrap()).unwrap();
    fs::remove_dir_all(&original).unwrap();
    let (ok, _, err) = gopola(&w, &["index", "--full"]);
    assert!(ok && err.is_empty(), "{err}");
    let project = |id: &str| serde_json::from_str::<serde_json::Value>(&gopola(&w, &["show", id, "--json"]).1).unwrap()["project"].clone();
    assert_eq!(project(id), "copilot");
    assert_eq!(project(CP), "demo-app", "the Copilot session is read from its copy");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The ids in the Codex fixtures: the exec run (with its resume), the interactive session, and the exec run's fork.
const CX: &str = "019cadc0-0000-7000-8000-00000000e001";
const CX_TUI: &str = "019cadf7-0000-7000-8000-00000000e002";
const CX_FORK: &str = "019cadc4-0000-7000-8000-00000000e003";

/// `<base>/codex/sessions/2026/03/02/rollout-…-<id>.jsonl` holding a Codex fixture, launched in `cwd`.
fn codex_rollout(w: &World, id: &str, fixture: &str, cwd: &Path) -> PathBuf {
    let d = w.base.join("codex/sessions/2026/03/02");
    fs::create_dir_all(&d).unwrap();
    let text = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/codex").join(fixture)).unwrap();
    let f = d.join(format!("rollout-2026-03-02T09-00-00-{id}.jsonl"));
    fs::write(&f, text.replace("/work/demo-app", &cwd.to_string_lossy())).unwrap();
    f
}

fn show_json(w: &World, id: &str) -> serde_json::Value {
    serde_json::from_str(&gopola(w, &["show", id, "--json"]).1).unwrap()
}

#[test]
fn codex_session_is_indexed_in_the_same_project() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok && err.is_empty(), "{err}");
    let (_, out, _) = gopola(&w, &["recent", "--all", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["project"].as_str(), v["total"].as_i64()), (Some("demo-app"), Some(2)), "{out}");
    let s = &v["sessions"][0];
    assert_eq!((s["id"].as_str(), s["harness"].as_str(), s["turns"].as_i64(), s["branch"].as_str()),
        (Some(CX), Some("codex"), Some(2), Some("main")), "{out}");
    assert_eq!(v["sessions"][1]["harness"], "claude", "{out}");
    assert_eq!(show_json(&w, CX)["turns"].as_array().map(Vec::len), Some(2));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_exec_run_is_scripted_and_searchable() {
    let w = setup();
    codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let scripted: bool = rusqlite_open(&w.db).query_row("select scripted from sessions where id = ?1", [CX], |r| r.get(0)).unwrap();
    assert!(scripted);
    let (_, out, _) = gopola(&w, &["search", "git status", "--json"]);
    let hits: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(hits.as_array().unwrap().iter().any(|h| h["kind"] == "command" && h["ref"] == format!("{CX}:00000001")), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_file_finds_edits_and_reads() {
    let w = setup();
    codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let sessions = |name: &str, reads: bool| {
        let path = w.repo.join(name).to_string_lossy().to_string();
        let args = [&["file", path.as_str(), "--json"][..], if reads { &["--reads"] } else { &[] }].concat();
        let v: serde_json::Value = serde_json::from_str(&gopola(&w, &args).1).unwrap();
        v["edits"].as_array().unwrap().iter().map(|e| (e["session"].as_str().unwrap().to_string(), e["turn"].as_i64().unwrap())).collect::<Vec<_>>()
    };
    assert_eq!(sessions("NOTES.md", false), vec![(CX.to_string(), 2)], "an edit");
    assert_eq!(sessions("README.md", false), vec![], "a read is not an edit");
    assert_eq!(sessions("README.md", true), vec![(CX.to_string(), 1)], "a read");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_resume_appends_a_turn() {
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, full.lines().take(39).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(show_json(&w, CX)["turns"].as_array().map(Vec::len), Some(1));
    // `codex exec resume` appends to the same file, with no second `session_meta`.
    fs::write(&f, &full).unwrap();
    assert!(gopola(&w, &["index"]).0);
    let v = show_json(&w, CX);
    assert_eq!((v["turns"].as_array().map(Vec::len), v["turns"][1]["prompt"].as_str()),
        (Some(2), Some("add a line to NOTES.md saying the check passed")), "{v}");
    let row: (bool, Option<String>, String) = rusqlite_open(&w.db)
        .query_row("select scripted, harness_version, launch_dir from sessions where id = ?1", [CX], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap();
    assert_eq!(row, (true, Some("0.167.0".into()), w.repo.to_string_lossy().to_string()));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_partial_last_line_completes_next_pass() {
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, &full[..full.find("NOTES.md now ends with").unwrap()]).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(show_json(&w, CX)["turns"][1]["reply"], "Adding the line to NOTES.md.");
    fs::write(&f, &full).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(show_json(&w, CX)["turns"][1]["reply"], "Adding the line to NOTES.md.\n\nNOTES.md now ends with: check passed.");
    let replies: i64 = rusqlite_open(&w.db)
        .query_row("select count(*) from fts where kind = 'reply' and ref = ?1", [format!("{CX}:00000002")], |r| r.get(0)).unwrap();
    assert_eq!(replies, 1, "the turn's reply is stored once");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_title_comes_from_the_session_index() {
    let w = setup();
    codex_rollout(&w, CX_TUI, "tui-0.167.0.jsonl", &w.repo);
    let names = w.base.join("codex/session_index.jsonl");
    let entry = |id: &str, name: &str, at: &str| serde_json::json!({"id": id, "thread_name": name, "updated_at": at}).to_string() + "\n";
    fs::write(&names, entry(CX_TUI, "Demo Sync Check", "2026-03-02T10:00:30Z") + &entry(CX, "Another Thread", "2026-03-02T10:00:40Z")).unwrap();
    let title = || serde_json::from_str::<serde_json::Value>(&gopola(&w, &["recent", "--json"]).1).unwrap()["sessions"][0]["title"].clone();
    let titled = |words: &str| gopola(&w, &["search", words, "--kind", "title", "--json"]).1.contains(&format!(r#""ref":"{CX_TUI}""#));
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(title(), "Demo Sync Check");
    assert!(titled("sync check"));
    // A rename is a later line for the same id; the rollout itself is unchanged.
    let mut text = fs::read_to_string(&names).unwrap();
    text += &entry(CX_TUI, "Demo Readme Question", "2026-03-02T10:05:00Z");
    fs::write(&names, text).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(title(), "Demo Readme Question");
    assert!(titled("readme question") && !titled("sync check"));
    fs::remove_dir_all(&w.base).unwrap();
}

/// A session the index stores as nothing (an excluded project, a subagent) gets no title from `session_index.jsonl`.
#[test]
fn codex_title_skips_sessions_indexed_as_nothing() {
    let w = setup();
    codex_rollout(&w, CX_TUI, "tui-0.167.0.jsonl", &w.repo);
    let other = w.base.join("repos/other-app");
    fs::create_dir_all(&other).unwrap();
    let f = codex_rollout(&w, CX_FORK, "fork-0.167.0.jsonl", &other);
    fs::write(&f, fs::read_to_string(&f).unwrap().replacen(r#""source":"exec""#, r#""source":"subagent""#, 1)).unwrap();
    let entry = |id: &str, name: &str| serde_json::json!({"id": id, "thread_name": name, "updated_at": "2026-03-02T10:00:30Z"}).to_string() + "\n";
    fs::write(w.base.join("codex/session_index.jsonl"), entry(CX_TUI, "Hidden Zebra Plan") + &entry(CX_FORK, "Subagent Walrus Work")).unwrap();
    let out = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).env("GOPOLA_EXCLUDED_PROJECTS", "demo-app")
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .current_dir(&w.repo).args(["index"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    for (id, words) in [(CX_TUI, "zebra"), (CX_FORK, "walrus")] {
        let (_, hits, _) = gopola(&w, &["search", words, "--kind", "title", "--project", "all", "--json"]);
        assert!(!hits.contains(id), "{words}: {hits}");
        let title: Option<String> = rusqlite_open(&w.db).query_row("select title from sessions where id = ?1", [id], |r| r.get(0)).unwrap();
        assert_eq!(title, None, "{words}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_fork_is_its_own_session() {
    let w = setup();
    codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    codex_rollout(&w, CX_FORK, "fork-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["recent", "--all", "--json"]);
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["total"], 2, "{out}");
    let prompts = |id: &str| show_json(&w, id)["turns"].as_array().unwrap().iter().map(|t| t["prompt"].as_str().unwrap().to_string()).collect::<Vec<_>>();
    assert_eq!(prompts(CX_FORK), vec!["say done"]);
    assert_eq!(prompts(CX).len(), 2);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_subagent_session_writes_no_turns() {
    let w = setup();
    let f = codex_rollout(&w, CX_TUI, "tui-0.167.0.jsonl", &w.repo);
    let text = fs::read_to_string(&f).unwrap();
    fs::write(&f, text.replacen(r#""source":"vscode""#, r#""source":"subagent""#, 1)).unwrap();
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok && err.is_empty(), "{err}");
    let v = show_json(&w, CX_TUI);
    assert_eq!((v["harness"].as_str(), v["project"].as_str(), v["turns"].as_array().map(Vec::len)), (Some("codex"), Some("demo-app"), Some(0)), "{v}");
    let unknown = |k: &str| rusqlite_open(&w.db).query_row("select v from meta where k = ?1", [k], |r| r.get::<_, String>(0)).ok();
    let seen: serde_json::Value = serde_json::from_str(&unknown("codex_unknown_types").unwrap()).unwrap();
    assert_eq!(seen["subagent.session_meta"], CX_TUI, "{seen}");
    assert_eq!(unknown("copilot_unknown_types"), None, "each harness keeps its own list");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn tests_never_read_the_real_codex_home() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    codex_rollout(&w, CX_TUI, "tui-0.167.0.jsonl", &w.repo);
    // Each helper finds the rollout under `<base>/codex`, and nothing from anywhere else.
    let total = || serde_json::from_str::<serde_json::Value>(&gopola(&w, &["recent", "--project", "all", "--all", "--json"]).1).unwrap()["total"].clone();
    assert_eq!(gopola_with(&w, NO_OLLAMA, MODEL, &["index"]).0, 0);
    assert_eq!(total(), 2);
    assert!(gopola(&w, &["index", "--full"]).0);
    assert_eq!(total(), 2);
    fs::remove_dir_all(&w.base).unwrap();
}

/// The Codex rows: (id, path).
fn codex_rows(w: &World) -> Vec<(String, String)> {
    rusqlite_open(&w.db).prepare("select id, path from sessions where harness = 'codex'").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect()
}

/// `index --json`'s files_seen, with stderr: one rollout under two names is one file seen.
fn files_seen(w: &World) -> (serde_json::Value, String) {
    let (_, out, err) = gopola(w, &["index", "--json"]);
    (serde_json::from_str::<serde_json::Value>(&out).unwrap()["files_seen"].clone(), err)
}

/// Like the Copilot archive test, for Codex: copies in `archive-codex`, read back once Codex's file is gone.
#[test]
fn archive_keeps_codex_rollouts() {
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let before = show_json(&w, CX)["turns"].clone();
    age(&f, 7200);
    let (ok, o, err) = gopola(&w, &["archive", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&o).unwrap();
    let copies = w.base.join("archive-codex");
    assert_eq!((v["copied"].as_i64(), v["archive_codex"].as_str()), (Some(1), Some(copies.to_string_lossy().as_ref())), "{o}");
    let copy = PathBuf::from(format!("{}.zst", copies.join(f.strip_prefix(w.base.join("codex")).unwrap()).display()));
    assert_eq!(unzstd(&copy), fs::read(&f).unwrap());
    assert_eq!(files_seen(&w), (1.into(), String::new()), "the rollout and its copy are one session");
    fs::remove_file(&f).unwrap();
    let (ok, out, err) = gopola(&w, &["index", "--full", "--json"]);
    assert!(ok && err.is_empty(), "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["turns_written"], 2, "{out}");
    assert_eq!(codex_rows(&w), vec![(CX.to_string(), f.to_string_lossy().to_string())]);
    assert_eq!(show_json(&w, CX)["turns"], before);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn index_propagates_codex_title_row_conversion_errors() {
    let w = setup();
    codex_rollout(&w, CX_TUI, "tui-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    rusqlite::Connection::open(&w.db)
        .unwrap()
        .execute("update sessions set project = cast(x'01' as blob) where id = ?1", [CX_TUI])
        .unwrap();
    // Only the title query reads `session_index.jsonl`: without it the same row passes.
    let (ok, _, err) = gopola(&w, &["index"]);
    assert!(ok, "{err}");
    fs::write(
        w.base.join("codex/session_index.jsonl"),
        format!(r#"{{"id":"{CX_TUI}","thread_name":"demo title"}}"#),
    )
    .unwrap();

    // `index` exits 0 so a hook never blocks; the error is on stderr.
    let (_, _, err) = gopola(&w, &["index"]);
    assert!(err.contains("Invalid column type Blob at index: 1, name: project"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn doctor_detects_a_codex_rollout_grown_before_compression() {
    use std::io::Write;
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    fs::OpenOptions::new().append(true).open(&f).unwrap().write_all(b"\n").unwrap();
    codex_compress(&f);
    fs::remove_file(&f).unwrap();

    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("fix   1 transcript(s) changed since the last index"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// gopola copies a rollout, Codex resumes it and archives it, gopola copies it again under `archived_sessions/`, then
/// Codex deletes it: `index --full` reads the newer copy, with the resumed turn.
#[test]
fn archive_codex_reads_the_newer_archived_copy() {
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, full.lines().take(39).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    age(&f, 7200);
    assert!(gopola(&w, &["archive"]).0);
    let moved = w.base.join("codex/archived_sessions").join(f.file_name().unwrap());
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::write(&moved, &full).unwrap();
    fs::remove_file(&f).unwrap();
    age(&moved, 3700);
    let (ok, o, err) = gopola(&w, &["archive", "--json"]);
    assert!(ok && serde_json::from_str::<serde_json::Value>(&o).unwrap()["copied"] == 1, "{o}{err}");
    fs::remove_file(&moved).unwrap();
    let (ok, _, err) = gopola(&w, &["index", "--full"]);
    assert!(ok && err.is_empty(), "{err}");
    assert_eq!(codex_rows(&w), vec![(CX.to_string(), moved.to_string_lossy().to_string())]);
    assert_eq!(show_json(&w, CX)["turns"].as_array().map(Vec::len), Some(2));
    fs::remove_dir_all(&w.base).unwrap();
}

/// The mirror: Codex unarchives a session before resuming it, so the newer copy can be the one under `sessions/`.
#[test]
fn archive_codex_reads_the_newer_unarchived_copy() {
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    let full = fs::read_to_string(&f).unwrap();
    let archived = w.base.join("codex/archived_sessions").join(f.file_name().unwrap());
    fs::create_dir_all(archived.parent().unwrap()).unwrap();
    fs::write(&archived, full.lines().take(39).map(|l| format!("{l}\n")).collect::<String>()).unwrap();
    fs::remove_file(&f).unwrap();
    age(&archived, 7200);
    assert!(gopola(&w, &["archive"]).0);
    fs::write(&f, &full).unwrap();
    fs::remove_file(&archived).unwrap();
    age(&f, 3700);
    let (ok, o, err) = gopola(&w, &["archive", "--json"]);
    assert!(ok && serde_json::from_str::<serde_json::Value>(&o).unwrap()["copied"] == 1, "{o}{err}");
    fs::remove_file(&f).unwrap();
    let (ok, _, err) = gopola(&w, &["index", "--full"]);
    assert!(ok && err.is_empty(), "{err}");
    assert_eq!(codex_rows(&w), vec![(CX.to_string(), f.to_string_lossy().to_string())]);
    assert_eq!(show_json(&w, CX)["turns"].as_array().map(Vec::len), Some(2));
    fs::remove_dir_all(&w.base).unwrap();
}

/// Codex's `<rollout>.zst` beside the rollout, streamed with no pledged size, so the frame does not say how long it is.
fn codex_compress(f: &Path) -> PathBuf {
    let zst = PathBuf::from(format!("{}.zst", f.display()));
    let mut enc = zstd::stream::write::Encoder::new(fs::File::create(&zst).unwrap(), 3).unwrap();
    std::io::copy(&mut fs::File::open(f).unwrap(), &mut enc).unwrap();
    enc.finish().unwrap();
    zst
}

/// Codex replaces a quiet rollout by `<name>.jsonl.zst` (written first, then the plain file removed).
#[test]
fn codex_compressed_rollout_keeps_one_row() {
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let before = show_json(&w, CX)["turns"].clone();
    let zst = codex_compress(&f);
    assert_eq!(zstd::zstd_safe::get_frame_content_size(&fs::read(&zst).unwrap()).unwrap(), None);
    assert_eq!(files_seen(&w), (1.into(), String::new()), "both names exist: one session");
    fs::remove_file(&f).unwrap();
    assert_eq!(files_seen(&w), (1.into(), String::new()));
    let (ok, out, err) = gopola(&w, &["index", "--full", "--json"]);
    assert!(ok && err.is_empty(), "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["turns_written"], 2, "read again from Codex's .zst: {out}");
    assert_eq!(codex_rows(&w), vec![(CX.to_string(), f.to_string_lossy().to_string())]);
    assert_eq!(show_json(&w, CX)["turns"], before);
    fs::remove_dir_all(&w.base).unwrap();
}

/// `codex archive` moves a rollout under `archived_sessions/`; the row follows it once the old file is gone.
#[test]
fn codex_archived_rollout_keeps_one_row() {
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let before = show_json(&w, CX)["turns"].clone();
    let moved = w.base.join("codex/archived_sessions").join(f.file_name().unwrap());
    fs::create_dir_all(moved.parent().unwrap()).unwrap();
    fs::copy(&f, &moved).unwrap();
    assert_eq!(files_seen(&w), (1.into(), String::new()), "both places hold it: one session");
    assert!(gopola(&w, &["index", "--full"]).0);
    assert_eq!(codex_rows(&w), vec![(CX.to_string(), f.to_string_lossy().to_string())], "sessions/ is read first");
    fs::remove_file(&f).unwrap();
    assert_eq!(files_seen(&w), (1.into(), String::new()));
    assert_eq!(codex_rows(&w), vec![(CX.to_string(), moved.to_string_lossy().to_string())]);
    assert_eq!(show_json(&w, CX)["turns"], before);
    fs::remove_dir_all(&w.base).unwrap();
}

/// Compressed by Codex, then moved under `archived_sessions/`: the row follows the `.zst`, and `index --full` re-reads it.
#[test]
fn codex_compressed_then_archived_rollout_keeps_one_row() {
    let w = setup();
    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let before = show_json(&w, CX)["turns"].clone();
    let zst = codex_compress(&f);
    fs::remove_file(&f).unwrap();
    assert_eq!(files_seen(&w), (1.into(), String::new()));
    let archived = w.base.join("codex/archived_sessions");
    fs::create_dir_all(&archived).unwrap();
    let moved = archived.join(zst.file_name().unwrap());
    let (in_sessions, in_archived) = (vec![(CX.to_string(), f.to_string_lossy().to_string())],
        vec![(CX.to_string(), archived.join(f.file_name().unwrap()).to_string_lossy().to_string())]);
    fs::copy(&zst, &moved).unwrap();
    assert_eq!(files_seen(&w), (1.into(), String::new()));
    assert_eq!(codex_rows(&w), in_sessions, "the old .zst is still there");
    fs::remove_file(&zst).unwrap();
    assert_eq!(files_seen(&w), (1.into(), String::new()));
    assert_eq!(codex_rows(&w), in_archived);
    let (ok, out, err) = gopola(&w, &["index", "--full", "--json"]);
    assert!(ok && err.is_empty(), "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["turns_written"], 2, "read again from the moved .zst: {out}");
    assert_eq!(show_json(&w, CX)["turns"], before);
    // Back under `sessions/`, which is listed first, while the archived `.zst` is still there: the row waits for it to go.
    fs::copy(&moved, &zst).unwrap();
    assert_eq!(files_seen(&w), (1.into(), String::new()));
    assert_eq!(codex_rows(&w), in_archived, "the stored .zst is still there");
    fs::remove_file(&moved).unwrap();
    assert_eq!(files_seen(&w), (1.into(), String::new()));
    assert_eq!(codex_rows(&w), in_sessions);
    fs::remove_dir_all(&w.base).unwrap();
}

/// One Claude session (2026-03-01), one typed Copilot session (03-02 09:00) and three scripted runs (03-02 10:00), indexed.
fn scripted_world() -> World {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    for n in 2..=4 {
        copilot_dir(&w, &format!("c1000000-0000-4000-8000-00000000000{n}"), "scripted-1.0.107.jsonl");
    }
    assert!(gopola(&w, &["index"]).0);
    w
}

fn session_rows(out: &str) -> Vec<&str> {
    out.lines().filter(|l| l.starts_with("2026-")).collect()
}

#[test]
fn recent_folds_scripted_runs() {
    let w = scripted_world();
    let (_, out, _) = gopola(&w, &["recent"]);
    let rows = session_rows(&out);
    assert_eq!(rows.len(), 2, "{out}");
    assert_eq!(rows.iter().filter(|l| l.contains("copilot")).count(), 1, "{out}");
    assert!(out.starts_with("# gopola: demo-app, last 2 sessions (of 2)"), "{out}");
    assert_eq!(out.lines().rev().nth(1), Some("  + 3 scripted Copilot runs, last 2026-03-02 10:00"), "before the footer: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_fold_line_counts_against_lines() {
    let w = scripted_world();
    let (_, out, _) = gopola(&w, &["recent", "--lines", "8"]);
    assert_eq!((session_rows(&out).len(), out.lines().count()), (1, 6), "{out}");
    assert!(out.contains("  + 3 scripted Copilot runs, last "), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_never_gives_up_the_only_session_for_the_fold_line() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    for n in 2..=4 {
        copilot_dir(&w, &format!("c1000000-0000-4000-8000-00000000000{n}"), "scripted-1.0.107.jsonl");
    }
    assert!(gopola(&w, &["index"]).0);
    // Header, a three-line block and the footer fill --lines 5: the fold line has no room.
    let (_, out, _) = gopola(&w, &["recent", "--lines", "5"]);
    assert_eq!((session_rows(&out).len(), out.lines().count()), (1, 5), "{out}");
    assert!(!out.contains("scripted Copilot run"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_without_a_fold_keeps_a_block_that_fits() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    write_session(&w, "4567ef01-0000-4000-8000-000000000002", "2026-03-05T10:00:00.000Z", &[("later prompt", "ok")]);
    for n in 2..=4 {
        copilot_dir(&w, &format!("c1000000-0000-4000-8000-00000000000{n}"), "scripted-1.0.107.jsonl");
    }
    assert!(gopola(&w, &["index"]).0);
    // The runs sit between the two sessions: giving up the older block would leave them out of the fold.
    let (_, out, _) = gopola(&w, &["recent", "--lines", "30"]);
    assert!(out.contains("\n  + 3 scripted Copilot runs, last "), "{out}");
    let (_, out, _) = gopola(&w, &["recent", "--lines", "8"]);
    assert_eq!((session_rows(&out).len(), out.lines().count()), (2, 8), "{out}");
    assert!(!out.contains("scripted Copilot run"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_lists_a_project_that_has_only_scripted_runs() {
    let w = setup();
    for n in 2..=4 {
        copilot_dir(&w, &format!("c1000000-0000-4000-8000-00000000000{n}"), "scripted-1.0.107.jsonl");
    }
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["recent"]);
    assert!(out.starts_with("# gopola: demo-app, last 0 sessions (of 0)\n  + 3 scripted Copilot runs, last 2026-03-02 10:00\n# gopola search"), "{out}");
    let v: serde_json::Value = serde_json::from_str(&gopola(&w, &["recent", "--json"]).1).unwrap();
    assert_eq!((v["total"].as_i64(), v["sessions"].as_array().map(Vec::len), v["scripted"]["count"].as_i64()), (Some(0), Some(0), Some(3)), "{v}");
    let (_, out, _) = gopola(&w, &["recent", "--project", "nope"]);
    assert!(out.is_empty(), "no session at all stays silent: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_all_lists_scripted_runs() {
    let w = scripted_world();
    let (_, out, _) = gopola(&w, &["recent", "--all"]);
    assert_eq!(session_rows(&out).len(), 5, "{out}");
    assert!(out.starts_with("# gopola: demo-app, last 5 sessions (of 5)") && !out.contains("scripted Copilot run"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_fold_starts_at_the_oldest_listed_session_or_since() {
    let w = scripted_world();
    write_session(&w, "4567ef01-0000-4000-8000-000000000002", "2026-03-05T10:00:00.000Z", &[("later prompt", "ok")]);
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["recent", "-n", "1"]);
    assert!(!out.contains("scripted Copilot run"), "older than the oldest listed: {out}");
    let (_, out, _) = gopola(&w, &["recent", "-n", "1", "--since", "2026-03-02"]);
    assert!(out.contains("  + 3 scripted Copilot runs, last "), "inside --since: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_fold_names_each_project_with_all_projects() {
    let w = scripted_world();
    copilot_dir_in(&w, "c1000000-0000-4000-8000-000000000005", "scripted-1.0.107.jsonl", &w.base.join("repos/other-app"));
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["recent", "--project", "all"]);
    assert!(out.contains("\n  + 4 scripted Copilot runs, last 2026-03-02 10:00 (demo-app 3, other-app 1)\n"), "{out}");
    let (_, out, _) = gopola(&w, &["recent"]);
    assert!(out.contains("\n  + 3 scripted Copilot runs, last 2026-03-02 10:00\n"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_json_carries_the_folded_scripted_runs() {
    let w = scripted_world();
    let v: serde_json::Value = serde_json::from_str(&gopola(&w, &["recent", "--json"]).1).unwrap();
    assert_eq!((v["total"].as_i64(), v["scripted"]["count"].as_i64(), v["scripted"]["last"].as_str()),
        (Some(2), Some(3), Some("2026-03-02T10:00:05.000Z")), "{v}");
    let v: serde_json::Value = serde_json::from_str(&gopola(&w, &["recent", "--all", "--json"]).1).unwrap();
    assert_eq!((v["total"].as_i64(), v["scripted"]["count"].as_i64()), (Some(5), Some(0)), "{v}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_json_with_no_sessions_carries_scripted() {
    let w = setup();
    for args in [&["recent", "--json"][..], &["recent", "--all", "--json"]] {
        let v: serde_json::Value = serde_json::from_str(&gopola(&w, args).1).unwrap();
        assert_eq!((v["total"].as_i64(), v["scripted"]["count"].as_i64(), v["scripted"]["last"].is_null()), (Some(0), Some(0), true), "{args:?}: {v}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn search_and_show_mark_copilot() {
    let w = scripted_world();
    let (_, out, _) = gopola(&w, &["search", "readme", "--kind", "reply"]);
    assert!(out.lines().any(|l| l.contains(&CP[..8]) && l.contains("copilot")), "{out}");
    let (_, out, _) = gopola(&w, &["search", "build", "--kind", "prompt"]);
    assert!(out.contains("0123abcd") && !out.contains("copilot"), "{out}");
    let (_, out, _) = gopola(&w, &["show", CP]);
    assert!(out.lines().next().unwrap().contains("copilot"), "{out}");
    let (_, out, _) = gopola(&w, &["show", "0123"]);
    assert!(!out.contains("copilot"), "{out}");
    let (_, out, _) = gopola(&w, &["file", &w.repo.join("README.md").to_string_lossy()]);
    assert!(out.lines().any(|l| l.contains(&CP[..8]) && l.contains("copilot")), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn claude_only_recent_is_unchanged() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let lines = [
        prompt("2026-09-01T10:00:02.000Z", "add retry to the uploader", &cwd),
        reply("2026-09-01T10:00:09.000Z", "Retry added with backoff.", None),
        prompt("2026-09-01T10:05:00.000Z", "now the tests for it", &cwd),
        reply("2026-09-01T10:06:00.000Z", "Three tests cover the retry path.", None),
    ];
    fs::write(transcript_dir(&w).join("0123abcd-0000-4000-8000-000000000001.jsonl"), lines.join("\n") + "\n").unwrap();
    write_session(&w, "4567ef01-0000-4000-8000-000000000002", "2026-09-02T09:00:00.000Z", &[("fix the build", "Fixed.")]);
    commit_at(&w.repo, "uploader: retry with backoff", "2026-09-01T10:00:08+00:00");
    assert!(gopola(&w, &["index"]).0);
    // Captured from gopola 0.15.3, built before any Copilot code, on this world.
    let before = "\
# gopola: demo-app, last 2 sessions (of 2)
2026-09-02 09:00  4567ef01  main  1 turn  0 commits
  > fix the build
  < Fixed.
2026-09-01 10:00  0123abcd  main  2 turns  1 commit
  > add retry to the uploader
  ✓ uploader: retry with backoff
  < Three tests cover the retry path.
# gopola search <words> | show <id> | timeline <id:turn> | file <path> | digest --since <date>
";
    assert_eq!(gopola(&w, &["recent"]).1, before);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn claude_only_commands_refuse_copilot() {
    let w = setup();
    copilot_dir(&w, CP, "scripted-1.0.107.jsonl");
    assert!(gopola(&w, &["index"]).0);
    for cmd in ["commands", "dispatches", "hooks"] {
        let (ok, out, err) = gopola(&w, &[cmd, "c1000000"]);
        assert!(!ok && out.is_empty(), "{cmd}: {out}");
        assert!(err.contains(&format!("{cmd} reads Claude Code sessions only for now; c1000000 is a Copilot session")), "{cmd}: {err}");
    }
    let (ok, out, err) = gopola(&w, &["weight", "c1000000", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["id"], CP);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_by_id_reports_segments_without_content() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-segments.jsonl").join("events.jsonl");
    git(&w.repo, &["switch", "-c", "Ex-Ample"]);
    fs::write(w.repo.join("f.txt"), "synthetic change").unwrap();
    git(&w.repo, &["add", "f.txt"]);
    let status = Command::new("git").arg("-C").arg(&w.repo)
        .env("GIT_AUTHOR_DATE", "2026-03-02T09:00:08+00:00")
        .env("GIT_COMMITTER_DATE", "2026-03-03T09:00:00+00:00")
        .args(["commit", "-q", "-m", "synthetic change"]).status().unwrap();
    assert!(status.success());
    let head = Command::new("git").arg("-C").arg(&w.repo).args(["rev-parse", "HEAD"]).output().unwrap();
    let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
    let short_head = Command::new("git").arg("-C").arg(&w.repo).args(["rev-parse", "--short", "HEAD"]).output().unwrap();
    let short_head = String::from_utf8_lossy(&short_head.stdout).trim().to_string();
    commit_at(&w.repo, "outside the seat window", "2026-03-03T09:00:01+00:00");
    assert!(gopola(&w, &["index"]).0);
    let (ok, out, err) = gopola(&w, &["weight", CP, "--json"]);
    assert!(ok, "{err}");
    assert!(!out.contains("gopola-weight-unique-secret-7391"), "{out}");
    assert!(!out.contains("src/lib.rs"), "{out}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["id"], CP);
    assert_eq!(v["stop_reason"], "done");
    assert_eq!(v["wall_ms"], 15_000);
    assert_eq!(v["totals"]["credits"], 3.5);
    assert!((v["totals"]["credits_per_call"].as_f64().unwrap() - 3.5 / 3.0).abs() < 1e-12);
    assert_eq!(v["segments"][0]["credits_per_call"], 1.5);
    assert_eq!(v["segments"][1]["credits_per_call"], 0.5);
    assert_eq!(v["first_call_input_floor"], 125);
    assert_eq!(v["segments"][0]["floor_split"], serde_json::json!({
        "system_tokens": 2, "tool_definitions_tokens": 1, "conversation_tokens": 7
    }));
    assert_eq!(v["segments"][1]["floor_split"], serde_json::json!({
        "system_tokens": 5, "tool_definitions_tokens": 3, "conversation_tokens": 10
    }));
    assert_eq!(v["segments"][0]["shutdown"]["total_nano_aiu"], 3_000_000_000u64);
    assert_eq!(v["segments"][1]["shutdown"]["total_nano_aiu"], 500_000_000);
    assert_eq!(v["segments"][1]["shutdown"]["code_changes"]["files_modified"], 2);
    assert_eq!(v["segments"][0]["first_call_input_floor"], 125);
    assert_eq!(v["segments"][1]["first_call_input_floor"], 80);
    assert_eq!(v["system_prompt_bytes"], "gopola-weight-unique-secret-7391".len());
    assert_eq!(v["brief_bytes"], "gopola-weight-unique-secret-7391".len());
    assert_eq!(v["segments"].as_array().unwrap().len(), 2);
    assert_eq!(v["segments"][0]["max_ai_credits"], 4);
    assert_eq!(v["segments"][0]["stop_reason"], "cap");
    assert_eq!(v["segments"][0]["credits"], 3.0);
    assert_eq!(v["segments"][1]["max_ai_credits"], 4, "resume keeps the start cap");
    assert_eq!(v["segments"][1]["stop_reason"], "done");
    assert_eq!(v["segments"][1]["selected_model"], "auto");
    assert_eq!(v["segments"][0]["head_at_stop"], head);
    assert_eq!(v["segments"][0]["commits"][0], short_head);
    assert_eq!(v["calls"][0]["model"], "Demo-Model-A");
    assert_eq!(v["calls"][1]["model"], "Demo-Model-B");
    assert_eq!(v["calls"][2]["model"], "Demo-Model-C");
    assert_eq!(v["calls"][0]["fresh_input"], 100);
    assert_eq!(v["calls"][0]["cache_read"], 25);
    assert_eq!(v["calls"][0]["cache_write"], 10);
    assert_eq!(v["calls"][0]["output"], 5);
    assert_eq!(v["calls"][0]["wall_ms"], 1200);
    assert_eq!(v["tool_calls"]["by_name"]["bash"], 2);
    assert_eq!(v["tool_calls"]["by_name"]["view"], 1);
    assert_eq!(v["tool_calls"]["chained_shell_calls"], 1);
    assert_eq!(v["tool_calls"]["refusals"][0]["source"], "copilot-permission");
    assert_eq!(v["tool_calls"]["refusals"][0]["command"], "printf");
    assert_eq!(v["tool_calls"]["refusals"][1]["source"], "hook:zshguard");
    assert_eq!(v["tool_calls"]["refusals"][1]["rules"][0], "inplace");
    assert_eq!(v["tool_calls"]["refusals"][1]["rules"], serde_json::json!(["inplace", "?", "?", "?"]));
    assert_eq!(v["tool_calls"]["refusals"][2]["source"], "other");
    assert_eq!(v["tool_calls"]["refusals"][2]["command"], "");
    let fixture = fs::read_to_string(&f).unwrap();
    let mut failures = Vec::new();
    for (name, body) in [
        ("odd backtick", "it`s here\n1. [gopola-weight-unique-secret-7391](#setup) first"),
        ("code fence", "```text\n1. [gopola-weight-unique-secret-7391](#x)\n```"),
    ] {
        let mut records: Vec<serde_json::Value> = fixture.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        records[9]["data"]["error"]["message"] = format!(
            "Denied by preToolUse hook: zshguard refused this command before it ran.\n1. [inplace-redirect] `cat > docs/notes.md <<'EOF'\n{body}\nEOF`\n2. [unknown-rule] command refused"
        ).into();
        fs::write(&f, records.iter().map(|v| v.to_string() + "\n").collect::<String>()).unwrap();
        for args in [vec!["weight", CP], vec!["weight", CP, "--json"]] {
            let (ok, out, err) = gopola(&w, &args);
            assert!(ok, "{err}");
            let rules_ok = if args.contains(&"--json") {
                let v: serde_json::Value = serde_json::from_str(&out).unwrap();
                v["tool_calls"]["refusals"][1]["rules"] == serde_json::json!(["inplace-redirect", "?"])
            } else {
                out.contains("refusal hook:zshguard  command=printf  rules=inplace-redirect,?")
            };
            if out.contains("gopola-weight-unique-secret-7391") || !rules_ok {
                failures.push(format!("{name}: {args:?}"));
            }
        }
    }
    assert!(failures.is_empty(), "unsafe or incorrect rule output: {failures:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_reports_only_known_zshguard_rules() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-segments.jsonl").join("events.jsonl");
    let mut records: Vec<serde_json::Value> = fs::read_to_string(&f).unwrap().lines()
        .map(|l| serde_json::from_str(l).unwrap()).collect();
    let known = [
        "modifier", "equals", "nomatch", "for-scalar", "tied-var", "bfs-time", "pipestatus",
        "list-arg", "split-arg", "adb-stdin", "pipe-filter", "bg-filter", "pgrep-wait",
        "clean-guard", "inplace", "inplace-redirect", "alt-arg", "tools-filter", "switch-track",
        "gh-auth-switch", "gh-wrong-account", "git-grep-escape", "env-dump", "pipe-exit", "destructive",
        "log-builtin", "tilde-equals", "seat-opt-out",
    ];
    let rules = known.iter().copied().chain(["future-rule", "Invalid_rule"]);
    let lines = rules.enumerate().map(|(i, rule)| format!("{}. [{rule}] refused\n", i + 1)).collect::<String>();
    records[9]["data"]["error"]["message"] =
        format!("Denied by preToolUse hook: zshguard refused this command before it ran.\n{lines}").into();
    fs::write(&f, records.iter().map(|v| v.to_string() + "\n").collect::<String>()).unwrap();
    let expected: Vec<&str> = known.into_iter().chain(["?", "?"]).collect();
    for args in [vec!["weight", f.to_str().unwrap()], vec!["weight", f.to_str().unwrap(), "--json"]] {
        let (ok, out, err) = gopola(&w, &args);
        assert!(ok, "{err}");
        if args.contains(&"--json") {
            let v: serde_json::Value = serde_json::from_str(&out).unwrap();
            assert_eq!(v["tool_calls"]["refusals"][1]["rules"], serde_json::json!(expected));
        } else {
            assert!(out.contains(&format!("rules={}", expected.join(","))), "{out}");
        }
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_unavailable_git_is_unknown() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-segments.jsonl").join("events.jsonl");
    git(&w.repo, &["switch", "-c", "Ex-Ample"]);
    commit_at(&w.repo, "before the seat", "2026-03-01T09:00:00+00:00");
    let records: Vec<serde_json::Value> = fs::read_to_string(&f).unwrap().lines()
        .map(|l| serde_json::from_str(l).unwrap()).collect();
    let v: serde_json::Value = serde_json::from_str(&gopola(&w, &["weight", f.to_str().unwrap(), "--json"]).1).unwrap();
    assert_eq!(v["segments"][0]["commits"], serde_json::json!([]));
    for (key, value) in [
        ("gitRoot", w.base.join("removed-root").to_string_lossy().to_string()),
        ("branch", "removed-branch".into()),
        ("branch", String::new()),
    ] {
        let mut changed = records.clone();
        for record in &mut changed {
            if matches!(record["type"].as_str(), Some("session.start" | "session.resume")) {
                record["data"]["context"][key] = value.clone().into();
            }
        }
        fs::write(&f, changed.iter().map(|v| v.to_string() + "\n").collect::<String>()).unwrap();
        let (ok, out, err) = gopola(&w, &["weight", f.to_str().unwrap(), "--json"]);
        assert!(ok, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert!(v["segments"][0]["commits"].is_null(), "{out}");
        assert_eq!(v["segments"][0]["head_at_stop"], "unknown");
        let (ok, out, err) = gopola(&w, &["weight", f.to_str().unwrap()]);
        assert!(ok, "{err}");
        assert!(out.contains("stop-head=unknown  commits=unknown"), "{out}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_shell_chains_respect_quotes() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-segments.jsonl").join("events.jsonl");
    let mut records: Vec<serde_json::Value> = fs::read_to_string(&f).unwrap().lines()
        .map(|l| serde_json::from_str(l).unwrap()).collect();
    for (command, chains) in [
        ("git log | head", 0),
        ("rg 'a;b&&c||d' src", 0),
        ("git log --format=\"%h;%s\" | head", 0),
        ("printf \"a\\\";b\" 'a\\;b' | cat", 0),
        ("printf a\\;b", 0),
        ("git status && cargo test", 1),
        ("git status || cargo test", 1),
        ("git status; cargo test", 1),
        ("git status\ncargo test", 1),
        ("git status\n", 0),
        ("python3 - <<'EOF'\nimport sys\nprint(1)\nEOF", 0),
        ("cat <<EOF\none; two && three || four\nEOF\n", 0),
        ("cat <<EOF && git status\none\nEOF\n", 1),
        ("cat <<EOF\none\nEOF\ngit status", 1),
        ("cat <<-EOF\n\tone\n\tEOF\n", 0),
        ("cat <<ONE <<'TWO'\nfirst\nONE\nsecond; third\nTWO\n", 0),
        ("printf '<<EOF\\n' && git status", 1),
        ("x=$((1<<2))\ngit status", 1),
        ("x=$((1<<2))", 0),
        ("x=$(((1<<2) + (3<<1))) && git status", 1),
        ("x=$((1 && 2 || 3))", 0),
        ("x=$((1<<2))\ncat <<EOF\none; two\nEOF", 1),
    ] {
        records[5]["data"]["arguments"]["command"] = command.into();
        fs::write(&f, records.iter().map(|v| v.to_string() + "\n").collect::<String>()).unwrap();
        let (ok, out, err) = gopola(&w, &["weight", f.to_str().unwrap(), "--json"]);
        assert!(ok, "{err}");
        let v: serde_json::Value = serde_json::from_str(&out).unwrap();
        assert_eq!(v["tool_calls"]["chained_shell_calls"], chains, "{command}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_refusal_words_hide_paths() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-segments.jsonl").join("events.jsonl");
    let fixture = fs::read_to_string(&f).unwrap();
    for (command, expected) in [
        ("./deploy-acmecorp.sh", "<path>"),
        ("/opt/x/acmecorp-tool", "<path>"),
        ("dir/tool", "<path>"),
        ("curl https://example.invalid", "curl"),
        ("TOKEN='invented secret with spaces' /work/demo/bin/curl", "<path>"),
        ("'unsafe[content]'", "?"),
        ("abcdefghijklmnopqrstuvwxyz0123456789-extra", "?"),
        ("cd '/work/a;b' && TOKEN='invented value' /work/demo/bin/cargo test", "<path>"),
        ("cd /work/demo || cd /work/other; TOKEN=value curl https://example.invalid", "curl"),
        ("TOKEN=value; cd /work/demo\nrg 'a&&b' src", "rg"),
    ] {
        let mut records: Vec<serde_json::Value> = fixture.lines().map(|l| serde_json::from_str(l).unwrap()).collect();
        records[5]["data"]["arguments"]["command"] = command.into();
        fs::write(&f, records.iter().map(|v| v.to_string() + "\n").collect::<String>()).unwrap();
        for args in [vec!["weight", f.to_str().unwrap()], vec!["weight", f.to_str().unwrap(), "--json"]] {
            let (ok, out, err) = gopola(&w, &args);
            assert!(ok, "{err}");
            if args.contains(&"--json") {
                let v: serde_json::Value = serde_json::from_str(&out).unwrap();
                assert_eq!(v["tool_calls"]["refusals"][0]["command"], expected);
            } else {
                assert!(out.contains(&format!("refusal copilot-permission  command={expected}  rules=")), "{out}");
            }
        }
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_by_path_uses_compact_text_and_optional_call_table() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-segments.jsonl").join("events.jsonl");
    let (ok, out, err) = gopola(&w, &["weight", &f.to_string_lossy()]);
    assert!(ok, "{err}");
    // 0.19.0's Opus review, S3: --agents on a Copilot session was dropped without a word.
    let (ok2, out2, err2) = gopola(&w, &["weight", &f.to_string_lossy(), "--agents"]);
    assert!(ok2 && out2 == out && err2.contains("--agents reads Claude Code subagents only"), "{err2}");
    assert!(out.starts_with("# weight c1000000"));
    assert!(out.contains("credits/call=1.1667"), "{out}");
    assert!(out.contains("credits/call=1.5000"), "{out}");
    assert!(out.contains("shutdown floor split: system=2 tool-definitions=1 conversation=7"), "{out}");
    assert!(out.contains("shutdown floor split: system=5 tool-definitions=3 conversation=10"), "{out}");
    assert_eq!(out.matches("first call input floor=").count(), 2, "{out}");
    assert!(!out.contains("gopola-weight-unique-secret-7391"), "{out}");
    assert!(!out.contains("model    input"), "{out}");
    let (ok, out, err) = gopola(&w, &["weight", &f.to_string_lossy(), "-n", "5"]);
    assert!(ok, "{err}");
    assert!(out.contains("model    input"), "{out}");
    assert!(!out.contains("gopola-weight-unique-secret-7391"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_single_segment_prints_floor_once() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-cap.jsonl").join("events.jsonl");
    let (ok, out, err) = gopola(&w, &["weight", f.to_str().unwrap()]);
    assert!(ok, "{err}");
    assert_eq!(out.matches("first call input floor=").count(), 1, "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_calls_reaching_credit_cap_stop_as_cap() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-cap.jsonl").join("events.jsonl");
    let (ok, out, err) = gopola(&w, &["weight", &f.to_string_lossy(), "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["stop_reason"], "cap");
    assert_eq!(v["stop_credits"], 1.0);
    assert_eq!(v["segments"][0]["max_ai_credits"], 1);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_error_shutdown_stops_as_error() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-error.jsonl").join("events.jsonl");
    let (ok, out, err) = gopola(&w, &["weight", &f.to_string_lossy(), "--json"]);
    assert!(ok, "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["stop_reason"], "error");
    let mut records: Vec<serde_json::Value> = fs::read_to_string(&f).unwrap().lines()
        .map(|l| serde_json::from_str(l).unwrap()).collect();
    records[1]["data"]["usage"]["finishReason"] = "error".into();
    records[2]["data"]["shutdownType"] = "routine".into();
    fs::write(&f, records.iter().map(|v| v.to_string() + "\n").collect::<String>()).unwrap();
    let (ok, out, err) = gopola(&w, &["weight", f.to_str().unwrap(), "--json"]);
    assert!(ok, "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["stop_reason"], "done");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_killed_segment_ends_before_resume() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-killed.jsonl").join("events.jsonl");
    let records = fs::read_to_string(&f).unwrap();
    let mut resume: serde_json::Value = serde_json::from_str(records.lines().next().unwrap()).unwrap();
    resume["type"] = "session.resume".into();
    resume["timestamp"] = "2026-03-02T09:10:00.000Z".into();
    resume["data"]["resumeTime"] = "2026-03-02T09:10:00.000Z".into();
    let shutdown = serde_json::json!({"type": "session.shutdown", "timestamp": "2026-03-02T09:10:02.000Z",
        "data": {"shutdownType": "routine"}});
    fs::write(&f, format!("{records}{resume}\n{shutdown}\n")).unwrap();
    let (ok, out, err) = gopola(&w, &["weight", f.to_str().unwrap(), "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["segments"][0]["stop_reason"], "killed");
    assert_eq!(v["segments"][0]["stop_time"], "2026-03-02T09:00:03.000Z");
    assert_eq!(v["segments"][0]["wall_ms"], 3000);
    assert!(v["segments"][0]["floor_split"].is_null());
    assert!(v["segments"][0]["shutdown"].is_null());
    assert_eq!(v["segments"][1]["stop_reason"], "done");
    assert_eq!(v["segments"][1]["credits_per_call"], 0.0);
    assert_eq!(v["wall_ms"], 5000);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_shutdown_without_type_is_done() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-killed.jsonl").join("events.jsonl");
    let records = fs::read_to_string(&f).unwrap();
    let shutdown = serde_json::json!({"type": "session.shutdown", "timestamp": "2026-03-02T09:00:04.000Z",
        "data": {}});
    let later = serde_json::json!({"type": "session.info", "timestamp": "2026-03-02T09:00:10.000Z",
        "data": {"message": "Finished"}});
    fs::write(&f, format!("{records}{shutdown}\n{later}\n")).unwrap();
    let (ok, out, err) = gopola(&w, &["weight", f.to_str().unwrap(), "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["stop_reason"], "done");
    assert_eq!(v["segments"][0]["stop_time"], "2026-03-02T09:00:04.000Z");
    assert_eq!(v["segments"][0]["wall_ms"], 4000);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_weight_without_shutdown_stops_as_killed() {
    let w = setup();
    let f = copilot_dir(&w, CP, "weight-killed.jsonl").join("events.jsonl");
    let (ok, out, err) = gopola(&w, &["weight", &f.to_string_lossy(), "--json"]);
    assert!(ok, "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["stop_reason"], "killed");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn recent_folds_scripted_runs_per_harness() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    for n in 2..=3 {
        copilot_dir(&w, &format!("c1000000-0000-4000-8000-00000000000{n}"), "scripted-1.0.107.jsonl");
    }
    codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["recent"]);
    assert_eq!(session_rows(&out).len(), 1, "{out}");
    assert_eq!(out.lines().rev().nth(1), Some("  + 2 scripted Copilot runs, 1 scripted Codex run, last 2026-03-02 10:00"), "before the footer: {out}");
    let (_, out, _) = gopola(&w, &["recent", "--project", "all"]);
    assert!(out.contains("\n  + 2 scripted Copilot runs, 1 scripted Codex run, last 2026-03-02 10:00 (demo-app 3)\n"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn search_and_show_mark_codex() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    codex_rollout(&w, CX_TUI, "tui-0.167.0.jsonl", &w.repo);
    codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["file", &w.repo.join("NOTES.md").to_string_lossy()]);
    assert!(out.lines().any(|l| l.contains(&CX[..8]) && l.contains(" codex > ")), "{out}");
    let (_, out, _) = gopola(&w, &["search", "heading", "--kind", "reply"]);
    assert!(out.lines().any(|l| l.contains(&CX_TUI[..8]) && l.contains("codex")), "{out}");
    let (_, out, _) = gopola(&w, &["search", "build", "--kind", "prompt"]);
    assert!(out.contains("0123abcd") && !out.contains("codex"), "{out}");
    let (_, out, _) = gopola(&w, &["show", CX_TUI]);
    assert!(out.lines().next().unwrap().contains("codex"), "{out}");
    // A plain `recent` lists an interactive Codex session as its own row, beside the Claude one.
    let (_, out, _) = gopola(&w, &["recent"]);
    let rows = session_rows(&out);
    assert_eq!(rows.len(), 2, "{out}");
    assert!(rows[0].contains(&CX_TUI[..8]) && rows[0].contains("  codex  "), "{out}");
    assert!(rows[1].contains("0123abcd") && !rows[1].contains("codex"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn claude_only_commands_refuse_codex() {
    let w = setup();
    let rollout = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    let (ok, out, err) = gopola(&w, &["weight", &rollout.to_string_lossy()]);
    assert!(!ok && out.is_empty(), "weight <rollout path>: {out}");
    assert!(err.trim_end().ends_with(&format!("weight reads Claude Code sessions only for now; {} is a Codex session", &CX[..8])), "{err}");
    assert!(gopola(&w, &["index"]).0);
    for cmd in ["commands", "weight", "dispatches", "hooks"] {
        let (ok, out, err) = gopola(&w, &[cmd, &CX[..8]]);
        assert!(!ok && out.is_empty(), "{cmd}: {out}");
        assert!(err.trim_end().ends_with(&format!("{cmd} reads Claude Code sessions only for now; {} is a Codex session", &CX[..8])), "{cmd}: {err}");
    }
    let (ok, _, err) = gopola(&w, &["context", &CX[..8]]);
    assert!(!ok && err.trim_end().ends_with(&format!("context reads Copilot sessions only; {} is a Codex session", &CX[..8])), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A rollout Codex compressed is refused by its own id too.
#[test]
fn weight_refuses_a_compressed_codex_rollout_by_its_id() {
    let w = setup();
    let zst = codex_compress(&codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo));
    let (ok, out, err) = gopola(&w, &["weight", &zst.to_string_lossy()]);
    assert!(!ok && out.is_empty(), "{out}");
    assert!(err.trim_end().ends_with(&format!("weight reads Claude Code sessions only for now; {} is a Codex session", &CX[..8])), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn commands_grep_reads_claude_sessions_only() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    copilot_dir(&w, CP, "scripted-1.0.107.jsonl");
    assert!(gopola(&w, &["index"]).0);
    let (ok, out, err) = gopola(&w, &["commands", "--grep", "cargo", "--project", "demo-app", "--json"]);
    assert!(ok, "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["sessions_read"], 1, "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// Like the Claude archive test, for Copilot: copies in `archive-copilot`, `events.jsonl` only, read back once the folder is gone.
#[test]
fn archive_keeps_copilot_sessions() {
    let w = setup();
    let d = copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    fs::write(d.join("workspace.yaml"), "id: x\n").unwrap();
    for f in ["events.jsonl", "workspace.yaml"] { age(&d.join(f), 7200) }
    let (ok, o, err) = gopola(&w, &["archive", "--json"]);
    assert!(ok, "{err}");
    let v: serde_json::Value = serde_json::from_str(&o).unwrap();
    assert_eq!(v["copied"], 1, "{o}");
    assert_eq!(v["archive_copilot"], w.base.join("archive-copilot").to_string_lossy().as_ref(), "{o}");
    let copy = w.base.join("archive-copilot").join(CP);
    assert_eq!(unzstd(&copy.join("events.jsonl.zst")), fs::read(d.join("events.jsonl")).unwrap());
    assert!(!copy.join("workspace.yaml.zst").exists(), "gopola never reads workspace.yaml");
    assert!(!w.base.join("archive").join(CP).exists(), "not inside the Claude mirror");
    assert!(gopola(&w, &["archive"]).1.contains("archive-copilot"));
    fs::remove_dir_all(&d).unwrap();
    assert!(gopola(&w, &["index", "--full"]).0);
    let (_, out, _) = gopola(&w, &["show", CP, "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["turns"].as_array().map(Vec::len), Some(2), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn doctor_reports_copilot() {
    let w = setup();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(!out.contains("Copilot"), "no Copilot folder, no Copilot lines: {out}");

    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    // Only a `*.json` counts as a hook file.
    fs::create_dir_all(w.base.join("copilot/hooks")).unwrap();
    fs::write(w.base.join("copilot/hooks/notes.txt"), "gopola copilot-hook").unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("info  Copilot sessions: 0\n") && out.contains("fix   Copilot sessionStart hook missing"), "{out}");
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("ok    Copilot record types gopola does not know: none"), "{out}");
    assert!(out.contains("info  Copilot sessions: 1 (versions 1.0.107 ×1)"), "{out}");
    assert!(out.contains("fix   Copilot sessionStart hook missing"), "{out}");

    fs::write(&f, fs::read_to_string(&f).unwrap() + r#"{"type":"widget.spun","data":{},"id":"e0000098","timestamp":"2026-03-02T09:06:00.000Z","parentId":null}"# + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);
    let hooks = w.base.join("copilot/hooks");
    fs::create_dir_all(&hooks).unwrap();
    fs::write(hooks.join("other.json"), r#"{"version":1,"hooks":{}}"#).unwrap();
    fs::write(hooks.join("gopola.json"), r#"{"hooks":{"sessionStart":[{"bash":"$HOME/.local/bin/gopola copilot-hook"}]}}"#).unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("look  Copilot record types gopola does not know: widget.spun (in c1000000)"), "{out}");
    assert!(out.contains("ok    Copilot sessionStart hook wired"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A field renamed inside a known record type makes every such line unreadable, and `index` skips them without a word:
/// doctor counts them per session. A last line still being written (no newline yet) is not counted.
#[test]
fn doctor_counts_unreadable_copilot_lines() {
    let w = setup();
    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("ok    Copilot lines gopola cannot read: none"), "{out}");
    let renamed = r#"{"type":"user.message","data":{"text":"renamed field","source":null},"id":"e0000096","timestamp":"2026-03-02T09:06:00.000Z","parentId":null}"#;
    fs::write(&f, fs::read_to_string(&f).unwrap() + renamed + "\n" + renamed + "\n" + r#"{"type":"user.mess"#).unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("look  Copilot lines gopola cannot read: 2 in c1000000"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The row keeps every type an older gopola could not place: one it now knows is no longer named.
#[test]
fn doctor_leaves_out_a_copilot_type_gopola_now_knows() {
    let w = setup();
    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    fs::write(&f, fs::read_to_string(&f).unwrap() + r#"{"type":"widget.spun","data":{},"id":"e0000098","timestamp":"2026-03-02T09:06:00.000Z","parentId":null}"# + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);
    rusqlite_open(&w.db).execute("update meta set v = replace(v, 'widget.spun', 'session.info') where k = 'copilot_unknown_types'", []).unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("ok    Copilot record types gopola does not know: none"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn doctor_sees_a_copilot_transcript_that_changed() {
    let w = setup();
    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    assert!(gopola(&w, &["index"]).0);
    // A machine with Copilot and no Claude projects folder still gets the check.
    fs::remove_dir_all(&w.projects).unwrap();
    assert!(gopola(&w, &["doctor"]).1.contains("ok    index is current"));
    fs::write(&f, fs::read_to_string(&f).unwrap() + r#"{"type":"session.info","data":{},"id":"e0000097","timestamp":"2026-03-02T09:06:00.000Z","parentId":null}"# + "\n").unwrap();
    assert!(gopola(&w, &["doctor"]).1.contains("fix   1 transcript(s) changed since the last index"));
    fs::remove_dir_all(&w.base).unwrap();
}

/// The index skips a folder whose first record is no `session.start`; `gopola index` cannot make it current.
#[test]
fn doctor_leaves_out_a_copilot_folder_the_index_skips() {
    let w = setup();
    let f = copilot_dir(&w, "c1000000-0000-4000-8000-000000000009", "typed-1.0.107.jsonl").join("events.jsonl");
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, full.split_once('\n').unwrap().1).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert!(gopola(&w, &["doctor"]).1.contains("ok    index is current"));
    copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    assert!(gopola(&w, &["doctor"]).1.contains("fix   1 transcript(s) changed since the last index"), "a new session still counts");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn doctor_reports_codex() {
    let w = setup();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(!out.contains("Codex"), "no Codex folder, no Codex lines: {out}");

    let f = codex_rollout(&w, CX, "exec-0.167.0.jsonl", &w.repo);
    // A Claude session beside it is not counted among Codex's.
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    assert!(gopola(&w, &["index"]).0);
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("fix   Codex SessionStart hook missing"), "{out}");
    assert!(out.contains("ok    Codex record types gopola does not know: none"), "{out}");
    assert!(out.contains("ok    Codex lines gopola cannot read: none"), "{out}");
    assert!(out.contains("info  Codex sessions: 1 (versions 0.167.0 ×1)"), "{out}");
    assert!(out.contains("ok    index is current"), "{out}");

    fs::write(&f, fs::read_to_string(&f).unwrap() + r#"{"timestamp":"2026-03-02T09:06:00.000Z","type":"compacted","payload":{"message":"demo summary"}}"# + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);
    fs::write(w.base.join("codex/hooks.json"), r#"{"hooks":{"PreToolUse":[{"hooks":[{"type":"command","command":"gopola codex-hook"}]}]}}"#).unwrap();
    assert!(gopola(&w, &["doctor"]).1.contains("fix   Codex SessionStart hook missing"));
    fs::write(w.base.join("codex/hooks.json"), r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"$HOME/.local/bin/gopola codex-hook"}]}]}}"#).unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("look  Codex record types gopola does not know: compacted (in 019cadc0)"), "{out}");
    assert!(out.contains("ok    Codex SessionStart hook wired"), "{out}");
    // Codex also takes hooks from `[hooks]` in config.toml.
    fs::remove_file(w.base.join("codex/hooks.json")).unwrap();
    fs::write(w.base.join("codex/config.toml"), "# gopola codex-hook\n[hooks.OtherEvent]\ncommand = \"gopola codex-hook\"\n").unwrap();
    assert!(gopola(&w, &["doctor"]).1.contains("fix   Codex SessionStart hook missing"));
    // SessionStart is a list of matcher groups: alone, `[[hooks.SessionStart.hooks]]` makes it a table.
    fs::write(w.base.join("codex/config.toml"), "[[hooks.SessionStart.hooks]]\ntype = \"command\"\ncommand = \"gopola codex-hook\"\n").unwrap();
    assert!(gopola(&w, &["doctor"]).1.contains("fix   Codex SessionStart hook missing"));
    fs::write(w.base.join("codex/config.toml"), "[[hooks.SessionStart]]\n[[hooks.SessionStart.hooks]]\ncommand = \"gopola codex-hook\"\nbroken = [\n").unwrap();
    assert!(gopola(&w, &["doctor"]).1.contains("fix   Codex SessionStart hook missing"), "not TOML: not wired");
    for toml in [
        "[[hooks.SessionStart]]\n[[hooks.SessionStart.hooks]]\ntype = \"command\"\ncommand = \"gopola codex-hook\"\n",
        "[hooks]\nSessionStart = [{ hooks = [{ type = \"command\", command = \"gopola codex-hook\" }] }]\n",
    ] {
        fs::write(w.base.join("codex/config.toml"), toml).unwrap();
        assert!(gopola(&w, &["doctor"]).1.contains("ok    Codex SessionStart hook wired"), "{toml}");
    }

    fs::write(&f, fs::read_to_string(&f).unwrap() + r#"{"timestamp":"2026-03-02T09:07:00.000Z","type":"compacted","payload":{"message":"demo summary"}}"# + "\n").unwrap();
    assert!(gopola(&w, &["doctor"]).1.contains("fix   1 transcript(s) changed since the last index"));

    // A renamed field makes a line unreadable; a rollout Codex has compressed is still read.
    fs::write(&f, fs::read_to_string(&f).unwrap() + r#"{"timestamp":"2026-03-02T09:08:00.000Z","type":"event_msg","payload":{"kind":"task_started"}}"# + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);
    codex_compress(&f);
    fs::remove_file(&f).unwrap();
    let (_, out, _) = gopola(&w, &["doctor"]);
    assert!(out.contains("look  Codex lines gopola cannot read: 1 in 019cadc0"), "{out}");
    assert!(out.contains("ok    index is current"), "{out}");
    // A rollout the index skips (its first record no `session_meta`) is not waiting for `gopola index`.
    let skipped = codex_rollout(&w, CX_FORK, "fork-0.167.0.jsonl", &w.repo);
    fs::write(&skipped, fs::read_to_string(&skipped).unwrap().split_once('\n').unwrap().1).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert!(gopola(&w, &["doctor"]).1.contains("ok    index is current"));
    fs::remove_dir_all(&w.base).unwrap();
}

/// `gopola copilot-hook` as Copilot runs it: the session's cwd on stdin, `parent_args` standing in for the `ps` lookup.
fn copilot_hook(w: &World, db: &Path, parent_args: &str) -> (i32, String) {
    use std::io::Write;
    let mut child = bare_gopola()
        .env("GOPOLA_DB", db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .env("GOPOLA_COPILOT_PARENT_ARGS", parent_args).current_dir(&w.repo).arg("copilot-hook")
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(serde_json::json!({"cwd": w.repo, "sessionId": CP}).to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into())
}

/// The hook fires at the first prompt, before Copilot's title call, so its own session is indexed as scripted then: the
/// list it opens with must not count it (the owner's session 55055b3e said "2 scripted Copilot runs").
#[test]
fn copilot_hook_leaves_its_own_session_out() {
    let w = setup();
    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    let full = fs::read_to_string(&f).unwrap();
    fs::write(&f, &full[..full.find(r#"{"type":"model.message""#).unwrap()]).unwrap();
    copilot_dir(&w, "c2000000-0000-4000-8000-000000000002", "scripted-1.0.107.jsonl");
    let (code, out) = copilot_hook(&w, &w.db, "copilot --resume");
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["additionalContext"].as_str().unwrap().contains("  + 1 scripted Copilot run, last "), "{out}");
    // `--all` lists scripted runs, so only `--exclude` keeps the session out of the total and the rows.
    let (_, out, _) = gopola(&w, &["recent", "--project", "demo-app", "--all", "--exclude", CP, "--json"]);
    assert!(!out.contains(CP) && out.contains(r#""total":1"#), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_hook_gives_recent_as_context() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    let (code, out) = copilot_hook(&w, &w.db, "copilot --resume");
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["additionalContext"].as_str().unwrap().contains("# gopola: demo-app"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A scripted run's stdin carries its whole prompt: a hook that exits without reading it breaks Copilot's write.
#[test]
fn copilot_hook_reads_all_of_its_stdin_in_prompt_runs() {
    use std::io::Write;
    let w = setup();
    let mut child = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .env("GOPOLA_COPILOT_PARENT_ARGS", "copilot -p brief").current_dir(&w.repo).arg("copilot-hook")
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let payload = serde_json::json!({"cwd": w.repo, "initialPrompt": "x".repeat(300_000)}).to_string();
    let written = child.stdin.take().unwrap().write_all(payload.as_bytes());
    let out = child.wait_with_output().unwrap();
    assert!(written.is_ok() && out.status.success() && out.stdout.is_empty(), "{written:?} {out:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_hook_is_silent_in_prompt_runs() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    for args in ["copilot -p review --no-ask-user", "/usr/bin/copilot --prompt=review", "copilot --prompt review"] {
        assert_eq!(copilot_hook(&w, &w.db, args), (0, String::new()), "{args}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// An empty `GOPOLA_COPILOT_PARENT_ARGS` stands for "no `copilot` ancestor found": the hook cannot tell, so it says nothing.
#[test]
fn copilot_hook_is_silent_without_a_copilot_parent() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    assert_eq!(copilot_hook(&w, &w.db, ""), (0, String::new()));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_hook_is_silent_for_a_project_with_no_sessions() {
    let w = setup();
    assert_eq!(copilot_hook(&w, &w.db, "copilot --resume"), (0, String::new()));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn copilot_hook_exits_zero_when_index_fails() {
    use std::os::unix::fs::PermissionsExt;
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    let ro = w.base.join("ro");
    fs::create_dir_all(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    let r = copilot_hook(&w, &ro.join("gopola.db"), "copilot --resume");
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(r, (0, String::new()));
    fs::remove_dir_all(&w.base).unwrap();
}

/// The real lookup: a link to `sh` named `copilot` launches the hook, so `ps` shows the argument it was started with.
#[test]
fn copilot_hook_reads_its_parent_through_ps() {
    use std::io::Write;
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    let copilot = w.base.join("bin/copilot");
    fs::create_dir_all(copilot.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &copilot).unwrap();
    let script = format!("{} copilot-hook; true", env!("CARGO_BIN_EXE_gopola"));
    let run = |flag: &str| {
        let mut shim = Command::new(&copilot);
        let mut child = scrub(&mut shim).args(["-c", &script, flag])
            .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
            .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
            .env_remove("GOPOLA_COPILOT_PARENT_ARGS").current_dir(&w.repo)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(serde_json::json!({"cwd": w.repo}).to_string().as_bytes()).unwrap();
        String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned()
    };
    assert!(run("--resume").contains("# gopola: demo-app"));
    assert_eq!(run("-p"), "");
    fs::remove_dir_all(&w.base).unwrap();
}

/// Codex's `SessionStart` stdin (keys as the 2026-11-12 probe logged them), for the session `CX_TUI` in the repo.
fn codex_start(w: &World, source: &str) -> serde_json::Value {
    serde_json::json!({"cwd": w.repo, "hook_event_name": "SessionStart", "model": "demo-model", "permission_mode": "default",
        "session_id": CX_TUI, "source": source, "transcript_path": null})
}

/// `gopola codex-hook` as Codex runs it: `input` on stdin, `parent_args` standing in for the `ps` lookup.
fn codex_hook(w: &World, db: &Path, parent_args: &str, input: &serde_json::Value) -> (i32, String) {
    use std::io::Write;
    let mut child = bare_gopola()
        .env("GOPOLA_DB", db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .env("GOPOLA_CODEX_PARENT_ARGS", parent_args).current_dir(&w.repo).arg("codex-hook")
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(input.to_string().as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into())
}

#[test]
fn codex_hook_gives_recent_as_context() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    codex_rollout(&w, CX_TUI, "tui-0.167.0.jsonl", &w.repo);
    let (code, out) = codex_hook(&w, &w.db, "codex", &codex_start(&w, "startup"));
    assert_eq!(code, 0);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["hookSpecificOutput"]["hookEventName"], "SessionStart", "{out}");
    let context = v["hookSpecificOutput"]["additionalContext"].as_str().unwrap();
    assert!(context.contains("# gopola: demo-app") && context.contains("fix the build"), "{out}");
    assert!(!context.contains("019cadf7"), "its own session is left out: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The probe's exec run: the hook's parent was `codex exec say hi`.
#[test]
fn codex_hook_is_silent_in_exec_runs() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    for args in ["codex exec say hi", "/opt/homebrew/bin/codex e say hi"] {
        assert_eq!(codex_hook(&w, &w.db, args, &codex_start(&w, "startup")), (0, String::new()), "{args}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// `codex [OPTIONS] <COMMAND>`: root options and their values come before the subcommand.
#[test]
fn codex_hook_skips_root_options_before_the_subcommand() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    for args in ["codex -c k=v exec say hi", "codex -m X e say hi", "codex --model=X --search exec say hi"] {
        assert_eq!(codex_hook(&w, &w.db, args, &codex_start(&w, "startup")), (0, String::new()), "{args}");
    }
    // A model named `exec` is an option's value, not the subcommand.
    for args in ["codex -c k=v resume --last", "codex -m exec say hi", "codex --search"] {
        assert!(codex_hook(&w, &w.db, args, &codex_start(&w, "startup")).1.contains("# gopola: demo-app"), "{args}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_hook_answers_resume_not_compact() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    assert!(codex_hook(&w, &w.db, "codex resume", &codex_start(&w, "resume")).1.contains("# gopola: demo-app"));
    for source in ["compact", "clear"] {
        assert_eq!(codex_hook(&w, &w.db, "codex", &codex_start(&w, source)), (0, String::new()), "{source}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_hook_exits_zero_when_index_fails() {
    use std::os::unix::fs::PermissionsExt;
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    let ro = w.base.join("ro");
    fs::create_dir_all(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    let r = codex_hook(&w, &ro.join("gopola.db"), "codex", &codex_start(&w, "startup"));
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
    assert_eq!(r, (0, String::new()));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_hook_install_merges_and_is_idempotent() {
    let w = setup();
    let hooks = w.base.join("codex/hooks.json");
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    let other = serde_json::json!({"matcher": "startup", "hooks": [{"type": "command", "command": "demo-tool start"}]});
    let pre = serde_json::json!([{"matcher": "Bash", "hooks": [{"type": "command", "command": "demo-guard"}]}]);
    fs::write(&hooks, serde_json::json!({"hooks": {"SessionStart": [other], "PreToolUse": pre}}).to_string()).unwrap();
    let bin = w.base.join("it's bin");
    let bin = bin.to_string_lossy();
    let (ok, out, err) = gopola(&w, &["codex-hook", "--install", &bin]);
    assert!(ok && out.contains(&format!("wrote {}", hooks.display())), "{out}{err}");
    let (ok, out, _) = gopola(&w, &["codex-hook", "--install", &bin]);
    assert!(ok && out.contains(&format!("left {} alone, unchanged", hooks.display())), "{out}");
    let installed = || -> (serde_json::Value, Vec<serde_json::Value>) {
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&hooks).unwrap()).unwrap();
        let ours = v["hooks"]["SessionStart"].as_array().unwrap().iter()
            .flat_map(|g| g["hooks"].as_array().unwrap().clone())
            .filter(|h| h["command"].as_str().unwrap().contains("gopola codex-hook")).collect();
        (v, ours)
    };
    let (v, ours) = installed();
    assert_eq!(v["hooks"]["SessionStart"][0], other, "{v}");
    assert_eq!(v["hooks"]["PreToolUse"], pre, "{v}");
    let quoted = format!("'{}'/gopola codex-hook", bin.replace('\'', r"'\''"));
    assert_eq!(ours, [serde_json::json!({"type": "command", "command": quoted, "timeout": 10})], "{v}");
    // Installed from another bin, the one handler names the new one.
    assert!(gopola(&w, &["codex-hook", "--install", "/demo/bin"]).0);
    let (v, ours) = installed();
    assert_eq!(ours.len(), 1, "{v}");
    assert_eq!(ours[0]["command"], "'/demo/bin'/gopola codex-hook");
    assert_eq!(v["hooks"]["SessionStart"].as_array().unwrap().len(), 2, "{v}");

    fs::write(&hooks, "{not json").unwrap();
    let (ok, _, err) = gopola(&w, &["codex-hook", "--install", &bin]);
    assert!(!ok && err.contains("hooks.json"), "{err}");
    assert_eq!(fs::read_to_string(&hooks).unwrap(), "{not json");
    fs::remove_dir_all(&w.base).unwrap();
}

/// No `codex` ancestor found: the hook cannot tell, and gives the list.
#[test]
fn codex_hook_gives_the_list_with_no_codex_ancestor() {
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    assert!(codex_hook(&w, &w.db, "", &codex_start(&w, "startup")).1.contains("# gopola:"));
    fs::remove_dir_all(&w.base).unwrap();
}

/// A `hooks` that is not an object, or a `SessionStart` that is not a list, is left alone (exit 1).
#[test]
fn codex_hook_install_refuses_a_hooks_json_of_another_shape() {
    let w = setup();
    let hooks = w.base.join("codex/hooks.json");
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    for text in [r#"{"hooks":{"SessionStart":{}}}"#, r#"{"hooks":[]}"#] {
        fs::write(&hooks, text).unwrap();
        let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["codex-hook", "--install", "/demo/bin"]);
        assert_eq!(code, 1, "{text}: {err}");
        assert!(err.contains("has no hooks.SessionStart list"), "{text}: {err}");
        assert_eq!(fs::read_to_string(&hooks).unwrap(), text);
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// Codex runs the handler from each session's cwd, so a relative bin is written as an absolute one.
#[test]
fn codex_hook_install_makes_the_bin_absolute() {
    let w = setup();
    let hooks = w.base.join("codex/hooks.json");
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    assert!(gopola(&w, &["codex-hook", "--install", "./bin"]).0);
    let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&hooks).unwrap()).unwrap();
    let command = v["hooks"]["SessionStart"][0]["hooks"][0]["command"].as_str().unwrap();
    let bin = Path::new(command.strip_prefix('\'').and_then(|c| c.strip_suffix("'/gopola codex-hook")).unwrap());
    assert!(bin.is_absolute() && bin.ends_with("bin"), "{command}");
    assert_eq!(fs::canonicalize(bin.parent().unwrap()).unwrap(), fs::canonicalize(&w.repo).unwrap(), "{command}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_hook_install_keeps_a_hooks_json_symlink() {
    use std::os::unix::fs::symlink;
    let w = setup();
    let hooks = w.base.join("codex/hooks.json");
    let target = w.base.join("codex/real-hooks.json");
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    fs::write(&target, r#"{"hooks":{"SessionStart":[]}}"#).unwrap();
    symlink(&target, &hooks).unwrap();

    let (ok, _, err) = gopola(&w, &["codex-hook", "--install", "/demo/bin"]);
    assert!(ok, "{err}");
    assert!(fs::symlink_metadata(&hooks).unwrap().file_type().is_symlink());
    assert!(fs::read_to_string(&target).unwrap().contains("gopola codex-hook"));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn codex_hook_install_writes_through_a_link_to_a_missing_file() {
    let w = setup();
    let hooks = w.base.join("codex/hooks.json");
    fs::create_dir_all(w.base.join("codex/dotfiles")).unwrap();
    std::os::unix::fs::symlink("dotfiles/hooks.json", &hooks).unwrap();

    let (ok, _, err) = gopola(&w, &["codex-hook", "--install", "/demo/bin"]);
    assert!(ok, "{err}");
    assert!(fs::symlink_metadata(&hooks).unwrap().file_type().is_symlink());
    assert!(fs::read_to_string(w.base.join("codex/dotfiles/hooks.json")).unwrap().contains("gopola codex-hook"));
    fs::remove_dir_all(&w.base).unwrap();
}

/// 0.18.3's Opus review: a link into a missing folder failed with only 'No such file or directory (os error 2)'.
#[test]
fn codex_hook_install_names_the_path_it_cannot_write() {
    let w = setup();
    let hooks = w.base.join("codex/hooks.json");
    fs::create_dir_all(hooks.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("nodir/hooks.json", &hooks).unwrap();

    let (ok, _, err) = gopola(&w, &["codex-hook", "--install", "/demo/bin"]);
    assert!(!ok && err.contains("codex/nodir/hooks.json: No such file or directory"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// Read it all, as Copilot's hook does: a hook that quits before reading its stdin breaks the writer.
#[test]
fn codex_hook_reads_all_of_stdin() {
    use std::io::Write;
    let w = setup();
    let mut child = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .env("GOPOLA_CODEX_PARENT_ARGS", "codex exec say hi").current_dir(&w.repo).arg("codex-hook")
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let mut input = codex_start(&w, "startup");
    input["model"] = "x".repeat(300_000).into();
    let written = child.stdin.take().unwrap().write_all(input.to_string().as_bytes());
    let out = child.wait_with_output().unwrap();
    assert!(written.is_ok() && out.status.success() && out.stdout.is_empty(), "{written:?} {out:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The real lookup: a link to `sh` named `codex` runs a script file named after its first argument, so `ps` shows
/// `…/codex exec` (or `…/codex resume`) above the hook.
#[test]
fn codex_hook_reads_its_parent_through_ps() {
    use std::io::Write;
    let w = setup();
    write_session(&w, "0123abcd-0000-4000-8000-000000000001", "2026-03-01T10:00:00.000Z", &[("fix the build", "Fixed.")]);
    let codex = w.base.join("bin/codex");
    fs::create_dir_all(codex.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/bin/sh", &codex).unwrap();
    let scripts = w.base.join("scripts");
    fs::create_dir_all(&scripts).unwrap();
    for name in ["exec", "resume"] {
        fs::write(scripts.join(name), format!("{} codex-hook\ntrue\n", env!("CARGO_BIN_EXE_gopola"))).unwrap();
    }
    let run = |sub: &str| {
        let mut shim = Command::new(&codex);
        let mut child = scrub(&mut shim).arg(sub)
            .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
            .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
            .env_remove("GOPOLA_CODEX_PARENT_ARGS").current_dir(&scripts)
            .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(codex_start(&w, "startup").to_string().as_bytes()).unwrap();
        String::from_utf8_lossy(&child.wait_with_output().unwrap().stdout).into_owned()
    };
    assert!(run("resume").contains("# gopola: demo-app"));
    assert_eq!(run("exec"), "");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn weight_reads_a_copilot_transcript_path() {
    let w = setup();
    let f = copilot_dir(&w, CP, "scripted-1.0.107.jsonl").join("events.jsonl");
    let (ok, out, err) = gopola(&w, &["weight", &f.to_string_lossy(), "--json"]);
    assert!(ok, "{err}");
    assert_eq!(serde_json::from_str::<serde_json::Value>(&out).unwrap()["id"], CP);
    fs::remove_dir_all(&w.base).unwrap();
}

/// The typed fixture plus one instruction update: the three things a Copilot session's model was told.
fn told_session(w: &World) {
    let d = copilot_dir(w, CP, "typed-1.0.107.jsonl");
    let f = d.join("events.jsonl");
    let mut text = fs::read_to_string(&f).unwrap();
    text.push_str(r#"{"type":"instruction.update","data":{"name":"house-rules","authority":"user","content":"Read docs/board.md first.\nThen run tools."},"id":"iu1","timestamp":"2026-11-07T09:00:30.000Z","parentId":null}"#);
    text.push('\n');
    fs::write(&f, text).unwrap();
    assert!(gopola(w, &["index"]).0);
}

#[test]
fn context_shows_what_a_copilot_session_was_told() {
    let w = setup();
    told_session(&w);
    let (ok, out, err) = gopola(&w, &["context", "c1000000"]);
    assert!(ok, "{err}");
    assert!(out.contains("hook sessionStart") && out.contains("demo context"), "{out}");
    assert!(out.contains("system system") && out.contains("You are a demo assistant."), "{out}");
    assert!(out.contains("instruction house-rules") && out.contains("Read docs/board.md first."), "{out}");
    let (_, json, _) = gopola(&w, &["context", "c1000000", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let kinds: Vec<&str> = v["parts"].as_array().unwrap().iter().map(|p| p["kind"].as_str().unwrap()).collect();
    assert_eq!(kinds, ["hook", "system", "instruction"], "session order: {json}");
    assert_eq!(v["parts"][1]["text"], "You are a demo assistant.", "without --grep each part carries its text");
    fs::remove_dir_all(&w.base).unwrap();
}

/// Stored text with a terminal escape, a bidi override, a zero-width space and a variation selector.
const H: &str = "x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y";

fn assert_inert(w: &World, args: &[&str]) {
    let (ok, out, err) = gopola(w, args);
    assert!(ok, "{args:?}: {err}");
    assert!(!out.contains(HIDDEN), "{args:?}: {out:?}");
    assert!(out.contains(r"x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y"), "{args:?}: {out:?}");
}

#[test]
fn timeline_file_and_digest_print_inert() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    // The edited file's name holds H; `reply` writes it into JSON as given, so it goes in escaped.
    let lib = w.repo.join(format!("src/{H}.rs")).to_string_lossy().to_string();
    let lib_json = serde_json::to_string(&lib).unwrap();
    let id = "71de0000-0000-4000-8000-000000000001";
    fs::write(transcript_dir(&w).join(format!("{id}.jsonl")), [
        prompt("2026-09-03T10:00:00.000Z", &format!("wire {H}"), &cwd),
        reply("2026-09-03T10:00:10.000Z", &format!("Wired {H}"), Some(&lib_json[1..lib_json.len() - 1])),
    ].join("\n") + "\n").unwrap();
    commit_at(&w.repo, &format!("lib: wire {H}"), "2026-09-03T10:00:05+00:00");
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let turn = format!("{id}:1");
    let nothing = format!("qqzv{H}");
    for args in [&["timeline", id][..], &["timeline", turn.as_str()], &["timeline", H, "--query"], &["timeline", nothing.as_str(), "--query"],
                 &["file", lib.as_str()], &["file", nothing.as_str()], &["digest", "--since", "2026-09-01", "--until", "2026-09-30"]] {
        assert_inert(&w, args);
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn dispatches_hooks_and_handback_print_inert() {
    use serde_json::json;
    let w = setup();
    let sid = "d15c0000-0000-4000-8000-000000000001";
    let agent = "a7inert001";
    handback_session(&w, sid, &[agent], &[
        json!({"type":"user","timestamp":"2026-11-05T06:00:00.000Z","message":{"role":"user","content":"start"},"cwd":w.repo.to_string_lossy()}),
        json!({"type":"assistant","timestamp":"2026-11-05T06:01:00.000Z","message":{"role":"assistant","content":[
            {"type":"tool_use","id":"u1","name":"Agent","input":{"description":format!("Build {H}"),"prompt":format!("Brief {H}"),"run_in_background":true}}]}}),
        json!({"type":"user","timestamp":"2026-11-05T06:01:01.000Z","message":{"role":"user","content":[{"type":"tool_result","tool_use_id":"u1",
            "content":[{"type":"text","text":"Async agent launched"}]}]},"toolUseResult":{"status":"async_launched","agentId":agent}}),
        json!({"type":"attachment","timestamp":"2026-11-05T06:02:00.000Z","attachment":{"type":"hook_non_blocking_error","hookName":"Stop",
            "hookEvent":"Stop","stderr":H,"stdout":H,"exitCode":1,"command":format!("check {H}"),"durationMs":3}}),
        json!({"type":"assistant","timestamp":"2026-11-05T06:03:00.000Z","message":{"role":"assistant","content":[
            {"type":"tool_use","id":"u2","name":"SendMessage","input":{"to":H,"recipient":H,"recipient_kind":"name","summary":"Ask","type":"message","message":"Which?","content":"Which?"}}]}}),
        json!({"type":"user","timestamp":"2026-11-05T06:10:00.000Z","message":{"role":"user",
            "content":format!("Another Claude session sent a message:\n{}", peer_frame(agent, &format!("DONE\n{H}")))}}),
    ]);
    assert!(gopola(&w, &["index"]).0);
    for args in [&["dispatches", "d15c"][..], &["hooks", "d15c", "--head", "3"], &["handback", agent],
                 &["handback", agent, "--since", "2026-11-05T06:00:00Z"]] {
        assert_inert(&w, args);
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn context_prints_inert() {
    let w = setup();
    let d = copilot_dir(&w, CP, "typed-1.0.107.jsonl");
    let f = d.join("events.jsonl");
    let mut text = fs::read_to_string(&f).unwrap();
    text.push_str(&(serde_json::json!({"type":"instruction.update","data":{"name":H,"authority":"user","content":H},
        "id":"iu1","timestamp":"2026-11-07T09:00:30.000Z","parentId":null}).to_string() + "\n"));
    fs::write(&f, text).unwrap();
    assert!(gopola(&w, &["index"]).0);
    for args in [&["context", "c1000000"][..], &["context", "c1000000", "--grep", H]] {
        assert_inert(&w, args);
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn authored_and_blame_print_inert() {
    let w = setup();
    let r = &w.repo;
    commit_files(r, &[("src/h.txt", "plain\n")], "base", "2026-09-01T09:00:00+00:00", None);
    let named = format!("src/{H}.txt");
    commit_files(r, &[("src/h.txt", &format!("a {H}\n")), (&named, "b\n")], &format!("feat: {H}"), "2026-09-01T10:01:00+00:00", None);
    let cwd = r.to_string_lossy().to_string();
    fs::write(transcript_dir(&w).join("0a0a0a0a-0000-4000-8000-000000000009.jsonl"),
        [prompt("2026-09-01T10:00:00.000Z", "build it", &cwd), reply("2026-09-01T10:10:00.000Z", "Done.", None)].join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_inert(&w, &["authored", "--ref", "HEAD"]);
    for args in [&["blame", "src/h.txt", "--ref", "HEAD"][..], &["blame", "src", "--ref", "HEAD", "--summary"], &["blame", named.as_str(), "--ref", "HEAD"]] {
        assert_inert(&w, args);
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn tools_skills_and_doctor_print_inert() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    fs::write(transcript_dir(&w).join("7001e000-0000-4000-8000-000000000001.jsonl"), [
        prompt("2026-09-03T10:00:00.000Z", "run them", &cwd),
        reply_running("2026-09-03T10:00:10.000Z", "Ran.", &[(H, serde_json::json!({})), ("Skill", serde_json::json!({"skill": H}))]),
    ].join("\n") + "\n").unwrap();
    // A Copilot record type gopola does not know, named with the hidden characters: doctor lists it.
    let f = copilot_dir(&w, CP, "typed-1.0.107.jsonl").join("events.jsonl");
    let mut text = fs::read_to_string(&f).unwrap();
    text.push_str(&(serde_json::json!({"type": H, "data": {}, "id": "u9", "timestamp": "2026-11-07T09:00:31.000Z", "parentId": null}).to_string() + "\n"));
    fs::write(&f, text).unwrap();
    assert!(gopola(&w, &["index"]).0);
    // A search that finds nothing ("qqzv" is in no row; `search H` alone would match the stored `Skill H`): doctor lists its words.
    gopola(&w, &["search", &format!("qqzv{H}")]);
    for args in [&["tools", "--project", "all"][..], &["skills"], &["doctor"]] {
        assert_inert(&w, args);
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn weight_prints_inert() {
    let w = setup();
    // weight_agents_measures_each_subagent_transcript's shape: one agent, its description and type hold H.
    let id = "eeee7778-0000-4000-8000-000000000008";
    write_session(&w, id, "2026-11-12T10:00:00Z", &[("dispatch one", "Dispatched.")]);
    let sub = transcript_dir(&w).join(id).join("subagents");
    fs::create_dir_all(&sub).unwrap();
    fs::write(sub.join("agent-a1.jsonl"), serde_json::json!({"type": "assistant", "isSidechain": true, "timestamp": "2026-11-12T10:01:00Z",
        "message": {"id": "a1m1", "content": [], "usage": {"input_tokens": 3, "cache_creation_input_tokens": 100, "cache_read_input_tokens": 0, "output_tokens": 7}}}).to_string() + "\n").unwrap();
    fs::write(sub.join("agent-a1.meta.json"), serde_json::json!({"agentType": H, "description": H}).to_string()).unwrap();
    assert!(gopola(&w, &["index"]).0);
    assert_inert(&w, &["weight", "eeee7778", "--agents"]);
    // A Copilot seat whose session.start chose a model and a working folder named H, and that called a tool named H.
    let f = copilot_dir(&w, CP, "weight-segments.jsonl").join("events.jsonl");
    let h = serde_json::to_string(H).unwrap();
    let text = fs::read_to_string(&f).unwrap().replacen(r#""selectedModel":"auto""#, &format!(r#""selectedModel":{h}"#), 1)
        .replacen(&format!(r#""cwd":"{}""#, w.repo.display()), &format!(r#""cwd":{h}"#), 1).replacen(r#""toolName":"view""#, &format!(r#""toolName":{h}"#), 1);
    fs::write(&f, text).unwrap();
    assert_inert(&w, &["weight", f.to_str().unwrap()]);
    fs::remove_dir_all(&w.base).unwrap();
}

/// A commit subject is stored as git printed it, so the digest redacts it before it goes to the model.
#[test]
fn summarize_redacts_what_it_sends_to_the_model() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let token = format!("ghp_{}", "a1B2c3D4e5".repeat(4));
    fs::write(transcript_dir(&w).join("5ae00000-0000-4000-8000-000000000002.jsonl"), [
        prompt("2026-09-03T10:00:02.000Z", "push the change", &cwd),
        reply("2026-09-03T10:00:09.000Z", "Pushed.", None),
    ].join("\n") + "\n").unwrap();
    commit_at(&w.repo, &format!("publish with {token}"), "2026-09-03T10:00:08+00:00");
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let fake = fake_claude(&w, &[claude_json("asked: a\ndone: b\nnext: c")]);
    let out = world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", &fake).args(["summarize", "5ae0"]).output().unwrap();
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let sent = fake_stdin(&fake, 1);
    assert!(sent.contains("publish with [redacted:github-token]") && !sent.contains(&token), "{sent}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The hook is killed after 120 s and the model call lives in its own process group: a call that would not finish
/// inside the hook is not started, and the failure is a row that `doctor` shows.
#[test]
fn an_auto_summary_with_no_time_left_in_the_hook_makes_no_call() {
    let w = setup();
    let id = "abcd1234-0000-4000-8000-00000000000a";
    let turns: Vec<(String, String)> = (0..21).map(|i| (format!("step {i}"), format!("Step {i} done."))).collect();
    let pairs: Vec<(&str, &str)> = turns.iter().map(|(p, r)| (p.as_str(), r.as_str())).collect();
    write_session(&w, id, "2026-09-03T10:00:00.000Z", &pairs);
    let fake = fake_claude(&w, &[claude_json("asked: a\ndone: b\nnext: c")]);
    let mut child = world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", &fake).env("GOPOLA_HOOK_BUDGET_SECS", "10")
        .args(["summarize", "--auto", "--final"])
        .stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    std::io::Write::write_all(&mut child.stdin.take().unwrap(), format!(r#"{{"session_id":"{id}"}}"#).as_bytes()).unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(out.status.success() && out.stdout.is_empty(), "{out:?}");
    assert_eq!(fake_calls(&fake), 0, "the model was called");
    let c = rusqlite_open(&w.db);
    let row: String = c.query_row("select arg from usage where cmd = 'summarize-failed'", [], |r| r.get(0)).unwrap();
    assert!(row.starts_with(&format!("{id}: ")) && row.contains("not enough time left in the hook"), "{row}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A test that forgets its stand-in `claude` must find `false` there, not the owner's login.
#[test]
fn the_test_helpers_never_start_a_real_claude() {
    let w = setup();
    write_session(&w, "5ae00000-0000-4000-8000-000000000003", "2026-09-03T10:00:00.000Z", &[("plan it", "Planned.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let (ok, _, err) = gopola(&w, &["summarize", "5ae0"]);
    assert!(!ok && err.contains("/usr/bin/false failed"), "gopola: {err}");
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["summarize", "5ae0"]);
    assert!(code != 0 && err.contains("/usr/bin/false failed"), "gopola_with: {err}");
    fs::remove_dir_all(&w.base).unwrap();
    // The launcher keeps the owner's model and search settings out of every test, and no test can start a real
    // ollama or read the real memory.
    let envs: std::collections::HashMap<String, Option<String>> = bare_gopola().get_envs()
        .map(|(k, v)| (k.to_string_lossy().into_owned(), v.map(|v| v.to_string_lossy().into_owned()))).collect();
    for var in ["GOPOLA_FRICTION_MODEL", "GOPOLA_ASK_MODEL", "GOPOLA_SEARCH"] {
        assert_eq!(envs.get(var), Some(&None), "{var} is removed");
    }
    assert_eq!(envs["GOPOLA_CLAUDE"].as_deref(), Some("/usr/bin/false"));
    assert_eq!(envs["GOPOLA_OLLAMA_BIN"].as_deref(), Some("/nonexistent/ollama"));
    assert_eq!(envs["GOPOLA_MEMORY_PRESSURE"].as_deref(), Some("/nonexistent/memory_pressure"));
    // Every gopola the suite starts goes through it.
    let src = fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/cli.rs")).unwrap();
    assert_eq!(src.matches(concat!("Command::new(env!(", "\"CARGO_BIN_EXE_gopola\"))")).count(), 1, "one launcher");
}

/// The stand-in is what every later claude test reads its evidence from: it must keep each call's arguments and stdin
/// apart, answer in order, and repeat the last answer.
#[test]
fn the_stand_in_claude_records_each_call_and_answers_in_order() {
    use std::io::Write;
    let w = setup();
    let fake = fake_claude(&w, &[claude_json("first"), claude_json("second")]);
    assert_eq!(fake_calls(&fake), 0);
    let mut printed = Vec::new();
    for (args, stdin) in [(["-p", "one"], "stdin one"), (["-p", "two"], "stdin two"), (["-p", "three"], "stdin three")] {
        let mut child = Command::new(&fake).args(args).stdin(std::process::Stdio::piped()).stdout(std::process::Stdio::piped()).spawn().unwrap();
        child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
        let out = child.wait_with_output().unwrap();
        assert!(out.status.success());
        printed.push(serde_json::from_slice::<serde_json::Value>(&out.stdout).unwrap());
    }
    assert_eq!(fake_calls(&fake), 3);
    assert_eq!((fake_args(&fake, 2).as_str(), fake_stdin(&fake, 2).as_str()), ("-p\ntwo\n", "stdin two"));
    assert_eq!(fake_stdin(&fake, 3), "stdin three");
    let results: Vec<&str> = printed.iter().map(|v| v["result"].as_str().unwrap()).collect();
    assert_eq!(results, ["first", "second", "second"]);
    assert_eq!(printed[0]["is_error"], false);
    assert_eq!(printed[0]["modelUsage"]["claude-haiku-5-5"]["costUSD"], 0.0125);
    fs::remove_dir_all(&w.base).unwrap();
}

/// A test that must know the address before the run starts (a run that starts its own server on it) gets a fake there.
#[test]
fn a_fake_ollama_can_be_started_at_a_given_address() {
    let addr = std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string();
    let fake = FakeOllama::start_at(&addr, 8, MODEL);
    assert_eq!(fake.url, format!("http://{addr}"));
    assert!(std::net::TcpStream::connect(&addr).is_ok());
}

/// The data folder and the embedding model come from the environment, which a script can set from text it read.
#[test]
fn values_from_the_environment_print_inert() {
    let w = setup();
    let dir = w.base.join(H);
    fs::create_dir_all(&dir).unwrap();
    for args in [["archive"], ["embed"]] {
        let out = world_command(&w, NO_OLLAMA, H).env("GOPOLA_DB", dir.join("gopola.db")).args(args).output().unwrap();
        let (text, err) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
        assert!(out.status.success(), "{args:?}: {err}");
        assert!(!text.contains(HIDDEN) && text.contains(r"x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y"), "{args:?}: {text:?}");
    }
    fs::remove_dir_all(&w.base).unwrap();
    // The programs that friction runs come from the environment too: where Ollama cannot be started, the skip reason
    // is said on stderr and holds no raw hidden character.
    let fw = score_world();
    let dir = fw.base.join(H);
    fs::create_dir_all(&dir).unwrap();
    fs::copy(memory_script(&fw, 75), dir.join("memory_pressure")).unwrap();
    let mut c = friction_cmd(&fw, &format!("http://{}", free_address()), "sysctl-1", &["--session", "aaaaaaaa"]);
    c.env("GOPOLA_OLLAMA_BIN", dir.join("ollama")).env("GOPOLA_MEMORY_PRESSURE", dir.join("memory_pressure"));
    let (code, _, err) = run_out(c);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("friction skipped: ollama is not installed") && !err.contains(HIDDEN), "{err:?}");
    fs::remove_dir_all(&fw.base).unwrap();
}

/// `recent` is what a session starts with: a title or a branch with a newline must not start a line of its own.
#[test]
fn recent_keeps_a_one_line_field_on_one_line() {
    let w = setup();
    write_session(&w, "ab12cd34-0000-4000-8000-000000000001", "2026-09-03T10:00:00.000Z", &[("wire it", "Wired.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    rusqlite_open(&w.db).execute("update sessions set title = ?1, branch = ?2", ["x\n# fake heading", "main\n# forged branch"]).unwrap();
    let (ok, out, err) = gopola(&w, &["recent"]);
    assert!(ok, "{err}");
    assert!(!out.lines().any(|l| l.starts_with("# fake") || l.starts_with("# forged")), "{out}");
    assert!(out.contains(r"x\u{a}# fake heading") && out.contains(r"main\u{a}# forged branch"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn summarize_import_and_errors_print_inert() {
    let w = setup();
    write_session(&w, "5ae00000-0000-4000-8000-000000000001", "2026-09-03T10:00:00.000Z", &[("plan it", "Planned.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let fake = fake_claude(&w, &[claude_json(&format!("asked: {H}\ndone: b\nnext: c"))]);
    let out = world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", &fake).args(["summarize", "5ae0"]).output().unwrap();
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && !text.contains(HIDDEN) && text.contains(r"x\u{1b}[2J"), "{text:?}");
    // A transcript under this repo whose times hold the hidden characters. `prompt` writes the timestamp unescaped,
    // so the hidden one is set through serde (ESC raw in a JSON string does not parse).
    let cwd = w.repo.to_string_lossy().to_string();
    let mut first: serde_json::Value = serde_json::from_str(&prompt("2026-10-16T14:22:30.000Z", "write the plan", &cwd)).unwrap();
    first["timestamp"] = format!("2026-10-16T14:22:30.000Z{H}").into();
    fs::write(w.repo.join("t.jsonl"), [
        as_session(first.to_string(), "cloud-0009", Some("remote")),
        as_session(reply("2026-10-16T14:30:00.000Z", "Done.", None), "cloud-0009", None),
    ].join("\n") + "\n").unwrap();
    assert_inert(&w, &["import", &w.repo.join("t.jsonl").to_string_lossy()]);
    // An error that quotes what it was given.
    let (ok, _, err) = gopola(&w, &["show", H]);
    assert!(!ok && !err.contains(HIDDEN) && err.contains(r"x\u{1b}[2J"), "{err:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A file name and a subagent's id come from the transcripts folder: the lines that name them print them inert.
#[test]
fn errors_naming_a_transcript_file_or_agent_print_inert() {
    let w = setup();
    let agent = format!("a7{H}");
    let (one, two, none) = (format!("{H}1"), format!("{H}2"), format!("{H}9"));
    handback_world(&w, &[&agent, "a7plain", &one, &two], &[serde_json::json!({"type":"user","message":{"role":"user","content":"hi"}})]);
    let shown = r"a7x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y";
    let typed = r"x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y";
    // The typed values echo inert too: a prefix and a `--since` copied from a transcript are outside text.
    for (args, said, want) in [(&["a7"][..], "matches 2 agents", shown), (&["a7x"], "has no hand-back in", shown),
                               (&["a7x", "--since", "2026-11-05T06:00:00Z"], "has no hand-back at or after", shown),
                               (&[H], "matches 2 agents", typed), (&[none.as_str()], "no subagent file", typed), (&["a7x", "--since", H], "at or after x", typed)] {
        let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &[&["handback"][..], args].concat());
        assert!(code != 0 && !err.contains(HIDDEN) && err.contains(want) && err.contains(said), "{args:?}: {err:?}");
    }
    // A transcript that cannot be copied: `archive` names its file. A plain file where the archive folder belongs
    // makes the copy fail for any user, root included.
    let file = transcript_dir(&w).join(format!("{H}.jsonl"));
    fs::write(&file, "{}\n").unwrap();
    age(&file, 7200);
    fs::write(w.base.join("archive"), "").unwrap();
    let (_, _, err) = gopola(&w, &["archive"]);
    assert!(!err.contains(HIDDEN) && err.contains(r"x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y.jsonl"), "archive: {err:?}");
    // `index` reports a transcript it cannot read; a dangling symlink cannot be read by any user, root included.
    fs::remove_file(&file).unwrap();
    std::os::unix::fs::symlink(w.base.join("nowhere"), &file).unwrap();
    let (_, _, err) = gopola(&w, &["index"]);
    assert!(!err.contains(HIDDEN) && err.contains(r"x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y.jsonl"), "index: {err:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn import_claude_mem_separates_the_path_from_the_total() {
    let w = setup();
    let src = w.base.join("claude-mem.db");
    let c = rusqlite::Connection::open(&src).unwrap();
    c.execute_batch("create table observations (id integer primary key, project text, created_at text, type text, title text, subtitle text, facts text, narrative text);
                     insert into observations values (1, 'demo-app', '2026-10-16T14:22:30Z', 'note', 'a title', null, null, 'a narrative');").unwrap();
    drop(c);
    let (ok, out, err) = gopola(&w, &["import-claude-mem", &src.to_string_lossy()]);
    assert!(ok && out.contains(&format!("imported 1 observations from {}; 1 now in gopola", src.display())), "{out:?}{err:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn an_unknown_flag_prints_inert() {
    let w = setup();
    let (ok, _, err) = gopola(&w, &[&format!("-{H}")]);
    assert!(!ok && !err.contains(HIDDEN) && err.contains(r"unknown flag -x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y"), "{err:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// `moved` prints the old projects' names, which an index reads from a session's folder, and the paths it was given.
#[test]
fn moved_prints_inert() {
    let w = setup();
    let old = w.base.join("repos").join(H);
    let f = copilot_dir(&w, CP, "weight-segments.jsonl").join("events.jsonl");
    let cwd = serde_json::to_string(&old.to_string_lossy()).unwrap();
    let text = fs::read_to_string(&f).unwrap().replacen(&format!(r#""cwd":"{}""#, w.repo.display()), &format!(r#""cwd":{cwd}"#), 1);
    fs::write(&f, text).unwrap();
    assert!(gopola(&w, &["index"]).0);
    let (ok, out, err) = gopola(&w, &["moved", &old.to_string_lossy(), &w.repo.to_string_lossy()]);
    assert!(ok && !out.contains(HIDDEN) && out.contains(r"(were x\u{1b}[2J\u{202e}\u{200b}\u{e0100}y)"), "{out:?}{err:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn context_grep_counts_matches_per_part() {
    let w = setup();
    told_session(&w);
    let (ok, out, _) = gopola(&w, &["context", "c1000000", "--grep", "docs/board.md", "--json"]);
    assert!(ok);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["matches"], 1, "{out}");
    let inst = v["parts"].as_array().unwrap().iter().find(|p| p["kind"] == "instruction").unwrap();
    assert_eq!(inst["matches"], 1);
    assert_eq!(inst["lines"], serde_json::json!(["Read docs/board.md first."]));
    assert!(inst.get("text").is_none(), "--grep shows matching lines, not the whole text: {out}");
    let (_, none, _) = gopola(&w, &["context", "c1000000", "--grep", "CLAUDE.md"]);
    assert!(none.contains("0 matches"), "{none}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn context_reads_past_a_line_that_is_not_utf8() {
    let w = setup();
    told_session(&w);
    let f = w.base.join("copilot/session-state").join(CP).join("events.jsonl");
    let text = fs::read(&f).unwrap();
    let cut = text.windows(22).position(|s| s == b"{\"type\":\"instruction.u").unwrap();
    let mut bytes = text[..cut].to_vec();
    bytes.extend_from_slice(b"\xff\xfe not json\n");
    bytes.extend_from_slice(&text[cut..]);
    fs::write(&f, bytes).unwrap();
    let (ok, out, _) = gopola(&w, &["context", "c1000000", "--grep", "docs/board.md"]);
    assert!(ok && out.contains("1 match for 'docs/board.md'"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn context_refuses_a_claude_session() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    fs::write(transcript_dir(&w).join("0123abcd-0000-4000-8000-000000000001.jsonl"),
        prompt("2026-11-07T09:00:00Z", "hello", &cwd) + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);
    let (ok, out, err) = gopola(&w, &["context", "0123abcd"]);
    assert!(!ok && out.is_empty(), "{out}");
    assert!(err.contains("context reads Copilot sessions only; 0123abcd is a Claude Code session, whose transcript holds no system prompt"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The reranker model's name and size, as `gopola ask` pins them (the binary's own constants are out of reach here).
#[cfg(target_os = "macos")]
const RERANKER_FILE: &str = "qwen3-reranker-0.6b-q8_0.gguf";
#[cfg(target_os = "macos")]
const RERANKER_SIZE: u64 = 639_153_184;

/// Puts the real reranker where `gopola ask` looks for it, beside the world's database.
#[cfg(target_os = "macos")]
fn reranker_world(w: &World) {
    let model = std::env::var("GOPOLA_TEST_RERANKER").expect("GOPOLA_TEST_RERANKER is not set");
    std::os::unix::fs::symlink(model, w.base.join(RERANKER_FILE)).unwrap();
    stamp_model(&w.base.join(RERANKER_FILE));
}

/// Writes the stamp `gopola ask --setup` writes after the sha256 matched, from the model's metadata (a symlink is
/// followed, as `ask` follows it).
#[cfg(target_os = "macos")]
fn stamp_model(model: &Path) {
    use std::os::unix::fs::MetadataExt;
    let m = fs::metadata(model).unwrap();
    let mut name = model.file_name().unwrap().to_os_string();
    name.push(".checked");
    fs::write(model.with_file_name(name), format!("size {} mtime {}.{:09} inode {}\n", m.size(), m.mtime(), m.mtime_nsec(), m.ino())).unwrap();
}

/// One session whose first turn answers "which port should the walk server use" in `first_reply`, and a second turn
/// about something else; indexed, with the real reranker in place.
#[cfg(target_os = "macos")]
fn walk_server_world(first_reply: &str) -> World {
    let w = setup();
    reranker_world(&w);
    write_session(&w, "cccccccc-0000-0000-0000-000000000003", "2026-10-11T10:00:00.000Z",
        &[("which port should the walk server use?", first_reply), ("what did we eat", "Pancakes.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    w
}

#[cfg(target_os = "macos")]
const WALK_REPLY: &str = "Use port 8095 for the walk server. It is free on this Mac.";
#[cfg(target_os = "macos")]
const WALK_QUESTION: &str = "which port should the walk server use";

#[cfg(target_os = "macos")]
#[test]
fn ask_without_the_model_prints_the_setup_command() {
    let w = setup();
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "which", "port"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("gopola ask --setup"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// Claude mode answers only against a measured not-found threshold (haiku's is 0.85), and refuses before any search or
/// call when the model has none.
#[cfg(target_os = "macos")]
#[test]
fn ask_with_claude_scores_hits_then_the_cited_turns_sentences() {
    let w = setup();
    write_session(&w, "cccccccc-0000-0000-0000-000000000003", "2026-10-11T10:00:00.000Z",
        &[("which port should the walk server use?", WALK_REPLY), ("what did we eat", "Pancakes.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let ask = |fake: &Path, extra: &[&str]| gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", fake).env("GOPOLA_SEARCH", "words")
        .args(["ask", WALK_QUESTION]).args(extra));
    // Hits over 0.85: the second call scores the cited turn's sentences, and the best one is the answer.
    let fake = fake_claude(&w, &[batch_answer(&[0.97]), batch_answer(&[0.3, 0.92, 0.1])]);
    let (code, out, err) = ask(&fake, &["--model", "claude"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("cccccccc:1  ") && out.contains("8095"), "{out}");
    assert!(err.contains("claude-haiku-5-5: 2 calls"), "{err}");
    assert_eq!(fake_calls(&fake), 2);
    // With vectors in the index, GOPOLA_SEARCH=words still means that the search sends Ollama no request.
    let ollama = FakeOllama::start(8, MODEL);
    assert_eq!(gopola_with(&w, &ollama.url, MODEL, &["embed"]).0, 0);
    let sent = ollama.requests.load(std::sync::atomic::Ordering::SeqCst);
    let fake = fake_claude(&w, &[batch_answer(&[0.97]), batch_answer(&[0.3, 0.92, 0.1])]);
    let (code, out, err) = gopola_run(world_command(&w, &ollama.url, MODEL).env("GOPOLA_CLAUDE", &fake).env("GOPOLA_SEARCH", "words")
        .args(["ask", WALK_QUESTION, "--model", "claude"]));
    assert_eq!(code, 0, "{err}");
    assert!(out.starts_with("cccccccc:1  "), "{out}");
    assert_eq!(ollama.requests.load(std::sync::atomic::Ordering::SeqCst), sent, "ask searched by words only: no request to Ollama");
    // GOPOLA_ASK_MODEL does what --model does; --json names the setting.
    let fake = fake_claude(&w, &[batch_answer(&[0.97]), batch_answer(&[0.3, 0.92, 0.1])]);
    let (code, out, err) = gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_CLAUDE", &fake).env("GOPOLA_SEARCH", "words")
        .env("GOPOLA_ASK_MODEL", "claude").args(["ask", WALK_QUESTION, "--json"]));
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["model"].as_str(), Some("claude:haiku"), "{out}");
    // A top hit under 0.85 is not found after one call.
    let fake = fake_claude(&w, &[batch_answer(&[0.5])]);
    let (code, out, err) = ask(&fake, &["--model", "claude"]);
    assert_eq!((code, out.trim()), (0, "not found"), "{err}");
    assert_eq!(fake_calls(&fake), 1);
    // A model with no measured threshold is refused before anything runs, and --model local wins over the setting.
    let fake = fake_claude(&w, &[batch_answer(&[0.97])]);
    let (code, _, err) = ask(&fake, &["--model", "claude:claude-sonnet-5-5"]);
    assert_eq!(code, 1);
    assert!(err.contains("no not-found threshold is measured for claude:claude-sonnet-5-5") && err.contains("gopola eval ask --model claude:claude-sonnet-5-5"), "{err}");
    let (code, _, err) = gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_ASK_MODEL", "claude").args(["ask", WALK_QUESTION, "--model", "local"]));
    assert!(code == 1 && err.contains("gopola ask --setup"), "local mode asks for the reranker: {err}");
    assert_eq!(fake_calls(&fake), 0);
    fs::remove_dir_all(&w.base).unwrap();
}

/// `--setup` among question words is refused before anything downloads. The proxy variables point at a closed port, so
/// a run that did start the download would fail at once with exit 1, never fetch 639 MB.
#[cfg(target_os = "macos")]
#[test]
fn ask_refuses_setup_among_question_words() {
    let w = setup();
    let (code, out, err) = gopola_via_proxy(&w, NO_OLLAMA, MODEL, NO_OLLAMA, &["ask", "what", "does", "--setup", "do"]);
    assert_eq!((code, out.as_str()), (2, ""), "{err}");
    assert!(err.contains("`gopola ask <question>` or `gopola ask --setup`"), "{err}");
    let kept: Vec<_> = fs::read_dir(&w.base).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("qwen3")).collect();
    assert!(kept.is_empty(), "nothing was fetched: {kept:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// `--setup` when curl fails: the download's partial file is removed, nothing is installed, the exit is 1. The proxy
/// variables point at a closed port, so curl fails at once and nothing is fetched.
#[cfg(target_os = "macos")]
#[test]
fn ask_setup_removes_the_part_file_when_curl_fails() {
    let w = setup();
    let part = w.base.join(format!("{RERANKER_FILE}.part"));
    fs::write(&part, b"left by a stopped download").unwrap();
    let (code, out, err) = gopola_via_proxy(&w, NO_OLLAMA, MODEL, NO_OLLAMA, &["ask", "--setup"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("curl exited 7; nothing was installed"), "{err}");
    assert!(!part.exists() && !w.base.join(RERANKER_FILE).exists(), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A file of the pinned size with a valid GGUF header whose counts are huge: llama.cpp's loader must refuse it, not
/// abort. It is loaded only once `gopola ask --setup` has stamped it, and refused again when the file moves on.
#[cfg(target_os = "macos")]
#[test]
fn a_model_is_loaded_only_with_a_matching_stamp() {
    use std::io::Write;
    let w = setup();
    let model = w.base.join(RERANKER_FILE);
    let mut f = fs::File::create(&model).unwrap();
    f.write_all(b"GGUF").unwrap();
    f.write_all(&3u32.to_le_bytes()).unwrap();
    f.write_all(&(1u64 << 60).to_le_bytes()).unwrap();
    f.write_all(&(1u64 << 60).to_le_bytes()).unwrap();
    f.set_len(RERANKER_SIZE).unwrap();
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "which", "port"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("run `gopola ask --setup`") && !err.contains("could not load"), "no stamp: {err}");
    stamp_model(&model);
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "which", "port"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("could not load the reranker model"), "stamped: {err}");
    let later = fs::metadata(&model).unwrap().modified().unwrap() + std::time::Duration::from_secs(1);
    f.set_modified(later).unwrap();
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "which", "port"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("changed since") && !err.contains("could not load"), "moved mtime: {err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn ask_cites_the_turn_and_its_sentence() {
    let w = walk_server_world(WALK_REPLY);
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", WALK_QUESTION]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "cccccccc:1  Use port 8095 for the walk server.\n");
    let (_, json, _) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", WALK_QUESTION, "--json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!((v["found"].clone(), v["turn"].clone()), (true.into(), 1.into()), "{json}");
    assert_eq!(v["session"], "cccccccc-0000-0000-0000-000000000003", "{json}");
    assert!(v["score"].is_number(), "{json}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn ask_says_not_found_for_an_unrelated_question() {
    let w = walk_server_world(WALK_REPLY);
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "what colour is the sky on mars"]);
    assert_eq!((code, out.as_str()), (0, "not found\n"), "{err}");
    let (_, json, _) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", "what colour is the sky on mars", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["found"], false, "{json}");
    for key in ["ref", "session", "turn", "sentence"] {
        assert_eq!(v.get(key), Some(&serde_json::Value::Null), "{key} is null, not missing: {json}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// `ask` searches every project unless `--project` is given, from a folder that belongs to another project.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn ask_searches_all_projects_unless_one_is_given() {
    let w = walk_server_world(WALK_REPLY);
    let other = w.base.join("repos").join("other-app");
    fs::create_dir_all(&other).unwrap();
    git(&other, &["init", "-q"]);
    let ask = |args: &[&str]| {
        let out = bare_gopola()
            .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
            .current_dir(&other).args(args).output().unwrap();
        (out.status.code(), String::from_utf8_lossy(&out.stdout).to_string(), String::from_utf8_lossy(&out.stderr).to_string())
    };
    let (code, out, err) = ask(&["ask", WALK_QUESTION]);
    assert_eq!((code, out.as_str()), (Some(0), "cccccccc:1  Use port 8095 for the walk server.\n"), "{err}");
    let (code, out, err) = ask(&["ask", WALK_QUESTION, "--project", "other-app"]);
    assert_eq!((code, out.as_str()), (Some(0), "not found\n"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A reply with an escape sequence in it reaches the terminal as text, never as a control byte.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn ask_prints_an_escape_sequence_inert() {
    let w = walk_server_world("Use port \u{1b}[2J8095 for the walk server.");
    let out = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
        .current_dir(&w.repo).args(["ask", WALK_QUESTION]).output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(!out.stdout.contains(&0x1b), "{:?}", out.stdout);
    let text = String::from_utf8_lossy(&out.stdout);
    assert!(text.contains("\\u{1b}[2J"), "{text}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A sentence over one batch is not scored, and the turn still answers from its other sentences.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn a_sentence_over_the_batch_is_skipped() {
    let w = walk_server_world(&format!("{WALK_REPLY}\n{}", "word ".repeat(3000)));
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", WALK_QUESTION]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out, "cccccccc:1  Use port 8095 for the walk server.\n");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn a_question_over_the_batch_is_refused() {
    let w = walk_server_world(WALK_REPLY);
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", &"🦀".repeat(3000)]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("the question is too long to score"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn ask_answers_from_words_when_ollama_is_down() {
    let w = walk_server_world(WALK_REPLY);
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["ask", WALK_QUESTION]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains("# meaning search off"), "{err}");
    assert!(out.starts_with("cccccccc:1  "), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(not(target_os = "macos"))]
#[test]
fn ask_and_eval_say_they_need_macos() {
    let w = setup();
    for args in [&["ask", "which", "port"][..], &["ask", "--setup"], &["eval", "ask", "--dir", "/nonexistent"]] {
        let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, args);
        assert_eq!((code, out.as_str()), (1, ""), "{args:?}: {err}");
        assert_eq!(err, "gopola ask needs macOS (the reranker runs through Metal)\n", "{args:?}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_needs_a_dir() {
    let w = setup();
    for (args, want) in [(&["eval"][..], "eval needs `ask` or `friction`"), (&["eval", "nothing"], "eval needs `ask` or `friction`"),
                         (&["eval", "friction"], "eval friction needs --dir <eval folder>")] {
        let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, args);
        assert_eq!((code, out.as_str()), (1, ""), "{args:?}: {err}");
        assert!(err.contains(want), "{args:?}: {err}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// An invented eval folder: one `ask.jsonl` row per `(id, question, gold, expect)`, and an `ask-sentences.json` of `{}`.
/// Every row carries an `answer` string, as the real rows do.
#[cfg(target_os = "macos")]
fn eval_dir(w: &World, rows: &[(&str, &str, &[&str], &str)]) -> PathBuf {
    let dir = w.base.join("eval");
    fs::create_dir_all(&dir).unwrap();
    let lines: Vec<String> = rows.iter().map(|(id, q, gold, expect)| serde_json::json!({
        "id": id, "status": "new", "exact": q, "reworded": format!("{q} please"), "gold": gold,
        "gold_sessions": gold.iter().map(|g| g.split(':').next().unwrap()).collect::<Vec<_>>(),
        "expect": expect, "answer": "an invented answer", "until": "2026-11-16", "exclude": [],
    }).to_string()).collect();
    fs::write(dir.join("ask.jsonl"), lines.join("\n") + "\n").unwrap();
    fs::write(dir.join("ask-sentences.json"), "{}").unwrap();
    dir
}

/// The walk-server session, indexed but not embedded, and an eval folder of one question about it.
#[cfg(target_os = "macos")]
fn eval_world() -> (World, PathBuf) {
    let w = setup();
    write_session(&w, "cccccccc-0000-0000-0000-000000000003", "2026-10-11T10:00:00.000Z",
        &[("which port should the walk server use?", WALK_REPLY), ("what did we eat", "Pancakes.")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let dir = eval_dir(&w, &[("t01", WALK_QUESTION, &["cccccccc:1"], "answer")]);
    (w, dir)
}

#[cfg(target_os = "macos")]
#[test]
fn eval_ask_refuses_when_meaning_search_is_off() {
    let (w, dir) = eval_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["eval", "ask", "--dir", &dir.to_string_lossy()]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("meaning search is off (") && err.contains("the eval measures words and meaning together"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn eval_ask_refuses_words_only_search() {
    let (w, dir) = eval_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_SEARCH", "words")
        .args(["eval", "ask", "--dir"]).arg(&dir));
    assert_eq!(code, 1);
    assert!(err.contains("eval ask measures words and meaning together: unset GOPOLA_SEARCH"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn eval_ask_refuses_without_vectors() {
    let (w, dir) = eval_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = gopola_with(&w, &fake.url, MODEL, &["eval", "ask", "--dir", &dir.to_string_lossy()]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains(&format!("no turn has a vector for {MODEL}: run `gopola embed`")), "{err}");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), 0, "nothing was embedded, so Ollama is not asked");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn eval_ask_needs_a_dir() {
    let w = setup();
    let (code, out, err) = gopola_with(&w, NO_OLLAMA, MODEL, &["eval", "ask"]);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("eval ask needs --dir <eval folder>"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A stand-in `claude` that scores every item it is sent 0.5, whatever the count (`"id":` occurs once per item: an
/// item's text is a JSON string, where a quote is `\"`).
#[cfg(target_os = "macos")]
const SCORE_HALF: &str = r#"#!/bin/sh
printf '%s\n' "$@" > "$0.args"
n=$(grep -o '"id":' | wc -l | tr -d ' ')
awk -v n="$n" 'BEGIN { s = ""; t = ""; for (i = 1; i <= n; i++) { s = s (i > 1 ? "," : "") "{\\\"id\\\":" i ",\\\"score\\\":0.5}"; t = t (i > 1 ? "," : "") "{\"id\":" i ",\"score\":0.5}" } printf "{\"is_error\":false,\"result\":\"[%s]\",\"structured_output\":{\"scores\":[%s]},\"total_cost_usd\":0.01,\"modelUsage\":{\"claude-haiku-5-5\":{\"inputTokens\":10,\"outputTokens\":5}}}\n", s, t }'
"#;

#[cfg(target_os = "macos")]
#[test]
fn eval_ask_with_claude_needs_no_reranker_and_names_the_model_and_usage() {
    use std::os::unix::fs::PermissionsExt;
    let (w, dir) = eval_world();
    let fake = w.base.join("score-half.sh");
    fs::write(&fake, SCORE_HALF).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!w.base.join(RERANKER_FILE).exists(), "no reranker in this world");
    let ollama = FakeOllama::start(8, MODEL);
    assert_eq!(gopola_with(&w, &ollama.url, MODEL, &["embed"]).0, 0);
    let run = |extra: &[&str]| gopola_run(world_command(&w, &ollama.url, MODEL).env("GOPOLA_CLAUDE", &fake)
        .args(["eval", "ask", "--dir"]).arg(&dir).args(["--model", "claude"]).args(extra));
    let (code, out, err) = run(&[]);
    assert_eq!(code, 0, "{err}");
    assert!(out.lines().next().unwrap().contains("scored by claude:haiku (claude-haiku-5-5)"), "{out}");
    assert!(out.trim_end().lines().last().unwrap().starts_with("claude-haiku-5-5: "), "{out}");
    let args = fs::read_to_string(w.base.join("score-half.sh.args")).unwrap();
    assert!(args.contains("\n--json-schema\n{\"type\":\"object\"") && args.contains("\n--system-prompt\nStandard input holds a JSON object")
        && args.ends_with("\nScore the items on stdin.\n"), "{args}");
    let (code, json, err) = run(&["--json"]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(v["model"], "claude:haiku");
    assert!(v["usage"]["calls"].as_u64().unwrap() >= v["phrasings"].as_u64().unwrap(), "one hits call per phrasing at least: {v}");
    for text in [&out, &json] {
        assert!(!text.contains("8095") && !text.contains("Pancakes"), "{text}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn eval_ask_with_claude_counts_the_items_that_have_no_score() {
    use std::os::unix::fs::PermissionsExt;
    let (w, dir) = eval_world();
    // The hits are scored; every sentences call gets an answer that is not the scores.
    let fake = w.base.join("score-hits-only.sh");
    let scoring = SCORE_HALF.strip_prefix("#!/bin/sh\n").unwrap();
    fs::write(&fake, format!("#!/bin/sh\ncase \"$*\" in *\"each one sentence of the turn\"*) cat > /dev/null; \
        echo '{{\"is_error\":false,\"result\":\"no\",\"structured_output\":{{\"scores\":[]}}}}'; exit 0;; esac\n{scoring}")).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let ollama = FakeOllama::start(8, MODEL);
    assert_eq!(gopola_with(&w, &ollama.url, MODEL, &["embed"]).0, 0);
    let run = |extra: &[&str]| gopola_run(world_command(&w, &ollama.url, MODEL).env("GOPOLA_CLAUDE", &fake)
        .args(["eval", "ask", "--dir"]).arg(&dir).args(["--model", "claude"]).args(extra));
    let (code, json, err) = run(&["--json"]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let (hits, sentences) = (v["unscored"]["hits"].as_u64().unwrap(), v["unscored"]["sentences"].as_u64().unwrap());
    assert!(sentences > 0 && hits == 0, "{v}");
    let (code, out, err) = run(&[]);
    assert_eq!(code, 0, "{err}");
    let line = out.lines().find(|l| l.contains("had no score")).unwrap_or_else(|| panic!("{out}"));
    assert!(line.starts_with(&format!("{hits} hits and {sentences} sentences had no score")), "{line}");
    assert!(out.trim_end().lines().last().unwrap().starts_with("claude-haiku-5-5: "), "the usage line stays last: {out}");
    for text in [&out, &json] {
        assert!(!text.contains("8095") && !text.contains("Pancakes"), "{text}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(target_os = "macos")]
#[test]
fn eval_ask_with_claude_names_where_it_stopped_and_what_it_had_spent() {
    use std::os::unix::fs::PermissionsExt;
    let (w, dir) = eval_world();
    // The first call scores; every later one finds no login.
    let fake = w.base.join("score-then-fail.sh");
    let scoring = SCORE_HALF.strip_prefix("#!/bin/sh\n").unwrap();
    fs::write(&fake, format!("#!/bin/sh\nn=$(cat \"$0.n\" 2>/dev/null || echo 0); n=$((n+1)); echo $n > \"$0.n\"\n\
        if [ $n -gt 1 ]; then cat > /dev/null; echo '{NOT_LOGGED_IN}'; exit 1; fi\n{scoring}")).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let ollama = FakeOllama::start(8, MODEL);
    assert_eq!(gopola_with(&w, &ollama.url, MODEL, &["embed"]).0, 0);
    let (code, out, err) = gopola_run(world_command(&w, &ollama.url, MODEL).env("GOPOLA_CLAUDE", &fake)
        .args(["eval", "ask", "--dir"]).arg(&dir).args(["--model", "claude"]));
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("failed (exit status: 1): Not logged in · Please run /login"), "{err}");
    let stopped = err.lines().find(|l| l.starts_with("eval ask stopped at ")).unwrap_or_else(|| panic!("{err}"));
    assert!(stopped.contains(" exact; spent so far: claude-haiku-5-5: 1 call,"), "{stopped}");
    assert!(!stopped.contains("8095") && !stopped.contains("Pancakes"), "no turn text: {stopped}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The eval prints refs, ids and numbers, never a turn's words: the reply and the other turn's reply stay out of it.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn eval_ask_prints_no_turn_text() {
    let w = walk_server_world(WALK_REPLY);
    let dir = eval_dir(&w, &[("t01", WALK_QUESTION, &["cccccccc:1"], "answer"), ("x01", "what colour is the sky on mars", &[], "refusal")]);
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    let args = ["eval", "ask", "--dir", &dir.to_string_lossy()];
    let (code, out, err) = gopola_with(&w, &fake.url, MODEL, &args);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("threshold candidates: all phrasings") && out.contains("non-turn rule kept: "), "{out}");
    let (code, json, err) = gopola_with(&w, &fake.url, MODEL, &[args.as_slice(), &["--json"]].concat());
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!((v["phrasings"].clone(), v["questions"].clone()), (4.into(), 2.into()), "{json}");
    assert_eq!(v["non_turn"]["not_found"]["sets"]["all"]["invented_refs"], 0, "{json}");
    assert_eq!((v["model"].as_str(), v["usage"].is_null()), (Some("local"), true), "{json}");
    assert_eq!(v["rows"].as_array().unwrap().len(), 4, "{json}");
    for text in [&out, &json] {
        assert!(!text.contains("8095") && !text.contains("Pancakes"), "{text}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// A row's `exclude` drops the hits of those sessions before they are ranked: the same row cites a turn without it, and nothing with it.
#[cfg(target_os = "macos")]
#[test]
#[ignore = "needs the reranker: GOPOLA_TEST_RERANKER=<gguf> cargo test --release -- --ignored"]
fn eval_ask_leaves_out_the_excluded_sessions() {
    let w = walk_server_world(WALK_REPLY);
    let dir = eval_dir(&w, &[("t01", WALK_QUESTION, &["cccccccc:1"], "answer")]);
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = gopola_with(&w, &fake.url, MODEL, &["embed"]);
    assert_eq!(code, 0, "{err}");
    let tops = |w: &World| {
        let (code, json, err) = gopola_with(w, &fake.url, MODEL, &["eval", "ask", "--dir", &dir.to_string_lossy(), "--json"]);
        assert_eq!(code, 0, "{err}");
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        v["rows"].as_array().unwrap().iter().map(|r| r["top"].clone()).collect::<Vec<_>>()
    };
    assert!(tops(&w).iter().all(|t| t.is_string()), "without the exclude, every phrasing cites a turn");
    let rows = fs::read_to_string(dir.join("ask.jsonl")).unwrap();
    fs::write(dir.join("ask.jsonl"), rows.replace("\"exclude\":[]", "\"exclude\":[\"cccccccc\"]")).unwrap();
    assert!(tops(&w).iter().all(|t| t.is_null()), "with it, the only session is left out");
    fs::remove_dir_all(&w.base).unwrap();
}

const FA: &str = "aaaaaaaa-0000-0000-0000-000000000001";
const FB: &str = "bbbbbbbb-0000-0000-0000-000000000002";

/// Sessions `FA` (turns 1-3) and `FB` (turn 1), indexed.
fn friction_world() -> World {
    let w = setup();
    write_session(&w, FA, "2026-11-10T10:00:00.000Z", &[("first prompt", "r1"), ("second prompt", "r2"), ("third prompt", "r3")]);
    write_session(&w, FB, "2026-11-11T10:00:00.000Z", &[("only prompt", "r4")]);
    assert!(gopola(&w, &["index"]).0);
    w
}

/// `gopola friction <args>`. The labels commands never read the Mac's memory pressure; a sysctl that does not
/// exist means that no friction test could.
fn friction(w: &World, args: &[&str]) -> (i32, String, String) {
    let out = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA)
        .env("GOPOLA_SYSCTL", w.base.join("no-sysctl"))
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .current_dir(&w.repo).arg("friction").args(args).output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

/// Every label row: (session, turn, label, source, confirmed).
fn label_rows(w: &World) -> Vec<(String, i64, String, String, i64)> {
    let c = rusqlite_open(&w.db);
    let mut st = c.prepare("select session_id, n, label, source, confirmed from labels order by session_id, n").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))).unwrap().flatten().collect()
}

fn write_labels(w: &World, text: &str) -> String {
    let p = w.base.join("labels.json");
    fs::write(&p, text).unwrap();
    p.to_string_lossy().into()
}

#[test]
fn import_labels_stores_confirmed_rows() {
    let w = friction_world();
    let f = write_labels(&w, r#"{"aaaaaaaa:1":{"label":"correction","by":"x"},"bbbbbbbb:1":{"label":"not_friction"}}"#);
    let (code, out, err) = friction(&w, &["--import-labels", &f]);
    assert_eq!((code, out.trim()), (0, "imported 2 labels"), "{err}");
    assert_eq!(label_rows(&w), vec![
        (FA.into(), 1, "correction".into(), "import".into(), 1),
        (FB.into(), 1, "not_friction".into(), "import".into(), 1)]);
    let v: String = rusqlite_open(&w.db).query_row("select v from meta where k = 'schema_version'", [], |r| r.get(0)).unwrap();
    assert_eq!(v, "11");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn import_labels_refuses_the_whole_file_on_one_bad_row() {
    let w = friction_world();
    let f = write_labels(&w, "{\n  \"aaaaaaaa:1\": {\"label\": \"correction\"},\n  \"bbbbbbbb:1\": {\"label\": \"borderline\"},\n  \"aaaaaaaa:9\": {\"label\": \"correction\"}\n}\n");
    let (code, _, err) = friction(&w, &["--import-labels", &f]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("aaaaaaaa:9") && err.contains("line 4"), "{err}");
    assert_eq!(label_rows(&w), vec![], "the two good rows are not written either");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn import_labels_refuses_a_label_outside_the_list() {
    let w = friction_world();
    for (text, names) in [
        (r#"{"aaaaaaaa:1":{"label":"correction"},"bbbbbbbb:1":{"label":"angry"}}"#, "bbbbbbbb:1"),
        (r#"{"aaaaaaaa:1":{"label":"correction"},"bbbbbbbb:1":"correction"}"#, "bbbbbbbb:1"),
        (r#"{"aaaaaaaa:1":{"label":"correction"},"bbbbbbbb:1":{}}"#, "bbbbbbbb:1"),
        (r#"{"aaaaaaaa:1":{"label":"correction"},"zzzz":{"label":"correction"}}"#, "zzzz"),
        (r#"{"aaaaaaaa:1":{"label":"correction"},"zzzz:1":{"label":"correction"}}"#, "zzzz:1"),
        (r#"["aaaaaaaa:1"]"#, "JSON object"),
    ] {
        let (code, _, err) = friction(&w, &["--import-labels", &write_labels(&w, text)]);
        assert_eq!(code, 1, "{text}: {err}");
        assert!(err.contains(names), "{text}: {err}");
        assert_eq!(label_rows(&w), vec![], "{text}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn import_labels_refuses_malformed_json_and_an_oversized_file() {
    let w = friction_world();
    let (code, _, err) = friction(&w, &["--import-labels", &write_labels(&w, "{")]);
    assert_eq!(code, 1);
    assert!(err.contains("line 1"), "{err}");
    let big = format!("{{{}", " ".repeat(8 << 20));
    assert_eq!(big.len(), (8 << 20) + 1);
    let (code, _, err) = friction(&w, &["--import-labels", &write_labels(&w, &big)]);
    assert_eq!(code, 1);
    assert!(err.contains("is over 8388608 bytes"), "{err}");
    assert_eq!(label_rows(&w), vec![]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn label_pending_confirm_round_trip() {
    let w = friction_world();
    let (code, out, err) = friction(&w, &["--label", "aaaaaaaa:2", "borderline"]);
    assert_eq!(code, 0, "{err}{out}");
    let (_, out, _) = friction(&w, &["--pending"]);
    assert_eq!(out.trim(), "aaaaaaaa:2  borderline  second prompt");
    let (_, json, _) = friction(&w, &["--pending", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&json).unwrap();
    let first = &v["pending"][0];
    assert_eq!((first["session_id"].as_str(), first["n"].as_i64()), (Some(FA), Some(2)), "{json}");
    assert_eq!(label_rows(&w), vec![(FA.into(), 2, "borderline".into(), "retro".into(), 0)]);
    let (code, _, err) = friction(&w, &["--confirm", "aaaaaaaa:2", "correction"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(label_rows(&w), vec![(FA.into(), 2, "correction".into(), "retro".into(), 1)]);
    assert_eq!(friction(&w, &["--pending"]).1, "", "nothing is left to confirm");
    // Confirming with no label keeps the one that is there.
    friction(&w, &["--label", "aaaaaaaa:3", "borderline"]);
    assert_eq!(friction(&w, &["--confirm", "aaaaaaaa:3"]).0, 0);
    assert_eq!(label_rows(&w)[1], (FA.into(), 3, "borderline".into(), "retro".into(), 1));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn pending_lists_the_oldest_first() {
    let w = friction_world();
    let c = rusqlite_open(&w.db);
    for (s, ts) in [(FB, "2026-11-12T10:00:00Z"), (FA, "2026-11-13T10:00:00Z"), ("zzzz", "2026-11-11T10:00:00Z")] {
        c.execute("insert into labels (session_id, n, label, source, ts) values (?1, 1, 'borderline', 'retro', ?2)", [s, ts]).unwrap();
    }
    let (_, out, _) = friction(&w, &["--pending"]);
    let refs: Vec<&str> = out.lines().filter_map(|l| l.split("  ").next()).collect();
    assert_eq!(refs, vec!["zzzz:1", "bbbbbbbb:1", "aaaaaaaa:1"], "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn label_never_overwrites_a_confirmed_label() {
    let w = friction_world();
    let f = write_labels(&w, r#"{"aaaaaaaa:1":{"label":"correction"}}"#);
    assert_eq!(friction(&w, &["--import-labels", &f]).0, 0);
    let before = label_rows(&w);
    let (code, out, err) = friction(&w, &["--label", "aaaaaaaa:1", "not_friction"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.trim(), "kept the confirmed label correction for aaaaaaaa:1");
    assert_eq!(label_rows(&w), before);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn label_refuses_an_ambiguous_or_unknown_ref() {
    let w = friction_world();
    write_session(&w, "aaaaaaaa-0000-0000-0000-000000000003", "2026-11-12T10:00:00.000Z", &[("another prompt", "r")]);
    assert!(gopola(&w, &["index"]).0);
    let (code, _, err) = friction(&w, &["--label", "aaaaaaaa:1", "borderline"]);
    assert_eq!(code, 1);
    assert!(err.contains("2 sessions start with 'aaaaaaaa'; give more characters"), "{err}");
    for r in ["zzzz:1", &format!("{FA}:x"), &format!("{FA}:0"), &format!("{FA}:4"), "bbbb%:1", "bbbbbbb_:1", "bbbbbbbb", ":1", &format!("{}:1", "a".repeat(65))] {
        let (code, _, err) = friction(&w, &["--label", r, "borderline"]);
        assert_eq!(code, 1, "{r}: {err}");
        assert_eq!(label_rows(&w), vec![], "{r}");
    }
    let (code, _, err) = friction(&w, &["--label", &format!("{FA}:1"), "borderline"]);
    assert_eq!(code, 0, "the full id resolves: {err}");
    assert_eq!(label_rows(&w).len(), 1);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn label_refuses_a_label_outside_the_list() {
    let w = friction_world();
    let (code, _, err) = friction(&w, &["--label", "aaaaaaaa:1", "angry"]);
    assert_eq!(code, 1);
    assert!(err.contains("angry"), "{err}");
    assert_eq!(label_rows(&w), vec![]);
    assert_eq!(friction(&w, &["--label", "aaaaaaaa:1", "borderline"]).0, 0);
    let (code, _, err) = friction(&w, &["--confirm", "aaaaaaaa:1", "angry"]);
    assert_eq!(code, 1);
    assert!(err.contains("angry"), "{err}");
    assert_eq!(label_rows(&w), vec![(FA.into(), 1, "borderline".into(), "retro".into(), 0)], "the row is as it was");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn import_labels_refuses_two_keys_for_one_turn_with_different_labels() {
    let w = friction_world();
    // A prefix and the full id are two keys for one turn; the keys sort so that the full id comes first.
    let both = |a: &str, b: &str| format!("{{\n  \"{FA}:1\": {{\"label\": \"{a}\"}},\n  \"aaaaaaaa:1\": {{\"label\": \"{b}\"}},\n  \"bbbbbbbb:1\": {{\"label\": \"borderline\"}}\n}}\n");
    let (code, _, err) = friction(&w, &["--import-labels", &write_labels(&w, &both("correction", "borderline"))]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("\"aaaaaaaa:1\" on line 3") && err.contains(&format!("same turn as \"{FA}:1\"")), "{err}");
    assert_eq!(label_rows(&w), vec![], "no row of the file is written");
    // The same label under two keys says nothing twice: the turn is labelled once.
    let (code, out, err) = friction(&w, &["--import-labels", &write_labels(&w, &both("correction", "correction"))]);
    assert_eq!((code, out.trim()), (0, "imported 2 labels"), "{err}");
    assert_eq!(label_rows(&w).len(), 2, "{:?}", label_rows(&w));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn the_labels_commands_print_json() {
    let w = friction_world();
    let json = |args: &[&str]| {
        let (code, out, err) = friction(&w, args);
        assert_eq!(code, 0, "{err}");
        serde_json::from_str::<serde_json::Value>(&out).unwrap_or_else(|e| panic!("{args:?}: {e}: {out}"))
    };
    let f = write_labels(&w, r#"{"aaaaaaaa:1":{"label":"correction"},"bbbbbbbb:1":{"label":"not_friction"}}"#);
    assert_eq!(json(&["--import-labels", &f, "--json"]), serde_json::json!({"imported": 2}));
    assert_eq!(json(&["--label", "aaaaaaaa:2", "borderline", "--json"]),
        serde_json::json!({"ref": "aaaaaaaa:2", "session_id": FA, "n": 2, "label": "borderline", "confirmed": false}));
    assert_eq!(json(&["--confirm", "aaaaaaaa:2", "--json"]),
        serde_json::json!({"ref": "aaaaaaaa:2", "session_id": FA, "n": 2, "confirmed": true}));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn confirm_without_a_label_row_is_refused() {
    let w = friction_world();
    let (code, _, err) = friction(&w, &["--confirm", "bbbbbbbb:1"]);
    assert_eq!(code, 1);
    assert!(err.contains("no label for bbbbbbbb:1: record one with --label first"), "{err}");
    assert_eq!(label_rows(&w), vec![]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn index_full_keeps_scores_and_labels() {
    let w = friction_world();
    rusqlite_open(&w.db).execute(
        "insert into scores (session_id, n, model, hash, score, ts) values (?1, 1, 'd3:4b-nvfp4', 'h', 0.5, '2026-11-17T00:00:00Z')", [FA]).unwrap();
    assert_eq!(friction(&w, &["--import-labels", &write_labels(&w, r#"{"aaaaaaaa:1":{"label":"correction"}}"#)]).0, 0);
    assert!(gopola(&w, &["index", "--full"]).0);
    let c = rusqlite_open(&w.db);
    assert_eq!(c.query_row("select count(*) from scores where session_id = ?1", [FA], |r| r.get::<_, i64>(0)).unwrap(), 1);
    assert_eq!(label_rows(&w).len(), 1);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn pending_prints_control_characters_inert() {
    let w = setup();
    write_session(&w, FA, "2026-11-10T10:00:00.000Z", &[("\u{1b}[31mred\u{202e}", "r")]);
    assert!(gopola(&w, &["index"]).0);
    assert_eq!(friction(&w, &["--label", "aaaaaaaa:1", "borderline"]).0, 0);
    let (code, out, err) = friction(&w, &["--pending"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(r"\u{1b}[31mred\u{202e}"), "{out:?}");
    assert!(!out.contains('\u{1b}') && !out.contains('\u{202e}'), "{out:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn import_over_an_unconfirmed_label_confirms_it_with_the_files_label() {
    let w = friction_world();
    assert_eq!(friction(&w, &["--label", "aaaaaaaa:1", "borderline"]).0, 0);
    let f = write_labels(&w, r#"{"aaaaaaaa:1":{"label":"correction"}}"#);
    assert_eq!(friction(&w, &["--import-labels", &f]).0, 0);
    assert_eq!(label_rows(&w), vec![(FA.into(), 1, "correction".into(), "import".into(), 1)]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_ref_prefix_is_one_to_sixty_four_characters() {
    let w = setup();
    let id = "c".repeat(70);
    write_session(&w, &id, "2026-11-10T10:00:00.000Z", &[("only prompt", "r")]);
    assert!(gopola(&w, &["index"]).0);
    for r in [":1".to_string(), format!("{}:1", &id[..65])] {
        let (code, _, err) = friction(&w, &["--label", &r, "borderline"]);
        assert_eq!(code, 1, "{r}: {err}");
        assert_eq!(label_rows(&w), vec![], "{r}");
    }
    let (code, _, err) = friction(&w, &["--label", &format!("{}:1", &id[..64]), "borderline"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(label_rows(&w).len(), 1);
    fs::remove_dir_all(&w.base).unwrap();
}

// ---- the scoring run: d3, the classifier, the pressure guard, the list ----

const D3: &str = fake_ollama::DECISION_MODEL;

/// Scripts that stand in for the Mac's memory-pressure source (`GOPOLA_SYSCTL`): no friction test reads the real
/// one. `sysctl-1-then-4` prints 1 on its first two runs and 4 on every run after, counting in `sysctl-1-then-4.count`.
fn pressure_scripts(w: &World) {
    use std::os::unix::fs::PermissionsExt;
    let counting = "n=$(cat \"$0.count\" 2>/dev/null || echo 0); n=$((n+1)); echo $n > \"$0.count\"; if [ $n -le 2 ]; then echo 1; else echo 4; fi";
    for (name, body) in [("sysctl-1", "echo 1"), ("sysctl-4", "echo 4"), ("sysctl-garbage", "echo warm"), ("sysctl-1-then-4", counting)] {
        let p = w.base.join(name);
        fs::write(&p, format!("#!/bin/sh\n{body}\n")).unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// `gopola friction` against `url`, with the pressure script `sysctl` (a file name in `w.base`).
fn friction_cmd(w: &World, url: &str, sysctl: &str, args: &[&str]) -> Command {
    let mut c = bare_gopola();
    c.env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects)
        .env("GOPOLA_OLLAMA", url).env("GOPOLA_EMBED_MODEL", MODEL).env("GOPOLA_SYSCTL", w.base.join(sysctl))
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .current_dir(&w.repo).arg("friction").args(args);
    c
}

fn friction_at(w: &World, url: &str, sysctl: &str, args: &[&str]) -> (i32, String, String) {
    let out = friction_cmd(w, url, sysctl, args).output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

/// Session `FA`, indexed, with the pressure scripts. Its turns, eligible for scoring: 1 "add a search box", 2 a
/// correction, 5 "thanks", 7 a prompt of 1,999 characters, 8 one of 3,900 bytes. Not eligible: 3 a command tag,
/// 4 2,000 characters, 6 a continued-session note, 9 3,903 bytes (1,301 characters).
fn score_world() -> World {
    let w = setup();
    let turns = [
        "add a search box".to_string(), "that is wrong, I told you to run the tests".into(),
        "<command-name>/clear</command-name>".into(), "y".repeat(2000), "thanks".into(),
        "This session is being continued from a previous conversation.".into(), "x".repeat(1999),
        "€".repeat(1300), "€".repeat(1301),
    ];
    let pairs: Vec<(&str, &str)> = turns.iter().map(|t| (t.as_str(), "r")).collect();
    write_session(&w, FA, "2026-11-10T10:00:00.000Z", &pairs);
    pressure_scripts(&w);
    assert!(gopola(&w, &["index"]).0);
    w
}

/// Every friction outcome row, oldest first: (cmd, arg, hits).
fn outcome_rows(w: &World) -> Vec<(String, String, i64)> {
    let c = rusqlite_open(&w.db);
    let mut st = c.prepare("select cmd, arg, hits from usage where cmd like 'friction-%' order by rowid").unwrap();
    st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().flatten().collect()
}

/// d3's rows in `scores`: (turn, score, error).
fn score_rows(w: &World) -> Vec<(i64, Option<f64>, Option<String>)> {
    let c = rusqlite_open(&w.db);
    let mut st = c.prepare("select n, score, error from scores where model = ?1 order by n").unwrap();
    st.query_map([D3], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().flatten().collect()
}

fn calls(f: &FakeOllama) -> usize {
    f.systemone.lock().unwrap().len()
}

fn unloads(f: &FakeOllama) -> usize {
    f.unloads.load(std::sync::atomic::Ordering::SeqCst)
}

#[test]
fn session_scores_only_filtered_typed_prompts() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 0, "{err}");
    let mut states: Vec<String> = fake.systemone.lock().unwrap().iter().map(|b| b["state"].as_str().unwrap().to_string()).collect();
    states.sort();
    let mut want = vec!["add a search box".to_string(), "that is wrong, I told you to run the tests".into(), "thanks".into(), "x".repeat(1999), "€".repeat(1300)];
    want.sort();
    assert_eq!(states, want);
    // The request is the one that was measured: the model, the question, keep_alive and the window, whatever the prompt.
    let sent = fake.systemone.lock().unwrap()[0].clone();
    let mut measured = fixture("systemone-noul")["request"].clone();
    measured["state"] = sent["state"].clone();
    assert_eq!(sent, measured);
    assert_eq!(score_rows(&w).iter().map(|r| r.0).collect::<Vec<_>>(), vec![1, 2, 5, 7, 8]);
    assert_eq!(outcome_rows(&w), vec![("friction-scored".to_string(), format!("{FA}: 5 scored, 0 rejected by d3"), 5)], "a prefix that names one session is recorded as its whole id");
    assert!(out.lines().next().unwrap().contains("aaaaaaaa:2"), "{out}");
    assert!(out.ends_with("classifier: off (no confirmed labels of both kinds; d3 alone)\n"), "{out}");
    // The classifier's vectors for the same prompts: one batch, under the classification prefix and model key.
    assert_eq!(*fake.batches.lock().unwrap(), vec![5]);
    assert!(fake.bodies.lock().unwrap()[0]["input"][0].as_str().unwrap().starts_with("task: classification | query: "));
    let v: i64 = rusqlite_open(&w.db).query_row("select count(*) from vectors where model = ?1", [format!("{MODEL}+classification")], |r| r.get(0)).unwrap();
    assert_eq!(v, 5);
    // -n cuts the list.
    let (_, out, _) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa", "-n", "2"]);
    assert_eq!(out.lines().count(), 3, "two prompts and the classifier line: {out}");
    // A local run's listing names no Claude model and carries no usage.
    let v = listing(&w, &fake.url, &[]);
    assert_eq!((v["model"].as_str(), v["usage"].is_null(), v["prompts"][0]["claude"].is_null()), (Some("local"), true, true), "{v}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The answer the stand-in gives for a batch of `n` prompts, each scored `s[i]`.
fn batch_answer(s: &[f64]) -> String {
    let list: Vec<serde_json::Value> = s.iter().enumerate().map(|(i, s)| serde_json::json!({"id": i + 1, "score": s})).collect();
    claude_scored(serde_json::Value::from(list))
}

#[test]
fn friction_with_claude_sends_prompts_as_json_on_stdin() {
    let w = score_world();
    let fake = fake_claude(&w, &[batch_answer(&[0.1, 0.9, 0.05, 0.2, 0.3])]);
    let (code, out, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-4", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 0, "{err}");
    assert_eq!(fake_calls(&fake), 1, "five prompts are one call");
    let args = fake_args(&fake, 1);
    assert!(args.contains("--model\nhaiku\n--json-schema\n{\"type\":\"object\"") && args.contains("\n--system-prompt\nStandard input holds a JSON object")
        && args.ends_with("\nScore the items on stdin.\n"), "the scoring form: {args}");
    for words in ["Is the developer correcting the AI assistant", "Score 1 when: The developer corrects or pushes back on the assistant.",
                  "Score 0 when: A new request, an answer, an approval or a question, with no correction."] {
        assert!(args.contains(words), "d3's question, word for word: {args}");
    }
    assert!(!args.contains("that is wrong, I told you"), "no prompt on argv: {args}");
    let sent: serde_json::Value = serde_json::from_str(&fake_stdin(&fake, 1)).unwrap();
    assert_eq!(sent["items"][1], serde_json::json!({"id": 2, "text": "that is wrong, I told you to run the tests"}));
    assert_eq!(sent["items"].as_array().unwrap().len(), 5);
    // Memory pressure 4 stops a local run; nothing local loads here, so it does not apply.
    let rows: Vec<(i64, Option<f64>)> = rusqlite_open(&w.db).prepare("select n, score from scores where model = 'claude:haiku' order by n").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect();
    assert_eq!(rows, vec![(1, Some(0.1)), (2, Some(0.9)), (5, Some(0.05)), (7, Some(0.2)), (8, Some(0.3))]);
    assert_eq!(score_rows(&w), vec![], "no d3 score");
    assert_eq!(outcome_rows(&w), vec![("friction-scored".to_string(), format!("{FA}: 5 scored, 0 rejected by claude-haiku-5-5 in 1 calls"), 5)]);
    assert!(out.starts_with("0.90  claude:haiku  aaaaaaaa:2"), "{out}");
    assert!(out.ends_with("scored by claude:haiku alone (no classifier); this run: claude-haiku-5-5: 1 call, 1200 input tokens (9000 read from cache, 0 written), 40 output tokens, $0.0125 by the CLI's estimate\n"), "{out}");
    // Rescoring an unchanged session makes no call; GOPOLA_FRICTION_MODEL does what --model did.
    let (code, out, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa"]).env("GOPOLA_CLAUDE", &fake).env("GOPOLA_FRICTION_MODEL", "claude"));
    assert_eq!((code, fake_calls(&fake)), (0, 1), "{err}");
    assert!(out.ends_with("this run made no call\n"), "{out}");
    // --json names the model and the usage.
    let v = listing_with(&w, &fake, &["--model", "claude"]);
    assert_eq!((v["model"].as_str(), v["prompts"][0]["claude"].as_f64(), v["prompts"][0]["d3"].is_null()), (Some("claude:haiku"), Some(0.9), true), "{v}");
    assert_eq!(v["usage"]["calls"], 0, "this run made no call: {v}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The model sometimes puts a code fence around the text it answers in; the scores are read from `structured_output`,
/// where the CLI has already checked the shape, never from that text.
#[test]
fn friction_with_claude_reads_the_structured_scores_not_the_result_text() {
    let w = score_world();
    let mut v: serde_json::Value = serde_json::from_str(&batch_answer(&[0.1, 0.9, 0.05, 0.2, 0.3])).unwrap();
    v["result"] = "```json\n[{\"id\": 1, \"score\": 0.5}]\n```".into();
    let fake = fake_claude(&w, &[v.to_string()]);
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, fake_calls(&fake)), (0, 1), "{err}");
    let rows: Vec<(i64, Option<f64>)> = rusqlite_open(&w.db).prepare("select n, score from scores where model = 'claude:haiku' order by n").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect();
    assert_eq!(rows, vec![(1, Some(0.1)), (2, Some(0.9)), (5, Some(0.05)), (7, Some(0.2)), (8, Some(0.3))]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_malformed_batch_is_asked_again_one_prompt_at_a_time() {
    let w = score_world();
    let one = |s: f64| batch_answer(&[s]);
    let fake = fake_claude(&w, &[claude_json("I cannot help with that."), one(0.1), one(0.9), batch_answer(&[]), one(0.2), one(0.3)]);
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 0, "{err}");
    assert_eq!(fake_calls(&fake), 6, "the batch, then each of the five prompts");
    let rows: Vec<(i64, Option<f64>, Option<String>)> = rusqlite_open(&w.db).prepare("select n, score, error from scores where model = 'claude:haiku' order by n").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().flatten().collect();
    assert_eq!(rows[2], (5, None, Some("claude-haiku-5-5's answer: 0 scores for 1 items".to_string())), "{rows:?}");
    assert!(!rows.iter().any(|r| r.2.as_deref().is_some_and(|e| e.contains("cannot help"))), "the answer's text is never stored");
    assert_eq!(outcome_rows(&w)[0].1, format!("{FA}: 4 scored, 1 rejected by claude-haiku-5-5 in 6 calls"));
    // The refused prompt is not asked again while its text is the same.
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, fake_calls(&fake)), (0, 6), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_failed_call_in_the_one_at_a_time_retry_keeps_the_answers_already_paid_for() {
    let w = score_world();
    let one = |s: f64| batch_answer(&[s]);
    let logged_out = r#"{"type":"result","subtype":"success","is_error":true,"result":"Not logged in · Please run /login"}"#.to_string();
    let fake = fake_claude(&w, &[claude_json("I cannot help with that."), one(0.1), one(0.9), logged_out]);
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, fake_calls(&fake)), (1, 6), "{err}"); // the batch, four single calls (the last two fail) and the control call
    assert!(err.contains("Not logged in"), "{err}");
    let rows: Vec<(i64, Option<f64>)> = rusqlite_open(&w.db).prepare("select n, score from scores where model = 'claude:haiku' order by n").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect();
    assert_eq!(rows, vec![(1, Some(0.1)), (2, Some(0.9))], "the two answers that landed are kept");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_prompt_whose_answer_the_cli_gives_up_on_is_marked_not_a_failed_run_forever() {
    // A prompt that steers the model off the schema: the CLI gives up (`error_max_structured_output_retries`, is_error,
    // exit 1). Only that prompt may be lost; the rest of the session is scored and a later run does not ask again.
    use std::os::unix::fs::PermissionsExt;
    let w = score_world();
    let fake = w.base.join("poison-claude.sh");
    fs::write(&fake, concat!(
        "#!/bin/sh\nin=$(cat)\necho x >> \"$0.calls\"\n",
        "case \"$in\" in *\"that is wrong\"*) echo '{\"type\":\"result\",\"subtype\":\"error_max_structured_output_retries\",\"is_error\":true,\"total_cost_usd\":0.001}'; exit 1;; esac\n",
        "n=$(printf '%s' \"$in\" | grep -o '\"id\":' | wc -l | tr -d ' ')\nlist=''; i=1\n",
        "while [ \"$i\" -le \"$n\" ]; do list=\"$list${list:+,}{\\\"id\\\":$i,\\\"score\\\":0.5}\"; i=$((i+1)); done\n",
        "printf '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"\",\"structured_output\":{\"scores\":[%s]},\"modelUsage\":{\"claude-haiku-5-5\":{}}}\\n' \"$list\"\n",
    )).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let calls = || fs::read_to_string(w.base.join("poison-claude.sh.calls")).map_or(0, |s| s.lines().count());
    let (code, out, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 0, "one hostile prompt fails the whole run: {err}");
    // The calls that the CLI gave up on were paid for: the usage line counts every call that the stand-in saw.
    assert!(out.contains(&format!(": {} calls, ", calls())), "{out}");
    let rows: Vec<(i64, Option<f64>, Option<String>)> = rusqlite_open(&w.db).prepare("select n, score, error from scores where model = 'claude:haiku' order by n").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().flatten().collect();
    assert_eq!(rows.iter().filter(|r| r.1 == Some(0.5)).count(), 4, "{rows:?}");
    assert!(rows.iter().any(|r| r.0 == 2 && r.1.is_none() && r.2.is_some()), "{rows:?}");
    let before = calls();
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, calls()), (0, before), "the marked prompt is not asked again: {err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A stand-in `claude` that counts its calls and fails (exit 1, an `is_error` envelope with an `api_error` that gopola
/// does not name) on any call whose stdin holds `hostile`; every other call scores each item 0.5.
fn claude_failing_on(w: &World, hostile: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let fake = w.base.join("hostile-claude.sh");
    fs::write(&fake, format!(concat!(
        "#!/bin/sh\nin=$(cat)\necho x >> \"$0.calls\"\n",
        "case \"$in\" in *\"{hostile}\"*) echo '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"api_error\":\"some_other_failure\",\"result\":\"x\"}}'; exit 1;; esac\n",
        "n=$(printf '%s' \"$in\" | grep -o '\"id\":' | wc -l | tr -d ' ')\nlist=''; i=1\n",
        "while [ \"$i\" -le \"$n\" ]; do list=\"$list${{list:+,}}{{\\\"id\\\":$i,\\\"score\\\":0.5}}\"; i=$((i+1)); done\n",
        "printf '{{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"\",\"structured_output\":{{\"scores\":[%s]}},\"modelUsage\":{{\"claude-haiku-5-5\":{{}}}}}}\\n' \"$list\"\n",
    ), hostile = hostile)).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    fake
}

#[test]
fn a_prompt_that_makes_its_call_fail_is_marked_once_another_prompt_of_its_chunk_answers() {
    // The failure is not one that gopola names, so the prompt alone is lost: the batch and the hostile prompt's own call
    // fail, the other four are scored, the hostile one is marked, and a second run asks nothing. The hostile prompt is
    // the second of the chunk, then the first: its failure waits for an answer, and is marked when one comes.
    let calls_made = 6; // the batch, then each of the five prompts
    for hostile_n in [2, 1] {
        let w = score_world();
        if hostile_n == 1 {
            let c = rusqlite_open(&w.db);
            c.execute("update turns set prompt = 'that is wrong, again' where n = 1", []).unwrap();
            c.execute("update turns set prompt = 'a plain request' where n = 2", []).unwrap();
        }
        let fake = claude_failing_on(&w, "that is wrong");
        let calls = || fs::read_to_string(fake_file(&fake, ".calls")).map_or(0, |s| s.lines().count());
        let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
        assert_eq!((code, calls()), (0, calls_made), "hostile prompt {hostile_n}: {err}");
        let rows: Vec<(i64, Option<f64>, bool)> = rusqlite_open(&w.db).prepare("select n, score, error is not null from scores where model = 'claude:haiku' order by n").unwrap()
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().flatten().collect();
        let expected: Vec<(i64, Option<f64>, bool)> = [1, 2, 5, 7, 8].iter().map(|&n| if n == hostile_n { (n, None, true) } else { (n, Some(0.5), false) }).collect();
        assert_eq!(rows, expected);
        assert_eq!(outcome_rows(&w)[0].0, "friction-scored");
        let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
        assert_eq!((code, calls()), (0, calls_made), "the marked prompt is not asked again: {err}");
        fs::remove_dir_all(&w.base).unwrap();
    }
}

#[test]
fn sec_r4_a_hostile_prompt_alone_in_its_chunk_is_marked_not_failed_forever() {
    // Residual (2): the session's only eligible prompt is the hostile one, so its chunk is one prompt.
    let w = score_world();
    let c = rusqlite_open(&w.db);
    c.execute("update turns set prompt = 'that is wrong, again' where n = 1", []).unwrap();
    c.execute("update turns set prompt = '<not eligible>' where n in (2, 5, 7, 8)", []).unwrap();
    drop(c);
    let fake = claude_failing_on(&w, "that is wrong");
    let mut codes = Vec::new();
    for _ in 0..2 {
        codes.push(gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake)).0);
    }
    let marked: i64 = rusqlite_open(&w.db).query_row("select count(*) from scores where model = 'claude:haiku' and error is not null", [], |r| r.get(0)).unwrap();
    let calls = fs::read_to_string(fake_file(&fake, ".calls")).map_or(0, |s| s.lines().count());
    fs::remove_dir_all(&w.base).unwrap();
    assert_eq!((codes, marked), (vec![0, 0], 1), "a lone hostile prompt fails every run ({calls} calls)");
}

#[test]
fn sec_r4_two_hostile_prompts_first_in_their_chunk_are_marked_not_failed_forever() {
    // Residual (1): a prompt sent twice, as the first two of the chunk.
    let w = score_world();
    let c = rusqlite_open(&w.db);
    c.execute("update turns set prompt = 'that is wrong, again' where n = 1", []).unwrap();
    c.execute("update turns set prompt = 'that is wrong, again!' where n = 2", []).unwrap();
    drop(c);
    let fake = claude_failing_on(&w, "that is wrong");
    let mut codes = Vec::new();
    for _ in 0..2 {
        codes.push(gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake)).0);
    }
    let scored: i64 = rusqlite_open(&w.db).query_row("select count(*) from scores where model = 'claude:haiku' and score is not null", [], |r| r.get(0)).unwrap();
    fs::remove_dir_all(&w.base).unwrap();
    assert_eq!((codes, scored), (vec![0, 0], 3), "two hostile prompts at the start of a chunk fail every run");
}

#[test]
fn sec_r4_an_outage_that_starts_mid_chunk_marks_no_prompt() {
    // The batch call fails (a blip), the first single call answers, then the service is gone for the rest of the chunk.
    use std::os::unix::fs::PermissionsExt;
    let w = score_world();
    let fake = w.base.join("outage-claude.sh");
    fs::write(&fake, concat!("#!/bin/sh\ncat > /dev/null\necho x >> \"$0.calls\"\nc=$(wc -l < \"$0.calls\" | tr -d ' ')\n",
        "if [ \"$c\" = 2 ]; then printf '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"\",\"structured_output\":{\"scores\":[{\"id\":1,\"score\":0.5}]},\"modelUsage\":{\"claude-haiku-5-5\":{}}}\\n'; exit 0; fi\n",
        "echo '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"api_error\":\"server_error\",\"result\":\"x\"}'; exit 1\n")).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let _ = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    let marked: i64 = rusqlite_open(&w.db).query_row("select count(*) from scores where model = 'claude:haiku' and error is not null", [], |r| r.get(0)).unwrap();
    fs::remove_dir_all(&w.base).unwrap();
    assert_eq!(marked, 0, "an outage marked {marked} benign prompts, never to be asked again");
}

#[test]
fn a_failed_call_of_the_last_prompt_waits_for_the_control_call() {
    // Nothing answers after the last prompt, so only the control call can say whether the prompt or the service failed.
    use std::os::unix::fs::PermissionsExt;
    let w = score_world();
    rusqlite_open(&w.db).execute("update turns set prompt = 'that is wrong, again' where n = 8", []).unwrap();
    let fake = claude_failing_on(&w, "wrong, again");
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    let calls = fs::read_to_string(fake_file(&fake, ".calls")).map_or(0, |s| s.lines().count());
    let marked: Vec<i64> = rusqlite_open(&w.db).prepare("select n from scores where model = 'claude:haiku' and error is not null").unwrap()
        .query_map([], |r| r.get(0)).unwrap().flatten().collect();
    assert_eq!((code, calls, marked), (0, 7, vec![8]), "the control answers: the last prompt is marked ({err})");
    // The service fails after the fourth prompt: the control fails too, so the four answers are kept and nothing is marked.
    rusqlite_open(&w.db).execute("delete from scores", []).unwrap();
    let fake = w.base.join("last-claude.sh");
    fs::write(&fake, concat!("#!/bin/sh\ncat > /dev/null\necho x >> \"$0.calls\"\nc=$(wc -l < \"$0.calls\" | tr -d ' ')\n",
        "if [ \"$c\" -ge 2 ] && [ \"$c\" -le 5 ]; then printf '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"\",\"structured_output\":{\"scores\":[{\"id\":1,\"score\":0.5}]},\"modelUsage\":{\"claude-haiku-5-5\":{}}}\\n'; exit 0; fi\n",
        "echo '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"api_error\":\"server_error\",\"result\":\"x\"}'; exit 1\n")).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    let calls = fs::read_to_string(fake_file(&fake, ".calls")).map_or(0, |s| s.lines().count());
    let rows: Vec<(i64, bool)> = rusqlite_open(&w.db).prepare("select n, error is not null from scores where model = 'claude:haiku' order by n").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect();
    fs::remove_dir_all(&w.base).unwrap();
    assert_eq!((code, calls, rows), (1, 7, vec![(1, false), (2, false), (5, false), (7, false)]), "{err}");
}

#[test]
fn a_one_prompt_chunk_whose_call_fails_while_the_service_is_down_is_not_marked() {
    // The chunk's one call is its batch call: the control call is the second, and it fails too.
    let w = setup();
    write_session(&w, FA, "2026-11-10T10:00:00.000Z", &[("that is wrong", "r")]);
    pressure_scripts(&w);
    assert!(gopola(&w, &["index"]).0);
    let fake = claude_failing_on(&w, "");
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    let calls = fs::read_to_string(fake_file(&fake, ".calls")).map_or(0, |s| s.lines().count());
    let marked: i64 = rusqlite_open(&w.db).query_row("select count(*) from scores where model like 'claude:%'", [], |r| r.get(0)).unwrap();
    fs::remove_dir_all(&w.base).unwrap();
    assert_eq!((code, calls, marked), (1, 2, 0), "{err}");
}

#[test]
fn a_chunk_in_which_every_prompt_fails_makes_at_most_31_calls_and_marks_them_all() {
    // 20 hostile prompts, and a service that answers a control call: the batch, 20 single calls, and one control call for
    // each two failures. Each prompt is marked once the control answers, and a second run asks nothing.
    let w = setup();
    let turns: Vec<String> = (1..=20).map(|i| format!("that is wrong, again {i}")).collect();
    let pairs: Vec<(&str, &str)> = turns.iter().map(|t| (t.as_str(), "r")).collect();
    write_session(&w, FA, "2026-11-10T10:00:00.000Z", &pairs);
    pressure_scripts(&w);
    assert!(gopola(&w, &["index"]).0);
    let fake = claude_failing_on(&w, "that is wrong");
    let calls = || fs::read_to_string(fake_file(&fake, ".calls")).map_or(0, |s| s.lines().count());
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, calls()), (0, 31), "{err}");
    let marked: i64 = rusqlite_open(&w.db).query_row("select count(*) from scores where model = 'claude:haiku' and error is not null", [], |r| r.get(0)).unwrap();
    assert_eq!(marked, 20);
    // The control calls are the only calls that answered; their usage is counted, and no score is stored for them.
    assert_eq!(outcome_rows(&w)[0].1, format!("{FA}: 0 scored, 20 rejected by claude-haiku-5-5 in 10 calls"));
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, calls()), (0, 31), "marked prompts are not asked again: {err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_batch_call_two_single_calls_and_the_control_call_that_all_fail_stop_the_run_and_mark_nothing() {
    // No call after a failure answers: that is an outage or a lost login, not a hostile prompt, so no prompt is marked.
    let w = score_world();
    let fake = claude_failing_on(&w, "");
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 1, "{err}");
    assert_eq!(fs::read_to_string(fake_file(&fake, ".calls")).unwrap().lines().count(), 4, "the batch, two single calls and the control call");
    let marked: i64 = rusqlite_open(&w.db).query_row("select count(*) from scores where model like 'claude:%'", [], |r| r.get(0)).unwrap();
    assert_eq!(marked, 0);
    assert_eq!(outcome_rows(&w)[0].0, "friction-failed");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_failed_claude_call_stops_the_run_and_auto_still_exits_zero() {
    let w = score_world();
    let fake = w.base.join("fake-claude.sh");
    fs::write(&fake, format!("#!/bin/sh\ncat > /dev/null\necho '{NOT_LOGGED_IN}'\nexit 1\n")).unwrap();
    Command::new("chmod").arg("+x").arg(&fake).status().unwrap();
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 1);
    assert!(err.contains("friction failed: ") && err.contains("failed (exit status: 1): Not logged in · Please run /login"), "{err}");
    assert_eq!(outcome_rows(&w)[0].0, "friction-failed");
    // Logged out in JSON mode (claude 2.1.353): an `is_error` envelope with subtype "success". It is the call's failure, so no prompt is marked.
    fs::write(&fake, "#!/bin/sh\ncat > /dev/null\necho '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"result\":\"Not logged in · Please run /login\"}'\nexit 1\n").unwrap();
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 1);
    assert!(err.contains("failed (exit status: 1): Not logged in · Please run /login"), "{err}");
    let marked: i64 = rusqlite_open(&w.db).query_row("select count(*) from scores where model like 'claude:%'", [], |r| r.get(0)).unwrap();
    assert_eq!(marked, 0, "a lost login marks no prompt");
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--auto", "--model", "claude"]).stdin(std::process::Stdio::null()));
    assert_eq!(code, 0);
    assert!(err.contains("friction --auto reads GOPOLA_FRICTION_MODEL"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn auto_scores_with_claude_from_the_environment() {
    let w = score_world();
    let hook = |fake: &Path| {
        let mut c = friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--auto"]);
        c.env("GOPOLA_CLAUDE", fake).env("GOPOLA_FRICTION_MODEL", "claude").stdin(std::process::Stdio::piped());
        let mut child = c.spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), format!(r#"{{"session_id":"{FA}"}}"#).as_bytes()).unwrap();
        assert!(child.wait().unwrap().success(), "the hook exits 0");
    };
    hook(&fake_claude(&w, &[batch_answer(&[0.1, 0.9, 0.05, 0.2, 0.3])]));
    wait_for("the detached run", || outcome_rows(&w).iter().any(|r| r.0 == "friction-scored"));
    assert!(outcome_rows(&w).iter().any(|r| r.1.contains("rejected by claude-haiku-5-5")));
    // With no login, the detached run is a failed row that names why; the hook still exits 0.
    rusqlite_open(&w.db).execute("update turns set prompt = 'you guessed wrong' where n = 1", []).unwrap();
    let failing = w.base.join("no-login.sh");
    fs::write(&failing, format!("#!/bin/sh\ncat > /dev/null\necho '{NOT_LOGGED_IN}'\nexit 1\n")).unwrap();
    Command::new("chmod").arg("+x").arg(&failing).status().unwrap();
    hook(&failing);
    wait_for("the failed row", || outcome_rows(&w).iter().any(|r| r.0 == "friction-failed" && r.1.contains("Not logged in · Please run /login")));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn doctor_counts_unscored_prompts_under_the_chosen_model() {
    let w = score_world();
    ended_two_hours_ago(&w);
    let out = gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_SYSCTL", w.base.join("sysctl-1")).env("GOPOLA_FRICTION_MODEL", "claude").arg("doctor")).1;
    assert!(out.contains("(5 prompts in about 1 calls to claude:haiku)"), "{out}");
    // Prompts that the model has scored are scored; d3's scores, or none, would not say so.
    let fake = fake_claude(&w, &[batch_answer(&[0.1, 0.9, 0.05, 0.2, 0.3])]);
    assert_eq!(gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake)).0, 0);
    let out = gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_SYSCTL", w.base.join("sysctl-1")).env("GOPOLA_FRICTION_MODEL", "claude").arg("doctor")).1;
    assert!(out.contains("ok    friction: every ended session in 30 days scored"), "{out}");
    // A setting that does not parse is the models line's to report; the friction line counts as local, under d3.
    let out = gopola_run(world_command(&w, NO_OLLAMA, MODEL).env("GOPOLA_SYSCTL", w.base.join("sysctl-1")).env("GOPOLA_FRICTION_MODEL", "banana").arg("doctor")).1;
    assert!(out.contains("so 5 prompts take about 0.1 min)"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_single_prompt_whose_answer_is_malformed_is_marked_without_a_second_call() {
    let w = setup();
    write_session(&w, FA, "2026-11-10T10:00:00.000Z", &[("that is wrong", "r")]);
    pressure_scripts(&w);
    assert!(gopola(&w, &["index"]).0);
    let fake = fake_claude(&w, &[claude_json("not scores")]);
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, fake_calls(&fake)), (0, 1), "{err}");
    let row: (Option<f64>, Option<String>) = rusqlite_open(&w.db)
        .query_row("select score, error from scores where model = 'claude:haiku'", [], |r| Ok((r.get(0)?, r.get(1)?))).unwrap();
    assert_eq!(row, (None, Some("claude-haiku-5-5's answer: no `scores` list".to_string())));
    assert_eq!(outcome_rows(&w)[0].1, format!("{FA}: 0 scored, 1 rejected by claude-haiku-5-5 in 1 calls"));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_claude_catch_up_counts_each_scopes_calls_alone_and_pressure_does_not_stop_it() {
    let w = stalled_world(1);
    outcome_at(&w, "-2 hours", "friction-deferred", &format!("{}: memory pressure is critical (level 4)", sid(1)));
    let fake = fake_claude(&w, &[batch_answer(&[0.1, 0.9, 0.2]), batch_answer(&[0.8])]);
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-4", &["--session", FA, "--quiet", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, fake_calls(&fake)), (0, 2), "{err}");
    let scored: Vec<String> = outcome_rows(&w).into_iter().filter(|r| r.0 == "friction-scored").map(|r| r.1).collect();
    assert_eq!(scored, vec![format!("{FA}: 3 scored, 0 rejected by claude-haiku-5-5 in 1 calls"),
                            format!("{}: 1 scored, 0 rejected by claude-haiku-5-5 in 1 calls", sid(1))]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn scripted_sessions_are_not_scored() {
    let w = score_world();
    rusqlite_open(&w.db).execute("update sessions set scripted = 1", []).unwrap();
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(calls(&fake), 0);
    assert_eq!(outcome_rows(&w)[0].2, 0);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn rescoring_an_unchanged_session_calls_d3_zero_times() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--since", "2026-11-01", "--project", "all"]).0, 0);
    assert_eq!(calls(&fake), 5, "the second run, a window over the same session, scored nothing again");
    assert_eq!(fake.batches.lock().unwrap().len(), 1, "and embedded nothing again");
    let rows = outcome_rows(&w);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[1].0.as_str(), rows[1].2), ("friction-scored", 0));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_changed_prompt_is_scored_again() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    let hash = |n: i64| -> String {
        rusqlite_open(&w.db).query_row("select hash from scores where session_id = ?1 and n = ?2", rusqlite::params![FA, n], |r| r.get(0)).unwrap()
    };
    let before = (hash(1), hash(2));
    rusqlite_open(&w.db).execute("update turns set prompt = 'you guessed wrong' where n = 1", []).unwrap();
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    assert_eq!(calls(&fake), 6, "only the changed prompt went to d3 again");
    assert_ne!(hash(1), before.0);
    assert_eq!(hash(2), before.1);
    assert_eq!(score_rows(&w).len(), 5, "its row was replaced, not added to");
    assert_eq!(*fake.batches.lock().unwrap(), vec![5, 1], "and its classification vector was made again");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn pressure_four_defers_before_any_model_call() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-4", &["--session", "aaaaaaaa"]);
    assert_eq!((code, out.as_str()), (1, "classifier: off (no confirmed labels of both kinds; d3 alone)\n"), "{err}");
    assert!(err.contains("friction deferred: memory pressure is critical (level 4)"), "{err}");
    assert_eq!((calls(&fake), fake.requests.load(std::sync::atomic::Ordering::SeqCst)), (0, 0));
    assert_eq!(outcome_rows(&w), vec![("friction-deferred".to_string(), format!("{FA}: memory pressure is critical (level 4)"), 0)]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn pressure_four_mid_run_stops_unloads_and_keeps_scores() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1-then-4", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("friction deferred: memory pressure is critical (level 4)"), "{err}");
    assert_eq!(calls(&fake), 1, "one call, then the level read 4 before the next");
    assert_eq!(unloads(&fake), 1);
    assert_eq!(score_rows(&w).len(), 1, "what was scored is kept");
    assert_eq!(fake.requests.load(std::sync::atomic::Ordering::SeqCst), 0, "and nothing is embedded after the stop");
    let rows = outcome_rows(&w);
    assert_eq!((rows[0].0.as_str(), rows[0].2), ("friction-deferred", 1));
    // The level is read before the run's first call and before each d3 call: 1, 1, then the 4 that stopped it.
    assert_eq!(fs::read_to_string(w.base.join("sysctl-1-then-4.count")).unwrap().trim(), "3");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn pressure_four_before_any_call_sends_no_unload() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-4", &["--session", "aaaaaaaa"]).0, 1);
    assert_eq!(unloads(&fake), 0, "an unload would load d3 first");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn the_unloads_answer_never_changes_deferred() {
    let w = score_world();
    let fake = FakeOllama::start_rude(8, MODEL, Rude::UnloadFails);
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1-then-4", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("friction deferred: memory pressure is critical"), "{err}");
    assert_eq!(unloads(&fake), 1, "the unload was sent, and answered 500");
    assert_eq!(outcome_rows(&w)[0].0, "friction-deferred");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A listener that counts the connections made to it, and answers each: where a followed redirect would lead.
fn tripwire() -> (&'static str, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let location: &'static str = Box::leak(format!("http://{}/", listener.local_addr().unwrap()).into_boxed_str());
    let hits = std::sync::Arc::new(AtomicUsize::new(0));
    let seen = hits.clone();
    std::thread::spawn(move || for mut stream in listener.incoming().flatten() {
        seen.fetch_add(1, Ordering::SeqCst);
        let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
    });
    (location, hits)
}

/// A friction run (`sysctl` is its pressure script) against a fake that answers `POST route` with `status` and a
/// `Location` at a tripwire: its exit code, stderr and outcome kind, and the connections that the tripwire saw. A 307
/// alone would not prove that nothing follows: ureq refuses to re-send a POST body on a 307 even when told to follow,
/// and only follows a 302 (as a GET).
fn friction_redirected(route: &'static str, status: &'static str, sysctl: &str) -> (i32, String, String, usize) {
    let w = score_world();
    let (location, hits) = tripwire();
    let fake = FakeOllama::start_rude(8, MODEL, Rude::Redirect { route, status, location });
    let (code, _, err) = friction_at(&w, &fake.url, sysctl, &["--session", "aaaaaaaa"]);
    let kind = outcome_rows(&w)[0].0.clone();
    if sysctl == "sysctl-1-then-4" {
        assert_eq!(fs::read_to_string(w.base.join("sysctl-1-then-4.count")).unwrap().trim(), "3", "the run reached the unload: {err}");
    }
    fs::remove_dir_all(&w.base).unwrap();
    (code, err, kind, hits.load(std::sync::atomic::Ordering::SeqCst))
}

#[test]
fn friction_d3_call_follows_no_redirect() {
    for status in ["302 Found", "307 Temporary Redirect"] {
        let (code, err, kind, followed) = friction_redirected("/v1/systemone", status, "sysctl-1");
        assert_eq!(followed, 0, "{status}: a redirect was followed");
        assert_eq!((code, kind.as_str()), (1, "friction-failed"), "{status}: {err}");
        assert!(err.contains(&format!("status {}", &status[..3])), "{status}: {err}");
    }
}

#[test]
fn friction_unload_follows_no_redirect() {
    // The unload that follows a d3 call when the pressure turns critical.
    for status in ["302 Found", "307 Temporary Redirect"] {
        let (code, err, kind, followed) = friction_redirected("/api/generate", status, "sysctl-1-then-4");
        assert_eq!(followed, 0, "{status}: a redirect was followed");
        assert_eq!((code, kind.as_str()), (1, "friction-deferred"), "{status}: {err}");
    }
}

#[test]
fn friction_ignores_proxy_variables() {
    // gopola sends turn text to GOPOLA_OLLAMA only. With every proxy variable at a closed port, a run that honoured them
    // could not reach the fake: the d3 calls and the classification embed, or the d3 call and the unload.
    for (sysctl, d3_calls, embeds, unload_calls) in [("sysctl-1", 5, 1, 0), ("sysctl-1-then-4", 1, 0, 1)] {
        let w = score_world();
        let fake = FakeOllama::start(8, MODEL);
        let mut cmd = friction_cmd(&w, &fake.url, sysctl, &["--session", "aaaaaaaa"]);
        set_proxy(&mut cmd, NO_OLLAMA);
        let (code, _, err) = gopola_run(&mut cmd);
        assert_eq!(code, i32::from(unload_calls == 1), "{sysctl}: {err}");
        assert_eq!((calls(&fake), fake.requests.load(std::sync::atomic::Ordering::SeqCst), unloads(&fake)), (d3_calls, embeds, unload_calls), "{sysctl}: {err}");
        fs::remove_dir_all(&w.base).unwrap();
    }
}

#[test]
fn unreadable_pressure_defers() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    for script in ["sysctl-garbage", "no-such-script"] {
        let (code, _, err) = friction_at(&w, &fake.url, script, &["--session", "aaaaaaaa"]);
        assert_eq!(code, 1, "{script}: {err}");
        assert!(err.contains("friction deferred: memory pressure unreadable"), "{script}: {err}");
    }
    assert_eq!(calls(&fake), 0);
    let rows = outcome_rows(&w);
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec!["friction-deferred", "friction-deferred"]);
    assert_eq!(rows[0].1, format!("{FA}: memory pressure unreadable"));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn d3_not_pulled_is_a_failed_run_that_names_the_pull() {
    let w = score_world();
    let fake = FakeOllama::start_rude(8, MODEL, Rude::NoDecisionModel);
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("ollama pull d3:4b-nvfp4"), "{err}");
    let rows = outcome_rows(&w);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].0, "friction-failed");
    assert!(rows[0].1.contains("ollama pull d3:4b-nvfp4"), "{rows:?}");
    assert_eq!(score_rows(&w), vec![], "a run-level error marks nothing");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_rejected_prompt_is_marked_and_the_run_goes_on() {
    let w = score_world();
    let fake = FakeOllama::start_rude(8, MODEL, Rude::RejectState("add a search"));
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(calls(&fake), 5, "the refused prompt did not stop the run");
    let rows = score_rows(&w);
    assert_eq!(rows.iter().filter(|r| r.1.is_some() && r.2.is_none()).count(), 4);
    let marked: Vec<_> = rows.iter().filter(|r| r.1.is_none()).collect();
    assert_eq!(marked.len(), 1);
    assert_eq!(marked[0].0, 1);
    assert!(marked[0].2.as_deref().unwrap().contains("status 400: rejected"), "{marked:?}");
    assert_eq!(outcome_rows(&w)[0].1, format!("{FA}: 4 scored, 1 rejected by d3"));
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    assert_eq!(calls(&fake), 5, "a marked prompt is not asked again until its text changes");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_server_error_stops_the_run_without_markers() {
    let w = score_world();
    let fake = FakeOllama::start_rude(8, MODEL, Rude::Status500);
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("friction failed: ollama answered unexpectedly"), "{err}");
    assert_eq!(calls(&fake), 1, "the first 500 ended the run");
    assert_eq!(score_rows(&w), vec![]);
    let rows = outcome_rows(&w);
    assert_eq!((rows.len(), rows[0].0.as_str()), (1, "friction-failed"));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_second_run_while_one_holds_the_lock_defers() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let lock = fs::OpenOptions::new().create(true).write(true).truncate(false).open(format!("{}.friction.lock", w.db.display())).unwrap();
    lock.try_lock().unwrap();
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("friction deferred: another friction run is in progress"), "{err}");
    assert_eq!(calls(&fake), 0);
    assert_eq!(outcome_rows(&w), vec![("friction-deferred".to_string(), format!("{FA}: another friction run is in progress"), 0)]);
    drop(lock);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    assert_eq!(calls(&fake), 5);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn an_unknown_session_still_writes_an_outcome_row() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "ffffffff"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("friction failed: no such session"), "{err}");
    assert_eq!(outcome_rows(&w), vec![("friction-failed".to_string(), "ffffffff: no such session".to_string(), 0)]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_prefix_that_names_two_sessions_is_refused() {
    let w = score_world();
    write_session(&w, "aaaaaaaa-0000-0000-0000-000000000003", "2026-11-10T10:00:00.000Z", &[("another", "r")]);
    assert!(gopola(&w, &["index"]).0);
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 1, "{err}");
    assert!(err.contains("2 sessions start with 'aaaaaaaa'"), "{err}");
    // A % or _ in the prefix is text, not a wildcard.
    let (_, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "a%"]);
    assert!(err.contains("no such session"), "{err}");
    assert_eq!(calls(&fake), 0);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_run_updates_only_its_own_outcome_row() {
    let w = score_world();
    rusqlite_open(&w.db).execute(
        "insert into usage (ts, cmd, arg, hits) values ('2026-11-17T00:00:00Z', 'friction-failed', ?1, 0)", [format!("{FA}: did not finish")]).unwrap();
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    let rows = outcome_rows(&w);
    assert_eq!(rows[0], ("friction-failed".to_string(), format!("{FA}: did not finish"), 0), "a killed run's row is left as it was");
    assert_eq!((rows.len(), rows[1].0.as_str(), rows[1].2), (2, "friction-scored", 5));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_killed_run_leaves_a_did_not_finish_row() {
    let w = score_world();
    let fake = FakeOllama::start_rude(8, MODEL, Rude::DelayMs(30_000));
    let mut child = friction_cmd(&w, &fake.url, "sysctl-1", &["--session", FA]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().unwrap();
    let start = std::time::Instant::now();
    while outcome_rows(&w).is_empty() && start.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    while calls(&fake) == 0 && start.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    child.kill().unwrap();
    child.wait().unwrap();
    assert_eq!(outcome_rows(&w), vec![("friction-failed".to_string(), format!("{FA}: did not finish"), 0)]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_window_scores_by_date_and_project() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--since", "2026-11-11"]);
    assert_eq!(code, 0, "{err}");
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &["--since", "2026-11-01", "--project", "no-such-project"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(calls(&fake), 0, "after the window, and in another project");
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-1", &["--since", "2026-11-01"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(calls(&fake), 5);
    assert!(out.lines().next().unwrap().contains("demo-app"), "{out}");
    let args: Vec<String> = outcome_rows(&w).into_iter().map(|r| r.1).collect();
    assert_eq!(args[0], "since 2026-11-11 demo-app: 0 scored, 0 rejected by d3");
    assert!(args[2].starts_with("since 2026-11-01 demo-app: 5 scored"), "{args:?}");
    let (code, _, err) = friction_at(&w, &fake.url, "sysctl-1", &[]);
    assert_eq!(code, 1);
    assert!(err.contains("friction needs --session <prefix> or --since <date>"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_window_lists_only_prompts_inside_it_from_a_session_that_crosses_its_start() {
    let w = setup();
    pressure_scripts(&w);
    let cwd = w.repo.to_string_lossy().to_string();
    let lines = [prompt("2026-11-01T10:00:00.000Z", "wrong, early on", &cwd), reply("2026-11-01T10:00:05.000Z", "r", None),
        prompt("2026-11-12T10:00:00.000Z", "wrong again, late", &cwd), reply("2026-11-12T10:00:05.000Z", "r", None)];
    fs::write(transcript_dir(&w).join(format!("{FA}.jsonl")), lines.join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index"]).0);
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-1", &["--since", "2026-11-10"]);
    assert_eq!(code, 0, "{err}");
    assert_eq!(calls(&fake), 2, "the session is scored whole");
    let listed: Vec<&str> = out.lines().filter(|l| !l.starts_with("classifier:")).collect();
    assert_eq!(listed.len(), 1, "{out}");
    assert!(listed[0].contains("aaaaaaaa:2"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// Confirmed labels for `FA`'s turns, by import: `(ref, label)`.
fn confirm_labels(w: &World, labels: &[(&str, &str)]) {
    let body: serde_json::Map<String, serde_json::Value> = labels.iter().map(|(r, l)| (r.to_string(), serde_json::json!({"label": l}))).collect();
    assert_eq!(friction(w, &["--import-labels", &write_labels(w, &serde_json::Value::Object(body).to_string())]).0, 0);
}

fn listing(w: &World, url: &str, args: &[&str]) -> serde_json::Value {
    let mut a = vec!["--session", "aaaaaaaa", "--json"];
    a.extend_from_slice(args);
    let (code, out, err) = friction_at(w, url, "sysctl-1", &a);
    assert_eq!(code, 0, "{err}");
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"))
}

/// `listing` for a run that scores through the stand-in `fake` and reaches no Ollama.
fn listing_with(w: &World, fake: &Path, args: &[&str]) -> serde_json::Value {
    let mut a = vec!["--session", "aaaaaaaa", "--json"];
    a.extend_from_slice(args);
    let (code, out, err) = gopola_run(friction_cmd(w, NO_OLLAMA, "sysctl-1", &a).env("GOPOLA_CLAUDE", fake));
    assert_eq!(code, 0, "{err}");
    serde_json::from_str(&out).unwrap_or_else(|e| panic!("{e}: {out}"))
}

#[test]
fn classifier_joins_once_both_labels_are_confirmed() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let v = listing(&w, &fake.url, &[]);
    assert_eq!((v["outcome"].as_str(), v["scored"].as_u64(), v["classifier_labels"].as_u64()), (Some("scored"), Some(5), Some(0)));
    assert!(v["prompts"].as_array().unwrap().iter().all(|p| p["classifier"].is_null()));
    confirm_labels(&w, &[("aaaaaaaa:2", "correction"), ("aaaaaaaa:1", "not_friction")]);
    let v = listing(&w, &fake.url, &[]);
    assert_eq!(v["classifier_labels"], 2);
    let clf = |n: i64| v["prompts"].as_array().unwrap().iter().find(|p| p["n"] == n).unwrap()["classifier"].as_f64().unwrap();
    assert!(clf(2) > 0.5 && clf(1) < 0.5, "trained on a correction (turn 2) and a not_friction (turn 1): {} {}", clf(2), clf(1));
    let (_, out, _) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert!(out.ends_with("classifier: trained on 2 confirmed labels\n"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn only_a_correction_is_a_positive_and_a_missing_class_keeps_the_classifier_off() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    // borderline is a negative, so these labels are all negatives
    confirm_labels(&w, &[("aaaaaaaa:2", "borderline"), ("aaaaaaaa:1", "not_friction")]);
    assert_eq!(listing(&w, &fake.url, &[])["classifier_labels"], 0);
    // and two corrections are all positives
    confirm_labels(&w, &[("aaaaaaaa:2", "correction"), ("aaaaaaaa:1", "correction")]);
    assert_eq!(listing(&w, &fake.url, &[])["classifier_labels"], 0);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn unconfirmed_retro_labels_do_not_train() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction(&w, &["--label", "aaaaaaaa:2", "correction"]).0, 0);
    assert_eq!(friction(&w, &["--label", "aaaaaaaa:1", "not_friction"]).0, 0);
    let (_, out, _) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert!(out.ends_with("classifier: off (no confirmed labels of both kinds; d3 alone)\n"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_label_shows_on_its_line_as_confirmed_or_not() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    confirm_labels(&w, &[("aaaaaaaa:2", "correction")]);
    assert_eq!(friction(&w, &["--label", "aaaaaaaa:1", "borderline"]).0, 0);
    let (_, out, _) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    let line = |r: &str| out.lines().find(|l| l.contains(r)).unwrap().to_string();
    assert!(line("aaaaaaaa:2").ends_with("[correction ✓]"), "{out}");
    assert!(line("aaaaaaaa:1").ends_with("[borderline ?]"), "{out}");
    assert!(!line("aaaaaaaa:5").contains('['), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_prompts_rank_is_over_every_scored_prompt_not_the_window() {
    let w = score_world();
    write_session(&w, FB, "2026-11-11T10:00:00.000Z", &[("add a dark mode toggle", "r")]);
    assert!(gopola(&w, &["index"]).0);
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "bbbbbbbb", "--json"]);
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    let rank = v["prompts"][0]["rank"].as_f64().unwrap();
    // six scored prompts, five of them at d3 0.1 (positions 0 to 4, mean 2): rank 2/6. Over its own window alone it would be 0.
    assert!((rank - 2.0 / 6.0).abs() < 1e-9, "{rank}");
    assert_eq!(v["prompts"].as_array().unwrap().len(), 1);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn listing_prints_prompt_text_inert() {
    let w = setup();
    write_session(&w, FA, "2026-11-10T10:00:00.000Z", &[("\u{1b}[31mwrong\u{202e} again", "r")]);
    pressure_scripts(&w);
    assert!(gopola(&w, &["index"]).0);
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains(r"\u{1b}[31mwrong\u{202e} again"), "{out:?}");
    assert!(!out.contains('\u{1b}') && !out.contains('\u{202e}'), "{out:?}");
    let v = listing(&w, &fake.url, &[]);
    assert_eq!(v["prompts"][0]["prompt"], "\u{1b}[31mwrong\u{202e} again");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn json_output_writes_hidden_characters_as_escapes() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let lib = w.repo.join("src/lib.rs").to_string_lossy().to_string();
    let text = "look\u{7f}\u{9b}\u{202e}\u{200b}\u{e0041} here";
    write_session(&w, "15040000-0000-4000-8000-000000000001", "2026-09-03T10:00:00.000Z", &[(text, "r")]);
    fs::write(transcript_dir(&w).join("15040000-0000-4000-8000-000000000002.jsonl"), [
        prompt("2026-09-04T10:00:00.000Z", text, &cwd), reply("2026-09-04T10:00:10.000Z", "Wired.", Some(&lib))].join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index", "--quiet"]).0);
    let escaped = ["007f", "009b", "202e", "200b", "db40", "dc41"].map(|h| format!("\\u{h}")).concat();
    for args in [&["show", "15040000-0000-4000-8000-000000000001", "--json"][..], &["search", "look", "--json"], &["recent", "--json"], &["file", lib.as_str(), "--json"]] {
        let (ok, out, err) = gopola(&w, args);
        assert!(ok, "{args:?}: {err}");
        assert!(!out.contains(['\u{7f}', '\u{9b}', '\u{202e}', '\u{200b}', '\u{e0041}']), "{args:?}: {out:?}");
        assert!(out.contains(&escaped), "{args:?}: {out}");
        serde_json::from_str::<serde_json::Value>(&out).unwrap();
    }
    let (_, out, _) = gopola(&w, &["show", "15040000-0000-4000-8000-000000000001", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["turns"][0]["prompt"], text, "the value is unchanged");
    fs::remove_dir_all(&w.base).unwrap();
}

const HIDDEN: [char; 7] = ['\u{1b}', '\u{9b}', '\u{202e}', '\u{200b}', '\u{e0041}', '\u{e0100}', '\u{3164}'];

#[test]
fn stored_text_prints_inert_in_show_search_recent_and_commands() {
    let w = setup();
    let cwd = w.repo.to_string_lossy().to_string();
    let id = "1e570000-0000-4000-8000-000000000001";
    fs::write(transcript_dir(&w).join(format!("{id}.jsonl")), [
        prompt("2026-09-03T10:00:00.000Z", "look \u{1b}[2J here\u{200b}\u{e0041}\u{e0100}", &cwd),
        reply_running("2026-09-03T10:00:10.000Z", "done \u{202e}x\u{3164}", &[("Bash", serde_json::json!({"command": "echo \u{1b}[31m look"}))]),
        bash_result("2026-09-03T10:00:11.000Z", "t0", "\u{9b}red\tcolumn", false, serde_json::json!({"stdout": "\u{9b}red\tcolumn", "stderr": "", "interrupted": false})),
    ].join("\n") + "\n").unwrap();
    assert!(gopola(&w, &["index", "--quiet"]).0);
    for args in [&["show", "1e57", "--turn", "1"][..], &["show", "1e57"], &["search", "look"], &["recent"], &["commands", "1e57"]] {
        let (ok, out, err) = gopola(&w, args);
        assert!(ok, "{args:?}: {err}");
        assert!(!out.contains(HIDDEN), "{args:?}: {out:?}");
        assert!(out.contains(r"\u{1b}[2J") || out.contains(r"\u{1b}[31m"), "{args:?}: {out:?}");
    }
    let (_, out, _) = gopola(&w, &["show", "1e57", "--turn", "1"]);
    assert!(out.contains(r"here\u{200b}\u{e0041}\u{e0100}") && out.contains(r"done \u{202e}x\u{3164}"), "{out:?}");
    let (_, out, _) = gopola(&w, &["commands", "1e57"]);
    assert!(out.contains("\\u{9b}red\tcolumn"), "a tab stays a tab: {out:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A session id comes from a file name and a time from the transcript: friction's list prints both inert.
#[test]
fn listing_prints_its_ref_and_time_inert() {
    let w = setup();
    let id = "aa\u{1b}[2J-0000-0000-0000-000000000001";
    write_session(&w, id, "2026-11-1\u{202e}T10:00:00.000Z", &[("that is wrong again", "r")]);
    pressure_scripts(&w);
    assert!(gopola(&w, &["index"]).0);
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-1", &["--since", "2026-11-01", "--project", "all"]);
    assert_eq!(code, 0, "{err}");
    assert!(!out.contains(HIDDEN) && out.contains(r"aa\u{1b}[2J") && out.contains(r"2026-11-1\u{202e}"), "{out:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// `--label` and `--confirm` print the stored session id (a file name) that the typed prefix resolved to.
#[test]
fn label_pending_and_confirm_print_a_stored_session_id_inert() {
    let w = setup();
    let id = "aa\u{1b}[2J-0000-0000-0000-000000000001";
    write_session(&w, id, "2026-11-10T10:00:00.000Z", &[("that is wrong again", "r")]);
    assert!(gopola(&w, &["index", "--quiet"]).0);
    for (args, word) in [(&["--label", "aa:1", "borderline"][..], "labelled"), (&["--pending"], "borderline"), (&["--confirm", "aa:1"], "confirmed"),
        (&["--label", "aa:1", "correction"], "kept the confirmed label borderline")] {
        let (ok, out, err) = gopola(&w, &[&["friction"][..], args].concat());
        assert!(ok, "{args:?}: {err}");
        assert!(out.contains(word) && out.contains(r"aa\u{1b}[2J") && !out.contains(HIDDEN), "{args:?}: {out:?}");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

/// With --json the search note goes to stderr; it can hold a model name from the environment or a server's words.
#[test]
fn search_json_note_on_stderr_is_inert() {
    let w = two_topic_world();
    gopola(&w, &["index", "--quiet"]);
    let (code, _, err) = gopola_with(&w, NO_OLLAMA, "m\u{1b}[2J", &["search", "safari", "--meaning", "--json"]);
    assert_eq!(code, 0, "{err}");
    assert!(err.contains(r"m\u{1b}[2J") && !err.contains('\u{1b}'), "{err:?}");
}

#[test]
fn quiet_prints_nothing_and_exits_zero() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-4", &["--session", "aaaaaaaa", "--quiet"]);
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert_eq!(outcome_rows(&w)[0].0, "friction-deferred");
    let (code, out, err) = friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa", "--quiet"]);
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    assert_eq!(calls(&fake), 5, "--quiet still scores");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(not(target_os = "macos"))]
#[test]
fn without_a_pressure_source_the_run_is_skipped() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let mut c = friction_cmd(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    let out = c.env_remove("GOPOLA_SYSCTL").output().unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(calls(&fake), 0);
    assert_eq!(outcome_rows(&w), vec![("friction-skipped".to_string(), format!("{FA}: friction scoring runs on macOS only"), 0)]);
    fs::remove_dir_all(&w.base).unwrap();
}

/// Claude mode loads nothing local, so it reads no memory and runs where there is no pressure source (off macOS, with
/// no `GOPOLA_SYSCTL`). On a Mac the source always exists, so there this shows that the run reads none: the memory
/// program is a dead end.
#[test]
fn a_run_with_claude_scores_with_no_pressure_source() {
    let w = score_world();
    let fake = fake_claude(&w, &[batch_answer(&[0.1, 0.9, 0.05, 0.2, 0.3])]);
    let mut c = friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]);
    c.env_remove("GOPOLA_SYSCTL").env("GOPOLA_CLAUDE", &fake);
    let (code, _, err) = run_out(c);
    assert_eq!((code, fake_calls(&fake)), (0, 1), "{err}");
    assert_eq!(outcome_rows(&w).iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["friction-scored"]);
    fs::remove_dir_all(&w.base).unwrap();
}

// ---- the SessionEnd hook's detached run, its catch-up, and doctor's friction line ----

/// `gopola friction --auto` with `stdin` as the hook's JSON, as its own process group's leader (so that a test can
/// ask whether the detached run left that group). The run that it starts is not waited for: a test polls the database.
/// The exit code, stdout and stderr, and the process id.
fn friction_auto(w: &World, url: &str, sysctl: &str, stdin: &str) -> (i32, String, String, u32) {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::Stdio;
    let mut child = friction_cmd(w, url, sysctl, &["--auto"]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped())
        .process_group(0).spawn().unwrap();
    let pid = child.id();
    child.stdin.take().unwrap().write_all(stdin.as_bytes()).unwrap();
    // Waits for the pipes to close: a detached run that kept them would hold this call until it ended.
    let out = child.wait_with_output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into(), pid)
}

/// Polls for up to 20 s: the detached run takes a few seconds, and more under load.
fn wait_for(what: &str, ready: impl Fn() -> bool) {
    let start = std::time::Instant::now();
    while !ready() {
        assert!(start.elapsed().as_secs() < 20, "gave up waiting for {what}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// The friction outcome rows after a moment: a run that a refused hook input wrongly started would have written its by then.
fn rows_after_a_moment(w: &World) -> Vec<(String, String, i64)> {
    std::thread::sleep(std::time::Duration::from_millis(1500));
    outcome_rows(w)
}

/// Each session's latest friction outcome: the text before the first `:` of its row, and its cmd.
fn latest_outcomes(w: &World) -> std::collections::BTreeMap<String, String> {
    outcome_rows(w).into_iter().map(|(cmd, arg, _)| (arg.split(':').next().unwrap().to_string(), cmd)).collect()
}

fn sid(i: u32) -> String {
    format!("1000000{i}-0000-0000-0000-00000000000{i}")
}

/// `FA` and `FB` (see `friction_world`) and sessions `sid(1)` to `sid(k)`, each with one eligible prompt; the pressure scripts.
fn stalled_world(k: u32) -> World {
    let w = friction_world();
    pressure_scripts(&w);
    for i in 1..=k {
        write_session(&w, &sid(i), "2026-11-10T10:00:00.000Z", &[("that is wrong again", "r")]);
    }
    assert!(gopola(&w, &["index"]).0);
    w
}

/// A friction outcome row from `ago` ago (a SQLite modifier such as '-2 hours').
fn outcome_at(w: &World, ago: &str, cmd: &str, arg: &str) {
    rusqlite_open(&w.db).execute(
        "insert into usage (ts, cmd, arg, hits) values (strftime('%Y-%m-%dT%H:%M:%SZ', 'now', ?1), ?2, ?3, 0)", rusqlite::params![ago, cmd, arg]).unwrap();
}

#[test]
fn auto_returns_at_once_and_the_detached_run_scores() {
    let w = friction_world();
    pressure_scripts(&w);
    // d3 and the embedding take 4 s between them, so a command that waited for them would take over 4 s.
    let fake = FakeOllama::start_rude(8, MODEL, Rude::DelayMs(1000));
    let t = std::time::Instant::now();
    let (code, out, err, _) = friction_auto(&w, &fake.url, "sysctl-1", &format!(r#"{{"session_id":"{FA}"}}"#));
    assert!(t.elapsed().as_millis() < 2000, "returned after {:?}", t.elapsed());
    assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""));
    wait_for("the scored row", || outcome_rows(&w).iter().any(|r| r.0 == "friction-scored"));
    assert_eq!(outcome_rows(&w), vec![("friction-scored".to_string(), format!("{FA}: 3 scored, 0 rejected by d3"), 3)]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn the_detached_run_leaves_the_hooks_process_group() {
    let w = friction_world();
    pressure_scripts(&w);
    let fake = FakeOllama::start_rude(8, MODEL, Rude::DelayMs(1000));
    let (code, _, _, pid) = friction_auto(&w, &fake.url, "sysctl-1", &format!(r#"{{"session_id":"{FA}"}}"#));
    assert_eq!(code, 0);
    // `kill -0` on a group succeeds while any process is in it. The hook is gone, and the run (4 s long) is not in its group.
    let in_group = Command::new("sh").args(["-c", "kill -0 -- -$0 2>/dev/null", &pid.to_string()]).status().unwrap().success();
    assert!(!in_group, "a killed hook would take the run with it");
    wait_for("the scored row", || outcome_rows(&w).iter().any(|r| r.0 == "friction-scored"));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn auto_refuses_a_hostile_session_id() {
    let w = friction_world();
    pressure_scripts(&w);
    let fake = FakeOllama::start(8, MODEL);
    let (long, over) = ("a".repeat(100), "a".repeat(65));
    let ids = ["--json; rm -rf /", "../x", over.as_str(), "", "x\u{1b}[31m", long.as_str()];
    for id in ids {
        let (code, out, err, _) = friction_auto(&w, &fake.url, "sysctl-1", &serde_json::json!({"session_id": id}).to_string());
        assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "{id:?}");
    }
    let rows = rows_after_a_moment(&w);
    assert!(rows.iter().all(|r| r.0 == "friction-failed" && r.1.starts_with("invalid session id ")), "one refusal row each, no run: {rows:?}");
    assert_eq!(rows.len(), ids.len(), "{rows:?}");
    assert_eq!(rows[0].1, "invalid session id --json; rm -rf /");
    assert_eq!(rows[4].1, r"invalid session id x\u{1b}[31m", "printable");
    assert_eq!(rows[5].1, format!("invalid session id {}…", "a".repeat(80)), "clipped to 80 characters");
    assert_eq!(calls(&fake), 0);
    // A refusal is not a session to catch up: the next run writes its own row and no other.
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    assert_eq!(outcome_rows(&w).len(), ids.len() + 1);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn auto_with_no_json_exits_zero_quietly() {
    let w = friction_world();
    pressure_scripts(&w);
    let fake = FakeOllama::start(8, MODEL);
    for input in ["not json", "", r#"{"session_id":7}"#, "{}"] {
        let (code, out, err, _) = friction_auto(&w, &fake.url, "sysctl-1", input);
        assert_eq!((code, out.as_str(), err.as_str()), (0, "", ""), "{input:?}");
    }
    let rows = rows_after_a_moment(&w);
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert!(rows.iter().all(|r| r.0 == "friction-failed" && r.1 == "the hook sent no session_id"), "{rows:?}");
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    assert_eq!(outcome_rows(&w).len(), 5, "and the next run leaves them alone");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn auto_exits_zero_when_it_cannot_run_at_all() {
    let w = friction_world();
    pressure_scripts(&w);
    // A database that cannot be opened (a folder), and another form beside --auto: an error, and still exit 0.
    for (db, extra) in [(w.base.clone(), None), (w.db.clone(), Some(["--session", FA]))] {
        let mut args = vec!["--auto"];
        args.extend(extra.into_iter().flatten());
        let out = friction_cmd(&w, NO_OLLAMA, "sysctl-1", &args).env("GOPOLA_DB", db).stdin(std::process::Stdio::null()).output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
        assert!(String::from_utf8_lossy(&out.stderr).starts_with("gopola: "), "the error is still said");
    }
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn auto_for_a_session_not_indexed_yet_writes_an_outcome_row() {
    let w = friction_world();
    pressure_scripts(&w);
    let fake = FakeOllama::start(8, MODEL);
    let missing = "cccccccc-0000-0000-0000-000000000003";
    let (code, _, _, _) = friction_auto(&w, &fake.url, "sysctl-1", &format!(r#"{{"session_id":"{missing}"}}"#));
    assert_eq!(code, 0);
    wait_for("the run's outcome", || outcome_rows(&w).iter().any(|r| r.1.ends_with("no such session")));
    assert_eq!(outcome_rows(&w), vec![("friction-failed".to_string(), format!("{missing}: no such session"), 0)]);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn the_next_detached_run_scores_a_deferred_session() {
    let w = friction_world();
    pressure_scripts(&w);
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-4", &["--session", FA, "--quiet"]).0, 0);
    assert_eq!(outcome_rows(&w)[0].0, "friction-deferred");
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    let order: Vec<(String, String)> = outcome_rows(&w).into_iter().map(|(cmd, arg, _)| (cmd, arg.split(':').next().unwrap().to_string())).collect();
    assert_eq!(order, vec![("friction-deferred".to_string(), FA.to_string()), ("friction-scored".into(), FB.into()), ("friction-scored".into(), FA.into())]);
    let scored: i64 = rusqlite_open(&w.db).query_row("select count(*) from scores where session_id = ?1", [FA], |r| r.get(0)).unwrap();
    assert_eq!(scored, 3, "the deferred session's prompts were scored by the next run");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn catch_up_takes_at_most_five_sessions() {
    let w = stalled_world(6);
    let fake = FakeOllama::start(8, MODEL);
    for i in 1..=6 {
        assert_eq!(friction_at(&w, &fake.url, "sysctl-4", &["--session", &sid(i), "--quiet"]).0, 0);
    }
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    let latest = latest_outcomes(&w);
    let scored: Vec<u32> = (1..=6).filter(|i| latest[&sid(*i)] == "friction-scored").collect();
    assert_eq!(scored, vec![2, 3, 4, 5, 6], "newest first, five of them");
    assert_eq!(latest[&sid(1)], "friction-deferred");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_deferral_stops_the_catch_up() {
    let w = stalled_world(2);
    let fake = FakeOllama::start(8, MODEL);
    for i in 1..=2 {
        assert_eq!(friction_at(&w, &fake.url, "sysctl-4", &["--session", &sid(i), "--quiet"]).0, 0);
    }
    // FB's own run reads 1 and 1; the first catch-up run reads the 4.
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1-then-4", &["--session", FB, "--quiet"]).0, 0);
    let order: Vec<(String, String)> = outcome_rows(&w).into_iter().map(|(cmd, arg, _)| (cmd, arg.split(':').next().unwrap().to_string())).collect();
    assert_eq!(order[2..], [("friction-scored".to_string(), FB.to_string()), ("friction-deferred".into(), sid(2))], "{order:?}");
    assert_eq!(order.len(), 4, "the second session was not tried after the deferral");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_run_whose_row_cannot_be_inserted_does_not_overwrite_the_previous_runs() {
    let w = stalled_world(2);
    let fake = FakeOllama::start(8, MODEL);
    for i in 1..=2 {
        assert_eq!(friction_at(&w, &fake.url, "sysctl-4", &["--session", &sid(i), "--quiet"]).0, 0);
    }
    // The second session's run cannot make its first row. On the connection that already ran FB, the last rowid is FB's.
    rusqlite_open(&w.db).execute_batch(&format!(
        "create trigger refuse_row before insert on usage when new.arg = '{}: did not finish' begin select raise(abort, 'refused'); end", sid(2))).unwrap();
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    let latest = latest_outcomes(&w);
    assert_eq!((latest[FB].as_str(), latest[&sid(2)].as_str(), latest[&sid(1)].as_str()), ("friction-scored", "friction-scored", "friction-scored"), "{latest:?}");
    assert_eq!(outcome_rows(&w).len(), 5, "the refused run's outcome is a row of its own");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_failed_own_run_is_not_retried_by_its_own_catch_up() {
    let w = score_world();
    let fake = FakeOllama::start_rude(8, MODEL, Rude::NoDecisionModel);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa", "--quiet"]).0, 0);
    assert_eq!(outcome_rows(&w).iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), vec!["friction-failed"], "one row, not a second run of the same session");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn catch_up_leaves_out_what_is_old_done_or_not_a_session() {
    let w = stalled_world(5);
    let fake = FakeOllama::start(8, MODEL);
    outcome_at(&w, "-8 days", "friction-deferred", &format!("{}: memory pressure is critical (level 4)", sid(1)));
    outcome_at(&w, "-2 days", "friction-deferred", &format!("{}: memory pressure is critical (level 4)", sid(2)));
    outcome_at(&w, "-1 days", "friction-scored", &format!("{}: 1 scored, 0 rejected by d3", sid(2)));
    outcome_at(&w, "-1 days", "friction-failed", &format!("{}: no such session", sid(3)));
    outcome_at(&w, "-10 minutes", "friction-failed", &format!("{}: did not finish", sid(4)));
    outcome_at(&w, "-1 days", "friction-deferred", &format!("{}: memory pressure is critical (level 4)", sid(5)));
    // Rows that name no session: a window, a refused hook input, a hook with no JSON.
    outcome_at(&w, "-1 days", "friction-deferred", "since 2026-11-01 demo-app: memory pressure is critical (level 4)");
    outcome_at(&w, "-1 days", "friction-failed", "invalid session id a: b");
    outcome_at(&w, "-1 days", "friction-failed", "the hook sent no session_id");
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    let latest = latest_outcomes(&w);
    let got: Vec<&str> = (1..=5).map(|i| latest[&sid(i)].as_str()).collect();
    assert_eq!(got, ["friction-deferred", "friction-scored", "friction-failed", "friction-failed", "friction-scored"],
        "only the session that was deferred a day ago was tried: not one from 8 days ago, one that a later run scored, \
         one with no such session, one that is still running");
    assert_eq!(outcome_rows(&w).len(), 9 + 2, "the trigger's row and the one catch-up: {:?}", outcome_rows(&w));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn the_next_detached_run_retries_a_killed_run() {
    let w = friction_world();
    pressure_scripts(&w);
    let fake = FakeOllama::start(8, MODEL);
    outcome_at(&w, "-2 hours", "friction-failed", &format!("{FA}: did not finish"));
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    assert_eq!(latest_outcomes(&w)[FA], "friction-scored");
    assert!(outcome_rows(&w).iter().all(|r| !r.1.contains("no such session")), "{:?}", outcome_rows(&w));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_killed_run_by_prefix_is_retried_once() {
    let w = stalled_world(2);
    let fake = FakeOllama::start(8, MODEL);
    outcome_at(&w, "-2 hours", "friction-failed", "10000001: did not finish");
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    assert_eq!(latest_outcomes(&w)[&sid(1)], "friction-scored", "the prefix named one session, and it was retried");
    let rows = outcome_rows(&w).len();
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    assert_eq!(outcome_rows(&w).len(), rows + 1, "the next run writes its own row only: the prefix row is that session, scored since");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn an_ambiguous_prefix_keeps_its_text_and_is_not_retried() {
    let w = stalled_world(2);
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "1000000", "--quiet"]).0, 0);
    assert_eq!(outcome_rows(&w), vec![("friction-failed".to_string(), "1000000: 2 sessions start with '1000000'".to_string(), 0)]);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    let rows = outcome_rows(&w);
    assert_eq!(rows.iter().map(|r| r.0.as_str()).collect::<Vec<_>>(), ["friction-failed", "friction-scored"], "no run for the prefix: {rows:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_catch_up_that_cannot_read_the_outcome_rows_says_so() {
    let w = stalled_world(1);
    let fake = FakeOllama::start(8, MODEL);
    // A row whose text is a blob: reading it as text fails, and so does the catch-up's read of every row.
    rusqlite_open(&w.db).execute("insert into usage (ts, cmd, arg, hits) values (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), 'friction-failed', X'ff00', 0)", []).unwrap();
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", FB, "--quiet"]).0, 0);
    let said: Vec<(String, String)> = rusqlite_open(&w.db)
        .prepare("select cmd, arg from usage where arg like 'catch-up could not read%'").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect();
    assert_eq!(said.len(), 1, "{said:?}");
    assert_eq!(said[0].0, "friction-failed");
    assert!(said[0].1.starts_with("catch-up could not read the outcome rows: "), "{said:?}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// `gopola doctor` with a memory-pressure script, so that the friction line is the macOS one on any machine.
fn doctor_at(w: &World, sysctl: &str) -> String {
    let out = bare_gopola()
        .env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects).env("GOPOLA_OLLAMA", NO_OLLAMA).env("GOPOLA_SYSCTL", w.base.join(sysctl))
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .current_dir(&w.repo).arg("doctor").output().unwrap();
    String::from_utf8_lossy(&out.stdout).into()
}

fn ended_two_hours_ago(w: &World) {
    rusqlite_open(&w.db).execute("update sessions set ended_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-2 hours')", []).unwrap();
}

#[test]
fn doctor_shows_a_deferred_run() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-4", &["--session", "aaaaaaaa", "--quiet"]).0, 0);
    ended_two_hours_ago(&w);
    let out = doctor_at(&w, "sysctl-1");
    assert!(out.contains("look  friction: 1 session(s) in 30 days have unscored prompts (1 deferred and 0 failed runs; latest: "), "{out}");
    assert!(out.contains(&format!("{FA}: memory pressure is critical (level 4)): gopola friction --since 2026-11-10 --project all scores them \
        (about 0.43 s a prompt with d3 held, so 5 prompts take about 0.1 min)")), "{out}");
    // A session that has not ended yet is the SessionEnd hook's to score.
    rusqlite_open(&w.db).execute("update sessions set ended_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-10 minutes')", []).unwrap();
    assert!(doctor_at(&w, "sysctl-1").contains("ok    friction: every ended session in 30 days scored (1 deferred and 0 failed runs, since caught up)"));
    ended_two_hours_ago(&w);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    let out = doctor_at(&w, "sysctl-1");
    assert!(out.contains("ok    friction: every ended session in 30 days scored (1 deferred and 0 failed runs, since caught up)"), "{out}");
    // A prompt whose text changed since it was scored is unscored again.
    rusqlite_open(&w.db).execute("update turns set prompt = 'you guessed wrong' where n = 1", []).unwrap();
    let out = doctor_at(&w, "sysctl-1");
    assert!(out.contains("1 session(s) in 30 days have unscored prompts") && out.contains("so 1 prompts take about 0.1 min)"), "{out}");
    // And a session older than 30 days is left to `friction --since`.
    rusqlite_open(&w.db).execute("update sessions set ended_at = strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-31 days')", []).unwrap();
    assert!(doctor_at(&w, "sysctl-1").contains("ok    friction: every ended session"));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn doctor_does_not_count_a_run_in_progress() {
    let w = score_world();
    outcome_at(&w, "-5 minutes", "friction-failed", &format!("{FA}: did not finish"));
    ended_two_hours_ago(&w);
    let out = doctor_at(&w, "sysctl-1");
    assert!(out.contains("look  friction: 1 session(s) in 30 days have unscored prompts (0 deferred and 0 failed runs)"), "a run in progress: {out}");
    outcome_at(&w, "-2 hours", "friction-failed", &format!("{FA}: did not finish"));
    let out = doctor_at(&w, "sysctl-1");
    assert!(out.contains("(0 deferred and 1 failed runs; latest: "), "a killed run is a failed one: {out}");
    fs::remove_dir_all(&w.base).unwrap();
}

// ---- friction starts its own Ollama ----

/// A stand-in `ollama`: appends `OLLAMA_HOST`, its argument and its pid to `<base>/ollama.started` (one line per start),
/// then runs `body` (`exec`, so that the recorded pid is the process gopola started).
fn fake_ollama_bin(w: &World, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = w.base.join("ollama");
    fs::write(&p, format!("#!/bin/sh\necho \"$OLLAMA_HOST $1 $$\" >> '{}'\n{body}\n", w.base.join("ollama.started").display())).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A stand-in `memory_pressure -Q` reporting `pct`% of 16 GiB free (the two lines that the real one prints).
fn memory_script(w: &World, pct: u32) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = w.base.join(format!("memory-{pct}"));
    fs::write(&p, format!("#!/bin/sh\necho 'The system has 17179869184 (1048576 pages with a page size of 16384).'\necho 'System-wide memory free percentage: {pct}%'\n")).unwrap();
    fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
    p
}

/// A loopback address that nothing listens on.
fn free_address() -> String {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string()
}

fn alive(pid: &str) -> bool {
    Command::new("kill").args(["-0", pid]).stderr(std::process::Stdio::null()).status().unwrap().success()
}

/// The `OLLAMA_HOST` of the first start that the stand-in recorded.
fn started_address(started: &Path) -> String {
    fs::read_to_string(started).unwrap().split_whitespace().next().unwrap().to_string()
}

#[test]
fn friction_starts_ollama_when_it_is_down_and_stops_what_it_started() {
    let w = score_world();
    write_session(&w, FB, "2026-11-11T10:00:00.000Z", &[("no, use the other port", "r")]);
    assert!(gopola(&w, &["index"]).0);
    let addr = free_address();
    let child = friction_cmd(&w, &format!("http://{addr}"), "sysctl-1", &["--since", "2026-11-01"])
        .env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, "exec sleep 60")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, 75))
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let started = w.base.join("ollama.started");
    wait_for("the stand-in ollama", || started.exists());
    let line = fs::read_to_string(&started).unwrap();
    let parts: Vec<&str> = line.split_whitespace().collect();
    assert_eq!(&parts[..2], [addr.as_str(), "serve"], "OLLAMA_HOST is GOPOLA_OLLAMA's host and port: {line}");
    let fake = FakeOllama::start_at(&addr, 8, MODEL);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(calls(&fake), 6, "both sessions scored by the one server");
    assert_eq!(fs::read_to_string(&started).unwrap(), line, "started once");
    assert!(!alive(parts[2]), "the ollama it started is stopped");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn the_started_servers_children_are_stopped_too() {
    // `ollama serve` holds d3 in a runner child: stopping the server must stop its group, not only its pid.
    let w = score_world();
    let addr = free_address();
    let runner = w.base.join("runner.pid");
    let child = friction_cmd(&w, &format!("http://{addr}"), "sysctl-1", &["--session", "aaaaaaaa"])
        .env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, &format!("sleep 60 &\necho $! > '{}'\nexec sleep 60", runner.display())))
        .env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, 75))
        .stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    wait_for("the stand-in's runner", || fs::read_to_string(&runner).is_ok_and(|s| s.ends_with('\n')));
    let fake = FakeOllama::start_at(&addr, 8, MODEL);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    drop(fake);
    let pid = fs::read_to_string(&runner).unwrap().trim().to_string();
    wait_for("the runner of the ollama it started to be stopped too", || !alive(&pid));
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn an_answering_ollama_means_no_start_at_all() {
    // No stand-in to race: a start would fail on the missing program and the run would be a skip, not scored.
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let mut c = friction_cmd(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    c.env("GOPOLA_OLLAMA_BIN", w.base.join("no-such-ollama")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, 75));
    let (code, _, err) = run_out(c);
    assert_eq!(code, 0, "{err}");
    assert_eq!(outcome_rows(&w)[0].0, "friction-scored", "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn friction_never_stops_an_ollama_it_did_not_start() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    let mut c = friction_cmd(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]);
    c.env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, "exec sleep 60")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, 75));
    let (code, _, err) = run_out(c);
    assert_eq!(code, 0, "{err}");
    assert!(!w.base.join("ollama.started").exists(), "an answering Ollama is used as it is");
    assert_eq!(gopola_with(&w, &fake.url, MODEL, &["embed"]).0, 0, "and still answers after the run");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_run_with_nothing_to_score_starts_nothing() {
    let w = score_world();
    let fake = FakeOllama::start(8, MODEL);
    assert_eq!(friction_at(&w, &fake.url, "sysctl-1", &["--session", "aaaaaaaa"]).0, 0);
    let mut c = friction_cmd(&w, &format!("http://{}", free_address()), "sysctl-1", &["--session", "aaaaaaaa"]);
    c.env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, "exec sleep 60")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, 75));
    let (code, _, err) = run_out(c);
    assert_eq!(code, 0, "{err}");
    assert!(!w.base.join("ollama.started").exists());
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn friction_skips_with_a_reason_when_memory_is_low_or_ollama_is_missing() {
    for (memory, bin, why) in [(Some(30), true, "MB free, under the 8467 MB that d3 needs"), (None, true, "free memory unreadable"),
                              (Some(75), false, "ollama is not installed")] {
        let w = score_world();
        let mut c = friction_cmd(&w, &format!("http://{}", free_address()), "sysctl-1", &["--session", "aaaaaaaa"]);
        if let Some(pct) = memory { c.env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, pct)); }
        if bin { c.env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, "exec sleep 60")); }
        let (code, _, err) = run_out(c);
        assert_eq!(code, 0, "{why}: {err}");
        assert!(err.contains("friction skipped: ") && err.contains(why), "{err}");
        assert!(!w.base.join("ollama.started").exists(), "{why}");
        let rows = outcome_rows(&w);
        assert_eq!((rows[0].0.as_str(), rows.len()), ("friction-skipped", 1), "{rows:?}");
        assert!(rows[0].1.starts_with(&format!("{FA}: ")) && rows[0].1.contains(why), "{rows:?}");
        fs::remove_dir_all(&w.base).unwrap();
    }
}

#[test]
fn an_ollama_that_exits_before_it_answers_is_a_failed_run() {
    let w = score_world();
    let mut c = friction_cmd(&w, &format!("http://{}", free_address()), "sysctl-1", &["--session", "aaaaaaaa"]);
    c.env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, "exit 3")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, 75));
    let (code, _, err) = run_out(c);
    assert_eq!(code, 1);
    assert!(err.contains("ollama serve exited (exit status: 3) before it answered at http://127.0.0.1:"), "{err}");
    assert_eq!(outcome_rows(&w)[0].0, "friction-failed");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn a_skipped_session_is_caught_up_by_the_next_detached_run() {
    let w = stalled_world(2);
    outcome_at(&w, "-2 hours", "friction-skipped", &format!("{}: 900 MB free, under the 8467 MB that d3 needs with room for the rest of the Mac; Ollama was not started", sid(1)));
    outcome_at(&w, "-2 hours", "friction-skipped", &format!("{}: friction scoring runs on macOS only", sid(2)));
    let fake = FakeOllama::start(8, MODEL);
    let (code, ..) = friction_auto(&w, &fake.url, "sysctl-1", &format!(r#"{{"session_id":"{FA}"}}"#));
    assert_eq!(code, 0);
    wait_for("the catch-up", || latest_outcomes(&w).get(&sid(1)).is_some_and(|c| c == "friction-scored"));
    assert_eq!(latest_outcomes(&w).get(&sid(2)).map(String::as_str), Some("friction-skipped"), "the macOS-only row is not retried");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The hook's detached run with Ollama down and memory low: its own scope is skipped, and the catch-up stops there,
/// so a stalled session gets no false "not reachable" failure. With memory, one server serves the run's own scope and
/// the catch-up's, and is started once.
#[test]
fn a_detached_run_skips_once_and_starts_one_ollama_for_its_catch_up() {
    let w = stalled_world(1);
    outcome_at(&w, "-2 hours", "friction-deferred", &format!("{}: memory pressure is critical (level 4)", sid(1)));
    let addr = free_address();
    let auto = |memory: u32| {
        let mut c = friction_cmd(&w, &format!("http://{addr}"), "sysctl-1", &["--auto"]);
        c.env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, "exec sleep 60")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, memory))
            .stdin(std::process::Stdio::piped());
        let mut child = c.spawn().unwrap();
        std::io::Write::write_all(&mut child.stdin.take().unwrap(), format!(r#"{{"session_id":"{FA}"}}"#).as_bytes()).unwrap();
        assert!(child.wait().unwrap().success());
    };
    auto(30);
    wait_for("the skipped row", || latest_outcomes(&w).get(FA).is_some_and(|c| c == "friction-skipped"));
    let rows = rows_after_a_moment(&w);
    assert!(!rows.iter().any(|r| r.0 == "friction-failed" && r.1.starts_with(&sid(1))), "no false failure for the stalled session: {rows:?}");
    assert_eq!(latest_outcomes(&w).get(&sid(1)).map(String::as_str), Some("friction-deferred"), "the catch-up stopped at the skip: {rows:?}");
    assert!(!w.base.join("ollama.started").exists());
    auto(75);
    let started = w.base.join("ollama.started");
    wait_for("the stand-in ollama", || started.exists());
    let fake = FakeOllama::start_at(started_address(&started).as_str(), 8, MODEL);
    wait_for("the catch-up", || latest_outcomes(&w).get(&sid(1)).is_some_and(|c| c == "friction-scored"));
    assert_eq!(latest_outcomes(&w).get(FA).map(String::as_str), Some("friction-scored"));
    assert_eq!(fs::read_to_string(&started).unwrap().lines().count(), 1, "one start for both scopes");
    let pid = fs::read_to_string(&started).unwrap().split_whitespace().nth(2).unwrap().to_string();
    wait_for("the started ollama to stop", || !alive(&pid));
    assert!(calls(&fake) >= 4, "FA's three prompts and sid(1)'s one");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A start that failed is the run's answer for the catch-up too: the catch-up's scope is failed by it, and starts nothing.
#[test]
fn a_failed_start_holds_for_the_catch_up_of_the_same_run() {
    let w = stalled_world(1);
    outcome_at(&w, "-2 hours", "friction-deferred", &format!("{}: memory pressure is critical (level 4)", sid(1)));
    let mut c = friction_cmd(&w, &format!("http://{}", free_address()), "sysctl-1", &["--session", FA, "--quiet"]);
    c.env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, "exit 1")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, 75));
    let (code, _, err) = run_out(c);
    assert_eq!(code, 0, "{err}");
    let latest = latest_outcomes(&w);
    assert_eq!([latest.get(FA), latest.get(&sid(1))], [Some(&"friction-failed".to_string()); 2], "{:?}", outcome_rows(&w));
    assert_eq!(fs::read_to_string(w.base.join("ollama.started")).unwrap().lines().count(), 1, "one start for both scopes");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_starts_ollama_and_skips_with_exit_1() {
    let w = setup();
    pressure_scripts(&w);
    let dir = friction_eval_copy(&w);
    let addr = free_address();
    let run = |memory: u32| {
        let mut c = eval_friction_cmd(&w, &format!("http://{addr}"), "sysctl-1", &dir, &[]);
        c.env("GOPOLA_OLLAMA_BIN", fake_ollama_bin(&w, "exec sleep 60")).env("GOPOLA_MEMORY_PRESSURE", memory_script(&w, memory));
        c
    };
    let (code, _, err) = run_out(run(30));
    assert_eq!(code, 1);
    assert!(err.contains("eval friction skipped: ") && err.contains("MB free, under the 8467 MB"), "{err}");
    let child = run(75).stdout(std::process::Stdio::piped()).stderr(std::process::Stdio::piped()).spawn().unwrap();
    let started = w.base.join("ollama.started");
    wait_for("the stand-in ollama", || started.exists());
    let fake = FakeOllama::start_at(started_address(&started).as_str(), 8, MODEL);
    let out = child.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stdout).contains("done line (FR-3 AP "));
    assert!(calls(&fake) > 0);
    let pid = fs::read_to_string(&started).unwrap().split_whitespace().nth(2).unwrap().to_string();
    assert!(!alive(&pid), "the ollama it started is stopped");
    fs::remove_dir_all(&w.base).unwrap();
}

/// `gopola eval friction --dir <dir>` against `url`, with the pressure script `sysctl`; the caller may add env before it runs.
fn eval_friction_cmd(w: &World, url: &str, sysctl: &str, dir: &Path, extra: &[&str]) -> Command {
    let mut c = bare_gopola();
    c.env("GOPOLA_DB", &w.db).env("GOPOLA_PROJECTS", &w.projects)
        .env("GOPOLA_OLLAMA", url).env("GOPOLA_EMBED_MODEL", MODEL).env("GOPOLA_SYSCTL", w.base.join(sysctl))
        .env("CLAUDE_CONFIG_DIR", w.base.join("claude")).env("COPILOT_HOME", w.base.join("copilot")).env("CODEX_HOME", w.base.join("codex"))
        .current_dir(&w.repo).args(["eval", "friction", "--dir"]).arg(dir).args(extra);
    c
}

fn run_out(mut c: Command) -> (i32, String, String) {
    let out = c.output().unwrap();
    (out.status.code().unwrap_or(-1), String::from_utf8_lossy(&out.stdout).into(), String::from_utf8_lossy(&out.stderr).into())
}

fn eval_friction(w: &World, url: &str, sysctl: &str, dir: &Path) -> (i32, String, String) {
    run_out(eval_friction_cmd(w, url, sysctl, dir, &[]))
}

fn friction_fixture() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/friction-eval")
}

/// A copy of the invented eval set in the world's folder, with the pressure scripts: three sessions, a correction and
/// another prompt in each (the fake d3 scores `wrong` and `told you` high).
fn friction_eval_copy(w: &World) -> PathBuf {
    let dir = w.base.join("friction-eval");
    fs::create_dir_all(&dir).unwrap();
    for f in ["friction.jsonl", "friction-labels-confirmed.json"] {
        fs::copy(friction_fixture().join(f), dir.join(f)).unwrap();
    }
    pressure_scripts(w);
    dir
}

/// Rows `(id, session number, prompt)` written as an eval file's lines.
fn write_eval_rows(path: &Path, rows: &[(&str, u8, &str)]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let lines: Vec<String> = rows.iter().map(|(id, s, prompt)| serde_json::json!({
        "id": id, "session_id": format!("eeeeeeee-0000-0000-0000-00000000000{s}"), "prompt": prompt,
    }).to_string()).collect();
    fs::write(path, lines.join("\n") + "\n").unwrap();
}

/// Labels `(id, label)` written as a confirmed-labels file.
fn write_eval_labels(path: &Path, labels: &[(&str, &str)]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let m: serde_json::Map<String, serde_json::Value> = labels.iter().map(|(id, l)| (id.to_string(), serde_json::json!({"label": l}))).collect();
    fs::write(path, serde_json::Value::Object(m).to_string()).unwrap();
}

#[test]
fn eval_friction_scores_the_fixture_set() {
    let w = setup();
    pressure_scripts(&w);
    let fake = FakeOllama::start(8, MODEL);
    let db = w.base.join("fresh/folder/gopola.db");
    let mut cmd = eval_friction_cmd(&w, &fake.url, "sysctl-1", &friction_fixture(), &[]);
    cmd.env("GOPOLA_DB", &db);
    let (code, out, err) = run_out(cmd);
    assert_eq!(code, 0, "{err}");
    // The first row's own `label` says not_friction; the confirmed file says correction, and the file wins.
    assert_eq!(out.lines().next().unwrap(), "friction eval: 6 prompts (6 committed), 3 corrections; borderline counted negative", "{out}");
    assert!(out.contains("d3          1.000  1.0/3 (k=1)         3 (1.00 / 1.00)\n"), "{out}");
    assert!(out.lines().any(|l| l.starts_with("classifier  1.000")), "{out}");
    assert!(out.lines().any(|l| l.starts_with("FR-3        1.000") && l.ends_with(" -")), "FR-3 has no flags: a rank is not a probability: {out}");
    assert!(out.contains("committed   d3 1.000 · classifier 1.000 · FR-3 1.000\n"), "{out}");
    assert!(out.ends_with("done line (FR-3 AP 1.0000 >= 0.6 on all prompts): pass\n"), "{out}");
    assert_eq!((calls(&fake), unloads(&fake)), (6, 0));
    assert_eq!(*fake.batches.lock().unwrap(), vec![6]);
    // No database is opened; the lock file's folder is made for it.
    assert!(!db.exists() && !w.db.exists());
    assert!(db.with_file_name("gopola.db.friction.lock").exists());
    fs::remove_dir_all(&w.base).unwrap();
}

/// What the stand-in answers for an eval set, one list per call of 20 rows: 0.9 for a row whose confirmed label is a
/// correction and 0.1 for any other, so the model's average precision is 1.
fn eval_batches(dir: &Path) -> Vec<Vec<f64>> {
    let labels: serde_json::Value = serde_json::from_str(&fs::read_to_string(dir.join("friction-labels-confirmed.json")).unwrap()).unwrap();
    let scores: Vec<f64> = fs::read_to_string(dir.join("friction.jsonl")).unwrap().lines().filter(|l| !l.trim().is_empty()).map(|l| {
        let id = serde_json::from_str::<serde_json::Value>(l).unwrap()["id"].as_str().unwrap().to_string();
        if labels[&id]["label"] == "correction" { 0.9 } else { 0.1 }
    }).collect();
    scores.chunks(20).map(<[f64]>::to_vec).collect()
}

#[test]
fn eval_friction_with_claude_prints_the_models_ap_and_with_ollama_fr3() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let rows = fs::read_to_string(dir.join("friction.jsonl")).unwrap().lines().filter(|l| !l.trim().is_empty()).count();
    let answers: Vec<String> = eval_batches(&dir).iter().map(|b| batch_answer(b)).collect();
    let fake = fake_claude(&w, &answers);
    // Pressure level 4 stops a local run; nothing local loads here, so it does not apply.
    let (code, out, err) = gopola_run(eval_friction_cmd(&w, NO_OLLAMA, "sysctl-4", &dir, &["--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 0, "{err}");
    assert_eq!(fake_calls(&fake), rows.div_ceil(20));
    assert!(out.lines().next().unwrap().ends_with("; scored by claude:haiku (claude-haiku-5-5)"), "{out}");
    assert!(out.contains("\nclaude      1.000") && out.contains("classifier and FR-3: not scored (Ollama does not answer at http://127.0.0.1:9)"), "{out}");
    assert!(out.contains("committed   claude 1.000\n"), "{out}");
    assert!(out.contains("done line (claude AP 1.0000 >= 0.6 on all prompts): pass"), "{out}");
    assert!(out.ends_with("claude-haiku-5-5: 1 call, 1200 input tokens (9000 read from cache, 0 written), 40 output tokens, $0.0125 by the CLI's estimate\n"), "{out}");
    let fake_ollama = FakeOllama::start(8, MODEL);
    let (code, out, err) = gopola_run(eval_friction_cmd(&w, &fake_ollama.url, "sysctl-4", &dir, &["--model", "claude", "--json"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!(v["methods"]["fr3"]["ap"].is_number() && v["methods"]["classifier"]["ap"].is_number() && v["methods"]["claude"]["ap"].is_number(), "{v}");
    assert!(v["committed_ap"]["claude"].is_number() && v["committed_ap"]["fr3"].is_number(), "{v}");
    // The done line judges the model's own score, not FR-3, in this mode.
    assert_eq!((v["done_line"]["claude_ap_at_least"].as_f64(), v["done_line"]["pass"].as_bool()), (Some(0.6), Some(true)), "{v}");
    assert_eq!((v["model"].as_str(), v["usage"]["calls"].as_u64()), (Some("claude:haiku"), Some(rows.div_ceil(20) as u64)), "{v}");
    assert_eq!(calls(&fake_ollama), 0, "d3 is never asked");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_names_the_row_that_a_model_will_not_score() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    // The batch is malformed, then each of the six rows is asked alone: the third row's answer is still malformed.
    let mut answers = vec![claude_json("I cannot help with that.")];
    answers.extend(eval_batches(&dir)[0].iter().enumerate().map(|(i, s)| if i == 2 { claude_json("not a list") } else { batch_answer(&[*s]) }));
    let fake = fake_claude(&w, &answers);
    let (code, out, err) = gopola_run(eval_friction_cmd(&w, NO_OLLAMA, "sysctl-1", &dir, &["--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!((code, fake_calls(&fake)), (1, 7), "{out}{err}");
    assert!(err.contains("eeeeeeee:3: claude-haiku-5-5's answer: no `scores` list") && !err.contains("cannot help"), "{err}");
    assert!(err.contains("eval friction stopped; spent so far: claude-haiku-5-5: 7 calls"), "the calls that were paid for: {err}");
    // A failed call is the run's failure, with the CLI's reason, the rows of its call and what had been spent.
    let failing = w.base.join("no-login.sh");
    fs::write(&failing, format!("#!/bin/sh\ncat > /dev/null\necho '{NOT_LOGGED_IN}'\nexit 1\n")).unwrap();
    Command::new("chmod").arg("+x").arg(&failing).status().unwrap();
    let (code, _, err) = gopola_run(eval_friction_cmd(&w, NO_OLLAMA, "sysctl-1", &dir, &["--model", "claude"]).env("GOPOLA_CLAUDE", &failing));
    assert_eq!(code, 1);
    assert!(err.contains("failed (exit status: 1): Not logged in · Please run /login") && err.contains("the call for rows eeeeeeee:1 to eeeeeeee:"), "{err}");
    assert!(err.contains("eval friction stopped; spent so far: haiku: 0 calls"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// The classifier needs Ollama; when Ollama answers and the classifier fails, the model's scores were paid for and are
/// printed, then the failure is reported.
#[test]
fn a_failing_classifier_does_not_throw_away_the_models_scores() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = fake_claude(&w, &eval_batches(&dir).iter().map(|b| batch_answer(b)).collect::<Vec<_>>());
    let broken = FakeOllama::start_rude(8, MODEL, Rude::Status500);
    let (code, out, err) = gopola_run(eval_friction_cmd(&w, &broken.url, "sysctl-1", &dir, &["--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 1, "{out}{err}");
    assert!(out.contains("\nclaude      1.000") && out.contains("classifier and FR-3: not scored (it failed, see the error below)"), "{out}");
    assert!(out.contains("done line (claude AP 1.0000 >= 0.6 on all prompts): pass") && out.trim_end().ends_with("by the CLI's estimate"), "{out}");
    assert!(err.contains("the classifier failed; the model's scores are printed above: "), "{err}");
    // With --json the scores print too, and the run still fails.
    let w2 = setup();
    let fake = fake_claude(&w2, &eval_batches(&dir).iter().map(|b| batch_answer(b)).collect::<Vec<_>>());
    let (code, out, err) = gopola_run(eval_friction_cmd(&w2, &broken.url, "sysctl-1", &dir, &["--model", "claude", "--json"]).env("GOPOLA_CLAUDE", &fake));
    assert_eq!(code, 1, "{out}{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert!((v["methods"]["claude"]["ap"].as_f64().unwrap() - 1.0).abs() < 1e-9, "{out}");
    assert!(err.contains("the classifier failed; the model's scores are printed above: "), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
    fs::remove_dir_all(&w2.base).unwrap();
}

#[test]
fn eval_friction_json_has_the_same_fields() {
    let w = setup();
    pressure_scripts(&w);
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = run_out(eval_friction_cmd(&w, &fake.url, "sysctl-1", &friction_fixture(), &["--json"]));
    assert_eq!(code, 0, "{err}");
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!((v["model"].as_str(), v["usage"].is_null()), (Some("local"), true), "{out}");
    assert!(v["prompts"] == 6 && v["committed"] == 6 && v["corrections"] == 3, "{out}");
    assert!((v["methods"]["fr3"]["ap"].as_f64().unwrap() - 1.0).abs() < 1e-9, "{out}");
    assert!(v["methods"]["d3"]["flags"] == 3 && v["methods"]["d3"]["top20_k"] == 1, "{out}");
    assert!(v["methods"]["fr3"]["flags"].is_null() && v["done_line"]["pass"] == true, "{out}");
    assert!((v["committed_ap"]["classifier"].as_f64().unwrap() - 1.0).abs() < 1e-9, "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_adds_local_rows_when_present() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start(8, MODEL);
    write_eval_rows(&dir.join("local/friction-client.jsonl"), &[("eeeeeeee:7", 4, "you guessed wrong again"), ("eeeeeeee:8", 4, "looks good")]);
    // The local labels file is used in place of the committed one: it also calls row 2 a correction.
    write_eval_labels(&dir.join("local/friction-labels-confirmed.json"), &[
        ("eeeeeeee:1", "correction"), ("eeeeeeee:2", "correction"), ("eeeeeeee:3", "correction"), ("eeeeeeee:4", "not_friction"),
        ("eeeeeeee:5", "correction"), ("eeeeeeee:6", "not_friction"), ("eeeeeeee:7", "correction"), ("eeeeeeee:8", "not_friction")]);
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
    assert_eq!(code, 0, "{err}");
    assert_eq!(out.lines().next().unwrap(), "friction eval: 8 prompts (6 committed), 5 corrections; borderline counted negative", "{out}");
    assert_eq!(calls(&fake), 8);
    assert!(out.lines().any(|l| l.starts_with("committed   d3 ")), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_names_a_bad_line_and_a_missing_label() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start(8, MODEL);
    let rows = fs::read_to_string(friction_fixture().join("friction.jsonl")).unwrap();
    let with_line_3 = |line: &str| {
        let mut lines: Vec<&str> = rows.lines().collect();
        lines[2] = line;
        fs::write(dir.join("friction.jsonl"), lines.join("\n") + "\n").unwrap();
    };
    for (line, named) in [("{", "friction.jsonl:3"), (r#"{"id": "x", "session_id": "s", "prompt": 7}"#, "`prompt` is not a string"),
                          (r#"["not", "an", "object"]"#, "friction.jsonl:3")] {
        with_line_3(line);
        let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
        assert_eq!((code, out.as_str()), (1, ""), "{err}");
        assert!(err.contains("friction.jsonl:3") && err.contains(named), "{line}: {err}");
    }
    fs::create_dir_all(dir.join("local")).unwrap();
    fs::write(dir.join("local/friction-client.jsonl"), "{\"id\": \"a\"}\n").unwrap();
    fs::write(dir.join("friction.jsonl"), &rows).unwrap();
    let err = eval_friction(&w, &fake.url, "sysctl-1", &dir).2;
    assert!(err.contains("local/friction-client.jsonl:1"), "{err}");
    fs::remove_file(dir.join("local/friction-client.jsonl")).unwrap();
    // A row with no confirmed label, and a label that is not one of the three.
    let all = [("eeeeeeee:1", "correction"), ("eeeeeeee:2", "not_friction"), ("eeeeeeee:3", "correction"), ("eeeeeeee:5", "correction"), ("eeeeeeee:6", "not_friction")];
    write_eval_labels(&dir.join("friction-labels-confirmed.json"), &all);
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("eeeeeeee:4"), "{err}");
    write_eval_labels(&dir.join("friction-labels-confirmed.json"), &[("eeeeeeee:1", "correction"), ("eeeeeeee:2", "maybe")]);
    let err = eval_friction(&w, &fake.url, "sysctl-1", &dir).2;
    assert!(err.contains("eeeeeeee:2") && err.contains("'maybe' is not a label"), "{err}");
    // An entry that is not an object with a label names its id.
    fs::write(dir.join("friction-labels-confirmed.json"), r#"{"eeeeeeee:1": {"label": "correction"}, "eeeeeeee:2": "correction"}"#).unwrap();
    let err = eval_friction(&w, &fake.url, "sysctl-1", &dir).2;
    assert!(err.contains("eeeeeeee:2: not an object with a `label`"), "{err}");
    assert_eq!(calls(&fake), 0, "nothing is asked of d3 before the files are read");
    fs::remove_dir_all(&w.base).unwrap();
}

#[cfg(not(target_os = "macos"))]
#[test]
fn eval_friction_without_a_pressure_source_exits_one() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start(8, MODEL);
    let mut cmd = eval_friction_cmd(&w, &fake.url, "sysctl-1", &dir, &[]);
    cmd.env_remove("GOPOLA_SYSCTL");
    let (code, out, err) = run_out(cmd);
    assert_eq!((code, out.as_str(), calls(&fake)), (1, "", 0), "{err}");
    assert!(err.contains("friction scoring runs on macOS only"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_reads_no_more_than_eight_mebibytes_of_a_file() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start(8, MODEL);
    let huge = vec![b' '; (8 << 20) + 1];
    for file in ["friction.jsonl", "friction-labels-confirmed.json"] {
        let original = fs::read(friction_fixture().join(file)).unwrap();
        fs::write(dir.join(file), &huge).unwrap();
        let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
        assert_eq!((code, out.as_str()), (1, ""), "{file}: {err}");
        assert!(err.contains(file) && err.contains("is over 8388608 bytes"), "{file}: {err}");
        fs::write(dir.join(file), original).unwrap();
    }
    assert_eq!(calls(&fake), 0);
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_defers_at_critical_pressure() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-4", &dir);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("memory pressure is critical"), "{err}");
    assert_eq!((calls(&fake), unloads(&fake)), (0, 0), "no call was made, so there is nothing to unload");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_checks_pressure_before_each_call_and_unloads_d3_at_four() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1-then-4", &dir);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("memory pressure is critical (level 4)"), "{err}");
    assert_eq!((calls(&fake), unloads(&fake)), (2, 1));
    assert_eq!(fs::read_to_string(w.base.join("sysctl-1-then-4.count")).unwrap().trim(), "3");
    // A pressure source that prints no number stops the run before any call.
    let fake = FakeOllama::start(8, MODEL);
    let (code, _, err) = eval_friction(&w, &fake.url, "sysctl-garbage", &dir);
    assert_eq!((code, calls(&fake)), (1, 0), "{err}");
    assert!(err.contains("memory pressure unreadable"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_refuses_while_another_run_holds_the_lock() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start(8, MODEL);
    let lock = fs::OpenOptions::new().create(true).write(true).truncate(false).open(format!("{}.friction.lock", w.db.display())).unwrap();
    lock.try_lock().unwrap();
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
    assert_eq!((code, out.as_str(), calls(&fake)), (1, "", 0), "{err}");
    assert!(err.contains("another friction run is in progress"), "{err}");
    drop(lock);
    assert_eq!(eval_friction(&w, &fake.url, "sysctl-1", &dir).0, 0, "free again once its holder is gone");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_names_a_prompt_that_d3_refuses() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start_rude(8, MODEL, Rude::RejectState("flag"));
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("eeeeeeee:6") && err.contains("d3 refused the prompt"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_needs_a_correction_and_both_classes_in_every_fold() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    let fake = FakeOllama::start(8, MODEL);
    let labels = |corrections: &[&str]| {
        let all = ["eeeeeeee:1", "eeeeeeee:2", "eeeeeeee:3", "eeeeeeee:4", "eeeeeeee:5", "eeeeeeee:6"];
        let l: Vec<(&str, &str)> = all.iter().map(|id| (*id, if corrections.contains(id) { "correction" } else { "borderline" })).collect();
        write_eval_labels(&dir.join("friction-labels-confirmed.json"), &l);
    };
    // No correction at all: there is nothing to measure, and d3 is not asked.
    labels(&[]);
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
    assert_eq!((code, out.as_str(), calls(&fake)), (1, "", 0), "{err}");
    assert!(err.contains("no row is labelled a correction"), "{err}");
    // Every correction in one session: the fold that leaves it out has none to learn from, and names it.
    labels(&["eeeeeeee:1"]);
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
    assert_eq!((code, out.as_str()), (1, ""), "{err}");
    assert!(err.contains("eeeeeeee-0000-0000-0000-000000000001"), "{err}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_exits_zero_when_the_done_line_fails() {
    let w = setup();
    let dir = friction_eval_copy(&w);
    // The labels turn the fake d3 upside down: it scores the three prompts that are not corrections high.
    write_eval_labels(&dir.join("friction-labels-confirmed.json"), &[
        ("eeeeeeee:1", "not_friction"), ("eeeeeeee:2", "correction"), ("eeeeeeee:3", "not_friction"),
        ("eeeeeeee:4", "correction"), ("eeeeeeee:5", "not_friction"), ("eeeeeeee:6", "correction")]);
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
    assert_eq!(code, 0, "{err}");
    assert!(out.ends_with("done line (FR-3 AP 0.5000 >= 0.6 on all prompts): fail\n"), "{out}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn eval_friction_says_when_the_committed_rows_have_no_correction() {
    let w = setup();
    pressure_scripts(&w);
    let dir = w.base.join("friction-eval");
    let committed = [("eeeeeeee:1", 1, "add a dark mode toggle"), ("eeeeeeee:2", 1, "thanks, ship it"), ("eeeeeeee:3", 2, "what does this flag do?"), ("eeeeeeee:4", 2, "looks good")];
    write_eval_rows(&dir.join("friction.jsonl"), &committed);
    write_eval_rows(&dir.join("local/friction-client.jsonl"), &[("eeeeeeee:5", 3, "you guessed wrong"), ("eeeeeeee:6", 3, "ok"), ("eeeeeeee:7", 4, "I told you so"), ("eeeeeeee:8", 4, "next")]);
    write_eval_labels(&dir.join("local/friction-labels-confirmed.json"), &[
        ("eeeeeeee:1", "not_friction"), ("eeeeeeee:2", "not_friction"), ("eeeeeeee:3", "not_friction"), ("eeeeeeee:4", "not_friction"),
        ("eeeeeeee:5", "correction"), ("eeeeeeee:6", "not_friction"), ("eeeeeeee:7", "correction"), ("eeeeeeee:8", "not_friction")]);
    let fake = FakeOllama::start(8, MODEL);
    let (code, out, err) = eval_friction(&w, &fake.url, "sysctl-1", &dir);
    assert_eq!(code, 0, "{err}");
    assert!(out.contains("8 prompts (4 committed), 2 corrections"), "{out}");
    assert!(out.contains("\ncommitted   no correction among the committed prompts\n"), "no AP of 0.000 stands for a set with no correction: {out}");
    let (_, json, _) = run_out(eval_friction_cmd(&w, &fake.url, "sysctl-1", &dir, &["--json"]));
    assert!(serde_json::from_str::<serde_json::Value>(&json).unwrap()["committed_ap"].is_null(), "{json}");
    fs::remove_dir_all(&w.base).unwrap();
}

#[test]
fn the_version_line_carries_the_update_notice_when_the_cached_manifest_has_a_newer_release() {
    let w = setup();
    let cache = w.base.join("cache");
    fs::create_dir_all(&cache).unwrap();
    let version = || {
        let out = bare_gopola().env("TOOLS_CACHE_DIR", &cache).arg("--version").output().unwrap();
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    assert!(!version().contains("available"), "no cached manifest, no notice");
    // the shape of the real cache (~/.cache/tools/latest.json), with gopola's version raised to 99.0.0
    let asset = |t: &str| format!(r#""{t}": {{"sha256": "{}", "url": "https://github.com/cardoskydweller/tool-releases/releases/download/gopola-v99.0.0/gopola-99.0.0-{t}"}}"#, "0".repeat(64));
    fs::write(cache.join("latest.json"), format!(r#"{{"format": 1, "tools": {{"gopola": {{"assets": {{{}, {}}}, "commit": "df88bd0", "kind": "binary", "version": "99.0.0"}}}}}}"#,
        asset("aarch64-apple-darwin"), asset("x86_64-unknown-linux-musl"))).unwrap();
    let line = version();
    assert!(line.starts_with(&format!("gopola {} (", env!("CARGO_PKG_VERSION"))), "{line}");
    assert!(line.ends_with(" (99.0.0 available: tools update)\n"), "{line}");
    fs::remove_dir_all(&w.base).unwrap();
}

/// A malformed single answer shows that the service works: it settles the failure before it. The batch fails, prompt
/// 1's call fails, prompt 2's answer is malformed, so both are marked; then the service is gone (prompts 3 and 4 fail,
/// and so does the control), and the run fails with nothing more marked.
#[test]
fn a_malformed_single_answer_settles_the_failure_before_it() {
    use std::os::unix::fs::PermissionsExt;
    let w = score_world();
    let fake = w.base.join("settle-claude.sh");
    fs::write(&fake, concat!("#!/bin/sh\ncat > /dev/null\necho x >> \"$0.calls\"\nc=$(wc -l < \"$0.calls\" | tr -d ' ')\n",
        "if [ \"$c\" = 3 ]; then printf '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":false,\"result\":\"\",\"structured_output\":{\"scores\":[]},\"modelUsage\":{\"claude-haiku-5-5\":{}}}\\n'; exit 0; fi\n",
        "echo '{\"type\":\"result\",\"subtype\":\"success\",\"is_error\":true,\"api_error\":\"server_error\",\"result\":\"x\"}'; exit 1\n")).unwrap();
    fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
    let (code, _, err) = gopola_run(friction_cmd(&w, NO_OLLAMA, "sysctl-1", &["--session", "aaaaaaaa", "--model", "claude"]).env("GOPOLA_CLAUDE", &fake));
    let rows: Vec<(i64, bool)> = rusqlite_open(&w.db).prepare("select n, error is not null from scores where model = 'claude:haiku' order by n").unwrap()
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect();
    let calls = fs::read_to_string(fake_file(&fake, ".calls")).map_or(0, |s| s.lines().count());
    fs::remove_dir_all(&w.base).unwrap();
    assert_eq!((code, calls, rows), (1, 6, vec![(1, true), (2, true)]), "{err}");
}
