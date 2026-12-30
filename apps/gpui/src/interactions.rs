//! Exercise real GPUI controls without launching a daemon or accessing user profiles.
use super::{Command, Desktop, Event, Job, Page, Picker, pairing::Profile, shell::Entry};
use crate::workspace::browser::Adapter;
use gpui_kit::{
    App, AppContext, Entity, Focusable, TestAppContext, Window, WindowOptions, test::TestWindowExt,
};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

fn finish_model_load(
    v: &mut Desktop,
    id: &str,
    w: &mut Window,
    cx: &mut gpui_kit::Context<Desktop>,
) {
    v.receive(Event::ModelResidency(json!({"model_id": id})), w, cx);
    v.receive(
        Event::OperationFinished(
            v.connection_generation,
            1,
            crate::session::JobKind::Model,
            "work".into(),
            Ok(()),
        ),
        w,
        cx,
    );
}

pub(crate) async fn in_workspace(
    cx: &mut TestAppContext,
    test: impl FnOnce(&Entity<Desktop>, &mut UnboundedReceiver<Job>, &mut Window, &mut App),
) -> UnboundedReceiver<Job> {
    in_workspace_with_options(cx, WindowOptions::default(), test).await
}

async fn in_workspace_with_options(
    cx: &mut TestAppContext,
    options: WindowOptions,
    test: impl FnOnce(&Entity<Desktop>, &mut UnboundedReceiver<Job>, &mut Window, &mut App),
) -> UnboundedReceiver<Job> {
    // A current-thread runtime left idle keeps the Keychain and network out of the test.
    let runtime = tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap();
    let handle = runtime.handle().clone();
    let (jobs, mut requests) = tokio::sync::mpsc::unbounded_channel();
    let (events_tx, events) = futures::channel::mpsc::unbounded();
    let (window, view) = cx
        .update(|cx| {
            gpui_kit::init(cx);
            gpui_kit::open_window(options, cx, move |w, cx| {
                cx.new(|cx| {
                    let mut view = Desktop::new(w, cx, handle, jobs, events_tx, events);
                    view.busy = false;
                    view.status.clear();
                    view.hosts.saved.push(Profile {
                        id: "lab".into(),
                        name: "Lab".into(),
                        pin: String::new(),
                        origin: "https://lab.example".into(),
                        daemon_instance_id: None,
                        has_key: true,
                        follows_host_name: false,
                    });
                    view
                })
            })
        })
        .await
        .unwrap();
    assert!(matches!(requests.try_recv(), Ok(Job::Refresh)));

    cx.update_window(window, |_, w, cx| test(&view, &mut requests, w, cx))
        .unwrap();
    requests
}

#[gpui_kit::test]
async fn chat_reconnect_follows_only_the_selected_non_private_turn(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.receive(Event::Thread("chat".into(), vec![]), w, cx);
            v.receive(Event::Watching("different-chat".into(), true), w, cx);
            assert!(!v.watching);
            v.receive(Event::Watching("chat".into(), true), w, cx);
            assert!(v.watching);
            v.receive(Event::Polled(Some("Host offline".into())), w, cx);
            assert!(v.watching);
            assert!(v.sync_error.is_some());
            v.receive(
                Event::Snapshot("chat".into(), vec![
                    json!({"id":"p","role":"user","content":"Question"}),
                    json!({"id":"a","role":"assistant","parent_id":"p","content":"Saved response"}),
                ], false),
                w,
                cx,
            );
            v.receive(Event::Polled(None), w, cx);
            assert!(!v.watching);
            assert!(v.sync_error.is_none());
            assert_eq!(v.messages[1]["content"], "Saved response");
            v.reset_chat(true, w, cx);
            v.receive(Event::Thread("chat".into(), vec![json!({"id":"a"})]), w, cx);
            v.receive(Event::Watching("chat".into(), true), w, cx);
            assert!(v.options.private && v.messages.is_empty() && !v.watching);
        });
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn incognito_previews_inline_images_but_never_loads_host_or_file_urls(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.reset_chat(true, w, cx);
            v.receive(Event::Thread(String::new(), vec![json!({
                "id":"private", "role":"user", "content":[
                    {"type":"image_url","image_url":{"url":"data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+a3ioAAAAASUVORK5CYII="}},
                    {"type":"image_url","image_url":{"url":"https://host.example/private.png"}},
                    {"type":"image_url","image_url":{"url":"file:///private.png"}},
                    {"type":"brazier_blob","brazier_blob":{"sha256":"host-blob","mime_type":"image/png"}}
                ]
            })]), w, cx);
        });
        w.render_frame(cx);
        assert_eq!(w.find_all(("expand-image", 0usize)).len(), 1);
        assert!(w.try_find("save").is_none());
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| v.reset_chat(false, w, cx));
        w.render_frame(cx);
        assert!(w.try_find(("expand-image", 0usize)).is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn reopening_a_streaming_conversation_selects_it_again(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            let id = "running";
            v.receive(Event::Thread(id.into(), vec![]), w, cx);
            v.start(Job::Send {
                chat: id.into(),
                model: "test".into(),
                prompt: "Question".into(),
                history: vec![],
                options: Default::default(),
                branching: false,
            });
            assert!(matches!(requests.try_recv(), Ok(Job::Turn(_, job)) if matches!(*job, Job::Send { .. })));
            v.new_chat(false, w, cx);
            let reply = vec![json!({"id":"a","role":"assistant","content":"Answer"})];
            v.receive(Event::StreamThread(id.into(), reply.clone()), w, cx);
            assert!(v.chat.is_empty() && v.messages.is_empty());

            v.start(Job::Open(id.into()));
            assert!(matches!(requests.try_recv(), Ok(Job::Open(chat)) if chat == id));
            v.receive(Event::SelectedThread(id.into(), vec![]), w, cx);
            assert_eq!(v.chat, id);
            v.receive(Event::Watching(id.into(), true), w, cx);
            assert!(v.watching);
            v.receive(Event::StreamThread(id.into(), reply), w, cx);
            v.receive(Event::Watching(id.into(), false), w, cx);
            v.receive(Event::StreamFinished(id.into(), Ok(())), w, cx);
            assert_eq!(v.messages[0]["content"], "Answer");
            assert!(!v.streaming && !v.watching);
        });
    })
    .await;
}

#[gpui_kit::test]
async fn chat_image_button_opens_a_picker(cx: &mut TestAppContext) {
    in_workspace(cx, |_, _, w, cx| {
        w.render_frame(cx);
        w.click("attach-image", cx);
    })
    .await;
    assert!(cx.did_prompt_for_paths());
}

#[gpui_kit::test]
async fn attachment_picker_does_not_open_while_streaming(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.streaming = true;
            cx.notify();
        });
        w.render_frame(cx);
        w.click("file", cx);
    })
    .await;
    assert!(!cx.did_prompt_for_paths());
}

#[gpui_kit::test]
async fn trailing_chat_completion_preserves_the_rest_of_the_draft(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.input("Explain /mo", cx);
        w.press("tab", cx);
        assert_eq!(
            view.read(cx).draft.read(cx).value().as_ref(),
            "Explain /model "
        );
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn disabled_zots_offer_a_path_to_automations_settings(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(
                    Page::Zots,
                    json!({
                        "settings":{"persistent_agent_enabled":false},
                        "agents":[{"id":"primary","name":"Zot","status":"active","unread_count":2}]
                    }),
                    String::new(),
                ),
                w,
                cx,
            );
        });
        assert!(view.read(cx).zots.selected_id.is_none());
        w.render_frame(cx);
        assert!(w.try_find(("zot-nav", 0usize)).is_none());
        w.click("zot-setup-automations", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Preferences(
                crate::settings::Section::Automations
            ))))
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn selecting_a_zot_closes_the_creation_form(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Zots;
            v.panel = json!({
                "settings":{"persistent_agent_enabled":true},
                "access":{"additional_agents_allowed":true,"available_additional_slots":1},
                "agents":[{"id":"primary","name":"Zot","status":"active"}]
            });
            cx.notify();
        });
        w.click("new-zot-workspace", cx);
        w.click(("zot-nav", 0usize), cx);
        w.render_frame(cx);
        assert!(w.try_find("zot-tab-settings").is_some());
        assert_eq!(view.read(cx).zots.selected_id.as_deref(), Some("primary"));
    })
    .await;
}

#[gpui_kit::test]
async fn a_zot_reply_is_cached_in_chat_mode_without_marking_it_read(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        let overview = json!({
            "settings":{"persistent_agent_enabled":true},
            "agents":[{"id":"primary","name":"Zot","status":"active"}]
        });
        let messages = vec![json!({"content":"Saved reply"})];
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(Page::Zots, overview.clone(), String::new()),
                w,
                cx,
            );
            v.page = Page::Chat;
            use crate::domains::agents::requests::{ZotDetail, ZotPage};
            let detail = ZotDetail {
                messages: ZotPage {
                    data: messages.clone(),
                    ..Default::default()
                },
                activity: Ok(ZotPage::default()),
            };
            assert!(v.zot_apply_result("primary", Ok(detail)));
            assert!(!v.zot_chat_visible("primary"));
            assert_eq!(v.zots.messages, messages);
            v.receive(Event::Panel(Page::Zots, overview, String::new()), w, cx);
            assert_eq!(v.zots.messages, messages);
            assert!(v.zot_chat_visible("primary"));
            v.sidebar_overlay_open = true;
            assert!(!v.zot_chat_visible("primary"));
            v.sidebar_overlay_open = false;
            assert!(v.zot_chat_visible("primary"));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn sidebar_toggle_preserves_width_and_workspace(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        assert_eq!(view.read(cx).sidebar_width, crate::shell::SIDEBAR_IDEAL);
        view.update(cx, |v, cx| {
            v.sidebar_width = gpui_kit::px(300.);
            v.sidebar_visible = true;
            cx.notify();
        });
        w.click("sidebar", cx);
        assert!(!view.read(cx).sidebar_visible);
        w.click("sidebar", cx);
        assert!(view.read(cx).sidebar_visible);
        assert_eq!(view.read(cx).sidebar_width, gpui_kit::px(300.));
        assert!(view.read(cx).page == Page::Chat);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn quick_switch_preserves_the_workspace(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.input("draft", cx);
        w.press("shift-enter", cx);
        w.input("line", cx);
        w.click("host", cx);
        assert!(view.read(cx).picker == Some(Picker::Hosts));
        assert!(view.read(cx).page == Page::Chat);
        w.press("escape", cx);
        assert!(view.read(cx).picker.is_none());
        assert!(view.read(cx).draft.read(cx).focus_handle(cx).is_focused(w));
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "draft\nline");
        w.click("host", cx);
        w.render_frame(cx);
        w.click(("host-option", 0usize), cx);
        assert!(view.read(cx).picker.is_none());
        assert!(requests.try_recv().is_err());
        w.click("host", cx);
        w.click(("host-option", 2usize), cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::Reconnect(id))) if id == "lab")
        );
        view.update(cx, |v, cx| {
            v.receive(Event::Finished(Err(anyhow::anyhow!("Offline"))), w, cx)
        });
        assert_eq!(view.read(cx).hosts.error.as_deref(), Some("Offline"));
        assert!(view.read(cx).picker == Some(Picker::Hosts));
        w.click("manage-hosts", cx);
        assert!(view.read(cx).picker == Some(Picker::Connections));
        w.click("Pair", cx);
        assert!(w.try_find("review-invite").is_some());
        w.click("done-connections", cx);
        assert!(view.read(cx).page == Page::Chat);
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "draft\nline");
        assert!(view.read(cx).draft.read(cx).focus_handle(cx).is_focused(w));
    })
    .await;
}

#[gpui_kit::test]
async fn downloads_stay_over_the_workspace(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.input("keep", cx);
        w.click("downloads", cx);
        assert!(w.try_find("download-tray-open").is_some());
        assert!(w.try_find("download").is_none());
        w.click("download-tray-open", cx);
        assert!(w.try_find("download").is_some());
        assert!(w.try_find("dismiss").is_none());
        assert!(view.read(cx).page == Page::Chat);
        assert!(matches!(requests.try_recv(), Ok(Job::Poll(_))));
        w.click("downloads", cx);
        assert!(w.try_find("download").is_none());
        assert!(view.read(cx).picker.is_none());
        assert!(view.read(cx).draft.read(cx).focus_handle(cx).is_focused(w));
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-j"
            } else {
                "ctrl-j"
            },
            cx,
        );
        assert!(w.try_find("download-tray-open").is_some());
        assert!(w.try_find("dismiss").is_none());
        w.press("escape", cx);
        assert!(w.try_find("download-tray-open").is_none());
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "keep");
        assert!(w.is_action_available(&Entry::CheckUpdates, cx));
    })
    .await;
}

#[gpui_kit::test]
async fn computer_picker_uses_only_vision_models_without_changing_chat(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        if cfg!(windows) {
            return;
        }
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            v.model = "chat-model".into();
            v.models = vec![
                json!({"id":"chat-model"}),
                json!({"id":"vision","capabilities":{"input_modalities":["image"]}}),
                json!({"id":"specialist","capabilities":{"computer_use":true}}),
                json!({"id":"generator","operations":["image"],"capabilities":{"input_modalities":["image"]}})
            ];
            cx.notify();
        });
        assert_eq!(view.read(cx).computer_model(), "specialist");
        w.render_frame(cx);
        assert_eq!(w.find("picker").label(), Some("Choose Model"));
        w.click("picker", cx);
        assert!(w.try_find(("entry", 2usize)).is_none());
        w.click(("entry", 1usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == "vision"));
        view.update(cx, |v, cx| finish_model_load(v, "vision", w, cx));
        assert_eq!(view.read(cx).computer_model(), "vision");
        assert_eq!(view.read(cx).model, "chat-model");
        view.update(cx, |v, cx| {
            v.fields.browser.update(cx, |s, cx| s.set_value("Look at the page", w, cx));
            cx.notify();
        });
        w.click("Start session", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::StartBrowser(goal, model, _)))
                if goal == "Look at the page" && model == "vision"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn computer_adapter_selector_and_desktop_continue_control(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            v.models = vec![json!({"id":"vision","capabilities":{"computer_use":true}})];
            v.computer.model = "vision".into();
            v.panel = json!({
                "local_control": true,
                "permissions": {"screen_capture":"granted","input_injection":"granted"},
                "input_guard": {"supported": false},
                "sessions": [
                    {"id":"desktop","title":"Desktop task","target":"desktop","model_id":"vision","permission_mode":"ask","running":false},
                    {"id":"browser","title":"Browser task","target":"browser","model_id":"vision","permission_mode":"ask","running":false},
                    {"id":"busy-desktop","title":"Running","target":"desktop","model_id":"vision","permission_mode":"ask","running":true}
                ]
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("UI-TARS").is_none());
        w.click("computer:adapter", cx);
        w.click("UI-TARS", cx);
        assert_eq!(view.read(cx).computer.adapter, Adapter::UiTars);
        w.click("OpenAI Tools", cx);
        assert_eq!(view.read(cx).computer.adapter, Adapter::OpenAiTools);
        w.render_frame(cx);
        assert!(w.try_find(("resume", 1usize)).is_none());
        w.click(("resume", 2usize), cx);
        assert!(requests.try_recv().is_err());
        w.render_frame(cx);
        w.click(("resume", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Controlled(
                Command::ResumeDesktop(id, Adapter::OpenAiTools, None),
                _
            )) if id == "desktop"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn chat_settings_edit_host_defaults_instead_of_per_chat_overrides(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "chat".into();
            v.chats = vec![json!({"id":"chat","title":"Saved chat"})];
            v.models = vec![json!({
                "id":"model","engine":"llama.cpp","capabilities":{"tools":true}
            })];
            v.model = "model".into();
            // Legacy per-chat values must never leak into outgoing requests.
            v.options.temperature = Some(0.15);
            v.options.top_p = Some(0.9);
            let body = v.chat_turn_options().body("model", &[], "chat", "");
            assert!(body.get("temperature").is_none());
            assert!(body.get("top_p").is_none());

            let source = json!({
                "context_size": 8192,
                "temperature": 0.699999988079071f64,
                "top_p": 0.95,
                "max_tokens": 2048,
                "enable_reasoning": true,
                "reasoning_budget_tokens": 512,
                "max_tool_rounds": 4,
                "drop_reasoning_between_turns": false
            });
            v.picker = Some(Picker::Settings);
            v.chat_settings.request = uuid::Uuid::new_v4();
            v.chat_settings.residency = json!({
                "model_id":"model","placement":"gpu",
                "gpu_bytes":4_000_000_000u64,"gpu_kv_bytes":500_000_000u64
            });
            v.chat_settings.loaded = true;
            let request = v.chat_settings.request;
            v.install_chat_settings_form(request, source, w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("preset-coding", 0usize)).is_none());
        assert!(w.try_find("configure-model-overrides").is_some());
        assert!(w.try_find("save-chat-settings").is_some());
        assert_eq!(
            view.read(cx).chat_settings.form.as_ref().unwrap().inputs["temperature"]
                .read(cx)
                .value()
                .as_ref(),
            "0.7"
        );
        view.update(cx, |v, cx| {
            v.chat_settings.form.as_ref().unwrap().inputs["temperature"]
                .update(cx, |input, cx| input.set_value("0.75", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        w.click("save-chat-settings", cx);
        match requests.try_recv() {
            Ok(Job::Work(Command::Configure(Change::Settings(Section::Engine, source, patch)))) => {
                assert_eq!(patch["temperature"], json!(0.75));
                assert_eq!(source["context_size"], json!(8192));
            }
            _ => panic!("expected host inference settings save"),
        }
        view.update(cx, |v, cx| {
            let mut data = json!({
                "context_size": 8192,
                "temperature": 0.75,
                "top_p": 0.95,
                "max_tokens": 2048,
                "enable_reasoning": true,
                "reasoning_budget_tokens": 512,
                "max_tool_rounds": 4,
                "drop_reasoning_between_turns": false,
                "hardware": {"os":"macos","memory_bytes":16_000_000_000u64}
            });
            v.picker = Some(Picker::Settings);
            v.receive(
                Event::Panel(
                    Page::Preferences(Section::Engine),
                    data.take(),
                    "Saved".into(),
                ),
                w,
                cx,
            );
            v.receive(
                Event::OperationFinished(
                    v.connection_generation,
                    1,
                    crate::session::JobKind::Exclusive,
                    "configure".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert!(v.page == Page::Chat);
            assert_eq!(v.chat_settings.feedback.as_deref(), Some("Saved"));
            assert!(!v.busy);
        });
        w.render_frame(cx);
        view.update(cx, |v, cx| {
            v.chat_settings.form.as_ref().unwrap().inputs["context_size"]
                .update(cx, |input, cx| input.set_value("16384", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        w.click("revert-chat-settings", cx);
        assert_eq!(
            view.read(cx).chat_settings.form.as_ref().unwrap().inputs["context_size"]
                .read(cx)
                .value()
                .as_ref(),
            "8192"
        );
    })
    .await;
}

#[gpui_kit::test]
async fn chat_send_shows_optimistic_message_and_restores_failed_draft(cx: &mut TestAppContext) {
    let mut requests = in_workspace(cx, |view, _requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "chat".into();
            v.model = "model".into();
            v.models = vec![json!({"id":"model","engine":"llama.cpp"})];
            v.residency = json!({"model_id":"model"});
            cx.notify();
        });
        w.input("hello there", cx);
        w.press("enter", cx);
        {
            let state = view.read(cx);
            assert_eq!(state.draft.read(cx).value().as_ref(), "");
            let last = state.messages.last().expect("optimistic message");
            assert_eq!(last["role"], "user");
            assert_eq!(last["content"], "hello there");
            assert_eq!(last["status"], "queued");
            assert!(state.pending_send.is_some());
        }
        view.update(cx, |v, cx| {
            v.receive(
                Event::StreamThread(
                    "chat".into(),
                    vec![json!({"id":"u1","role":"user","content":"hello there"})],
                ),
                w,
                cx,
            );
            v.receive(
                Event::StreamFinished("chat".into(), Err(anyhow::anyhow!("engine died"))),
                w,
                cx,
            );
            cx.notify();
        });
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "hello there");
        assert!(view.read(cx).failed_send.is_some());
        assert!(view.read(cx).send_error.is_some());
        w.render_frame(cx);
        assert!(w.try_find("composer-send-error").is_some());
        assert!(w.try_find("retry-send").is_some());
        w.click("copy-send-error", cx);
        assert!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .is_some_and(|text| text.contains("engine died"))
        );
        w.click("retry-send", cx);
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "");
        assert!(view.read(cx).failed_send.is_none());
    })
    .await;
    let mut found_send = false;
    while let Ok(job) = requests.try_recv() {
        if let Job::Turn(_, inner) = job
            && matches!(&*inner, Job::Send { prompt, .. } if prompt == "hello there")
        {
            found_send = true;
        }
    }
    assert!(found_send, "retry should send the restored draft");
}

#[gpui_kit::test]
async fn drafts_survive_chat_switches_but_clear_on_host_change(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.receive(Event::Thread("first".into(), vec![]), w, cx);
            v.draft
                .update(cx, |draft, cx| draft.set_value("first draft", w, cx));
            v.receive(Event::Thread("second".into(), vec![]), w, cx);
            assert_eq!(v.draft.read(cx).value().as_ref(), "");
            v.receive(Event::Thread("first".into(), vec![]), w, cx);
            assert_eq!(v.draft.read(cx).value().as_ref(), "first draft");
            v.store_current_draft(cx);
            assert!(v.drafts.contains_key("first"));
            v.receive(
                Event::Host(1, "https://other.example".into(), None, None),
                w,
                cx,
            );
            assert!(v.drafts.is_empty());
            assert!(v.draft.read(cx).value().is_empty());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn chat_attachment_chips_validate_inline_and_offer_transcription(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("voice.wav");
    std::fs::write(&wav, b"RIFF....WAVE").unwrap();
    let image = dir.path().join("photo.png");
    std::fs::write(&image, b"not really png").unwrap();
    let huge = dir.path().join("huge.bin");
    std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .write(true)
        .open(&huge)
        .unwrap()
        .set_len(33 * 1024 * 1024)
        .unwrap();
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.model = "text".into();
            v.models = vec![json!({
                "id":"text","capabilities":{"input_modalities":["text"]}
            })];
            v.options.files.push(wav.clone());
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("attachment-chip", 0usize)).is_some());
        assert!(w.try_find(("transcribe", 0usize)).is_some());
        assert_eq!(
            w.find(("remove", 0usize)).label(),
            Some("Remove attachment")
        );
        assert!(w.try_find("attachment-error").is_none());
        view.update(cx, |v, cx| {
            v.attach_paths(vec![image.clone()], cx);
        });
        assert!(
            view.read(cx)
                .attachment_error
                .as_deref()
                .is_some_and(|error| error.contains("cannot read"))
        );
        view.update(cx, |v, cx| {
            v.attach_paths(vec![huge.clone()], cx);
        });
        assert!(
            view.read(cx)
                .attachment_error
                .as_deref()
                .is_some_and(|error| error.contains("32 MB"))
        );
        w.render_frame(cx);
        assert!(w.try_find("attachment-error").is_some());
        w.click(("remove", 0usize), cx);
        assert!(view.read(cx).options.files.is_empty());
        assert!(view.read(cx).attachment_error.is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn chat_slash_popup_supports_selection_escape_and_incognito_toggle(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "chat".into();
            v.model = "model".into();
            v.models = vec![json!({"id":"model"})];
            v.draft.update(cx, |draft, cx| draft.set_value("/", w, cx));
            v.draft.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(view.read(cx).slash_index, 0);
        w.press("down", cx);
        assert_eq!(view.read(cx).slash_index, 1);
        w.press("up", cx);
        assert_eq!(view.read(cx).slash_index, 0);
        w.press("down", cx);
        w.press("tab", cx);
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "/incognito ");
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.draft
                .update(cx, |draft, cx| draft.set_value("/export", w, cx));
            v.reset_chat(true, w, cx);
            v.draft
                .update(cx, |draft, cx| draft.set_value("/export", w, cx));
            v.draft.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        w.press("enter", cx);
        assert!(
            view.read(cx)
                .status
                .contains("Export is unavailable for incognito chats")
        );
        view.update(cx, |v, cx| {
            v.draft
                .update(cx, |draft, cx| draft.set_value("/incognito", w, cx));
            v.draft.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        w.press("enter", cx);
        assert!(!view.read(cx).options.private);
        view.update(cx, |v, cx| {
            v.draft.update(cx, |draft, cx| draft.set_value("/m", w, cx));
            v.draft.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        w.press("escape", cx);
        assert!(view.read(cx).slash_dismissed);
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "/m");
    })
    .await;
}

#[gpui_kit::test]
async fn sidebar_search_shows_snippets_and_rename_export_delete_actions(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "one".into();
            v.chats = vec![
                json!({"id":"one","title":"First chat"}),
                json!({"id":"two","title":"Second chat"}),
            ];
            v.search
                .update(cx, |search, cx| search.set_value("needle", w, cx));
            v.last_search_query = "needle".into();
            v.receive(
                Event::Matches(
                    v.search_request,
                    "needle".into(),
                    vec![json!({
                        "id":"two",
                        "title":"Second chat",
                        "matches":[{"snippet":"the needle is here","message_id":"m1","role":"user"}]
                    })],
                ),
                w,
                cx,
            );
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("chat-snippet", 0usize)).is_some());
        assert!(w.try_find(("chat-rename", 0usize)).is_some());
        assert!(w.try_find(("chat-export", 0usize)).is_some());
        assert!(w.try_find(("chat-del", 0usize)).is_some());
        w.click(("chat-snippet", 0usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Open(id)) if id == "two"));
        view.update(cx, |v, cx| {
            v.receive(
                Event::SelectedThread("two".into(), vec![
                    json!({"id":"root","role":"user","content":"Q"}),
                    json!({"id":"m1","role":"assistant","parent_id":"root","content":"the needle is here"}),
                    json!({"id":"m2","role":"assistant","parent_id":"root","content":"Other branch"}),
                ]),
                w, cx,
            );
            assert_eq!(v.leaf.as_deref(), Some("m1"));
        });
        w.render_frame(cx);
        w.click(("chat-export", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Export(id))) if id == "two"
        ));
        view.update(cx, |v, cx| {
            v.search
                .update(cx, |search, cx| search.set_value("First", w, cx));
            v.matches = None;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("chat-del", 0usize)).is_some());
        w.double_click(("chat", 0usize), cx);
        assert_eq!(view.read(cx).rename_chat_id.as_deref(), Some("one"));
        assert_eq!(
            view.read(cx).rename_chat.read(cx).value().as_ref(),
            "First chat"
        );
        w.input(" Renamed", cx);
        assert_eq!(
            view.read(cx).rename_chat.read(cx).value().as_ref(),
            "First chat Renamed"
        );
        w.press("enter", cx);
        let mut renamed = false;
        while let Ok(job) = requests.try_recv() {
            if let Job::Work(Command::Rename(id, title)) = job
                && id == "one"
                && title == "First chat Renamed"
            {
                renamed = true;
            }
        }
        assert!(renamed, "inline rename should submit the new title");
    })
    .await;
}

#[gpui_kit::test]
async fn chat_empty_states_distinguish_setup_choose_model_and_offline(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.models = vec![json!({"id":"ready","engine":"llama.cpp"})];
            v.model.clear();
            v.models_loaded = true;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("choose-model-empty").is_some());
        assert!(w.try_find("setup").is_none());
        w.click("choose-model-empty", cx);
        assert!(view.read(cx).picker == Some(Picker::Models));
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.picker = None;
            v.models.clear();
            v.model.clear();
            v.models_loaded = true;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("browse-models").is_some());
        w.click("setup", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Recommendations)))
        ));
        view.update(cx, |v, cx| {
            v.picker = None;
            v.loading_page = None;
            v.sync_error = Some("Host offline".into());
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("retry-chat").is_some());
        assert!(w.try_find("open-connections").is_some());
        view.update(cx, |v, cx| {
            v.sync_error = None;
            v.model_error = Some(crate::domains::chat::ModelFailure {
                model: String::new(),
                message: "Engine failed".into(),
                forks: Vec::new(),
            });
            v.model = "ready".into();
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("retry-model-load").is_some());
        assert!(w.try_find("choose-model-error").is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn chat_message_trace_offers_reasoning_and_tool_copy_controls(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "chat".into();
            v.model = "model".into();
            v.models = vec![json!({"id":"model"})];
            v.receive(
                Event::Thread(
                    "chat".into(),
                    vec![
                        json!({"id":"u","role":"user","content":"show me"}),
                        json!({
                            "id":"a1","role":"assistant","parent_id":"u",
                            "model":"gguf:org/model.gguf",
                            "content":"Intro",
                            "metadata":{"reasoning_content":"secret thought"},
                            "tool_calls":[{
                                "id":"c1",
                                "function":{"name":"search","arguments":"{\"q\":\"x\"}"}
                            }]
                        }),
                        json!({"id":"t1","role":"tool","parent_id":"a1","tool_call_id":"c1","content":"Error: nope"}),
                        json!({"id":"a2","role":"assistant","parent_id":"t1","content":"Final answer"}),
                    ],
                ),
                w,
                cx,
            );
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("copy-reasoning-button-row-1-a1").is_none());
        w.click("reasoning-toggle-row-1-a1", cx);
        w.render_frame(cx);
        assert!(w.try_find("copy-reasoning-button-row-1-a1").is_some());
        w.click(("details", 1usize), cx);
        w.render_frame(cx);
        w.click("copy-reasoning-button-row-1-a1", cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("secret thought".to_owned())
        );
        w.click("copy-tool-result-button-row-1-a1-0", cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("Error: nope".to_owned())
        );
        w.click("tool-toggle-row-1-a1-0", cx);
        w.render_frame(cx);
        assert!(w.try_find("tool-result-row-1-a1-0").is_none());
        // Hover-revealed message actions remain clickable and copy feedback uses
        // the shared clipboard state.
        w.click(("copy", 1usize), cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("Intro\n\nFinal answer".to_owned())
        );
    })
    .await;
}

