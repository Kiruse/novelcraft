# Engine API

This document describes the engine API of NovelCraft. Since this is an offline desktop app with no server, all functionality is provided as Rust methods on `NovelCraftEngine` (`engine/src/game/engine.rs`), called directly by the GUI crate through the bridge in `gui/src/engine.rs`.

## Overview

The engine crate (`novelcraft-engine`) owns the config, the active session, and the cached agent loop. There is no `AppState`, no IPC, no event bus, no code generation. All LLM transport (HTTP streaming, SSE parsing) lives inside the `kiruklaw-agent-loop` dependency.

### Capabilities

- **Session management** — create, list (metadata-only), load, fork memory-managed sessions (`SessionV2`)
- **Dungeon Master agent loop** — `prompt`/`rewrite` run a kiruklaw `AgentLoop` over the session's gameplay-module toolsets through a per-run `RunDriver` (kiruklaw's `AgentLoopDriver` impl: owns the conversation, streams `AgentMessageChunk`s, resolves per-module `GameStateView` tool contexts, rebuilds the system prompt between iterations, attaches the `x-chat-session`/`http-referer`/`x-openrouter-title` request headers)
- **Long-term memory** — rolling story summary compression (one-shot Summarizer call) + `StoryState` read model
- **Config & profiles** — `NovelCraftConfig` incl. all profiles, persisted at `{configDir}/NovelCraft/config.json`. The GUI boots with `GuiConfig` (engine config + the GUI-owned `onboarded` flag) and resolves models for the engine via its `ModelProvider` impl (`get_model` returns an owned `type Model: OpenAiCompatible + Clone`) — `Login` model variants assemble the hosted-inference endpoint & the signed-in account's token at request time
- **Filesystem persistence** — JSON files only (see [Data Storage](./database-schema.md))

### Calling from the GUI

Screens never call the engine directly — everything goes through `gui/src/engine.rs`, which locks the shared engine, publishes results into the global signals (`gui/src/state.rs`), and toasts on failure:

```rust
// gui/src/engine.rs bridge functions
engine::refresh_sessions();                       // fire-and-forget, generation-guarded
let session = engine::create_session(title, exposition).await?;
engine::play_session(id).await;                   // load + open the last retained turn
engine::prompt(content, from_turn);               // Some(idx) forks at that turn first
engine::goto(index); engine::navigate(delta); engine::jump_to_end();
engine::switch_profile(id).await;
engine::save_config(config).await;
```

## `NovelCraftEngine` Methods (`engine/src/game/engine.rs`)

