use kiruklaw_agent_loop::prompt::empty_headers;
use kiruklaw_agent_loop::{AgentToolset, ConversationMessage, prompt, toolset};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::game::engine::ModelProvider;
use crate::game::module::{GameStateView, GameplayModuleInitContext};
use crate::game::session::SessionMessageTag;
use crate::game::state::{GameState, ModuleState};
use crate::util::IntoKeypath;
use crate::util::prompting::{PromptFormatter, Promptify, PromptifyResult};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct PlayerModule {
  /// Player's starting apparel
  apparel: Option<String>,
}

impl PlayerModule {
  #[inline(always)]
  async fn get_opt_field(state: &ModuleState, keypath: PlayerKeypath) -> Option<String> {
    state.get(&keypath.into_keypath()).await.transpose().unwrap_or_default()
  }
}

impl super::IGameplayModule for PlayerModule {
  fn init(
    &self,
    ctx: &GameplayModuleInitContext<'_>,
    model: &impl ModelProvider,
  ) -> impl Future<Output = Result<(), EngineError>> {
    async move {
      if let Some(profile) = ctx.profile {
        let mut fields = profile.fields.clone();
        let model = model.get_model(crate::config::ModelPurpose::Suggestions);
        fields.insert("Name".to_string(), profile.name.clone());
        let (msg, _) = prompt::<SessionMessageTag>(
          &model,
          &[],
          &[
            ConversationMessage::system("Following is the user's RPG character profile. Please extract the player character's apparel as a short, comma-separated list.".to_string()).into(),
            ConversationMessage::user(fields.to_prompt()?).into(),
          ],
          None,
          &empty_headers(),
          async |_| Ok(()),
        ).await?;
        let ConversationMessage::Assistant { content, .. } = msg else { unreachable!() };
        ctx.state.set(&PlayerKeypath::Apparel.into_keypath(), &content.trim()).await?;
      }
      Ok(())
    }
  }

  fn context(&self, state: GameState, f: &mut PromptFormatter) -> impl Future<Output = PromptifyResult> {
    async move {
      let module = state.get(Self::ID.into()).expect("Missing player module state");
      let apparel = Self::get_opt_field(module, PlayerKeypath::Apparel)
        .await
        .unwrap_or_default();
      if !apparel.trim().is_empty() {
        f.titleline(2, "Player Character")?;
        f.write("Apparel: ")?;
        f.writeline(&apparel)?;
      }
      Ok(())
    }
  }
}

impl From<PlayerModule> for super::GameplayModule {
  fn from(value: PlayerModule) -> Self {
    Self::Player(value)
  }
}

#[toolset(strip_suffix = "module")]
impl AgentToolset<GameStateView> for PlayerModule {}

#[derive(Debug, Clone)]
enum PlayerKeypath {
  Apparel,
}

impl IntoKeypath for PlayerKeypath {
  fn iter_keypath(&self) -> impl Iterator<Item = std::borrow::Cow<'_, str>> {
    match self {
      Self::Apparel => std::iter::once("apparel".into()),
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::game::module::IGameplayModule;
  use crate::game::state::GameState;

  fn state() -> GameState {
    GameState::new(Default::default(), vec![PlayerModule::ID.to_string()], None).unwrap()
  }

  #[tokio::test]
  async fn context_renders_derived_apparel_only() {
    let state = state();
    state
      .view(PlayerModule::ID.to_string())
      .set(&PlayerKeypath::Apparel.into_keypath(), &"iron helmet, wool cloak")
      .await
      .unwrap();

    let mut f = PromptFormatter::new();
    PlayerModule::default().context(state, &mut f).await.unwrap();
    let text = f.finish();

    assert!(text.contains("# Player Character"));
    assert!(text.contains("Apparel: iron helmet, wool cloak"));
    // The raw profile never appears here — the engine renders it.
    assert!(!text.contains("Name:"));
  }

  #[tokio::test]
  async fn context_is_empty_without_apparel() {
    let mut f = PromptFormatter::new();
    PlayerModule::default().context(state(), &mut f).await.unwrap();
    assert!(f.finish().trim().is_empty());
  }
}
