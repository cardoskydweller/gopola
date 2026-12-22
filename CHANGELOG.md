# Changelog

What changed in each version, and why. Every feature here was built after a real question went unanswered, so each
entry names the question.

## 0.22.0 — 2026-12-22

`friction` and `ask` can run on Claude. `search` can stay off Ollama. `friction` starts its own Ollama. Every default
stays as it was: nothing changes until you set a variable.

**New: `friction` and `ask` can run on Claude.** The question: can these two run without the memory of a local model?
`GOPOLA_FRICTION_MODEL` and `GOPOLA_ASK_MODEL` (or `--model` on one command) take `local` (the default), `claude`
(Haiku) or `claude:<model>`. The call goes through your own `claude` login. No local model loads. A run costs usage of
your Claude plan and no memory.

**What each one sends to Claude.**
- `friction` sends the stored text of each typed prompt that it scores, 20 prompts to a call, as JSON on standard
  input. It loads no d3 and no classifier. The list ranks by the model's score.
- `ask` makes two calls. The first sends the question and the text of the 8 hits. For a turn, that is 600 characters
  of its prompt and 600 of its last text block. For any other hit, it is the snippet. The second call sends the
  sentences of the one turn that `ask` cites, each of 600 characters or less. An answer of `not found` costs one call.
  A question makes at most 10 calls. It makes one for the hits, up to 8 more when it asks again about the hits, and one
  for the sentences.

**What gopola checks in each answer.** Each call asks the CLI for a fixed answer shape (`--json-schema`). Haiku put 3 of 24
answers in a code fence before the call asked for a fixed shape. gopola checks the count, the ids, duplicates and the 0-to-1
range of the scores. When an answer has the wrong shape, `friction` asks again, one prompt at a time. `friction` marks a
prompt whose answer still has the wrong shape, and does not ask about it again until its text changes.

`ask` asks again, one hit at a time, when its answer about the hits has the wrong shape. It does not ask again about the
sentences. When that answer has the wrong shape, the sentences have no score. `ask` then cites the turn with no key
sentence. `ask` gives a hit whose own answer still has the wrong shape no score, so the hit cannot be the answer.

Each call also tells the CLI how many items it holds, so the CLI checks the count, the ids and the range itself. A call
that scores also sets `CLAUDE_CODE_MAX_OUTPUT_TOKENS` to 1024 plus 100 for each item. A reply that runs on then ends at
that limit (claude 2.1.353, seen with the limit at 64). gopola counts it as a malformed answer.

A prompt can lead the model away from the shape, so that the CLI stops after its own retries (the subtype
`error_max_structured_output_retries`). gopola reads this as an answer with the wrong shape, not as a failed call. The
usage line counts that call and its cost.

A prompt can also make the call fail, for example when the reply runs on past the 90 s limit. When the call of 20 prompts
fails, `friction` asks again, one prompt at a time. A single call that fails waits. `friction` marks its prompt only when
a call after it answers. That call is the single call of a later prompt, or a control call. An answer before the failure
does not count, because the service can fail in the middle of a chunk.

`friction` does not ask about a marked prompt again until its text changes.

A control call is one call on a fixed sentence that gopola writes. It never holds text from a session. `friction` makes
a control call in three cases. Two single calls fail in a row. The last single call of a chunk fails. The one call of a
chunk of one prompt fails.

The usage line counts the control call. `friction` does not store its score.
- When the control call answers, the service works. `friction` marks the prompts of the failed calls and continues.
- When the control call fails, the cause is an outage or a lost login (not logged in, no connection). `friction` stops
  the run as `failed`, keeps the answers that landed, and marks none of the prompts whose calls failed after the last answer. A failure names the CLI's own text. When the
  CLI gives none, it names the `subtype` of its answer.

The cost has a limit. An outage that starts with a chunk costs 4 calls: the call of the chunk, two single calls and the
control call. An outage that starts after k answers costs k + 4 calls. A
chunk in which every prompt fails costs 31 calls at most: the call of the chunk, 20 single calls and 10 control calls.
The same rule holds when the call of the chunk gave an answer with the wrong shape.

One case stays open. If the network drops and comes back within seconds around one single call, `friction` can mark that
one prompt for good. Each such drop costs one prompt.

`ask` makes no control call, because a question makes 10 calls at most. `ask` asks again about its 8 hits as before. A hit
whose own call fails gets no score.

The question fails with the reason in three cases. Two single calls fail before a hit has answered. There is one hit, and its call fails. A single call fails after an answer with the wrong shape.

`ask` stores nothing, so a hit with no score is lost for that question only. If the network drops in the middle of a
question, the question can end as `not found` in place of an error.

When a call fails, the run keeps the answers of the calls before it. A run on Claude needs no memory check, so `friction`
runs on Claude off macOS too.

**The threshold and the usage.** `ask` needs a not-found threshold for its model. Haiku's is 0.85, fitted on 2026-12-22.
`ask` refuses any other `claude:<model>`, before it searches or calls, until `eval ask --model claude:<model>` measures
one.

Every output of a Claude run names the model ids that the CLI reported. It also gives the usage and the cost by the
CLI's own figures. `ask` prints this on stderr and adds `model` and `usage` to `--json`. `friction` prints it under its
list and adds the same keys to `--json`. `friction --auto` reads `GOPOLA_FRICTION_MODEL` only, so set it where the hook
runs. `friction --auto` refuses `--model`.

