use std::borrow::Cow;
use std::collections::BTreeMap;
use std::str::FromStr;

use kiruklaw_agent_loop::{AgentToolset, toolset};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::game::module::GameStateView;
use crate::game::state::GameState;
use crate::markdown::{BulletList, TodoItem, TodoList};
use crate::util::{IntoKeypath, ConsumeUtils, next_id};
use crate::util::prompting::{PromptFormatter, PromptifyError, PromptifyResult};

/// Persona of the one-shot summarizer model used during memory compression.
pub const SUMMARIZER_PERSONA: &str = r#"
You maintain the long-term memory of an interactive fiction session. You will
be given the current memory summary followed by a transcript of recent turns.
Merge the transcript into the summary: keep it a concise, factual narrative of
the most important recent events, characters, promises, etc. Keep it to a max
of 3 paragraphs.
"#;

/// Persona of the one-shot summarizer model that writes a chapter's summary
/// when the chapter is closed (`close_chapter_and_open_new`).
pub const CHAPTER_SUMMARY_PERSONA: &str = r#"
You write the closing summary of a single chapter of an interactive fiction
story. You will be given the chapter's title followed by its bullet-point
record of events. Write a concise, factual summary of what happened in this
chapter: a short paragraph of complete sentences covering the key events, the
people involved and how it ended. Preserve names and details exactly. Do not
invent events that are not in the record. Output only the summary text.
"#;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StoryModule {}

impl StoryModule {
  /// Read the long-term story state. Missing keys default to empty.
  pub async fn read(state: &GameState) -> Result<StoryState, EngineError> {
    let Some(module) = state.get(Self::ID.into()) else {
      return Ok(Default::default());
    };
    let summary = module.get::<String>(&StoryKeypath::SummaryDeprecated.into_keypath()).await.transpose()?.unwrap_or_default();
    let chapters = module.get::<Vec<ChapterV2>>(&StoryKeypath::Chapters.into_keypath()).await.transpose()?.unwrap_or_default();
    let quests = module.get::<BTreeMap<String, QuestV1>>(&StoryKeypath::Quests.into_keypath()).await.transpose()?.unwrap_or_default();
    Ok(StoryState { summary_deprecated: summary, chapters, quests })
  }

  /// Read the chapters, bootstrapping an empty stub for missing or empty
  /// state: there is always an active (last) chapter. The active chapter is
  /// untitled until the agent closes it via `begin_chapter`.
  async fn read_chapters(ctx: &GameStateView) -> Result<Vec<ChapterV2>, EngineError> {
    let mut chapters = ctx.get::<Vec<ChapterV2>>(Self::ID.into(), &StoryKeypath::Chapters.into_keypath())
      .await
      .transpose()?
      .unwrap_or_default();
    if chapters.is_empty() {
      chapters.push(ChapterV2::default());
    }
    Ok(chapters)
  }

  /// Read the current timeline from the module state.
  async fn read_tasklist(ctx: &GameStateView) -> Result<TodoList, EngineError> {
    let existing = ctx.get::<String>(Self::ID.into(), &StoryKeypath::TasksDeprecated.into_keypath())
      .await
      .transpose()?
      .unwrap_or_default();
    TodoList::parse(&existing)
  }

  /// Leniently parse one line of timeline tool input into a todo item:
  /// canonical task syntax (`- [ ] item`, `[x] item`) is honored, plain
  /// bullets (`- item`) and bare text become unchecked items. Blank or
  /// contentless lines yield `None`.
  fn parse_timeline_item(line: &str) -> Option<TodoItem> {
    let mut rest = line.trim();
    let mut checked = false;
    if let Some(stripped) = rest.strip_prefix("- ").or_else(|| rest.strip_prefix("* ")) {
      rest = stripped.trim_start();
    }
    if let Some(stripped) = rest.strip_prefix("[ ]") {
      rest = stripped;
    } else if let Some(stripped) = rest.strip_prefix("[x]").or_else(|| rest.strip_prefix("[X]")) {
      rest = stripped;
      checked = true;
    }
    let content = rest.trim();
    (!content.is_empty() && content != "-" && content != "*")
      .then(|| TodoItem { checked, content: content.to_string() })
  }

  /// Parse timeline tool input: one event per line, leniently normalized.
  /// Errors when no event can be extracted at all.
  fn parse_tasklist_input(contents: &str) -> Result<TodoList, EngineError> {
    let items: Vec<TodoItem> = contents.lines().filter_map(Self::parse_timeline_item).collect();
    if items.is_empty() {
      return Err(EngineError::validation("no timeline events provided"));
    }
    Ok(TodoList(items))
  }

  /// Read the quest book from a tool context view, keyed by the quests'
  /// unique IDs.
  async fn read_quests(ctx: &GameStateView) -> Result<BTreeMap<String, QuestV1>, EngineError> {
    Ok(ctx.get::<BTreeMap<String, QuestV1>>(Self::ID.into(), &StoryKeypath::Quests.into_keypath())
      .await
      .transpose()?
      .unwrap_or_default())
  }

  /// Order quests by their numeric `quest-{n}` ID suffix (creation order),
  /// falling back to key order for foreign keys.
  fn ordered_quests(quests: BTreeMap<String, QuestV1>) -> Vec<(String, QuestV1)> {
    let mut ordered: Vec<(String, QuestV1)> = quests.into_iter().collect();
    ordered.sort_by(|(a, _), (b, _)| match (
      a.strip_prefix("quest-").and_then(|suffix| suffix.parse::<u64>().ok()),
      b.strip_prefix("quest-").and_then(|suffix| suffix.parse::<u64>().ok()),
    ) {
      (Some(a), Some(b)) => a.cmp(&b),
      _ => a.cmp(b),
    });
    ordered
  }
}

