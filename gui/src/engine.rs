use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};

use dioxus::prelude::*;
use log::{error, warn};
use novelcraft_engine::error::EngineError;
use novelcraft_engine::game::engine::NovelCraftEngine;
use novelcraft_engine::game::profile::ProfileV1;
use novelcraft_engine::game::session::SessionV2;
use novelcraft_engine::AgentMessageChunk;
use novelcraft_engine::util::keypath::EditPath;
use tokio::sync::Mutex;

use crate::api;
use crate::auth::AUTH;
use crate::config::GuiConfig;
use crate::error::GuiError;
use crate::sync;
use crate::state::{Profiles, Query, CONFIG, CONTEXT_USAGE, META, PREMISE_PAGE, PROFILES, REASONING, SAVES, SESSION, SESSIONS, STREAM, TURN, TURN_INDEX};
use crate::toast::{push_toast, Toast};

static ENGINE: OnceLock<Arc<Mutex<NovelCraftEngine<GuiConfig>>>> = OnceLock::new();
static SESSIONS_GEN: AtomicUsize = AtomicUsize::new(0);
static TURN_GEN: AtomicUsize = AtomicUsize::new(0);
static SAVES_GEN: AtomicUsize = AtomicUsize::new(0);
/// Serializes cloud pushes: each push re-reads the session from disk after
/// acquiring the lock, so with overlapping completions the last-acquired
/// push always carries the newest local state.
static PUSH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
/// Stories whose latest auto-push failed — the error toast shows once per
/// story until a later push succeeds (no toast spam while offline).
static PUSH_FAILURES: LazyLock<std::sync::Mutex<HashSet<String>>> =
  LazyLock::new(|| std::sync::Mutex::new(HashSet::new()));

/// Construct the process-wide engine. Must be called exactly once, before
/// any engine operation (done by the `App` boot gate).
pub fn init_engine(config: GuiConfig) {
  let _ = ENGINE.set(Arc::new(Mutex::new(NovelCraftEngine::new(config))));
}

#[inline]
fn engine() -> Arc<Mutex<NovelCraftEngine<GuiConfig>>> {
  ENGINE.get().expect("engine not initialized").clone()
}

// ── Queries ──────────────────────────────────────────────────────────────────

pub fn refresh_sessions() {
  let round = SESSIONS_GEN.fetch_add(1, Ordering::Relaxed) + 1;
  spawn(async move {
    let res = NovelCraftEngine::<GuiConfig>::list_sessions()
      .await
      .map_err(|e| e.to_string());
    if SESSIONS_GEN.load(Ordering::Relaxed) == round {
      SESSIONS.write().publish(res);
    }
  });
}

#[allow(dead_code)]
pub async fn refresh_config_async() {
  let value = engine().lock().await.get_config().clone();
  CONFIG.write().publish(Ok(value));
}

#[allow(dead_code)]
pub fn refresh_config() {
  spawn(refresh_config_async());
}

pub async fn refresh_profiles_async() {
  let value = Profiles::from(engine().lock().await.get_config());
  PROFILES.write().publish(Ok(value));
}

#[allow(dead_code)]
pub fn refresh_profiles() {
  spawn(refresh_profiles_async());
}

pub async fn refresh_context_usage_async() {
  let res = engine().lock().await.context_usage();
  CONTEXT_USAGE.write().publish(res.ok_or("no active session".to_string()));
}

pub fn refresh_context_usage() {
  spawn(refresh_context_usage_async());
}

pub async fn refresh_session_async() {
  let res = engine()
    .lock()
    .await
    .session()
    .cloned()
    .map_err(|e| e.to_string());
  SESSION.write().publish(res);
}

#[allow(dead_code)]
pub fn refresh_session() {
  spawn(refresh_session_async());
}

#[inline]
pub fn session_turn_count() -> Option<usize> {
  SESSION.read().value().map(|session| session.turn_count())
}

/// Number of turns of the active session's story timeline that were
/// compressed away into the rolling summary — the offset between
/// window-relative turn indices and absolute page numbers (0 without an
/// active session).
#[inline]
pub fn session_turn_offset() -> u64 {
  SESSION.read().value().map(|session| session.turn_offset()).unwrap_or(0)
}