| Method | Parameters | Returns | Description |
|--------|-----------|---------|-------------|
| `new` | `config: C` | `Self` | Construct the engine (once, at boot — the GUI's `App` boot gate). `C: ConfigProvider + ModelProvider` — the GUI instantiates `C = GuiConfig`; the engine crate provides its own impls for bare `NovelCraftConfig` (used by tests) |
| `set_config` | `config: C` | — | Swap config; re-contributes values into the cached agent loop |
| `set_session` | `Option<SessionV2>` | — | Set the active session; rebuilds agent-loop toolsets from its modules |
| `set_active_profile` | `Option<String>` | — | Update active profile (config + active session) |
| `config` | — | `&C` | Read-only config access |
| `get_base_config` | — | `&NovelCraftConfig` | Read-only access to the wrapped engine config (through the provider) |
| `profile` | — | `Option<&ProfileV1>` | Resolve the active profile from `config.active_profile` |
| `session` | — | `Result<&SessionV2>` | Active session or error |
| `list_sessions` | — | `Result<Vec<SessionV2>>` | Enumerate saved sessions (metadata only, newest first; skips unreadable/outdated metas with a warning) |
| `create_session` | `title, exposition, creative_direction` | `Result<SessionV2>` | Create + persist a session: default module set, active profile; the exposition doubles as the story premise, the creative direction is appended to the persona in the system prompt |
| `prompt` | `content, Sender<AgentMessageChunk>` | `Result<()>` | Push a new user turn and run the DM agent loop |
| `rewrite` | `instruct, Sender<AgentMessageChunk>` | `Result<()>` | Regenerate the last turn under extra steering instructions |
| `fork` | `turn_index` | `Result<()>` | Fork at a retained turn, deleting all later turns |
| `turn` | `index` | `Option<TurnV2>` | Retained turn by window-relative index |
| `turn_count` | — | `Option<usize>` | Retained turn count of the active session |
  | `story_state` | — | `Result<StoryState>` | Read long-term story state: rolling summary, chapters, quest book |

| `context_usage` | — | `Option<ContextUsage>` | Context-window fill of the last completed turn (final-request input tokens vs the configured `context_length`) |
| `save` | — | `Result<()>` | Persist the active session + config |

## `SessionV2` Methods (`engine/src/game/session.rs`)

| Method | Parameters | Returns | Description |
|--------|-----------|---------|-------------|
| `load` | `id, profiles` | `Result<SessionV2>` | Load meta + snapshot + history; rebuild gamestate via `GameState::replay` |
| `load_metadata` | `id` | `Result<SessionV2>` | Load the session file without rebuilding gamestate (used by `list_sessions`) |
| `delete` | `id` | `Result<()>` | Delete the session file (no-op if absent) |
| `save` | — | `Result<()>` | Write meta, snapshot & history files (`tokio::join!`) |
| `push_turn` | `turn` | `Result<()>` | Append a turn (bumps `total_turns`) and save |
| `update_turn` | `cb: FnOnce(TurnV2) -> Result<TurnV2>` | `Result<()>` | Transform the last turn and save |
| `replace_turn` / `pop_turn` | `turn` / — | `Result<()>` / `Result<Option<TurnV2>>` | Swap / drop the last turn |
| `fork` | `turn_index, profiles` | `Result<()>` | Truncate to `turn_index + 1` (retained window only), rebase `total_turns` to the fork point, rebuild gamestate, save |
| `should_compress` | `threshold` | `bool` | Retained history exceeds `2 × threshold` turns |
| `compress_memory` | `threshold, model` | `Result<bool>` | Summarize + drain the oldest `threshold` turns into the rolling summary; re-anchors the snapshot |
| `turn_count` / `try_turn` | — / `index` | `usize` / `Option<&TurnV2>` | Retained-window accessors |
| `turn_offset` | — | `u64` | Turns of the current timeline compressed away into the rolling summary (`total_turns` − retained); the GUI adds it to window-relative indices for absolute page numbers |
| `summary` | — | `String` | Rolling story summary read straight from the memory module's snapshot state (no gamestate rebuild; works on metadata-only loads) |

## Gamestate (`engine/src/game/state.rs`)

| Item | Description |
|------|-------------|
| `GameState::new(snapshot, module_ids, profile)` | Build from a snapshot; module IDs missing from the snapshot are seeded with empty state |
| `GameState::replay(modules, turns)` | Re-apply every recorded tool call; errors on unknown module names |
| `GameState::snapshot()` | Export all module states as a `Snapshot` (module ID → JSON object) |
| `GameStateView::get(module, keypath)` | Typed read of a module's JSON state |
| `GameStateView::set(keypath, value)` / `remove(keypath)` | Write / delete module state (writes auto-create missing keys along the keypath); the only write path, scoped to one module — successful writes & removals mark the module dirty so its agent-facing context re-renders |

## Gameplay Modules (`engine/src/game/module/`)

Each module is a `#[toolset(strip_suffix = "module")] impl AgentToolset<GameStateView>` struct whose `ID` const equals its toolset namespace (snake_case struct name with the `_module` suffix stripped — e.g. `story::manage_timeline — must match what gets recorded in history and replayed).

| Module | ID | Tools | Purpose |
|--------|----|-------|---------|
| `NpcsModule` | `npcs` | NPC CRUD (e.g. `update_apparel`) | NPC persistence (name, personality, physique, apparel) |
| `LocationsModule` | `locations` | `upsert_location`, `update_description`, `rename_location`, `add_note`, `remove_note` | Location persistence (name, description, notes); planned to be augmented with traveling & navigation |
| `PlayerModule` | `player` | — | Player-relevant state, initialized from the profile |
| `StoryModule` | `story` | `add_task(contents)`, `check_task(contents)`, `uncheck_task(contents)`, `manage_timeline(contents)` (hidden), `begin_chapter(title)`, `note_events(notes)` (hidden), `replace_events(notes)`, `create_quest(questline, initial_objectives)`, `set_quest_objectives(quest_id, objectives)`, `finalize_quest(quest_id, success)`, `get_quest_objectives(quest_id)` | Story: `timeline` (TODO list of markdown task items `- [ ]`/`- [x]`; the parser tolerates plain `- ` bullets, normalizing them to unchecked items; updates merge — append new items, check off, ignore uncheck/remove; the task tools & legacy `manage_timeline` are `#[tool(hidden)]`/deprecated in favor of the quest book), `summary` (engine-written only), `quests` (the quest book — see below), `chapters` (agent-managed; `begin_chapter` titles & closes the active chapter and opens a fresh untitled one (rejecting titles already borne by a closed chapter — trimmed & case-insensitive), `note_events` appends bullets (duplicates ignored), `replace_events` fully rewrites the active chapter's notes — all validated by `BulletList`; each chapter carries an engine-generated `summary` produced with the Summarizer model when it is closed) |

`StoryModule::read(&GameState)` returns the GUI-facing `StoryState { summary, chapters, quests }`; `StoryModule::context()` injects "Task List (legacy) / Quest Book / Rolling summary / Chapters (with per-chapter summaries)" into the system prompt. The story premise is injected separately from the session's exposition (`# Story premise` section).

**Quest book** — `quests` maps deterministic unique IDs `quest-{n}` (minted by the shared `next_id` helper like npc/loc IDs) to `QuestV1 { title, objectives: Vec<QuestObjective>, status: QuestStatus }` (`Pending | Success | Failure`; objectives parse strictly from markdown checklist syntax — `[ ] pending`, `[x] completed`, `[ ] ~~failed~~`). Agents manage quests via `create_quest` (rejects empty titles & duplicate pending titles — case-insensitive; finalized titles become free again), `set_quest_objectives` (fully rewrites the objective list, empty array clears; unknown IDs & malformed syntax fail), `finalize_quest(quest_id, success)` (marks the outcome; re-finalizing overrides it) and `get_quest_objectives` (returns objectives one per line in checklist format for round-tripping). Context renders per quest: pending → `[ ] Title (ID: quest-n, x outstanding objectives, y completed)`, cleared → `[x] Title (ID: quest-n)`, failed → `[ ] ~~Title (ID: quest-n)~~`.

Replay tolerates imperfect history: tool calls whose recorded response is an error are skipped (they had no state effect originally), re-dispatch errors on originally-successful calls are logged and tolerated, and only structurally invalid history (unknown module names, malformed tool names) fails the load.

## Adding a New Engine Capability

1. Add a `pub async fn` (or `pub fn`) on `NovelCraftEngine` — or on `SessionV2`/`GameState` if it belongs at that layer
2. Return `Result<T>` using `EngineError` (`engine/src/error.rs`)
3. Expose it through `gui/src/engine.rs` (lock, call, publish to a `Query` signal, toast on failure)
4. Run `just check`

## Related Documentation

- [Project Structure](./project-structure.md) - File organization and directory layout
- [Data Storage](./database-schema.md) - JSON file formats and storage layout
- [GUI Architecture](./gui-architecture.md) - Dioxus screens, components, and styling conventions
