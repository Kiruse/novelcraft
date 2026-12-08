//! Generalized sidebar rendering of gameplay module contexts.
//!
//! [`ModuleContext`] is implemented per gameplay module to render its
//! sidebar section and to handle user edits to the module's state. The
//! [`DefaultModuleContext`] fallback renders any module's state as a tree
//! of labeled, editable leaves — so optional future modules show up in the
//! sidebar without extra work.

use dioxus::prelude::*;
use serde_json::Value;

use novelcraft_engine::game::module::story::StoryModule;

/// A path to a node within a module's state tree: object keys, with decimal
/// array indices for array containers.
pub type StatePath = Vec<String>;

/// Per-leaf editing state: the path of the leaf being edited + its draft.
pub type EditingLeaf = Option<(StatePath, String)>;

/// GUI-side renderer of a gameplay module's sidebar context, including
/// handling of user edits to the module's state.
pub trait ModuleContext {
  /// Sidebar section title.
  fn title(&self) -> String;
  /// Whether the section starts expanded.
  fn default_open(&self) -> bool {
    false
  }
  /// Whether the module's state contributes any content to the sidebar.
  fn has_content(&self, state: &Value) -> bool {
    state.as_object().is_some_and(|map| !map.is_empty())
  }
  /// Apply a leaf edit to the state tree, returning the updated tree.
  fn edit(&self, state: &Value, path: &StatePath, value: String) -> Value {
    set_path(state, path, Value::String(value))
  }
  /// Render the module context. Leaf edits flow through `editing` (draft
  /// state) and `on_commit` (applied via [`Self::edit`] and persisted by
  /// the caller). When `editable` is false, leaves render as static text.
  fn render(
    &self,
    state: &Value,
    editable: bool,
    editing: Signal<EditingLeaf>,
    on_commit: EventHandler<(StatePath, String)>,
  ) -> Element;
}

/// Resolve the sidebar renderer for a gameplay module ID. Custom
/// implementations take precedence; unknown modules fall back to the
/// generic tree editor.
pub fn module_context(module_id: &str) -> Box<dyn ModuleContext> {
  match module_id {
    StoryModule::ID => Box::new(StoryModuleContext),
    other => Box::new(DefaultModuleContext::new(other)),
  }
}

// ── Default tree renderer ────────────────────────────────────────────────────

/// Fallback renderer: shows the module state as a collapsible tree of
/// labeled, editable leaves.
pub struct DefaultModuleContext {
  title: String,
}

impl DefaultModuleContext {
  pub fn new(module_id: &str) -> Self {
    let title = match module_id {
      "npcs" => "NPCs".to_string(),
      "locations" => "Locations".to_string(),
      "player" => "Player".to_string(),
      "story" => "Story".to_string(),
      other => other.to_string(),
    };
    Self { title }
  }
}

impl ModuleContext for DefaultModuleContext {
  fn title(&self) -> String {
    self.title.clone()
  }

  fn render(
    &self,
    state: &Value,
    editable: bool,
    editing: Signal<EditingLeaf>,
    on_commit: EventHandler<(StatePath, String)>,
  ) -> Element {
    let entries: Vec<(String, &Value)> = state
      .as_object()
      .map(|map| map.iter().map(|(key, value)| (key.clone(), value)).collect())
      .unwrap_or_default();

    rsx! {
      div { class: "flex flex-col gap-3 text-sm",
        for (key, child) in entries {
          StateNode {
            key: "{key}",
            label: node_label(&key, child),
            value: child.clone(),
            path: vec![key.clone()],
            editable,
            editing,
            on_commit,
          }
        }
      }
    }
  }
}

/// Extend a state path by one segment.
fn child_path(path: &StatePath, segment: impl Into<String>) -> StatePath {
  let mut path = path.clone();
  path.push(segment.into());
  path
}

