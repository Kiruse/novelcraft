# Data Storage

This document describes the filesystem-based persistence layer used for all gameplay state in NovelCraft.

## Overview

NovelCraft is a fully offline, single-user desktop app. All data lives as **JSON files on disk**, managed by engine types (`SessionV2`, `NovelCraftConfig`). There is no database, no SQLite, no server.

- **Persistence layer** — JSON files under the platform data/config directories (each root gains a `NovelCraft` subdirectory), read/written by engine types via `util::serialize`/`util::deserialize`
- **Path resolution** — centralized in `engine/src/paths.rs` (`data_dir()`, `config_dir()`, `sessions_dir()`)
- **Version-gated deserialization** — the session file carries a `version` field validated by a custom deserializer; anything unexpected is **rejected, not misread** (legacy v1 multi-file session directories are ignored)
- **One file, one source of truth** — each save rewrites the whole session file; restoring state means reading a single file and rebuilding the gamestate from `snapshot` + replaying `turns`. The flat-file layout is also the stepping stone for a future binary format (swap the serde impl, keep the struct)

### Technology

| Layer | Technology | Access Pattern |
|-------|-----------|----------------|
| Data | JSON files in `{dataDir}/NovelCraft/` | Engine types (`engine/src/game/`) |
| Config | JSON file in `{configDir}/NovelCraft/` | `NovelCraftConfig` (`engine/src/config.rs`) |

---

## File Layout

Those files are ALL there is — no page batches, no checkpoint files, no separate profiles store.

```
{dataDir}/NovelCraft/sessions/{sessionUUID}.json
{configDir}/NovelCraft/config.json
```

### sessions/{id}.json — The Entire Session (`SessionV2`, version 2)

```json
{
  "version": 2,
  "id": "session-uuid",
  "title": "Session Title",
  "exposition": "Brief story exposition serving as the starting point",
  "creative_direction": "Optional author-authored style & behavior guidance",
  "created_at": "2026-01-01T00:00:00+00:00",
  "updated_at": "2026-01-01T00:00:00+00:00",
  "modules": {
    "story": { "Story": {} },
    "npcs": { "Npcs": {} },
    "locations": { "Locations": {} },
    "player": { "Player": {} }
  },
  "profile": "profile-uuid-or-absent",
  "total_turns": 12,
  "snapshot": { "story": { "..." : "..." } },
  "turns": [ { "prompt": "What do I see in the tavern?", "responses": [ ... ], "edits": [ [ ["npcs", "Mira", "mood"], "curious" ] ], "usage": { "input_tokens": 4211, "output_tokens": 387 } } ]
}
```

- `created_at` / `updated_at` are RFC3339 strings (custom serde in `engine/src/util/mod.rs`, applied via `serde(with)` attributes)
- `modules` maps module IDs to their `GameplayModule` enum variant; module IDs **must** equal the toolset namespace (snake_case struct name with the `_module` suffix stripped) — tool-call replay resolves recorded calls by this key
- `total_turns` counts the turns taken so far in the current story timeline: turns compressed away into the rolling summary stay counted (the difference to the retained `turns` is the compression offset, `SessionV2::turn_offset` — the GUI adds it to window-relative indices for absolute page numbers), while turns removed again by fork/reset are subtracted
- File version must be `2`; other versions are rejected (`SessionV2::deserialize_version`), and `NovelCraftEngine::list_sessions` skips such files with a warning (legacy session *directories* are ignored)
- The `gamestate` is NOT persisted — it is rebuilt on load

#### `snapshot` — Gamestate Anchor

The gamestate **as it was just before the first retained turn**. Re-anchored whenever turns are compressed away or forked.

```json
{
  "story": {
    "timeline": "- [x] intro\n- [ ] the city",
    "summary": "Rolling story summary written by the engine ...",
    "chapters": [
      { "title": "Chapter 1", "notes": "- met a merchant\n- bought a horse\n", "summary": "The party traveled the road, met a merchant and bought a horse." }
    ]
  },
  "story": { "timeline": "- [x] arrive\n- [ ] find the mayor\n" },
  "npcs": {},
  "locations": {},
  "player": {}
}
```

- Each entry is one gameplay module's JSON object; missing modules are seeded as `{}` on load (`GameState::new`)
- `turn.edits` — state overrides recorded on the turn and re-applied after that turn's tool calls during replay: manual sidebar overrides made on the last page AND engine-recorded chapter summaries (keypath with module ID prefix → string value; empty string = delete — a decimal array segment deletes the indexed item, e.g. `["story", "chapters", "1"]` removes a chapter, shifting later ones up)
- `turn.usage` — LLM usage of the last completed agent run on the turn: `input_tokens` is the FULL prompt of the final request (the context-window fill the GUI renders), `output_tokens` sums all of the turn's completions
- `story.summary` is written ONLY by the engine (`StoryModule::write_summary` during compression). Agents never touch it; they maintain `chapters` via the `begin_chapter` (titles & closes the active chapter, opens a fresh untitled one — rejects titles already borne by a closed chapter, trimmed & case-insensitive), `note_events` (appends bullets to the active chapter's notes, duplicates ignored; hidden from the agent after misuse issues) and `replace_events` (fully rewrites the active chapter's notes — the agent-facing tool) tools. Chapters bootstrap lazily — there is always an active, untitled last chapter. Chapter `title`/`notes` are `#[serde(default)]`, so sidebar removals of those keys stay deserializable. Each chapter additionally carries a `summary`, generated by the ENGINE with the Summarizer model once the chapter is closed (`SessionV2::summarize_closed_chapters`, run after every committed turn) and recorded as a turn edit so replay restores it after the re-dispatched close call resets it. The story premise is NOT gamestate — it lives on the session (`exposition`) and is injected into the system prompt
- Loading = `GameState::new(snapshot, module_ids, profile)` + `GameState::replay(turns)` — every recorded tool call is re-applied on top of the snapshot