impl super::IGameplayModule for StoryModule {
  fn context(&self, state: GameState, f: &mut PromptFormatter) -> impl Future<Output = PromptifyResult> {
    async move {
      let Some(module) = state.get(Self::ID.into()) else { return Ok(()) };
      let tasks = module.get::<String>(&StoryKeypath::TasksDeprecated.into_keypath())
        .await
        .transpose()
        .map_err(|err| PromptifyError::generic(err.to_string()))?
        .unwrap_or_default()
        .trim()
        .to_string();
      let mut story = Self::read(&state).await
        .map_err(|err| PromptifyError::generic(err.to_string()))?;

      if !tasks.is_empty() {
        f.titleline(2, "Task List")?;
        f.writeline(&tasks)?;
      }

      let quests = std::mem::take(&mut story.quests);
      if !quests.is_empty() {
        f.titleline(2, "Quest Book")?;
        f.writeline("You can retrieve the exact objectives with the `story--get-quest-objectives` tool.")?;
        for (id, quest) in Self::ordered_quests(quests) {
          match quest.status {
            QuestStatus::Pending => {
              let n_pending = quest.objectives
                .iter()
                .filter(|obj| matches!(obj.status, QuestStatus::Pending))
                .count();
              f.writeline(&format!(
                "[ ] {} (ID: {id}, {} outstanding objectives, {} completed)",
                quest.title,
                n_pending,
                quest.objectives.len() - n_pending,
              ))?;
            }
            QuestStatus::Success => {
              f.write("[x] ")?;
              f.write(&quest.title)?;
              f.write(" (ID: ")?;
              f.write(&id)?;
              f.writeline(")")?;
            }
            QuestStatus::Failure => {
              f.write("[ ] ~~")?;
              f.write(&quest.title)?;
              f.write(" (ID: ")?;
              f.write(&id)?;
              f.write(")")?;
              f.writeline("~~")?;
            }
          }
        }
      }

      if !story.summary_deprecated.trim().is_empty() {
        f.titleline(2, "Rolling summary")?;
        f.writeline(&story.summary_deprecated)?;
      }

      if !story.chapters.is_empty() {
        f.titleline(2, "Chapters")?;
        f.writeline("You can get detailed notes on a chapter with the `story--get-chapter-notes` tool.")?;
        for (i, chapter) in story.chapters.iter().enumerate() {
          if chapter.title.trim().is_empty() {
            f.writeline(&format!("Chapter {}: current chapter, in progress", i + 1))?;
            f.writeline("Notes so far:")?;
            f.writeline(&chapter.notes)?;
            continue;
          }
          f.titleline(3, &format!("Chapter {}: {}", i + 1, chapter.title))?;
          if !chapter.summary.trim().is_empty() {
            f.writeline(&chapter.summary)?;
          }
        }
      }

      Ok(())
    }
  }
}

#[toolset(strip_suffix = "module")]
impl AgentToolset<GameStateView> for StoryModule {
  /// Manage the active timeline in the form of a TODO list of markdown task items, one per line:
  /// `- [ ] outstanding item` or `- [x] visited item`. Checked-off items have been visited,
  /// unchecked items are outstanding. The timeline is merged, not replaced: new items are appended
  /// at the end and unchecked items become checked once you mark them visited. Checked items can
  /// never be unchecked or removed — attempts to do so are silently ignored.
  /// @contents The new contents of the timeline (items to add or check off).
  /// @deprecated in favor of specialized add/check/uncheck tools, because some LLMs struggle with the semantics.
  #[tool(hidden)]
  async fn manage_timeline(&self, ctx: GameStateView, contents: String) -> anyhow::Result<String> {
    let keypath = StoryKeypath::TasksDeprecated.into_keypath();
    let existing = ctx.get::<String>(Self::ID.into(), &keypath)
      .await
      .transpose()?
      .unwrap_or_default();
    let existing = TodoList::parse(&existing)?;
    let new      = TodoList::parse(&contents)?;

    let merged = existing.merge(&new);
    ctx.set(&keypath, &merged.to_string()).await?;
    Ok("Timeline updated.".to_string())
  }

  /// Add a new outstanding task to the user's Task List. You can also
  /// add an already completed task with `[x] New task`. One task per
  /// line. Use this to plan ahead & keep track of important story plots.
  /// @contents New timeline event(s), one per line, phrased as short actionable statements.
  /// @deprecated in favor of quest book
  #[tool(hidden)]
  async fn add_task(&self, ctx: GameStateView, contents: String) -> anyhow::Result<String> {
    let requested = Self::parse_tasklist_input(&contents)?;
    let mut list = Self::read_tasklist(&ctx).await?;

    let mut added = 0;
    for item in requested.0 {
      if list.0.iter().any(|e| e.content.to_lowercase() == item.content.to_lowercase()) {
        continue;
      }
      list.0.push(item);
      added += 1;
    }
    if added == 0 {
      return Ok("No new tasks - all are already tracked.".to_string());
    }

    ctx.set(&StoryKeypath::TasksDeprecated.into_keypath(), &list.to_string()).await?;
    Ok(format!("Added {added} task(s)."))
  }

  /// Mark one or more existing tasks as checked & done. One task to
  /// check off per line. Exact matches only!
  /// @contents Timeline event(s) that have now happened, one per line.
  /// @deprecated in favor of quest book
  #[tool(hidden)]
  async fn check_task(&self, ctx: GameStateView, contents: String) -> anyhow::Result<String> {
    let requested = Self::parse_tasklist_input(&contents)?;
    let mut list = Self::read_tasklist(&ctx).await?;

    let mut changed = 0;
    for item in requested.0 {
      if let Some(existing) = list.0.iter_mut().find(|e| e.content.to_lowercase() == item.content.to_lowercase()) {
        if !existing.checked {
          existing.checked = true;
          changed += 1;
        }
      } else {
        anyhow::bail!("Unknown task \"{}\"", item.content);
      }
    }
    if changed == 0 {
      return Ok("Success - no changes.".to_string());
    }

    ctx.set(&StoryKeypath::TasksDeprecated.into_keypath(), &list.to_string()).await?;
    Ok(format!("Marked {changed} task(s) as visited."))
  }

  /// Uncheck one or more previously checked tasks, marking them as
  /// outstanding yet again. One task per line. Exact matches only!
  /// @contents Timeline event(s) to revert to outstanding, one per line.
  /// @deprecated in favor of quest book
  #[tool(hidden)]
  async fn uncheck_task(&self, ctx: GameStateView, contents: String) -> anyhow::Result<String> {
    let requested = Self::parse_tasklist_input(&contents)?;
    let mut list = Self::read_tasklist(&ctx).await?;

    let mut changed = 0;
    for item in requested.0 {
      if let Some(existing) = list.0.iter_mut().find(|e| e.content.to_lowercase() == item.content.to_lowercase())
      {
        if existing.checked {
          existing.checked = false;
          changed += 1;
        }
      } else {
        anyhow::bail!("Unknown task \"{}\"", item.content);
      }
    }
    if changed == 0 {
      return Ok("Success - no changes.".to_string());
    }

    ctx.set(&StoryKeypath::TasksDeprecated.into_keypath(), &list.to_string()).await?;
    Ok(format!("Marked {changed} task(s) as outstanding again."))
  }