/// Fetch the service metadata (`GET /meta` — the default system prompt
/// and its version) and publish it to the META query. Fire-and-forget,
/// best-effort: a failure keeps any previous value (stale) and the Home
/// update check simply waits for the next fetch.
pub fn refresh_meta() {
  spawn(async move {
    let res = api::client().meta().await;
    META.write().publish(res.map_err(|err| err.to_string()));
  });
}

// ── Turn navigation ──────────────────────────────────────────────────────────

/// Load the turn at `index` (relative to the retained history) into the
/// global turn query. Supersedes any in-flight load — only the newest
/// invocation publishes its result.
pub fn load_turn(index: usize) {
  *TURN_INDEX.write() = index as isize;
  let round = TURN_GEN.fetch_add(1, Ordering::Relaxed) + 1;
  spawn(async move {
    let res = engine()
      .lock()
      .await
      .turn(index)
      .ok_or_else(|| EngineError::state(format!("turn {index} not found")))
      .map_err(|e| e.to_string());
    if TURN_GEN.load(Ordering::Relaxed) == round {
      TURN.write().publish(res);
    }
  });
}

/// Show the premise page (virtual page 0, before the first turn).
pub fn load_premise() {
  *TURN_INDEX.write() = PREMISE_PAGE;
}

/// Load the turn at `index`, clamped to the retained history's bounds.
pub fn goto(index: usize) {
  let Some(count) = session_turn_count() else { return };
  if count == 0 {
    return;
  }
  load_turn(index.min(count - 1));
}

/// Load the next/previous page, clamped to the premise page and the
/// retained history's bounds.
pub fn navigate(delta: isize) {
  if STREAM.read().is_some() {
    return;
  }
  let Some(count) = session_turn_count() else { return };
  if count == 0 {
    return;
  }
  let current = *TURN_INDEX.read();
  let target = (current + delta).clamp(PREMISE_PAGE, count as isize - 1);
  if target == PREMISE_PAGE {
    load_premise();
  } else {
    load_turn(target as usize);
  }
}

pub fn jump_to_end() {
  let Some(count) = session_turn_count() else { return };
  if count > 0 {
    goto(count - 1);
  }
}

// ── Commands ─────────────────────────────────────────────────────────────────

/// Create a new session, make it the engine's active session and publish
/// it to the session query. Toasts on failure.
pub async fn create_session(
  title: String,
  exposition: String,
  creative_direction: String,
) -> Result<SessionV2, EngineError> {
  let engine = engine();
  let mut eng = engine.lock().await;
  match eng.create_session(title, exposition, creative_direction).await {
    Ok(session) => {
      eng.set_session(Some(session.clone()));
      *SESSION.write() = Query::Recent(session.clone());
      Ok(session)
    }
    Err(err) => {
      error!("Error creating session: {err}");
      eng.set_session(None);
      *SESSION.write() = Query::Error(err.to_string());
      push_toast(Toast::error("Session creation failed"));
      Err(err)
    }
  }
}

/// Load the session with the given ID as the engine's active session and
/// publish it to the session query, opening its last retained turn. Toasts
/// on failure.
pub async fn play_session(id: String) {
  // Discard the previous session's turn & any in-flight load — a newly
  // entered session opens on its premise page (or last turn, below).
  *STREAM.write() = None;
  *REASONING.write() = String::new();
  load_premise();
  *TURN.write() = Query::Empty;
  *SESSION.write() = Query::Empty;

  let engine = engine();
  let res: Result<SessionV2, EngineError> = async {
    let mut eng = engine.lock().await;
    let session = SessionV2::load(id, &eng.get_base_config().profiles).await?;
    eng.set_session(Some(session.clone()));
    Ok(session)
  }
  .await;

  match res {
    Ok(session) => {
      *SESSION.write() = Query::Recent(session.clone());
      if session.turn_count() > 0 {
        load_turn(session.turn_count() - 1);
      }
    }
    Err(err) => {
      error!("Error loading session: {err}");
      engine.lock().await.set_session(None);
      *SESSION.write() = Query::Error(err.to_string());
      push_toast(Toast::error("Failed to load session"));
    }
  }
}

