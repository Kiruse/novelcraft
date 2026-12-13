use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::de::DeserializeOwned;
use serde::{Serialize};
use serde_json::{Map as JsonMap, Value as JsonValue, json};
use tokio::sync::RwLock;

use crate::error::EngineError;
use crate::game::module::GameplayModule;
use crate::game::profile::ProfileV1;
use crate::game::turns::TurnV2;
use crate::util::CowExt;
use crate::util::keypath::{KeypathProvider, KeypathTraversal, OwnedKeypathPart};

/// Gamestate snapshot: module ID => module state as a JSON object.
pub type Snapshot = JsonMap<String, JsonValue>;

/// GameState is effectively a handle to the shared game state.
/// Every module has its own [RwLock]ed state, and it is the
/// engine's responsibility to order module's tool calls by
/// dependencies on other modules.
///
/// The GameState itself can be safely cloned. However, the
/// module registry is not intended to be updated, meaning it
/// is not possible to add or remove modules without creating
/// a new handle.
#[derive(Debug, Clone, Default)]
pub struct GameState {
  storage: Arc<HashMap<String, ModuleState>>,
  pub profile: Option<Arc<ProfileV1>>,
}

impl GameState {
  /// Build a game state from the given snapshot. Module IDs missing from the
  /// snapshot are seeded with empty state so that modules can always write
  /// their keys.
  pub fn new(
    snapshot: Snapshot,
    module_ids: impl IntoIterator<Item = String>,
    profile: Option<Arc<ProfileV1>>,
  ) -> Result<Self, EngineError> {
    let mut snapshot = snapshot;
    for id in module_ids {
      snapshot.entry(id).or_insert_with(|| json!({}));
    }
    Ok(Self {
      storage: Self::build_storage(snapshot)?,
      profile,
    })
  }

  #[inline(always)]
  pub fn set_profile(&mut self, profile: Option<Arc<ProfileV1>>) {
    self.profile = profile;
  }

  /// Get a readonly [ModuleState] of the ID'ed module.
  pub fn get(&self, module: Cow<str>) -> Option<&ModuleState> {
    self.storage.get(module.as_ref())
  }

  /// Mark named module dirty. Errors if no such module exists.
  pub fn mark_dirty(&self, module: Cow<str>) -> Result<(), EngineError> {
    let Some(module) = self.storage.get(module.as_ref()) else {
      return Err(EngineError::module_not_found(module.as_ref()));
    };
    module.dirty.store(true, Ordering::Release);
    Ok(())
  }

  /// Mark named module clean & return whether it *was* dirty. Errors if no
  /// such module exists.
  pub(crate) fn mark_clean(&self, module: Cow<str>) -> Result<bool, EngineError> {
    let Some(module) = self.get(module.borrowed()) else {
      return Err(EngineError::module_not_found(module.as_ref()));
    };
    Ok(module.dirty.swap(false, Ordering::AcqRel))
  }

  /// Replay the tool calls that happened during the given turns and
  /// mutate the GameState.
  ///
  /// Tool calls whose *recorded* response is an error are skipped: they had
  /// no state effect when they originally ran (the agent retried with a
  /// corrected call), and re-dispatching them could double-apply an action
  /// if validation semantics have changed since. Calls that succeeded
  /// originally are re-dispatched; if a re-dispatch errors anyway (state
  /// drift), the mismatch is logged and replay continues — an error here
  /// must never block loading the session.
  ///
  /// After each turn's tool traffic, that turn's manual edits
  /// ([TurnV2::edits]) are applied — the player made them against the state
  /// as it stood at that page.
  pub async fn replay(&self, modules: &HashMap<String, GameplayModule>, turns: &[TurnV2]) -> Result<(), EngineError> {
    for turn in turns {
      for res in &turn.responses {
        let responses: HashMap<&str, &String> =
          res.tool_responses.iter().map(|(id, resp)| (id.as_str(), resp)).collect();

        for tc in &res.tool_calls {
          if responses.get(tc.id.as_str()).is_some_and(|resp| resp.starts_with("Error:")) {
            log::warn!("replay: skipping error'ed tool call {}", tc.name);
            continue;
          }

          if tc.name.find("::").is_none() && tc.name.find("--").is_none() {
            return Err(EngineError::input(format!("invalid tool name {}", tc.name)));
          }

          // Sessions recorded before the kiruklaw namespace change used
          // `<module>::<tool>`; the current loop records `<module>--<tool>`.
          let (module_name, tool_name) = tc
            .name
            .split_once("--")
            .or_else(|| tc.name.split_once("::"))
            .ok_or_else(|| EngineError::input(format!("invalid tool name {}", tc.name)))?;

          let module = modules.get(module_name).ok_or_else(|| {
            EngineError::input(format!("unknown module {module_name} in recorded tool call {}", tc.name))
          })?;
          let ctx = self.view(module_name.to_string());
          let response = module.handle(ctx, tool_name, tc.arguments.clone()).await;
          if response.starts_with("Error:") {
            log::warn!("replay: re-dispatch of originally successful call {} errored: {response}", tc.name);
          }
        }
      }

      for (keypath, value) in &turn.edits {
        let Some((first, path)) = keypath.split_first() else {
          log::warn!("replay: skipping empty edit keypath");
          continue;
        };
        let OwnedKeypathPart::Field(module_name) = first else {
          log::warn!("replay: skipping edit keypath not starting with a module ID: {keypath}");
          continue;
        };
        if !modules.contains_key(module_name) {
          log::warn!("replay: skipping manual edit for unknown module {module_name}");
          continue;
        }
        let ctx = self.view(module_name.clone());
        if let Err(err) = ctx.apply_edit(path, value).await {
          log::warn!("replay: failed to apply manual edit {keypath:?}: {err}");
        }
      }
    }
    Ok(())
  }

