use std::path::PathBuf;

use exhaustive_map::Finite;
use kiruklaw_agent_loop::AgentLoop;
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::game::profile::ProfileV1;
use crate::game::state::GameStateView;
use crate::paths;
use crate::util::fs::{deserialize, serialize};
use crate::util::json::{json, JsonValue, SerdeJsonExt};

pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You are a Dungeon Master in a novel, modernized text adventure game session. \
Your objective is to guide the player through the story, managing your memory \
of events, updating the state of the player & NPCs, planning & tracking the \
timeline, and assuming the roles of NPCs in dialogs and interactions.

Maintain your long-term memory with the memory tools: note down important \
events of the current chapter as concise bullet points as they happen, and \
whenever the story reaches a significant shift in plot, location or cast, \
close the current chapter under a fitting title and begin a new one.

DO NOT ask the player what they want to do; it's superfluous.
AVOID speaking for the player. Limit it to insignificant actions such as \
looking around & noticing things or people.
NEVER plan in your response, ONLY in reasoning.
ALWAYS keep your responses short.
ALWAYS use tool calls to interact with the game engine's deterministic state \
and to retrieve necessary knowledge.
DO try to plan ahead using the Timeline. You do not need to tell the player \
what you're planning, keep it to reasoning only.
";

pub const DEFAULT_MAX_AGENT_STEPS: u8 = 10;
pub const DEFAULT_SUMMARY_THRESHOLD: usize = 15;
pub const DEFAULT_CONTEXT_LENGTH: u64 = 15000;

pub trait ConfigProvider {
  fn get_config(&self) -> &NovelCraftConfig;
  fn get_config_mut(&mut self) -> &mut NovelCraftConfig;

  /// Update the given `agent_loop` with values from this configuration.
  /// Model resolution happens per call via [`crate::game::engine::ModelProvider`]
  /// — the credentials of the [`Login`](ModelConfig::Login) variant are
  /// the provider's concern, not the loop's.
  fn contribute(&self, agent_loop: Option<&mut AgentLoop<GameStateView>>) {
    let Some(agent_loop) = agent_loop else { return };
    agent_loop.max_steps = self.get_config().max_agent_steps_or_default();
    agent_loop.persona =
      Some(self.get_config().system_prompt_or_default().to_string());
  }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NovelCraftConfig {
  /// Version of this configuration. Defaults to [`NovelCraftConfig::VERSION`]
  /// for config files predating the field.
  pub version: u8,
  /// Max agent loop steps. `None` falls back to
  /// [`DEFAULT_MAX_AGENT_STEPS`].
  #[serde(default)]
  pub max_agent_steps: Option<u8>,
  /// Persona/system prompt of the main dungeon master agent. `None` falls
  /// back to [`DEFAULT_SYSTEM_PROMPT`].
  #[serde(default)]
  pub system_prompt: Option<String>,
  /// Configured models by usage. `None` falls back to
  /// [`NovelCraftConfig::default_models`].
  #[serde(default)]
  pub models: Option<Models>,
  /// Rolling-summary compression threshold in turns. Once the retained
  /// short-term history exceeds twice this value, the oldest
  /// `summary_threshold` turns are compressed into the rolling summary.
  /// `None` falls back to [`DEFAULT_SUMMARY_THRESHOLD`].
  #[serde(default)]
  pub summary_threshold: Option<usize>,
  /// Assumed context window (in tokens) of the dungeon master model, used
  /// to render how much of the window the conversation is filling. The
  /// server does not report this portably, so it is set by hand. `None`
  /// falls back to [`DEFAULT_CONTEXT_LENGTH`].
  #[serde(default)]
  pub context_length: Option<u64>,
  /// User profiles. Defaults to an empty list for config files predating
  /// profiles.
  #[serde(default)]
  pub profiles: Vec<ProfileV1>,
  /// Active user profile ID.
  #[serde(default)]
  pub active_profile: Option<String>,
}

impl NovelCraftConfig {
  const VERSION: u8 = 2;

  pub async fn load_json() -> Result<JsonValue, EngineError> {
    Self::migrate(deserialize(&Self::default_path()?).await?)
  }

  /// Fold legacy config layouts into the current schema. Configs already
  /// carrying the current field shapes are left untouched.
  fn migrate(mut original: JsonValue) -> Result<JsonValue, EngineError> {
    let get_version = |json: &JsonValue| json
      .get("version")
      .and_then(|v| v.as_u64())
      // Legacy configs didn't feature any version field so we consider them v0
      .unwrap_or(0) as u8;
    let mut v = get_version(&original);
    while v != Self::VERSION {
      Self::migrate_step(&mut original, v)?;
      v = get_version(&original);
    }
    Ok(original)
  }

