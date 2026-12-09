# Project Structure

This document outlines the complete folder organization and directory layout for NovelCraft.

NovelCraft is a Rust/Cargo workspace split into two crates: **novelcraft-engine** (pure Rust library) and **novelcraft-gui** (Dioxus-based binary). Licensed under GPL-3.0. Offline-first, single-user, no server, no database.

## Directory Tree

```
novelcraft/
├── justfile                          # Build orchestration (just commands)
├── Cargo.toml                        # Workspace root (members = ["engine", "gui"], resolver = "2")
├── rust-toolchain.toml               # Pins the stable Rust toolchain
├── AGENTS.md                         # High-level overview for AI agents
├── README.md                         # Project overview, prerequisites, build instructions
├── engine/                           # Rust library crate (novelcraft-engine)
│   ├── Cargo.toml                    # Engine dependencies
│   └── src/
│       ├── lib.rs                    # Crate root — module declarations + kiruklaw re-exports (agent_loop, AgentMessageChunk)
│       ├── config.rs                 # NovelCraftConfig, ModelPurpose, Models, DEFAULT_HOST / DEFAULT_SYSTEM_PROMPT / DEFAULT_SUMMARY_THRESHOLD
│       ├── error.rs                  # EngineError (thiserror)
│       ├── paths.rs                  # data_dir(), config_dir(), sessions_dir() — centralized path resolution
│       ├── rustfmt.toml              # tab_spaces = 2 (formatting is manual — do not run rustfmt)
│       ├── util/                     # Engine utilities
│       │   ├── mod.rs                # JSON file I/O helpers (serialize, deserialize), RFC3339 timestamp serde, generate_run_id
│       │   └── prompting.rs          # PromptFormatter / Promptify — indented prompt text building (with unit tests)
│       ├── markdown/                 # Markdown parsing utilities
│       │   ├── mod.rs                # Module barrel (re-exports bullets + todo)
│       │   ├── todo.rs               # TodoItem / TodoList / TodoListDiff — timeline parsing & diffing
│       │   └── bullets.rs            # BulletList parser — validates chapter notes ("- " per line)
│       └── game/                     # Game engine
│           ├── mod.rs                # Module barrel
│           ├── engine.rs             # NovelCraftEngine — prompt/rewrite/fork, create_session, list_sessions, story_state/module_state, module-context cache
│           ├── session.rs            # SessionV2 — persistence (meta/snapshot/history), fork, memory compression (render_transcript, summarize)
│           ├── turns.rs              # TurnV2 / AgentResponse + conversation reconstruction
│           ├── state.rs              # GameState / ModuleState / GameStateView — per-module JSON state, replay, snapshots
│           ├── profile.rs            # ProfileV1 — persisted inside config.json
│           └── module/               # Gameplay modules
│               ├── mod.rs            # GameplayModule enum (Story/Npcs/Player/Memory), default_set(), toolset/context glue
│               ├── story.rs          # story — timeline TODO list (manage_timeline tool)
│               ├── npcs.rs           # npcs — NPC persistence
│               ├── locations.rs      # locations — location persistence (planned: traveling & navigation)
│               ├── player.rs         # player — player-relevant state
│               └── story.rs          # story — timeline TODO list, rolling summary / chapters (with engine-generated chapter summaries), SUMMARIZER_PERSONA + CHAPTER_SUMMARY_PERSONA
├── gui/                              # Rust binary crate (novelcraft-gui, binary name: novelcraft)
│   ├── Cargo.toml                    # GUI dependencies (dioxus, novelcraft-engine, reqwest, chrono, log, tokio)
│   ├── Dioxus.toml                   # dx config (app name, bundle identifier)
│   ├── package.json                  # Tailwind toolchain (@tailwindcss/cli, tailwindcss) — bun
│   ├── input.css                     # Tailwind source: @theme tokens, base rules
│   ├── assets/tailwind.css           # Compiled stylesheet (build artifact, do not edit)
│   └── src/
│       ├── main.rs                   # Entry point — config load, engine construction, BOOT_CONFIG stash, launch, App
│       ├── engine.rs                 # Engine bridge — OnceLock<Arc<Mutex<NovelCraftEngine<GuiConfig>>>>, async engine ops, generation-guarded refreshes, window-relative turn navigation
│       ├── config.rs                 # GuiConfig — the engine config plus the GUI-owned `onboarded` flag, `seen_system_prompt_version` & `quills_tapped`; implements the engine's ConfigProvider + ModelProvider (`type Model: OpenAiCompatible + Clone`; Login variants assemble the hosted-inference endpoint & account token)
│       ├── auth.rs                   # Social-API auth — AUTH signal, boot-time session restore, login/register/logout, random usernames, sync key persistence
│       ├── io/                       # Story import/export UX — FileUpload (hidden `<input type="file">` + dropzone) & FileDownload (blob-URL download on web, Downloads-dir copy with `_N` dedup on native), `sanitize_file_name`
│       ├── state.rs                  # Global reactive state — Query<T>, GlobalSignals (CONFIG, META, PROFILES, SESSIONS, SAVES, SESSION, TURN/TURN_INDEX, STREAM)
│       ├── sync.rs                   # Save & settings sync — PBKDF2 key derivation from password + account creation time, AES-128-GCM blobs (NCS1 saves / NCT1 settings), cloud-saves fetch, cloud settings push/pull
│       ├── toast.rs                  # Toast notifications (global signal + overlay component)
│       ├── comps.rs                  # Shared components (Screen, Button, Chip, Field, ...)
│       ├── titlebar.rs               # Window chrome — custom title bar (drag/min/max/close) + resize handles
│       ├── api.rs                    # NovelCraft API client (docs/api.json — meta, inspirations, auth, quills, saves, settings, events; /chat/* excluded)
│       ├── error.rs                  # GuiError (Engine/Api variants)
│       └── screens/
│           ├── mod.rs                # Route enum (Routable) + go_back()
│           ├── home.rs               # Session list + story import (right of the "Sessions" title), last-synced line, cloud icons (pull restore), prompt update notice
│           ├── login.rs              # Login / account creation (mode toggle; optional username → random fallback)
│           ├── settings.rs           # Engine config editor (three model groups, system prompt, summary threshold)
│           ├── create_story.rs       # New vignette + inspiration browser (debounced tag-filtered fetches)
│           ├── story_overview.rs     # Session detail (title/exposition) + Play/Edit/Export/Delete, sync slot assignment, editable premise & creative direction (StoryMetaEditor, Advanced section)
│           └── story_gameplay.rs     # Game view — turn cards, streaming, chat bar, module sidebar, profile popover, swipe
└── docs/                             # Project documentation
    ├── project-structure.md          # This file
    ├── code-conventions.md           # Code styling and conventions
    ├── database-schema.md            # JSON file formats and storage layout
    ├── api-routes.md                 # Engine API reference (NovelCraftEngine methods)
    ├── gui-architecture.md           # Dioxus GUI components, screens, styling conventions
    └── frontend-architecture.md      # [vestigial] Vue/Tauri frontend (no longer used)
```

