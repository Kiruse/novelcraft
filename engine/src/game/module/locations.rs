use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};

use kiruklaw_agent_loop::{AgentToolset, toolset};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::game::module::GameStateView;
use crate::game::module::npcs::normalize_notes;
use crate::game::state::GameState;
use crate::markdown::BulletList;
use crate::util::{CowExt, IntoKeypath};
use crate::util::prompting::{PromptFormatter, PromptifyResult};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocationsModule {}

impl LocationsModule {
  /// Assemble locations from the raw state map, keyed & ordered by their
  /// state key (the unique ID). Names fall back to the state key when
  /// unset — entries recorded before the unique-ID scheme are keyed by
  /// name.
  fn assemble(raw: HashMap<String, LocationDescriptor>) -> BTreeMap<String, LocationDescriptor> {
    raw
      .into_iter()
      .filter(|(key, _)| !key.trim().is_empty())
      .map(|(key, mut location)| {
        if location.name.trim().is_empty() {
          location.name = key.clone();
        }
        (key, location)
      })
      .collect()
  }

  /// Read all locations tracked in this module's gamestate, keyed & ordered
  /// by their unique ID.
  async fn read(state: &GameState) -> Result<BTreeMap<String, LocationDescriptor>, EngineError> {
    let Some(module) = state.get(Self::ID.into()) else {
      return Ok(Default::default());
    };
    Ok(Self::assemble(module.get_all().await?))
  }

  /// Read all locations from a tool context view, keyed & ordered by their
  /// unique ID.
  async fn read_view(view: &GameStateView) -> Result<BTreeMap<String, LocationDescriptor>, EngineError> {
    Ok(Self::assemble(view.get_all().await?))
  }

  /// Derive the next unique location ID (`loc-{n}`) from the existing
  /// state keys. Deterministic by construction: replaying a session
  /// re-dispatches recorded tool calls, which must regenerate the very
  /// same IDs — random IDs would diverge from those the agent recorded in
  /// follow-up calls.
  fn next_id(existing: impl Iterator<Item = String>) -> String {
    let max = existing
      .filter_map(|key| key.strip_prefix("loc-")?.parse::<u64>().ok())
      .max()
      .unwrap_or(0);
    format!("loc-{}", max + 1)
  }

  pub async fn context(&self, state: GameState, f: &mut PromptFormatter) -> PromptifyResult {
    let locations = Self::read(&state)
      .await
      .map_err(|err| crate::util::prompting::PromptifyError::generic(err.to_string()))?;
    if locations.is_empty() {
      return Ok(());
    }

    f.titleline(2, "Locations")?;
    for (key, location) in &locations {
      f.titleline(3, &location.name)?;
      f.writeline(&format!("Unique ID: {key}"))?;

      if !location.description.trim().is_empty() {
        f.write("Description: ")?;
        f.writeline(&location.description)?;
      }
    }

    Ok(())
  }
}

#[toolset(strip_suffix = "module")]
impl AgentToolset<GameStateView> for LocationsModule {
  /// Register a NEW place of interest in the story and obtain its unique
  /// ID. Locations are singular places — buildings, rooms, landmarks,
  /// towns. Fails if a location with this name is already tracked — use
  /// `update_location` to refine an existing one instead. Provide whatever
  /// details are currently known; missing details can be filled in later
  /// via `update_location` as the story reveals them.
  /// @name Name of the location to add.
  /// @description Appearance & atmosphere of this location. Leave empty if not yet known.
  async fn add_location(
    &self,
    state: GameStateView,
    name: String,
    description: String,
  ) -> anyhow::Result<String> {
    let name: Cow<str> = name.trim().into();
    if name.is_empty() {
      return Err(EngineError::validation("location name must not be empty").into());
    }

    let locations = Self::read_view(&state).await?;
    let name_lower = name.to_lowercase();
    for (key, location) in &locations {
      if location.name.trim().to_lowercase() == name_lower {
        return Err(EngineError::validation(format!(
          "a location named {name} already exists (unique ID: {key}) - use update_location to refine it instead"
        )).into());
      }
    }

    let id: Cow<str> = Self::next_id(locations.into_keys()).into();
    state.set(&[id.borrowed(), "name".into()], &name).await?;
    let description = description.trim();
    if !description.is_empty() {
      state.set(&[id.borrowed(), "description".into()], &description).await?;
    }

    Ok(format!("Location {name} added to the story (unique ID: {id})"))
  }