  pub(crate) async fn snapshot(&self) -> Snapshot {
    let mut res: Snapshot = Default::default();
    for (module_id, module_state) in &*self.storage {
      let guard = module_state.storage.read().await;
      res.insert(module_id.clone(), JsonValue::Object(guard.clone()));
    }
    res
  }

  #[inline(always)]
  pub(crate) fn view(&self, module: String) -> GameStateView {
    GameStateView { gamestate: self.clone(), module }
  }

  fn build_storage(map: Snapshot) -> Result<Arc<HashMap<String, ModuleState>>, EngineError> {
    let mut res: HashMap<String, ModuleState> = Default::default();
    for (key, value) in map {
      let value: JsonMap<String, JsonValue> = serde_json::from_value(value)?;
      res.insert(key, ModuleState::new(value));
    }
    Ok(Arc::new(res))
  }
}

#[derive(Debug)]
pub struct ModuleState {
  storage: Arc<RwLock<JsonMap<String, JsonValue>>>,
  dirty: AtomicBool,
}

impl ModuleState {
  pub fn new(storage: JsonMap<String, JsonValue>) -> Self {
    Self {
      storage: Arc::new(RwLock::new(storage)),
      dirty: AtomicBool::new(true),
    }
  }

  /// Get a value from the given keypath and parse it into a `serde`
  /// deserializable type. `None` when the keypath does not resolve (missing
  /// keys are a normal, expected outcome — e.g. unset optional fields).
  pub async fn get<D: DeserializeOwned>(&self, provider: impl KeypathProvider) -> Option<Result<D, serde_json::Error>> {
    let guard = self.storage.read().await;
    guard.get_deep(provider.keypath()).ok().map(|value| serde_json::from_value(value.clone()))
  }

  /// Get the entire module state object parsed into a `serde` deserializable type.
  pub async fn get_all<D: DeserializeOwned>(&self) -> Result<D, serde_json::Error> {
    let guard = self.storage.read().await;
    serde_json::from_value(JsonValue::Object(guard.clone()))
  }

  /// Replace the entire module state object and mark the module dirty.
  pub async fn replace(&self, storage: JsonMap<String, JsonValue>) {
    *self.storage.write().await = storage;
    self.dirty.store(true, Ordering::Release);
  }

  /// Remove the value at the given keypath. Missing keys are ignored.
  /// Marks the module dirty so its agent-facing context re-renders on the
  /// next prompt.
  pub async fn remove(&self, provider: impl KeypathProvider) -> Result<(), EngineError> {
    let mut guard = self.storage.write().await;
    let _ = guard.remove_deep(provider.keypath())?;
    drop(guard);
    self.dirty.store(true, Ordering::Release);
    Ok(())
  }

  /// Set a value at the given keypath. Missing keys along the path are
  /// auto-created as `null` and take the container shape the next segment
  /// demands; out-of-bounds array indices grow the array with `null`s.
  /// Marks the module dirty so its agent-facing context re-renders on the
  /// next prompt. Only the module itself is allowed to set the value,
  /// exposed through the [GameStateView] struct.
  async fn set<T: Serialize + ?Sized>(&self, provider: impl KeypathProvider, value: &T) -> Result<(), EngineError> {
    let value = serde_json::to_value(value)?;
    let mut guard = self.storage.write().await;
    let _ = guard.set_deep(provider.keypath(), value)?;
    drop(guard);
    self.dirty.store(true, Ordering::Release);
    Ok(())
  }
}

impl Default for ModuleState {
  fn default() -> Self {
    Self {
      storage: Default::default(),
      dirty: AtomicBool::new(true),
    }
  }
}

#[derive(Debug, Clone)]
pub struct GameStateView {
  gamestate: GameState,
  module: String,
}