**Measured** on the eval sets. The report is `docs/research/model-choice/2026-12-haiku-vs-local.md`, dated 2026-12-21
and 2026-12-22.
- `friction`: 224 prompts, 30 corrections. Haiku alone gives an average precision of 0.651 to 0.690 in three runs. The
  local FR-3 gives 0.682. Each call of 20 prompts costs 0.00086 USD by the CLI's estimate.
- `ask`: 34 questions in 68 phrasings, 60 with an answer. Haiku gives the right first turn on 28 of 60, against 20 of
  60. It gives 53 of 68 good outcomes, against 44. It gives 6 wrong first citations, against 3. The median time of a
  question is 11.7 s against 1.8 s, and a question costs about 0.0017 USD.

On your own login, these figures are usage of your plan, not a bill. No default changed. You decide from these numbers.

**New: `eval ask --model` and `eval friction --model`.** They measure a Claude model on an eval folder, as the local
runs measure the local models. Each prints the model's usage as its last line. An eval that stops prints where it
stopped and what it spent, on stderr. `eval ask` fits the threshold for the model that it measures. It refuses
`GOPOLA_SEARCH=words`.

`eval ask` also counts the hits and the sentences that have no score, in its report and in `--json` (`unscored`). It
prints no text.

`eval friction` with Claude prints the model's own row. When Ollama answers, it also prints the classifier and FR-3,
with the model's scores in place of d3's. It does not start Ollama for this. The done line judges the model's average
precision alone. When the classifier fails, the table still prints and the exit code is 1.

**New: `GOPOLA_SEARCH=words`.** `search` and `ask` use word search only and never contact Ollama. `--meaning` on the
command line still wins. Unset or empty keeps words and meaning. gopola refuses any other value.

Meaning search stays
local, because Anthropic offers no model that makes embeddings. `doctor` prints the three settings in one `models:`
line.

**New: `friction` starts its own Ollama.** In local mode, when Ollama does not answer at `GOPOLA_OLLAMA`, `friction`
starts `ollama serve` from your `PATH`. It does this only when at least 8,467 MB of memory is free. `GOPOLA_OLLAMA_BIN`
names another program.

`friction` reads the free memory with `memory_pressure -Q`, and `GOPOLA_MEMORY_PRESSURE` names
another program for that. It waits up to 30 s for the server. When the run ends, it stops that server, and only that one.

With less memory, or with no `ollama`, the run is `skipped` with the reason and exits 0. A later run picks the session
up. `friction` starts nothing when no prompt needs a score. It never starts an Ollama that is off this Mac, and it
never stops one that was already up. A gopola that you stop with Ctrl-C leaves the server that it started: stop
that server yourself.

**Changed: `summarize` sends the digest on standard input** and reads `claude`'s JSON answer. The digest no longer
shows in the process list. `GOPOLA_CLAUDE` still names the program that every Claude call runs. When a call fails, the
error gives the CLI's own text if its JSON says `is_error`. When you log out, `claude` 2.1.353 says `Not logged in ·
Please run /login` this way.

Otherwise the error gives the first line of stderr, or the first line of plain output that does not start like JSON, or
fixed text. An error never shows what the model answered.

## 0.21.1 — 2026-12-03

A fix release. After updating, run `gopola index`, `gopola embed` and `gopola ask --setup` once each (the first two are
explained below).

**Fixed: a turn kept only its last text.** `search` and `show` missed what a reply said before its last text block: a
concession, a first answer. Every block is kept now. `recent`, `timeline` and `summarize` still show the last record's
text as the closing line. `ask` still scores and quotes a turn by its prompt and closing block. On the whole reply,
its eval fell to 17 of 60 right first turns and 9 of 27 key sentences (rule A). On the closing block, it gave 20 of 60
and 17 of 29. Against 0.21.0, it gave 3 wrong first cites (was 2) and 44 of 68 good outcomes (the same). The eval
searches only turns from before 2026-11-16, so the extra wrong cite comes from 0.21.1's search, which now reads every
block of a reply. The median time was 1.79 s (was 1.83 s), and the slowest question took 12.30 s (was 10.98 s). 0.21.1
reads every transcript once more (schema 11): run `gopola index` once after updating (about 40 s on 470 transcripts).
If you leave it to the hooks, each of the first prompts waits up to 15 s for it, and the first session may start with
no start block. Then run `gopola embed` (a few minutes): it embeds the start of each reply, and for a reply with several blocks that
start is now the first block.

**Fixed: `summarize` never stored a summary.** `claude -p --bare` reads only an API key, never your login, so it
failed with `Not logged in`, and gopola printed only stderr, which was empty. `summarize` now runs
`claude -p --safe-mode`, which uses your own login, and gives the call 90 s. When it gives up, it ends the whole process
group that it started. A failed or timed-out `--auto` run is recorded, and `doctor` shows it until the next summary is
stored. In a hook the call gets what is left of 110 s after the `index` run, at most 90 s, and is not started with
under 15 s left (that is a recorded failure too). The digest is redacted for secrets before it is sent. Now that it works,
each long session costs one Sonnet call per 20 turns and one at its end. Ctrl-C on a
`summarize` that you ran by hand ends gopola but not the one call that it started.

**Fixed: wrong or unsafe output.**
- `handback` and `dispatches` took the harness's "has not reported yet" notice for a report.
- `weight` printed zshguard's `env-dump`, `pipe-exit` and `destructive` rules as `?`; it knows zshguard 0.16.0's names.
- Twenty commands, and gopola's own error line, printed terminal escapes from transcripts, commits, files and model
  summaries as they were. Every command now writes control, bidi and invisible characters out as `\u{…}` (emoji
  presentation selectors U+FE0E and U+FE0F, the two joiners and the soft hyphen stay, because they shape text; the
  selectors U+FE00 to U+FE0D are always written out; a run of selectors, joiners and soft hyphens, and a joiner after
  an ASCII character, a space or a braille blank, are written out, because they can carry hidden data). Every `--json` document
  writes them as `\u` escapes, so a script reads back the stored text unchanged. `ask --json` is the exception: its
  answer already holds the written-out text (`\u{1b}` as six characters), so `jq -r` prints it safely.
- `show`, `summarize` and the other commands that take a session prefix read `%` and `_` as wildcards. The prefix is
  plain text now.
- A session id or a time with a non-ASCII character could panic; ids and times are cut by characters now. A search row
  is deleted by an exact id range, not by a pattern.
- `gopola search help` and `gopola ask what version …` ran the `help` and `version` commands. They are commands only as
  the first word now, and `--` ends the flags. `search` and `ask` refuse a flag they do not read (exit 2, naming it);
  to look for a word that starts with `-`, put it after `--`.
- `ask --setup` failed on a data path with a backslash or a newline.
- `ask` scored sentences that it never printed; it scores them only for the turn that it cites.
- `eval ask`'s sentences error did not name its entry.

**Changed (security): session text stays on this Mac.** `GOPOLA_OLLAMA` must name this Mac (`localhost`, an address in
`127.0.0.0/8` or `::1`). A remote server is used only when `GOPOLA_OLLAMA_REMOTE=1` is set and the address starts with
`https://`; gopola now carries TLS for that case (ureq's rustls with the system trust store: macOS's own, or the system's on Linux). Otherwise it refuses and
says why, and `doctor` names a remote host. A name that resolves to this Mac, such as an `/etc/hosts` alias, counts as
remote. Any message that names the address prints only its scheme, host and port, never a password or token: put
credentials in the address percent-encoded (`%2F` for `/`, `%40` for `@`), or an unescaped `/`, `?` or `#` ends the host
and the `@` after it makes the address unreadable: gopola refuses it and prints none of it.