#[gpui_kit::test]
async fn chat_markdown_remote_images_are_click_to_load(cx: &mut TestAppContext) {
    use gpui_kit::test::TestQueryExt as _;
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "chat".into();
            v.model = "model".into();
            v.models = vec![json!({"id":"model"})];
            v.receive(
                Event::Thread(
                    "chat".into(),
                    vec![
                        json!({
                            "id":"u","role":"user","content":"look"
                        }),
                        json!({
                            "id":"a1","role":"assistant","parent_id":"u",
                            "content":"![cat](https://example.test/cat.png)"
                        }),
                    ],
                ),
                w,
                cx,
            );
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find_by_label("Load image: cat").is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn workspace_refresh_shows_cached_data_and_clears_on_host_change(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        for page in [
            Page::Generate,
            Page::Voice,
            Page::Preferences(Section::Voice),
        ] {
            view.update(cx, |v, cx| {
                v.receive(
                    Event::Panel(page.clone(), json!({"cached":true}), String::new()),
                    w,
                    cx,
                );
                v.page = Page::Chat;
                v.panel = serde_json::Value::Null;
                v.loading_page = Some(page.clone());
                cx.notify();
            });
            w.render_frame(cx);
            assert!(view.read(cx).page == page);
            assert_eq!(view.read(cx).panel["cached"], true);
        }
        view.update(cx, |v, cx| {
            v.receive(
                Event::Host(1, "https://other.example".into(), None, None),
                w,
                cx,
            );
            assert!(v.page_cache.is_empty());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn thinking_picker_requires_a_loaded_model_with_variable_levels(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        for (selected, loaded, modes, visible) in [
            ("", "test", json!(["budget"]), false),
            ("test", "", json!(["budget"]), false),
            ("test", "other", json!(["effort:low", "effort:high"]), false),
            ("test", "test", json!(null), false),
            ("test", "test", json!(["off", "on"]), false),
            (
                "test",
                "test",
                json!(["effort:high", "effort:high", "effort:"]),
                false,
            ),
            ("test", "test", json!(["effort:fast", "effort:deep"]), true),
            ("test", "", json!(["effort:fast", "effort:deep"]), false),
            ("test", "test", json!(["off", "on", "budget"]), true),
        ] {
            view.update(cx, |v, cx| {
                v.page = Page::Chat;
                v.model = selected.into();
                v.models = vec![json!({"id":"test","capabilities":{
                    "reasoning":true, "reasoning_modes":modes
                }})];
                v.receive(Event::ModelResidency(json!({"model_id":loaded})), w, cx);
                cx.notify();
            });
            w.render_frame(cx);
            assert_eq!(
                w.try_find("thinking").is_some(),
                visible,
                "selected={selected}, loaded={loaded}, modes={modes}"
            );
        }
    })
    .await;
}

#[gpui_kit::test]
async fn standalone_chat_defaults_and_thinking_controls(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.model = "test".into();
            v.models = vec![json!({"id":"test","capabilities":{"reasoning":true}})];
            v.receive(
                Event::Panel(
                    Page::Settings,
                    json!({"temperature":0.7,"top_p":0.95,"context_size":8192}),
                    String::new(),
                ),
                w,
                cx,
            );
            assert!(v.chat_settings.loaded);
            assert!(v.chat_settings.form.is_some());
            v.page = Page::Chat;
            v.options.reasoning = Some(false);
            assert_eq!(
                v.chat_turn_options().body("test", &[], "", "")["enable_reasoning"],
                false
            );
            v.options.reasoning = Some(true);
            v.options.reasoning_budget = Some(4096);
            assert!(
                v.chat_turn_options()
                    .body("test", &[], "", "")
                    .get("reasoning_budget_tokens")
                    .is_none()
            );
            v.models[0]["capabilities"]["reasoning_modes"] = json!(["off", "on", "budget"]);
            assert_eq!(
                v.chat_turn_options().body("test", &[], "", "")["reasoning_budget_tokens"],
                4096
            );
            v.residency = json!({"model_id":"test"});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("thinking").is_some());
        assert!(w.try_find("eject-model").is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn chat_tools_panel_disables_memory_and_other_tools_for_text_only_models(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.model = "plain".into();
            v.models = vec![json!({"id":"plain","capabilities":{"tools":false}})];
            v.options.memory = true;
            v.panel = json!({"data":[
                {"name":"computer_use","title":"Computer Use","description":"desktop","source":"builtin","network":false},
                {"name":"web_search","title":"Web search","description":"search","source":"builtin","network":true},
                {"name":"mcp_calc","title":"Calc","description":"mcp","source":"mcp","server_name":"Math","network":true}
            ]});
            v.picker = Some(Picker::Tools);
            v.tools_request = false;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("tools-group-this-computer").is_some());
        assert!(w.try_find("tools-group-bundled").is_some());
        assert!(w.try_find("tools-group-mcp-server-math").is_some());
        assert!(w.try_find(("tool-network", 1usize)).is_some());
        w.click(("tool", 1usize), cx);
        assert!(view.read(cx).options.tools.is_empty());
        w.click("recall", cx);
        assert!(!view.read(cx).chat_turn_options().memory);
        assert!(view.read(cx).options.memory);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn chat_says_why_a_model_cannot_use_a_computer(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        for (modalities, available) in [(json!(["text"]), false), (json!(["text", "image"]), true)]
        {
            view.update(cx, |v, cx| {
                v.page = Page::Chat;
                v.model = "qwen4".into();
                v.models = vec![json!({"id":"qwen4","capabilities":{
                    "tools":true,"input_modalities":modalities
                }})];
                v.chat_computer.enabled = true;
                v.panel = json!({"data":[]});
                v.picker = Some(Picker::Tools);
                v.tools_request = false;
                cx.notify();
            });
            w.render_frame(cx);
            // Windows has no Computer Use in chat, whatever the model.
            if cfg!(windows) {
                assert!(w.try_find("chat-computer").is_none());
                continue;
            }
            // Always listed, and only on for a model that can use it.
            assert!(w.try_find("chat-computer").is_some());
            assert_eq!(
                w.try_find("chat-computer-without-asking").is_some(),
                available
            );
            if available {
                // Targets are independent switches.
                let targets = |view: &Entity<Desktop>, cx: &App| {
                    view.read(cx)
                        .chat_computer
                        .targets
                        .iter()
                        .cloned()
                        .collect::<Vec<_>>()
                };
                view.update(cx, |v, cx| {
                    v.chat_computer = v.chat_computer.with_target("desktop", true);
                    cx.notify();
                });
                w.render_frame(cx);
                assert!(w.try_find("chat-computer-desktop").is_some());
                assert_eq!(targets(view, cx), ["browser", "desktop"]);
                w.click("chat-computer-browser", cx);
                assert_eq!(targets(view, cx), ["desktop"]);
                w.click("chat-computer-browser", cx);
                assert_eq!(targets(view, cx), ["browser", "desktop"]);
            }
            w.click("chat-computer", cx);
            assert_eq!(view.read(cx).chat_computer.enabled, !available);
        }
    })
    .await;
}

#[gpui_kit::test]
async fn browser_work_that_ends_leaves_a_desktop_run_going(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let finish = |v: &mut Desktop,
                      key: &str,
                      result,
                      w: &mut Window,
                      cx: &mut gpui_kit::Context<Desktop>| {
            let event = Event::OperationFinished(
                v.connection_generation,
                1,
                crate::session::JobKind::Desktop,
                key.into(),
                result,
            );
            v.receive(event, w, cx);
        };
        view.update(cx, |v, _| {
            v.start(Job::Work(Command::Suggest(
                "deleted".into(),
                v.computer.adapter,
            )));
            v.start(Job::Work(Command::Desktop(
                "Close an app".into(),
                "qwen4".into(),
                v.computer.adapter,
                brazier_protocol::computer_types::ComputerPermissionMode::AllowAll,
            )));
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Suggest(..)))
        ));
        let Ok(Job::Controlled(Command::Desktop(..), mut stop)) = requests.try_recv() else {
            panic!("expected a desktop run")
        };
        view.update(cx, |v, cx| {
            let error = anyhow::anyhow!("404 Not Found · unknown computer session deleted");
            finish(v, "work", Err(error), w, cx);
            assert_eq!(v.page, Page::Control);
        });
        // A closed channel would stop the run.
        assert!(matches!(
            stop.try_recv(),
            Err(tokio::sync::mpsc::error::TryRecvError::Empty)
        ));
        view.update(cx, |v, cx| {
            finish(v, "desktop", Ok(()), w, cx);
            assert_eq!(v.page, Page::Computer);
            assert!(v.foreground_controls.is_none());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn agent_tools_use_the_chat_popover_and_apply_at_once(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.model = "plain".into();
            v.models = vec![json!({"id":"plain","capabilities":{"input_modalities":["text"]}})];
            v.queue_client = Some(crate::session::QueueClient::fixture(0, v.runtime.clone()));
            cx.notify();
        });
        w.render_frame(cx);
        w.click("agent-session-tools", cx);
        assert!(view.read(cx).picker == Some(Picker::AgentTools));
        view.update(cx, |v, cx| {
            v.agent_editor = Default::default();
            v.agent_editor.tools = Some(crate::domains::agents::AgentTools {
                catalog: vec![
                    json!({"name":"read","label":"Read","summary":"Read file contents"}),
                    json!({"name":"bash","label":"Run"}),
                    json!({"name":"computer_use","label":"Computer use","opt_in":true,"needs_vision":true}),
                    json!({"name":"mcp/math/add","label":"Math · add","source":"mcp","server_name":"Math"}),
                ],
                selected: vec!["read".into(), "bash".into(), "mcp/math/add".into()],
                ..Default::default()
            });
            cx.notify();
        });
        w.render_frame(cx);
        for group in ["computer-use", "bundled", "mcp-server-math"] {
            assert!(w.try_find(format!("tools-group-{group}")).is_some(), "{group}");
        }
        let chosen = |view: &Entity<Desktop>, cx: &App| {
            view.read(cx).fields.agent_settings.enabled_tools.clone()
        };
        // A change is kept without a Save button.
        w.click(("agent-tool-toggle", 0usize), cx);
        assert_eq!(chosen(view, cx), Some(vec!["bash".into(), "mcp/math/add".into()]));
        // A model that cannot see images cannot have the computer.
        w.click(("agent-tool-toggle", 2usize), cx);
        assert_eq!(chosen(view, cx).unwrap().len(), 2);
        view.update(cx, |v, cx| {
            v.models[0]["capabilities"]["input_modalities"] = json!(["text", "image"]);
            cx.notify();
        });
        w.render_frame(cx);
        w.click(("agent-tool-toggle", 2usize), cx);
        assert!(chosen(view, cx).unwrap().contains(&"computer_use".into()));
        w.click("agent-tools-none", cx);
        assert_eq!(chosen(view, cx), Some(vec![]));
        // "All" leaves the computer for the user to turn on.
        w.render_frame(cx);
        w.click("agent-tools-all", cx);
        assert_eq!(
            chosen(view, cx),
            Some(vec!["read".into(), "bash".into(), "mcp/math/add".into()])
        );
        view.update(cx, |v, cx| v.dismiss_picker(w, cx));
        assert!(view.read(cx).picker.is_none());
        assert!(view.read(cx).agent_editor.tools.is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn composer_popovers_and_return(cx: &mut TestAppContext) {
    let mut requests = in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.chat = "chat".into();
            v.chats = vec![json!({"id":"chat","title":"Trip notes"})];
            v.models = vec![
                json!({"id":"first","engine":"mlx","capabilities":{"input_modalities":["image"]}}),
                json!({"id":"second","engine":"llama.cpp","capabilities":{"tools":true}}),
            ];
            v.model = "second".into();
            v.residency = json!({"model_id": "second"});
            cx.notify();
        });
        w.click("settings", cx);
        assert!(view.read(cx).picker == Some(Picker::Settings));
        assert_eq!(
            view.read(cx).fields.title.read(cx).value().as_ref(),
            "Trip notes"
        );
        w.click("close-panel", cx);
        w.click("picker", cx);
        assert_eq!(view.read(cx).selected_index, 1);
        w.press("down", cx);
        assert_eq!(view.read(cx).selected_index, 0);
        w.press("up", cx);
        assert_eq!(view.read(cx).selected_index, 1);
        w.input("mlx vision", cx);
        assert!(w.try_find(("entry", 1usize)).is_none());
        w.press("enter", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == "first"));
        view.update(cx, |v, cx| {
            v.receive(Event::ModelResidency(json!({"model_id": "first"})), w, cx);
            v.receive(
                Event::OperationFinished(
                    v.connection_generation,
                    1,
                    crate::session::JobKind::Model,
                    "work".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
        });
        assert_eq!(view.read(cx).model, "first");
        w.input("hello", cx);
        w.press("enter", cx);
    })
    .await;
    assert!(
        matches!(requests.try_recv(), Ok(Job::Turn(_, job)) if matches!(&*job, Job::Send{prompt, ..} if prompt == "hello"))
    );
}

#[gpui_kit::test]
async fn invite_sheet_limits_access_and_retires_claimed_codes(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.input("unsent", cx);
        w.click("host", cx);
        w.click("manage-hosts", cx);
        w.click("Invite Devices", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Devices)))
        ));
        let mut data = json!({
            "access":{"listening":false,"can_repair":true}, "invites":[], "clients":[],
            "users":[{"id":"member","role":"member","name":"Taylor","agent_allowed":false}]
        });
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(Page::Devices, data.clone(), String::new()),
                w,
                cx,
            );
            v.receive(Event::Finished(Ok(())), w, cx);
            cx.notify()
        });
        assert!(view.read(cx).showing_invitations());
        assert!(view.read(cx).page == Page::Chat);
        w.click("create-invite", cx);
        let Ok(Job::Work(Command::Invite(form))) = requests.try_recv() else {
            panic!("missing invitation")
        };
        assert_eq!(form.scopes, ["inference"]);
        assert!(form.user.is_none() && form.address.is_empty());
        assert!(matches!(form.route, super::pairing::Route::Automatic));
        view.update(cx, |v, cx| {
            v.receive(Event::Finished(Ok(())), w, cx);
            cx.notify()
        });
        w.click(("member", 0usize), cx);
        w.click("management", cx);
        w.click("Tailscale", cx);
        w.click("create-invite", cx);
        let Ok(Job::Work(Command::Invite(form))) = requests.try_recv() else {
            panic!("missing invitation")
        };
        assert_eq!(form.scopes, ["inference", "management"]);
        assert_eq!(form.user.as_deref(), Some("member"));
        assert!(matches!(form.route, super::pairing::Route::Tailscale));
        data["invites"] =
            json!([{"id":"pending","expires_at":4102444800u64,"scopes":["inference"]}]);
        view.update(cx, |v, cx| {
            let invite = json!({"pairingId":"pending","expiresAt":4102444800u64});
            let qr = super::pairing::qr("test").unwrap();
            v.receive(Event::Invitation(invite, qr), w, cx);
            v.receive(
                Event::Panel(Page::Devices, data.clone(), String::new()),
                w,
                cx,
            );
            v.receive(Event::Finished(Ok(())), w, cx);
            cx.notify()
        });
        assert!(view.read(cx).connections.pending());
        w.render_frame(cx);
        assert!(w.try_find("copy-invite").is_some());
        w.scroll(
            "copy-invite",
            gpui::ScrollDelta::Lines(gpui::point(0., -100.)),
            cx,
        );
        w.click("re-pair", cx);
        view.update(cx, |v, cx| {
            v.receive(Event::Devices(data.clone()), w, cx);
            cx.notify()
        });
        w.render_frame(cx);
        assert!(w.try_find("confirm-repair").is_some());
        data["invites"][0]["consumed_at"] = json!("today");
        view.update(cx, |v, cx| {
            v.receive(Event::Devices(data), w, cx);
            cx.notify()
        });
        assert!(!view.read(cx).connections.pending());
        w.render_frame(cx);
        assert!(w.try_find("copy-invite").is_none());
        w.press("escape", cx);
        assert!(view.read(cx).picker.is_none());
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "unsent");
    })
    .await;
}

#[gpui_kit::test]
async fn manage_remembers_access_page_and_revocation_requires_confirmation(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| v.execute(&Entry::Visit(Page::Users), w, cx));
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Users)))
        ));
        let users = json!({
            "daemon":{"display_name":"Test"},
            "clients":[{"id":"a","name":"Phone","scopes":["inference"]}]
        });
        view.update(cx, |v, cx| {
            v.receive(Event::Panel(Page::Users, users, String::new()), w, cx);
            v.receive(Event::Finished(Ok(())), w, cx);
            cx.notify()
        });
        w.click(("revoke-device", 0usize), cx);
        assert!(requests.try_recv().is_err());
        w.click(("cancel-revoke", 0usize), cx);
        w.click("manage", cx);
        assert!(view.read(cx).page == Page::Chat);
        w.click("manage", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Users)))
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn member_folders_require_confirmation_and_name_the_exact_user_and_folder(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        let users = json!({
            "daemon":{"display_name":"Test"}, "clients":[],
            "users":[{"id":"member","name":"Alex","role":"member","agent_allowed":true,
                "agent_workspaces":["/work/project"]},
                {"id":"other","name":"Ben","role":"member","agent_allowed":true}]
        });
        view.update(cx, |v, cx| {
            v.receive(Event::Panel(Page::Users, users, String::new()), w, cx);
            v.receive(Event::Finished(Ok(())), w, cx);
            cx.notify()
        });
        w.render_frame(cx);
        assert!(w.try_find(("choose-member-folder", 0usize)).is_some());
        assert!(w.try_find(("choose-member-folder", 1usize)).is_none());
        w.click("stop-sharing-0-0", cx);
        w.click(("cancel-member-folder", 0usize), cx);
        assert!(requests.try_recv().is_err());
        w.click("stop-sharing-0-0", cx);
        w.click(("confirm-member-folder", 0usize), cx);
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::SetMemberWorkspace { user, path, share: false }))
                if user == "member" && path == "/work/project"));
    })
    .await;
}

#[gpui_kit::test]
async fn workspace_shortcuts_follow_visible_modes(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            let modes = json!({
                "chat":true, "zots":false, "agent":false,
                "generate":true, "voice":false, "computer":false
            });
            v.set_modes(modes, cx);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("mode", 2usize)).is_none());
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-2"
            } else {
                "ctrl-2"
            },
            cx,
        );
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Generate)))
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn dismissing_tools_ignores_a_late_response(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.click("tools", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Tools)))
        ));
        assert!(view.read(cx).picker == Some(Picker::Tools));
        w.press("escape", cx);
        view.update(cx, |v, cx| {
            v.receive(Event::Panel(Page::Tools, json!({}), String::new()), w, cx);
            v.receive(Event::Finished(Ok(())), w, cx);
        });
        assert!(view.read(cx).picker.is_none());
        assert!(view.read(cx).page == Page::Chat);
    })
    .await;
}

#[gpui_kit::test]
async fn checking_for_updates_does_not_occupy_the_session(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.input("keep this", cx);
        view.update(cx, |v, cx| v.execute(&Entry::CheckUpdates, w, cx));
        assert!(view.read(cx).page == Page::Customization);
        assert!(!view.read(cx).busy);
        w.click(("mode", 0usize), cx);
        assert!(view.read(cx).page == Page::Chat);
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "keep this");
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn invitation_review_can_be_backed_out_without_pairing(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| v.execute(&Entry::Connections, w, cx));
        w.click("Pair", cx);
        w.input("example-invitation", cx);
        w.click("review-invite", cx);
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::CheckInvite(code))) if code=="example-invitation"));
        let data = json!({
            "origin":"https://lab.example",
            "preview":{
                "daemon":{"display_name":"Lab"},
                "user":{"name":"Taylor"},
                "pairing":{"scopes":["inference"]}
            }
        });
        view.update(cx, |v, cx| {
            v.receive(Event::Panel(Page::Host, data, String::new()), w, cx);
            v.receive(Event::Finished(Ok(())), w, cx);
            cx.notify()
        });
        w.render_frame(cx);
        assert!(w.try_find("claim").is_some());
        w.click("back-invite", cx);
        assert!(w.try_find("claim").is_none());
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn a_typed_code_goes_to_the_chosen_host(cx: &mut TestAppContext) {
    use brazier_protocol::nearby::Host;
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| v.execute(&Entry::Connections, w, cx));
        w.click("Pair", cx);
        w.input("123-456", cx);
        w.click("review-invite", cx);
        assert!(view.read(cx).connections.error.is_some());
        w.input("-789", cx);
        w.click("review-invite", cx);
        assert!(view.read(cx).connections.error.is_some());
        assert!(requests.try_recv().is_err());
        let host = |name: &str, address: &str| Host {
            instance_id: name.into(),
            pairing_name: Some(name.into()),
            origins: vec![format!("https://{address}:7614")],
        };
        let (studio, laptop) = (
            host("Studio", "192.168.1.9"),
            host("Laptop", "192.168.1.10"),
        );
        // Two hosts wait: guessing would spend one of the wrong host's tries.
        view.update(cx, |v, cx| {
            v.connections.nearby = vec![studio, laptop];
            cx.notify()
        });
        w.render_frame(cx);
        w.click("review-invite", cx);
        assert!(requests.try_recv().is_err());
        w.click(("nearby-host", 1usize), cx);
        w.click("review-invite", cx);
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::CheckCode(code, origins)))
                if code == "123-456-789" && origins == ["https://192.168.1.10:7614"]));
    })
    .await;
}

#[gpui_kit::test]
async fn a_loading_model_can_be_cancelled_or_replaced(cx: &mut TestAppContext) {
    use crate::session::JobKind;
    in_workspace(cx, |view, requests, w, cx| {
        let finish = |v: &mut Desktop,
                      key: &str,
                      kind,
                      result,
                      w: &mut Window,
                      cx: &mut gpui::Context<Desktop>| {
            v.receive(
                Event::OperationFinished(v.connection_generation, 1, kind, key.into(), result),
                w,
                cx,
            );
            cx.notify();
        };
        let cancelled = || Err(anyhow::anyhow!("Model loading was cancelled."));
        view.update(cx, |v, cx| {
            v.hosts.access = json!({"can_manage":true});
            v.start(Job::Work(Command::Load("first".into())));
            assert!(matches!(
                requests.try_recv(),
                Ok(Job::Work(Command::Load(_)))
            ));
            v.receive(Event::ModelProgress("Waiting".into()), w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        w.click("cancel-model-load", cx);
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::CancelLoad(id))) if id == "first"));
        view.update(cx, |v, cx| {
            finish(v, "cancel-load", JobKind::Other, Ok(()), w, cx);
            finish(v, "work", JobKind::Model, cancelled(), w, cx);
            assert!(v.model_operation.is_none() && v.model_error.is_none());
        });
        assert!(requests.try_recv().is_err());

        // Choosing another model stops the first, and only then loads.
        view.update(cx, |v, cx| {
            v.start(Job::Work(Command::Load("first".into())));
            assert!(matches!(
                requests.try_recv(),
                Ok(Job::Work(Command::Load(_)))
            ));
            v.execute(&Entry::Model("second".into()), w, cx);
            assert!(matches!(
                requests.try_recv(),
                Ok(Job::Work(Command::CancelLoad(_)))
            ));
            v.execute(&Entry::Model("third".into()), w, cx);
            assert!(requests.try_recv().is_err());
            finish(v, "work", JobKind::Model, cancelled(), w, cx);
        });
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::Load(id))) if id == "third"));

        // A host that cannot stop a load finishes it first.
        view.update(cx, |v, cx| {
            v.execute(&Entry::Model("fourth".into()), w, cx);
            assert!(matches!(
                requests.try_recv(),
                Ok(Job::Work(Command::CancelLoad(_)))
            ));
            finish(
                v,
                "cancel-load",
                JobKind::Other,
                Err(anyhow::anyhow!("too old")),
                w,
                cx,
            );
            finish(v, "work", JobKind::Model, Ok(()), w, cx);
            v.load_next_model();
        });
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::Load(id))) if id == "fourth"));
    })
    .await;
}

#[gpui_kit::test]
async fn switching_from_incognito_waits_for_confirmation(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.click("new-incognito", cx);
        w.input("private draft", cx);
        w.click("host", cx);
        w.click(("host-option", 2usize), cx);
        assert!(requests.try_recv().is_err());
        w.click("keep", cx);
        assert!(view.read(cx).options.private);
        assert_eq!(
            view.read(cx).draft.read(cx).value().as_ref(),
            "private draft"
        );
        assert!(requests.try_recv().is_err());
    })
    .await;
}

use super::{settings::Section, workspace::preferences::Change};

fn open_settings(
    view: &Entity<Desktop>,
    section: Section,
    data: serde_json::Value,
    w: &mut Window,
    cx: &mut App,
) {
    view.update(cx, |v, cx| {
        v.receive(
            Event::Panel(Page::Preferences(section), data, String::new()),
            w,
            cx,
        );
        v.receive(Event::Finished(Ok(())), w, cx);
        cx.notify()
    });
    w.render_frame(cx);
}

#[gpui_kit::test]
async fn chat_prompt_symbols_insert_editable_templates(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        open_settings(
            view,
            Section::Chat,
            json!({"default_chat_prompt":""}),
            w,
            cx,
        );
        w.click(("prompt-symbol", 3usize), cx);
        w.click("save-settings", cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::Configure(
            Change::Settings(Section::Chat, _, patch)
        ))) if patch == json!({"default_chat_prompt":"{datetime}"}))
        );
    })
    .await;
}

#[gpui_kit::test]
async fn restoring_system_prompts_stages_only_the_prompt(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        for (section, key, default) in [
            (
                Section::Chat,
                "default_chat_prompt",
                brazier_protocol::prompts::DEFAULT_CHAT,
            ),
            (Section::Agent, "default_agent_prompt", "{preamble}"),
        ] {
            open_settings(
                view,
                section,
                json!({(key):"Custom", "factory_agent_prompt":"{preamble}"}),
                w,
                cx,
            );
            w.click("restore-system-prompt", cx);
            assert!(requests.try_recv().is_err());
            w.click("save-settings", cx);
            assert!(
                matches!(requests.try_recv(), Ok(Job::Work(Command::Configure(
                Change::Settings(target, _, patch)
            ))) if target == section && patch == json!({(key): default}))
            );
        }
    })
    .await;
}

#[gpui_kit::test]
async fn computer_settings_install_the_selected_fara_size(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let local = json!({
            "repo_id":"bartowski/Fara1.5-4B-GGUF", "quant":"Q5_K_M",
            "files":["model.gguf"], "companion_files":["mmproj.gguf"]
        });
        open_settings(view, Section::Computer, json!({
            "action_settle_delay_ms":500, "max_screenshots_kept":3,
            "setup":{
                "browser":{"available":true},
                "installed_models":[{"id":"Fara1.5-9B", "capabilities":{"computer_use":true}}],
                "recommended":{"label":"Fara1.5 9B","repo_id":"bartowski/Fara1.5-9B-GGUF"},
                "recipes":[{"label":"Fara1.5 4B","local":local,"vllm_serve":{"command":["vllm","serve"]}}]
            }
        }), w, cx);
        assert_eq!(w.find("computer-setup-install").disabled(), Some(true));
        assert!(w.try_find(("install-fara", 0usize)).is_none());
        w.click("computer:sizes", cx);
        w.click(("install-fara", 0usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::ComputerSetupInstall(entry, Page::Preferences(Section::Computer)))) if entry == local));
    }).await;
}

#[gpui_kit::test]
async fn settings_revert_and_save_only_edited_fields(cx: &mut TestAppContext) {
    in_workspace(cx,|view,requests,w,cx|{
        open_settings(view,Section::Web,json!({"web_search_provider":"duckduckgo","web_safesearch":"moderate","key_saved":true}),w,cx);
        w.click(("web_search_provider",1usize),cx);
        w.click("revert-settings",cx);
        w.click("save-settings",cx);
        assert!(requests.try_recv().is_err());
        let strict = w.find(("web_safesearch", 0usize)).bounds();
        let moderate = w.find(("web_safesearch", 1usize)).bounds();
        assert_eq!(strict.top(), moderate.top());
        assert!(strict.right() <= moderate.left());
        assert!(strict.size.height <= gpui_kit::px(26.));
        w.click(("web_safesearch",0usize),cx);
        w.click("save-settings",cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Configure(Change::Settings(Section::Web,_,patch)))) if patch==json!({"web_safesearch":"strict"})));
    }).await;
}

#[gpui_kit::test]
async fn default_model_picker_filters_by_capability(cx: &mut TestAppContext) {
    in_workspace(cx,|view,requests,w,cx|{
        view.update(cx,|v,_|v.models=vec![json!({"id":"image","operations":["image"]}),json!({"id":"test","operations":["chat"]})]);
        open_settings(view,Section::Chat,json!({}),w,cx);
        w.click("default_chat_model",cx);
        assert!(w.try_find(("default_chat_model",1usize)).is_none());
        w.click(("default_chat_model",2usize),cx);
        w.click("save-settings",cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Configure(Change::Settings(Section::Chat,_,patch)))) if patch==json!({"default_chat_model":"test"})));
    }).await;
}

#[gpui_kit::test]
async fn skills_are_added_edited_and_turned_off(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let data = json!({"data":[
            {"id":"mine","description":"Mine","instructions":"Do it","managed":true,"enabled":true},
            {"id":"pdf","description":"PDFs","path":"/home/pdf","managed":false,"enabled":false},
        ]});
        open_settings(view, Section::Skills, data, w, cx);
        assert!(w.try_find(("edit-skill", 0usize)).is_some());
        assert!(w.try_find(("edit-skill", 1usize)).is_none());
        assert!(w.try_find(("remove-skill", 1usize)).is_none());
        w.click(("toggle-skill", 1usize), cx);
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::Configure(Change::Integration(Section::Skills, Some(_), body))))
                if body == json!({"id":"pdf","enabled":true})));
        open_settings(view, Section::Skills, json!({"data":[]}), w, cx);
        w.click("new-skill", cx);
        view.update(cx, |v, cx| {
            for (key, value) in [("id", "notes"), ("description", "Release notes")] {
                v.settings.inputs[key].clone().update(cx, |s, cx| s.set_value(value, w, cx));
            }
            assert!(v.settings.current_change(Section::Skills, cx).is_err());
            v.settings.areas["instructions"].clone().update(cx, |s, cx| s.set_value("Be brief", w, cx));
        });
        w.render_frame(cx);
        w.click("save-settings", cx);
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::Configure(Change::Integration(Section::Skills, None, body))))
                if body == json!({"id":"notes","description":"Release notes","instructions":"Be brief"})));
    }).await;
}

#[gpui_kit::test]
async fn integration_recipes_are_editable_and_removal_is_confirmed(cx: &mut TestAppContext) {
    in_workspace(cx,|view,requests,w,cx|{
        open_settings(view,Section::Mcp,json!({"data":[]}),w,cx);
        w.click("blender",cx);
        assert!(requests.try_recv().is_err());
        w.click("save-settings",cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Configure(Change::Integration(Section::Mcp,None,body)))) if body["command"]=="blender-mcp-server" && body["enabled"]==false));
        open_settings(view,Section::Remote,json!({"data":[{"id":"lab","label":"Lab","enabled":true}]}),w,cx);
        w.click(("remove-server",0usize),cx);
        w.render_frame(cx);
        assert!(w.try_find("settings-confirm-cancel").is_some());
        w.click("settings-confirm-cancel",cx);
        assert!(requests.try_recv().is_err());
        w.click(("remove-server",0usize),cx);
        w.render_frame(cx);
        w.click("settings-confirm-confirm",cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Configure(Change::Remove(Section::Remote,id)))) if id=="lab"));
    }).await;
}

#[gpui_kit::test]
async fn automations_keep_the_active_tab_after_refresh(cx: &mut TestAppContext) {
    in_workspace(cx,|view,requests,w,cx|{
        let data=json!({"settings":{"timezone":"UTC"},"jobs":[{"id":"daily","name":"Daily","enabled":false}]});
        open_settings(view,Section::Automations,data.clone(),w,cx);
        w.click(("automation-tab",2usize),cx);
        w.click(("toggle-run",0usize),cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Configure(Change::Automation(reqwest::Method::PATCH,path,patch)))) if path=="jobs/daily" && patch["enabled"]==true));
        open_settings(view,Section::Automations,data,w,cx);
        assert!(w.try_find("new-job").is_some());
        w.click(("automation-tab",3usize),cx);
        w.click("run-dream",cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Configure(Change::Automation(reqwest::Method::POST,path,_)))) if path=="dream/run"));
    }).await;
}

#[gpui_kit::test]
async fn openai_server_requires_keys_when_listening_on_the_network(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        open_settings(
            view,
            Section::Server,
            json!({"server_port":7614,"enabled":false,"localhost_only":true,"require_api_key":true,
                "access":{"openai_server":{}}}),
            w,
            cx,
        );
        w.click("enabled", cx);
        w.click("require_api_key", cx);
        w.click("save-server", cx);
        w.render_frame(cx);
        assert!(w.try_find("settings-confirm-confirm").is_some());
        w.click("settings-confirm-confirm", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Configure(Change::OpenAiServer(settings))))
                if settings == json!({"enabled":true,"localhost_only":true,"require_api_key":false,"port":7614,"allow_insecure_remote":false})
        ));
        w.click("localhost_only", cx);
        w.click("require_api_key", cx);
        w.click("save-server", cx);
        w.render_frame(cx);
        assert!(w.try_find("settings-confirm-confirm").is_none());
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn openai_server_navigation_protects_unsaved_switches(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        open_settings(
            view,
            Section::Server,
            json!({"server_port":7614,"enabled":false,"localhost_only":true,"require_api_key":true,
                "access":{"openai_server":{}}}),
            w,
            cx,
        );
        w.click("enabled", cx);
        view.update(cx, |view, cx| {
            view.execute(&Entry::Visit(Page::Preferences(Section::Engine)), w, cx)
        });
        w.render_frame(cx);
        w.click("keep-settings", cx);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn settings_navigation_protects_unsaved_edits(cx: &mut TestAppContext) {
    in_workspace(cx,|view,requests,w,cx|{
        open_settings(view,Section::Engine,json!({"gpu_layers":-1,"target":"auto","hardware":{"targets":[{"id":"cpu","name":"CPU","available":true}]}}),w,cx);
        w.click(("target",1usize),cx);
        w.click(("mode",0usize),cx);
        w.click("keep-settings",cx);
        w.click("save-settings",cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Configure(Change::Settings(Section::Engine,_,patch)))) if patch==json!({"gpu_layers":0,"target":"cpu"})));
        open_settings(view,Section::Web,json!({"web_safesearch":"off"}),w,cx);
        w.click(("web_safesearch",1usize),cx);
        w.click("refresh",cx);
        w.click("discard-settings",cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Visit(Page::Preferences(Section::Web))))));
    }).await;
}

#[gpui_kit::test]
async fn switching_settings_replaces_the_old_form_while_loading(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        open_settings(view, Section::Web, json!({"web_safesearch":"off"}), w, cx);
        let destination = Page::Preferences(Section::Engine);
        for succeeds in [false, true] {
            assert!(w.try_find(("web_safesearch", 1usize)).is_some());
            view.update(cx, |v, cx| {
                v.execute(&Entry::Visit(destination.clone()), w, cx)
            });
            w.render_frame(cx);
            assert!(view.read(cx).loading_page.as_ref() == Some(&destination));
            assert!(w.try_find(("web_safesearch", 1usize)).is_none());
            assert_eq!(view.read(cx).status, "Loading…");
            if succeeds {
                open_settings(view, Section::Engine, json!({}), w, cx);
                assert!(view.read(cx).page == destination);
                assert!(view.read(cx).loading_page.is_none());
            } else {
                view.update(cx, |v, cx| {
                    v.receive(Event::Finished(Err(anyhow::anyhow!("Offline"))), w, cx);
                    cx.notify();
                });
                w.render_frame(cx);
                assert!(view.read(cx).loading_page.is_none());
                assert_eq!(view.read(cx).status, "Offline");
            }
        }
    })
    .await;
}

#[gpui_kit::test]
async fn background_keeps_work_and_drafts_but_stops_interactive_capture(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.input("unfinished draft", cx);
        view.update(cx, |v, cx| {
            v.busy = true;
            v.streaming = true;
            v.stop_interactive_capture();
            assert!(requests.try_recv().is_err());
            assert_eq!(v.draft.read(cx).value().as_ref(), "unfinished draft");
            assert!(v.streaming);
            v.streaming = false;
            let (controls, mut control_requests) = tokio::sync::mpsc::unbounded_channel();
            v.foreground_controls = Some(controls);
            v.voice_live = true;
            v.stop_interactive_capture();
            assert!(matches!(control_requests.try_recv(), Ok(Job::Stop)));
            v.voice_live = false;
            v.dictating = true;
            v.stop_interactive_capture();
            assert!(matches!(control_requests.try_recv(), Ok(Job::Stop)));
            v.dictating = false;
            v.page = Page::Control;
            v.stop_interactive_capture();
            assert!(matches!(control_requests.try_recv(), Ok(Job::Stop)));
            assert!(requests.try_recv().is_err());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn a_steered_message_leaves_the_queue_once_the_run_reads_it(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({"data":[],"runs":[{"id":"run","status":"running"}]});
            v.queue_client = Some(crate::session::QueueClient::fixture(0, v.runtime.clone()));
            v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.input("use tabs", cx);
        w.press("enter", cx);
        w.input("add tests", cx);
        w.press("enter", cx);
        view.update(cx, |v, cx| {
            let read = v.followups["session"][0].id;
            let event = json!({"type":"message-committed","sequence":1,
                "message":{"role":"user","text":"use tabs","steerId":read}});
            v.observe_agent_event("session", "run", &event, cx);
            assert_eq!(v.followups["session"].len(), 1);
            assert_eq!(v.followups["session"][0].text, "add tests");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn photo_steers_and_interrupts_hold_their_own_images(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("photo.png");
    std::fs::write(&image, TINY_PNG).unwrap();
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({"data":[],"runs":[{"id":"run","status":"running"}]});
            v.attach_agent_paths([image.clone()], cx);
            v.send_agent_input(false, w, cx);
            assert_eq!(v.followups["session"][0].images.len(), 1);
            assert!(v.agent_images.is_empty());
            v.attach_agent_paths([image], cx);
            v.fields
                .agent
                .update(cx, |s, cx| s.set_value("Use this one", w, cx));
            v.send_agent_input(true, w, cx);
            let q = &v.followups["session"];
            assert_eq!(q.len(), 2);
            assert_eq!(q[0].text, "Use this one");
            assert!(q[0].images[0].starts_with("data:image/png;base64,"));
            assert!(q[1].text.is_empty());
            assert_ne!(q[0].id, q[1].id);
            assert!(v.agent_images.is_empty() && v.fields.agent.read(cx).value().is_empty());
            assert!(matches!(
                requests.try_recv(),
                Ok(Job::Work(Command::CancelRun(..)))
            ));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn an_agent_question_is_answered_from_an_option_or_the_composer(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let ask = |v: &mut Desktop, sequence: i64, cx: &mut gpui_kit::Context<Desktop>| {
            v.busy = false;
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"question-asked","sequence":sequence,"runId":"run",
                    "questionId":"q1","question":"Which port?","options":["8080","9090"]}),
                cx,
            );
        };
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({"data":[],"runs":[{"id":"run","status":"running"}]});
            ask(v, 1, cx);
            v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
        });
        w.render_frame(cx);
        w.click(("question-option", 1usize), cx);
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::AnswerQuestion(id, run, question, answer)))
            if id == "session" && run == "run" && question == "q1" && answer == "9090"));

        view.update(cx, |v, cx| ask(v, 2, cx));
        w.render_frame(cx);
        w.input("7000", cx);
        w.press("enter", cx);
        assert!(matches!(requests.try_recv(),
            Ok(Job::Work(Command::AnswerQuestion(_, _, _, answer))) if answer == "7000"));
        view.update(cx, |v, cx| {
            assert!(v.followups.is_empty(), "an answer is not a queued message");
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"question-answered","sequence":3}),
                cx,
            );
            assert!(v.panel["pending_question"].is_null());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn enter_queues_without_interrupting_an_active_agent(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({"runs":[{"id":"run","status":"running"}]});
            v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.input("follow up", cx);
        w.press("enter", cx);
        assert_eq!(view.read(cx).followups["session"][0].text, "follow up");
        assert!(view.read(cx).fields.agent.read(cx).value().is_empty());
        assert!(requests.try_recv().is_err());

        w.input("urgent", cx);
        w.press("enter", cx);
        w.input("unsent draft", cx);
        w.render_frame(cx);
        w.click(("send-queued", 1usize), cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::CancelRun(id, run)))
            if id == "session" && run == "run")
        );
        let queue = &view.read(cx).followups["session"];
        assert_eq!(queue[0].text, "urgent");
        assert_eq!(queue[1].text, "follow up");
        assert_eq!(
            view.read(cx).fields.agent.read(cx).value().as_ref(),
            "unsent draft"
        );
    })
    .await;
}

#[gpui_kit::test]
async fn generation_enter_submits_multiline_prompt(cx: &mut TestAppContext) {
    let modified = if cfg!(target_os = "macos") {
        "cmd-enter"
    } else {
        "ctrl-enter"
    };
    for submit_key in ["enter", modified] {
        let mut requests = in_workspace(cx, |view, requests, w, cx| {
            view.update(cx, |v, cx| {
                v.page = Page::Generate;
                v.fields.generate.read(cx).focus_handle(cx).focus(w, cx);
                cx.notify();
            });
            w.input("forest", cx);
            // Shift+Enter is the only way to add a line; it never submits.
            w.press("shift-enter", cx);
            assert!(requests.try_recv().is_err());
            w.input("at dusk", cx);
            w.press(submit_key, cx);
        })
        .await;
        assert!(
            matches!(requests.try_recv(), Ok(Job::Controlled(Command::Generate(_,_,body,_), _)) if body["prompt"]=="forest\nat dusk"),
            "{submit_key} should submit"
        );
        assert!(requests.try_recv().is_err(), "{submit_key} submits once");
    }
}