/// Delete the session with the given ID from disk. If it was the engine's
/// active session, the active session (and its queries) are reset. The
/// story's cloud sync, if any, is deleted as well (best-effort: a network
/// failure can leave an orphaned cloud copy, never a lost story). Toasts
/// on failure.
pub async fn delete_session(id: String) -> Result<(), EngineError> {
  let engine = engine();
  let res: Result<(), EngineError> = async {
    let mut eng = engine.lock().await;
    SessionV2::delete(&id).await?;
    if eng.session().is_ok_and(|session| session.id == id) {
      eng.set_session(None);
      *SESSION.write() = Query::Empty;
      *TURN.write() = Query::Empty;
      load_premise();
      *STREAM.write() = None;
    }
    Ok(())
  }
  .await;

  if let Err(ref err) = res {
    error!("Failed to delete session: {err}");
    push_toast(Toast::error("Failed to delete session"));
  } else {
    // The story is gone locally — free its cloud slot, if it had one.
    let slot = SAVES.read().value().and_then(|saves| saves.slot_of(&id));
    if let Some(slot) = slot
      && let Err(err) = api::client().delete_save(slot).await
    {
      warn!("Failed to delete the cloud sync of {id} in slot {slot}: {err}");
      push_toast(Toast::warn(
        "The story was deleted, but its cloud sync could not be removed",
      ));
    }
    refresh_sessions();
    refresh_saves();
  }
  res
}

/// Serialize the story `id` to a pretty JSON string — the same format the
/// session files persist — for exporting it to a file.
pub async fn export_session_string(id: String) -> Result<String, EngineError> {
  SessionV2::load_metadata(&id).await?.export_json()
}

/// Parse a story from an exported JSON string and persist it as a new
/// local story (a colliding story ID gets a fresh one — imports never
/// overwrite). Refreshes the sessions query; toasts on the outcome.
pub async fn import_session(json: String) -> Result<SessionV2, EngineError> {
  match SessionV2::import_json(&json).await {
    Ok(session) => {
      push_toast(Toast::success(format!("Imported \"{}\"", session.title)));
      refresh_sessions();
      Ok(session)
    }
    Err(err) => {
      error!("Failed to import the story: {err}");
      push_toast(Toast::error(format!("Failed to import the story: {err}")));
      Err(err)
    }
  }
}

/// Create a new, empty profile, make it the active one and persist the
/// config. Refreshes the profiles & session queries on success; toasts on
/// failure.
pub async fn create_profile_async() -> Result<ProfileV1, EngineError> {
  let res = engine().lock().await.create_profile().await;
  if let Err(ref err) = res {
    error!("Failed to create profile: {err}");
    push_toast(Toast::error("Failed to create profile"));
  }
  if res.is_ok() {
    refresh_profiles_async().await;
    refresh_session_async().await;
  }
  res
}

/// Persist edits to an existing profile. Refreshes the profiles (and, for
/// the active profile, session) queries on success; toasts on failure.
pub async fn update_profile_async(profile: ProfileV1) -> Result<(), EngineError> {
  let res = engine().lock().await.update_profile(profile).await;
  if let Err(ref err) = res {
    error!("Failed to save profile: {err}");
    push_toast(Toast::error("Failed to save profile"));
  } else {
    refresh_profiles_async().await;
    refresh_session_async().await;
  }
  res
}

/// Switch the active profile, persist it, and refresh both the profiles
/// and session queries (the active session runs with the new profile).
pub async fn switch_profile(id: String) {
  let engine = engine();
  let res: Result<(), EngineError> = async {
    let mut eng = engine.lock().await;
    eng.set_active_profile(Some(id));
    eng.save().await?;
    Ok(())
  }
  .await;

  if let Err(err) = res {
    error!("Failed to persist active profile: {err}");
    push_toast(Toast::error("Failed to save active profile"));
  }

  refresh_profiles_async().await;
  refresh_session_async().await;
}

/// Persist the config to disk, sync it with the engine, and publish it to
/// the config & profiles queries.
pub async fn save_config(config: GuiConfig) -> Result<(), GuiError> {
  config.save().await?;
  engine().lock().await.set_config(config.clone());
  *CONFIG.write() = Query::Recent(config.clone());
  *PROFILES.write() = Query::Recent(Profiles::from(&config));
  Ok(())
}

/// Read the active session's raw state for a gameplay module, for sidebar
/// rendering.
pub async fn module_state_async(modid: String) -> Result<serde_json::Value, EngineError> {
  engine().lock().await.module_state(&modid).await
}

