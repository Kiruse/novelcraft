//! File transfer between the app and the user's machine — the shared
//! mechanics behind story import/export.
//!
//! - [`FileDownload`] hands content over: on the web as a blob-URL
//!   download (the browser owns the destination), natively as a copy
//!   straight into the user's Downloads directory — `_N`-suffixed on name
//!   clashes, and never with a file selector.
//! - [`FileUpload`] pulls a file in: a hidden `<input type="file">` (the
//!   renderer's native picker) sharing a dropzone label with the trigger,
//!   so dragged files are accepted as well.
//!
//! Both components toast their failures internally; consumers only ever
//! see successful transfers.

use dioxus::html::HasFileData;
use dioxus::prelude::*;

use crate::comps::{BtnVariant, Button};
use crate::toast::{Toast, push_toast};

pub(crate) mod download;

pub use dioxus::html::FileData;

/// Replace path-hostile characters (`/\:*?"<>|`) in a prospective file
/// name with dashes — for names derived from user input.
pub fn sanitize_file_name(name: &str) -> String {
  name
    .chars()
    .map(|c| if "/\\:*?\"<>|".contains(c) { '-' } else { c })
    .collect()
}

#[derive(Props, Clone, PartialEq)]
pub struct FileDownloadProps {
  /// Name of the produced file — sanitized before use.
  file_name: String,
  /// The content to hand over, or `None` while it is still being
  /// resolved (the trigger stays disabled). A resolved error is reported
  /// on click.
  content: ReadSignal<Option<Result<String, String>>>,
  label: String,
  variant: BtnVariant,
}

/// A trigger that downloads `content` under `file_name` — see the module
/// docs for the platform behavior. Toasts the outcome.
#[component]
pub fn FileDownload(props: FileDownloadProps) -> Element {
  let download = move |_| {
    let Some(content) = props.content.read().clone() else { return };
    let file_name = sanitize_file_name(&props.file_name);
    spawn(async move {
      let result = match content {
        Ok(content) => download::download_file(&file_name, &content).await,
        Err(err) => Err(err),
      };
      match result {
        Ok(Some(path)) => push_toast(Toast::success(format!("Downloaded to {}", path.display()))),
        Ok(None) => push_toast(Toast::success("Download started")),
        Err(err) => push_toast(Toast::error(format!("Failed to download: {err}"))),
      }
    });
  };

  rsx! {
    Button {
      label: props.label,
      variant: props.variant,
      disabled: props.content.read().is_none(),
      on_click: download,
    }
  }
}

#[derive(Props, Clone, PartialEq)]
pub struct FileUploadProps {
  /// The trigger the user clicks or drops a file onto — rendered inside
  /// the dropzone `<label>`. Must not contain interactive elements
  /// (buttons swallow the label's activation of the file input).
  children: Element,
  /// The `accept` filter of the file picker, e.g. ".json".
  accept: String,
  /// Fired with the picked or dropped file — synchronously, inside the
  /// triggering event. Reading the contents ([FileData::read_string]) is
  /// the consumer's job.
  on_file: EventHandler<FileData>,
}

/// A dropzone trigger for pulling a file in: clicking opens the
/// platform's file picker via a hidden `<input type="file">`, dropping a
/// file onto the trigger reads it directly (desktop webviews synthesize
/// the DOM drop events for dropped files).
#[component]
pub fn FileUpload(props: FileUploadProps) -> Element {
  let on_drop = props.on_file;
  let on_pick = props.on_file;

  rsx! {
    label {
      class: "cursor-pointer",
      // `prevent_default` on dragover is what makes the drop event fire
      // (and keeps the browser from opening the dropped file).
      ondragover: move |ev: DragEvent| ev.prevent_default(),
      ondrop: move |ev: DragEvent| {
        ev.prevent_default();
        first_file(ev.files(), on_drop);
      },
      { props.children }
      input {
        r#type: "file",
        accept: "{props.accept}",
        class: "hidden",
        onchange: move |ev: FormEvent| first_file(ev.files(), on_pick),
      }
    }
  }
}

/// Hand the first picked/dropped file (if any) to the consumer.
fn first_file(files: Vec<FileData>, on_file: EventHandler<FileData>) {
  if let Some(file) = files.into_iter().next() {
    on_file.call(file);
  }
}

#[cfg(test)]
mod tests {
  use super::sanitize_file_name;

  #[test]
  fn sanitize_file_name_replaces_hostile_characters() {
    assert_eq!(sanitize_file_name("The Long Road.json"), "The Long Road.json");
    assert_eq!(sanitize_file_name("a/b\\c:d*e?"), "a-b-c-d-e-");
    assert_eq!(sanitize_file_name(""), "");
  }
}
