use std::borrow::Cow;
use std::cmp::Ordering;
use std::collections::HashMap;
use std::ops::Deref;
use std::sync::Arc;

use itertools::Itertools;
use kiruklaw_agent_loop::{AgentLoop, AgentLoopDriver, AgentMessageChunk, ConversationMessage, OpenAiCompatible, OpenAiRole, Toolset};
use kiruklaw_agent_loop::openai::OpenAiReasoningConfig;
use kiruklaw_agent_loop::prompt::AgentLoopResponse;
use log::{info, warn};
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::Sender;
use uuid::Uuid;

use crate::config::{ModelConfig, ModelPurpose, NovelCraftConfig, ConfigProvider};
use crate::error::EngineError;
use crate::game::module::story::{StoryModule, StoryState};
use crate::game::profile::ProfileV1;
use crate::game::session::{SessionMessage, SessionMessageTag, SessionMessages, SessionV2};
use crate::game::state::{GameState, GameStateView};
use crate::game::turns::{TurnUsage, TurnV2};
use crate::util::generate_run_id;
use crate::util::keypath::{EditPath, KeypathError, OwnedKeypathPart};
use crate::util::prompting::{PromptFormatter, Promptify};

pub struct NovelCraftEngine<C: ConfigProvider + ModelProvider> {
  /// NovelCraft game engine config which also provides [OpenAiCompatible]
  /// models for given [ModelPurpose]s.
  config: C,
  /// Active user session
  session: Option<SessionV2>,
  /// Cache of module context prompt component strings.
  module_context_cache: HashMap<String, String>,
  /// Cached AgentLoop config
  agent_loop: Option<AgentLoop<GameStateView>>,
}

impl<C: ConfigProvider + ModelProvider> NovelCraftEngine<C> {
  pub fn new(config: C) -> Self {
    Self {
      config,
      session: None,
      module_context_cache: HashMap::new(),
      agent_loop: None,
    }
  }

  pub fn set_active_profile(&mut self, profile_id: Option<String>) {
    self.get_base_config_mut().active_profile = profile_id.clone();

    let profile = self.get_base_config().profiles
      .iter()
      .find(|p| Some(&p.id) == profile_id.as_ref())
      .cloned()
      .map(Arc::new);

    if let Some(session) = self.session.as_mut() {
      session.set_profile(profile);
    }

    self.agent_loop = build_agent_loop(
      std::mem::take(&mut self.agent_loop),
      &self.config,
      self.session.as_ref(),
    );
  }

  pub fn set_config(&mut self, config: C) {
    config.contribute(self.agent_loop.as_mut());
    self.config = config;
  }

  #[inline(always)]
  pub fn get_config(&self) -> &C {
    &self.config
  }

  /// Read-only access to the engine's active configuration.
  pub fn get_base_config(&self) -> &NovelCraftConfig {
    &self.config.get_config()
  }

  fn get_base_config_mut(&mut self) -> &mut NovelCraftConfig {
    self.config.get_config_mut()
  }

  /// Number of turns in the active session's retained history, if any.
  pub fn turn_count(&self) -> Option<usize> {
    Some(self.session.as_ref()?.turn_count())
  }

  pub async fn save(&self) -> Result<(), EngineError> {
    if let Some(session) = self.session.as_ref() {
      session.save().await?;
    }
    self.get_base_config().save().await?;
    Ok(())
  }

  pub fn set_session(&mut self, session: Option<SessionV2>) {
    self.session = session;
    self.agent_loop = build_agent_loop(
      std::mem::take(&mut self.agent_loop),
      &self.config,
      self.session.as_ref(),
    );
  }

  #[inline(always)]
  pub fn session(&self) -> Result<&SessionV2, EngineError> {
    self.session.as_ref().ok_or(EngineError::state("no active session"))
  }
  #[inline(always)]
  fn session_mut(&mut self) -> Result<&mut SessionV2, EngineError> {
    self.session.as_mut().ok_or(EngineError::state("no active session"))
  }

