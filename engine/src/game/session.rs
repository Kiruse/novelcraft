use std::borrow::Cow;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;

use chrono::{DateTime, Utc};
use kiruklaw_agent_loop::prompt::empty_headers;
use kiruklaw_agent_loop::{
  ConversationMessage, OpenAiCompatible, OpenAiMessage, OpenAiRole, prompt as llm_prompt,
};
use log::warn;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::error::EngineError;
use crate::game::module::GameplayModule;
use crate::game::module::story::{CHAPTER_SUMMARY_PERSONA, ChapterV2, StoryKeypath as StoryKeypath, SUMMARIZER_PERSONA, StoryModule};
use crate::game::profile::ProfileV1;
use crate::game::state::GameState;
use crate::game::state::Snapshot;
use crate::game::turns::TurnV2;
use crate::util::fs::{deserialize, serialize};
use crate::util::{IntoKeypath, deserialize_timestamp, collect_owned_keypath, serialize_timestamp};
use crate::util::prompting::{PromptFormatter, PromptifyResult};

/// Per-turn system message injected immediately before the latest user
/// prompt, nudging the DM agent to document the turn via its tools. This is
/// the project's USP — relevant events must not go unrecorded just because
/// the persona prompt is far back in the context.
const TOOL_REMINDER: &str = "# Tool Reminder
DO NOT FORGET to track changes to the story through your tools!
DO NOT FORGET to check objectives & notes for the sake of accuracy & progression!
BE SURE to manage your NPCs and keep track of plot events in the chapters and quests.
BE EAGER with your tool calls! We rather store too much data than too little.";

/// The complete persisted state of a session, stored as a single file
/// (`{sessionsDir}/{id}.json`): session metadata, the gamestate snapshot
/// anchoring the retained history, and the retained short-term turns.
/// One file is the single source of truth for restoring a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionV2 {
  #[serde(deserialize_with = "SessionV2::deserialize_version")]
  pub version: u8,
  pub id: String,
  pub title: String,
  /// Brief story exposition serving as the starting point of the story.
  pub exposition: String,
  /// Author-authored style & behavior guidance for the dungeon master —
  /// appended to the persona in the system prompt of this story only.
  #[serde(default)]
  pub creative_direction: String,
  #[serde(serialize_with = "serialize_timestamp", deserialize_with = "deserialize_timestamp")]
  #[serde(rename = "created_at")]
  pub created_at: DateTime<Utc>,
  #[serde(serialize_with = "serialize_timestamp", deserialize_with = "deserialize_timestamp")]
  #[serde(rename = "updated_at")]
  pub updated_at: DateTime<Utc>,
  /// Configured gameplay modules that this session uses.
  pub modules: HashMap<String, GameplayModule>,
  /// Optional profile ID that was last used for this session.
  #[serde(skip_serializing_if = "Option::is_none")]
  pub profile: Option<String>,
  /// Total number of turns taken so far in the current story timeline —
  /// including turns compressed away into the rolling summary, excluding
  /// turns removed again by fork/reset. The difference to the retained
  /// history is the compression offset ([Self::turn_offset]).
  pub total_turns: u64,
  /// Gamestate as it was just before the first retained turn. Re-anchored
  /// whenever turns are compressed away.
  pub snapshot: Snapshot,
  /// Retained short-term memory: the last N turns of the conversation.
  pub turns: Vec<TurnV2>,
  #[serde(skip)]
  pub(crate) gamestate: GameState,
}

impl Default for SessionV2 {
  fn default() -> Self {
    let id = Uuid::new_v4().to_string();
    let modules = GameplayModule::default_set();
    let gamestate = GameState::new(Default::default(), modules.keys().cloned(), None)
      .expect("fresh module states are always valid");
    Self {
      version: Self::VERSION,
      id: id.clone(),
      title: String::new(),
      exposition: String::new(),
      creative_direction: String::new(),
      created_at: Utc::now(),
      updated_at: Utc::now(),
      modules,
      profile: None,
      total_turns: 0,
      snapshot: Snapshot::default(),
      turns: vec![],
      gamestate,
    }
  }
}

impl SessionV2 {
  pub const VERSION: u8 = 2u8;

  /// Maximum number of chapter summaries generated per trigger — bounds the
  /// one-shot Summarizer calls following a single turn. A backlog of closed
  /// chapters without summaries (e.g. sessions predating chapter summaries)
  /// catches up over subsequent turns.
  const MAX_CHAPTER_SUMMARIES_PER_RUN: usize = 4;

  /// Set the session's profile (and the live gamestate's copy). Bumps
  /// `updated_at` — switching the profile changes persisted content, and
  /// the sync's last-write-wins comparisons key on this timestamp.
  #[inline(always)]
  pub fn set_profile(&mut self, profile: Option<Arc<ProfileV1>>) {
    self.updated_at = Utc::now();
    self.profile = profile.as_ref().map(|p| p.id.clone());
    self.gamestate.set_profile(profile);
  }

