use dioxus::prelude::*;
use novelcraft_engine::game::session::SessionV2;

use super::Route;

use crate::auth::AUTH;
use crate::comps::{BtnVariant, Button, Loading, Markdown, Screen};
use crate::engine;
use crate::io::{FileData, FileUpload};
use crate::state::{CONFIG, META, Query, SESSIONS, SAVES};
use crate::sync::CloudSaves;
use crate::toast::{Toast, push_toast};

#[component]
pub fn Home() -> Element {
  use_hook(engine::refresh_sessions);
  // Service metadata (default system prompt & version) — the update
  // notice below compares it against the config's last seen version.
  use_hook(engine::refresh_meta);

  // Fetch the cloud saves on every Home entry & whenever auth session changes.
  use_effect(move || {
    let _ = AUTH.read();
    engine::refresh_saves();
  });

  let sessions_q = SESSIONS.read().clone();
  let saves_q = SAVES.read().clone();
  let signed_in = AUTH.read().user.is_some();

  rsx! {
    Screen { title: "NovelCraft",
      CreateVignette {}
      PromptUpdateNotice {}
      div { class: "flex flex-col gap-1 w-full",
        div { class: "flex flex-row items-center justify-between w-full",
          div { class: "text-2xl", "Sessions" }
          ImportStory {}
        }
        { signed_in.then(|| rsx! { SyncStatus { saves: saves_q.clone() } }) }
      }
      { sessions_ui(&sessions_q, &saves_q) }
    }
  }
}

/// The "Last synced …" line under the Sessions title: when the cloud saves
/// were last fetched, with a manual refresh button. Signed-in only.
#[component]
fn SyncStatus(saves: Query<CloudSaves>) -> Element {
  rsx! {
    div { class: "flex flex-row items-center gap-2 w-full",
      { match saves.value() {
          Some(saves) => {
            let label = saves
              .fetched_at
              .with_timezone(&chrono::Local)
              .format("%Y-%m-%d %H:%M")
              .to_string();
            rsx! { div { class: "text-sm text-nc-label", "Last synced {label}" } }
          }
          None => match saves.error() {
            Some(err) => rsx! { div { class: "text-sm text-nc-dangerfg", { err.clone() } } },
            None => rsx! { div { class: "text-sm text-nc-label", "Fetching cloud saves ..." } },
          },
      } }
      button {
        class: "p-1 cursor-pointer text-nc-text hover:opacity-70",
        title: "Re-fetch the cloud saves",
        onclick: move |_| engine::refresh_saves(),
        svg {
          class: "w-4 h-4",
          view_box: "0 0 24 24",
          fill: "none",
          stroke: "currentColor",
          stroke_width: "2",
          stroke_linecap: "round",
          stroke_linejoin: "round",
          path { d: "M23 4v6h-6" }
          path { d: "M1 20v-6h6" }
          path { d: "M3.51 9a9 9 0 0 1 14.85-3.36L23 10M1 14l4.64 4.36A9 9 0 0 0 20.49 15" }
        }
      }
    }
  }
}

/// Import entry right of the "Sessions" heading: clicking opens the
/// platform file picker; dropping a story export file onto the trigger
/// imports it directly. Imports never overwrite existing stories — a
/// colliding story ID gets a fresh one.
#[component]
fn ImportStory() -> Element {
  rsx! {
    FileUpload {
      accept: ".json",
      on_file: move |file: FileData| {
        spawn(async move {
          match file.read_string().await {
            Ok(json) => {
              // The bridge toasts on the outcome — the result is ignored.
              let _ = engine::import_session(json).await;
            }
            Err(err) => push_toast(Toast::error(format!("Failed to read the story file: {err}"))),
          }
        });
      },
      span {
        class: "p-1 text-nc-text hover:opacity-70",
        title: "Import a story from an exported file",
        svg {
          class: "w-4 h-4",
          view_box: "0 0 24 24",
          fill: "none",
          stroke: "currentColor",
          stroke_width: "2",
          stroke_linecap: "round",
          stroke_linejoin: "round",
          path { d: "M21 15v4a2 2 0 0 1-2 2H5a2 2 0 0 1-2-2v-4" }
          path { d: "M7 10l5 5 5-5" }
          path { d: "M12 3v12" }
        }
      }
    }
  }
}

/// Renders the sessions list for the current query state: loading (empty),
/// error, stale (value + error), and fresh values — empty or not.
fn sessions_ui(q: &Query<Vec<SessionV2>>, saves: &Query<CloudSaves>) -> Element {
  rsx! {
    div { class: "flex flex-col gap-2 w-full",
      { q.is_stale().then(|| {
          rsx! {
            div { class: "text-sm text-nc-dangerfg",
              "Failed to refresh — showing the last known sessions"
            }
          }
      }) }
      { match (q.value(), q.error()) {
          (None, None) =>
            rsx! { Loading { text: "Loading ..." } },
          (None, Some(_)) =>
            rsx! { div { class: "text-nc-dangerfg", "Failed to load sessions" } },
          (Some(sessions), _) if sessions.is_empty() =>
            rsx! { "No sessions yet" },
          (Some(sessions), _) =>
            rsx! {
              for session in sessions.iter() {
                {
                  let updated_label = session
                    .updated_at
                    .with_timezone(&chrono::Local)
                    .format("%Y-%m-%d %H:%M")
                    .to_string();
                  let summary = session.summary();
                  let body = summary.as_ref().unwrap_or(&session.exposition);
                  let synced = saves
                    .value()
                    .is_some_and(|saves| saves.slot_of(&session.id).is_some());
                  rsx! {
                    SessionCard {
                      key: "{session.id}",
                      id: session.id.clone(),
                      title: session.title.clone(),
                      body,
                      updated_label,
                      synced,
                    }
                  }
                }
              }
            },
      } }
    }
  }
}