#[gpui_kit::test]
async fn generation_history_selection_previews_without_touching_parameters_then_reuse_copies_all(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({
                "models": [{"id":"sdcpp-video:test/model","operations":["video"]}],
                "data": [{
                    "id": "older",
                    "modality": "video",
                    "blob": {"sha256":"a".repeat(64),"mime_type": "video/mp4"},
                    "metadata": {
                        "prompt": "reused prompt",
                        "negative_prompt": "fog",
                        "model_id": "sdcpp-video:test/model",
                        "fps": 24,
                        "guidance": 2.5,
                        "seed": 42
                    }
                }]
            });
            v.fields.generate.update(cx, |field, cx| {
                field.set_value("new draft", w, cx);
            });
            v.generation.field("negative_prompt").update(cx, |field, cx| {
                field.set_value("keep negative", w, cx);
            });
            v.generation.field("steps").update(cx, |field, cx| {
                field.set_value("33", w, cx);
            });
            v.generation.field("seed").update(cx, |field, cx| {
                field.set_value("7", w, cx);
            });
            cx.notify();
        });
        w.click(("generation-history", 0usize), cx);
        // Selecting history previews the result and fills prompts only.
        assert_eq!(
            view.read(cx).fields.generate.read(cx).value(),
            "reused prompt"
        );
        assert_eq!(
            view.read(cx).generation.field("negative_prompt").read(cx).value(),
            "fog"
        );
        assert_eq!(
            view.read(cx).generation.field("steps").read(cx).value(),
            "33"
        );
        assert_eq!(view.read(cx).generation.field("seed").read(cx).value(), "7");
        assert!(view.read(cx).generation.locked_seed_value().is_none());
        assert!(!view.read(cx).generation.is_video_mode());
        assert!(requests.try_recv().is_err());
        // Reuse settings copies parameters, model, seed and switches modality.
        w.click("reuse-gen", cx);
        assert_eq!(view.read(cx).fields.generate.read(cx).value(), "reused prompt");
        assert_eq!(
            view.read(cx).generation.field("negative_prompt").read(cx).value(),
            "fog"
        );
        assert_eq!(view.read(cx).generation.field("seed").read(cx).value(), "42");
        assert_eq!(view.read(cx).generation.locked_seed_value(), Some(42));
        assert_eq!(view.read(cx).generation.model, "sdcpp-video:test/model");
        assert!(view.read(cx).generation.is_video_mode());
        view.update(cx, |v, cx| v.submit_generation(cx));
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Controlled(Command::Generate(kind, _, body, _), _))
                if kind == "video" && body["fps"] == 24 && body["guidance"] == 2.5 && body["seed"] == 42
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn agent_model_picker_targets_the_idle_session_without_changing_chat(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({"session":{"model":"agent-old"},"runs":[{"status":"running"}]});
            v.model = "chat-model".into();
            v.models = vec![json!({"id":"agent-new"}), json!({"id":"agent-old"})];
            cx.notify();
        });
        w.click("picker", cx);
        assert!(view.read(cx).picker.is_none());
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.panel["runs"] = json!([]);
            cx.notify();
        });
        w.click("picker", cx);
        assert_eq!(view.read(cx).selected_index, 1);
        w.click(("entry", 0usize), cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::LoadAgent(id, false))) if id == "agent-new")
        );
        view.update(cx, |v, cx| {
            finish_model_load(v, "agent-new", w, cx);
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::SetAgentModel(session, model)))
                if session == "session" && model == "agent-new"
        ));
        assert_eq!(view.read(cx).model, "chat-model");
    })
    .await;
}

#[gpui_kit::test]
async fn chat_starter_fills_the_draft_and_interrupt_waits_for_the_saved_thread(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.model = "model".into();
            cx.notify();
        });
        w.click(("chat-starter", 0usize), cx);
        assert_eq!(
            view.read(cx).draft.read(cx).value().as_ref(),
            "Explain a concept"
        );
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.chat = "chat".into();
            v.streaming = true;
            v.turn_id = Some(uuid::Uuid::new_v4());
            v.streaming_chat = v.chat.clone();
            v.streaming_revision = v.chat_revision;
            v.receive(Event::Ready, w, cx);
        });
        w.click("interrupt-chat", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::StopTurn(id)) if Some(id) == view.read(cx).turn_id));
        view.update(cx, |v, cx| {
            v.receive(Event::Watching("chat".into(), true), w, cx);
            v.receive(Event::StreamFinished("chat".into(), Ok(())), w, cx);
        });
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.receive(
                Event::Snapshot(
                    "chat".into(),
                    vec![json!({"id":"user","role":"user","content":"initial"})],
                    false,
                ),
                w,
                cx,
            );
        });
        assert!(
            matches!(requests.try_recv(), Ok(Job::Turn(_, job))
            if matches!(&*job, Job::Send { prompt, history, .. }
                if prompt == "Explain a concept" && history[0]["id"] == "user"))
        );
    })
    .await;
}

#[gpui_kit::test]
async fn stopped_turn_waits_for_ack_and_late_events_cannot_clear_its_successor(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            let send = || Job::Send {
                chat: String::new(),
                model: "test".into(),
                prompt: "Question".into(),
                history: vec![],
                options: crate::session::Options {
                    private: true,
                    ..Default::default()
                },
                branching: false,
            };
            v.start(send());
            let Ok(Job::Turn(old, _)) = requests.try_recv() else {
                panic!("first turn")
            };
            v.stop_response(w, cx);
            v.start(send());
            v.stop_response(w, cx);
            assert!(v.streaming && v.stopping);
            assert!(matches!(requests.try_recv(), Ok(Job::StopTurn(id)) if id == old));
            assert!(requests.try_recv().is_err());
            let finish = || Box::new(Event::StreamFinished(String::new(), Ok(())));
            v.receive(Event::Turn(1, old, finish()), w, cx);
            assert!(v.stopping);
            v.receive(Event::Turn(0, old, finish()), w, cx);
            v.start(send());
            let Ok(Job::Turn(new, _)) = requests.try_recv() else {
                panic!("next turn")
            };
            v.receive(
                Event::Turn(0, new, Box::new(Event::Delta("new reply".into()))),
                w,
                cx,
            );
            v.receive(Event::Turn(0, old, finish()), w, cx);
            assert_eq!(v.reply, "new reply");
            assert_eq!(v.turn_id, Some(new));
            assert!(v.streaming && !v.stopping);
        });
    })
    .await;
}

#[gpui_kit::test]
async fn chat_tools_stop_targets_the_active_computer_turn(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, _, cx| {
        view.update(cx, |v, _| {
            let turn = uuid::Uuid::new_v4();
            v.page = Page::Tools;
            v.chat = "current".into();
            v.streaming_chat = v.chat.clone();
            v.streaming_revision = v.chat_revision;
            v.streaming = true;
            v.turn_id = Some(turn);
            v.close_chat_computer();
            assert!(matches!(requests.try_recv(), Ok(Job::CloseComputer(chat, Some(id))) if chat == "current" && id == turn));
            v.chat = "other".into();
            v.close_chat_computer();
            assert!(matches!(requests.try_recv(), Ok(Job::CloseComputer(chat, None)) if chat == "other"));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn browser_review_ack_clears_only_the_matching_approval(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Steps("browser".into());
            v.panel = json!({"pending": {"approval_id": "current"}, "proposal": {}});
            v.receive(
                Event::BrowserResolved("browser".into(), Some("old".into())),
                w,
                cx,
            );
            assert_eq!(v.panel["pending"]["approval_id"], "current");
            v.receive(
                Event::BrowserResolved("browser".into(), Some("current".into())),
                w,
                cx,
            );
            v.receive(
                Event::Finished(Err(anyhow::anyhow!("History unavailable"))),
                w,
                cx,
            );
            assert!(v.panel["pending"].is_null());
            assert!(v.panel["proposal"].is_null());
            assert_eq!(v.status, "History unavailable");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn local_recovery_refresh_preserves_unsent_work(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Support;
            v.chat = "local chat".into();
            v.draft.update(cx, |s, cx| s.set_value("my draft", w, cx));
            let attachment = std::path::PathBuf::from("attachment");
            v.options.files.push(attachment.clone());
            let followup = crate::domains::agents::Followup::new("queued draft".into(), vec![]);
            v.followups
                .entry("agent".into())
                .or_default()
                .push_back(followup.clone());
            v.start(Job::RecoverLocal);
            assert!(matches!(requests.try_recv(), Ok(Job::RecoverLocal)));
            v.receive(
                Event::Library(
                    vec![json!({"id": "local chat"})],
                    vec![],
                    vec![],
                    serde_json::Value::Null,
                    "local".into(),
                    crate::session::QueueClient::fixture(0, v.runtime.clone()),
                ),
                w,
                cx,
            );
            v.receive(
                Event::Panel(
                    Page::Support,
                    json!({}),
                    "Reconnected to the Brazier service.".into(),
                ),
                w,
                cx,
            );
            v.receive(Event::Finished(Ok(())), w, cx);
            assert!(v.page == Page::Support);
            assert_eq!(v.chat, "local chat");
            assert_eq!(v.draft.read(cx).value(), "my draft");
            assert_eq!(v.options.files, vec![attachment]);
            assert_eq!(v.followups["agent"].front(), Some(&followup));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn late_library_results_cannot_restore_the_previous_host(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            let runtime = v.runtime.clone();
            let library = |generation, model| {
                Event::Library(
                    vec![],
                    vec![json!({"id": model})],
                    vec![],
                    serde_json::Value::Null,
                    String::new(),
                    crate::session::QueueClient::fixture(generation, runtime.clone()),
                )
            };
            v.receive(library(0, "original"), w, cx);
            v.receive(Event::Host(1, "New host".into(), None, None), w, cx);
            v.receive(library(1, "new host"), w, cx);
            v.receive(library(0, "old host"), w, cx);
            assert_eq!(v.models[0]["id"], "new host");
            let current = v.queue_client.as_ref().unwrap().api();
            v.receive(library(1, "same host refreshed"), w, cx);
            let refreshed = v.queue_client.as_ref().unwrap().api();
            assert!(!std::sync::Arc::ptr_eq(&current, &refreshed));
            assert_eq!(current.generation, refreshed.generation);
            assert_eq!(v.models[0]["id"], "same host refreshed");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn desktop_control_lasts_until_the_connection_changes(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            let runtime = v.runtime.clone();
            let library = |generation, local_control| {
                let mut client = crate::session::QueueClient::fixture(generation, runtime.clone());
                client.local_control = local_control;
                Event::Library(
                    vec![],
                    vec![],
                    vec![],
                    serde_json::Value::Null,
                    String::new(),
                    client,
                )
            };
            v.receive(library(0, true), w, cx);
            v.receive(library(0, false), w, cx);
            assert!(v.queue_client.as_ref().unwrap().local_control);
            v.receive(Event::Host(1, "New host".into(), None, None), w, cx);
            v.receive(library(1, false), w, cx);
            assert!(!v.queue_client.as_ref().unwrap().local_control);
        });
    })
    .await;
}

#[gpui_kit::test]
async fn agent_run_recovery_buttons_follow_the_run_state(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let set_runs = |status, resumable, w: &mut Window, cx: &mut App| {
            view.update(cx, |v, cx| {
                v.page = Page::Agent("session".into());
                v.panel = json!({"runs":[{"id":"run","status":status,"canResume":resumable}]});
                v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
                cx.notify();
            });
        };
        set_runs("running", true, w, cx);
        w.render_frame(cx);
        assert!(w.try_find(("resume", 0usize)).is_none());
        set_runs("interrupted", false, w, cx);
        w.input("preserve this draft", cx);
        w.press("enter", cx);
        assert!(requests.try_recv().is_err());
        w.render_frame(cx);
        assert!(w.try_find("continue-agent").is_none());
        assert!(w.try_find(("resume", 0usize)).is_none());
        set_runs("interrupted", true, w, cx);
        w.render_frame(cx);
        assert!(w.try_find(("resume", 0usize)).is_some());
        w.click(("cancel", 0usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::CancelRun(id, run))) if id == "session" && run == "run"));
    })
    .await;
}

#[gpui_kit::test]
async fn agent_settings_and_followups_do_not_dispatch_over_each_other(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({"session":{"id":"session","permission_mode":"ask"},"runs":[]});
            v.queue_client = Some(crate::session::QueueClient::fixture(0, v.runtime.clone()));
            v.followups
                .entry("session".into())
                .or_default()
                .push_back(crate::domains::agents::Followup::new("next".into(), vec![]));
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("permission-selector").is_some());
        view.update(cx, |v, cx| {
            v.change_agent_permission("approve-for-me", w, cx)
        });
        view.update(cx, |v, cx| {
            assert!(v.agent_options_pending());
            v.advance_queues();
            assert!(v.queued_in_flight.is_empty());
            // Simulate the permission response arriving before the next dispatch.
            v.agent_editor = Default::default();
            v.advance_queues();
            assert!(v.queued_in_flight.contains_key("session"));
            assert!(!v.can_change_agent_model());
            cx.notify();
        });
    })
    .await;
}

#[gpui_kit::test]
async fn memory_search_replaces_results_without_replacing_settings(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            let preferences =
                json!({"enabled":true,"recall_chars":2000,"recall_count":3,"dreaming":"ask"});
            v.receive(
                Event::Panel(
                    Page::Memories,
                    json!({"preferences":preferences,"data":[{"id":"old"}]}),
                    String::new(),
                ),
                w,
                cx,
            );
            v.receive(
                Event::MemoryMatches(json!({"data":[{"id":"match"}]})),
                w,
                cx,
            );
            assert_eq!(v.panel["data"][0]["id"], "match");
            assert_eq!(v.panel["preferences"], preferences);
        });
    })
    .await;
}

#[gpui_kit::test]
async fn stale_model_reads_cannot_replace_current_residency_or_adapters(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, _, cx| {
        view.update(cx, |v, _| {
            v.connection_generation = 2;
            v.residency_request = 3;
            v.adapters_request = 4;
            assert!(v.apply_adapters(2, 4, vec![json!("current")]));
            v.models = vec![json!({"id": "loaded", "engine": "llama.cpp"})];
            assert!(v.apply_residency(
                2,
                3,
                json!({"model_id":"loaded"}),
                json!({"dreaming":true})
            ));
            assert!(!v.apply_adapters(2, 3, vec![]));
            assert!(!v.apply_adapters(1, 4, vec![]));
            assert!(!v.apply_residency(2, 2, json!("stale"), json!({"dreaming":false})));
            assert!(!v.apply_residency(1, 3, json!("stale"), json!({"dreaming":false})));
            assert_eq!(v.manage.adapters, [json!("current")]);
            assert_eq!(v.residency["model_id"], "loaded");
            assert_eq!(v.dream_status["dreaming"], true);
        });
    })
    .await;
}

fn voice_panel_fixture(realtime_ready: bool) -> serde_json::Value {
    json!({
        "features": {
            "voice_enabled": true,
            "audio_interfaces": {
                "realtime_voice": {
                    "available": realtime_ready,
                    "planned": !realtime_ready,
                    "engine": "vllm-omni",
                    "native_tools": true
                },
                "batch_asr": {"available": true},
                "streaming_asr": {"available": false}
            }
        },
        "_voice_runtimes": {
            "data": [{
                "id": "vllm-omni-build",
                "engine": "vllm-omni",
                "kind": "managed",
                "label": "vLLM-Omni",
                "active": true
            }]
        },
        "_voice_settings": {
            "default_voice_model": "vllm-omni:fishaudio/realtime1-mini-thinker",
            "default_voice_persona": "Be concise.",
            "whisper_model": null,
            "streaming_asr_model": null
        }
    })
}

fn compatible_voice_model_fixture() -> serde_json::Value {
    json!({
        "id": "vllm-omni:fishaudio/realtime1-mini-thinker",
        "engine": "vllm-omni",
        "operations": ["realtime-voice"],
        "capabilities": {
            "input_modalities": ["audio"],
            "output_modalities": ["audio", "text"],
            "streaming": true,
            "tools": true
        }
    })
}

#[cfg(voice_enabled)]
#[gpui_kit::test]
async fn chat_voice_only_starts_from_an_empty_first_turn(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        assert!(w.try_find("chat-voice").is_none());
        view.update(cx, |v, cx| {
            v.modes = json!({"voice": true});
            v.models = vec![compatible_voice_model_fixture()];
            *v.messages.edit() = vec![json!({"role":"user","content":"Earlier"})];
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("chat-voice").is_none());
        view.update(cx, |v, cx| {
            v.messages.edit().clear();
            v.modes = json!({"voice": false});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("chat-voice").is_none());
        view.update(cx, |v, cx| {
            v.modes = json!({"voice": true});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("chat-voice").is_some());
        w.input("hello", cx);
        assert!(w.try_find("send").is_some());
        view.update(cx, |v, cx| {
            v.draft.update(cx, |draft, cx| draft.set_value("", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        w.click("chat-voice", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Voice)))
        ));
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(Page::Voice, voice_panel_fixture(true), String::new()),
                w,
                cx,
            );
        });
        assert!(
            matches!(requests.try_recv(), Ok(Job::Controlled(Command::Voice(
            crate::domains::voice::types::VoiceAction::Start(config)
        ), _)) if config.persona == "Be concise.")
        );
    })
    .await;
}

#[gpui_kit::test]
async fn voice_start_waits_for_realtime_runtime_and_compatible_duplex_model(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Voice;
            v.models = vec![
                compatible_voice_model_fixture(),
                json!({
                    "id": "whisper:ggml-base.bin",
                    "engine": "whisper.cpp",
                    "operations": ["transcription"],
                    "capabilities": {"tools": false}
                }),
            ];
            v.receive(
                Event::Panel(Page::Voice, voice_panel_fixture(false), String::new()),
                w,
                cx,
            );
            cx.notify();
        });
        let readiness = view.read(cx).voice_readiness();
        assert!(!readiness.ready);
        assert!(
            readiness
                .blockers
                .iter()
                .any(|blocker| blocker.message.contains("not ready"))
        );
        w.render_frame(cx);
        assert!(w.try_find("voice-start").is_some());
        w.click("voice-start", cx);
        assert!(requests.try_recv().is_err());
        w.render_frame(cx);
        assert!(w.try_find(("voice-fix", 0usize)).is_some());

        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(Page::Voice, voice_panel_fixture(true), String::new()),
                w,
                cx,
            );
            cx.notify();
        });
        let readiness = view.read(cx).voice_readiness();
        assert!(readiness.ready, "{:?}", readiness.blockers);
        assert_eq!(
            readiness.resolved_model,
            "vllm-omni:fishaudio/realtime1-mini-thinker"
        );
        w.render_frame(cx);
        w.click("voice-start", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Controlled(Command::Voice(
                crate::domains::voice::types::VoiceAction::Start(config)
            ), _)) if config.voice_model == "vllm-omni:fishaudio/realtime1-mini-thinker"
                && config.persona == "Be concise."
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn voice_transcript_accumulates_speech_tools_and_diagnostics(cx: &mut TestAppContext) {
    use crate::domains::voice::types::{LiveSessionConfig, VoiceEvent, VoicePhase};
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Voice;
            v.panel = voice_panel_fixture(true);
            v.models = vec![compatible_voice_model_fixture()];
            v.voice_live = true;
            v.voice.on_start(&LiveSessionConfig {
                voice_model: "vllm-omni:fishaudio/realtime1-mini-thinker".into(),
                persona: "Be concise.".into(),
                max_duration_ms: 600_000,
            });
            v.receive(
                Event::Voice(VoiceEvent::SessionInfo {
                    engine: "vllm-omni".into(),
                    wire_protocol: "openai-realtime-duplex".into(),
                    native_tools: true,
                }),
                w,
                cx,
            );
            v.receive(Event::Voice(VoiceEvent::Phase(VoicePhase::Live)), w, cx);
            assert_eq!(v.voice.engine, "vllm-omni");
            assert!(v.voice.native_tools);
            v.voice.show_config = true;
            cx.notify();
        });
        w.render_frame(cx);
        // Setup is visible only through the Setup toggle while live, and setup
        // controls are locked while a session runs.
        assert!(w.try_find("voice-config-toggle").is_some());
        assert!(w.try_find("voice-mute").is_some());
        assert!(w.try_find("voice-playback-mute").is_some());
        assert!(w.try_find("voice-stop").is_some());
        view.update(cx, |v, cx| {
            v.receive(Event::Voice(VoiceEvent::UserPartial("hel".into())), w, cx);
            assert_eq!(v.voice.partial_transcript, "hel");
            v.receive(
                Event::Voice(VoiceEvent::UserTranscript("hello".into())),
                w,
                cx,
            );
            assert!(v.voice.partial_transcript.is_empty());
            v.receive(Event::VoiceText("Hi there".into()), w, cx);
            v.receive(
                Event::Voice(VoiceEvent::AssistantDone("Hi there!".into())),
                w,
                cx,
            );
            v.receive(
                Event::Voice(VoiceEvent::ToolCall {
                    call_id: "call_1".into(),
                    name: "calculator".into(),
                    arguments: "{\"expression\":\"2+2\"}".into(),
                }),
                w,
                cx,
            );
            assert_eq!(v.voice.tool_activity.len(), 1);
            assert!(v.voice.tool_activity[0].output.is_none());
            v.receive(
                Event::Voice(VoiceEvent::ToolResult {
                    call_id: "call_1".into(),
                    name: "calculator".into(),
                    output: "4".into(),
                    ok: true,
                }),
                w,
                cx,
            );
            assert_eq!(v.voice.tool_activity[0].output.as_deref(), Some("4"));
            assert_eq!(v.voice.tool_activity[0].ok, Some(true));
            v.receive(Event::Voice(VoiceEvent::TranscriptWait(420.0)), w, cx);
            v.receive(Event::Voice(VoiceEvent::TranscriptWait(520.0)), w, cx);
            v.receive(Event::Voice(VoiceEvent::InterruptLatency(120.0)), w, cx);
            v.receive(
                Event::Voice(VoiceEvent::Capture {
                    vad_samples: 25,
                    vad_window_p95_ms: 4.0,
                    vad_queue_lag_p95_ms: 12.0,
                    capture_vad: "silero-v5",
                    processed_windows: 25,
                    last_inference_ms: 2.0,
                    average_inference_ms: 2.5,
                    current_queue_lag_ms: 10.0,
                }),
                w,
                cx,
            );
            assert_eq!(v.voice.entries.len(), 3);
            assert_eq!(
                v.voice
                    .entries
                    .iter()
                    .map(|entry| entry.kind)
                    .collect::<Vec<_>>(),
                vec![
                    crate::domains::voice::VoiceEntryKind::User,
                    crate::domains::voice::VoiceEntryKind::Assistant,
                    crate::domains::voice::VoiceEntryKind::Tool,
                ]
            );
            let copy = v.voice.transcript_plain();
            assert!(copy.contains("hello"));
            assert!(copy.contains("Hi there!"));
            assert!(copy.contains("Tool calculator"));
            assert!(copy.contains("Result: 4"));
            assert_eq!(v.voice.metrics.transcript_last(), Some(520.0));
            assert_eq!(v.voice.metrics.transcript_avg(), Some(470.0));
            assert!(v.voice.metrics.vad_rtf().unwrap() > 0.0);
            assert!(v.voice.metrics.has_any());
            cx.notify();
        });
        w.render_frame(cx);
        // Setup choices expose a disabled state while the session is live.
        assert_eq!(w.find(("voice-model", 0usize)).disabled(), Some(true));
        assert_eq!(w.find(("voice-rt", 0usize)).disabled(), Some(true));
    })
    .await;
}

#[gpui_kit::test]
async fn voice_errors_stay_inline_and_can_be_retried_or_dismissed(cx: &mut TestAppContext) {
    use crate::domains::voice::types::LiveSessionConfig;
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Voice;
            v.panel = voice_panel_fixture(true);
            v.models = vec![compatible_voice_model_fixture()];
            v.voice_live = true;
            v.voice.on_start(&LiveSessionConfig {
                voice_model: "vllm-omni:fishaudio/realtime1-mini-thinker".into(),
                persona: String::new(),
                max_duration_ms: 600_000,
            });
            let generation = v.connection_generation;
            v.receive(
                Event::OperationFinished(
                    generation,
                    1,
                    crate::session::JobKind::Voice,
                    "voice".into(),
                    Err(anyhow::anyhow!("No microphone available")),
                ),
                w,
                cx,
            );
            assert!(!v.voice_live);
            assert!(v.status.is_empty());
            let error = v.voice.error.as_ref().expect("persistent voice error");
            assert!(error.message.contains("No microphone"));
            assert!(error.details.contains("No microphone available"));
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("voice-error").is_some());
        assert!(w.try_find("voice-copy-error").is_some());
        w.click("voice-retry-error", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Controlled(
                Command::Voice(crate::domains::voice::types::VoiceAction::Start(_)),
                _
            ))
        ));
        view.update(cx, |v, cx| {
            v.voice_live = false;
            v.voice.on_done();
            v.voice.set_error("Stopped", "details");
            cx.notify();
        });
        w.render_frame(cx);
        w.click("voice-dismiss-error", cx);
        assert!(view.read(cx).voice.error.is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn dictation_records_continuously_and_shows_level_and_time_limit(cx: &mut TestAppContext) {
    use crate::domains::voice::types::VoiceEvent;
    use crate::session::TranscriptTarget;
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.start(Job::Work(Command::Dictate(TranscriptTarget::Chat)));
            assert!(v.dictating);
            cx.notify();
        });
        let Ok(Job::Controlled(Command::Dictate(TranscriptTarget::Chat), mut controls)) =
            requests.try_recv()
        else {
            panic!("expected controlled dictation job");
        };
        view.update(cx, |v, cx| {
            v.receive(
                Event::Voice(VoiceEvent::DictationLevel {
                    input: 0.08,
                    elapsed_ms: 7_000,
                    limit_ms: 60_000,
                    speaking: true,
                }),
                w,
                cx,
            );
            assert_eq!(v.dictation_level, 0.08);
            assert_eq!(v.dictation_elapsed_ms, 7_000);
            assert!(v.dictation_speaking);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("dictation-banner").is_some());
        assert!(w.try_find("discard-audio").is_some());
        assert!(w.try_find("send-audio").is_some());
        w.click("send-audio", cx);
        assert!(matches!(controls.try_recv(), Ok(Job::UseRecording)));
        assert!(view.read(cx).dictation_finish_requested);
        assert!(view.read(cx).dictating);

        view.update(cx, |v, cx| {
            v.receive(Event::Voice(VoiceEvent::DictationLimit), w, cx);
            assert!(v.dictation_at_limit);
            v.dictation_finish_requested = false;
            let generation = v.connection_generation;
            v.receive(
                Event::OperationFinished(
                    generation,
                    2,
                    crate::session::JobKind::Dictate,
                    "dictate".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert!(!v.dictating);
            assert!(!v.dictation_at_limit);
        });
    })
    .await;
}

#[gpui_kit::test]
async fn dictation_and_wav_errors_are_actionable_in_the_banner(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, _cx| {
            v.page = Page::Chat;
            v.start(Job::Work(Command::Dictate(
                crate::session::TranscriptTarget::Chat,
            )));
        });
        let _ = requests.try_recv();
        view.update(cx, |v, cx| {
            let generation = v.connection_generation;
            v.receive(
                Event::OperationFinished(
                    generation,
                    3,
                    crate::session::JobKind::Dictate,
                    "dictate".into(),
                    Err(anyhow::anyhow!(
                        "Failed to build input stream: Permission denied"
                    )),
                ),
                w,
                cx,
            );
            assert!(v.status.contains("Microphone access is blocked"));
            assert!(!v.dictating);
            v.page = Page::Chat;
            v.chat = "chat".into();
            let file = std::path::PathBuf::from("/tmp/not-a-wav.wav");
            v.options.files.push(file.clone());
            v.start(Job::Work(Command::Transcribe(file)));
            let generation = v.connection_generation;
            v.receive(
                Event::OperationFinished(
                    generation,
                    4,
                    crate::session::JobKind::Dictate,
                    "dictate".into(),
                    Err(anyhow::anyhow!("That attachment is not a WAV recording.")),
                ),
                w,
                cx,
            );
            assert!(v.status.contains("WAV"));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn voice_setup_filters_models_and_saves_host_transcription_choice(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Voice;
            v.panel = voice_panel_fixture(true);
            v.models = vec![
                compatible_voice_model_fixture(),
                json!({"id": "vllm-omni:legacy/not-tools", "engine": "vllm-omni", "operations": ["realtime-voice"], "capabilities": {"tools": false, "input_modalities": ["audio"], "output_modalities": ["audio"]}}),
                json!({"id": "whisper:ggml-base.bin", "engine": "whisper.cpp", "operations": ["transcription"], "capabilities": {"tools": false}}),
            ];
            cx.notify();
        });
        let readiness = view.read(cx).voice_readiness();
        assert!(readiness.ready);
        w.render_frame(cx);
        assert!(w.try_find(("voice-model", 0usize)).is_some());
        assert!(w.try_find(("voice-model", 1usize)).is_none());
        w.click(("voice-whisper-model", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Voice(
                crate::domains::voice::types::VoiceAction::SetHostVoiceSetting { key, value }
            ))) if key == "whisper_model" && value == json!("whisper:ggml-base.bin")
        ));
        // Local dictation engine selection stays on this computer.
        w.click(("voice-asr", 0usize), cx);
        assert_eq!(
            view.read(cx).voice_config.asr_preference,
            crate::domains::voice::config::AsrPreference::Auto
        );
    })
    .await;
}

#[gpui_kit::test]
async fn chat_stream_errors_can_be_copied_and_dismissed(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        for log in [
            "upstream stream ended unexpectedly".to_owned(),
            format!(
                "llama-server crashed\n{}\n<end> & details",
                "stderr line\n".repeat(100)
            ),
        ] {
            view.update(cx, |v, cx| {
                v.receive(
                    Event::StreamFinished(String::new(), Err(anyhow::anyhow!(log.clone()))),
                    w,
                    cx,
                );
            });
            w.render_frame(cx);
            w.click("copy-chat-status", cx);
            let copied = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap();
            assert!(copied.contains(&log));
            w.click("dismiss-status", cx);
            assert!(w.try_find("chat-status-details").is_none());
        }
    })
    .await;
}

#[gpui_kit::test]
async fn chat_model_settings_target_the_row_without_loading_the_model(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.models = vec![json!({"id": "test.gguf", "engine": "llama.cpp"})];
            v.model_picker_profiles = json!({"test.gguf": {
                "kind": "text", "gpu_layers": 4, "mlock": false, "threads": null, "loras": []
            }});
            v.show_picker(Picker::Models, w, cx);
        });
        w.render_frame(cx);
        w.click(("model-settings", 0usize), cx);
        let state = view.read(cx);
        assert!(state.picker == Some(Picker::Inference));
        assert_eq!(state.inference.as_ref().unwrap().model, "test.gguf");
        assert!(requests.try_recv().is_err());
        w.press("escape", cx);
        assert!(view.read(cx).picker == Some(Picker::Models));
    })
    .await;
}

#[gpui_kit::test]
async fn residency_poll_only_replaces_an_implicit_chat_model(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, _, cx| {
        view.update(cx, |v, _| {
            v.page = Page::Chat;
            v.models = vec![json!({"id":"running.gguf","engine":"llama.cpp"})];
            for explicit in [false, true] {
                v.model = "preferred.gguf".into();
                v.model_is_explicit = explicit;
                assert!(v.apply_residency(
                    v.connection_generation,
                    v.residency_request,
                    json!({"model_id":"running.gguf"}),
                    json!(null),
                ));
                assert_eq!(
                    v.model,
                    if explicit {
                        "preferred.gguf"
                    } else {
                        "running.gguf"
                    }
                );
                assert_eq!(v.picker_model(), if explicit { "" } else { "running.gguf" });
            }
        });
    })
    .await;
}

#[gpui_kit::test]
async fn externally_unloaded_extension_can_be_prepared_again(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let model = "ext:publisher.engine/model";
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.model = model.into();
            v.model_is_explicit = true;
            v.residency = json!({"model_id": model, "backend": "extension"});
            assert!(v.apply_residency(
                v.connection_generation,
                v.residency_request,
                json!({"model_id": null}),
                json!(null)
            ));
            assert_eq!(v.picker_model(), "");
            v.show_picker(Picker::Models, w, cx);
            v.execute(&Entry::Model(model.into()), w, cx);
        });
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == model));
    })
    .await;
}

#[gpui_kit::test]
async fn prepared_remote_model_survives_a_local_residency_poll(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.model = "remote-model".into();
            v.receive(
                Event::ModelResidency(json!({"model_id": "remote-model", "backend": "remote"})),
                w,
                cx,
            );
            assert!(v.apply_residency(
                v.connection_generation,
                v.residency_request,
                json!({"model_id": null}),
                json!(null),
            ));
            assert_eq!(v.picker_model(), "remote-model");
            v.receive(Event::ModelResidency(json!({"model_id": null})), w, cx);
            assert_eq!(v.picker_model(), "");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn chat_shows_the_send_destination_before_loading_and_explicit_refresh_rescans(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.model = "remote:work/demo".into();
            v.models = vec![json!({"id":v.model, "engine":"remote"})];
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(w.find("picker").label(), Some("Remote · work/demo"));
        view.update(cx, |v, cx| {
            assert_eq!(v.loaded_picker_model(), "");
            v.execute(&Entry::Refresh, w, cx);
            assert!(matches!(
                requests.try_recv(),
                Ok(Job::RescanModels {
                    reload_panel: false
                })
            ));
            v.page = Page::Models;
            v.execute(&Entry::Refresh, w, cx);
            assert!(matches!(
                requests.try_recv(),
                Ok(Job::RescanModels { reload_panel: true })
            ));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn model_picker_shows_quant_and_loads_the_original_id(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let id = "gguf:bartowski/Inkling-2-Mini-GGUF/Inkling-2-Mini-Q4_K_M.gguf";
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.models = vec![json!({"id":id, "engine":"llama.cpp"})];
            v.show_picker(Picker::Models, w, cx);
        });
        w.render_frame(cx);
        let entry = w.find(("entry", 0usize));
        assert!(
            entry
                .label()
                .unwrap()
                .starts_with("Inkling 2 Mini · Q4_K_M")
        );
        w.click(("entry", 0usize), cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::Load(actual))) if actual == id)
        );
        view.update(cx, |v, cx| finish_model_load(v, id, w, cx));
        w.render_frame(cx);
        assert_eq!(w.find("picker").label(), Some("Inkling 2 Mini · Q4_K_M"));
    })
    .await;
}

