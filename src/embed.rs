//! Meaning search: turn text into vectors through a local Ollama server, and rank by cosine.
//! gopola's own HTTP calls go only to GOPOLA_OLLAMA (default http://localhost:11434): `/api/embed` for vectors,
//! `/v1/systemone` for d3's scores in `friction`, and `/api/generate` to free d3's memory; `ask --setup` downloads the
//! reranker with the system curl. GOPOLA_OLLAMA is this Mac: an address on another machine is used only when
//! GOPOLA_OLLAMA_REMOTE=1 is also set and the address starts with https://, and then the connection is checked
//! against the system's trusted certificates (`destination`).

use crate::transcript::json_text;
use rusqlite::params;
use serde_json::{json, Value};

/// Small (346 MB loaded), 10 turns a second on an M1 Pro; measured 2026-10-13.
pub const DEFAULT_MODEL: &str = "embeddinggemma-2:270m";
/// How long Ollama keeps the model loaded after a request: a search after a short break finds it loaded, at the
/// cost of about 350 MB held meanwhile.
pub const KEEP_ALIVE: &str = "30m";
/// d3 is about 4 GB loaded: a run of calls finds it loaded, and it is gone 30 s after the last one.
const NOUL_KEEP_ALIVE: &str = "30s";
/// Room for the state and the question; the load, and the memory held, grow with it.
const NOUL_NUM_CTX: u32 = 4096;
const DOC_PREFIX: &str = "title: none | text: ";
const QUERY_PREFIX: &str = "task: search result | query: ";
/// What a turn is embedded from: the start of its prompt and of its reply. The probe used these cuts.
const PROMPT_CHARS: usize = 2000;
const REPLY_CHARS: usize = 4000;

/// The text a turn is embedded as, cut on character boundaries (a byte cut panics inside `é`).
pub fn doc_text(prompt: &str, reply: Option<&str>) -> String {
    let p: String = prompt.chars().take(PROMPT_CHARS).collect();
    let r: String = reply.unwrap_or("").chars().take(REPLY_CHARS).collect();
    format!("{DOC_PREFIX}{p}\n\n{r}")
}

pub fn query_text(q: &str) -> String {
    format!("{QUERY_PREFIX}{q}")
}

/// FNV-1a 64, hex. Stable across Rust releases, unlike `DefaultHasher`, so a stored hash still
/// matches the same text after a toolchain update.
pub fn text_hash(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= u64::from(*b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}

pub fn to_blob(v: &[f32]) -> Vec<u8> {
    v.iter().flat_map(|x| x.to_le_bytes()).collect()
}

pub fn from_blob(b: &[u8]) -> Vec<f32> {
    b.as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect()
}

/// Scale to unit length so ranking is a dot product. A zero vector stays zero.
pub fn normalize(v: &mut [f32]) {
    let m = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if m > 0.0 {
        for x in v.iter_mut() {
            *x /= m;
        }
    }
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    assert_eq!(a.len(), b.len(), "dot of vectors of different lengths");
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Reciprocal-rank fusion: each list adds 1/(k + rank) to a key, rank counted from 1.
/// Ties keep the order in which keys were first seen, so the result is deterministic.
pub fn rrf(lists: &[Vec<String>], k: f64) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    let mut score: std::collections::HashMap<String, f64> = std::collections::HashMap::new();
    for list in lists {
        for (i, key) in list.iter().enumerate() {
            let s = score.entry(key.clone()).or_insert_with(|| {
                order.push(key.clone());
                0.0
            });
            *s += 1.0 / (k + i as f64 + 1.0);
        }
    }
    let mut keyed: Vec<(usize, String)> = order.into_iter().enumerate().collect();
    keyed.sort_by(|(ia, a), (ib, b)| score[b].partial_cmp(&score[a]).unwrap_or(std::cmp::Ordering::Equal).then(ia.cmp(ib)));
    keyed.into_iter().map(|(_, k)| k).collect()
}

#[derive(Debug)]
pub enum EmbedError {
    /// Nothing answered: the connection was refused, timed out, or the host does not resolve. Ollama is
    /// not running, or GOPOLA_OLLAMA names the wrong place.
    Unreachable(String),
    /// Ollama answered 404 naming the model: it has not been pulled.
    ModelMissing(String),
    /// Any other answer, or a peer that hung up mid-answer: another status, a body that is not JSON, or
    /// not one embedding per input. Carries ureq's or the server's own words.
    Bad(String),
    /// Ollama refused this one input (a 4xx other than the missing model, or a `noul` that is not a probability):
    /// the server is fine, and the next input may be answered.
    Rejected(String),
    /// GOPOLA_OLLAMA names a place that session text may not go to (`destination`); nothing was sent.
    NotAllowed(String),
}

impl std::fmt::Display for EmbedError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EmbedError::NotAllowed(m) => f.write_str(m),
            EmbedError::Unreachable(m) => write!(f, "ollama not reachable at {m} (open Ollama.app or run `ollama serve`)"),
            EmbedError::ModelMissing(m) => write!(f, "model {m} is not pulled (ollama pull {m})"),
            EmbedError::Bad(m) => write!(f, "ollama answered unexpectedly: {m}"),
            EmbedError::Rejected(m) => write!(f, "ollama refused this input: {m}"),
        }
    }
}

