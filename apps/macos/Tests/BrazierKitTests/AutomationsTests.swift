import Foundation
import XCTest
@testable import BrazierKit

final class AutomationsTests: XCTestCase {
    private func client() -> BrazierClient {
        BrazierClient(origin: URL(string: "http://127.0.0.1:7613")!, apiKey: "owner", certificateSha256: nil,
                      localControlKey: nil, protocolClasses: [MockDaemon.self])
    }

    func testAutomationsOverviewDecodesZotAgentsGoalsAndDreamHistory() async throws {
        let payload = """
        {
          "host_name": "Mac Studio",
          "host_instance_id": "inst-1",
          "daemon_version": "0.5.1-beta.2",
          "settings": {
            "enabled": true, "paused": false, "stopped_at": null,
            "persistent_agent_enabled": true, "dream_model": null,
            "timezone": "America/Denver", "utc_offset_minutes": -420,
            "window_start_hour": 9, "window_end_hour": 21,
            "idle_only": true, "require_ac_power": false,
            "min_free_memory_mb": 4096, "max_background_memory_mb": 8192,
            "max_cpu_load_percent": 80, "model_selection_policy": "auto_fit_fallback",
            "fallback_model": "qwen-3b",
            "max_concurrent_runs": 1, "max_run_seconds": 180,
            "max_daily_runs": 24, "max_daily_tokens": null,
            "onboarding_completed": true, "memory_revision": 3,
            "dream_source_cursor_ms": 1000, "dream_last_attempt_ms": 1000,
            "dream_last_success_ms": 1000,
            "notify_webhook_url": "https://ntfy.sh/my-brazier-zot"
          },
          "host_resources": {
            "total_memory_bytes": 68719476736,
            "available_memory_bytes": 25769803776,
            "on_ac_power": true,
            "battery_percent": 100,
            "cpu_load_ratio": 0.25,
            "logical_cpus": 16,
            "loaded_chat_model": "qwen-14b",
            "loaded_chat_model_bytes": 8589934592,
            "launch_blocked_reason": null
          },
          "memory_preference": {
            "enabled": true, "recall_count": 6, "recall_chars": 2400,
            "dreaming": "ask", "dream_interval_days": 7, "last_dream_at": null, "dream_prompt": null
          },
          "access": {
            "persistent_agent_allowed": true, "additional_agents_allowed": true,
            "max_additional_agents": 3, "primary_agent_exists": true,
            "active_additional_agents": 0, "available_additional_slots": 3,
            "over_quota": false, "reason": null
          },
          "admin_access": null,
          "agents": [{
            "id": "zot-1", "user_id": "admin", "name": "Zot", "is_primary": true,
            "role_description": "Primary agent", "instructions": "", "model": null,
            "status": "active", "use_shared_memory": true, "allowed_tools": [],
            "created_at": "2026-12-09 10:00:00", "updated_at": "2026-12-09 10:00:00"
          }],
          "goals": [{
            "id": "g-1", "agent_id": "zot-1", "user_id": "admin", "title": "Watch releases",
            "instructions": "Summarize new builds", "success_criteria": "", "status": "active",
            "cadence_minutes": 360, "next_review_at_ms": 2000, "last_review_at_ms": null,
            "progress_summary": "", "steering_note": null, "revision": 1,
            "created_at": "2026-12-09 10:00:00", "updated_at": "2026-12-09 10:00:00"
          }],
          "jobs": [],
          "pending_dream": {
            "id": "pd-1", "user_id": "admin", "created_at": "2026-12-09 10:00:00",
            "reason": "New chats ready", "source_count": 3
          },
          "dream_history": [{
            "id": "dr-1", "user_id": "admin", "status": "applied", "model": "qwen",
            "created_count": 1, "updated_count": 0, "deleted_count": 0,
            "changes": [{"action": "created", "memory_id": "m1", "before_text": null, "after_text": "Likes tea", "tags": []}],
            "memory_revision_before": 2, "memory_revision_after": 3, "source_cursor_ms": 1000,
            "created_at": "2026-12-09 10:00:00", "reverted_at": null
          }],
          "activity": [],
          "usage_today": {"runs_today": 2, "tokens_today": 1400, "active_runs": 0},
          "unread_counts": {"zot-1": 1},
          "default_dream_prompt": "Daemon default dreaming prompt."
        }
        """
        MockDaemon.reset([
            "GET /api/v1/automations/overview": .init(body: payload),
            "POST /api/v1/automations/goals/g-1/steer": .init(body: """
            {"id":"g-1","agent_id":"zot-1","user_id":"admin","title":"Watch releases","instructions":"","success_criteria":"","status":"active","cadence_minutes":360,"next_review_at_ms":2000,"last_review_at_ms":null,"progress_summary":"","steering_note":"Focus on Swift","revision":2,"created_at":"2026-12-09","updated_at":"2026-12-09"}
            """),
            "POST /api/v1/automations/stop": .init(body: """
            {"enabled":false,"paused":true,"stopped_at":"2026-12-09","persistent_agent_enabled":true,"dream_model":null,"timezone":"UTC","utc_offset_minutes":0,"window_start_hour":null,"window_end_hour":null,"idle_only":true,"require_ac_power":false,"max_concurrent_runs":1,"max_run_seconds":180,"max_daily_runs":24,"max_daily_tokens":null,"onboarding_completed":true,"memory_revision":3,"dream_source_cursor_ms":1000,"dream_last_attempt_ms":null,"dream_last_success_ms":null}
            """),
            "GET /api/v1/automations/agents/zot-1/messages": .init(body: """
            {"data":[{"id":"m1","agent_id":"zot-1","user_id":"admin","role":"assistant","kind":"proactive","content":"**Watch releases**\\n\\nNew beta shipped.","goal_id":"g-1","activity_id":"a-1","tool_events":[{"name":"add_task","summary":"Added task: Watch releases","task_id":"g-1","ok":true}],"model":"qwen","read_at_ms":null,"created_at_ms":3000,"created_at":"2026-12-10 09:00:00"}]}
            """)
        ])

        let overview = try await client().automationsOverview()
        XCTAssertEqual(overview.host_name, "Mac Studio")
        XCTAssertEqual(overview.agents.first?.name, "Zot")
        XCTAssertEqual(overview.goals.first?.title, "Watch releases")
        XCTAssertEqual(overview.pending_dream?.source_count, 3)
        XCTAssertEqual(overview.dream_history.first?.summaryText, "1 added, 0 updated, 0 removed")
        XCTAssertEqual(overview.settings.model_selection_policy, "auto_fit_fallback")
        XCTAssertEqual(overview.settings.fallback_model, "qwen-3b")
        XCTAssertEqual(overview.host_resources?.loaded_chat_model, "qwen-14b")
        XCTAssertEqual(overview.host_resources?.on_ac_power, true)
        XCTAssertEqual(overview.unread_counts?["zot-1"], 1)
        XCTAssertEqual(overview.default_dream_prompt, "Daemon default dreaming prompt.")
        XCTAssertEqual(overview.settings.notify_webhook_url, "https://ntfy.sh/my-brazier-zot")

        let msgs = try await client().zotMessages(agentID: "zot-1")
        XCTAssertEqual(msgs.count, 1)
        XCTAssertTrue(msgs[0].isProactive)
        XCTAssertEqual(msgs[0].tool_events.first?.name, "add_task")

        let steered = try await client().steerPersistentGoal("g-1", note: "Focus on Swift")
        XCTAssertEqual(steered.steering_note, "Focus on Swift")

        let stopped = try await client().stopAllAutomations()
        XCTAssertTrue(stopped.isStopped)
    }
}