  fn migrate_step(original: &mut JsonValue, v: u8) -> Result<(), EngineError> {
    match v {
      0 => Self::migrate_v0(original),
      // v1 → v2: the engine fields became optional — a pure version bump,
      // existing v1 data deserializes unchanged.
      1 => Self::migrate_bump(original, 2),
      x if x > Self::VERSION =>
        Err(EngineError::Validation(format!("Unknown future version {v}, current is {}", Self::VERSION))),
      _ => Err(EngineError::Validation(format!("Invalid config version {v}"))),
    }
  }

  /// Pure version bump without any data transformation (used by backward
  /// compatible schema changes).
  fn migrate_bump(original: &mut JsonValue, version: u8) -> Result<(), EngineError> {
    let obj = original.as_object_mut()
      .ok_or_else(|| EngineError::illegal("config must be an object"))?;
    obj.insert("version".to_string(), json!(version));
    Ok(())
  }

  fn migrate_v0(original: &mut JsonValue) -> Result<(), EngineError> {
    // from v0 (legacy, no version in obj) to v1, the only change are models

    let obj = original.as_object_mut()
      .ok_or_else(|| EngineError::illegal("config must be an object"))?;

    match obj.get_mut("models") {
      Some(models) => {
        let models = models.as_object_mut()
          .ok_or(EngineError::illegal("invalid models config"))?;
        for model in models.values_mut() {
          model.get_str("type")
            .filter(|v| *v == "open_ai")
            .ok_or(EngineError::illegal("invalid ModelConfig type"))?;
          let new_conf = ModelConfig::OpenAiCompatible {
            base_url: model.get_str("base_url").unwrap_or("https://openrouter.ai/v1").to_string(),
            api_key: model.get_str("api_key").unwrap_or_default().to_string(),
            model: model.get_str("model").unwrap_or("google/gemma-4-26b-a4b-it").to_string(),
          };
          *model = serde_json::json!(new_conf);
        }
      }
      None => {
        let cfg = NovelCraftConfig::default();
        obj.insert("models".to_string(), json!(&cfg.models));
      }
    }
    obj.insert("version".to_string(), json!(1u8));
    Ok(())
  }

  pub async fn save(&self) -> Result<(), EngineError> {
    serialize(&Self::default_path()?, self).await
  }

  pub fn default_path() -> Result<PathBuf, EngineError> {
    Ok(paths::config_dir()?.join("config.json"))
  }

  /// Fill in any optional engine fields of this config that are `None`
  /// with the corresponding values from `other`. Fields already present
  /// on `self` win; `other`'s `None` values change nothing. The
  /// non-optional fields (`version`, `profiles`, `active_profile`) are
  /// left untouched.
  pub fn merge(&mut self, other: &NovelCraftConfig) {
    if self.max_agent_steps.is_none() {
      self.max_agent_steps = other.max_agent_steps;
    }
    if self.system_prompt.is_none() {
      self.system_prompt = other.system_prompt.clone();
    }
    if self.models.is_none() {
      self.models = other.models.clone();
    }
    if self.summary_threshold.is_none() {
      self.summary_threshold = other.summary_threshold;
    }
    if self.context_length.is_none() {
      self.context_length = other.context_length;
    }
  }

  /// The default model configuration, used to seed fresh configs and to
  /// resolve a `None` [`NovelCraftConfig::models`].
  pub fn default_models() -> Models {
    Models::from_fn(|key| {
      match key {
        ModelPurpose::DungeonMaster => ModelConfig::login("deepseek/deepseek-v4.1-flash"),
        ModelPurpose::Suggestions => ModelConfig::login("google/gemma-4-26b-a4b-it"),
        ModelPurpose::Summarizer => ModelConfig::login("google/gemma-4-26b-a4b-it"),
      }
    })
  }

  /// Configured max agent loop steps, or [`DEFAULT_MAX_AGENT_STEPS`].
  pub fn max_agent_steps_or_default(&self) -> u8 {
    self.max_agent_steps.unwrap_or(DEFAULT_MAX_AGENT_STEPS)
  }

  /// Configured persona/system prompt of the dungeon master agent, or
  /// [`DEFAULT_SYSTEM_PROMPT`].
  pub fn system_prompt_or_default(&self) -> &str {
    self.system_prompt.as_deref().unwrap_or(DEFAULT_SYSTEM_PROMPT)
  }

  /// Configured models, or [`NovelCraftConfig::default_models`].
  pub fn models_or_default(&self) -> Models {
    self.models.clone().unwrap_or_else(Self::default_models)
  }

  /// Configured rolling-summary compression threshold, or
  /// [`DEFAULT_SUMMARY_THRESHOLD`].
  pub fn summary_threshold_or_default(&self) -> usize {
    self.summary_threshold.unwrap_or(DEFAULT_SUMMARY_THRESHOLD)
  }

