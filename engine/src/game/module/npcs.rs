use std::collections::{BTreeMap, HashMap};

use itertools::Itertools;
use kiruklaw_agent_loop::{AgentToolset, toolset};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::game::module::GameStateView;
use crate::game::state::GameState;
use crate::markdown::BulletList;
use crate::util::prompting::{PromptFormatter, PromptifyResult};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NpcsModule {}

impl NpcsModule {
  /// Assemble NPCs from the raw state map, keyed & ordered by their state
  /// key (the unique ID). Names fall back to the state key when unset —
  /// entries recorded before the unique-ID scheme are keyed by name.
  fn assemble(raw: HashMap<String, NpcDescriptor>) -> BTreeMap<String, NpcDescriptor> {
    raw
      .into_iter()
      .filter(|(key, _)| !key.trim().is_empty())
      .map(|(key, mut npc)| {
        if npc.name.trim().is_empty() {
          npc.name = key.clone();
        }
        (key, npc)
      })
      .collect()
  }

  /// Read all NPCs tracked in this module's gamestate, keyed & ordered by
  /// their unique ID.
  async fn read(state: &GameState) -> Result<BTreeMap<String, NpcDescriptor>, EngineError> {
    let Some(module) = state.get(&Self::id()) else {
      return Ok(Default::default());
    };
    Ok(Self::assemble(module.get_all().await?))
  }

  /// Read all NPCs from a tool context view, keyed & ordered by their
  /// unique ID.
  async fn read_view(view: &GameStateView) -> Result<BTreeMap<String, NpcDescriptor>, EngineError> {
    Ok(Self::assemble(view.get_all().await?))
  }

  /// Derive the next unique NPC ID (`npc-{n}`) from the existing state
  /// keys. Deterministic by construction: replaying a session re-dispatches
  /// recorded tool calls, which must regenerate the very same IDs — random
  /// IDs would diverge from those the agent recorded in follow-up calls.
  fn next_id(existing: impl Iterator<Item = String>) -> String {
    let max = existing
      .filter_map(|key| key.strip_prefix("npc-")?.parse::<u64>().ok())
      .max()
      .unwrap_or(0);
    format!("npc-{}", max + 1)
  }

  pub async fn context(&self, state: GameState, f: &mut PromptFormatter) -> PromptifyResult {
    let npcs = Self::read(&state)
      .await
      .map_err(|err| crate::util::prompting::PromptifyError::generic(err.to_string()))?;
    if npcs.is_empty() {
      return Ok(());
    }

    f.titleline(2, "NPCs")?;
    for (key, npc) in &npcs {
      f.titleline(3, &npc.name)?;
      f.writeline(&format!("Unique ID: {key}"))?;

      if !npc.personality.trim().is_empty() {
        f.write("Personality: ")?;
        f.writeline(&npc.personality)?;
      }

      if !npc.physique.trim().is_empty() {
        f.write("Physique: ")?;
        f.writeline(&npc.physique)?;
      }

      if !npc.apparel.trim().is_empty() {
        f.write("Apparel: ")?;
        f.writeline(&npc.apparel)?;
      }
    }

    Ok(())
  }
}

/// Normalize raw tool input into note items: trimmed, `- ` prefixes and
/// bare dashes stripped, empty lines dropped.
pub(crate) fn normalize_notes(note: &str) -> Vec<String> {
  note
    .lines()
    .map(str::trim)
    .filter(|line| !line.is_empty())
    .map(|line| line.strip_prefix("- ").map(str::trim).unwrap_or(line))
    .filter(|line| !line.is_empty() && *line != "-")
    .map(str::to_string)
    .collect()
}