  /// Create a whole new questline with the given name in the quest
  /// book. You may provide `initial_objectives` if any. For objectives,
  /// use markdown checklists + markdown strikethrough to mark pending,
  /// completed & failed objectives, for example:
  /// `[ ] Pending objective`
  /// `[ ] ~~Failed objective~~` (strikethrough without checkmark)
  /// `[x] Successful objective` (checked item)
  ///
  /// Fails if a pending quest with the same title already exists;
  /// finalize it or rewrite its objectives via `set_quest_objectives`
  /// instead. Returns the new quest's unique ID.
  /// @questline The name or title of the new questline.
  /// @initial_objectives Objectives to seed the quest with, if any.
  async fn create_quest(
    &self,
    ctx: GameStateView,
    questline: String,
    initial_objectives: Vec<String>
  ) -> anyhow::Result<String> {
    let title = questline.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.is_empty() {
      return Err(EngineError::validation("quest title must not be empty").into());
    }

    let objectives = initial_objectives
      .into_iter()
      .map(|s| s.parse::<QuestObjective>())
      .collect::<Result<Vec<_>, _>>()
      .map_err(|e| anyhow::anyhow!("Failed parsing quest objectives: {e}"))?;

    let quests = Self::read_quests(&ctx).await?;
    let title_lower = title.to_lowercase();
    for (key, quest) in &quests {
      if quest.status.is_pending() && quest.title.trim().to_lowercase() == title_lower {
        return Err(EngineError::validation(format!(
          "a pending quest titled {title} already exists (unique ID: {key}) - finalize it or rewrite its objectives via set_quest_objectives instead"
        )).into());
      }
    }

    let id = next_id("quest", quests.keys().map(String::as_str));
    ctx.set(
      &StoryKeypath::Quest(id.clone()).into_keypath(),
      &QuestV1 { title: title.clone(), objectives, status: QuestStatus::Pending },
    ).await?;

    Ok(format!("Quest \"{title}\" added to the quest book (unique ID: {id})."))
  }

  /// Fully rewrite objectives of a quest by its ID. Use markdown checklists
  /// + markdown strikethrough to mark pending, completed & failed objectives,
  /// for example:
  /// `[ ] Pending objective`
  /// `[ ] ~~Failed objective~~` (strikethrough without checkmark)
  /// `[x] Successful objective` (checked item)
  /// An empty array clears the quest's objectives.
  /// @quest_id Unique ID of the questline.
  /// @objectives Array of objectives to set.
  async fn set_quest_objectives(
    &self,
    ctx: GameStateView,
    quest_id: String,
    objectives: Vec<String>,
  ) -> anyhow::Result<String> {
    let id = quest_id.trim().to_string();
    if id.is_empty() {
      return Err(EngineError::validation("quest ID must not be empty").into());
    }

    let mut quests = Self::read_quests(&ctx).await?;
    let Some(quest) = quests.get_mut(id.as_str()) else {
      return Err(EngineError::not_found(format!("no quest with unique ID {id}")).into());
    };

    quest.objectives = objectives
      .into_iter()
      .map(|s| s.parse::<QuestObjective>())
      .collect::<Result<Vec<_>, _>>()
      .map_err(|e| anyhow::anyhow!("Failed to parse quest objectives: {e}"))?;

    ctx.set(&StoryKeypath::Quest(id.clone()).into_keypath(), quest).await?;
    if quest.objectives.is_empty() {
      return Ok(format!("Cleared the objectives of quest {id}."));
    }
    Ok(format!(
      "Set {} objective(s) for quest {id}.",
      quest.objectives.len()
    ))
  }

  /// Finalize a quest by its ID, marking it either as success or
  /// failure. Finalized quests are struck through in the quest book
  /// context and leave the active rotation — only call this once the
  /// quest's story arc has actually concluded.
  /// @quest_id Unique ID of the questline to finalize.
  /// @success Whether the quest was successfully cleared or failed.
  async fn finalize_quest(
    &self,
    ctx: GameStateView,
    quest_id: String,
    success: bool,
  ) -> anyhow::Result<String> {
    let id = quest_id.trim().to_string();
    if id.is_empty() {
      return Err(EngineError::validation("quest ID must not be empty").into());
    }

    let mut quests = Self::read_quests(&ctx).await?;
    let Some(quest) = quests.get_mut(id.as_str()) else {
      return Err(EngineError::not_found(format!("no quest with unique ID {id}")).into());
    };
    quest.status = if success { QuestStatus::Success } else { QuestStatus::Failure };

    ctx.set(&StoryKeypath::Quest(id.clone()).into_keypath(), quest).await?;
    Ok(format!(
      "Quest \"{}\" ({id}) finalized as {}.",
      quest.title,
      if success { "successfully cleared" } else { "failed" },
    ))
  }

  /// Get the objectives of a quest by its ID. The objectives are returned
  /// one per line in markdown checklist format — `[ ] pending`,
  /// `[x] completed`, `[ ] ~~failed~~` — feed them back into
  /// `set_quest_objectives` to rewrite them.
  /// @quest_id Unique ID of the questline.
  async fn get_quest_objectives(&self, ctx: GameStateView, quest_id: String) -> anyhow::Result<String> {
    let id = quest_id.trim().to_string();
    if id.is_empty() {
      return Err(EngineError::validation("quest ID must not be empty").into());
    }

    let quests = Self::read_quests(&ctx).await?;
    let Some(quest) = quests.get(id.as_str()) else {
      return Err(EngineError::not_found(format!("no quest with unique ID {id}")).into());
    };

    if quest.objectives.is_empty() {
      return Ok(format!("Quest \"{}\" ({id}) has no objectives.", quest.title));
    }
    Ok(format!(
      "Quest \"{}\" (ID {id}) objectives:\n{}",
      quest.title,
      quest.objectives
        .iter()
        .map(QuestObjective::to_string)
        .collect::<Vec<_>>()
        .join("\n")
    ))
  }

