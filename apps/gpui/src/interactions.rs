//! Exercise real GPUI controls without launching a daemon or accessing user profiles.
use super::{Command, Desktop, Event, Job, Page, Picker, pairing::Profile, shell::Entry};
use crate::workspace::browser::Adapter;
use gpui_kit::{
    App, AppContext, Entity, Focusable, TestAppContext, Window, WindowOptions, test::TestWindowExt,
};
use serde_json::json;
use tokio::sync::mpsc::UnboundedReceiver;

pub(crate) async fn in_workspace(
    cx: &mut TestAppContext,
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
            gpui_kit::open_window(WindowOptions::default(), cx, move |w, cx| {
                cx.new(|cx| {
                    let mut view = Desktop::new(w, cx, handle, jobs, events_tx, events);
                    view.busy = false;
                    view.status.clear();
                    view.hosts.saved.push(Profile {
                        id: "lab".into(),
                        name: "Lab".into(),
                        pin: String::new(),
                        origin: "https://lab.example".into(),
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
            v.receive(Event::Thread(id.into(), vec![]), w, cx);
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
            assert!(!v.zot_detail_loaded("primary", messages.clone(), vec![]));
            assert_eq!(v.zots.messages, messages);
            v.receive(Event::Panel(Page::Zots, overview, String::new()), w, cx);
            assert_eq!(v.zots.messages, messages);
            assert!(v.zot_detail_loaded("primary", messages, vec![]));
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
        #[cfg(target_os = "macos")]
        assert!(w.find("sidebar").bounds().left() >= gpui_kit::px(90.));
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
        assert!(w.find("manage-hosts").bounds().left() >= w.find("host").bounds().right());
        w.press("escape", cx);
        assert!(view.read(cx).picker.is_none());
        assert!(view.read(cx).draft.read(cx).focus_handle(cx).is_focused(w));
        assert_eq!(view.read(cx).draft.read(cx).value().as_ref(), "draft\nline");
        w.click("host", cx);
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
        assert!(view.read(cx).picker == Some(Picker::Downloads));
        assert!(view.read(cx).page == Page::Chat);
        assert!(matches!(requests.try_recv(), Ok(Job::Poll(_))));
        w.click("done-downloads", cx);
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
        assert!(view.read(cx).picker == Some(Picker::Downloads));
        w.press("escape", cx);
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
        w.click("picker", cx);
        assert!(w.try_find(("entry", 2usize)).is_none());
        w.click(("entry", 1usize), cx);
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
async fn chat_settings_edit_host_defaults_instead_of_per_chat_overrides(
    cx: &mut TestAppContext,
) {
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
            "0.699999988079071"
        );
        view.update(cx, |v, cx| {
            v.chat_settings.form.as_ref().unwrap().inputs["temperature"]
                .update(cx, |input, cx| input.set_value("0.75", w, cx));
            cx.notify();
        });
        w.render_frame(cx);
        w.click("save-chat-settings", cx);
        match requests.try_recv() {
            Ok(Job::Work(Command::Configure(Change::Settings(
                Section::Engine,
                source,
                patch,
            )))) => {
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
                Event::Panel(Page::Preferences(Section::Engine), data.take(), "Saved".into()),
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
async fn chat_send_shows_optimistic_message_and_restores_failed_draft(
    cx: &mut TestAppContext,
) {
    let mut requests = in_workspace(cx, |view, requests, w, cx| {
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
async fn chat_drafts_are_kept_per_chat_in_memory(cx: &mut TestAppContext) {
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
        });
    })
    .await;
}

#[gpui_kit::test]
async fn chat_attachment_chips_validate_inline_and_offer_transcription(
    cx: &mut TestAppContext,
) {
    let dir = tempfile::tempdir().unwrap();
    let wav = dir.path().join("voice.wav");
    std::fs::write(&wav, b"RIFF....WAVE").unwrap();
    let image = dir.path().join("photo.png");
    std::fs::write(&image, b"not really png").unwrap();
    let huge = dir.path().join("huge.bin");
    std::fs::OpenOptions::new()
        .create(true)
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
        assert_eq!(w.find(("remove", 0usize)).label(), Some("Remove attachment"));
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
async fn chat_slash_popup_supports_selection_escape_and_incognito_toggle(
    cx: &mut TestAppContext,
) {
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
            v.draft.update(cx, |draft, cx| draft.set_value("/export", w, cx));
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
async fn sidebar_search_shows_snippets_and_rename_export_delete_actions(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "one".into();
            v.chats = vec![
                json!({"id":"one","title":"First chat"}),
                json!({"id":"two","title":"Second chat"}),
            ];
            v.receive(
                Event::Matches(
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
            v.search.update(cx, |search, cx| search.set_value("needle", w, cx));
            v.last_search_query = "needle".into();
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("chat-snippet", 0usize)).is_some());
        assert!(w.try_find(("chat-rename", 0usize)).is_some());
        assert!(w.try_find(("chat-export", 0usize)).is_some());
        assert!(w.try_find(("chat-del", 0usize)).is_some());
        w.click(("chat-export", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Export(id))) if id == "two"
        ));
        view.update(cx, |v, cx| {
            v.search.update(cx, |search, cx| search.set_value("First", w, cx));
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
async fn sidebar_run_history_uses_snapshots_and_local_dates(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "chat".into();
            v.chats = vec![json!({"id":"chat","title":"Chat"})];
            v.run_history = crate::chat_extras::RunHistory {
                chat: "chat".into(),
                runs: vec![json!({
                    "id":"run1",
                    "model":"gguf:test.gguf",
                    "created_at":"2026-12-15T15:42:00Z",
                    "error":null,
                    "response_text":"Finished answer"
                })],
                open: true,
                ..Default::default()
            };
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find("run-history-toggle").is_some());
        assert!(w.try_find(("run-history-row", 0usize)).is_some());
        assert!(w.try_find(("run-history-response", 0usize)).is_some());
    })
    .await;
}

#[gpui_kit::test]
async fn chat_empty_states_distinguish_setup_choose_model_and_offline(
    cx: &mut TestAppContext,
) {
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
        w.click("setup", cx);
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
            v.model_error = Some("Engine failed".into());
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
async fn chat_model_picker_shows_capabilities_fit_and_load_controls(
    cx: &mut TestAppContext,
) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.models = vec![
                json!({
                    "id":"gguf:org/vision.gguf",
                    "engine":"llama.cpp",
                    "size_bytes":4_000_000_000u64,
                    "fit":"Fits GPU",
                    "capabilities":{
                        "input_modalities":["text","image"],
                        "tools":true,
                        "reasoning":true
                    }
                }),
                json!({"id":"loaded.gguf","engine":"llama.cpp"}),
            ];
            v.hardware = json!({"os":"macos","memory_bytes":16_000_000_000u64});
            v.residency = json!({"model_id":"loaded.gguf","placement":"gpu"});
            v.show_picker(Picker::Models, w, cx);
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("picker-load", 0usize)).is_some());
        assert!(w.try_find(("picker-unload", 1usize)).is_some());
        assert!(w.try_find(("picker-capability", 0usize)).is_some());
        w.click(("picker-load", 0usize), cx);
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Load(id))) if id == "gguf:org/vision.gguf"
        ));
        view.update(cx, |v, cx| {
            v.picker = Some(Picker::Models);
            v.model_operation = None;
            v.models.clear();
            v.filter.update(cx, |filter, cx| filter.set_value("", w, cx));
            v.selected_index = 0;
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("picker-load", 0usize)).is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn chat_message_trace_offers_reasoning_and_tool_copy_controls(
    cx: &mut TestAppContext,
) {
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
        w.click(("details", 1usize), cx);
        w.render_frame(cx);
        w.click("reasoning-toggle-row-1-a1", cx);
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
                    vec![json!({
                        "id":"u","role":"user","content":"look"
                    }), json!({
                        "id":"a1","role":"assistant","parent_id":"u",
                        "content":"![cat](https://example.test/cat.png)"
                    })],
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
async fn chat_settings_prefills_the_current_conversation_title(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.chat = "chat".into();
            v.chats = vec![json!({"id":"chat","title":"Trip notes"})];
            v.models = vec![json!({"id":"model"})];
            v.model = "model".into();
            cx.notify();
        });
        w.click("settings", cx);
        assert_eq!(
            view.read(cx).fields.title.read(cx).value().as_ref(),
            "Trip notes"
        );
    })
    .await;
}

#[gpui_kit::test]
async fn chat_drafts_clear_when_switching_hosts(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.receive(Event::Thread("first".into(), vec![]), w, cx);
            v.draft
                .update(cx, |draft, cx| draft.set_value("unsent", w, cx));
            v.store_current_draft(cx);
            assert!(v.drafts.contains_key("first"));
            v.receive(Event::Host(1, "https://other.example".into(), None, None), w, cx);
            assert!(v.drafts.is_empty());
            assert_eq!(v.draft.read(cx).value().as_ref(), "");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn chat_tools_panel_groups_and_disables_for_text_only_models(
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
        assert!(view.read(cx).options.memory);
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn composer_popovers_and_return(cx: &mut TestAppContext) {
    let mut requests = in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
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
        assert!(w.find("close-panel").bounds().top() < w.find("settings").bounds().top());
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
async fn switching_from_incognito_waits_for_confirmation(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        w.click("private", cx);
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
async fn settings_revert_and_save_only_edited_fields(cx: &mut TestAppContext) {
    in_workspace(cx,|view,requests,w,cx|{
        open_settings(view,Section::Web,json!({"web_search_provider":"duckduckgo","web_safesearch":"moderate","key_saved":true}),w,cx);
        w.click(("web_search_provider",1usize),cx);
        w.click("revert-settings",cx);
        w.click("save-settings",cx);
        assert!(requests.try_recv().is_err());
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
async fn integration_recipes_are_editable_and_removal_is_confirmed(cx: &mut TestAppContext) {
    in_workspace(cx,|view,requests,w,cx|{
        open_settings(view,Section::Mcp,json!({"data":[]}),w,cx);
        w.click("blender",cx);
        assert!(requests.try_recv().is_err());
        w.click("save-settings",cx);
        assert!(matches!(requests.try_recv(),Ok(Job::Work(Command::Configure(Change::Integration(Section::Mcp,None,body)))) if body["command"]=="blender-mcp-server" && body["enabled"]==false));
        open_settings(view,Section::Remote,json!({"data":[{"id":"lab","label":"Lab","enabled":true}]}),w,cx);
        w.click(("remove-server",0usize),cx);
        w.click(("cancel-remove",0usize),cx);
        assert!(requests.try_recv().is_err());
        w.click(("remove-server",0usize),cx);
        w.click(("confirm-remove",0usize),cx);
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
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Configure(Change::OpenAiServer(settings))))
                if settings == json!({"enabled":true,"localhost_only":true,"require_api_key":false,"port":7614,"allow_insecure_remote":false})
        ));
        w.click("localhost_only", cx);
        w.click("require_api_key", cx);
        w.click("save-server", cx);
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
        assert_eq!(view.read(cx).followups["session"][0].1, "follow up");
        assert!(view.read(cx).fields.agent.read(cx).value().is_empty());
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn generation_enter_submits_multiline_prompt(cx: &mut TestAppContext) {
    let mut requests = in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.fields.generate.read(cx).focus_handle(cx).focus(w, cx);
            cx.notify();
        });
        w.input("forest", cx);
        w.press("shift-enter", cx);
        w.input("at dusk", cx);
        w.press("enter", cx);
    })
    .await;
    assert!(
        matches!(requests.try_recv(), Ok(Job::Controlled(Command::Generate(_,_,body,_), _)) if body["prompt"]=="forest\nat dusk")
    );
}

#[gpui_kit::test]
async fn generation_history_only_replaces_the_draft_on_reuse(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Generate;
            v.panel = json!({"data": [{
                "id": "older",
                "modality": "video",
                "blob": {"mime_type": "video/mp4"},
                "metadata": {"prompt": "reused prompt", "fps": 24, "guidance": 2.5, "seed": 42}
            }]});
            v.fields.generate.update(cx, |field, cx| {
                field.set_value("new draft", w, cx);
            });
            cx.notify();
        });
        w.click(("generation-history", 0usize), cx);
        assert_eq!(view.read(cx).fields.generate.read(cx).value(), "new draft");
        assert!(requests.try_recv().is_err());
        w.click("reuse-gen", cx);
        assert_eq!(view.read(cx).fields.generate.read(cx).value(), "reused prompt");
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
            v.stop_response();
            v.start(send());
            v.stop_response();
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
            let followup = (uuid::Uuid::new_v4(), "queued draft".into());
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
                    "Reconnected to the local daemon.".into(),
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
                .push_back((uuid::Uuid::new_v4(), "next".into()));
            cx.notify();
        });
        w.render_frame(cx);
        w.click(("agent-session-permission", 1usize), cx);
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
            v.recall_chars
                .update(cx, |input, cx| input.set_value("2048", w, cx));
            v.receive(
                Event::MemoryMatches(json!({"data":[{"id":"match"}]})),
                w,
                cx,
            );
            assert_eq!(v.panel["data"][0]["id"], "match");
            assert_eq!(v.panel["preferences"], preferences);
            assert_eq!(v.recall_chars.read(cx).value().as_ref(), "2048");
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