  /// Configured context window (in tokens) of the dungeon master model,
  /// or [`DEFAULT_CONTEXT_LENGTH`].
  pub fn context_length_or_default(&self) -> u64 {
    self.context_length.unwrap_or(DEFAULT_CONTEXT_LENGTH)
  }
}

impl Default for NovelCraftConfig {
  fn default() -> Self {
    Self {
      version: Self::VERSION,
      max_agent_steps: Some(DEFAULT_MAX_AGENT_STEPS),
      system_prompt: Some(DEFAULT_SYSTEM_PROMPT.trim().to_string()),
      models: Some(Self::default_models()),
      summary_threshold: Some(DEFAULT_SUMMARY_THRESHOLD),
      context_length: Some(DEFAULT_CONTEXT_LENGTH),
      profiles: vec![],
      active_profile: None,
    }
  }
}

impl ConfigProvider for NovelCraftConfig {
  fn get_config(&self) -> &NovelCraftConfig {
    self
  }
  fn get_config_mut(&mut self) -> &mut NovelCraftConfig {
    self
  }
}

#[derive(Debug, Copy, Clone, PartialEq, Finite, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelPurpose {
  DungeonMaster,
  Suggestions,
  Summarizer,
}

impl ModelPurpose {
  pub fn as_str(&self) -> &'static str {
    match self {
      Self::DungeonMaster => "Dungeon Master",
      Self::Suggestions => "Suggestions",
      Self::Summarizer => "Summarizer",
    }
  }
}

pub type Models = exhaustive_map::ExhaustiveMap<ModelPurpose, ModelConfig>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ModelConfig {
  Login {
    model: String,
  },
  OpenAiCompatible {
    base_url: String,
    api_key: String,
    model: String,
  },
}