#[gpui_kit::test]
async fn chat_model_picker_follows_preparation_and_residency(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.model = "preferred".into();
            v.models = vec![json!({"id": "test.gguf", "engine": "llama.cpp"})];
            assert_eq!(v.picker_model(), "");
            v.show_picker(Picker::Models, w, cx);
        });
        w.click(("entry", 0usize), cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == "test.gguf")
        );
        view.update(cx, |v, cx| {
            assert_eq!(v.picker_model(), "test.gguf");
            v.start(Job::Regenerate {
                chat: "chat".into(),
                model: "preferred".into(),
                history: Vec::new(),
                options: v.chat_turn_options(),
            });
            assert!(requests.try_recv().is_err());
            let generation = v.connection_generation;
            v.receive(
                Event::OperationFinished(
                    generation,
                    1,
                    crate::session::JobKind::Model,
                    "work".into(),
                    Err(anyhow::anyhow!("Engine failed")),
                ),
                w,
                cx,
            );
            assert_eq!(v.picker_model(), "");
            assert_eq!(v.status, "Engine failed");

            v.show_picker(Picker::Models, w, cx);
        });
        w.render_frame(cx);
        w.click(("entry", 0usize), cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == "test.gguf")
        );
        view.update(cx, |v, cx| {
            finish_model_load(v, "test.gguf", w, cx);
            assert_eq!(v.picker_model(), "test.gguf");
            assert!(v.page == Page::Chat);
            v.show_picker(Picker::Models, w, cx);
        });
        w.render_frame(cx);
        w.click(("picker-unload", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Unload))
        ));
        view.update(cx, |v, cx| {
            v.receive(Event::ModelResidency(json!({"model_id": null})), w, cx);
            assert_eq!(v.picker_model(), "");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn chat_slash_command_does_not_interrupt_a_stream(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.model = "model".into();
            v.chat = "chat".into();
            v.streaming = true;
            v.streaming_chat = v.chat.clone();
            v.streaming_revision = v.chat_revision;
            v.receive(Event::Ready, w, cx);
            v.draft.read(cx).focus_handle(cx).focus(w, cx);
        });
        w.input("/model", cx);
        w.render_frame(cx);
        assert!(w.try_find("interrupt-chat").is_none());
        w.press("enter", cx);
        assert!(view.read(cx).picker == Some(Picker::Models));
        assert!(view.read(cx).streaming);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn leaving_the_computer_split_does_not_reenter_native_fullscreen(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, _| {
            w.toggle_fullscreen();
            assert!(w.is_fullscreen());
            v.computer.fullscreen = Some(("browser".into(), true));
            w.toggle_fullscreen();
            assert!(!w.is_fullscreen());
            v.exit_computer_fullscreen(w);
            assert!(!w.is_fullscreen());
            assert!(v.computer.fullscreen.is_none());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn agent_model_settings_open_the_session_model_profile(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({"session":{"model":"agent-model"},"runs":[{"status":"running"}]});
            v.model = "chat-model".into();
            cx.notify();
        });
        w.click("agent-model-settings", cx);
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.panel["runs"] = json!([]);
            cx.notify();
        });
        w.click("agent-model-settings", cx);
        assert!(requests.try_recv().is_err());
        assert!(view.read(cx).picker == Some(Picker::Inference));
        assert_eq!(
            view.read(cx).inference.as_ref().unwrap().model,
            "agent-model"
        );
    })
    .await;
}

#[gpui_kit::test]
async fn enter_continues_idle_agent_once(cx: &mut TestAppContext) {
    let mut requests = in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.input("continue", cx);
        w.press("enter", cx);
    })
    .await;
    assert!(
        matches!(requests.try_recv(), Ok(Job::Work(Command::Run(id,p,_))) if id=="session" && p=="continue")
    );
    assert!(requests.try_recv().is_err());
}

#[gpui_kit::test]
async fn agent_starters_fill_the_draft_without_running(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            cx.notify()
        });
        w.click(("agent-suggestion", 1usize), cx);
        let draft = view.read(cx).fields.agent.read(cx);
        assert!(!draft.value().trim().is_empty());
        assert!(draft.focus_handle(cx).is_focused(w));
        assert!(requests.try_recv().is_err());
        w.click(("agent-suggestion", 2usize), cx);
        assert_eq!(view.read(cx).fields.agent_settings.worktree, Some(false));
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn agent_stream_events_update_live_text_tools_and_approvals(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _requests, _w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({
                "runs": [{"id": "run", "status": "running"}],
                "approvals": {},
                "tool_executions": [],
                "data": []
            });
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"model-loading","message":"Loading model"}),
                cx,
            );
            assert_eq!(v.agent_progress.as_deref(), Some("Loading model"));
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"text-delta","sequence":1,"channel":"reasoning","delta":"think"}),
                cx,
            );
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"text-delta","sequence":2,"channel":"text","delta":"Hello"}),
                cx,
            );
            assert!(v.agent_progress.is_none());
            assert_eq!(v.agent_live_blocks.len(), 2);
            assert_eq!(v.agent_live_reasoning, "think");
            assert_eq!(v.agent_live_text, "Hello");
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"tool-started","sequence":3,"toolCallId":"c1","tool":"read","args":{"path":"a"},"environment":"sandbox"}),
                cx,
            );
            assert_eq!(v.panel["tool_executions"][0]["status"], "running");
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"tool-completed","sequence":4,"toolCallId":"c1","tool":"read","output":"contents","durationMs":12}),
                cx,
            );
            assert_eq!(v.panel["tool_executions"][0]["status"], "completed");
            assert_eq!(v.panel["tool_executions"][0]["output_preview"], "contents");
            v.apply_agent_event(
                "session",
                "run",
                json!({
                    "type":"approval-required",
                    "sequence":5,
                    "toolCallId":"c2",
                    "approval":{"id":"ap","summary":"Run command","execution_location":{"kind":"daemon"}}
                }),
                cx,
            );
            assert_eq!(v.panel["approvals"]["ap"]["summary"], "Run command");
            assert_eq!(v.panel["runs"][0]["status"], "awaiting-approval");
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"approval-resolved","sequence":6,"approvalId":"ap"}),
                cx,
            );
            assert!(v.panel["approvals"].get("ap").is_none());
            assert_eq!(v.panel["runs"][0]["status"], "running");
        });
    })
    .await;
}

fn browser_task(id: &str, goal: &str) -> serde_json::Value {
    json!({
        "session": {"id":id,"title":"Test","target":"browser","model_id":"vision",
                    "permission_mode":"ask","status":"active"},
        "steps": [{"role":"user","content":goal}],
        "memories": [], "pending": null, "proposal": null,
        "setup": {"browser":{"available":true}}
    })
}

#[gpui_kit::test]
async fn computer_history_and_manual_suggestions_do_not_start_automatic_work(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        let page = Page::Steps("saved".into());
        let goal = "Open the page";
        let mut history = browser_task("saved", goal);
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            v.fields
                .browser
                .update(cx, |s, cx| s.set_value(goal, w, cx));
            v.loading_page = Some(page.clone());
            v.receive(
                Event::Panel(page.clone(), history.clone(), String::new()),
                w,
                cx,
            );
            assert!(v.page == page);
            assert_eq!(v.fields.browser.read(cx).value(), goal);
            assert!(!v.computer.auto_armed);
            assert!(v.computer.auto_session.is_none());
            history["proposal"] = json!({"type":"visit_url","url":"https://example.com"});
            v.receive(
                Event::Panel(page.clone(), history.clone(), String::new()),
                w,
                cx,
            );
            v.receive(
                Event::OperationFinished(
                    v.connection_generation,
                    1,
                    crate::session::JobKind::Desktop,
                    "browser".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert!(v.computer.auto_session.is_none());
        });
        w.render_frame(cx);
        assert!(w.try_find("submit").is_some());
        w.click("steps-computer-auto", cx);
        assert!(!view.read(cx).computer.auto_loop);
        w.click("steps-computer-auto", cx);
        assert!(view.read(cx).computer.auto_loop);
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.navigate(Page::Chat);
            v.receive(Event::Panel(page.clone(), history, String::new()), w, cx);
            assert!(v.page == Page::Chat);
            assert!(v.computer.auto_session.is_none());
        });
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn computer_task_acknowledgements_respect_navigation_manual_mode_and_edited_drafts(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        let goal = "Open the page";
        let submit = || Job::Work(Command::BrowserTask("saved".into(), goal.into()));
        let ack = |content| Event::ComputerTaskPanel {
            id: "saved".into(),
            goal: goal.into(),
            created: false,
            data: browser_task("saved", content),
        };
        view.update(cx, |v, cx| {
            v.page = Page::Steps("saved".into());
            v.panel = browser_task("saved", "Earlier task");
            v.fields
                .browser
                .update(cx, |s, cx| s.set_value("New draft", w, cx));
            for scenario in ["left", "manual", "changed"] {
                v.computer.auto_loop = scenario != "manual";
                v.start(submit());
                v.start(submit());
                assert!(matches!(
                    requests.try_recv(),
                    Ok(Job::Work(Command::BrowserTask(..)))
                ));
                assert!(requests.try_recv().is_err());
                if scenario == "left" {
                    v.navigate(Page::Chat);
                    v.page = Page::Steps("saved".into());
                }
                v.computer.auto_loop = true;
                v.receive(
                    ack(if scenario == "changed" {
                        "Other device"
                    } else {
                        goal
                    }),
                    w,
                    cx,
                );
                v.receive(
                    Event::OperationFinished(
                        v.connection_generation,
                        1,
                        crate::session::JobKind::Desktop,
                        "computer-task".into(),
                        Ok(()),
                    ),
                    w,
                    cx,
                );
                if scenario == "left" {
                    assert_eq!(v.panel["steps"][0]["content"], "Earlier task");
                }
                assert_eq!(v.fields.browser.read(cx).value(), "New draft");
                assert!(!v.computer.auto_armed);
                assert!(v.computer.auto_session.is_none());
                assert!(requests.try_recv().is_err());
            }
        });
    })
    .await;
}

#[gpui_kit::test]
async fn computer_auto_advances_browser_steps_and_pauses_for_approval(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            let goal = "Open the page";
            v.fields.browser.update(cx, |s, cx| s.set_value(goal, w, cx));
            v.start(Job::Work(Command::StartBrowser(goal.into(), "vision".into(), Default::default())));
            assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::StartBrowser(..)))));
            v.receive(Event::ComputerTaskPanel {
                id: "browser".into(), goal: goal.into(), created: true, data: browser_task("browser", goal),
            }, w, cx);
            assert!(v.page == Page::Steps("browser".into()));
            assert_eq!(v.fields.browser.read(cx).value(), "");
            assert!(requests.try_recv().is_err());
            v.receive(Event::OperationFinished(
                v.connection_generation, 0, crate::session::JobKind::Desktop,
                "computer-task".into(), Ok(()),
            ), w, cx);
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Suggest(id, _))) if id == "browser"
        ));

        view.update(cx, |v, cx| {
            v.panel["proposal"] = json!({"type":"visit_url","url":"https://example.com"});
            v.computer.auto_armed = true;
            v.advance_computer_auto(cx);
        });
        assert!(requests.try_recv().is_err());

        view.update(cx, |v, cx| {
            v.receive(
                Event::OperationFinished(
                    v.connection_generation,
                    1,
                    crate::session::JobKind::Desktop,
                    "browser".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Submit(id, _))) if id == "browser"
        ));

        view.update(cx, |v, cx| {
            v.panel["proposal"] = json!(null);
            v.panel["pending"] = json!({"approval_id":"a"});
            v.computer.auto_armed = true;
            v.receive(
                Event::OperationFinished(
                    v.connection_generation,
                    2,
                    crate::session::JobKind::Desktop,
                    "browser".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
        });
        assert!(requests.try_recv().is_err());

        view.update(cx, |v, cx| {
            v.busy = false;
            v.panel["pending"] = json!(null);
            v.panel["steps"] = json!([
                {"role":"user","content":"Open the page"},
                {"role":"assistant","action":{"type":"terminate","response":"done"},"result":{"status":"ok"}}
            ]);
            v.computer.auto_session = Some("browser".into());
            v.computer.auto_armed = true;
            v.advance_computer_auto(cx);
            assert!(v.computer.auto_session.is_none());
        });
        assert!(requests.try_recv().is_err());
    })
    .await;
}

fn start_chat_turn(
    view: &Entity<Desktop>,
    requests: &mut UnboundedReceiver<Job>,
    w: &mut Window,
    cx: &mut App,
    chat: &str,
    prompt: &str,
) -> uuid::Uuid {
    let expected_prompt = prompt.to_owned();
    view.update(cx, |v, cx| {
        v.page = Page::Chat;
        v.model = "model".into();
        if v.chat != chat {
            v.receive(Event::Thread(chat.into(), vec![]), w, cx);
        }
        v.draft
            .update(cx, |draft, cx| draft.set_value(prompt, w, cx));
        v.send(w, cx);
    });
    match requests.try_recv() {
        Ok(Job::Turn(id, job)) if matches!(&*job, Job::Send { prompt, .. } if prompt == &expected_prompt) => {
            id
        }
        _ => panic!("expected chat turn"),
    }
}

#[gpui_kit::test]
async fn chat_turns_queue_and_drain_without_losing_correlation(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let first_id = start_chat_turn(view, requests, w, cx, "chat-queue", "First");
        view.update(cx, |v, cx| {
            v.draft
                .update(cx, |draft, cx| draft.set_value("Second", w, cx));
            v.send(w, cx);
            assert!(requests.try_recv().is_err());
            let key = v.chat_coordinator_key();
            let snapshot = v.coordinators[&key].snapshot();
            assert_eq!(snapshot.queue.len(), 1);
            assert_eq!(snapshot.queue[0].text, "Second");
            let active = snapshot.active_correlation_id.unwrap();
            assert_eq!(active, first_id.to_string());
            assert!(v.streaming);
        });
        view.update(cx, |v, cx| {
            v.receive(
                Event::Turn(
                    0,
                    first_id,
                    Box::new(Event::StreamFinished("chat-queue".into(), Ok(()))),
                ),
                w,
                cx,
            );
        });
        let Ok(Job::Turn(second_id, second_job)) = requests.try_recv() else {
            panic!("queued turn did not start");
        };
        assert_ne!(second_id, first_id);
        assert!(matches!(&*second_job, Job::Send { prompt, .. } if prompt == "Second"));
        view.update(cx, |v, cx| {
            assert!(v.streaming);
            assert_eq!(v.turn_id, Some(second_id));
            v.receive(
                Event::Turn(0, first_id, Box::new(Event::Delta("stale".into()))),
                w,
                cx,
            );
            assert!(v.reply.is_empty());
            v.receive(
                Event::Turn(0, second_id, Box::new(Event::Delta("fresh".into()))),
                w,
                cx,
            );
            assert_eq!(v.reply, "fresh");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn active_chat_turn_does_not_block_generate_agent_downloads_or_models(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        let _chat_id = start_chat_turn(view, requests, w, cx, "chat-concurrent", "Question");
        view.update(cx, |v, _cx| {
            assert!(v.streaming);
            assert!(!v.busy);
            v.start(Job::Work(Command::Generate(
                "image".into(),
                "model".into(),
                json!({"prompt": "forest"}),
                Default::default(),
            )));
            assert!(!v.busy);
            assert!(v.foreground_controls.is_some());
            assert!(v.streaming);
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Controlled(Command::Generate(..), _))
        ));
        view.update(cx, |v, _| {
            v.start(Job::Work(Command::Run(
                "session".into(),
                "agent work".into(),
                vec![],
            )));
            v.start(Job::Work(Command::Download(
                "model".into(),
                "download-1".into(),
            )));
            v.start(Job::Work(Command::Visit(Page::Models)));
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Run(session, prompt, _))) if session == "session" && prompt == "agent work"
        ));
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Download(_, id))) if id == "download-1"
        ));
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Models)))
        ));
        view.update(cx, |v, cx| {
            assert_eq!(v.download_in_flight, 1);
            assert!(v.streaming && !v.busy);
            v.receive(
                Event::OperationFinished(
                    0,
                    1,
                    crate::session::JobKind::Generate,
                    "generate:image".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert!(v.streaming, "generate completion keeps the chat turn alive");
            assert!(v.foreground_controls.is_none());
            v.receive(
                Event::OperationFinished(
                    0,
                    2,
                    crate::session::JobKind::Download,
                    "download:model:download-1".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert_eq!(v.download_in_flight, 0);
            assert!(v.streaming);
        });
    })
    .await;
}

#[gpui_kit::test]
async fn operation_completion_and_scoped_events_update_only_their_target(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _requests, w, cx| {
        view.update(cx, |v, cx| {
            v.connection_generation = 2;
            v.busy = true;
            v.streaming = true;
            v.turn_id = Some(uuid::Uuid::new_v4());
            v.receive(
                Event::OperationFinished(
                    2,
                    1,
                    crate::session::JobKind::Generate,
                    "generate:image".into(),
                    Err(anyhow::anyhow!("generation failed")),
                ),
                w,
                cx,
            );
            assert!(
                v.busy,
                "a non-exclusive operation cannot clear exclusive busy"
            );
            assert!(
                v.streaming,
                "a non-exclusive operation cannot end a chat turn"
            );
            assert_eq!(v.status, "generation failed");
            v.receive(
                Event::OperationFinished(
                    2,
                    2,
                    crate::session::JobKind::Exclusive,
                    "configure".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert!(!v.busy);
            assert!(v.streaming);
            v.status.clear();
            v.receive(
                Event::Scoped(1, 5, Box::new(Event::Status("stale host event".into()))),
                w,
                cx,
            );
            assert!(v.status.is_empty());
            v.receive(
                Event::Scoped(2, 6, Box::new(Event::Status("current host event".into()))),
                w,
                cx,
            );
            assert_eq!(v.status, "current host event");
            v.busy = true;
            v.receive(
                Event::OperationFinished(
                    1,
                    9,
                    crate::session::JobKind::Exclusive,
                    "configure".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert!(
                v.busy,
                "stale-host completion cannot clear current busy state"
            );
        });
    })
    .await;
}

#[gpui_kit::test]
async fn agent_run_coordination_tracks_task_and_approval_alongside_chat(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let chat_turn = start_chat_turn(view, requests, w, cx, "chat-agent", "Chat question");
        view.update(cx, |v, cx| {
            v.receive(
                Event::AgentSent(
                    "task-session".into(),
                    "agent task".into(),
                    json!({"id": "run-1", "sessionId": "task-session"}),
                ),
                w,
                cx,
            );
            let agent_key = Desktop::agent_coordinator_key("task-session");
            let agent = v.coordinators[&agent_key].snapshot();
            assert_eq!(agent.task.as_ref().unwrap().status.as_str(), "running");
            assert!(agent.active_correlation_id.is_some());
            let chat_key = v.chat_coordinator_key();
            assert_eq!(
                v.coordinators[&chat_key]
                    .snapshot()
                    .active_correlation_id,
                Some(chat_turn.to_string())
            );
            // Agent events mutate the agent coordinator only; the chat turn
            // remains active and untouched.
            v.receive(
                Event::AgentEvent(
                    0,
                    "task-session".into(),
                    "run-1".into(),
                    json!({"type":"run-started","sequence":1}),
                ),
                w,
                cx,
            );
            v.receive(
                Event::AgentEvent(
                    0,
                    "task-session".into(),
                    "run-1".into(),
                    json!({"type":"tool-completed","sequence":2,"toolCallId":"c1","tool":"shell","output":"1 test failed"}),
                ),
                w,
                cx,
            );
            let agent = v.coordinators[&agent_key].snapshot();
            assert_eq!(agent.task.as_ref().unwrap().confirmed_results, vec!["1 test failed"]);
            v.receive(
                Event::AgentEvent(
                    0,
                    "task-session".into(),
                    "run-1".into(),
                    json!({
                        "type":"approval-required",
                        "sequence":3,
                        "approval": {
                            "id":"ap-1",
                            "tool":"shell_run",
                            "summary":"Run rm -rf build",
                            "risk":"destructive",
                            "environment":"host",
                            "execution_location":{"kind":"daemon","daemon_instance_id":"d1","daemon_display_name":"Lab GPU","platform":"linux","arch":"x64"}
                        }
                    }),
                ),
                w,
                cx,
            );
            let agent = v.coordinators[&agent_key].snapshot();
            assert_eq!(agent.pending_approval.as_ref().unwrap().approval_id, "ap-1");
            assert_eq!(
                agent.pending_approval.as_ref().unwrap().execution_location.daemon_display_name,
                "Lab GPU"
            );
            v.receive(
                Event::AgentEvent(
                    0,
                    "task-session".into(),
                    "run-1".into(),
                    json!({"type":"approval-resolved","sequence":4,"approvalId":"ap-1"}),
                ),
                w,
                cx,
            );
            assert!(v.coordinators[&agent_key].snapshot().pending_approval.is_none());
            v.receive(
                Event::AgentEvent(
                    0,
                    "task-session".into(),
                    "run-1".into(),
                    json!({"type":"run-completed","sequence":5,"summary":{"text":"All done."}}),
                ),
                w,
                cx,
            );
            let agent = v.coordinators[&agent_key].snapshot();
            assert_eq!(agent.task.as_ref().unwrap().status.as_str(), "completed");
            assert!(agent.active_correlation_id.is_none());
            assert_eq!(
                v.coordinators[&chat_key]
                    .snapshot()
                    .active_correlation_id,
                Some(chat_turn.to_string())
            );
        });
    })
    .await;
}

#[gpui_kit::test]
async fn settings_dirty_draft_survives_host_refresh_with_conflict_banner(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        open_settings(
            view,
            Section::Web,
            json!({"web_search_provider":"duckduckgo","web_safesearch":"off","key_saved":false}),
            w,
            cx,
        );
        w.click(("web_safesearch", 0usize), cx);
        open_settings(
            view,
            Section::Web,
            json!({"web_search_provider":"brave","web_safesearch":"moderate","key_saved":true}),
            w,
            cx,
        );
        let v = view.read(cx);
        assert_eq!(v.settings.draft["web_safesearch"], "strict");
        assert!(v.settings.conflict.is_some());
        w.click("save-settings", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Configure(Change::Settings(Section::Web, _, patch))))
                if patch == json!({"web_safesearch":"strict"})
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn settings_pending_guard_offers_save_before_leaving(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        open_settings(view, Section::Web, json!({"web_safesearch":"off"}), w, cx);
        w.click(("web_safesearch", 1usize), cx);
        view.update(cx, |v, cx| {
            v.execute(&Entry::Visit(Page::Chat), w, cx);
        });
        w.render_frame(cx);
        assert!(w.try_find("keep-settings").is_some());
        let save = w.find("save-leave-settings").bounds();
        assert!(save.top() > w.viewport_size().height * 0.3);
        assert!(save.bottom() < w.viewport_size().height * 0.75);
        assert!(w.try_find("discard-settings").is_some());
        w.click("save-leave-settings", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Configure(Change::Settings(Section::Web, _, patch))))
                if patch == json!({"web_safesearch":"moderate"})
        ));
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(
                    Page::Preferences(Section::Web),
                    json!({"web_safesearch":"moderate"}),
                    "Saved".into(),
                ),
                w,
                cx,
            );
            v.receive(Event::Finished(Ok(())), w, cx);
        });
        assert!(view.read(cx).page == Page::Chat);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn openai_server_inline_port_and_key_name_validation(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        open_settings(
            view,
            Section::Server,
            json!({"server_port":7614,"enabled":true,"localhost_only":true,"require_api_key":true,
                "access":{"openai_server":{}},"clients":[{"id":"k","name":"Key","scopes":["inference"],"revoked_at":null}]}),
            w,
            cx,
        );
        view.update(cx, |v, cx| {
            v.settings.inputs["server_port"]
                .update(cx, |state, cx| state.set_value("70000", w, cx));
        });
        w.render_frame(cx);
        assert!(w.try_find("settings-error-server_port").is_some());
        w.click("save-server", cx);
        w.render_frame(cx);
        assert!(w.try_find("settings-confirm-confirm").is_none());

        let long_name = "k".repeat(81);
        view.update(cx, |v, cx| {
            v.settings.inputs["server_port"]
                .update(cx, |state, cx| state.set_value("7614", w, cx));
            v.settings.inputs["client_name"]
                .update(cx, |state, cx| state.set_value(long_name, w, cx));
        });
        w.render_frame(cx);
        assert!(w.try_find("settings-error-client_name").is_some());
        w.click("new-key", cx);
        assert!(requests.try_recv().is_err());

        view.update(cx, |v, cx| {
            v.settings.inputs["client_name"]
                .update(cx, |state, cx| state.set_value("Laptop", w, cx));
            let handle = v.settings.inputs["client_name"].read(cx).focus_handle(cx);
            handle.focus(w, cx);
        });
        w.render_frame(cx);
        w.press("enter", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::IssueKey(name))) if name == "Laptop"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn integrations_remote_defaults_and_mcp_collapse_and_modal(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        open_settings(view, Section::Remote, json!({"data":[]}), w, cx);
        w.click("new-server", cx);
        view.update(cx, |v, cx| {
            v.settings.inputs["label"]
                .update(cx, |state, cx| state.set_value("Workstation (vLLM)", w, cx));
            v.settings.inputs["base_url"].update(cx, |state, cx| {
                state.set_value("http://127.0.0.1:8080/v1", w, cx)
            });
        });
        w.render_frame(cx);
        w.click("save-settings", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Configure(Change::Integration(Section::Remote, None, body))))
                if body["id"] == "workstation-vllm"
                    && body["label"] == "Workstation (vLLM)"
                    && body["base_url"] == "http://127.0.0.1:8080/v1"
        ));

        let mcp = json!({"data":[{
            "id":"files","name":"Files","command":"npx","args":["-y","@scope/server"],
            "enabled":true,"tools":[{"name":"read","title":"Read file","description":"Read a file"}]
        }]});
        open_settings(view, Section::Mcp, mcp, w, cx);
        w.render_frame(cx);
        assert!(w.try_find(("mcp-tools-toggle", 0usize)).is_some());
        w.click(("mcp-tools-toggle", 0usize), cx);
        assert_eq!(
            view.read(cx).settings.server_tools_open.as_deref(),
            Some("files")
        );
        w.click(("remove-server", 0usize), cx);
        w.render_frame(cx);
        assert!(w.try_find("settings-confirm-cancel").is_some());
        w.click("settings-confirm-cancel", cx);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn restricted_access_hides_pairing_and_user_administration(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let session = json!({
            "access": {
                "can_manage": false,
                "can_administer_users": false,
                "role": "member",
                "allowed_scopes": ["inference"],
                "membership": {
                    "user_name": "Taylor",
                    "role": "member",
                    "is_member": true
                },
                "device": {"name": "Laptop", "kind": "device"},
                "principal": {"kind": "device", "name": "Laptop"},
                "data_scope": {"description": "Data shown belongs to Taylor."},
                "warnings": [{"code":"management_restricted","message":"This device cannot manage host settings."}]
            }
        });
        let data = json!({
            "access": {"listening":false},
            "session": session,
            "invites": [], "clients": [],
            "users": [{"id":"u1","name":"Taylor","role":"member","agent_allowed":false,"device_count":1}]
        });
        view.update(cx, |v, cx| {
            v.receive(Event::Panel(Page::Devices, data.clone(), String::new()), w, cx);
            v.receive(Event::Finished(Ok(())), w, cx);
        });
        w.render_frame(cx);
        assert!(w.try_find("create-invite").is_none());
        assert!(view.read(cx).access_json()["can_manage"] == false);

        view.update(cx, |v, cx| {
            v.execute(&Entry::Visit(Page::Users), w, cx);
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Users)))
        ));
        let users = json!({
            "daemon": {"display_name":"Studio","computer_name":"studio.local"},
            "session": session,
            "clients": [{"id":"c1","name":"Tablet","scopes":["inference"]}],
            "users": [{"id":"u1","name":"Taylor","role":"member","agent_allowed":false,"device_count":1}]
        });
        view.update(cx, |v, cx| {
            v.receive(Event::Panel(Page::Users, users, String::new()), w, cx);
            v.receive(Event::Finished(Ok(())), w, cx);
        });
        w.render_frame(cx);
        assert!(w.try_find("rename-host").is_none());
        assert!(w.try_find(("rename-user", 0usize)).is_none());
        assert!(!view.read(cx).can_administer_users());
    })
    .await;
}

#[gpui_kit::test]
async fn memory_metadata_filters_disable_recall_and_paginate(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let preferences =
            json!({"enabled":true,"recall_chars":2000,"recall_count":3,"dreaming":"ask"});
        let rows = json!([
            {"id":"m1","text":"Likes coffee","kind":"preference","source":"conversation",
             "tags":["drinks"],"pinned":true,"created_at":1700000000,"updated_at":1700000100},
            {"id":"m2","text":"Runs on Tuesdays","kind":"fact","source":"user",
             "tags":["fitness"],"pinned":false,"created_at":1700000200,"updated_at":1700000300}
        ]);
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(
                    Page::Memories,
                    json!({"preferences":preferences,"data":rows,"total":3,"has_more":true}),
                    String::new(),
                ),
                w,
                cx,
            );
            v.receive(Event::Finished(Ok(())), w, cx);
        });
        w.render_frame(cx);
        assert!(view.read(cx).memory_has_more);
        assert_eq!(view.read(cx).memory_total, Some(3));
        assert!(w.try_find("memory-load-more").is_some());
        w.scroll(
            "memory-load-more",
            gpui::ScrollDelta::Lines(gpui::point(0., -400.)),
            cx,
        );
        w.click("memory-load-more", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::MemoryQuery(params))) if params["offset"] == 2
        ));
        view.update(cx, |v, cx| {
            v.receive(
                Event::MemoryMatches(json!({
                    "data":[{"id":"m3","text":"Third memory","kind":"fact","source":"agent"}],
                    "append":true,"has_more":false,"total":3
                })),
                w,
                cx,
            );
        });
        assert_eq!(view.read(cx).panel["data"].as_array().unwrap().len(), 3);
        assert!(!view.read(cx).memory_has_more);

        // Turning memory off removes recall/dreaming controls but keeps the link to Automations.
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(
                    Page::Memories,
                    json!({"preferences":{"enabled":false,"recall_count":3},"data":[]}),
                    String::new(),
                ),
                w,
                cx,
            );
            v.receive(Event::Finished(Ok(())), w, cx);
        });
        w.render_frame(cx);
        assert!(w.try_find(("recall-count", 3usize)).is_none());
        assert!(w.try_find("memory-dreaming").is_some());
        assert!(!view.read(cx).options.memory);

        let params = view.update(cx, |v, cx| {
            v.fields
                .memory_search
                .update(cx, |s, cx| s.set_value("coffee", w, cx));
            v.fields
                .memory_kind
                .update(cx, |s, cx| s.set_value("preference", w, cx));
            v.memory_pinned_only = true;
            v.memory_query_params(50, cx)
        });
        assert_eq!(params["q"], "coffee");
        assert_eq!(params["kind"], "preference");
        assert_eq!(params["pinned"], true);
        assert_eq!(params["offset"], 50);
    })
    .await;
}

#[gpui_kit::test]
async fn knowledge_local_import_uses_review_form(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(Page::Knowledge, json!({"sources":[]}), String::new()),
                w,
                cx,
            );
            v.receive(Event::Finished(Ok(())), w, cx);
        });
        w.render_frame(cx);
        w.click("import-knowledge-dir", cx);
        w.render_frame(cx);
        assert!(view.read(cx).manage.knowledge_import_open);
        assert!(w.try_find("submit-knowledge-import").is_some());
        view.update(cx, |v, cx| {
            v.manage
                .knowledge_name
                .update(cx, |s, cx| s.set_value("Manual", w, cx));
            v.manage
                .knowledge_path
                .update(cx, |s, cx| s.set_value("/tmp/manual", w, cx));
            v.manage
                .knowledge_license
                .update(cx, |s, cx| s.set_value("CC BY 4.0", w, cx));
        });
        w.render_frame(cx);
        assert_eq!(
            view.read(cx)
                .manage
                .knowledge_license
                .read(cx)
                .value()
                .as_ref(),
            "CC BY 4.0"
        );
    })
    .await;
}

#[gpui_kit::test]
async fn pairing_review_shows_member_scope_and_reachability(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| v.execute(&Entry::Connections, w, cx));
        w.click("Pair", cx);
        w.input("example-invitation", cx);
        w.click("review-invite", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::CheckInvite(_)))
        ));
        let data = json!({
            "origin":"https://lab.example",
            "invite":{"certificateSha256":"aa"},
            "preview":{
                "daemon":{"display_name":"Lab"},
                "user":{"name":"Taylor","role":"member"},
                "pairing":{"scopes":["inference"],"expires_at":4102444800u64},
                "data_scope":{
                    "summary":"This device belongs to Taylor and sees only Taylor’s data.",
                    "scopes":[{"scope":"inference","summary":"Chat and memories for this user."}],
                    "can_read_other_users_data":false
                },
                "preview_reachability":{
                    "listener_available":true,"listening":true,"has_lan_address":true,
                    "addresses":[{"address":"100.64.0.2","scope":"tailscale","url":"https://100.64.0.2:7614"}],
                    "advice":"Use an advertised HTTPS address."
                },
                "warnings":[{"code":"note","message":"Member data stays private."}]
            }
        });
        view.update(cx, |v, cx| {
            v.receive(Event::Panel(Page::Host, data, String::new()), w, cx);
            v.receive(Event::Finished(Ok(())), w, cx);
        });
        w.render_frame(cx);
        assert!(w.try_find("claim").is_some());
        assert!(w.try_find("back-invite").is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn welcome_background_step_has_independent_consent_toggles(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| v.execute(&Entry::Welcome, w, cx));
        w.render_frame(cx);
        w.click("welcome-next-token", cx);
        w.click("welcome-next-check", cx);
        w.click("welcome-next-models", cx);
        w.click("welcome-next-background", cx);
        w.render_frame(cx);
        assert!(w.try_find("welcome-persistent-agent").is_some());
        assert!(w.try_find("welcome-dreaming").is_some());
        assert!(w.try_find("welcome-background-not-now").is_some());
        view.update(cx, |v, cx| {
            v.welcome.dreaming = true;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("welcome-dreaming-ask").is_some());
        assert!(w.try_find("welcome-dreaming-auto").is_some());
        assert!(!view.read(cx).welcome.persistent_agent);
        w.click("welcome-background-not-now", cx);
        assert!(view.read(cx).picker.is_none());
    })
    .await;
}

const TINY_PNG: [u8; 68] = [
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x04, 0x00, 0x00, 0x00, 0xb5, 0x1c, 0x0c,
    0x02, 0x00, 0x00, 0x00, 0x0b, 0x49, 0x44, 0x41, 0x54, 0x78, 0xda, 0x63, 0xfc, 0xff, 0x1f, 0x00,
    0x03, 0x03, 0x02, 0x00, 0xef, 0x9a, 0xde, 0x2a, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44,
    0xae, 0x42, 0x60, 0x82,
];

#[gpui_kit::test]
async fn generation_busy_blocks_edits_and_stop_clears_on_terminal_status(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[{
                "id":"keep",
                "modality":"image",
                "blob":{"sha256":"a".repeat(64),"mime_type":"image/png"},
                "metadata":{"prompt":"keep output"}
            }]});
            v.generation.history_id = Some("keep".into());
            v.generation.running = true;
            cx.notify();
        });
        w.render_frame(cx);
        w.click("new-generation", cx);
        assert_eq!(view.read(cx).generation.history_id.as_deref(), Some("keep"));
        w.click("Video", cx);
        assert!(!view.read(cx).generation.is_video_mode());
        w.render_frame(cx);
        w.click("stop-generation-activity", cx);
        assert!(view.read(cx).generation.stopping);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::CancelGenerate))
        ));
        view.update(cx, |v, cx| {
            v.receive(
                Event::OperationFinished(
                    0,
                    1,
                    crate::session::JobKind::Generate,
                    "work".into(),
                    Err(anyhow::anyhow!("generation cancelled by user")),
                ),
                w,
                cx,
            );
            assert!(!v.generation.stopping);
            assert!(!v.generation.running);
            assert!(v.generation.error.is_none());
            assert!(v.status.is_empty());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn generation_submit_disables_duplicates_and_failure_offers_retry_same_seed(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[]});
            v.fields.generate.update(cx, |field, cx| {
                field.set_value("needs retry", w, cx)
            });
            v.generation.field("seed").update(cx, |field, cx| {
                field.set_value("42", w, cx)
            });
            v.submit_generation(cx);
            assert!(v.generation.running);
            v.submit_generation(cx);
            v.submit_generation(cx);
        });
        let first = requests.try_recv();
        assert!(matches!(
            first,
            Ok(Job::Controlled(Command::Generate(_, _, ref body, _), _)) if body["seed"] == 42
        ));
        assert!(requests.try_recv().is_err(), "double submit starts one job");
        view.update(cx, |v, cx| {
            v.receive(
                Event::OperationFinished(
                    0,
                    1,
                    crate::session::JobKind::Generate,
                    "generate:image".into(),
                    Err(anyhow::anyhow!("host failed")),
                ),
                w,
                cx,
            );
            assert!(!v.generation.running);
            assert!(!v.generation.stopping);
            assert_eq!(v.generation.error.as_deref(), Some("host failed"));
            v.generation.locked_seed = None;
            v.generation.field("seed").update(cx, |field, cx| {
                field.set_value("", w, cx)
            });
            cx.notify();
        });
        w.render_frame(cx);
        w.click("retry-generation-seed", cx);
        assert!(view.read(cx).generation.error.is_none());
        assert!(view.read(cx).generation.running);
        assert_eq!(view.read(cx).generation.locked_seed_value(), Some(42));
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Controlled(Command::Generate(_, _, body, _), _)) if body["seed"] == 42 && body["prompt"] == "needs retry"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn generation_save_records_saved_path_and_prompts_for_destination(cx: &mut TestAppContext) {
    let hash = "b".repeat(64);
    let panel = json!({"data":[{
        "id":"saved-item",
        "modality":"image",
        "blob":{"sha256":hash,"mime_type":"image/png","original_name":"sunset.png"},
        "original_filename":"sunset.png",
        "prompt":"sunset",
        "metadata":{"prompt":"sunset","width":512,"height":512,"seed":1}
    }]});
    let (panel_for_test, hash_for_test) = (panel.clone(), hash.clone());
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = panel_for_test.clone();
            v.generation.history_id = Some("saved-item".into());
            cx.notify();
        });
        w.render_frame(cx);
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.generation.pending_save = Some(hash_for_test.clone());
            v.generation.saving.insert(hash_for_test.clone());
            v.receive(
                Event::Panel(
                    Page::Generate,
                    panel_for_test.clone(),
                    "Saved /tmp/Downloads/sunset.png".into(),
                ),
                w,
                cx,
            );
            let saved = v
                .generation
                .saved
                .get(&hash_for_test)
                .expect("saved path recorded");
            assert_eq!(saved, std::path::Path::new("/tmp/Downloads/sunset.png"));
            assert!(v.generation.pending_save.is_none());
            assert!(!v.generation.saving.contains(&hash_for_test));
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("reveal-gen-saved").is_some());
    })
    .await;

    let _ = in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = panel.clone();
            v.generation.history_id = Some("saved-item".into());
            cx.notify();
        });
        w.render_frame(cx);
        w.click("save-gen", cx);
    })
    .await;
    assert!(cx.did_prompt_for_new_path());
}