/// Label of a state tree node: when the node is an object carrying both a
/// `name` and an `id`/`key` (its own fields, else the map key it lives
/// under), the label is `{name} ({id|key})`; otherwise the key itself.
fn node_label(key: &str, value: &Value) -> String {
  let Some(map) = value.as_object() else { return key.to_string() };
  let Some(name) = map.get("name").and_then(Value::as_str).map(str::trim).filter(|name| !name.is_empty()) else {
    return key.to_string();
  };
  let id = map
    .get("id")
    .and_then(Value::as_str)
    .map(str::trim)
    .filter(|id| !id.is_empty())
    .or_else(|| map.get("key").and_then(Value::as_str).map(str::trim).filter(|id| !id.is_empty()))
    .unwrap_or(key);
  if id == name {
    name.to_string()
  } else {
    format!("{name} ({id})")
  }
}

/// A collapsible node header: a `▾/▸` toggle button (collapsed by default)
/// revealing its children when open. An optional `action` element (e.g. a
/// delete button) is rendered at the far right of the header row.
#[derive(Props, Clone, PartialEq)]
struct CollapsibleProps {
  label: String,
  children: Element,
  action: Option<Element>,
}

#[component]
fn Collapsible(props: CollapsibleProps) -> Element {
  let CollapsibleProps { label, children, action } = props;
  let mut open = use_signal(|| false);

  rsx! {
    div { class: "flex flex-col gap-1",
      div { class: "flex flex-row items-center gap-1",
        button {
          class: "flex flex-row items-center gap-1 flex-1 min-w-0 text-left text-nc-label text-xs cursor-pointer hover:opacity-80",
          onclick: move |_| open.toggle(),
          span { class: "w-3 flex-none", { if *open.read() { "\u{25be}" } else { "\u{25b8}" } } }
          span { { label } }
        }
        { action }
      }
      { open.read().then(move || rsx! {
          div { class: "flex flex-col gap-1 pl-3", { children } }
      }) }
    }
  }
}

/// A node in the module state tree. Intermediate nodes (objects & arrays)
/// render a collapsible header; leaves render through [`editable_leaf`].
#[derive(Props, Clone, PartialEq)]
struct StateNodeProps {
  label: String,
  value: Value,
  path: StatePath,
  editable: bool,
  editing: Signal<EditingLeaf>,
  on_commit: EventHandler<(StatePath, String)>,
}

#[component]
fn StateNode(props: StateNodeProps) -> Element {
  let StateNodeProps { label, value, path, editable, editing, on_commit } = props;

  match value {
    Value::Object(map) => {
      let children: Vec<(String, Value)> =
        map.iter().map(|(key, child)| (key.clone(), child.clone())).collect();
      rsx! {
        Collapsible { label,
          div { class: "flex flex-col gap-1",
            for (child_key, child) in children {
              StateNode {
                key: "{child_key}",
                label: node_label(&child_key, &child),
                value: child,
                path: child_path(&path, child_key),
                editable,
                editing,
                on_commit,
              }
            }
          }
        }
      }
    }
    Value::Array(items) => {
      let children: Vec<Value> = items.to_vec();
      rsx! {
        Collapsible { label,
          div { class: "flex flex-col gap-1",
            for (idx, child) in children.iter().enumerate() {
              StateNode {
                key: "[{idx}]",
                label: node_label(&format!("[{idx}]"), child),
                value: child.clone(),
                path: child_path(&path, idx.to_string()),
                editable,
                editing,
                on_commit,
              }
            }
          }
        }
      }
    }
    _ => rsx! {
      div { class: "flex flex-col gap-0.5",
        span { class: "text-nc-label text-xs", { label } }
        { editable_leaf(path, &value, editable, editing, on_commit) }
      }
    },
  }
}