**Changed (security): `ask` checks its model.** `ask --setup` checks the model file's sha256 and writes
`<model>.checked` (the file's size, mtime and inode); every `ask` compares them before it loads the file, and refuses a
file that has changed, naming `gopola ask --setup`. A setup that finds the wrong hash also removes an older stamp. After
updating from 0.21.0, the first `ask` asks for one `gopola ask --setup` (about 2 s; nothing is downloaded).

**Changed: `cargo audit` is clean.** `Cargo.lock` takes `cookie` 0.18.3, `url` 2.5.9 and `form_urlencoded` 1.2.3.
Neither crate was compiled into gopola. A source-scan test now fails on a raw JSON print or a bare-variable print in
`src/`, so a command added later cannot skip the written-out characters.

## 0.21.0 — 2026-11-18

**New: `ask`.** The question: what did we decide about X, answered in one command and without a chat model? `search`
lists hits and leaves the reading to whoever asked. `ask <question>` searches all projects (unless `--project` is
given), has a local reranker (Qwen3-Reranker-0.6B, in the process through llama.cpp and Metal) read the 8 best hits,
and prints the turn that answers it and its key sentence, or `not found`; `--json` gives `found`, `ref`, `session`,
`turn`, `sentence` and `score`. macOS only. `ask --setup` downloads the model once (639 MB, from a pinned Hugging Face
commit with the system curl, checked by size and sha256 before it is placed beside the database). `ask` holds about
1.3 GB at peak (1,344 MB measured) while it runs and frees it on exit. On macOS the build now also needs CMake (the Xcode
Command Line Tools were already needed), because it compiles llama.cpp; Linux needs neither.

**New: `eval ask --dir <folder>`.** The question: how often is `ask` right, and what does a wrong answer cost? It scores
every phrasing of every question in an eval folder: right first turn, wrong first cites, good outcomes (the gold turn,
or `not found` when nothing answers), invented refs and the key sentence, with time and peak memory, each phrasing
judged at a threshold fitted on every other question. It prints refs and numbers, never a turn's words.

**Measured** on 34 questions in 68 phrasings, leave-one-question-out: the right first turn on 20 of 60 answer
phrasings; 2 wrong first cites; 1 of 8 phrasings with no answer was given a citation; 44 of 68 good outcomes; 0
invented references; the key sentence right on 18 of 31. Search plus reranking took a median 1.83 s, 90th percentile
3.34 s, slowest 10.98 s; peak memory 1,344 MB; the model loads in 0.58 s.

**Kept: a top hit that is not a turn gives `not found`.** The other rule, answering with the best-scoring turn among the
hits, scored 39 good outcomes minus wrong citations; `not found` scored 42. The threshold is 0.99659204, and the key
sentence is the best of all sentences, which scored the same 18 of 31 as the length filter and above the quote filter.

**Changed: the embedder asks Ollama to keep its model loaded for 30 minutes** after each request, so a search within 30
minutes of the last one finds it loaded. gopola's own HTTP calls still go only to `GOPOLA_OLLAMA`; the only other
download is `ask --setup`'s. The macOS binary now includes llama.cpp and ggml (MIT); the README carries their licence.

**New: `friction`.** The question: which of my prompts were me correcting a session, without reading every transcript?
`friction --since <date>` (or `--session <prefix>`) scores each prompt you typed in two ways and lists the likeliest
corrections first. d3 (`d3:4b-nvfp4`) is asked through the local Ollama's `/v1/systemone` whether the prompt corrects the
assistant. A classifier, trained on the labels you have confirmed over the prompt's embedding, is the second score; the
list ranks by the mean of the two ranks and shows both. The classifier stays off until the confirmed labels hold a
correction and a prompt that was not one. `--import-labels`, `--label`, `--confirm` and `--pending` keep those labels in
the new `labels` table (schema 10, with `scores` for d3's scores), and a label recorded with `--label` never replaces a
confirmed one. Scoring reads the Mac's memory pressure before each prompt and stops at level 4 (critical) only, because
level 2 is normal on a Mac in daily use; d3 is about 4 GB loaded and up to about 6.4 GB at peak, and a run stopped after a d3 call asks Ollama to free it, records
itself as deferred and is picked up again by the next run. macOS only: elsewhere a run records `friction-skipped`.

**New: `friction --auto`, a SessionEnd hook.** It starts the ended session's scoring as a separate background process and
returns at once, so a slow or deferred run never holds up the end of a session; the detached run also scores up to five
earlier sessions that were deferred or failed in the last 7 days. `doctor` now expects the hook (SessionEnd has three of
gopola's hooks) and has a friction line: the deferred and failed runs of the last 30 days, and the ended sessions whose
prompts are still unscored, with the `friction --since` command that scores them and its cost.

**New: `eval friction --dir <folder>`.** The question: how well does friction find the corrections, and is that enough
to read only the top of its list? It scores d3, the classifier (each session's prompts by a model trained on all the
others) and their mean rank on a labelled folder: average precision over all prompts and over the committed prompts
alone, the corrections found in the top 20 per 100 prompts, and the flags at a score of 0.5 with their precision and
recall. The done line is an average precision of 0.6 for the mean rank of the two (FR-3, the name the report prints).
It prints ids and numbers, never a prompt's words, and opens no database.

**Measured** on 224 prompts from 19 sessions with 30 corrections (borderline counted as not a correction), each
session's prompts scored by a classifier trained on the other sessions: average precision 0.675 for the mean rank of the
two (0.715 on the 133 committed prompts), against 0.535 for d3 alone and 0.645 for the classifier alone; the top 45
prompts held 23 of the 30 corrections. The run took 115 s with d3 loaded (4.0 GB in Ollama). The Mac's memory pressure
stayed at normal or warn (level 1 to 2, never critical) during the run and during a real session's end, whose prompt the
detached run scored before Claude Code had exited.

**Fixed: three faults from the security and final reviews.** The question: can the text of a session change what `ask`
cites, and can a command download unasked? A turn that held a chat-control marker such as `<|im_end|>` reached the
reranker as a real marker; the question and the turn's text are now read as plain text, and plain text scores exactly
as before. `rusqlite` is 0.41, which bundles SQLite 3.54: the 3.53 before it could return uninitialized memory from a
database opened together with a crafted `-wal` file (RUSTSEC-2026-0459). `gopola ask what does --setup do` started the
639 MB download; `--setup` with question words now exits 2 and names both forms.

**Fixed: five faults in `friction`.** A run killed after a hand-typed prefix (`--session abcd1234`) left a
`did not finish` row that the catch-up retried at every session end for 7 days; the catch-up now reads each row's
scope as the one session it names, leaves a prefix that names none or several alone, and records a `friction-failed`
row when it cannot read the rows. `--import-labels` refuses a file that gives one turn two different labels under two
keys (a prefix and the full id), naming both. The eval's done line shows the
average precision that it judges, to four decimals (the table rounds to three, so 0.5996 read 0.600 above a fail), and
a label entry that is not an object names its id. `doctor` counts the sessions skipped, not time windows.

## 0.20.0 — 2026-11-14

**New: `handback --since <time>`.** The question: what did a fixer report across a whole fix round? `handback` prints
the last report only, so a fixer resumed with SendMessage lost its earlier reports. In tessera session 465b838a, a
round's re-review got the fixer's follow-up and not the fix wave's report. `--since` prints every report at or after a
UTC time, oldest first, each under `--- hand-back <time> ---`; `--json` gives `{agent, handbacks: [...]}`. ledger
0.25.0's `rereview-prompt` calls it.

## 0.19.1 — 2026-11-13

**Fixes from 0.19.0's review.** `weight --agents`, `commands` and `hooks` read a Workflow's agents
(`subagents/workflows/wf_<run>/agent-<id>.jsonl`) beside the session's other subagents; before, a session that ran a
Workflow showed none of their calls. `weight --agents` on a Copilot session says on stderr that it reads Claude Code
subagents only, where it was dropped without a word. `skills` logs as hits only the names with a call or a `/<name>`
turn, so a query whose names were never called is logged as finding nothing. `codex-hook --install` names the file it
could not write (a `hooks.json` link into a missing folder printed only "No such file or directory").

## 0.19.0 — 2026-11-13

**New: `weight --agents`.** The question: how big is each subagent's first call, by agent type? `weight` on a
subagent's transcript printed "no model calls with usage recorded", so the sizes were read with a hand `jq`, three
times in one session. `--agents` adds one row per subagent: calls, the first call exactly, median and maximum context,
output, and the agent's type and description from its `.meta.json`. `weight` also measures a subagent transcript
given by its path.

**New: `commands --no-output`.** The question: can a session's commands be kept when their output holds a secret? Both
views always printed the output, so the commands were read with `jq` over the transcript. `--no-output` prints none, in
both views.

**New: `skills [<name>...]`.** The question: how many times was a skill really called? A hand `search | rg -c` stopped
at 10 rows without `-n 1000`, missed calls whose search snippet showed another match, and counted a command that
only quoted the words. `skills` counts the Skill calls in the index by name, in all projects: calls (a turn counts
once), sessions, `/<name>` turns apart, first and last date, and projects.

## 0.18.3 — 2026-11-13

**Fixes from review.** `doctor` reads Codex's `config.toml` as TOML, so a `SessionStart` hook written as an inline
table counts as wired, and a lone `[[hooks.SessionStart.hooks]]` (a table, not the list of matcher groups Codex reads)
does not. `codex-hook --install` writes through a `hooks.json` link whose target does not exist yet, keeping the link.
A Codex read path that is relative and has no `cwd` is dropped (it named no file), and only a `file://` cwd is
%-decoded. New tests: the `sessions/` copy of a rollout wins over its `archived_sessions/` copy, and the title query is
the one that reports a bad row. New dependency: `toml` (parse and serde only).

## 0.18.2 — 2026-11-13

**New: release binaries are built in the public repo.** A binary built on a Mac named a private commit, so nobody could
check it against the public source. `release.yml` now builds macOS arm64 and Linux musl binaries from a `v*` tag,
stamps `--version` with the public commit and its date, attests build provenance, and publishes the binaries with
`SHA256SUMS`. The README shows how to verify them.

## 0.18.1 — 2026-11-13

**Fixes from review.** Codex ignores declined file changes, reports compressed rollouts that changed after indexing,
checks the actual SessionStart hook, preserves symlinked hook files, and cleans failed temporary writes. Index row
conversion errors are surfaced. Copilot weight no longer counts numbered Markdown links as zshguard rules and
recognizes `git-grep-escape`.

## 0.18.0 — 2026-11-12

**New: `weight` for Copilot CLI sessions.** Copilot write seats need to be tuned from real runs, not test runs. `weight`
now reads a Copilot session's `events.jsonl` by indexed session id or direct path, and prints one record per session
with one segment per start and resume. It reports model calls, credits, token usage, Git state and commits, wall time,
tool counts, and refusal sources without exposing prompt, reasoning, file, tool-argument or error content. A resume
keeps the original start's credit cap. `--json` includes the full call array; `-n N` opts into the call table in text.
Claude Code's `weight` output is unchanged.

## 0.17.0 — 2026-11-12

**New: gopola reads OpenAI Codex CLI sessions.** The question: after a session in Codex, can a Claude or Copilot
session in the same repo see what it did, and can a Codex session see what the others did? Neither could; to gopola, a
Codex session did not exist. `index` now reads each Codex rollout (`~/.codex/sessions/…/rollout-…-<id>.jsonl`, or
`$CODEX_HOME`; CLI 0.167.0 seen), turning prompts, replies, the commands Codex records for each one it runs, the files
those commands read and the files its `apply_patch` edits into turns. These go in the same project as Claude's and
Copilot's sessions from that directory. `search`, `show`, `recent`, `file`, `timeline` and `digest` cover them, and each
one is marked `codex`. The title is the name Codex gives the session. A resumed session grows in place, a fork is its own
session, and a subagent's rollout gets a row with no turns.

**New: Codex sessions survive Codex's housekeeping.** A rollout Codex compresses (`.jsonl.zst`) or moves under
`archived_sessions/` keeps its one row and its turns. gopola's archive keeps its own copy in `archive-codex/`, which
`index` reads once Codex has deleted the rollout.

**New: `codex exec` runs are folded, per harness.** They are indexed, but `recent` counts them on the scripted line:
`+ 2 scripted Copilot runs, 1 scripted Codex run, last …`. `commands`, `dispatches`, `weight` and `hooks` refuse a
Codex session (they read Claude Code's records only), as `context` does (it reads Copilot's), rather than printing
nothing.

**New: `gopola codex-hook`, Codex's `SessionStart` hook.** A Codex session you start opens with the recent block, given
as `hookSpecificOutput.additionalContext` at `startup` and `resume`, and not after `compact` or `clear`. In a
`codex exec` run it says nothing: a probe on 2026-11-12 found an exec run's hook a child of `codex exec say hi`, so the
hook checks its `codex` ancestor's subcommand, after any root options (`codex -c k=v exec …`).
`gopola codex-hook --install <bin>` adds the hook to Codex's `hooks.json` and keeps every other handler there.
`install.sh` runs it when `~/.codex` exists. Codex asks you once, in its interactive UI, to approve a new hook.

**New: `doctor` reports Codex.** When the Codex folder exists: whether the hook is wired (in `hooks.json` or
`config.toml`), record types gopola does not know, lines it cannot read, the sessions by CLI version, and rollouts that
grew since the last index. The unknown types are kept per harness in `meta` (`codex_unknown_types` beside
`copilot_unknown_types`).

## 0.16.3 — 2026-11-11

**Fixed: a renamed Copilot field went unnoticed.** The question: if Copilot renames `content` in `user.message`, would
anything say so? Every such line was skipped by `index` without a word, and `doctor` named only unknown record types.
`doctor` now counts, per session, the complete lines gopola cannot read ("Copilot lines gopola cannot read: 2 in
c1000000"); a last line still being written is not counted.

**Fixed: a Copilot hook with a space or a quote in its bin path did not run.** `install.sh` wrote the bin path into the
hook's command unquoted. The bin folder is now shell-quoted (`'<bin>'/gopola copilot-hook`); an existing hook file is
rewritten once by the next install.

**Fixed: four smaller Copilot reader faults** from the reader's final review. Only prompts, replies and file edits need a timestamp: a record type
gopola ignores is ignored without one (it counted as unreadable), and a `session.start` or a title without one is now
read. A database error while checking whether a session is a
Copilot one is an error, not "not Copilot". `recent` no longer drops the only listed session to make room for the
fold line. `doctor` no longer calls a Copilot folder stale forever when the index skips it (its first line is not
`session.start`).

**Changed: no private project names in the code, tests or CI.** Fixtures and comments use neutral names, ahead of a
public release. `docs/reference.md` describes the database's tables (it was only in an internal document) and what an
empty `GOPOLA_COPILOT_PARENT_ARGS` means.

## 0.16.2 — 2026-11-11

**Fixed: a Copilot session counted itself in its own opening list.** The question: why did the owner's session
55055b3e open with "2 scripted Copilot runs" when only one had run? The hook fires at the first prompt, about 3 s
before Copilot's title call, so the session was indexed as scripted and folded into its own line. `recent` takes
`--exclude <session-id>`, which leaves one session out of the total, the list and the scripted line, and
`copilot-hook` passes its `sessionId`.

**Fixed: `index --full` filed a moved checkout's Copilot sessions under the old path.** The question: after `gopola
moved`, why did a rebuild put Copilot sessions back under the old project? A rebuild deletes the rows, and the launch
dir read again from `session.start` did not go through the moves, as Claude's folder names do. Now it does: the old
path, a path under it, or a `-wt` worktree beside it becomes the new one.

**Fixed: `doctor` kept naming record types gopola has since learned.** The question: is the "record types gopola does
not know" line still true? The row that holds them is never cleared, so a type added to the reader stayed listed.
`doctor` now leaves out every type the reader knows.

**Fixed: `install.sh` could leave a wrong Copilot hook file.** The question: does the hook file run the gopola just
installed? A file that named another bin was left alone, a relative bin was written relative, and a `"` or `\` in
the path broke the JSON. The bin is made absolute, the path is escaped, and the file is rewritten whenever it differs
from what the run would write ("wrote", or "left … alone, unchanged").

## 0.16.1 — 2026-11-11

**Added: `gopola context <session> [--grep <text>]`.** The question: did the owner's rules reach a Copilot session's
prompt? Nothing showed what a Copilot session's model was told without a hand-written script over `events.jsonl`. Now
the command prints a Copilot session's system prompt, instruction updates and hook context in session order, and
`--grep` counts a text per part. On the owner's session 55055b3e it found gopola's block in the `sessionStart` context
(`1 match` for `# gopola:`) and `0 matches` for `docs/board.md` anywhere. A Claude Code session is refused: its
transcript holds no system prompt.

## 0.16.0 — 2026-11-11

**Added: GitHub Copilot CLI sessions.** The question: after working in Copilot CLI for a while and switching back to
Claude Code (or the other way round), what did the other session do, and why does a new Copilot session start
without the list a Claude session gets? gopola knew only Claude Code's transcripts, and Copilot's `copilot -p` runs
(reviewers, trials, probes) were most of the Copilot sessions on the machine.

- `index` reads `~/.copilot/session-state/<id>/events.jsonl` (`COPILOT_HOME`) into the same tables, so `search`,
  `show`, `recent`, `file`, `timeline`, `digest` and the archive cover Copilot sessions. A Copilot session is filed
  under the project of its launch directory, the same rule as a Claude session. Copilot sessions keep their CLI
  version, and `recent`, `show`, `search` and `file` mark them `copilot` (`--json`: `harness`, `scripted`).
- **Scripted runs are indexed, and `recent` folds them.** A session on CLI 1.0.105 or later with no title call is a
  `copilot -p` run. `recent` and the session-start block show them as one line per project (`+ 6 scripted Copilot
  runs, last …`); `recent --all` lists each one. A project with only scripted runs still gets the line.
- **`gopola copilot-hook` and a Copilot `sessionStart` hook.** `install.sh` writes `~/.copilot/hooks/gopola.json`
  when `~/.copilot` exists, so a new Copilot session opens with the recent block. The hook finds a scripted run from
  the `copilot` parent process's arguments (`-p`, `--prompt`) and then says nothing, and it always exits 0.
  Checked on CLI 1.0.107: the hook ran in a `copilot -p` run and its `additionalContext` reached the model.
- **The archive keeps Copilot sessions** in `archive-copilot/` (`events.jsonl` only).
- **`doctor` has three Copilot lines:** the hook is wired, record types gopola does not know (a Copilot update that
  changes the format shows here instead of silently shrinking the index), and the CLI versions seen.
- **`commands`, `dispatches`, `weight` and `hooks` refuse a Copilot session** (`weight` also refuses a path under the
  Copilot folder) with a message, instead of printing nothing. Reading Copilot's tool records for them comes later.

## 0.15.3 — 2026-11-11

**Changed: a closed pipe ends gopola through a silent panic, not SIGPIPE.** 0.15.2 restored SIGPIPE's default, so
the process ended at once and skipped its cleanup. In other tools that cleanup restores files or releases a lock.
Now gopola ignores SIGPIPE, as Rust does by default, and a panic hook prints nothing for the "failed printing to
stdout" panic only. The panic unwinds, so every cleanup runs, and stderr stays empty. A check program with a cleanup
on drop, run into a closed pipe, wrote 0 bytes to stderr and ran its cleanup.

## 0.15.2 — 2026-11-10

**Fixed: a closed pipe made gopola panic.** `gopola hooks 49973e08 --json | head -c 100` printed "failed printing to
stdout: Broken pipe" and a panic, and every command could do the same. Now gopola stops without a message when its
reader closes, as other Unix commands do.

**Fixed: `index` follows a renamed transcript folder.** When you move a checkout, you can also rename Claude Code's
folder for it, so that `claude --resume` finds the sessions from the new path. `moved` refiled the sessions, but each
row kept the old transcript path. Readers then needed the archive copy, and failed until the archive had one. Now
`index` records the new file when the old one is gone. Found on 2026-11-10 when a checkout moved: one row was fixed
by hand. On a copy of the real database with that row put back, `index` changed that row only.

## 0.15.1 — 2026-11-10

**Fixed `hooks`: a block with a JSON reason has no command.** A command hook that exits 2 leaves
`[<command>]: <stderr>`. A hook that blocks with a JSON reason leaves only the reason, and that reason can start with a
bracket: `[Fact-Forcing Gate]\n\n…` or `[Fact-Forcing Gate] (denial #4 …`. 0.15.0 read the bracket as the command in
the first form and failed to read the second form. Now only `]: ` on the first line ends a command. Found on the
first run of the installed 0.15.0 against this session: 4 of its 8 gate blocks matched `--grep Fact-Forcing`.

## 0.15.0 — 2026-11-10

**Added `hooks`:** each hook run of a session and its subagents, with its time, hook, status, duration and
command. The stderr, the reason for a block or the message is under the row; `--head N` adds the output. The
question: "which hooks ran in that session, and did any fail or block?". On 2026-11-09 (session 49a0f556) the checks
after the rename got the answer twice with `rg -o … | sort | uniq -c` over the raw transcript.

gopola reads six attachment types and two block records. A block has no attachment: only the tool result
(`PreToolUse:Bash hook error: [<command>]: <reason>`) or a `Stop hook feedback` record holds it. Before the release,
gopola ran on three real sessions. In each, the rows were the hook attachments plus the blocks in user records:
1,078 + 20, 15,823 + 41 and 401 + 8. The copies of a request (`api-request-blob`) repeat old blocks, and gopola does
not count them.

Not built: a search across sessions, a stored table, and `stop_hook_summary` (it repeats the rows of the Stop hooks).

## 0.14.0 — 2026-11-09

**Added the archive:** gopola keeps a zstd copy of every transcript, subagent transcript and saved output in
`archive/` next to the database, once a file has gone an hour without changes and again whenever it changes.
`index` does it at most every 10 minutes; `gopola archive` does it now. `commands`, `weight`, `dispatches`,
`handback` and `index` read the copy once Claude Code has deleted the original. On this machine the first pass
copied 4,387 files, 8.4 GB into 1.1 GB, in 39 s.

Why: Claude Code deletes transcripts after `cleanupPeriodDays` (30 by default). On 2026-11-09 the index went back
to 2026-08-20 but the oldest transcript left was from 2026-10-10, so `commands`, `weight` and `dispatches` knew
nothing before 10 October.

**Changed:** `index --full` rebuilds from the archive's copies and keeps every session it cannot read again, where
before one rebuild dropped every session whose transcript was gone.

## 0.13.0 — 2026-11-09

**Added a PostToolUse hook on edits:** `gopola index --quiet`, in the background, after each `Edit`, `Write`,
`MultiEdit` or `NotebookEdit`, so another session's Read hook learns of an edit when it happens, not at this
session's next prompt.

Why: the Read hook only knew of edits up to the editing session's last prompt. Edits only, because indexing after
every tool call was measured at about 5.5% of one core at a heavy user's peak.

**Changed:** the database waits up to 5 s for a lock, so hooks indexing at once in several sessions queue instead of
failing with "database is locked". `doctor` checks each hook under its own event (before, a hook string anywhere in
the settings passed for any event), checks PostToolUse, and reads the settings and the skill from
`CLAUDE_CONFIG_DIR` when it is set, as `install.sh` does.

## 0.12.0 — 2026-11-09

**Renamed recall to gopola** (Setswana: "to remember"). The crate, the command, the skill and every message say
gopola. `RECALL_*` settings are now `GOPOLA_*`, and the default database is `~/.local/share/gopola/gopola.db`; the
old names are not read, so move the database by hand.

Why: the `recall` crate on crates.io belongs to another Claude Code tool, which also installs a `recall` command.

**Added `moved`:** `gopola moved <old path> <new path>` keeps a moved checkout's history under its new path (see
[Projects](docs/reference.md#projects)).

Why: moving the checkout for the rename split its history in two, and `authored` and `blame` ran git in a folder
that was gone.

## 0.11.0 — 2026-11-06

**Added `dispatches`:** each `Agent` and `SendMessage` call of a session, with the agent it reached, whether a
hand-back came, and the whole brief.

Why: to resume a set of stopped builder agents, two sessions rebuilt a `jq` over the transcript to get each brief,
then ran `handback` once per agent. Replayed over 218 sessions (1,786 `Agent` and 945 `SendMessage` calls) with no
failures.

Not built: subagents' own dispatches (none seen), Workflow agents (they are not `Agent` calls), and replies to a
message sent to another session (those are in the other session's transcript).

## 0.10.0 — 2026-11-05

**Added `commands`:** a session's or a search's Bash calls in full, with time, status and output, subagents
included. Reads transcripts at query time; the index and its schema do not change.

Why: "how did that session start Docker?" took four commands and two hand-written `jq` programs.

**`weight`: idle compactions.** Each compaction now shows the quiet before it and its duration, marked `idle` at 5
minutes or more. Why: a compaction at 367k was read as a size limit; the session had been idle for 50 minutes.

**`weight`: `/clear` chains.** A transcript that is part of a chain prints one row per part. Why: `weight` showed
only the transcript before the first `/clear` of a background job with 11 parts.

Not built: matching on output text; tools other than Bash; a chain split across two folders; a sum over a chain's
parts (a forked job's copied records would count twice).

## 0.9.0 — 2026-10-26

**Added `import`:** a cloud session's transcript from a file or `<ref>:<path>`, filed under the current repository,
and the export step for a cloud session's brief.

Why: a cloud session never appeared in `search`, `weight` or the session-start block, so its retro could not start.
Reading events through the cloud session API was rejected: the endpoint is undocumented and needs the claude.ai
credentials. `claude --teleport` covers sessions that never exported.

Not built: a call to the events API; an `import --teleport` (a model call and a branch checkout); automatic
fetching of `transcript/*` branches; a list of cloud sessions.

## 0.8.0 — 2026-10-19

**Added `tools --programs`:** counts the programs that Bash commands ran, not just Claude Code's own tools. Why: to
find out which command-line tools sessions actually use.

## 0.7.0 — 2026-10-14

**`blame` ignores whitespace by default** and gains `--ranges`. Why: a re-indent took lines away from the session
that wrote them, and the counts had to be corrected by hand several times in one session.

**Two clones with one name are two projects.** The clone with the shorter path keeps the plain name; the other is
`<parent>/<name>`. Run `gopola index --full` to rename sessions already indexed.

Not built: renaming old rows without a full rebuild; a rule for three clones at the same depth; a `--project` alias
for the old shared name.

## 0.6.0 — 2026-10-14

**Added `authored` and `blame`:** which commits on a ref came from Claude Code sessions, and their surviving lines.

Why: to simplify the code sessions wrote, it had to be separated from hand-written code, which git cannot do. Done
by hand twice in a few minutes, the first attempt matched nothing (BSD `sed` has no `\s`) and the second kept
teammates' commits.

Not built, on purpose: evidence from Edit and Write (wrong for edits made through Bash); subagent transcripts;
`blame -M` and `-C`.

## 0.5.0 — 2026-10-14

**Added `handback`:** prints a subagent's last report from the parent session's transcript. Why: 5 of 11 agents in
one plan returned their report as a final message and wrote no file, so the controller retyped each one.

Not built: every report of a resumed agent (the last one is printed); a search over reports (`search` already
indexes replies).

## 0.4.0 — 2026-10-13

**Meaning search through local Ollama:** `embed`, and `search` that ranks by words and meaning together. `doctor`
checks vector coverage and Ollama.

Why: a probe of 24 questions. On questions in the sessions' own words, words alone scored MRR 0.85 and words plus
meaning 0.92. On the same questions reworded, words alone scored 0.12 (3 of 12 in the top 5) and words plus meaning
0.52 (10 of 12). `embeddinggemma-2:270m` was chosen over `qwen3-embedding:0.6b` (slightly better, but 2.4 GB against
346 MB, and half the speed).

Fusing meaning with the any-word fallback made results worse (it ranks on words like "on" and "my"), so meaning
replaces that fallback instead. Ollama's answers are pinned as test fixtures and replayed against a fake server.

Not built: a vector index (a brute-force scan of ~1,500 vectors takes under a millisecond); chunking long turns;
embedding imported claude-mem observations.

## 0.3.0 — 2026-10-13

**Search what a session ran:** `--kind command` and `show --grep`. Why: "which session ran that login command?"
found nothing, because the answer was in a command, not in words.

**VS Code prompts.** The extension writes prompts as lists of text blocks, which were read as tool results. 12
sessions and 450 turns came back. The schema change re-reads every transcript once.

## Before 0.3.0 — 2026-09-22 to 2026-10-10

- **2026-09-22, first release:** a deterministic replacement for claude-mem's session-start block. The indexer,
  `recent`, `search`, `show`, `timeline`, `file` and its Read hook, `tools`, `digest`, `doctor`, on-demand and
  automatic summaries, session titles, `<private>` stripping, the skill, and a parity pass against claude-mem's
  source (`docs/parity.md`).
- **2026-09-23:** `version` names the commit the binary was built from.
- **2026-10-07:** `install.sh` installs a copy, not a symlink into the checkout.
- **2026-10-10:** `weight`: context per model call, compactions, and what filled a session. Hook output counts only
  what reaches the model; counting raw stdout made hooks look like 15 MB of context.

## Fixed along the way

Underscore and dot directory names; SDK sessions; heredoc commits; task-notification prompts counted as turns; a
`\b` that became a backspace when a script wrote regexes into Rust source; two-word searches whose words never
appear together (now falls back to any word and says so); full-text deletes through a rowid map (a full rebuild had
grown from 8 s to 53 s); the schema version written once and never read; the turn span of a teleported copy.