  #[inline(always)]
  fn gamestate(&self) -> Result<GameState, EngineError> {
    self.session().map(|s| s.gamestate.clone())
  }

  /// Enumerate all saved sessions on the local filesystem, newest first.
  /// Only persisted session data is read; game states are left untouched.
  /// Sessions with an unexpected file version (including legacy multi-file
  /// session directories) are skipped.
  pub async fn list_sessions() -> Result<Vec<SessionV2>, EngineError> {
    let path = SessionV2::root()?;
    crate::util::fs::ensure_dir(&path).await?;
    let entries = crate::util::fs::list_dir(&path).await?;
    info!("list_sessions: {} entries in {}", entries.len(), path.display());
    let mut result = Vec::new();
    for (name, is_dir) in entries {
      if is_dir {
        warn!("Ignoring legacy session directory {name:?}");
        continue;
      }
      let Some(sid) = name.strip_suffix(".json") else { continue };
      match SessionV2::load_metadata(sid).await {
        Ok(session) => result.push(session),
        Err(err) => warn!("Skipping session {sid}: {err}"),
      }
    }
    info!("list_sessions: {} sessions loaded", result.len());
    result.sort_by_key(|s| std::cmp::Reverse(s.updated_at));
    Ok(result)
  }

  /// Create and persist a new session with the given title & exposition.
  /// The session is set up with fresh instances of all existing gameplay
  /// modules and records the engine's active profile (if any).
  pub async fn create_session(
    &mut self,
    title: String,
    exposition: String,
    creative_direction: String,
  ) -> Result<SessionV2, EngineError> {
    let mut session = SessionV2 {
      title,
      exposition,
      creative_direction,
      ..Default::default()
    };
    session.set_profile(self.profile().map(|p| Arc::new(p.clone())));
    session.save().await?;
    Ok(session)
  }

  /// Get a retained turn by its window-relative index, if any.
  pub fn turn(&self, index: usize) -> Option<TurnV2> {
    self.session.as_ref()?.try_turn(index).cloned()
  }

  /// How much of the dungeon master model's context window the last
  /// completed turn filled: the input tokens of its final LLM request
  /// against the configured `context_length`. `None` if there is no
  /// active session or no turn has completed yet.
  pub fn context_usage(&self) -> Option<ContextUsage> {
    let session = self.session.as_ref()?;
    let usage = session.try_turn(session.turn_count().checked_sub(1)?)?.usage?;
    Some(ContextUsage {
      input_tokens: usage.input_tokens,
      context_length: self.get_base_config().context_length_or_default(),
    })
  }

  /// Append a new profile (seeded with the default character fields), make
  /// it the active one, and persist. Returns the created profile.
  pub async fn create_profile(&mut self) -> Result<ProfileV1, EngineError> {
    let profile = ProfileV1::new(Uuid::new_v4().to_string())
      .with_name("New profile".to_string())
      .with_fields(vec![
        ("Gender".to_string(), String::new()),
        ("Age".to_string(), String::new()),
        ("Personality".to_string(), String::new()),
        ("Appearance".to_string(), String::new()),
      ]);
    self.get_base_config_mut().profiles.push(profile.clone());
    self.set_active_profile(Some(profile.id.clone()));
    self.save().await?;
    Ok(profile)
  }

  /// Replace the given profile (matched by id) and persist. If it is the
  /// active profile, the active session's copy is refreshed too.
  pub async fn update_profile(&mut self, profile: ProfileV1) -> Result<(), EngineError> {
    let Some(existing) = self.get_base_config_mut().profiles.iter_mut().find(|p| p.id == profile.id) else {
      return Err(EngineError::state(format!("no profile with id {}", profile.id)));
    };
    *existing = profile;
    let id = existing.id.clone();
    if self.get_base_config().active_profile.as_deref() == Some(id.as_str()) {
      self.set_active_profile(Some(id));
    }
    self.get_base_config().save().await
  }