/// An editable leaf: rendered as text until clicked, then a textarea that
/// commits on blur. When `editable` is false, renders as static text.
pub fn editable_leaf(
  path: StatePath,
  value: &Value,
  editable: bool,
  mut editing: Signal<EditingLeaf>,
  on_commit: EventHandler<(StatePath, String)>,
) -> Element {
  let text = match value {
    Value::String(s) => s.clone(),
    Value::Null => String::new(),
    other => other.to_string(),
  };

  if editable && editing.read().as_ref().is_some_and(|(p, _)| *p == path) {
    let draft = editing.read().as_ref().map(|(_, v)| v.clone()).unwrap_or_default();
    let original = text.clone();
    rsx! {
      textarea {
        class: "w-full bg-transparent resize-none px-2 py-1 border rounded-sm border-nc-border text-nc-text focus:border-nc-label focus:outline-none whitespace-pre-wrap",
        rows: "{draft.lines().count().max(1)}",
        value: "{draft}",
        onmounted: move |ev: MountedEvent| async move {
          let _ = ev.data.set_focus(true).await;
        },
        oninput: move |ev: FormEvent| {
          if let Some((_, draft)) = editing.write().as_mut() {
            *draft = ev.value();
          }
        },
        onblur: move |_| {
          let Some((path, draft)) = editing.write().take() else { return };
          if draft != original {
            on_commit.call((path, draft));
          }
        },
      }
    }
  } else {
    let click_text = text.clone();
    let empty = text.trim().is_empty();
    let leaf_class = if !editable {
      // Static text — the sidebar only edits on the last page.
      "whitespace-pre-wrap break-words min-h-4"
    } else if empty {
      "cursor-text rounded-sm hover:bg-nc-text/5 whitespace-pre-wrap break-words min-h-4 text-nc-text/40"
    } else {
      "cursor-text rounded-sm hover:bg-nc-text/5 whitespace-pre-wrap break-words min-h-4"
    };
    rsx! {
      div {
        class: leaf_class,
        onclick: move |_| editing.set(Some((path.clone(), click_text.clone()))),
        { if empty { "(empty)".to_string() } else { text } }
      }
    }
  }
}

/// Set the leaf at `path` within a state tree, treating decimal segments as
/// array indices where the container is an array. Clones on write.
pub fn set_path(state: &Value, path: &[String], value: Value) -> Value {
  let Some(first) = path.first() else {
    return value;
  };
  match state {
    // Missing intermediate objects materialize as empty containers.
    Value::Null => set_path(&Value::Object(Default::default()), path, value),
    Value::Array(items) => {
      let idx: usize = first.parse().unwrap_or(usize::MAX);
      let mut items = items.clone();
      match items.get_mut(idx) {
        None => {}
        Some(item) if path.len() == 1 => *item = value,
        Some(item) => *item = set_path(item, &path[1..], value),
      }
      Value::Array(items)
    }
    Value::Object(map) => {
      let mut map = map.clone();
      if path.len() == 1 {
        map.insert(first.clone(), value);
      } else {
        let child = map.get(first).cloned().unwrap_or(Value::Null);
        map.insert(first.clone(), set_path(&child, &path[1..], value));
      }
      Value::Object(map)
    }
    _ => value,
  }
}

/// Remove the leaf at `path` from a state tree, mirroring the engine's
/// manual-edit semantics for empty-string edits: decimal segments remove the
/// indexed array item (shifting later items up), object keys remove the key.
/// Out-of-bounds indices and missing keys are ignored.
pub fn remove_path(state: &Value, path: &[String]) -> Value {
  let Some(first) = path.first() else { return state.clone() };
  match state {
    Value::Array(items) => {
      let idx: usize = first.parse().unwrap_or(usize::MAX);
      let mut items = items.clone();
      if path.len() == 1 {
        if idx < items.len() {
          items.remove(idx);
        }
      } else if let Some(item) = items.get_mut(idx) {
        *item = remove_path(item, &path[1..]);
      }
      Value::Array(items)
    }
    Value::Object(map) => {
      let mut map = map.clone();
      if path.len() == 1 {
        map.remove(first);
      } else {
        let child = map.get_mut(first);
        if let Some(child) = child {
          *child = remove_path(child, &path[1..]);
        }
      }
      Value::Object(map)
    }
    _ => state.clone(),
  }
}

// ── Story module ─────────────────────────────────────────────────────────────

/// Custom renderer for the story module: tasks, rolling summary &
/// agent-maintained chapters, with editable leaves.
pub struct StoryModuleContext;

impl ModuleContext for StoryModuleContext {
  fn title(&self) -> String {
    "Story".to_string()
  }

  fn default_open(&self) -> bool {
    true
  }

  fn has_content(&self, state: &Value) -> bool {
    !state.get("tasks").and_then(Value::as_str).unwrap_or_default().trim().is_empty()
      || state.get("chapters").and_then(Value::as_array).is_some_and(|chapters| {
        chapters.iter().any(|chapter| {
          !chapter.get("title").and_then(Value::as_str).unwrap_or_default().trim().is_empty()
            || !chapter.get("notes").and_then(Value::as_str).unwrap_or_default().trim().is_empty()
        })
      })
  }

