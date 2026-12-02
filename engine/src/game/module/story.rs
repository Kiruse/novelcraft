use std::borrow::Cow;

use kiruklaw_agent_loop::{AgentToolset, toolset};
use serde::{Deserialize, Serialize};

use crate::error::EngineError;
use crate::game::module::GameStateView;
use crate::game::state::GameState;
use crate::markdown::{BulletList, TodoItem, TodoList};
use crate::util::IntoKeypath;
use crate::util::prompting::{PromptFormatter, PromptifyError, PromptifyResult};

/// Persona of the one-shot summarizer model used during memory compression.
pub const SUMMARIZER_PERSONA: &str = r#"
You maintain the long-term memory of an interactive fiction session. You will
be given the current memory summary followed by a transcript of recent turns.
Merge the transcript into the summary: keep it a concise, factual narrative of
everything important that happened so far - characters met, key events,
promises made, unresolved threads, and the current situation. Preserve names
and details exactly. Omit filler and small talk. Output only the updated
summary.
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
  /// Overwrite the rolling story summary. Engine-internal; agents manage
  /// chapters via tools instead.
  pub(crate) async fn write_summary(state: &GameState, summary: String) -> Result<(), EngineError> {
    state.view(Self::id())
      .set(&StoryKeypath::Summary.into_keypath(), &summary)
      .await
  }

  /// Read the long-term story state. Missing keys default to empty.
  pub async fn read(state: &GameState) -> Result<StoryState, EngineError> {
    let Some(module) = state.get(Self::ID.into()) else {
      return Ok(Default::default());
    };
    let summary = module.get::<String>(&StoryKeypath::Summary.into_keypath()).await.transpose()?.unwrap_or_default();
    let chapters = module.get::<Vec<ChapterV2>>(&StoryKeypath::Chapters.into_keypath()).await.transpose()?.unwrap_or_default();
    Ok(StoryState { summary, chapters })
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
    let existing = ctx.get::<String>(Self::ID.into(), &StoryKeypath::Tasks.into_keypath())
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

  /// Render the agent-facing context: the timeline, the rolling story
  /// summary and the chapter history with each closed chapter's summary.
  /// The story premise is NOT part of this — the engine injects it from the
  /// session's exposition into the system prompt.
  pub async fn context(&self, state: GameState, f: &mut PromptFormatter) -> PromptifyResult {
    let Some(module) = state.get(Self::ID.into()) else { return Ok(()) };
    let tasks = module.get::<String>(&StoryKeypath::Tasks.into_keypath())
      .await
      .transpose()
      .map_err(|err| PromptifyError::generic(err.to_string()))?
      .unwrap_or_default()
      .trim()
      .to_string();
    let story = Self::read(&state).await
      .map_err(|err| PromptifyError::generic(err.to_string()))?;

    if !tasks.is_empty() {
      f.titleline(2, "Task List")?;
      f.writeline(&tasks)?;
    }

    if !story.summary.trim().is_empty() {
      f.titleline(2, "Rolling summary")?;
      f.writeline(&story.summary)?;
    }

    if !story.chapters.is_empty() {
      f.titleline(2, "Chapters")?;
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
    let keypath = StoryKeypath::Tasks.into_keypath();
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

    ctx.set(&StoryKeypath::Tasks.into_keypath(), &list.to_string()).await?;
    Ok(format!("Added {added} task(s)."))
  }

  /// Mark one or more existing tasks as checked & done. One task to
  /// check off per line. Exact matches only!
  /// @contents Timeline event(s) that have now happened, one per line.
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

    ctx.set(&StoryKeypath::Tasks.into_keypath(), &list.to_string()).await?;
    Ok(format!("Marked {changed} task(s) as visited."))
  }

  /// Uncheck one or more previously checked tasks, marking them as
  /// outstanding yet again. One task per line. Exact matches only!
  /// @contents Timeline event(s) to revert to outstanding, one per line.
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

    ctx.set(&StoryKeypath::Tasks.into_keypath(), &list.to_string()).await?;
    Ok(format!("Marked {changed} task(s) as outstanding again."))
  }

  /// Close the current chapter under the given title and begin a new,
  /// empty one. Only call this once the current chapter actually contains
  /// recorded events — never at the very start of the story, and never to
  /// pre-name a future chapter. A good moment is a significant shift in
  /// plot, location or cast; give the closing chapter an appropriate,
  /// descriptive title. Closing a chapter makes the engine produce a
  /// concise summary of it from the recorded events.
  /// @title A descriptive title for the chapter that just ended.
  #[tool(alias = "begin_chapter")]
  async fn close_chapter_and_open_new(&self, ctx: GameStateView, title: String) -> anyhow::Result<String> {
    let title = title.trim().to_string();
    if title.is_empty() {
      return Err(EngineError::validation("chapter title must not be empty").into());
    }

    let mut chapters = Self::read_chapters(&ctx).await?;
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
  pub summary: String,
  pub chapters: Vec<ChapterV2>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct ChapterV2 {
  /// Title of this chapter.
  pub title: String,
  /// Bullet-point record of important events of this chapter, as a markdown
  /// bullet list.
  pub notes: String,
  /// Concise summary of this chapter, generated by the engine with the
  /// Summarizer model once the chapter is closed. Empty until then.
  #[serde(default)]
  pub summary: String,
}

pub(crate) enum StoryKeypath {
  Tasks,
  Summary,
  Chapters,
  ChapterSummary(usize),
}

impl IntoKeypath for StoryKeypath {
  fn iter_keypath(&self) -> impl Iterator<Item = Cow<'_, str>> {
    let mut i = 0usize;
    std::iter::from_fn(move || {
      let ret = match (self, i) {
        (Self::Tasks, 0) => Some("tasks".into()),
        (Self::Summary, 0) => Some("summary".into()),
        (Self::Chapters, 0) => Some("chapters".into()),
        (Self::ChapterSummary(_), 0) => Some("chapters".into()),
        (Self::ChapterSummary(idx), 1) => Some(idx.to_string().into()),
        (Self::ChapterSummary(_), 2) => Some("summary".into()),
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

    let timeline = view.get::<String>(StoryModule::ID.into(), &StoryKeypath::Tasks.into_keypath())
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
  fn chapter_v2_defaults_missing_summary() {
    // Chapters persisted before summaries existed deserialize unchanged.
    let chapter: ChapterV2 = serde_json::from_str(
      r#"{"title": "The Long Road", "notes": "- met a merchant"}"#,
    ).unwrap();
    assert_eq!(chapter.summary, "");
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

    let timeline = view.get::<String>(StoryModule::ID.into(), &StoryKeypath::Tasks.into_keypath())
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

    let timeline = view.get::<String>(StoryModule::ID.into(), &StoryKeypath::Tasks.into_keypath())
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
      .get::<String>(StoryModule::ID.into(), &StoryKeypath::Tasks.into_keypath())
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
    assert!(view.get::<String>(StoryModule::ID.into(), &StoryKeypath::Tasks.into_keypath()).await.transpose().unwrap().is_none());
  }
}