  /// Overwrite the story premise & creative direction. Bumps `updated_at` —
  /// persisted content changed, and the sync's last-write-wins comparisons
  /// key on this timestamp. Not persisted by itself.
  pub fn set_story_meta(&mut self, exposition: String, creative_direction: String) {
    self.exposition = exposition;
    self.creative_direction = creative_direction;
    self.updated_at = Utc::now();
  }

  #[inline(always)]
  pub fn root() -> Result<PathBuf, EngineError> {
    crate::paths::sessions_dir()
  }

  #[inline(always)]
  pub fn path(id: &str) -> Result<PathBuf, EngineError> {
    Ok(Self::root()?.join(format!("{id}.json")))
  }

  /// Restore the given session by `id` from the local filesystem,
  /// rebuilding the gamestate from the snapshot + replay of the retained
  /// turns. Sessions with an unexpected file version are rejected.
  pub async fn load(id: impl Into<String>, profiles: &[ProfileV1]) -> Result<SessionV2, EngineError> {
    let path = Self::path(&id.into())?;
    let mut res: SessionV2 = deserialize(&path).await?;
    res.seed_missing_modules();
    res.rebuild_gamestate(profiles).await?;
    Ok(res)
  }

  /// Rebuild the in-memory gamestate from the session snapshot + replay of
  /// the retained turns.
  pub(crate) async fn rebuild_gamestate(&mut self, profiles: &[ProfileV1]) -> Result<(), EngineError> {
    let profile_id = self.profile.clone().unwrap_or_default();
    let profile = profiles.iter()
      .find(|p| p.id == profile_id)
      .map(|p| Arc::new(p.clone()));
    self.gamestate = GameState::new(self.snapshot.clone(), self.modules.keys().cloned(), profile)?;
    self.gamestate.replay(&self.modules, &self.turns).await?;
    Ok(())
  }

  /// Save this session to disk as a single file.
  pub async fn save(&self) -> Result<(), EngineError> {
    serialize(&Self::path(&self.id)?, self).await
  }

  /// Load a session file without rebuilding its game state. The returned
  /// session only carries persisted data (metadata, snapshot, turns).
  pub async fn load_metadata(id: impl Into<String>) -> Result<SessionV2, EngineError> {
    let path = Self::path(&id.into())?;
    let mut res: SessionV2 = deserialize(&path).await?;
    res.seed_missing_modules();
    Ok(res)
  }

  /// Serialize this session to a pretty-printed JSON string — the export
  /// format is identical to the persisted session file.
  pub fn export_json(&self) -> Result<String, EngineError> {
    serde_json::to_string_pretty(self)
      .map_err(|e| EngineError::parse(format!("Serialize error: {e}")))
  }

  /// Parse a session from an exported JSON string and persist it to the
  /// sessions directory. The input carries the session file's own format —
  /// and its version gate, so incompatible exports are rejected. Modules
  /// missing from the imported set (e.g. sessions exported before a module
  /// existed) are seeded. When the parsed session collides with an
  /// existing local story file, a fresh session ID is minted — an import
  /// never overwrites local data. The returned session is metadata-only:
  /// its gamestate is not rebuilt (loading the story does).
  pub async fn import_json(json: &str) -> Result<SessionV2, EngineError> {
    let mut session: SessionV2 = serde_json::from_str(json)
      .map_err(|e| EngineError::parse(format!("Parse error: {e}")))?;
    session.seed_missing_modules();
    if SessionV2::load_metadata(&session.id).await.is_ok() {
      session.id = Uuid::new_v4().to_string();
    }
    session.save().await?;
    Ok(session)
  }

  /// Seed any gameplay modules missing from this session's module set —
  /// sessions created before a module existed carry an outdated set; the
  /// DM's toolset must stay complete. Missing module states are empty, so
  /// this is safe for snapshot & replay (state keys are seeded lazily).
  pub(crate) fn seed_missing_modules(&mut self) {
    for (id, module) in GameplayModule::default_set() {
      self.modules.entry(id).or_insert(module);
    }
  }

  /// Delete the session file with the given `id` from the local filesystem.
  /// Deleting a nonexistent session is a no-op.
  pub async fn delete(id: &str) -> Result<(), EngineError> {
    crate::util::fs::remove_file(&Self::path(id)?).await
  }

  /// Number of turns in the retained short-term history.
  #[inline(always)]
  pub fn turn_count(&self) -> usize {
    self.turns.len()
  }

  /// Number of turns of the current story timeline that were compressed
  /// away into the rolling summary: the difference between the persisted
  /// [Self::total_turns] and the retained history. The GUI adds it to
  /// window-relative turn indices to display absolute page numbers, so the
  /// counter never shifts backwards when the memory is compressed.
  #[inline(always)]
  pub fn turn_offset(&self) -> u64 {
    self.total_turns.saturating_sub(self.turns.len() as u64)
  }

