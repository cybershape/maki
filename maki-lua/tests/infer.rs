mod common;

use std::sync::Arc;
use std::sync::mpsc::{Sender, channel};
use std::thread;

use arc_swap::ArcSwap;
use common::{Parked, call_ctx, done_result, exec};
use maki_agent::agent::{HistorySnapshot, publish_live_history};
use maki_agent::tools::ToolRegistry;
use maki_agent::{CancelToken, ToolDoneEvent};
use maki_lua::PluginHost;
use maki_providers::provider::{BoxFuture, Provider, StreamOptions};
use maki_providers::{
    AgentError, ContentBlock, Effort, Message, Model, ModelInfo, ProviderEvent, RequestOptions,
    Role, StopReason, StreamResponse, ThinkingConfig, ThinkingSupport, TokenUsage,
};
use maki_storage::id::{MakiId, SessionRef};
use serde_json::{Value, json};
use test_case::test_case;
use tokio::sync::mpsc::UnboundedSender;

const INFER: &str = "infer";
const CODE_EXECUTION: &str = "code_execution";
const CALL_ID: &str = "toolu_infer";
const MODEL: &str = "responses/infer-test";
const HISTORY: &str = "private earlier turn in the main chat";
const TASK: &str = "Extract the winning team";
const CONTEXT: &str = "The Falcons beat the Hawks";
const ANSWER: &str = "Falcons";
const JSON_ANSWER: &str = r#"{"winner":"Falcons"}"#;
const WRONG_TYPE: &str = r#"{"winner":["Falcons"]}"#;
const MAX_OUTPUT_TOKENS: u32 = 512;
const USAGE: TokenUsage = TokenUsage {
    input: 120,
    output: 37,
    cache_creation: 0,
    cache_read: 0,
    cost: None,
};
const SUCCESS: &str = "success";
const ERROR: &str = "error";

struct Request {
    model: String,
    max_output_tokens: Option<u32>,
    prompt: String,
    tools: Value,
    thinking: ThinkingConfig,
}

struct Recorder {
    requests: Sender<Request>,
    reply: &'static str,
}

impl Provider for Recorder {
    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        events: &'a UnboundedSender<ProviderEvent>,
        opts: RequestOptions,
        session: Option<&'a SessionRef>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        self.stream_request(
            model,
            messages,
            system,
            tools,
            events,
            opts,
            session,
            StreamOptions::default(),
        )
    }

    fn stream_request<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        _: &'a UnboundedSender<ProviderEvent>,
        opts: RequestOptions,
        _: Option<&'a SessionRef>,
        options: StreamOptions<'a>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        Box::pin(async move {
            self.requests
                .send(Request {
                    model: model.spec(),
                    max_output_tokens: options.max_output_tokens,
                    prompt: format!("{system}\n{}", json!(messages)),
                    tools: tools.clone(),
                    thinking: opts.thinking,
                })
                .unwrap();
            Ok(StreamResponse {
                message: Message {
                    role: Role::Assistant,
                    content: vec![ContentBlock::Text {
                        text: self.reply.into(),
                    }],
                    ..Default::default()
                },
                usage: USAGE,
                stop_reason: Some(StopReason::EndTurn),
                ..Default::default()
            })
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        Box::pin(async { Ok(Vec::new()) })
    }
}

fn run(tool: &str, input: Value, reply: &'static str) -> (ToolDoneEvent, Vec<Request>) {
    let reg = Arc::new(ToolRegistry::new());
    let _host = PluginHost::with_all_builtins(Arc::clone(&reg)).unwrap();
    let session = MakiId::generate();
    let history = Arc::new(ArcSwap::from_pointee(HistorySnapshot::new(vec![
        Message::user(HISTORY.into()),
    ])));
    publish_live_history(session, &history);
    let (mut ctx, _events) = call_ctx(&reg, session, &CancelToken::none(), CALL_ID);
    let (requests, recorded) = channel();
    ctx.provider = Arc::new(Recorder { requests, reply });
    ctx.model = Arc::new(Model {
        thinking_override: Some(ThinkingSupport::Yes),
        ..Model::from_spec(MODEL).unwrap()
    });
    ctx.opts.thinking = ThinkingConfig::Effort(Effort::High);
    let done = exec(&reg, tool, input, &ctx);
    let requests: Vec<_> = recorded.try_iter().collect();
    assert_eq!(
        ctx.ledger.totals().usage.output,
        requests.len() as u64 * USAGE.output
    );
    for request in &requests {
        assert_eq!(request.model, MODEL);
        assert_eq!(request.tools, json!([]));
        assert!(request.prompt.contains(TASK));
        assert!(!request.prompt.contains(HISTORY));
    }
    (done, requests)
}

fn structured_input() -> Value {
    json!({
        "task": TASK,
        "context": CONTEXT,
        "output_schema": {
            "type": "object",
            "properties": { "winner": { "type": "string" } },
            "required": ["winner"],
            "additionalProperties": false,
        },
    })
}

#[test]
fn text_uses_explicit_context_and_lowers_thinking_one_level() {
    let input = json!({ "task": TASK, "context": CONTEXT, "max_output_tokens": MAX_OUTPUT_TOKENS });
    let (done, requests) = run(INFER, input, ANSWER);
    assert_eq!(done_result(&done).unwrap(), ANSWER);
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(request.max_output_tokens, Some(MAX_OUTPUT_TOKENS));
    assert_eq!(request.thinking, ThinkingConfig::Effort(Effort::Medium));
    assert!(request.prompt.contains(CONTEXT));
}