#[toolset(strip_suffix = "module")]
impl AgentToolset<GameStateView> for NpcsModule {
  /// Register a NEW character in the story and obtain their unique ID.
  /// NPCs are singular characters only — NEVER register groups, pairs or
  /// crowds; each noteworthy character gets their own entry. Fails if a
  /// character with this name is already tracked — use `update_npc` to
  /// refine an existing one instead. Provide whatever details are currently
  /// known; missing details can be filled in later via `update_npc` as the
  /// story reveals them.
  /// @name Full name of the character to add.
  /// @personality Personality of this character, including favorites & despised. Leave empty if not yet known.
  /// @physique Physique of this character, excluding apparel & equipment. Leave empty if not yet known.
  /// @apparel Apparel and/or equipment of this character, as comma-separated list preferably. Leave empty if not yet known.
  async fn add_npc(
    &self,
    state: GameStateView,
    name: String,
    personality: String,
    physique: String,
    apparel: String,
  ) -> anyhow::Result<String> {
    let name = name.trim().to_string();
    if name.is_empty() {
      return Err(EngineError::validation("npc name must not be empty").into());
    }

    let npcs = Self::read_view(&state).await?;
    let name_lower = name.to_lowercase();
    for (key, npc) in &npcs {
      if npc.name.trim().to_lowercase() == name_lower {
        return Err(EngineError::validation(format!(
          "an npc named {name} already exists (unique ID: {key}) - use update_npc to refine them instead"
        )).into());
      }
    }

    let id = Self::next_id(npcs.into_keys());
    state.set(&[id.clone(), "name".to_string()], &name).await?;
    for (field, value) in [
      ("personality", personality),
      ("physique", physique),
      ("apparel", apparel),
    ] {
      let value = value.trim();
      if value.is_empty() {
        continue;
      }
      state.set(&[id.clone(), field.to_string()], &value).await?;
    }

    Ok(format!("Npc {name} added to the story (unique ID: {id})"))
  }

  /// Update an EXISTING character by their unique ID: refine known details
  /// or rename them (e.g. when a placeholder-named character reveals their
  /// actual name). Fails if no character with this unique ID is tracked —
  /// use `add_npc` for new characters. Only the provided, non-empty fields
  /// are changed; omitted or empty fields keep their currently known
  /// values. The unique ID never changes — not even on rename. Notes are
  /// managed separately via `add_note` / `remove_note`.
  /// @key Unique ID of the character to update, as returned by add_npc & shown in context.
  /// @name New full name to rename the character to. Omit or leave empty to keep the current name.
  /// @personality New personality of this character. Omit or leave empty to keep the currently known personality.
  /// @physique New physique of this character. Omit or leave empty to keep the currently known physique.
  /// @apparel New apparel and/or equipment of this character, as comma-separated list preferably. Omit or leave empty to keep the currently known apparel.
  async fn update_npc(
    &self,
    state: GameStateView,
    key: String,
    name: Option<String>,
    personality: Option<String>,
    physique: Option<String>,
    apparel: Option<String>,
  ) -> anyhow::Result<String> {
    let key = key.trim().to_string();
    if key.is_empty() {
      return Err(EngineError::validation("npc ID must not be empty").into());
    }

    let descriptor = state
      .get::<NpcDescriptor>(&Self::ID.to_string(), std::slice::from_ref(&key))
      .await
      .transpose()?
      .ok_or_else(|| EngineError::not_found(format!("no npc with unique ID {key}")))?;
    let current_name = if descriptor.name.trim().is_empty() {
      key.clone()
    } else {
      descriptor.name.trim().to_string()
    };

    // Renaming rewrites the `name` field; the unique ID (state key) is stable.
    let new_name = name
      .as_deref()
      .map(str::trim)
      .filter(|n| !n.is_empty() && *n != current_name)
      .map(str::to_string);
    if let Some(new_name) = &new_name {
      for (other_key, npc) in &Self::read_view(&state).await? {
        if *other_key != key && npc.name.trim().to_lowercase() == new_name.to_lowercase() {
          return Err(EngineError::validation(format!(
            "an npc named {new_name} already exists (unique ID: {other_key})"
          )).into());
        }
      }
      state.set(&[key.clone(), "name".to_string()], new_name).await?;
    }

    let mut updates: Vec<(&str, String)> = Vec::new();
    for (field, value) in [
      ("personality", personality),
      ("physique", physique),
      ("apparel", apparel),
    ] {
      let Some(value) = value else { continue };
      let value = value.trim();
      if value.is_empty() {
        continue;
      }
      updates.push((field, value.to_string()));
    }

    if new_name.is_none() && updates.is_empty() {
      return Err(EngineError::validation(format!(
        "no updates provided for npc {current_name} ({key}): provide at least one of name, personality, physique or apparel"
      )).into());
    }

    for (field, value) in &updates {
      state.set(&[key.clone(), field.to_string()], value).await?;
    }

    match (&new_name, updates.is_empty()) {
      (Some(new_name), true) => Ok(format!("Npc {current_name} renamed to {new_name} (unique ID: {key}).")),
      (Some(new_name), false) => Ok(format!("Npc {current_name} renamed to {new_name} and updated (unique ID: {key}).")),
      (None, _) => Ok(format!("Npc {current_name} updated.")),
    }
  }