  /// Update an EXISTING location by its unique ID: refine its description
  /// or rename it. Fails if no location with this unique ID is tracked —
  /// use `add_location` for new locations. Only the provided, non-empty
  /// fields are changed; omitted or empty fields keep their currently
  /// known values. The unique ID never changes — not even on rename. Notes
  /// are managed separately via `add_note` / `remove_note`.
  /// @key Unique ID of the location to update, as returned by add_location & shown in context.
  /// @name New name to rename the location to. Omit or leave empty to keep the current name.
  /// @description New appearance & atmosphere of this location. Omit or leave empty to keep the currently known description.
  async fn update_location(
    &self,
    state: GameStateView,
    key: String,
    name: Option<String>,
    description: Option<String>,
  ) -> anyhow::Result<String> {
    let key: Cow<str> = key.trim().into();
    if key.is_empty() {
      return Err(EngineError::validation("location ID must not be empty").into());
    }

    let descriptor = state
      .get::<LocationDescriptor>(Self::ID.into(), std::slice::from_ref(&key))
      .await
      .transpose()?
      .ok_or_else(|| EngineError::not_found(format!("no location with unique ID {key}")))?;
    let current_name = if descriptor.name.trim().is_empty() {
      key.clone()
    } else {
      descriptor.name.trim().into()
    };

    // Renaming rewrites the `name` field; the unique ID (state key) is stable.
    let new_name = name
      .as_deref()
      .map(str::trim)
      .filter(|n| !n.is_empty() && *n != current_name)
      .map(str::to_string);
    if let Some(new_name) = &new_name {
      for (other_key, location) in &Self::read_view(&state).await? {
        if *other_key != key && location.name.trim().to_lowercase() == new_name.to_lowercase() {
          return Err(EngineError::validation(format!(
            "a location named {new_name} already exists (unique ID: {other_key})"
          )).into());
        }
      }
      state.set(&[key.borrowed(), "name".into()], new_name).await?;
    }

    let description = description
      .as_deref()
      .map(str::trim)
      .filter(|d| !d.is_empty())
      .map(str::to_string);
    if new_name.is_none() && description.is_none() {
      return Err(EngineError::validation(format!(
        "no updates provided for location {current_name} ({key}): provide at least one of name or description"
      )).into());
    }
    if let Some(description) = &description {
      state.set(&[key.borrowed(), "description".into()], description).await?;
    }

    match (&new_name, description.is_none()) {
      (Some(new_name), true) => Ok(format!("Location {current_name} renamed to {new_name} (unique ID: {key}).")),
      (Some(new_name), false) => Ok(format!("Location {current_name} renamed to {new_name} and updated (unique ID: {key}).")),
      (None, _) => Ok(format!("Location {current_name} updated.")),
    }
  }

