//! What the user can tell a run while it is working: new guidance, and answers
//! to questions the agent asks.

use super::*;
use tokio::sync::oneshot;

pub(super) const ASK_TOOL: &str = "ask_user";
const MAX_OPTIONS: usize = 6;

/// The part of a live run that requests can reach.
#[derive(Default)]
pub(super) struct Live {
    steering: SummaryMutex<Steering>,
    question: SummaryMutex<Option<Question>>,
}

#[derive(Default)]
struct Steering {
    pending: Vec<(String, Value)>,
    seen: std::collections::HashSet<String>,
    closed: bool,
}

struct Question {
    id: String,
    details: Value,
    answer: oneshot::Sender<String>,
}

impl Live {
    /// Hold a message for the next turn. `false` once the run has given its
    /// final answer, so the caller keeps the message for a new run.
    fn steer(&self, id: &str, payload: Value) -> bool {
        let mut steering = self.steering.lock().expect("steering lock");
        if steering.seen.contains(id) {
            return true;
        }
        if steering.closed {
            return false;
        }
        steering.seen.insert(id.to_owned());
        steering.pending.push((id.to_owned(), payload));
        true
    }

    pub(super) fn take_steering(&self) -> Vec<Value> {
        std::mem::take(&mut self.steering.lock().expect("steering lock").pending)
            .into_iter()
            .map(|(_, payload)| payload)
            .collect()
    }

    /// Take back a message the run has not read yet.
    fn retract(&self, id: &str) -> bool {
        let mut steering = self.steering.lock().expect("steering lock");
        let before = steering.pending.len();
        steering.pending.retain(|(waiting, _)| waiting != id);
        let removed = steering.pending.len() < before;
        if removed {
            steering.seen.remove(id);
        }
        removed
    }

    pub(super) fn has_steering(&self) -> bool {
        !self
            .steering
            .lock()
            .expect("steering lock")
            .pending
            .is_empty()
    }

    /// Stop accepting messages, unless one is still waiting to be read.
    pub(super) fn close(&self) -> bool {
        let mut steering = self.steering.lock().expect("steering lock");
        if steering.pending.is_empty() {
            steering.closed = true;
        }
        steering.closed
    }

    /// The question the run is waiting on, for a client that opens the session.
    pub(super) fn question(&self) -> Option<Value> {
        self.question
            .lock()
            .expect("question lock")
            .as_ref()
            .map(|question| question.details.clone())
    }

    fn answer(&self, id: &str, answer: String) -> bool {
        let mut slot = self.question.lock().expect("question lock");
        match slot.take_if(|question| question.id == id) {
            Some(question) => question.answer.send(answer).is_ok(),
            None => false,
        }
    }
}

impl AgentRuns {
    pub(in crate::api) async fn pending_question(&self, session_id: &str) -> Option<Value> {
        let active = self.active.lock().await;
        let run = active.get(session_id)?;
        let mut question = run.live.question()?;
        question["runId"] = json!(run.id);
        Some(question)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Steer {
    /// Chosen by the client, so a retry is not delivered twice. The committed
    /// message carries it as `steerId`.
    id: String,
    #[serde(default)]
    text: String,
    #[serde(default)]
    images: Vec<String>,
}

pub(super) async fn steer(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id)): Path<(String, String)>,
    Json(input): Json<Steer>,
) -> ApiResult<(StatusCode, Json<Value>)> {
    require_inference(&auth)?;
    let session = authorized_agent_session(&state, &auth, &session_id).await?;
    if is_subagent_session(session.runtime_metadata.as_ref()) {
        return Err(ApiError::conflict(
            "Guide a delegated session through its parent run.",
        ));
    }
    if input.id.is_empty() || input.id.len() > 128 {
        return Err(ApiError::bad_request("id must be 1–128 characters."));
    }
    validate_prompt(&input.text, &input.images)?;
    let mut payload = json!({ "role": "user", "text": input.text, "steerId": input.id });
    let mut goal = payload.clone();
    goal::annotate(&mut goal).map_err(ApiError::bad_request)?;
    if goal != payload {
        return Err(ApiError::bad_request(
            "Use /goal after the current run has finished.",
        ));
    }
    if turns::is_command(&input.text) {
        return Err(ApiError::bad_request(
            "Use /plan and /review after the current run has finished.",
        ));
    }
    if !input.images.is_empty() {
        payload["images"] = json!(input.images);
    }
    let active = state.agent_runs.active.lock().await;
    let accepted = active
        .get(&session_id)
        .filter(|run| run.id == run_id && !*run.cancel.borrow())
        .is_some_and(|run| run.live.steer(&input.id, payload));
    if !accepted {
        return Err(ApiError::conflict(
            "The run is no longer taking messages. Send this as a new message.",
        ));
    }
    Ok((StatusCode::ACCEPTED, Json(json!({ "id": input.id }))))
}