  /// Add a new NPC to the story or refine an existing one. NPCs are
  /// singular characters only — never register groups, pairs or crowds;
  /// each noteworthy character gets their own entry. Only fields with
  /// non-empty values are written — already known details are never erased
  /// by omitting them. Call this whenever a new character appears or you
  /// learn/refine something about an existing one.
  /// @name Full name of the character to add or update.
  /// @personality Personality of this character, including favorites & despised. Leave empty to keep the currently known personality.
  /// @physique Physique of this character, excluding apparel & equipment. Leave empty to keep the currently known physique.
  /// @apparel Apparel and/or equipment of this character, as comma-separated list preferably. Leave empty to keep the currently known apparel.
  /// @deprecated LLMs are really bad with knowing when to insert or update
  #[tool(hidden)]
  async fn upsert_npc(
    &self,
    state: GameStateView,
    name: String,
    personality: String,
    physique: String,
    apparel: String,
  ) -> anyhow::Result<String> {
    let name = name.trim().to_string();
    if name.is_empty() {
      return Err(EngineError::validation("npc name must not be empty").into());
    }

    let existed = state
      .get::<serde_json::Value>(&Self::ID.to_string(), std::slice::from_ref(&name))
      .await
      .transpose()?
      .is_some();

    let mut provided = false;
    for (field, value) in [
      ("personality", personality),
      ("physique", physique),
      ("apparel", apparel),
    ] {
      let value = value.trim();
      if value.is_empty() {
        continue;
      }
      provided = true;
      state.set(&[name.clone(), field.to_string()], &value).await?;
    }

    if !provided {
      return Err(EngineError::validation(format!(
        "no details provided for npc {name}: at least one of personality, physique or apparel is required"
      )).into());
    }

    if existed {
      Ok(format!("Npc {name} updated."))
    } else {
      Ok(format!("Npc {name} added to the story."))
    }
  }

  /// Add a concise bullet point to the named NPC's notes. Use this to
  /// record noteworthy facts about the character as the story reveals
  /// them. ONLY record notes pertaining to the character themselves,
  /// NOT their interactions with other characters or the player!
  /// @key Unique ID of the NPC to whom to add this note.
  /// @note The concise note to add. Multiple notes may be separated by newlines.
  async fn add_note(
    &self,
    state: GameStateView,
    #[tool(alias = "name")]
    key: String,
    note: String,
  ) -> anyhow::Result<String> {
    let key = key.trim().to_string();
    if key.is_empty() {
      return Err(EngineError::validation("npc ID must not be empty").into());
    }
    if !Self::read_view(&state).await?.contains_key(&key) {
      return Err(EngineError::not_found(format!("no npc with unique ID {key}")).into());
    }
    let items = normalize_notes(&note);
    if items.is_empty() {
      return Err(EngineError::validation("note must not be empty").into());
    }

    let keypath = Keypath::Notes(key.clone()).into_keypath();
    let existing = state
      .get::<String>(&Self::ID.to_string(), &keypath)
      .await
      .transpose()?
      .unwrap_or_default();
    let mut list = BulletList::parse(&existing)?;
    list.0.extend(items);

    state.set(&keypath, &list.to_string()).await?;
    Ok(format!("Note added to NPC {key}."))
  }