  /// Add a new location to the story or refine an existing one. Locations
  /// are singular places of interest — buildings, rooms, landmarks, towns.
  /// Only non-empty values are written — already known details are never
  /// erased by omitting them. Call this whenever the players visit a new
  /// noteworthy place or you learn/refine something about an existing one.
  /// @name Name of the location to add or update.
  /// @description Appearance & atmosphere of this location. Leave empty to keep the currently known description.
  /// @deprecated LLMs are really bad with knowing when to insert or update
  #[tool(hidden)]
  async fn upsert_location(
    &self,
    state: GameStateView,
    name: String,
    description: String,
  ) -> anyhow::Result<String> {
    let name: Cow<str> = name.trim().into();
    if name.is_empty() {
      return Err(EngineError::validation("location name must not be empty").into());
    }

    let description = description.trim();
    if description.is_empty() {
      let existed = state
        .get::<serde_json::Value>(Self::ID.into(), std::slice::from_ref(&name))
        .await
        .transpose()?
        .is_some();
      if existed {
        return Ok(format!("Location {name} keeps its description."));
      }
      return Err(EngineError::validation(format!(
        "no description provided for location {name}"
      )).into());
    }

    let existed = state
      .get::<serde_json::Value>(Self::ID.into(), std::slice::from_ref(&name))
      .await
      .transpose()?
      .is_some();
    state.set(&[name.borrowed(), "description".into()], &description).await?;

    if existed {
      Ok(format!("Location {name} updated."))
    } else {
      Ok(format!("Location {name} added to the story."))
    }
  }

  /// Get the detail notes associated with the location identified by the
  /// given key.
  /// @key Unique identifier of the location.
  async fn get_location_notes(&self, state: GameStateView, key: String) -> anyhow::Result<String> {
    let descriptor: LocationDescriptor = state
      .get(Self::ID.into(), std::slice::from_ref(&Cow::Borrowed(&key)))
      .await
      .transpose()?
      .ok_or_else(|| anyhow::anyhow!("Location {key} not found"))?;
    Ok(format!("Location {} (ID {}) notes:\n{}", descriptor.name, key, descriptor.notes))
  }

  /// Update the named location's description, replacing the known one.
  /// Use this when a location changes in some relevant way.
  /// @name Name of the location whose description to update.
  /// @description The location's new appearance & atmosphere.
  /// @deprecated as it is now just part of [Self::update_location].
  #[tool(hidden)]
  async fn update_description(
    &self,
    state: GameStateView,
    name: String,
    description: String,
  ) -> anyhow::Result<String> {
    let name: Cow<str> = name.trim().into();
    if name.is_empty() {
      return Err(EngineError::validation("location name must not be empty").into());
    }
    let description = description.trim();
    if description.is_empty() {
      return Err(EngineError::validation("description must not be empty").into());
    }

    state
      .set(&LocationsKeypath::Description(name.borrowed()).into_keypath(), &description)
      .await?;
    Ok(format!("Description of {name} successfully updated."))
  }

  /// Add a concise bullet point to the named location's notes. Use this to
  /// record noteworthy facts about the place as the story reveals them.
  /// @key Unique ID of the location to add this note to.
  /// @note The concise note to add. Multiple notes may be separated by newlines.
  async fn add_note(
    &self,
    state: GameStateView,
    #[tool(alias = "name")]
    key: String,
    note: String,
  ) -> anyhow::Result<String> {
    let key: Cow<str> = key.trim().into();
    if key.is_empty() {
      return Err(EngineError::validation("location ID must not be empty").into());
    }
    if !Self::read_view(&state).await?.contains_key(key.as_ref()) {
      return Err(EngineError::not_found(format!("no location with unique ID {key}")).into());
    }
    let items = normalize_notes(&note);
    if items.is_empty() {
      return Err(EngineError::validation("note must not be empty").into());
    }

    let keypath = LocationsKeypath::Notes(key.borrowed());
    let keypath = keypath.into_keypath();
    let existing = state
      .get::<String>(Self::ID.into(), &keypath)
      .await
      .transpose()?
      .unwrap_or_default();
    let mut list = BulletList::parse(&existing)?;
    list.0.extend(items);

    state.set(&keypath, &list.to_string()).await?;
    Ok(format!("Note added to location {key}."))
  }