  /// Read the active session's long-term story state (chapters, quests).
  pub async fn story_state(&self) -> Result<StoryState, EngineError> {
    StoryModule::read(&self.session()?.gamestate).await
  }

  /// Read the active session's raw state for the given gameplay module.
  pub async fn module_state(&self, modid: &str) -> Result<serde_json::Value, EngineError> {
    let Some(module) = self.session()?.gamestate.get(modid.into()) else {
      return Err(EngineError::module_not_found(modid));
    };
    Ok(module.get_all().await?)
  }

  /// Replace the active session's raw state for the given gameplay module.
  /// The module is marked dirty so its agent-facing context re-renders on
  /// the next prompt.
  /// Apply a manual gamestate edit from the sidebar: `keypath` is a full
  /// Apply a manual gamestate edit from the sidebar: `keypath` is a full
  /// [EditPath] (first segment = module ID) and `value` the string override;
  /// an empty string removes the field. The edit applies to the live
  /// gamestate — which is the LAST page's state — and is recorded on the
  /// last retained turn (replacing a previous override of the same keypath)
  /// so replay reproduces it. The GUI only permits edits on the last page.
  pub async fn edit_module_state(
    &mut self,
    keypath: EditPath,
    value: String,
  ) -> Result<(), EngineError> {
    let Some((module, path)) = keypath.split_first() else {
      return Err(KeypathError::Empty.into());
    };
    let OwnedKeypathPart::Field(module_id) = module else {
      return Err(EngineError::input("edit keypath must start with a module ID"));
    };
    let view = self.gamestate()?.view(module_id.clone());
    view.apply_edit(path, &value).await?;

    self.session_mut()?.update_turn(|mut turn| {
      turn.edits.retain(|(path, _)| path != &keypath);
      turn.edits.push((keypath.clone(), value.clone()));
      Ok(turn)
    }).await
  }

  pub async fn set_module_state(
    &mut self,
    modid: &str,
    state: serde_json::Value,
  ) -> Result<(), EngineError> {
    let serde_json::Value::Object(storage) = state else {
      return Err(EngineError::input("module state must be a JSON object"));
    };
    let session = self.session_mut()?;
    let Some(module) = session.gamestate.get(modid.into()) else {
      return Err(EngineError::module_not_found(modid));
    };
    module.replace(storage).await;
    session.save().await
  }

  /// The effective prompt the DM agent loop sees on its next run, rendered
  /// for display: the system message (persona, story premise, player
  /// profile), the retained conversation history and the trailing gameplay
  /// module contexts — mirroring what the loop actually serves.
  pub async fn effective_prompt(&mut self) -> Result<String, EngineError> {
    self.session()?;
    let msgs = self.assemble_messages().await?;

    let mut out = String::new();
    for msg in msgs.as_slice() {
      match msg.role {
        OpenAiRole::System => {
          out.push_str("[system]\n");
          out.push_str(&msg.content);
        }
        OpenAiRole::User => {
          out.push_str("\n\n[user]\n");
          out.push_str(&msg.content);
        }
        OpenAiRole::Assistant => {
          out.push_str("\n\n[assistant]\n");
          out.push_str(&msg.content);
          if let Some(tool_calls) = &msg.tool_calls {
            for tc in tool_calls {
              out.push_str(&format!("\n\n[tool call: {}]\n{}", tc.function.name, tc.function.arguments));
            }
          }
        }
        OpenAiRole::Tool => {
          out.push_str(&format!(
            "\n\n[tool response {}]\n{}",
            msg.tool_call_id.as_deref().unwrap_or_default(),
            msg.content,
          ));
        }
      }
    }

    Ok(out)
  }

  /// Get the active profile. Resolves the [NovelCraftConfig::active_profile]
  /// field from the [NovelCraftConfig::profiles] vector.
  pub fn profile(&self) -> Option<&ProfileV1> {
    self.get_base_config().active_profile
      .as_ref()
      .and_then(
        |id| self.get_base_config().profiles.iter().find(|profile| profile.id == *id)
      )
  }

