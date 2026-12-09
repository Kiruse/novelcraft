# Code Conventions

This document describes the code styling, import patterns, and conventions used throughout NovelCraft.

## Rust Conventions

### Formatting

Formatting is **manual** — **never run `cargo fmt`, `just fmt`, or `just fmt-check`**. rustfmt is not well suited for this codebase's UI code (rsx blocks & long attribute chains). The indentation convention is 2 spaces (`engine/src/rustfmt.toml` sets `tab_spaces = 2`); match the style of surrounding code by hand.

### Engine Methods

Engine functionality lives as methods on `NovelCraftEngine` (`engine/src/game/engine.rs`) — or on `SessionV2`/`GameState` when it belongs at that layer. There is no `AppState` and no `commands/` module tree.

```rust
use novelcraft_engine::game::session::SessionV2;

let sessions = NovelCraftEngine::list_sessions().await?;
let mut session = SessionV2::load(id, &profiles).await?;
session.fork(turn_index, &profiles).await?;
```

- Return `Result<T>` using the engine's error type (`EngineError`)
- Types crossing the GUI boundary derive `Serialize`/`Deserialize` as needed
- Game-engine code is grouped by layer: `game/engine.rs`, `game/session.rs`, `game/turns.rs`, `game/state.rs`, `game/module/*`

### Import Patterns

- **Within engine**: Standard Rust `mod`/`use` paths. No special aliases.
- **GUI depends on engine**: `use novelcraft_engine::game::session::SessionV2;`, `use novelcraft_engine::config::NovelCraftConfig;`, etc. Screens never import engine types directly — data flows through `gui/src/engine.rs` (bridge) and `gui/src/state.rs` (signals).

### Async/Await

Always use `async/await` for async operations:

```rust
let sessions = NovelCraftEngine::list_sessions().await?;
session.save().await?;
```

### Error Handling

Functions return `Result<T>` and use `?` for propagation. Errors are defined in `engine/src/error.rs` using `thiserror` (`EngineError`, with helpers like `EngineError::state`, `EngineError::validation`); the GUI wraps them in `GuiError` (`gui/src/error.rs`).

```rust
if session.turn_count() == 0 {
    return Err(EngineError::state("fresh session"));
}
```

### State Management

There is no `AppState`. The engine is a single `NovelCraftEngine` value owning the config and the active session (`Option<SessionV2>`). The GUI holds it process-wide behind `OnceLock<Arc<tokio::sync::Mutex<NovelCraftEngine>>>` (`gui/src/engine.rs`); all access locks the mutex — operations are serialized.

```rust
let engine = engine();
let mut eng = engine.lock().await;
eng.set_config(config);
```

### LLM Streaming

All LLM calls go through the engine, which runs the kiruklaw `AgentLoop` (HTTP streaming + SSE parsing live inside `kiruklaw-agent-loop`). Chunks stream to the caller through a tokio mpsc channel of `AgentMessageChunk`s:

```rust
let (tx, mut rx) = tokio::sync::mpsc::channel::<AgentMessageChunk>(100);
engine.prompt(content, tx).await?;

while let Some(chunk) = rx.recv().await {
    match chunk {
        AgentMessageChunk::Content { text } => { /* append text */ }
        AgentMessageChunk::ToolCallStart { .. } | AgentMessageChunk::ToolCallArgs { .. } => { /* activity */ }
        AgentMessageChunk::Reasoning { .. } | AgentMessageChunk::Done { .. } => { /* ignore */ }
    }
}
```

The per-run driver serves a `SessionMessages` cache (`engine/src/game/session.rs`) laid out for provider prompt caching: message 0 carries the rarely changing system prompt (persona, creative direction, story premise, player profile), followed by the retained history (with the tool reminder right before the latest user prompt), and the frequently re-rendered gameplay module contexts as the trailing system message — a mid-run context refresh only invalidates the volatile suffix. Tool traffic is retained for all but the last 5 turns of the history.

Memory compression additionally uses a one-shot `kiruklaw_agent_loop::prompt` call (no agent loop, no tools) with the `Summarizer` model and `SUMMARIZER_PERSONA` (`engine/src/game/module/story.rs`).

### Data Persistence

All data access goes through engine types (`NovelCraftEngine`, `SessionV2`) — never direct file I/O from the GUI layer. Path resolution is centralized in `engine/src/paths.rs`.

