use log::warn;
use tw_merge::tw_merge;

use crate::api;
use crate::auth::AUTH;
use crate::comps::BtnVariant;
use crate::engine;
use crate::error::GuiError;
use crate::events::QUILLS;
use crate::state::CONFIG;
use crate::toast::{Toast, push_toast};

use super::*;

/// Size of the recent-history preview in the quills popover.
const RECENT_HISTORY: i64 = 5;

/// Page size of the [`QuillHistoryDialog`]'s initial load and "Load more".
const HISTORY_PAGE: i64 = 25;

/// Fetches one ledger page (anchored at `anchor`, [`HISTORY_PAGE`] entries)
/// and appends it to `entries` — the shared loader of the dialog's initial
/// load, "Retry" and "Load more". Failure surfaces in `error` without
/// touching already-loaded entries.
fn spawn_history_page(
  anchor: Option<i64>,
  mut entries: Signal<Vec<api::QuillHistoryResponse>>,
  mut has_more: Signal<bool>,
  mut loading: Signal<bool>,
  mut error: Signal<Option<String>>,
) {
  loading.set(true);
  error.set(None);
  spawn(async move {
    match api::client().quills_history(anchor, Some(HISTORY_PAGE)).await {
      Ok(page) => {
        let more = entries.with_mut(|list| append_history_page(anchor, page, list));
        has_more.set(more);
      }
      Err(err) => error.set(Some(err.to_string())),
    }
    loading.set(false);
  });
}

/// Appends a fetched ledger page to the loaded `entries` and returns the
/// page's `has_more`. The server's `from_id` anchor is **inclusive** — the
/// page repeats the row it starts at — so when paging forward, the anchor
/// row (already in `entries`) is dropped before appending; otherwise the
/// duplicated ledger id would panic the keyed diff.
fn append_history_page(
  anchor: Option<i64>,
  page: api::HistoryResponse,
  entries: &mut Vec<api::QuillHistoryResponse>,
) -> bool {
  entries.extend(
    page
      .result
      .into_iter()
      .filter(|entry| Some(entry.id) != anchor),
  );
  page.has_more
}

/// Loads the most recent ledger page into `recent`, tagged with a fresh
/// generation of `generations` — stale responses (a newer load started
/// meanwhile) are discarded.
fn spawn_load_recent(
  mut generations: Signal<usize>,
  mut recent: Signal<Option<Result<api::HistoryResponse, String>>>,
) {
  let generation = {
    let mut counter = generations.write();
    *counter += 1;
    *counter
  };
  spawn(async move {
    let result = api::client()
      .quills_history(None, Some(RECENT_HISTORY))
      .await
      .map_err(|err| err.to_string());
    if *generations.read() == generation {
      recent.set(Some(result));
    }
  });
}

/// One ledger entry of the quill history: kind & local timestamp on the
/// left, the signed amount on the right (credits in the success color,
/// spends dimmed).
#[derive(Props, Clone, PartialEq)]
struct QuillHistoryRowProps {
  entry: api::QuillHistoryResponse,
}

#[component]
fn QuillHistoryRow(props: QuillHistoryRowProps) -> Element {
  let entry = props.entry;
  let amount_class = if entry.amount >= 0.0 {
    "text-nc-success"
  } else {
    "text-nc-text/80"
  };
  let time = chrono::DateTime::parse_from_rfc3339(&entry.created_at)
    .map(|instant| {
      instant
        .with_timezone(&chrono::Local)
        .format("%Y-%m-%d %H:%M")
        .to_string()
    })
    .unwrap_or_else(|_| entry.created_at.clone());

  rsx! {
    div { class: "flex flex-row items-center justify-between gap-2",
      div { class: "flex flex-col min-w-0",
        div { class: "truncate", { entry.kind } }
        div { class: "text-xs text-nc-label", { time } }
      }
      div { class: "shrink-0 text-right {amount_class}", { format!("{:+.2}", entry.amount) } }
    }
  }
}