#[gpui_kit::test]
async fn voice_native_tool_events_track_call_and_result(cx: &mut TestAppContext) {
    use crate::domains::voice::types::VoiceEvent;
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            let mut emit = |v: &mut Desktop, cx: &mut gpui_kit::Context<Desktop>, event| {
                v.receive(Event::Voice(event), w, cx);
            };
            emit(
                v,
                cx,
                VoiceEvent::SessionInfo {
                    engine: "vllm-omni".into(),
                    wire_protocol: "openai-realtime-duplex".into(),
                    native_tools: true,
                },
            );
            assert_eq!(v.voice.engine, "vllm-omni");
            assert!(v.voice.native_tools);
            emit(
                v,
                cx,
                VoiceEvent::ToolCall {
                    call_id: "call_1".into(),
                    name: "calculator".into(),
                    arguments: "{\"expression\":\"2+2\"}".into(),
                },
            );
            assert_eq!(v.voice.tool_activity.len(), 1);
            assert!(v.voice.tool_activity[0].output.is_none());
            emit(
                v,
                cx,
                VoiceEvent::ToolResult {
                    call_id: "call_1".into(),
                    name: "calculator".into(),
                    output: "4".into(),
                    ok: true,
                },
            );
            assert_eq!(v.voice.tool_activity[0].output.as_deref(), Some("4"));
            assert_eq!(v.voice.tool_activity[0].ok, Some(true));
        });
    })
    .await;
}

