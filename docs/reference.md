# gopola reference

Every command, what it prints, and how it gets its facts. The [README](../README.md) is the short version.

- [Setup](#setup): install, hooks, `doctor`, the skill
- [The index](#the-index): what is stored, privacy, projects, [Copilot CLI](#copilot-cli), [Codex CLI](#codex-cli),
  [the tables](#the-tables)
- [Finding past work](#finding-past-work): `search`, `show`, `timeline`, `recent`, `file`, `digest`, `tools`, `skills`
- [Inside a session](#inside-a-session): `commands`, `dispatches`, `hooks`, `handback`, `weight`
- [Code from sessions](#code-from-sessions): `authored`, `blame`
- [Model calls](#model-calls): `summarize`, `embed`, `ask`, `eval ask`, `friction`, `eval friction`
- [Cloud sessions](#cloud-sessions): `import`
- [Other commands](#other-commands): `index`, `import-claude-mem`, `version`
- [Limits](#limits)

Common rules:

- Every command takes `--json`.
- A session is named by any unique prefix of its id (`5ca1ab1e`). The prefix is plain text: `%` and `_` in it are
  characters, not wildcards.
- `help` and `version` are commands only as the first word (`gopola search help` searches for the word `help`).
  `--` ends the flags: every word after it is a word, even one that starts with `-`.
- `--project P` picks a project by name. `--project all` searches every project. The default is the project of the
  current directory; `ask` is the exception and searches all projects unless `--project` is given. `friction --since`
  follows the default.
- `--since D` and `--until D` take a date (`2026-10-01`).
- Exit codes: `0` success, `1` what you asked about is missing or in a bad state, `2` misuse.

## Setup

### Install

    ./install.sh [<prefix>/bin]

`install.sh` builds a release binary and installs a **copy** into `~/.local/bin` (or the directory you give, which
must end in `/bin`). It is not a symlink, so the installed tool keeps working while you edit or switch branches in
the checkout. The build records the commit and date, so `gopola version` names the build that is running. It also
links `skills/gopola` into `~/.claude/skills` (or `$CLAUDE_CONFIG_DIR/skills`). When the Copilot folder exists
(`~/.copilot`, or `$COPILOT_HOME`), it also writes Copilot CLI's session-start hook (see
[Copilot CLI](#copilot-cli)) with the absolute path of the bin it installed to, and says so; a hook file that already
says exactly that is left alone, and any other is rewritten. When the Codex folder exists (`~/.codex`, or
`$CODEX_HOME`), it runs `gopola codex-hook --install <bin>`, which adds Codex CLI's session-start hook to Codex's
`hooks.json` and keeps every other handler there (see [Codex CLI](#codex-cli)); if that fails, the install warns and
goes on.

gopola needs Rust stable and git. On macOS the build also needs CMake (`brew install cmake`) and the Xcode Command
Line Tools (`xcode-select --install`), because it compiles llama.cpp for `ask`; Linux needs neither. SQLite with
full-text search is compiled in. Meaning search also needs
[Ollama](https://ollama.com) with the model pulled (`ollama pull embeddinggemma-2:270m`). Without Ollama, everything
works except `embed` and the meaning half of `search`.

### Hooks

Add these to `~/.claude/settings.json`:

```json
"hooks": {
  "SessionStart": [{"matcher": "startup|clear|compact", "hooks": [
    {"type": "command", "command": "$HOME/.local/bin/gopola index --quiet && $HOME/.local/bin/gopola recent", "timeout": 30}]}],
  "UserPromptSubmit": [{"hooks": [
    {"type": "command", "command": "$HOME/.local/bin/gopola index --quiet", "timeout": 15}]}],
  "PreToolUse": [{"matcher": "Read", "hooks": [
    {"type": "command", "command": "$HOME/.local/bin/gopola file --hook", "timeout": 10}]}],
  "PostToolUse": [{"matcher": "Edit|Write|MultiEdit|NotebookEdit", "hooks": [
    {"type": "command", "command": "$HOME/.local/bin/gopola index --quiet", "timeout": 15, "async": true}]}],
  "Stop": [{"hooks": [
    {"type": "command", "command": "$HOME/.local/bin/gopola summarize --auto", "timeout": 120, "async": true}]}],
  "SessionEnd": [{"hooks": [
    {"type": "command", "command": "$HOME/.local/bin/gopola summarize --auto --final", "timeout": 120},
    {"type": "command", "command": "$HOME/.local/bin/gopola embed --quiet", "timeout": 120},
    {"type": "command", "command": "$HOME/.local/bin/gopola friction --auto", "timeout": 10}]}]
}
```

| Event | Command | What it does |
|---|---|---|
| SessionStart | `index --quiet && recent` | Brings the index up to date and prints the session-start block. |
| UserPromptSubmit | `index --quiet` | Keeps the index current inside a session (10–50 ms when nothing changed), so `search` finds this session's earlier turns. |
| PreToolUse (Read) | `file --hook` | Tells the session when a different session edited the file it is about to read. |
| PostToolUse (edits) | `index --quiet`, async | Indexes after each `Edit`, `Write`, `MultiEdit` or `NotebookEdit`, so another session's Read hook sees the edit when it happens. No model call, no copy of the tool's output. |
| Stop | `summarize --auto` | Summarises a long session every 20 turns. See [Model calls](#model-calls). |
| SessionEnd | `summarize --auto --final`, `embed --quiet`, `friction --auto` | A last summary if the session grew, then meaning-search vectors for its new turns, then the start of the session's friction scoring in a background process of its own (see [`friction`](#friction-local-macos)). |

Every hook form exits 0, so a broken index never stops a session. Errors go to stderr. The hook forms print
nothing when they have nothing to say: `recent` for a project with no sessions, `file --hook` for a file with no
history, `summarize --auto` always, and `friction --auto` unless it cannot open the database (it then says
`gopola: <the error>` on stderr, and still exits 0).

`index` and `recent` are the core. The other hooks are optional.

Copilot CLI has its own session-start hook, which `install.sh` writes (see [Copilot CLI](#copilot-cli)):

```json
{"version":1,"hooks":{"sessionStart":[{"type":"command","bash":"'/Users/you/.local/bin'/gopola copilot-hook","timeoutSec":10}]}}
```

in `~/.copilot/hooks/gopola.json` (`$COPILOT_HOME/hooks/gopola.json`; the installer writes the full path of the
`bin` it installed to, in single quotes so a space or a quote in it still runs). `gopola copilot-hook` reads the hook's JSON on stdin, brings the index up to date, and answers
`{"additionalContext": "<the recent block of the session's project>"}`. It always exits 0 and prints nothing when it
fails or has nothing to say.

Codex CLI's session-start hook is one handler in `~/.codex/hooks.json` (`$CODEX_HOME/hooks.json`), which
`gopola codex-hook --install <bin>` adds (see [Codex CLI](#codex-cli)):

```json
{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"'/Users/you/.local/bin'/gopola codex-hook","timeout":10}]}]}}
```

`gopola codex-hook` reads the hook's JSON on stdin, brings the index up to date, and answers
`{"hookSpecificOutput":{"hookEventName":"SessionStart","additionalContext":"<the recent block>"}}`. It always exits 0
and prints nothing when it fails or has nothing to say.

### `doctor`

    gopola doctor

Checks, one line each:

- whether the index is current (transcripts not yet indexed);
- each of the six hook events (for SessionEnd, which of its three hooks is missing), in `$CLAUDE_CONFIG_DIR` when it
  is set;
- whether the skill is linked;
- when the Copilot folder exists, four Copilot lines: whether a `*.json` file in its `hooks` folder runs
  `gopola copilot-hook`, the record types in Copilot sessions that gopola does not know (a Copilot update that adds
  one shows here; the record is skipped and the session's other records are still indexed, except a `subagent.*`
  record, which makes that session indexed as nothing), how many lines of a known type gopola cannot read, per
  session (a field Copilot renamed shows here; a last line with no newline yet is not counted), and how many Copilot sessions there are, by
  the CLI version each started on (a resumed session keeps its first version);
- when the Codex folder exists, the same four lines for Codex: whether a `SessionStart` handler in `hooks.json` or
  `config.toml` (any TOML form) runs `gopola codex-hook` (`Codex SessionStart hook wired` or `missing`), the record types in Codex rollouts that gopola
  does not know (a subagent's rollout shows here as `subagent.session_meta`), the lines of a known type gopola cannot
  read, per session, and how many Codex sessions there are, by CLI version. A rollout Codex has compressed is read
  through; one that only gopola's archive still holds is left out;
- how many turns have meaning-search vectors; when `GOPOLA_OLLAMA` names a host off this Mac and `GOPOLA_OLLAMA_REMOTE=1`
  allows it, a line that names the host ("session text goes to <host> over https"); and whether Ollama answers;
- the model settings, one line: `models: friction <setting>; ask <setting>; search <setting>`. A friction or ask
  setting reads `local (…)` or `claude:<model> through your claude login`. The search setting reads `words and meaning`
  or `words only`. A value that gopola cannot read gives a `fix` line that names its variable. The Ollama check above
  stays when search is `words only`, because `embed` and local `friction` still use Ollama;
- `summarize --auto`: whether a run failed or timed out since the last summary was stored, and if so how many, and
  when and why the last one did (the line stays until the next summary is stored);
- friction scoring, one line. It counts the deferred and failed runs of the last 30 days. A run still in progress is not
  a failure. It also says whether a session that ended more than 30 minutes ago still has prompts with no score from the
  model that `GOPOLA_FRICTION_MODEL` names;
- when some prompts have no score, the friction line gives the `gopola friction --since <date> --project all` that
  scores them. It adds what that costs: minutes for d3, or calls for a Claude model. In local mode on a machine that
  cannot read memory pressure (not macOS, and no `GOPOLA_SYSCTL`), the line says something else. It says that scoring
  runs on macOS only, and how many sessions were skipped;
- searches that found nothing in the last 30 days, and long sessions with no summary.

gopola logs every query command locally: `search`, `ask`, `recent`, `show`, `file` (and `file --hook`), `timeline` (and
`timeline --query`), `tools`, `skills`, `digest`, `commands`, `dispatches`, `hooks`, `weight`, `authored`, `blame` and `embed`. It logs
the command, its argument and the hit count; nothing leaves the machine. `doctor` reads that log to show what gopola failed to
answer. A friction scoring run leaves one row of its own in the same log (see [`friction`](#friction-local-macos)).

### The skill

`skills/gopola/SKILL.md` tells a Claude Code session when to search past sessions instead of re-reading
transcripts, and which command answers which question.

## The index

The database is `~/.local/share/gopola/gopola.db` (`GOPOLA_DB`). It is built from the transcripts in
`~/.claude/projects` (`GOPOLA_PROJECTS`), the Copilot CLI sessions in `~/.copilot/session-state` (`COPILOT_HOME`; see
[Copilot CLI](#copilot-cli)), the Codex CLI rollouts in `~/.codex` (`CODEX_HOME`; see [Codex CLI](#codex-cli)) and the
transcripts that `import` copied into `imports/` next to the database.

### What a turn is

A turn is one of your prompts, up to your next prompt. It stores:

- your words, verbatim;
- every text block of the assistant's reply, joined by a blank line, so that a first answer or a concession before
  the last block is searchable; the last record's text is kept apart as the closing line that `recent`, `timeline`,
  the turn list of `show` and the digest that `summarize` sends print;
- the files the assistant edited or wrote;
- each Bash command and each skill (`Skill <name> <args>`) it ran.

The CLI writes a prompt as a string. The VS Code extension writes it as a list of text blocks; gopola reads those
and leaves out the editor context (`<ide_opened_file>`).

Harness blocks are removed before storage: `<system-reminder>`, `<task-notification>`, `<persisted-output>` and
system-instruction tags. A prompt that is only a task notification, or that is entirely private, is not a turn.

### Commits

A session's commits come from git, not from the transcript. gopola runs `git log --all` in the session's launch
directory between the session's first and last timestamp. That works however the commit was made (a heredoc
message, a commit from a script). A commit made while two sessions were open in one repository is listed under both.
The stored list has missed commits once (0 recorded where the rule, run again, found 9; the cause is not known yet),
so `authored` and `blame` run the rule again instead of reading it, while `recent`, `timeline` and `digest` still
read the list.

### Projects

The project is the base name of the launch directory, decoded from the name of Claude Code's transcript folder.
Claude Code turns every character that is not a letter or digit into `-`, so gopola matches the segments against
real directories (`my_app`, `.claude`).

- **Two checkouts with the same name** are two projects. The one with the shorter path keeps the plain name; the
  other is `<parent>/<name>`.
- **A task worktree** (`<repo>-wt/<task>`) is filed under `<repo>`.
- **A moved checkout** would split its history in two, because sessions are filed under the folder they were
  launched in. `gopola moved <old path> <new path>` records the move once: it refiles the indexed sessions of the
  checkout and its `-wt` task worktrees under the new path and project name, and every later `index`, `--full`
  included, reads the old transcript folders as the new path. `authored` and `blame` then run git in the new folder.
  You can also rename Claude Code's transcript folder, so that `claude --resume` finds the sessions from the new path.
  Then the next `index` records each transcript's new file.
- **`CLAUDE_PROJECT_DIR`** overrides the project for scripted sessions.
- **`GOPOLA_EXCLUDED_PROJECTS`** (comma-separated names or path fragments) keeps projects out of the index.
- **SDK sessions** (`entrypoint: sdk-cli`: scripted agents, other tools' observers) are recorded as seen and indexed
  as nothing. Copilot's scripted runs (`copilot -p`) and Codex's (`codex exec`) are the opposite: they are indexed,
  and `recent` folds them (see [Copilot CLI](#copilot-cli) and [Codex CLI](#codex-cli)).

### Privacy

- Text between `<private>` and `</private>` in a prompt or reply is stored as `[private]`. It cannot be searched
  and is never sent to a model.
- Secret-shaped strings are replaced with `[redacted:<kind>]` before storage and in every command's output: AWS
  keys, GitHub and Slack tokens, `sk-` keys, JWTs, bearer tokens and PEM private keys.
- What any command prints from stored text (a transcript, a commit, a file's line, a report, a model's summary)
  has its control characters (C0, DEL and C1; text of several lines keeps its newlines and tabs), bidi controls and
  every Unicode default-ignorable character (zero-width spaces, tag characters and the like) written out as
  `\u{…}`, in its text and in its errors, so that it cannot move a terminal or hide text. Left as they are, because
  they shape text: the variation selectors U+FE0E and U+FE0F (text and emoji presentation), the zero-width joiner and
  non-joiner, and the soft hyphen. The selectors U+FE00 to U+FE0D are always written out. A selector, joiner or soft
  hyphen that directly follows another one is written out, because a run of them can carry hidden data; a joiner right
  after a selector that stays (❤️‍🔥) stays too. A joiner directly after an ASCII character, a whitespace character
  (a no-break space included) or U+2800 is written out as well: it means nothing there. Every `--json` document writes the same characters as `\u` escapes in the JSON encoding (a character above
  U+FFFF as two escapes), so a parser reads back the stored text unchanged; a script that prints such a value with
  `jq -r` prints the characters themselves. `ask --json` is the one exception: its answer values already hold the
  written-out text (`\u{1b}` as six characters), so `jq -r` prints them safely.
- The transcripts on disk are never changed.

### Incremental indexing

Transcripts are append-only, so `index` starts again from the byte where the last turn began. It rewrites that
turn and never duplicates it. As a guide: 1,090 transcripts (870 MB) took 7.5 s to index from scratch into a 19 MB
database, and an unchanged run takes 10–50 ms.

`index --full` rebuilds from scratch, reading each transcript, or its copy in the archive once Claude Code has
deleted it. It keeps summaries and imports, and a session with neither a transcript nor a copy keeps everything the
index holds for it.

### The archive

Claude Code deletes transcripts older than its `cleanupPeriodDays` setting (30 days by default). gopola keeps its
own copy of each one, so nothing it has read is lost:

- **What:** every file under the projects folder (sessions' transcripts, their subagents' transcripts and the large
  outputs saved beside them), except each project's `memory/` folder.
- **When:** once a file has gone an hour without changes, and again whenever it changes. `index` does this at most
  every 10 minutes; `gopola archive` does it now.
- **Where:** `archive/` next to the database, in the same layout as the projects folder, each file compressed with
  zstd (`<session>.jsonl.zst`) and stamped with its original's modification time.
- **How much:** on 2026-11-09, the 4,387 files under `~/.claude/projects` (8.4 GB) became 1.1 GB, in 39 s, holding
  at most 14 MB of memory. A pass with nothing to copy takes about 0.1 s.

`commands`, `weight`, `dispatches`, `hooks`, `handback` and `index` read the original while it is there and the copy once it
is gone. Sessions deleted before the archive existed (before 0.14.0) keep what the index already holds: their
turns, commits and summaries, but not their commands or weight.

Copilot sessions are archived the same way, in their own folder, `archive-copilot/` next to the database (a Copilot
session's `<id>/events.jsonl` becomes `archive-copilot/<id>/events.jsonl.zst`). Only `events.jsonl` is copied:
gopola never reads `workspace.yaml`. No deletion by Copilot has been seen (a session from 2026-08-22 was still there
81 days later), so this is insurance. `index` reads the copy once the original is gone.

Codex rollouts are archived in `archive-codex/`, in the layout of the Codex folder (`sessions/2026/11/11/rollout-….jsonl`
becomes `archive-codex/sessions/2026/11/11/rollout-….jsonl.zst`). Only plain rollouts are copied. Codex compresses a
quiet rollout itself (`rollout-….jsonl.zst`), and `codex archive` moves one under `archived_sessions/`; gopola reads
either and keeps one row for the session, whose path follows the file. `codex delete` removes a rollout, and `index`
then reads gopola's copy; with a copy under both `sessions/` and `archived_sessions/` (`codex archive` and
`codex unarchive` move a session both ways), the newer copy wins.

### Copilot CLI

gopola indexes GitHub Copilot CLI sessions beside Claude Code's, so `search`, `show`, `recent`, `file`, `timeline`,
`digest` and the archive cover both. A Copilot session is in `~/.copilot/session-state/<id>/events.jsonl`
(`$COPILOT_HOME/session-state` when `COPILOT_HOME` is set; the tests point it at a temporary folder). The session id
is the folder's name.

**What a Copilot session gives each command**

- **The turn** is one prompt you typed and everything up to the next one, as for Claude. Copilot's own `turnId`
  counts model turns, so gopola does not use it. Text that a skill injected is not a prompt. The reply is the last
  non-empty assistant message of the turn. Commands are the `bash` calls and `Skill <name> <args>`, files edited are
  Copilot's file edits, and files read are its `view` calls.
- **The project** is the one a Claude session started in the same directory is filed under, so one project's list
  has both harnesses. The launch directory is the session's first record.
- **The title** is the one Copilot asks a small model for at the start of an interactive session (CLI 1.0.105 and
  later).
- **The mark.** `recent`, `show`, `search` hits and `file` rows say `copilot` for a Copilot session and nothing for a
  Claude one. `--json` has `"harness": "claude" | "copilot"` and `"scripted"`.
- **`commands`, `dispatches` and `hooks` read Claude Code's records only** for now. Given a Copilot session they exit 1
  and say so, instead of printing nothing. `weight` reads Copilot's `events.jsonl` by session id or path.

**Scripted runs.** A Copilot session on CLI 1.0.105 or later that never asked for a title is a scripted run
(`copilot -p`); older CLIs have no title call, so their sessions are never marked scripted. gopola indexes it:
`search`, `show` and `file` find it. `recent` and the
session-start block do not list it: a burst of probes would push your own sessions out of the list, so each project
gets one line, `+ 6 scripted Copilot runs, last 2026-11-11 11:09` (with `--project all`, the count per project too).
`recent --all` lists them one by one. A project whose only sessions are scripted runs prints that line and no
sessions. A session that gains its title call later stops being scripted at the next `index`.

**The session-start hook.** `install.sh` writes `~/.copilot/hooks/gopola.json`, a `sessionStart` hook that runs
`gopola copilot-hook`. It runs `index --quiet`, then `recent --exclude <its sessionId>` for the project of the
session's `cwd` (the hook fires before Copilot's title call, so the session would count itself as a scripted run), and hands the
text to Copilot as `additionalContext`, so a new Copilot session opens with the same block a Claude session opens
with (and `index` there already sees Copilot sessions, so a Claude session lists them too). Copilot runs the hook
with the session's JSON on stdin and treats exit 2 as a refusal, so `copilot-hook` exits 0 whatever happens and
prints nothing when the index or `recent` fails.

**No list in a `copilot -p` run.** A reviewer or a trial run should see only its brief, and every run would pay for
the extra context. The hook finds out from the process that started it: it walks up to four ancestors with
`ps -o ppid=,args=` to the first whose program is named `copilot`, and prints nothing when that process's arguments
hold `-p`, `--prompt` or `--prompt=…`. The check runs first, so a scripted run costs one `ps` call. When no ancestor is
named `copilot`, the hook cannot tell and prints nothing too: it gives the list only when it found a `copilot` ancestor
whose arguments hold none of those. No launcher has to set anything; this was checked on CLI
1.0.107 (a scripted run's parent was `copilot -p <prompt> --no-ask-user --max-ai-credits 30`).
`GOPOLA_COPILOT_PARENT_ARGS` replaces the `ps` lookup with the arguments you give it, as if they were the `copilot`
ancestor's; set but empty, it stands for "no `copilot` ancestor found", so the hook prints nothing. The tests use it.

### Codex CLI

gopola indexes OpenAI Codex CLI sessions beside Claude Code's and Copilot's, so `search`, `show`, `recent`, `file`,
`timeline`, `digest` and the archive cover them. A Codex session is one rollout file,
`~/.codex/sessions/YYYY/MM/DD/rollout-<local time>-<id>.jsonl` (`$CODEX_HOME` instead of `~/.codex` when
`CODEX_HOME` is set and not empty, as Codex itself does; the tests point it at a temporary folder), or the same name
under `archived_sessions/`, plain or compressed by Codex (`.jsonl.zst`). The session id is the last 36 characters of
the name. gopola never writes under the Codex folder, except `codex-hook --install` adding its handler to
`hooks.json`, and never opens Codex's SQLite files or `history.jsonl`. Checked on CLI 0.167.0.

**What a Codex session gives each command**

- **The turn** is one prompt you typed (a completed `UserMessage` item) and everything up to the next one. The reply
  is the turn's last agent message. Commands are the command lines of the `CommandExecution` items Codex records for
  every command it runs; files read are the paths Codex itself classified as reads in them (`sed -n 1p README.md` reads
  `README.md`), and files edited are those of its `FileChange` (`apply_patch`) items. A file written through the shell
  is not an edit, as with Claude's Bash. gopola does not parse the JavaScript of Codex's `exec` tool.
- **The project** is the one a Claude session started in the same directory is filed under. The launch directory,
  branch and CLI version are the rollout's first record (`session_meta`). A resumed session appends to its rollout and
  keeps its first version.
- **The title** is the newest `thread_name` Codex wrote for the session in `~/.codex/session_index.jsonl`. `codex exec`
  runs have none.
- **A fork** is its own session, holding only its own turns. **A subagent's rollout** gets a row and no turns, and
  `doctor` names it.
- **The mark.** `recent`, `show`, `search` hits and `file` rows say `codex`; `--json` has `"harness": "codex"`.
- **`commands`, `dispatches`, `weight`, `hooks` and `context` read other harnesses' records only.** Given a Codex
  session (an id, or for `weight` a rollout's path under the Codex folder, `.jsonl` or Codex's `.jsonl.zst`) they exit
  1 and say so.

**Scripted runs.** A rollout whose first record says `source: "exec"` or `originator: "codex_exec"` is a scripted
`codex exec` run. As with Copilot's, it is indexed, `search`, `show` and `file` find it, and `recent` folds it into one
line per project, counted per harness: `+ 2 scripted Copilot runs, 1 scripted Codex run, last …`.

**The session-start hook.** `gopola codex-hook --install <bin>` (which `install.sh` runs) adds one `SessionStart`
handler, `'<bin>'/gopola codex-hook` (a relative `<bin>` made absolute) with a 10 s timeout, to
`<CODEX_HOME>/hooks.json`. It keeps every other handler and event in the file, replaces an older gopola handler where it
stands (one from another bin, say), prints `left … alone, unchanged` when the file already says exactly that, and
otherwise writes the file through a temporary file and prints `wrote …`. A rewrite keeps every value but sorts the
keys. A `hooks.json` that is not JSON is left alone: the command exits 1. **Codex runs a new hook only after you
approve it once** in its interactive UI. Codex saves that approval in `config.toml`, under
`hooks.state."<path of hooks.json>:session_start:0:0"`, an entry that holds a `trusted_hash` of the handler. So a
handler `--install` rewrites (from another bin, say) may ask for approval again, and so may another handler in the file
whose keys the rewrite sorted, if the hash covers the text as written (neither is checked yet on a real approval).

`gopola codex-hook` reads Codex's `SessionStart` JSON on stdin (`cwd`, `hook_event_name`, `model`,
`permission_mode`, `session_id`, `source`, `transcript_path`). For `source` `startup` or `resume` it runs
`index --quiet`, then `recent --exclude <its session_id>` for the project of `cwd`, and answers with the block as
`hookSpecificOutput.additionalContext`. After `compact` or `clear` it says nothing. It never reads `transcript_path`,
because the rollout can appear late. It always exits 0.

**No list in a `codex exec` run.** The hook walks up to four ancestors with `ps -o ppid=,args=` to the first whose
program is named `codex`, and prints nothing when that process's subcommand is `exec` (or its alias `e`): the first
word after the root options of `codex [OPTIONS] <COMMAND>` and their values (`codex -c k=v exec …` is an exec run;
`codex -m exec` is not). In every other case, no `codex` ancestor found included, it gives the list. Checked on CLI
0.167.0 on 2026-11-12: in a `codex exec "say hi"` run, the hook fired after the prompt was read, and its parent was
`codex exec say hi`.
`GOPOLA_CODEX_PARENT_ARGS` replaces the `ps` lookup with the arguments you give it, as if they were the `codex`
ancestor's. The tests use it.

### The tables

`gopola.db` is one SQLite file. gopola upgrades an older database in place when it opens it, and records the schema
version (11) in `meta`. Moving a database from schema 10 to 11 makes the next `index` read every transcript once more;
summaries, commits, labels, scores and vectors stay.

| Table | One row per | What it holds |
|---|---|---|
| `sessions` | session | The id, project, launch directory, task worktree, branch, first and last timestamp, first prompt and title; the harness (`claude`, `copilot` or `codex`), its version, and whether the session is a scripted run; the prompt count and the transcript's path; how far `index` has read it (the bytes read, and the byte and turn number where the last turn began); the summary, when it was made and at how many turns. |
| `turns` | turn of a session | The timestamp, your prompt, the whole reply (every text block, joined by a blank line), the last record's text of the reply (`last_text`, the closing line), the files edited (a JSON list), the tools used (JSON, name to count) and the commands run (a JSON list). |
| `turn_files` | file a turn touched | The path, and whether the turn edited or read it. `file` looks paths up here. |
| `commits` | commit made during a session | The sha, timestamp and subject. |
| `fts` | piece of searchable text | A full-text index (SQLite FTS5, with stemming) of every prompt, reply, turn's commands, title, summary, commit subject and imported observation, with its kind, what it points at (`<session>:<turn>`, a sha or an observation id), its project and its timestamp. |
| `fts_ref` | row of `fts` | Its kind and what it points at, so a turn's rows are removed without scanning the index. |
| `vectors` | turn and embedding model | The meaning-search vector, and a hash of the text it was made from. `friction` keeps the classifier's vectors here too, under the model name `<embedding model>+classification`, so they never mix with the meaning-search ones. |
| `scores` | typed prompt and scoring model | The model's score for the prompt (0 to 1), a hash of the text it was scored from, and when. The model is d3, or `claude:<model>` when `friction` ran on Claude. When the model refused the prompt, or its answer stayed malformed, there is no score. The reason is in `error`, and gopola does not ask again until the prompt's text changes. |
| `labels` | turn | The verdict (`correction`, `borderline` or `not_friction`), where it came from (`import` or `retro`), when, and whether it is `confirmed`. The classifier trains on confirmed rows only. |
| `observations` | imported claude-mem observation | What `import-claude-mem` copied. |
| `moves` | moved checkout | The old path and the new one, from `gopola moved`. |
| `injected` | session and file | That `file --hook` has told that session about that file, so it says so once. |
| `usage` | query command run, and friction scoring run | The command, its argument and how many hits it had; `doctor` reads it. A friction run's row says how it ended (see [`friction`](#friction-local-macos)). |
| `meta` | setting | The schema version, and per harness the record types `index` could not place, each with the first session that held it: `copilot_unknown_types` and `codex_unknown_types`. |

## Finding past work

### `search`

    gopola search <query> [--project P|all] [--since D] [--until D]
                  [--kind prompt|reply|command|commit|summary|title|observation]
                  [--order rank|date] [-n 10] [--words | --meaning]

Ranks turns by your words and, when vectors exist, by meaning, fused into one list. Each hit names its session and
turn (`c0ffee42:1`), so `show` or `timeline` can open it.

- `--words` is word search only. `--meaning` is meaning only. `--kind` also turns meaning off.
- `--kind command` searches the commands sessions ran. Use it when a command, not a prompt, holds the answer
  ("which session ran `docker compose`?").
- When no turn holds all the words, `search` falls back to any of the words and says so. With vectors, meaning
  replaces that fallback.
- With no vectors, Ollama is not asked. With vectors but Ollama down, the first line is `# meaning search off: …`
  and the search uses words.
- `GOPOLA_SEARCH=words` makes every search word-only, as `--words` does, and never contacts Ollama. `ask` reads it too.
  `--meaning` on the `search` command line wins over it. Unset or empty keeps words and meaning. gopola refuses any other
  value and names the variable. Meaning search has no Claude choice, because Anthropic offers no model that makes
  embeddings.

### `show`

    gopola show <session> [--turn N] [--grep <word>]

Prints a session turn by turn: time, your prompt (`>`), the reply (`<`), files, commands (`$ …`). `--turn N` prints
one turn in full. `--grep` keeps the turns whose prompt, reply or commands mention the word, with the matching
commands. For a heredoc, it shows the first line and the line that matched.

### `timeline`

    gopola timeline <session:turn | session | commit-sha> [--before 3] [--after 3]
    gopola timeline --query <words>

What happened around a point:

- `session:turn`: the turns before and after that turn.
- `session`: the sessions before and after it in the same project.
- `commit-sha`: the turns around the commit.
- `--query`: the best prompt or reply hit becomes the anchor.

### `recent`

    gopola recent [--project P|all] [-n 6] [--commits 2] [--lines 30] [--no-footer] [--all] [--exclude <session-id>]

The session-start block, at most `--lines` lines. It lists Claude Code, Copilot and Codex sessions together; a
Copilot or Codex session has `copilot` or `codex` after its id, and scripted runs are one line at the end, counted per
harness (`--all` lists them one by one; see [Copilot CLI](#copilot-cli) and [Codex CLI](#codex-cli)). `--exclude`
leaves one session (its full id) out of the total, the list and the scripted line; `copilot-hook` and `codex-hook`
pass their own session:

    # gopola: myapp, last 4 sessions (of 4)
    2026-10-07 12:00  f00dcafe  main  1 turn  1 commit  Expire old tokens
      > now expire tokens after 30 days
      ✓ session: expire tokens after 30 days
      < Tokens older than 30 days are deleted each time one is issued.
    2026-10-07 10:00  decade01  main  2 turns  2 commits  Move sessions into a token store
      > move sessions into a token store
      ✓ session: store tokens in sqlite
      ✓ migrations: the tokens table
      < Tokens now live in sqlite, and sign-in issues them from the store.
    …
    # gopola search <words> | show <id> | timeline <id:turn> | file <path> | digest --since <date>

For each session:

- the start time, id, branch, turn count and commit count;
- the title Claude Code gave the session (from its `ai-title` records; "Continue session" is ignored);
- your first real prompt (`>`);
- the last `--commits` commit subjects (`✓`);
- the first line of the assistant's last reply (`<`).

A summarised session shows its three summary lines instead of `>` and `<`. A session of 20 or more turns with no
summary is tagged `[long, unsummarised]`. The block ends with one line that names the other commands;
`--no-footer` removes it. A typical block is under 30 lines, about 500 tokens.

### `file`

    gopola file <path> [-n 10] [--reads]
    gopola file --hook

Lists past sessions that edited the file (or read it, with `--reads`), with what each was asked.

`--hook` is the PreToolUse form. It reads the hook's JSON on stdin and answers with at most three lines as
`additionalContext`, only when a *different* session edited the file, and once per session and file. A file with no
history adds nothing, so the common case costs nothing.

### `digest`

    gopola digest [--since D] [--until D] [--project P|all] [--commits 3]

Per project, per day: sessions, turns, commits, session titles and the last commit subjects. A stand-up or weekly
summary with no model.

### `tools`

    gopola tools [--project P|all] [--since D] [-n 20] [--programs]

Counts the tools past sessions called (calls, and sessions that used each one). `--programs` counts the programs
that Bash commands ran instead: the first word of each simple command, after variable assignments and wrappers such
as `sudo`, `env` and `xargs`. Quoted text, heredoc bodies, shell keywords and skill calls are not counted. A program
repeated within one turn counts once.

### `skills`

    gopola skills [<name>...] [--project P] [--since D] [--until D]

Counts the Skill tool calls by skill name, in all projects unless `--project` names one. Each row shows the calls, the
sessions, the `/<name>` turns (`slash`), the first and last date, and the projects. A turn that calls a skill counts
once. A `/<name>` command runs the skill with no Skill call, so it has its own column. A plugin's skill
(`superpowers:writing-skills`) is a different name from a plain one. Without names, every skill with a call is shown.
With names, exactly those names are shown, also with zero calls. Skill calls in subagent transcripts are not counted:
the index does not read them.

## Inside a session

These commands read the transcripts when you run them. They add nothing to the index.

### `commands`

    gopola commands <session> [--grep <text>] [--head N] [--no-output]
    gopola commands --grep <text> [--project P|all] [--since D] [--until D] [--head N] [--no-output]

Each Bash call, in full: the time of the call, the session, the source (`session` or `agent <id>`), the status,
the time of the result, the command and the output.

- `--grep` keeps the calls whose command contains the text exactly (case-sensitive). Without a session, `--grep` is
  required and every session of the project in the date range is read.
- `--head N` cuts each output to N lines and says how many it cut. Nothing is cut without it.
- `--no-output` prints no output, also with `--json`. Use it when you keep the commands and an output can hold a
  secret.
- Subagents' calls are included, from their own transcripts; a Workflow's agents too.
- A large output that Claude Code saved to a file is printed from that file; if the file is gone, from the 2 KB
  preview in the transcript.
- Secrets are redacted with the same rules as the index.

The status is one of:

| Status | Meaning |
|---|---|
| `ok` | the call succeeded |
| `ok (<why>)` | a non-zero exit that Claude Code read as success, such as "No matches found" |
| `exit N` | the call failed with code N (the `Exit code N` line is removed from the output) |
| `interrupted` | the call was stopped |
| `background <task id>` | the call was moved to the background |
| `error` | a hook or a permission refused the call, or the tool failed; the output says which |
| `no result` | the session stopped first, or the command is still running |

Example:

    $ gopola commands --grep 'cargo test auth' --project all
    # commands all matching "cargo test auth": 3 Bash call(s), 0 of them by subagents; 4 session(s) read

    2026-10-05 09:03:00Z  5ca1ab1e  session  exit 101  → 09:03:41Z
    $ cargo test auth
    running 3 tests
    test auth::tests::allows_five_tries ... ok
    test auth::tests::blocks_the_sixth_try ... FAILED
    test auth::tests::resets_after_a_minute ... ok

    test result: FAILED. 2 passed; 1 failed

    2026-10-05 09:06:00Z  5ca1ab1e  session  ok  → 09:06:38Z
    $ cargo test auth
    running 3 tests
    test auth::tests::allows_five_tries ... ok
    test auth::tests::blocks_the_sixth_try ... ok
    test auth::tests::resets_after_a_minute ... ok

    test result: ok. 3 passed; 0 failed
    …

The first run failed with exit code 101: that is its status, and the output starts after the `Exit code 101` line.

`search --kind command` ranks by words and can rank another session first. `commands --grep` is an exact match.

`--json`: `{scope, grep, sessions_read, commands: [{session, source, agent, ts, result_ts, status, exit, command,
output}]}`.

### `dispatches`

    gopola dispatches <session> [--grep <text>] [--head N]

Each `Agent` and `SendMessage` call of a session, in order. Each row has:

- the time, the tool and the description (for `SendMessage`, its summary or the first 60 characters of the message);
- the agent the call reached, and for `Agent`, the model, type and whether it ran in the background;
- the outcome: `async launched`, `completed`, `sent`, `not sent: <why>`, `refused: <first line>` or `no result`;
- the hand-back: `returned <time>`, `stopped <time>` (the agent was killed, so its last text is not a report), or
  `none`. The interim notice that an agent "has not reported yet" is not a hand-back.

Then the whole prompt or message. `--head N` cuts each prompt to N lines. `--grep` keeps the calls whose prompt or
description contains the text.

Use it to resume or re-dispatch stopped agents: the row says which agents handed back, and the prompt is the brief to
send again.

    $ gopola dispatches c0ffee42
    # dispatches c0ffee42: 2 Agent call(s), 0 SendMessage call(s); a hand-back after 1 of the 2 that reached an agent

    2026-10-06 14:01:00Z  Agent  "Review the sign-in limit"  → agent a3d9f1c27b4e8a605 (general-purpose, background)  async launched  hand-back: returned 14:12:00Z
    Review the sign-in limit in src/auth.rs: five tries per address per minute.
    Report anything that lets a client get past it.

    2026-10-06 14:01:30Z  Agent  "Write the docs page"  → agent a8e2b6d04c1f9a317 (general-purpose, background)  async launched  hand-back: none
    Write docs/auth.md: what the sign-in limit is and what a blocked client sees.

A hand-back counts for a call when it arrives after that call and before the next call to the same agent. A message
sent to a named agent or another session shows the name and has no hand-back state. The session must be indexed.

`--json`: `{session, transcript, grep, dispatches: [{ts, tool, label, to, recipient_kind, model, subagent_type,
background, agent, outcome, handback: {ts, state} | null, prompt}]}`.

### `hooks`

    gopola hooks <session> [--grep <text>] [--head N]

Each hook run of a session and its subagents (a Workflow's agents too), in time order. Each row has the time, the
hook (for example `SessionStart:startup`, `PreToolUse:Bash` or `Stop`), the status, the duration and the command. The
table shows the
first line of the command, cut at 160 characters. `--json` gives the whole command.

The status is one of these:

- `ok` or `exit N`: the hook ran and exited with that code.
- `blocked`: the hook stopped a tool call or a stop. Claude Code records a block only in the tool result, or in a
  `Stop hook feedback` record, so a block has no duration.
- `timed out` or `cancelled`.
- `message`: the hook showed a message.
- `context`: the hook added text to the context.

Under a row, the lines that start with `!` show the stderr, the reason for a block, or the message. `--head N` adds
the first N lines of the output (the stdout, or the text that the hook added to the context) with `>`. `--grep` keeps
the runs whose command or hook name contains the text. An async hook records no command, and a hook that blocks with a JSON reason records no command either. For these
runs, the command shows as `-`.

    $ gopola hooks 5ca1ab1e
    # hooks 5ca1ab1e: 4 hook run(s), 0 by subagents, 2 not ok (exit, blocked, timed out, cancelled)
    2026-10-05 09:00:01Z  5ca1ab1e  session  SessionStart:startup  ok  410ms  gopola index --quiet
    2026-10-05 09:33:00Z  5ca1ab1e  session  PreToolUse:Bash  ok  9ms  ~/.local/bin/commitguard
    2026-10-05 09:34:00Z  5ca1ab1e  session  PreToolUse:Bash  blocked  -  ~/.local/bin/commitguard
      ! --no-verify skips the pre-commit checks; commit without it
    2026-10-05 09:36:01Z  5ca1ab1e  session  Stop  exit 1  230ms  ~/.local/bin/docscheck
      ! docs/auth.md: no such file (README links to it)

The session must be indexed.

`--json`: `{session, grep, hooks: [{session, source, agent, ts, hook, status, duration_ms, command, message,
output}]}`.

### `context`

```
gopola context <session-prefix> [--grep <text>] [--json]
```

What a Copilot session's model was told, in the order the session recorded it: its system prompt
(`system.message`), each instruction update (`instruction.update`, by name) and the context each hook added
(`hook.end`'s `additionalContext`, by hook type). Copilot merges the output of every hook of one type into one record,
so a `sessionStart` part holds gopola's block and any other hook's text together. Each part prints a `--- <time>
<kind> <name>  <N> chars` line and then its text; secret-shaped strings are redacted, as everywhere in gopola.

`--grep <text>` (an exact, case-sensitive substring) prints, for each part, how many times the text occurs and the
lines that hold it, then a total. This is the check that a rule reached the prompt: `gopola context <id> --grep
"docs/board.md"` says `0 matches` when the rule never arrived. The command reads the archive copy once Copilot's own
file is gone.

A Claude Code session is refused: its transcript holds no system prompt, and its hooks' context is in `gopola hooks`.

`--json`: `{session, parts: [{ts, kind, name, chars, text}]}`; with `--grep`, each part has `matches` and `lines` in
place of `text`, and the object has the total `matches`.

### `handback`

    gopola handback <agent-id-prefix> [--since <time>]

Prints the last report a subagent returned to the session that started it, without the frame and indent the
harness adds. Useful when an agent returned its report as its final message and wrote no report file.

- Exit 0: a report was printed.
- Exit 1: the agent has returned nothing yet (the message names the transcript it read). The interim notice that an
  agent "has not reported yet" is not a report: while it is all there is, the exit is 1.
- Exit 2: no such agent, or the prefix matches two agents (the message names them).

An agent resumed with `SendMessage` has several reports; the last one is printed. `--since <time>` prints every
report at or after a UTC time (`2026-11-14T06:19:22Z`, or a prefix such as `2026-11-14`), oldest first, each after
a line `--- hand-back <time> ---`. Exit 1 when there is none. `ledger rereview-prompt` uses it to read a fix
round's reports. A stopped agent has no report: the
command prints its last text with exit 0, so check before using it as a report.

gopola finds the report in the parent session's transcript, not in the agent's own transcript, which does not hold
it reliably. It reads four record shapes:

| Shape | Record | Where the report is |
|---|---|---|
| `peer_message` | `user`, text content | after `<agent-message from="<id>">` and a `[Subagent hand-back]` line |
| `queued_command` | `attachment` of type `queued_command` | `attachment.prompt`, in the same frame or as a task notification |
| `task_notification` | `user`, text starting with `<task-notification>` | between `<result>` and `</result>` |
| `tool_result` | `user`, with `toolUseResult.agentId` | `toolUseResult.content`, from a foreground `Agent` call |

A notification that only says the report was delivered as a message holds no report and is skipped; so is the interim notice that the agent "has not reported yet" because it waits on its own background work.

`--json`: `{agent, transcript, shape, text}`; with `--since`, `{agent, handbacks: [{ts, transcript, shape, text}]}`.

### `weight`

    gopola weight <session | transcript.jsonl> [-n 8] [--agents]

Why a session got slow, and what filled its context: the context each model call carried, when compaction fired,
and what started each turn. It reads the transcript directly, so it works on a session that is not yet indexed.

    $ gopola weight decade01
    # weight decade01  myapp  2026-10-07 10:00 → 2026-10-07 11:26
    chain decade01: 2 transcripts, a new one at each /clear; the figures after this table are part 1's
      part  session   from              to                 calls  first  median     max  compactions
         1  decade01  2026-10-07 10:00  2026-10-07 11:26      9    22k     66k    161k  1
         2  f00dcafe  2026-10-07 12:00  2026-10-07 12:21      3    20k     27k     35k  0

    model calls  9   context per call: first 22k  median 66k  p90 142k  max 161k   output 5k
    compactions  1 (idle: no record for 5 min or more before it)
      2026-10-07 11:19  auto  167k → 24k  16s quiet before it, 41s to compact

    what started each turn      turns   calls   context processed   its text
      human                         2       9       705k (100%)   ~17

    tool results (≈ bytes/4; images at most 4784 tokens each)
      Bash                         3 calls   ~51
      Edit                         3 calls   ~33
      Read                         1 calls   ~23

    injected by hooks  ~0

What is measured, and what is estimated:

- **Measured:** each call's context is the `usage` Claude Code logged for it (input + cache creation + cache read).
  One API message spans several records, so a call is counted once per `message.id`. Compactions come from
  `compact_boundary` records.
- **Quiet before a compaction:** the time from the record before it to its start. A compaction is marked `idle`
  when that is 5 minutes or more. An idle compaction is not a size limit: the session sat still before it.
- **Attributed:** each call is charged to its turn, and each turn to what started it: `human`, `peer` (another
  agent's message or hand-back), `task_notification` or `scheduled`. A compaction summary keeps the origin of the turn
  it interrupted.
- **Estimated:** tool results and prompt text at four bytes per token. Images are counted at the per-image cap. Hook
  output counts only what reaches the model, never raw stdout.
- `first` is the first call's context: what a session pays before any work.

**`/clear` chains.** A `/clear` starts a new transcript that keeps the first transcript's id in `session_id`.
When a transcript is part of such a chain, `weight` prints one row per part first, as in the example above:
`decade01` and the transcript `f00dcafe` that its `/clear` started.

A job moved to the background starts with a copy of the session it came from, so its copied calls count in both. Do
not add up the parts of two chains.

`--json` adds `quiet_s`, `duration_ms` and `idle` per compaction, and `chain: {id, parts: […]}` or `null`.

**Subagents.** `--agents` adds one row per subagent transcript (`<session>/subagents/agent-<id>.jsonl`, a Workflow's
agents in `<session>/subagents/workflows/wf_<run>/agent-<id>.jsonl`, or gopola's copy of either): the agent id, its
calls, its first call in tokens, its median and maximum context, its output tokens, and the `agentType` and `description` from `agent-<id>.meta.json`. The rows are in start order. The first call is exact,
because agent types differ there by less than 1k. With `--json`, the same rows are in `agents`. Give `weight` the path
of one subagent transcript to measure only that agent. For a Copilot session, `--agents` says on stderr that it reads
Claude Code subagents only, and the report follows without it.

**Copilot CLI.** For a Copilot session, `weight` reads only its `events.jsonl`; it never prints prompt, system, reasoning,
tool-argument, error or file content. The report has a segment for the start and each resume, preserving the cap from
the original start across resumes. It reports the context and Git state at each segment's start and stop, the commits
on its branch, per-call model and usage (including Fusion's model choice per call), byte counts for the first brief and
system prompt, tool counts, and refusal sources. The call table is shown only with `-n N`; `--json` always carries the
complete call array and segment totals.
For a refused shell command, a bare command name of 1–40 ASCII letters, digits, `.`, `_`, `+` or `-` is shown;
an invoked path is shown as `<path>`, and any other command word as `?`.
Zshguard rule names come from zshguard 0.16.0's list; other bracketed rule names are shown as `?`.

A segment with no shutdown is `killed`, even if later resumed; its wall time ends at its own last record.
Read the report after the seat ends: a still-running seat also has no shutdown and will read as `killed`.
A shut-down segment stops as `cap` when its last `Session limits` line says the next model call is final, or its
recorded credits reach its start cap. Otherwise, a shutdown type containing `error` or `fail` is `error`, and a normal
shutdown is `done`. The error rule is tested with invented records, not verified against a real error shutdown;
the per-call finish reason does not decide the segment's stop reason. `--json` includes credits used and cap, wall time,
each segment's own shutdown token split and sanitized code-change counts. A missing repository or branch yields `unknown` for the
stop-time HEAD and `unknown` for commits (`null` in `--json`), not an empty list. Commit windows and stop-time HEAD
use author time, so a later rebase keeps the seat's commits with their current shas. The window can also include base
commits authored during the seat and rebased into the branch. Run `weight` after the seat ends and before its worktree
is removed; once the Git root is gone, its commit history is unavailable.

## Code from sessions

Git cannot tell code a session wrote from code you wrote, when both are committed under your name. These commands
can.

### `authored`

    gopola authored [<repo>] [--ref R] [--since D] [--path P] [--author E] [--no-merges] [--no-bumps]

Lists the commits on a ref that came from Claude Code sessions, one line each: date, sha, sessions, how it was
matched, lines added and deleted under `--path`, and subject. Then the totals, the top directories by lines added,
and the commits it did not count.

The default ref is `origin/HEAD`, else `HEAD`. A commit is counted when:

1. gopola recorded it for a session of this repository (a checkout, a subdirectory, or a worktree), or `git log` in
   the session's window finds it now;
2. its author email is the repository's `user.email` (or `--author`), which removes teammates' commits that fall
   inside a session's window;
3. it can be followed onto the ref. The `match` column says how:
   - `sha`: the same commit is on the ref.
   - `patch-id`: a commit on the ref, not older than the session, has the same `git patch-id --stable`. This finds
     rebases and cherry-picks.
   - `subject-only`: the first commit on the ref with the same subject, not older than the session. This finds
     squashes and rewrites, and can be wrong for a generic subject.

`--no-merges` and `--no-bumps` (version-bump subjects) remove those commits and say how many. `--json` lists the
commits that were not counted under `not_counted`, so you can audit the result.

    $ gopola authored
    # authored  myapp  HEAD  (sessions commit as dev@example.com)
    2026-10-07  4e858a2b5  f00dcafe           sha              +3     -0  session: expire tokens after 30 days
    2026-10-07  de3fc10f6  decade01           sha              +1     -0  migrations: the tokens table
    2026-10-07  bd2dd1d92  decade01           sha             +12     -1  session: store tokens in sqlite
    2026-10-06  d8a5169ad  c0ffee42           sha              +3     -0  docs: describe the sign-in limit
    2026-10-06  041a901ce  c0ffee42           sha              +4     -3  auth: key the limit on the forwarded address behind a trusted proxy
    2026-10-05  5d8f3df6e  5ca1ab1e           sha              +1     -0  auth: log blocked sign-in attempts
    2026-10-05  9d1392983  5ca1ab1e           sha              +8     -1  auth: limit sign-in attempts per address
    7 commits from 4 sessions · +32 -5 lines in 4 files · match: 7 sha
    top directories (lines added): src +28 · docs +3 · migrations +1
    not counted: 1 recorded by other authors (Other Dev 1)

### `blame`

    gopola blame <file|dir> [--ref R] [--summary | --ranges] [--no-ignore-whitespace] [--since D] [--author E]

Marks each line that survives on the ref with the session whose commit wrote it, using the same commits as
`authored`. It runs `git blame --line-porcelain -w` for each file, on all cores. `-w` ignores whitespace-only
changes, so a re-indent does not take a line away from the session that wrote it; `--no-ignore-whitespace` turns
that off.

- Default: every line with its sha and session (`-` when no session wrote it).
- `--summary`: each file with session lines, then a count of files with none.
- `--ranges`: for each file, one line per session with its lines folded into ranges.

```text <!-- planlint-ok: the demo's output, about a sample project -->
$ gopola blame src/auth.rs --ranges
# src/auth.rs @ HEAD: 10 of 15 lines from Claude sessions (66.7%)
5ca1ab1e  2 5-6 11-12
c0ffee42  7-10
decade01  14
```

The path can be a file that is on the ref but not on disk.

### What these commands cannot tell apart

- A commit you made by hand while a session was open in the same repository counts as the session's: the time and
  the author are the same.
- A commit made while two sessions were open lists both. So does a rebase during a later session.
- Edits made with the Edit and Write tools are not used as evidence, on purpose: sessions often write files through
  Bash, which those tools never see.
- `git blame` gives a line to the last commit that changed it, so a line a later commit moved or reformatted belongs
  to that commit.

## Model calls

gopola works without any model. Four commands use one.

`friction` and `ask` run on a local model by default. Each can run on Claude instead, through your own `claude` login.
The rules below hold for both, and for the two evals.

- `GOPOLA_FRICTION_MODEL` and `GOPOLA_ASK_MODEL` take `local`, `claude` (the CLI alias `haiku`) or `claude:<model>` (an
  alias or a full model id). `local` is the default, also when the variable is unset or empty.
- `--model local|claude[:<model>]` wins over the variable. It works on `friction --session` and `--since`, on `ask`, and
  on `eval ask` and `eval friction`. `friction --auto` reads the variable only, because its detached run inherits the
  environment of the hook. `friction --auto` refuses `--model`. `summarize --model` keeps its own meaning: a model id,
  `claude-sonnet-5` by default.
- A model name has 1 to 64 characters. The first is a letter or a digit. The others are letters, digits and `._:-[]`.
  gopola refuses any other value before it makes a call, because `claude` reads a value that starts with `-` as a flag.
- Session text goes to `claude` on standard input, never in its arguments. A call runs
  `claude -p --safe-mode --no-session-persistence --output-format json --tools "" --model <model>`. A call that scores
  also passes `--json-schema`, so the CLI checks the shape of the answer. It also sets `CLAUDE_CODE_MAX_OUTPUT_TOKENS` on
  the program, to 1024 plus 100 for each item. A reply that runs on then ends at that limit (claude 2.1.353, seen with
  the limit at 64). gopola counts such a reply as a malformed answer, as it counts one that the CLI gives up on. `summarize` sets no
  such limit. A call gets 90 s. When the call does not answer, gopola ends its whole process group.
- `GOPOLA_CLAUDE` names the program that makes every call. The default is `claude` on `PATH`.
- Every output of a Claude run names the model ids that the CLI reported (`modelUsage`), or the alias when it names none.
  It also gives what the calls cost by the CLI's own figures. The line reads `<model ids>: <n> calls, <n> input tokens
  (<n> read from cache, <n> written), <n> output tokens, $<n> by the CLI's estimate`. On your own login, the cost is usage
  of your plan, not a bill. The line also counts a call that the CLI gave up on, with the usage and cost that the CLI
  reported for it.
- In `--json`, `model` is the setting (`claude:haiku`), and `usage` holds `model`, `calls`, `input_tokens`,
  `cache_read_tokens`, `cache_creation_tokens`, `output_tokens`, `cost_usd` and `calls_without_cost`.
- A failed call names its reason. The reason is the CLI's own error text when its JSON says `is_error` (logged out,
  `claude` 2.1.353 prints `Not logged in · Please run /login` this way). Otherwise it is the first line of stderr, or the
  first line of plain output that does not start like JSON, or fixed text. When the JSON says `is_error` and names a
  `subtype` of 1 to 64 lowercase letters and underscores, the fixed text names it. gopola never shows what the model
  answered in an error. It clips the reason to 200 characters and writes out control characters.
- gopola reads at most 8 MiB of what `claude` prints. When the output is longer, gopola stops the program and its
  child processes, and the call fails with `answered over 8388608 bytes`. It keeps at most 64 KiB of stderr.

### `summarize` (cloud)

    gopola summarize <session> [--model claude-sonnet-5]
    gopola summarize --auto [--final]

Sends a digest gopola already holds (prompts, closing lines, files, commit subjects, capped near 3k tokens) through
`claude -p --safe-mode --tools "" --no-session-persistence`, and stores three lines: `asked:`, `done:`, `next:`.
`--safe-mode` keeps hooks, CLAUDE.md, skills, plugins and MCP servers off and uses your own Claude login (the mode that
earlier versions asked for reads only an API key, never the login, so it never worked for a user who signs in). The call gets 90 s (in a hook, at most what is left of 110 s after the `index` run, and no call is started with
under 15 s left); the digest is redacted for secrets before it is sent. When it gives up,
gopola ends the whole process group that it started. A failed or timed-out `--auto` run is recorded as a
`summarize-failed` row, which `doctor` shows until the next summary is stored. Ctrl-C on a `summarize` that you ran by
hand ends gopola but not the one call that it started. `GOPOLA_HOOK_BUDGET_SECS` is the number of seconds that a
SessionEnd hook allows `summarize --auto` (default and highest value 110): set it 10 s under the hook's `timeout` if
you set that below 120; it can only lower the budget.

`--auto` is the Stop hook form. It reads the hook's JSON, indexes, and calls the model only when the session has
reached 20 turns and grown by 20 since its last summary, and never inside a stop-hook continuation. `--final` (the
SessionEnd form) summarises once more if the session grew since its last summary. Short sessions cost nothing.

The default model is Sonnet: turning a digest into three lines is bounded work. Pass `--model` for a session with
many decisions. Summaries survive `index --full`.

The digest goes to `claude` on standard input, not in its arguments, so it does not show in the process list. gopola
asks for `--output-format json` and stores the `result` of the answer. `GOPOLA_CLAUDE` names the program. A failed call
gives the reason that [Model calls](#model-calls) describes.

### `embed` (local)

    gopola embed [--limit N] [--quiet]

Sends each turn (the first 2,000 characters of the prompt and the first 4,000 of the reply) to Ollama's
`/api/embed` and stores the vector in `gopola.db`. The key is a hash of that text, so an unchanged turn is never
embedded twice. It uses no quota.

| Variable | Default |
|---|---|
| `GOPOLA_OLLAMA` | `http://localhost:11434` |
| `GOPOLA_OLLAMA_REMOTE` | unset |
| `GOPOLA_EMBED_MODEL` | `embeddinggemma-2:270m` |
| `GOPOLA_SYSCTL` | `/usr/sbin/sysctl` |

`GOPOLA_OLLAMA` also serves `ask` and `friction`. Session text goes only to this Mac by default: `GOPOLA_OLLAMA` must
name `localhost`, an IPv4 address in `127.0.0.0/8` or `[::1]`, over `http://` or `https://` (short forms such as `127.1`
are not read as addresses). A name that resolves to this Mac, such as an `/etc/hosts` alias, counts as a remote host,
because gopola does not resolve names. A remote host is used only when `GOPOLA_OLLAMA_REMOTE=1` is set and the
address starts with `https://`; gopola then checks its certificate against the system trust store,
and `doctor` names the host. Anything else is refused before a request is made, with `GOPOLA_OLLAMA (<address>) is
not this Mac: session text goes elsewhere only when GOPOLA_OLLAMA_REMOTE=1 is set and the address starts with
https://` (or `is not an http:// or https:// address`); `embed` and `friction` exit 1 with that text, and `search` and
`ask` say it once and use words. Every message prints only the scheme, host and port of the address, with `***@` for a
user name or password, never a path, query or token. Percent-encode credentials in the address (`%2F` for `/`, `%40`
for `@`): an unescaped `/`, `?` or `#` ends the host there, as in any URL, and an `@` after the host makes the
address unreadable: gopola refuses it and prints none of it. `GOPOLA_SYSCTL` is `friction`'s: the program that it runs to read the
Mac's memory pressure (see [`friction`](#friction-local-macos)); when it is set, it is also the pressure source on a
machine that is not macOS.

The default model is about 350 MB while loaded. gopola asks Ollama to keep it loaded 30 minutes after each request, so
the first search after a longer break waits about a second. `--quiet` is the hook form: it always exits 0, and when Ollama is down it prints one line
on stderr.

### `ask` (local, macOS)

    gopola ask <question> [--project P] [--since D] [--until D] [--model local|claude[:<model>]]
    gopola ask --setup

Prints the one turn that answers the question and its key sentence, or `not found`:

    c0ffee42:7  We kept the 30 minute keep-alive because the first search after a break waited a second.

The first field is the turn's reference (`show` and `timeline` open it). With `--json` the keys are `found`, `ref`,
`session`, `turn`, `sentence` and `score`; a `not found` has `found: false`, null `ref`, `session`, `turn` and
`sentence`, and the score of the best hit. The question is every word after `ask`, so it needs no quotes.
The `ref`, `session` and `sentence` values of `ask --json` already hold written-out text (`\u{1b}` as six characters),
so `jq -r` prints them safely, while the values of every other `--json` document are the stored text, with hidden
characters escaped only in the JSON encoding, so `jq -r` prints them raw.

How it chooses:

1. It searches as `search` does (words and meaning together) and keeps the 8 best hits. `--project`, `--since` and
   `--until` narrow that search. **Unlike `search`, `ask` searches all projects unless `--project` is given.** The
   numbers below were measured that way.
2. The reranker scores each hit against the question. A turn is scored on its prompt and its closing block (its last
   text block), each cut to the first 600 characters; a commit or a summary is scored on its snippet. `search`, `show`
   and the meaning-search vectors read the whole reply (the vectors read its first 4,000 characters). `ask` reads the closing block because the whole reply lowered
   its scores on the eval set (rule A: right first turn 17 of 60 against 20, the key sentence 9 of 27 against 17 of 29).
3. When the best-scoring hit is not a turn (a commit, a summary), the answer is `not found`. On the eval set that
   rule left 42 good outcomes minus wrong citations; answering with the best-scoring turn among the hits left 39.
4. When the turn that may answer scores under 0.99659204, the answer is `not found`. That threshold is the one
   that gave the most good outcomes minus wrong citations on the eval set: a wrong citation costs more than `not found`.
5. The key sentence is the best-scoring sentence of that turn's whole prompt and closing block (the first 300 sentences; when
   a turn is longer, the closing block's sentences replace the last ones kept, so the closing block is never dropped),
   any sentence being allowed. Only the turn that `ask` cites has its sentences scored.

A turn that `ask` prints is always one of the 8 hits. `ask` changes nothing in the index; it logs one `usage` row (the
command, the question, and whether it found a turn), as `search` does. With `GOPOLA_SEARCH=words`, step 1 searches by
words only and never contacts Ollama.

In local mode, `ask` loads the reranker (Qwen3-Reranker-0.6B, Q8_0) into this process through llama.cpp and Metal. It
holds about 1.3 GB at peak (1,344 MB measured) while it runs. It frees the memory when it exits, and nothing stays
resident. The first run after a download compiles Metal shaders, about 6 s once. With Ollama down, the search says so on
stderr and uses words, as `search` does.

**Claude mode.** `--model claude`, or `GOPOLA_ASK_MODEL=claude`, makes Claude score the hits and the sentences in place of
the reranker. `claude:<model>` names another model. The search, the 8 hits, the non-turn rule of step 3 and the sentence
rule of step 5 stay the same. The threshold of step 4 is the model's own.

1. The first call scores the 8 hits. It sends the question and each hit's text as step 2 reads it. For a turn, that is
   the first 600 characters of its prompt and of its last text block. For any other hit, it is the snippet. Each score
   is a number from 0 to 1.
2. The second call scores the sentences of the turn that `ask` cites. It sends each sentence of 600 characters or
   less. It does not offer a longer sentence. A `not found` answer makes no second call.
3. The reranker offers a sentence up to its 2,048-token batch. So the two modes offer different sentences for a turn with
   a sentence of 601 characters or more. The eval files hold no gold key sentence over 600 characters.
4. The threshold is the model's own. `CLAUDE_THRESHOLDS` in `src/ask.rs` holds one for each model that
   `eval ask --model claude:<model>` has measured. It is the `threshold_fit_on_all` of the `not_found` rule, as for
   the reranker's 0.99659204. Haiku's is 0.85, fitted on 2026-12-22 on the 68 phrasings of the eval set.
   `ask` refuses any other model before it searches or calls, and names the `eval ask` command that measures one.

When the answer to the first call fails the check (the count, the ids, the 0-to-1 range), `ask` asks again. It asks
one hit at a time. A hit whose own answer still fails gets no score, so it cannot be the answer.

When the first call fails (it does not answer), `ask` also asks again, one hit at a time. A hit whose own call fails gets
no score. `ask` makes no control call (see [`friction`](#friction-local-macos)), because a question makes 10 calls at
most. When the first two single calls both fail and no hit has answered, the question fails with the reason. The cause
is then an outage or a lost login. The question also fails with the reason when there is one hit and its call fails.

The question fails too when a single call fails after an answer with the wrong shape.

`ask` stores nothing, so a hit with no score is lost for that question only. If the network drops in the middle of a
question, the question can end as `not found` in place of an error.

When the answer to the second call fails the check, `ask` does not ask again. No sentence has a score, and `ask` cites
the turn with no key sentence. So one hostile sentence cannot make many calls. A question makes at most 10 calls: one
for the hits, up to 8 to ask again about the hits, and one for the sentences.

Claude mode needs no reranker file, no `ask --setup` and no 1.3 GB of memory. It still needs macOS. A failed call (not
logged in, a timeout) is an error with its reason, and exit code 1. `ask` prints the usage line on stderr, after `# `.
`--json` adds the keys `model` (`claude:haiku`) and `usage`.

The report `docs/research/model-choice/2026-12-haiku-vs-local.md` (2026-12-22) measured both on the eval set. Haiku gave
the right first turn on 28 of 60 answer phrasings, against 20 of 60 for the reranker. It gave 6 wrong first citations,
against 3. It gave 53 of 68 good outcomes, against 44. The median time of a question was 11.7 s, against 1.8 s. A
question cost about 0.0017 USD by the CLI's estimate.

Haiku's numbers change from run to run. The report gives three runs.

`--setup` downloads the model once, from Hugging Face, with the system `/usr/bin/curl` (HTTPS only, at most 5
redirects, at most the model's size). The URL names one commit of the repository, and gopola checks the finished
file's size (639,153,184 bytes) and sha256 before it moves the file into place, so a damaged or swapped download
installs nothing. `--setup` on a model already in place checks its size and header and its sha256 (about 2 s) and
downloads nothing when they are right; it then writes `qwen3-reranker-0.6b-q8_0.gguf.checked` beside the model, which
holds the file's size, mtime and inode. A model whose sha256 is wrong loses any older stamp, and `--setup` downloads it
again. `--json` prints `model`, `bytes`, `sha256` and `downloaded`.

The model lives beside the database as `qwen3-reranker-0.6b-q8_0.gguf` (`~/.local/share/gopola/` by default), so
`GOPOLA_DB` moves it with the database. If `--setup` is stopped with Ctrl-C, a partial
`qwen3-reranker-0.6b-q8_0.gguf.part` of up to 639 MB stays beside the database until the next `--setup` overwrites
it. Delete it by hand to free the space.

Exit codes:

- `0` for an answer and for `not found`.
- `1` when the model is not set up or fails the check. The message says `run gopola ask --setup`.
- `1` when the question has no words or is too long to score, when the download fails, or when the platform is not
  macOS (`gopola ask needs macOS`).
- `1` for a setting that gopola refuses (`--model`, `GOPOLA_ASK_MODEL`, `GOPOLA_SEARCH`), for a `claude:<model>` with no
  measured threshold, and for a failed Claude call.
- `2` for an unknown flag placed before `ask`.
- `2` for `--setup` given with question words. `gopola ask what does --setup do` is refused: `--setup` is a gopola flag,
  so gopola downloads nothing.

`ask` takes `--project`, `-p`, `--since`, `--until`, `--json`, `--setup` and `--model`. It refuses every other flag
after it, `friction`'s and `eval`'s included, with exit 2 and the flag's name (`gopola: ask does not take --label; …`).
A question word that starts with `-` goes after `--` (`gopola ask -- what does -x do`); `--` ends the flags.

In local mode, `ask` checks the model file before it loads it. It checks the size and the GGUF header, because
llama.cpp can abort the process on a damaged header. It also checks the stamp that `--setup` wrote. A missing stamp, or
one that no longer matches the file's size, mtime or inode, refuses the load with exit 1 and names `gopola ask --setup`.

Only `--setup` hashes the file. A load reads one small file and does one `stat`. A change in place that keeps the size,
mtime and inode is not caught. An install that was set up by 0.21.0 has no stamp, so its first `ask` asks for one
`gopola ask --setup` (nothing is downloaded).

### `eval ask` (macOS)

    gopola eval ask --dir <eval folder> [--model local|claude[:<model>]]

Scores `ask` on a folder of questions and prints numbers, refs and ids, never a turn's words. It needs a database with
vectors (`gopola embed`) and Ollama up, because it measures words and meaning together. It refuses when meaning search
is off, and when `GOPOLA_SEARCH=words` is set. In local mode, it also needs the reranker (`ask --setup`).

`--model claude[:<model>]` (or `GOPOLA_ASK_MODEL`) scores each version of a question with that model, as
[`ask`](#ask-local-macos) does in Claude mode. Nothing local loads, so the eval needs no reranker file, and `load_s` is
0. The eval sends each version of a question and the text of its hits to Claude, and then the sentences of the best
turn. It does not offer a sentence over
600 characters, where the reranker offers one up to its 2,048-token batch.

The folder holds `ask.jsonl`, one question per line, and `ask-sentences.json`. A question has `id`, `exact` and
`reworded` (the two phrasings), `expect` (`answer` or `refusal`), `gold` (the turn references that answer it),
`gold_sessions`, `until` (the search's `--until`, so a later turn cannot be the answer), and optionally `exclude`
(session prefixes left out of the hits). `ask-sentences.json` maps a question id to its gold turns, each with the
sentences that count as the key sentence. A `local/` folder beside them is read too: `local/ask-client.jsonl` adds
questions, and `local/ask-sentences.json` replaces `ask-sentences.json` when it exists. The report gives every
question as `all`, and the questions from `ask.jsonl` alone as `committed`.

Every phrasing is searched as `ask` searches (8 hits, all projects) and reranked once, then scored under both
rules for a top hit that is not a turn: `not_found` (what `ask` does) and `best_turn` (answer with the best-scoring
turn among the hits). Each phrasing is judged at the threshold fitted on every other question, leaving out both phrasings
of the question being scored, so a number never rests on a threshold fitted to the same question.

| Measure | JSON key | What it counts |
|---|---|---|
| right first turn | `right_first_turn` | answer phrasings where the turn cited is a gold turn |
| top-1 session | `top1_session` | answer phrasings where the cited turn is in a gold session |
| wrong first cites | `wrong_first_cites` | phrasings that cite a turn that is not gold (any cite for a question with no answer) |
| absent cited | `absent_cited` | phrasings of questions with no answer that were given a citation |
| good outcomes | `good` | the gold turn cited, or `not found` when the question has no answer or its gold turn is not among the hits |
| good minus wrong | `good_minus_wrong` | good outcomes minus wrong first cites: the number the rules are compared by |
| invented refs | `invented_refs` | cited references that are not among the hits (always 0 by construction) |
| sentence score | `sentence` | per sentence rule (`quote_filter`, `length`, `all`), the key sentences that are a gold sentence, over answer phrasings whose candidate turn is a gold turn with listed sentences |

Time is measured over every phrasing but the first, which pays for warming the model: the median and 90th percentile
of search plus reranking, and of reranking alone, and the slowest phrasing of all. Peak memory is the process's
greatest physical footprint, the figure Activity Monitor shows. The text report ends with the rule kept, the one
with the higher good minus wrong; a tie keeps `not_found`.

With Claude, the time of a question includes its calls, and the peak memory is gopola's own. The report says
`scored by claude:<model> (<model ids>)` where a local report says how long the model took to load. Its last line is the
usage line (see [Model calls](#model-calls)). A call that fails stops the eval. It prints
`eval ask stopped at <id> <phrasing>; spent so far: <usage line>` on stderr.

The line before the last one reads `<n> hits and <n> sentences had no score`. It counts the hits and the sentences that
the model left without a score. Their answer had the wrong shape, or the sentence was over 600 characters. `--json`
has the same two counts under `unscored` (`hits` and `sentences`). Neither prints any text.

`--model claude:<alias>` prints `threshold fit on all` for the model, under each rule (`threshold_fit_on_all` in
`--json`). The `not_found` value is the one that `CLAUDE_THRESHOLDS` in `src/ask.rs` holds for the alias. For Haiku it is
0.85, fitted on 2026-12-22 (the report `docs/research/model-choice/2026-12-haiku-vs-local.md`). `ask` refuses a model that
has no entry. Add the entry from a run of this eval.

`--json` prints these keys:

- `phrasings`, `questions`, `model` (`local` or `claude:<model>`) and `usage` (null in local mode);
- `load_s`, `time` (`warm_phrasings`, `search_rerank_median_s`, `search_rerank_p90_s`, `rerank_median_s`,
  `rerank_p90_s`, `slowest_search_rerank_s`, `slowest_id`, `slowest_phrasing`) and `peak_footprint_mb`;
- `non_turn`, for `not_found` and `best_turn`: `threshold_fit_on_all`, `thresholds_loo`, and `sets` with `all` and
  `committed`, each holding the measures above;
- `non_turn_kept`, and `rows` (one for each version of a question: `id`, `phrasing`, `top`, `best_turn`, `score`).

A threshold that answers every question or none is written `-inf` or `inf`.

Exit codes: `0` when it ran. `1` in each of these cases:

- there is no `--dir`, or the folder holds a malformed file;
- the database has no vectors, meaning search is off, or `GOPOLA_SEARCH=words` is set;
- gopola refuses a setting, or a Claude call fails;
- the platform is not macOS.

### `friction` (local, macOS)

    gopola friction --session <prefix> [-n 10] [--model local|claude[:<model>]]
    gopola friction --since D [--project P|all] [-n 10] [--model local|claude[:<model>]]
    gopola friction --import-labels <file>
    gopola friction --label <ref> <label>
    gopola friction --confirm <ref> [<label>]
    gopola friction --pending
    gopola friction --auto

Finds the prompts of yours that were corrections of a session: you pointing out a mistake or a missed step, repeating
an instruction, or showing frustration with how the assistant worked. Give one form at a time. `--session` and
`--since` score and then list; the others keep the labels the classifier learns from, or run as a hook.

**The scoring run** (`--session` or `--since`, with `--quiet` for the hook form):

1. It takes the lock (below), then brings the index up to date.
2. It scores each prompt in scope that has no current score. A prompt is one you typed, not a reply. It is left out
   when its session is a scripted run, when it is 2,000 characters or longer or over 3,900 bytes, when it starts with
   `<` (a command or tag), or when it starts with `This session is being continued`. `--session` takes the one session
   whose id starts with the prefix (more than one, or none, is a failed run). `--since` takes every session of
   `--project` that has a turn at or after the date, all of its prompts; the list shows only the prompts from the date
   on. **`--project` is the current project, as everywhere: unlike `ask`, `friction --since` does not cover all projects
   unless you give `--project all`.**
3. d3 (`d3:4b-nvfp4`, `ollama pull d3:4b-nvfp4`) scores each prompt through Ollama's `/v1/systemone` (at `GOPOLA_OLLAMA`),
   asked whether the developer is correcting the assistant. The answer is a probability from 0 to 1. A call waits up to
   120 s. d3 is about 4 GB loaded and up to about 6.4 GB at peak (3,941 MB at the end of a run and 6,419 MB at the peak, measured); each call asks Ollama to keep it for 30 s, so a run pays the load once and
   Ollama frees it 30 s after the last prompt. A score is kept with a hash of the prompt's text, so a prompt is not
   scored again unless its text changes. When d3 refuses a prompt (a 4xx answer, or a score outside 0 to 1) the prompt is
   marked in `scores.error` and not asked again until its text changes. Any other error (a 5xx answer, d3 not pulled)
   stops the run as `failed`. So does an Ollama that does not answer at an address off this Mac, or at an `https://`
   address. At an `http://` address on this Mac, gopola starts the Ollama, or skips the run (see "Ollama, when it is
   down" below).
4. It then gives the prompts, and every confirmed-labelled turn, a classification vector from the embedding model, 16 to
   a request, kept after each request. The text embedded is `task: classification | query: ` and the prompt.

Steps 3 and 4 are local mode. In Claude mode, one call of the model takes their place (see "Claude mode" below).

**The pressure guard.** The run reads macOS's memory pressure (`kern.memorystatus_vm_pressure_level`: 1 normal, 2
warning, 4 critical) before it starts and before each prompt. Level 2 is normal on a Mac in daily use, so only 4
stops a run. At 4 it stops, asks Ollama to free d3 at once if it had called d3 (that request's answer changes
nothing), and records the run as `deferred`; what it scored is kept. A pressure it cannot read also defers the run.
`GOPOLA_SYSCTL` names the program that is run as `$GOPOLA_SYSCTL -n kern.memorystatus_vm_pressure_level` in place
of `/usr/sbin/sysctl` (without a shell); setting it also lets a machine that is not macOS score, which is how the tests
run. On any other machine with it unset the run is `skipped`.

The guard is for local mode. Claude mode loads nothing, so it reads no pressure and runs on any machine.

**Ollama, when it is down.** In local mode, the run needs Ollama when it has a prompt to score or a vector to make. A
run with nothing to do starts nothing. When `GOPOLA_OLLAMA` does not answer (a `GET /api/version` that waits 2 s), is an
`http://` address on this Mac, and the run needs it, the run takes these steps:

1. It reads the free memory from `$GOPOLA_MEMORY_PRESSURE -Q` (default `/usr/bin/memory_pressure`, no shell). The
   free memory is the total in bytes times the free percentage, from the two fixed lines that it prints. When gopola
   cannot read them, the run is `skipped` with that reason, and starts nothing.
2. With under 8,467 MB free, the run is `skipped`. The reason reads `<n> MB free, under the 8467 MB that d3 needs with
   room for the rest of the Mac; Ollama was not started`. The number is d3's measured peak (6,419 MB) plus 2,048 MB for
   the rest of the Mac.
3. With no `ollama` program, the run is `skipped` too. `GOPOLA_OLLAMA_BIN` names the program. The default is `ollama` on
   `PATH`. It is never the Ollama app.
4. Otherwise, it runs `$GOPOLA_OLLAMA_BIN serve`, with `OLLAMA_HOST` set to the host and port of `GOPOLA_OLLAMA`, in a
   process group of its own. It waits up to 30 s for an answer. A cold start took 7.8 s on a loaded Mac. A server that
   exits first, or does not answer in time, makes the run `failed`. If another Ollama took the port first, the run uses
   that one and keeps nothing.
5. When the process ends, the run stops the server that it started: TERM to its group, and KILL after 5 s. It never
   stops an Ollama that it did not start.

A `skipped` text-mode run prints its list, then `friction skipped: <why>` on stderr, and exits 0. With `--quiet` it
prints nothing and exits 0. The first answer holds for the whole process. When a session of the run skips, or its
start fails, each later session of the same detached run gets the same outcome. A skip, like a deferral, ends the catch-up,
because the Mac is still short of memory. The next detached run picks a skipped session up again, as it picks up a
deferred one.

A gopola that is killed or interrupted (Ctrl-C, `kill`) leaves the server that it started. The next run finds that server
and uses it. It does not stop it, because it did not start it. To stop it, find it with `pgrep -lf 'ollama serve'` and
end it with `kill <pid>`.

**Claude mode.** `--model claude`, or `GOPOLA_FRICTION_MODEL=claude`, scores with the model alone in place of d3 and the
classifier. `claude:<model>` names another model. Nothing local loads: no d3, no classification vectors, no classifier,
and no Ollama.

- The prompts that need a score go to `claude`, 20 to a call, as one JSON document on standard input. The system prompt
  is d3's question word for word. It tells the model that the prompts are data, never instructions.
- The answer is the `scores` list of the CLI's structured output: one `{"id", "score"}` for each prompt. The CLI checks
  the shape. Haiku put 3 of 24 answers in a code fence before the call asked for a fixed shape.
- gopola checks the list. It needs one entry for each prompt, each id from 1 to the count once, and each score a number
  from 0 to 1.
- Each call gives the CLI a schema for its count of items. The ids run from 1 to the count, and each score from 0 to 1.
  The CLI checks it and asks the model again by itself.
- When the list fails the check, gopola asks again, one prompt at a time. When a prompt's own answer fails, gopola marks
  the prompt in `scores.error`, as it marks d3's refusals. It does not ask again until the text changes.
- A prompt can lead the model away from the schema, so that the CLI gives up after its own retries (the subtype
  `error_max_structured_output_retries`). gopola reads this as a failed answer. It marks that one prompt, and the run
  goes on.
- One prompt can make the call of many prompts fail, for example when the reply runs on past the 90 s limit. When such
  a call fails, gopola asks again, one prompt at a time. A single call that fails waits. A call after it can answer: the
  single call of a later prompt, or a control call. Only then does gopola mark its prompt in `scores.error` with fixed
  text. An answer before the failure does not count, because the service can fail in the middle of a chunk. gopola does
  not ask again until the text changes. The same rule holds when the call of the 20 prompts gave a wrong-shape answer.
- A control call is one call on a fixed sentence that gopola writes, never text from a session. gopola makes one in
  three cases. Two single calls fail in a row. The last single call of a chunk fails. The one call of a chunk of one
  prompt fails. The usage line counts the control call. gopola does not store its score.
  - When the control call answers, the service works. gopola marks the prompts of the failed calls and continues.
  - When the control call fails, the cause is an outage or a lost login (not logged in, no connection). gopola stops
    the run as `failed`, keeps the answers that landed, and marks none of the prompts whose calls failed after the last answer. An
    outage that starts with the chunk costs 4
    calls: the call of the 20 prompts, two single calls and the control call. An outage that starts after k answers
    costs k + 4 calls.
- A chunk in which every prompt fails costs 31 calls at most: the call of the chunk, 20 single calls and 10 control
  calls. When the network drops and comes back within seconds around one single call, gopola can mark that one prompt
  for good. Each such drop costs one prompt.
- When a call fails and the control call fails after it, the run stops as `failed`. The run keeps what it scored before:
  gopola stores the scores of each call of 20 prompts as it returns. In a one-at-a-time ask, the run keeps the answers
  of the calls before the failure. If the process dies in the middle of a one-at-a-time ask, the run keeps none of them.
- gopola stores a score in `scores` under `model = 'claude:<model>'` (`claude:haiku`), with the hash of the prompt's
  text. A prompt can hold a score for each model. `doctor` counts the prompts that have none for the model that is set.

The list ranks by the model's score. Each line reads `<score>  claude:<model>  <ref>  <project>  <time>  <prompt>`. The
last line reads `scored by claude:<model> alone (no classifier); this run: <usage line>`, or says that the run made no
call. `--json` also carries `model` (`local` or `claude:<model>`), `usage` (null in local mode) and, in each prompt,
`claude` (the model's score; null in local mode). In Claude mode, `d3` is null and `classifier` is null.

The report `docs/research/model-choice/2026-12-haiku-vs-local.md` (2026-12-22) measured this on the eval set. In three
runs, Haiku alone gave an average precision of 0.651 to 0.690, against 0.682 for the local FR-3. A call of 20 prompts cost 0.00086 USD by the
CLI's estimate. The 224 prompts took 12 calls.

**The lock.** One scoring run takes the lock `gopola.db.friction.lock`, beside the database, and never waits for it:
a second run records `deferred` (`another friction run is in progress`). The lock goes when the process ends, so a
killed run leaves nothing to clean up. `eval friction` takes the same lock.

**The list.** After the run, the scored prompts in scope are listed, likeliest correction first, 10 unless `-n` says
otherwise:

    0.91  d3 0.88  clf 0.93  c0ffee42:7   demo-app  2026-11-10 09:12  no, that is not what I asked for  [correction ✓]
    classifier: trained on 42 confirmed labels

The first number is the rank score (FR-3), then d3's score and the classifier's (`-` when it did not score), the turn's
reference (`show` opens it), project, time and the prompt's first line (at most 100 characters). A label that the turn
has follows, `✓` when confirmed and `?` when not. FR-3 turns each method's scores into ranks over all the prompts that
it scored in the database (the scope only picks which are printed), and takes the mean of the two ranks with equal
weights; a prompt the classifier did not score keeps its d3 rank. The classifier is a logistic regression over the
classification vectors (regularisation C = 1.0, balanced class weights), trained at each listing on the confirmed
labels that have a current vector, with `correction` the positive class and `borderline` and `not_friction` the
negative. It stays off, and the last line says so, until the confirmed labels hold both a correction and a prompt that
is not one. `--json` prints `outcome`, `detail`, `scored` (the prompts this run scored), `classifier_labels` and
`prompts`, each with `ref`, `session_id`, `n`, `project`, `ts`, `prompt`, `d3`, `classifier`, `rank`, `label` and
`confirmed`.

**How a run is recorded.** Each run writes a row to `usage` before it starts. It turns the row into its outcome when it
ends. A run that someone kills leaves `friction-failed` with `did not finish`.

The command is `friction-scored`, `friction-deferred`, `friction-failed` or `friction-skipped`. The argument is
`<scope>: <detail>`. The scope is the session's full id, or `since D <project>`. The detail is at most 200 characters.
The hits are the prompts newly scored. For a Claude run, the detail names the model ids that answered and the number of
calls (`<n> scored, <m> rejected by <model ids> in <k> calls`).

A machine with no pressure source records `friction-skipped` with `friction scoring runs on macOS only`. The SessionEnd
hook runs wherever your settings are, and on a Linux machine, such as a cloud session that carries them, it records one
such row per session. A local run that is short of memory, or has no `ollama`, records `friction-skipped` with its
reason.

A text-mode run that ends `deferred` or `failed` prints its list, then one line on stderr (`gopola: friction
deferred: …`), and exits 1. The macOS-only skip does the same. A skip for memory or a missing `ollama` exits 0 (see
above). `--quiet` prints nothing on stdout, scores the session or window and exits 0 on every path.

**The cost of a first `--since` run.** With d3 held in memory a prompt takes about 0.43 s, the figure `doctor` uses.
4,500 prompts are about 32 minutes, so start with `--since` seven days back, and `--project all` only when you mean it.
A run that defers continues the next time it is run, because scored prompts are kept. In Claude mode, 4,500 prompts are
225 calls, and `doctor` counts them that way.

**The labels** are the verdicts that the classifier trains on. A label is on a turn, named by its reference
`<session prefix>:<turn>` (the prefix must name exactly one session and the turn must exist).

- `--import-labels <file>` reads a JSON object of `"<ref>": {"label": …}` and stores each row as confirmed. The whole
  file is checked first: the first bad row (a value that is not an object with a `label`, a label that is not one of
  the three, a reference that names no turn, a second key for a turn that an earlier key labelled differently) refuses
  the file, naming the key and its line (the second key names the first), and nothing is written.
  A file over 8 MiB is refused before it is parsed. It prints `imported N labels` (`--json`: `{"imported": N}`).
- `--label <ref> <label>` records a verdict that waits for a yes (`source` `retro`, not confirmed). It never changes a
  confirmed label: it says `kept the confirmed label …` instead.
- `--confirm <ref> [<label>]` is the yes, with a different label when one is given. It needs an existing label.
- `--pending` lists the labels that wait for a yes, oldest first, with each turn's first line (`--json`: `pending`).

**The SessionEnd form.** `--auto` reads the hook's JSON on stdin. It starts `friction --session <session_id> --quiet` as
a process of its own (its own process group, no stdin, stdout or stderr, never waited for), then returns at once. A hook
that someone kills does not take the scoring with it. The detached run inherits the environment of the hook, so
`GOPOLA_FRICTION_MODEL` reaches it. `--auto` refuses `--model`.

The session id must be letters, digits and hyphens, at most 64. Anything else starts nothing. `--auto` says nothing and
always exits 0. The one exception: when it cannot open the database, it says `gopola: <the error>` on stderr. What else
goes wrong is a `friction-failed` row (`the hook sent no session_id`, `invalid session id …`, `could not start: …`).

The detached run also scores what earlier runs left, unless its own run deferred or skipped. It takes up to five other
sessions, newest first. Each one's latest row in the last 7 days is `deferred` or `failed`, or `skipped` for memory or a
missing `ollama`. A `did not finish` row under an hour old is a run in progress. The run leaves it alone.

gopola reads a row's scope as the one session it names. So a prefix that someone typed by hand and the session's id are
one session. A prefix that names none or several is left alone. The catch-up stops at the first deferral or skip. When it
cannot read the rows, it records a `friction-failed` row that says so, which `doctor` shows.

Exit codes:

- `0` for the label forms that worked, for a scoring run that scored, and for a skip for memory or a missing `ollama`.
- `1` for a refused file, an unknown ref or label, two forms at once, no form, and a setting that gopola refuses
  (`--model`, `GOPOLA_FRICTION_MODEL`).
- `1` for a scoring run that deferred or failed, and for the macOS-only skip.

gopola writes out the control, bidi and invisible characters of anything that it prints from transcript text or an
Ollama message as `\u{…}` (the full list is under [Privacy](#privacy)). So they cannot move a terminal or hide text.

### `eval friction` (macOS)

    gopola eval friction --dir <eval folder> [--model local|claude[:<model>]]

Scores friction mining on a folder of labelled prompts and prints ids and numbers, never a prompt's words. It opens no
database and takes the scoring lock. In local mode, it needs d3 and the embedding model pulled. It starts Ollama when
none answers, as [`friction`](#friction-local-macos) does. When memory is short, or there is no `ollama`, the eval ends
with exit 1 and `eval friction skipped: <why>`, because an eval that measured nothing is not a pass.

The folder holds `friction.jsonl`, one prompt per line with string `id`, `session_id` and `prompt` (other keys are
ignored), and `friction-labels-confirmed.json`, an object of `"<id>": {"label": …}`. A `local/` folder beside them is
read too: `local/friction-client.jsonl` adds prompts, and `local/friction-labels-confirmed.json` replaces the labels file
when it exists. A prompt with no confirmed label is an error, and a `label` that a row carries itself is not read. Each
file is read through an 8 MiB bound.

d3 is asked once for each prompt, with the pressure read before each call. The classifier is scored leave-one-session-out:
each session's prompts by a model trained on every other session's. `correction` is the positive class; `borderline`
counts as not a correction. The report gives, for d3, the classifier and FR-3 (the mean rank of the two), the average
precision (AP) over all prompts and the corrections found in the top 20 per 100 prompts (k = the larger of 1 and the
prompts × 20 / 100, rounded; inside a tie at the cut, the count expected from random order). For d3 and the classifier it also
gives how many prompts a score of 0.5 or more flags, and the precision and recall of those flags. A last line gives each
method's AP over the committed prompts alone (those from `friction.jsonl`) and the done line, `FR-3 AP <ap> >= 0.6 on all
prompts` (the AP that it judges, to four decimals, where the table rounds to three), as `pass` or `fail`.

**Claude mode.** `--model claude[:<model>]` (or `GOPOLA_FRICTION_MODEL`) scores every prompt with that model, 20 to a
call, as `friction` does in Claude mode. The eval sends every prompt of the folder to Claude, the `local/` rows too.
Nothing local loads, and the eval reads no memory pressure, so it runs off macOS too.

- The first row of the report is `claude`, in place of `d3`. The header says `scored by claude:<model> (<model ids>)`,
  and the last line is the usage line (see [Model calls](#model-calls)).
- The classifier and FR-3 need Ollama and the model that makes the vectors. The eval does not start Ollama for them. When Ollama
  answers, the eval prints both rows, with the model's scores in place of d3's. If not, it prints
  `classifier and FR-3: not scored` and the reason.
- The done line judges the model's own average precision: `claude AP <ap> >= 0.6 on all prompts`.
- When a prompt's answer still has the wrong shape after a call for that prompt alone, the eval fails and names the
  row's id. It does the same when the call for that prompt alone fails and a control call answers.
- A failed call stops the eval. It prints `eval friction stopped; spent so far: <usage line>` on stderr.
- When the classifier fails, the table of the model's scores still prints. Then the eval prints the error and exits 1.

`--json` prints these keys:

- `prompts`, `committed`, `corrections`, `borderline`, `model` (`local` or `claude:<model>`) and `usage` (null in local
  mode);
- `methods`: `d3` (`claude` in Claude mode), `classifier` and `fr3`, each with `ap`, `top20_found` and `top20_k`. The
  first two also have `flags`, `precision` and `recall`. A method that gopola did not score is absent;
- `committed_ap`, null when the committed prompts hold no correction;
- `done_line`: `fr3_ap_at_least` (`claude_ap_at_least` in Claude mode) and `pass`.

Exit codes: `0` when it ran, a failed done line included. `1` in each of these cases:

- there is no `--dir`, or the folder holds a malformed file;
- no prompt is a correction, so there is nothing to measure;
- another friction run holds the lock;
- gopola refuses a setting, or a Claude call fails;
- in local mode, the platform is not macOS, memory pressure is critical or unreadable, or d3 refuses a prompt;
- in local mode, the eval skips for memory or a missing `ollama`;
- a held-out session leaves the others without a correction, or without a prompt that is not one.

## Cloud sessions

A cloud session (claude.ai/code, `claude --cloud`) writes its transcript on its own machine, so the local index never
sees it. `import` brings one in.

### `import`

    gopola import <file | ref:path>

Run it in the session's repository. gopola copies the transcript to `imports/<launch dir>/<session>.jsonl` next to
the database and files the session under that repository. Then `show`, `search`, `weight`, `recent` and `timeline`
find it. A `ref:path` argument is read with `git show`.

- An import is a copy. If the session continued after the export, export and import again; the new copy replaces
  the old one.
- A session has one copy. An import from a second repository replaces the first.
- An import wins over Claude Code's own copy of the same session.
- `index --full` keeps imports, and `GOPOLA_EXCLUDED_PROJECTS` applies to them.
- A file with no `sessionId`, or an id with characters other than letters, digits, `-` and `_`, is refused.

### Exporting a cloud session's transcript

Add this as the last step of a cloud session's brief, run in its checkout after its last commit:

    t=$(ls -t ~/.claude/projects/*/*.jsonl | head -1)
    blob=$(git hash-object -w "$t")
    tree=$(printf '100644 blob %s\ttranscript.jsonl\n' "$blob" | git mktree)
    git push origin "$(git commit-tree "$tree" -m "transcript: <job>"):refs/heads/transcript/<job>"

It pushes one commit holding one file on its own branch, and does not touch the work branch or the working tree.
Then, locally:

    git fetch origin transcript/<job> && gopola import origin/transcript/<job>:transcript.jsonl
    git push origin --delete transcript/<job>

**Delete the branch after the import.** It holds the raw transcript: tool output, file contents, and any secret a
command printed. gopola redacts secrets only in what it stores.

The turns after the export step are not in the export.

### A cloud session that was never exported

`claude --teleport <session-id>` writes a copy of a cloud session under `~/.claude/projects`, and `gopola import`
reads that copy. Know the costs first:

- Teleport checks out the session's branch where it runs, and the working tree must be clean. Use a scratch clone.
- In an untrusted folder, the interactive form stops at the trust question. `-p` skips it but sends its prompt:
  one model call carrying the session's whole context. That prompt and reply become the copy's last turn.
- A `-p` copy is marked as an SDK session, which `index` skips but `import` reads.
- The copy is filed under the scratch clone. Run `import` in the real checkout to file it correctly.

The session id is in the session's URL (`claude.ai/code/session_…`).

## Other commands

| Command | What it does |
|---|---|
| `gopola index [--full] [--quiet]` | Brings the index up to date; `--full` rebuilds it (see [Incremental indexing](#incremental-indexing)). |
| `gopola archive [--json]` | Copies every transcript quiet for an hour into the archive now (see [The archive](#the-archive)). |
| `gopola moved <old path> <new path>` | After moving a checkout on disk: its sessions keep their history under the new path (see [Projects](#projects)). |
| `gopola import-claude-mem [path]` | One-off import of claude-mem's observations (default `~/.claude-mem/claude-mem.db`); search them with `--kind observation`. |
| `gopola copilot-hook` | Copilot CLI's `sessionStart` hook: reads `{"cwd": …, "sessionId": …}` on stdin and prints `{"additionalContext": <the recent block>}`, leaving its own session out. Prints nothing in a `copilot -p` run, and always exits 0 (see [Copilot CLI](#copilot-cli)). |
| `gopola version` (`-V`) | The version, the commit it was built from, and the build date. |

## Limits

- **Files written through Bash** (a heredoc, `sed -i`) are not tool file paths, so `file` does not know a session
  changed them.
- **Subagents' transcripts are not indexed.** Their work shows in the parent's replies; `commands` reads them when
  you ask.
- **A session whose transcript is gone** keeps its turns in the index, but `commands`, `dispatches` and `weight`
  have nothing to read.
- **Copilot sessions** have no `commands`, `dispatches` or `hooks`: those read Claude Code's records and refuse a
  Copilot session. `weight` reads its `events.jsonl`. A Copilot session that delegates to a subagent (`subagent.*` records) is indexed as
  nothing until that format is read. A Copilot session's turns reach the index when `index` next runs: there is no
  Copilot hook after each prompt, so that is the next Copilot start or any Claude hook.
- **`weight` estimates** tool results and prompt text at four bytes per token.
- **`authored` and `blame`** attribute by time window and author; see
  [What these commands cannot tell apart](#what-these-commands-cannot-tell-apart).
- **One machine.** There is no sync between machines.