## Key Directories

### `engine/` — Rust Library Crate (`novelcraft-engine`)

Pure Rust library with all business logic. No UI framework coupling.

**`engine/src/`**
- `lib.rs` — Crate root; declares the modules and re-exports `kiruklaw_agent_loop` as `agent_loop` plus `AgentMessageChunk`
- `config.rs` — `NovelCraftConfig` (`version`, `max_agent_steps`, `system_prompt`, `models`, `summary_threshold`, `context_length`, `profiles`, `active_profile`). `ModelPurpose` enum (`DungeonMaster`/`Suggestions`/`Summarizer`); `Models` is an `ExhaustiveMap<ModelPurpose, ModelConfig>` — config.json must contain all three keys. `ModelConfig` (`Login { model }` hosted through the NovelCraft API | `OpenAiCompatible { base_url, api_key, model }` user endpoint) — the `Login` variant's endpoint & credentials are assembled by the GUI's `ModelProvider` impl; the engine's own impl serves it without credentials. `load_json` runs a version-gated migration: v0 (legacy kiruklaw `"type": "open_ai"` entries, no `version` field) is rewritten into the current internally-tagged (`"type": "Login"`/`"OpenAiCompatible"`) shape; future versions are rejected. Persisted at `{configDir}/NovelCraft/config.json`. `contribute()` pushes max steps into the agent loop
- `error.rs` — `EngineError` (thiserror) with constructors like `EngineError::state`, `EngineError::validation`, `EngineError::module_not_found`
- `paths.rs` — `data_dir()`, `config_dir()`, `sessions_dir()` — append `NovelCraft` to the platform directories (`dirs` crate); single source of truth for filesystem paths
- `util/` — `mod.rs`: RFC3339 timestamp serde, `generate_run_id` (fresh per-run IDs for the agent loop's `x-chat-session` header). `fs.rs`: cfg-split file I/O (`serialize`, `deserialize`, `ensure_dir`, `remove_file`, `list_dir` — native `tokio::fs` vs web OPFS), `fs/opfs.rs`: web-only OPFS primitives. `prompting.rs`: `PromptFormatter`/`Promptify` for building indented prompt text (used for module contexts, transcripts, summaries)
- `markdown/` — `todo.rs`: `TodoList`/`TodoItem`/`TodoListDiff` (story timeline). `bullets.rs`: `BulletList` — every non-empty line must start with `"- "`; validates memory-chapter notes
- `game/` — the game engine:
  - `engine.rs` — `NovelCraftEngine`: owns config + active `SessionV2` + cached `AgentLoop`. `prompt`/`rewrite` run the DM agent loop through a per-run `RunDriver` (kiruklaw's `AgentLoopDriver<GameStateView>`: owns the assembled `SessionMessages` (see `session.rs`), streams chunks to the caller's channel, resolves per-module `GameStateView` tool contexts, appends a refreshed module-context message each iteration when module contexts re-rendered, attaches the `x-chat-session`/`http-referer`/`x-openrouter-title` headers); message layout for prompt caching: message 0 = persona + creative direction + story premise + player profile, then the retained history (incl. the rolling-summary system message from compression) with the tool reminder injected right before the latest user prompt, and the gameplay module contexts as the trailing system message — refreshed contexts only invalidate the volatile suffix; `fork`; `regenerate` (fork from the second-to-last turn — or reset the history for the very first — and re-run the same prompt); `create_session`; `list_sessions` (metadata only, newest first); `memory()` read model; `compress_memory_if_due` after every commit
  - `session.rs` — `SessionV2`: memory-managed session persisted as ONE file `{sessionsDir}/{id}.json` (file version gate `== 2`; carries metadata incl. `total_turns` — turns taken so far in the current timeline: compression keeps it while `turn_offset()` exposes the compressed-away count, fork/reset rebase it —, the gamestate `snapshot`, and the retained `turns`). Every persisted content change bumps `updated_at` (push/update/replace/pop turn, fork, reset, memory compression, profile switch) — the timestamp cloud sync's last-write-wins comparisons key on. `fork(turn_index, profiles)` only within the retained window; `reset_turns(profiles)` drops the whole history (regenerating the very first turn); `compress_memory(threshold, model)` summarizes the oldest `threshold` turns into the rolling summary (one-shot `kiruklaw_agent_loop::prompt` with `SUMMARIZER_PERSONA`; nothing is mutated on LLM failure). Also defines `SessionMessages` — the in-memory bridge between `TurnV2`s and the `OpenAiMessage` stream the driver serves: cached history (tool traffic retained for all but the last 5 turns), `set_system_prompt` (inserts at the front on first call — a leading rolling-summary message is shifted, not replaced — and updates in place afterwards), `set_context` (appends/updates the trailing module-context message), `insert_before_last_user` (the tool reminder), `take()`/`push_response` (the run's accumulated assistant + tool messages for assimilation)
  - `turns.rs` — `TurnV2` (`system`/`prompt`/`responses`), `AgentResponse` (content + tool calls + tool responses); `Snapshot` (module ID → JSON state map) lives in `state.rs`
  - `state.rs` — `GameState` (per-module `RwLock`ed JSON state + dirty flags), `ModuleState::set`/`remove` (auto-create missing keys along the keypath; both mark the module dirty so its context re-renders), `GameState::replay` (re-applies recorded tool calls; errors on unknown modules), `GameStateView` (the only writer, scoped to one module)
  - `profile.rs` — `ProfileV1` (`id`, `name`, `fields`, timestamps; `Promptify` impl for system-prompt injection)
  - `module/` — `GameplayModule` enum + one file per module. IDs (`story`, `npcs`, `locations`, `player`) **must** equal the module's toolset namespace — the kiruklaw `#[toolset]` macro derives it from the snake_case struct name, with `#[toolset(strip_suffix = "module")]` stripping the `_module` suffix, and replay resolves recorded calls by it. `story.rs` also defines `SUMMARIZER_PERSONA` + `CHAPTER_SUMMARY_PERSONA`, `StoryState`/`ChapterV2`/`QuestV1`, and the `manage_timeline`/`add_task`/`check_task`/`uncheck_task` (hidden & deprecated), `begin_chapter` (rejects duplicate closed-chapter titles)/`note_events` (hidden)/`replace_events` and quest book (`create_quest`/`set_quest_objectives`/`finalize_quest`/`get_quest_objectives`) tools