#[gpui_kit::test]
async fn chat_engine_error_is_bounded_and_copyable(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        let log = format!(
            "llama-server crashed\n{}\n<end> & details",
            "stderr line\n".repeat(100)
        );
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.receive(
                Event::StreamFinished(String::new(), Err(anyhow::anyhow!(log.clone()))),
                w,
                cx,
            );
        });
        w.render_frame(cx);
        assert!(w.find("chat-status-details").bounds().size.height <= gpui::px(144.));
        w.scroll(
            "chat-status-details",
            gpui::ScrollDelta::Lines(gpui::point(0., -8.)),
            cx,
        );
        w.click("copy-chat-status", cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(format!("Chat stream failed: {log}"))
        );
        w.click("dismiss-status", cx);
        assert!(w.try_find("chat-status-details").is_none());
    })
    .await;
}

#[gpui_kit::test]
async fn single_line_engine_stream_failure_is_copyable(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        let error = "upstream stream ended unexpectedly before finishing (the model may have crashed or been unloaded)";
        view.update(cx, |v, cx| {
            v.page = Page::Chat;
            v.receive(
                Event::StreamFinished(String::new(), Err(anyhow::anyhow!(error))),
                w,
                cx,
            );
        });
        w.render_frame(cx);
        w.click("copy-chat-status", cx);
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some(format!("Chat stream failed: {error}")),
        );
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
        assert_eq!(
            w.find(("model-settings", 0usize)).label(),
            Some("Settings for test · 2 overrides"),
        );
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
async fn residency_refresh_does_not_change_the_chat_model(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, _, cx| {
        view.update(cx, |v, _| {
            v.model = "mlx:org/model".into();
            v.model_is_explicit = true;
            v.models = vec![json!({"id": "other.gguf", "engine": "llama.cpp"})];
            assert!(v.apply_residency(
                v.connection_generation,
                v.residency_request,
                json!({"model_id": "other.gguf"}),
                json!(null)
            ));
            assert_eq!(v.model, "mlx:org/model");
            assert_eq!(v.picker_model(), "");
        });
    })
    .await;
}