/// Apply a manual gamestate edit from the sidebar: `keypath` is a full
/// [EditPath] (first segment = module ID) and `value` the string override —
/// an empty string removes the field. The edit applies to the live gamestate
/// and is recorded on the last turn so replay reproduces it. Toasts on
/// failure.
pub async fn edit_module_state_async(
  keypath: EditPath,
  value: String,
) -> Result<(), EngineError> {
  let res = engine().lock().await.edit_module_state(keypath, value).await;
  if let Err(ref err) = res {
    error!("Failed to save module state: {err}");
    push_toast(Toast::error("Failed to save module changes"));
  }
  if res.is_ok() {
    push_active_if_synced();
  }
  res
}

/// Build the effective system prompt (persona, premise, module contexts,
/// player profile) for the active session, for display in the sidebar.
pub async fn effective_prompt_async() -> Result<String, EngineError> {
  engine().lock().await.effective_prompt().await
}

/// Persist an edit to the last turn's user prompt (inline editing, saved
/// on blur). Refreshes the session & current turn queries on success.
pub async fn set_last_prompt_async(content: String) {
  let res = engine().lock().await.set_last_prompt(content).await;
  match res {
    Ok(()) => {
      push_active_if_synced();
      refresh_session_async().await;
      // Read the index into a local first — the read guard must be dropped
      // before load_turn writes the global signal again. Prompt editing
      // only happens on turn pages, never on the premise page.
      let turn_index = *TURN_INDEX.read();
      if turn_index >= 0 {
        load_turn(turn_index as usize);
      }
    }
    Err(err) => {
      error!("Failed to save prompt: {err}");
      push_toast(Toast::error(format!("Failed to save prompt: {err}")));
    }
  }
}

/// Persist edits to a story's premise & creative direction. Refreshes the
/// sessions (and, for the engine's active session, the session) queries and
/// auto-pushes the story's cloud sync; toasts on failure.
pub async fn set_story_meta_async(
  id: String,
  exposition: String,
  creative_direction: String,
) -> Result<(), EngineError> {
  let res = engine()
    .lock()
    .await
    .set_story_meta(&id, exposition, creative_direction)
    .await;
  if let Err(ref err) = res {
    error!("Failed to save story meta: {err}");
    push_toast(Toast::error("Failed to save story details"));
  }
  if res.is_ok() {
    refresh_sessions();
    refresh_session_async().await;
    push_story_if_synced(id);
  }
  res
}

/// Regenerate the last turn's agent response: the engine forks back past
/// it (or drops the entire history for the very first turn) and re-runs
/// the same user prompt, streaming into the global stream state just like
/// a regular prompt.
pub fn regenerate() {
  if STREAM.read().is_some() {
    return;
  }
  let Some(count) = session_turn_count() else { return };
  if count == 0 {
    return;
  }
  *REASONING.write() = String::new();

  // Show the re-run prompt in the stream card while regenerating.
  let prompt_text = SESSION
    .read()
    .value()
    .and_then(|session| session.turns.last())
    .and_then(|turn| turn.prompt.clone())
    .unwrap_or_default();
  *STREAM.write() = Some(crate::state::StreamState {
    prompt: prompt_text,
    ..Default::default()
  });

  spawn(async move {
    let engine = engine();
    let (tx, rx) = tokio::sync::mpsc::channel::<AgentMessageChunk>(100);

    // Drain chunks as they arrive; the sender is dropped when the worker
    // finishes, closing this loop.
    spawn(drain_chunks(rx));

    let res: Result<(), EngineError> = async {
      let mut eng = engine.lock().await;
      eng.regenerate(tx).await
    }
    .await;

    *STREAM.write() = None;
    match res {
      Ok(()) => push_active_if_synced(),
      Err(err) => {
        error!("Regenerate failed: {err}");
        push_toast(Toast::error(format!("Regenerate failed: {err}")));
      }
    }

    refresh_session_async().await;
    jump_to_end();
  });
}

/// Drain a generation's chunk stream: absorb everything into the global
/// stream state and mirror reasoning into the global reasoning buffer (it
/// outlives the stream for the sidebar's Reasoning section).
async fn drain_chunks(mut rx: tokio::sync::mpsc::Receiver<AgentMessageChunk>) {
  while let Some(chunk) = rx.recv().await {
    if let AgentMessageChunk::Reasoning { text } = &chunk {
      REASONING.write().push_str(text);
    }
    if let Some(stream) = STREAM.write().as_mut() {
      stream.absorb(chunk);
    }
  }
}