impl GameStateView {
  /// Get & deserialize a value from the given gameplay module at the given
  /// keypath. `None` when the keypath does not resolve.
  pub async fn get<D: DeserializeOwned>(
    &self,
    module: Cow<'_, str>,
    provider: impl KeypathProvider,
  ) -> Option<Result<D, serde_json::Error>> {
    let module = self.gamestate.get(module)?;
    module.get(provider).await
  }

  /// Get this module's entire state parsed into a `serde` deserializable type.
  pub async fn get_all<D: DeserializeOwned>(&self) -> Result<D, EngineError> {
    let Some(module) = self.gamestate.get(self.module.as_str().into()) else {
      return Err(EngineError::not_found(format!("Module {} not found", self.module)));
    };
    module.get_all().await.map_err(|err| EngineError::parse(err.to_string()))
  }

  /// Serialize & set a value for the current gameplay module at the given keypath.
  pub async fn set<T: Serialize + ?Sized>(
    &self,
    provider: impl KeypathProvider,
    value: &T,
  ) -> Result<(), EngineError> {
    let Some(module) = self.gamestate.get(self.module.as_str().into()) else {
      return Err(EngineError::not_found(format!("Module {} not found", self.module)));
    };
    module.set(provider, value).await
  }

  /// Remove the value at the given keypath within this module's state.
  pub async fn remove(&self, provider: impl KeypathProvider) -> Result<(), EngineError> {
    let Some(module) = self.gamestate.get(self.module.as_str().into()) else {
      return Err(EngineError::not_found(format!("Module {} not found", self.module)));
    };
    module.remove(provider).await
  }

  /// Apply a manual state edit at the given module-relative keypath: set
  /// the string `value`, or remove the field when `value` is empty. Decimal
  /// segments index into arrays. Used for manual edits recorded on
  /// [TurnV2::edits] and re-applied by [GameState::replay].
  pub(crate) async fn apply_edit(&self, provider: impl KeypathProvider, value: &str) -> Result<(), EngineError> {
    if value.trim().is_empty() {
      self.remove(provider).await
    } else {
      self.set(provider, value).await
    }
  }

  #[inline(always)]
  pub fn profile(&self) -> Option<Arc<ProfileV1>> {
    self.gamestate.profile.clone()
  }
}