#[gpui_kit::test]
async fn initial_residency_wins_over_an_implicit_default(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, _, cx| {
        view.update(cx, |v, _| {
            v.page = Page::Chat;
            v.model = "default.gguf".into();
            v.models = vec![json!({"id": "running.gguf", "engine": "llama.cpp"})];
            assert!(v.apply_residency(
                v.connection_generation,
                v.residency_request,
                json!({"model_id": "running.gguf"}),
                json!(null)
            ));
            assert_eq!(v.model, "running.gguf");
            assert_eq!(v.picker_model(), "running.gguf");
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
async fn model_preparation_blocks_regeneration(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, _, cx| {
        view.update(cx, |v, _| {
            v.model_operation = Some(Command::Load("incoming".into()));
            v.start(Job::Regenerate {
                chat: "chat".into(),
                model: "outgoing".into(),
                history: Vec::new(),
                options: v.chat_turn_options(),
            });
            assert!(requests.try_recv().is_err());
        });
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
            v.execute(&Entry::Model("test.gguf".into()), w, cx);
            v.receive(
                Event::ModelResidency(json!({"model_id": "test.gguf"})),
                w,
                cx,
            );
            v.receive(
                Event::OperationFinished(
                    generation,
                    2,
                    crate::session::JobKind::Model,
                    "work".into(),
                    Ok(()),
                ),
                w,
                cx,
            );
            assert_eq!(v.picker_model(), "test.gguf");
            assert!(v.page == Page::Chat);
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
        matches!(requests.try_recv(), Ok(Job::Work(Command::Run(id,p))) if id=="session" && p=="continue")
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
        assert_eq!(
            draft.value().as_ref(),
            "Run the test suite and report what fails."
        );
        assert!(draft.focus_handle(cx).is_focused(w));
        assert!(requests.try_recv().is_err());
        w.click(("agent-suggestion", 2usize), cx);
        assert_eq!(view.read(cx).fields.agent_settings.worktree, Some(false));
        assert!(requests.try_recv().is_err());
    })
    .await;
}

#[gpui_kit::test]
async fn zot_chat_starters_give_way_to_messages(cx: &mut TestAppContext) {
    in_workspace(cx, |view, _, w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Zots;
            v.panel =
                json!({"agents":[{"id":"a","name":"Ada","status":"active","is_primary":true}]});
            v.zots.selected_id = Some("a".into());
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("zot-starter", 0usize)).is_some());
        view.update(cx, |v, cx| {
            v.zots.messages = vec![
                json!({"role":"user","content":"hello"}),
                json!({"kind":"task_update","content":"done"}),
            ];
            cx.notify();
        });
        w.render_frame(cx);
        assert!(w.try_find(("zot-starter", 0usize)).is_none());
        assert!(w.try_find("zot-send").is_some());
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
                json!({"type":"text-delta","sequence":1,"channel":"reasoning","delta":"think"}),
                cx,
            );
            v.apply_agent_event(
                "session",
                "run",
                json!({"type":"text-delta","sequence":2,"channel":"text","delta":"Hello"}),
                cx,
            );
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

#[gpui_kit::test]
async fn computer_auto_advances_browser_steps_and_pauses_for_approval(cx: &mut TestAppContext) {
    in_workspace(cx, |view, requests, _w, cx| {
        view.update(cx, |v, cx| {
            v.page = Page::Steps("browser".into());
            v.panel = json!({
                "session": {"target": "browser", "status": "active"},
                "steps": [{"role": "user", "content": "Open the page"}],
                "pending": null,
                "proposal": null
            });
            v.computer.auto_loop = true;
            v.computer.auto_session = None;
            v.computer.auto_armed = true;
            v.advance_computer_auto(cx);
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Suggest(id, _))) if id == "browser"
        ));

        view.update(cx, |v, cx| {
            v.busy = false;
            v.panel["proposal"] = json!({"type":"visit_url","url":"https://example.com"});
            v.computer.auto_armed = true;
            v.advance_computer_auto(cx);
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Submit(id, _))) if id == "browser"
        ));

        view.update(cx, |v, cx| {
            v.busy = false;
            v.panel["proposal"] = json!(null);
            v.panel["pending"] = json!({"approval_id":"a"});
            v.computer.auto_armed = true;
            v.advance_computer_auto(cx);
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
            )));
            v.start(Job::Work(Command::Download(
                "model".into(),
                "download-1".into(),
            )));
            v.start(Job::Work(Command::Visit(Page::Models)));
        });
        assert!(matches!(
            requests.try_recv(),
            Ok(Job::Work(Command::Run(session, prompt))) if session == "session" && prompt == "agent work"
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
    assert!(Job::Work(Command::Run("s".into(), "p".into())).kind() == JobKind::Agent);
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
async fn sidebar_chat_delete_confirm_disarms_on_escape_and_confirms_once(
    cx: &mut TestAppContext,
) {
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