impl std::error::Error for EmbedError {}

/// Where `base` sends session text: `Ok(None)` for this Mac, `Ok(Some(host))` for an allowed remote, `Err(why)` when
/// it may not go there. The host is the URL's host as `ureq::http::Uri` reads it, so `http://localhost@evil.example`
/// is `evil.example`.
/// - *This Mac* is exactly the host `localhost` (any case), an IPv4 literal in `127.0.0.0/8` or the IPv6 literal `::1`,
///   over `http://` or `https://`. Short forms (`127.1`, `0x7f000001`) are not read as addresses.
/// - *A name that resolves to loopback* (an `/etc/hosts` alias, `127.0.0.1.nip.io`) is remote: gopola does not resolve
///   names, ureq resolves at connect time, so an answer checked now could differ from the address connected to, and
///   apart from `localhost` (reserved for this) a name's answer is not this Mac's to promise.
/// - *Remote* (any other host) is allowed only with `remote_ok` (GOPOLA_OLLAMA_REMOTE=1) and an `https://` address.
pub fn destination(base: &str, remote_ok: bool) -> Result<Option<String>, String> {
    use std::net::{Ipv4Addr, Ipv6Addr};
    let shown = shown_address(base);
    let parsed = readable(base).and_then(|u| {
        let https = match u.scheme_str()? {
            s if s.eq_ignore_ascii_case("https") => true,
            s if s.eq_ignore_ascii_case("http") => false,
            _ => return None,
        };
        Some((u.host()?.to_string(), https))
    });
    let Some((host, https)) = parsed else {
        return Err(format!("GOPOLA_OLLAMA ({shown}) is not an http:// or https:// address"));
    };
    let v6 = host.strip_prefix('[').and_then(|h| h.strip_suffix(']')).and_then(|h| h.parse::<Ipv6Addr>().ok());
    if host.eq_ignore_ascii_case("localhost") || host.parse::<Ipv4Addr>().is_ok_and(|a| a.is_loopback()) || v6.is_some_and(|a| a.is_loopback()) {
        return Ok(None);
    }
    if remote_ok && https {
        return Ok(Some(host));
    }
    Err(format!("GOPOLA_OLLAMA ({shown}) is not this Mac: session text goes elsewhere only when GOPOLA_OLLAMA_REMOTE=1 is set and the address starts with https://"))
}

/// `base` as `ureq::http::Uri` reads it, unless an `@` follows the authority. No Ollama address has one there, and a
/// token that holds a `/` or `?` before its `@` (`https://TOKEN/rest@host`) would be read as the host `TOKEN`: printed,
/// and with the remote opt-in sent to DNS.
fn readable(base: &str) -> Option<ureq::http::Uri> {
    let u = base.parse::<ureq::http::Uri>().ok()?;
    let after_authority = base.split_once("//")?.1.get(u.authority()?.as_str().len()..)?;
    (!after_authority.contains('@')).then_some(u)
}

/// `base` as it may be printed, built only from what `ureq::http::Uri` parsed out of it: scheme, host and port, with
/// `***@` before the host when the address held userinfo. No path, query or fragment (any of them can hold a token), and
/// an address that does not parse as scheme and host, or holds an `@` after its authority (`readable`), prints a fixed
/// text, no part of the input. Every message that names the address goes through this.
pub fn shown_address(base: &str) -> String {
    let shown = readable(base).and_then(|u| {
        let (scheme, host) = (u.scheme_str()?, u.host()?);
        let userinfo = if u.authority()?.as_str().contains('@') { "***@" } else { "" };
        let port = u.port_u16().map_or(String::new(), |p| format!(":{p}"));
        Some(format!("{scheme}://{userinfo}{host}{port}"))
    });
    crate::transcript::printable(&shown.unwrap_or_else(|| "(an address gopola cannot read)".into()))
}

pub struct Embedder {
    pub base: String,
    pub model: String,
    /// GOPOLA_OLLAMA_REMOTE=1: an https:// address off this Mac may be used (`destination`).
    pub remote_ok: bool,
    agent: ureq::Agent,
}

