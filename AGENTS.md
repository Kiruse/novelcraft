# Agents Documentation

High-level overview for AI agents working on the NovelCraft project. For comprehensive documentation, see the [detailed docs](./docs/).

**IMPORTANT:** Whenever you make changes, assert validity by running `just check`, then summarize & document the changes with the `@docs-writer` subagent.

**NEVER run `cargo fmt`, `just fmt`, or `just fmt-check` in this project.** rustfmt is not well suited for formatting this codebase's UI code (rsx blocks & long attribute chains) — keep formatting manual.

## Architecture Overview

NovelCraft is a **Rust/Cargo workspace desktop app** built with **Dioxus** (rendered in the system WebView) — offline-first, single-user; the optional social API (auth, quills, saves) is the only server dependency.

- **Engine** (`engine/`, crate `novelcraft-engine`) — pure Rust library crate with all business logic. Owns the game agent loop (built on the `kiruklaw-agent-loop` crate), memory-managed sessions (short-term turn window + long-term memory module), and config/profile persistence. LLM transport (HTTP streaming, SSE parsing) lives inside `kiruklaw-agent-loop`. No UI framework coupling.
- **GUI** (`gui/`, crate `novelcraft-gui`, binary `novelcraft`) — **Dioxus 0.7** app rendered in the platform's system WebView (via `wry`; desktop is primary, Android/iOS are supported compile targets). Components are rsx functions, state is signals, styling is Tailwind CSS v4. Depends on `novelcraft-engine` as a library. Entry point is `gui/src/main.rs`.
- **Filesystem persistence** — all data (session metadata, retained history, state snapshots, config incl. profiles) stored as JSON files under the platform data/config directories (desktop) or the OPFS root via the cfg-split storage seam in `engine/src/util/fs.rs` + `engine/src/util/fs/opfs.rs` (web; paths become logical namespaces, see [Web Target](./docs/web-target.md)). Path resolution is centralized in `engine/src/paths.rs`.
- **Offline-first core, optional social API** — all game data lives as loose JSON files; the only server is the social API (`gui/src/api.rs`, `docs/api.json`), used for account auth (login/register/logout via `gui/src/auth.rs`), inspirations, quills & saves — every feature works without an account
- **LLM calls** go through the engine — the Dungeon Master agent runs a `kiruklaw` `AgentLoop` driven by a per-run `RunDriver` (kiruklaw's `AgentLoopDriver` trait) whose tool calls operate on per-module gamestate; chunks stream to the GUI through a tokio mpsc channel of `AgentMessageChunk`s. Memory compression uses a ONE-SHOT `kiruklaw_agent_loop::prompt` call with the `Summarizer` model. No event bus or pub/sub.
- **No `AppState`** — the engine is a single `NovelCraftEngine` value (`engine/src/game/engine.rs`) owning the config and the active session. The GUI holds it behind `OnceLock<Arc<Mutex<NovelCraftEngine>>>` (`gui/src/engine.rs`).
- **Build orchestration** is via a root `justfile` — single Cargo workspace (the GUI's `package.json` covers only its Tailwind toolchain)
- **Rust toolchain** pinned to `stable` via `rust-toolchain.toml`

## Quick Reference

### Project Structure

```
novelcraft/
├── justfile                    # Build orchestration (just commands)
├── Cargo.toml                  # Workspace root (members = ["engine", "gui"], resolver = "2")
├── rust-toolchain.toml         # Pins the stable Rust toolchain
├── engine/                     # Rust library crate (novelcraft-engine)
│   ├── Cargo.toml              # Engine dependencies
│   └── src/
│       ├── lib.rs              # Crate root — re-exports modules + kiruklaw AgentMessageChunk
│       ├── config.rs           # NovelCraftConfig, ModelConfig (Login | OpenAiCompatible), ModelPurpose, Models, ConfigProvider, DEFAULT_HOST / DEFAULT_SYSTEM_PROMPT / DEFAULT_SUMMARY_THRESHOLD
│       ├── error.rs            # EngineError (thiserror)
│       ├── paths.rs            # data_dir(), config_dir(), sessions_dir() — centralized path resolution
│       ├── util/               # Engine utilities
│       │   ├── mod.rs          # JSON file I/O helpers (serialize, deserialize), timestamp serde, generate_run_id
│       │   └── prompting.rs    # PromptFormatter / Promptify — indented prompt text building (with unit tests)
│       ├── markdown/           # Markdown parsing utilities
│       │   ├── mod.rs          # Module barrel (re-exports bullets + todo)
│       │   ├── todo.rs         # TodoItem/TodoList parsing & diffing (with unit tests)
│       │   └── bullets.rs      # BulletList parser — validates chapter notes ("- " per line)
│       └── game/               # Game engine
│           ├── mod.rs          # Module barrel
│           ├── engine.rs       # NovelCraftEngine — prompt/rewrite/fork, create_session, list_sessions, memory
│           ├── session.rs      # SessionV2 — persistence, fork, memory compression (summarize, render_transcript)
│           ├── turns.rs        # TurnV2/AgentResponse + conversation reconstruction
│           ├── state.rs        # GameState / ModuleState / GameStateView — per-module JSON state, replay, snapshots
│           ├── profile.rs      # ProfileV1 — persisted inside config.json
│           └── module/         # Gameplay modules
│               ├── mod.rs      # GameplayModule enum (Story/Npcs/Player/Memory), default_set(), toolset glue
│               ├── story.rs    # story — timeline TODO list management
│           ├── npcs.rs     # npcs — NPC persistence keyed by stable unique IDs `npc-{n}` (gamestate-backed; add_npc mints & returns the ID, update_npc/add_note/remove_note address NPCs by it — upsert_npc/rename_npc/update_apparel hidden & deprecated; context renders the Unique ID first under each NPC)
│           ├── locations.rs # locations — location persistence keyed by stable unique IDs `loc-{n}` (gamestate-backed; add_location mints & returns the ID, update_location/add_note/remove_note address locations by it — upsert_location/rename_location/update_description hidden & deprecated; context renders the Unique ID first; planned: traveling & navigation)
│           ├── player.rs   # player — player-relevant state (context renders only derived apparel; the profile is rendered by the engine)
│               └── memory.rs   # memory — rolling summary/chapters, SUMMARIZER_PERSONA
├── gui/                        # Rust binary crate (novelcraft-gui, binary name: novelcraft)
│   ├── Cargo.toml              # GUI dependencies (dioxus, novelcraft-engine, reqwest, chrono, log, tokio)
│   ├── Dioxus.toml             # dx config (app name, bundle identifier)
│   ├── package.json            # Tailwind toolchain (@tailwindcss/cli, tailwindcss) — bun
│   ├── input.css               # Tailwind source: @theme tokens, base rules
│   ├── assets/tailwind.css     # Compiled stylesheet (build artifact, do not edit)
│   └── src/
│       ├── main.rs             # Entry point — config load, engine construction, BOOT_CONFIG stash, launch, App (stylesheet, toasts, router; boots auth::restore + events::spawn_supervisor)
│       ├── engine.rs           # Engine bridge — OnceLock<Arc<Mutex<NovelCraftEngine<GuiConfig>>>>, async engine ops, generation-guarded query refreshes, turn navigation
│       ├── config.rs           # GuiConfig — the engine config plus the GUI-owned `onboarded` flag, `seen_system_prompt_version` & `quills_tapped`; implements the engine's ConfigProvider + ModelProvider (`type Model: OpenAiCompatible + Clone`; Login variants assemble the hosted-inference endpoint & account token)
│       ├── auth.rs             # Social-API auth — AUTH signal, boot-time session restore, login/register/logout, random usernames
│       ├── sync.rs             # Save sync — PBKDF2 key derivation, AES-128-GCM blobs, cloud-saves fetch & auto-push
│       ├── events.rs           # Shared account-event stream (GET /events) — supervisor task + QUILLS signal (live balance)
│       ├── io/                 # Story import/export UX — FileUpload (hidden `<input type="file">` + dropzone) & FileDownload (blob-URL download on web, Downloads-dir copy with `_N` dedup on native), `sanitize_file_name`
│       ├── state.rs            # Global reactive state — Query<T> (Empty/Error/Stale/Recent), GlobalSignals (CONFIG, PROFILES, SESSIONS, SESSION, TURN/TURN_INDEX, STREAM)
│       ├── toast.rs            # Toast notifications (global signal + fixed overlay component)
│       ├── comps.rs            # Shared components (Screen, Button, Chip, Field, FieldGroup, CollapsibleSection, ModelFields/ModelGroup, Loading, Markdown, SettingsGear, NavBack, QuillsBox, UserBox)
│       ├── markdown.rs         # Markdown-like parser for streamed agent output (subset, unit tested)
│       ├── modules.rs          # ModuleContext trait — per-module sidebar rendering & state edits (default tree editor + memory impl; remove_path mirrors the engine's empty-value removal semantics; story chapter headers carry a delete action)
│       ├── titlebar.rs         # Window chrome — custom title bar (drag/minimize/maximize/close) + resize handles
│       ├── api.rs              # NovelCraft API client (docs/api.json — inspirations, models, auth, quills, saves, events; /chat/* excluded)
│       ├── error.rs            # GuiError (thiserror): Engine/Api/ApiStatus variants
│       └── screens/            # Route enum (Routable, mod.rs) + one component module per screen
│           ├── mod.rs          # Route enum + go_back()
│           ├── home.rs         # Session list + story import (right of the "Sessions" title)
│           ├── onboarding.rs   # First-boot onboarding (2 steps: local-first pitch, BYO-LLM config) — NOT a route; gated by config.onboarded
│           ├── login.rs        # Login / account creation (mode toggle; optional username → random adjective.animal.NNN fallback)
│           ├── settings.rs     # Engine config editor (models, system prompt, summary threshold)
│           ├── create_story.rs # New vignette + inspiration browser (debounced tag-filtered fetches)
│           ├── story_overview.rs # Session detail + Play/Edit/Export/Delete (with confirm dialog) buttons, editable premise & creative direction (Advanced section)
│           └── story_gameplay.rs # Game view — turns, streaming, chat bar, memory sidebar, profile popover, swipe
└── docs/                       # Comprehensive documentation
    ├── gui-architecture.md     # Dioxus GUI components, screens, styling conventions
    ├── known-issues.md         # Dev-only issues not worth fixing (check before debugging crashes)
    └── ...
```

---

## Key Conventions Summary

### File Organization

| Category | Location | Pattern |
|----------|----------|---------|
| Engine core | `engine/src/game/engine.rs` | `NovelCraftEngine` — owns config + active session + cached `AgentLoop`; `prompt`/`rewrite`/`fork`/`create_session`/`list_sessions`/`memory` |
| Sessions & memory | `engine/src/game/session.rs` | `SessionV2` — whole-session persistence (one `{id}.json`), `fork`, `compress_memory` |
| Turns | `engine/src/game/turns.rs` | `TurnV2`, `AgentResponse`, `TurnV2::to_conversation` |
| Game state | `engine/src/game/state.rs` | `GameState`/`ModuleState`/`GameStateView` — per-module `RwLock`ed JSON state, replay, snapshots |
| Gameplay modules | `engine/src/game/module/` | `GameplayModule` enum (`module/mod.rs`) + one file per module; each module's `ID` const **must** equal its `#[toolset(strip_suffix = "module")]` namespace |
| Profiles | `engine/src/game/profile.rs` | `ProfileV1` — lives inside `config.json`, not a separate store |
| Engine config | `engine/src/config.rs` | `NovelCraftConfig`, `ModelPurpose`, `ModelConfig` (`Login` \| `OpenAiCompatible`), `Models`, `ConfigProvider`, `DEFAULT_HOST`, `DEFAULT_SYSTEM_PROMPT`, `DEFAULT_SUMMARY_THRESHOLD` |
| Path Resolution | `engine/src/paths.rs` | `data_dir()`, `config_dir()`, `sessions_dir()` — single source of truth for filesystem paths |
| Engine Utilities | `engine/src/util/` | `mod.rs` (RFC3339 timestamp serde, `generate_run_id`), `fs.rs` (cfg-split file I/O — native `tokio::fs` vs web OPFS), `fs/opfs.rs` (web-only OPFS primitives), `prompting.rs` (`PromptFormatter`, `Promptify`), `keypath.rs` (`KeypathPart` field/index segments, `KeypathProvider` — impls for `EditPath`, `OwnedKeypathPart`/`[OwnedKeypathPart]`, `[KeypathPart]`/arrays, single segments, blanket `&T`; `keypath!` — crate-root macro turning segments into a `[KeypathPart; N]` via `.into()`; `EditPath` — owned full edit path newtype with a chumsky-parsed string representation (`npcs.npc-1.items[1]`) serialized for new sessions & deserialized also from legacy decimal-segment lists via `EditPath::from_legacy`; `KeypathTraversal` — normalized deep get/set/unset over `JsonMap`/`Vec<JsonValue>`/`JsonValue` with `null`-materializing auto-creation; unit tested) |
| Markdown Utilities | `engine/src/markdown/` | `todo.rs` (`TodoItem`, `TodoList`, `TodoListDiff`), `bullets.rs` (`BulletList` — chapter-notes validation) |
| GUI Entry | `gui/src/main.rs` | Launch config (desktop-only window settings), `App` component (boot gate: async config load → engine construction → `BOOT_CONFIG` stash → query seeding, then stylesheet link, toast overlay, router; boots auth::restore) |
| GUI Engine Bridge | `gui/src/engine.rs` | `OnceLock<Arc<Mutex<NovelCraftEngine>>>` — the single seam to the engine; async ops + generation-guarded query refreshes + window-relative turn navigation |
| GUI Auth | `gui/src/auth.rs` | Social-API session management — `AUTH` global signal, boot-time `restore`, `login`/`register`/`logout`, random username generator |
| GUI State | `gui/src/state.rs` | `Query<T>` (Empty/Error/Stale/Recent) + `GlobalSignal`s (`CONFIG`, `PROFILES`, `SESSIONS`, `SESSION`, `TURN`/`TURN_INDEX`, `STREAM`), `Profiles`, `StreamState` |
| GUI Screens | `gui/src/screens/` | `Route` enum (Dioxus Router) + `go_back()` (`mod.rs`) + one component module per screen (`home.rs`, `onboarding.rs`, `login.rs`, `settings.rs`, `create_story.rs`, `story_overview.rs`, `story_gameplay.rs`); onboarding is NOT a route — `App` renders it instead of the router while `config.onboarded` is false |
| GUI Components | `gui/src/comps.rs` | Shared rsx components (`Screen`, `Button`, `Chip`, `Field`, `FieldGroup`, `CollapsibleSection`, `ModelFields` + `ModelGroup` model config editor, `Loading`, `SettingsGear`, `NavBack`, `UserBox`), `INPUT_CLASS` |
| GUI Toasts | `gui/src/toast.rs` | `Toast`/`ToastVariant`, `push_toast`/`dismiss_toast`, `Toasts` overlay |
| GUI Styling | `gui/input.css` + `gui/assets/tailwind.css` | Tailwind v4: `@theme` design tokens (`nc-*` colors) → compiled stylesheet (build artifact; `just css` / `just dev`) |
| GUI Text Input | (none — WebView native) | Native `<input>`/`<textarea>`; the platform WebView provides IME, selection & clipboard handling |

### Import Patterns

- **Within engine**: Standard Rust `mod`/`use` paths. No special aliases.
- **GUI depends on engine**: `use novelcraft_engine::game::session::SessionV2;`, `use novelcraft_engine::config::NovelCraftConfig;`, etc. Screens never import engine types directly — they go through `gui/src/engine.rs` and `gui/src/state.rs`.

### Dioxus Navigation & Signals

There is no action system. Navigation goes through the Dioxus Router: `navigator().push(Route::...)`; back is `go_back(from: Route)` (`gui/src/screens/mod.rs`). Always terminate `push(...)` inside event handlers with `;` — non-unit handler returns are interpreted as async spawns and fail to compile. Global signals (`gui/src/state.rs`) must never be touched from `main()` or outside the Dioxus runtime; read with `.read()` (clone out of the guard for `'static` closures), write globals via `*X.write() = ...` and locals via `x.set(...)`/`x.write()` (locals need `let mut`). See [GUI Architecture](./docs/gui-architecture.md) for details.

### AI / Model Configuration

Models are configured in Rust, persisted to disk as JSON, and held in the engine config.

- **Engine side**: `NovelCraftConfig` (defined in `engine/src/config.rs`, persisted at `{configDir}/NovelCraft/config.json`) holds `version`, `max_agent_steps`, `system_prompt`, `models: Models` — an `exhaustive_map::ExhaustiveMap<ModelPurpose, ModelConfig>` keyed by **all three** `ModelPurpose` variants (`DungeonMaster`, `Suggestions`, `Summarizer`) — plus `summary_threshold`, `context_length`, `profiles`, and `active_profile`. It does **not** know about onboarding — that flag lives in the GUI's `GuiConfig`.
- Each `ModelConfig` (defined in `engine/src/config.rs`, **internally tagged** `#[serde(tag = "type")]` — on disk as `{"type": "Login", ...}`) is either `ModelConfig::Login { model }` — hosted inference through the NovelCraft API, whose endpoint & credentials are **assembled by the GUI provider** — or `ModelConfig::OpenAiCompatible { base_url, api_key, model }` — a user-configured endpoint with a manual bearer key (an empty key sends no `Authorization` header). Models are resolved per call via the `ModelProvider` trait (`engine/src/game/engine.rs`): `get_model` returns an owned associated type `type Model: OpenAiCompatible + Clone` — not `impl OpenAiCompatible`, because Rust 2024's RPIT captures `&self`, which would make the held model borrow `self.config` and conflict with the driver's `&mut` engine borrow. The engine's own impl (`NovelCraftConfig`, public `EngineModel`) maps `Login` to the default host **without credentials**; the GUI's `GuiConfig` impl (`gui/src/config.rs`, public `Model`) replaces it with the signed-in account's access token.
- **Because `Models` is exhaustive, `config.json` must contain a `summarizer` key.** The `Summarizer` purpose was added in the memory rewrite — existing users migrate their local config manually. `summary_threshold` defaults to `DEFAULT_SUMMARY_THRESHOLD` = 50, `context_length` to `DEFAULT_CONTEXT_LENGTH` = 8192 (the assumed DM context window, rendered by the GUI's sidebar context meter), and `version` to `1` — configs predating those fields still deserialize.
- `NovelCraftConfig::contribute()` pushes `max_agent_steps` and `system_prompt` (the DM persona) into the `AgentLoop`; the model is resolved once per run via `ModelProvider::get_model` and served to every LLM request by the driver's `model()` (kiruklaw's `OpenAiCompatible` trait: `base_url`/`model`/`auth` → `Option<&str>` + a `refresh_auth` re-run once on a mid-run 401 — the GUI's `Model` impl rotates the account session via `auth::refresh_session`). The loop is also built with `hide_tool_history` enabled: tool calls & results from earlier rounds are stripped from each request (module contexts and the rolling summary re-inject the relevant state; the narrative text reflects their outcomes) — a token-usage optimization. It also requests reasoning (`reasoning: { effort: "medium" }`, the OpenRouter-unified parameter; models without reasoning support ignore it) so the DM plans its tool calls before narrating. The Summarizer model is used only by the one-shot memory-compression call, without reasoning.
- Default host is `https://api.novelcraft.quest` (`DEFAULT_HOST` — the NovelCraft hosted-inference API); the default system prompt is the Dungeon Master persona in `config.rs` (it instructs the DM to maintain chapter notes with the memory tools).
- The GUI's Settings screen edits this config (three model groups + "Summary Threshold (turns)" and "Context Window (tokens)" fields) and persists it via `engine::save_config` (`GuiConfig::save()` + `NovelCraftEngine::set_config`).

### Agent / LLM Integration

**All LLM calls go through the engine.** HTTP transport and SSE parsing live in `kiruklaw-agent-loop`.

- **Dungeon Master agent loop** — `NovelCraftEngine::prompt(content, sender)` / `rewrite(instruct, sender)` (`engine/src/game/engine.rs`):
  1. Refresh the module-context cache (a module's `context()` is re-rendered only when its state is dirty or uncached — every state mutation, agent tool calls included, marks the module dirty).
  2. Push a new turn (`prompt`) or attach steering instructions to the last turn and clear its responses (`rewrite`).
  3. Assemble the conversation: a single system message (config persona + `# Gameplay module contexts` + player character profile) followed by the retained short-term history, then the `TOOL_REMINDER` system message spliced in immediately before the latest user prompt (`inject_tool_reminder`) — nudging the agent to document the turn via its tools.
  4. Run the `kiruklaw` `AgentLoop` through a per-run `RunDriver` implementing kiruklaw's `AgentLoopDriver<GameStateView>` (replaces the old `ContextProvider` factory): it owns the conversation (in an `UnsafeCell` — the same pattern kiruklaw's own driver uses; `conversation_mut` hands out `&mut` from `&self`), streams `AgentMessageChunk`s to the caller's sender (`handle_chunk`), resolves per-module `GameStateView` tool contexts (`tool_context`), serves the resolved DungeonMaster model (`model()`) and attaches the run headers (`additional_headers`). A shared `run_agent_loop` helper takes the cached loop out of the engine for the run (so the driver can hold `&mut` of the engine), runs it, and restores the loop.
  5. Assimilate the newly produced assistant/tool messages into the turn (`TurnV2::assimilate`) and commit.
  6. Run `compress_memory_if_due()` (see [Session & Memory Lifecycle](#session--memory-lifecycle)).
- **Per-iteration context rebuild** — the driver's `begin_iteration` re-checks the module dirty flags each iteration; when `refresh_module_context_cache` re-rendered anything, the system prompt (conversation message 0) is rebuilt so the agent sees its own latest tool effects within the same run (`end_iteration` stays the trait's no-op default).
- **Run headers** — every agent-loop request carries `x-chat-session` with a fresh per-run ID (`crate::util::generate_run_id()`, 16 random lowercase letters), plus `http-referer: https://novelcraft.quest` and `x-openrouter-title: NovelCraft.Quest` (OpenRouter-style app identification).
- **Streaming** — chunks arrive as `AgentMessageChunk` variants (`Content { text }`, `ToolCallStart`, `ToolCallArgs`, `Reasoning`, `Done`) through a tokio mpsc `Sender` that the caller provides.
- **Memory compression** — a ONE-SHOT `kiruklaw_agent_loop::prompt` call (no agent loop, no tools) using the `Summarizer` model and `SUMMARIZER_PERSONA` (one-shot calls take an async chunk-handler closure; the summarizer calls pass `async |_| Ok(())`).

**Important terminology:** A "persona" is ONLY the system prompt passed to the LLM call — it defines who the agent *is*. Exactly two personas exist: the DM persona (`NovelCraftConfig.system_prompt`, default `DEFAULT_SYSTEM_PROMPT` in `config.rs`) and `SUMMARIZER_PERSONA` (`engine/src/game/module/story.rs`). Everything else — turn-level `system` fields (DM steering instructions for rewrites), module contexts, the player profile — is **NOT** a persona. They are regular messages (or parts of the system message) injected into the conversation to guide behavior.

### Data Persistence — Filesystem via Engine Types

All data is stored as **JSON files** on disk, managed by engine types (`SessionV2`, `NovelCraftConfig`).

- **File layout** (roots resolved by `engine/src/paths.rs`, which appends `NovelCraft` to the platform directories):
  - `{dataDir}/NovelCraft/sessions/{sessionUUID}.json` — the ENTIRE session in one file (`SessionV2`: metadata incl. `total_turns`, the gamestate `snapshot` anchoring the retained turns, and the retained `turns`)
  - `{configDir}/NovelCraft/config.json` — `NovelCraftConfig` incl. all profiles and the active profile ID
  - Those two files per session/config are ALL there is — no page batches, no checkpoint files, no separate profiles/stories/lore stores.
- **Module-set migration** — `SessionV2::load`/`load_metadata` seed any `default_set()` modules missing from the session's module map (`seed_missing_modules`): sessions created before a module existed get an empty instance of it, keeping the DM's toolset complete. The file itself is only updated on the next save.
- **Version-gated deserialization**: the session file carries a `version` field validated by a custom deserializer — `SessionV2` requires version `2`; anything else is rejected (legacy v1 multi-file session *directories* are ignored; `list_sessions` warns about them). `summary_threshold` in the config is `#[serde(default)]` for forward compatibility.
- **One file, one source of truth**: `SessionV2::save` writes the whole session atomically enough (single file write) — restoring state means reading one file and rebuilding the gamestate from `snapshot` + replaying `turns`. The flat-file layout is also the stepping stone for a future binary format (swap the serde impl, keep the struct).

### Session & Memory Lifecycle

The conversation is the agent's **short-term memory**: only the last `2 × summary_threshold` turns are retained (default threshold 50). Everything older is compressed into a rolling story summary held by the memory module (**long-term memory**).

- **Core invariant** — the session snapshot holds the gamestate as it was just BEFORE the first retained turn. Loading = `GameState::new(snapshot, module_ids, profile)` + `GameState::replay(history)`: error'ed tool calls are **skipped** (their recorded response is an error — they had no state effect originally, and re-dispatching could double-apply if validation semantics changed); originally-successful calls are re-dispatched, and a re-dispatch error (state drift) is logged, never fatal. After each turn's tool calls, that turn's manual edits (`TurnV2::edits` — sidebar overrides as `Vec<(EditPath, String)>`: full paths starting with the module ID, serialized as the path's string representation in new sessions but deserialized also from legacy decimal-segment string lists; empty string removes the field or the indexed array item) are applied; bad edits (unknown module, unwritable path) are logged and skipped. Only structurally invalid history errors (unknown module names, malformed tool names).
- **Session creation** — `NovelCraftEngine::create_session(title, exposition)`: builds a fresh `SessionV2` via `SessionV2::default()` (modules filled by `GameplayModule::default_set()`: `story`, `npcs`, `locations`, `player`), records the engine's active profile, and persists. The exposition doubles as the story premise (injected as `# Story premise` into the system prompt, never copied into gamestate); the optional creative direction (author-authored style & behavior guidance, `SessionV2.creative_direction`) is injected as `# Creative direction` right after the persona.
- **Module ID invariant** — module IDs (`story`, `npcs`, `locations`, `player`) MUST match the toolset namespace. The kiruklaw `#[toolset]` macro derives the namespace from the snake_case struct name, and every module declares `#[toolset(strip_suffix = "module")]` to strip the `_module` suffix (`StoryModule` → `story`). `GameState::replay` resolves recorded tool calls by that namespace against the session's module map. Mismatches silently break replay.
- **Compression** — after each prompt/rewrite commit, `NovelCraftEngine::compress_memory_if_due()` → `SessionV2::compress_memory(threshold, model)` when `should_compress()` (retained len > 2 × threshold):
  1. Render the oldest `threshold` turns into a transcript (`render_transcript`) prefixed by the previous rolling summary, if any.
  2. ONE-SHOT Summarizer LLM call merges the transcript into the rolling summary. **Summarize FIRST**: on LLM failure nothing is mutated; the engine logs a warning and compression silently retries on a later trigger — the player's turn never fails.
  3. Drain the old turns, write the summary into the gamestate (`StoryModule::write_summary` — engine-written; agents never touch it), re-snapshot the gamestate (re-anchoring it to the new first retained turn), save. `total_turns` is left untouched: the drained turns stay counted, so `SessionV2::turn_offset()` (the persisted compression offset — `total_turns` minus the retained count) grows and the GUI's absolute page counter never shifts backwards.
- **Turn numbering** — window-relative indices drive navigation & engine access; the GUI's page counter displays absolute numbers by adding `engine::session_turn_offset()`. `total_turns` counts the current story timeline: `fork`/`reset_turns` rebase it (forked-away/reset turns leave the count; compressed-away turns stay counted, as their summary survives in the snapshot).
- **Chapter summaries** — after each prompt/rewrite commit (and before compression), `NovelCraftEngine::summarize_chapters_if_due()` → `SessionV2::summarize_closed_chapters(model)`: the `close_chapter_and_open_new` tool has no model access, so the engine picks up closed chapters afterwards. `pending_chapter_summaries()` selects titled chapters with recorded events that still lack a summary (bounded by `MAX_CHAPTER_SUMMARIES_PER_RUN` = 4 per trigger); each is summarized by a ONE-SHOT Summarizer call (`summarize(model, CHAPTER_SUMMARY_PERSONA, input)`) from the chapter's title + notes. The summary is applied to the live gamestate and recorded as an edit on the last retained turn (`record_chapter_summaries` → `TurnV2::edits`): replay re-dispatches the close call (whose state effect resets the chapter's summary) and the recorded edit restores it right after — so summaries survive load/fork. Failures are logged and silently retried on a later trigger (the pending predicate re-fires); never surfaced to the player.
- **Fork** — `NovelCraftEngine::fork(turn_index)` → `SessionV2::fork(turn_index, profiles)`: works ONLY within the retained window (errors otherwise); truncates history to `turn_index + 1`, rebases `total_turns` to the fork point (forked-away turns leave the count), rebuilds the gamestate from snapshot + replay, saves. In the GUI, sending a prompt from any turn other than the last forks at that turn first (`engine::prompt(content, from_turn)`).
- **Long-term memory (story module)** — gamestate keys under `story`: `timeline` (agent-managed TODO list of markdown task items `- [ ]`/`- [x]`; the parser tolerates plain `- ` bullets and normalizes them to unchecked items; agents use the specialized `add_task` (appends new events, duplicates ignored), `check_task` (marks events visited; unknown events fail the call) and `uncheck_task` (the only way to revert a visited event; unknown events fail the call; never adds or removes entries); the legacy `manage_timeline` **merges** rather than replaces and is `#[tool(hidden)]`/deprecated — new items append at the end, checked state only moves forward, uncheck/remove attempts are ignored), `summary` (rolling summary, engine-written only), `quests: {quest-{n}: QuestV1}` (the quest book, see below) and `chapters: Vec<ChapterV2>` (`{title, notes, summary}` — `title`/`notes` are `#[serde(default)]`; notes are markdown bullet lists; the summary is engine-generated with the Summarizer model once the chapter is closed, see [Chapter summaries](#session--memory-lifecycle)). Chapters bootstrap lazily (there is always an active, untitled last chapter). Agents maintain them via `note_events(notes)` (appends bullets to the active chapter's notes — duplicates ignored, the record never shrinks; `#[tool(hidden)]`: still callable for replay/history but not advertised to the agent after misuse issues; validated by the `BulletList` parser — every non-empty line must start with `"- "`), `replace_events_of_current_chapter(notes)` (alias `replace_events`, the agent-facing tool — fully rewrites the active chapter's notes with the provided concise bullet list, nothing merged or kept) and `close_chapter_and_open_new(title)` (alias `begin_chapter` — closes the active chapter under the given descriptive title and opens a fresh untitled one, rejecting titles matching any already-closed (titled) chapter — trimmed & case-insensitive, the error names the existing chapter's number; the engine then generates the chapter's summary). The story premise is NOT gamestate — it comes from the session's `exposition` and is injected into the system prompt (`# Story premise` section in `NovelCraftEngine::system_prompt_msg`), as is the session's optional `creative_direction` (`# Creative direction`, right after the persona). `StoryModule::read(&GameState)` returns the GUI-facing `StoryState { summary, chapters, quests }`; the engine exposes it as `NovelCraftEngine::story_state()`. `StoryModule::context()` injects "Task List (legacy) / Quest Book / Rolling summary / Chapters (closed ones with their summaries)" into the system prompt via the module-context cache.
- **Quest book (story module)** — `quests` maps deterministic unique IDs `quest-{n}` (minted by the shared `next_id` helper like npc/loc IDs — replay must regenerate the same IDs) to `QuestV1 { title, objectives: Vec<QuestObjective>, status: QuestStatus }`. `QuestStatus` is `Pending | Success | Failure`; a `QuestObjective { label, status }` parses (strictly, via `FromStr`) from markdown checklist syntax — `[ ] pending`, `[x] completed`, `[ ] ~~failed~~` (strikethrough without checkmark; a checked strikethrough reads as completed) — and renders back to the same syntax (`Display`). Agents manage quests via `create_quest(questline, initial_objectives)` (rejects empty titles & duplicate *pending* titles — case-insensitive; finalized titles become free again; malformed objective input fails the call), `set_quest_objectives(quest_id, objectives)` (fully rewrites the objective list, empty array clears; unknown IDs & malformed syntax fail), `finalize_quest(quest_id, success)` (marks the outcome; re-finalizing overrides it) and `get_quest_objectives(quest_id)` (returns objectives one per line in checklist format for round-tripping). Context renders per quest: pending → `[ ] Title (ID: quest-n, x outstanding objectives, y completed)`, cleared → `[x] Title (ID: quest-n)`, failed → `[ ] ~~Title (ID: quest-n)~~`; every rendering carries the ID so later turns can address the quest after compression drains the tool traffic.

### Game Agent Loop

The `kiruklaw` `AgentLoop` iterates LLM calls until a final text response is received or tool calls are resolved (bounded by `max_agent_steps` from the config).

- Tools are registered per session from its gameplay modules (`build_agent_loop` → `with_toolsets`); tool names are namespaced `<module_id>::<tool>`.
- Tool calls execute against the shared `GameState` through a per-module `GameStateView` (the only type allowed to write module state).
- The loop's transcript is appended to the in-flight conversation; after it finishes, `TurnV2::assimilate` folds the assistant + tool messages into the session's last turn and the turn is committed.

---

## Common Tasks

### Running the Application

All commands are managed by the root `justfile`. Run `just` with no arguments to list available recipes.

```bash
# Run the app with hot-reload (Tailwind watcher + dx serve --platform desktop)
just dev

# Bundle the app for the current platform
just build

# Compile the Tailwind stylesheet once
just css

# Check (cargo check)
just check

# Per-crate checking
just check-engine
just check-gui
```

### Type Checking & Linting

```bash
# Cargo check (entire workspace)
just check

# Cargo clippy
just clippy
```

Do not run `just fmt` / `just fmt-check` — see the note at the top of this file.

---

## Data Access Patterns

### GUI → Bridge → Engine

The GUI never touches files or engine internals directly: screens call `gui/src/engine.rs` bridge functions, which lock the shared engine and publish results into the global signals.

```rust
// GUI side (inside a component/task):
engine::refresh_sessions();                              // fire-and-forget, generation-guarded
let session = engine::create_session(title, exposition).await?;
engine::play_session(id).await;                          // loads + opens the last retained turn
engine::prompt(content, from_turn);                      // Some(idx) forks at that turn first
engine::goto(idx); engine::navigate(delta); engine::jump_to_end();
engine::delete_session(id).await?;                       // deletes from disk + clears active session if it was
```

```rust
// Engine side (plain Rust):
use novelcraft_engine::game::engine::NovelCraftEngine;
use novelcraft_engine::game::session::SessionV2;

let sessions = NovelCraftEngine::list_sessions().await?; // metadata-only, newest first
let mut session = SessionV2::load(id, &profiles).await?;
session.fork(turn_index, &profiles).await?;
session.save().await?;
```

**No transactions**: each save writes whole files; sequential operations are driven by the caller.

---

## Engine API Reference

### `NovelCraftEngine` (`engine/src/game/engine.rs`)

| Function | Parameters | Returns | Description |
|----------|-----------|---------|-------------|
| `new` | `NovelCraftConfig` | `Self` | Construct the engine (once, at boot — the GUI's `App` boot gate) |
| `set_config` | `NovelCraftConfig` | — | Swap config; re-contributes values into the cached agent loop |
| `set_session` | `Option<SessionV2>` | — | Set the active session; rebuilds agent loop toolsets from its modules |
| `set_active_profile` | `Option<String>` | — | Update active profile (config + active session) |
| `create_profile` | — | `Result<ProfileV1>` | Append a new profile (seeded with Gender/Age/Personality/Appearance), make it the active one, persist |
| `update_profile` | `ProfileV1` | `Result<()>` | Replace the profile (matched by id) and persist; refreshes the active session's copy if it is the active profile |
| `config` | — | `&NovelCraftConfig` | Read-only config access |
| `profile` | — | `Option<&ProfileV1>` | Resolve the active profile |
| `session` | — | `Result<&SessionV2>` | Active session or error |
| `list_sessions` | — | `Result<Vec<SessionV2>>` | Enumerate saved sessions (metadata only, newest first; skips unreadable/outdated metas) |
| `create_session` | `title, exposition, creative_direction` | `Result<SessionV2>` | Create + persist a session with module defaults; the exposition doubles as the story premise, the creative direction is appended to the persona in the system prompt |
| `prompt` | `content, Sender<AgentMessageChunk>` | `Result<()>` | Push a new user turn and run the DM agent loop |
| `rewrite` | `instruct, Sender<AgentMessageChunk>` | `Result<()>` | Regenerate the last turn under the given steering instructions |
| `fork` | `turn_index` | `Result<()>` | Fork at a retained turn, deleting all later turns |
| `reset_history` | — | `Result<()>` | Drop the entire retained history, restoring the gamestate to the session snapshot (fresh start of the story) |
| `regenerate` | `Sender<AgentMessageChunk>` | `Result<()>` | Regenerate the last response: fork from the second-to-last turn (drop the entire history for the very first turn) and re-run the same user prompt |
| `set_last_prompt` | `content` | `Result<()>` | Overwrite the user prompt of the last retained turn (GUI inline editing, saved on blur) |
| `set_story_meta` | `id, exposition, creative_direction` | `Result<()>` | Overwrite a story's premise & creative direction by session ID and persist — the active session in place, others via a metadata load/save roundtrip |
| `turn` | `index` | `Option<TurnV2>` | Get a retained turn by window-relative index |
| `turn_count` | — | `Option<usize>` | Retained turn count of the active session |
| `story_state` | — | `Result<StoryState>` | Read the long-term story state (summary, chapters, quests) |
| `effective_prompt` | — | `Result<String>` | The effective prompt the DM agent loop sees next, rendered for display: system message (persona, premise, module contexts, profile) + retained conversation history, **mirroring `hide_tool_history`** (old tool calls & results stripped when the loop hides them); refreshes the module-context cache |
| `context_usage` | — | `Option<ContextUsage>` | Context-window fill of the last completed turn: `TurnUsage.input_tokens` (the final LLM request's full prompt) against the configured `context_length`; `None` before the first completed turn |
| `save` | — | `Result<()>` | Persist the active session + config |

### `SessionV2` (`engine/src/game/session.rs`)

| Function | Parameters | Returns | Description |
|----------|-----------|---------|-------------|
| `load` | `id, profiles` | `Result<SessionV2>` | Load meta + snapshot + history, rebuild gamestate via replay |
| `load_metadata` | `id` | `Result<SessionV2>` | Load the session file without rebuilding gamestate (used by `list_sessions`) |
| `delete` | `id` | `Result<()>` | Delete the session file (no-op if absent) |
| `save` | — | `Result<()>` | Write meta, snapshot & history files |
| `push_turn` | `turn` | `Result<()>` | Append a turn (bumps `total_turns`) and save |
| `update_turn` | `cb: FnOnce(TurnV2) -> Result<TurnV2>` | `Result<()>` | Transform the last turn and save |
| `replace_turn` / `pop_turn` | `turn` / — | `Result<()>` / `Result<Option<TurnV2>>` | Swap / drop the last turn |
| `set_story_meta` | `exposition, creative_direction` | — | Overwrite the story's premise & creative direction, bumping `updated_at` (not persisted by itself) |
| `fork` | `turn_index, profiles` | `Result<()>` | Truncate to `turn_index + 1` (retained window only), rebase `total_turns` to the fork point, rebuild gamestate, save |
| `reset_turns` | `profiles` | `Result<()>` | Drop all retained turns and restore the gamestate to the snapshot (used when regenerating the very first turn); rebases `total_turns` to the compression offset |
| `should_compress` | `threshold` | `bool` | Retained history exceeds `2 × threshold` |
| `compress_memory` | `threshold, model` | `Result<bool>` | Summarize + drain the oldest `threshold` turns (see lifecycle) |
| `turn_count` / `try_turn` | — / `index` | `usize` / `Option<&TurnV2>` | Retained-window accessors |
| `turn_offset` | — | `u64` | Turns of the current timeline compressed away into the rolling summary (`total_turns` − retained); the GUI adds it to window-relative indices for absolute page numbers |
| `summary` | — | `String` | Rolling story summary from the memory module's snapshot state (no gamestate rebuild; works on metadata-only loads) |

### `GameState` / module state (`engine/src/game/state.rs`)

| Function | Parameters | Returns | Description |
|----------|-----------|---------|-------------|
| `GameState::new` | `snapshot, module_ids, profile` | `Result<GameState>` | Build from snapshot; module IDs missing from the snapshot are seeded with empty state |
| `GameState::replay` | `modules, turns` | `Result<()>` | Re-apply recorded tool calls; skips error'ed calls (recorded `Error:` responses), tolerates re-dispatch drift, errors on unknown module names |
| `GameState::snapshot` | — | `Snapshot` | Export all module states |
| `GameStateView::get` / `set` / `remove` | `module, provider` / `provider, value` / `provider` | `Option<Result<D, serde_json::Error>>` / `Result<()>` / `Result<()>` | Typed read / write / delete of a module's JSON state by `KeypathProvider` (`get` → `None` when the keypath does not resolve; writes auto-create missing keys — map keys & array slots materialize as `null` and take the container shape the next segment demands; decimal string segments index into arrays); successful `set`/`remove` mark the module dirty, so its context re-renders |

---

## Agent Guidelines

### When to Add an Engine Capability

- The GUI needs a new operation on the session, config, memory, or gamestate.

**Process:**
1. Add a `pub async fn` (or `pub fn`) on `NovelCraftEngine` — or on `SessionV2`/`GameState` if it belongs at that layer
2. Return `Result<T>` using the engine's error type (`EngineError`)
3. Expose it through `gui/src/engine.rs` (lock, call, publish to a `Query` signal, toast on failure) — never reach into the engine from screens
4. Run `just check`

### When to Modify Data Formats

- Entity structures change (new fields, renamed fields) or new persisted types appear.

**Process:**
1. Modify the Rust structs in `engine/src/game/` (`session.rs`, `turns.rs`, `config.rs`)
2. Backward-compatible additions: use `#[serde(default)]` (see `summary_threshold`, `TurnV2::responses`)
3. Backward-incompatible changes: bump the type's `VERSION` const and extend its `deserialize_version` gate — old files are rejected, not misread (this is how v1 sessions were retired)
4. Remember `Models` is exhaustive: any new `ModelPurpose` variant makes existing `config.json` files invalid until the user adds the key

### When to Add a GUI Component

- Reusable UI patterns (rsx components)
- Complex rendering that should be isolated into its own `#[component]`

**Process:**
1. Create a new `#[component] fn ... -> Element` in `gui/src/comps.rs` (shared) or the relevant screen module
2. Compose the tree with `rsx!` and style with Tailwind classes (`@theme` tokens for colors — add new tokens to `gui/input.css` if needed)
3. For new data access, add the operation to `gui/src/engine.rs` and a `Query` signal to `gui/src/state.rs` — never reach into the engine from screens

### When to Add a Game Module

- New gameplay mechanics that require LLM tool access
- New state that needs snapshot/replay/fork support

**Process:**
1. Define the module struct with a `#[toolset(strip_suffix = "module")] impl AgentToolset<GameStateView>` and a `pub const ID: &str` that **equals the struct's snake_case name with the `_module` suffix stripped** (the tool namespace must match what gets recorded in history and replayed)
2. Add a `GameplayModule` variant in `engine/src/game/module/mod.rs` plus its `default_set()`, `as_toolset`, `id`, `context` (and `init` if needed) match arms
3. Implement `context()` so the module's state is injected into the system prompt (cached; re-rendered when the module state is dirty)
4. Ensure state is JSON-object-serializable (`GameState` stores each module's state as a JSON object)

---

## Justfile Commands

All build and development commands are in the root `justfile`.

| Recipe | Purpose |
|--------|---------|
| `just dev [platform]` | Run the app with hot-reload (Tailwind watcher + `dx serve`); platform is `desktop` (default) or `web` |
| `just css` | Compile the Tailwind stylesheet once (minified) |
| `just build` | Bundle the app for the current platform (`just css` + `dx bundle --platform desktop`) |
| `just build-web` | Build the web (wasm32) release bundle for deployment (`just css` + `dx build --platform web --release`) |
| `just llama` | Serve a local GGUF model on `:8888` via llama.cpp (`DEFAULT_HOST`) |
| `just check` | Cargo check (entire workspace) |
| `just check-engine` | Cargo check (`novelcraft-engine` only) |
| `just check-gui` | Cargo check (`novelcraft-gui` only) for desktop AND web targets (the wasm pass negates default features, enabling `dioxus/web` — the desktop renderer cannot target wasm) |
| `just clippy` | Cargo clippy (entire workspace) |
| `just fmt` | Cargo fmt (entire workspace) — **do not use**, see note at top |
| `just fmt-check` | Cargo fmt --check (entire workspace) — **do not use**, see note at top |

## Key Dependencies

### Engine (engine/Cargo.toml, crate: novelcraft-engine)

| Crate | Purpose |
|-------|---------|
| `kiruklaw-agent-loop` | Agent loop, toolsets (`#[toolset]`), `AgentLoopDriver` trait, LLM HTTP streaming + SSE parsing, `OpenAiCompatible` trait (git dependency) |
| `rand` (0.9; wasm32 target adds `getrandom` with the `wasm_js` feature, selected project-wide via rustflags in `.cargo/config.toml`) | `generate_run_id` — fresh per-run IDs for the `x-chat-session` header |
| `tokio` (full) | Async runtime |
| `serde` / `serde_json` | Serialization — gamestate is stored as JSON values |
| `exhaustive-map` | `Models` as `ExhaustiveMap<ModelPurpose, ModelConfig>` |
| `dirs` | Platform directory resolution (`data_dir`, `config_dir`) |
| `uuid` (v4) | Session IDs |
| `chrono` | Timestamps (RFC3339 in files) |
| `thiserror` / `anyhow` | `EngineError` / tool-handler error types |
| `log` / `env_logger` | Logging (compression failures, skipped sessions) |
| `itertools` | Small formatting helpers (e.g. joining tool names) |

### GUI (gui/Cargo.toml, crate: novelcraft-gui, binary: novelcraft)

| Crate | Purpose |
|-------|---------|
| `novelcraft-engine` (path) | Business logic library |
| `dioxus` (features: desktop, router) | UI framework — rsx components, signals, router; renders in the system WebView via `wry` |
| `@tailwindcss/cli` + `tailwindcss` (npm, via bun — see `gui/package.json`) | Tailwind CSS v4 toolchain; compiles `gui/input.css` → `gui/assets/tailwind.css` |
| `reqwest` (version 0.12, json+stream features) | Social-API REST client (`gui/src/api.rs`); `stream` backs the SSE event stream |
| `sse-core` (default-features = false, features = std, stream) | SSE parsing for the account event stream — the same crate & feature set the engine's agent loop (kiruklaw) uses, so the stack shares one build |
| `futures-util` / `bytes` | `StreamExt`/`Bytes` for the SSE stream plumbing in `gui/src/api.rs` |
| `gloo-timers` (wasm target) + `gui/src/time.rs` | Platform-split sleeping — tokio native, JS timers on web (`tokio::time` panics on wasm) |
| `dirs` (native target) | Resolves the user's Downloads directory for story exports (`gui/src/io/download.rs`) |
| `web-sys` / `js-sys` / `wasm-bindgen` (wasm target) | Blob-URL downloads of story exports on web (`gui/src/io/download.rs`) |
| `log` | Logging facade (explicit imports — a glob `use log::*` collides with the Dioxus prelude) |
| `console_log` (wasm target) | Forwards the `log` facade to the browser console on web (`env_logger` has no wasm backend) |
| `chrono` | Local-time formatting of session timestamps (used by `screens/home.rs`) |
