use std::borrow::Cow;
use std::collections::HashMap;

use kiruklaw_agent_loop::{AgentToolset, Toolset};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::game::engine::ModelProvider;
use crate::game::profile::ProfileV1;
use crate::game::state::{GameState, GameStateView};
use crate::util::prompting::{PromptFormatter, PromptifyResult};

pub mod story;
pub mod npcs;
pub mod player;
pub mod locations;
pub mod quill;
pub mod time;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum GameplayModule {
  /// Story module provides authored events & trajectory planning,
  /// long-term memory (rolling story summary & agent-maintained chapter
  /// notes).
  Story(story::StoryModule),

  /// NPCs module provides persistency for NPCs
  Npcs(npcs::NpcsModule),

  /// Locations module provides persistency for locations (places of
  /// interest); planned to be augmented with traveling & navigation
  /// capabilities.
  Locations(locations::LocationsModule),

  /// Player module manages player-relevant state. Initial state
  /// is populated from profiles + story module.
  Player(player::PlayerModule),

  /// Custom module built from an interpreted Python-like script.
  Quill(quill::QuillModule),

  /// Standard & configurable time module.
  Time(time::TimeModule),
}

impl GameplayModule {
  /// Fresh instances of all existing gameplay modules, keyed by module ID.
  pub fn default_set() -> HashMap<String, GameplayModule> {
    HashMap::from([
      (story::StoryModule::ID.to_string(), GameplayModule::Story(Default::default())),
      (npcs::NpcsModule::ID.to_string(), GameplayModule::Npcs(Default::default())),
      (locations::LocationsModule::ID.to_string(), GameplayModule::Locations(Default::default())),
      (player::PlayerModule::ID.to_string(), GameplayModule::Player(Default::default())),
    ])
  }

  pub fn as_toolset(&self) -> &dyn AgentToolset<GameStateView> {
    match self {
      Self::Story(module)     => module,
      Self::Npcs(module)      => module,
      Self::Locations(module) => module,
      Self::Player(module)    => module,
      Self::Quill(module)     => module,
      Self::Time(module)      => module,
    }
  }

  pub fn id(&self) -> Cow<'_, str> {
    match self {
      Self::Story(_)      => Cow::Borrowed(story::StoryModule::ID),
      Self::Npcs(_)       => Cow::Borrowed(npcs::NpcsModule::ID),
      Self::Locations(_)  => Cow::Borrowed(locations::LocationsModule::ID),
      Self::Player(_)     => Cow::Borrowed(player::PlayerModule::ID),
      Self::Quill(module) => module.name(),
      Self::Time(_)       => Cow::Borrowed(time::TimeModule::ID),
    }
  }

  // FIXME: module initialization should happen on stories that have 0 turns
  pub async fn init(
    &self,
    ctx: &GameplayModuleInitContext<'_>,
    model_provider: &impl ModelProvider,
  ) -> Result<(), EngineError> {
    match self {
      Self::Locations(module) => module.init(ctx, model_provider).await,
      Self::Npcs(module)      => module.init(ctx, model_provider).await,
      Self::Player(module)    => module.init(ctx, model_provider).await,
      Self::Story(module)     => module.init(ctx, model_provider).await,
      Self::Quill(module)     => module.init(ctx, model_provider).await,
      Self::Time(module)      => module.init(ctx, model_provider).await,
    }
  }

  pub async fn handle(&self, ctx: GameStateView, tool_name: &str, args: String) -> String {
    self.as_toolset().handle(ctx, tool_name, args).await
  }

  /// Retrieve agentic context of this module as key => value pairs.
  pub async fn context(&self, state: GameState, f: &mut PromptFormatter) -> PromptifyResult {
    match self {
      Self::Story(module)     => module.context(state, f).await,
      Self::Npcs(module)      => module.context(state, f).await,
      Self::Locations(module) => module.context(state, f).await,
      Self::Player(module)    => module.context(state, f).await,
      Self::Quill(module)     => module.context(state, f).await,
      Self::Time(module)      => module.context(state, f).await,
    }
  }

  pub(crate) fn toolset(self) -> Toolset<GameStateView> {
    Toolset::Immutable(match self {
      Self::Npcs(module)      => Box::new(module),
      Self::Locations(module) => Box::new(module),
      Self::Player(module)    => Box::new(module),
      Self::Story(module)     => Box::new(module),
      Self::Quill(module)     => Box::new(module),
      Self::Time(module)      => Box::new(module),
    })
  }
}

pub trait IGameplayModule {
  /// Optional module initialization
  #[allow(unused)]
  fn init(
    &self,
    ctx: &GameplayModuleInitContext<'_>,
    model_provider: &impl ModelProvider,
  ) -> impl Future<Output = Result<(), EngineError>> {
    async { Ok(()) }
  }

  /// Optional module context writer
  #[allow(unused)]
  fn context(&self, state: GameState, f: &mut PromptFormatter) -> impl Future<Output = PromptifyResult> {
    async { Ok(()) }
  }
}

#[derive(Debug)]
pub struct GameplayModuleInitContext<'a> {
  pub state: GameStateView,
  pub profile: Option<&'a ProfileV1>,
}