  /// Remove one or more notes from the named NPC by their indexex within
  /// the list.
  /// @key Unique ID of the NPC whose note to remove.
  /// @index Array of indexes of notes to remove.
  async fn remove_note(
    &self,
    state: GameStateView,
    #[tool(alias = "name")]
    key: String,
    indexes: Vec<usize>,
  ) -> anyhow::Result<String> {
    let key = key.trim().to_string();
    if key.is_empty() {
      return Err(EngineError::validation("npc ID must not be empty").into());
    }
    if !Self::read_view(&state).await?.contains_key(&key) {
      return Err(EngineError::not_found(format!("no npc with unique ID {key}")).into());
    }
    if indexes.is_empty() {
      return Err(EngineError::validation("indexes array must not be empty").into());
    }

    let keypath = Keypath::Notes(key.clone()).into_keypath();
    let existing = state
      .get::<String>(&Self::ID.to_string(), &keypath)
      .await
      .transpose()?
      .unwrap_or_default();
    let mut list = BulletList::parse(&existing)?;

    let indexes: Vec<usize> = indexes
      .into_iter()
      .filter(|i| *i < list.len())
      .sorted()
      .rev()
      .collect();
    if indexes.is_empty() {
      return Ok("No matching note".to_string());
    }

    for i in &indexes {
      list.0.remove(*i);
    }

    state.set(&keypath, &list.to_string()).await?;
    Ok(format!("Removed {} note(s) from {key}.", indexes.len()))
  }

  /// Get the detail notes associated with the NPC identified by the given key.
  /// @key Unique identifier of the NPC.
  async fn get_notes(&self, state: GameStateView, key: String) -> anyhow::Result<String> {
    let descriptor: NpcDescriptor = state
      .get(&Self::id(), std::slice::from_ref(&key))
      .await
      .transpose()?
      .ok_or_else(|| anyhow::anyhow!("NPC {key} not found"))?;
    Ok(format!("NPC {} (ID {}) notes:\n{}", descriptor.name, key, descriptor.notes))
  }

  /// Rename an existing NPC, moving all of their known details to the new
  /// name. Use this once a placeholder-named character reveals their actual
  /// name.
  /// @old_name Current name of the NPC.
  /// @new_name The NPC's new full name.
  /// @deprecated as it is now just part of [Self::update_npc].
  #[tool(hidden)]
  async fn rename_npc(
    &self,
    state: GameStateView,
    old_name: String,
    new_name: String,
  ) -> anyhow::Result<String> {
    let old_name = old_name.trim().to_string();
    let new_name = new_name.trim().to_string();
    if old_name.is_empty() || new_name.is_empty() {
      return Err(EngineError::validation("npc names must not be empty").into());
    }
    if old_name == new_name {
      return Ok(format!("Npc {old_name} keeps their name."));
    }

    let Some(descriptor) = state
      .get::<serde_json::Value>(&Self::ID.to_string(), std::slice::from_ref(&old_name))
      .await
      .transpose()?
    else {
      return Err(EngineError::not_found(format!("no npc named {old_name}")).into());
    };
    if state
      .get::<serde_json::Value>(&Self::ID.to_string(), std::slice::from_ref(&new_name))
      .await
      .transpose()?
      .is_some()
    {
      return Err(EngineError::validation(format!("an npc named {new_name} already exists")).into());
    }

    state.set(std::slice::from_ref(&new_name), &descriptor).await?;
    state.remove(std::slice::from_ref(&old_name)).await?;
    Ok(format!("Npc {old_name} renamed to {new_name}."))
  }