  /// The stored rolling story summary from the memory module's snapshot
  /// state, or empty if there is none. Reads the persisted snapshot
  /// directly — no gamestate rebuild — so it also works on metadata-only
  /// loads (as used by the sessions list).
  pub fn summary(&self) -> Option<String> {
    self.snapshot
      .get(StoryModule::ID)
      .and_then(|state| state.get("summary"))
      .and_then(Value::as_str)
      .or_else(|| {
        let first = self.turns.first()?;
        let system = first.system.as_ref()?;
        if !system.trim().starts_with("# Rolling summary") { return None };
        let offset = system.find('\n').unwrap_or_default();
        let stripped = system[offset..].trim();
        if stripped.is_empty() { return None };
        Some(stripped)
      })
      .map(str::to_string)
  }

  /// Get a retained turn by its window-relative index, if any.
  pub fn try_turn(&self, index: usize) -> Option<&TurnV2> {
    self.turns.get(index)
  }

  /// Get an iterator over the module IDs of this session
  pub fn modules(&self) -> impl Iterator<Item = &String> {
    self.modules.keys()
  }

  /// Get a module by its ID, if any
  pub fn module(&self, module: Cow<'_, str>) -> Option<&GameplayModule> {
    self.modules.get(module.as_ref())
  }

  /// Push a new turn to the end of the session's history.
  pub async fn push_turn(&mut self, turn: TurnV2) -> Result<(), EngineError> {
    self.updated_at = Utc::now();
    self.turns.push(turn);
    self.total_turns += 1;
    self.save().await
  }

  /// Update the last turn of the session. Bumps `updated_at` — the turn's
  /// content changed, and the sync's last-write-wins comparisons key on
  /// this timestamp (sidebar edits & prompt edits go through here too).
  pub async fn update_turn(&mut self, cb: impl FnOnce(TurnV2) -> Result<TurnV2, EngineError>) -> Result<(), EngineError> {
    let Some(turn) = self.turns.pop() else {
      return Err(EngineError::state("fresh session"));
    };
    let turn = cb(turn)?;
    self.updated_at = Utc::now();
    self.turns.push(turn);
    self.save().await
  }

  /// Replace the last turn of the session with the given turn. Bumps
  /// `updated_at` for the same reason as [Self::update_turn].
  pub async fn replace_turn(&mut self, turn: TurnV2) -> Result<(), EngineError> {
    self.updated_at = Utc::now();
    self.turns.pop();
    self.turns.push(turn);
    self.save().await
  }

  /// Drop the last turn of the session.
  pub async fn pop_turn(&mut self) -> Result<Option<TurnV2>, EngineError> {
    self.updated_at = Utc::now();
    let turn = self.turns.pop();
    self.save().await?;
    Ok(turn)
  }

  /// Fork this session from the given retained turn index, deleting all
  /// later turns. The gamestate is rebuilt from the session snapshot plus a
  /// replay of the retained turns. Only turns within the retained window can
  /// be forked from.
  pub async fn fork(&mut self, turn_index: usize, profiles: &[ProfileV1]) -> Result<(), EngineError> {
    if turn_index >= self.turn_count() {
      return Err(EngineError::illegal(format!(
        "cannot fork at turn {turn_index}: outside the retained history of {} turns",
        self.turn_count()
      )));
    }

    self.updated_at = Utc::now();
    self.total_turns = self.turn_offset() + turn_index as u64 + 1;
    self.turns.truncate(turn_index + 1);
    self.rebuild_gamestate(profiles).await?;
    self.save().await
  }

  /// Drop all retained turns, restoring the gamestate to the session
  /// snapshot. Unlike [Self::fork] this may empty the history entirely —
  /// used when regenerating the very first turn.
  pub async fn reset_turns(&mut self, profiles: &[ProfileV1]) -> Result<(), EngineError> {
    self.updated_at = Utc::now();
    self.total_turns = self.turn_offset();
    self.turns.clear();
    self.rebuild_gamestate(profiles).await?;
    self.save().await
  }

  /// Whether the retained history exceeds `2 * threshold` turns and should
  /// be compressed.
  #[inline(always)]
  pub fn should_compress(&self, threshold: usize) -> bool {
    threshold > 0 && self.turns.len() > threshold * 2
  }

