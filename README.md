# wombat

Distill coding-agent session logs (**Codex**, **Claude Code**, **OpenCode**, **Pi**, **OMP**, **Hermes Agent**, **Aside**, **Gemini CLI**, **Kilo Code**, **Qwen Code**, **Crush**, **Copilot CLI**, **Continue CLI**, **iFlow CLI**, **CodeBuddy**, **Aider**, **Mistral Vibe**, **Goose**, **Droid**, **Kiro**, **Antigravity**, **Dazzi**) into a prefix-stable plain-text mirror directory, then index and search user–assistant dialogue via the external [`minsync`](https://github.com/NomaDamas/MinSync) CLI (`>= 0.7.5`) using **SPLADE** (`KURE-Sparse-nano`), **dense embeddings** (`Qwen/Qwen3-Embedding-0.6B`), and **incremental content-defined chunking**.

Designed as an external CLI datasource for **AutoRAG**.

## Architecture

1. **Dialogue-only parsers (`src/parsers/`)** — strip system/developer prompts, injected `AGENTS.md` / `<environment_context>` / `<system-reminder>` blocks, reasoning/thinking traces, tool calls, tool outputs, and file-history snapshots at parse time:
   - **Codex** (`~/.codex/sessions`, `~/.codex/archived_sessions`): streaming `.jsonl` and zstd `.jsonl.zst` rollouts.
   - **Claude Code** (`~/.claude/projects`): project `.jsonl` transcripts (skips `isMeta`, slash-command stdout, snapshots, and `subagents/` sidechains by default).
   - **OpenCode** (`~/.local/share/opencode`): `opencode.db` v2 (`session_v2`/`session_message`), v1 (`session`/`message`/`part`), and legacy `storage/` JSON trees via WAL-safe read-only SQLite snapshots.
   - **Hermes Agent** (`~/.hermes` or `$HERMES_HOME`, plus `profiles/*`): `state.db` `sessions`/`messages` (read-only, WAL-safe) and `sessions/session_*.json` snapshots for sessions absent from any DB. Cron-run sessions, `/tmp` cwd sessions, harness `[System note:]` prompts, context-compaction summaries and failed/hidden turns are skipped.
   - **Aside browser agent** (`~/.aside`, account dirs `u/<n>`): `sessions/<date>_<id>/messages.jsonl` plus titles/triggers from `state.db` (read-only, WAL-safe). Only `user` and assistant `text` blocks are kept (steer messages included); thinking, tool calls/results, recalled memories, compaction summaries and routine-triggered assistant output are dropped. Subagent/forked-worker sessions, routine and ephemeral sessions are skipped unless `--include-subagents` / `--include-ephemeral`.
   - **Gemini CLI** (`~/.gemini`, or `$GEMINI_CLI_HOME`): `tmp/<project>/chats/session-*.jsonl`. The log is replayed like Gemini CLI does (message upserts, `$patch`, `$rewindTo`, `$set.messages`); only `user` and `gemini` message text is kept — thoughts, tool calls/results, `info`/`error` notices, `<session_context>`/hook context and slash-commands are dropped. `kind: "subagent"` sessions are skipped unless `--include-subagents`.
   - **Kilo Code CLI** (`$XDG_DATA_HOME/kilo`, default `~/.local/share/kilo`): `kilo.db`, which uses OpenCode's `session`/`message`/`part` tables; same filtering as OpenCode, but sessions are a separate agent (`kilo:<id>`, `--agent kilo`, `sources.kilo`, `--source kilo=…`). OpenCode's own `opencode*.db` is never read as Kilo, and vice versa.
   - **Qwen Code** (`~/.qwen`, or `$QWEN_HOME`): `projects/<encoded-cwd>/chats/<session-id>.jsonl` (v0.27). Only `type: user|assistant` records are read (harness snapshots also carry `message.role: user` and are ignored); `thought` parts, tool calls/results, slash commands and `/tmp`-style cwds are dropped. The title comes from the sibling `<id>.title.json`.
   - **Crush** (Charm; `$XDG_DATA_HOME/crush`, default `~/.local/share/crush`): follows `projects.json` to each project's `.crush/crush.db` (SQLite, read-only/WAL-safe). Only `text` parts of `user`/`assistant` messages are kept; `reasoning`, `tool_call`, `tool_result`, `finish` parts, summary messages, and child (agent) sessions are dropped. Project dirs under `/tmp`-style paths are skipped unless `--include-ephemeral`. A project dir, its `.crush` dir, or a `crush.db` file also work as `--source crush=…`.
   - **GitHub Copilot CLI** (`~/.copilot`, or `$COPILOT_HOME`): `session-state/<session-id>/events.jsonl` plus `workspace.yaml` (title, cwd, timestamps). Only `user.message` (`content`, i.e. what you typed) and `assistant.message` text are kept; `transformedContent`, `reasoningText`, tool requests/executions, `system.message`, `instruction.update` and empty tool-only assistant messages are dropped. `/tmp`-style cwds are skipped unless `--include-ephemeral`.
   - **Continue CLI** (`cn`; `~/.continue`, or `$CONTINUE_GLOBAL_DIR`): `sessions/<session-id>.json` (one JSON file per session; the sibling `sessions.json` is only an index used for the creation time). Only `user`/`assistant` `message.content` text is kept (string or `text` parts); tool-calling assistant entries (`toolCalls`), tool/system messages and images are dropped. Source field: `sources.continue`; `--agent continue`.
   - **iFlow CLI** (`~/.iflow/projects/<encoded-cwd>/session-<id>.jsonl`): Claude-Code-shaped logs read with the Claude Code parser (same filtering: tool use/results, thinking, sidechains, meta records dropped), but indexed as a separate agent (`iflow:<id>`, `--agent iflow`, `sources.iflow`, `--source iflow=…`; a root may be `~/.iflow` or its `projects/`).
   - **CodeBuddy Code** (`~/.codebuddy`, or `$CODEBUDDY_CONFIG_DIR`): `projects/<encoded-cwd>/<session-id>.jsonl`. Only `type: message` records with role `user`/`assistant` are read (`input_text`/`output_text` parts; epoch-ms string timestamps); `function_call`, `function_call_result`, `reasoning`, `file-history-snapshot`, `session-meta`, `summary`, `turn-metrics` are dropped, and `/tmp`-style cwds are skipped unless `--include-ephemeral`.
   - **Aider** (`<project>/.aider.chat.history.md`; there is no global store, so give a project dir, the history file, or a parent dir to search up to 4 levels deep, skipping `.git`/`node_modules`/`target`/venvs): the markdown log is split into one session per `# aider chat started at <time>` header. `#### ` lines (consecutive ones = a multi-line prompt) are the user, plain blocks are the assistant; `> ` notices (banner, `Tokens:` accounting, command output) and `/command` prompts (`/help`, `/run`, `/clear`…) are dropped. Aider records no tool or thinking data, so `trace` shows the history lines. `--agent aider`, `sources.aider`, `--source aider=…`; projects under `/tmp`-style dirs need `--include-ephemeral`.
   - **Mistral Vibe** (`~/.vibe`, or `$VIBE_HOME`): the unified session store `logs/session/unified/<session-id>/` (`CURRENT` -> `generations/<g>/manifest.json` -> content-addressed `chunks/<sha256>.json`; format `mistral.vibe.unified-session-store/v1`, read-only). Dialogue is the checkpoint `history`; only `user`/`assistant` `text` parts are kept (`tool_call`, `tool` results, `reasoning`, system prompt dropped). Title/cwd/times from `meta.json`; sub-sessions (`parent_session_id`) and `/tmp`-style cwds are skipped unless `--include-subagents` / `--include-ephemeral`.
   - **Goose** (`$XDG_DATA_HOME/goose`, default `~/.local/share/goose`; `$GOOSE_PATH_ROOT/data` when set): `sessions/sessions.db` (SQLite, WAL-safe, read-only). Only `text` blocks of `user`/`assistant` rows are kept. Dropped: the invisible `<turn-context>` user row Goose injects after each prompt (`metadata.turnContext` / `userVisible: false`), `toolRequest`/`toolResponse` blocks, thinking, `hidden` sessions (title generation), and sub-agent sessions (`--include-subagents`); `/tmp`-style working dirs need `--include-ephemeral`. Offsets are message row ids, and a reply's trace includes its tool rows. `--agent goose`, `sources.goose`, `--source goose=…`.
   - **Droid** (Factory; `~/.factory`, or `$FACTORY_HOME`): `sessions/<encoded-cwd>/<session-id>.jsonl` (`session_start` record with title/cwd, then `message` records; the sibling `<id>.settings.json[.bak]` are metadata, not sessions). Only `user`/`assistant` `text` is kept. Droid also stores harness messages with the *user* role — the custom-model notice, `context-…` tool-catalog and `__internal__…` system-reminder messages — which are dropped, as are `thinking`, `tool_use`, `tool_result`, and `/tmp`-style cwds (unless `--include-ephemeral`). `--agent droid`, `sources.droid`, `--source droid=…`.
   - **Kiro CLI** (`~/.kiro`, or `$KIRO_HOME`): two engines are read. **V3** (the interactive default): `sessions/<workspace-hash>/sess_<id>/{session.json,messages.jsonl}` — only `user` records and `assistant` records with `operationType: "Say"` are kept (the `Reasoning` placeholder `...` + signature blob, injected `agent_note` `<session_context>`, `tool_call`/`tool_result`, `sub_agent_*`, usage/metadata/turn/session events are dropped; a subagent's own transcript in `sub-executions/` is trace material, not a session). **V2** (`--v2`, and what `--no-interactive` produced when this was confirmed): `sessions/cli/<id>.{json,jsonl}` — `Prompt` / `AssistantMessage` text blocks only, `thinking` dropped. Title/cwd/times come from `session.json` / `<id>.json`; `/tmp`-style workspaces are skipped unless `--include-ephemeral`. `session_created_reason: "subagent"` in V2 metadata is **not** used as a subagent marker (headless runs set it). `--agent kiro`, `sources.kiro`, `--source kiro=…`.
   - **Google Antigravity** (`~/.gemini/antigravity` for IDE/App and `~/.gemini/antigravity-cli` for `agy` CLI, or `$ANTIGRAVITY_HOME`): `brain/<session-id>/.system_generated/logs/transcript_full.jsonl` (falling back to `transcript.jsonl`), enriched with title, workspace `cwd`, and parent/subagent metadata from `conversation_summaries.db` (read-only, WAL-safe) and `conversations/<id>.db`. Only `USER_INPUT` text (unwrapping `<USER_REQUEST>` and stripping `<ADDITIONAL_METADATA>`, `<USER_SETTINGS_CHANGE>`, `<voice_instructions>`, `<CONTEXT_SUMMARY>`, `<SYSTEM_MESSAGE>`) and non-empty `PLANNER_RESPONSE` `content` are kept; `thinking`, `tool_calls`, `GENERIC` tool outputs, `SYSTEM_MESSAGE`, `CHECKPOINT`, and `ERROR_MESSAGE` steps are dropped. Subagents and `/tmp`-style workspaces are skipped unless `--include-subagents` / `--include-ephemeral`. `--agent antigravity`, `sources.antigravity`, `--source antigravity=…`.
   - **Dazzi** (`~/Library/Application Support/@autorag/app/chat-sessions`, `Dazzi/chat-sessions`, `Dazzi Preview/chat-sessions` on macOS; `%APPDATA%/…` on Windows; `$XDG_CONFIG_HOME/…` on Linux; or `$DAZZI_SESSIONS_DIR` / `$DAZZI_HOME`): JSONL sessions using `customType: "autorag.user-request"` (with Turn-1 wrapper unwrapping for legacy logs) and non-`toolUse` assistant `text` blocks, enriched with sidebar titles from `chat-sessions/index.json` + `chat-history/chats.json`. Thinking traces, intermediate `toolUse` progress narration, tool calls/results, internal verification prompts, `faux` runs, and `/tmp`-style cwds are dropped while preserving `~/.autorag/workspace`. `--agent dazzi`, `sources.dazzi`, `--source dazzi=…`.
   - **Pi & OMP** (`~/.pi/agent/sessions`, `~/.omp/agent/sessions`): v3 JSONL sessions (skips ephemeral `/tmp` / `/var/folders`, `faux` automations, and nested subagent logs by default).
2. **Prefix-stable mirror (`src/mirror.rs`)** — each session renders to `<data_dir>/mirror/<agent>/<project_slug>/<session>__<hash>.md`. Volatile values (mutable titles, `ended_at`) live only in `catalog.sqlite3`, never in the mirror body, so appended turns extend files strictly by byte prefix and existing CDC chunks keep their hashes and embeddings.
3. **Incremental materialization + indexing (`src/minsync.rs`, `src/engine.rs`)** — `minsync stage` tracks per-source fingerprints so unchanged sessions are not re-parsed; `minsync sync` incrementally updates only new/modified chunks across both SPLADE and dense indexes. Every `minsync` interaction uses the external binary (`minsync init|stage|sync|query|status`); the `minsync` crate is never linked.
4. **Session & full-trace navigation (`src/catalog.rs`, `wombat show`, `wombat trace`)** — every rendered turn records its exact source pointer (`[src:L134]` for JSONL/zstd lines or `[src:id:<msg_id>]` for SQLite stores), allowing an agent to jump from any retrieved chunk straight to the surrounding turns or the raw underlying session trace (including tool calls and diffs).

## Install

```bash
cargo install wombat-sessions        # installs the `wombat` binary
# or download a prebuilt binary from https://github.com/NomaDamas/wombat/releases
```

The crates.io package is `wombat-sessions` (the `wombat` name is taken by an unrelated crate); the
executable is `wombat`.

## Requirements

- Rust `1.88+` (only to build from source)
- `minsync >= 0.7.5` on `PATH` (or `--minsync-bin <path>` / `WOMBAT_MINSYNC_BIN`).
  Wombat shells out to it; the `minsync` crate is never linked.

## Shared model runtime (im-not-llm)

Wombat performs no inference and caches no model: the dense
`Qwen/Qwen3-Embedding-0.6B` embedder and the `KURE-Sparse-nano` SPLADE encoder are
[im-not-llm](https://github.com/NomaDamas/im-not-llm)'s engines, and the `minsync`
child Wombat spawns does the work. That runtime is shared with the central `inl` daemon:

- **Model cache** — MinSync loads weights from im-not-llm's shared root,
  `~/.cache/im-not-llm/models` (`%LOCALAPPDATA%\im-not-llm\models` on Windows;
  `INL_CACHE_DIR` overrides it); there is no separate `minsync` weight cache.
- **Shared daemon** — the loopback embedding server is **`inl serve`**. For the same
  `(kind, model)`, a running `inl serve` (or a `minsync serve`) is discovered and
  adopted by MinSync, so `wombat sync --index` / `wombat search` reuse the resident
  model instead of loading a second copy.
- **Environment** — Wombat spawns `minsync` with the inherited environment, so `HOME`
  and `INL_CACHE_DIR` reach that child unchanged and it resolves the same daemon and
  weights as every other im-not-llm consumer.

## CLI Usage

```bash
# Check minsync >= 0.7.5 health and index freshness
wombat doctor
wombat doctor --json

# Incrementally parse sessions into ~/.wombat/mirror and index with MinSync
wombat sync --index

# Narrow to specific agents or explicit source directories
wombat sync --agent codex,claude-code
wombat --data-dir ~/.wombat --source codex=~/.codex/sessions sync --index

# Search dialogue (modes: hybrid [default], keyword/sparse [SPLADE], semantic/vector [dense])
wombat search "BM25 형태소 분석기"
wombat search keyword "1Password Chrome CSV" --limit 5
wombat search semantic "LanceDB snapshot isolation" --agent opencode --json

# Inspect sessions, clean dialogue turns, or full raw traces (with tool outputs)
wombat sessions --limit 20
wombat show codex:01a13fa4-1b1a-7c03-9fcd-cce611b321ca
wombat trace codex:01a13fa4-1b1a-7c03-9fcd-cce611b321ca --turn 6 --context 3

# AutoRAG CLI datasource chunk endpoints
wombat chunk get <chunk_id> --json
wombat chunk context <chunk_id> --window 2 --json
wombat chunk parent <chunk_id> --json
```

## Environment Variables

| Variable | Description |
| --- | --- |
| `WOMBAT_DATA_DIR` | Data directory containing `mirror/`, `stage/`, and `catalog.sqlite3` (default `~/.wombat`) |
| `WOMBAT_CONFIG` | Path to `config.toml` (default `~/.config/wombat/config.toml`) |
| `WOMBAT_MINSYNC_BIN` | Path to external `minsync` binary (`>= 0.7.5`) |
| `WOMBAT_EMBEDDER` | Optional MinSync dense embedder id passed to `minsync init` (unset = minsync default; `none` for SPLADE-only) |
| `WOMBAT_EMBED_BASE_URL` | Optional loopback embedding endpoint written to the workspace `embedder.base_url`; used by `tei:`/`openai:` embedder ids. Native (`inl`) embedders ignore it and adopt a running `inl serve` automatically |
| `WOMBAT_CHUNKER` | Optional chunker id passed to `minsync init` (unset = minsync default) |

## Releasing

Releases are cut by pushing a version tag; `.github/workflows/release.yml` does the rest:

1. Bump `version` in `Cargo.toml` (and `Cargo.lock` via `cargo check`), merge to `main`.
2. `git tag v0.2.0 && git push origin v0.2.0`. The tag must equal the `Cargo.toml` version or the run fails.
3. The workflow runs the tests and a `cargo publish --dry-run`, builds `wombat` for Linux x86_64 and
   macOS arm64, creates the GitHub Release with the tarballs and `.sha256` files, and publishes
   `wombat-sessions` to crates.io. A version already on crates.io is skipped, so a failed run can be re-run.
   Intel macOS has no prebuilt binary; use `cargo install wombat-sessions`.

crates.io publishing uses [Trusted Publishing](https://crates.io/docs/trusted-publishing) (GitHub OIDC),
so no `CARGO_REGISTRY_TOKEN` secret is stored. One-time setup (crates.io -> `wombat-sessions` ->
Settings -> Trusted Publishing): repository `NomaDamas/wombat`, workflow `release.yml`, environment
`crates-io`. Create the `crates-io` environment in the GitHub repo settings as well.