#[gpui_kit::test]
async fn generation_delete_uses_confirmation_and_dispatches_delete(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[{
                "id":"old",
                "modality":"image",
                "blob":{"sha256":"c".repeat(64),"mime_type":"image/png"},
                "metadata":{"prompt":"old prompt"}
            }]});
            cx.notify();
        });
        w.render_frame(cx);
        w.click(("generation-delete", 0usize), cx);
        assert!(view.read(cx).generation.delete_target.is_some());
        w.render_frame(cx);
        assert!(w.try_find("delete-generation-confirm").is_some());
        w.press("escape", cx);
        assert!(view.read(cx).generation.delete_target.is_none());
        w.render_frame(cx);
        w.click(("generation-delete", 0usize), cx);
        w.render_frame(cx);
        w.click("delete-generation-confirm", cx);
        assert!(view.read(cx).generation.delete_target.is_none());
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::DeleteGeneration(id))) if id == "old"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn generation_inspector_zooms_with_controls_keyboard_and_escape(cx: &mut TestAppContext) {
    let hash = "d".repeat(64);
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[{
                "id":"pic",
                "modality":"image",
                "blob":{"sha256":hash,"mime_type":"image/png"},
                "metadata":{"prompt":"picture","width":400,"height":200}
            }]});
            v.generation.history_id = Some("pic".into());
            v.generation.previews.full.insert(
                hash.clone(),
                std::sync::Arc::new(gpui_kit::Image::from_bytes(
                    gpui_kit::ImageFormat::Png,
                    TINY_PNG.to_vec(),
                )),
            );
            cx.notify();
        });
        w.render_frame(cx);
        w.click("expand-image", cx);
        w.render_frame(cx);
        assert!(w.try_find("inspector-zoom-in").is_some());
        w.click("inspector-zoom-in", cx);
        assert!(view.read(cx).generation.inspector_zoom > 1.);
        w.click("inspector-zoom-reset", cx);
        assert_eq!(view.read(cx).generation.inspector_zoom, 1.);
        w.press("=", cx);
        assert!(view.read(cx).generation.inspector_zoom > 1.);
        w.press("0", cx);
        assert_eq!(view.read(cx).generation.inspector_zoom, 1.);
        w.click("close-expanded-image", cx);
        assert!(!view.read(cx).generation.fullscreen_image);
        view.update(cx, |v, cx| v.open_generation_inspector(w, cx));
        w.render_frame(cx);
        w.press("escape", cx);
        assert!(!view.read(cx).generation.fullscreen_image);
    })
    .await;
}

#[gpui_kit::test]
async fn generation_numeric_validation_is_inline_and_precise(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[]});
            v.fields
                .generate
                .update(cx, |field, cx| field.set_value("a lighthouse", w, cx));
            v.generation
                .field("width")
                .update(cx, |field, cx| field.set_value("20", w, cx));
            v.generation
                .field("cfg_scale")
                .update(cx, |field, cx| field.set_value("7.25", w, cx));
            v.generation.validate_field("width", "20");
            v.submit_generation(cx);
            assert!(v.generation.error.is_some());
            assert!(v.generation.field_error("width").is_some());
            cx.notify();
        });
        assert!(requests.try_recv().is_err());
        w.render_frame(cx);
        assert!(
            view.read(cx).generation.field_error("width").is_some(),
            "invalid width stays inline-visible after rendering"
        );
        assert!(
            view.read(cx).generation.error.is_some(),
            "submission error remains visible"
        );
        view.update(cx, |v, cx| {
            v.generation
                .field("width")
                .update(cx, |field, cx| field.set_value("512", w, cx));
            v.generation.validate_field("width", "512");
            v.submit_generation(cx);
        });
        match requests.try_recv() {
            Ok(Job::Controlled(Command::Generate(_, _, body, _), _)) => {
                assert_eq!(body["width"], 512);
                assert_eq!(body["cfg_scale"], 7.25);
            }
            _ => panic!("expected generation with validated numeric values"),
        }
    })
    .await;
}

#[gpui_kit::test]
async fn generation_history_restores_both_draft_fields_after_multiple_previews(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[
                {"id":"one","prompt":"Mountain","negative_prompt":"Trees"},
                {"id":"two","prompt":"Lake","negative_prompt":"Fog"}
            ]});
            v.fields
                .generate
                .update(cx, |field, cx| field.set_value("Ocean\nshore", w, cx));
            v.generation
                .field("negative_prompt")
                .update(cx, |field, cx| field.set_value("Boats", w, cx));
            v.generation
                .field("seed")
                .update(cx, |field, cx| field.set_value("18", w, cx));
            cx.notify();
        });
        w.click(("generation-history", 0usize), cx);
        w.click(("generation-history", 1usize), cx);
        assert_eq!(
            view.read(cx).fields.generate.read(cx).value().as_ref(),
            "Lake"
        );
        w.click("restore-generation-draft", cx);
        w.render_frame(cx);
        let v = view.read(cx);
        assert_eq!(v.fields.generate.read(cx).value().as_ref(), "Ocean\nshore");
        assert_eq!(
            v.generation
                .field("negative_prompt")
                .read(cx)
                .value()
                .as_ref(),
            "Boats"
        );
        assert_eq!(v.generation.field("seed").read(cx).value().as_ref(), "18");
        assert!(v.generation.history_id.is_none());
        assert!(v.fields.generate.read(cx).focus_handle(cx).is_focused(w));
        assert!(w.try_find("restore-generation-draft").is_none());
        w.click(("generation-history", 0usize), cx);
        view.update(cx, |v, cx| {
            // The result can disappear while the user is looking at it.
            v.panel["data"] = json!([]);
            v.generation_panel_synced(None, cx);
            v.enter_generate(w, cx);
            assert_eq!(v.fields.generate.read(cx).value().as_ref(), "Ocean\nshore");
            assert_eq!(
                v.generation
                    .field("negative_prompt")
                    .read(cx)
                    .value()
                    .as_ref(),
                "Boats"
            );
        });
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn generation_history_keeps_edits_as_a_pair_when_returning_to_generate(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[{"id":"one","prompt":"Dunes","negative_prompt":"Rain"}]});
            v.fields
                .generate
                .update(cx, |field, cx| field.set_value("Unsent", w, cx));
            v.open_generation_history("one", w, cx);
            v.fields
                .generate
                .update(cx, |field, cx| field.set_value("Sunlit dunes", w, cx));
            v.enter_generate(w, cx);
            assert_eq!(v.fields.generate.read(cx).value().as_ref(), "Sunlit dunes");
            assert_eq!(
                v.generation
                    .field("negative_prompt")
                    .read(cx)
                    .value()
                    .as_ref(),
                "Rain"
            );
            assert!(v.generation.history_id.is_none());
            v.open_generation_history("one", w, cx);
            v.execute(&Entry::New, w, cx);
            v.enter_generate(w, cx);
            assert!(v.fields.generate.read(cx).value().is_empty());
            assert!(
                v.generation
                    .field("negative_prompt")
                    .read(cx)
                    .value()
                    .is_empty()
            );
        });
        w.render_frame(cx);
        assert!(w.try_find("restore-generation-draft").is_none());
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn generation_history_search_no_match_clear_and_load_more(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({
                "data":[{
                    "id":"one",
                    "modality":"image",
                    "blob":{"sha256":"e".repeat(64),"mime_type":"image/png"},
                    "metadata":{"prompt":"mountain lake","negative_prompt":"fog"}
                }],
                "total": 30,
                "limit": 24,
                "offset": 0,
                "has_more": true
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("load-more-history").is_some());
        view.update(cx, |v, cx| {
            v.generation
                .history_search
                .update(cx, |field, cx| field.set_value("no such prompt", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("generation-history", 0usize)).is_none());
        assert!(w.try_find("clear-history-search").is_some());
        w.click("clear-history-search", cx);
        assert!(
            view.read(cx)
                .generation
                .history_search
                .read(cx)
                .value()
                .is_empty()
        );
        w.render_frame(cx);
        assert!(w.try_find(("generation-history", 0usize)).is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn generation_video_output_keeps_save_and_external_actions_without_tools(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.generation.tools = crate::workspace::video::VideoTools::default();
            v.panel = json!({"data":[{
                "id":"clip",
                "modality":"video",
                "blob":{"sha256":"f".repeat(64),"mime_type":"video/mp4","original_name":"clip.mp4"},
                "original_filename":"clip.mp4",
                "prompt":"ocean clip",
                "metadata":{"prompt":"ocean clip","width":832,"height":480,"fps":24,"duration_seconds":3,"seed":9}
            }]});
            v.generation.history_id = Some("clip".into());
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("save-gen").is_some());
        assert!(w.try_find("play-gen").is_some());
        assert!(w.try_find("open-video-external").is_some());
        w.click("expand-image", cx);
        w.render_frame(cx);
        assert!(w.try_find("inspector-zoom-in").is_none());
        w.click("play-gen", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Controlled(Command::PlayVideo(blob), _)) if blob["sha256"] == "f".repeat(64)
        ));
        w.press("escape", cx);
        w.render_frame(cx);
        w.click("open-video-external", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::OpenExternalVideo(blob))) if blob["sha256"] == "f".repeat(64)
        ));
    })
    .await;
}

#[test]
fn job_kinds_separate_exclusive_transitions_from_concurrent_work() {
    use crate::session::JobKind;
    assert!(Job::Work(Command::Reconnect("lab".into())).is_exclusive());
    assert!(Job::Connect(None).is_exclusive());
    assert!(Job::Work(Command::Visit(Page::Models)).kind() == JobKind::Navigate);
    assert!(
        Job::Work(Command::Generate(
            "image".into(),
            "m".into(),
            json!({}),
            Default::default()
        ))
        .kind()
            == JobKind::Generate
    );
    assert!(Job::Work(Command::Download("model".into(), "id".into())).kind() == JobKind::Download);
    assert!(Job::Work(Command::Run("s".into(), "p".into(), vec![])).kind() == JobKind::Agent);
    assert!(
        Job::Work(Command::Voice(
            crate::domains::voice::types::VoiceAction::Start(Box::new(
                crate::domains::voice::types::LiveSessionConfig {
                    voice_model: "m".into(),
                    persona: String::new(),
                    max_duration_ms: 0,
                }
            ))
        ))
        .kind()
            == JobKind::Voice
    );
    assert!(
        !Job::Work(Command::Generate(
            "image".into(),
            "m".into(),
            json!({}),
            Default::default()
        ))
        .is_exclusive()
    );
}

#[gpui_kit::test]
async fn sidebar_chat_delete_confirm_disarms_on_escape_and_confirms_once(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "chat".into();
            v.chats = vec![json!({"id":"chat","title":"Saved chat"})];
            cx.notify();
        });
        w.render_frame(cx);
        w.click(("chat-del", 0usize), cx);
        w.render_frame(cx);
        assert!(view.read(cx).delete_confirm.is_armed_for("chat"));
        w.press("escape", cx);
        w.render_frame(cx);
        assert!(!view.read(cx).delete_confirm.is_armed());
        assert!(w.try_find(("chat-del-confirm", 0usize)).is_none());
        w.click(("chat-del", 0usize), cx);
        w.click(("chat-del-confirm", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Remove(id))) if id == "chat"
        ));
        assert!(!view.read(cx).delete_confirm.is_armed());
    })
    .await;
}

#[gpui_kit::test]
async fn fatal_session_panel_offers_retry_and_ui_restart(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, _| {
            v.fail_session("Session ended. Restart Brazier.");
        });
        w.render_frame(cx);
        assert!(w.try_find("session-retry").is_some());
        assert!(w.try_find("session-restart-ui").is_some());
        w.click("session-restart-ui", cx);
        w.render_frame(cx);
        assert!(view.read(cx).fatal.is_none());
        assert!(view.read(cx).page == Page::Chat);
    })
    .await;
}

#[gpui_kit::test]
async fn computer_sidebar_filters_sessions_and_deletes_with_shared_confirmation(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            v.panel = json!({
                "local_control": true,
                "permissions": {"screen_capture":"granted","input_injection":"granted","platform":"linux"},
                "input_guard": {"supported": false},
                "setup": {"browser": {"available": true}},
                "sessions": [
                    {"id":"browser-session","title":"Open pricing","target":"browser","model_id":"vision","permission_mode":"ask","running":false,"updated_at":"2026-12-15T15:42:00Z"},
                    {"id":"desktop-session","title":"File taxes","target":"desktop","model_id":"fara","permission_mode":"ask","running":true,"updated_at":"2026-12-14T09:00:00Z"}
                ]
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("history-item", 0usize)).is_some());
        assert!(w.try_find(("history-item", 1usize)).is_some());

        view.update(cx, |v, cx| {
            v.fields
                .computer_search
                .update(cx, |input, cx| input.set_value("desktop running", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("history-item", 0usize)).is_some());
        assert!(w.try_find(("history-item", 1usize)).is_none());
        let item = json!({"title":"File taxes","target":"desktop","model_id":"fara","running":true,"updated_at":"2026-12-14T09:00:00Z"});
        assert!(crate::panels::computer_session_matches(&item, "fara running"));
        assert!(crate::panels::computer_session_matches(&item, "desktop 2026"));
        assert!(!crate::panels::computer_session_matches(&item, "browser"));
        let other = json!({"id":"10697465-e7fc-4da4-96a0-f331e810e317","title":"Pricing review 014"});
        assert!(!crate::panels::computer_session_matches(&other, "review 317"));
        assert!(crate::panels::computer_session_matches(&other, "10697465"));
        assert!(crate::panels::computer_session_matches(&other, other["id"].as_str().unwrap()));

        view.update(cx, |v, cx| {
            v.fields
                .computer_search
                .update(cx, |input, cx| input.set_value("pricing", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("history-item", 0usize)).is_some());

        view.update(cx, |v, cx| {
            v.fields
                .computer_search
                .update(cx, |input, cx| input.set_value("", w, cx));
            v.computer.open_delete_confirm("browser-session".into(), w, cx);
        });
        w.render_frame(cx);
        assert!(w.try_find("computer-delete-confirm").is_some());
        w.click("computer-delete-confirm", cx);
        w.render_frame(cx);
        assert!(w.try_find("computer-delete-confirm").is_none());
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::DeleteComputer(id))) if id == "browser-session"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn agent_new_task_model_picker_updates_creation_model(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.model = "old-model".into();
            v.models = vec![
                json!({"id":"old-model"}),
                json!({"id":"new-model","capabilities":{"tools":true}}),
            ];
            v.picker = Some(Picker::Models);
            v.execute(&Entry::Model("new-model".into()), w, cx);
            assert!(
                matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == "new-model")
            );
            finish_model_load(v, "new-model", w, cx);
            assert_eq!(v.model, "new-model");
            assert!(v.model_is_explicit);
            assert!(v.picker.is_none());
        });
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn agent_folder_prefills_source_without_starting_task(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.agent_sessions = vec![
                json!({"id":"child","runtime_metadata":{"kind":"subagent"},"workspace_path":"/child"}),
                json!({"id":"one","workspace_path":"/tmp/tree","runtime_metadata":{"worktree":{"source_path":"/repo/web"}}}),
                json!({"id":"two","workspace_path":"/repo/web"}),
                json!({"id":"three","workspace_path":"/other/web"}),
            ];
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("recent-agent-folders").is_some());
        assert!(w.try_find(("agent-folder", 2usize)).is_none());
        w.click(("agent-folder-new", 0usize), cx);
        assert_eq!(view.read(cx).fields.folder.read(cx).value(), "/repo/web");
        w.click(("worktree", 2usize), cx);
        assert_eq!(view.read(cx).fields.agent_settings.worktree, Some(false));
        w.click(("agent-folder-new", 1usize), cx);
        assert_eq!(view.read(cx).fields.folder.read(cx).value(), "/other/web");
        assert_eq!(view.read(cx).fields.agent_settings.worktree, None);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn agent_folder_groups_collapse_and_expand_on_header_click(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.agent_sessions = vec![
                json!({"id":"one","workspace_path":"/repo/web"}),
                json!({"id":"two","workspace_path":"/repo/web"}),
                json!({"id":"three","workspace_path":"/other/web"}),
            ];
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("history-item", 0usize)).is_some());
        assert!(w.try_find(("history-item", 1usize)).is_some());
        assert!(w.try_find(("history-item", 2usize)).is_some());

        w.click(("agent-folder", 0usize), cx);
        assert!(w.try_find(("history-item", 0usize)).is_none());
        assert!(w.try_find(("history-item", 1usize)).is_none());
        assert!(w.try_find(("history-item", 2usize)).is_some());
        assert!(requests.try_recv().is_err());

        w.click(("agent-folder", 0usize), cx);
        assert!(w.try_find(("history-item", 0usize)).is_some());
        assert!(w.try_find(("history-item", 1usize)).is_some());
        assert!(w.try_find(("history-item", 2usize)).is_some());
    })
    .await;
}

fn search_shortcut() -> &'static str {
    if cfg!(target_os = "macos") {
        "cmd-f"
    } else {
        "ctrl-f"
    }
}

#[gpui_kit::test]
async fn agent_sidebar_search_reveals_distant_rows_and_restores_closed_folders(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.fields
                .agent
                .update(cx, |input, cx| input.set_value("Draft in progress", w, cx));
            v.agent_sessions = (0..400).map(|i| json!({
                "id":i.to_string(), "title":format!("Task {i}"), "workspace_path":"/repo/web",
                "last_run_status":"completed"
            })).collect();
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(view.read(cx).fields.agent_history.scroll.item_count(), 401);
        assert!(w.try_find(("history-item", 0usize)).is_some());
        assert!(w.try_find(("history-item", 399usize)).is_none());
        w.click(("agent-folder", 0usize), cx);
        assert_eq!(view.read(cx).fields.agent_history.scroll.item_count(), 1);
        w.press(search_shortcut(), cx);
        assert!(
            view.read(cx)
                .fields
                .agent_search
                .read(cx)
                .focus_handle(cx)
                .is_focused(w)
        );
        w.input("TASK", cx);
        w.press("up", cx);
        w.render_frame(cx);
        assert_eq!(
            view.read(cx).fields.agent_history.selected.as_deref(),
            Some("399")
        );
        assert!(w.try_find(("history-item", 399usize)).is_some());
        w.press("down", cx);
        w.render_frame(cx);
        assert_eq!(
            view.read(cx).fields.agent_history.selected.as_deref(),
            Some("0")
        );
        assert!(w.try_find(("history-item", 0usize)).is_some());
        w.press("escape", cx);
        w.render_frame(cx);
        let v = view.read(cx);
        assert!(v.page == Page::Agents);
        assert!(v.fields.agent_search.read(cx).value().is_empty());
        assert!(v.fields.agent_history.selected.is_none());
        assert_eq!(v.fields.agent_history.scroll.item_count(), 1);
        assert!(w.try_find(("history-item", 0usize)).is_none());
        assert!(v.fields.agent.read(cx).focus_handle(cx).is_focused(w));
        assert_eq!(
            v.fields.agent.read(cx).value().as_ref(),
            "Draft in progress"
        );
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn agent_sidebar_selection_uses_visible_groups_and_survives_refresh(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let a = json!({"id":"a","workspace_path":"/wk/web","title":"Fix menu"});
        let b = json!({"id":"b","workspace_path":"/wk/api","title":"Fix headers","last_run_status":"running"});
        let c = json!({"id":"c","workspace_path":"/wk/web","title":"Fix fonts"});
        let child = json!({"id":"child","title":"Fix child","runtime_metadata":{"kind":"subagent"}});
        view.update(cx, |v, cx| {
            v.page = Page::Agent("open".into());
            v.agent_sessions = vec![child, a.clone(), b.clone(), c.clone()];
            v.sidebar_visible = false;
            v.execute(&Entry::Search, w, cx);
        });
        w.input("fix", cx);
        w.press("down", cx);
        w.press("down", cx);
        assert_eq!(view.read(cx).fields.agent_history.selected.as_deref(), Some("c"));
        view.update(cx, |v, cx| {
            let mut done = b.clone();
            done["last_run_status"] = json!("completed");
            v.receive(Event::AgentList(vec![done, c, a]), w, cx);
            assert!(v.agent_background_outcome.as_deref().unwrap().contains("Fix headers"));
        });
        w.press("enter", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Visit(Page::Agent(id)))) if id == "c"));
        assert!(view.read(cx).fields.agent_history.selected.is_none());
        view.update(cx, |v, cx| {
            v.receive(Event::Panel(Page::Agent("c".into()), json!({"session":{"id":"c"}}), String::new()), w, cx);
        });
        w.render_frame(cx);
        assert!(view.read(cx).fields.agent.read(cx).focus_handle(cx).is_focused(w));
        assert!(requests.try_recv().is_err());
    }).await;
}

#[gpui_kit::test]
async fn agent_sidebar_enter_ignores_missing_task_and_collapsed_groups(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let first = json!({"id":"a","workspace_path":"/wk/web","title":"Fix menu"});
        let second = json!({"id":"b","workspace_path":"/wk/api","title":"Fix headers"});
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.agent_sessions = vec![first.clone(), second.clone(), json!({"id":"c","title":"Fix font"})];
            v.execute(&Entry::Search, w, cx);
        });
        w.input("fix", cx);
        w.press("up", cx);
        view.update(cx, |v, cx| v.receive(Event::AgentList(vec![first, second]), w, cx));
        w.press("enter", cx);
        assert!(requests.try_recv().is_err());
        w.click(("agent-folder", 0usize), cx);
        w.press(search_shortcut(), cx);
        w.press("enter", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Visit(Page::Agent(id)))) if id == "b"));
    }).await;
}

#[gpui_kit::test]
async fn computer_sidebar_keyboard_follows_sessions_after_refresh(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            let rows: Vec<_> = (0..400).map(|i| json!({
                "id":i.to_string(), "title":format!("Pricing {i}"), "target":"browser"
            })).collect();
            v.panel = json!({"sessions":rows});
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(view.read(cx).fields.computer_history.scroll.item_count(), 400);
        assert!(w.try_find(("history-item", 399usize)).is_none());
        assert!(w.try_find(("open", 4usize)).is_some());
        assert!(w.try_find(("open", 5usize)).is_none());
        w.click("all-computer-sessions",cx);
        w.input("PRICING browser",cx);
        w.press("up",cx);
        w.render_frame(cx);
        assert!(w.try_find(("history-item",399usize)).is_some());
        assert_eq!(view.read(cx).fields.computer_history.selected.as_deref(), Some("399"));
        w.press("down",cx);
        w.render_frame(cx);
        assert!(w.try_find(("history-item",0usize)).is_some());
        w.press("up",cx);
        view.update(cx,|v,cx| {
            v.panel["sessions"].as_array_mut().unwrap().reverse();
            v.sidebar_overlay_open = true;
            cx.notify();
        });
        w.press("enter",cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Visit(Page::Steps(id)))) if id == "399"));
        assert!(!view.read(cx).sidebar_overlay_open);
        assert!(view.read(cx).fields.computer_history.selected.is_none());
        assert!(requests.try_recv().is_err());
    }).await;
}

#[gpui_kit::test]
async fn generation_history_keyboard_previews_only_and_ignores_stale_results(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            let rows: Vec<_> = (0..200).map(|i| json!({
                "id":i.to_string(), "metadata":{"prompt":format!("Waves {i}"), "model_id":"DreamWorld", "seed":i},
                "modality":"image"
            })).collect();
            v.panel = json!({"data":rows, "has_more":true, "total":220});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("generation-history",199usize)).is_none());
        assert!(w.try_find("load-more-history").is_some());
        w.press(search_shortcut(),cx);
        w.input("WAVES world",cx);
        w.press("up",cx);
        w.render_frame(cx);
        assert!(w.try_find(("generation-history",199usize)).is_some());
        assert!(w.try_find("load-more-history").is_some());
        assert_eq!(view.read(cx).generation.history_list.selected.as_deref(),Some("199"));
        view.update(cx,|v,cx| {
            v.panel["data"].as_array_mut().unwrap().pop();
            cx.notify();
        });
        w.press("enter",cx);
        assert!(view.read(cx).generation.history_id.is_none());
        w.press("up",cx);
        view.update(cx, |v,cx| {
            v.generation.running = true;
            cx.notify();
        });
        w.press("enter",cx);
        assert!(view.read(cx).generation.history_id.is_none());
        view.update(cx, |v,cx| {
            v.generation.running = false;
            v.sidebar_overlay_open = true;
            v.panel["data"].as_array_mut().unwrap().reverse();
            cx.notify();
        });
        w.press("enter",cx);
        assert_eq!(view.read(cx).generation.history_id.as_deref(),Some("198"));
        assert_eq!(view.read(cx).fields.generate.read(cx).value().as_ref(),"Waves 198");
        assert!(!view.read(cx).sidebar_overlay_open);
        w.render_frame(cx);
        w.render_frame(cx);
        assert_eq!(view.read(cx).generation.scroll.offset().y, gpui_kit::px(0.));
        w.press("enter",cx);
        assert!(requests.try_recv().is_err());
        w.press(search_shortcut(),cx);
        w.press("escape",cx);
        assert!(view.read(cx).generation.history_search.read(cx).value().is_empty());
        assert!(view.read(cx).fields.generate.read(cx).focus_handle(cx).is_focused(w));
        assert!(requests.try_recv().is_err());
    }).await;
}

#[gpui_kit::test]
async fn sidebar_search_stays_in_each_searchable_workspace(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        for page in [
            Page::Computer,
            Page::Steps("test".into()),
            Page::Generate,
            Page::Chat,
            Page::Voice,
        ] {
            let input = view.update(cx, |v, cx| {
                v.page = page.clone();
                v.sidebar_visible = false;
                v.execute(&Entry::Search, w, cx);
                match page {
                    Page::Computer | Page::Steps(_) => v.fields.computer_search.clone(),
                    Page::Generate => v.generation.history_search.clone(),
                    _ => v.search.clone(),
                }
            });
            w.render_frame(cx);
            assert!(view.read(cx).page == page);
            assert!(view.read(cx).sidebar_visible || view.read(cx).sidebar_overlay_open);
            assert!(input.read(cx).focus_handle(cx).is_focused(w));
            w.input("hello", cx);
            assert_eq!(input.read(cx).value().as_ref(), "hello");
            w.press("escape", cx);
            assert!(input.read(cx).value().is_empty());
            assert!(!view.read(cx).sidebar_overlay_open);
        }
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn agent_transcript_uses_reasoning_and_action_disclosures(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({
                "session": {"id":"session","model":"m","permission_mode":"ask"},
                "runs": [{"id":"run","status":"completed"}],
                "approvals": {},
                "data": [
                    {"id":"u1","role":"user","payload":{"text":"Fix it"}},
                    {"id":"a1","role":"assistant","payload":{
                        "text":"I will inspect the files.",
                        "reasoning":"First I should look at the workspace.",
                        "toolCalls":[
                            {"id":"c1","name":"read","arguments":{"path":"a.rs"}},
                            {"id":"c2","name":"read","arguments":{"path":"b.rs"}}
                        ]
                    }},
                    {"id":"t1","role":"tool","payload":{"tool":"read","toolCallId":"c1","output":"alpha"}},
                    {"id":"t2","role":"tool","payload":{"tool":"read","toolCallId":"c2","output":"beta"}},
                    {"id":"a2","role":"assistant","payload":{"text":"Done."}}
                ],
                "tool_executions": [
                    {"id":"e1","tool":"read","tool_call_id":"c1","arguments":{"path":"a.rs"},"status":"completed","output_preview":"alpha"},
                    {"id":"e2","tool":"read","tool_call_id":"c2","arguments":{"path":"b.rs"},"status":"completed","output_preview":"beta"}
                ]
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("Show activity").is_none());
        assert!(w.try_find(("agent-reasoning", 1usize)).is_some());
        assert!(w.try_find(("agent-reasoning-body", 1usize)).is_none());
        assert!(w.try_find(("agent-actions", 0usize)).is_some());
        assert!(w.try_find(("agent-tool-card", 0usize)).is_none());

        w.click(("agent-reasoning", 1usize), cx);
        w.render_frame(cx);
        assert!(view.read(cx).agent_expanded_reasoning.contains("msg:1"));

        w.click(("agent-actions", 0usize), cx);
        w.render_frame(cx);
        assert!(w.try_find(("agent-tool-card", 0usize)).is_some());
        assert!(w.try_find(("agent-tool-card", 1usize)).is_some());
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn agent_live_reasoning_and_tool_batches_are_disclosures(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({
                "session": {"id":"session","model":"m","permission_mode":"ask"},
                "runs": [{"id":"run","status":"running"}],
                "approvals": {},
                "tool_executions": [],
                "data": []
            });
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"text-delta","sequence":1,"channel":"reasoning","delta":"Think first"}),
                cx,
            );
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"tool-started","sequence":2,"toolCallId":"c1","tool":"read","args":{"path":"a"},"environment":"sandbox"}),
                cx,
            );
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"tool-started","sequence":3,"toolCallId":"c2","tool":"grep","args":{"pattern":"x"},"environment":"sandbox"}),
                cx,
            );
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("agent-live-reasoning-toggle", 0usize)).is_some());
        assert!(w.try_find(("agent-actions", 0usize)).is_some());
        assert!(w.try_find(("agent-tool-card", 0usize)).is_none());

        w.click(("agent-live-reasoning-toggle", 0usize), cx);
        w.click(("agent-actions", 0usize), cx);
        w.render_frame(cx);
        assert!(
            view.read(cx)
                .agent_expanded_reasoning
                .contains("live-reasoning:session:0")
        );
        assert!(w.try_find(("agent-tool-card", 0usize)).is_some());
        assert!(w.try_find(("agent-tool-card", 1usize)).is_some());
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn agent_spawn_subagent_tool_calls_expand_to_show_arguments_and_output(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({
                "session": {"id":"session","title":"Build app","model":"m","permission_mode":"ask"},
                "runs": [],
                "approvals": {},
                "tool_executions": [],
                "data": [
                    {"role":"user","payload":{"role":"user","text":"Build backend and frontend"}},
                    {
                        "role":"assistant",
                        "payload":{
                            "role":"assistant",
                            "text":"",
                            "reasoning":"Split the work.",
                            "reasoningMs": 4200,
                            "toolCalls":[
                                {"id":"s1","name":"spawn_subagent","arguments":{"name":"Backend","role":"implementer","prompt":"Build API","background":true}},
                                {"id":"s2","name":"spawn_subagent","arguments":{"name":"Frontend","role":"implementer","prompt":"Build UI","background":true}}
                            ]
                        }
                    },
                    {"role":"tool","payload":{"role":"tool","tool":"spawn_subagent","toolCallId":"s1","output":"{\"agents\":[{\"name\":\"Backend\"}]}","isError":false}},
                    {"role":"tool","payload":{"role":"tool","tool":"spawn_subagent","toolCallId":"s2","output":"{\"agents\":[{\"name\":\"Frontend\"}]}","isError":false}}
                ]
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("toggle-team").is_some());
        assert!(w.try_find(("agent-actions", 0usize)).is_some());
        assert!(w.try_find(("agent-tool-preview", 0usize)).is_none());

        w.click(("agent-actions", 0usize), cx);
        w.render_frame(cx);
        assert!(w.try_find(("agent-tool-preview", 0usize)).is_some());
        assert!(w.try_find(("agent-tool-preview", 1usize)).is_some());

        w.click(("agent-tool-preview", 0usize), cx);
        w.render_frame(cx);
        assert_eq!(
            view.read(cx).agent_editor.expanded_tool.as_deref(),
            Some("preview-1-s1")
        );
        w.click(("agent-tool-preview", 0usize), cx);
        w.render_frame(cx);
        assert_eq!(view.read(cx).agent_editor.expanded_tool.as_deref(), None);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[test]
fn agent_sidebar_search_matches_metadata() {
    let session = json!({
        "id": "s1",
        "title": "Fix authentication",
        "workspace_path": "/repo/web",
        "runtime_id": "heavy",
        "last_run_status": "failed",
        "runtime_metadata": {"worktree": {"branch": "fix-login", "source_path": "/repo/web"}}
    });
    assert!(crate::panels::agent_session_matches(
        &session,
        "auth failed"
    ));
    assert!(crate::panels::agent_session_matches(
        &session,
        "heavy web fix-login"
    ));
    assert!(!crate::panels::agent_session_matches(&session, "billing"));
    let other = json!({"title": "Write tests", "last_run_status": "completed"});
    assert!(!crate::panels::agent_session_matches(&other, "auth"));
    assert!(crate::panels::agent_session_matches(&other, ""));
}

#[gpui_kit::test]
async fn delegation_tree_stays_open_across_child_and_parent_visits(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("parent".into());
            v.agent_team_open = true;
            for id in ["first", "second", "parent"] {
                let page = Page::Agent(id.into());
                v.loading_page = Some(page.clone());
                let data = json!({
                    "session": {"id": id, "runtime_metadata": {
                        "parent_session_id": (id != "parent").then_some("parent")
                    }},
                    "delegations": [
                        {"parentRunId":"run","childSessionId":"first","status":"running"},
                        {"parentRunId":"run","childSessionId":"second","status":"completed"}
                    ],
                    "runs": [], "data": []
                });
                v.receive(Event::Panel(page.clone(), data, String::new()), w, cx);
                assert!(v.page == page);
                assert!(v.agent_team_open);
                assert_eq!(v.agent_subagents.len(), 2);
            }
        });
    })
    .await;
}