  /// Remove a bullet point from the named location's notes, matching its
  /// text (case-insensitive).
  /// @key Unique ID of the location whose note to remove.
  /// @note The note to remove, matching the bullet's text. Multiple notes to remove may be separated by newlines.
  async fn remove_note(
    &self,
    state: GameStateView,
    #[tool(alias = "name")]
    key: String,
    note: String,
  ) -> anyhow::Result<String> {
    let key: Cow<str> = key.trim().into();
    if key.is_empty() {
      return Err(EngineError::validation("location ID must not be empty").into());
    }
    if !Self::read_view(&state).await?.contains_key(key.as_ref()) {
      return Err(EngineError::not_found(format!("no location with unique ID {key}")).into());
    }
    let targets: Vec<String> =
      normalize_notes(&note).into_iter().map(|t| t.to_lowercase()).collect();
    if targets.is_empty() {
      return Err(EngineError::validation("note must not be empty").into());
    }

    let keypath = LocationsKeypath::Notes(key.borrowed());
    let keypath = keypath.into_keypath();
    let existing = state
      .get::<String>(Self::ID.into(), &keypath)
      .await
      .transpose()?
      .unwrap_or_default();
    let list = BulletList::parse(&existing)?;
    let removed = list.len();

    let remaining: Vec<String> = list
      .0
      .into_iter()
      .filter(|item| !targets.contains(&item.trim().to_lowercase()))
      .collect();
    let removed = removed - remaining.len();
    if removed == 0 {
      return Ok(format!("No matching note found for {key}."));
    }

    state.set(&keypath, &BulletList(remaining).to_string()).await?;
    Ok(format!("Removed {removed} note(s) from {key}."))
  }

  /// Rename an existing location, moving all of its known details to the
  /// new name.
  /// @old_name Current name of the location.
  /// @new_name The location's new name.
  /// @deprecated as it is now just part of [Self::update_location].
  #[tool(hidden)]
  async fn rename_location(
    &self,
    state: GameStateView,
    old_name: String,
    new_name: String,
  ) -> anyhow::Result<String> {
    let old_name: Cow<str> = old_name.trim().into();
    let new_name: Cow<str> = new_name.trim().into();
    if old_name.is_empty() || new_name.is_empty() {
      return Err(EngineError::validation("location names must not be empty").into());
    }
    if old_name == new_name {
      return Ok(format!("Location {old_name} keeps its name."));
    }

    let Some(descriptor) = state
      .get::<serde_json::Value>(Self::ID.into(), std::slice::from_ref(&old_name))
      .await
      .transpose()?
    else {
      return Err(EngineError::not_found(format!("no location named {old_name}")).into());
    };
    if state
      .get::<serde_json::Value>(Self::ID.into(), std::slice::from_ref(&new_name))
      .await
      .transpose()?
      .is_some()
    {
      return Err(EngineError::validation(format!("a location named {new_name} already exists")).into());
    }

    state.set(std::slice::from_ref(&new_name), &descriptor).await?;
    state.remove(std::slice::from_ref(&old_name)).await?;
    Ok(format!("Location {old_name} renamed to {new_name}."))
  }
}

