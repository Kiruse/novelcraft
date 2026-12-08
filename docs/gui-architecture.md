# GUI Architecture

This document describes the Dioxus-based GUI crate (`gui/`, binary `novelcraft-gui`).

## Overview

The GUI is a **Dioxus 0.7** application rendered inside the platform's system WebView (via `wry` — WebKitGTK on Linux, WebView2 on Windows, WKWebView on macOS). Components are Rust functions written with the `rsx!` macro (React/JSX-style), styled with Tailwind CSS utility classes, and reactivity is signal-based. Mobile (Android/iOS) is an officially supported compile target of the same codebase; desktop is the primary target today.

Text input (including IME) is handled natively by the WebView — the GUI ships no custom text input code.

### Key Technologies

- **dioxus** 0.7 (features: `desktop`, `router`) — UI framework: components, signals, router
- **Tailwind CSS v4** — styling; compiled via `@tailwindcss/cli` (see [Styling](#styling))
- **tw_merge** 0.1 — the `tw_merge!` macro: merges caller classes over a component's base classes with Tailwind conflict resolution (later wins) (see [Shared Components](#shared-components))
- **novelcraft-engine** (path) — Business logic library: memory-managed sessions, game agent loop, config/profile persistence
- **reqwest** — REST client for the Novelcraft social API (`gui/src/api.rs`, spec in `docs/api.json`); SSE parsing via **sse-core** — the same crate the engine's agent loop uses, so the stack shares one build
- **chrono** — Local-time formatting of session timestamps (Home screen session cards)
- **uuid** (v4) — Entropy for the random usernames assigned to fresh accounts (`auth::random_username`)
- **gui/src/io** — Story import/export UX: `FileUpload` (a dropzone trigger wrapping a hidden `<input type="file">` — the platform file picker via the webview's own file-input bridge, no dialog crate) and `FileDownload` (a `_N`-deduplicated Downloads-dir copy natively via **dirs**, a blob-URL download on web via **web-sys**/**js-sys**/**wasm-bindgen**)
- **dx** (dioxus-cli) — dev server (`dx serve`), bundler (`dx bundle`), hot-reload

### Crate Layout

```
gui/
├── Cargo.toml               # novelcraft-gui crate (dioxus, engine, reqwest, …)
├── Dioxus.toml              # dx config (app name, bundle identifier)
├── package.json             # Tailwind toolchain (@tailwindcss/cli, tailwindcss) — bun
├── input.css                # Tailwind source: @theme tokens, base rules
├── assets/tailwind.css      # Compiled stylesheet (build artifact, do not edit)
    └── src/
        ├── main.rs              # Entry point — engine init, BOOT_CONFIG, launch, App
        ├── engine.rs            # Engine bridge — all engine access & query refreshes
        ├── auth.rs              # Social-API auth state — AUTH signal, session restore, login/register/logout, random usernames
        ├── io/                  # Story import/export UX — FileUpload (hidden <input type="file"> + dropzone) & FileDownload (blob-URL download on web, Downloads-dir copy with _N dedup on native), sanitize_file_name
        ├── state.rs             # Global reactive state — Query<T>, GlobalSignals
        ├── sync.rs              # Save & settings sync — PBKDF2 key derivation, AES-128-GCM blobs (NCS1 saves / NCT1 settings), cloud-saves fetch & auto-push, cloud settings push/pull
        ├── toast.rs             # Toast notifications (global signal + overlay component)
        ├── comps.rs             # Shared components (Screen, Button, Chip, Field, …)
        ├── markdown.rs          # Markdown-like parser (streaming-safe subset, unit tested)
        ├── titlebar.rs          # Window chrome — custom title bar + resize handles
        ├── api.rs               # NovelCraft API client (docs/api.json — meta, inspirations, models, auth, quills, saves, settings, events; /chat/* excluded)
        ├── error.rs             # GuiError (thiserror): Engine/Api variants
        └── screens/             # One module per screen + Route enum (mod.rs)
            ├── mod.rs           # Route enum (Routable) + go_back()
            ├── home.rs          # Session list + story import (right of the "Sessions" title)
            ├── onboarding.rs    # First-boot onboarding (local-first pitch, BYO-LLM config) — not a route
            ├── login.rs         # Login / account creation (mode toggle; optional username)
            ├── settings.rs      # Engine config editor (Cloud Sync, models, system prompt, summary threshold)
            ├── create_story.rs  # New vignette + inspiration browser
            ├── story_overview.rs# Session detail + Play/Edit/Export/Delete, the sync slot assignment, delete (with confirm dialog), editable premise & creative direction (collapsible "Advanced" section + `StoryMetaEditor`)
            └── story_gameplay.rs# Game view — turns, streaming, chat bar, module sidebar
```

## Architecture

### Routing

Navigation is handled by the Dioxus Router. The `Route` enum (`gui/src/screens/mod.rs`) defines the URL space; each variant maps 1:1 to a screen component:

```rust
#[derive(Clone, Routable, Debug, PartialEq)]
pub enum Route {
  #[route("/")]
  Home {},
  #[route("/settings")]
  Settings {},
  #[route("/create")]
  CreateStory {},
  #[route("/login")]
  Login {},
  #[route("/story/:id")]
  StoryOverview { id: String },
  #[route("/play/:id")]
  StoryGameplay { id: String },
}
```

- Navigate with `navigator().push(Route::…)` — never `window.dispatch_action` (that was gpui; no action system exists anymore).
- "Back" is `go_back(from: Route)` (`screens/mod.rs`): gameplay returns to its story's overview, everything else to home. It is invoked by the shared `NavBack` component — the back arrow to the left of the screen title — which reads the current route with `use_route::<Route>()`.
- Screens are remounted on every navigation, which replaces the old `enter()`/`exit()` lifecycle — per-screen state lives in `use_signal` and resets naturally. Mount-time side effects use `use_hook(|| …)` + `spawn`.

### Onboarding

First-boot onboarding (`gui/src/screens/onboarding.rs`) is deliberately **not a route**: while `config.onboarded` is `false`, the `App` component (`gui/src/main.rs`) renders `Onboarding` instead of the router — there is nothing to navigate back to, and no deep link can escape it. Two steps: (1) the local-first pitch — open source (with a link to `github.com/kiruse/novelcraft`), everything on-device, online features strictly opt-in; (2) model config reusing the shared `ModelGroup` components — the recommended default is `Login` (NovelCraft's hosted inference, authenticated with the signed-in account's session token), and any `API Key` model can point at any OpenAI-compatible endpoint (e.g. OpenRouter or a local llama.cpp server). "Start Playing" writes the models into the config, sets `onboarded: true`, fetches the service metadata (`GET /meta` — best-effort: on success the server's `default_system_prompt` supersedes the compiled-in one and its version is recorded as `GuiConfig.seen_system_prompt_version`; offline installs keep the static default with no seen version), and calls `engine::save_config`, followed by the best-effort `engine::push_initial_settings()` (the account's first cloud settings push — a silent no-op while signed out, since the sync key only exists for signed-in accounts) — the republished `CONFIG` flips the App gate, which then mounts the router. Existing config files predating the GUI-owned flag carry `onboarded: true` via `#[serde(default)]`, so they never re-onboard. The Settings screen exposes a "Reset Onboarding" button that saves the config with `onboarded: false`, re-entering the flow the same way.

**Default system prompt updates** — the compiled-in `DEFAULT_SYSTEM_PROMPT` is only the offline fallback; the server's version (`GET /meta`, published into the `META` signal by `engine::refresh_meta`) is the source of truth. Home fetches the meta on every entry, and when the server's `default_system_prompt_version` differs from `GuiConfig.seen_system_prompt_version`, an orange-bordered notice box between "Create Vignette" and "Sessions" offers **Apply** (adopt the new prompt) or **Ignore** (keep the current one) — both record the seen version, so the notice doesn't reappear. Settings' system-prompt "Reset" button restores the server's default when the meta is loaded, falling back to the compiled-in constant otherwise.

### Auth — Social API Account

The social API account is managed by `gui/src/auth.rs` — a GUI-side concern, kept out of the engine:

- **State** — the `AUTH` global signal (`AuthState`: `user: Option<UserResponse>`, `restoring: bool`, `refresh_token: Option<String>`, `sync_key: Option<[u8; 16]>`). The access token lives in the pooled `ApiClient` (`api::client()`); the refresh token is kept in the signal (logout revokes it) and persisted to `{configDir}/NovelCraft/auth.json` via the engine's cfg-split storage seam (`novelcraft_engine::paths::config_dir` + `novelcraft_engine::util::fs::{serialize, deserialize}` — desktop files / web OPFS). The sync key persists in the same file as hex (both fields are load-modify-save writers that preserve the other).
- **Restore** — the App boot gate spawns `auth::restore()`: a stored refresh token is rotated (`POST /auth/refresh`, single-use — the new pair is persisted), then `GET /auth/me` publishes the user. Failures (expired/revoked session) just leave the user logged out; the stored token is discarded. Never blocks boot. A successful restore without a stored sync key (pre-sync sessions) pushes an error toast telling the user to log in again — deriving the key requires the password, which is never persisted.
- **Login screen** — the `/login` route (`gui/src/screens/login.rs`) toggles between login and registration via the "New here? Create new account!" link. Registration requires an invite code (`POST /auth/register` takes no username); the username is optional — when omitted, `auth::random_username()` picks a random `adjective.animal.NNN` name (entropy from a fresh UUID) and both are assigned right after registration via `PUT /auth/username`. Client-side validation mirrors the API's constraint (1-30 chars of `[A-Za-z0-9._-]`). The submit button disables itself and shows an in-flight label ("Logging in..." / "Signing up...") for the whole flow — including the potentially slow sync-key derivation. Success navigates to Home.
- **Logout** — `auth::logout()` revokes the refresh token (`POST /auth/logout`, best-effort) and clears the local session & stored token (and the sync key) regardless of the outcome.

### Cloud Save Sync

Stories sync to the account's three server-side save slots, and the account's config (settings incl. character profiles) to a single cloud settings blob — all as end-to-end-encrypted blobs; `gui/src/sync.rs` owns the crypto, the API bridge functions live in `gui/src/engine.rs`:

- **Key derivation** — AES-128-GCM key from PBKDF2-HMAC-SHA256 (600k rounds) over a salt of the domain separator plus the account's creation timestamp (parsed from the `TokenPair.created_at` the auth endpoints return, re-encoded as a fixed integer). Deterministic across devices; the server contributes only the public creation time and never sees the password or the key. Derived on login/registration (off-thread on desktop), persisted as hex in `auth.json`, mirrored into `AUTH.sync_key`. Sessions predating the feature have no key: every sync operation fails with `sync::MISSING_KEY` ("please log in again"), and the boot restore pushes an error toast once.
- **Blob format** — `NCS1` magic + 12-byte random nonce + AES-128-GCM ciphertext of the serialized `SessionV2` JSON. Fully encrypted: the server sees no metadata, so identifying which story occupies a slot means downloading and decrypting it. Settings blobs share the layout with the distinct `NCT1` magic (`MAGIC_SETTINGS`) over the serialized `GuiConfig` JSON (engine config incl. character profiles + the GUI-owned flags) — the different magics keep save and settings blobs from ever being interchangeable.
- **Slot metadata** — `sync::fetch_cloud_saves(skip_pull)` = `GET /sync/saves` + a download/decrypt pass over every occupied slot → `CloudSaves { fetched_at, slots: Vec<SlotInfo { slot, save: Option<CloudSession { session_id, title, updated_at }> }>, pulled: Vec<String> }`. Undecryptable slots (password changed elsewhere / corrupted) degrade to `save: None` instead of failing the fetch. Published into the `SAVES` signal.
- **Auto-sync (pull)** — the fetch is the sync: since every blob is downloaded for the metadata pass anyway, each decrypted story is materialized when it is absent locally (or the local file is unreadable — the pull self-heals it) and overridden when its `updated_at` beats the local copy's — last-write-wins keyed on the story's local modification time. The engine's **active session** is skipped only while a generation streams (`STREAM` is `Some` — the engine owns its file mid-run); once idle it is pulled like any other story's, last-write-wins deciding. After a fetch that pulled anything, `engine::refresh_saves` republishes the sessions query so the new/updated cards show up on Home without a manual refresh, and `reload_pulled_active_session` re-opens the active session via `play_session` when it was among the pulled stories (idle only) so the in-memory state matches the restored file; no toasts — the appearing cards are the feedback. Consequence: locally-deleted stories stay deleted (their slot was freed on delete); they only reappear if that cloud delete had previously failed, in which case the cloud copy genuinely still exists.
- **Auto-push** — after every completed local mutation of a synced story, `engine::push_story_if_synced(id)` uploads it to its assigned slot (resolved from the `SAVES` query; a no-op when the story is unassigned or the saves list hasn't resolved). Fire-and-forget, serialized behind the `PUSH_LOCK` tokio mutex, and re-reading the session from disk (`SessionV2::load_metadata`) after acquiring the lock so the newest local state always lands. Silent on success; on failure the error is always logged and toasted once per story until a later push succeeds (`PUSH_FAILURES` latch — no toast spam while offline). `push_active_if_synced()` resolves the active session id and fires the push; wired after successful `prompt`, `regenerate`, `start_over`, `edit_module_state_async`, and `set_last_prompt_async` (`set_story_meta_async` fires the push directly with the edited story's id — the story it edits is not necessarily the active one). Pushes are unconditional (no younger-check): each carries a freshly bumped `updated_at` (every persisted content change bumps it), so it is always the youngest copy under the one-active-device-at-a-time design assumption — offline lag is accepted (hosted-inference users are online anyway).
- **Settings sync** — the account's config (settings incl. character profiles; stories sync separately per story) lives in a single cloud blob under `/sync/settings` (same crypto, `NCT1` magic — a default config with a seeded profile encrypts to ~1.7 KiB against the 5 KiB server cap), and it syncs **on demand only** — nothing uploads automatically. `engine::push_settings()` encrypts the current `CONFIG` value (`sync::encrypt_settings`) and PUTs it; `engine::pull_settings()` GETs the blob (an info toast — "The account has no cloud settings yet" — when the account has none), decrypts it and applies it via `save_config`, which persists locally and republishes `CONFIG`/`PROFILES`. Both require the sync key (signed-in only — otherwise they fail with the `sync::MISSING_KEY` message) and both toast the outcome. `engine::push_initial_settings()` is the onboarding-only variant: a best-effort push of the freshly saved config, a silent no-op when signed out. UI: a "Cloud Sync" `FieldGroup` at the top of the Settings screen (carrying the on-demand-only note) and the `UserBox` popover's "Cloud Sync" row, both with the same pull/push `CloudSyncButton`s.
- **UI** — Home shows a "Last synced …" line under the Sessions title (the fetch time, with a refresh button) and a cloud icon on every card whose story has a cloud copy — status indicator plus an explicit force-pull (`restore_save`, which also reloads the engine's active session when it was the story pulled; its "local newer" guard reads the story's file fresh off disk via `SessionV2::load_metadata` — the sessions list isn't refreshed after turns, and an unreadable local file lets the restore proceed as the self-heal). Home fetches the cloud saves on every entry (the effect also tracks `AUTH`, so the boot-time restore completing while Home is open triggers a fetch); the gameplay screen fetches on mount (declared before the `play_session` hook so the fetch starts early — a younger cloud copy is pulled and the session reloads). The story overview's Sync section assigns the story to Off/Slot 1-3 behind a deliberate `Save` button: saving into a slot occupied by a different story warns (with that story's title), re-saving the story's own slot while its cloud copy is younger than the local story (`CloudSession.updated_at` from `SAVES` vs the story's `updated_at` from `SESSIONS`) shows a non-blocking red warning — "The cloud copy of this story is newer than the local one. Saving will overwrite it." — switching slots moves the sync (the old slot is freed), and Off deletes the sync with a warning. Deleting a story from the overview also deletes its cloud sync (best-effort). All of it is signed-in only.

### Story Import / Export

Stories can be shared as plain JSON files — the export is the session file's own format (the full `SessionV2` on-disk layout, version gate included), so an export is a full-fidelity backup and an import its exact inverse. No file dialogs exist anywhere in the flow — the dedicated `gui/src/io/` submodule provides the two triggers: `FileUpload` (a dropzone rendering caller children inside a `<label>` together with a hidden `<input type="file">`) and `FileDownload` (a trigger wrapping the shared `comps::Button`, so `label`/`variant` props carry over):

- **Export** — the story overview's Export button (Secondary, between Edit and Delete, shown once the session resolves) is a `FileDownload` whose content is resolved AHEAD of time: a `use_resource` on mount runs `engine::export_session_string` (a metadata-only `SessionV2::load_metadata` + `SessionV2::export_json`); while it is pending the trigger is disabled, and a resolved error is toasted on click. The file name defaults to the sanitized story title (`/\:*?"<>|` become `-`; blank titles fall back to `story.json`). Natively the file is written straight into the user's Downloads directory — no file selector — with a `stem_N.ext` suffix when the name is taken, toasted as "Downloaded to {path}"; on web a Blob-URL download anchor is clicked and revoked (the browser owns the destination) and the toast reads "Download started".
- **Import** — Home's import icon trigger (right of the Sessions title, styled like the neighboring sync-refresh icon) is a `FileUpload` (`.json` accept) whose `on_file` fires synchronously inside the triggering event with the picked/dropped file: a click opens the platform file picker (on desktop the webview's own file-input bridge — no dialog crate in our code), and dragging a file onto the trigger fires the DOM drop event (`ondragover`/`ondrop` are prevented so the drop fires and the browser doesn't open the file). The handler spawns `FileData::read_string()` (non-UTF-8 files error-toast) and hands the decoded JSON to `engine::import_session` → `SessionV2::import_json`: version-gated parsing rejects incompatible exports, missing default modules are seeded, the story is persisted into the sessions directory with its original created/updated timestamps, and an ID collision with an existing local story mints a fresh UUID — an import never overwrites local data. The sessions query is refreshed and the outcome (success includes the story title) is toasted. Purely local — works signed out.

### Global State — Signals

All cross-screen state lives in `GlobalSignal`s (`gui/src/state.rs`). Each engine-derived value is wrapped in `Query<T>`, mirroring the semantics of the previous gpui `EngineQuery`:

```rust
#[derive(Debug, Clone, PartialEq, Default)]
pub enum Query<T> {
  #[default]
  Empty,
  Error(String),
  Stale(T, String), // previous value retained alongside a refresh error
  Recent(T),
}
```

| Signal | Type | Purpose |
|--------|------|---------|
| `CONFIG` | `Query<NovelCraftConfig>` | Engine config (seeds from `BOOT_CONFIG`) |
| `META` | `Query<MetaResponse>` | Service metadata (`GET /meta`) — the default system prompt & its version, driving Home's prompt update notice |
| `PROFILES` | `Query<Profiles>` | Profiles snapshot + active profile ID |
| `SESSIONS` | `Query<Vec<SessionV2>>` | Session list (metadata only) |
| `SAVES` | `Query<CloudSaves>` | The account's cloud saves — slot → story metadata, decrypted locally, with the fetch timestamp |
| `SESSION` | `Query<SessionV2>` | Active session |
| `TURN_INDEX` / `TURN` | `usize` / `Query<TurnV2>` | Current gameplay turn (window-relative index into the retained history) |
| `STREAM` | `Option<StreamState>` | In-flight prompt generation (prompt, text, activity) |

Conventions:

- **Read** with `X.read()` inside components (subscribes to changes). Clone the value out (`X.read().clone()`) when handing data into `rsx!` loops that capture it in event closures — event handlers must be `'static`.
- **Write** with `*X.write() = …` for globals (there is no `.set()` on statics) and `x.set(…)` / `x.write()` for local `use_signal`s, which need `let mut` bindings.
- **Stale-guard**: refreshes that can race (sessions, turn loads, cloud saves) use per-query `AtomicUsize` generation counters (`SESSIONS_GEN`, `TURN_GEN`, `SAVES_GEN` in `gui/src/engine.rs`) — only the newest invocation publishes its result.

### Engine Bridge

`gui/src/engine.rs` is the single seam between UI and engine. The engine lives in a process-wide static and is shared behind a tokio mutex — access is serialized, replacing the old engine-thread + `CommandBus` + mpsc layer:

```rust
static ENGINE: OnceLock<Arc<Mutex<NovelCraftEngine>>> = OnceLock::new();
```

`main()` only sets up the launch config (desktop window settings); the engine is constructed **inside the Dioxus runtime** by the `App` boot gate — an async config load (`GuiConfig::load`, falling back to `GuiConfig::default()` on a missing/invalid file) followed by `engine::init_engine` and a `state::BOOT_CONFIG` stash, from which the `CONFIG`/`PROFILES` signals seed themselves lazily on first read (touching signals from `main()` panics — never do it). Nothing renders until the gate completes.

Engine operations are `pub async fn`s that lock the engine, call it, publish results to the global signals, and toast on failure:

```rust
// fire-and-forget refreshes (spawn internally, generation-guarded)
engine::refresh_sessions();
engine::refresh_saves();   // no-op while signed out
engine::refresh_meta();    // service metadata (GET /meta), best-effort

// cloud save sync (see "Cloud Save Sync")
engine::upload_save(id, slot).await;   // encrypt + write; moves the story's old slot
engine::unsync_story(id).await;        // delete the story's cloud sync
engine::restore_save(id).await;        // pull the cloud copy when it is younger
engine::push_story_if_synced(id);      // fire-and-forget auto-push to the story's slot

// cloud settings sync (see "Cloud Save Sync")
engine::push_settings().await;         // encrypt + PUT the current config; toasts
engine::pull_settings().await;         // GET + decrypt + apply via save_config; toasts

// awaited operations, called from spawned tasks in components
engine::play_session(id).await;   // loads the session + opens its last retained turn
let session = engine::create_session(title, exposition).await?;
engine::switch_profile(id).await;
engine::save_config(config).await;

// turn navigation — indices are relative to the session's retained history
engine::load_turn(index); engine::goto(index);
engine::navigate(delta); engine::jump_to_end();

// module state read/write (sidebar rendering & leaf edits)
let state = engine::module_state_async("npcs".into()).await?;
engine::edit_module_state_async(vec!["npcs".into(), "Mira".into(), "mood".into()], "curious".into()).await?;
```

### Streaming Prompts

`engine::prompt(content, from_turn)` drives the agent loop:

1. Sets `STREAM` to a fresh `StreamState` (UI swaps the turn card for the stream card).
2. Spawns a worker task that locks the engine, optionally forks first (`from_turn = Some(index)` truncates the history at that turn — the gameplay screen does this whenever the user sends from any turn other than the last), and calls `NovelCraftEngine::prompt(content, tx)` with an mpsc sender.
3. A sibling task drains the chunk channel, absorbing `AgentMessageChunk`s into `STREAM` (`Content` appends text; `ToolCall*` sets the activity flag).
4. When the worker finishes (sender dropped → drain loop ends), `STREAM` is cleared, the session query is refreshed, and the current turn is reloaded — a fork may have truncated turns, and the current turn gained the fresh response either way (the reading position does not auto-advance; "Jump to end" navigates to the last retained turn).

While `STREAM` is `Some`, turn navigation and sending are blocked and the status row hides its indicators.

All turn indices (`load_turn`/`goto`/`navigate`/`jump_to_end`, `TURN_INDEX`) are **window-relative**: they index into the session's *retained* history (the last `2 × summary_threshold` turns), not the absolute conversation — older turns are compressed away into the rolling story summary by the engine (see `SessionV2::compress_memory`). The status row's page counter displays **absolute** numbers instead: `engine::session_turn_offset()` (the persisted compression offset, `SessionV2::turn_offset`) is added to both the position and the total, so compression never shifts the counter backwards. After a prompt/regenerate completes, the fresh response is reloaded via `jump_to_end()` — it is always the last retained turn, which stays correct when compression shifted the window-relative indices. `TURN_INDEX` is an `isize` where `PREMISE_PAGE` (`-1`, `gui/src/state.rs`) is the virtual premise page 0 shown before the first turn; prompting from it calls `engine::start_over`, which drops the retained history and restarts the story with the new prompt.

### Window Chrome

The window is launched with `.with_decorations(false)` (`main.rs`) — the platform-default title bar and any WM-drawn chrome are hidden, and `gui/src/titlebar.rs` provides themed replacements:

- **`TitleBar`** — a slim (h-8) top strip: the whole bar is a drag handle (`DesktopContext::drag()` via `onmousedown`), double-click toggles maximize, and it hosts minimize / maximize / close buttons wired to `set_minimized(true)`, `toggle_maximized()`, and `close()`. The buttons stop propagation so they don't start a drag.
- **`ResizeHandles`** — eight invisible fixed-position strips (4px edges, 12px corners, resize cursors) mapped to `tao::window::Window::drag_resize_window(ResizeDirection)`, restoring the edge-resize behavior the window manager suspends for undecorated windows.

Both are mounted in `App` above the router content. `DesktopContext` (from `dioxus::desktop::use_window()`) is a cheap Rc handle — clone one per event closure (`move` closures capture by move).

### Toasts

`gui/src/toast.rs` — toasts are a `GlobalSignal<Vec<Toast>>` + a fixed bottom-right `Toasts` component mounted in `App`. Any async task can raise one:

```rust
push_toast(Toast::error("Session creation failed"));
```

Each toast schedules its own dismissal task (default 5s). Toast variants (Info/Success/Warn/Error) map to Tailwind border accent classes.

### Shared Components

`gui/src/comps.rs` — stateless rsx components, replacing the old builder-function `comp.rs`:

Components accept caller classes through the `CommonProps` struct (`#[props(default)] class: String`) — class-only components destructure it directly (`pub fn NavBack(CommonProps { class }: CommonProps)`), while richer-props components replicate the optional `class` field the same way. Every styled root merges the caller's classes over its base classes with the `tw_merge!` macro (`tw_merge` crate, 0.1 — dependency in `gui/Cargo.toml`): Tailwind-aware conflict resolution, later wins.

| Component | Purpose |
|-----------|---------|
| `Screen` | Standard layout: a title-bar flex row — a left spacer on md+ (`hidden md:block md:flex-1`), then a title group (`flex flex-row md:w-160 md:pl-4 gap-2`: `NavBack` with `class: "translate-y-[2px]"` when `navback` is on, followed by a centered title that truncates (`text-2xl md:text-3xl truncate`) so long titles never collide with the right-side controls), then the right controls (`flex-1 flex flex-row justify-end items-center gap-1 ml-auto md:ml-none`: `SettingsGear` unless `navback`, then `QuillsBox { class: "hidden xs:flex" }` + `UserBox` unless `nouserbox`; the whole group is omitted when `plain`) — above a full-width scrollable area (`flex-1 min-h-0 w-full overflow-y-auto`) containing a centered max-w-160 content column — the scrollbar sits at the window edge, not at the column |
| `Button` | Full-width button; variants `Primary`/`Secondary`/`DangerPrimary`/`DangerSecondary`, `disabled` flag, `on_click` handler |
| `Chip` | Rounded tag pill with `selected` toggle styling |
| `CloudSyncButton` | Compact bordered icon button (`p-1.5 rounded-sm border border-nc-border`) with a feather-style cloud-with-arrow SVG — `upload: true` draws the up arrow (push the settings to the cloud), `false` the down arrow (restore them); shared by the Settings screen's Cloud Sync group and the `UserBox` popover's settings row |
| `Field` / `FieldGroup` | Labeled input row / bordered group with heading; `Field` takes an optional `hint` (explanatory text) rendered as a `?` next to the label and an optional `action` (an element, e.g. a button) rendered at the right edge of the label row |
| `CollapsibleSection` | Collapsible heading toggling its children — a full-width button (▾/▸ caret + `title`, `text-nc-label`) that flips a local `open` signal (`default_open` seeds it) above an indented `pl-4` content column that only renders while open; shared by the gameplay screen's story-memory sidebar (premise, effective prompt, module sections, reasoning, tool calls) and the story overview's "Advanced" sections (static view + `StoryMetaEditor`) |
| `Hint` | Small `?` in the highlight color with a pure-CSS hover tooltip (`group-hover`) — native `title` tooltips are unreliable in WebKit webviews; `attachment` prop (`HintAttachment`: `Bottom` default/`Top`/`Left`/`Right`) picks which side the tooltip opens on; the tooltip is capped to the viewport (`w-64 max-w-[calc(100vw-3rem)]`) |
| `ModelFields` / `ModelGroup` | Editable model-config state ↔ `ModelConfig` — a `source` (`ModelSource::Login` hosted inference / `Custom` user endpoint) plus `base_url`/`api_key`/`model` — and its bordered field group; shared by Settings and Onboarding; takes the `ModelPurpose` plus all three field signals (indexed by `purpose_index`) so each field carries an "apply everywhere" adornment (copy icon) that spreads its value to the other two usages; defaults to hosted inference on `DEFAULT_MODEL`. The `Model` field is a combobox: the group fetches the endpoint's model list (hosted `GET /models` for `Login`, `GET {base_url}/models` with the API key for `Custom` — debounced, generation-guarded, refetched when the source or the custom endpoint/key settles) and floats a locally filtered suggestion list under the input ([`ModelOptions`]; the shared `Loading` indicator while in flight). Picking an option overrides the input, but the field stays free-text — custom model identifiers are kept as-is |
| `SourceToggle` | Conjoined radio buttons (two segments, one active at a time) for the credential source at the top of `ModelGroup` — `Login` (NovelCraft hosted inference, assembled from the signed-in account's session token by the GUI's `ModelProvider` impl and rotated once on a mid-run 401) and `API Key` (a manual OpenAI-compatible endpoint). Only in `API Key` mode are the `Base URL` & `API Key` inputs (and their "apply everywhere" adornments) rendered; the `Model` field is always shown |
| `Loading` | Pulsing text (`animate-pulse`) |
| `Markdown` | Renders markdown-like text (see `gui/src/markdown.rs`) via plain rsx nodes — streaming-safe subset: paragraphs, `#` headings, `>` blockquotes, `- `/`* ` bullet & `1.`/`1)` ordered lists (flat), `**bold**`, `*italic*`; multi-word double-quoted `"speech"` renders as one block on its own line in white (emphasis inside a quote nests within the speech element) — single-word quotes stay plain text while other text renders at 80% opacity (`text-nc-text/80` root + `.markdown`/`.md-speech` rules in `input.css`). Unterminated markers render as-if closed, so streamed agent output never leaks raw syntax. Used for agent responses, turn system/prompt bubbles, inspiration premises and session expositions |
| `SettingsGear` / `NavBack` | Top-bar icon buttons (gear pushing to Settings; `NavBack` is the back arrow, rendered as the leading flex item of the title-bar row) |
| `UserAvatar` | Round initial-avatar button (`w-10 h-10 rounded-full` — the first character of `name`, "?" when empty) with a required `on_click` and a `tw_merge!`-ed optional `class`; the shared trigger for account & profile popovers (`UserBox` signed-in, the gameplay screen's profile popover) |
| `UserBox` | Account control at the rightmost of the title bar (rendered by `Screen` unless `plain`/`nouserbox`, and by the gameplay screen's own header). Signed out: a plain "Log in" button (disabled while the boot-time session restore is in flight) pushing to the `Login` route. Signed in: a `UserAvatar` (initial of the username, falling back to the email) opening a popover — a click-away catcher closes it — listing the account (username + email), a "Cloud Sync" menu row (an unclickable placeholder label) with pull/push `CloudSyncButton`s wired to `engine::pull_settings`/`engine::push_settings` (the functions toast the outcome), a full-width `QuillsBox` (`class: "w-full"`) above the "Log out" button calling `auth::logout` |
| `QuillsBox` | Feather-icon + numeric-balance button in the title bar (the balance is fed by the `QUILLS` signal from the account event stream) — clicking opens a popover (click-away catcher closes it) with a **Claim Daily** button (success toast; info toast on the already-claimed 409; the claim triggers a reload of the preview), the five most recent ledger entries (`GET /quills/history` with `limit: 5`, reloaded on every open — kind + local timestamp left, signed amount right: credits in `text-nc-success`, spends dimmed) and a **Full history** link opening the modal `QuillHistoryDialog` (keyset-paginated via `from_id` — 25 entries per page, extended in place by a **Load more** button while `has_more`, with an inline error + **Retry** when a page fails; backdrop or **Close** dismisses). Until the first ever tap (persisted as `GuiConfig.quills_tapped` via `engine::save_config`, like onboarding) an always-open **"Tap me!"** tooltip sits below the button. Rendered `hidden xs:flex` in both the `Screen` title bar and the gameplay screen's custom title bar — only ≥ 480px viewports show it; narrower screens reach quills through the `UserBox` popover. Shared helpers: `QuillHistoryRow` (one ledger entry, used by popover & dialog), `spawn_load_recent` (the popover preview loader, stale responses discarded via a generation counter) and `spawn_history_page` (the dialog's page loader) |

`INPUT_CLASS` is the shared text-input styling constant.

## Styling

Styling is **Tailwind CSS v4** with utility classes written directly in `rsx!` (`class: "flex flex-col gap-2 …"`).

- **Source of truth:** `gui/input.css` — `@import "tailwindcss"`, an `@source` directive scanning `src/**/*.rs` for class names, and the theme tokens under `@theme`:

```css
@theme {
  --color-nc-bg: #202833;
  --color-nc-text: #b1c5db;
  --color-nc-label: #E87813;
  --color-nc-border: #66666640;
  --color-nc-danger: #642C2C;
  --color-nc-dangerfg: #E88C8C;
  --color-nc-success: #5FA867;
  --color-nc-warn: #E8B813;
}
```

  These generate `bg-nc-bg`, `text-nc-label`, `border-nc-border`, … utilities. The old `theme.rs` / `Rgba` struct is gone; colors live entirely in CSS.

- **Build:** the compiled stylesheet is `gui/assets/tailwind.css` (a build artifact — do not edit). Compile it once with `just css`, or run the watcher alongside `dx serve` via `just dev`. The stylesheet is linked in `App` via `document::Stylesheet { href: asset!("/assets/tailwind.css") }`.
- **Toolchain:** `@tailwindcss/cli` + `tailwindcss` npm packages are provisioned with `bun` (see `gui/package.json`, `bun.lock`). `dx` (0.7.x) does **not** compile Tailwind itself — the watcher must be running.
- **Responsive behavior:** handled purely with Tailwind breakpoint variants (`md:` = 768px, plus the custom `xs:` = 480px breakpoint declared as `--breakpoint-xs: 30rem` in the `@theme` block — sorted below the default `sm:` in cascade order) written in the class literals — no platform cfg-splits; a narrow desktop window gets the same adaptive layouts as mobile. The scanner picks the classes up from `src/**/*.rs` literals (see the `@source` directive above); recompile with `just css` after adding new ones.

## Dev Workflow

```bash
just dev    # Tailwind watcher + dx serve --platform desktop (hot-reload)
just css    # compile the stylesheet once (minified)
just build  # css + dx bundle --platform desktop (installers under target/dx)
just check  # cargo check (entire workspace)
```

Notes:

- `dx` must run from `gui/` (where `Dioxus.toml` lives); the justfile handles this.
- Linux desktop dev requires `webkit2gtk-4.1` and `libxdo` (`dx doctor` verifies).
- Plain `cargo run` also works for a quick boot, but the stylesheet won't recompile on edits (`just dev` is the supported loop).
- Mobile: `dx serve --android` / `--ios` require the NDK / Xcode toolchains (see the Dioxus mobile guide).

## Conventions

- Screens use the shared `Screen` wrapper; gameplay uses a custom root layout (a title bar row mirroring `Screen`'s, turn viewport + story-memory sidebar/drawer, status row, chat bar).
- The story-memory sidebar renders the premise (from the session's exposition), the effective prompt, one collapsible section per **active module** via the `ModuleContext` trait (`gui/src/modules.rs` — custom renderer for the story module, generic fallback for the rest rendering the state as a collapsible tree (nodes collapsed by default): intermediate nodes toggle open/closed and nodes carrying both a `name` and an `id`/`key` (own fields or the map key) label as `{name} ({id|key})`; leaves stay editable, and the story renderer's quest-book/chapter sections collapse the same way (quests ordered by their numeric ID, headers mirroring the engine's quest-book context rendering; editable chapter headers carry a trash-icon delete action at the far right)), and the viewed turn's tool calls. On desktop (≥ `md`) it is a static 280px flex sidebar; below `md` it is a full-width drawer anchored to the gameplay area (`absolute inset-y-0 right-0 z-40`, inside the `relative overflow-hidden` gameplay root), sliding in/out via a `translate-x-full`/`translate-x-0` transition — opened with the book-icon toggle in the gameplay header (`md:hidden`), closed via the clickaway backdrop (`absolute inset-0 z-30 bg-black/50 md:hidden`), the drawer's mobile-only header ("Story memory") X button, or Escape. It stays mounted while closed so its data-fetch effect keeps the module states fresh. The effective prompt and module states are (re)fetched on open, on session change, and whenever the viewed turn changes (navigation or a completed generation) — one `use_effect` keyed on `SESSION`, `TURN`, and `TURN_INDEX`. The sidebar is **editable only on the last page** (the gamestate reflects ALL turns' tool calls, so older pages don't line up); leaf edits go through `engine::edit_module_state_async`, which applies to the live gamestate and records the override on the last turn (`TurnV2::edits`, replayed on load) — an empty value deletes the leaf, and the local draft mirrors that via `modules::remove_path` (a decimal segment removes the indexed array item, an object key the key; out-of-bounds/missing are no-ops), so clearing a leaf or deleting a chapter updates both sides consistently. The story module's chapter headers (editable/last page only) carry that delete action: it commits `["story", "chapters", <idx>]` with an empty value — the chapter is removed and later chapters shift up, recorded as a manual edit so it replays on load/fork. A **context footer** (below the tool calls) shows how much of the DM model's context window the last completed turn filled — `engine::refresh_context_usage` publishing `CONTEXT_USAGE` from `NovelCraftEngine::context_usage` (final-request input tokens vs the config's `context_length`) — raw counts, a percentage, and a proportional bar; hidden until the first turn completes, red once the window overflows.
- Modals & tooltips are capped to the viewport: `ProfileDialog` (gameplay, `w-160 max-w-[calc(100vw-2rem)] max-h-[calc(100vh-2rem)] overflow-y-auto`), `ConfirmDialog` (story overview, `w-96 max-w-[calc(100vw-2rem)]`), `Hint` tooltips (`w-64 max-w-[calc(100vw-3rem)]`).
- Event handlers must not return values — end `nav.push(…)` and friends with `;` (Dioxus interprets non-unit returns as async spawns and fails to compile).
- Never touch global signals from `main()` or from plain helper functions outside components/tasks — signal access requires the Dioxus runtime.
- Engine access goes exclusively through `engine.rs`; screens never import `NovelCraftEngine` directly.
- Keyboard: the gameplay screen handles `alt+arrow-left/right` for turn navigation on its root `onkeydown` (with `prevent_default`, so the webview doesn't treat it as history navigation); Escape closes the story-memory drawer. Enter submits the chat bar; shift+enter inserts a newline.
- Swipes: the turn viewport tracks pointer down/move/up — a ≥60px horizontal drag flips turns.
