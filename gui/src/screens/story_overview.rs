use dioxus::prelude::*;

use crate::auth::AUTH;
use crate::comps::{
  Button, BtnVariant, CollapsibleSection, Field, Loading, Markdown, Screen, SELECT_CLASS,
  INPUT_CLASS,
};
use crate::engine;
use crate::io::FileDownload;
use crate::screens::{Route, go_back};
use crate::state::{SAVES, SESSIONS};

#[component]
pub fn StoryOverview(id: String) -> Element {
  // The sessions cache may not know a freshly created session yet —
  // refresh it before resolving this story's details. The saves list is
  // refreshed too, so the sync section knows the story's current slot.
  use_hook(engine::refresh_sessions);
  use_hook(engine::refresh_saves);

  // The story export is resolved ahead of time so the FileDownload
  // trigger can hand over ready content (clicks only ever see the loaded
  // value; fetch failures surface as a toast on click).
  let export_id = id.clone();
  let export = use_resource(move || {
    let session_id = export_id.clone();
    async move {
      engine::export_session_string(session_id)
        .await
        .map_err(|err| err.to_string())
    }
  });

  let nav = navigator();
  // `None` while the sessions query hasn't resolved yet, `Some(None)` once
  // the list is loaded but doesn't contain this id (deleted / never
  // persisted).
  let session: Option<Option<_>> = SESSIONS
    .read()
    .value()
    .map(|sessions| sessions.iter().find(|session| session.id == id).cloned());

  let mut confirm_delete = use_signal(|| false);
  // Premise & creative-direction editing mode (the editor mounts while set).
  let mut editing = use_signal(|| false);
  let title_for_dialog = session
    .as_ref()
    .and_then(|session| session.as_ref())
    .map(|session| session.title.trim().to_string())
    .filter(|title| !title.is_empty());
  let is_resolved = session.as_ref().is_some_and(|session| session.is_some());
  let play_id = id.clone();
  // Default file name of the export — derived before `title_for_dialog`
  // is moved into the delete dialog below. The FileDownload trigger
  // sanitizes it on use.
  let export_name = format!(
    "{}.json",
    title_for_dialog.as_deref().unwrap_or("story")
  );
  let cloud_synced = SAVES
    .read()
    .value()
    .is_some_and(|saves| saves.slot_of(&id).is_some());

  rsx! {
    Screen { title: "Story Overview", navback: true,
      BannerPlaceholder {}
      { match session {
          None => rsx! { Loading { text: "Loading ..." } },
          Some(None) => rsx! { div { class: "text-nc-dangerfg", "Story not found — it may not have been saved." } },
          Some(Some(session)) => {
            let save_id = id.clone();
            rsx! {
              div { class: "flex flex-col gap-1 w-full",
                div { class: "text-2xl", { session.title.clone() } }
                if *editing.read() {
                  StoryMetaEditor {
                    exposition: session.exposition.clone(),
                    creative_direction: session.creative_direction.clone(),
                    on_save: move |(exposition, direction): (String, String)| {
                      let session_id = save_id.clone();
                      spawn(async move {
                        if engine::set_story_meta_async(session_id, exposition, direction).await.is_ok() {
                          editing.set(false);
                        }
                      });
                    },
                    on_cancel: move |_| editing.set(false),
                  }
                } else {
                  Markdown { text: session.exposition.clone() }
                }
                { (!*editing.read()).then(|| rsx! {
                    CollapsibleSection { title: "Advanced", default_open: false,
                      { if session.creative_direction.trim().is_empty() {
                          rsx! { div { class: "text-sm text-nc-label", "None." } }
                        } else {
                          rsx! { div { class: "whitespace-pre-wrap text-sm", { session.creative_direction.clone() } } }
                        } }
                    }
                }) }
              }
            }
          }
      } }
      { (!*editing.read()).then(|| rsx! {
          div { class: "flex flex-row gap-2 w-full",
            Button {
              label: "Play",
              variant: BtnVariant::Primary,
              on_click: move |_| {
                nav.push(Route::StoryGameplay { id: play_id.clone() });
              },
            }
            { is_resolved.then(|| rsx! {
              Button {
                label: "Edit",
                variant: BtnVariant::Secondary,
                on_click: move |_| editing.set(true),
              }
            }) }
            { is_resolved.then(|| rsx! {
                FileDownload {
                  label: "Export",
                  variant: BtnVariant::Secondary,
                  file_name: export_name.clone(),
                  content: export.value(),
                }
            }) }
            Button {
              label: "Delete",
              variant: BtnVariant::DangerSecondary,
              on_click: move |_| confirm_delete.set(true),
            }
          }
      }) }
      { is_resolved.then(|| rsx! { SyncSection { id: id.clone() } }) }

      { confirm_delete.read().then(|| {
          let dialog_id = id.clone();
          rsx! {
            ConfirmDialog {
              message: match &title_for_dialog {
                Some(title) => format!("Delete \"{title}\"?"),
                None => "Delete this story?".to_string(),
              },
              cloud_note: cloud_synced
                .then(|| "Its cloud sync will be deleted as well.".to_string()),
              on_confirm: move |_| {
                confirm_delete.set(false);
                let session_id = dialog_id.clone();
                spawn(async move {
                  if engine::delete_session(session_id).await.is_ok() {
                    go_back(Route::Home {});
                  }
                });
              },
              on_cancel: move |_| confirm_delete.set(false),
            }
          }
      }) }
    }
  }
}