impl From<LocationsModule> for super::GameplayModule {
  fn from(value: LocationsModule) -> Self {
    Self::Locations(value)
  }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocationDescriptor {
  /// Name of this location. Rewritten on rename (update_location); the
  /// state key (the unique ID) never changes.
  #[serde(default)]
  pub name: String,
  /// Appearance & atmosphere of this location.
  #[serde(default)]
  pub description: String,
  /// Concise bullet points of noteworthy facts about this location.
  #[serde(default)]
  pub notes: String,
}

#[derive(Debug, Clone)]
enum LocationsKeypath<'a> {
  Description(Cow<'a, str>),
  Notes(Cow<'a, str>),
}

impl<'a> IntoKeypath for LocationsKeypath<'a> {
  fn iter_keypath(&self) -> impl Iterator<Item = Cow<'_, str>> {
    let mut i = 0usize;
    std::iter::from_fn(move || {
      let ret = match (self, i) {
        (Self::Description(key), 0) |
        (Self::Notes(key), 0) => Some(key.borrowed()),
        (Self::Description(_), 1) => Some("description".into()),
        (Self::Notes(_), 1) => Some("notes".into()),
        _ => None,
      };
      i += 1;
      ret
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::game::state::GameState;

  fn state() -> GameState {
    GameState::new(Default::default(), vec![LocationsModule::ID.to_string()], None).unwrap()
  }

  #[tokio::test]
  async fn upsert_creates_then_refines() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();

    let msg = module
      .upsert_location(
        view.clone(),
        "The Rusty Flagon".to_string(),
        "a smoke-filled tavern by the docks".to_string(),
      )
      .await
      .unwrap();
    assert!(msg.contains("added"));

    let locations = LocationsModule::read(&state).await.unwrap();
    assert_eq!(
      locations.get("The Rusty Flagon").unwrap().description,
      "a smoke-filled tavern by the docks"
    );

    // An empty description keeps the current one.
    let msg = module
      .upsert_location(view, "The Rusty Flagon".to_string(), String::new())
      .await
      .unwrap();
    assert!(msg.contains("keeps its description"));
    assert_eq!(
      LocationsModule::read(&state).await.unwrap()["The Rusty Flagon"].description,
      "a smoke-filled tavern by the docks"
    );
  }

  #[tokio::test]
  async fn upsert_validates() {
    let module = LocationsModule::default();
    let view = state().view(LocationsModule::ID.to_string());
    // Empty name:
    assert!(
      module
        .upsert_location(view.clone(), "  ".to_string(), "somewhere".to_string())
        .await
        .is_err()
    );
    // No description for a new location:
    assert!(
      module
        .upsert_location(view, "Nowhere".to_string(), String::new())
        .await
        .is_err()
    );
    assert!(LocationsModule::read(&state()).await.unwrap().is_empty());
  }

  #[tokio::test]
  async fn update_description_overwrites() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();

    module
      .upsert_location(view.clone(), "Market".to_string(), "bustling stalls".to_string())
      .await
      .unwrap();
    module
      .update_description(view, "Market".to_string(), "burnt ruins".to_string())
      .await
      .unwrap();

    assert_eq!(
      LocationsModule::read(&state).await.unwrap()["Market"].description,
      "burnt ruins"
    );
  }

  #[tokio::test]
  async fn rename_location_moves_all_details() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();

    module
      .upsert_location(view.clone(), "Old Keep".to_string(), "crumbling walls".to_string())
      .await
      .unwrap();
    module
      .add_note(view.clone(), "Old Keep".to_string(), "haunted since the siege".to_string())
      .await
      .unwrap();

    let msg = module
      .rename_location(view.clone(), "Old Keep".to_string(), "Ravencrest Keep".to_string())
      .await
      .unwrap();
    assert!(msg.contains("renamed"));

    let locations = LocationsModule::read(&state).await.unwrap();
    assert!(locations.get("Old Keep").is_none());
    let keep = locations.get("Ravencrest Keep").unwrap();
    assert_eq!(keep.description, "crumbling walls");
    assert!(keep.notes.contains("haunted since the siege"));
  }

  #[tokio::test]
  async fn rename_location_validates() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();
    module
      .upsert_location(view.clone(), "Keep".to_string(), "old".to_string())
      .await
      .unwrap();
    module
      .upsert_location(view.clone(), "Mill".to_string(), "riverside".to_string())
      .await
      .unwrap();

    // Unknown old name:
    assert!(
      module
        .rename_location(view.clone(), "Nowhere".to_string(), "Somewhere".to_string())
        .await
        .is_err()
    );
    // New name already taken:
    assert!(
      module
        .rename_location(view.clone(), "Keep".to_string(), "Mill".to_string())
        .await
        .is_err()
    );
    // Empty names:
    assert!(
      module
        .rename_location(view.clone(), String::new(), "Somewhere".to_string())
        .await
        .is_err()
    );
    // A same-name rename is a friendly no-op:
    assert!(module.rename_location(view, "Keep".to_string(), "Keep".to_string()).await.is_ok());

    let locations = LocationsModule::read(&state).await.unwrap();
    assert_eq!(locations.len(), 2);
  }