### `gui/` — Rust Binary Crate (`novelcraft-gui`, binary name: `novelcraft`)

Dioxus 0.7 GUI rendered in the system WebView (via `wry`); styled with Tailwind CSS v4. Depends on `novelcraft-engine` as a library. Desktop is the primary target; Android/iOS are supported compile targets.

**`gui/src/`**
- `main.rs` — Binary entry point — loads `NovelCraftConfig` (falls back to defaults), constructs the engine (`engine::init_engine`), stashes `BOOT_CONFIG`, `dioxus::LaunchBuilder` + undecorated window config, `App` component (stylesheet link, title bar, router, toast overlay; boots `auth::restore()` in the background)
- `engine.rs` — Engine bridge — `OnceLock<Arc<Mutex<NovelCraftEngine>>>`; async engine operations (`play_session`, `create_session`, `switch_profile`, `save_config`, `effective_prompt_async`, `module_state_async`/`set_module_state_async`, `set_last_prompt_async`, `set_story_meta_async`, `prompt`/`regenerate` streaming), generation-guarded query refreshes, window-relative turn navigation (`load_turn`/`goto`/`navigate`/`jump_to_end`), cloud save sync (`refresh_saves` — fetch + auto-pull with sessions-query refresh; the active session is skipped only while a generation streams, and `reload_pulled_active_session` re-opens it via `play_session` when its cloud copy was pulled while idle; `upload_save`, `delete_remote_save`, `unsync_story`, `restore_save` — its "local newer" guard reads the story's file fresh off disk via `SessionV2::load_metadata`; auto-push `push_story_if_synced`/`push_active_if_synced` after completed turns & edits — fire-and-forget, `PUSH_LOCK`-serialized, re-reads the session from disk, failures toasted once per story via the `PUSH_FAILURES` latch; `delete_session` also frees the story's cloud slot), story import/export (`export_session_string` — metadata-only load via `SessionV2::load_metadata` + pretty JSON via `SessionV2::export_json`; `import_session` — parse & persist via `SessionV2::import_json` with a fresh UUID on an ID collision, sessions-query refresh + outcome toasts), settings sync (`push_settings` — encrypt the current `CONFIG` value and PUT it to `/sync/settings`; `pull_settings` — GET the blob, decrypt, apply via `save_config`; both toast the outcome and require the sync key; `push_initial_settings` — onboarding-only best-effort first push, a silent no-op when signed out), service metadata (`refresh_meta` — `GET /meta` into the `META` query, driving Home's prompt update notice)
- `auth.rs` — Social-API auth state — `AUTH` global signal (`AuthState`: user, restoring, refresh token, sync key); boot-time session restore, `login`/`register`/`logout` flows; the refresh token and the hex sync key persist at `{configDir}/NovelCraft/auth.json` via the engine's cfg-split storage seam (load-modify-save writers that preserve each other's field); `random_username()` (adjective.animal.NNN fallback) and `valid_username()` (API constraint)
- `sync.rs` — Save & settings sync crypto & cloud-saves model — `derive_key` (PBKDF2-HMAC-SHA256, 600k rounds; salt = SHA-256 of a domain separator + the account creation instant parsed from `TokenPair.created_at`), `encrypt_session`/`decrypt_session` (`NCS1` magic + nonce + AES-128-GCM ciphertext of the serialized `SessionV2`), `encrypt_settings`/`decrypt_settings` (same blob layout with the distinct `NCT1` magic over the serialized `GuiConfig` — engine config incl. character profiles + the GUI-owned flags; save and settings blobs are not interchangeable), `CloudSaves`/`SlotInfo`/`CloudSession` + `fetch_cloud_saves(skip_pull)` (slot→story metadata + auto-sync: absent locals and locals older than their cloud copy are materialized; the optional skip id — passed by the caller only while a generation streams — leaves that story's file alone; undecryptable slots degrade to `save: None`; a failed persist of a pulled story is logged, not silently swallowed), `MISSING_KEY` message + `current_key()` (reads `AUTH.sync_key`). Unit tested (settings roundtrip + save/settings blob non-interchangeability)
- `state.rs` — Global reactive state — `Query<T>` (Empty/Error/Stale/Recent), `GlobalSignal`s (`CONFIG`, `META`, `PROFILES`, `SESSIONS`, `SAVES`, `SESSION`, `TURN`/`TURN_INDEX`, `STREAM`), `Profiles`/`StreamState` types
- `toast.rs` — `Toast`/`ToastVariant`, `push_toast`/`dismiss_toast`, `Toasts` overlay component
- `comps.rs` — Shared components (`Screen`, `Button`, `Chip`, `Field`, `FieldGroup`, `CollapsibleSection`, `Loading`, `Markdown`, `SettingsGear`, `NavBack`, `CloudSyncButton`, `UserBox`), `INPUT_CLASS`/`SELECT_CLASS` constants
- `modules.rs` — `ModuleContext` trait for per-module sidebar rendering & state edits: `module_context(id)` resolves custom impls (story: quest book + chapters) with a generic collapsible tree-editor fallback (nodes default-collapsed; objects carrying `name` + `id`/`key` label as `{name} ({id|key})`); sidebar iterates the session's active modules. `set_path` handles object keys & decimal array indices; `remove_path` mirrors the engine's empty-value edit semantics (decimal segment removes the indexed array item, object key the key — out-of-bounds/missing are no-ops), applied by the gameplay screen's `on_commit` handler for empty leaf values and wired to the story chapter headers' delete action (editable/last page only — deleting a chapter shifts later ones up and replays via the recorded empty-value edit)
- `markdown.rs` — Markdown-like parser tuned for streaming agent output (`parse` → `Vec<Block>`; inline `Segment` tree — plain/bold/italic runs, and double-quoted `"speech"` as a container segment nesting emphasis so a quote renders as one block; unterminated constructs render as-if closed). Subset: paragraphs, `#` headings, `>` blockquotes, `**bold**`, `*italic*`, `"speech"` (own line, white). Unit tested
- `titlebar.rs` — Custom window chrome (`TitleBar`, `ResizeHandles`) for the undecorated window
- `api.rs` — Typed client for the Novelcraft social API, mirroring the OpenAPI spec in `docs/api.json` (inspirations, auth, quills, saves, events; `/chat/*` excluded — the inference provider is the user's choice). Shared instance behind `api::client()`; schema + request types mirror the spec's `components/schemas`
- `error.rs` — `GuiError` (via `thiserror`): `Engine` (wraps `EngineError`) and `Api` (message string) variants
- `screens/` — `Route` enum (`mod.rs`, Dioxus Router) + one component module per screen
  - `mod.rs` — `Route` enum, `go_back()`
  - `home.rs` — Home screen (session launcher; cards render the rolling story summary — falling back to the premise — via `Markdown`; a cloud icon on synced stories pulls the cloud copy when it is younger; a "Last synced …" line with a refresh button under the Sessions title shows when the cloud saves were last fetched; an import icon trigger right of the Sessions title (a `FileUpload` dropzone wrapping a hidden `<input type="file">` with `.json` accept: clicking opens the platform file picker via the hidden input, and dropping a file onto the trigger fires the DOM drop event directly — `on_file` fires synchronously inside the triggering event and the handler spawns `FileData::read_string()`) hands the decoded JSON to `engine::import_session` (which toasts the outcome) — a purely local operation that works signed out too; non-UTF-8 files raise an error toast, and a colliding story ID is minted a fresh UUID so an import never overwrites local data; the cloud saves are fetched on every entry, and again whenever the AUTH signal changes — e.g. the boot-time restore completing while Home is open)
  - `login.rs` — Login / account creation screen (mode toggle via the "New here? Create new account!" link; invite code required, optional username falling back to a random `adjective.animal.NNN`)
  - `settings.rs` — Settings screen (a "Cloud Sync" bordered group as the first section — notes that sync only happens on demand and covers the settings + character profiles, with pull/push `CloudSyncButton`s at its bottom wired to `engine::pull_settings`/`engine::push_settings`; Max Agent Steps, Summary Threshold (turns), System Prompt, three model groups: Dungeon Master / Suggestions / Summarizer)
  - `create_story.rs` — Vignette creation form (title + premise + optional creative direction, appended to the DM persona for this story) + Get Inspired section (debounced tag-filtered fetches); submits via `engine::create_session`
  - `story_overview.rs` — Session overview (banner placeholder, title/exposition, Play/Edit/Export/Delete buttons; an Edit button (Secondary, once the session resolves) enters a screen-local `StoryMetaEditor` inline editor — premise textarea plus the creative-direction field under a collapsible "Advanced" section; Save is disabled while the premise is empty, emits the trimmed (premise, direction) values via `engine::set_story_meta_async`, and closes only on success — while editing, the Play/Edit/Export/Delete button row and the Advanced section are hidden; an Export button (Secondary, between Edit and Delete once the session resolves) backed by the io module's `FileDownload` — the export content (the full session export, the session file's own JSON format) is preloaded on mount via a `use_resource` over `engine::export_session_string`, the trigger stays disabled until it resolves and a failed fetch surfaces as a toast on click; natively the file is written to the Downloads directory with a `_N` suffix on name clashes (no file selector), on web it is a blob-URL download; the default name is the sanitized story title (`Title.json` — path-hostile characters become `-`, blank titles fall back to `story.json`), the outcome is toasted; the static view renders the creative direction under a collapsible "Advanced" section ("None." when empty); a Sync section assigns the story to Off/Slot 1-3 behind a deliberate `Save` button — overwriting a foreign slot and turning sync off warn first (with a `Hint` tooltip explaining the end-to-end encryption and that changing the password destroys cloud syncs), re-saving the story's own slot while its cloud copy is younger shows a non-blocking red warning that saving will overwrite it; Delete opens a screen-local `ConfirmDialog` modal that also warns when a cloud sync will be removed, then `engine::delete_session` removes the file, frees the cloud slot, and clears the engine's active session if it was the one deleted)
  - `story_gameplay.rs` — Gameplay screen (fetches the cloud saves on mount — a younger cloud copy is pulled and the session reloads; turn cards with swipe, streaming cards, ☰ sidebar — premise, effective prompt, one collapsible section per active module via `ModuleContext`, tool calls of the viewed turn — chat bar, status row, profile popover & dialog)

**`gui/` (non-Rust)**
- `Dioxus.toml` — dx app config (name, bundle identifier)
- `input.css` — Tailwind v4 source (`@import "tailwindcss"`, `@theme` design tokens)
- `assets/tailwind.css` — compiled stylesheet (build artifact; regenerate with `just css`)
- `package.json` / `bun.lock` — Tailwind CLI toolchain (`@tailwindcss/cli`, `tailwindcss`)

### `docs/` — Documentation

Comprehensive project documentation for developers and contributors.

## Build Orchestration

The root `justfile` is the single source of truth for all build commands.

| Recipe | Purpose |
|--------|----------|
| `just dev` | Run the app with hot-reload (Tailwind watcher + `dx serve --platform desktop`) |
| `just css` | Compile the Tailwind stylesheet once (minified) |
| `just build` | Bundle the app for the current platform (`just css` + `dx bundle --platform desktop`) |
| `just llama` | Serve a local GGUF model on `:8888` via llama.cpp (matches `DEFAULT_HOST`) |
| `just check` | Cargo check (entire workspace) |
| `just check-engine` | Cargo check (`novelcraft-engine` only) |
| `just check-gui` | Cargo check (`novelcraft-gui` only) |
| `just clean-tmp` | Delete orphaned linker temporaries (`find target -name '*.tmp*' -delete`) — a Ctrl-C mid-link leaves `*.tmp*` files in `target/` that cargo never cleans |
| `just clippy` | Cargo clippy (entire workspace) |
| `just fmt` / `just fmt-check` | **Do not use** — rustfmt is unsuited for this codebase's rsx-heavy UI code; formatting is manual |

## Build Configuration

- **Debug info** — the workspace `Cargo.toml` sets `[profile.dev] debug = "line-tables-only"`: full DWARF was ~98% of `target/` artifacts. Backtraces keep line numbers; only gdb type/variable detail is lost.
- **Linker** — `.cargo/config.toml` links Linux x86_64 builds with `lld` (`-fuse-ld=lld`), which cuts debug link time. This requires the `lld` package wherever cargo runs; `.github/workflows/bundle.yml`'s Linux apt-install step includes it.

## File Naming Conventions

### Rust Source Files
- snake_case: `main.rs`, `config.rs`, `error.rs`, `paths.rs`, `session.rs`, `turns.rs`, `state.rs`, `profile.rs`
- One file per gameplay module in `engine/src/game/module/`, named after the module struct (`story.rs` → `StoryModule`)
- Directories group by layer: `util/`, `markdown/`, `game/module/`

## Related Documentation

- [Code Conventions](./code-conventions.md) - Styling guidelines and import patterns
- [Data Storage](./database-schema.md) - JSON file formats and storage layout
- [Engine API](./api-routes.md) - Engine API reference
- [GUI Architecture](./gui-architecture.md) - Dioxus screens, components, and styling conventions