/// Inline editor for a story's premise & creative direction. The creative
/// direction lives under a collapsible "Advanced" section — optional
/// author-authored guidance, easily overlooked. Save emits the trimmed
/// values; disabled until the premise is non-empty.
#[derive(Props, Clone, PartialEq)]
struct StoryMetaEditorProps {
  exposition: String,
  creative_direction: String,
  on_save: EventHandler<(String, String)>,
  on_cancel: EventHandler,
}

#[component]
fn StoryMetaEditor(props: StoryMetaEditorProps) -> Element {
  let mut premise = use_signal(|| props.exposition.clone());
  let mut direction = use_signal(|| props.creative_direction.clone());

  rsx! {
    div { class: "flex flex-col gap-2 w-full",
      Field { label: "Premise",
        textarea {
          class: INPUT_CLASS,
          rows: "5",
          autofocus: true,
          value: "{premise}",
          oninput: move |ev: FormEvent| premise.set(ev.value()),
        }
      }
      CollapsibleSection { title: "Advanced", default_open: false,
        Field { label: "Creative Direction",
          hint: "Optional style & behavior guidance for the dungeon master — appended to the persona in this story's system prompt.",
          textarea {
            class: INPUT_CLASS,
            rows: "4",
            placeholder: "e.g. \"Keep the pacing brisk and always address the player in second person.\"",
            value: "{direction}",
            oninput: move |ev: FormEvent| direction.set(ev.value()),
          }
        }
      }
      div { class: "flex flex-row gap-2",
        Button { label: "Cancel", variant: BtnVariant::Secondary, on_click: move |_| props.on_cancel.call(()) }
        Button {
          label: "Save",
          variant: BtnVariant::Primary,
          disabled: premise.read().trim().is_empty(),
          on_click: move |_| props.on_save.call((
            premise.read().trim().to_string(),
            direction.read().trim().to_string(),
          )),
        }
      }
    }
  }
}