/// Modal dialog with the account's full quill ledger, newest first:
/// keyset-paginated (anchored at the last loaded entry, so pages never
/// shift when new entries arrive) and extended in place by a "Load more"
/// button while the server reports more. The backdrop or the Close button
/// dismisses it.
#[component]
fn QuillHistoryDialog(on_close: EventHandler) -> Element {
  let entries: Signal<Vec<api::QuillHistoryResponse>> = use_signal(Vec::new);
  let has_more = use_signal(|| false);
  let loading = use_signal(|| false);
  let error: Signal<Option<String>> = use_signal(|| None);

  // Initial page — once per mount.
  use_effect(move || {
    spawn_history_page(None, entries, has_more, loading, error);
  });

  let retry = move |_| spawn_history_page(None, entries, has_more, loading, error);
  let load_more = move |_| {
    let anchor = entries.read().last().map(|entry| entry.id);
    spawn_history_page(anchor, entries, has_more, loading, error);
  };

  rsx! {
    div {
      class: "fixed inset-0 z-50 flex items-center justify-center bg-black/50 cursor-default",
      onclick: move |_| on_close.call(()),
      div {
        class: "flex flex-col gap-3 p-4 w-96 max-w-[calc(100vw-2rem)] max-h-[80vh] \
                bg-nc-bg border rounded-md border-nc-border shadow-lg",
        onclick: move |ev: Event<MouseData>| ev.stop_propagation(),
        div { class: "text-lg", "Quill History" }
        div { class: "flex flex-col gap-1.5 overflow-y-auto min-h-0",
          { if entries.read().is_empty() {
              if *loading.read() {
                rsx! { Loading { text: "Loading history ..." } }
              } else if let Some(err) = error.read().clone() {
                rsx! {
                  div { class: "flex flex-col gap-2",
                    div { class: "text-sm text-nc-dangerfg", "Failed to load the history: {err}" }
                    Button { label: "Retry", variant: BtnVariant::Secondary, on_click: retry }
                  }
                }
              } else {
                rsx! { div { class: "text-sm text-nc-label", "No quill activity yet." } }
              }
            } else {
              rsx! {
                for entry in entries.read().iter() {
                  QuillHistoryRow { key: "{entry.id}", entry: entry.clone() }
                }
              }
            } }
        }
        { if !entries.read().is_empty() {
            if let Some(err) = error.read().clone() {
              rsx! { div { class: "text-sm text-nc-dangerfg", "Failed to load more: {err}" } }
            } else { rsx! {} }
          } else { rsx! {} } }
        { (*has_more.read()).then(|| rsx! {
            Button {
              label: if *loading.read() { "Loading ..." } else { "Load more" },
              variant: BtnVariant::Secondary,
              disabled: *loading.read(),
              on_click: load_more,
            }
        }) }
        Button { label: "Close", variant: BtnVariant::Secondary, on_click: move |_| on_close.call(()) }
      }
    }
  }
}