  /// Update the named NPC's apparel.
  /// @name Name of the NPC whose apparel to update.
  /// @apparel Comma-separated list of apparel items.
  /// @deprecated as it is now just part of [Self::update_npc].
  #[tool(hidden)]
  async fn update_apparel(
    &self,
    state: GameStateView,
    name: String,
    apparel: String,
  ) -> anyhow::Result<String> {
    state.set(&Keypath::Apparel(name.clone()).into_keypath(), &apparel).await?;
    Ok(format!("Apparel of {name} successfully updated."))
  }
}

impl From<NpcsModule> for super::GameplayModule {
  fn from(value: NpcsModule) -> Self {
    Self::Npcs(value)
  }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct NpcDescriptor {
  /// Full name of this character. Rewritten on rename (update_npc); the
  /// state key (the unique ID) never changes.
  #[serde(default)]
  pub name: String,
  /// Personality of this character, including favorites & despised.
  #[serde(default)]
  pub personality: String,
  /// Physique of this character, excluding apparel & equipment.
  #[serde(default)]
  pub physique: String,
  /// Apparel and/or equipment of this character, as comma-separated list preferably.
  #[serde(default)]
  pub apparel: String,
  /// Concise bullet points of noteworthy facts about this character.
  #[serde(default)]
  pub notes: String,
}

#[derive(Debug, Clone)]
enum Keypath {
  Apparel(String),
  Notes(String),
}

impl Keypath {
  fn into_keypath(self) -> Vec<String> {
    match self {
      Self::Apparel(name) => vec![name, "apparel".to_string()],
      Self::Notes(name) => vec![name, "notes".to_string()],
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::game::state::GameState;

  fn state() -> GameState {
    GameState::new(Default::default(), vec![NpcsModule::ID.to_string()], None).unwrap()
  }

  #[tokio::test]
  async fn upsert_creates_then_refines() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();

    let msg = module
      .upsert_npc(
        view.clone(),
        "Mira".to_string(),
        "warm & wry".to_string(),
        String::new(),
        "travel cloak".to_string(),
      )
      .await
      .unwrap();
    assert!(msg.contains("added"));

    let npcs = NpcsModule::read(&state).await.unwrap();
    let mira = npcs.get("Mira").unwrap();
    assert_eq!(mira.personality, "warm & wry");
    assert_eq!(mira.physique, "");
    assert_eq!(mira.apparel, "travel cloak");

    // Refining with only a physique preserves the other fields.
    let msg = module
      .upsert_npc(
        view,
        "Mira".to_string(),
        String::new(),
        "tall & wiry".to_string(),
        String::new(),
      )
      .await
      .unwrap();
    assert!(msg.contains("updated"));

    let npcs = NpcsModule::read(&state).await.unwrap();
    let mira = npcs.get("Mira").unwrap();
    assert_eq!(mira.personality, "warm & wry");
    assert_eq!(mira.physique, "tall & wiry");
    assert_eq!(mira.apparel, "travel cloak");
  }

  #[tokio::test]
  async fn upsert_rejects_empty_name() {
    let module = NpcsModule::default();
    let view = state().view(NpcsModule::ID.to_string());
    assert!(
      module
        .upsert_npc(view, "  ".to_string(), "x".to_string(), String::new(), String::new())
        .await
        .is_err()
    );
  }

  #[tokio::test]
  async fn rename_npc_moves_all_details() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();

    module
      .upsert_npc(
        view.clone(),
        "Blonde Student".to_string(),
        "studious".to_string(),
        String::new(),
        "college outfit".to_string(),
      )
      .await
      .unwrap();
    module
      .add_note(view.clone(), "Blonde Student".to_string(), "sits by the window".to_string())
      .await
      .unwrap();

    let msg = module
      .rename_npc(view.clone(), "Blonde Student".to_string(), "Clara Voss".to_string())
      .await
      .unwrap();
    assert!(msg.contains("renamed"));

    let npcs = NpcsModule::read(&state).await.unwrap();
    assert!(npcs.get("Blonde Student").is_none());
    let clara = npcs.get("Clara Voss").unwrap();
    assert_eq!(clara.personality, "studious");
    assert_eq!(clara.apparel, "college outfit");
    assert!(clara.notes.contains("sits by the window"));
  }

