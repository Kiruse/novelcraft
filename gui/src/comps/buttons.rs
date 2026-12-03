use dioxus::prelude::*;
use tw_merge::tw_merge;

use crate::screens::{Route, go_back};

use super::CommonProps;

#[component]
pub fn SettingsGear() -> Element {
  let nav = navigator();
  rsx! {
    button {
      class: "group p-1 cursor-pointer text-nc-text hover:opacity-70",
      onclick: move |_| {
        nav.push(Route::Settings {});
      },
      svg {
        class: "w-5 h-5 transition-transform duration-300 group-hover:rotate-90",
        view_box: "0 0 24 24",
        fill: "none",
        stroke: "currentColor",
        stroke_width: "2",
        stroke_linecap: "round",
        stroke_linejoin: "round",
        path { d: "M12.22 2h-.44a2 2 0 0 0-2 2v.18a2 2 0 0 1-1 1.73l-.43.25a2 2 0 0 1-2 0l-.15-.08a2 2 0 0 0-2.73.73l-.22.38a2 2 0 0 0 .73 2.73l.15.1a2 2 0 0 1 1 1.72v.51a2 2 0 0 1-1 1.74l-.15.09a2 2 0 0 0-.73 2.73l.22.38a2 2 0 0 0 2.73.73l.15-.08a2 2 0 0 1 2 0l.43.25a2 2 0 0 1 1 1.73V20a2 2 0 0 0 2 2h.44a2 2 0 0 0 2-2v-.18a2 2 0 0 1 1-1.73l.43-.25a2 2 0 0 1 2 0l.15.08a2 2 0 0 0 2.73-.73l.22-.39a2 2 0 0 0-.73-2.73l-.15-.08a2 2 0 0 1-1-1.74v-.5a2 2 0 0 1 1-1.74l.15-.09a2 2 0 0 0 .73-2.73l-.22-.38a2 2 0 0 0-2.73-.73l-.15.08a2 2 0 0 1-2 0l-.43-.25a2 2 0 0 1-1-1.73V4a2 2 0 0 0-2-2z" }
        circle { cx: "12", cy: "12", r: "3" }
      }
    }
  }
}

/// Back arrow rendered as the leading flex item of the screen title bar —
/// walks the router history one step back.
#[component]
pub fn NavBack(CommonProps { class }: CommonProps) -> Element {
  let route = use_route::<Route>();
  rsx! {
    button {
      class: tw_merge!("flex-none p-1 cursor-pointer text-nc-text hover:opacity-70", class),
      onclick: move |_| go_back(route.clone()),
      svg {
        class: "w-6 h-5",
        view_box: "0 0 24 24",
        fill: "none",
        stroke: "currentColor",
        stroke_width: "2",
        stroke_linecap: "round",
        stroke_linejoin: "round",
        path { d: "M27 12H3" }
        path { d: "M8 19l-7-7 7-7" }
      }
    }
  }
}