#[gpui_kit::test]
async fn delegation_tree_survives_replay_and_reopens_completed_conflicts(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _requests, _w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("parent".into());
            let snapshot = json!({
                "runs":[{"id":"old","status":"completed"}],
                "delegations":[{
                    "parentRunId":"old","childSessionId":"child","childRunId":"work",
                    "role":"implementer","model":"gguf:child","status":"completed",
                    "report":{"filesChanged":["src/lib.rs"]},"worktreePath":"/tmp/child",
                    "recoveryState":"conflict","error":"Parent file changed"
                }]
            });
            v.restore_agent_delegations(&snapshot);
            v.restore_agent_delegations(&snapshot);
            v.apply_agent_event(
                "parent",
                "current",
                json!({"type":"run-started","sequence":1}),
                cx,
            );
            v.apply_agent_event(
                "parent",
                "current",
                json!({
                    "type":"subagent-queued","sequence":2,"parentRunId":"current",
                    "childSessionId":"next","role":"researcher","status":"queued"
                }),
                cx,
            );
            v.apply_agent_event(
                "parent",
                "current",
                json!({
                    "type":"subagent-recovery","sequence":3,"parentRunId":"current",
                    "childSessionId":"next","recoveryState":"recovered","status":"completed"
                }),
                cx,
            );
            assert_eq!(v.agent_subagents.len(), 2);
            assert_eq!(v.agent_subagents[0]["recoveryState"], "conflict");
            assert_eq!(
                v.agent_subagents[0]["report"]["filesChanged"][0],
                "src/lib.rs"
            );
            assert_eq!(v.agent_subagents[1]["role"], "researcher");
            assert_eq!(v.agent_subagents[1]["recoveryState"], "recovered");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn agent_subagent_review_and_summary_events_update_live_state(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _requests, _w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({
                "runs": [{"id": "run", "status": "running"}],
                "approvals": {},
                "tool_executions": [],
                "data": []
            });
            v.apply_agent_event(
                "session",
                "run",
                json!({
                    "type":"subagent-started","sequence":1,"toolCallId":"call-1",
                    "childSessionId":"child-1","model":"gguf:child",
                    "prompt":"Inspect auth","status":"running"
                }),
                cx,
            );
            assert_eq!(v.agent_subagents.len(), 1);
            assert!(v.agent_team_open);
            v.agent_team_open = false;
            v.apply_agent_event(
                "session",
                "run",
                json!({
                    "type":"subagent-progress","sequence":2,"toolCallId":"call-1",
                    "childSessionId":"child-1","status":"awaiting-approval",
                    "toolCount":2,
                    "toolActivity":[{"tool":"read","status":"completed","environment":"sandbox"}],
                    "approvals":[{"approvalId":"a-child","tool":"bash","risk":"execute","summary":"Run tests"}]
                }),
                cx,
            );
            assert!(!v.agent_team_open);
            let child = &v.agent_subagents[0];
            assert_eq!(child["toolCount"], 2);
            assert_eq!(child["approvals"][0]["summary"], "Run tests");
            v.apply_agent_event(
                "session",
                "run",
                json!({
                    "type":"subagent-completed","sequence":3,"toolCallId":"call-1",
                    "childSessionId":"child-1","status":"completed","summary":"Auth reviewed."
                }),
                cx,
            );
            assert_eq!(v.agent_subagents[0]["status"], "completed");
            assert_eq!(v.agent_subagents[0]["approvals"], json!([]));
            assert_eq!(v.agent_subagents[0]["summary"], "Auth reviewed.");
            v.apply_agent_event(
                "session",
                "run",
                json!({
                    "type":"approval-reviewed","sequence":4,"approvalId":"ap-1",
                    "toolCallId":"call-2","tool":"read","phase":"approved",
                    "decision":"auto_approved","autoApproved":true,"reason":"Safe read"
                }),
                cx,
            );
            assert_eq!(v.agent_approval_reviews["ap-1"]["reason"], "Safe read");
            assert!(v.agent_live_blocks.iter().any(|block| {
                block["kind"] == "approval" && block["phase"] == "approved" && block["reason"] == "Safe read"
            }));
            v.apply_agent_event(
                "session",
                "run",
                json!({
                    "type":"run-completed","sequence":5,
                    "summary":"Changed 1 file(s)",
                    "tool_call_count":3,
                    "tool_calls":[{"name":"edit"},{"name":"read"},{"name":"bash"}],
                    "files_changed":["src/lib.rs"],
                    "commands_run":["cargo test"],
                    "approvals_requested":1,
                    "approvals_auto_approved":1,
                    "approvals":[{"approval_id":"ap-1","tool":"read","phase":"approved","auto_approved":true,"reason":"Safe read"}],
                    "host_actions":[],
                    "failures":[]
                }),
                cx,
            );
            let summary = v.agent_run_summary.as_ref().expect("run summary saved");
            assert_eq!(summary["tool_call_count"], 3);
            assert_eq!(summary["files_changed"][0], "src/lib.rs");
            assert_eq!(summary["approvals_auto_approved"], 1);
            assert!(v.agent_outcome.as_deref().unwrap_or_default().contains("Run completed"));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn reopening_a_task_restores_only_its_latest_completed_report(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _requests, _w, cx| {
        view.update(cx, |v, _| {
            let mut panel = json!({
                "session": {"id":"task","last_run_status":"completed"},
                "runs":[{"id":"run","status":"completed"}],
                "last_run_completion":{"type":"run-completed","sessionId":"task","runId":"run",
                    "tool_call_count":1,"host_actions":["computer_use (host)"]}
            });
            let mut stale = panel.clone();
            v.restore_agent_summary("task", &mut panel);
            assert_eq!(v.agent_run_summary.as_ref().unwrap()["tool_call_count"], 1);
            v.restore_agent_summary("task", &mut json!({}));
            assert!(
                v.agent_run_summary.is_some(),
                "legacy snapshot erased a live report"
            );
            stale["runs"][0]["id"] = json!("newer");
            v.restore_agent_summary("task", &mut stale);
            assert!(v.agent_run_summary.is_none());
            stale["runs"][0]["id"] = json!("run");
            stale["last_run_completion"] =
                json!({"type":"run-completed","sessionId":"other","runId":"run"});
            v.restore_agent_summary("task", &mut stale);
            assert!(v.agent_run_summary.is_none());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn agent_computer_approval_auto_approves_immediately_when_configured(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, _w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.computer.agent_without_asking = true;
            v.panel = json!({
                "runs": [{"id": "run", "status": "running"}],
                "approvals": {},
                "tool_executions": [],
                "data": []
            });
            v.apply_agent_event(
                "session",
                "run",
                json!({
                    "type":"approval-required","sequence":1,"toolCallId":"call-1",
                    "approval":{
                        "id":"ap-computer","tool":"computer_use","summary":"Click",
                        "environment":"host","risk":"input","execution_location":{"kind":"daemon"}
                    }
                }),
                cx,
            );
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Decide(session, run, approval, true, "once", None)))
                if session == "session" && run == "run" && approval["id"] == "ap-computer"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn agent_approval_card_shows_the_reviewer_evaluating_and_accepts_a_user_choice(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        let approval = json!({
            "id":"ap-review",
            "session_id":"session",
            "tool":"write",
            "arguments":{"path":"a.txt","content":"hi"},
            "environment":"sandbox",
            "risk":"write",
            "summary":"Write a.txt",
            "elevation":{
                "reason":"Write a.txt",
                "proposed_command":null,
                "requested_filesystem_paths":[],
                "requested_network_access":false,
                "requested_host_execution":false
            },
            "sandbox":{"backend":"seatbelt","profile":"workspace","isolated":true,"network":false,"detail":""},
            "execution_location":{"kind":"daemon","daemon_instance_id":"d","daemon_display_name":"Mac","platform":"macos","arch":"aarch64"},
            "allow_session_scope":true
        });
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({
                "session":{"id":"session","model":"m","permission_mode":"approve-for-me"},
                "runs":[],
                "approvals":{},
                "tool_executions":[],
                "data":[]
            });
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"run-started","sequence":1}),
                cx,
            );
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"approval-required","sequence":2,"toolCallId":"call-1","approval":approval}),
                cx,
            );
            v.apply_agent_event(
                "session",
                "run",
                json!({
                    "type":"approval-reviewed","sequence":3,"approvalId":"ap-review",
                    "toolCallId":"call-1","tool":"write","phase":"started",
                    "decision":"reviewing","autoApproved":false
                }),
                cx,
            );
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("decision-once", 0usize)).is_some());
        assert!(w.try_find(("decision-deny", 0usize)).is_some());
        assert_eq!(
            view.read(cx).agent_approval_reviews["ap-review"]["phase"],
            "started"
        );
        w.click(("decision-once", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Decide(session, run, approval, true, "once", None)))
                if session == "session" && run == "run" && approval["id"] == "ap-review"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn agent_approval_notes_are_unique_per_pending_approval(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.fields.agent_note_for("ap-1").update(cx, |field, cx| {
                field.set_value("first decision", w, cx);
            });
            assert!(v.fields.agent_note_for("ap-2").read(cx).value().is_empty());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn automations_footer_stays_available_across_tabs_and_creates_labeled_tasks(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        let data = json!({
            "settings":{"enabled":false,"timezone":"UTC"},
            "system_timezone":"America/Denver",
            "system_utc_offset_minutes":-420,
            "system_utc_offset":"UTC-07:00",
            "jobs":[],
            "agents":[],
            "goals":[],
            "activity":[],
            "activity_total":0,
            "dream_history":[],
            "dream_history_total":0,
            "usage_today":{"active_runs":0,"runs_today":0,"tokens_today":0},
            "host_resources":{}
        });
        // While background work is off, one button turns it on and there is no
        // second switch for the same setting.
        open_settings(view, Section::Automations, data.clone(), w, cx);
        w.render_frame(cx);
        assert!(w.try_find("enabled").is_none());
        w.click("enable-automations", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Configure(
                crate::workspace::preferences::Change::Automation(_, path, body)
            ))) if path == "settings"
                && body["enabled"] == true
                && body["timezone"] == "America/Denver"
        ));
        view.update(cx, |v, cx| {
            v.receive(Event::Finished(Ok(())), w, cx);
            cx.notify();
        });

        let mut on = data.clone();
        on["settings"]["enabled"] = json!(true);
        open_settings(view, Section::Automations, on, w, cx);
        w.click("enabled", cx);
        w.click(("automation-tab", 2usize), cx);
        w.render_frame(cx);
        assert!(w.try_find("save-settings").is_some());
        w.click("save-settings", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Configure(crate::workspace::preferences::Change::Settings(
                Section::Automations,
                _,
                patch
            )))) if patch["enabled"] == false
        ));
        view.update(cx, |v, cx| {
            v.receive(Event::Finished(Ok(())), w, cx);
            cx.notify();
        });
        let mut fresh = data;
        fresh["settings"]["enabled"] = json!(true);
        open_settings(view, Section::Automations, fresh, w, cx);
        w.click(("automation-tab", 2usize), cx);
        w.click("new-job", cx);
        w.render_frame(cx);
        assert!(w.try_find("close-automation-editor").is_some());
        assert!(w.try_find(("schedule-preset", 5usize)).is_some());
        w.click("close-automation-editor", cx);
        w.render_frame(cx);
        assert!(w.try_find("new-job").is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn a_finished_browser_task_shows_one_entry_per_step_and_frees_the_task_box(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, _requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Steps("browser".into());
            v.fields.browser.update(cx, |s, cx| s.set_value("Do the task", w, cx));
            let panel = json!({
                "session": {"id":"browser","title":"Task","target":"browser","model_id":"vision","permission_mode":"ask"},
                "steps": [
                    {"id":"1","role":"user","content":"Do the task"},
                    {"id":"2","role":"assistant","content":"","thought":"Open it."},
                    {"id":"3","role":"tool","action":{"type":"left_click","x":1,"y":2},
                     "result":{"status":"needs_approval","approval_id":"a"}},
                    {"id":"4","role":"tool","action":{"type":"left_click","x":1,"y":2},
                     "result":{"status":"ok","approval_id":"a"}},
                    {"id":"5","role":"tool","action":{"type":"terminate","response":"Done"},
                     "result":{"status":"finished"}}
                ],
                "memories": [], "pending": null, "proposal": null,
                "setup": {"browser":{"available":true}}
            });
            v.computer.pending_task_auto = Some(true);
            v.receive(Event::ComputerTaskPanel {
                id: "browser".into(), goal: "Do the task".into(), created: false, data: panel,
            }, w, cx);
            assert_eq!(v.fields.browser.read(cx).value(), "");
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("copy-computer-result").is_some());
        // The reasoning sits with the click it led to, not with the request.
        assert!(w.try_find(("thought-toggle", 1usize)).is_none());
        assert!(w.try_find(("thought-toggle", 2usize)).is_none());
        assert!(w.try_find(("thought-toggle", 3usize)).is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn computer_legacy_approval_disables_approve_and_keeps_deny(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Steps("browser".into());
            v.panel = json!({
                "session": {"id":"browser","title":"Legacy","target":"browser","model_id":"vision","permission_mode":"ask"},
                "steps": [{"role":"user","content":"Do the task"}],
                "memories": [],
                "setup": {"browser":{"available":true}},
                "pending": {
                    "needs_approval": true,
                    "approval_id": "legacy-approval",
                    "execution_location": null,
                    "legacy_missing_location": true
                },
                "proposal": {"type":"left_click","x":10,"y":20}
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("approve").is_none());
        assert!(w.try_find("deny").is_some());
        w.click("deny", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Review(id, pending, false)))
                if id == "browser" && pending["approval_id"] == "legacy-approval"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn command_palette_groups_scores_models_and_conversations(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let model_id = "gguf:org/repo/model-Q4.gguf";
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chats = vec![
                json!({"id":"hidden","title":"Agent session","agent_session_id":"agent-1"}),
                json!({"id":"blank","title":"  "}),
                json!({"id":"saved","title":"Saved chat"}),
            ];
            v.models = vec![json!({
                "id": model_id,
                "engine": "llama.cpp",
                "capabilities": {"tools": true}
            })];
            v.model = model_id.into();
            v.residency = json!({"model_id": model_id});
            v.show_picker(Picker::Commands, w, cx);
        });
        w.render_frame(cx);
        let entries = view.read(cx).palette_entries(cx);
        assert!(entries.len() <= 40);
        assert!(entries.iter().any(|entry| entry.label == "New Chat"));
        assert!(
            entries
                .iter()
                .all(|entry| !matches!(&entry.entry, Entry::Chat(id) if id == "hidden"))
        );
        assert!(entries.iter().any(|entry| entry.label == "Untitled chat"));
        assert!(entries.iter().any(|entry| entry.label == "Saved chat"));
        assert!(
            entries
                .iter()
                .any(|entry| entry.label == "model · Q4" && entry.active)
        );
        let orders: Vec<u8> = entries.iter().map(|entry| entry.group.order()).collect();
        assert!(orders.windows(2).all(|pair| pair[0] <= pair[1]));
        // Model display names and raw IDs are both searchable.
        view.update(cx, |v, cx| {
            v.filter
                .update(cx, |input, cx| input.set_value("model-Q4", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        let entries = view.read(cx).palette_entries(cx);
        let model_index = entries
            .iter()
            .position(|entry| matches!(entry.entry, Entry::Model(_)))
            .expect("model entry");
        assert_eq!(entries[model_index].label, "model · Q4");
        assert_eq!(entries[model_index].id_text.as_deref(), Some(model_id));
        assert!(w.try_find(("model-settings", model_index)).is_some());
        // Shift+Enter opens the model's secondary configure action.
        w.press("shift-enter", cx);
        assert!(view.read(cx).picker == Some(Picker::Inference));
        assert_eq!(view.read(cx).inference.as_ref().unwrap().model, model_id);
        assert!(requests.try_recv().is_err());
        w.press("escape", cx);
        assert!(view.read(cx).picker.is_none());

        // Manage/Settings concept keywords rank pages such as Engine/Web Search.
        view.update(cx, |v, cx| {
            v.show_picker(Picker::Commands, w, cx);
            v.filter
                .update(cx, |input, cx| input.set_value("vram", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        let entries = view.read(cx).palette_entries(cx);
        assert!(
            entries
                .iter()
                .any(|entry| entry.label == "Engine" || entry.label == "Runtimes")
        );
        view.update(cx, |v, cx| {
            v.filter
                .update(cx, |input, cx| input.set_value("cors", w, cx));
            cx.notify();
        });
        let entries = view.read(cx).palette_entries(cx);
        assert!(
            entries
                .iter()
                .any(|entry| entry.label == "OpenAI Server" || entry.label == "Web Search")
        );

        // Selecting a model records a recent entry and executes its command.
        view.update(cx, |v, cx| {
            v.filter
                .update(cx, |input, cx| input.set_value("model-Q4", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        let entries = view.read(cx).palette_entries(cx);
        let index = entries
            .iter()
            .position(|entry| matches!(entry.entry, Entry::Model(_)))
            .unwrap();
        w.click(("entry", index), cx);
        // Selecting the already-active model needs no reload but still closes
        // the palette and records a recent entry.
        assert!(requests.try_recv().is_err());
        assert!(view.read(cx).picker.is_none());
        assert!(view.read(cx).model_is_explicit);
        assert!(
            view.read(cx)
                .palette_recents
                .iter()
                .any(|key| key == &format!("model:{model_id}"))
        );
    })
    .await;
}

#[gpui_kit::test]
async fn computer_empty_state_links_to_setup_and_browser_guidance(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            v.models.clear();
            v.panel = json!({
                "local_control": true,
                "permissions": {"screen_capture":"granted","input_injection":"granted","platform":"linux"},
                "input_guard": {"supported": false},
                "sessions": [],
                "setup": {
                    "browser": {"available": false, "requirement": "Install Chromium"},
                    "recommended": {"id":"fara1.5-4b-gguf","label":"Fara1.5 4B","repo_id":"bartowski/Fara1.5-4B-GGUF"},
                    "installed_models": []
                }
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("computer-setup-model").is_some());
        assert!(w.try_find("computer-install-recommended").is_some());
        assert!(w.try_find("computer-browser-setup").is_some());
        w.click("computer-setup-model", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Preferences(
                crate::settings::Section::Computer
            ))))
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn computer_page_installs_a_model_and_shows_its_progress(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            v.models.clear();
            v.panel = json!({
                "local_control": true,
                "sessions": [],
                "setup": {
                    "browser": {"available": true},
                    "recommended": {"label":"Fara1.5 4B","repo_id":"bartowski/Fara1.5-4B-GGUF"}
                }
            });
            cx.notify();
        });
        w.render_frame(cx);
        w.click("computer-install-recommended", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::ComputerSetupInstall(_, Page::Computer)))
        ));
        view.update(cx, |v, cx| {
            v.busy = false;
            v.manage.setups = vec![json!({
                "id":"one","status":"running","can_cancel":true,
                "categories":["computer_use"],"steps":[],"progress":{"percent":10}
            })];
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("computer-install-recommended").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn a_version_lookup_marks_its_row_and_leaves_the_page_in_place(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.status.clear();
            v.manage.discover_source = crate::manage_extras::DiscoverSource::PirateFace;
            v.panel = json!({"pirate": {
                "client": {"settings": {"seeding_enabled": false}, "torrents": []},
                "catalogue": {
                    "count": 2, "matches": 2,
                    "models": [{"repo":"one/A-GGUF"}, {"repo":"two/B-GGUF"}]
                }
            }});
            cx.notify();
        });
        w.render_frame(cx);
        let first = ("pf-choose-files", 0usize);
        let second = ("pf-choose-files", 1usize);
        let before = w.find(second).bounds();
        w.click(first, cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::ModelManage(_)))
        ));
        w.render_frame(cx);
        assert_eq!(view.read(cx).manage.pirate.opening, "one/A-GGUF");
        assert_eq!(w.find(first).disabled(), Some(true));
        assert_eq!(w.find(second).disabled(), Some(true));
        assert_eq!(w.find(second).bounds(), before);
        view.update(cx, |v, cx| {
            v.handle_operation_finished(
                crate::session::JobKind::Other,
                "work".into(),
                Ok(()),
                w,
                cx,
            );
        });
        w.render_frame(cx);
        assert_ne!(w.find(first).disabled(), Some(true));
    })
    .await;
}

#[cfg(voice_enabled)]
#[gpui_kit::test]
async fn voice_setup_waits_for_the_license_before_it_can_start(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Voice;
            v.models.clear();
            v.receive(
                Event::Panel(Page::Voice, voice_panel_fixture(false), String::new()),
                w,
                cx,
            );
            v.manage.voice_setup.data = json!({
                "supported": true, "enabled": false, "ready": false,
                "models": [{"label":"Talker","bytes":1_000_000_000_u64,"installed":false}],
                "engine": {"id":"fish-mlx","installed":false},
                "license": {
                    "id":"fish","version":"1","name":"Fish license","summary":"Terms",
                    "urls":["https://example.com/license"],"accepted":false
                },
                "download_bytes": 1_000_000_000_u64
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("voice-setup-read-license", 0usize)).is_some());
        assert_eq!(w.find("voice-setup-start").disabled(), Some(true));
        view.update(cx, |v, cx| {
            v.manage.voice_setup.accepted = true;
            cx.notify();
        });
        w.render_frame(cx);
        assert_ne!(w.find("voice-setup-start").disabled(), Some(true));
        // Nothing competes with the setup card for attention.
        assert!(w.try_find(("voice-fix", 0usize)).is_none());
        view.update(cx, |v, cx| {
            v.manage.voice_setup.data =
                json!({"supported": false, "ready": false, "reason": "Live voice needs more memory."});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("voice-setup-start").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn manage_filter_hides_admin_entries_and_errors_are_humanized(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        let index_of = |page: Page| {
            crate::shell::MANAGE
                .iter()
                .position(|(_, _, candidate)| *candidate == page)
                .unwrap()
        };
        let users = index_of(Page::Users);
        let devices = index_of(Page::Devices);
        let models = index_of(Page::Models);
        let web = index_of(Page::Preferences(crate::settings::Section::Web));
        let server = index_of(Page::Preferences(crate::settings::Section::Server));
        view.update(cx, |v, cx| {
            v.hosts.access = json!({
                "can_administer_users": false,
                "can_manage": false,
                "role": "member"
            });
            v.page = Page::Models;
            v.manage_page = Page::Models;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("manage", models)).is_some());
        assert!(w.try_find(("manage", users)).is_none());
        assert!(w.try_find(("manage", devices)).is_none());
        let visible = view.read(cx).manage_visible_indices("");
        assert!(!visible.contains(&users));
        assert!(!visible.contains(&devices));
        assert!(visible.contains(&models));
        let engine = index_of(Page::Preferences(Section::Engine));
        assert!(
            view.read(cx)
                .manage_visible_indices("reasoning budget")
                .contains(&engine)
        );
        let cors = view.read(cx).manage_visible_indices("cors");
        assert!(cors.contains(&web));
        assert!(cors.contains(&server));
        view.update(cx, |v, cx| {
            v.manage_filter
                .update(cx, |input, cx| input.set_value("cors", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("manage", web)).is_some());
        assert!(w.try_find(("manage", models)).is_none());
        // Hiding the sidebar stays allowed while viewing a Manage page.
        w.click("sidebar", cx);
        assert!(!view.read(cx).sidebar_visible);
        assert!(view.read(cx).page == Page::Models);

        let raw = "error sending request for url (https://lab.example/api/v1/models)";
        view.update(cx, |v, cx| {
            v.status = raw.into();
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("status-details-toggle").is_some());
        w.click("status-details-toggle", cx);
        w.render_frame(cx);
        assert!(w.try_find("status-details").is_some());
        w.click("copy-status-details", cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(raw.to_owned())
        );
        assert_eq!(
            view.read(cx).window_title_applied,
            "Model Library — Brazier"
        );
        view.update(cx, |v, _| {
            v.status.clear();
            v.page = Page::Chat;
            v.chat = "saved".into();
            v.chats = vec![json!({"id":"saved","title":"Saved chat"})];
        });
        w.render_frame(cx);
        assert_eq!(view.read(cx).window_title_applied, "Saved chat — Brazier");
    })
    .await;
}

#[gpui_kit::test]
async fn host_selector_shows_health_and_navigates_with_arrow_keys(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.click("host", cx);
        view.update(cx, |v, cx| {
            v.hosts.health.insert(
                crate::hosts::local_health_key(),
                crate::hosts::HostHealth::from_payload(&json!({
                    "status": "connected",
                    "version": "1.4.0",
                    "uptime_ms": 60_000,
                    "restarted": true,
                    "daemon": {"instance_id": "local", "display_name": "This Mac"},
                    "user": {"name": "Ana", "role": "admin"},
                    "access": {
                        "can_manage": true,
                        "can_use_agent": true,
                        "can_use_computer": false,
                        "role": "admin",
                        "allowed_scopes": ["inference", "management", "agent"],
                        "warnings": []
                    },
                    "advice": "The host restarted since this session connected."
                })),
            );
            v.hosts.access = json!({
                "can_manage": true,
                "can_use_agent": true,
                "can_use_computer": false,
                "allowed_scopes": ["inference", "management", "agent"]
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("test-active-host").is_some());
        assert!(w.try_find("host-open-agent-settings").is_some());
        assert!(w.try_find("host-open-computer-settings").is_some());
        w.press("down", cx);
        w.render_frame(cx);
        assert_eq!(view.read(cx).hosts.selected, 1);
        w.press("enter", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Reconnect(id))) if id == "lab"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn computer_auto_step_cap_is_per_task_and_rearms_after_new_task(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Steps("browser".into());
            let mut steps = vec![json!({"role":"user","content":"Open the page"})];
            for index in 0..24 {
                steps.push(json!({
                    "role":"tool",
                    "action":{"type":"left_click","x":index,"y":index},
                    "result":{"status":"ok"}
                }));
            }
            v.panel = json!({
                "session": {"id":"browser","target":"browser","status":"active"},
                "steps": steps,
                "pending": null,
                "proposal": null
            });
            v.computer.auto_loop = true;
            v.computer.auto_session = Some("browser".into());
            v.computer.auto_armed = true;
            v.advance_computer_auto(cx);
            assert!(requests.try_recv().is_err());
            assert!(v.computer.auto_session.is_none());
            assert!(v.notice.contains("24-step limit"));

            v.panel["steps"]
                .as_array_mut()
                .unwrap()
                .push(json!({"role":"user","content":"Check the footer"}));
            v.computer.pending_task_auto = Some(true);
            v.receive(
                Event::ComputerTaskPanel {
                    id: "browser".into(),
                    goal: "Check the footer".into(),
                    created: false,
                    data: v.panel.clone(),
                },
                w,
                cx,
            );
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Suggest(id, _))) if id == "browser"
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn zot_background_activity_load_more_is_visible_and_tasks_do_not_hide_tools_warning_on_settings(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, _requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Zots;
            v.panel = json!({
                "settings":{"persistent_agent_enabled":true},
                "access":{"additional_agents_allowed":true,"available_additional_slots":1},
                "agents":[{"id":"a","name":"Ada","status":"active","is_primary":false,"allowed_tools":[]}],
                "goals":[],
                "host_resources":{}
            });
            v.zots.selected_id = Some("a".into());
            v.zots.tab = crate::zots::ZotTab::Chat;
            v.zots.activity = vec![json!({
                "id":"act-1","agent_id":"a","status":"completed","title":"Check",
                "summary":"Done","detail":"Report body","created_at_ms":1_700_000_000_000i64
            })];
            v.zots.activity_total = 3;
            v.zots.activity_has_more = true;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("zot-tab-chat").is_some());
        w.click("zot-tab-tasks", cx);
        w.render_frame(cx);
        assert!(w.try_find("zot-load-more-activity").is_some());
        assert!(w.try_find(("zot-report", 0usize)).is_some());
        w.click(("zot-report", 0usize), cx);
        w.render_frame(cx);
        assert!(w.try_find(("zot-copy-report", 0usize)).is_some());
        w.click("zot-tab-settings", cx);
        w.render_frame(cx);
        assert!(w.try_find("zot-rename-header").is_some());
        assert!(w.try_find("zot-retire").is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn model_settings_pick_a_projector_and_put_context_first(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        let id = "gguf:org/model.gguf";
        view.update(cx, |v, cx| {
            v.page = Page::Profile(id.into());
            v.panel = json!({
                "projector_options": {
                    "auto": {"value": "mmproj-BF16.gguf", "label": "mmproj-BF16.gguf"},
                    "options": [
                        {"value": "mmproj-BF16.gguf", "label": "mmproj-BF16.gguf"},
                        {"value": "mmproj-F32.gguf", "label": "mmproj-F32.gguf"},
                    ],
                },
            });
            v.editor = crate::configure::Editor::open_with(
                id,
                &json!({"kind":"text"}),
                &json!({}),
                &json!({}),
                &json!({}),
                w,
                cx,
            );
        });
        w.render_frame(cx);
        let top = |w: &mut Window, id: &'static str| w.find(id).bounds().origin.y;
        assert!(top(w, "profile-group-context") < top(w, "projector-auto"));
        assert!(top(w, "projector-auto") < top(w, "draft-model-auto"));
        let chosen =
            |cx: &App| view.read(cx).editor.collect(cx).unwrap()["vision_projector"].clone();
        w.click(("projector-option", 1usize), cx);
        assert_eq!(chosen(cx), "mmproj-F32.gguf");
        w.click("projector-none", cx);
        assert_eq!(chosen(cx), "none");
        w.click("projector-auto", cx);
        assert!(chosen(cx).is_null());
    })
    .await;
}

#[gpui_kit::test]
async fn configure_unsaved_changes_require_confirmation_before_leaving(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Profile("gguf:org/model.gguf".into());
            v.editor = crate::configure::Editor::open_with(
                "gguf:org/model.gguf",
                &json!({"kind":"text","temperature":0.7}),
                &json!({"temperature":0.7}),
                &json!({}),
                &json!({}),
                w,
                cx,
            );
            v.editor.set_field_value("temperature", "1.5", w, cx);
            assert!(v.editor.dirty(cx));
            v.execute(&Entry::Visit(Page::Models), w, cx);
        });
        w.render_frame(cx);
        assert!(view.read(cx).page == Page::Profile("gguf:org/model.gguf".into()));
        assert!(w.try_find("unsaved-cancel").is_some());
        assert!(w.try_find("unsaved-discard").is_some());
        assert!(w.try_find("unsaved-save").is_some());
        w.click("unsaved-cancel", cx);
        assert!(view.read(cx).pending_confirm.is_none());
        assert!(view.read(cx).editor.dirty(cx));
        view.update(cx, |v, cx| {
            v.execute(&Entry::Visit(Page::Models), w, cx);
        });
        w.render_frame(cx);
        w.click("unsaved-discard", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Models)))
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn download_models_expands_versions_and_queues_the_whole_selection(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let repo = "bartowski/Inkling-2-Mini-GGUF";
        let parts = [
            "Inkling-2-Mini-Q4-00001-of-00002.gguf",
            "Inkling-2-Mini-Q4-00002-of-00002.gguf",
        ];
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.manage.discover_for_engine = "llama.cpp".into();
            v.manage.discover_results = json!({"data":[{"id":repo}]});
            v.manage.hub_files.insert(
                repo.into(),
                json!({
                    "data":[{"path":parts[0]}, {"path":parts[1]}],
                    "projector_filename":"mmproj.gguf"
                }),
            );
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(
            w.find(("hub-toggle", 0usize)).label(),
            Some("Choose version")
        );
        w.click(("hub-toggle", 0usize), cx);
        assert!(w.try_find(("hub-quant", 1usize)).is_none());
        w.click(("hub-quant", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::ModelManage(crate::domains::models::requests::Edit::HubDownload(
                source, "llama.cpp", files
            )))) if source == repo && files == [parts[0], parts[1], "mmproj.gguf"]
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn download_panel_pauses_a_model_and_its_projector_together(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.download_tracker.expanded = true;
            v.downloads = ["model.gguf", "mmproj.gguf"]
                .into_iter()
                .map(|file| {
                    json!({
                        "id":file, "repo_id":"org/vision-GGUF", "filename":file, "kind":"gguf",
                        "status":"downloading", "download_group":"batch"
                    })
                })
                .collect();
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("modal-dl", 16usize)).is_none());
        w.click(("modal-dl", 0usize), cx);
        for file in ["model.gguf", "mmproj.gguf"] {
            assert!(
                matches!(requests.try_recv(), Ok(Job::Work(Command::Transfer(id, op)))
                if id == file && op == "pause")
            );
        }
    })
    .await;
}

#[gpui_kit::test]
async fn downloads_show_setup_cancel_progress_clear_count_and_stale_badge(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Downloads;
            v.downloads = vec![
                json!({"id":"done","status":"completed","label":"Done job"}),
                json!({"id":"failed","status":"failed","label":"Failed job","error":"disk full"}),
                json!({"id":"running","status":"downloading","label":"Active job"}),
            ];
            v.manage.setups = vec![json!({
                "id": "setup-1",
                "recommendation_id": "qwen",
                "title": "Qwen setup",
                "status": "running",
                "can_cancel": true,
                "progress": {"percent": 50.0, "completed": 1, "total": 2, "current_step": "Download model"},
                "steps": [{"label": "Download model", "status": "running"}]
            })];
            v.manage.downloads_stale = true;
            cx.notify();
        });
        w.render_frame(cx);
        view.update(cx, |v, cx| {
            v.repo.update(cx, |field, cx| field.set_value("invalid", w, cx));
            v.file.update(cx, |field, cx| field.set_value("model.txt", w, cx));
        });
        w.click("download", cx);
        assert_eq!(
            view.read(cx).download_error.as_deref(),
            Some("Enter an owner/repo and a .gguf filename.")
        );
        view.update(cx, |v, _| v.download_error = None);
        assert_eq!(
            w.find("clear-finished-downloads").label(),
            Some("Clear 2 finished")
        );
        assert!(w.try_find("cancel-setup-setup-1").is_some());
        w.click("clear-finished-downloads", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::ModelManage(
                crate::domains::models::requests::Edit::ClearFinished
            )))
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn build_page_requires_trust_for_a_fork_before_enabling_build(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Build;
            v.panel = json!({});
            v.manage.hardware = json!({
                "os": "macos",
                "architecture": "aarch64",
                "targets": [{"id":"cpu","name":"CPU","available":true,"detail":"Compatible fallback"}]
            });
            v.prefill_build(
                "llama.cpp",
                "https://github.com/someone/llama.cpp",
                "main",
                None,
                w,
                cx,
            );
            v.manage.build_trusted = false;
            cx.notify();
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Build)))
        ));
        w.render_frame(cx);
        assert!(w.try_find("build-trust").is_some());
        assert!(!view.read(cx).manage.build_trusted);
        view.update(cx, |v, cx| {
            v.manage.build_trusted = true;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(view.read(cx).manage.build_trusted);
    })
    .await;
}

#[gpui_kit::test]
async fn a_failed_load_offers_its_fork_for_that_model_only(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let model = "gguf:acme/dory/dory.gguf";
        let log = "llama-server exited during startup with exit status: 1:\n\
            0.00 E llama_model_load: error loading model: unknown model architecture: 'dory2'";
        let error = crate::daemon::host_error(
            format!("{log}\n\nThe model README links custom runtime forks:\n• llama.cpp"),
            &json!({"brazier": {"fork_hints": [{
                "engine": "llama.cpp",
                "repository": "https://github.com/acme/llama.cpp",
                "revision": "c7a2009584dc",
            }]}}),
        );
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.models = vec![json!({"id": "other"})];
            v.models_loaded = true;
            let failure = crate::domains::chat::ModelFailure::new(model.into(), &error);
            assert_eq!(failure.message, log);
            assert!(failure.summary().contains("dory2"));
            v.status = failure.message.clone();
            v.model_error = Some(failure);
            cx.notify();
        });
        w.render_frame(cx);
        // The page shows the log once, with its own copy button.
        assert!(w.try_find("copy-model-error").is_some());
        assert!(w.try_find("copy-chat-status").is_none());

        // Retry loads the model that failed, though none is selected.
        w.click("retry-model-load", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == model));
        view.update(cx, |v, cx| {
            v.model_operation = None;
            v.model_error = Some(crate::domains::chat::ModelFailure::new(
                model.into(),
                &error,
            ));
            v.status.clear();
            cx.notify();
        });
        w.render_frame(cx);

        w.click(("build-fork", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Build)))
        ));
        view.update(cx, |v, cx| {
            let plan = v.build.plan(&v.manage.hardware, cx).unwrap();
            assert_eq!(plan["repository"], "https://github.com/acme/llama.cpp");
            assert_eq!(plan["revision"], "c7a2009584dc");
            assert_eq!(v.manage.build_model.as_deref(), Some(model));
            assert!(!v.manage.build_trusted);

            // Finishing assigns the build and loads the model that was waiting.
            v.finish_build(Some(model.into()));
            assert!(v.notice.contains("assigned to dory"));
        });
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == model));
    })
    .await;
}