impl std::ops::Deref for GameStateView {
  type Target = GameState;
  fn deref(&self) -> &Self::Target {
    &self.gamestate
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::game::module::GameplayModule;
  use crate::game::turns::{AgentResponse, TurnV2};
  use crate::util::keypath::EditPath;

  fn modules() -> HashMap<String, GameplayModule> {
    GameplayModule::default_set().into_iter().collect()
  }

  fn call(id: &str, name: &str, arguments: &str) -> kiruklaw_agent_loop::ToolCall {
    kiruklaw_agent_loop::ToolCall {
      id: id.to_string(),
      name: name.to_string(),
      arguments: arguments.to_string(),
    }
  }

  fn turn(calls: Vec<kiruklaw_agent_loop::ToolCall>, responses: Vec<(String, String)>) -> TurnV2 {
    TurnV2 {
      prompt: Some("go".to_string()),
      responses: vec![AgentResponse {
        tool_calls: calls,
        tool_responses: responses,
        ..Default::default()
      }],
      ..Default::default()
    }
  }

  async fn timeline(state: &GameState) -> Option<String> {
    state.view("story".to_string())
      .get::<String>("story".into(), EditPath::from_legacy(vec!["tasks"]))
      .await
      .transpose()
      .unwrap()
  }

  #[tokio::test]
  async fn replay_applies_successful_calls() {
    let state = GameState::new(Default::default(), vec!["story".to_string()], None).unwrap();
    let turn = turn(
      vec![call("t1", "story::manage_timeline", r#"{"contents":"[ ] find a map"}"#)],
      vec![("t1".to_string(), "ok".to_string())],
    );

    state.replay(&modules(), &[turn]).await.unwrap();

    assert!(timeline(&state).await.unwrap().contains("find a map"));
  }

  #[tokio::test]
  async fn replay_skips_errored_calls() {
    // The call would SUCCEED under the current (permissive) timeline parser —
    // but its recorded response is an error, so it had no effect originally
    // and must not be resurrected.
    let state = GameState::new(Default::default(), vec!["story".to_string()], None).unwrap();
    let turn = turn(
      vec![call("t1", "story::manage_timeline", r#"{"contents":"- find a map"}"#)],
      vec![("t1".to_string(), "Error: invalid todo item".to_string())],
    );

    state.replay(&modules(), &[turn]).await.unwrap();

    assert!(timeline(&state).await.is_none());
  }

  #[tokio::test]
  async fn replay_tolerates_redispatch_errors() {
    // Originally succeeded, but the re-dispatch now errors (state drift) —
    // replay must log and continue, never block loading.
    let state = GameState::new(Default::default(), vec!["story".to_string()], None).unwrap();
    let turn = turn(
      vec![
        call("t1", "story::manage_timeline", r#"{"contents":"[ ] find a map"}"#),
        call("t2", "story::manage_timeline", r#"{"contents":"[x] find a map"}"#),
        call("t3", "story::manage_timeline", r#"{"contents":"[ ] find a map"}"#),
      ],
      vec![
        ("t1".to_string(), "ok".to_string()),
        ("t2".to_string(), "ok".to_string()),
        // re-checking an already checked item is illegal; recorded as success
        // anyway (drift) — replay must not fail the load over it.
        ("t3".to_string(), "ok".to_string()),
      ],
    );

    state.replay(&modules(), &[turn]).await.unwrap();
  }

  #[tokio::test]
  async fn replay_applies_manual_edits() {
    let state = GameState::new(
      Default::default(),
      vec!["story".to_string(), "npcs".to_string()],
      None,
    ).unwrap();
    let mut turn = turn(
      vec![call("t1", "story::manage_timeline", r#"{"contents":"[ ] find a map"}"#)],
      vec![("t1".to_string(), "ok".to_string())],
    );
    turn.edits = vec![
      (EditPath::from_legacy(vec!["story", "tasks"]), "- [x] find a map".to_string()),
      (EditPath::from_legacy(vec!["npcs", "Mira", "mood"]), "curious".to_string()),
    ];

    state.replay(&modules(), &[turn]).await.unwrap();

    // Edits apply AFTER the turn's tool calls.
    assert_eq!(timeline(&state).await.unwrap(), "- [x] find a map");
    let mood = state.view("npcs".to_string())
      .get::<String>("npcs".into(), EditPath::from_legacy(vec!["Mira", "mood"]))
      .await
      .transpose()
      .unwrap();
    assert_eq!(mood.as_deref(), Some("curious"));
  }

  #[tokio::test]
  async fn apply_edit_sets_removes_and_indexes_arrays() {
    let state = GameState::new(
      Default::default(),
      vec!["story".to_string(), "npcs".to_string()],
      None,
    ).unwrap();
    let view = state.view("story".to_string());

    view.apply_edit(EditPath::from_legacy(vec!["timeline"]), "first").await.unwrap();
    view.apply_edit(
      EditPath::from_legacy(vec!["chapters", "0", "title"]),
      "The Road",
    ).await.unwrap();
    // Empty value removes the field.
    view.apply_edit(EditPath::from_legacy(vec!["timeline"]), "").await.unwrap();

    let map: JsonMap<String, JsonValue> = state.get("story".into())
      .unwrap()
      .get_all()
      .await
      .unwrap();
    assert!(map.get("timeline").is_none());
    assert_eq!(map["chapters"][0]["title"], "The Road");
  }

  #[tokio::test]
  async fn replay_tolerates_bad_edits() {
    let state = GameState::new(Default::default(), vec!["story".to_string()], None).unwrap();
    let mut turn = turn(vec![], vec![]);
    turn.edits = vec![
      // Unknown module — skipped with a warning, not fatal.
      (EditPath::from_legacy(vec!["ghost", "key"]), "x".to_string()),
      // Valid edit still applies.
      (EditPath::from_legacy(vec!["story", "tasks"]), "- [ ] done".to_string()),
    ];

    state.replay(&modules(), &[turn]).await.unwrap();
    assert_eq!(timeline(&state).await.unwrap(), "- [ ] done");
  }

  #[tokio::test]
  async fn set_and_remove_mark_module_dirty() {
    let state = GameState::new(Default::default(), vec!["story".to_string()], None).unwrap();
    let view = state.view("story".to_string());

    // Freshly built states start dirty; consume that flag.
    assert!(state.mark_clean("story".into()).unwrap());
    assert!(!state.mark_clean("story".into()).unwrap());

    // A tool-style write re-dirties the module so its context re-renders.
    view.set(EditPath::from_legacy(vec!["tasks"]), &"- [ ] find a map".to_string()).await.unwrap();
    assert!(state.mark_clean("story".into()).unwrap());
    assert!(!state.mark_clean("story".into()).unwrap());

    // So does a removal.
    view.remove(EditPath::from_legacy(vec!["tasks"])).await.unwrap();
    assert!(state.mark_clean("story".into()).unwrap());
  }

  #[tokio::test]
  async fn replay_errors_on_unknown_module() {
    let state = GameState::new(Default::default(), vec!["story".to_string()], None).unwrap();
    let turn = turn(
      vec![call("t1", "memory::note_events", "{}")],
      vec![("t1".to_string(), "ok".to_string())],
    );

    assert!(state.replay(&modules(), &[turn]).await.is_err());
  }
}
