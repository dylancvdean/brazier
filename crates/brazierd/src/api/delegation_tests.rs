#[tokio::test]
async fn background_agent_continues_in_the_same_session_after_wait() {
    exercise_background_agent(false, false, false).await;
}

#[tokio::test]
async fn timed_out_wait_preserves_child_for_explicit_stop() {
    exercise_background_agent(true, false, false).await;
}

#[tokio::test]
async fn parent_reconciles_background_results_before_publishing_final_answer() {
    exercise_background_agent(false, true, false).await;
}

#[tokio::test]
async fn stalled_child_returns_partial_report_and_accepts_followup() {
    exercise_background_agent(false, false, true).await;
}

async fn exercise_background_agent(cancel: bool, auto_join: bool, stall: bool) {
    let dir = tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let inference = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| async move {
            let messages = request["messages"].as_array().unwrap();
            let has_text = |text: &str| {
                messages
                    .iter()
                    .any(|m| m["content"].as_str().is_some_and(|s| s.contains(text)))
            };
            let delta = if has_text("Investigate detail 417") && !has_text("Delegate task 417") {
                if cancel && !has_text("Fresh instructions") && !has_text("Restart investigator") {
                    // Keep the child in inference until cancellation, regardless of machine speed.
                    std::future::pending::<()>().await;
                }
                if has_text("Recheck detail 417") && has_text("First finding") {
                    json!({"content":"Rechecked finding"})
                } else if stall && !has_text("Tool use paused") && !has_text("417 again") && !has_text("417 independently") {
                    json!({"tool_calls":[{"index":0,"id":format!("repeat-{}",messages.len()),"type":"function","function":{"name":"unavailable_tool","arguments":"{}"}}]})
                } else {
                    json!({"content":"First finding"})
                }
            } else {
                let results = messages
                    .iter()
                    .filter(|m| m["role"] == "tool")
                    .collect::<Vec<_>>();
                let call = |name: &str, args: Value| {
                    json!({"tool_calls":[{
                        "index":0,"id":format!("call-{}",results.len()),"type":"function",
                        "function":{"name":name,"arguments":args.to_string()}
                    }]})
                };
                let spawn = results
                    .first()
                    .and_then(|result| result["content"].as_str())
                    .and_then(|text| serde_json::from_str::<Value>(text).ok())
                    .unwrap_or_default();
                let id = &spawn["agents"][0]["agent_id"];
                if has_text("Restart investigator") {
                    let count = messages.iter().rev()
                        .take_while(|m| !m["content"].as_str().unwrap_or_default().contains("Restart investigator"))
                        .filter(|m| m["role"] == "tool").count();
                    match count {
                        0 => call("list_agents", json!({})),
                        1 => {
                            let list: Value = serde_json::from_str(results.last().unwrap()["content"].as_str().unwrap()).unwrap();
                            call("send_message", json!({"agent_id":list["agents"][0]["agent_id"],"message":"Fresh instructions"}))
                        }
                        _ => json!({"content":"Restart complete"}),
                    }
                } else {
                    match results.len() {
                        0 => call(
                            "spawn_subagent",
                            json!({"prompt":"Investigate detail 417","name":"Investigator","background":true}),
                        ),
                        _ if !id.is_string() => json!({"content":"Missing child ID"}),
                        1 if auto_join && has_text("First finding") => {
                            json!({"content":"Delegation finished"})
                        }
                        1 if auto_join => json!({"content":"Premature draft"}),
                        1 => call("list_agents", json!({})),
                        2 => call(
                            "wait_agent",
                            json!({"agent_ids":[id],"timeout_ms":if cancel { 10 } else { 3000 }}),
                        ),
                        3 if cancel => call("stop_agent", json!({"agent_id":id})),
                        3 => call(
                            "send_message",
                            json!({"agent_id":id,"message":"Recheck detail 417"}),
                        ),
                        4 => call("wait_agent", json!({"agent_ids":[id],"timeout_ms":3000})),
                        5 if !cancel => call(
                            "spawn_subagent",
                            json!({"prompts":["Investigate detail 417 again","Investigate detail 417 independently"],"names":["Second","Third"]}),
                        ),
                        _ => json!({"content":"Delegation finished"}),
                    }
                }
            };
            let reason = if delta.get("tool_calls").is_some() {
                "tool_calls"
            } else {
                "stop"
            };
            let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
            (
                [(header::CONTENT_TYPE, "text/event-stream")],
                format!("data: {chunk}\n\ndata: [DONE]\n\n"),
            )
        }),
    );
    let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
    remote::upsert(
        &state.data_dir,
        remote::StoredConnection {
            id: "test".into(),
            label: "Test".into(),
            base_url: format!("http://{address}"),
            api_key: None,
            enabled: true,
            llama_cpp_compatible: false,
            certificate_sha256: None,
        },
    )
    .await
    .unwrap();
    let app = router(state.clone());
    let (status, session) = json_request(
        &app,
        "POST",
        "/api/v1/agent/sessions",
        json!({
            "model":"remote:test/qwen3","runtime_id":"heavy",
            "enabled_tools":["spawn_subagent","read"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let runs = format!(
        "/api/v1/agent/sessions/{}/runs",
        session["id"].as_str().unwrap()
    );
    let (status, result) = json_request(
        &app,
        "POST",
        &runs,
        json!({
            "runId":"parent-run","text":"Delegate task 417"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{result}");
    let stream = tokio::time::timeout(Duration::from_secs(12), async {
        app.clone().oneshot(
            Request::builder()
                .uri(format!("{runs}/parent-run/events"))
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap()
        .into_body()
        .collect()
        .await
        .unwrap()
        .to_bytes()
    })
    .await
    .unwrap();
    if cancel {
        let (status, _) = json_request(&app, "POST", &runs,
            json!({"runId":"restart-run","text":"Restart investigator"})).await;
        assert_eq!(status, StatusCode::ACCEPTED);
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let events = state.db.agent_run_events("restart-run", 0).await.unwrap();
                if events.iter().any(|e| e["type"] == "run-completed" || e["type"] == "run-failed") {
                    let old = state.db.delegations("parent-run").await.unwrap();
                    let new = state.db.delegations("restart-run").await.unwrap();
                    assert_eq!(new.len(), 1, "{events:?}");
                    assert_eq!(new[0]["agent_id"], old[0]["agent_id"]);
                    let roster = state.db.session_delegations(session["id"].as_str().unwrap()).await.unwrap();
                    assert_eq!(roster.len(), 1);
                    assert_eq!(roster[0]["parentRunId"], "restart-run");
                    assert_eq!(new[0]["task"], "Fresh instructions");
                    assert_eq!(new[0]["status"], "completed", "{events:?}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap_or_else(|_| panic!("Restart timed out"));
        // A compacted parent must still know its children exist.
        let id = session["id"].as_str().unwrap();
        let (status, result) = json_request(&app, "POST",
            &format!("/api/v1/agent/sessions/{id}/compact"), json!({})).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{result}");
        let child = state.db.delegations("restart-run").await.unwrap()[0]["agent_id"]
            .as_str().unwrap().to_owned();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let messages = state.db.agent_messages(id).await.unwrap();
                if let Some(summary) = messages.first().filter(|m| m.role == "system") {
                    let text = summary.payload["text"].as_str().unwrap();
                    assert!(text.contains(&format!("Investigator (agent_id {child}, completed)")), "{text}");
                    assert!(text.contains("Delegate task 417"), "{text}");
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap_or_else(|_| panic!("Compaction timed out"));
    }
    mock.abort();
    let stream = std::str::from_utf8(&stream).unwrap();
    assert!(
        stream.contains("Delegation finished") && stream.contains("event: run-completed"),
        "{stream}"
    );
    let events = state.db.agent_run_events("parent-run", 0).await.unwrap();
    let saved = state.db.delegations("parent-run").await.unwrap();
    assert!(saved.iter().any(|row| row["name"] == "Investigator"));
    assert!(
        events
            .iter()
            .any(|event| event["type"] == "subagent-started" && event["name"] == "Investigator")
    );
    let outputs = events
        .iter()
        .filter(|event| {
            matches!(
                event["type"].as_str(),
                Some("tool-completed" | "tool-failed")
            )
        })
        .map(|event| &event["output"])
        .collect::<Vec<_>>();
    if auto_join {
        assert_eq!(outputs.len(), 1);
        assert!(!stream.contains("Premature draft"), "{stream}");
        return;
    }
    assert_eq!(outputs.len(), if cancel { 5 } else { 6 }, "{stream}");
    let output = |idx: usize| {
        serde_json::from_str::<Value>(outputs[idx].as_str().unwrap_or_default())
            .unwrap_or_else(|_| panic!("invalid tool result {idx}: {stream}"))
    };
    assert_eq!(output(0)["agents"][0]["name"], "Investigator");
    let id = output(0)["agents"][0]["agent_id"].clone();
    assert!(id.is_string());
    assert_eq!(output(1)["agents"][0]["agent_id"], id);
    let started = events
        .iter()
        .filter(|event| event["type"] == "subagent-started")
        .collect::<Vec<_>>();
    assert_eq!(started.len(), if cancel { 1 } else { 4 }, "{stream}");
    let session_id = started[0]["childSessionId"].as_str().unwrap();
    for start in started.iter().take(2) {
        assert_eq!(start["childSessionId"], session_id);
        let run = state
            .db
            .agent_run(session_id, start["childRunId"].as_str().unwrap())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            run.status,
            if cancel { "cancelled" } else { "completed" },
            "{stream}"
        );
    }
    if cancel {
        assert!(
            output(2)["reports"].as_array().is_none_or(Vec::is_empty),
            "{stream}"
        );
    } else {
        let second_batch = output(5);
        assert_eq!(saved.len(), 3);
        assert_eq!(second_batch["reports"].as_array().unwrap().len(), 2);
        for report in second_batch["reports"].as_array().unwrap() {
            assert_eq!(report["status"], "completed");
            assert_ne!(report["agentId"], id);
        }
        assert_ne!(started[0]["childRunId"], started[1]["childRunId"]);
        let first = output(2);
        if stall {
            assert_eq!(first["reports"][0]["status"], "partial", "{first}");
            assert!(first["reports"][0]["summary"].as_str().unwrap().contains("First finding"));
        } else {
            assert_eq!(first["reports"][0]["summary"], "First finding", "{stream}");
        }
        assert_eq!(
            output(4)["reports"][0]["summary"],
            "Rechecked finding",
            "{stream}"
        );
    }
}

#[tokio::test]
async fn delegated_batch_preserves_success_if_a_read_only_sibling_fails() {
    exercise_delegation_failure(false, false).await;
}

#[tokio::test]
async fn cancelling_parent_expires_pending_child_approval() {
    exercise_delegation_failure(true, false).await;
}

#[tokio::test]
async fn stopping_only_child_expires_approval_and_allows_parent_to_finish() {
    exercise_delegation_failure(true, true).await;
}

async fn exercise_delegation_failure(approval: bool, stop_child: bool) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (observed, mut tools) = tokio::sync::mpsc::unbounded_channel();
    let inference = Router::new().route(
        "/v1/chat/completions",
        post(move |Json(request): Json<Value>| {
            let observed = observed.clone();
            async move {
                let messages = request["messages"].as_array().unwrap();
                let call = |name: &str, args: Value| {
                    json!({"tool_calls":[{
                        "index":0,"id":"delegate-call","type":"function",
                        "function":{"name":name,"arguments":args.to_string()}
                    }]})
                };
                let delta = if messages.iter().any(|m| m["role"] == "tool") {
                    json!({"content":"Received batch"})
                } else if messages.iter().any(|m| m["content"] == "Parent assignment") {
                    let args = if approval {
                        json!({"prompt":"Request a write","role":"implementer"})
                    } else {
                        json!({"prompts":["Read evidence","Fail inference"],"role":"researcher"})
                    };
                    call("spawn_subagent", args)
                } else {
                    let names = request["tools"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .map(|t| t["function"]["name"].clone())
                        .collect::<Vec<_>>();
                    observed.send(names).unwrap();
                    if approval {
                        call("write", json!({"path":"pending.txt","content":"pending"}))
                    } else if messages.iter().any(|m| m["content"] == "Fail inference") {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({"error":{"message":"Mock child failure"}})),
                        )
                            .into_response();
                    } else {
                        json!({"content":"Evidence retained"})
                    }
                };
                let reason = if delta.get("tool_calls").is_some() {
                    "tool_calls"
                } else {
                    "stop"
                };
                let chunk = json!({"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
                (
                    [(header::CONTENT_TYPE, "text/event-stream")],
                    format!("data: {chunk}\n\ndata: [DONE]\n\n"),
                )
                    .into_response()
            }
        }),
    );
    let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
    remote::upsert(
        &state.data_dir,
        remote::StoredConnection {
            id: "test".into(),
            label: "Test".into(),
            base_url: format!("http://{address}"),
            api_key: None,
            enabled: true,
            llama_cpp_compatible: false,
            certificate_sha256: None,
        },
    )
    .await
    .unwrap();
    let app = router(state.clone());
    let (status, session) = json_request(&app,"POST","/api/v1/agent/sessions",json!({
        "workspace_path":workspace.path().display().to_string(),
        "model":"remote:test/qwen3","runtime_id":"heavy",
        "enabled_tools":["spawn_subagent","list_agents","wait_agent","send_message","stop_agent","read","write"]
    })).await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let runs = format!(
        "/api/v1/agent/sessions/{}/runs",
        session["id"].as_str().unwrap()
    );
    let (status, result) = json_request(
        &app,
        "POST",
        &runs,
        json!({"runId":"parent-run","text":"Parent assignment"}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{result}");
    tokio::time::timeout(Duration::from_secs(10), async {
        let events = loop {
            let events = state.db.agent_run_events("parent-run", 0).await.unwrap();
            assert!(
                !events.iter().any(|event| event["type"] == "run-failed"),
                "{events:?}"
            );
            if events.iter().any(|event| {
                event["type"] == "run-completed"
                    || (approval
                        && event["type"] == "subagent-progress"
                        && event["status"] == "awaiting-approval")
            }) {
                break events;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        };
        for _ in 0..if approval { 1 } else { 2 } {
            let names = tools.try_recv().unwrap();
            assert!(names.iter().any(|name| name == "read"), "{names:?}");
            assert_eq!(
                names.iter().any(|name| name == "write"),
                approval,
                "{names:?}"
            );
            for control in [
                "spawn_subagent",
                "list_agents",
                "wait_agent",
                "send_message",
                "stop_agent",
            ] {
                assert!(!names.iter().any(|name| name == control), "{names:?}");
            }
        }
        if approval {
            let held = events
                .iter()
                .find(|event| event["status"] == "awaiting-approval")
                .unwrap();
            let child = held["childSessionId"].as_str().unwrap();
            let run = held["childRunId"].as_str().unwrap();
            let approval_id = held["approvalId"].as_str().unwrap();
            let control = format!("{runs}/parent-run/delegations/{child}");
            let (status, _) = json_request(
                &app,
                "POST",
                &control,
                json!({"action":"stop","childRunId":"previous-run"}),
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT);
            let (status, _) = json_request(
                &app,
                "POST",
                &control,
                json!({"action":"message","childRunId":run,"message":"Only inspect the file."}),
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED);
            assert_eq!(
                state.db.delegations("parent-run").await.unwrap()[0]["pending"],
                json!(["Only inspect the file."])
            );
            let (status, response) = json_request(
                &app,
                "POST",
                &if stop_child {
                    control
                } else {
                    format!("{runs}/parent-run/cancel")
                },
                if stop_child {
                    json!({"action":"stop","childRunId":run})
                } else {
                    json!({})
                },
            )
            .await;
            assert_eq!(status, StatusCode::ACCEPTED, "{response}");
            loop {
                let current = state.db.agent_run(child, run).await.unwrap().unwrap();
                let parent = state
                    .db
                    .agent_run(session["id"].as_str().unwrap(), "parent-run")
                    .await
                    .unwrap()
                    .unwrap();
                if !current.is_live() && !parent.is_live() {
                    assert_eq!(current.status, "cancelled");
                    assert_eq!(
                        parent.status,
                        if stop_child { "completed" } else { "cancelled" }
                    );
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            assert_eq!(
                state.db.delegations("parent-run").await.unwrap()[0]["pending"],
                json!([])
            );
            assert!(state.db.pending_approvals(child).await.unwrap().is_empty());
            let (_, expired) =
                get_request(&app, &format!("/api/v1/agent/approvals/{approval_id}")).await;
            assert_eq!(expired["status"], "expired", "{expired}");
            assert!(!workspace.path().join("pending.txt").exists());
        } else {
            let failed = events
                .iter()
                .find(|event| event["type"] == "tool-failed")
                .unwrap_or_else(|| panic!("{events:?}"));
            let batch: Value = serde_json::from_str(failed["error"].as_str().unwrap()).unwrap();
            assert_eq!(batch["reports"][0]["status"], "completed", "{batch}");
            assert_eq!(batch["reports"][0]["summary"], "Evidence retained");
            assert_eq!(batch["reports"][1]["status"], "failed", "{batch}");
        }
    })
    .await
    .unwrap();
    mock.abort();
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum CrashPoint {
    Queued,
    ChildCheckpoint,
    ChildFinished,
    ToolInFlight,
    Applying,
}

#[tokio::test]
async fn restart_recovers_delegation_without_replaying_completed_work() {
    for point in [
        CrashPoint::Queued,
        CrashPoint::ChildCheckpoint,
        CrashPoint::ChildFinished,
        CrashPoint::ToolInFlight,
        CrashPoint::Applying,
    ] {
        restart_fixture(point).await;
    }
}

async fn restart_fixture(point: CrashPoint) {
    use crate::agent_types::{AppendAgentMessage, UpdateAgentSession};
    use brazier_storage::agent_run_store::RunUpdate;
    let dir = tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (sent, mut received) = tokio::sync::mpsc::unbounded_channel();
    let inference=Router::new().route("/v1/chat/completions",post(move|Json(request):Json<Value>|{
        let sent=sent.clone();
        async move{
            let messages=request["messages"].as_array().unwrap();
            let child=messages.iter().any(|m|m["content"]=="Inspect detail");
            sent.send((child,request.clone())).unwrap();
            let content=if child {"Child result"}else{"Recovered answer"};
            let chunk=json!({"choices":[{"index":0,"delta":{"content":content},"finish_reason":"stop"}]});
            ([(header::CONTENT_TYPE,"text/event-stream")],format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }
    }));
    let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
    remote::upsert(
        &state.data_dir,
        remote::StoredConnection {
            id: "recovery".into(),
            label: "Recovery".into(),
            base_url: format!("http://{address}"),
            api_key: None,
            enabled: true,
            llama_cpp_compatible: false,
            certificate_sha256: None,
        },
    )
    .await
    .unwrap();
    let app = router(state.clone());
    let model = "remote:recovery/qwen3";
    let session_path = "/api/v1/agent/sessions";
    let (_, p) = json_request(
        &app,
        "POST",
        session_path,
        json!({"model":model,"runtime_id":"heavy","enabled_tools":["spawn_subagent","read"]}),
    )
    .await;
    let (_, c) = json_request(
        &app,
        "POST",
        session_path,
        json!({"model":model,"runtime_id":"heavy","enabled_tools":["read"]}),
    )
    .await;
    let parent = p["id"].as_str().unwrap();
    let child = c["id"].as_str().unwrap();
    let db = &state.db;
    db.update_agent_session(
        child,
        UpdateAgentSession {
            runtime_metadata: Some(json!({"kind":"subagent","parent_session_id":parent})),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let message = |role: &str, payload: Value| AppendAgentMessage {
        role: role.into(),
        payload,
    };
    let run = db
        .create_agent_run(
            parent,
            ADMIN,
            "restart-parent",
            Some(&message(
                "user",
                json!({"role":"user","text":"Delegate something"}),
            )),
            None,
        )
        .await
        .unwrap()
        .unwrap();
    let calls =
        json!([{"id":"job","name":"spawn_subagent","arguments":{"prompt":"Inspect detail"}}]);
    db.append_agent_run_event(
        &run,
        "message-committed",
        json!({}),
        Some(&message(
            "assistant",
            json!({"role":"assistant","text":"","toolCalls":calls}),
        )),
        RunUpdate::ToolsPending,
    )
    .await
    .unwrap();
    db.patch_delegation(&run.id,child,json!({
        "initialTask":"Inspect detail","task":"Inspect detail","role":"researcher","model":model,
        "parentSessionId":parent,"parentRunId":run.id,"childSessionId":child,"toolCallId":"job","status":"queued","actor":"owner","user":ADMIN,
        "recoveryState":if point==CrashPoint::Applying{"applying"}else{"queued"}
    })).await.unwrap();
    if point != CrashPoint::Queued {
        let cr = db
            .create_delegated_run(&run.id, child, ADMIN, "restart-child")
            .await
            .unwrap()
            .unwrap();
        if point == CrashPoint::ToolInFlight {
            db.append_agent_run_event(&cr,"message-committed",json!({}),Some(&message("assistant",json!({"role":"assistant","text":"","toolCalls":[{"id":"cmd","name":"bash","arguments":{"command":"unconfirmed"}}]}))),RunUpdate::ToolsPending).await.unwrap();
        } else if point != CrashPoint::ChildCheckpoint {
            db.append_agent_run_event(
                &cr,
                "run-completed",
                json!({}),
                Some(&message(
                    "assistant",
                    json!({"role":"assistant","text":"Child result"}),
                )),
                RunUpdate::Terminal {
                    status: "completed",
                    error: None,
                },
            )
            .await
            .unwrap();
        }
    }
    drop(app);
    drop(state);
    let restarted = test_state(dir.path()).await;
    let db = &restarted.db;
    db.recover_agent_runs().await.unwrap();
    recover_delegations(&restarted).await.unwrap();
    if matches!(point, CrashPoint::ToolInFlight | CrashPoint::Applying) {
        assert_eq!(
            db.agent_run(parent, &run.id).await.unwrap().unwrap().status,
            "interrupted"
        );
        assert_eq!(
            db.delegations(&run.id).await.unwrap()[0]["recoveryState"],
            "needs-review"
        );
        assert!(received.try_recv().is_err());
    } else {
        let done = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let current = db.agent_run(parent, &run.id).await.unwrap().unwrap();
                if !current.is_live() {
                    break current;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        assert_eq!(done.status, "completed", "{point:?}: {done:?}");
        let mut requests = Vec::new();
        while let Ok(r) = received.try_recv() {
            requests.push(r);
        }
        let expected = usize::from(point != CrashPoint::ChildFinished);
        assert_eq!(
            requests.iter().filter(|r| r.0).count(),
            expected,
            "{point:?}"
        );
        assert_eq!(requests.len(), expected + 1, "{point:?}");
        let final_input = &requests.last().unwrap().1["messages"];
        assert!(
            final_input
                .as_array()
                .unwrap()
                .iter()
                .any(|m| m["role"] == "tool"
                    && m["content"]
                        .as_str()
                        .unwrap_or_default()
                        .contains("Child result")),
            "{final_input}"
        );
        assert_eq!(db.list_agent_runs(child).await.unwrap().len(), 1);
        let app = router(restarted.clone());
        let (_, detail) = get_request(&app, &format!("{session_path}/{parent}")).await;
        assert_eq!(
            detail["delegations"][0]["report"]["summary"],
            "Child result"
        );
    }
    mock.abort();
}

#[tokio::test]
async fn delegated_writers_isolate_dirty_files_and_preserve_conflicts() {
    exercise_writers(false, true).await;
}

#[cfg(unix)]
#[tokio::test]
async fn delegated_writers_merge_sandboxed_shell_changes() {
    exercise_writers(true, true).await;
}

#[tokio::test]
async fn delegated_writers_overlap_in_a_non_git_workspace() {
    exercise_writers(false, false).await;
}

async fn exercise_writers(use_shell: bool, git: bool) {
    let dir = tempdir().unwrap();
    let workspace = tempdir().unwrap();
    let repo = workspace.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    if git {
        for args in [
            &["init"][..],
            &[
                "-c",
                "user.email=test@example.com",
                "-c",
                "user.name=Test",
                "commit",
                "--allow-empty",
                "-m",
                "base",
            ],
        ] {
            assert!(
                std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
    }
    std::fs::write(repo.join("dirty"), "keep").unwrap();
    let state = test_state(dir.path()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let barrier = Arc::new(tokio::sync::Barrier::new(2));
    let db = state.db.clone();
    let inference=Router::new().route("/v1/chat/completions",post(move|Json(request):Json<Value>|{
        let barrier=barrier.clone();
        let db=db.clone();
        async move{
            let messages=request["messages"].as_array().unwrap();
            let child=messages.iter().find(|m|m["role"]=="user").unwrap()["content"].as_str().unwrap();
            let call=|name:&str,args:Value|json!({"tool_calls":[{"id":"action","type":"function","index":0,"function":{"name":name,"arguments":args.to_string()}}]});
            let delta=if messages.iter().any(|m|m["role"]=="tool"){
                json!({"content":"Finished"})
            }else if child=="Assign"{
                call("spawn_subagent",json!({"prompts":["First","Second"]}))
            }else{
                barrier.wait().await;
                if !git {
                    json!({"content":"Finished"})
                } else if use_shell {
                    call("bash",json!({"command":format!("printf %s {child} > shared.txt")}))
                } else {
                    // libtest cannot act as the Windows daemon's AppContainer launcher.
                    // Simulate an editor in each isolated checkout, then let the
                    // real writer collect, merge and preserve conflicting changes.
                    let rows = db.delegations("writers").await.unwrap();
                    let row = rows.iter().find(|row| row["task"] == child).unwrap();
                    let checkout = std::path::Path::new(row["writer"]["path"].as_str().unwrap());
                    assert_eq!(std::fs::read_to_string(checkout.join("dirty")).unwrap(), "keep");
                    std::fs::write(checkout.join("shared.txt"), child).unwrap();
                    json!({"content":"Finished"})
                }
            };
            let reason=if delta.get("tool_calls").is_some(){"tool_calls"}else{"stop"};
            let chunk=json!({"usage":{"completion_tokens":7,"prompt_tokens":42},"choices":[{"index":0,"delta":delta,"finish_reason":reason}]});
            ([(header::CONTENT_TYPE,"text/event-stream")],format!("data: {chunk}\n\ndata: [DONE]\n\n"))
        }
    }));
    let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
    remote::upsert(
        &state.data_dir,
        remote::StoredConnection {
            id: "writers".into(),
            label: "Writers".into(),
            base_url: format!("http://{address}"),
            api_key: None,
            enabled: true,
            llama_cpp_compatible: false,
            certificate_sha256: None,
        },
    )
    .await
    .unwrap();
    let app = router(state.clone());
    let (status, session) = json_request(
        &app,
        "POST",
        "/api/v1/agent/sessions",
        json!({
            "model":"remote:writers/qwen3","runtime_id":"heavy","workspace_path":repo,
            "permission_mode":"sandbox-only","enabled_tools":["spawn_subagent","bash"]
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let id = session["id"].as_str().unwrap();
    let (status, run) = json_request(
        &app,
        "POST",
        &format!("/api/v1/agent/sessions/{id}/runs"),
        json!({"runId":"writers","text":"Assign"}),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{run}");
    let result = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let current = state.db.agent_run(id, "writers").await.unwrap().unwrap();
            if !current.is_live() {
                break current;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await;
    mock.abort();
    let rows = state.db.delegations("writers").await.unwrap();
    assert_eq!(
        result.unwrap_or_else(|_| panic!("{rows:?}")).status,
        "completed",
        "{rows:?}"
    );
    if !git {
        let child = rows[0]["childSessionId"].as_str().unwrap();
        let (status, detail) = json_request(
            &app,
            "GET",
            &format!("/api/v1/agent/sessions/{child}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(detail["delegations"], json!([]));
        let team = detail["team"].as_array().unwrap();
        assert_eq!(team.len(), 2);
        assert!(team.iter().all(|member| member["usage"]["completionTokens"].as_u64().is_some_and(|n| n > 0)), "{team:?}");
        for row in &rows {
            assert!(team.iter().any(|member| member["childSessionId"] == row["childSessionId"]));
        }
        // Both requests reached the barrier before either child finished.
        assert_eq!(rows.len(), 2);
        assert!(rows.iter().all(|r| r["status"] == "completed"), "{rows:?}");
        return;
    }
    let merged = rows
        .iter()
        .find(|r| r["recoveryState"] == "merged")
        .unwrap_or_else(|| panic!("{rows:?}"));
    let conflict = rows
        .iter()
        .find(|r| r["recoveryState"] == "conflict")
        .unwrap_or_else(|| panic!("{rows:?}"));
    let kept = std::path::Path::new(conflict["worktreePath"].as_str().unwrap());
    assert_eq!(
        std::fs::read_to_string(repo.join("shared.txt")).unwrap(),
        merged["task"]
    );
    assert_eq!(
        std::fs::read_to_string(kept.join("shared.txt")).unwrap(),
        conflict["task"]
    );
    assert_eq!(std::fs::read_to_string(kept.join("dirty")).unwrap(), "keep");
    assert_eq!(std::fs::read_to_string(repo.join("dirty")).unwrap(), "keep");
    let child = state
        .db
        .agent_session(merged["childSessionId"].as_str().unwrap())
        .await
        .unwrap();
    assert!(!std::path::Path::new(child.workspace_path.as_deref().unwrap()).exists());
}

#[tokio::test]
async fn goal_continues_until_verified_and_preserves_blocked_objectives() {
    let dir = tempdir().unwrap();
    let state = test_state(dir.path()).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let inference = Router::new().route("/v1/chat/completions", post(|Json(request): Json<Value>| async move {
        let messages = &request["messages"];
        let body = messages.to_string();
        let content = if messages[0]["content"] == crate::agent_harness::goal::REVIEW {
            if body.contains("Need permission") { "BLOCKED" }
            else if body.contains("2 + 2 = 4") { "VERIFIED" }
            else { "CONTINUE" }
        } else if body.contains("Active goal: Wait for permission") {
            "Need permission"
        } else if body.contains("Goal verification found unfinished work") {
            "2 + 2 = 4"
        } else { "I will check" };
        let chunk = json!({"choices":[{"index":0,"delta":{"content":content},"finish_reason":"stop"}]});
        ([(header::CONTENT_TYPE, "text/event-stream")],format!("data: {chunk}\n\ndata: [DONE]\n\n"))
    }));
    let mock = tokio::spawn(async move { axum::serve(listener, inference).await.unwrap() });
    remote::upsert(&state.data_dir, remote::StoredConnection {
        id:"test".into(), label:"Test".into(), base_url:format!("http://{address}"),
        api_key:None, enabled:true, llama_cpp_compatible:false, certificate_sha256:None,
    }).await.unwrap();
    let app = router(state.clone());
    let (_, session) = json_request(&app,"POST","/api/v1/agent/sessions",json!({"model":"remote:test/qwen3"})).await;
    let id = session["id"].as_str().unwrap();
    let runs = format!("/api/v1/agent/sessions/{id}/runs");
    for (run,text,expected) in [
        ("calc","/goal Add two and two","2 + 2 = 4"),
        ("done","/goal","No active goal"),
        ("blocked","/goal Wait for permission","Goal paused"),
        ("status","/goal","Active goal: Wait for permission"),
        ("clear","/goal clear","Goal cleared"),
        ("empty","/goal","No active goal"),
    ] {
        let (status,result) = json_request(&app,"POST",&runs,json!({"runId":run,"text":text})).await;
        assert_eq!(status,StatusCode::ACCEPTED,"{result}");
        tokio::time::timeout(Duration::from_secs(8), async {
            app.clone().oneshot(Request::builder().uri(format!("{runs}/{run}/events")).body(Body::empty()).unwrap()).await.unwrap().into_body().collect().await.unwrap()
        }).await.unwrap();
        let messages = state.db.agent_messages(id).await.unwrap();
        let last = &messages.last().unwrap().payload;
        assert!(last["text"].as_str().unwrap().contains(expected), "{run}: {last}");
    }
    mock.abort();
}