/// Fork at `from_turn` (if any) and submit `content` as a user prompt to
/// the active session, streaming agent chunks into the global stream
/// state. On completion the stream is cleared, the session query refreshed
/// and the current turn reloaded — a fork may have truncated turns, and
/// the current turn gained the fresh response either way.
pub fn prompt(content: String, from_turn: Option<usize>) {
  *REASONING.write() = String::new();
  *STREAM.write() = Some(crate::state::StreamState {
    prompt: content.clone(),
    ..Default::default()
  });

    spawn(async move {
      let engine = engine();
      let (tx, rx) = tokio::sync::mpsc::channel::<AgentMessageChunk>(100);

      // Drain chunks as they arrive; the sender is dropped when the worker
      // finishes, closing this loop.
      spawn(drain_chunks(rx));

      let res: Result<(), EngineError> = async {
        let mut eng = engine.lock().await;
        if let Some(turn) = from_turn {
          eng.fork(turn).await?;
        }
        eng.prompt(content, tx).await
      }
      .await;

      *STREAM.write() = None;
      match res {
        Ok(()) => push_active_if_synced(),
        Err(err) => {
          error!("Prompt failed: {err}");
          push_toast(Toast::error(format!("Prompt failed: {err}")));
        }
      }

      refresh_session_async().await;
      jump_to_end();
    });
}

/// Submit `content` as a fresh first prompt from the premise page: the
/// retained history is dropped (the gamestate is restored to the session
/// snapshot) and the DM starts the story anew. Streams like a regular
/// prompt.
pub fn start_over(content: String) {
  if STREAM.read().is_some() {
    return;
  }
  *REASONING.write() = String::new();
  *STREAM.write() = Some(crate::state::StreamState {
    prompt: content.clone(),
    ..Default::default()
  });

  spawn(async move {
    let engine = engine();
    let (tx, rx) = tokio::sync::mpsc::channel::<AgentMessageChunk>(100);

    // Drain chunks as they arrive; the sender is dropped when the worker
    // finishes, closing this loop.
    spawn(drain_chunks(rx));

    let res: Result<(), EngineError> = async {
      let mut eng = engine.lock().await;
      eng.reset_history().await?;
      eng.prompt(content, tx).await
    }
    .await;

    *STREAM.write() = None;
    match res {
      Ok(()) => push_active_if_synced(),
      Err(err) => {
        error!("Start over failed: {err}");
        push_toast(Toast::error(format!("Failed to restart the story: {err}")));
      }
    }

    refresh_session_async().await;
    load_turn(0);
  });
}

// ── Cloud sync ───────────────────────────────────────────────────────────────

/// Fetch the account's cloud saves (slot → story metadata, decrypted
/// locally) and auto-sync: stories absent on this device — or whose cloud
/// copy is younger than the local one — are materialized, and the sessions
/// query is refreshed so they show up on Home. While a generation streams,
/// the engine owns the active session's local state, so its cloud copy is
/// skipped; once idle, it is pulled like any other story's (last-write-wins
/// decides) and the in-memory session reloads from the restored file.
/// No-op while signed out; only the newest invocation publishes its result.
pub fn refresh_saves() {
  if AUTH.read().user.is_none() {
    *SAVES.write() = Query::Empty;
    return;
  }
  let round = SAVES_GEN.fetch_add(1, Ordering::Relaxed) + 1;
  let active = STREAM.read().as_ref()
    .and_then(|_| SESSION.read().value().map(|session| session.id.clone()));
  spawn(async move {
    let res = sync::fetch_cloud_saves(active).await;
    if SAVES_GEN.load(Ordering::Relaxed) != round {
      return;
    }
    if let Ok(saves) = &res
      && !saves.pulled.is_empty()
    {
      refresh_sessions();
      reload_pulled_active_session(&saves.pulled).await;
    }
    SAVES.write().publish(res.map_err(|err| err.to_string()));
  });
}

/// If the fetch pulled the engine's active session's cloud copy, the
/// in-memory session is stale — reload it from disk so memory matches the
/// restored file. Skipped while a generation streams: the engine owns the
/// state then, and its next save re-wins the last-write-wins comparison.
async fn reload_pulled_active_session(pulled: &[String]) {
  if STREAM.read().is_some() {
    return;
  }
  let Some(id) = engine()
    .lock()
    .await
    .session()
    .ok()
    .map(|session| session.id.clone())
  else {
    return;
  };
  if pulled.contains(&id) {
    play_session(id).await;
  }
}