  fn render(
    &self,
    state: &Value,
    editable: bool,
    editing: Signal<EditingLeaf>,
    on_commit: EventHandler<(StatePath, String)>,
  ) -> Element {
    let quests = state.get("quests").and_then(Value::as_object).cloned().unwrap_or_default();
    let chapters = state.get("chapters").and_then(Value::as_array).cloned().unwrap_or_default();

    rsx! {
      div { class: "flex flex-col gap-3 text-sm",
        div { class: "flex flex-col gap-2",
          div { class: "text-nc-label", "Quest Book" }
          for (id, quest) in ordered_quests(quests) {
            QuestNode {
              key: "{id}",
              id: id.clone(),
              quest,
              editable,
              editing,
              on_commit,
            }
          }
        }
        div { class: "flex flex-col gap-2",
          div { class: "text-nc-label", "Chapters" }
          for (idx, chapter) in chapters.iter().enumerate() {
            {
              let title = chapter.get("title").and_then(Value::as_str).filter(|s| !s.trim().is_empty());
              let notes = chapter.get("notes").and_then(Value::as_str).unwrap_or_default();
              let summary = chapter.get("summary").and_then(Value::as_str).filter(|s| !s.trim().is_empty());
              // Deleting a chapter removes its array item, shifting all
              // subsequent chapters up — the engine's empty-value edit
              // semantics do exactly that.
              let delete_path = vec!["chapters".to_string(), idx.to_string()];
              rsx! {
                Collapsible { key: "{idx}", label: format!("Chapter {}", idx + 1),
                  action: editable.then(move || rsx! {
                    button {
                      class: "flex-none p-1 cursor-pointer text-nc-text/40 hover:text-nc-dangerfg",
                      title: "Delete chapter (later chapters shift up)",
                      onclick: move |_| on_commit.call((delete_path.clone(), String::new())),
                      svg {
                        class: "w-3.5 h-3.5",
                        view_box: "0 0 24 24",
                        fill: "none",
                        stroke: "currentColor",
                        stroke_width: "2",
                        stroke_linecap: "round",
                        stroke_linejoin: "round",
                        path { d: "M3 6h18" }
                        path { d: "M19 6v14c0 1-1 2-2 2H7c-1 0-2-1-2-2V6" }
                        path { d: "M8 6V4c0-1 1-2 2-2h4c1 0 2 1 2 2v2" }
                      }
                    }
                  }),
                  { title.map(|title| editable_leaf(
                      vec!["chapters".to_string(), idx.to_string(), "title".to_string()],
                      &Value::String(title.to_string()),
                      editable,
                      editing,
                      on_commit,
                  )) }
                  { summary.map(|summary| editable_leaf(
                      vec!["chapters".to_string(), idx.to_string(), "summary".to_string()],
                      &Value::String(summary.to_string()),
                      editable,
                      editing,
                      on_commit,
                  )) }
                  { editable_leaf(
                      vec!["chapters".to_string(), idx.to_string(), "notes".to_string()],
                      &Value::String(notes.to_string()),
                      editable,
                      editing,
                      on_commit,
                  ) }
                }
              }
            }
          }
        }
      }
    }
  }
}

/// Order quest entries by their numeric `quest-{n}` ID suffix (creation
/// order), falling back to key order for foreign keys.
fn ordered_quests(quests: serde_json::Map<String, Value>) -> Vec<(String, Value)> {
  let mut ordered: Vec<(String, Value)> = quests.into_iter().collect();
  ordered.sort_by(|(a, _), (b, _)| match (
    a.strip_prefix("quest-").and_then(|suffix| suffix.parse::<u64>().ok()),
    b.strip_prefix("quest-").and_then(|suffix| suffix.parse::<u64>().ok()),
  ) {
    (Some(a), Some(b)) => a.cmp(&b),
    _ => a.cmp(b),
  });
  ordered
}