  #[tokio::test]
  async fn rename_npc_validates() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();
    module
      .upsert_npc(view.clone(), "Mira".to_string(), "wry".to_string(), String::new(), String::new())
      .await
      .unwrap();
    module
      .upsert_npc(view.clone(), "Bo".to_string(), "quiet".to_string(), String::new(), String::new())
      .await
      .unwrap();

    // Unknown old name:
    assert!(
      module
        .rename_npc(view.clone(), "Nobody".to_string(), "Someone".to_string())
        .await
        .is_err()
    );
    // New name already taken:
    assert!(
      module
        .rename_npc(view.clone(), "Mira".to_string(), "Bo".to_string())
        .await
        .is_err()
    );
    // Empty names:
    assert!(
      module
        .rename_npc(view.clone(), String::new(), "Someone".to_string())
        .await
        .is_err()
    );
    // A same-name rename is a friendly no-op:
    assert!(
      module
        .rename_npc(view, "Mira".to_string(), "Mira".to_string())
        .await
        .is_ok()
    );

    // Nothing changed overall:
    let npcs = NpcsModule::read(&state).await.unwrap();
    assert_eq!(npcs.len(), 2);
    assert!(npcs.contains_key("Mira"));
    assert!(npcs.contains_key("Bo"));
  }

  #[tokio::test]
  async fn upsert_rejects_fully_empty() {
    let module = NpcsModule::default();
    let view = state().view(NpcsModule::ID.to_string());
    assert!(
      module
        .upsert_npc(view, "Mira".to_string(), String::new(), String::new(), String::new())
        .await
        .is_err()
    );
    assert!(NpcsModule::read(&state()).await.unwrap().is_empty());
  }

  #[tokio::test]
  async fn context_renders_npcs_from_state() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    NpcsModule::default()
      .update_apparel(view, "Bo".to_string(), "leather vest".to_string())
      .await
      .unwrap();

    let mut f = PromptFormatter::new();
    NpcsModule::default().context(state, &mut f).await.unwrap();
    let text = f.finish();