#[component]
fn CreateVignette() -> Element {
  let nav = navigator();
  rsx! {
    button {
      class: "w-full p-6 flex flex-col gap-2 border rounded-md border-nc-border cursor-pointer hover:border-nc-label text-left",
      onclick: move |_| {
        nav.push(Route::CreateStory {});
      },
      div { class: "flex items-center justify-center gap-2 text-2xl",
        span { "+" }
        span { "Create new Vignette" }
      }
      div {
        class: "text-nc-label",
        "Vignettes are free-form stories that don't follow any template. They resemble most closely what you get from other story generator platforms."
      }
    }
  }
}

/// Update notice between "Create Vignette" and "Sessions": when the
/// server's current default system prompt version differs from the last
/// seen one (see `GuiConfig.seen_system_prompt_version`), the player can
/// apply the new prompt or ignore it — either way the seen version is
/// recorded so the notice doesn't reappear. Renders nothing until the
/// meta fetch resolves or when the versions already match.
#[component]
fn PromptUpdateNotice() -> Element {
  let meta = META.read().value().cloned();
  let Some(meta) = meta else { return rsx! {} };
  let seen = CONFIG.read().value().and_then(|config| config.seen_system_prompt_version);
  if seen == Some(meta.default_system_prompt_version) {
    return rsx! {};
  }

  let version = meta.default_system_prompt_version;
  let prompt = meta.default_system_prompt.trim().to_string();

  let apply = move |_| {
    let mut config = CONFIG.read().value().cloned().unwrap_or_default();
    config.system_prompt = Some(prompt.clone());
    config.seen_system_prompt_version = Some(version);
    spawn(async move {
      if let Err(err) = engine::save_config(config).await {
        error!("Failed to apply the new system prompt: {err}");
        push_toast(Toast::error("Failed to apply the new prompt"));
      }
    });
  };
  let ignore = move |_| {
    let mut config = CONFIG.read().value().cloned().unwrap_or_default();
    config.seen_system_prompt_version = Some(version);
    spawn(async move {
      if let Err(err) = engine::save_config(config).await {
        error!("Failed to ignore the new system prompt: {err}");
        push_toast(Toast::error("Failed to save the config"));
      }
    });
  };

  rsx! {
    div { class: "w-full p-3 flex flex-col gap-2 border rounded-md border-nc-label bg-nc-label/10 text-left",
      div { class: "text-nc-label", "New Dungeon Master prompt available" }
      div { class: "text-sm",
        "The default system prompt was updated to version {version}. Apply it to adopt the new Dungeon Master behavior, or ignore to keep your current prompt."
      }
      div { class: "flex flex-row gap-2",
        Button { label: "Apply", variant: BtnVariant::Primary, on_click: apply }
        Button { label: "Ignore", variant: BtnVariant::Secondary, on_click: ignore }
      }
    }
  }
}

#[component]
fn SessionCard(
  id: String,
  title: String,
  body: String,
  updated_label: String,
  synced: bool,
) -> Element {
  let nav = navigator();

  rsx! {
    button {
      key: "{id}",
      class: "w-full p-3 flex flex-col gap-1 border rounded-sm border-nc-border cursor-pointer hover:border-nc-label text-left",
      onclick: move |_| {
        nav.push(Route::StoryOverview { id: id.clone() });
      },
      div { class: "flex flex-row items-center justify-between gap-2 w-full",
        div { class: "text-lg truncate", { title.clone() } }
        { synced.then(|| {
            let restore_id = id.clone();
            rsx! {
              span {
                class: "shrink-0 p-1 cursor-pointer text-nc-label hover:text-nc-text",
                title: "This story has a cloud copy — click to pull it",
                onclick: move |ev: Event<MouseData>| {
                  ev.stop_propagation();
                  let restore_id = restore_id.clone();
                  spawn(async move { engine::restore_save(restore_id).await });
                },
                svg {
                  class: "w-4 h-4",
                  view_box: "0 0 24 24",
                  fill: "none",
                  stroke: "currentColor",
                  stroke_width: "2",
                  stroke_linecap: "round",
                  stroke_linejoin: "round",
                  path { d: "M18 10h-1.26A8 8 0 1 0 9 20h9a5 5 0 0 0 0-10z" }
                }
              }
            }
        }) }
      }
      div { class: "text-sm text-nc-label", { updated_label.clone() } }
      Markdown { text: body.clone(), class: "text-sm" }
    }
  }
}