impl ModelConfig {
  pub fn login(model: impl Into<String>) -> Self {
    Self::Login { model: model.into() }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  /// A v0 (legacy) config: kiruklaw's internally-tagged model entries
  /// (`{"type": "open_ai", ...}`), no `version` field, plus a GUI-era
  /// unknown field — all rewritten into the current schema.
  #[test]
  fn migrate_v0_rewrites_legacy_models() {
    let legacy = serde_json::json!({
      "max_agent_steps": 10,
      "system_prompt": "persona",
      "models": {
        "dungeon_master": {
          "type": "open_ai",
          "base_url": "http://localhost:8888/v1",
          "api_key": "sk-test",
          "model": "test-model"
        },
        "suggestions": { "type": "open_ai", "base_url": "x", "api_key": "", "model": "m" },
        "summarizer": { "type": "open_ai", "base_url": "x", "api_key": "", "model": "m" }
      },
      "onboarded": true
    });

    let migrated = NovelCraftConfig::migrate(legacy).unwrap();
    let config: NovelCraftConfig = serde_json::from_value(migrated).unwrap();

    assert_eq!(config.version, NovelCraftConfig::VERSION);
    let models = config.models.unwrap();
    assert_eq!(
      models[ModelPurpose::DungeonMaster],
      ModelConfig::OpenAiCompatible {
        base_url: "http://localhost:8888/v1".to_string(),
        api_key: "sk-test".to_string(),
        model: "test-model".to_string(),
      }
    );
    assert_eq!(
      models[ModelPurpose::Summarizer],
      ModelConfig::OpenAiCompatible {
        base_url: "x".to_string(),
        api_key: String::new(),
        model: "m".to_string(),
      }
    );
  }

  /// A legacy config without a `models` map is seeded with the module
  /// defaults (hosted inference on the default model) and bumped to the
  /// current version.
  #[test]
  fn migrate_v0_seeds_missing_models() {
    let legacy = serde_json::json!({
      "max_agent_steps": 10,
      "system_prompt": "persona"
    });

    let migrated = NovelCraftConfig::migrate(legacy).unwrap();
    let config: NovelCraftConfig = serde_json::from_value(migrated).unwrap();

    assert_eq!(config.version, NovelCraftConfig::VERSION);
    let defaults = NovelCraftConfig::default_models();
    assert_eq!(config.models, Some(defaults));
  }

  /// A current-version config passes through the migration untouched —
  /// its internally-tagged model entries deserialize as-is.
  #[test]
  fn migrate_leaves_current_configs_untouched() {
    let raw = serde_json::json!({
      "version": 1,
      "max_agent_steps": 10,
      "system_prompt": "persona",
      "models": {
        "dungeon_master": { "type": "Login", "model": "hosted-model" },
        "suggestions": { "type": "Login", "model": "hosted-model" },
        "summarizer": {
          "type": "OpenAiCompatible", "base_url": "x", "api_key": "", "model": "m"
        }
      },
      "summary_threshold": 50,
      "context_length": 8192,
      "profiles": [],
      "active_profile": null
    });

    let migrated = NovelCraftConfig::migrate(raw).unwrap();
    let config: NovelCraftConfig = serde_json::from_value(migrated).unwrap();

    let models = config.models.unwrap();
    assert_eq!(
      models[ModelPurpose::DungeonMaster],
      ModelConfig::Login { model: "hosted-model".to_string() }
    );
    assert_eq!(
      models[ModelPurpose::Summarizer],
      ModelConfig::OpenAiCompatible {
        base_url: "x".to_string(),
        api_key: String::new(),
        model: "m".to_string(),
      }
    );
  }

  /// Config files from a future version are rejected outright.
  #[test]
  fn migrate_rejects_future_versions() {
    let future = serde_json::json!({
      "version": NovelCraftConfig::VERSION + 1,
      "max_agent_steps": 10,
      "system_prompt": "persona",
      "models": {}
    });

    assert!(NovelCraftConfig::migrate(future).is_err());
  }

  /// A legacy model entry with an unexpected tag aborts the migration —
  /// the config is considered manually corrupted.
  #[test]
  fn migrate_v0_rejects_unknown_model_types() {
    let legacy = serde_json::json!({
      "max_agent_steps": 10,
      "system_prompt": "persona",
      "models": {
        "dungeon_master": { "type": "garbage", "model": "m" },
        "suggestions": { "type": "open_ai", "base_url": "x", "api_key": "", "model": "m" },
        "summarizer": { "type": "open_ai", "base_url": "x", "api_key": "", "model": "m" }
      }
    });

    assert!(NovelCraftConfig::migrate(legacy).is_err());
  }

  /// A config omitting the optional engine fields deserializes to `None`
  /// placeholders — the engine resolves them against the defaults.
  #[test]
  fn deserializes_partial_configs() {
    let raw = serde_json::json!({ "version": NovelCraftConfig::VERSION });

    let config: NovelCraftConfig = serde_json::from_value(raw).unwrap();

    assert_eq!(config.max_agent_steps, None);
    assert_eq!(config.system_prompt, None);
    assert_eq!(config.models, None);
    assert_eq!(config.summary_threshold, None);
    assert_eq!(config.context_length, None);
    assert_eq!(config.profiles, Vec::new());
    assert_eq!(config.active_profile, None);

    // The resolvers fill the gaps with the compiled-in defaults.
    assert_eq!(config.max_agent_steps_or_default(), DEFAULT_MAX_AGENT_STEPS);
    assert_eq!(config.system_prompt_or_default(), DEFAULT_SYSTEM_PROMPT);
    assert_eq!(config.models_or_default(), NovelCraftConfig::default_models());
    assert_eq!(
      config.summary_threshold_or_default(),
      DEFAULT_SUMMARY_THRESHOLD
    );
    assert_eq!(config.context_length_or_default(), DEFAULT_CONTEXT_LENGTH);
  }

  /// `merge` fills every `None` field of the target from the source.
  #[test]
  fn merge_fills_missing_fields() {
    let mut partial: NovelCraftConfig =
      serde_json::from_value(serde_json::json!({ "version": NovelCraftConfig::VERSION })).unwrap();
    let filled = NovelCraftConfig::default();

    partial.merge(&filled);

    assert_eq!(partial.version, filled.version);
    assert_eq!(partial.max_agent_steps, filled.max_agent_steps);
    assert_eq!(partial.system_prompt, filled.system_prompt);
    assert_eq!(partial.models, filled.models);
    assert_eq!(partial.summary_threshold, filled.summary_threshold);
    assert_eq!(partial.context_length, filled.context_length);
    assert_eq!(partial.profiles, filled.profiles);
    assert_eq!(partial.active_profile, filled.active_profile);
  }

  /// `merge` keeps fields already present on the target — `other` only
  /// contributes to `None` fields, and its `None` values change nothing.
  #[test]
  fn merge_keeps_present_fields() {
    let mut config = NovelCraftConfig::default();
    config.max_agent_steps = Some(42);
    config.summary_threshold = Some(7);
    config.context_length = None;

    let mut other = NovelCraftConfig::default();
    other.max_agent_steps = Some(1);
    other.system_prompt = Some("other persona".to_string());
    other.models = None;
    other.summary_threshold = Some(1);
    other.context_length = Some(999);

    config.merge(&other);

    // Fields already set on `self` win over `other`'s values…
    assert_eq!(config.max_agent_steps, Some(42));
    assert_eq!(config.summary_threshold, Some(7));
    assert_eq!(
      config.system_prompt,
      Some(DEFAULT_SYSTEM_PROMPT.trim().to_string())
    );
    // …are filled from `other` when `self` is `None`…
    assert_eq!(config.context_length, Some(999));
    // …and `other`'s `None` values leave `self` untouched.
    assert_eq!(config.models, Some(NovelCraftConfig::default_models()));
  }
}