/// Sidebar header label of a quest, mirroring the engine's quest-book
/// context rendering: `[ ] Title (ID, x outstanding, y completed)`,
/// `[x] Title (ID)` or `[ ] ~~Title (ID)~~`.
fn quest_label(id: &str, quest: &Value) -> String {
  let title = quest
    .get("title")
    .and_then(Value::as_str)
    .map(str::trim)
    .filter(|title| !title.is_empty())
    .unwrap_or(id);
  match quest.get("status").and_then(Value::as_str) {
    Some("Success") => format!("[x] {title} ({id})"),
    Some("Failure") => format!("[ ] ~~{title} ({id})~~"),
    _ => {
      let objectives = quest.get("objectives").and_then(Value::as_array);
      let total = objectives.map_or(0, |objs| objs.len());
      let completed = objectives.map_or(0, |objs| {
        objs.iter().filter(|obj| obj.get("status").and_then(Value::as_str) == Some("Success")).count()
      });
      format!("[ ] {title} ({id}, {} outstanding objectives, {completed} completed)", total - completed)
    }
  }
}

/// Checkbox symbol of a quest objective's status.
fn objective_symbol(status: Option<&str>) -> &'static str {
  match status {
    Some("Success") => "\u{2611}",
    Some("Failure") => "\u{2612}",
    _ => "\u{2610}",
  }
}

/// One quest in the sidebar quest book: an editable title & status plus its
/// objectives (each objective's label is editable; its status is shown as a
/// checkbox symbol).
#[derive(Props, Clone, PartialEq)]
struct QuestNodeProps {
  id: String,
  quest: Value,
  editable: bool,
  editing: Signal<EditingLeaf>,
  on_commit: EventHandler<(StatePath, String)>,
}

