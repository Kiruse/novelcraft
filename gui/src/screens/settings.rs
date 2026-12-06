use dioxus::prelude::*;
use novelcraft_engine::config::{ModelPurpose, DEFAULT_SYSTEM_PROMPT};

use crate::comps::{
  Button, BtnVariant, CloudSyncButton, Field, FieldGroup, ModelFields, ModelGroup, Screen,
  INPUT_CLASS,
};
use crate::engine;
use crate::state::{CONFIG, META, Query};
use crate::toast::{push_toast, Toast};

#[component]
pub fn Settings() -> Element {
  // Keep the service metadata fresh so the system prompt's Reset button
  // restores the server's current default.
  use_hook(engine::refresh_meta);
  let mut steps = use_signal(String::new);
  let mut system_prompt = use_signal(String::new);
  let mut threshold = use_signal(String::new);
  let mut dm = use_signal(ModelFields::default);
  let mut suggestions = use_signal(ModelFields::default);
  let mut summarizer = use_signal(ModelFields::default);
  let mut context_length = use_signal(String::new);

  // Populate the fields from the config query as soon as (and whenever)
  // it publishes a value.
  use_effect(move || {
    let Query::Recent(config) = &*CONFIG.read() else { return };
    steps.set(config.max_agent_steps_or_default().to_string());
    system_prompt.set(config.system_prompt_or_default().to_string());
    threshold.set(config.summary_threshold_or_default().to_string());
    context_length.set(config.context_length_or_default().to_string());
    dm.set(ModelFields::from_config(&config.models_or_default()[ModelPurpose::DungeonMaster]));
    suggestions.set(ModelFields::from_config(&config.models_or_default()[ModelPurpose::Suggestions]));
    summarizer.set(ModelFields::from_config(&config.models_or_default()[ModelPurpose::Summarizer]));
  });

  let save = move |_| {
    let mut config = CONFIG.read().value().cloned().unwrap_or_default();
    if let Ok(steps) = steps.read().trim().parse::<u8>() {
      config.max_agent_steps = Some(steps);
    }
    if let Ok(threshold) = threshold.read().trim().parse::<usize>() {
      config.summary_threshold = Some(threshold);
    }
    if let Ok(context_length) = context_length.read().trim().parse::<u64>() {
      config.context_length = Some(context_length);
    }
    config.system_prompt = Some(system_prompt.read().clone());
    dm.read().clone().write_to(ModelPurpose::DungeonMaster, &mut config);
    suggestions.read().clone().write_to(ModelPurpose::Suggestions, &mut config);
    summarizer.read().clone().write_to(ModelPurpose::Summarizer, &mut config);

    spawn(async move {
      match engine::save_config(config).await {
        Ok(()) => push_toast(Toast::success("Settings saved!")),
        Err(err) => {
          error!("Failed to save settings: {err}");
          push_toast(Toast::error("Failed to save new config"));
        }
      }
    });
  };

  // Flip the onboarding gate back on — saving republishes CONFIG, which
  // swaps the router for the onboarding screen in the App gate.
  let reset_onboarding = move |_| {
    let mut config = CONFIG.read().value().cloned().unwrap_or_default();
    config.onboarded = false;

    spawn(async move {
      if let Err(err) = engine::save_config(config).await {
        error!("Failed to reset onboarding: {err}");
        push_toast(Toast::error("Failed to reset onboarding"));
      }
    });
  };

  // Cloud settings sync — on-demand only, via the two icon buttons below.
  let pull_cloud_settings = move |_| {
    spawn(async move {
      engine::pull_settings().await;
    });
  };
  let push_cloud_settings = move |_| {
    spawn(async move {
      engine::push_settings().await;
    });
  };

  rsx! {
    Screen { title: "Settings", navback: true,
      FieldGroup { label: "Cloud Sync",
        div { class: "text-sm text-nc-text/80",
          "Sync only happens on demand — nothing is uploaded automatically. The sync includes your settings and character profiles; stories sync separately per story."
        }
        div { class: "flex flex-row justify-end gap-2",
          CloudSyncButton { upload: false, on_click: pull_cloud_settings }
          CloudSyncButton { upload: true, on_click: push_cloud_settings }
        }
      }
      Field { label: "Max Agent Steps",
        hint: "The agent may produce reasoning & game logic steps before generating story for you. This limits how many steps it may take to avoid an infinite loop.",
        input {
          class: INPUT_CLASS,
          value: "{steps}",
          oninput: move |ev: FormEvent| steps.set(ev.value()),
        }
      }
      Field { label: "Summary Threshold (turns)",
        hint: "The agent maintains a rolling summary of the recent story to improve recall on an endless conversation. At least N turns will always be kept, with compression triggered at 2N.",
        input {
          class: INPUT_CLASS,
          value: "{threshold}",
          oninput: move |ev: FormEvent| threshold.set(ev.value()),
        }
      }
      Field { label: "Context Window (tokens)",
        hint: "LLMs can only fit a certain number of input + output tokens called context window. This value is dependent on model, but cannot be easily retrieved from servers, so it is only for your own estimate and has no effect on prompt construction.",
        input {
          class: INPUT_CLASS,
          value: "{context_length}",
          oninput: move |ev: FormEvent| context_length.set(ev.value()),
        }
      }
      Field { label: "System Prompt",
        action: rsx! {
          button {
            class: "ml-auto px-2 py-0.5 text-sm rounded-sm border border-nc-border text-nc-text cursor-pointer hover:bg-nc-text/10 hover:border-nc-label",
            onclick: move |_| {
              // The server's default supersedes the compiled-in one;
              // offline, the static default is the best we know.
              let default = META.read()
                .value()
                .map(|meta| meta.default_system_prompt.trim().to_string())
                .unwrap_or_else(|| DEFAULT_SYSTEM_PROMPT.trim().to_string());
              system_prompt.set(default);
            },
            "Reset"
          }
        },
        textarea {
          class: INPUT_CLASS,
          rows: 4,
          value: "{system_prompt}",
          oninput: move |ev: FormEvent| system_prompt.set(ev.value()),
        }
      }
      div { class: "flex flex-col gap-2 w-full",
        div { class: "text-xl", "Models" }
        ModelGroup { purpose: ModelPurpose::DungeonMaster, models: [dm, suggestions, summarizer] }
        ModelGroup { purpose: ModelPurpose::Suggestions, models: [dm, suggestions, summarizer] }
        ModelGroup { purpose: ModelPurpose::Summarizer, models: [dm, suggestions, summarizer] }
      }
      Button { label: "Save", variant: BtnVariant::Primary, on_click: save }
      Button { label: "Reset Onboarding", variant: BtnVariant::Secondary, on_click: reset_onboarding }
    }
  }
}