  /// Push a new user prompt to the end of the current session.
  pub async fn prompt(
    &mut self,
    content: String,
    sender: Sender<AgentMessageChunk>,
  ) -> Result<(), EngineError> {
    self.session_mut()?.push_turn(TurnV2 {
      prompt: Some(content),
      ..Default::default()
    }).await?;

    let (responses, response) = self.run_agent_loop(sender).await?;

    self.session_mut()?.update_turn(|mut turn| {
      turn.assimilate(&responses)?;
      turn.usage = Some(TurnUsage {
        input_tokens: response.last_step.input_tokens,
        output_tokens: response.usage.output_tokens,
      });
      Ok(turn)
    }).await?;

    self.summarize_chapters_if_due().await;
    self.compress_memory_if_due().await;
    Ok(())
  }

  /// Rewrite the last turn under consideration of the given instructions.
  pub async fn rewrite(
    &mut self,
    instruct: String,
    sender: Sender<AgentMessageChunk>,
  ) -> Result<(), EngineError> {
    self.session_mut()?.update_turn(move |mut turn| {
      if let Some(system) = turn.system {
        turn.system = Some(format!("{}\n{}", system, instruct));
      } else {
        turn.system = Some(instruct);
      }
      turn.responses.clear();
      Ok(turn)
    }).await?;

    let (responses, response) = self.run_agent_loop(sender).await?;

    self.session_mut()?.update_turn(|mut turn| {
      turn.assimilate(&responses)?;
      turn.usage = Some(TurnUsage {
        input_tokens: response.last_step.input_tokens,
        output_tokens: response.usage.output_tokens,
      });
      Ok(turn)
    }).await?;

    self.summarize_chapters_if_due().await;
    self.compress_memory_if_due().await;
    Ok(())
  }

  /// Run the DM agent loop against the assembled session messages,
  /// streaming chunks to `sender`. Returns the loop's accumulated
  /// responses — assistant messages and their tool results, assimilated
  /// into the last turn by the callers — and the loop's usage response.
  async fn run_agent_loop(
    &mut self,
    sender: Sender<AgentMessageChunk>,
  ) -> Result<(Vec<ConversationMessage>, AgentLoopResponse), EngineError> {
    let gamestate = self.gamestate()?;
    let msgs = self.assemble_messages().await?;

    let mut agent_loop = self.agent_loop
      .take()
      .expect("agent loop is built whenever a session is set");

    let mut driver = RunDriver::new(self, gamestate, msgs, sender);
    let response = agent_loop.run(&mut driver).await;
    let responses = driver.into_responses();
    self.agent_loop = Some(agent_loop);
    Ok((responses, response?))
  }

  /// Fork this session from the given retained turn index, deleting all
  /// later turns.
  pub async fn fork(&mut self, turn_index: usize) -> Result<(), EngineError> {
    let profiles = self.get_base_config().profiles.clone();
    self.session_mut()?.fork(turn_index, &profiles).await?;
    // NOTE: no need to rebuild agent_loop because tools didn't change
    Ok(())
  }

  /// Drop the entire retained history, restoring the gamestate to the
  /// session snapshot (a fresh start of the story).
  pub async fn reset_history(&mut self) -> Result<(), EngineError> {
    let profiles = self.get_base_config().profiles.clone();
    self.session_mut()?.reset_turns(&profiles).await
  }

  /// Overwrite the user prompt of the last retained turn (used by the
  /// GUI's inline prompt editing).
  pub async fn set_last_prompt(&mut self, content: String) -> Result<(), EngineError> {
    self.session_mut()?.update_turn(move |mut turn| {
      turn.prompt = Some(content);
      Ok(turn)
    }).await
  }