#[test]
fn model_override_is_ignored_and_thinking_is_capped() {
    let input = json!({"task": TASK, "model": "responses/other", "thinking": "max"});
    let (done, requests) = run(INFER, input, ANSWER);
    assert_eq!(done_result(&done).unwrap(), ANSWER);
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].thinking, ThinkingConfig::Effort(Effort::High));
}

#[test_case(json!({"task": "   "}) ; "blank_task")]
#[test_case(json!({"task": TASK, "timeout": 0}) ; "zero_timeout")]
#[test_case(json!({"task": TASK, "timeout": 181}) ; "excess_timeout")]
#[test_case(json!({"task": TASK, "max_output_tokens": 0}) ; "zero_output")]
#[test_case(json!({"task": TASK, "context": "a".repeat(200_000)}) ; "excess_input")]
fn invalid_input_stops_before_inference(input: Value) {
    let (done, requests) = run(INFER, input, ANSWER);
    assert!(done.is_error, "{}", done.output.as_text());
    assert!(requests.is_empty());
}

#[test]
fn structured_reply_is_json_text_and_honors_explicit_thinking() {
    let mut input = structured_input();
    input["thinking"] = json!("low");
    let (done, requests) = run(INFER, input, JSON_ANSWER);
    let text = done_result(&done).unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&text).unwrap(),
        json!({ "winner": ANSWER })
    );
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].thinking, ThinkingConfig::Effort(Effort::Low));
    assert!(requests[0].prompt.contains("winner"));
}

#[test]
fn invalid_schema_fails_before_calling_the_provider() {
    let mut input = structured_input();
    input["output_schema"]["properties"]["winner"]["type"] = json!("invalid-type");
    let (done, requests) = run(INFER, input, JSON_ANSWER);
    assert!(done.is_error, "{}", done.output.as_text());
    assert!(requests.is_empty());
}

#[test_case(ANSWER ; "malformed_json")]
#[test_case(WRONG_TYPE ; "schema_mismatch")]
fn invalid_structured_reply_is_a_tool_error(reply: &'static str) {
    let (done, requests) = run(INFER, structured_input(), reply);
    assert_eq!(requests.len(), 1);
    assert!(done.is_error, "{}", done.output.as_text());
}

#[test_case(JSON_ANSWER, SUCCESS ; "native_object")]
#[test_case(WRONG_TYPE, ERROR ; "schema_mismatch_rejects_the_call")]
fn script_records_status_without_saving_inference_text(reply: &'static str, status: &str) {
    let input = json!({
        "code": "const result = await infer(vars); console.log(typeof result, result.winner);",
        "vars": structured_input(),
    });
    let (done, requests) = run(CODE_EXECUTION, input, reply);
    assert_eq!(requests.len(), 1, "{}", done.output.as_text());
    assert_eq!(done.is_error, status == ERROR, "{}", done.output.as_text());
    if status == SUCCESS {
        assert_eq!(done.output.as_text().trim(), format!("object {ANSWER}"));
    }
    let state = done.output.state().expect("saved code_execution state");
    let call = &state["calls"][0];
    assert_eq!(call["tool"], INFER);
    assert_eq!(call["status"], status);
    let saved = state.to_string();
    for raw in [TASK, CONTEXT, ANSWER] {
        assert!(!saved.contains(raw), "{saved}");
    }
}

#[test]
fn cancelling_in_flight_requests_releases_the_slots() {
    const SLOTS: usize = 4;
    let reg = Arc::new(ToolRegistry::new());
    let _host = PluginHost::with_all_builtins(Arc::clone(&reg)).unwrap();
    let parked = Parked::new(ANSWER);
    let session = MakiId::generate();
    let (trigger, token) = CancelToken::new();
    thread::scope(|scope| {
        let mut calls = Vec::new();
        for i in 0..SLOTS {
            let (mut ctx, _events) = call_ctx(&reg, session, &token, &format!("{CALL_ID}_{i}"));
            ctx.provider = Arc::clone(&parked.provider);
            let reg = Arc::clone(&reg);
            calls.push(scope.spawn(move || exec(&reg, INFER, json!({"task": TASK}), &ctx)));
        }
        for _ in 0..SLOTS {
            parked.wait_started();
        }
        trigger.cancel();
        for call in calls {
            assert!(call.join().unwrap().is_error);
        }
    });
    let (mut ctx, _events) = call_ctx(&reg, session, &CancelToken::none(), CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);
    parked.release.send(()).unwrap();
    let done = exec(&reg, INFER, json!({"task": TASK}), &ctx);
    assert_eq!(done_result(&done).unwrap(), ANSWER);
}

#[test]
fn script_shares_a_call_budget_and_preserves_partial_results() {
    let input = json!({
        "code": "const rows = await gather(Array.from({length: 17}, () => infer(vars))); console.log(JSON.stringify(rows));",
        "vars": { "task": TASK, "max_output_tokens": MAX_OUTPUT_TOKENS },
    });
    let (done, requests) = run(CODE_EXECUTION, input, ANSWER);
    assert_eq!(requests.len(), 16, "{}", done.output.as_text());
    let rows: Vec<String> = serde_json::from_str(&done_result(&done).unwrap()).unwrap();
    assert_eq!(rows.len(), 17);
    assert_eq!(rows.iter().filter(|row| *row == ANSWER).count(), 16);
    assert!(rows.iter().any(|row| row.contains("budget exhausted")));
}

#[test]
fn script_keeps_json_looking_text_as_a_string_without_a_schema() {
    let input = json!({
        "code": "const result = await infer(vars); console.log(typeof result, result);",
        "vars": { "task": TASK },
    });
    let (done, _) = run(CODE_EXECUTION, input, JSON_ANSWER);
    assert_eq!(
        done_result(&done).unwrap().trim(),
        format!("string {JSON_ANSWER}")
    );
}