impl Embedder {
    pub fn from_env() -> Embedder {
        let base = std::env::var("GOPOLA_OLLAMA").unwrap_or_else(|_| "http://localhost:11434".into());
        let model = std::env::var("GOPOLA_EMBED_MODEL").unwrap_or_else(|_| DEFAULT_MODEL.into());
        let agent: ureq::Agent = ureq::Agent::config_builder()
            .timeout_global(Some(std::time::Duration::from_secs(120)))
            .http_status_as_error(false)
            // Turn text goes to GOPOLA_OLLAMA and nowhere else: not through a proxy from the environment
            // (ureq reads ALL_PROXY/HTTPS_PROXY/HTTP_PROXY with no loopback exemption), not after a redirect.
            .proxy(None)
            .max_redirects(0)
            // An https remote is checked against the system's trusted certificates, so a certificate that the owner
            // or their company has added to the system is honoured.
            .tls_config(ureq::tls::TlsConfig::builder().root_certs(ureq::tls::RootCerts::PlatformVerifier).build())
            .build()
            .into();
        let remote_ok = std::env::var("GOPOLA_OLLAMA_REMOTE").as_deref() == Ok("1");
        Embedder { base: base.trim_end_matches('/').to_string(), model, remote_ok, agent }
    }

    /// `{base}{path}`, only when `destination` allows `base`: the one place that a request's address is made.
    fn url(&self, path: &str) -> Result<String, EmbedError> {
        destination(&self.base, self.remote_ok).map_err(EmbedError::NotAllowed)?;
        Ok(format!("{}{path}", self.base))
    }

    /// Whether something answers at `base`: any HTTP status to `GET /api/version` is an answer (a real Ollama says 200),
    /// a refused, timed-out or not-allowed request is not. Gives up after 2 s.
    pub fn answers(&self) -> bool {
        let Ok(url) = self.url("/api/version") else { return false };
        self.agent.get(&url).config().timeout_global(Some(std::time::Duration::from_secs(2))).build().call().is_ok()
    }

    /// `host:port` for `OLLAMA_HOST`, when `base` is this Mac over `http://` (the port is the address's, else 80, which
    /// is where requests go): the only place where `ollama serve` would answer what gopola asks. `None` otherwise.
    pub fn serve_address(&self) -> Option<String> {
        let u = readable(&self.base)?;
        if !matches!(destination(&self.base, self.remote_ok), Ok(None)) || !u.scheme_str()?.eq_ignore_ascii_case("http") {
            return None;
        }
        Some(format!("{}:{}", u.host()?, u.port_u16().unwrap_or(80)))
    }

    /// A failed request, by what failed: refused, a connect/resolve timeout or no such host means nothing answered;
    /// anything else (a peer that hung up mid-answer, a body that is not JSON) is a bad answer, in ureq's words.
    fn failed(&self, at: &str, e: ureq::Error) -> EmbedError {
        let refused = matches!(&e, ureq::Error::Io(io) if io.kind() == std::io::ErrorKind::ConnectionRefused);
        // Only a connect or resolve timeout means nothing answered; the global timeout firing while the
        // server is answering is a slow server, which must not be told to run `ollama serve` (R7a).
        let no_answer = matches!(e, ureq::Error::Timeout(ureq::Timeout::Connect | ureq::Timeout::Resolve) | ureq::Error::HostNotFound);
        if refused || no_answer {
            EmbedError::Unreachable(format!("{}: {e}", shown_address(&self.base)))
        } else if matches!(e, ureq::Error::Timeout(_)) {
            EmbedError::Bad(format!("{at}: ollama answered too slowly ({e})"))
        } else {
            EmbedError::Bad(format!("{at}: {e}"))
        }
    }

    /// One vector per text, in order, each scaled to unit length. Batches wait up to 120 s (a cold model load).
    pub fn embed(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed_within(texts, std::time::Duration::from_secs(120))
    }

    /// The same for something a person is waiting on (the search query, doctor's probe): gives up after 10 s.
    pub fn embed_quick(&self, texts: &[String]) -> Result<Vec<Vec<f32>>, EmbedError> {
        self.embed_within(texts, std::time::Duration::from_secs(10))
    }

    fn embed_within(&self, texts: &[String], timeout: std::time::Duration) -> Result<Vec<Vec<f32>>, EmbedError> {
        if texts.is_empty() {
            return Ok(Vec::new());
        }
        let url = self.url("/api/embed")?;
        let shown = format!("{}/api/embed", shown_address(&self.base));
        let mut r = self.agent.post(&url).config().timeout_global(Some(timeout)).build()
            .send_json(json!({"model": self.model, "input": texts, "truncate": true, "keep_alive": KEEP_ALIVE}))
            .map_err(|e| self.failed(&shown, e))?;
        let status = r.status().as_u16();
        let v: Value = r.body_mut().read_json().map_err(|e| self.failed(&format!("{shown}: status {status}"), e))?;
        let err = v["error"].as_str().unwrap_or("");
        if status == 404 && err.contains("not found") {
            return Err(EmbedError::ModelMissing(self.model.clone()));
        }
        if status != 200 {
            return Err(EmbedError::Bad(format!("{shown}: status {status}: {err}")));
        }
        let rows = v["embeddings"].as_array().ok_or_else(|| EmbedError::Bad(format!("{shown}: no `embeddings`")))?;
        if rows.len() != texts.len() {
            return Err(EmbedError::Bad(format!("{shown}: {} embeddings for {} inputs", rows.len(), texts.len())));
        }
        rows.iter().map(|row| {
            let mut x: Vec<f32> = row.as_array().ok_or_else(|| EmbedError::Bad(format!("{shown}: a row is not a list")))?
                .iter().map(|n| n.as_f64().unwrap_or(0.0) as f32).collect();
            normalize(&mut x);
            Ok(x)
        }).collect()
    }