  /// Overwrite the story premise & creative direction of the session with
  /// the given ID and persist. The engine's active session (when it is the
  /// one) is mutated in place, keeping its gamestate & history; any other
  /// session is loaded metadata-only, patched and written back.
  pub async fn set_story_meta(
    &mut self,
    id: &str,
    exposition: String,
    creative_direction: String,
  ) -> Result<(), EngineError> {
    if let Some(session) = self.session.as_mut().filter(|session| session.id == id) {
      session.set_story_meta(exposition, creative_direction);
      return session.save().await;
    }
    let mut session = SessionV2::load_metadata(id).await?;
    session.set_story_meta(exposition, creative_direction);
    session.save().await
  }

  /// Regenerate the active session's last agent response: fork from the
  /// second-to-last turn (dropping the entire history when regenerating the
  /// very first turn) and re-run the DM agent loop on the same user prompt.
  pub async fn regenerate(&mut self, sender: Sender<AgentMessageChunk>) -> Result<(), EngineError> {
    let content = {
      let session = self.session()?;
      let count = session.turn_count();
      let turn = session
        .try_turn(count.checked_sub(1).ok_or_else(|| EngineError::state("session has no turns"))?)
        .ok_or_else(|| EngineError::state("last turn not found"))?;
      turn
        .prompt
        .clone()
        .ok_or_else(|| EngineError::state("last turn has no user prompt to regenerate"))?
    };

    let profiles = self.get_base_config().profiles.clone();
    let session = self.session_mut()?;
    if session.turn_count() > 1 {
      session.fork(session.turn_count() - 2, &profiles).await?;
    } else {
      session.reset_turns(&profiles).await?;
    }

    self.prompt(content, sender).await
  }

  /// Compress the retained history into the rolling story summary once it
  /// exceeds `2 * summary_threshold` turns. Failures are logged & retried on
  /// a later trigger — never surfaced to the player.
  async fn compress_memory_if_due(&mut self) {
    let threshold = self.get_base_config().summary_threshold_or_default();
    let Some(session) = self.session.as_mut() else { return };
    if !session.should_compress(threshold) {
      return;
    }

    let model = self.config.get_model(ModelPurpose::Summarizer);
    match session.compress_memory(threshold, &model).await {
      Ok(true) => info!("Compressed {threshold} turns into the rolling story summary"),
      Ok(false) => {}
      Err(err) => warn!("Memory compression failed (will retry on a later turn): {err}"),
    }
  }

  /// Generate summaries for chapters closed by the last agent turn (see
  /// [SessionV2::summarize_closed_chapters]). Failures are logged there and
  /// retried on a later trigger — never surfaced to the player.
  async fn summarize_chapters_if_due(&mut self) {
    let Some(session) = self.session.as_mut() else { return };
    let model = self.config.get_model(ModelPurpose::Summarizer);
    session.summarize_closed_chapters(&model).await;
  }

  /// Refresh the module-context cache: re-render the context of every
  /// module whose state is dirty (or whose context is uncached), marking it
  /// clean. Returns whether any context was re-rendered.
  async fn refresh_module_context_cache(&mut self, modids: &[String]) -> Result<bool, EngineError> {
    let gamestate = self.gamestate()?;
    let mut refreshed = false;
    for modid in modids {
      let dirty = gamestate.mark_clean(modid.as_str().into())? ||
        !self.module_context_cache.contains_key(modid.as_str());
      if let Some(module) = self.session()?.module(modid.as_str().into()) && dirty {
        let mut f2 = PromptFormatter::new();
        module.context(gamestate.clone(), &mut f2).await?;
        self.module_context_cache.insert(modid.clone(), f2.finish());
        refreshed = true;
      }
    }
    Ok(refreshed)
  }