/// The sync assignment: `Off`, or one of the three server slots. The
/// choice is only applied when the user deliberately presses `Save` —
/// overwriting a foreign slot and deleting a sync both warn first.
#[component]
fn SyncSection(id: String) -> Element {
  let saves_q = SAVES.read().clone();
  let signed_in = AUTH.read().user.is_some();

  // The slot the cloud currently keeps this story in — `None` when it is
  // not synced (or the saves list hasn't resolved yet).
  let current: Option<u8> = saves_q.value().and_then(|saves| saves.slot_of(&id));
  // The cloud copy's modification time — `None` when the story is not
  // synced or its blob could not be decrypted.
  let cloud_updated = saves_q.value().and_then(|saves| {
    saves
      .slots
      .iter()
      .find(|slot_info| slot_info.save.as_ref().is_some_and(|save| save.session_id == id))
      .and_then(|slot_info| slot_info.save.as_ref().map(|save| save.updated_at))
  });
  // The local story's modification time, from the sessions list (fresh for
  // this visit — the overview refreshes the sessions query on mount).
  let local_updated = SESSIONS
    .read()
    .value()
    .and_then(|sessions| sessions.iter().find(|session| session.id == id))
    .map(|session| session.updated_at);
  // The user's pending dropdown choice — `None` until touched, in which
  // case the dropdown follows `current`.
  let mut selection: Signal<Option<Option<u8>>> = use_signal(|| None);
  let mut busy = use_signal(|| false);

  let chosen = selection.read().unwrap_or(current);
  let value_str = chosen.map_or_else(|| "off".to_string(), |slot| slot.to_string());
  let nothing_to_do = chosen.is_none() && current.is_none();

  // Overwrite warning: the chosen slot is occupied by a different story.
  // The saves list only contains occupied slots, so a slot missing from a
  // resolved list is genuinely free — only missing list *data* is unknown.
  let overwrite_warning: Option<String> = match chosen {
    Some(slot) if Some(slot) != current => {
      let info = saves_q
        .value()
        .and_then(|saves| saves.slots.iter().find(|slot_info| slot_info.slot == slot));
      match info {
        Some(info) => match info.save.clone() {
          Some(save) => Some(format!(
            "Warning: This sync slot is currently in use by your story \"{}\". Are you sure you wish to overwrite it?",
            save.title
          )),
          None => Some(
            "Warning: This sync slot is in use by a story this device cannot read. \
             Confirming will overwrite it."
              .to_string(),
          ),
        },
        // Data available → the slot is free; data unavailable → unknown.
        None if saves_q.value().is_some() => None,
        None => Some(
          "Warning: The cloud saves could not be read — confirming may overwrite an existing sync."
            .to_string(),
        ),
      }
    }
    _ => None,
  };
  let delete_warning = chosen.is_none() && current.is_some();

  // Re-saving the story's own slot while the cloud copy is younger than
  // the local one would silently discard that cloud progress.
  let cloud_newer = chosen == current
    && cloud_updated
      .zip(local_updated)
      .is_some_and(|(cloud, local)| cloud > local);

  let save = move |_| {
    if *busy.read() {
      return;
    }
    busy.set(true);
    let pick = chosen;
    let story_id = id.clone();
    spawn(async move {
      match pick {
        Some(slot) => engine::upload_save(story_id, slot).await,
        None => engine::unsync_story(story_id).await,
      }
      busy.set(false);
    });
  };

  if !signed_in {
    return rsx!({});
  }

  rsx! {
    Field { label: "Sync",
      hint: "Stories sync to your account as end-to-end-encrypted blobs (AES-128, the key derived \
             from your account password) — the server only ever sees ciphertext. Changing your \
             password destroys all cloud syncs; they cannot be recovered.",
      div { class: "flex flex-row gap-2 items-center w-full",
        select {
          class: SELECT_CLASS,
          value: "{value_str}",
          onchange: move |ev: FormEvent| {
            let picked = ev.value();
            let parsed = if picked == "off" { None } else { picked.parse::<u8>().ok() };
            selection.set(Some(parsed));
          },
          option { value: "off", selected: chosen.is_none(), "Off" }
          option { value: "1", selected: chosen == Some(1), "Slot 1" }
          option { value: "2", selected: chosen == Some(2), "Slot 2" }
          option { value: "3", selected: chosen == Some(3), "Slot 3" }
        }
        div { class: "w-28 shrink-0",
          Button {
            label: "Save",
            variant: BtnVariant::Primary,
            disabled: *busy.read() || nothing_to_do,
            on_click: save,
          }
        }
      }
      { overwrite_warning.map(|warning| rsx! {
          div { class: "text-sm text-nc-dangerfg", { warning } }
      }) }
      { cloud_newer.then(|| rsx! {
          div { class: "text-sm text-nc-dangerfg",
            "Warning: The cloud copy of this story is newer than the local one. Saving will overwrite it."
          }
      }) }
      { delete_warning.then(|| rsx! {
          div { class: "text-sm text-nc-dangerfg",
            "Warning: This will delete this story from our servers when you confirm."
          }
      }) }
    }
  }
}

/// Modal confirmation overlay. Confirming or cancelling (button, or clicking
/// the backdrop) dismisses the dialog.
#[derive(Props, Clone, PartialEq)]
struct ConfirmDialogProps {
  message: String,
  /// Optional warning about side effects on the story's cloud copy.
  #[props(default)]
  cloud_note: Option<String>,
  on_confirm: EventHandler,
  on_cancel: EventHandler,
}

#[component]
fn ConfirmDialog(props: ConfirmDialogProps) -> Element {
  rsx! {
    div {
      class: "fixed inset-0 z-50 flex items-center justify-center bg-black/50 cursor-default",
      onclick: move |_| props.on_cancel.call(()),
      div {
        class: "flex flex-col gap-4 p-4 w-96 max-w-[calc(100vw-2rem)] bg-nc-bg border rounded-md border-nc-border shadow-lg",
        onclick: move |ev: Event<MouseData>| ev.stop_propagation(),
        div { class: "flex flex-col gap-1",
          div { class: "text-lg", { props.message.clone() } }
          div { class: "text-sm text-nc-label",
            "This permanently removes the story, including all of its memory. This cannot be undone."
          }
          { props.cloud_note.map(|note| rsx! {
              div { class: "text-sm text-nc-dangerfg", { note } }
          }) }
        }
        div { class: "flex flex-row gap-2",
          Button {
            label: "Cancel",
            variant: BtnVariant::Secondary,
            on_click: move |_| props.on_cancel.call(()),
          }
          Button {
            label: "Delete",
            variant: BtnVariant::DangerPrimary,
            on_click: move |_| props.on_confirm.call(()),
          }
        }
      }
    }
  }
}

/// Stand-in for the story's cover image banner.
#[component]
fn BannerPlaceholder() -> Element {
  rsx! {
    div {
      class: "w-full h-55 flex items-center justify-center border rounded-md border-nc-border bg-nc-text/5 text-nc-label",
      "No cover image"
    }
  }
}