#[gpui_kit::test]
async fn computer_model_picker_loads_saved_choice_without_changing_chat(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Computer;
            v.model = "chat-model".into();
            v.models = vec![json!({"id":"vision","capabilities":{"computer_use":true}})];
            v.computer.model = "vision".into();
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(w.find("picker").label(), Some("Choose Model"));
        w.click("picker", cx);
        w.click(("entry", 0usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == "vision"));
        view.update(cx, |v, cx| {
            finish_model_load(v, "vision", w, cx);
            assert_eq!(v.model, "chat-model");
            assert_eq!(v.loaded_picker_model(), "vision");
            v.page = Page::Chat;
            assert_eq!(v.loaded_picker_model(), "");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn late_instant_page_responses_cannot_reverse_navigation(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.loading_page = Some(Page::Voice);
            v.navigate(Page::Generate);
            assert!(v.loading_page.is_none());
            v.loading_page = Some(Page::Voice);
            v.receive(
                Event::Panel(Page::Generate, json!({}), String::new()),
                w,
                cx,
            );
            assert!(v.loading_page == Some(Page::Voice));
            v.page = Page::Voice;
            v.loading_page = Some(Page::Generate);
            v.receive(
                Event::Panel(Page::Generate, json!({"data":[]}), String::new()),
                w,
                cx,
            );
            assert!(v.page == Page::Generate);
            assert!(v.loading_page.is_none());
            v.receive(Event::Panel(Page::Voice, json!({}), String::new()), w, cx);
            assert!(v.page == Page::Generate);
            assert_eq!(v.panel["data"], json!([]));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn generation_opens_blank_and_only_selects_an_explicit_or_new_result(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, _, w, cx| {
        let history = json!({"data":[{"id":"old", "prompt":"past prompt"}]});
        view.update(cx, |v, cx| {
            v.loading_page = Some(Page::Generate);
            v.receive(
                Event::Panel(Page::Generate, history.clone(), String::new()),
                w,
                cx,
            );
        });
        w.render_frame(cx);
        assert!(w.try_find("save-gen").is_none());
        w.click(("generation-history", 0usize), cx);
        w.render_frame(cx);
        assert!(w.try_find("save-gen").is_some());
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.loading_page = Some(Page::Generate);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("save-gen").is_none());
        assert!(view.read(cx).fields.generate.read(cx).value().is_empty());
        view.update(cx, |v, cx| {
            v.generation.awaiting_result = true;
            let updated = json!({"data":[{"id":"new","prompt":"new prompt"}, history["data"][0]]});
            v.receive(Event::Panel(Page::Generate, updated, String::new()), w, cx);
            assert_eq!(v.generation.history_id.as_deref(), Some("new"));
        });
        w.render_frame(cx);
        w.click("new-generation", cx);
        w.render_frame(cx);
        assert!(w.try_find("save-gen").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn narrow_agent_header_keeps_status_between_sidebars(cx: &mut TestAppContext) {
    use gpui_kit::{Bounds, WindowBounds, px, size};
    for width in [560., 1216.] {
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::new(
                Default::default(),
                size(px(width), px(540.)),
            ))),
            ..Default::default()
        };
        in_workspace_with_options(cx, options, |view, _, w, cx| {
            view.update(cx, |v,cx| {
                v.page = Page::Agent("session".into());
                v.sidebar_visible = true;
                v.sidebar_width = px(320.);
                v.agent_team_open = width > 560.;
                v.panel = json!({
                    "session":{"id":"session","title":"Long session ".repeat(20),"model":"long-model-".repeat(20),"permission_mode":"ask","workspace_path":"/long/path".repeat(20)},
                    "sandbox":{"isolated":true,"backend":"macOS"},
                    "grants":[{"tool":"read"}]
                });
                cx.notify();
            });
            w.render_frame(cx);
            assert_eq!(w.viewport_size().width, px(width));
            let grants = w.find("session-grants-badge").bounds();
            let title = w.find("agent-session-title").bounds();
            let model = w.find("agent-session-model").bounds();
            assert!(title.bottom() <= model.top(), "{title:?} {model:?}");
            assert!(model.size.width > px(50.) && model.right() <= grants.left(), "{model:?} {grants:?}");
            assert!(grants.top() > w.find("delete-agent").bounds().bottom());
            assert!(grants.bottom() <= w.find("agent-session-prompt").bounds().top());
            assert!(w.find("permission-selector").bounds().right() <= w.find("toggle-team").bounds().left());
            assert!(w.find("manage").bounds().right() <= px(width));
            let left = if width > 560. { px(320.) } else { px(0.) };
            for id in ["agent-session-title","agent-session-worktree","permission-selector","toggle-team","session-grants-badge","delete-agent"] {
                let bounds = w.find(id).bounds();
                assert!(bounds.left() >= left && bounds.right() <= left + px(560.), "{id} {bounds:?}");
            }
            if width == 560. {
                w.click("sidebar",cx);
                assert!(view.read(cx).sidebar_overlay_open);
                w.click("sidebar",cx);
                assert!(view.read(cx).sidebar_visible);
                w.click("toggle-team",cx);
                w.render_frame(cx);
                w.click("close-team",cx);
                assert!(!view.read(cx).agent_team_open);
            }
        }).await;
    }
}

#[gpui_kit::test]
async fn goal_completion_sends_the_main_agent_objective(cx: &mut TestAppContext) {
    let mut requests = in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        w.input("/go", cx);
        w.press("tab", cx);
        w.input(" Run the tests", cx);
        assert_eq!(
            view.read(cx).fields.agent.read(cx).value().as_ref(),
            "/goal Run the tests"
        );
        w.press("enter", cx);
    })
    .await;
    assert!(
        matches!(requests.try_recv(), Ok(Job::Work(Command::Run(_,p,_))) if p=="/goal Run the tests")
    );
}

#[gpui_kit::test]
async fn agent_model_shortcut_targets_this_task_and_blocks_running_tasks(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let shortcut = if cfg!(target_os="macos") { "cmd-shift-m" } else { "ctrl-shift-m" };
        view.update(cx, |v, cx| {
            v.page = Page::Agent("here".into());
            v.panel = json!({"session":{"model":"remote:lab/coder"},"runs":[{"status":"running"}]});
            v.model = "chat".into();
            v.models = vec![json!({"id":"local"}), json!({"id":"remote:lab/coder"})];
            v.fields.agent.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("agent-remote-notice").is_some());
        w.press(shortcut, cx);
        assert!(view.read(cx).picker.is_none());
        assert!(view.read(cx).page == Page::Agent("here".into()));
        view.update(cx, |v, cx| {
            v.panel["runs"] = json!([]);
            cx.notify();
        });
        w.press(shortcut, cx);
        assert!(view.read(cx).picker == Some(Picker::Models));
        assert_eq!(view.read(cx).selected_index, 1);
        w.click(("entry", 0usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::LoadAgent(id,false))) if id=="local"));
        view.update(cx, |v, cx| finish_model_load(v, "local", w, cx));
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::SetAgentModel(session, model)))
            if session=="here" && model=="local"));
        assert_eq!(view.read(cx).model,"chat");
        assert!(requests.try_recv().is_err());
    }).await;
}

#[gpui_kit::test]
async fn agent_setup_preserves_drafts_and_scopes_recommendations(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.models_loaded = true;
            v.models = vec![json!({"id":"image","operations":["image"]})];
            v.fields.agent.update(cx, |input, cx| {
                input.set_value("Keep my instructions", w, cx)
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("agent-recommended").is_some());
        w.click(("agent-suggestion", 1usize), cx);
        w.click(("agent-suggestion", 1usize), cx);
        let draft = view.read(cx).fields.agent.read(cx).value().to_string();
        assert_eq!(
            draft,
            "Keep my instructions\n\nRun the test suite and report what fails."
        );
        w.click("agent-recommended", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Recommendations)))
        ));
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(Page::Recommendations, json!({}), String::new()),
                w,
                cx,
            );
            assert_eq!(v.manage.setup_category, Some("agent"));
            assert_eq!(v.fields.agent.read(cx).value().as_ref(), draft);
            v.page = Page::Agents;
            v.hosts.access = json!({"can_manage":false});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("agent-recommended").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn chat_picker_highlights_the_send_destination_when_another_model_is_loaded(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.model = "remote:lab/test".into();
            v.models = vec![json!({"id":"local"}), json!({"id":"remote:lab/test"})];
            v.residency = json!({"model_id":"local"});
            v.execute(&Entry::ChooseModel, w, cx);
        });
        assert_eq!(view.read(cx).selected_index, 1);
        w.press("enter", cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id=="remote:lab/test")
        );
    })
    .await;
}

#[gpui_kit::test]
async fn agent_can_choose_remote_inference_on_this_computer(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let model = "remote:lab/gguf:example";
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.host = "This computer".into();
            v.models = vec![json!({"engine":"remote","name":"Lab · example","id":model})];
            cx.notify();
        });
        w.click("agent-execution", cx);
        assert!(view.read(cx).picker == Some(Picker::Hosts));
        w.press("escape", cx);
        w.render_frame(cx);
        assert!(view.read(cx).picker.is_none());
        w.click("picker", cx);
        assert!(view.read(cx).picker == Some(Picker::Models));
        w.click(("entry", 0usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Load(id))) if id == model));
        view.update(cx, |v, cx| {
            finish_model_load(v, model, w, cx);
            v.fields
                .agent
                .update(cx, |field, cx| field.set_value("Read the project", w, cx));
            v.submit_agent(w, cx);
        });
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::CreateAgent(id,..))) if id == model)
        );
    })
    .await;
}

#[gpui_kit::test]
async fn model_conflict_requires_a_decision_and_denied_clients_cannot_load(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v,cx| {
            v.hosts.access = json!({"can_manage":false});
            v.start(Job::Work(Command::Load("next".into())));
            assert!(requests.try_recv().is_err());
            v.hosts.access = json!({"can_manage":true});
            v.start(Job::Work(Command::Load("next".into())));
            assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::Load(_)))));
            v.receive(Event::OperationFinished(v.connection_generation, 1, crate::session::JobKind::Model, "work".into(),
                Err(anyhow::anyhow!("409 Conflict · Changing models will interrupt running tasks. Confirm to continue."))), w,cx);
            assert!(matches!(&v.pending_confirm,Some(super::ConfirmAction::ChangeModel(Some(id))) if id == "next"));
            assert!(requests.try_recv().is_err());
        });
    }).await;
}

#[gpui_kit::test]
async fn compacted_subagent_keeps_old_executions_out_of_live_actions(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v,cx| {
            v.page = Page::Agent("child".into());
            v.panel = json!({
                "session":{"id":"child","runtime_metadata":{"parent_session_id":"parent"}},
                "runs":[{"id":"run","status":"running"}],
                "data":[
                    {"role":"system","payload":{"activeGoal":null,"text":format!("Earlier in this session (90 messages compacted):\nCommands run: {}", "long command ; ".repeat(300))}},
                    {"role":"assistant","payload":{"text":"Continuing","toolCalls":[{"id":"current","name":"read"}]}}
                ],
                "tool_executions":[
                    {"run_id":"run","tool_call_id":"old","tool":"bash","status":"completed"},
                    {"run_id":"run","tool_call_id":"current","tool":"read","status":"completed"}
                ]
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("agent-actions",0usize)).is_some());
        assert!(w.try_find(("agent-actions",1usize)).is_none());
        w.click(("agent-compaction",0usize),cx);
        assert!(view.read(cx).details.contains("compaction:child:0"));
    }).await;
}

#[gpui_kit::test]
async fn slow_agent_snapshot_cannot_replace_live_events(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("remote".into());
            let snapshot = json!({"session":{"id":"remote"},"runs":[{"id":"run","status":"running"}],"data":[]});
            v.panel = snapshot.clone();
            let task = v.runtime.spawn(std::future::pending::<()>());
            v.agent_stream = Some((0,"remote".into(),"run".into(),task.abort_handle()));
            v.apply_agent_event("remote","run",json!({"sequence":5,"type":"message-committed","message":{"role":"assistant","text":"First"}}),cx);
            v.apply_agent_event("remote","run",json!({"sequence":6,"type":"text-delta","channel":"text","delta":"Next"}),cx);
            v.receive(Event::AgentSnapshot("remote".into(),snapshot),w,cx);
            assert_eq!(v.panel["data"][0]["payload"]["text"],"First");
            assert_eq!(v.agent_live_text,"Next");
            assert_eq!(v.agent_stream_cursor,6);
            v.abort_agent_stream();
        });
    }).await;
}

/// Sized like the longest real agent sessions: hundreds of messages, each tool
/// result in the transcript and again in the execution ledger.
fn long_agent_session(turns: usize) -> serde_json::Value {
    let mut data = vec![json!({"role":"user","payload":{"role":"user","text":"First request"}})];
    let mut executions = Vec::new();
    for turn in 0..turns {
        let call = format!("call-{turn}");
        data.push(json!({"role":"assistant","payload":{
            "text":format!("Step {turn}: **checking** `src/file_{turn}.rs` next.\n\n- one\n- two"),
            "reasoning":"I should look at the next file before editing it. ".repeat(30),
            "toolCalls":[{"id":call,"name":"read","arguments":{"path":format!("src/file_{turn}.rs")}}],
        }}));
        data.push(json!({"role":"tool","payload":{"tool":"read","toolCallId":call,"output":"let value = 1;\n".repeat(300)}}));
        executions.push(json!({"id":format!("exec-{turn}"),"run_id":"run","tool_call_id":call,"tool":"read","status":"completed","output_preview":"let value = 1;\n".repeat(300)}));
    }
    json!({
        "session":{"id":"session","title":"Long","model":"m","permission_mode":"ask","workspace_path":"/work"},
        "data":data, "tool_executions":executions, "runs":[]
    })
}

#[gpui_kit::test]
#[ignore = "prints frame times; run with --ignored --nocapture"]
async fn measure_long_agent_transcript_frames(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = long_agent_session(165);
            cx.notify();
        });
        for _ in 0..3 {
            w.render_frame(cx);
        }
        // Compare the same transcript with and without offscreen layout reuse.
        for rebuild in [true, false] {
            let started = std::time::Instant::now();
            for _ in 0..20 {
                view.update(cx, |v, cx| {
                    if rebuild {
                        v.agent_window.clear_measurements();
                    }
                    cx.notify();
                });
                w.render_frame(cx);
            }
            println!("FRAME rebuild={rebuild} {:?}", started.elapsed() / 20);
        }
    })
    .await;
}

#[gpui_kit::test]
async fn long_agent_transcript_opens_at_the_end_and_shows_earlier_messages(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = long_agent_session(60);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("agent-reasoning", 119usize)).is_some());
        assert!(w.try_find(("agent-reasoning", 1usize)).is_none());
        // Offsets count up from minus the hidden height, so this is how much
        // content lies below the visible part.
        let below = |view: &Entity<Desktop>, cx: &App| {
            let scroll = &view.read(cx).agent_scroll;
            scroll.max_offset().y + scroll.offset().y
        };
        view.update(cx, |v, _| v.agent_scroll_to_bottom());
        w.render_frame(cx);
        w.render_frame(cx);
        assert!(view.read(cx).agent_is_near_bottom());
        w.scroll(
            ("agent-reasoning", 119usize),
            gpui_kit::ScrollDelta::Pixels(gpui_kit::point(
                gpui_kit::px(0.),
                gpui_kit::px(1_000_000.),
            )),
            cx,
        );
        w.render_frame(cx);
        assert_eq!(view.read(cx).agent_scroll.offset().y, gpui_kit::px(0.));
        for _ in 0..2 {
            view.update(cx, |v, cx| {
                v.agent_scroll.set_offset(Default::default());
                cx.notify();
            });
            w.render_frame(cx);
            let reading = below(view, cx);
            w.click("agent-show-earlier", cx);
            for _ in 0..4 {
                w.render_frame(cx);
            }
            assert!(
                (below(view, cx) - reading).abs() < gpui_kit::px(2.),
                "{:?} {reading:?}",
                below(view, cx)
            );
        }
        assert!(w.try_find("agent-show-earlier").is_none());
        assert!(w.try_find(("agent-reasoning", 1usize)).is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn heavy_agent_rules_and_hooks_are_saved_on_their_own(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        open_settings(
            view,
            Section::Agent,
            json!({"command_rules":"allow ls","hooks":""}),
            w,
            cx,
        );
        view.update(cx, |view, cx| {
            view.settings.areas["command_rules"].update(cx, |area, cx| {
                area.set_value("deny git push", w, cx);
            });
        });
        w.click("save-settings", cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Work(Command::Configure(
            Change::Settings(Section::Agent, _, patch)
        ))) if patch == json!({"command_rules":"deny git push"}))
        );
    })
    .await;
}

#[gpui_kit::test]
async fn plan_review_and_undo_need_a_heavy_task(cx: &mut TestAppContext) {
    for (text, runtime, sent) in [
        ("/plan", "light", false),
        ("/plan add a flag", "light", false),
        ("/review", "light", false),
        ("/plan", "heavy", false),
        ("/plan Add a flag", "heavy", true),
        ("/review the parser", "heavy", true),
        ("/review", "heavy", true),
        ("/undo", "heavy", true),
    ] {
        in_workspace(cx, |view, requests, w, cx| {
            view.update(cx, |v, cx| {
                v.page = Page::Agent("session".into());
                v.panel =
                    json!({"session":{"id":"session","runtime_id":runtime},"data":[],"runs":[]});
                v.fields
                    .agent
                    .update(cx, |field, cx| field.set_value(text, w, cx));
                v.send_agent_input(false, w, cx);
            });
            let request = requests.try_recv();
            let expected = match &request {
                Ok(Job::Work(Command::Run(id, prompt, _))) => id == "session" && prompt == text,
                Ok(Job::Work(Command::UndoAgent(id, true))) => id == "session" && text == "/undo",
                Ok(_) => false,
                Err(_) => !sent,
            };
            assert!(
                expected && request.is_ok() == sent,
                "{text} in a {runtime} task"
            );
            let left = view.read(cx).fields.agent.read(cx).value();
            assert_eq!(left.as_ref(), if sent { "" } else { text });
        })
        .await;
    }
}

#[gpui_kit::test]
async fn tab_scrolls_the_page_to_the_focused_control(cx: &mut TestAppContext) {
    use gpui_kit::{Bounds, ScrollDelta, WindowBounds, point, px, size};
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            point(px(0.), px(0.)),
            size(px(1000.), px(500.)),
        ))),
        ..Default::default()
    };
    in_workspace_with_options(cx, options, |view, _, w, cx| {
        const LAST: &str = "computer-agent-without-asking";
        open_settings(view, Section::Computer, json!({}), w, cx);
        w.render_frame(cx);
        assert!(!w.find(LAST).visible(), "it must start below the fold");

        w.focus_next(cx);
        let mut presses = 0;
        while w.find(LAST).focused() != Some(true) {
            assert!(presses < 100, "Tab never reached the control");
            w.press("tab", cx);
            presses += 1;
        }
        w.render_frame(cx);
        assert!(w.find(LAST).visible(), "Tab left the page where it was");

        // Focus stays behind when the page is scrolled by hand.
        let before = w.find(LAST).bounds().top();
        w.scroll(LAST, ScrollDelta::Pixels(point(px(0.), px(20.))), cx);
        w.render_frame(cx);
        w.render_frame(cx);
        assert!(w.find(LAST).bounds().top() > before);
    })
    .await;
}

#[gpui_kit::test]
async fn live_agent_screen_ignores_late_replies_and_respects_dismissal(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            let screens = || {
                vec![json!({
                    "id":"live", "target":"android", "device_id":"emulator-5554",
                    "viewport":{"width":720, "height":1280}
                })]
            };
            v.page = Page::Agent("first".into());
            v.sync_computer_stream(cx);
            let empty = v.agent_screen_request();
            v.apply_live_agent_sessions(empty, true, Ok(vec![]), w, cx);
            assert!(!v.computer.live.open);
            let stale = v.agent_screen_request();
            let request = v.agent_screen_request();
            v.apply_live_agent_sessions(stale, true, Ok(screens()), w, cx);
            assert!(!v.computer.live.open);
            v.apply_live_agent_sessions(request, true, Ok(screens()), w, cx);
            assert!(v.computer.live.open);
            assert_eq!(v.computer.live.session_id.as_deref(), Some("live"));
            assert_eq!(v.computer.live.device_id.as_deref(), Some("emulator-5554"));

            let previous = v.agent_screen_request();
            v.page = Page::Agent("second".into());
            v.sync_computer_stream(cx);
            v.apply_live_agent_sessions(previous, true, Ok(screens()), w, cx);
            assert!(v.computer.live.session_id.is_none());
            assert!(v.computer.live.agent_sessions.is_empty());
            v.toggle_live_sidebar(w, cx);
            let dismissed = v.agent_screen_request();
            v.apply_live_agent_sessions(dismissed, true, Ok(screens()), w, cx);
            assert!(!v.computer.live.open);
            assert!(v.computer.live.session_id.is_none());

            v.toggle_live_sidebar(w, cx);
            let previous_host = v.agent_screen_request();
            v.connection_generation += 1;
            v.apply_live_agent_sessions(previous_host, true, Ok(screens()), w, cx);
            assert!(v.computer.live.session_id.is_none());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn live_device_requires_a_choice_and_preserves_a_manual_session(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agent("task".into());
            v.queue_client = Some(crate::session::QueueClient::fixture(
                v.connection_generation,
                v.runtime.clone(),
            ));
            v.toggle_live_sidebar(w, cx);
            v.set_live_sidebar_target("android", w, cx);
            v.apply_live_devices(
                v.connection_generation,
                v.computer.live.discovery,
                Ok(json!({"android":{"devices":[
                    {"serial":"private-phone", "online":true},
                    {"serial":"emulator-5554", "online":true}
                ]}})),
                cx,
            );
            assert!(v.computer.live.device_id.is_none());
            v.start_live_session(cx);
            assert!(requests.try_recv().is_err());
            assert!(v.computer.live.error.is_some());
            v.computer.live.device_id = Some("emulator-5554".into());
            v.start_live_session(cx);
            let Ok(Job::StartLive(request, target, _, device)) = requests.try_recv() else {
                panic!("expected a live session to be requested");
            };
            assert_eq!(target, "android");
            assert_eq!(device.as_deref(), Some("emulator-5554"));
            v.apply_live_session_attached(
                request,
                Ok(json!({
                    "id":"selected", "target":target, "device_id":device
                })),
                w,
                cx,
            );
            let list = v.agent_screen_request();
            v.apply_live_agent_sessions(
                list,
                true,
                Ok(vec![json!({"id":"automated", "target":"browser"})]),
                w,
                cx,
            );
            assert_eq!(v.computer.live.session_id.as_deref(), Some("selected"));
            assert_eq!(v.computer.live.agent_sessions[0]["id"], "automated");
            assert_eq!(v.computer_stream.as_ref().unwrap().1, "selected");
            v.toggle_live_sidebar(w, cx);
            assert!(v.computer_stream.is_none());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn live_device_sidebar_toggles_across_chat_and_agent_and_shows_devices(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, _, w, cx| {
        // Initially closed on Chat; toolbar toggle opens it.
        w.render_frame(cx);
        assert!(w.try_find("live-sidebar-toggle").is_some());
        assert!(w.try_find("live-tab-browser").is_none());

        w.click("live-sidebar-toggle", cx);
        w.render_frame(cx);
        assert!(view.read(cx).computer.live.open);
        assert!(w.try_find("live-tab-browser").is_some());
        assert!(w.try_find("live-tab-android").is_some());
        assert!(w.try_find("live-tab-ios_simulator").is_some());

        // Populate discovered Android + iOS devices and verify switching tabs renders them.
        view.update(cx, |v, cx| {
            let host_gen = v.connection_generation;
            v.apply_live_devices(
                host_gen,
                v.computer.live.discovery,
                Ok(json!({
                    "browser": {"available": true},
                    "isolated": {"available": false},
                    "android": {
                        "available": true,
                        "devices": [{"serial": "emulator-5554", "state": "device", "model": "Pixel_8", "is_emulator": true, "online": true}],
                        "avds": ["Pixel_8_API_35"]
                    },
                    "ios_simulator": {
                        "available": true,
                        "supported_os": true,
                        "simctl_available": true,
                        "idb_available": true,
                        "devices": [{"udid": "SIM-1", "name": "iPhone 16 Pro", "runtime": "iOS 18.2", "state": "Booted", "available": true, "booted": true}]
                    }
                })),
                cx,
            );
        });
        w.click("live-tab-android", cx);
        w.render_frame(cx);
        assert_eq!(view.read(cx).computer.live.target, "android");
        assert!(w.try_find(("live-android-dev", 0usize)).is_some());
        assert!(w.try_find(("live-boot-avd", 0usize)).is_some());

        w.click("live-tab-ios_simulator", cx);
        w.render_frame(cx);
        assert_eq!(view.read(cx).computer.live.target, "ios_simulator");
        assert!(w.try_find(("live-ios-dev", 0usize)).is_some());

        // Also docks beside an active Agent workspace.
        view.update(cx, |v, cx| {
            v.page = Page::Agent("agent-1".into());
            v.panel = json!({"session":{"id":"agent-1","title":"Mobile QA"},"data":[],"runs":[]});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("live-tab-ios_simulator").is_some());

        // Closing via the sidebar X button hides it cleanly.
        w.click("live-sidebar-close", cx);
        w.render_frame(cx);
        assert!(!view.read(cx).computer.live.open);
        assert!(w.try_find("live-tab-browser").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn computer_control_page_keeps_computer_sessions_sidebar(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Control;
            v.panel = json!({
                "session": {"id": "desk-1", "target": "desktop"},
                "sessions": [{"id": "desk-1", "title": "Desktop task", "target": "desktop"}],
                "steps": []
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("add-computer").is_some());
        assert!(w.try_find(("history-item", 0usize)).is_some());
        assert!(w.try_find("zot-new").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn unsent_chat_and_attachment_survive_navigation_but_private_drafts_do_not(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("note.txt");
    std::fs::write(&file, b"note").unwrap();
    in_workspace(cx, |view, _, w, cx| {
        w.input("unsent", cx);
        view.update(cx, |v, cx| {
            v.attach_paths([file.clone()], cx);
            v.receive(Event::Thread("other".into(), vec![]), w, cx);
            assert!(!v.options.has_attachments());
            v.sidebar_overlay_open = true;
            v.new_chat(false, w, cx);
            assert!(!v.sidebar_overlay_open);
            assert_eq!(v.draft.read(cx).value().as_ref(), "unsent");
            assert_eq!(v.options.files, vec![file.clone()]);
            assert_eq!(v.attached_file_sizes.get(&file), Some(&4));
            v.new_chat(true, w, cx);
            assert!(v.draft.read(cx).value().is_empty());
            assert!(!v.options.has_attachments());
        });
        w.input("private text", cx);
        view.update(cx, |v, cx| v.new_chat(false, w, cx));
        w.render_frame(cx);
        w.click("discard", cx);
        let v = view.read(cx);
        assert!(!v.options.private);
        assert_eq!(v.draft.read(cx).value().as_ref(), "unsent");
        assert_eq!(v.options.files, vec![file.clone()]);
        assert!(v.drafts.is_empty());
    })
    .await;
}

#[gpui_kit::test]
async fn retry_after_save_regenerates_once_and_keeps_the_next_draft(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        start_chat_turn(view, requests, w, cx, "thread", "repeat");
        w.input("repeat", cx);
        view.update(cx, |v, cx| {
            v.receive(Event::Saved("u1".into()), w, cx);
            v.receive(Event::StreamThread("thread".into(), vec![json!({"id":"u1","role":"user","content":"repeat"})]), w, cx);
            v.receive(Event::StreamFinished("thread".into(), Err(anyhow::anyhow!("engine stopped"))), w, cx);
            assert!(v.failed_send.is_none());
            assert!(v.failed_regenerate.is_some());
            assert!(v.notice.is_empty() && v.status.is_empty());
            assert!(v.send_error.as_deref().unwrap().contains("engine stopped"));
            assert_eq!(v.messages.len(), 1);
            v.model = "replacement".into();
            v.options.files.push("next-draft.txt".into());
            assert_eq!(v.draft.read(cx).value().as_ref(), "repeat");
        });
        w.render_frame(cx);
        w.click("retry-send", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Turn(_, job))
            if matches!(&*job, Job::Regenerate { history, model, options, .. }
                if history.len() == 1 && history[0]["id"] == "u1" && model == "replacement" && !options.has_attachments())));
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "repeat");
        assert!(view.read(cx).options.has_attachments());
    }).await;
}

#[gpui_kit::test]
async fn retry_before_save_never_submits_a_different_draft(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        start_chat_turn(view, requests, w, cx, "thread", "first");
        w.input("not ready to send", cx);
        view.update(cx, |v, cx| {
            v.receive(Event::StreamFinished("thread".into(), Err(anyhow::anyhow!("offline"))), w, cx);
            assert!(v.messages.is_empty());
        });
        w.render_frame(cx);
        w.click("retry-send", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Turn(_, job))
            if matches!(&*job, Job::Send { prompt, history, .. } if prompt == "first" && history.is_empty())));
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "not ready to send");
    }).await;
}

#[gpui_kit::test]
async fn sidebar_search_is_scoped_and_escape_returns_to_composer(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.new_chat(true, w, cx);
            v.draft.update(cx, |s, cx| s.set_value("private", w, cx));
            v.draft_nonempty = true;
            v.execute(&Entry::Search, w, cx);
        });
        w.render_frame(cx);
        assert!(view.read(cx).search.read(cx).focus_handle(cx).is_focused(w));
        w.input("new", cx);
        assert_eq!(view.read(cx).search.read(cx).value().as_ref(), "new");
        w.press("enter", cx);
        let Ok(Job::Search(request, q)) = requests.try_recv() else {
            panic!("expected message search")
        };
        assert_eq!(q, "new");
        view.update(cx, |v, cx| {
            assert!(v.after_discard.is_none());
            assert!(v.options.private);
            let stale = request.wrapping_sub(1);
            v.receive(
                Event::OperationFinished(
                    v.connection_generation,
                    1,
                    crate::session::JobKind::Search,
                    stale.to_string(),
                    Err(anyhow::anyhow!("old")),
                ),
                w,
                cx,
            );
            assert!(v.searching);
            assert!(v.search_error.is_none());
            v.receive(
                Event::Matches(request, q, vec![json!({"id":"fresh"})]),
                w,
                cx,
            );
            v.receive(Event::Matches(stale, "new".into(), vec![]), w, cx);
            assert_eq!(v.matches.as_ref().unwrap().1[0]["id"], "fresh");
        });
        w.press("escape", cx);
        let v = view.read(cx);
        assert!(v.search.read(cx).value().is_empty());
        assert!(v.draft.read(cx).focus_handle(cx).is_focused(w));
        assert_eq!(v.draft.read(cx).value().as_ref(), "private");
    })
    .await;
}

#[gpui_kit::test]
async fn empty_chat_links_to_downloads_and_respects_host_permissions(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.models_loaded = true;
            v.session = json!({"access":{"can_manage":false}});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("setup").is_none());
        assert!(w.try_find("browse-models").is_none());
        assert!(w.try_find("open-connections").is_some());
        view.update(cx, |v, cx| {
            v.session = json!({"access":{"can_manage":true}});
            cx.notify();
        });
        w.render_frame(cx);
        w.click("browse-models", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Discover)))
        ));
    })
    .await;
}

#[gpui_kit::test]
async fn enter_queues_after_the_saved_answer_and_undo_restores_text(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        start_chat_turn(view, requests, w, cx, "", "First");
        view.update(cx, |v, cx| {
            v.receive(Event::Ready, w, cx);
            v.draft.read(cx).focus_handle(cx).focus(w, cx);
        });
        w.input("Second", cx);
        w.press("enter", cx);
        assert!(requests.try_recv().is_err());
        assert_eq!(view.read(cx).queued_follow_up(), Some("Second"));
        w.render_frame(cx);
        w.click("unqueue-follow-up", cx);
        assert!(view.read(cx).queued_follow_up().is_none());
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "Second");
        w.press("enter", cx);
        view.update(cx, |v, cx| {
            v.receive(Event::Created("saved".into(), "First".into()), w, cx);
            v.receive(Event::Saved("u".into()), w, cx);
            v.receive(Event::StreamThread("saved".into(), vec![
                json!({"id":"u", "role":"user", "content":"First"}),
                json!({"id":"a", "role":"assistant", "content":"Answer", "parent_id":"u"})
            ]), w, cx);
            assert_eq!(v.queued_follow_up(), Some("Second"));
            v.receive(Event::StreamFinished("saved".into(), Ok(())), w, cx);
            assert_eq!(v.turn_coordinator_key.as_deref(), Some("saved"));
            assert!(v.queued_follow_up().is_none());
            assert_eq!(v.messages.last().unwrap()["parent_id"], "a");
        });
        assert!(matches!(requests.try_recv(), Ok(Job::Turn(_, job))
            if matches!(&*job, Job::Send { history, chat, prompt, .. }
                if chat == "saved" && prompt == "Second" && history.len() == 2 && history[1]["id"] == "a")));
        assert!(requests.try_recv().is_err());
    }).await;
}

#[gpui_kit::test]
async fn stopping_or_switching_chats_never_dispatches_a_queued_follow_up(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let active = start_chat_turn(view, requests, w, cx, "one", "First");
        view.update(cx, |v, cx| {
            v.draft.update(cx, |s, cx| s.set_value("Follow up", w, cx));
            v.send(w, cx);
            v.stop_response(w, cx);
            assert_eq!(v.draft.read(cx).value().as_ref(), "Follow up");
            assert!(matches!(requests.try_recv(), Ok(Job::StopTurn(id)) if id == active));
            v.receive(Event::StreamFinished("one".into(), Ok(())), w, cx);
            assert!(requests.try_recv().is_err());
        });
        start_chat_turn(view, requests, w, cx, "two", "First");
        view.update(cx, |v, cx| {
            v.draft
                .update(cx, |s, cx| s.set_value("Do not send elsewhere", w, cx));
            v.send(w, cx);
            v.receive(Event::Thread("three".into(), vec![]), w, cx);
            v.receive(Event::StreamFinished("two".into(), Ok(())), w, cx);
            assert!(v.draft.read(cx).value().is_empty());
            assert!(requests.try_recv().is_err());
            v.receive(Event::Thread("two".into(), vec![]), w, cx);
            assert_eq!(v.draft.read(cx).value().as_ref(), "Do not send elsewhere");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn latest_chat_selection_wins_and_navigation_cancels_an_open(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.start(Job::Open("first".into()));
            v.start(Job::Open("second".into()));
            assert!(matches!(requests.try_recv(), Ok(Job::Open(id)) if id == "first"));
            assert!(matches!(requests.try_recv(), Ok(Job::Open(id)) if id == "second"));
            v.receive(Event::SelectedThread("second".into(), vec![]), w, cx);
            v.receive(Event::SelectedThread("first".into(), vec![]), w, cx);
            assert_eq!(v.chat, "second");
            v.start(Job::Open("third".into()));
            v.new_chat(false, w, cx);
            v.receive(Event::SelectedThread("third".into(), vec![]), w, cx);
            assert!(v.chat.is_empty());
            assert!(v.opening_chat.is_none());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn shortcuts_survive_removal_of_the_focused_editor(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        w.render_frame(cx);
        assert!(view.read(cx).draft.read(cx).focus_handle(cx).is_focused(w));
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            cx.notify();
        });
        w.render_frame(cx);
        w.render_frame(cx);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-k"
            } else {
                "ctrl-k"
            },
            cx,
        );
        assert!(view.read(cx).picker == Some(Picker::Commands));
    })
    .await;
}

