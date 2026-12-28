// Two people on one host. Everything here goes through the HTTP API with
// each user's own device credential: user B, and the host's owner, must not
// list, read, change, delete or refer to anything of user A's by its id.

use super::*;
use crate::client_auth::ClientScope;

const PNG: &[u8] = b"\x89PNG\r\n\x1a\nana's private picture";

struct Host {
    _dir: tempfile::TempDir,
    state: AppState,
    app: Router,
}

struct Person {
    id: String,
    key: String,
}

async fn host() -> Host {
    let dir = tempdir().unwrap();
    let mut state = test_state(dir.path()).await;
    state.api_keys = vec!["owner-key".into()];
    let app = router(state.clone());
    Host {
        _dir: dir,
        state,
        app,
    }
}

/// Create a member through the owner's API and pair one device for them.
async fn person(host: &Host, name: &str, scopes: &[ClientScope], agent: bool) -> Person {
    let (status, user) = call(
        host,
        "owner-key",
        "POST",
        "/api/v1/auth/users",
        json!({ "name": name, "agent_allowed": agent }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{user}");
    let id = user["id"].as_str().unwrap().to_owned();
    let key = pair(host, "owner-key", &id, scopes).await;
    Person { id, key }
}

async fn pair(host: &Host, as_key: &str, user_id: &str, scopes: &[ClientScope]) -> String {
    let (status, invite) = call(
        host,
        as_key,
        "POST",
        "/api/v1/auth/pairings",
        json!({ "client_name": "Phone", "scopes": scopes, "user_id": user_id }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{invite}");
    let id = invite["pairing"]["id"].as_str().unwrap();
    let (status, claimed) = call(
        host,
        "",
        "POST",
        &format!("/api/v1/auth/pairings/{id}/claim"),
        json!({ "code": invite["code"] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{claimed}");
    assert_eq!(claimed["user"]["id"], user_id);
    claimed["api_key"].as_str().unwrap().to_owned()
}

async fn call(host: &Host, key: &str, method: &str, uri: &str, body: Value) -> (StatusCode, Value) {
    call_with(host, key, method, uri, body, &[]).await
}

async fn call_with(
    host: &Host,
    key: &str,
    method: &str,
    uri: &str,
    body: Value,
    headers: &[(&str, &str)],
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(uri)
        .header("content-type", "application/json")
        .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42_002))));
    if !key.is_empty() {
        request = request.header("authorization", format!("Bearer {key}"));
    }
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let body = if body.is_null() {
        Body::empty()
    } else {
        Body::from(body.to_string())
    };
    let response = host
        .app
        .clone()
        .oneshot(request.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn upload(host: &Host, key: &str, bytes: &[u8]) -> String {
    use base64::Engine as _;
    let (status, blob) = call(
        host,
        key,
        "POST",
        "/api/v1/blobs",
        json!({
            "mime_type": "image/png",
            "data_base64": base64::engine::general_purpose::STANDARD.encode(bytes),
            "filename": "picture.png",
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{blob}");
    blob["sha256"].as_str().unwrap().to_owned()
}

fn blob_part(sha256: &str) -> Value {
    json!([{
        "type": "brazier_blob",
        "brazier_blob": { "sha256": sha256, "mime_type": "image/png", "name": "picture.png" }
    }])
}

/// What Ana keeps on the host, by id.
struct Private {
    conversation: String,
    message: String,
    blob: String,
    memory: String,
    generation: String,
    generated_blob: String,
}

async fn ana_stores_her_things(host: &Host, ana: &Person) -> Private {
    let (status, conversation) = call(
        host,
        &ana.key,
        "POST",
        "/api/v1/conversations",
        json!({ "title": "Ana's diary" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{conversation}");
    let conversation = conversation["id"].as_str().unwrap().to_owned();
    let blob = upload(host, &ana.key, PNG).await;
    let (status, message) = call(
        host,
        &ana.key,
        "POST",
        &format!("/api/v1/conversations/{conversation}/messages"),
        json!({ "role": "user", "content": "the secret is plum" }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{message}");
    let message = message["id"].as_str().unwrap().to_owned();
    let (status, attached) = call(
        host,
        &ana.key,
        "POST",
        &format!("/api/v1/conversations/{conversation}/messages"),
        json!({ "role": "user", "content": blob_part(&blob), "parent_id": message }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{attached}");
    let (status, run) = call(
        host,
        &ana.key,
        "POST",
        &format!("/api/v1/conversations/{conversation}/runs"),
        json!({
            "parent_message_id": message,
            "assistant_message_id": null,
            "model": "test",
            "settings": {},
            "response_text": "plum"
        }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{run}");
    let (status, memory) = call(
        host,
        &ana.key,
        "POST",
        "/api/v1/memories",
        json!({ "text": "Ana's favourite fruit is plum", "source_conversation_id": conversation }),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{memory}");
    // A finished Generate job, recorded the way the endpoint records one.
    let generated = blob_store::store_bytes(
        &host.state.data_dir,
        b"\x89PNG\r\n\x1a\nana's generated picture",
        "image/png",
        Some("generated.png"),
    )
    .await
    .unwrap();
    grant_blob(&host.state, &ana.id, &generated.sha256).await;
    let generation = record_generation(
        &host.state,
        &ana.id,
        "image",
        &generated,
        &json!({}),
        ("a plum", None),
    )
    .await
    .unwrap();
    Private {
        conversation,
        message,
        blob,
        memory: memory["id"].as_str().unwrap().to_owned(),
        generation,
        generated_blob: generated.sha256,
    }
}

#[tokio::test]
async fn another_user_and_the_owner_cannot_reach_a_users_chats_files_or_memories() {
    let host = host().await;
    let scopes = [ClientScope::Inference];
    let ana = person(&host, "Ana", &scopes, false).await;
    let ben = person(&host, "Ben", &scopes, false).await;
    let hers = ana_stores_her_things(&host, &ana).await;
    let (_, own) = call(
        &host,
        &ben.key,
        "POST",
        "/api/v1/conversations",
        json!({ "title": "Ben's" }),
    )
    .await;
    let own = own["id"].as_str().unwrap().to_owned();
    let conversation = format!("/api/v1/conversations/{}", hers.conversation);

    // Ben, and the owner key: the admin has no way in either.
    for key in [ben.key.as_str(), "owner-key"] {
        // Listing and searching show nothing of hers.
        for uri in [
            "/api/v1/conversations",
            "/api/v1/conversations?q=plum",
            "/api/v1/conversations?q=diary",
            "/api/v1/memories",
            "/api/v1/memories?q=plum",
            "/api/v1/generate/history",
        ] {
            let (status, listed) = call(&host, key, "GET", uri, Value::Null).await;
            assert_eq!(status, StatusCode::OK, "{uri}: {listed}");
            let text = listed.to_string();
            assert!(
                !text.contains("plum") && !text.contains(&hers.conversation) && !text.contains("Ana"),
                "{uri} leaked: {text}"
            );
        }
        let (_, sourced) = call(
            &host,
            key,
            "GET",
            &format!("/api/v1/memories/conversation/{}", hers.conversation),
            Value::Null,
        )
        .await;
        assert_eq!(sourced["data"], json!([]));

        // By id: read, change, delete. Each answers as for an unknown id.
        let message = format!("{conversation}/messages/{}", hers.message);
        let memory = format!("/api/v1/memories/{}", hers.memory);
        for (method, uri, body) in [
            ("GET", conversation.clone(), Value::Null),
            ("PATCH", conversation.clone(), json!({ "title": "Mine now" })),
            ("DELETE", conversation.clone(), Value::Null),
            ("GET", format!("{conversation}/export"), Value::Null),
            ("GET", format!("{conversation}/messages"), Value::Null),
            (
                "POST",
                format!("{conversation}/messages"),
                json!({ "role": "user", "content": "planted" }),
            ),
            ("PATCH", message, json!({ "content": "rewritten" })),
            ("GET", format!("{conversation}/runs"), Value::Null),
            (
                "POST",
                format!("{conversation}/runs"),
                json!({
                    "parent_message_id": null, "assistant_message_id": null,
                    "model": "test", "settings": {}, "response_text": null
                }),
            ),
            ("GET", memory.clone(), Value::Null),
            ("PATCH", memory.clone(), json!({ "text": "rewritten" })),
            ("DELETE", memory, Value::Null),
            (
                "DELETE",
                format!("/api/v1/generate/history/{}", hers.generation),
                Value::Null,
            ),
            // A memory cannot be hung on her conversation either.
            (
                "POST",
                "/api/v1/memories".to_owned(),
                json!({ "text": "x", "source_conversation_id": hers.conversation }),
            ),
        ] {
            let (status, body) = call(&host, key, method, &uri, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        }
        // A running turn of hers cannot be watched or stopped.
        let running = turns::begin(&hers.conversation).expect("no turn yet");
        let (_, turn) = call(&host, key, "GET", &format!("{conversation}/turn"), Value::Null).await;
        assert_eq!(turn, json!({ "active": false }));
        let (_, stopped) = call(
            &host,
            key,
            "POST",
            &format!("{conversation}/turn/cancel"),
            Value::Null,
        )
        .await;
        assert_eq!(stopped, json!({ "cancelled": false }));
        drop(running);

        // Her files: the upload and the generated one, by digest.
        for sha256 in [&hers.blob, &hers.generated_blob] {
            let (status, body) =
                call(&host, key, "GET", &format!("/api/v1/blobs/{sha256}"), Value::Null).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            for (uri, body) in [
                (
                    "/api/v1/generate/image",
                    json!({ "prompt": "x", "model_id": "m", "init_image_blob": sha256 }),
                ),
                (
                    "/api/v1/generate/video",
                    json!({ "prompt": "x", "model_id": "m", "init_image_blob": sha256 }),
                ),
                (
                    "/api/v1/generate/video",
                    json!({ "prompt": "x", "model_id": "m", "ref_image_blobs": [sha256] }),
                ),
                ("/v1/audio/transcriptions", json!({ "file_sha256": sha256 })),
            ] {
                let (status, body) = call(&host, key, "POST", uri, body).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{uri}: {body}");
                assert!(body.to_string().contains("blob not found"), "{uri}: {body}");
            }
        }
    }

    // Her digest written in capitals is the same file, and as closed.
    let (status, body) = call(
        &host,
        &ben.key,
        "GET",
        &format!("/api/v1/blobs/{}", hers.blob.to_ascii_uppercase()),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // A run in his conversation that names her message answers exactly as
    // one that names a message nobody has.
    let mut answers = Vec::new();
    for message in [hers.message.as_str(), "no-such-message"] {
        answers.push(
            call(
                &host,
                &ben.key,
                "POST",
                &format!("/api/v1/conversations/{own}/runs"),
                json!({
                    "parent_message_id": message, "assistant_message_id": null,
                    "model": "test", "settings": {}, "response_text": null
                }),
            )
            .await,
        );
    }
    assert_ne!(answers[0].0, StatusCode::CREATED, "{}", answers[0].1);
    assert_eq!(answers[0], answers[1]);
    // An Agent session kept on another computer can be bound: a desktop that
    // runs Agent locally keeps its session id on a conversation stored here.
    let (status, body) = call(
        &host,
        &ben.key,
        "PATCH",
        &format!("/api/v1/conversations/{own}"),
        json!({ "agent_session_id": "session-on-bens-own-computer" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    // Referring to her things from Ben's own conversation and chat turns.
    let (status, body) = call(
        &host,
        &ben.key,
        "POST",
        &format!("/api/v1/conversations/{own}/messages"),
        json!({ "role": "user", "content": blob_part(&hers.blob) }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    let (status, body) = call(
        &host,
        &ben.key,
        "POST",
        "/api/v1/conversations/import",
        json!({
            "schema_version": 2,
            "exported_at": "",
            "conversation": { "id": "x", "title": "Borrowed", "created_at": "", "updated_at": "" },
            "messages": [{
                "id": "m1", "conversation_id": "x", "parent_id": null, "role": "user",
                "content": blob_part(&hers.blob), "model": null, "created_at": ""
            }],
                        "blobs": []
        }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    for (route, content) in [
        ("/v1/chat/completions", blob_part(&hers.blob)),
        (
            "/v1/chat/completions",
            json!(format!("animate brazier_blob:{}", hers.blob)),
        ),
    ] {
        for stream in [false, true] {
            let (status, body) = call(
                &host,
                &ben.key,
                "POST",
                route,
                json!({
                    "model": "test", "stream": stream, "builtin_tools": true,
                    "messages": [{ "role": "user", "content": content }]
                }),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
            assert!(body.to_string().contains("blob not found"), "{body}");
        }
    }
    let (status, body) = call(
        &host,
        &ben.key,
        "POST",
        "/v1/responses",
        json!({ "model": "test", "input": format!("read brazier_blob:{}", hers.blob) }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    // A turn asked to save itself into her conversation is refused before it runs.
    let (status, body) = call_with(
        &host,
        &ben.key,
        "POST",
        "/v1/chat/completions",
        json!({ "model": "test", "stream": true, "messages": [{ "role": "user", "content": "hi" }] }),
        &[
            ("x-brazier-conversation", &hers.conversation),
            ("x-brazier-parent-message", &hers.message),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
    assert!(!turns::active(&hers.conversation));
    // Nor may a turn in his own conversation follow one of her messages.
    let (status, body) = call_with(
        &host,
        &ben.key,
        "POST",
        "/v1/chat/completions",
        json!({ "model": "test", "stream": true, "messages": [{ "role": "user", "content": "hi" }] }),
        &[
            ("x-brazier-conversation", &own),
            ("x-brazier-parent-message", &hers.message),
        ],
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Ana still has all of it, unchanged.
    let (status, kept) = call(&host, &ana.key, "GET", &conversation, Value::Null).await;
    assert_eq!((status, &kept["title"]), (StatusCode::OK, &json!("Ana's diary")));
    let (_, messages) = call(
        &host,
        &ana.key,
        "GET",
        &format!("{conversation}/messages"),
        Value::Null,
    )
    .await;
    assert_eq!(messages["data"].as_array().unwrap().len(), 2);
    assert_eq!(messages["data"][0]["content"], "the secret is plum");
    let (_, memories) = call(&host, &ana.key, "GET", "/api/v1/memories", Value::Null).await;
    assert_eq!(memories["data"].as_array().unwrap().len(), 1);
    assert_eq!(memories["data"][0]["text"], "Ana's favourite fruit is plum");
    let (_, history) = call(&host, &ana.key, "GET", "/api/v1/generate/history", Value::Null).await;
    assert_eq!(history["data"][0]["id"], hers.generation);
    for sha256 in [&hers.blob, &hers.generated_blob] {
        let (status, _) = call(
            &host,
            &ana.key,
            "GET",
            &format!("/api/v1/blobs/{sha256}"),
            Value::Null,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    let (_, exported) = call(&host, &ana.key, "GET", &format!("{conversation}/export"), Value::Null)
        .await;
    assert_eq!(exported["blobs"][0]["sha256"], hers.blob);
}

/// The same bytes uploaded by two people are one file, and each may use it.
#[tokio::test]
async fn a_blob_two_users_both_uploaded_belongs_to_both() {
    let host = host().await;
    let scopes = [ClientScope::Inference];
    let ana = person(&host, "Ana", &scopes, false).await;
    let ben = person(&host, "Ben", &scopes, false).await;
    let hers = upload(&host, &ana.key, PNG).await;
    assert_eq!(upload(&host, &ben.key, PNG).await, hers);
    for key in [&ana.key, &ben.key] {
        let (status, _) =
            call(&host, key, "GET", &format!("/api/v1/blobs/{hers}"), Value::Null).await;
        assert_eq!(status, StatusCode::OK);
    }
    // Removing Ben leaves the file for Ana.
    let (status, _) = call(
        &host,
        "owner-key",
        "DELETE",
        &format!("/api/v1/auth/users/{}", ben.id),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) =
        call(&host, &ana.key, "GET", &format!("/api/v1/blobs/{hers}"), Value::Null).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn one_users_devices_share_their_data_and_their_memory_setting_is_their_own() {
    let host = host().await;
    let scopes = [ClientScope::Inference];
    let ana = person(&host, "Ana", &scopes, false).await;
    let ben = person(&host, "Ben", &scopes, false).await;
    let hers = ana_stores_her_things(&host, &ana).await;
    let laptop = pair(&host, "owner-key", &ana.id, &scopes).await;

    let (_, listed) = call(&host, &laptop, "GET", "/api/v1/conversations", Value::Null).await;
    assert_eq!(listed["data"][0]["id"], hers.conversation);
    let (_, memories) = call(&host, &laptop, "GET", "/api/v1/memories?q=plum", Value::Null).await;
    assert_eq!(memories["data"][0]["id"], hers.memory);
    let (status, _) = call(
        &host,
        &laptop,
        "GET",
        &format!("/api/v1/blobs/{}", hers.blob),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // Each device says which user it is.
    let (_, info) = call(&host, &laptop, "GET", "/api/v1/daemon/info", Value::Null).await;
    assert_eq!(info["user"]["id"], ana.id);
    assert_eq!(info["user"]["name"], "Ana");
    assert_eq!(info["user"]["role"], "member");
    assert_eq!(info["user"]["agent_allowed"], false);
    let (_, info) = call(&host, "owner-key", "GET", "/api/v1/daemon/info", Value::Null).await;
    assert_eq!(info["user"]["role"], "admin");

    // A device with only the inference scope reads and changes its own
    // user's memory setting; nobody else's moves.
    let (status, saved) = call(
        &host,
        &ana.key,
        "PUT",
        "/api/v1/memories/settings",
        json!({ "enabled": false }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{saved}");
    let (_, on_laptop) =
        call(&host, &laptop, "GET", "/api/v1/memories/settings", Value::Null).await;
    assert_eq!(on_laptop["enabled"], false);
    for key in [ben.key.as_str(), "owner-key"] {
        let (_, other) = call(&host, key, "GET", "/api/v1/memories/settings", Value::Null).await;
        assert_eq!(other["enabled"], true);
    }
    // The switch alone leaves the rest of her memory settings as they were.
    let (_, tuned) = call(
        &host,
        &ana.key,
        "PUT",
        "/api/v1/memories/settings",
        json!({ "enabled": true, "recall_count": 3, "dreaming": "off" }),
    )
    .await;
    assert_eq!((&tuned["recall_count"], &tuned["dreaming"]), (&json!(3), &json!("off")));
    let (_, switched) = call(
        &host,
        &laptop,
        "PUT",
        "/api/v1/memories/settings",
        json!({ "enabled": false }),
    )
    .await;
    assert_eq!(switched["enabled"], false);
    assert_eq!((&switched["recall_count"], &switched["dreaming"]), (&json!(3), &json!("off")));
    let (status, _) = call(&host, &ana.key, "GET", "/api/v1/preferences/memory", Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "management is still a scope");
}

/// What a host looked like before users: one pool, several paired devices.
#[tokio::test]
async fn devices_and_data_from_before_users_belong_to_the_owner() {
    let host = host().await;
    let db = &host.state.db;
    let pairing = db
        .create_pairing_request("Old phone", &[ClientScope::Inference], 60)
        .await
        .unwrap();
    let phone = db
        .claim_pairing_request(&pairing.request.id, &pairing.code)
        .await
        .unwrap();
    // Rows as the previous schema wrote them: no user named anywhere.
    db.execute_for_tests("INSERT INTO conversations(id, title) VALUES('old', 'From before')").await.unwrap();
    db.execute_for_tests("INSERT INTO memories(id, text) VALUES('old-memory', 'Likes tea')").await.unwrap();

    for key in [phone.api_key.as_str(), "owner-key"] {
        let (_, info) = call(&host, key, "GET", "/api/v1/daemon/info", Value::Null).await;
        assert_eq!(info["user"]["id"], ADMIN);
        assert_eq!(info["user"]["role"], "admin");
        let (_, listed) = call(&host, key, "GET", "/api/v1/conversations", Value::Null).await;
        assert_eq!(listed["data"][0]["id"], "old");
        let (_, memories) = call(&host, key, "GET", "/api/v1/memories", Value::Null).await;
        assert_eq!(memories["data"][0]["id"], "old-memory");
    }
    // A member added later sees none of it.
    let ben = person(&host, "Ben", &[ClientScope::Inference], false).await;
    let (_, listed) = call(&host, &ben.key, "GET", "/api/v1/conversations", Value::Null).await;
    assert_eq!(listed["data"], json!([]));
}

#[tokio::test]
async fn only_the_owner_manages_users_and_an_invite_names_its_user() {
    let host = host().await;
    let managing = [ClientScope::Inference, ClientScope::Management];
    let ana = person(&host, "Ana", &managing, false).await;
    let ben = person(&host, "Ben", &[ClientScope::Inference], false).await;

    // A member with the management scope manages the host, not its people.
    for (method, uri, body) in [
        ("GET", "/api/v1/auth/users".to_owned(), Value::Null),
        ("POST", "/api/v1/auth/users".to_owned(), json!({ "name": "Cy" })),
        (
            "PATCH",
            format!("/api/v1/auth/users/{}", ben.id),
            json!({ "agent_allowed": true }),
        ),
        ("DELETE", format!("/api/v1/auth/users/{}", ben.id), Value::Null),
        (
            "POST",
            "/api/v1/auth/pairings".to_owned(),
            json!({ "client_name": "Spy", "scopes": ["inference"], "user_id": ben.id }),
        ),
    ] {
        let (status, body) = call(&host, &ana.key, method, &uri, body).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{method} {uri}: {body}");
    }
    // She sees and revokes her own devices only.
    let (_, devices) = call(&host, &ana.key, "GET", "/api/v1/auth/clients", Value::Null).await;
    assert_eq!(devices["data"].as_array().unwrap().len(), 1);
    assert_eq!(devices["data"][0]["user_id"], ana.id);
    let (_, all) = call(&host, "owner-key", "GET", "/api/v1/auth/clients", Value::Null).await;
    let bens = all["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|device| device["user_id"] == ben.id.as_str())
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let (status, _) = call(
        &host,
        &ana.key,
        "DELETE",
        &format!("/api/v1/auth/clients/{bens}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let (status, _) = call(&host, &ben.key, "GET", "/api/v1/conversations", Value::Null).await;
    assert_eq!(status, StatusCode::OK, "Ben's device still works");

    // An invite without a user is for the caller's own; the preview says
    // which host and which user before anything is claimed.
    let (status, invite) = call(
        &host,
        &ana.key,
        "POST",
        "/api/v1/auth/pairings",
        json!({ "client_name": "Ana's tablet", "scopes": ["inference"] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{invite}");
    assert_eq!(invite["user"]["id"], ana.id);
    assert_eq!(invite["warnings"], json!([]));
    let (status, preview) = call(
        &host,
        "",
        "POST",
        &format!(
            "/api/v1/auth/pairings/{}/preview",
            invite["pairing"]["id"].as_str().unwrap()
        ),
        json!({ "code": invite["code"] }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{preview}");
    assert_eq!(preview["user"]["name"], "Ana");
    assert_eq!(preview["user"]["role"], "member");
    assert!(preview["daemon"]["display_name"].is_string());
    let (_, invites) = call(&host, &ana.key, "GET", "/api/v1/auth/pairings", Value::Null).await;
    assert!(
        invites["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|pairing| pairing["user_id"] == ana.id.as_str())
    );

    let (_, users) = call(&host, "owner-key", "GET", "/api/v1/auth/users", Value::Null).await;
    let names: Vec<&str> = users["data"]
        .as_array()
        .unwrap()
        .iter()
        .map(|user| user["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["Owner", "Ana", "Ben"]);
    assert_eq!(users["data"][1]["device_count"], 1);
    assert!(users["agent_access_warning"].as_str().unwrap().contains("files"));
    let (status, body) = call(
        &host,
        "owner-key",
        "POST",
        "/api/v1/auth/users",
        json!({ "name": "ana" }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "names are unique: {body}");
    let (status, body) = call(
        &host,
        "owner-key",
        "DELETE",
        &format!("/api/v1/auth/users/{ADMIN}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn agent_is_off_for_a_member_until_the_owner_allows_it_with_a_warning() {
    let host = host().await;
    let ben = person(&host, "Ben", &[ClientScope::Inference], false).await;
    let agent_invite = json!({
        "client_name": "Ben's laptop", "scopes": ["inference", "agent"], "user_id": ben.id
    });

    let (status, refused) = call(
        &host,
        "owner-key",
        "POST",
        "/api/v1/auth/pairings",
        agent_invite.clone(),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert!(refused.to_string().contains("Agent is turned off for Ben"));

    let user = format!("/api/v1/auth/users/{}", ben.id);
    let (status, allowed) =
        call(&host, "owner-key", "PATCH", &user, json!({ "agent_allowed": true })).await;
    assert_eq!(status, StatusCode::OK, "{allowed}");
    assert_eq!(allowed["agent_allowed"], true);
    assert_eq!(allowed["warnings"][0]["code"], "agent_host_access");

    let (status, invite) =
        call(&host, "owner-key", "POST", "/api/v1/auth/pairings", agent_invite).await;
    assert_eq!(status, StatusCode::OK, "{invite}");
    assert_eq!(invite["warnings"][0]["code"], "agent_host_access");
    let pairing = invite["pairing"]["id"].as_str().unwrap();
    let (_, preview) = call(
        &host,
        "",
        "POST",
        &format!("/api/v1/auth/pairings/{pairing}/preview"),
        json!({ "code": invite["code"] }),
    )
    .await;
    assert_eq!(preview["warnings"][0]["code"], "agent_host_access");
    let (_, claimed) = call(
        &host,
        "",
        "POST",
        &format!("/api/v1/auth/pairings/{pairing}/claim"),
        json!({ "code": invite["code"] }),
    )
    .await;
    let laptop = claimed["api_key"].as_str().unwrap().to_owned();
    let (status, _) = call(&host, &laptop, "GET", "/api/v1/agent/sessions", Value::Null).await;
    assert_eq!(status, StatusCode::OK);

    // Turning it off again takes the scope from the device at once.
    let (_, off) = call(&host, "owner-key", "PATCH", &user, json!({ "agent_allowed": false })).await;
    assert_eq!(off["warnings"], json!([]));
    for uri in ["/api/v1/agent/sessions", "/api/v1/computer/sessions"] {
        let (status, body) = call(&host, &laptop, "GET", uri, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{uri}: {body}");
    }
    let (_, info) = call(&host, &laptop, "GET", "/api/v1/daemon/info", Value::Null).await;
    assert_eq!(info["client"]["scopes"], json!(["inference"]));
    // An invite for the owner carries no warning: nothing changes for them.
    let (_, own) = call(
        &host,
        "owner-key",
        "POST",
        "/api/v1/auth/pairings",
        json!({ "client_name": "Mine", "scopes": ["inference", "agent"] }),
    )
    .await;
    assert_eq!(own["warnings"], json!([]));
    assert_eq!(own["user"]["role"], "admin");
}

#[tokio::test]
async fn zot_read_receipts_leave_later_replies_unread() -> anyhow::Result<()> {
    use brazier_protocol::automations::UpdateAutomationSettings;

    let host = host().await;
    let db = &host.state.db;
    db.update_automation_settings(
        ADMIN,
        UpdateAutomationSettings {
            enabled: Some(true),
            persistent_agent_enabled: Some(true),
            ..Default::default()
        },
    ).await?;
    let id = &db.list_persistent_agents(ADMIN).await?[0].id;
    let route = format!("/api/v1/automations/agents/{id}/messages/read");
    let mut messages = Vec::new();
    for text in ["first", "last shown", "arrived later"] {
        messages.push(db.append_zot_message(
            ADMIN, id, "assistant", "proactive", text, None, None, &[], None, false,
        ).await?);
    }
    let through = &messages[1].id;
    let scoped = format!("{route}?through={through}");
    let (status, receipt) = call(&host, "owner-key", "POST", &scoped, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{receipt}");
    assert_eq!(receipt, json!({"marked_read":2, "remaining_unread":1}));
    assert_eq!(db.zot_unread_counts(ADMIN).await?.get(id), Some(&1));
    assert_eq!(db.mark_zot_messages_read_through("other", id, &messages[2].id).await?, (0, 0));
    for path in [scoped, format!("{route}?through=deleted")] {
        let (_, receipt) = call(&host, "owner-key", "POST", &path, Value::Null).await;
        assert_eq!(receipt, json!({"marked_read":0, "remaining_unread":1}));
    }
    let (_, receipt) = call(&host, "owner-key", "POST", &route, Value::Null).await;
    assert_eq!(receipt, json!({"marked_read":1}));
    Ok(())
}

#[tokio::test]
async fn task_history_limits_each_user_separately_and_summaries_skip_turn_snapshots() {
    let host = host().await;
    let scopes = [ClientScope::Inference, ClientScope::Agent];
    let ana = person(&host, "Ana", &scopes, true).await;
    let request: crate::agent_types::CreateAgentSession =
        serde_json::from_value(json!({"model":"gguf:test"})).unwrap();
    let db = &host.state.db;
    let mine = db.create_agent_session_owned(request.clone(), "ana-device", &ana.id).await.unwrap();
    db.update_agent_session(&mine.id, crate::agent_types::UpdateAgentSession {
        compaction: Some(json!({"summary":"stored context"})),
        runtime_metadata: Some(json!({
            "worktree":{"source_path":"/src"},
            "undo":[{"before":"file contents"}],
            "redo":[{"after":"file contents"}]
        })),
        ..Default::default()
    }).await.unwrap();
    // A busy user must not push another user's tasks out of the list.
    let mut oldest = None;
    for _ in 0..102 {
        let task = db.create_agent_session(request.clone()).await.unwrap();
        oldest.get_or_insert(task.id);
    }
    let history = "/api/v1/agent/sessions";
    let summaries = "/api/v1/agent/sessions?summary=true";
    let (status, recent) = call(&host, &ana.key, "GET", history, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{recent}");
    assert_eq!(recent["data"].as_array().unwrap().len(), 1);
    assert_eq!(recent["data"][0]["id"], mine.id);
    assert_eq!(recent["data"][0]["compaction"]["summary"], "stored context");
    assert!(recent["data"][0]["runtime_metadata"]["undo"].is_array());
    let (status, brief) = call(&host, &ana.key, "GET", summaries, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{brief}");
    assert_eq!(brief["data"].as_array().unwrap().len(), 1);
    let row = &brief["data"][0];
    assert_eq!(row["id"], mine.id);
    assert!(row.get("compaction").is_none());
    assert!(row.get("user_id").is_none() && row.get("owner_client_id").is_none());
    assert_eq!(row["runtime_metadata"], json!({"worktree":{"source_path":"/src"}}));

    let (_, recent) = call(&host, "owner-key", "GET", history, Value::Null).await;
    assert_eq!(recent["data"].as_array().unwrap().len(), 100);
    let (_, all) = call(&host, "owner-key", "GET", summaries, Value::Null).await;
    let rows = all["data"].as_array().unwrap();
    assert_eq!(rows.len(), 102);
    assert_eq!(rows.last().unwrap()["id"], oldest.unwrap());
    assert!(rows.iter().all(|row| row["id"] != mine.id));
}

#[tokio::test]
async fn a_users_agent_sessions_approvals_and_artifacts_are_out_of_reach_of_others() {
    let host = host().await;
    let scopes = [ClientScope::Inference, ClientScope::Agent];
    let ana = person(&host, "Ana", &scopes, true).await;
    let ben = person(&host, "Ben", &scopes, true).await;
    let workspace = tempdir().unwrap();
    let path = workspace.path().display().to_string();
    for user in [&ana, &ben] {
        let (status, body) = call_with(
            &host,
            "owner-key",
            "POST",
            "/api/v1/agent/workspace",
            json!({ "path": path, "user_id": user.id }),
            &[("x-brazier-local-control", "test-local-control")],
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    let (status, session) = call(
        &host,
        &ana.key,
        "POST",
        "/api/v1/agent/sessions",
        json!({ "workspace_path": path, "model": "gguf:test" }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let session = session["id"].as_str().unwrap().to_owned();
    let arguments = json!({ "command": "cat diary.txt" });
    let approval = host
        .state
        .db
        .create_approval(crate::agent_store::NewApproval {
            session_id: session.clone(),
            tool: "shell_run".to_owned(),
            arguments_hash: crate::agent_types::arguments_hash("shell_run", &arguments),
            arguments,
            environment: crate::agent_types::AgentEnvironment::Sandbox,
            risk: crate::agent_types::ToolRiskLevel::Execute,
            scope_key: "run:cat".to_owned(),
            allow_session_scope: true,
            elevation: crate::agent_types::AgentElevationRequest {
                reason: "Read the diary".to_owned(),
                proposed_command: Some("cat diary.txt".to_owned()),
                requested_filesystem_paths: Vec::new(),
                requested_network_access: false,
                requested_host_execution: false,
            },
            sandbox: crate::agent_store::unknown_sandbox(),
            summary: "Run `cat diary.txt`".to_owned(),
        })
        .await
        .unwrap();
    let note = workspace.path().join("artifact.txt");
    std::fs::write(&note, "plum").unwrap();
    let artifact = host
        .state
        .db
        .record_artifact(&session, "output", &note.display().to_string(), 4, None)
        .await
        .unwrap();
    let (_, own) = call(
        &host,
        &ben.key,
        "POST",
        "/api/v1/conversations",
        json!({ "title": "Ben's" }),
    )
    .await;
    let own = own["id"].as_str().unwrap().to_owned();

    let at = format!("/api/v1/agent/sessions/{session}");
    for key in [ben.key.as_str(), "owner-key"] {
        let (_, listed) = call(&host, key, "GET", "/api/v1/agent/sessions", Value::Null).await;
        assert_eq!(listed["data"], json!([]));
        for (method, uri, body) in [
            ("GET", at.clone(), Value::Null),
            ("PATCH", at.clone(), json!({ "title": "Mine now" })),
            ("DELETE", at.clone(), Value::Null),
            ("GET", format!("{at}/messages"), Value::Null),
            ("POST", format!("{at}/messages"), json!({ "messages": [] })),
            ("GET", format!("{at}/tool-executions"), Value::Null),
            ("GET", format!("{at}/approvals"), Value::Null),
            ("POST", format!("{at}/cancel"), Value::Null),
            ("GET", format!("{at}/prompt"), Value::Null),
            ("GET", format!("{at}/worktree"), Value::Null),
            (
                "GET",
                format!("/api/v1/agent/approvals/{}", approval.id),
                Value::Null,
            ),
            (
                "POST",
                format!("/api/v1/agent/approvals/{}", approval.id),
                json!({ "decision": "approve" }),
            ),
            ("GET", format!("/api/v1/agent/artifacts/{artifact}"), Value::Null),
            (
                "POST",
                "/api/v1/agent/exec".to_owned(),
                json!({ "session_id": session, "tool": "fs_read", "arguments": { "path": "artifact.txt" } }),
            ),
            (
                "POST",
                "/api/v1/agent/exec/stream".to_owned(),
                json!({ "session_id": session, "tool": "fs_read", "arguments": { "path": "artifact.txt" } }),
            ),
        ] {
            let (status, body) = call(&host, key, method, &uri, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
        }
    }
    // Ben cannot bind his conversation to her session to reach it that way.
    let (status, body) = call(
        &host,
        &ben.key,
        "PATCH",
        &format!("/api/v1/conversations/{own}"),
        json!({ "agent_session_id": session }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    // Hers are untouched and still hers.
    let (status, kept) = call(&host, &ana.key, "GET", &at, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{kept}");
    let (_, pending) = call(&host, &ana.key, "GET", &format!("{at}/approvals"), Value::Null).await;
    assert_eq!(pending["data"][0]["id"], approval.id);
    assert_eq!(pending["data"][0]["status"], "pending");
    let (status, _) = call(
        &host,
        &ana.key,
        "GET",
        &format!("/api/v1/agent/artifacts/{artifact}"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    if !cfg!(windows) {
        for id in [&ana.id, &ben.id] {
            let (status, _) = call(
                &host,
                "owner-key",
                "PATCH",
                &format!("/api/v1/auth/users/{id}"),
                json!({ "remote_computer_use": true }),
            )
            .await;
            assert_eq!(status, StatusCode::OK);
        }
        let (status, computer) = call(
            &host,
            &ana.key,
            "POST",
            "/api/v1/computer/sessions",
            json!({ "target": "desktop" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{computer}");
        let at = format!("/api/v1/computer/sessions/{}", computer["id"].as_str().unwrap());
        // Another device belonging to the same user sees both records from
        // the first device, even when ownership is reused during the listing.
        let second_device = pair(&host, "owner-key", &ana.id, &scopes).await;
        let (status, other) = call(
            &host,
            &ana.key,
            "POST",
            "/api/v1/computer/sessions",
            json!({ "target": "desktop" }),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{other}");
        let (status, listed) =
            call(&host, &second_device, "GET", "/api/v1/computer/sessions", Value::Null).await;
        assert_eq!(status, StatusCode::OK, "{listed}");
        let sessions = listed["sessions"].as_array().unwrap();
        assert_eq!(sessions.len(), 2);
        for expected in [&computer, &other] {
            assert!(sessions.iter().any(|row| row["id"] == expected["id"]));
        }
        for key in [ben.key.as_str(), "owner-key"] {
            let (_, listed) =
                call(&host, key, "GET", "/api/v1/computer/sessions", Value::Null).await;
            assert_eq!(listed["sessions"], json!([]));
            for (method, uri) in [
                ("GET", at.clone()),
                ("DELETE", at.clone()),
                ("POST", format!("{at}/stop")),
                ("GET", format!("{at}/steps")),
            ] {
                let (status, body) = call(&host, key, method, &uri, Value::Null).await;
                assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
            }
        }
        let (status, _) = call(&host, &ana.key, "GET", &at, Value::Null).await;
        assert_eq!(status, StatusCode::OK);
    }
}

#[tokio::test]
async fn removing_a_user_revokes_their_devices_and_deletes_their_data() {
    let host = host().await;
    let scopes = [ClientScope::Inference];
    let ana = person(&host, "Ana", &scopes, false).await;
    let ben = person(&host, "Ben", &scopes, false).await;
    let hers = ana_stores_her_things(&host, &ana).await;
    let (_, his) = call(
        &host,
        &ben.key,
        "POST",
        "/api/v1/conversations",
        json!({ "title": "Ben's" }),
    )
    .await;
    let files = [&hers.blob, &hers.generated_blob]
        .map(|sha256| blob_store::blob_path(&host.state.data_dir, sha256).unwrap());
    assert!(files.iter().all(|path| path.exists()));

    let (status, body) = call(
        &host,
        &ben.key,
        "DELETE",
        &format!("/api/v1/auth/users/{}", ana.id),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
    let (status, body) = call(
        &host,
        "owner-key",
        "DELETE",
        &format!("/api/v1/auth/users/{}", ana.id),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _) = call(&host, &ana.key, "GET", "/api/v1/conversations", Value::Null).await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);
    let db = &host.state.db;
    assert!(db.user(&ana.id).list_conversations(None).await.unwrap().is_empty());
    assert!(db.user(&ana.id).list_memories().await.unwrap().is_empty());
    assert!(generation_log::list(&host.state.data_dir, &ana.id).is_empty());
    assert!(files.iter().all(|path| !path.exists()), "her files are gone");
    for table in ["messages", "message_attachments", "attachments", "run_snapshots"] {
        let rows = db.count_rows_for_tests(table).await.unwrap();
        assert_eq!(rows, 0, "{table}");
    }
    // Ben is untouched.
    let (_, listed) = call(&host, &ben.key, "GET", "/api/v1/conversations", Value::Null).await;
    assert_eq!(listed["data"][0]["id"], his["id"]);
}

/// A second user's stream opens at once and says it is waiting, instead of
/// sitting silent behind the first user's job.
#[tokio::test]
async fn a_request_behind_another_users_says_it_is_waiting() {
    let host = host().await;
    let scopes = [ClientScope::Inference];
    let ana = person(&host, "Ana", &scopes, false).await;
    let ben = person(&host, "Ben", &scopes, false).await;
    let running = host.state.gpu_queue.try_enter(&ana.id).ok().expect("free host");

    let request: ChatCompletionRequest =
        serde_json::from_value(json!({ "model": "test", "stream": true, "messages": [] })).unwrap();
    let mut stream = queued_stream(&host.state, &ben.id, request).await.unwrap();
    match tokio::time::timeout(Duration::from_secs(2), stream.recv()).await {
        Ok(Some(Ok(StreamEvent::Load { phase, message }))) => {
            assert_eq!(phase, "queued");
            assert!(message.contains("another user"), "{message}");
        }
        other => panic!("expected a queued notice, got {:?}", other.map(|item| item.is_some())),
    }
    let (_, waiting) = call(&host, &ben.key, "GET", "/api/v1/queue", Value::Null).await;
    assert_eq!(
        waiting,
        json!({
            "running": 0, "queued": 1, "busy_with_other_user": true,
            "waiting_for_other_user": true, "users_ahead": 1
        })
    );
    let (_, busy) = call(&host, &ana.key, "GET", "/api/v1/queue", Value::Null).await;
    assert_eq!(busy["running"], 1);
    assert_eq!(busy["busy_with_other_user"], false);
    // Ben learns that someone is ahead, not who or what they asked for.
    let (_, generation) =
        call(&host, &ben.key, "GET", "/api/v1/generate/active?wait=30", Value::Null).await;
    assert_eq!(generation["active"], Value::Null);
    assert_eq!(generation["waiting_for_other_user"], true);

    // Stop reaches a generation of Ben's that is still waiting: it never
    // runs. It does not reach Ana's running turn.
    let queued = tokio::spawn({
        let (app, key) = (host.app.clone(), ben.key.clone());
        async move {
            let request = Request::builder()
                .method("POST")
                .uri("/api/v1/generate/image")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {key}"))
                .extension(ConnectInfo(SocketAddr::from(([127, 0, 0, 1], 42_003))))
                .body(Body::from(json!({ "prompt": "x", "model_id": "m" }).to_string()))
                .unwrap();
            app.oneshot(request).await.unwrap().status()
        }
    });
    tokio::time::timeout(Duration::from_secs(2), async {
        while host.state.gpu_queue.status(&ben.id).queued < 2 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the generation waits its turn");
    let (_, stopped) =
        call(&host, &ben.key, "POST", "/api/v1/generate/cancel", Value::Null).await;
    assert_eq!(stopped["cancelled"], true);
    // The status a stopped generation has when it was already running.
    assert_eq!(queued.await.unwrap(), StatusCode::CONFLICT);
    assert_eq!(host.state.gpu_queue.status(&ana.id).running, 1);

    // Leaving the line frees the place; the host goes idle once Ana is done.
    drop(stream);
    tokio::time::timeout(Duration::from_secs(2), async {
        while host.state.gpu_queue.status(&ben.id).queued > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("a closed stream leaves the queue");
    drop(running);
    assert_eq!(host.state.gpu_queue.active_user(), None);
}

#[tokio::test]
async fn a_paired_device_uses_computer_use_only_once_the_owner_allows_its_user() {
    let host = host().await;
    let scopes = [ClientScope::Inference, ClientScope::Agent];
    let ana = person(&host, "Ana", &scopes, true).await;
    let own_device = pair(&host, "owner-key", crate::users::ADMIN_USER_ID, &scopes).await;
    let sessions = "/api/v1/computer/sessions";

    // Off for every user's paired devices, the owner's included.
    for key in [&ana.key, &own_device] {
        let (status, body) = call(&host, key, "GET", sessions, Value::Null).await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
        assert_eq!(body["error"]["code"], "remote_computer_use_off");
    }
    // The host's own app is not a remote device.
    let (status, _) = call(&host, "owner-key", "GET", sessions, Value::Null).await;
    assert_eq!(status, StatusCode::OK);

    let user = format!("/api/v1/auth/users/{}", ana.id);
    let change = json!({ "remote_computer_use": true });
    let (status, _) = call(&host, &ana.key, "PATCH", &user, change.clone()).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, allowed) = call(&host, "owner-key", "PATCH", &user, change).await;
    assert_eq!(status, StatusCode::OK, "{allowed}");
    assert_eq!(allowed["remote_computer_use"], true);

    let (status, _) = call(&host, &ana.key, "GET", sessions, Value::Null).await;
    assert_eq!(status, StatusCode::OK);
    let (status, _) = call(&host, &own_device, "GET", sessions, Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}