  /// Construct the leading system prompt consisting of DM persona,
  /// Creative Direction, Story Premise & Player Character Profile. Gameplay
  /// module contexts shall be added separately for the sake of token caching.
  fn system_prompt_msg(&self) -> Result<String, EngineError> {
    let mut f = PromptFormatter::new();

    f.writeline(self.get_base_config().system_prompt_or_default())?;

    let direction = self.session().map(|s| s.creative_direction.clone()).unwrap_or_default();
    if !direction.trim().is_empty() {
      f.titleline(1, "Creative direction")?;
      f.write(&direction)?;
    }

    let exposition = self.session().map(|s| s.exposition.clone()).unwrap_or_default();
    if !exposition.trim().is_empty() {
      f.titleline(1, "Story premise")?;
      f.write(&exposition)?;
    }

    if let Some(profile) = self.profile() {
      f.titleline(1, "Player character profile")?;
      profile.promptify(&mut f)?;
    }

    Ok(f.finish())
  }

  /// Construct the gameplay module context system message. It trails the
  /// conversation — after the latest user prompt and any agent responses —
  /// so the frequently re-rendered contexts never invalidate the cached
  /// prefix.
  fn gameplay_context_msg(&self, modids: &[String]) -> Result<String, EngineError> {
    let mut f = PromptFormatter::new();

    if !modids.is_empty() {
      f.titleline(1, "Gameplay module contexts")?;
      for modid in modids {
        if let Some(module_context) = self.module_context_cache.get(modid.as_str())
          && !module_context.trim().is_empty()
        {
          f.write_reindent(module_context)?;
        }
      }
    }

    Ok(f.finish())
  }

  /// Assemble the [SessionMessages] for the next agent run: the cached
  /// conversation history topped by the system prompt, the tool reminder
  /// ahead of the latest user prompt and the gameplay module contexts as
  /// the trailing system message.
  async fn assemble_messages(&mut self) -> Result<SessionMessages, EngineError> {
    let modids = self.module_ids();
    self.refresh_module_context_cache(&modids).await?;

    let mut msgs = self.session
      .as_ref()
      .map(SessionMessages::new)
      .unwrap_or_default();
    msgs.set_system_prompt(self.system_prompt_msg()?);
    msgs.set_context(self.gameplay_context_msg(&modids)?.as_str());
    Ok(msgs)
  }

  fn module_ids(&self) -> Vec<String> {
    let Some(session) = &self.session else { return vec![] };
    session
      .modules()
      .cloned()
      .sorted_by(|v1, v2| {
        match v1.deref() {
          "player" => Ordering::Less,
          "story" => Ordering::Greater,
          _ => v1.cmp(v2),
        }
      })
      .collect()
  }
}

/// Per-run driver handed to [`AgentLoop::run`]: owns the assembled session
/// messages, streams chunks to the caller's channel, resolves tool contexts
/// against the session's gamestate, re-renders the module contexts between
/// iterations and attaches the NovelCraft API headers to every request.
struct RunDriver<'a, C: ConfigProvider + ModelProvider> {
  engine: &'a mut NovelCraftEngine<C>,
  gamestate: GameState,
  msgs: SessionMessages,
  sender: Sender<AgentMessageChunk>,
  /// Freshly generated [AgentLoop::run] session ID (`x-chat-session`).
  run_id: String,
}

impl<'a, C: ConfigProvider + ModelProvider> RunDriver<'a, C> {
  fn new(
    engine: &'a mut NovelCraftEngine<C>,
    gamestate: GameState,
    msgs: SessionMessages,
    sender: Sender<AgentMessageChunk>,
  ) -> Self {
    Self {
      engine,
      gamestate,
      msgs,
      sender,
      run_id: generate_run_id(),
    }
  }

  /// Take the loop-updated agent responses back out of the driver.
  fn into_responses(self) -> Vec<ConversationMessage> {
    self.msgs.take()
  }
}