  /// Close the current chapter under the given title and begin a new,
  /// empty one. Only call this once the current chapter actually contains
  /// recorded events — never at the very start of the story, and never to
  /// pre-name a future chapter. A good moment is a significant shift in
  /// plot, location or cast; give the closing chapter an appropriate,
  /// descriptive title that differs from all previous chapters' titles.
  /// Closing a chapter makes the engine produce a concise summary of it
  /// from the recorded events.
  /// @title A descriptive title for the chapter that just ended.
  #[tool(alias = "begin_chapter")]
  async fn close_chapter_and_open_new(&self, ctx: GameStateView, title: String) -> anyhow::Result<String> {
    let title = title.trim().to_string();
    if title.is_empty() {
      return Err(EngineError::validation("chapter title must not be empty").into());
    }

    let mut chapters = Self::read_chapters(&ctx).await?;
    let title_lower = title.to_lowercase();
    for (i, chapter) in chapters.iter().enumerate() {
      if !chapter.title.trim().is_empty() && chapter.title.trim().to_lowercase() == title_lower {
        return Err(EngineError::validation(format!(
          "chapter {} is already titled \"{title}\" - pick a distinct, descriptive title for the chapter that is closing now",
          i + 1,
        )).into());
      }
    }

    let Some(active) = chapters.last_mut() else {
      unreachable!("read_chapters always yields an active chapter")
    };
    active.title = title;
    chapters.push(ChapterV2::default());

    ctx.set(&StoryKeypath::Chapters.into_keypath(), &chapters).await?;
    Ok("Began a new chapter.".to_string())
  }

  /// Append event bullets to the current chapter's notes. Note down
  /// important events as they happen, one bullet point per event, each line
  /// starting with "- ". DO NOT repeat existing chapter notes. DO NOT go into
  /// much detail; these notes are intended for a rough overview of events.
  /// @notes The event bullets to record.
  /// @deprecated due to recurrent issues with agents' usage.
  #[tool(hidden)]
  async fn note_events(&self, ctx: GameStateView, notes: String) -> anyhow::Result<String> {
    let new_list = BulletList::parse(&notes)?;

    let mut chapters = Self::read_chapters(&ctx).await?;
    let Some(last) = chapters.last_mut() else {
      unreachable!("read_chapters always yields an active chapter")
    };
    let existing = BulletList::parse(&last.notes)?;
    last.notes = existing.merge(&new_list).to_string();

    ctx.set(&StoryKeypath::Chapters.into_keypath(), &chapters).await?;
    Ok("Chapter notes updated.".to_string())
  }

  /// Fully rewrite the event record of the current chapter: the provided
  /// bullets REPLACE all previously recorded events of THE CURRENT CHAPTER.
  /// Provide the COMPLETE record of the chapter's events so far, as a concise
  /// markdown bullet list: one bullet point per event, each line starting with
  /// "- ". Do not go into much detail; chapter notes are intended to provide
  /// a CONCISE OVERVIEW of important events in this chapter.
  /// @notes The complete, new event bullets for the current chapter.
  #[tool(alias = "replace_events")]
  async fn replace_events_of_current_chapter(&self, ctx: GameStateView, notes: String) -> anyhow::Result<String> {
    let new_list = BulletList::parse(&notes)?;

    let mut chapters = Self::read_chapters(&ctx).await?;
    let Some(last) = chapters.last_mut() else {
      unreachable!("read_chapters always yields an active chapter")
    };
    last.notes = new_list.to_string();

    ctx.set(&StoryKeypath::Chapters.into_keypath(), &chapters).await?;
    Ok("Chapter notes replaced.".to_string())
  }

  /// Get all the notes of the given chapter number. These notes provide an
  /// overview of what happened during this chapter.
  /// @chapter_number 1-based index of the chapter.
  async fn get_chapter_notes(&self, ctx: GameStateView, chapter_number: usize) -> anyhow::Result<String> {
    let chapters: Vec<ChapterV2> = ctx.get(Self::ID.into(), &StoryKeypath::Chapters.into_keypath())
      .await
      .ok_or_else(|| anyhow::anyhow!("Chapters missing"))??;
    if chapter_number > chapters.len() {
      anyhow::bail!("Chapter {chapter_number} out of bounds");
    }
    Ok(format!("Chapter {chapter_number} notes:\n{}", chapters[chapter_number - 1].notes))
  }
}

impl From<StoryModule> for super::GameplayModule {
  fn from(value: StoryModule) -> Self {
    Self::Story(value)
  }
}

/// Read-only snapshot of the story module's long-term state, for context
/// building & GUI. The story premise lives on the session
/// (`SessionV2::exposition`), not in gamestate.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StoryState {
  /// @deprecated in favor of an in-turns solution
  pub summary_deprecated: String,
  pub chapters: Vec<ChapterV2>,
  /// The quest book, keyed by the quests' unique IDs.
  #[serde(default)]
  pub quests: BTreeMap<String, QuestV1>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ChapterV2 {
  /// Title of this chapter.
  #[serde(default)]
  pub title: String,
  /// Bullet-point record of important events of this chapter, as a markdown
  /// bullet list.
  #[serde(default)]
  pub notes: String,
  /// Concise summary of this chapter, generated by the engine with the
  /// Summarizer model once the chapter is closed. Empty until then.
  #[serde(default)]
  pub summary: String,
}

/// One quest in the quest book.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct QuestV1 {
  /// Title of this questline.
  pub title: String,
  /// Objectives of this quest.
  #[serde(default)]
  pub objectives: Vec<QuestObjective>,
  /// Lifecycle state of the quest: pending while its story arc is open,
  /// success/failure once finalized via `finalize_quest`.
  #[serde(default)]
  pub status: QuestStatus,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub enum QuestStatus {
  #[default]
  Pending,
  Success,
  Failure,
}

impl QuestStatus {
  #[inline]
  pub fn is_pending(&self) -> bool {
    matches!(self, Self::Pending)
  }

  #[inline]
  pub fn is_done(&self) -> bool {
    !self.is_pending()
  }

  #[inline]
  pub fn is_success(&self) -> bool {
    matches!(self, Self::Success)
  }

  #[inline]
  pub fn is_failure(&self) -> bool {
    matches!(self, Self::Failure)
  }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct QuestObjective {
  label: String,
  status: QuestStatus,
}

impl std::fmt::Display for QuestObjective {
  fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
    let label = &self.label;
    match self.status {
      QuestStatus::Pending => write!(f, "[ ] {label}"),
      QuestStatus::Success => write!(f, "[x] {label}"),
      QuestStatus::Failure => write!(f, "[ ] ~~{label}~~"),
    }
  }
}

impl FromStr for QuestObjective {
  type Err = anyhow::Error;