    assert!(text.contains("## NPCs"));
    assert!(text.contains("### Bo"));
    assert!(text.contains("Apparel: leather vest"));
  }

  #[tokio::test]
  async fn add_and_remove_notes() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();

    module
      .upsert_npc(view.clone(), "Mira".to_string(), "wry".to_string(), String::new(), String::new())
      .await
      .unwrap();
    module
      .add_note(view.clone(), "Mira".to_string(), "owes a debt to the guild".to_string())
      .await
      .unwrap();
    // Prefixes & extra whitespace are normalized away.
    module
      .add_note(view.clone(), "Mira".to_string(), "- afraid of dogs ".to_string())
      .await
      .unwrap();

    let npcs = NpcsModule::read(&state).await.unwrap();
    assert_eq!(
      npcs.get("Mira").unwrap().notes,
      "- owes a debt to the guild\n- afraid of dogs\n"
    );

    // Removal matches case-insensitively, prefixes optional.
    let msg = module
      .remove_note(view, "Mira".to_string(), vec![1])
      .await
      .unwrap();
    assert!(msg.contains("Removed 1"));

    let npcs = NpcsModule::read(&state).await.unwrap();
    assert_eq!(npcs.get("Mira").unwrap().notes, "- owes a debt to the guild\n");
  }

  #[tokio::test]
  async fn remove_note_without_match_is_soft() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();
    module
      .upsert_npc(view.clone(), "Mira".to_string(), "wry".to_string(), String::new(), String::new())
      .await
      .unwrap();
    module
      .add_note(view.clone(), "Mira".to_string(), "owes a debt".to_string())
      .await
      .unwrap();

    let msg = module
      .remove_note(view, "Mira".to_string(), vec![3])
      .await
      .unwrap();
    assert!(msg.contains("No matching note"));

    let npcs = NpcsModule::read(&state).await.unwrap();
    assert_eq!(npcs.get("Mira").unwrap().notes, "- owes a debt\n");
  }

  #[tokio::test]
  async fn add_note_rejects_empty() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();
    module
      .upsert_npc(view.clone(), "Mira".to_string(), "wry".to_string(), String::new(), String::new())
      .await
      .unwrap();
    assert!(module.add_note(view.clone(), "Mira".to_string(), String::new()).await.is_err());
    assert!(module.add_note(view, "Mira".to_string(), "  \n-  \n".to_string()).await.is_err());
  }

  #[tokio::test]
  async fn notes_require_a_known_npc() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();
    // A typo'd or hallucinated unique ID must not create an orphan entry:
    assert!(
      module
        .add_note(view.clone(), "npc-404".to_string(), "ghost note".to_string())
        .await
        .is_err()
    );
    assert!(NpcsModule::read(&state).await.unwrap().is_empty());
  }

  #[tokio::test]
  async fn context_renders_notes() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();
    module
      .upsert_npc(view.clone(), "Bo".to_string(), "haggling".to_string(), String::new(), String::new())
      .await
      .unwrap();
    module
      .add_note(view, "Bo".to_string(), "sells questionable maps".to_string())
      .await
      .unwrap();

    let mut f = PromptFormatter::new();
    module.context(state, &mut f).await.unwrap();
    let text = f.finish();

    assert!(text.contains("Notes:"));
    assert!(text.contains("- sells questionable maps"));
  }

  #[tokio::test]
  async fn context_is_empty_without_npcs() {
    let mut f = PromptFormatter::new();
    NpcsModule::default().context(state(), &mut f).await.unwrap();
    assert!(f.finish().trim().is_empty());
  }

  #[tokio::test]
  async fn add_npc_assigns_sequential_ids() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();

    let msg = module
      .add_npc(
        view.clone(),
        "Mira".to_string(),
        "warm & wry".to_string(),
        String::new(),
        "travel cloak".to_string(),
      )
      .await
      .unwrap();
    assert!(msg.contains("npc-1"));

    let msg = module
      .add_npc(view.clone(), "Bo".to_string(), "quiet".to_string(), String::new(), String::new())
      .await
      .unwrap();
    assert!(msg.contains("npc-2"));

    let npcs = NpcsModule::read(&state).await.unwrap();
    let mira = npcs.get("npc-1").unwrap();
    assert_eq!(mira.name, "Mira");
    assert_eq!(mira.personality, "warm & wry");
    assert_eq!(mira.physique, "");
    assert_eq!(mira.apparel, "travel cloak");

    // Duplicate names (any casing) are rejected — refinement goes through update_npc.
    assert!(
      module
        .add_npc(view.clone(), "MIRA".to_string(), "other".to_string(), String::new(), String::new())
        .await
        .is_err()
    );

    // A name-only registration is valid; details follow later via update_npc.
    let msg = module
      .add_npc(view, "Hooded Figure".to_string(), String::new(), String::new(), String::new())
      .await
      .unwrap();
    assert!(msg.contains("npc-3"));
    let figure = NpcsModule::read(&state).await.unwrap().remove("npc-3").unwrap();
    assert_eq!(figure.name, "Hooded Figure");
    assert_eq!(figure.personality, "");
    assert_eq!(figure.physique, "");
    assert_eq!(figure.apparel, "");
    assert_eq!(figure.notes, "");
  }

  #[tokio::test]
  async fn context_shows_unique_id_first() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    NpcsModule::default()
      .add_npc(view, "Mira".to_string(), "warm & wry".to_string(), String::new(), String::new())
      .await
      .unwrap();

    let mut f = PromptFormatter::new();
    NpcsModule::default().context(state, &mut f).await.unwrap();
    let text = f.finish();

    assert!(text.contains("### Mira"));
    let id_pos = text.find("Unique ID: npc-1").unwrap();
    let personality_pos = text.find("Personality:").unwrap();
    assert!(id_pos < personality_pos);
  }

  #[tokio::test]
  async fn update_npc_refines_and_renames() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();

    module
      .add_npc(
        view.clone(),
        "Blonde Student".to_string(),
        "studious".to_string(),
        String::new(),
        "college outfit".to_string(),
      )
      .await
      .unwrap();
    module
      .add_note(view.clone(), "npc-1".to_string(), "sits by the window".to_string())
      .await
      .unwrap();
    // An off-registry detail (e.g. from a manual sidebar edit) must survive updates:
    view
      .apply_edit(&["npc-1".to_string(), "mood".to_string()], "curious")
      .await
      .unwrap();

    // Refining one field preserves all the others:
    module
      .update_npc(
        view.clone(),
        "npc-1".to_string(),
        None,
        None,
        Some("tall & wiry".to_string()),
        None,
      )
      .await
      .unwrap();

    // Rename + refine in one call — the unique ID stays stable:
    let msg = module
      .update_npc(
        view.clone(),
        "npc-1".to_string(),
        Some("Clara Voss".to_string()),
        Some("bookish".to_string()),
        None,
        None,
      )
      .await
      .unwrap();
    assert!(msg.contains("Clara Voss"));
    assert!(msg.contains("npc-1"));

    let npcs = NpcsModule::read(&state).await.unwrap();
    assert_eq!(npcs.len(), 1);
    let clara = npcs.get("npc-1").unwrap();
    assert_eq!(clara.name, "Clara Voss");
    assert_eq!(clara.personality, "bookish");
    assert_eq!(clara.physique, "tall & wiry");
    assert_eq!(clara.apparel, "college outfit");
    assert!(clara.notes.contains("sits by the window"));

    // Off-registry details survive:
    let mood = view
      .get::<String>(&NpcsModule::ID.to_string(), &["npc-1".to_string(), "mood".to_string()])
      .await
      .transpose()
      .unwrap();
    assert_eq!(mood.as_deref(), Some("curious"));
  }

  #[tokio::test]
  async fn update_npc_validates() {
    let state = state();
    let view = state.view(NpcsModule::ID.to_string());
    let module = NpcsModule::default();
    module
      .add_npc(view.clone(), "Mira".to_string(), "wry".to_string(), String::new(), String::new())
      .await
      .unwrap();
    module
      .add_npc(view.clone(), "Bo".to_string(), "quiet".to_string(), String::new(), String::new())
      .await
      .unwrap();

    // Unknown unique ID:
    assert!(
      module
        .update_npc(view.clone(), "npc-9".to_string(), None, Some("x".to_string()), None, None)
        .await
        .is_err()
    );
    // Empty key:
    assert!(
      module
        .update_npc(view.clone(), "  ".to_string(), None, Some("x".to_string()), None, None)
        .await
        .is_err()
    );
    // No updates at all (also: empty strings count as omitted):
    assert!(
      module
        .update_npc(view.clone(), "npc-1".to_string(), None, Some("  ".to_string()), None, None)
        .await
        .is_err()
    );
    // A same-name "rename" is not an update:
    assert!(
      module
        .update_npc(view.clone(), "npc-1".to_string(), Some("Mira".to_string()), None, None, None)
        .await
        .is_err()
    );
    // Renaming onto a taken name:
    assert!(
      module
        .update_npc(view.clone(), "npc-1".to_string(), Some("Bo".to_string()), None, None, None)
        .await
        .is_err()
    );

    // Nothing changed overall:
    let npcs = NpcsModule::read(&state).await.unwrap();
    assert_eq!(npcs.len(), 2);
    assert_eq!(npcs.get("npc-1").unwrap().name, "Mira");
    assert_eq!(npcs.get("npc-1").unwrap().personality, "wry");
    assert_eq!(npcs.get("npc-2").unwrap().name, "Bo");
    assert_eq!(npcs.get("npc-2").unwrap().personality, "quiet");
  }
}