    /// POST `body` to `{base}{path}`: the address as `shown_address` prints it (for messages), the status and the JSON
    /// answer, whatever the status.
    fn post_json(&self, path: &str, body: Value, timeout: std::time::Duration) -> Result<(String, u16, Value), EmbedError> {
        let url = self.url(path)?;
        let shown = format!("{}{path}", shown_address(&self.base));
        let mut r = self.agent.post(&url).config().timeout_global(Some(timeout)).build()
            .send_json(body).map_err(|e| self.failed(&shown, e))?;
        let status = r.status().as_u16();
        let v: Value = r.body_mut().read_json().map_err(|e| self.failed(&format!("{shown}: status {status}"), e))?;
        Ok((shown, status, v))
    }

    /// d3's probability, in [0, 1], that `state` answers `question` yes (a `noul` question). d3 stays loaded
    /// for 30 s after the call (about 4 GB), so a run of calls pays the load once. Waits up to 120 s.
    pub fn noul(&self, model: &str, state: &str, question: &Value) -> Result<f64, EmbedError> {
        let body = json!({"model": model, "state": state, "questions": {"friction": question},
                          "keep_alive": NOUL_KEEP_ALIVE, "options": {"num_ctx": NOUL_NUM_CTX}});
        let (url, status, v) = self.post_json("/v1/systemone", body, std::time::Duration::from_secs(120))?;
        let err = v["error"].as_str().unwrap_or("");
        if status == 404 && err.contains("not found") {
            return Err(EmbedError::ModelMissing(model.to_string()));
        }
        let refusal = format!("{url}: status {status}: {err}");
        match status {
            200 => {}
            400..=499 => return Err(EmbedError::Rejected(refusal)),
            _ => return Err(EmbedError::Bad(refusal)),
        }
        let noul = &v["answers"]["friction"]["noul"];
        match noul.as_f64() {
            // abs: -0.0 is in range, but total_cmp (ranks, ties) puts it below 0.0
            Some(n) if (0.0..=1.0).contains(&n) => Ok(n.abs()),
            _ => Err(EmbedError::Rejected(format!("{url}: noul {noul}"))),
        }
    }

    /// Free `model`'s memory at once (`keep_alive` 0), instead of the 30 s that `noul` leaves it loaded.
    pub fn unload(&self, model: &str) -> Result<(), EmbedError> {
        let (url, status, v) = self.post_json("/api/generate", json!({"model": model, "keep_alive": 0}), std::time::Duration::from_secs(10))?;
        if status != 200 {
            return Err(EmbedError::Bad(format!("{url}: status {status}: {}", v["error"].as_str().unwrap_or(""))));
        }
        Ok(())
    }
}

pub const BATCH: usize = 16;