  fn from_str(s: &str) -> Result<Self, Self::Err> {
    let mut chars = s.trim().chars().peekable();
    let mut status = QuestStatus::Pending;

    chars.consume(&'[')?;
    match chars.next() {
      Some(' ') => {}
      Some('x') => {
        status = QuestStatus::Success;
      }
      _ => anyhow::bail!("Invalid quest objective format: expected markdown checklist syntax"),
    }
    chars.consume(&']')?;

    let mut chars = chars.skip_while(|c| c.is_whitespace()).peekable();
    let mut label: String;

    let is_strikethru = chars.try_consume(&'~');
    if is_strikethru {
      if !chars.try_consume(&'~') {
        anyhow::bail!("Invalid leading tilde (broken markdown strikethrough)");
      }

      label = String::new();
      while let Some(c) = chars.peek() {
        if *c == '~' { break };
        label.push(*c);
        chars.next();
      }

      if !chars.try_consume(&'~') {
        anyhow::bail!("Missing tailing tilde (broken markdown strikethrough)");
      }
      if !chars.try_consume(&'~') {
        anyhow::bail!("Missing tailing tilde (broken markdown strikethrough)");
      }

      // Strikethrough without a checkmark marks the objective failed —
      // checked strikethroughs keep their completed status.
      if status == QuestStatus::Pending {
        status = QuestStatus::Failure;
      }
    } else {
      label = chars.collect();
    }

    Ok(QuestObjective { label, status })
  }
}

pub(crate) enum StoryKeypath {
  TasksDeprecated,
  SummaryDeprecated,
  Chapters,
  ChapterSummary(usize),
  Quests,
  Quest(String),
}

impl IntoKeypath for StoryKeypath {
  fn iter_keypath(&self) -> impl Iterator<Item = Cow<'_, str>> {
    let mut i = 0usize;
    std::iter::from_fn(move || {
      let ret = match (self, i) {
        (Self::TasksDeprecated, 0) => Some("tasks".into()),
        (Self::SummaryDeprecated, 0) => Some("summary".into()),
        (Self::Chapters, 0) => Some("chapters".into()),
        (Self::ChapterSummary(_), 0) => Some("chapters".into()),
        (Self::ChapterSummary(idx), 1) => Some(idx.to_string().into()),
        (Self::ChapterSummary(_), 2) => Some("summary".into()),
        (Self::Quests, 0) => Some("quests".into()),
        (Self::Quest(_), 0) => Some("quests".into()),
        (Self::Quest(id), 1) => Some(id.as_str().into()),
        _ => None,
      };
      if ret.is_some() {
        i += 1;
      }
      ret
    })
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use crate::game::module::IGameplayModule;

  fn state() -> GameState {
    GameState::new(Default::default(), vec![StoryModule::ID.to_string()], None).unwrap()
  }