  /// Compress the oldest `threshold` turns into the rolling story summary
  /// once the retained history exceeds `2 * threshold` turns. The gamestate
  /// snapshot is re-anchored to the new first retained turn, so rolling back
  /// remains possible for everything within the retained window.
  ///
  /// Returns whether a compression happened. If the summarizer model fails,
  /// nothing is mutated and the compression is simply retried on a later
  /// trigger.
  pub async fn compress_memory(
    &mut self,
    threshold: usize,
    model: &impl OpenAiCompatible
  ) -> Result<bool, EngineError> {
    if !self.should_compress(threshold) {
      return Ok(false);
    }

    let previous = self.summary();
    let transcript = {
      let mut f = PromptFormatter::new();
      f.indented(|f| render_transcript(f, &self.turns[..threshold], previous.as_deref()))?;
      f.finish()
    };

    let summary = summarize(model, SUMMARIZER_PERSONA, &transcript).await?;
    let content = format!("# Rolling summary of recent events\n\n{summary}");

    // Clear legacy summary
    // TODO: remove at v1.0
    if let Some(module) = self.gamestate.get(StoryModule::ID.into()) {
      module.remove(&StoryKeypath::SummaryDeprecated.into_keypath()).await?;
    }

    self.turns.drain(..threshold);
    self.turns.insert(0, TurnV2 {
      system: Some(content),
      ..Default::default()
    });
    self.snapshot = self.gamestate.snapshot().await;
    self.updated_at = Utc::now();
    self.save().await?;
    Ok(true)
  }

  /// Generate summaries for closed chapters that do not have one yet, using
  /// the Summarizer model. Called after every committed turn: the
  /// `close_chapter_and_open_new` tool itself has no model access, so the
  /// engine picks the closed chapters up afterwards. Each generated summary
  /// is applied to the live gamestate and recorded as an edit on the last
  /// retained turn — [GameState::replay] re-dispatches the close tool call
  /// (whose state effect resets the chapter's summary) and the recorded
  /// edit restores it right after. Failures are logged and silently retried
  /// on a later trigger — never surfaced to the player.
  pub(crate) async fn summarize_closed_chapters(&mut self, model: &impl OpenAiCompatible) {
    if self.turns.is_empty() {
      return;
    }
    let pending = match self.pending_chapter_summaries().await {
      Ok(pending) => pending,
      Err(err) => {
        warn!("Failed to read chapters for summarization: {err}");
        return;
      }
    };

    let mut summaries = Vec::new();
    for (index, chapter) in pending {
      let input = format!(
        "Chapter title: {}\n\nRecorded events:\n{}",
        chapter.title, chapter.notes
      );
      match summarize(model, CHAPTER_SUMMARY_PERSONA, &input).await {
        Ok(summary) if !summary.is_empty() => summaries.push((index, summary)),
        Ok(_) => warn!("Chapter {} summary came back empty (will retry on a later turn)", index + 1),
        Err(err) => warn!("Chapter {} summary failed (will retry on a later turn): {err}", index + 1),
      }
    }
    if summaries.is_empty() {
      return;
    }

    self.record_chapter_summaries(summaries).await;
  }

  /// Chapters that were closed (titled) but still lack a summary and carry
  /// recorded events. The active chapter is always untitled and therefore
  /// never pending. Bounded by [SessionV2::MAX_CHAPTER_SUMMARIES_PER_RUN].
  async fn pending_chapter_summaries(&self) -> Result<Vec<(usize, ChapterV2)>, EngineError> {
    let story = StoryModule::read(&self.gamestate).await?;
    Ok(story
      .chapters
      .into_iter()
      .enumerate()
      .filter(|(_, chapter)| {
        !chapter.title.trim().is_empty()
          && !chapter.notes.trim().is_empty()
          && chapter.summary.trim().is_empty()
      })
      .take(Self::MAX_CHAPTER_SUMMARIES_PER_RUN)
      .collect())
  }

  /// Store the given `(chapter index, summary)` pairs in the gamestate and
  /// record them as edits on the last retained turn so replay reproduces
  /// them.
  async fn record_chapter_summaries(&mut self, summaries: Vec<(usize, String)>) {
    let view = self.gamestate.view(StoryModule::ID.to_string());
    let mut recorded = Vec::with_capacity(summaries.len());
    for (index, summary) in summaries {
      let path = StoryKeypath::ChapterSummary(index);
      let path = path.into_keypath();
      match view.apply_edit(&path, &summary).await {
        Ok(()) => recorded.push((index, summary)),
        Err(err) => warn!("Failed to store chapter {} summary: {err}", index + 1),
      }
    }
    if recorded.is_empty() {
      return;
    }

    if let Err(err) = self.update_turn(|mut turn| {
      for (index, summary) in &recorded {
        let edit_path = StoryKeypath::ChapterSummary(*index);
        let edit_path = collect_owned_keypath(
          std::iter::once(StoryModule::ID.into())
          .chain(edit_path.iter_keypath())
        );
        turn.edits.retain(|(p, _)| p != &edit_path);
        turn.edits.push((edit_path, summary.clone()));
      }
      Ok(turn)
    }).await {
      warn!("Failed to record chapter summary edits: {err}");
    }
  }