#[gpui_kit::test]
async fn a_background_reply_updates_chat_without_leaving_the_current_page(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        start_chat_turn(view, requests, w, cx, "", "Question");
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.receive(Event::Created("new".into(), "Question".into()), w, cx);
            v.receive(Event::Saved("u".into()), w, cx);
            v.receive(
                Event::StreamThread(
                    "new".into(),
                    vec![
                        json!({"id":"u", "role":"user", "content":"Question"}),
                        json!({"id":"a", "role":"assistant", "parent_id":"u", "content":"Answer"}),
                    ],
                ),
                w,
                cx,
            );
            v.receive(Event::StreamFinished("new".into(), Ok(())), w, cx);
            assert!(v.page == Page::Discover);
            v.navigate(Page::Chat);
            assert_eq!(v.chat, "new");
            assert_eq!(v.messages[1]["content"], "Answer");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn background_save_failure_restores_the_prompt_only_in_its_chat(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        start_chat_turn(view, requests, w, cx, "", "Remember this");
        view.update(cx, |v, cx| {
            v.receive(Event::Thread("other".into(), vec![]), w, cx);
            v.draft
                .update(cx, |d, cx| d.set_value("Other draft", w, cx));
            v.receive(Event::Created("original".into(), "Title".into()), w, cx);
            v.receive(
                Event::StreamFinished("original".into(), Err(anyhow::anyhow!("offline"))),
                w,
                cx,
            );
            assert_eq!(v.draft.read(cx).value().as_ref(), "Other draft");
            assert!(v.failed_send.is_none());
            v.receive(Event::Thread("original".into(), vec![]), w, cx);
            assert_eq!(v.draft.read(cx).value().as_ref(), "Remember this");
            v.receive(Event::Thread("other".into(), vec![]), w, cx);
            assert_eq!(v.draft.read(cx).value().as_ref(), "Other draft");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn deleting_a_chat_drops_pending_and_queued_messages(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let active = start_chat_turn(view, requests, w, cx, "", "First");
        view.update(cx, |v, cx| {
            v.draft.update(cx, |d, cx| d.set_value("Second", w, cx));
            v.send(w, cx);
            v.receive(Event::Created("deleted".into(), "First".into()), w, cx);
            v.receive(Event::Removed("deleted".into()), w, cx);
            assert!(matches!(requests.try_recv(), Ok(Job::StopTurn(id)) if id == active));
            v.receive(
                Event::StreamFinished("deleted".into(), Err(anyhow::anyhow!("removed"))),
                w,
                cx,
            );
            assert!(requests.try_recv().is_err());
            assert!(v.pending_send.is_none());
            assert!(v.pending_chat_jobs.is_empty());
            assert!(v.drafts.is_empty());
            assert!(v.draft.read(cx).value().is_empty());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn modified_enter_interrupts_a_ready_reply_and_sends_the_new_draft(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let active = start_chat_turn(view, requests, w, cx, "active", "First");
        view.update(cx, |v, cx| {
            v.receive(Event::Ready, w, cx);
            v.draft.read(cx).focus_handle(cx).focus(w, cx);
        });
        w.input("Correction", cx);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-enter"
            } else {
                "ctrl-enter"
            },
            cx,
        );
        assert!(matches!(requests.try_recv(), Ok(Job::StopTurn(id)) if id == active));
        view.update(cx, |v, cx| {
            v.receive(Event::StreamFinished("active".into(), Ok(())), w, cx);
        });
        assert!(matches!(requests.try_recv(), Ok(Job::Turn(_, job))
            if matches!(&*job, Job::Send { prompt, .. } if prompt == "Correction")));
    })
    .await;
}

#[gpui_kit::test]
async fn long_history_renders_the_visible_rows_and_keeps_its_scroll_anchor(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, _, w, cx| {
        let messages = (0..200)
            .map(|i| {
                json!({"id":i.to_string(), "parent_id": (i>0).then(|| (i-1).to_string()),
                "role": if i % 2 == 0 { "user" } else { "assistant" },
                "content": format!("An example message **{i}** with `inline code` and some text.")})
            })
            .collect();
        view.update(cx, |v, cx| {
            v.receive(Event::Thread("long".into(), messages), w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(view.read(cx).scroll.item_count(), 200);
        assert!(view.read(cx).scroll.is_following_tail());
        assert!(w.try_find(("copy", 199usize)).is_some());
        assert!(w.try_find(("copy", 0usize)).is_none());
        view.update(cx, |v, cx| {
            v.scroll.scroll_to(gpui_kit::ListOffset {
                item_ix: 44,
                offset_in_item: gpui_kit::px(0.),
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("copy", 44usize)).is_some());
        assert!(w.try_find(("copy", 199usize)).is_none());
        assert!(w.try_find("jump-bottom").is_some());
        view.update(cx, |v, cx| {
            v.streaming = true;
            v.streaming_chat = v.chat.clone();
            v.streaming_revision = v.chat_revision;
            v.receive(Event::Delta("A long answer. ".repeat(300)), w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(view.read(cx).scroll.logical_scroll_top().item_ix, 44);
        w.click("jump-bottom", cx);
        w.render_frame(cx);
        assert!(view.read(cx).scroll.is_following_tail());
        assert!(w.try_find("jump-bottom").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn agent_drafts_survive_navigation_and_both_stages_of_failed_submission(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("photo.png");
    std::fs::write(&image, TINY_PNG).unwrap();
    let audio = dir.path().join("notes.wav");
    std::fs::write(&audio, b"RIFF").unwrap();
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Agents;
            v.model = "test".into();
            v.fields.agent.update(cx, |s, cx| s.set_value("Explore", w, cx));
            v.attach_agent_paths([image, audio.clone()], cx);
            v.send_agent_input(false, w, cx);
            assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::CreateAgent(_,prompt,_,_,images))) if prompt == "Explore" && images.len()==1));
            assert!(v.agent_images.is_empty() && v.fields.agent.read(cx).value().is_empty());
            v.receive(Event::OperationFinished(v.connection_generation,1,crate::session::JobKind::Agent,
                "agent-create".into(),Err(anyhow::anyhow!("workspace unavailable"))),w,cx);
            assert_eq!(v.fields.agent.read(cx).value().as_ref(), "Explore");
            assert_eq!(v.agent_images.len(), 1);
            assert_eq!(v.agent_audio.as_slice(), std::slice::from_ref(&audio));

            v.send_agent_input(false, w, cx);
            assert!(matches!(requests.try_recv(), Ok(Job::Work(Command::CreateAgent(..)))));
            v.receive(Event::AgentCreated("one".into()), w, cx);
            assert!(v.page == Page::Agent("one".into()));
            v.receive(Event::AgentRunPanel("one".into(),json!({"session":{"id":"one"},"runs":[],"data":[]}),"First run failed".into()), w, cx);
            v.receive(Event::OperationFinished(v.connection_generation,2,crate::session::JobKind::Agent,
                "agent-create".into(),Ok(())),w,cx);
            assert_eq!(v.fields.agent.read(cx).value().as_ref(), "Explore");
            assert_eq!(v.agent_images.len(), 1);

            v.receive(Event::Panel(Page::Agent("two".into()), json!({"session":{"id":"two"}}), String::new()), w, cx);
            assert!(v.fields.agent.read(cx).value().is_empty());
            assert!(v.agent_images.is_empty() && v.agent_audio.is_empty());
            v.fields.agent.update(cx, |s, cx| s.set_value("Other", w, cx));
            v.receive(Event::Panel(Page::Agent("one".into()), json!({"session":{"id":"one"}}), String::new()), w, cx);
            assert_eq!(v.fields.agent.read(cx).value().as_ref(), "Explore");
            assert_eq!(v.agent_images.len(), 1);
            assert_eq!(v.agent_audio, [audio]);
        });
    }).await;
}

#[gpui_kit::test]
async fn late_agent_run_cannot_switch_tasks_or_erase_an_identical_new_draft(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            let open = |id: &str| {
                Event::Panel(
                    Page::Agent(id.into()),
                    json!({"session":{"id":id},"runs":[],"data":[]}),
                    String::new(),
                )
            };
            v.receive(open("one"), w, cx);
            v.fields
                .agent
                .update(cx, |s, cx| s.set_value("Continue", w, cx));
            v.send_agent_input(false, w, cx);
            assert!(
                matches!(requests.try_recv(), Ok(Job::Work(Command::Run(id,_,_))) if id == "one")
            );
            v.receive(open("two"), w, cx);
            v.fields
                .agent
                .update(cx, |s, cx| s.set_value("Continue", w, cx));
            v.receive(
                Event::AgentSent(
                    "one".into(),
                    "Continue".into(),
                    json!({"id":"run","sessionId":"one"}),
                ),
                w,
                cx,
            );
            v.receive(
                Event::AgentRunPanel("one".into(), json!({"session":{"id":"one"}}), String::new()),
                w,
                cx,
            );
            v.receive(
                Event::OperationFinished(
                    v.connection_generation,
                    3,
                    crate::session::JobKind::Agent,
                    "agent-run:one".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert!(v.page == Page::Agent("two".into()));
            assert_eq!(v.panel["session"]["id"], "two");
            assert_eq!(v.panel["runs"], json!([]));
            assert_eq!(v.panel["data"], json!([]));
            assert_eq!(v.fields.agent.read(cx).value().as_ref(), "Continue");
            v.receive(open("one"), w, cx);
            assert!(v.fields.agent.read(cx).value().is_empty());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn long_sidebar_only_renders_visible_chats(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.chats = (0..400)
                .map(|i| {
                    json!({"id":format!("c{i}"),"title":format!("Conversation {i}"),
                    "updated_at":"2026-01-14 13:45:56"})
                })
                .collect();
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(view.read(cx).history_scroll.item_count(), 400);
        assert!(w.try_find(("chat", 0usize)).is_some());
        assert!(w.try_find(("chat", 399usize)).is_none());
        view.update(cx, |v, cx| {
            v.history_scroll.scroll_to_end();
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("chat", 0usize)).is_none());
        assert!(w.try_find(("chat", 399usize)).is_some());
        w.click(("chat", 399usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Open(id)) if id == "c399"));
        view.update(cx, |v, cx| {
            v.search
                .update(cx, |input, cx| input.set_value("conversation 123", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(view.read(cx).history_scroll.item_count(), 1);
        w.click(("chat", 0usize), cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Open(id)) if id == "c123"));
    })
    .await;
}

#[gpui_kit::test]
async fn saved_chat_appears_immediately_and_keeps_its_live_reply_across_navigation(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        start_chat_turn(view, requests, w, cx, "", "Question");
        let history = vec![json!({"id":"u", "role":"user","content":"Question"})];
        view.update(cx, |v, cx| {
            v.receive(Event::Created("running".into(), "Question".into()), w, cx);
            v.receive(Event::Saved("u".into()), w, cx);
            v.receive(
                Event::StreamThread("running".into(), history.clone()),
                w,
                cx,
            );
            v.receive(Event::Delta("Before ".into()), w, cx);
            assert_eq!(v.chats[0]["id"], "running");
            cx.notify();
        });
        w.render_frame(cx);
        w.click(("chat", 0usize), cx);
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            assert_eq!(v.reply, "Before ");
            v.receive(Event::Thread("other".into(), vec![]), w, cx);
            v.status = "Other status".into();
            v.receive(Event::Delta("and ".into()), w, cx);
            v.receive(Event::Stats(json!({"completion_tokens":2})), w, cx);
            assert_eq!(v.status, "Other status");
            assert!(v.stats.is_empty());
            assert!(!v.streaming_this_chat());
            v.new_chat(true, w, cx);
            assert!(!v.incognito_has_content(cx));
            v.new_chat(false, w, cx);
            v.start(Job::Open("running".into()));
            assert!(matches!(requests.try_recv(), Ok(Job::Open(id)) if id == "running"));
            v.receive(Event::SelectedThread("running".into(), history), w, cx);
            assert!(v.streaming_this_chat());
            v.receive(Event::Delta("after".into()), w, cx);
            assert_eq!(v.reply, "Before and after");
            v.receive(Event::StreamFinished("running".into(), Ok(())), w, cx);
            assert!(v.reply.is_empty());
            assert!(v.live_segments.is_empty());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn follow_up_controls_are_scoped_to_the_visible_stream(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        start_chat_turn(view, requests, w, cx, "active", "Question");
        view.update(cx, |v, cx| {
            v.receive(Event::Thread("other".into(), vec![]), w, cx);
            v.receive(Event::Watching("other".into(), true), w, cx);
            v.stop_response(w, cx);
            assert!(matches!(requests.try_recv(), Ok(Job::Cancel(id)) if id == "other"));
            assert!(!v.stopping);
            v.receive(Event::Watching("other".into(), false), w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        w.click("view-active-chat", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Open(id)) if id == "active"));
        view.update(cx, |v, cx| {
            v.receive(Event::SelectedThread("active".into(), vec![]), w, cx);
            v.receive(Event::Watching("active".into(), true), w, cx);
            v.draft.read(cx).focus_handle(cx).focus(w, cx);
        });
        w.input("Next", cx);
        w.press(
            if cfg!(target_os = "macos") {
                "cmd-enter"
            } else {
                "ctrl-enter"
            },
            cx,
        );
        assert!(view.read(cx).queued_follow_up().is_none());
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "Next");
        w.render_frame(cx);
        assert!(w.try_find("view-active-chat").is_none());
        w.click("queue-chat", cx);
        assert_eq!(view.read(cx).queued_follow_up(), Some("Next"));
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn generation_setup_hides_missing_defaults_and_respects_host_permissions(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"models":[],"runtime":{}});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("default-media").is_none());
        assert!(w.try_find("generate-recommended").is_some());
        view.update(cx, |v, cx| {
            v.session = json!({"access":{"can_manage":false}});
            v.fields.generate.update(cx, |field, cx| {
                field.set_value("new draft", w, cx);
                field.focus(w, cx);
            });
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("generate-discover").is_none());
        assert!(w.try_find("generate-recommended").is_none());
        w.press("enter", cx);
        assert!(requests.try_recv().is_err());
        assert_eq!(
            view.read(cx).fields.generate.read(cx).value().as_ref(),
            "new draft"
        );
        view.update(cx, |v, cx| {
            v.panel = json!({"models":[{"id":"sdcpp-image:installed","operations":["image"]}],
                "runtime":{"default_image_gen_model":"sdcpp-image:installed"}});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("default-media").is_some());
        w.press("enter", cx);
        assert!(
            matches!(requests.try_recv(), Ok(Job::Controlled(Command::Generate(_,model,body,_),_))
            if model == "sdcpp-image:installed" && body["prompt"] == "new draft")
        );
    })
    .await;
}

#[gpui_kit::test]
async fn generation_retry_never_reuses_an_unrelated_prompt_or_invents_a_seed(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[]});
            v.fields.generate.update(cx, |field, cx| field.set_value("an old prompt",w,cx));
            v.submit_generation(cx);
            v.execute(&Entry::New,w,cx);
            assert_eq!(v.fields.generate.read(cx).value().as_ref(),"an old prompt");
            v.receive(Event::OperationFinished(0,1,crate::session::JobKind::Generate,
                "generate:image".into(),Err(anyhow::anyhow!("unavailable"))), w,cx);
            cx.notify();
        });
        assert!(matches!(requests.try_recv(),Ok(Job::Controlled(Command::Generate(_,_,body,_),_)) if body["seed"].is_null()));
        w.render_frame(cx);
        assert!(w.try_find("retry-generation").is_some());
        assert!(w.try_find("retry-generation-seed").is_none());
        view.update(cx, |v, cx| {
            v.fields.generate.update(cx, |field, cx| field.set_value("",w,cx));
            v.submit_generation(cx);
            assert!(v.generation.error.is_some());
            assert!(v.generation.last_request.is_none());
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("retry-generation").is_none());
        view.update(cx, |v,cx| {
            v.generation.history_id = Some("old".into());
            v.generation.field("negative_prompt").update(cx, |field,cx| field.set_value("old detail", w,cx));
            v.execute(&Entry::New,w,cx);
            assert!(v.generation.history_id.is_none());
            assert!(v.generation.field("negative_prompt").read(cx).value().is_empty());
            assert!(v.generation.error.is_none());
        });
        assert!(requests.try_recv().is_err());
    }).await;
}

#[gpui_kit::test]
async fn workspace_commands_stop_the_visible_job_before_a_background_chat(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        let chat = start_chat_turn(view, requests, w, cx, "running", "Question");
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data":[]});
            v.fields
                .generate
                .update(cx, |field, cx| field.set_value("forest", w, cx));
            v.submit_generation(cx);
            v.show_picker(Picker::Commands, w, cx);
            let entries = v.palette_entries(cx);
            assert!(entries.iter().any(|row| row.label == "New Generation"));
            assert!(entries.iter().any(|row| row.label == "Stop Generation"));
            assert!(!entries.iter().any(|row| row.label == "New Chat"));
            v.execute(&Entry::Stop, w, cx);
            v.execute(&Entry::Stop, w, cx);
            assert!(v.generation.stopping);
            assert!(v.streaming && !v.stopping);
        });
        let Ok(Job::Controlled(Command::Generate(..), mut control)) = requests.try_recv() else {
            panic!("missing generation")
        };
        assert!(matches!(control.try_recv(), Ok(Job::Stop)));
        assert!(control.try_recv().is_err());
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.page = Page::Agent("session".into());
            v.panel = json!({"runs":[{"id":"run","status":"running"}]});
            v.execute(&Entry::Stop, w, cx);
            assert!(!v.stopping);
            v.page = Page::Chat;
            v.execute(&Entry::Stop, w, cx);
            assert!(v.stopping);
        });
        assert!(matches!(requests.try_recv(),Ok(Job::StopTurn(id)) if id == chat));
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn generation_setup_prioritizes_the_requested_model_and_resets_for_chat(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        let recommendations = || {
            Event::Panel(
                Page::Recommendations,
                json!({
                    "state": {},
                    "categories": {
                        "text": {"id":"chat", "files":[{}], "label":"Text"},
                        "image": {"id":"still", "bundle_id":"pic", "label":"Image"},
                        "video": {"id":"video", "bundle_id":"clip", "label":"Video"}
                    }
                }),
                String::new(),
            )
        };
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"models":[],"runtime":{}});
            cx.notify();
        });
        w.click("Video", cx);
        w.click("generate-recommended", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Recommendations)))
        ));
        for _ in 0..2 {
            view.update(cx, |v, cx| v.receive(recommendations(), w, cx));
            w.render_frame(cx);
            assert!(w.find(("video", 0usize)).bounds().top() < w.find("text").bounds().top());
        }
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.receive(recommendations(), w, cx);
        });
        w.render_frame(cx);
        assert!(w.find("text").bounds().top() < w.find(("image", 0usize)).bounds().top());
    })
    .await;
}

#[gpui_kit::test]
async fn generation_download_models_opens_media_catalog_and_supersedes_text_search(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"models":[],"runtime":{}});
            v.manage.discover_request = 17;
            v.manage.discover_loading = true;
            v.manage.discover_results = json!({"data":[{"id":"chat"}]});
            cx.notify();
        });
        w.click("generate-discover", cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Visit(Page::Discover)))
        ));
        view.update(cx, |v, cx| {
            v.receive(
                Event::Panel(Page::Discover, json!({}), String::new()),
                w,
                cx,
            );
        });
        let manage = &view.read(cx).manage;
        assert_eq!(manage.setup_category, Some("image"));
        assert_eq!(manage.discover_engine, "stable-diffusion.cpp");
        assert_ne!(manage.discover_request, 17);
        assert!(!manage.discover_loading);
        assert!(manage.discover_results.is_null());
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::ModelManage(_)))
        ));
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.models_loaded = true;
            v.model.clear();
            v.models.clear();
            v.receive(
                Event::Panel(Page::Discover, json!({}), String::new()),
                w,
                cx,
            );
        });
        assert_eq!(view.read(cx).manage.setup_category, None);
        assert_eq!(view.read(cx).manage.discover_engine, "llama.cpp");
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn narrow_media_catalog_keeps_refresh_in_view_and_variant_buttons_local(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{Bounds, WindowBounds, px, size};
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(560.), px(980.)),
        ))),
        ..Default::default()
    };
    in_workspace_with_options(cx, options, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.manage.discover_engine = "stable-diffusion.cpp";
            v.manage.setup_category = Some("video");
            v.sdcpp.catalog_loading = true;
            v.sdcpp.bundles = vec![json!({
                "id":"sample", "label":"Video model", "modality":"video",
                "components":[{"role":"Model","path":"small","variants":[
                    {"label":"Small","path":"small"},{"label":"Full","path":"full"}
                ]}]
            })];
            cx.notify();
        });
        w.render_frame(cx);
        let refresh = w.find("sdcpp-refresh").bounds();
        assert!(
            refresh.left() > px(0.) && refresh.right() <= px(536.),
            "{refresh:?}"
        );
        w.click("sdcpp-variant-sample-0-0", cx);
        assert!(view.read(cx).sdcpp.choices.is_empty());
        w.click("sdcpp-variant-sample-0-1", cx);
        assert_eq!(view.read(cx).sdcpp.choices["sample"][&0], "Full");
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn failed_edit_keeps_branch_context_and_cancel_restores_the_unrelated_draft(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.model = "model".into();
            v.receive(
                Event::Thread(
                    "thread".into(),
                    vec![
                        json!({"id":"u","role":"user","content":"Original"}),
                        json!({"id":"a","role":"assistant","content":"Answer","parent_id":"u"}),
                    ],
                ),
                w,
                cx,
            );
            v.draft
                .update(cx, |d, cx| d.set_value("Unrelated draft", w, cx));
            v.options.files.push("draft.txt".into());
        });
        w.click(("edit", 0usize), cx);
        view.update(cx, |v, cx| {
            v.draft.update(cx, |d, cx| d.set_value("Revised", w, cx));
            v.send(w, cx);
        });
        assert!(matches!(requests.try_recv(), Ok(Job::Turn(_, job))
            if matches!(&*job, Job::Send { prompt, branching: true, history, options, .. }
                if prompt == "Revised" && history.is_empty() && !options.has_attachments())));
        view.update(cx, |v, cx| {
            v.receive(
                Event::StreamFinished("thread".into(), Err(anyhow::anyhow!("offline"))),
                w,
                cx,
            );
            assert_eq!(v.edit_parent, Some(None));
            assert_eq!(v.draft.read(cx).value().as_ref(), "Revised");
            assert!(!v.options.has_attachments());
            assert!(v.send_error.as_deref().unwrap().contains("offline"));
            v.draft
                .update(cx, |d, cx| d.set_value("Revised again", w, cx));
            v.send(w, cx);
            assert_eq!(v.draft.read(cx).value().as_ref(), "Unrelated draft");
            v.draft
                .update(cx, |d, cx| d.set_value("Newer draft", w, cx));
            v.receive(
                Event::StreamFinished("thread".into(), Err(anyhow::anyhow!("again"))),
                w,
                cx,
            );
            assert_eq!(v.draft.read(cx).value().as_ref(), "Revised again");
        });
        assert!(matches!(requests.try_recv(), Ok(Job::Turn(_, job))
            if matches!(&*job, Job::Send { prompt, branching: true, history, options, .. }
                if prompt == "Revised again" && history.is_empty() && !options.has_attachments())));
        w.click("cancel-edit-message", cx);
        assert!(view.read(cx).leaf.is_none());
        assert!(view.read(cx).send_error.is_none());
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "Newer draft");
        assert!(view.read(cx).options.has_attachments());
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn keyboard_search_tracks_selection_across_preview_results_and_opens_the_match(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.chats = vec![
                json!({"id":"a","title":"Travel notes"}),
                json!({"id":"b","title":"Trip notes"}),
                json!({"id":"c","title":"Map"}),
            ];
            v.execute(&Entry::Search, w, cx);
        });
        w.input("notes", cx);
        w.press("enter", cx);
        let Ok(Job::Search(request, query)) = requests.try_recv() else {
            panic!("Expected a search before a result is selected");
        };
        w.press("down", cx);
        assert_eq!(view.read(cx).selected_search_chat.as_deref(), Some("a"));
        w.press("down", cx);
        assert_eq!(view.read(cx).selected_search_chat.as_deref(), Some("b"));
        view.update(cx, |v, cx| {
            v.receive(Event::Matches(request, query, vec![
                json!({"id":"b","title":"Trip notes","matches":[{"snippet":"notes"}]}),
                json!({"id":"c","title":"Map","matches":[{"snippet":"extra notes","message_id":"m"}]}),
            ]), w, cx);
        });
        w.press("down", cx);
        assert_eq!(view.read(cx).selected_search_chat.as_deref(), Some("c"));
        w.press("down", cx);
        assert_eq!(view.read(cx).selected_search_chat.as_deref(), Some("a"));
        w.press("up", cx);
        w.press("enter", cx);
        assert!(matches!(requests.try_recv(), Ok(Job::Open(id)) if id == "c"));
        assert!(requests.try_recv().is_err());
        assert!(view.read(cx).selected_search_chat.is_none());
        assert!(view.read(cx).draft.read(cx).focus_handle(cx).is_focused(w));
    })
    .await;
}

#[gpui_kit::test]
async fn download_models_keeps_tokens_optional_and_resets_them_on_host_change(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.manage.discover_for_engine = "llama.cpp".into();
            v.manage.discover_results = json!({"data":[{"id":"demo/Chat-GGUF"}]});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("hub-toggle", 0usize)).is_some());
        assert!(w.try_find("save-hf-token").is_none());
        w.click("toggle-hf-token", cx);
        assert!(w.try_find("save-hf-token").is_some());
        assert!(
            view.read(cx)
                .manage
                .hf_token_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(w)
        );
        w.input("fake-token-for-test", cx);
        w.press("enter", cx);
        assert!(view.read(cx).manage.hf_token_error.is_some());
        assert!(requests.try_recv().is_err());
        view.update(cx, |v, cx| {
            v.receive(Event::Host(1, "Next host".into(), None, None), w, cx);
            assert!(v.manage.hf_token_input.read(cx).value().is_empty());
            assert!(!v.manage.hf_token_expanded);
            assert!(v.manage.hf_token_error.is_none());
            v.page = Page::Discover;
            v.manage.hf_token_source = "stored".into();
            cx.notify();
        });
        w.click("toggle-hf-token", cx);
        assert!(w.try_find("clear-hf-token").is_some());
        view.update(cx, |v, cx| {
            v.manage.hf_token_source = "environment".into();
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("clear-hf-token").is_none());
        assert!(w.try_find("save-hf-token").is_none());
        view.update(cx, |v, cx| {
            v.manage.hf_token_source = "none".into();
            v.session = json!({"access":{"can_manage":false}});
            assert!(!v.can_manage());
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("save-hf-token").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn host_deletions_forget_only_missing_chats_without_leaving_the_workspace(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.welcome.initialized = true;
            v.chats = vec![
                json!({"id":"keep"}),
                json!({"id":"deleted"}),
                json!({"id":"active"}),
            ];
            v.draft
                .update(cx, |d, cx| d.set_value("Unsent new chat", w, cx));
            for id in ["keep", "deleted", "active"] {
                v.receive(Event::Thread(id.into(), vec![]), w, cx);
                v.draft
                    .update(cx, |d, cx| d.set_value(format!("Draft for {id}"), w, cx));
            }
            v.page = Page::Generate;
            v.fields
                .generate
                .update(cx, |d, cx| d.set_value("Ocean cliffs", w, cx));
            v.opening_chat = Some("keep".into());
            v.receive(
                Event::Library(
                    vec![json!({"id":"keep"})],
                    vec![],
                    vec![],
                    serde_json::Value::Null,
                    v.preference_scope.clone(),
                    crate::session::QueueClient::fixture(0, v.runtime.clone()),
                ),
                w,
                cx,
            );
            assert!(v.page == Page::Generate);
            assert_eq!(v.fields.generate.read(cx).value(), "Ocean cliffs");
            assert_eq!(v.opening_chat.as_deref(), Some("keep"));
            assert!(v.chat.is_empty());
            assert_eq!(v.draft.read(cx).value(), "Unsent new chat");
            assert_eq!(v.drafts.len(), 1);
            assert_eq!(v.drafts["keep"].text, "Draft for keep");
            v.receive(Event::SelectedThread("keep".into(), vec![]), w, cx);
            assert_eq!(v.draft.read(cx).value(), "Draft for keep");
            v.page = Page::Agents;
            v.receive(Event::Removed("keep".into()), w, cx);
            assert!(v.page == Page::Agents);
            assert!(v.drafts.is_empty());
            assert_eq!(v.draft.read(cx).value(), "Unsent new chat");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn a_slow_library_refresh_keeps_a_new_streaming_conversation_reachable(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        start_chat_turn(view, requests, w, cx, "", "New title");
        view.update(cx, |v, cx| {
            v.welcome.initialized = true;
            v.receive(Event::Created("live".into(), "New title".into()), w, cx);
            v.draft
                .update(cx, |d, cx| d.set_value("Second prompt", w, cx));
            v.receive(Event::Thread("older".into(), vec![]), w, cx);
            v.receive(
                Event::Library(
                    vec![json!({"id":"older"})],
                    vec![],
                    vec![],
                    serde_json::Value::Null,
                    v.preference_scope.clone(),
                    crate::session::QueueClient::fixture(0, v.runtime.clone()),
                ),
                w,
                cx,
            );
            assert_eq!(v.chat, "older");
            assert_eq!(v.chats[0]["id"], "live");
            assert_eq!(v.drafts["live"].text, "Second prompt");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn large_catalog_only_renders_visible_results(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.manage.discover_for_engine = "llama.cpp".into();
            let rows = (0..100)
                .map(|i| {
                    json!({
                        "id":format!("publisher/Assistant-{i}-GGUF"),
                        "downloads":i*123, "likes":i, "gated": i % 3 == 0,
                        "estimated_memory_bytes": 2400000000u64,
                        "tags":["gguf"], "preferred_quantizer":true,
                        "capabilities":{"input_modalities":["text","image"]},
                    })
                })
                .collect::<Vec<_>>();
            v.manage.discover_results = json!({"data":rows});
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("hub-toggle", 0usize)).is_some());
        assert!(w.try_find(("hub-toggle", 99usize)).is_none());
        assert_eq!(view.read(cx).manage.discover_scroll.item_count(), 101);
        view.update(cx, |v, cx| {
            v.manage.discover_scroll.scroll_to_end();
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("hub-toggle", 0usize)).is_none());
        assert!(w.try_find(("hub-toggle", 99usize)).is_some());
        view.update(cx, |v, cx| {
            v.manage.discover_scroll.scroll_to(Default::default());
            cx.notify();
        });
        w.render_frame(cx);
        w.click("hf-public", cx);
        assert_eq!(view.read(cx).manage.discover_scroll.item_count(), 67);
        w.click("hf-popular", cx);
        w.click(("hub-toggle", 0usize), cx);
        assert_eq!(
            view.read(cx).manage.hub_expanded.as_deref(),
            Some("publisher/Assistant-98-GGUF")
        );
    })
    .await;
}

#[gpui_kit::test]
async fn model_search_refresh_and_retry_keep_the_submitted_query_and_results_together(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, jobs, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.manage.discover_for_engine = "llama.cpp".into();
            v.manage.discover_results = json!({"data":[{"id":"demo/Old-GGUF"}]});
            v.fields.search.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        assert_eq!(w.find("search-hub").disabled(), Some(true));
        w.press("enter", cx);
        assert_eq!(view.read(cx).manage.discover_request, 0);
        w.input("lunar", cx);
        assert_ne!(w.find("search-hub").disabled(), Some(true));
        w.click("search-hub", cx);
        assert_eq!(view.read(cx).manage.discover_query, "lunar");
        assert!(w.try_find(("hub-toggle", 0usize)).is_none());
        assert!(view.read(cx).manage.discover_error.is_some());
        view.update(cx, |v, cx| {
            v.fields
                .search
                .update(cx, |s, cx| s.set_value("unsubmitted", w, cx));
        });
        w.click("retry-discover", cx);
        assert_eq!(view.read(cx).manage.discover_query, "lunar");
        assert_eq!(view.read(cx).manage.discover_request, 2);
        w.click("refresh", cx);
        assert!(jobs.try_recv().is_err());
        assert_eq!(view.read(cx).manage.discover_request, 3);
        assert_eq!(view.read(cx).manage.discover_query, "lunar");
        w.click("trending-hub", cx);
        assert!(view.read(cx).fields.search.read(cx).value().is_empty());
        assert!(view.read(cx).manage.discover_query.is_empty());
        assert_eq!(view.read(cx).manage.discover_request, 4);
    })
    .await;
}

#[gpui_kit::test]
async fn model_details_offer_retry_and_drop_incompatible_versions_on_engine_change(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.manage.discover_for_engine = "llama.cpp".into();
            v.manage.discover_results = json!({"data":[{"id":"demo/Example"}]});
            cx.notify();
        });
        w.render_frame(cx);
        w.click(("hub-toggle", 0usize), cx);
        assert!(view.read(cx).manage.hub_files_error.is_some());
        w.click("retry-hub-files", cx);
        assert_eq!(view.read(cx).manage.hub_files_request, 2);
        view.update(cx, |v, cx| {
            v.manage
                .hub_files
                .insert("demo/Example".into(), json!({"data":[]}));
            v.discover_set_engine("whisper.cpp", cx);
            assert!(v.manage.hub_files.is_empty());
            assert!(v.manage.hub_files_error.is_none());
            assert!(v.manage.hub_expanded.is_none());
        });
    })
    .await;
}

#[gpui_kit::test]
async fn checking_one_gated_model_preserves_the_other_access_requests(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            let other = json!({"repo_id":"other/model","status":"pending","checks_left":10});
            v.apply_hf_access(
                None,
                vec![
                    other.clone(),
                    json!({"repo_id":"org/gated","status":"pending"}),
                ],
            );
            v.apply_hf_access(
                Some("org/gated"),
                vec![json!({
                    "repo_id":"org/gated","status":"granted","granted":true,"last_checked_at":10000
                })],
            );
            assert_eq!(v.manage.access_requests.len(), 2);
            assert_eq!(v.manage.access_requests[0], other);
            assert_eq!(v.manage.access_requests[1]["granted"], true);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("access-check", 0usize)).is_some());
        assert!(w.try_find(("access-check", 1usize)).is_none());
        assert!(w.try_find(("access-open", 1usize)).is_some());
        view.update(cx, |v, cx| {
            v.apply_hf_access(None, vec![]);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("access-check", 0usize)).is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn short_catalog_exposes_the_first_model_and_brings_versions_into_view(
    cx: &mut TestAppContext,
) {
    use gpui_kit::{Bounds, WindowBounds, px, size};
    let options = WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::new(
            Default::default(),
            size(px(560.), px(540.)),
        ))),
        ..Default::default()
    };
    in_workspace_with_options(cx, options, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Discover;
            v.manage.discover_for_engine = "llama.cpp".into();
            let models = (0..20)
                .map(|i| json!({"id":format!("publisher/Model-{i}-GGUF")}))
                .collect::<Vec<_>>();
            v.manage.discover_results = json!({"data":models});
            v.manage.hub_files.insert(
                "publisher/Model-0-GGUF".into(),
                json!({
                    "data":[{"path":"Model-0-Q4.gguf"}]
                }),
            );
            cx.notify();
        });
        w.render_frame(cx);
        let choose = w.find(("hub-toggle", 0usize)).bounds();
        assert!(choose.bottom() < w.viewport_size().height, "{choose:?}");
        w.click(("hub-toggle", 0usize), cx);
        w.render_frame(cx);
        let download = w.find(("hub-quant", 0usize)).bounds();
        assert!(download.bottom() < w.viewport_size().height, "{download:?}");
        assert!(w.find(("hub-toggle", 0usize)).bounds().top() < choose.top());
    })
    .await;
}