  #[tokio::test]
  async fn manage_timeline_roundtrip() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.manage_timeline(view, "[x] intro\n[ ] the city".to_string()).await.unwrap();
    let mut f = PromptFormatter::new();
    module.context(state, &mut f).await.unwrap();
    assert!(f.finish().contains("## Task List"));
  }

  #[tokio::test]
  async fn manage_timeline_merges_instead_of_replacing() {
    let module = StoryModule::default();
    let view = state().view(StoryModule::ID.to_string());

    module.manage_timeline(view.clone(), "[ ] intro\n[x] the road".to_string()).await.unwrap();
    // Checks off `intro`, appends `the city` at the end; `the road` stays.
    module.manage_timeline(view.clone(), "[x] intro\n[ ] the city".to_string()).await.unwrap();
    // Uncheck (`intro`) and remove (`the road`) attempts are ignored.
    module.manage_timeline(view.clone(), "[ ] intro".to_string()).await.unwrap();

    let timeline = view.get::<String>(StoryModule::ID.into(), &StoryKeypath::TasksDeprecated.into_keypath())
      .await
      .transpose()
      .unwrap()
      .unwrap();
    assert_eq!(timeline, "- [x] intro\n- [x] the road\n- [ ] the city");
  }

  #[tokio::test]
  async fn read_defaults_empty() {
    let story = StoryModule::read(&state()).await.unwrap();
    assert_eq!(story, StoryState::default());
  }

  #[test]
  fn chapter_v2_defaults_missing_fields() {
    // Chapters persisted before summaries existed deserialize unchanged, and
    // sidebar removals of the title/notes keys (empty-string edits) don't
    // break deserialization either:
    let chapter: ChapterV2 = serde_json::from_str(
      r#"{"title": "The Long Road", "notes": "- met a merchant"}"#,
    ).unwrap();
    assert_eq!(chapter.summary, "");
    let chapter: ChapterV2 = serde_json::from_str(r#"{"summary": "done"}"#).unwrap();
    assert!(chapter.title.is_empty());
    assert!(chapter.notes.is_empty());
  }

  #[tokio::test]
  async fn begin_chapter_rejects_duplicate_titles() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.note_events(view.clone(), "- met a merchant".to_string()).await.unwrap();
    module.close_chapter_and_open_new(view.clone(), "The Long Road".to_string()).await.unwrap();
    module.note_events(view.clone(), "- arrived at the gates".to_string()).await.unwrap();

    // Re-closing under the previous chapter's title (any casing or padding)
    // is rejected — chapters must stay distinguishable:
    for title in ["The Long Road", "the long road", "  The Long Road  "] {
      let err = module
        .close_chapter_and_open_new(view.clone(), title.to_string())
        .await
        .unwrap_err();
      assert!(err.to_string().contains("chapter 1"), "expected {title:?} to be rejected");
    }

    // A distinct title still closes the chapter:
    module.close_chapter_and_open_new(view.clone(), "The City".to_string()).await.unwrap();
    let story = StoryModule::read(&state).await.unwrap();
    assert_eq!(story.chapters.len(), 3);
    assert_eq!(story.chapters[1].title, "The City");
    assert_eq!(story.chapters[1].notes, "- arrived at the gates\n");
  }

  #[tokio::test]
  async fn context_renders_chapter_summaries() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.note_events(view.clone(), "- met a merchant".to_string()).await.unwrap();
    module.close_chapter_and_open_new(view.clone(), "The Long Road".to_string()).await.unwrap();

    // The engine (not the agent) writes chapter summaries after closing:
    let mut chapters = StoryModule::read(&state).await.unwrap().chapters;
    chapters[0].summary = "The party met a merchant on the road.".to_string();
    view.set(&StoryKeypath::Chapters.into_keypath(), &chapters).await.unwrap();

    let mut f = PromptFormatter::new();
    module.context(state, &mut f).await.unwrap();
    let text = f.finish();
    assert!(text.contains("### Chapter 1: The Long Road"));
    assert!(text.contains("The party met a merchant on the road."));
    // The active chapter stays untitled & is marked as in progress:
    assert!(text.contains("Chapter 2: current chapter, in progress"));
  }

  #[tokio::test]
  async fn chapters_bootstrap_on_first_tool_use() {
    let state = state();
    let module = StoryModule::default();

    module.note_events(state.view(StoryModule::ID.to_string()), "- a lone traveler arrives".to_string()).await.unwrap();

    let story = StoryModule::read(&state).await.unwrap();
    assert_eq!(story.chapters.len(), 1);
    assert!(story.chapters[0].title.is_empty());
    assert_eq!(story.chapters[0].notes, "- a lone traveler arrives\n");
  }

  #[tokio::test]
  async fn note_events_appends_and_dedupes() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.note_events(view.clone(), "- a traveler arrives".to_string()).await.unwrap();
    // Next call records only the new events — earlier notes survive.
    module.note_events(view.clone(), "- meets the merchant".to_string()).await.unwrap();
    // Re-submitting the full list is safe: duplicates are ignored.
    module.note_events(view.clone(), "- a traveler arrives\n- meets the merchant\n- buys a horse".to_string()).await.unwrap();

    let story = StoryModule::read(&state).await.unwrap();
    assert_eq!(
      story.chapters[0].notes,
      "- a traveler arrives\n- meets the merchant\n- buys a horse\n"
    );
  }

  #[tokio::test]
  async fn begin_chapter_titles_the_closing_chapter() {
    let state = state();
    let module = StoryModule::default();

    // Chapter 1 happens, then gets titled as it closes; each begin_chapter
    // opens the next untitled chapter.
    module.note_events(state.view(StoryModule::ID.to_string()), "- met a merchant\n- bought a horse".to_string()).await.unwrap();
    module.close_chapter_and_open_new(state.view(StoryModule::ID.to_string()), "The Long Road".to_string()).await.unwrap();
    module.note_events(state.view(StoryModule::ID.to_string()), "- arrived at the gates".to_string()).await.unwrap();
    module.close_chapter_and_open_new(state.view(StoryModule::ID.to_string()), "The City".to_string()).await.unwrap();

    let story = StoryModule::read(&state).await.unwrap();
    assert_eq!(story.chapters.len(), 3);
    assert_eq!(story.chapters[0].title, "The Long Road");
    assert_eq!(story.chapters[0].notes, "- met a merchant\n- bought a horse\n");
    assert_eq!(story.chapters[1].title, "The City");
    assert_eq!(story.chapters[1].notes, "- arrived at the gates\n");
    // The newly opened chapter remains an untitled, noteless stub.
    assert_eq!(story.chapters[2], ChapterV2::default());
  }

  #[tokio::test]
  async fn begin_chapter_rejects_empty_title() {
    let state = state();
    let module = StoryModule::default();

    assert!(module.close_chapter_and_open_new(state.view(StoryModule::ID.to_string()), String::new()).await.is_err());
    assert!(module.close_chapter_and_open_new(state.view(StoryModule::ID.to_string()), "   ".to_string()).await.is_err());
    // Nothing was persisted — not even a bootstrapped chapter.
    let story = StoryModule::read(&state).await.unwrap();
    assert!(story.chapters.is_empty());
  }

  #[tokio::test]
  async fn replace_events_replaces_wholesale() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.note_events(view.clone(), "- a traveler arrives\n- meets the merchant".to_string()).await.unwrap();
    // The provided list fully replaces the chapter's notes.
    module.replace_events_of_current_chapter(view.clone(), "- the merchant turns out to be a spy".to_string()).await.unwrap();

    let story = StoryModule::read(&state).await.unwrap();
    assert_eq!(story.chapters[0].notes, "- the merchant turns out to be a spy\n");

    // An empty record is valid: it clears the chapter's notes.
    module.replace_events_of_current_chapter(view, String::new()).await.unwrap();
    let story = StoryModule::read(&state).await.unwrap();
    assert_eq!(story.chapters[0].notes, "");
  }

  #[tokio::test]
  async fn replace_events_only_touches_active_chapter() {
    let state = state();
    let module = StoryModule::default();

    module.note_events(state.view(StoryModule::ID.to_string()), "- met a merchant".to_string()).await.unwrap();
    module.close_chapter_and_open_new(state.view(StoryModule::ID.to_string()), "The City".to_string()).await.unwrap();
    module.replace_events_of_current_chapter(state.view(StoryModule::ID.to_string()), "- city events".to_string()).await.unwrap();

    let story = StoryModule::read(&state).await.unwrap();
    assert_eq!(story.chapters[0].notes, "- met a merchant\n");
    assert_eq!(story.chapters[1].notes, "- city events\n");
  }

  #[tokio::test]
  async fn replace_events_rejects_non_bullets() {
    let state = state();
    let module = StoryModule::default();
    assert!(module.replace_events_of_current_chapter(state.view(StoryModule::ID.to_string()), "plain prose".to_string()).await.is_err());
  }

  #[tokio::test]
  async fn note_events_rejects_non_bullets() {
    let state = state();
    let module = StoryModule::default();
    assert!(module.note_events(state.view(StoryModule::ID.to_string()), "plain prose".to_string()).await.is_err());
    // Even after a chapter exists:
    module.close_chapter_and_open_new(state.view(StoryModule::ID.to_string()), "T".to_string()).await.unwrap();
    assert!(module.note_events(state.view(StoryModule::ID.to_string()), "plain prose".to_string()).await.is_err());
  }

  #[tokio::test]
  async fn add_task_appends_outstanding() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.add_task(view.clone(), "find a map".to_string()).await.unwrap();
    // Prefixes are optional; duplicates (any casing) are not re-added.
    module
      .add_task(view.clone(), "- [ ] FIND A MAP\n[ ] visit the market".to_string())
      .await
      .unwrap();

    let timeline = view.get::<String>(StoryModule::ID.into(), &StoryKeypath::TasksDeprecated.into_keypath())
      .await
      .transpose()
      .unwrap()
      .unwrap();
    assert_eq!(timeline, "- [ ] find a map\n- [ ] visit the market");
  }

  #[tokio::test]
  async fn check_marks_visited_and_rejects_unknown() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.add_task(view.clone(), "find a map\nvisit the market".to_string()).await.unwrap();
    module.check_task(view.clone(), "- [x] Find a Map".to_string()).await.unwrap();

    let timeline = view.get::<String>(StoryModule::ID.into(), &StoryKeypath::TasksDeprecated.into_keypath())
      .await
      .transpose()
      .unwrap()
      .unwrap();
    assert_eq!(timeline, "- [x] find a map\n- [ ] visit the market");

    // Unknown events fail the call...
    assert!(module.check_task(view.clone(), "the merchant betrays us".to_string()).await.is_err());
    // ...and re-checking a visited event changes nothing.
    let msg = module.check_task(view.clone(), "FIND A MAP".to_string()).await.unwrap();
    assert!(msg.contains("no changes"));
  }

  #[tokio::test]
  async fn uncheck_reverts_visited_events() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.add_task(view.clone(), "find a map".to_string()).await.unwrap();
    module.check_task(view.clone(), "find a map".to_string()).await.unwrap();

    // Unknown events fail the call:
    assert!(module.uncheck_task(view.clone(), "never planned".to_string()).await.is_err());
    module.uncheck_task(view.clone(), "- [x] FIND A MAP".to_string()).await.unwrap();

    let timeline = state.view(StoryModule::ID.to_string())
      .get::<String>(StoryModule::ID.into(), &StoryKeypath::TasksDeprecated.into_keypath())
      .await
      .transpose()
      .unwrap()
      .unwrap();
    assert_eq!(timeline, "- [ ] find a map");

    // Unchecking an already-outstanding event changes nothing:
    let msg = module.uncheck_task(view.clone(), "find a map".to_string()).await.unwrap();
    assert!(msg.contains("no changes"));
  }

  #[tokio::test]
  async fn task_input_rejects_empty() {
    let module = StoryModule::default();
    let view = state().view(StoryModule::ID.to_string());
    for contents in ["", "   \n  ", "- \n[ ]", "*"] {
      assert!(module.add_task(view.clone(), contents.to_string()).await.is_err());
      assert!(module.check_task(view.clone(), contents.to_string()).await.is_err());
      assert!(module.uncheck_task(view.clone(), contents.to_string()).await.is_err());
    }
    assert!(view.get::<String>(StoryModule::ID.into(), &StoryKeypath::TasksDeprecated.into_keypath()).await.transpose().unwrap().is_none());
  }

  #[test]
  fn quest_objective_parsing() {
    // Pending, completed & failed checklist syntax:
    let parsed = |s: &str| s.parse::<QuestObjective>().unwrap();
    assert_eq!(parsed("[ ] find the map"), QuestObjective { label: "find the map".to_string(), status: QuestStatus::Pending });
    assert_eq!(parsed("[x] find the map"), QuestObjective { label: "find the map".to_string(), status: QuestStatus::Success });
    assert_eq!(parsed("[ ] ~~find the map~~"), QuestObjective { label: "find the map".to_string(), status: QuestStatus::Failure });
    // Surrounding whitespace is trimmed; internal whitespace survives:
    assert_eq!(parsed("  [x]  find  the map  "), QuestObjective { label: "find  the map".to_string(), status: QuestStatus::Success });
    // A checked strikethrough reads as completed (the checkmark wins):
    assert_eq!(parsed("[x] ~~find the map~~"), QuestObjective { label: "find the map".to_string(), status: QuestStatus::Success });

    // Malformed input is rejected:
    for bad in ["plain prose", "[]", "[y] wat", "[ ] ~~unclosed", ""] {
      assert!(bad.parse::<QuestObjective>().is_err(), "expected {bad:?} to be rejected");
    }

    // Rendering round-trips: every canonical string parses back to the same objective.
    for objective in [
      QuestObjective { label: "find the map".to_string(), status: QuestStatus::Pending },
      QuestObjective { label: "find the map".to_string(), status: QuestStatus::Success },
      QuestObjective { label: "find the map".to_string(), status: QuestStatus::Failure },
    ] {
      assert_eq!(objective.to_string().parse::<QuestObjective>().unwrap(), objective);
    }
  }

  #[test]
  fn quest_v1_tolerates_partial_json() {
    // Objectives & status default when missing from persisted JSON:
    let quest: QuestV1 = serde_json::from_str(r#"{"title": "The Lost Map"}"#).unwrap();
    assert_eq!(quest.title, "The Lost Map");
    assert!(quest.objectives.is_empty());
    assert_eq!(quest.status, QuestStatus::Pending);
    // Status serializes as a plain string tag:
    assert_eq!(serde_json::to_string(&QuestStatus::Success).unwrap(), r#""Success""#);
  }

  #[test]
  fn quests_order_numerically() {
    let quests = BTreeMap::from([
      ("quest-10".to_string(), QuestV1 { title: "ten".to_string(), ..Default::default() }),
      ("quest-2".to_string(), QuestV1 { title: "two".to_string(), ..Default::default() }),
      ("quest-1".to_string(), QuestV1 { title: "one".to_string(), ..Default::default() }),
    ]);
    let ids: Vec<String> = StoryModule::ordered_quests(quests).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["quest-1", "quest-2", "quest-10"]);
  }

  #[tokio::test]
  async fn create_quest_assigns_sequential_ids() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    let msg = module.create_quest(view.clone(), "Find the lost map".to_string(), vec!["[ ] find the map".to_string()]).await.unwrap();
    assert!(msg.contains("quest-1"));

    let msg = module.create_quest(view.clone(), "Bandit trouble".to_string(), vec![]).await.unwrap();
    assert!(msg.contains("quest-2"));

    let story = StoryModule::read(&state).await.unwrap();
    assert_eq!(story.quests.len(), 2);
    assert_eq!(story.quests["quest-1"].title, "Find the lost map");
    assert_eq!(
      story.quests["quest-1"].objectives,
      vec![QuestObjective { label: "find the map".to_string(), status: QuestStatus::Pending }]
    );
    assert!(story.quests["quest-1"].status.is_pending());
    assert!(story.quests["quest-2"].objectives.is_empty());
  }

  #[tokio::test]
  async fn create_quest_validates() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    // Empty titles are rejected:
    assert!(module.create_quest(view.clone(), "   ".to_string(), vec![]).await.is_err());
    // Objectives must use markdown checklist syntax:
    for bad in ["plain prose", "   ", "~~~~", "[y] wat"] {
      assert!(
        module.create_quest(view.clone(), "Title".to_string(), vec![bad.to_string()]).await.is_err(),
        "expected objective {bad:?} to be rejected"
      );
    }
    // Nothing was persisted:
    let story = StoryModule::read(&state).await.unwrap();
    assert!(story.quests.is_empty());
  }

  #[tokio::test]
  async fn create_quest_rejects_duplicate_pending_titles() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.create_quest(view.clone(), "Find the lost map".to_string(), vec![]).await.unwrap();
    // Duplicate pending titles (any casing) are rejected, pointing at the existing quest:
    let err = module.create_quest(view.clone(), "FIND THE LOST MAP".to_string(), vec![]).await.unwrap_err();
    assert!(err.to_string().contains("quest-1"));

    // After finalization the title becomes free again:
    module.finalize_quest(view.clone(), "quest-1".to_string(), true).await.unwrap();
    let msg = module.create_quest(view, "Find the lost map".to_string(), vec![]).await.unwrap();
    assert!(msg.contains("quest-2"));
  }

  #[tokio::test]
  async fn set_quest_objectives_replaces_wholesale() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.create_quest(
      view.clone(),
      "The Lost Map".to_string(),
      vec!["[ ] find the map".to_string(), "[ ] talk to the merchant".to_string()],
    ).await.unwrap();

    // The checklist marks each objective's state; the rewrite replaces all previous objectives:
    let msg = module.set_quest_objectives(
      view.clone(),
      "quest-1".to_string(),
      vec!["[x] find the map".to_string(), "[ ]   sell the map  ".to_string()],
    ).await.unwrap();
    assert!(msg.contains("2 objective"));

    let quest = StoryModule::read(&state).await.unwrap().quests["quest-1"].clone();
    assert_eq!(
      quest.objectives,
      vec![
        QuestObjective { label: "find the map".to_string(), status: QuestStatus::Success },
        QuestObjective { label: "sell the map".to_string(), status: QuestStatus::Pending },
      ]
    );

    // Unknown quest IDs fail the call:
    assert!(module.set_quest_objectives(view.clone(), "quest-404".to_string(), vec!["[ ] x".to_string()]).await.is_err());
    // Invalid checklist syntax fails the whole call, leaving the quest untouched:
    assert!(module.set_quest_objectives(view.clone(), "quest-1".to_string(), vec!["nonsense".to_string()]).await.is_err());
    let quest = StoryModule::read(&state).await.unwrap().quests["quest-1"].clone();
    assert_eq!(quest.objectives.len(), 2);
    // An empty array clears the objectives:
    module.set_quest_objectives(view, "quest-1".to_string(), vec![]).await.unwrap();
    let quest = StoryModule::read(&state).await.unwrap().quests["quest-1"].clone();
    assert!(quest.objectives.is_empty());
  }

  #[tokio::test]
  async fn finalize_quest_marks_outcome() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.create_quest(view.clone(), "The Lost Map".to_string(), vec![]).await.unwrap();
    module.create_quest(view.clone(), "Bandit trouble".to_string(), vec![]).await.unwrap();

    // Unknown quest IDs fail the call:
    assert!(module.finalize_quest(view.clone(), "quest-404".to_string(), true).await.is_err());

    module.finalize_quest(view.clone(), "quest-1".to_string(), true).await.unwrap();
    module.finalize_quest(view.clone(), "quest-2".to_string(), false).await.unwrap();

    let story = StoryModule::read(&state).await.unwrap();
    assert!(story.quests["quest-1"].status.is_success());
    assert!(story.quests["quest-2"].status.is_failure());

    // Re-finalizing overrides the outcome:
    module.finalize_quest(view, "quest-2".to_string(), true).await.unwrap();
    let story = StoryModule::read(&state).await.unwrap();
    assert!(story.quests["quest-2"].status.is_success());
  }

  #[tokio::test]
  async fn get_quest_objectives_roundtrip() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.create_quest(
      view.clone(),
      "The Lost Map".to_string(),
      vec!["[ ] find the map".to_string(), "[x] decode it".to_string(), "[ ] ~~burn it~~".to_string()],
    ).await.unwrap();

    let report = module.get_quest_objectives(view.clone(), "quest-1".to_string()).await.unwrap();
    // Objectives come back one per line in checklist format:
    assert!(report.contains("[ ] find the map"));
    assert!(report.contains("[x] decode it"));
    assert!(report.contains("[ ] ~~burn it~~"));
    // Unknown quest IDs fail the call:
    assert!(module.get_quest_objectives(view.clone(), "quest-404".to_string()).await.is_err());

    // Feeding the report's objective lines back into set round-trips the state:
    let lines: Vec<String> = report.lines().skip(1).map(str::to_string).collect();
    module.set_quest_objectives(view.clone(), "quest-1".to_string(), lines).await.unwrap();
    let quest = StoryModule::read(&state).await.unwrap().quests["quest-1"].clone();
    let expected: Vec<QuestObjective> = ["[ ] find the map", "[x] decode it", "[ ] ~~burn it~~"]
      .iter()
      .map(|s| s.parse().unwrap())
      .collect();
    assert_eq!(quest.objectives, expected);

    // A quest without objectives reports so instead of an empty list:
    module.create_quest(view.clone(), "Empty".to_string(), vec![]).await.unwrap();
    let report = module.get_quest_objectives(view, "quest-2".to_string()).await.unwrap();
    assert!(report.contains("no objectives"));
  }

  #[tokio::test]
  async fn context_renders_quest_book() {
    let state = state();
    let module = StoryModule::default();
    let view = state.view(StoryModule::ID.to_string());

    module.create_quest(
      view.clone(),
      "The Lost Map".to_string(),
      vec!["[ ] find the map".to_string(), "[x] decode it".to_string(), "[ ] ~~burn it~~".to_string()],
    ).await.unwrap();
    module.create_quest(view.clone(), "No objectives yet".to_string(), vec![]).await.unwrap();
    module.create_quest(view.clone(), "Bandit trouble".to_string(), vec![]).await.unwrap();
    module.create_quest(view.clone(), "Wild goose chase".to_string(), vec![]).await.unwrap();
    module.finalize_quest(view.clone(), "quest-3".to_string(), true).await.unwrap();
    module.finalize_quest(view.clone(), "quest-4".to_string(), false).await.unwrap();

    let mut f = PromptFormatter::new();
    module.context(state, &mut f).await.unwrap();
    let text = f.finish();

    assert!(text.contains("## Quest Book"));
    // Pending quests are unchecked & show their unique ID plus objective counts:
    assert!(text.contains("[ ] The Lost Map (ID: quest-1, 1 outstanding objectives, 2 completed)"));
    assert!(text.contains("[ ] No objectives yet (ID: quest-2, 0 outstanding objectives, 0 completed)"));
    // Cleared quests are checked; failed ones are struck through:
    assert!(text.contains("[x] Bandit trouble (ID: quest-3)"));
    assert!(text.contains("[ ] ~~Wild goose chase (ID: quest-4)~~"));
  }

  #[tokio::test]
  async fn context_omits_empty_quest_book() {
    let mut f = PromptFormatter::new();
    StoryModule::default().context(state(), &mut f).await.unwrap();
    assert!(!f.finish().contains("Quest Book"));
  }
}