  fn deserialize_version<'de, D: Deserializer<'de>>(deserializer: D) -> Result<u8, D::Error> {
    let version = u8::deserialize(deserializer)?;
    if version != Self::VERSION {
      return Err(serde::de::Error::custom(format!("Unexpected version {}, expected {}", version, Self::VERSION)));
    }
    Ok(version)
  }
}

/// In-memory type forming the bridge between NovelCraft's [TurnV2] and
/// the [OpenAiMessage] stream the agent loop's driver serves per request.
///
/// The conversation is laid out for provider prompt caching: the stable
/// prefix (system prompt, rolling summary, retained history) never changes
/// during a run, while the frequently re-rendered gameplay module contexts
/// trail the conversation as the last message — refreshing them only
/// invalidates the volatile suffix.
#[derive(Debug, Clone, Default)]
pub struct SessionMessages {
  /// Cached messages for efficiency.
  messages: Vec<SessionMessage>,
  responses: Vec<ConversationMessage>,
}

impl SessionMessages {
  /// Create a snapshot of the given session conversation for use in
  /// [crate::game::engine::NovelCraftEngine::run_agent_loop].
  pub fn new(session: &SessionV2) -> Self {
    Self {
      messages: Self::build_cache(&session.turns),
      ..Default::default()
    }
  }

  /// Override this conversation's system prompt reserved for rarely
  /// changing session-specific information. The first call inserts the
  /// prompt at the very front — a leading rolling-summary system message
  /// from the retained history is shifted, not replaced; later calls
  /// (context re-renders mid-run) update the inserted message in place.
  pub fn set_system_prompt(&mut self, content: impl Into<String>) {
    if let Some(msg) = self.messages
      .iter_mut()
      .find(|msg| matches!(msg.tag, Some(SessionMessageTag::System)))
    {
      msg.content = content.into();
    } else {
      self.messages.insert(0, ConversationMessage::system(content.into()).into());
      self.messages[0].tag = Some(SessionMessageTag::System);
    }
  }

  /// Override this conversation's gameplay context message reserved
  /// for relatively frequently changing session-specific information. The
  /// message trails the conversation — after the latest user prompt and
  /// any agent responses — so refreshing it never invalidates the cached
  /// prefix.
  pub fn set_context(&mut self, context: &str) {
    let content = format!("{context}\n\n{TOOL_REMINDER}");
    if let Some(msg) = self.messages
      .iter_mut()
      .find(|msg| matches!(msg.tag, Some(SessionMessageTag::Context)))
    {
      msg.content = content;
    } else {
      let msg = OpenAiMessage {
        role: OpenAiRole::System,
        content,
        tag: Some(SessionMessageTag::Context),
        ..Default::default()
      };
      if let Some(idx) = self.messages
        .iter()
        .rposition(|msg| matches!(msg.role, OpenAiRole::User))
      {
        self.messages.insert(idx, msg);
      } else {
        self.messages.push(msg)
      }
    }
  }

  /// Consume this `SessionMessages` and return its accumulated agent
  /// responses (assistant messages and their tool results).
  pub fn take(self) -> Vec<ConversationMessage> {
    self.responses
  }

  /// Push the given agent response (including tool calls) to this
  /// conversation & cache for later easy retrieval.
  pub fn push_response(&mut self, response: ConversationMessage) {
    self.messages.push(response.clone().into());
    self.responses.push(response);
  }

  /// Returns the [OpenAiMessage]s contained in this conversation.
  pub(crate) fn as_slice(&self) -> &[SessionMessage] {
    &self.messages
  }

  fn build_cache(turns: &[TurnV2]) -> Vec<SessionMessage> {
    // TODO: probably make this configurable
    let retain_offset = turns.len().saturating_sub(5usize);

    // Every turn except the last contains *at least* 1 prompt + 1 response
    // And since we're generating the last turn's response, we also allocate it
    let mut msgs = Vec::<SessionMessage>::with_capacity(turns.len() * 2);

    for (turn_number, turn) in turns.into_iter().enumerate() {
      if let Some(system) = &turn.system {
        msgs.push(ConversationMessage::system(system.clone()).into());
      }
      if let Some(prompt) = &turn.prompt {
        msgs.push(ConversationMessage::user(prompt.clone()).into());
      }
      for response in &turn.responses {
        let is_retain_tc = turn_number >= retain_offset;
        if (is_retain_tc && !response.tool_calls.is_empty()) || response.content.is_some() {
          msgs.push(ConversationMessage::assistant(
            response.content.clone().unwrap_or_default(),
            if is_retain_tc {
              response.tool_calls.clone()
            } else {
              vec![]
            },
          ).into());
        }

        if is_retain_tc {
          msgs.reserve(response.tool_responses.len());
          for (id, result) in &response.tool_responses {
            msgs.push(ConversationMessage::tool(id.clone(), result.clone()).into());
          }
        }
      }
    }

    msgs
  }
}