/// `gopola embed [--limit N] [--quiet] [--json]`: embed every turn whose vector is missing or was made
/// from different text, newest first, 16 per request, each batch committed on its own so a killed hook
/// keeps what it finished. `--quiet` is the hook form: nothing on stdout, always exits 0; an error is one line on stderr (main.rs).
pub fn embed_cmd(o: &crate::cmds::Opts) -> crate::cmds::Res {
    let mut c = crate::db::open()?;
    crate::index::run(&mut c, false)?; // a session's last turn is embedded by the SessionEnd hook that follows its end
    let e = Embedder::from_env();
    // A vector whose turn is gone, in a session that is indexed, is stale. A session with no row is
    // between `index --full`'s delete and its rebuild: keep its vectors.
    c.execute(
        "delete from vectors where model = ?1
           and exists (select 1 from sessions s where s.id = vectors.session_id)
           and not exists (select 1 from turns t where t.session_id = vectors.session_id and t.n = vectors.n)",
        [&e.model],
    )?;
    let pending: Vec<(String, i64, String, String)> = {
        let mut st = c.prepare(
            "select t.session_id, t.n, t.prompt, t.reply, v.hash from turns t
             left join vectors v on v.session_id = t.session_id and v.n = t.n and v.model = ?1
             order by t.ts desc")?;
        let rows = st.query_map([&e.model], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?, r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?, r.get::<_, Option<String>>(4)?))
        })?;
        rows.flatten().filter_map(|(id, n, p, rep, have)| {
            let text = doc_text(&p, rep.as_deref());
            let hash = text_hash(&text);
            (have.as_deref() != Some(hash.as_str())).then_some((id, n, text, hash))
        }).collect()
    };
    let take = if o.n > 0 { o.n.min(pending.len()) } else { pending.len() };
    let started = std::time::Instant::now();
    let mut done = 0usize;
    for chunk in pending[..take].chunks(BATCH) {
        let texts: Vec<String> = chunk.iter().map(|(_, _, t, _)| t.clone()).collect();
        let vecs = e.embed(&texts)?; // the network call, outside any transaction
        let tx = c.transaction()?;
        for ((id, n, _, hash), v) in chunk.iter().zip(&vecs) {
            tx.execute(
                "insert or replace into vectors (session_id, n, model, hash, vec) values (?1, ?2, ?3, ?4, ?5)",
                params![id, n, e.model, hash, to_blob(v)],
            )?;
        }
        tx.commit()?;
        done += chunk.len();
    }
    let secs = started.elapsed().as_secs_f64();
    let left = pending.len() - done;
    crate::db::log_usage(&c, "embed", &e.model, done as i64);
    if o.quiet {
        return Ok(());
    }
    if o.json {
        println!("{}", json_text(&json!({"embedded": done, "left": left, "model": e.model, "seconds": secs})));
    } else {
        println!("embedded {done} turns in {secs:.1} s with {}; {left} left", crate::transcript::printable(&e.model));
    }
    Ok(())
}

/// Whether any turn has a vector for `model`.
pub fn has_vectors(c: &rusqlite::Connection, model: &str) -> rusqlite::Result<bool> {
    c.query_row("select exists (select 1 from vectors where model = ?1)", [model], |r| r.get(0))
}

/// One search hit: kind, ref, project, ts, snippet (`search` prints and fuses these).
pub type Hit = (String, String, String, String, String);