  #[tokio::test]
  async fn add_and_remove_notes() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();

    module
      .upsert_location(view.clone(), "Mill".to_string(), "riverside".to_string())
      .await
      .unwrap();
    module
      .add_note(view.clone(), "Mill".to_string(), "the miller owes a debt".to_string())
      .await
      .unwrap();
    // Prefixes & extra whitespace are normalized away.
    module
      .add_note(view.clone(), "Mill".to_string(), "- rats in the cellar ".to_string())
      .await
      .unwrap();

    assert_eq!(
      LocationsModule::read(&state).await.unwrap()["Mill"].notes,
      "- the miller owes a debt\n- rats in the cellar\n"
    );

    // Removal matches case-insensitively, prefixes optional.
    let msg = module
      .remove_note(view, "Mill".to_string(), "- Rats in the Cellar".to_string())
      .await
      .unwrap();
    assert!(msg.contains("Removed 1"));
    assert_eq!(
      LocationsModule::read(&state).await.unwrap()["Mill"].notes,
      "- the miller owes a debt\n"
    );
  }

  #[tokio::test]
  async fn context_renders_locations() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();
    module
      .upsert_location(view.clone(), "Mill".to_string(), "riverside mill".to_string())
      .await
      .unwrap();
    module
      .add_note(view, "Mill".to_string(), "sells questionable flour".to_string())
      .await
      .unwrap();

    let mut f = PromptFormatter::new();
    module.context(state, &mut f).await.unwrap();
    let text = f.finish();

    assert!(text.contains("## Locations"));
    assert!(text.contains("### Mill"));
    assert!(text.contains("Description: riverside mill"));
  }

  #[tokio::test]
  async fn context_is_empty_without_locations() {
    let mut f = PromptFormatter::new();
    LocationsModule::default().context(state(), &mut f).await.unwrap();
    assert!(f.finish().trim().is_empty());
  }

  #[tokio::test]
  async fn add_location_assigns_sequential_ids() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();

    let msg = module
      .add_location(
        view.clone(),
        "The Rusty Flagon".to_string(),
        "a smoke-filled tavern by the docks".to_string(),
      )
      .await
      .unwrap();
    assert!(msg.contains("loc-1"));

    let msg = module
      .add_location(view.clone(), "Old Mill".to_string(), "riverside".to_string())
      .await
      .unwrap();
    assert!(msg.contains("loc-2"));

    let locations = LocationsModule::read(&state).await.unwrap();
    let flagon = locations.get("loc-1").unwrap();
    assert_eq!(flagon.name, "The Rusty Flagon");
    assert_eq!(flagon.description, "a smoke-filled tavern by the docks");

    // Duplicate names (any casing) are rejected — refinement goes through update_location.
    assert!(
      module
        .add_location(view.clone(), "OLD MILL".to_string(), "elsewhere".to_string())
        .await
        .is_err()
    );

    // A name-only registration is valid; details follow later via update_location.
    let msg = module
      .add_location(view, "Unnamed Shrine".to_string(), String::new())
      .await
      .unwrap();
    assert!(msg.contains("loc-3"));
    let shrine = LocationsModule::read(&state).await.unwrap().remove("loc-3").unwrap();
    assert_eq!(shrine.name, "Unnamed Shrine");
    assert_eq!(shrine.description, "");
    assert_eq!(shrine.notes, "");
  }

  #[tokio::test]
  async fn context_shows_unique_id_first() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    LocationsModule::default()
      .add_location(view, "Mill".to_string(), "riverside mill".to_string())
      .await
      .unwrap();

    let mut f = PromptFormatter::new();
    LocationsModule::default().context(state, &mut f).await.unwrap();
    let text = f.finish();

    assert!(text.contains("### Mill"));
    let id_pos = text.find("Unique ID: loc-1").unwrap();
    let description_pos = text.find("Description:").unwrap();
    assert!(id_pos < description_pos);
  }

  #[tokio::test]
  async fn update_location_refines_and_renames() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();

    module
      .add_location(view.clone(), "Old Keep".to_string(), "crumbling walls".to_string())
      .await
      .unwrap();
    module
      .add_note(view.clone(), "loc-1".to_string(), "haunted since the siege".to_string())
      .await
      .unwrap();
    // An off-registry detail (e.g. from a manual sidebar edit) must survive updates:
    view
      .apply_edit(&["loc-1".into(), "mood".into()], "eerie")
      .await
      .unwrap();

    // Renaming rewrites the name field; the unique ID stays stable:
    let msg = module
      .update_location(
        view.clone(),
        "loc-1".to_string(),
        Some("Ravencrest Keep".to_string()),
        Some("restored battlements".to_string()),
      )
      .await
      .unwrap();
    assert!(msg.contains("Ravencrest Keep"));
    assert!(msg.contains("loc-1"));

    let locations = LocationsModule::read(&state).await.unwrap();
    assert_eq!(locations.len(), 1);
    let keep = locations.get("loc-1").unwrap();
    assert_eq!(keep.name, "Ravencrest Keep");
    assert_eq!(keep.description, "restored battlements");
    assert!(keep.notes.contains("haunted since the siege"));

    // Off-registry details survive:
    let mood = view
      .get::<String>(LocationsModule::ID.into(), &["loc-1".into(), "mood".into()])
      .await
      .transpose()
      .unwrap();
    assert_eq!(mood.as_deref(), Some("eerie"));
  }

  #[tokio::test]
  async fn update_location_validates() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();
    module
      .add_location(view.clone(), "Keep".to_string(), "old".to_string())
      .await
      .unwrap();
    module
      .add_location(view.clone(), "Mill".to_string(), "riverside".to_string())
      .await
      .unwrap();

    // Unknown unique ID:
    assert!(
      module
        .update_location(view.clone(), "loc-9".to_string(), None, Some("x".to_string()))
        .await
        .is_err()
    );
    // Empty key:
    assert!(
      module
        .update_location(view.clone(), "  ".to_string(), None, Some("x".to_string()))
        .await
        .is_err()
    );
    // No updates at all (also: empty strings count as omitted):
    assert!(
      module
        .update_location(view.clone(), "loc-1".to_string(), None, Some("  ".to_string()))
        .await
        .is_err()
    );
    // A same-name "rename" is not an update:
    assert!(
      module
        .update_location(view.clone(), "loc-1".to_string(), Some("Keep".to_string()), None)
        .await
        .is_err()
    );
    // Renaming onto a taken name:
    assert!(
      module
        .update_location(view.clone(), "loc-1".to_string(), Some("Mill".to_string()), None)
        .await
        .is_err()
    );

    // Nothing changed overall:
    let locations = LocationsModule::read(&state).await.unwrap();
    assert_eq!(locations.len(), 2);
    assert_eq!(locations.get("loc-1").unwrap().name, "Keep");
    assert_eq!(locations.get("loc-1").unwrap().description, "old");
    assert_eq!(locations.get("loc-2").unwrap().name, "Mill");
    assert_eq!(locations.get("loc-2").unwrap().description, "riverside");
  }

  #[tokio::test]
  async fn notes_require_a_known_location() {
    let state = state();
    let view = state.view(LocationsModule::ID.to_string());
    let module = LocationsModule::default();
    // A typo'd or hallucinated unique ID must not create an orphan entry:
    assert!(
      module
        .add_note(view.clone(), "loc-404".to_string(), "ghost note".to_string())
        .await
        .is_err()
    );
    assert!(LocationsModule::read(&state).await.unwrap().is_empty());
  }
}