pub(crate) type SessionMessage = OpenAiMessage<SessionMessageTag>;

#[derive(Debug, Clone, Default)]
pub(crate) enum SessionMessageTag {
  #[default]
  None,
  System,
  Context,
}

/// Render the given turns into a text transcript for the summarizer model,
/// prefixed by the previous rolling summary, if any.
fn render_transcript(f: &mut PromptFormatter, turns: &[TurnV2], prev: Option<&str>) -> PromptifyResult {
  if let Some(prev) = prev {
    f.write("Previous summary: ")?;
    f.writeline(prev)?;
    f.newline()?;
  }

  for turn in turns.iter() {
    if let Some(prompt) = &turn.prompt {
      f.write("Player: ")?;
      f.writeline(prompt)?;
      f.newline()?;
    }
    for response in &turn.responses {
      if let Some(content) = &response.content {
        f.write("DM: ")?;
        f.writeline(content)?;
        f.newline()?;
      }
      if !response.tool_calls.is_empty() {
        f.write("DM actions: ")?;
        for (i, tc) in response.tool_calls.iter().enumerate() {
          f.write(&tc.name)?;
          if i < response.tool_calls.len() - 1 {
            f.write(", ")?;
          }
        }
        f.ensure_nls(2)?;
      }
    }
  }
  Ok(())
}