#[component]
fn QuestNode(props: QuestNodeProps) -> Element {
  let QuestNodeProps { id, quest, editable, editing, on_commit } = props;
  let label = quest_label(&id, &quest);
  let title = quest.get("title").and_then(Value::as_str).unwrap_or_default();
  let status = quest.get("status").and_then(Value::as_str).unwrap_or("Pending");
  let objectives: Vec<Value> = quest
    .get("objectives")
    .and_then(Value::as_array)
    .cloned()
    .unwrap_or_default();

  rsx! {
    Collapsible { label,
      div { class: "flex flex-col gap-1",
        div { class: "flex flex-col gap-0.5",
          span { class: "text-nc-label text-xs", "Title" }
          { editable_leaf(
              vec!["quests".to_string(), id.clone(), "title".to_string()],
              &Value::String(title.to_string()),
              editable,
              editing,
              on_commit,
          ) }
        }
        div { class: "flex flex-col gap-0.5",
          span { class: "text-nc-label text-xs", "Status" }
          { editable_leaf(
              vec!["quests".to_string(), id.clone(), "status".to_string()],
              &Value::String(status.to_string()),
              editable,
              editing,
              on_commit,
          ) }
        }
        for (idx, objective) in objectives.iter().enumerate() {
          div { class: "flex flex-row items-baseline gap-1",
            span { class: "flex-none text-nc-label text-xs", { objective_symbol(objective.get("status").and_then(Value::as_str)) } }
            { editable_leaf(
                vec![
                  "quests".to_string(),
                  id.clone(),
                  "objectives".to_string(),
                  idx.to_string(),
                  "label".to_string(),
                ],
                &Value::String(objective.get("label").and_then(Value::as_str).unwrap_or_default().to_string()),
                editable,
                editing,
                on_commit,
            ) }
          }
        }
      }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;
  use serde_json::json;

  #[test]
  fn node_label_prefers_name_and_id() {
    // Internal `id` field wins over the map key.
    let npc = json!({"id": "npc-1", "name": "Mira", "apparel": "cloak"});
    assert_eq!(node_label("npc-1", &npc), "Mira (npc-1)");

    // Internal `key` field is used when there is no `id`.
    let item = json!({"key": "k-1", "name": "Keyed"});
    assert_eq!(node_label("ignored", &item), "Keyed (k-1)");

    // Falls back to the map key when the object carries no id/key field.
    let npc = json!({"name": "Mira"});
    assert_eq!(node_label("npc-2", &npc), "Mira (npc-2)");

    // Legacy entries keyed by name render without a redundant suffix.
    let npc = json!({"name": "Mira"});
    assert_eq!(node_label("Mira", &npc), "Mira");

    // No (or empty) name — plain key.
    assert_eq!(node_label("npc-3", &json!({"apparel": "cloak"})), "npc-3");
    assert_eq!(node_label("npc-4", &json!({"name": "  "})), "npc-4");
    assert_eq!(node_label("idx", &json!([1, 2])), "idx");
  }

  #[test]
  fn ordered_quests_sorts_numerically() {
    let quests = serde_json::Map::from_iter([
      ("quest-10".to_string(), json!({"title": "ten"})),
      ("quest-2".to_string(), json!({"title": "two"})),
      ("quest-1".to_string(), json!({"title": "one"})),
    ]);
    let ids: Vec<String> = ordered_quests(quests).into_iter().map(|(id, _)| id).collect();
    assert_eq!(ids, ["quest-1", "quest-2", "quest-10"]);
  }

  #[test]
  fn quest_label_mirrors_engine_rendering() {
    let pending = json!({
      "title": "The Lost Map",
      "objectives": [
        {"label": "find the map", "status": "Success"},
        {"label": "decode it", "status": "Pending"},
      ],
      "status": "Pending",
    });
    assert_eq!(quest_label("quest-1", &pending), "[ ] The Lost Map (quest-1, 1 outstanding objectives, 1 completed)");

    let success = json!({"title": "Done", "status": "Success"});
    assert_eq!(quest_label("quest-2", &success), "[x] Done (quest-2)");

    let failure = json!({"title": "Botched", "status": "Failure"});
    assert_eq!(quest_label("quest-3", &failure), "[ ] ~~Botched (quest-3)~~");

    // Empty titles fall back to the unique ID; unknown statuses read as pending.
    assert_eq!(quest_label("quest-4", &json!({"title": "  "})), "[ ] quest-4 (quest-4, 0 outstanding objectives, 0 completed)");
  }

  #[test]
  fn set_path_sets_object_leaves() {
    let state = json!({"summary": "old", "chapters": []});
    let updated = set_path(&state, &["summary".to_string()], Value::String("new".into()));
    assert_eq!(updated, json!({"summary": "new", "chapters": []}));
  }

  #[test]
  fn set_path_indexes_arrays() {
    let state = json!({"chapters": [{"title": "a", "notes": "b"}, {"title": "c", "notes": "d"}]});
    let updated = set_path(
      &state,
      &["chapters".to_string(), "1".to_string(), "notes".to_string()],
      Value::String("edited".into()),
    );
    assert_eq!(
      updated,
      json!({"chapters": [{"title": "a", "notes": "b"}, {"title": "c", "notes": "edited"}]})
    );
  }

  #[test]
  fn set_path_creates_missing_objects_and_ignores_bad_indices() {
    let state = json!({});
    let updated = set_path(&state, &["npcs".to_string(), "Mira".to_string()], Value::String("x".into()));
    assert_eq!(updated, json!({"npcs": {"Mira": "x"}}));

    // Out-of-bounds array indices are ignored.
    let state = json!({"items": ["a"]});
    let updated = set_path(&state, &["items".to_string(), "5".to_string()], Value::String("x".into()));
    assert_eq!(updated, json!({"items": ["a"]}));
  }

  #[test]
  fn remove_path_deletes_items_and_shifts_the_rest_up() {
    let state = json!({"chapters": [{"title": "a"}, {"title": "b"}, {"title": "c"}]});
    let updated = remove_path(&state, &["chapters".to_string(), "1".to_string()]);
    assert_eq!(updated, json!({"chapters": [{"title": "a"}, {"title": "c"}]}));

    // Object keys are removed outright.
    let updated = remove_path(&json!({"a": "x", "b": "y"}), &["a".to_string()]);
    assert_eq!(updated, json!({"b": "y"}));

    // Out-of-bounds indices & missing keys are no-ops.
    let state = json!({"chapters": [{"title": "a"}]});
    assert_eq!(remove_path(&state, &["chapters".to_string(), "9".to_string()]), state);
    assert_eq!(remove_path(&json!({}), &["chapters".to_string()]), json!({}));
    assert_eq!(remove_path(&json!("str"), &["k".to_string()]), json!("str"));
  }
}