/// Quill balance next to the title bar's `UserBox`: a feather icon beside
/// the live balance from the shared account-event stream
/// ([`crate::events::QUILLS`], an em dash while the first seed is in
/// flight). Clicking opens a popover with a "Claim Daily" button (the
/// daily free quills — a success toast on success, an informational toast
/// when the daily claim was already used, HTTP 409), the five most recent
/// ledger entries ([`crate::api::ApiClient::quills_history`]) and a link
/// to the full-history [`QuillHistoryDialog`]. Until the user taps the
/// box for the first time (persisted as `GuiConfig.quills_tapped`, like
/// onboarding), an always-open "Tap me!" tooltip marks it. The icon keeps
/// the control compact enough for narrow viewports while the balance
/// stays glanceable on every platform.
#[component]
pub fn QuillsBox(CommonProps { class }: CommonProps) -> Element {
  let signed_in = AUTH.read().user.is_some();
  let mut open = use_signal(|| false);
  let mut show_history = use_signal(|| false);
  let mut claiming = use_signal(|| false);
  // The most recent ledger page: in flight (`None`), failed, or fetched.
  let recent: Signal<Option<Result<api::HistoryResponse, String>>> = use_signal(|| None);
  let recent_gen = use_signal(|| 0usize);

  // (Re)load the recent ledger — whenever the popover opens and after
  // each claim, so a fresh claim entry shows up immediately. The
  // generation counter discards stale responses.
  use_effect(move || {
    if *open.read() {
      spawn_load_recent(recent_gen, recent);
    }
  });

  let claim = move |_| {
    claiming.set(true);
    spawn(async move {
      match api::client().claim_quills().await {
        Ok(balance) => {
          *QUILLS.write() = Some(balance.quills);
          push_toast(Toast::success("Claimed the daily quills"));
        }
        Err(GuiError::ApiStatus { status: 409, .. }) => {
          push_toast(Toast::info("Daily quills already claimed today"));
        }
        Err(err) => push_toast(Toast::error(format!(
          "Failed to claim the daily quills: {err}"
        ))),
      }
      claiming.set(false);
      spawn_load_recent(recent_gen, recent);
    });
  };

  let tap = move |_| {
    open.toggle();
    // First tap ever: record it (like onboarding) so the "Tap me!" call
    // to action goes away.
    let mut config = CONFIG.read().value().cloned().unwrap_or_default();
    if !config.quills_tapped {
      config.quills_tapped = true;
      spawn(async move {
        if let Err(err) = engine::save_config(config).await {
          warn!("Failed to persist the quills intro flag: {err}");
        }
      });
    }
  };

  if !signed_in {
    return rsx! {};
  }

  let tapped = CONFIG.read().value().is_some_and(|config| config.quills_tapped);

  rsx! {
    div { class: tw_merge!("relative flex-none", class),
      button {
        class: "w-full flex flex-row items-center justify-between \
          gap-1.5 px-2 py-1 text-sm rounded-sm \
          border border-nc-border cursor-pointer hover:border-nc-label",
        onclick: tap,
        svg {
          class: "w-4 h-4",
          view_box: "0 0 24 24",
          fill: "none",
          stroke: "currentColor",
          stroke_width: "2",
          stroke_linecap: "round",
          stroke_linejoin: "round",
          path { d: "M20.24 12.24a6 6 0 0 0-8.49-8.49L5 10.5V19h8.5z" }
          path { d: "M16 8 2 22" }
          path { d: "M17.5 15H9" }
        }
        { match *QUILLS.read() {
            Some(quills) => rsx! { "{quills:.2}" },
            None => rsx! { "\u{2014}" },
        } }
      }
      { (!tapped).then(|| rsx! {
          // Always-open call to action — dismissed by the first tap
          // (persisted in the config, like onboarding).
          div { class: "absolute right-0 top-full mt-1 z-50 px-2 py-0.5 text-xs \
                rounded-sm border border-nc-label bg-nc-bg shadow-lg whitespace-nowrap",
            "Tap me!"
          }
      }) }
      { if *open.read() { rsx! {
          // Click-away catcher behind the popover.
          div {
            class: "fixed inset-0 z-40 cursor-default",
            onclick: move |_| open.set(false),
          }
          div { class: "absolute right-0 top-full mt-1 z-50 flex flex-col gap-2 w-64 p-3 \
                rounded-sm border border-nc-border bg-nc-bg shadow-lg",
            Button {
              label: if *claiming.read() { "Claiming ..." } else { "Claim Daily" },
              variant: BtnVariant::Primary,
              disabled: *claiming.read(),
              on_click: claim,
            }
            div { class: "flex flex-col gap-1",
              { match recent.read().clone() {
                  None => rsx! { Loading { text: "Loading history ..." } },
                  Some(Err(_)) => rsx! {
                    div { class: "text-sm text-nc-label", "Failed to load the history." }
                  },
                  Some(Ok(page)) => {
                    if page.result.is_empty() {
                      rsx! {
                        div { class: "text-sm text-nc-label", "No quill activity yet." }
                      }
                    } else {
                      rsx! {
                        for entry in page.result {
                          QuillHistoryRow { key: "{entry.id}", entry }
                        }
                      }
                    }
                  }
              } }
            }
            button {
              class: "text-sm text-nc-label hover:underline cursor-pointer text-left",
              onclick: move |_| {
                open.set(false);
                show_history.set(true);
              },
              "Full history"
            }
          }
      } } else { rsx! {} } }
      { show_history.read().then(|| rsx! {
          QuillHistoryDialog { on_close: move |_| show_history.set(false) }
      }) }
    }
  }
}

#[cfg(test)]
mod tests {
  use super::*;

  fn entry(id: i64) -> api::QuillHistoryResponse {
    api::QuillHistoryResponse {
      id,
      user_id: "user".to_string(),
      amount: 1.0,
      kind: "test".to_string(),
      tag: None,
      created_at: "2026-01-01T00:00:00Z".to_string(),
    }
  }

  #[test]
  fn anchored_page_drops_the_repeated_anchor_row() {
    // The server's `from_id` is inclusive: a page anchored at the last
    // loaded entry (id 50) repeats that row. Appending it unfiltered
    // would duplicate the key and panic the keyed diff.
    let mut entries: Vec<_> = (50..=74).rev().map(entry).collect();
    let page = api::HistoryResponse {
      result: (26..=50).rev().map(entry).collect(),
      has_more: true,
    };

    assert!(append_history_page(Some(50), page, &mut entries));

    let ids: Vec<i64> = entries.iter().map(|entry| entry.id).collect();
    assert_eq!(ids, (26..=74).rev().collect::<Vec<i64>>());
  }

  #[test]
  fn unanchored_page_appends_everything() {
    let mut entries = Vec::new();
    let page = api::HistoryResponse {
      result: (10..=12).rev().map(entry).collect(),
      has_more: false,
    };

    assert!(!append_history_page(None, page, &mut entries));

    let ids: Vec<i64> = entries.iter().map(|entry| entry.id).collect();
    assert_eq!(ids, vec![12, 11, 10]);
  }

  #[test]
  fn anchor_only_page_appends_nothing() {
    let mut entries = vec![entry(50)];
    let page = api::HistoryResponse {
      result: vec![entry(50)],
      has_more: false,
    };

    assert!(!append_history_page(Some(50), page, &mut entries));
    assert_eq!(entries.len(), 1);
  }
}