/// Encrypt the story `id` and write it into `slot`. If the story was
/// previously synced to a different slot, that slot is freed (move
/// semantics). Toasts on the outcome; refreshes the saves query.
pub async fn upload_save(id: String, slot: u8) {
  let res: Result<Vec<u8>, GuiError> = async {
    let key = sync::current_key()?;
    let session = SessionV2::load_metadata(&id).await?;
    sync::encrypt_session(&session, &key)
  }
  .await;

  match res {
    Ok(blob) => match api::client().write_save(slot, blob).await {
      Ok(_) => {
        // Move semantics: free the story's previous slot, if any.
        let previous = SAVES.read().value().and_then(|saves| saves.slot_of(&id));
        if let Some(previous) = previous.filter(|previous| *previous != slot)
          && let Err(err) = api::client().delete_save(previous).await
        {
          warn!("Failed to free the old sync slot {previous}: {err}");
          push_toast(Toast::warn(format!(
            "The story is synced, but its old slot {previous} could not be freed"
          )));
        }
        push_toast(Toast::success("Story synced"));
        refresh_saves();
      }
      Err(err) => {
        error!("Failed to upload the sync: {err}");
        push_toast(Toast::error(format!("Failed to sync the story: {err}")));
      }
    },
    Err(err) => {
      error!("Failed to prepare the sync: {err}");
      push_toast(Toast::error(err.to_string()));
    }
  }
}

/// Delete the cloud sync in `slot`. Toasts on the outcome; refreshes the
/// saves query.
pub async fn delete_remote_save(slot: u8) {
  if let Err(err) = api::client().delete_save(slot).await {
    error!("Failed to delete the cloud sync in slot {slot}: {err}");
    push_toast(Toast::error(format!("Failed to delete the cloud sync: {err}")));
  } else {
    push_toast(Toast::success("Cloud sync deleted"));
  }
  refresh_saves();
}

/// Remove the cloud sync of the story `id`, if it has one. Toasts.
pub async fn unsync_story(id: String) {
  let slot = SAVES.read().value().and_then(|saves| saves.slot_of(&id));
  match slot {
    Some(slot) => delete_remote_save(slot).await,
    None => push_toast(Toast::info("This story has no cloud sync")),
  }
}

/// Fire-and-forget auto-push of the story `id` to its assigned cloud sync
/// slot, if any. Called after local mutations of a synced story (completed
/// turns, sidebar & prompt edits): the session is re-read from disk at push
/// time, so the upload always carries the newest local state — which, with
/// `updated_at` bumped by the mutation, is always the youngest copy under
/// the one-active-device assumption. Silent on success; failures are logged
/// always and toasted once per story until a later push succeeds. No-op
/// when the saves list hasn't resolved yet or the story has no slot.
pub fn push_story_if_synced(id: String) {
  let Some(slot) = SAVES.read().value().and_then(|saves| saves.slot_of(&id)) else { return };
  spawn(async move {
    // Serialize pushes: overlapping completions must not write the slot
    // out of order — each push reads the session after acquiring the lock.
    let _guard = PUSH_LOCK.lock().await;
    let res: Result<(), GuiError> = async {
      let key = sync::current_key()?;
      let session = SessionV2::load_metadata(&id).await?;
      let blob = sync::encrypt_session(&session, &key)?;
      api::client().write_save(slot, blob).await?;
      Ok(())
    }
    .await;

    match res {
      Ok(()) => {
        PUSH_FAILURES.lock().unwrap().remove(&id);
      }
      Err(err) => {
        error!("Failed to auto-push the story {id} to slot {slot}: {err}");
        if PUSH_FAILURES.lock().unwrap().insert(id) {
          push_toast(Toast::error(format!("Cloud sync failed: {err}")));
        }
      }
    }
  });
}

/// Auto-push the engine's active session after a successful local mutation
/// (turn completion or edit). Fire-and-forget.
fn push_active_if_synced() {
  spawn(async move {
    let id = engine()
      .lock()
      .await
      .session()
      .ok()
      .map(|session| session.id.clone());
    if let Some(id) = id {
      push_story_if_synced(id);
    }
  });
}