impl<C: ConfigProvider + ModelProvider> AgentLoopDriver<GameStateView, SessionMessageTag> for RunDriver<'_, C> {
  /// Re-render the module contexts of any dirty module — e.g. one mutated
  /// by the previous iteration's tool calls — and append the refreshed
  /// context message. No-op when nothing is dirty (the initial contexts
  /// were rendered by [NovelCraftEngine::assemble_messages] before the loop
  /// started).
  async fn begin_iteration(&mut self, _step: u8) -> anyhow::Result<()> {
    let modids = self.engine.module_ids();
    if self.engine.refresh_module_context_cache(&modids).await? {
      self.msgs.set_context(self.engine.gameplay_context_msg(&modids)?.as_str());
    }
    Ok(())
  }

  fn model(&self) -> impl OpenAiCompatible {
    self.engine.config.get_model(ModelPurpose::DungeonMaster)
  }

  fn as_messages(&self) -> &[SessionMessage] {
    self.msgs.as_slice()
  }

  fn tool_context(&self, toolset: &Toolset<GameStateView>, _tool: &str) -> Result<GameStateView, anyhow::Error> {
    Ok(self.gamestate.view(toolset.name().to_string()))
  }

  async fn handle_chunk(&self, chunk: AgentMessageChunk) -> anyhow::Result<()> {
    self.sender.send(chunk).await.map_err(|err| anyhow::anyhow!(err.to_string()))
  }

  fn handle_response(&mut self, response: ConversationMessage) {
    self.msgs.push_response(response);
  }

  /// NovelCraft attribution headers: a fresh run ID per [AgentLoop::run]
  /// call, plus OpenRouter-style app identification.
  fn additional_headers(&self, _step: u8) -> impl Iterator<Item = (Cow<'_, str>, Cow<'_, str>)> {
    [
      ("x-chat-session", self.run_id.as_str()),
      ("http-referer", "https://novelcraft.quest"),
      ("x-openrouter-title", "NovelCraft.Quest"),
    ]
    .into_iter()
    .map(|(name, value)| (Cow::Borrowed(name), Cow::Borrowed(value)))
  }
}

/// A simple trait to provide the [NovelCraftEngine] with models for a
/// specific [ModelPurpose].
pub trait ModelProvider {
  type Model: OpenAiCompatible + Clone;

  fn get_model(&self, purpose: ModelPurpose) -> Self::Model;
}

/// Resolves a [ModelConfig] into an [OpenAiCompatible] model the engine
/// itself can drive. The [`Login`](ModelConfig::Login) variant assembles
/// nothing on this level — it serves the default host without credentials;
/// the GUI's provider (see `gui/src/config.rs`) replaces it with the
/// signed-in account's session token.
impl ModelProvider for NovelCraftConfig {
  type Model = EngineModel;

  fn get_model(&self, purpose: ModelPurpose) -> Self::Model {
    EngineModel(self.models_or_default()[purpose].clone())
  }
}

#[derive(Clone)]
pub struct EngineModel(ModelConfig);

impl OpenAiCompatible for EngineModel {
  fn base_url(&self) -> Cow<'_, str> {
    match &self.0 {
      ModelConfig::Login { .. } => Cow::Borrowed("https://api.novelcraft.quest"),
      ModelConfig::OpenAiCompatible { base_url, .. } => Cow::Borrowed(base_url),
    }
  }

  fn model(&self) -> Cow<'_, str> {
    match &self.0 {
      ModelConfig::Login { model } | ModelConfig::OpenAiCompatible { model, .. } => {
        Cow::Borrowed(model)
      }
    }
  }

  fn auth(&self) -> Option<Cow<'_, str>> {
    match &self.0 {
      ModelConfig::Login { .. } => None,
      ModelConfig::OpenAiCompatible { api_key, .. } => Some(Cow::Borrowed(api_key.as_str()))
        .filter(|key| !key.trim().is_empty()),
    }
  }
}

/// Build a new agent loop. Only needed when `session` changed. When only
/// `config` changed, prefer calling [NovelCraftConfig::contribute] instead.
fn build_agent_loop(
  agent_loop: Option<AgentLoop<GameStateView>>,
  config: &impl ConfigProvider,
  session: Option<&SessionV2>,
) -> Option<AgentLoop<GameStateView>> {
  let mut agent_loop = agent_loop.unwrap_or_default();
  config.contribute(Some(&mut agent_loop));
  Some(agent_loop
    .with_reasoning(Some(OpenAiReasoningConfig {
      effort: Some("medium".to_string()),
      ..Default::default()
    }))
    .with_toolsets(
      session?.modules
        .values()
        .map(|m| m.clone().toolset())
    )
  )
}