/// Turns ranked by cosine to the query, best first, limited to `project` ("all" for every project)
/// and to `since <= ts < until`. Kind `turn`, ref `<session>:<n:08>` like prompt and reply rows, and
/// the prompt's first line as the snippet. No vector for the model at all: an empty ranking, and no
/// call to Ollama (nothing embedded means meaning has nothing to add, not that it failed).
pub fn rank_turns(c: &rusqlite::Connection, e: &Embedder, query: &str, project: &str, since: &str, until: &str,
                  limit: usize) -> Result<Vec<Hit>, Box<dyn std::error::Error>> {
    let db = |x: rusqlite::Error| -> Box<dyn std::error::Error> { format!("database error: {x}").into() };
    if !has_vectors(c, &e.model).map_err(db)? {
        return Ok(Vec::new());
    }
    let q = e.embed_quick(&[query_text(query)])?.pop().unwrap_or_default();
    let mut st = c.prepare(
        "select v.session_id, v.n, s.project, t.ts, t.prompt, v.vec from vectors v
         join turns t on t.session_id = v.session_id and t.n = v.n
         join sessions s on s.id = v.session_id
         where v.model = ?1 and (s.project = ?2 or ?2 = 'all') and t.ts >= ?3 and t.ts < ?4").map_err(db)?;
    let mut scored: Vec<(f32, Hit)> = st
        .query_map(params![e.model, project, since, until], |r| {
            let (id, n, p, ts, prompt, blob): (String, i64, String, String, String, Vec<u8>) =
                (r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?);
            let snippet: String = prompt.lines().next().unwrap_or("").chars().take(100).collect();
            let v = from_blob(&blob);
            if v.len() != q.len() {
                return Ok(None); // a vector of another length (a re-pulled model tag) cannot be compared
            }
            Ok(Some((dot(&q, &v), ("turn".to_string(), format!("{id}:{n:08}"), p, ts, snippet))))
        }).map_err(db)?.flatten().flatten().collect();
    scored.sort_by(|a, b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
    Ok(scored.into_iter().take(limit).map(|(_, h)| h).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_hash_is_fnv1a64() {
        // Published FNV-1a 64 vectors; the hash is stored, so it must never change between builds.
        assert_eq!(text_hash(""), "cbf29ce484222325");
        assert_eq!(text_hash("a"), "af63dc4c8601ec8c");
        assert_eq!(text_hash("foobar"), "85944171f73967e8");
    }

    #[test]
    fn doc_text_cuts_on_chars() {
        let prompt = "é".repeat(2001);
        let reply = "ü".repeat(4001);
        let t = doc_text(&prompt, Some(&reply));
        assert!(t.starts_with("title: none | text: "));
        assert_eq!(t.matches('é').count(), 2000);
        assert_eq!(t.matches('ü').count(), 4000);
        assert_eq!(doc_text("p", None), "title: none | text: p\n\n");
    }

    #[test]
    fn query_text_has_the_search_prefix() {
        assert_eq!(query_text("laptop models"), "task: search result | query: laptop models");
    }

    #[test]
    fn blob_round_trips() {
        let v = vec![0.0f32, -1.5, 3.25, f32::MIN_POSITIVE];
        assert_eq!(from_blob(&to_blob(&v)), v);
        assert_eq!(to_blob(&v).len(), 16);
    }

    #[test]
    fn normalize_then_dot_is_cosine() {
        let mut a = vec![3.0f32, 4.0];
        let mut b = vec![6.0f32, 8.0];
        normalize(&mut a);
        normalize(&mut b);
        assert!((dot(&a, &b) - 1.0).abs() < 1e-6);
        let mut z = vec![0.0f32, 0.0];
        normalize(&mut z);
        assert_eq!(z, vec![0.0, 0.0]);
    }

    #[test]
    fn rrf_rewards_agreement_and_keeps_first_seen_order_on_ties() {
        let words = vec!["a".to_string(), "b".into(), "c".into()];
        let meaning = vec!["c".to_string(), "d".into()];
        // c is 3rd and 1st: 1/63 + 1/61 beats a's 1/61 alone.
        assert_eq!(rrf(&[words, meaning], 60.0), vec!["c", "a", "b", "d"]);
        // a and x tie at 1/61: first seen wins.
        assert_eq!(rrf(&[vec!["a".into()], vec!["x".into()]], 60.0), vec!["a", "x"]);
    }

    #[test]
    fn dot_refuses_a_length_mismatch() {
        assert!(std::panic::catch_unwind(|| dot(&[1.0, 2.0], &[1.0])).is_err());
    }

    #[test]
    fn a_database_error_is_labelled_as_one() {
        let c = rusqlite::Connection::open_in_memory().unwrap(); // no vectors table
        let e = Embedder::from_env();
        let err = rank_turns(&c, &e, "q", "all", "", "9999", 10).unwrap_err().to_string();
        assert!(err.starts_with("database error: ") && !err.contains("ollama"), "{err}");
    }

    const D3: &str = "d3:4b-nvfp4";

    /// An Embedder aimed at a one-shot server that answers `status` and `body`, and the thread that returns
    /// the request line and JSON body that the server received.
    fn one_shot(status: &str, body: &str) -> (Embedder, std::thread::JoinHandle<(String, Value)>) {
        one_shot_with(status, "", body)
    }

    /// `one_shot`, with `headers` (each line ending in `\r\n`) added to the answer.
    fn one_shot_with(status: &str, headers: &str, body: &str) -> (Embedder, std::thread::JoinHandle<(String, Value)>) {
        use std::io::{BufRead, Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut e = Embedder::from_env();
        e.base = format!("http://{}", listener.local_addr().unwrap());
        let answer = format!("HTTP/1.1 {status}\r\nContent-Type: application/json\r\n{headers}Content-Length: {}\r\n\r\n{body}", body.len());
        let seen = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let mut len = 0usize;
            loop {
                let mut h = String::new();
                reader.read_line(&mut h).unwrap();
                if h.trim().is_empty() {
                    break;
                }
                if let Some(v) = h.to_ascii_lowercase().strip_prefix("content-length:") {
                    len = v.trim().parse().unwrap();
                }
            }
            let mut sent = vec![0u8; len];
            reader.read_exact(&mut sent).unwrap();
            stream.write_all(answer.as_bytes()).unwrap();
            (line, serde_json::from_slice(&sent).unwrap())
        });
        (e, seen)
    }

    fn question() -> Value {
        json!({"type": "noul", "instructions": "Is it a correction?", "criteria": {"false": "no", "true": "yes"}})
    }

    #[test]
    fn noul_sends_keep_alive_and_num_ctx() {
        let (e, seen) = one_shot("200 OK", r#"{"answers":{"friction":{"type":"noul","noul":0.25}}}"#);
        assert_eq!(e.noul(D3, "state text", &question()).unwrap(), 0.25);
        let (line, body) = seen.join().unwrap();
        assert!(line.starts_with("POST /v1/systemone "), "{line}");
        assert_eq!(body["model"], D3);
        assert_eq!(body["state"], "state text");
        assert_eq!(body["keep_alive"], "30s");
        assert_eq!(body["options"]["num_ctx"], 4096);
        assert_eq!(body["questions"]["friction"], question());
    }

    /// Turn text goes to GOPOLA_OLLAMA only: a 302 or 307 is an answer like any other, and its `Location` is never visited.
    #[test]
    fn no_call_follows_a_redirect() {
        use std::io::Write;
        use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
        let elsewhere = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let location = format!("Location: http://{}/api/embed\r\n", elsewhere.local_addr().unwrap());
        let visited = Arc::new(AtomicBool::new(false));
        let flag = visited.clone();
        // If a redirect were followed, this server answers at once, so the call ends and the flag tells.
        std::thread::spawn(move || while let Ok((mut stream, _)) = elsewhere.accept() {
            flag.store(true, Ordering::SeqCst);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n{}");
        });
        type Call = fn(&Embedder) -> Result<(), EmbedError>;
        let calls: [Call; 3] = [
            |e| e.embed(&["x".to_string()]).map(drop),
            |e| e.noul(D3, "s", &question()).map(drop),
            |e| e.unload(D3),
        ];
        for status in ["302 Found", "307 Temporary Redirect"] {
            for call in calls {
                let (e, seen) = one_shot_with(status, &location, "{}");
                let result = call(&e);
                seen.join().unwrap();
                assert!(!visited.load(Ordering::SeqCst), "{status}: a redirect was followed");
                let err = result.unwrap_err();
                assert!(matches!(&err, EmbedError::Bad(m) if m.contains(&format!("status {}", &status[..3]))), "{status}: {err}");
            }
        }
    }

    #[test]
    fn noul_refuses_a_score_outside_zero_to_one() {
        for score in ["1.5", "-0.1", r#""high""#, "null"] {
            let (e, seen) = one_shot("200 OK", &format!(r#"{{"answers":{{"friction":{{"noul":{score}}}}}}}"#));
            let err = e.noul(D3, "s", &question()).unwrap_err();
            seen.join().unwrap();
            assert!(matches!(&err, EmbedError::Rejected(m) if m.contains("noul")), "{score}: {err}");
        }
        // 1e999 is not a finite number: serde_json refuses to read the body, and that is a bad answer.
        let (e, seen) = one_shot("200 OK", r#"{"answers":{"friction":{"noul":1e999}}}"#);
        assert!(matches!(e.noul(D3, "s", &question()), Err(EmbedError::Bad(_))));
        seen.join().unwrap();
        for score in ["0", "1"] {
            let (e, seen) = one_shot("200 OK", &format!(r#"{{"answers":{{"friction":{{"noul":{score}}}}}}}"#));
            assert!(e.noul(D3, "s", &question()).is_ok(), "{score} is a score");
            seen.join().unwrap();
        }
    }

    #[test]
    fn noul_tells_a_missing_model_from_any_other_refusal() {
        let (e, seen) = one_shot("404 Not Found", r#"{"error":"model 'd3:4b-nvfp4' not found"}"#);
        assert!(matches!(e.noul(D3, "s", &question()), Err(EmbedError::ModelMissing(m)) if m == D3));
        seen.join().unwrap();
        // A 404 that is not about the model, and a 400, refuse this input and carry the server's words.
        let (e, seen) = one_shot("404 Not Found", r#"{"error":"no such route"}"#);
        assert!(matches!(e.noul(D3, "s", &question()), Err(EmbedError::Rejected(m)) if m.contains("status 404: no such route")));
        seen.join().unwrap();
        let (e, seen) = one_shot("400 Bad Request", r#"{"error":"questions must contain 1–64 fields"}"#);
        assert!(matches!(e.noul(D3, "s", &question()), Err(EmbedError::Rejected(m)) if m.contains("status 400: questions must contain")));
        seen.join().unwrap();
    }

    #[test]
    fn noul_reads_a_negative_zero_as_zero() {
        // total_cmp, which ranks and ties use, puts -0.0 below 0.0: two equal scores would not tie
        let (e, seen) = one_shot("200 OK", r#"{"answers":{"friction":{"noul":-0.0}}}"#);
        assert!(e.noul(D3, "s", &question()).unwrap().is_sign_positive());
        seen.join().unwrap();
    }

    #[test]
    fn noul_maps_a_400_to_rejected_and_a_500_to_bad() {
        let (e, seen) = one_shot("400 Bad Request", r#"{"error":"x"}"#);
        assert!(matches!(e.noul(D3, "s", &question()), Err(EmbedError::Rejected(m)) if m.contains("status 400: x")));
        seen.join().unwrap();
        let (e, seen) = one_shot("500 Internal Server Error", r#"{"error":"x"}"#);
        assert!(matches!(e.noul(D3, "s", &question()), Err(EmbedError::Bad(m)) if m.contains("status 500: x")));
        seen.join().unwrap();
    }

    #[test]
    fn unload_sends_keep_alive_zero() {
        let (e, seen) = one_shot("200 OK", r#"{"model":"d3:4b-nvfp4","done":true,"done_reason":"unload"}"#);
        e.unload(D3).unwrap();
        let (line, body) = seen.join().unwrap();
        assert!(line.starts_with("POST /api/generate "), "{line}");
        assert_eq!(body, json!({"model": D3, "keep_alive": 0}));
    }

    #[test]
    fn unload_refuses_a_non_200() {
        let (e, seen) = one_shot("500 Internal Server Error", r#"{"error":"boom"}"#);
        assert!(matches!(e.unload(D3), Err(EmbedError::Bad(m)) if m.contains("status 500: boom")));
        seen.join().unwrap();
    }

    #[test]
    fn the_agent_checks_a_remote_certificate_against_the_system_store() {
        let e = Embedder::from_env();
        let tls = e.agent.config().tls_config();
        assert!(!tls.disable_verification(), "certificate verification is on");
        assert!(matches!(tls.root_certs(), ureq::tls::RootCerts::PlatformVerifier), "{:?}", tls.root_certs());
    }

    #[test]
    fn shown_address_never_carries_a_credential() {
        assert_eq!(shown_address("https://user:secret@host:8443/p?token=secret#f"), "https://***@host:8443");
        assert_eq!(shown_address("http://127.0.0.1:11434"), "http://127.0.0.1:11434");
        assert_eq!(shown_address("http://127.0.0.1:9/?a=x&token=QSECRET"), "http://127.0.0.1:9");
        assert_eq!(shown_address("not a url"), "(an address gopola cannot read)");
        // An `@` after the authority: the parser reads the token before the `/` as the host, so the address is unreadable.
        for addr in ["http://TOKEN/x@127.0.0.1:9", "https://TOKENABC/rest@host.example", "http://127.0.0.1:9/?a=x@y"] {
            assert_eq!(shown_address(addr), "(an address gopola cannot read)", "{addr}");
        }
        for addr in ["http://user:abc/def@127.0.0.1:9", "http://user:ab?cd@127.0.0.1:9", "http://user:ab#cd@127.0.0.1:9"] {
            let shown = shown_address(addr);
            // Whatever the parser makes of these, only its scheme, host and port can print, never the token.
            assert!(!["abc", "def", "cd"].iter().any(|h| shown.contains(h)), "{addr}: {shown}");
        }
        for addr in ["http://a@b@c:secret@d", "user:secret@host"] {
            let shown = shown_address(addr);
            assert!(!shown.contains("secret"), "{addr}: {shown}");
        }
    }

    #[test]
    fn destination_keeps_text_on_this_mac_unless_an_https_remote_is_opted_into() {
        let local = |b: &str| assert_eq!(destination(b, false), Ok(None), "{b}");
        for b in ["http://localhost:11434", "HTTP://LOCALHOST:11434", "https://localhost", "http://127.0.0.1:9", "http://127.8.9.10", "http://[::1]:11434"] {
            local(b);
        }
        assert_eq!(destination("https://ollama.example:443", true), Ok(Some("ollama.example".into())), "https remote, opted in");
        let refused = |b: &str, remote_ok: bool| {
            let e = destination(b, remote_ok).unwrap_err();
            assert!(e.contains("GOPOLA_OLLAMA_REMOTE=1") && e.contains("https://"), "{b} {remote_ok}: {e}");
        };
        refused("https://ollama.example", false);           // https, not opted in
        refused("http://ollama.example:11434", true);       // opted in, not https
        refused("http://localhost@ollama.example", true);   // the host is after the @
        refused("https://127.0.0.1.nip.io", false);         // a name that resolves to loopback is remote
        refused("http://127.1:11434", false);               // a short form is not an address
        refused("http://127.0.0.1.evil.com", false);        // a name that starts like an address
        refused("http://[::ffff:7f00:1]", false);           // an IPv4-mapped IPv6 literal is not `::1`
        refused("http://2130706433", false);                // a decimal IPv4 is not an address
        refused("http://localhost.", false);                // a trailing dot is another name
        refused("http://localhost@evil.example", false);    // the host is after the @
        let malformed = |b: &str| {
            let e = destination(b, true).unwrap_err();
            assert!(e.contains("is not an http:// or https:// address") && !e.contains("TOKEN"), "{b}: {e}");
        };
        malformed("localhost:11434");                       // no scheme
        malformed("ftp://localhost");                       // another scheme
        malformed("");
        malformed("http://TOKEN/x@127.0.0.1:9");            // an `@` after the authority: TOKEN would be the host
        malformed("https://TOKENABC/rest@host.example");    // ... and, opted in, a name for DNS
    }

    #[test]
    fn ollama_is_served_only_where_plain_http_is_what_gopola_asks() {
        let at = |base: &str| {
            let mut e = Embedder::from_env();
            (e.base, e.remote_ok) = (base.into(), true);
            e.serve_address()
        };
        assert_eq!(at("http://127.0.0.1:11499").as_deref(), Some("127.0.0.1:11499"));
        assert_eq!(at("http://localhost").as_deref(), Some("localhost:80"), "no port is the port that requests use");
        for not_here in ["https://127.0.0.1:11434", "http://0.0.0.0:11434", "https://ollama.example"] {
            assert_eq!(at(not_here), None, "{not_here}");
        }
    }
}