pub(super) async fn retract(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id, steer_id)): Path<(String, String, String)>,
) -> ApiResult<StatusCode> {
    authorized_agent_session(&state, &auth, &session_id).await?;
    let active = state.agent_runs.active.lock().await;
    let removed = active
        .get(&session_id)
        .filter(|run| run.id == run_id)
        .is_some_and(|run| run.live.retract(&steer_id));
    if !removed {
        return Err(ApiError::not_found("The run is not holding this message."));
    }
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Answer {
    answer: String,
}

pub(super) async fn answer(
    State(state): State<AppState>,
    Extension(auth): Extension<AuthContext>,
    Path((session_id, run_id, question_id)): Path<(String, String, String)>,
    Json(input): Json<Answer>,
) -> ApiResult<StatusCode> {
    authorized_agent_session(&state, &auth, &session_id).await?;
    let answer = input.answer.trim();
    if answer.is_empty() || answer.len() > 32 * 1024 {
        return Err(ApiError::bad_request("Supply an answer of up to 32 KiB."));
    }
    let active = state.agent_runs.active.lock().await;
    let accepted = active
        .get(&session_id)
        .filter(|run| run.id == run_id && !*run.cancel.borrow())
        .is_some_and(|run| run.live.answer(&question_id, answer.to_owned()));
    if !accepted {
        return Err(ApiError::not_found(
            "The run is not waiting on this question.",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

/// The question and its suggested answers, or what is wrong with the call.
fn parse(arguments: &Value) -> Result<(String, Vec<String>), &'static str> {
    let question = arguments["question"].as_str().unwrap_or_default().trim();
    if question.is_empty() {
        return Err("Nothing was asked: `question` is empty.");
    }
    let options: Vec<String> = arguments["options"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|option| !option.is_empty())
        .take(MAX_OPTIONS)
        .map(str::to_owned)
        .collect();
    Ok((question.to_owned(), options))
}

impl Runner<'_> {
    /// Put a question to the user and wait for the answer. Cancelling the run
    /// drops this wait.
    pub(super) async fn ask_user(
        &self,
        call: &Call,
        mut fields: Value,
    ) -> ApiResult<(String, bool)> {
        let (question, options) = match parse(&call.arguments) {
            Ok(parsed) => parsed,
            Err(problem) => return self.tool_failure(fields, problem.to_owned(), false).await,
        };
        let (sender, answer) = oneshot::channel();
        let details = json!({
            "toolCallId": call.id, "questionId": call.id,
            "question": question, "options": options,
        });
        *self.live.question.lock().expect("question lock") = Some(Question {
            id: call.id.clone(),
            details: details.clone(),
            answer: sender,
        });
        let started = Instant::now();
        self.emit_event("tool-started", fields.clone()).await?;
        self.emit_event("question-asked", details).await?;
        let Ok(answer) = answer.await else {
            return self
                .tool_failure(fields, "The question was withdrawn.".into(), false)
                .await;
        };
        self.emit_event(
            "question-answered",
            json!({"toolCallId": call.id, "questionId": call.id, "answer": answer}),
        )
        .await?;
        let output = format!("The user answered: {answer}");
        fields["output"] = json!(output);
        fields["durationMs"] = json!(started.elapsed().as_millis() as u64);
        self.emit_event("tool-completed", fields).await?;
        Ok((output, false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steering_is_kept_once_and_refused_after_the_final_answer() {
        let live = Live::default();
        assert!(live.steer("a", json!(1)));
        assert!(live.steer("a", json!(1)));
        assert!(!live.close(), "a waiting message keeps the run open");
        assert_eq!(live.take_steering(), [json!(1)]);
        assert!(live.steer("c", json!(3)));
        assert!(live.retract("c"));
        assert!(!live.retract("a"), "it was already read");
        assert!(live.close());
        assert!(!live.steer("b", json!(2)));
        assert!(live.steer("a", json!(1)), "a late retry was delivered");
        assert!(live.take_steering().is_empty());
    }
}