#### `turns` — Retained Short-Term Memory

The last `2 × summary_threshold` turns of the conversation (default threshold 50 → up to 100 retained turns).

```json
[
  {
    "system": "optional DM steering instruction (rewrites)",
    "prompt": "What do I see in the tavern?",
    "responses": [
      {
        "content": "The common room falls quiet as you enter ...",
        "tool_calls": [
          { "id": "tc1", "name": "story::note_events", "arguments": "{\"notes\":\"- ...\"}" }
        ],
        "tool_responses": [["tc1", "Chapter notes updated."]]
      }
    ]
  }
]
```

- `system`, `prompt`, `content` are omitted when `None` (`skip_serializing_if`); `responses`/`tool_calls`/`tool_responses` are `#[serde(default)]` so older files without them deserialize
- One `TurnV2` per user interaction; `AgentResponse` folds an assistant message with its subsequent tool calls & tool responses (`TurnV2::assimilate`)

### config.json — Engine Config (`NovelCraftConfig` + GUI's `GuiConfig`)

```json
{
  "version": 1,
  "max_agent_steps": 10,
  "system_prompt": "You are a Dungeon Master ...",
  "models": {
    "dungeon_master": { "type": "Login", "model": "google/gemma-4-26b-a4b-it:free" },
    "suggestions": { "type": "Login", "model": "google/gemma-4-26b-a4b-it:free" },
    "summarizer": { "type": "OpenAiCompatible", "base_url": "http://localhost:8888/v1", "api_key": "", "model": "..." }
  },
  "summary_threshold": 50,
  "context_length": 8192,
  "profiles": [
    { "id": "profile-uuid", "name": "Kira", "fields": { "Class": "Rogue" }, "created_at": "...", "updated_at": "..." }
  ],
  "active_profile": "profile-uuid-or-null",
  "onboarded": true,
  "seen_system_prompt_version": 3,
  "quills_tapped": true
}
```

- `models` is an `ExhaustiveMap<ModelPurpose, ModelConfig>` — **all three keys are required**; a missing `summarizer` key makes the whole file fail to deserialize (existing users migrate manually). `ModelConfig` is **internally tagged** (`#[serde(tag = "type")]`, raw variant names): `{"type": "Login", "model"}` — hosted inference through the NovelCraft API, whose host & credentials are assembled per request by the GUI's `ModelProvider` impl (its `get_model` returns an owned `type Model: OpenAiCompatible + Clone`; engine-side it resolves to the default host without credentials) — or `{"type": "OpenAiCompatible", "base_url", "api_key", "model"}` — a user endpoint whose (possibly empty) `api_key` is its bearer
- `summary_threshold` is `#[serde(default)]` (`DEFAULT_SUMMARY_THRESHOLD` = 50), `context_length` defaults to 8192 (`DEFAULT_CONTEXT_LENGTH`), `version` defaults to `1`, and `profiles`/`active_profile` default to empty — configs predating those fields still deserialize
- **Migration** — `NovelCraftConfig::load_json` runs a version-gated migration on the raw file first (`migrate` → `migrate_step`): v0 configs (no `version` field) get their legacy kiruklaw model entries (`{"type": "open_ai", ...}`) rewritten into internally-tagged `{"type": "OpenAiCompatible", ...}` — or seeded with `Models::default()` when `models` is absent — and the `version` field is written; future versions are rejected outright. Configs already at the current version pass through untouched
- `onboarded`, `seen_system_prompt_version` and `quills_tapped` are **GUI-owned** fields (`GuiConfig`, `#[serde(flatten)]`-ed around the engine config) the engine config knows nothing about; `onboarded` defaults to `true` when absent (config files predating onboarding never see the first-boot flow), `seen_system_prompt_version` (the last seen `GET /meta` prompt version, driving Home's update notice) defaults to `null` until the first successful fetch, and `quills_tapped` (whether the user ever tapped the title bar's QuillsBox — gates its always-open "Tap me!" call to action) defaults to `true` when absent (existing users know the control from its direct-claim era). The GUI writes all three through `GuiConfig::save`
- Profiles live **inside** config.json — there is no separate profiles store

---

## Lifecycle Notes

- **Session creation** → `NovelCraftEngine::create_session(title, exposition)`: fresh `SessionV2` with the default module set, then a full save
- **Every prompt/rewrite commit** → `SessionV2::update_turn`/`push_turn` rewrite the single session file
- **Compression** → when the retained history exceeds `2 × summary_threshold` turns, the oldest `threshold` turns are rendered to a transcript, merged into the rolling summary by a ONE-SHOT Summarizer LLM call (nothing is mutated if that call fails), drained, and the snapshot is re-anchored to the new first retained turn
- **Fork** → `SessionV2::fork(turn_index, profiles)` truncates the retained history to `turn_index + 1` and rebuilds the gamestate from snapshot + replay. Turns outside the retained window cannot be forked from

## Related Documentation

- [Project Structure](./project-structure.md) - File organization and directory layout
- [Engine API](./api-routes.md) - Engine API reference
- [GUI Architecture](./gui-architecture.md) - Dioxus screens, components, and styling conventions