/// Context-window fill of the last completed turn (see
/// [`NovelCraftEngine::context_usage`]).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct ContextUsage {
  /// Prompt tokens of the last turn's final LLM request.
  pub input_tokens: u64,
  /// Assumed context window of the dungeon master model (config).
  pub context_length: u64,
}

impl ContextUsage {
  /// Fill ratio, clamped to 0.0..=1.0.
  pub fn ratio(&self) -> f64 {
    if self.context_length == 0 {
      return 0.0;
    }
    (self.input_tokens as f64 / self.context_length as f64).min(1.0)
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn session_with_turns(turns: Vec<TurnV2>) -> SessionV2 {
    let mut session = SessionV2::default();
    session.turns = turns;
    session
  }

  fn turn_with_response(prompt: &str, response: &str) -> TurnV2 {
    let mut turn = TurnV2::default();
    turn.prompt = Some(prompt.to_string());
    turn.assimilate(&[ConversationMessage::assistant(response.to_string(), Vec::new())]).unwrap();
    turn
  }

  #[test]
  fn reminder_trails_latest_user_prompt() {
    let session = session_with_turns(vec![
      turn_with_response("first", "reply"),
      TurnV2 { prompt: Some("second".to_string()), ..Default::default() },
    ]);
    let mut msgs = SessionMessages::new(&session);
    msgs.set_system_prompt("system prompt");
    msgs.set_context("context"); // reminder rides inside the context message

    let msgs = msgs.as_slice();
    assert_eq!(msgs.len(), 5);
    assert!(
      matches!(msgs[3].role, OpenAiRole::System)
        && msgs[3].content.starts_with("context")
        && msgs[3].content.contains("# Tool Reminder")
    );
    assert!(matches!(msgs[4].role, OpenAiRole::User) && msgs[4].content == "second");
  }

  #[test]
  fn bare_cache_has_no_reminder() {
    let session = session_with_turns(vec![
      turn_with_response("first", "reply"),
      TurnV2 { prompt: Some("second".to_string()), ..Default::default() },
    ]);
    let msgs = SessionMessages::new(&session);
    let msgs = msgs.as_slice();
    // The first user prompt stays directly followed by the assistant reply;
    // no reminder is injected until `set_context` is called.
    assert_eq!(msgs.len(), 3);
    assert!(matches!(msgs[0].role, OpenAiRole::User) && msgs[0].content == "first");
    assert!(matches!(msgs[1].role, OpenAiRole::Assistant));
    assert!(msgs.iter().all(|msg| !msg.content.contains("# Tool Reminder")));
  }

  #[test]
  fn system_prompt_is_inserted_before_retained_summary() {
    let mut session = session_with_turns(vec![
      TurnV2 { prompt: Some("hello".to_string()), ..Default::default() },
    ]);
    session.turns.insert(0, TurnV2 {
      system: Some("# Rolling summary of recent events\n\nstuff happened".to_string()),
      ..Default::default()
    });

    let mut msgs = SessionMessages::new(&session);
    msgs.set_system_prompt("persona");
    msgs.set_context("contexts");
    // Refreshing the context updates the trailing message in place.
    msgs.set_context("contexts 2");

    let msgs = msgs.as_slice();
    assert_eq!(msgs.len(), 4);
    assert!(matches!(msgs[0].role, OpenAiRole::System) && msgs[0].content == "persona");
    assert!(msgs[1].content.starts_with("# Rolling summary"));
    assert!(matches!(msgs[2].role, OpenAiRole::System) && msgs[2].content.starts_with("contexts 2"));
    assert!(matches!(msgs[3].role, OpenAiRole::User) && msgs[3].content == "hello");
  }
}