/// One-shot summarizer call merging the given input under the given persona
/// into a summary text.
pub(crate) async fn summarize(
  model: &impl OpenAiCompatible,
  persona: &str,
  input: &str,
) -> Result<String, EngineError> {
  let (msg, _) = llm_prompt::<SessionMessageTag>(
    model,
    &[],
    &[
      ConversationMessage::system(persona.to_string()).into(),
      ConversationMessage::user(input.to_string()).into(),
    ],
    // The summarizer is a one-shot call — no reasoning requested.
    None,
    &empty_headers(),
    async |_| Ok(()),
  ).await?;

  let ConversationMessage::Assistant { content, .. } = msg else { unreachable!() };
  Ok(content.trim().to_string())
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::game::module::locations::LocationsModule;

  #[test]
  fn fresh_session_seeds_module_state() {
    let session = SessionV2::default();
    for modid in session.modules.keys() {
      assert!(session.gamestate.get(modid.into()).is_some(), "module {modid} not seeded");
    }
    assert_eq!(session.turn_count(), 0);
    assert_eq!(session.total_turns, 0);
    assert!(!session.should_compress(50));
  }

  #[test]
  fn session_file_roundtrip() {
    let mut session = SessionV2::default();
    session.title = "The Test".to_string();
    session.exposition = "A premise.".to_string();
    session.total_turns = 7;
    session.snapshot.insert("memory".to_string(), serde_json::json!({"summary": "so far"}));
    session.turns = vec![TurnV2 {
      prompt: Some("look around".to_string()),
      ..Default::default()
    }];

    let json = serde_json::to_string(&session).unwrap();
    let restored: SessionV2 = serde_json::from_str(&json).unwrap();

    assert_eq!(restored.version, SessionV2::VERSION);
    assert_eq!(restored.id, session.id);
    assert_eq!(restored.title, "The Test");
    assert_eq!(restored.exposition, "A premise.");
    assert_eq!(restored.total_turns, 7);
    assert_eq!(restored.snapshot, session.snapshot);
    // TurnV2 contains ToolCalls, which carry no PartialEq — compare serialized.
    assert_eq!(
      serde_json::to_string(&restored.turns).unwrap(),
      serde_json::to_string(&session.turns).unwrap(),
    );
  }

  #[tokio::test]
  async fn import_export_roundtrip_and_collision() {
    let mut session = SessionV2::default();
    session.title = "Exported".to_string();
    session.exposition = "A premise.".to_string();
    session.total_turns = 3;
    let json = session.export_json().unwrap();

    // The story's file doesn't exist yet — the import keeps its ID and
    // persists it under that path.
    let imported = SessionV2::import_json(&json).await.unwrap();
    assert_eq!(imported.id, session.id);
    assert_eq!(imported.title, "Exported");
    assert_eq!(imported.total_turns, 3);
    assert!(imported.modules.contains_key("locations"));

    // A second import collides with the persisted copy — a fresh ID is
    // minted so the import never overwrites local data.
    let second = SessionV2::import_json(&json).await.unwrap();
    assert_ne!(second.id, session.id);

    SessionV2::delete(&imported.id).await.unwrap();
    SessionV2::delete(&second.id).await.unwrap();
  }

  #[test]
  fn session_rejects_wrong_version() {
    let json = r#"{"version": 1, "id": "x"}"#;
    assert!(serde_json::from_str::<SessionV2>(json).is_err());
  }

  #[test]
  fn compression_trigger_thresholds() {
    let mut session = SessionV2::default();
    session.turns = vec![TurnV2::default(); 100];
    assert!(!session.should_compress(0));
    assert!(!session.should_compress(50)); // exactly 2x — not over
    session.turns.push(TurnV2::default());
    assert!(session.should_compress(50)); // 101 > 100
    session.turns.truncate(99);
    assert!(session.should_compress(49));
  }

  #[test]
  fn deserialization_seeds_missing_default_modules() {
    // A session created before the locations module existed:
    let mut session = SessionV2::default();
    session.modules.remove(LocationsModule::ID);
    let json = serde_json::to_value(&session).unwrap();
    assert!(!json["modules"].as_object().unwrap().contains_key("locations"));

    let mut loaded: SessionV2 = serde_json::from_value(json).unwrap();
    loaded.seed_missing_modules();
    assert!(loaded.modules.contains_key("locations"));
  }

  #[tokio::test]
  async fn fork_truncates_and_keeps_anchor() {
    let mut session = SessionV2::default();
    session.turns = (0..10).map(|_| TurnV2::default()).collect();
    session.total_turns = 10;
    session.snapshot = gamestate_snapshot(&session).await;

    session.fork(4, &[]).await.unwrap();
    assert_eq!(session.turn_count(), 5);
    // Turns after the fork point leave the timeline: the total is rebased
    // so the compression offset stays exact.
    assert_eq!(session.total_turns, 5);
    assert_eq!(session.turn_offset(), 0);
  }

  #[test]
  fn turn_offset_counts_compressed_away_turns() {
    let mut session = SessionV2::default();
    assert_eq!(session.turn_offset(), 0);
    // 50 of 101 turns were compressed away into the rolling summary:
    session.total_turns = 101;
    session.turns = vec![TurnV2::default(); 51];
    assert_eq!(session.turn_count(), 51);
    assert_eq!(session.turn_offset(), 50);
  }

  #[tokio::test]
  async fn reset_turns_rebases_total_to_compression_offset() {
    let mut session = SessionV2::default();
    // 50 turns compressed away, 51 retained:
    session.total_turns = 101;
    session.turns = vec![TurnV2::default(); 51];
    session.snapshot = gamestate_snapshot(&session).await;

    session.reset_turns(&[]).await.unwrap();
    assert_eq!(session.turn_count(), 0);
    // The compressed-away turns stay counted (their summary survives the
    // reset in the snapshot); the regenerated turns count up from there.
    assert_eq!(session.total_turns, 50);
    assert_eq!(session.turn_offset(), 50);
  }

  #[tokio::test]
  async fn fork_rejects_out_of_window_index() {
    let mut session = SessionV2::default();
    session.turns = vec![TurnV2::default(); 3];
    assert!(session.fork(3, &[]).await.is_err());
    assert!(session.fork(100, &[]).await.is_err());
    assert_eq!(session.turn_count(), 3);
  }

  #[tokio::test]
  async fn fork_rebuilds_gamestate_from_replay() {
    let mut session = SessionV2::default();
    session.snapshot = gamestate_snapshot(&session).await;
    // A tool call recorded on turn 0 must be re-applied on rebuild.
    session.turns = vec![TurnV2 {
      prompt: Some("begin".to_string()),
      responses: vec![super::super::turns::AgentResponse {
        tool_calls: vec![kiruklaw_agent_loop::ToolCall {
          id: "tc1".to_string(),
          name: "story::begin_chapter".to_string(),
          arguments: r#"{"title":"Exodus"}"#.to_string(),
        }],
        tool_responses: vec![("tc1".to_string(), "Began a new chapter.".to_string())],
        ..Default::default()
      }],
      ..Default::default()
    }];
    session.total_turns = 1;

    session.rebuild_gamestate(&[]).await.unwrap();
    let story = StoryModule::read(&session.gamestate).await.unwrap();
    // The replayed call titled the bootstrapped first chapter and opened a
    // fresh stub.
    assert_eq!(story.chapters.len(), 2);
    assert_eq!(story.chapters[0].title, "Exodus");
    assert!(story.chapters[1].title.is_empty());
  }

  #[tokio::test]
  async fn pending_chapter_summaries_filters_and_caps() {
    let session = SessionV2::default();

    // Three closed chapters with recorded events (pending)...
    for title in ["One", "Two", "Three"] {
      story_tool(&session, "note_events", &format!(r#"{{"notes":"- event of {title}"}}"#)).await;
      story_tool(&session, "close_chapter_and_open_new", &format!(r#"{{"title":"{title}"}}"#)).await;
    }
    // ...plus a closed chapter without events (nothing to summarize).
    story_tool(&session, "close_chapter_and_open_new", r#"{"title":"Empty"}"#).await;

    // The active chapter is untitled and never pending.
    let pending = session.pending_chapter_summaries().await.unwrap();
    assert_eq!(pending.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![0, 1, 2]);

    // Chapters that already carry a summary are not pending.
    let view = session.gamestate.view("story".to_string());
    let mut chapters = StoryModule::read(&session.gamestate).await.unwrap().chapters;
    chapters[0].summary = "done".to_string();
    view.set(&["chapters".into()], &chapters).await.unwrap();
    let pending = session.pending_chapter_summaries().await.unwrap();
    assert_eq!(pending.iter().map(|(i, _)| *i).collect::<Vec<_>>(), vec![1, 2]);
  }

  #[tokio::test]
  async fn pending_chapter_summaries_caps_backlog() {
    let session = SessionV2::default();
    let view = session.gamestate.view("story".to_string());
    let chapters: Vec<ChapterV2> = (0..6).map(|i| ChapterV2 {
      title: format!("C{i}"),
      notes: "- e\n".to_string(),
      ..Default::default()
    }).collect();
    view.set(&["chapters".into()], &chapters).await.unwrap();

    let pending = session.pending_chapter_summaries().await.unwrap();
    assert_eq!(pending.len(), SessionV2::MAX_CHAPTER_SUMMARIES_PER_RUN);
  }

  #[tokio::test]
  async fn recorded_chapter_summaries_apply_and_persist_through_replay() {
    let mut session = SessionV2::default();
    // Snapshot anchors BEFORE the retained turn:
    session.snapshot = session.gamestate.snapshot().await;

    // The agent records events, then closes the chapter — the live gamestate
    // gains the titled chapter (as the agent loop would produce it):
    story_tool(&session, "note_events", r#"{"notes":"- met a merchant"}"#).await;
    story_tool(&session, "close_chapter_and_open_new", r#"{"title":"The Long Road"}"#).await;

    // The turn records the close tool call, as assimilation would:
    session.turns.push(TurnV2 {
      prompt: Some("go".to_string()),
      responses: vec![super::super::turns::AgentResponse {
        tool_calls: vec![kiruklaw_agent_loop::ToolCall {
          id: "tc1".to_string(),
          name: "story--close_chapter_and_open_new".to_string(),
          arguments: r#"{"title":"The Long Road"}"#.to_string(),
        }],
        tool_responses: vec![("tc1".to_string(), "Began a new chapter.".to_string())],
        ..Default::default()
      }],
      ..Default::default()
    });
    session.total_turns = 1;

    // Engine post-turn: the chapter summary is applied to the live gamestate
    // and recorded as an edit on the last turn.
    session.record_chapter_summaries(vec![(0, "The party met a merchant.".to_string())]).await;
    let story = StoryModule::read(&session.gamestate).await.unwrap();
    assert_eq!(story.chapters[0].summary, "The party met a merchant.");
    let turn = session.try_turn(session.turn_count() - 1).unwrap();
    assert_eq!(
      turn.edits,
      vec![(
        vec![
          "story".to_string(),
          "chapters".to_string(),
          "0".to_string(),
          "summary".to_string(),
        ],
        "The party met a merchant.".to_string(),
      )]
    );

    // Rebuilding the gamestate (load / fork) replays the close — whose state
    // effect resets the chapter's summary — and then re-applies the recorded
    // edit, restoring it.
    session.rebuild_gamestate(&[]).await.unwrap();
    let story = StoryModule::read(&session.gamestate).await.unwrap();
    assert_eq!(story.chapters.len(), 2);
    assert_eq!(story.chapters[0].title, "The Long Road");
    assert_eq!(story.chapters[0].summary, "The party met a merchant.");
    assert_eq!(story.chapters[1], ChapterV2::default());
  }

  #[tokio::test]
  async fn tool_dispatch_marks_module_dirty() {
    let session = SessionV2::default();
    // Consume the fresh-state dirty flag, then prove a dispatched tool call
    // re-dirties the module — the module-context cache refresh relies on it.
    assert!(session.gamestate.mark_clean("story".into()).unwrap());
    story_tool(&session, "note_events", r#"{"notes":"- met a merchant"}"#).await;
    assert!(session.gamestate.mark_clean("story".into()).unwrap());
  }

  /// Dispatch a story-module tool call through the public module handler,
  /// as the agent loop and replay would.
  async fn story_tool(session: &SessionV2, tool: &str, args: &str) {
    let module = session.module("story".into()).unwrap().clone();
    let ctx = session.gamestate.view("story".to_string());
    let response = module.handle(ctx, tool, args.to_string()).await;
    assert!(!response.starts_with("Error:"), "tool {tool} failed: {response}");
  }

  async fn gamestate_snapshot(session: &SessionV2) -> Snapshot {
    session.gamestate.snapshot().await
  }
}