```rust
use novelcraft_engine::game::engine::NovelCraftEngine;
use novelcraft_engine::game::session::SessionV2;

let sessions = NovelCraftEngine::list_sessions().await?;   // associated fn: metadata only, newest first
let mut engine = NovelCraftEngine::new(config);
let session = engine.create_session(title, exposition).await?; // &mut self
let mut session = SessionV2::load(id, &profiles).await?;
session.save().await?;                                     // meta + snapshot + history
```

**No transactions**: each save writes whole files. Consumers drive sequential operations.

### NovelCraft API Client

The Create Story screen's "Get Inspired" data is fetched from the Novelcraft social API — GUI-only, with a typed `reqwest` client in the reusable `gui/src/api.rs` module (the engine is not involved):

- `gui/src/api.rs` — a 1:1 mirror of the OpenAPI spec in `docs/api.json` (the `/chat/*` endpoints are intentionally absent — LLM inference goes through the agent loop's OpenAI-compatible transport at the configured model's base URL, never through the social API's REST client):
  - `const API_BASE_URL: &str = "https://novelcraft-api.onrender.com"` — hardcoded base URL (TODO: replace once the API gets a proper domain)
  - `ApiClient` — typed client holding a pooled `reqwest::Client`, the base URL, and the current bearer access token (`set_access_token`/`access_token`; `#[derive(Clone)]` shares it via `Arc`). Authenticated methods error early (`"Not signed in"`) when no token is set. Clones are cheap and share the token
  - `auth_refresh` — wraps every authed endpoint's request callback: a 401 (the access token is short-lived — invalidated after ~15 minutes) rotates the token pair once via `auth::refresh_session` and re-invokes the callback, which rebuilds the request with the fresh token; only a second failure (or a refresh failure) surfaces, and signed-out calls fail fast without refreshing
  - `auth::refresh_session` — applies the rotated pair to the client, the `AUTH` signal and the persisted session; serialized by a lock because refresh tokens are single-use (concurrent 401 handlers queue and re-read the latest token instead of re-presenting a burned one). Also invoked by the GUI's `ModelProvider` impl (`gui/src/config.rs`): the `Login` model variant's `refresh_auth` rotates the account session once on a mid-run 401 before the LLM transport retries the request
  - `pub fn client() -> &'static ApiClient` — process-wide shared instance (connection pooling)
  - Endpoint groups: `list_inspirations(tags)` / `list_inspiration_tags()` (public); auth (`register`, `login`, `refresh`, `logout`, `me`, `set_username`, `clear_username`, `forgot_password`, `reset_password`); quills (`quills_balance`, `claim_quills`, `quills_history` — keyset-paginated via `from_id`/`limit`); saves (`list_saves`, `push_save`, `save_blob`, `write_save`, `delete_save` — the `/sync/saves` endpoints; opaque `application/octet-stream` blobs in slots 1-3); settings (`settings_blob` — `GET /sync/settings` returns the raw `application/octet-stream` blob, mapping the 404 to `Ok(None)`; `write_settings` — `PUT /sync/settings`, answering `SettingsMeta { size_bytes, updated_at }`; the blob is capped at 5 KiB server-side; `delete_settings` — `DELETE /sync/settings`, idempotent 204); events (`events_stream()` — the account's SSE event stream, see below). The sync layer on top of the saves & settings groups lives in `gui/src/sync.rs` (AES-128-GCM blobs, PBKDF2 key from password + `TokenPair.created_at`) — the GUI never uploads plaintext session JSON or config
  - Schema + request types (`Inspiration`, `TokenPair`, `UserResponse`, `SaveMeta`, `RegisterRequest`, …) mirror the spec's `components/schemas`; RFC3339 timestamps stay `String` (parsing/formatting is the display's concern)
  - Every non-2xx response carries the uniform error body `{"error": "<safe public message>"}` — the client surfaces it as `GuiError::Api(format!("{status}: {message}"))`; every failure maps to `GuiError::Api(String)`. Must be called from within an async context — the Dioxus runtime provides one
- `gui/src/screens/create_story.rs`:
  - Imports `Inspiration` from `api.rs` (no screen-local serde type); `premise` is markdown, rendered with the shared `Markdown` component
  - Clicking an inspiration card overrides the current draft's title, premise and creative direction (the optional `creative_direction` field falls back to an empty string)
  - `fetch_tags()` / `fetch_inspirations_api(selected)` — thin wrappers over `api::client()`; the selected tags are passed as a slice and joined into the `tags` query param — the service AND-filters server-side (an inspiration must carry all selected tags; an empty selection omits the param, matching everything)

`reqwest = { version = "0.12", features = ["json", "stream"] }` is a GUI dependency for this client; SSE parsing uses `sse-core` — the same crate (and feature set: `default-features = false, features = ["std", "stream"]`) the engine's agent loop parses LLM streams with, so the stack shares one build.

#### Events stream

`GET /events` streams the account's events over SSE (today the only event is `quills` — the balance changed — with the new balance as the data payload). The client mirrors the engine's agent-loop pattern:

- `ApiClient::events_stream()` — sends the request eagerly (bearer-authenticated, `Accept: text/event-stream`), maps non-2xx responses through the uniform error shape, and returns an `EventStream`
- `EventStream` — wraps the response's byte stream in `sse_core::SseStream` (no `Send` bounds — the web target's fetch streams aren't `Send`); `next_event()` yields `AccountEvent`s and returns `None` once the server closes the stream — callers reconnect (re-fetching the balance first, per the endpoint's best-effort delivery)
- `AccountEvent` — `Quills { quills }` (the `quills` kind; the bare balance, or leniently the full balance response) and `Unknown { event, data }` (any unrecognized kind, preserved as-is so a server-side extension can't wedge the stream)

```rust
use crate::api::{client, Inspiration};

let tags = client().list_inspiration_tags().await?;
let inspirations = client().list_inspirations(&selected).await?;
```

## Logging

The `log` crate is a workspace dependency used by both the engine and GUI crates. The GUI logs via `log::error!`/`log::warn!` (import them explicitly — `use log::error;` — a glob `use log::*` collides with the Dioxus prelude); user-facing failures are surfaced with `push_toast(Toast::error(...))` instead.

## Dioxus Conventions

### Routing & Navigation

Navigation is a typed route enum (`gui/src/screens/mod.rs`) handled by the Dioxus Router:

```rust
#[derive(Clone, Routable, Debug, PartialEq)]
pub enum Route {
  #[route("/")]
  Home {},
  // ...
  #[route("/story/:id")]
  StoryOverview { id: String },
}
```

Navigate with `navigator().push(Route::...)`. Back navigation goes through `go_back(from: Route)` — gameplay returns to the story overview, everything else home. Always terminate `push(...)` inside event handlers with a semicolon: non-unit returns are interpreted as async spawns and fail to compile.

### State

- Component-local state: `use_signal` (needs `let mut` when mutated). Mount-once side effects: `use_hook(|| ...)` + `spawn`.
- Cross-screen state: `GlobalSignal`s in `gui/src/state.rs`, wrapped in `Query<T>` (Empty/Error/Stale/Recent). Never touch global signals from `main()` — signal access requires the Dioxus runtime.
- Clone values out of `.read()` guards before capturing them in `'static` event closures.

### Styling

Styling is Tailwind CSS v4, written as `class` strings directly in `rsx!`:

```rust
button {
  class: "w-full p-3 flex flex-col gap-1 border rounded-sm border-nc-border cursor-pointer hover:border-nc-label",
  onclick: move |_| { ... },
  "label"
}
```

Theme colors are `@theme` tokens in `gui/input.css` (`nc-bg`, `nc-text`, `nc-label`, `nc-border`, `nc-danger`, `nc-dangerfg`, `nc-success`, `nc-warn`), compiled into utilities like `bg-nc-bg` / `text-nc-label` by the Tailwind CLI (`just css`; keep the watcher running under `just dev`).

### Event Handlers

```rust
// Plain handler
onclick: move |_| { nav.push(Route::CreateStory {}); }

// With a Signal captured (Copy — no clone needed)
onclick: move |_| selected.write().insert(tag.clone()),

// Keyboard events expose .data (key, modifiers) and prevent_default
onkeydown: move |ev: KeyboardEvent| {
  if ev.data.modifiers().contains(Modifiers::ALT) && ev.data.key() == Key::ArrowLeft {
    ev.prevent_default();
  }
},

// Controlled text input
input {
  class: INPUT_CLASS,
  value: "{title}",
  oninput: move |ev: FormEvent| title.set(ev.value()),
}
```

## Related Documentation

- [Project Structure](./project-structure.md) - File organization and directory layout
- [Data Storage](./database-schema.md) - JSON file formats and storage layout
- [Engine API](./api-routes.md) - Engine command function reference
- [GUI Architecture](./gui-architecture.md) - Dioxus components, screens, styling conventions