/// Pull the cloud copy of the story `id` over the local one. The local
/// copy is overridden only when the cloud version is younger; a missing
/// local copy is always restored. Refreshes the sessions & saves queries
/// and reloads the story when it is the active one.
pub async fn restore_save(id: String) {
  let slot = SAVES.read().value().and_then(|saves| saves.slot_of(&id));
  let Some(slot) = slot else {
    push_toast(Toast::error("This story has no cloud sync"));
    return;
  };

  let engine = engine();
  let res: Result<SessionV2, GuiError> = async {
    let key = sync::current_key()?;
    let blob = api::client().save_blob(slot).await?;
    sync::decrypt_session(&blob, &key)
  }
  .await;

  match res {
    Ok(cloud) => {
      // Compare against the story's file on disk — the sessions query may
      // lag behind actual local progress (it is not refreshed after turns).
      let local_newer = match SessionV2::load_metadata(&id).await {
        Ok(local) => local.updated_at >= cloud.updated_at,
        // An unreadable local file is exactly what the restore self-heals.
        Err(_) => false,
      };
      if local_newer {
        push_toast(Toast::info("The cloud copy is not newer than the local story"));
        return;
      }
      let title = cloud.title.clone();
      match cloud.save().await {
        Ok(()) => {
          push_toast(Toast::success(format!("Restored \"{title}\" from the cloud")));
          // A stale in-memory copy of the restored story must reload.
          if engine
            .lock()
            .await
            .session()
            .is_ok_and(|session| session.id == id)
          {
            play_session(id).await;
          }
          refresh_sessions();
        }
        Err(err) => {
          error!("Failed to persist the restored story: {err}");
          push_toast(Toast::error(format!("Failed to restore the story: {err}")));
        }
      }
    }
    Err(err) => {
      error!("Failed to restore from the cloud: {err}");
      push_toast(Toast::error(err.to_string()));
    }
  }
}

// ── Settings sync ────────────────────────────────────────────────────────────

/// Encrypt the current config (settings incl. character profiles) into the
/// uploadable settings blob. Requires the sync key — signed-in accounts
/// only.
async fn encrypt_current_settings() -> Result<Vec<u8>, GuiError> {
  let key = sync::current_key()?;
  let config = CONFIG
    .read()
    .value()
    .cloned()
    .ok_or_else(|| GuiError::Config("no config is loaded".to_string()))?;
  sync::encrypt_settings(&config, &key)
}

/// Upload the current config (settings incl. character profiles) to the
/// account's cloud settings blob, replacing whatever is stored. Toasts on
/// the outcome.
pub async fn push_settings() {
  match encrypt_current_settings().await {
    Ok(blob) => match api::client().write_settings(blob).await {
      Ok(_) => push_toast(Toast::success("Settings synced to the cloud")),
      Err(err) => {
        error!("Failed to upload the settings: {err}");
        push_toast(Toast::error(format!("Failed to sync the settings: {err}")));
      }
    },
    Err(err) => {
      error!("Failed to prepare the settings sync: {err}");
      push_toast(Toast::error(err.to_string()));
    }
  }
}

/// Restore the config (settings incl. character profiles) from the
/// account's cloud settings blob and persist it locally — an info toast
/// while the account has no cloud settings yet. Toasts on the outcome.
pub async fn pull_settings() {
  let res: Result<Option<GuiConfig>, GuiError> = async {
    let key = sync::current_key()?;
    let Some(blob) = api::client().settings_blob().await? else {
      return Ok(None);
    };
    Ok(Some(sync::decrypt_settings(&blob, &key)?))
  }
  .await;

  match res {
    Ok(Some(config)) => match save_config(config).await {
      Ok(()) => push_toast(Toast::success("Settings restored from the cloud")),
      Err(err) => {
        error!("Failed to persist the restored settings: {err}");
        push_toast(Toast::error(format!("Failed to restore the settings: {err}")));
      }
    },
    Ok(None) => push_toast(Toast::info("The account has no cloud settings yet")),
    Err(err) => {
      error!("Failed to restore the settings: {err}");
      push_toast(Toast::error(err.to_string()));
    }
  }
}

/// Best-effort settings push for onboarding: uploads the freshly saved
/// config as the account's first cloud settings blob when signed in; a
/// silent no-op otherwise (the sync key exists only for signed-in
/// accounts).
pub async fn push_initial_settings() {
  if AUTH.read().user.is_none() {
    return;
  }
  match encrypt_current_settings().await {
    Ok(blob) => {
      if let Err(err) = api::client().write_settings(blob).await {
        warn!("Failed to push the initial settings: {err}");
      }
    }
    Err(err) => warn!("Failed to prepare the initial settings push: {err}"),
  }
}
