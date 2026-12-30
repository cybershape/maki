use std::borrow::Cow;
use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;
use std::{mem, slice};

use futures::TryStreamExt;
use reqwest::Client;
use serde::de::Error as _;
use serde_json::{Error as JsonError, Map, Value, json};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::UnboundedSender;
use tokio::time::{Instant as TokioInstant, timeout_at};
use tracing::{debug, warn};

use crate::error::{
    REPETITION_TIMEOUT, RepetitionChannel, TOOL_CHECKPOINT, TOOL_GROWTH_WINDOW, TOOL_MIN_GROWTH,
    TOOL_RESPONSE_LIMIT,
};
use crate::model::{Model, ModelInfo};
use crate::model_registry;
use crate::provider::{BoxFuture, Provider};
use crate::providers::repetition::RepetitionWatch;
use crate::providers::{ResolvedAuth, SseBody, Timeouts, ok_sse, sse_error_status};
use crate::types::{EffortDialect, ThinkingFields};
use crate::{
    AgentError, ContentBlock, Message, ProviderEvent, RequestOptions, Role, StopReason,
    StreamResponse, ThinkingConfig, TokenUsage, dialect,
};

use maki_config::DEFAULT_STREAM_TIMEOUT_SECS;
use maki_config::providers::ProvidersConfig;
use maki_storage::frame::ReasoningFrame;
use maki_storage::id::{MakiId, SessionRef};
use maki_storage::sessions::Effort;

const RESPONSES_PATH: &str = "/responses";
const FAILED_RESPONSE_STATUS: u16 = 500;
const CONTENT_FILTER_REASON: &str = "content_filter";
const PREVIOUS_RESPONSE_ID: &str = "previous_response_id";
const PREVIOUS_RESPONSE_NOT_FOUND: &str = "previous_response_not_found";
const SERVICE_TIER_FAST: &str = "fast";
const GPT_6_2_FRAGMENT: &[u8] = b"gpt-6.2";
const CONFIGURATION_UPDATE: &str = "configuration_update";
const SSE_DONE_SENTINEL: &str = "[DONE]";
const UNKNOWN_SSE_ERROR: &str = "unknown error";
const UNKNOWN_TOOL_NAME: &str = "tool";
const RESPONSE_FAILED_MESSAGE: &str = "response generation failed";
const RESPONSE_CANCELLED_MESSAGE: &str = "response cancelled";

fn is_gpt_6_2(model_id: &str) -> bool {
    model_id
        .as_bytes()
        .windows(GPT_6_2_FRAGMENT.len())
        .any(|fragment| fragment.eq_ignore_ascii_case(GPT_6_2_FRAGMENT))
}

fn tool_parameters(tool: &Value) -> Value {
    match tool.get("input_schema") {
        Some(schema) if schema.is_object() => schema.clone(),
        _ => json!({"type": "object", "properties": {}, "additionalProperties": true}),
    }
}

pub fn build_body(
    model: &Model,
    messages: &[Message],
    system: &str,
    tools: &Value,
    replay_reasoning: bool,
) -> Value {
    let input = convert_input(
        messages,
        replay_reasoning,
        developer_prompt(model, system),
        None,
    );
    body_with_input(model, system, tools, input)
}

fn developer_prompt<'a>(model: &Model, system: &'a str) -> Option<&'a str> {
    (model.use_developer_message && !system.trim().is_empty()).then_some(system)
}

fn body_with_input(model: &Model, system: &str, tools: &Value, input: Vec<Value>) -> Value {
    let wire_tools = convert_tools(tools);

    let mut body = json!({
        "model": model.id,
        "stream": true,
        "store": false,
    });
    body["input"] = Value::Array(input);
    if !model.use_developer_message {
        body["instructions"] = json!(system);
    }
    if wire_tools.as_array().is_some_and(|a| !a.is_empty()) {
        body["tools"] = wire_tools;
    }
    body
}

pub fn plan_dialect(model_id: &str) -> &'static EffortDialect<'static> {
    if is_gpt_6_2(model_id) {
        return &dialect::GPT_6;
    }
    if !model_id.contains("-codex") {
        return if model_id.starts_with("gpt-6-") || model_id.starts_with("gpt-6.") {
            &dialect::GPT_6
        } else if model_id.starts_with("gpt-5.6-") {
            &dialect::GPT_5_6
        } else if model_id.starts_with("gpt-5.5") {
            &dialect::CODING_PLAN
        } else {
            &dialect::GPT_5_6
        };
    }
    if model_id.starts_with("gpt-5.1-codex") && !model_id.starts_with("gpt-5.1-codex-max") {
        &dialect::CODEX_5_1
    } else {
        &dialect::CODEX
    }
}

pub fn responses_dialect<'a>(
    model_id: &str,
    discovered: Option<&'a ModelInfo>,
) -> EffortDialect<'a> {
    let base = plan_dialect(model_id);
    if let Some(effort) = discovered.and_then(|d| d.effort.as_ref()) {
        effort.refine(base)
    } else {
        base.clone()
    }
}

pub fn apply_responses_reasoning(
    body: &mut Value,
    thinking: ThinkingConfig,
    model: &Model,
    dialect: &EffortDialect,
) {
    if let Some(effort) = thinking.effort_str(dialect, model) {
        body["reasoning"] = reasoning_config(effort);
    }
}

/// Opts a request into Fast mode (formerly priority processing). `fast` is
/// already gated by [`RequestOptions::clamped`], so a model without a fast tier
/// never reaches here with it set. Leaving the field off lets the project's own
/// default service tier apply.
pub fn apply_responses_fast(body: &mut Value, fast: bool) {
    if fast {
        body["service_tier"] = json!(SERVICE_TIER_FAST);
    }
}

fn reasoning_config(effort: &str) -> Value {
    let mut reasoning = json!({ "effort": effort });
    if effort != dialect::OFF {
        reasoning["summary"] = json!("auto");
    }
    reasoning
}

fn native_reasoning(body: &Map<String, Value>) -> Option<(Effort, &Value)> {
    let reasoning = body.get("reasoning")?;
    let fields = reasoning.as_object()?;
    if body.len() != 1 || fields.keys().any(|key| key != "effort" && key != "summary") {
        return None;
    }
    Some((fields.get("effort")?.as_str()?.parse().ok()?, reasoning))
}

fn declared_frame_reasoning(fields: &ThinkingFields, effort: Effort) -> Option<&Value> {
    let mut choices = fields
        .levels
        .values()
        .chain(&fields.adaptive)
        .chain(&fields.off)
        .filter_map(native_reasoning);
    let (_, first) = choices.next()?;
    let mut selected = (first["effort"] == effort.as_str()).then_some(first);
    for (level, reasoning) in choices {
        if reasoning.get("summary") != first.get("summary") {
            return None;
        }
        if level == effort {
            selected = Some(reasoning);
        }
    }
    selected
}

fn can_replay(body: &Value, model: &Model, store: bool) -> bool {
    body["model"].as_str() == Some(model.id.as_str())
        && body["store"] == store
        && body[PREVIOUS_RESPONSE_ID].is_null()
        && body["conversation"].is_null()
        && ["/mode", "/reasoning/mode"].into_iter().all(|path| {
            body.pointer(path)
                .is_none_or(|mode| mode.is_null() || mode == "standard")
        })
        && ["/multi_agent", "/reasoning/multi_agent"]
            .into_iter()
            .all(|path| {
                body.pointer(path)
                    .is_none_or(|mode| mode.is_null() || mode == false)
            })
}

fn convert_input(
    messages: &[Message],
    replay_reasoning: bool,
    developer_prompt: Option<&str>,
    frame: Option<MakiId>,
) -> Vec<Value> {
    let mut input = Vec::new();
    if let Some(text) = developer_prompt {
        input.push(json!({
            "type": "message",
            "role": "developer",
            "content": [{"type": "input_text", "text": text}]
        }));
    }

    for msg in messages {
        match msg.role {
            Role::User => {
                if let Some(effort) = frame.and_then(|frame| msg.reasoning_effort(frame)) {
                    input.push(json!({
                        "type": CONFIGURATION_UPDATE,
                        "reasoning": {"effort": effort.as_str()},
                    }));
                }
                for block in &msg.content {
                    match block {
                        ContentBlock::Text { text } => {
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": [{"type": "input_text", "text": text}]
                            }));
                        }
                        ContentBlock::Image { source } => {
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": [{"type": "input_image", "image_url": source.to_data_url()}]
                            }));
                        }
                        ContentBlock::Audio { source } => {
                            input.push(json!({
                                "type": "message",
                                "role": "user",
                                "content": [{"type": "input_audio", "audio_url": source.to_data_url()}]
                            }));
                        }
                        ContentBlock::ToolResult {
                            tool_use_id,
                            content,
                            ..
                        } => {
                            input.push(json!({
                                "type": "function_call_output",
                                "call_id": tool_use_id,
                                "output": crate::types::non_empty_tool_result(content),
                            }));
                        }
                        ContentBlock::ToolUse { .. }
                        | ContentBlock::Thinking { .. }
                        | ContentBlock::RedactedThinking { .. }
                        | ContentBlock::ReasoningEffort { .. }
                        | ContentBlock::Unknown(_) => {}
                    }
                }
            }
            Role::Assistant => {
                let mut reasoning = String::new();
                let mut reasoning_id = None;
                let mut text_parts = Vec::new();
                let mut tool_calls = Vec::new();

                for block in &msg.content {
                    match block {
                        ContentBlock::Thinking {
                            thinking,
                            reasoning_id: id,
                            ..
                        } => {
                            reasoning.push_str(thinking);
                            reasoning_id = reasoning_id.or_else(|| id.clone());
                        }
                        ContentBlock::Text { text } => text_parts.push(text.as_str()),
                        ContentBlock::ToolUse {
                            id, name, input, ..
                        } => {
                            tool_calls.push((id, name, input));
                        }
                        ContentBlock::ToolResult { .. }
                        | ContentBlock::Image { .. }
                        | ContentBlock::Audio { .. }
                        | ContentBlock::RedactedThinking { .. }
                        | ContentBlock::ReasoningEffort { .. }
                        | ContentBlock::Unknown(_) => {}
                    }
                }

                if replay_reasoning && !reasoning.is_empty() {
                    let mut item = json!({
                        "type": "reasoning",
                        "summary": [],
                        "content": [{"type": "reasoning_text", "text": reasoning}]
                    });
                    if let Some(id) = reasoning_id {
                        item["id"] = json!(id);
                    }
                    input.push(item);
                }

                if !text_parts.is_empty() {
                    let joined = text_parts.join("");
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "content": [{"type": "output_text", "text": joined}]
                    }));
                }

                for (id, name, args) in tool_calls {
                    input.push(json!({
                        "type": "function_call",
                        "call_id": id,
                        "name": name,
                        "arguments": args.to_string(),
                    }));
                }
            }
        }
    }

    input
}

/// Appends example inputs to a description for protocols without native tool examples.
pub fn append_tool_examples(description: &mut String, examples: &[Value]) {
    let mut section = String::new();
    for (index, example) in examples.iter().enumerate() {
        let Some(object) = example.as_object() else {
            continue;
        };
        if examples[..index].contains(example) {
            continue;
        }
        if object.len() == 1
            && let Some(code) = example["code"].as_str()
        {
            if code.trim().is_empty() {
                continue;
            }
            section.push_str("\n```\n");
            section.push_str(code);
        } else {
            section.push_str("\n```json\n");
            section.push_str(&example.to_string());
        }
        section.push_str("\n```");
    }
    if !section.is_empty() {
        let block = format!("Examples:{section}");
        if !description.ends_with(&block) {
            if !description.is_empty() {
                description.push_str("\n\n");
            }
            description.push_str(&block);
        }
    }
}

/// The description sent on the Responses wire. Owned only when examples extend it.
pub fn responses_tool_description(tool: &Value) -> Option<Cow<'_, str>> {
    let description = tool.get("description")?.as_str()?;
    if let Some(examples) = tool["input_examples"].as_array().filter(|e| !e.is_empty()) {
        let mut rendered = description.to_owned();
        append_tool_examples(&mut rendered, examples);
        if rendered != description {
            return Some(Cow::Owned(rendered));
        }
    }
    Some(Cow::Borrowed(description))
}

pub(crate) fn convert_tools(anthropic_tools: &Value) -> Value {
    let Some(tools) = anthropic_tools.as_array() else {
        return json!([]);
    };

    Value::Array(
        tools
            .iter()
            .filter_map(|t| {
                Some(json!({
                    "type": "function",
                    "name": t.get("name")?,
                    "description": responses_tool_description(t)?,
                    "parameters": tool_parameters(t),
                    "strict": false,
                }))
            })
            .collect(),
    )
}

static SUMMARY_REJECTED: Mutex<BTreeSet<String>> = Mutex::new(BTreeSet::new());

fn summary_rejected(base: &str) -> bool {
    SUMMARY_REJECTED.lock().unwrap().contains(base)
}

fn reject_summary(base: &str) {
    SUMMARY_REJECTED.lock().unwrap().insert(base.to_owned());
}

fn has_summary(body: &Value) -> bool {
    body.get("reasoning")
        .and_then(|reasoning| reasoning.get("summary"))
        .is_some()
}

fn strip_summary(body: &mut Value) {
    if let Some(reasoning) = body.get_mut("reasoning").and_then(Value::as_object_mut) {
        reasoning.remove("summary");
    }
}

#[derive(Default)]
pub struct ResponseChain {
    previous: Option<Box<PreviousResponse>>,
    prior: Option<Box<PreviousResponse>>,
    pinned: bool,
}

impl ResponseChain {
    /// Keep the response replaced by the current turn so a scope opened in it
    /// can resume from that prefix after `scope_close` folds the scope away.
    pub fn pin_prior(&mut self) {
        if self.prior.is_some() {
            self.pinned = true;
        }
    }

    /// Release the pinned pre-scope checkpoint once no scope needs it.
    pub fn unpin(&mut self) {
        if self.pinned {
            self.pinned = false;
            self.prior = None;
        }
    }

    fn clear(&mut self) {
        self.previous = None;
        self.prior = None;
        self.pinned = false;
    }

    fn candidates(&self) -> [Option<&PreviousResponse>; 2] {
        [self.previous.as_deref(), self.prior.as_deref()]
    }

    fn finish(&mut self, next: Option<Box<PreviousResponse>>) {
        if next.is_some() {
            if !self.pinned {
                self.prior = self.previous.take();
            }
            self.previous = next;
        } else {
            self.clear();
        }
    }
}

struct PreviousResponse {
    id: String,
    prefix: InputPrefix,
}

struct NativeInput<'a> {
    messages: &'a [Message],
    replay_reasoning: bool,
    developer_prompt: Option<&'a str>,
    frame: Option<MakiId>,
}

impl NativeInput<'_> {
    fn full(&self) -> Vec<Value> {
        convert_input(
            self.messages,
            self.replay_reasoning,
            self.developer_prompt,
            self.frame,
        )
    }
}

struct SharedInput {
    context: [u8; 32],
    messages: Vec<(Role, Weak<Vec<ContentBlock>>)>,
}

impl SharedInput {
    fn new(input: &NativeInput<'_>, mut header: Sha256) -> Result<Self, JsonError> {
        header.update(serde_json::to_vec(&(
            input.developer_prompt,
            input.frame,
            input.replay_reasoning,
        ))?);
        let mut messages = Vec::with_capacity(input.messages.len() + 1);
        messages.extend(
            input
                .messages
                .iter()
                .map(|msg| (msg.role.clone(), msg.content.downgrade())),
        );
        Ok(Self {
            context: header.finalize().into(),
            messages,
        })
    }

    fn extends(&self, previous: &Self) -> bool {
        self.context == previous.context
            && self.messages.len() > previous.messages.len()
            && self.messages.iter().zip(&previous.messages).all(
                |((role, content), (old_role, old_content))| {
                    role == old_role && content.ptr_eq(old_content)
                },
            )
    }
}

enum Replay<'a> {
    Native(NativeInput<'a>),
    Saved(Vec<Value>),
}

#[derive(Default)]
struct InputPrefix {
    hash: Sha256,
    items: usize,
    shared: Option<SharedInput>,
}

impl InputPrefix {
    fn extend(&mut self, items: &[Value]) -> Result<(), JsonError> {
        Self::hash_items(&mut self.hash, items)?;
        self.items += items.len();
        Ok(())
    }

    fn prepare<'a>(
        body: &mut Value,
        base: &str,
        candidates: [Option<&PreviousResponse>; 2],
        native: Option<NativeInput<'a>>,
    ) -> Result<(Self, Option<Replay<'a>>), JsonError> {
        let mut prefix = Self::default();
        prefix.hash.update(serde_json::to_vec(&(
            base,
            &body["model"],
            &body["instructions"],
            &body["tools"],
        ))?);
        if let Some(native) = native {
            let shared = SharedInput::new(&native, prefix.hash.clone())?;
            for previous in candidates.into_iter().flatten() {
                if let Some(old) = &previous.prefix.shared
                    && shared.extends(old)
                {
                    let delta = convert_input(
                        &native.messages[old.messages.len()..],
                        native.replay_reasoning,
                        None,
                        native.frame,
                    );
                    if !delta.is_empty() {
                        prefix.hash = previous.prefix.hash.clone();
                        prefix.items = previous.prefix.items;
                        prefix.shared = Some(shared);
                        prefix.extend(&delta)?;
                        body["input"] = Value::Array(delta);
                        body[PREVIOUS_RESPONSE_ID] = json!(previous.id);
                        return Ok((prefix, Some(Replay::Native(native))));
                    }
                }
            }
            prefix.shared = Some(shared);
            body["input"] = Value::Array(native.full());
        }
        let mut saved = None;
        if let Some(input) = body["input"].as_array_mut() {
            let mut matched = None;
            for previous in candidates.into_iter().flatten() {
                if previous.prefix.items >= input.len() {
                    continue;
                }
                let items = previous.prefix.items;
                let mut check = prefix.hash.clone();
                Self::hash_items(&mut check, &input[..items])?;
                if check.clone().finalize() == previous.prefix.hash.clone().finalize() {
                    matched = Some((previous.id.as_str(), items, check));
                    break;
                }
            }
            if let Some((id, items, check)) = matched {
                prefix.hash = check;
                prefix.items = items;
                prefix.extend(&input[items..])?;
                let delta = input.split_off(items);
                saved = Some(Replay::Saved(mem::replace(input, delta)));
                body[PREVIOUS_RESPONSE_ID] = json!(id);
            } else {
                prefix.extend(input)?;
            }
        }
        Ok((prefix, saved))
    }

    fn hash_items(hash: &mut Sha256, items: &[Value]) -> Result<(), JsonError> {
        let mut buf = Vec::new();
        for item in items {
            buf.clear();
            serde_json::to_writer(&mut buf, item)?;
            hash.update((buf.len() as u64).to_le_bytes());
            hash.update(&buf);
        }
        Ok(())
    }

    fn finish(
        mut self,
        id: String,
        message: &Message,
        replay_reasoning: bool,
    ) -> Result<PreviousResponse, JsonError> {
        let output = convert_input(slice::from_ref(message), replay_reasoning, None, None);
        self.extend(&output)?;
        if let Some(shared) = &mut self.shared {
            shared
                .messages
                .push((message.role.clone(), message.content.downgrade()));
        }
        Ok(PreviousResponse { id, prefix: self })
    }
}

async fn post_responses(
    client: &Client,
    model: &Model,
    body: &Value,
    event_tx: &UnboundedSender<ProviderEvent>,
    auth: &ResolvedAuth,
    base: &str,
    timeouts: Timeouts,
) -> Result<(StreamResponse, Option<String>), AgentError> {
    let json_body = serde_json::to_vec(body)?;

    let request = auth.finish(
        client
            .post(format!("{base}{RESPONSES_PATH}"))
            .header("content-type", "application/json")
            .body(json_body),
    )?;

    debug!(
        model = %model.id,
        provider = "OpenAI Coding Plan",
        "sending Responses API request"
    );

    ok_sse(
        client,
        request,
        timeouts.stream,
        timeouts.low_speed,
        |body| async move { Ok(parse_response(body, event_tx, timeouts.stream).await) },
    )
    .await
    .map_err(|e| classify_http_error(e).without_output_cap())?
    .map_err(AgentError::without_output_cap)
}

pub struct ResponsesProvider {
    pub slug: String,
    pub base_url: Option<String>,
    pub system_prefix: Option<String>,
    auth: Arc<Mutex<ResolvedAuth>>,
    timeouts: Timeouts,
    client: Client,
    body_hook: Option<Arc<dyn super::codec::BodyHook>>,
    session_id: super::codec::SessionCarrier,
    pub replay_reasoning: bool,
}

fn parse_model_list(text: &str) -> Result<Vec<ModelInfo>, JsonError> {
    let value: Value = serde_json::from_str(text)?;
    let rows = value["data"]
        .as_array()
        .or_else(|| value["models"].as_array())
        .ok_or_else(|| JsonError::custom("expected a data or models array from /models"))?;
    let mut models: Vec<_> = rows.iter().filter_map(parse_model_info).collect();
    if models.is_empty() && !rows.is_empty() {
        return Err(JsonError::custom("no valid model IDs in /models"));
    }
    models.sort_by(|a, b| a.id.cmp(&b.id));
    Ok(models)
}

fn parse_model_info(m: &Value) -> Option<ModelInfo> {
    let id = m["id"]
        .as_str()
        .or_else(|| m["slug"].as_str())
        .filter(|id| !id.trim().is_empty())?;
    let context_window = m["context_window"]
        .as_u64()
        .or_else(|| m["context_length"].as_u64())
        .or_else(|| m["max_model_len"].as_u64())
        .or_else(|| m["max_input_tokens"].as_u64())
        .and_then(|v| u32::try_from(v).ok());
    let max_output_tokens = m["max_output_tokens"]
        .as_u64()
        .or_else(|| m["max_tokens"].as_u64())
        .and_then(|v| u32::try_from(v).ok());

    let inputs = m
        .get("modalities")
        .and_then(|mod_val| mod_val.get("input"))
        .or_else(|| m.get("input_modalities"))
        .and_then(Value::as_array);
    let supports = |kind: &str| inputs.map(|types| types.iter().any(|value| value == kind));

    let reasoning_flag = m.get("reasoning").and_then(Value::as_bool);

    let mut efforts = Vec::new();
    let mut has_none = false;
    let levels_array = m
        .get("supported_reasoning_levels")
        .and_then(Value::as_array)
        .or_else(|| m.get("reasoning_levels").and_then(Value::as_array));

    if let Some(levels) = levels_array {
        for lvl in levels {
            let effort_str = lvl.as_str().or_else(|| lvl["effort"].as_str());
            if let Some(s) = effort_str {
                if s == dialect::OFF {
                    has_none = true;
                } else if let Ok(e) = s.parse::<crate::Effort>() {
                    efforts.push(e);
                }
            }
        }
        efforts.sort_unstable();
        efforts.dedup();
    }

    let (effort, supports_thinking) = if reasoning_flag == Some(false) {
        (None, Some(false))
    } else if !efforts.is_empty() || has_none {
        (
            Some(crate::model::ModelEffort {
                supported: efforts.clone(),
                send_off: Some(has_none),
            }),
            Some(!efforts.is_empty()),
        )
    } else if reasoning_flag == Some(true) {
        (None, Some(true))
    } else {
        (None, None)
    };

    let name = m
        .get("name")
        .or_else(|| m.get("display_name"))
        .and_then(Value::as_str)
        .map(str::to_string);

    let mut extra = m.clone();
    extra.as_object_mut()?.remove("pricing");
    Some(ModelInfo {
        id: id.to_string(),
        name,
        context_window,
        max_output_tokens,
        supports_thinking,
        supports_vision: supports("image"),
        supports_audio: supports("audio"),
        provider_info: None,
        extra: Some(extra),
        effort,
        supports_fast: ModelInfo::fast_tier_declared(m).then_some(true),
    })
}

impl ResponsesProvider {
    pub fn new(
        slug: String,
        base_url: Option<String>,
        auth: Arc<Mutex<ResolvedAuth>>,
        timeouts: Timeouts,
    ) -> Self {
        Self {
            slug,
            base_url,
            system_prefix: None,
            auth,
            timeouts,
            client: super::http_client(timeouts),
            body_hook: None,
            session_id: super::codec::SessionCarrier::default(),
            replay_reasoning: false,
        }
    }

    pub fn with_replay_reasoning(mut self, replay_reasoning: bool) -> Self {
        self.replay_reasoning = replay_reasoning;
        self
    }

    pub fn with_session_id(mut self, session_id: super::codec::SessionCarrier) -> Self {
        self.session_id = session_id;
        self
    }

    pub fn with_body_hook(mut self, hook: Option<Arc<dyn super::codec::BodyHook>>) -> Self {
        self.body_hook = hook;
        self
    }

    pub fn with_system_prefix(mut self, prefix: Option<String>) -> Self {
        self.system_prefix = prefix;
        self
    }

    fn apply_request_reasoning(
        body: &mut Value,
        model: &Model,
        thinking: ThinkingConfig,
        discovered: Option<&ModelInfo>,
    ) {
        if let Some((fields, fallback)) = model.effective_thinking_fields() {
            thinking.apply_fields(body, model, fields, fallback);
        } else {
            let dialect = responses_dialect(&model.id, discovered);
            apply_responses_reasoning(body, thinking, model, &dialect);
        }
    }

    fn frame_reasoning(model: &Model, effort: Effort) -> Option<Value> {
        if let Some((fields, _)) = model.effective_thinking_fields() {
            return declared_frame_reasoning(fields, effort).cloned();
        }
        Some(reasoning_config(effort.as_str()))
    }

    fn resolve_url(&self, auth: &ResolvedAuth) -> Option<String> {
        if let Some(b) = &auth.base_url {
            return Some(b.clone());
        }
        if let Some(env) = maki_config::providers::base_url_override(&self.slug) {
            return Some(env);
        }
        let config = ProvidersConfig::load();
        if let Some(def) = config.get(&self.slug)
            && let Some(b) = &def.base_url
        {
            return Some(b.clone());
        }
        self.base_url.clone()
    }

    async fn send_turn(
        &self,
        model: &Model,
        mut body: Value,
        event_tx: &UnboundedSender<ProviderEvent>,
        auth: &ResolvedAuth,
        mut chain: Option<&mut ResponseChain>,
        native: Option<NativeInput<'_>>,
    ) -> Result<StreamResponse, AgentError> {
        let base = auth.base_url.as_deref().ok_or_else(|| AgentError::Config {
            message: "Responses API requires a base_url in auth".into(),
        })?;
        let (prefix, mut saved) = if let Some(chain) = chain.as_ref() {
            let (prefix, saved) =
                InputPrefix::prepare(&mut body, base, chain.candidates(), native)?;
            (Some(prefix), saved)
        } else {
            if let Some(native) = native {
                body["input"] = Value::Array(native.full());
            }
            (None, None)
        };
        if summary_rejected(base) && has_summary(&body) {
            strip_summary(&mut body);
        }
        let (response, id) = loop {
            let result = post_responses(
                &self.client,
                model,
                &body,
                event_tx,
                auth,
                base,
                self.timeouts,
            )
            .await;
            match result {
                Err(err @ AgentError::PreviousResponseNotFound { output_started }) => {
                    let Some(replay) = saved.take() else {
                        return Err(err);
                    };
                    if let Some(chain) = chain.as_deref_mut() {
                        chain.clear();
                    }
                    if output_started {
                        return Err(err);
                    }
                    let Some(fields) = body.as_object_mut() else {
                        return Err(err);
                    };
                    fields.remove(PREVIOUS_RESPONSE_ID);
                    let Some(Value::Array(input)) = fields.get_mut("input") else {
                        return Err(err);
                    };
                    *input = match replay {
                        Replay::Native(native) => native.full(),
                        Replay::Saved(mut full) => {
                            full.append(input);
                            full
                        }
                    };
                    debug!(model = %model.id, "previous response not found, retrying with full input");
                }
                Err(err) if has_summary(&body) && err.is_unsupported_reasoning_summary() => {
                    reject_summary(base);
                    strip_summary(&mut body);
                }
                other => break other?,
            }
        };
        if let (Some(chain), Some(prefix)) = (chain, prefix) {
            let next = id
                .map(|id| prefix.finish(id, &response.message, self.replay_reasoning))
                .transpose()?
                .map(Box::new);
            chain.finish(next);
        }
        Ok(response)
    }

    async fn do_list_models(&self, auth: &ResolvedAuth) -> Result<Vec<ModelInfo>, AgentError> {
        let base = self.resolve_url(auth).ok_or_else(|| AgentError::Config {
            message: format!("{} requires a base_url to list models", self.slug),
        })?;
        let request = auth.finish(
            self.client
                .get(format!("{base}/models"))
                .header("user-agent", super::user_agent()),
        )?;
        let text = super::ok_text(&self.client, request).await?;
        Ok(parse_model_list(&text)?)
    }
}

impl Provider for ResponsesProvider {
    fn stream_message<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a UnboundedSender<ProviderEvent>,
        opts: RequestOptions,
        session_id: Option<&'a SessionRef>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        self.stream_message_with_reasoning_frame(
            model, messages, system, tools, event_tx, opts, session_id, None,
        )
    }

    fn configuration_effort(&self, model: &Model, opts: RequestOptions) -> Option<Effort> {
        if !is_gpt_6_2(&model.id) {
            return None;
        }
        let mut body = json!({});
        let discovered = model_registry::discovered(&self.slug, &model.id);
        Self::apply_request_reasoning(
            &mut body,
            model,
            opts.clamped(model).thinking,
            discovered.as_ref(),
        );
        let (effort, _) = native_reasoning(body.as_object()?)?;
        if let Some((fields, _)) = model.effective_thinking_fields() {
            declared_frame_reasoning(fields, effort)?;
        }
        Some(effort)
    }

    fn stream_message_with_reasoning_frame<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a UnboundedSender<ProviderEvent>,
        opts: RequestOptions,
        session_id: Option<&'a SessionRef>,
        reasoning_frame: Option<&'a ReasoningFrame>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        self.stream_turn(
            model,
            messages,
            system,
            tools,
            event_tx,
            opts,
            session_id,
            reasoning_frame,
            None,
        )
    }

    fn stream_turn<'a>(
        &'a self,
        model: &'a Model,
        messages: &'a [Message],
        system: &'a str,
        tools: &'a Value,
        event_tx: &'a UnboundedSender<ProviderEvent>,
        opts: RequestOptions,
        session_id: Option<&'a SessionRef>,
        reasoning_frame: Option<&'a ReasoningFrame>,
        chain: Option<&'a mut ResponseChain>,
    ) -> BoxFuture<'a, Result<StreamResponse, AgentError>> {
        let frame_reasoning = reasoning_frame
            .filter(|frame| is_gpt_6_2(&model.id) && frame.model == model.spec())
            .filter(|_| {
                session_id.is_none()
                    || !matches!(
                        self.session_id.body_field.as_deref(),
                        Some(
                            "model"
                                | "input"
                                | "reasoning"
                                | "store"
                                | PREVIOUS_RESPONSE_ID
                                | "conversation"
                                | "mode"
                                | "multi_agent"
                        )
                    )
            })
            .and_then(|frame| Some((frame, Self::frame_reasoning(model, frame.effort)?)));
        let mut auth = self.auth.lock().unwrap().clone();
        if auth.base_url.is_none() {
            auth.base_url = self.resolve_url(&auth);
        }
        Box::pin(async move {
            let effective_system = match &self.system_prefix {
                Some(prefix) => Cow::Owned(format!("{prefix}\n\n{system}")),
                None => Cow::Borrowed(system),
            };
            let store = auth.use_previous_response_id && chain.is_some();
            let source = NativeInput {
                messages,
                replay_reasoning: self.replay_reasoning,
                developer_prompt: developer_prompt(model, &effective_system),
                frame: frame_reasoning
                    .as_ref()
                    .filter(|_| self.body_hook.is_none())
                    .map(|(frame, _)| frame.id),
            };
            let defer = store && self.body_hook.is_none();
            let input = if defer { Vec::new() } else { source.full() };
            let mut body = body_with_input(model, &effective_system, tools, input);
            if store {
                body["store"] = Value::Bool(true);
            }
            let mut compatible = true;
            let discovered = model_registry::discovered(&self.slug, &model.id);
            if self.body_hook.is_some() || frame_reasoning.is_none() {
                Self::apply_request_reasoning(&mut body, model, opts.thinking, discovered.as_ref());
            }
            apply_responses_fast(&mut body, opts.fast);
            if let Some(parallel) = auth.parallel_tool_calls {
                body["parallel_tool_calls"] = json!(parallel);
            }
            if let Some(session) = session_id {
                let _ = self.session_id.apply(session, &mut body, &mut auth);
            }
            if let Some(hook) = &self.body_hook {
                let original = (frame_reasoning.is_some() || store)
                    .then(|| (body["input"].clone(), body.get("reasoning").cloned()));
                let ctx = super::codec::RequestCtx {
                    model,
                    opts: &opts,
                    session: session_id,
                    discovered,
                };
                body = hook.call(body, &ctx).await?;
                if let Some((input, reasoning)) = original {
                    compatible =
                        body["input"] == input && body.get("reasoning") == reasoning.as_ref();
                }
                if let Some((frame, baseline)) = frame_reasoning {
                    if compatible && can_replay(&body, model, store) {
                        body["reasoning"] = baseline;
                        body["input"] = Value::Array(convert_input(
                            messages,
                            self.replay_reasoning,
                            developer_prompt(model, &effective_system),
                            Some(frame.id),
                        ));
                    } else {
                        warn!(provider = %self.slug, model = %model.id, "body hook changed the Responses replay fields; sending its request without frame updates");
                    }
                }
            } else if let Some((_, baseline)) = frame_reasoning {
                body["reasoning"] = baseline;
            }
            let chain = chain.and_then(|chain| {
                if store && compatible && body["input"].is_array() && can_replay(&body, model, true)
                {
                    Some(chain)
                } else {
                    chain.clear();
                    None
                }
            });
            let native = (defer && body["input"].is_array()).then_some(source);
            self.send_turn(model, body, event_tx, &auth, chain, native)
                .await
        })
    }

    fn list_models(&self) -> BoxFuture<'_, Result<Vec<ModelInfo>, AgentError>> {
        let auth = self.auth.lock().unwrap().clone();
        Box::pin(async move { self.do_list_models(&auth).await })
    }

    fn prompt_cache_ttl(&self) -> Option<Duration> {
        Some(Duration::from_secs(5 * 60))
    }
}

#[derive(Default)]
struct ToolAccumulator {
    output_index: u64,
    call_id: String,
    name: String,
    arguments: String,
    arguments_done: bool,
    announced: bool,
    pending_deltas: Vec<String>,
    checkpoint: Option<TokioInstant>,
    growth_chars: usize,
    repetition: RepetitionWatch,
}

impl ToolAccumulator {
    fn announce(
        &mut self,
        name: &str,
        now: TokioInstant,
        response_deadline: &mut Option<TokioInstant>,
        event_tx: &UnboundedSender<ProviderEvent>,
    ) -> Result<(), AgentError> {
        if self.name.is_empty() && !name.is_empty() {
            self.name = name.to_owned();
            response_deadline.get_or_insert(now + TOOL_RESPONSE_LIMIT);
            if !self.arguments_done {
                self.checkpoint = Some(now + TOOL_CHECKPOINT);
            }
        }
        if !self.announced && !self.name.is_empty() && !self.call_id.is_empty() {
            event_tx.send(ProviderEvent::ToolUseStart {
                id: self.call_id.clone(),
                name: self.name.clone(),
            })?;
            self.announced = true;
            for text in self.pending_deltas.drain(..) {
                event_tx.send(ProviderEvent::ToolArgsDelta {
                    id: self.call_id.clone(),
                    text,
                })?;
            }
        }
        Ok(())
    }

    fn append(&mut self, delta: &str, now: TokioInstant) -> bool {
        if self.arguments_done || delta.is_empty() {
            return false;
        }
        if self
            .checkpoint
            .is_some_and(|end| now >= end - TOOL_GROWTH_WINDOW)
        {
            self.growth_chars += delta.chars().count();
        }
        self.arguments.push_str(delta);
        true
    }

    fn finish(&mut self, snapshot: Option<Cow<'_, str>>) -> bool {
        let mut progress = !self.arguments_done;
        if let Some(snapshot) = snapshot
            && !snapshot.is_empty()
            && self.arguments != snapshot
        {
            self.arguments = snapshot.into_owned();
            progress = true;
        }
        self.arguments_done = true;
        self.checkpoint = None;
        progress
    }
}

fn argument_text(value: &Value) -> Option<Cow<'_, str>> {
    match value {
        Value::String(s) => Some(Cow::Borrowed(s)),
        Value::Object(_) => Some(Cow::Owned(value.to_string())),
        _ => None,
    }
}

enum ReceiveDeadline {
    Response,
    Arguments(usize),
    Idle,
}

fn next_receive_deadline(
    tools: &[ToolAccumulator],
    response: Option<TokioInstant>,
    idle: Option<TokioInstant>,
) -> Option<(TokioInstant, ReceiveDeadline)> {
    // min_by_key keeps the first equal deadline: response, calls in output order, then idle.
    response
        .map(|at| (at, ReceiveDeadline::Response))
        .into_iter()
        .chain(tools.iter().enumerate().filter_map(|(i, tool)| {
            tool.checkpoint
                .map(|at| (at, ReceiveDeadline::Arguments(i)))
        }))
        .chain(idle.map(|at| (at, ReceiveDeadline::Idle)))
        .min_by_key(|(at, _)| *at)
}

fn previous_response_missing(payload: &Value) -> bool {
    let error = payload
        .get("error")
        .filter(|error| error.is_object())
        .unwrap_or(payload);
    if error["code"] == PREVIOUS_RESPONSE_NOT_FOUND || error["type"] == PREVIOUS_RESPONSE_NOT_FOUND
    {
        return true;
    }
    let message = error["message"]
        .as_str()
        .or_else(|| error["detail"].as_str())
        .or_else(|| error.as_str());
    message.is_some_and(|message| {
        missing_response_message(message, error["param"] == PREVIOUS_RESPONSE_ID)
    })
}

fn missing_response_message(message: &str, previous_param: bool) -> bool {
    let message = message.trim().to_ascii_lowercase();
    (message.starts_with("previous response")
        || message.starts_with(PREVIOUS_RESPONSE_ID)
        || (previous_param
            && (message.starts_with("response") || message.starts_with("not found"))))
        && (message.contains("not found") || message.contains("does not exist"))
}

fn classify_http_error(error: AgentError) -> AgentError {
    if let AgentError::Api {
        status: 400 | 404,
        message,
        ..
    } = &error
        && serde_json::from_str::<Value>(message).map_or_else(
            |_| missing_response_message(message, false),
            |payload| previous_response_missing(&payload),
        )
    {
        return AgentError::PreviousResponseNotFound {
            output_started: false,
        };
    }
    error
}

fn response_id(parsed: &Value) -> Option<String> {
    parsed["response"]["id"]
        .as_str()
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
}

fn parse_sse_error(data: &str) -> AgentError {
    if let Ok(ev) = serde_json::from_str::<crate::providers::SseErrorPayload>(data) {
        warn!(error_type = %ev.error.r#type, message = %ev.error.message, "SSE error in stream");
        return ev.into_agent_error();
    }
    let parsed: Value = serde_json::from_str(data).unwrap_or_default();
    let message = parsed["message"]
        .as_str()
        .or_else(|| parsed["error"]["message"].as_str())
        .unwrap_or(UNKNOWN_SSE_ERROR)
        .to_string();
    AgentError::api(FAILED_RESPONSE_STATUS, message)
}

fn failed_response_error(parsed: &Value, default_message: &str) -> AgentError {
    let error = &parsed["response"]["error"];
    let message = error["message"]
        .as_str()
        .unwrap_or(default_message)
        .to_string();
    let status = error["code"]
        .as_str()
        .and_then(sse_error_status)
        .unwrap_or(FAILED_RESPONSE_STATUS);
    AgentError::api(status, message)
}

fn next_progress_deadline(timeout: Duration) -> Option<TokioInstant> {
    TokioInstant::now().checked_add(timeout)
}

/// A stream that already delivered something and then went quiet is worth
/// another try. One that only ever sent keep-alives, or the tool's name with
/// no arguments, is not: retrying it repeats the same wait.
fn stall(timeout: Duration, delivered: bool) -> AgentError {
    let secs = timeout.as_secs();
    if delivered {
        AgentError::Timeout { secs }
    } else {
        AgentError::NoData { secs }
    }
}

#[cfg_attr(not(test), allow(dead_code))]
pub(crate) async fn parse_sse(
    events: SseBody,
    event_tx: &UnboundedSender<ProviderEvent>,
) -> Result<StreamResponse, AgentError> {
    parse_sse_with_timeout(
        events,
        event_tx,
        Duration::from_secs(DEFAULT_STREAM_TIMEOUT_SECS),
    )
    .await
}

async fn parse_sse_with_timeout(
    events: SseBody,
    event_tx: &UnboundedSender<ProviderEvent>,
    stream_timeout: Duration,
) -> Result<StreamResponse, AgentError> {
    parse_response(events, event_tx, stream_timeout)
        .await
        .map(|(response, _)| response)
}

async fn parse_response(
    mut events: SseBody,
    event_tx: &UnboundedSender<ProviderEvent>,
    stream_timeout: Duration,
) -> Result<(StreamResponse, Option<String>), AgentError> {
    let mut created_id = None;
    let mut completed_id = None;
    let mut text = String::new();
    let mut reasoning_text = String::new();
    let mut reasoning_id: Option<String> = None;
    let mut tool_accumulators: Vec<ToolAccumulator> = Vec::new();
    let mut usage = TokenUsage::default();
    let mut stop_reason: Option<StopReason> = None;
    let mut is_first_content = true;
    let mut last_prompt_progress: Option<(u32, u32, u32)> = None;
    let mut progress_deadline = next_progress_deadline(stream_timeout);
    let mut delivered = false;
    let mut response_deadline = None;
    let mut text_watch = RepetitionWatch::default();
    let mut reasoning_watch = RepetitionWatch::default();

    loop {
        let mut deadline =
            next_receive_deadline(&tool_accumulators, response_deadline, progress_deadline);
        let next = match &deadline {
            Some((at, _)) => timeout_at(*at, events.try_next()).await.ok(),
            None => Some(events.try_next().await),
        };
        // A ready stream can beat timeout_at even after its deadline. Check the clock before
        // consuming the frame (including terminal frames and transport errors).
        let now = TokioInstant::now();
        while let Some((_, due)) = deadline.filter(|(at, _)| now >= *at) {
            match due {
                ReceiveDeadline::Response => return Err(AgentError::tool_receive_deadline()),
                ReceiveDeadline::Arguments(i) => {
                    let tool = &mut tool_accumulators[i];
                    if tool.growth_chars < TOOL_MIN_GROWTH {
                        return Err(AgentError::tool_receive_stalled(
                            &tool.name,
                            tool.growth_chars,
                        ));
                    }
                    tool.checkpoint = None;
                }
                ReceiveDeadline::Idle => return Err(stall(stream_timeout, delivered)),
            }
            deadline =
                next_receive_deadline(&tool_accumulators, response_deadline, progress_deadline);
        }
        let event = match next {
            None => continue,
            Some(Ok(None)) => break,
            Some(Ok(Some(event))) => event,
            Some(Err(AgentError::NoData { .. })) => return Err(stall(stream_timeout, delivered)),
            Some(Err(err)) => return Err(err),
        };
        let Some(data) = event.data.as_deref().map(str::trim) else {
            continue;
        };
        let current_event = event.event.as_deref().map_or("", str::trim);

        if data == SSE_DONE_SENTINEL {
            break;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(data) else {
            if current_event == "error" {
                return Err(parse_sse_error(data));
            }
            continue;
        };
        let event = if current_event.is_empty() {
            parsed["type"].as_str().unwrap_or_default()
        } else {
            current_event
        };
        let mut made_progress = false;

        if (event == "error" && previous_response_missing(&parsed))
            || (matches!(
                event,
                "response.failed" | "response.completed" | "response.done"
            ) && previous_response_missing(&parsed["response"]))
        {
            return Err(AgentError::PreviousResponseNotFound {
                output_started: !text.is_empty()
                    || !reasoning_text.is_empty()
                    || tool_accumulators.iter().any(|tool| tool.announced),
            });
        }
        match event {
            "response.created" => created_id = response_id(&parsed),
            "error" => return Err(parse_sse_error(data)),

            "response.output_text.delta" => {
                if let Some(delta) = parsed["delta"].as_str()
                    && !delta.is_empty()
                {
                    made_progress = true;
                    let delta = if is_first_content {
                        is_first_content = false;
                        delta.trim_start().to_string()
                    } else {
                        delta.to_string()
                    };
                    if !delta.is_empty() {
                        if text_watch.observe(&delta, now) {
                            return Err(AgentError::repetition_loop(
                                RepetitionChannel::Text,
                                REPETITION_TIMEOUT.as_secs(),
                            ));
                        }
                        text.push_str(&delta);
                        event_tx.send(ProviderEvent::TextDelta { text: delta })?;
                    }
                }
            }

            "response.output_item.added" | "response.output_item.done"
                if parsed["item"]["type"] != "function_call" =>
            {
                if event == "response.output_item.added" && parsed["item"]["type"] == "reasoning" {
                    reasoning_id = parsed["item"]["id"].as_str().map(str::to_owned);
                } else {
                    made_progress = true;
                }
            }

            "response.output_item.added"
            | "response.output_item.done"
            | "response.function_call_arguments.delta"
            | "response.function_call_arguments.done" => {
                let item = &parsed["item"];
                let output_index = parsed["output_index"].as_u64();
                let call_id = item["call_id"]
                    .as_str()
                    .or_else(|| parsed["call_id"].as_str())
                    .unwrap_or_default();
                let added = event == "response.output_item.added";
                let index = if let Some(idx) = output_index {
                    tool_accumulators
                        .iter()
                        .position(|acc| acc.output_index == idx)
                } else if !call_id.is_empty() {
                    tool_accumulators
                        .iter()
                        .position(|acc| acc.call_id == call_id)
                        .or_else(|| {
                            tool_accumulators
                                .len()
                                .checked_sub(1)
                                .filter(|&i| !added && tool_accumulators[i].call_id.is_empty())
                        })
                } else if !added {
                    tool_accumulators.len().checked_sub(1)
                } else {
                    None
                };
                let acc = match index {
                    Some(index) => &mut tool_accumulators[index],
                    None if event == "response.function_call_arguments.delta" => continue,
                    None => {
                        let idx = output_index.unwrap_or(tool_accumulators.len() as u64);
                        tool_accumulators.push_mut(ToolAccumulator {
                            output_index: idx,
                            ..Default::default()
                        })
                    }
                };
                if acc.call_id.is_empty() {
                    acc.call_id = call_id.to_owned();
                }
                let name = parsed["name"]
                    .as_str()
                    .or_else(|| item["name"].as_str())
                    .or_else(|| item["function"]["name"].as_str())
                    .or_else(|| item["function_call"]["name"].as_str())
                    .unwrap_or_default();
                acc.announce(name, now, &mut response_deadline, event_tx)?;
                match event {
                    "response.function_call_arguments.delta" => {
                        if let Some(delta) = argument_text(&parsed["delta"])
                            && acc.append(&delta, now)
                        {
                            if acc.repetition.observe(&delta, now) {
                                let tool = if acc.name.is_empty() {
                                    UNKNOWN_TOOL_NAME.to_owned()
                                } else {
                                    acc.name.clone()
                                };
                                return Err(AgentError::repetition_loop(
                                    RepetitionChannel::Tool(tool),
                                    REPETITION_TIMEOUT.as_secs(),
                                ));
                            }
                            made_progress = true;
                            if !acc.announced {
                                acc.pending_deltas.push(delta.into_owned());
                            } else {
                                event_tx.send(ProviderEvent::ToolArgsDelta {
                                    id: acc.call_id.clone(),
                                    text: delta.into_owned(),
                                })?;
                            }
                        }
                    }
                    "response.function_call_arguments.done" => {
                        made_progress = acc.finish(argument_text(&parsed["arguments"]));
                    }
                    "response.output_item.done" => {
                        made_progress = acc.finish(argument_text(&item["arguments"]));
                    }
                    _ => {}
                }
            }

            "response.in_progress" => {
                if let Some(pp) = parsed.get("prompt_progress") {
                    let processed = pp["processed"].as_u64().unwrap_or(0) as u32;
                    let total = pp["total"].as_u64().unwrap_or(0) as u32;
                    let cache = pp["cache"].as_u64().unwrap_or(0) as u32;
                    let progress = (processed, total, cache);
                    if last_prompt_progress.is_some() && last_prompt_progress != Some(progress) {
                        made_progress = true;
                    }
                    last_prompt_progress = Some(progress);
                    event_tx.send(ProviderEvent::PromptProgress {
                        processed,
                        total,
                        cache,
                    })?;
                }
            }

            "response.reasoning_text.delta" | "response.reasoning_summary_text.delta" => {
                if let Some(delta) = parsed["delta"].as_str()
                    && !delta.is_empty()
                {
                    if reasoning_watch.observe(delta, now) {
                        return Err(AgentError::repetition_loop(
                            RepetitionChannel::Thinking,
                            REPETITION_TIMEOUT.as_secs(),
                        ));
                    }
                    made_progress = true;
                    reasoning_text.push_str(delta);
                    event_tx.send(ProviderEvent::ThinkingDelta {
                        text: delta.to_string(),
                    })?;
                }
            }

            "response.reasoning_summary_part.added" => {
                made_progress = true;
                if !reasoning_text.is_empty() {
                    reasoning_text.push_str("\n\n");
                    event_tx.send(ProviderEvent::ThinkingDelta {
                        text: "\n\n".to_string(),
                    })?;
                }
            }

            "response.completed" | "response.done" => {
                let status = parsed["response"]["status"].as_str().unwrap_or("completed");
                if status == "failed" {
                    return Err(failed_response_error(&parsed, RESPONSE_FAILED_MESSAGE));
                }
                if status == "cancelled" {
                    return Err(failed_response_error(&parsed, RESPONSE_CANCELLED_MESSAGE));
                }
                if status == "completed" && !parsed["response"]["error"].is_null() {
                    return Err(failed_response_error(&parsed, RESPONSE_FAILED_MESSAGE));
                }
                if let Some(parsed_usage) = parse_usage(&parsed) {
                    usage = parsed_usage;
                }
                stop_reason = Some(match status {
                    "completed" => {
                        completed_id = response_id(&parsed).or(created_id);
                        if tool_accumulators.is_empty() {
                            StopReason::EndTurn
                        } else {
                            StopReason::ToolUse
                        }
                    }
                    "incomplete" => incomplete_reason(&parsed),
                    _ => StopReason::EndTurn,
                });
                break;
            }

            "response.incomplete" => {
                if let Some(parsed_usage) = parse_usage(&parsed) {
                    usage = parsed_usage;
                }
                stop_reason = Some(incomplete_reason(&parsed));
                break;
            }

            "response.failed" => {
                return Err(failed_response_error(&parsed, RESPONSE_FAILED_MESSAGE));
            }

            "response.cancelled" => {
                return Err(failed_response_error(&parsed, RESPONSE_CANCELLED_MESSAGE));
            }

            _ => {}
        }

        if made_progress {
            delivered = true;
            progress_deadline = next_progress_deadline(stream_timeout);
        }
    }

    let mut content_blocks: Vec<ContentBlock> = Vec::new();

    if !reasoning_text.is_empty() {
        content_blocks.push(ContentBlock::Thinking {
            thinking: reasoning_text,
            signature: None,
            duration_ms: None,
            reasoning_id,
        });
    }

    if !text.is_empty() {
        content_blocks.push(ContentBlock::Text { text });
    }

    for acc in tool_accumulators {
        let block = match super::parse_tool_input(&acc.name, &acc.arguments) {
            Ok(input) => ContentBlock::tool_use(acc.call_id, acc.name, input),
            Err(error) => ContentBlock::invalid_tool_use(acc.call_id, acc.name, error),
        };
        content_blocks.push(block);
    }

    Ok((
        StreamResponse {
            message: Message {
                role: Role::Assistant,
                content: content_blocks.into(),
                ..Default::default()
            },
            usage,
            stop_reason,
            ..Default::default()
        },
        completed_id,
    ))
}

fn incomplete_reason(event: &Value) -> StopReason {
    match event["response"]["incomplete_details"]["reason"].as_str() {
        Some(CONTENT_FILTER_REASON) => StopReason::Refusal,
        _ => StopReason::MaxTokens,
    }
}

/// The usage a `response.completed` or `response.incomplete` event carries.
fn parse_usage(event: &Value) -> Option<TokenUsage> {
    let u = event["response"].get("usage")?;
    let input_tokens = u["input_tokens"].as_u64().unwrap_or(0);
    let output_tokens = u["output_tokens"].as_u64().unwrap_or(0);

    let cached = u["input_tokens_details"]["cached_tokens"]
        .as_u64()
        .unwrap_or(0);

    Some(TokenUsage {
        input: input_tokens.saturating_sub(cached),
        output: output_tokens,
        cache_read: cached,
        cache_creation: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures::{FutureExt, StreamExt, stream};
    use maki_config::providers::set_override;
    use serde_json::json;
    use std::io::Cursor;
    use std::iter;
    use test_case::test_case;
    use tokio::sync::mpsc::unbounded_channel;

    use crate::error::ToolReceiveTimeout;
    use crate::providers::sse_events;
    use crate::test_support::{Canned, serve, sse_body, sse_event};
    use crate::{AudioMediaType, AudioSource};

    const OVERLOAD_MESSAGE: &str = "Our servers are currently overloaded. Please try again later.";
    const BAD_REQUEST_MESSAGE: &str = "Invalid value for 'model'";
    const RATE_LIMIT_MESSAGE: &str = "Rate limit hit";
    const TOOL_NAME: &str = "word_count";
    const TOOL_DESCRIPTION: &str = "Count words.";
    const TOOL_WITH_EMPTY_ARGS_EXAMPLE: &str = "Count words.\n\nExamples:\n```json\n{}\n```";
    const TOOL_MUST_SURVIVE: &str = "a tool without a schema still belongs in the request";

    #[test]
    fn strip_summary_keeps_effort() {
        let mut body = json!({"reasoning": {"effort": "high", "summary": "auto"}});
        assert!(has_summary(&body));
        strip_summary(&mut body);
        assert!(!has_summary(&body));
        assert_eq!(body, json!({"reasoning": {"effort": "high"}}));
    }

    #[test]
    fn summary_memo_records_rejection_once() {
        let base = "https://summary-memo.test/v1";
        assert!(!summary_rejected(base));
        reject_summary(base);
        assert!(summary_rejected(base));
    }

    #[test_case(json!([]))]
    #[test_case(json!([null, {"code": "  "}]))]
    fn empty_tool_examples_leave_description_intact(examples: Value) {
        let tools = json!([{"name": TOOL_NAME, "description": TOOL_DESCRIPTION, "input_examples": examples}]);
        let wire = convert_tools(&tools);
        assert_eq!(wire[0]["description"], TOOL_DESCRIPTION);
        assert!(wire[0].get("input_examples").is_none());
    }

    #[test_case(r#"{"tool_calls":[{"tool":"read  file"}]}"# ; "nested_arguments")]
    #[test_case(r#"{"code":"a()\nb()","timeout":1}"# ; "code_with_options")]
    fn responses_tool_examples_compact_json_and_preserve_code_once(compact: &str) {
        let args: Value = serde_json::from_str(compact).unwrap();
        let code = "const a = 1;\n  await b(a);";
        let examples = json!([args, {"code": code}, null, args, {"code": code}]);
        let mut tools = json!([{"name": TOOL_NAME, "description": TOOL_DESCRIPTION, "input_examples": examples}]);
        let wire = convert_tools(&tools);
        let expected =
            format!("{TOOL_DESCRIPTION}\n\nExamples:\n```json\n{compact}\n```\n```\n{code}\n```");
        assert_eq!(wire[0]["description"], expected);
        assert!(wire[0].get("input_examples").is_none());
        tools[0]["description"] = json!(expected);
        assert_eq!(convert_tools(&tools), wire);
        tools[0].as_object_mut().unwrap().remove("input_examples");
        assert_eq!(convert_tools(&tools), wire);
    }

    #[test]
    fn convert_tools_defaults_missing_parameters() {
        let tools = json!([{ "name": TOOL_NAME, "description": TOOL_DESCRIPTION }]);
        let converted = convert_tools(&tools);
        assert_eq!(
            converted[0]["name"],
            json!(TOOL_NAME),
            "{TOOL_MUST_SURVIVE}"
        );
        assert_eq!(
            converted[0]["parameters"],
            json!({"type": "object", "properties": {}, "additionalProperties": true})
        );
    }

    async fn run_sse(sse: &str) -> (Result<StreamResponse, AgentError>, Vec<ProviderEvent>) {
        let (tx, mut rx) = unbounded_channel();
        let result = parse_sse(sse_body(sse.as_bytes()), &tx).await;
        (result, iter::from_fn(|| rx.try_recv().ok()).collect())
    }

    #[tokio::test]
    async fn parse_sse_content_filter_is_a_refusal() {
        let sse = sse_event(
            "response.incomplete",
            &json!({"response": {
                "status": "incomplete",
                "incomplete_details": {"reason": CONTENT_FILTER_REASON},
            }}),
        );

        let (resp, _) = run_sse(&sse).await;
        assert_eq!(resp.unwrap().stop_reason, Some(StopReason::Refusal));
    }

    #[test_case("response.completed", "completed", StopReason::EndTurn ; "completed")]
    #[test_case("response.incomplete", "incomplete", StopReason::MaxTokens ; "incomplete")]
    #[tokio::test]
    async fn parse_sse_terminal_event_usage(event: &str, status: &str, stop: StopReason) {
        let sse = sse_event(
            event,
            &json!({
                "response": {"status": status, "usage": {"input_tokens": 100, "output_tokens": 10, "input_tokens_details": {"cached_tokens": 40}}},
            }),
        );

        let (resp, _events) = run_sse(&sse).await;
        let resp = resp.unwrap();

        assert_eq!(
            resp.usage,
            TokenUsage {
                input: 60,
                output: 10,
                cache_creation: 0,
                cache_read: 40,
            }
        );
        assert_eq!(resp.stop_reason, Some(stop));
    }

    #[tokio::test]
    async fn parse_sse_text_and_usage() {
        let sse = "\
event: response.output_text.delta\n\
data: {\"delta\":\"Hello\"}\n\
\n\
event: response.output_text.delta\n\
data: {\"delta\":\" world\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":100,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":40}}}}\n\
\n";

        let (resp, events) = run_sse(sse).await;
        let resp = resp.unwrap();

        assert_eq!(resp.usage.input, 60);
        assert_eq!(resp.usage.output, 10);
        assert_eq!(resp.usage.cache_read, 40);
        assert_eq!(resp.stop_reason, Some(StopReason::EndTurn));
        assert!(
            matches!(&resp.message.content[0], ContentBlock::Text { text } if text == "Hello world")
        );

        let deltas: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(deltas, vec!["Hello", " world"]);
    }

    #[tokio::test]
    async fn parse_sse_tool_calls() {
        let sse = "\
event: response.output_item.added\n\
data: {\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"bash\"}}\n\
\n\
event: response.output_item.added\n\
data: {\"output_index\":1,\"item\":{\"type\":\"function_call\",\"call_id\":\"c2\",\"name\":\"read\"}}\n\
\n\
event: response.function_call_arguments.delta\n\
data: {\"output_index\":0,\"delta\":\"{\\\"command\\\": \\\"ls\\\"}\"}\n\
\n\
event: response.function_call_arguments.delta\n\
data: {\"output_index\":1,\"delta\":\"{\\\"path\\\": \\\"/tmp\\\"}\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n\
\n";

        let (resp, events) = run_sse(sse).await;
        let resp = resp.unwrap();

        let tools: Vec<_> = resp.message.tool_uses().collect();
        assert_eq!(tools.len(), 2);
        assert_eq!((tools[0].0, tools[0].1), ("c1", "bash"));
        assert_eq!(tools[0].2["command"], "ls");
        assert_eq!((tools[1].0, tools[1].1), ("c2", "read"));
        assert_eq!(tools[1].2["path"], "/tmp");
        assert_eq!(resp.stop_reason, Some(StopReason::ToolUse));

        let starts: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::ToolUseStart { id, name } => Some((id.as_str(), name.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(starts, vec![("c1", "bash"), ("c2", "read")]);
    }

    // Codex hides an overload in `code` on an otherwise healthy 200 stream, so these tags are what
    // decide between backing off and giving up: https://github.com/tontinton/maki/issues/777
    #[test_case("service_unavailable_error", "server_is_overloaded", OVERLOAD_MESSAGE, 529, true ; "codex_overload")]
    #[test_case("overloaded_error", "", OVERLOAD_MESSAGE, 529, true                              ; "overload_without_code")]
    #[test_case("invalid_request_error", "invalid_value", BAD_REQUEST_MESSAGE, 400, false        ; "bad_request")]
    #[tokio::test]
    async fn parse_sse_error_event(
        error_type: &str,
        code: &str,
        message: &str,
        status: u16,
        retryable: bool,
    ) {
        let data = json!({
            "type": "error",
            "error": { "type": error_type, "code": code, "message": message },
        });

        let (result, _) = run_sse(&format!("event: error\ndata: {data}\n\n")).await;
        let err = result.unwrap_err();
        assert_eq!(err.to_string(), format!("API error ({status}): {message}"));
        assert_eq!(err.is_retryable(), retryable);
    }

    #[test_case("rate_limit_exceeded", RATE_LIMIT_MESSAGE, 429 ; "rate_limit")]
    #[test_case("server_is_overloaded", OVERLOAD_MESSAGE, 529  ; "overload")]
    #[tokio::test]
    async fn parse_sse_response_failed(code: &str, message: &str, status: u16) {
        let data = json!({
            "response": { "error": { "code": code, "message": message } },
        });

        let (result, _) = run_sse(&format!("event: response.failed\ndata: {data}\n\n")).await;
        let err = result.unwrap_err();
        assert_eq!(err.to_string(), format!("API error ({status}): {message}"));
        assert!(err.is_retryable());
    }

    #[tokio::test]
    async fn parse_sse_incomplete_response() {
        let sse = "\
event: response.output_text.delta\n\
data: {\"delta\":\"partial\"}\n\
\n\
event: response.incomplete\n\
data: {\"response\":{\"status\":\"incomplete\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();
        assert_eq!(resp.stop_reason, Some(StopReason::MaxTokens));
        assert!(
            matches!(&resp.message.content[0], ContentBlock::Text { text } if text == "partial")
        );
    }

    #[test_case(
        "event: response.output_text.delta\ndata: {\"delta\":\"done\"}\n\nevent: response.completed\ndata: {\"response\":{\"status\":\"completed\"}}\n\n",
        Some(StopReason::EndTurn)
        ; "response_completed_returns_without_eof"
    )]
    #[test_case(
        "event: response.output_text.delta\ndata: {\"delta\":\"done\"}\n\nevent: response.incomplete\ndata: {\"response\":{\"status\":\"incomplete\"}}\n\n",
        Some(StopReason::MaxTokens)
        ; "response_incomplete_returns_without_eof"
    )]
    #[test_case(
        "event: response.output_text.delta\ndata: {\"delta\":\"done\"}\n\ndata: [DONE]\n\n",
        None
        ; "done_sentinel_returns_without_eof"
    )]
    #[tokio::test]
    async fn parse_sse_returns_on_terminal_frame_without_waiting_for_eof(
        sse: &str,
        expected_stop_reason: Option<StopReason>,
    ) {
        let (tx, _rx) = unbounded_channel();
        let chunks =
            stream::iter([Ok(Cursor::new(sse.as_bytes().to_vec()))]).chain(stream::pending());
        let events = sse_events(chunks, Duration::from_secs(60));

        let resp = parse_sse(events, &tx)
            .now_or_never()
            .expect("terminal SSE event must not wait for stream EOF")
            .unwrap();
        assert_eq!(resp.stop_reason, expected_stop_reason);
        assert!(matches!(&resp.message.content[0], ContentBlock::Text { text } if text == "done"));
    }

    #[test_case(
        "data: {\"type\":\"error\",\"error\":{\"type\":\"server_error\",\"message\":\"boom\"}}\n\n",
        500,
        "boom"
        ; "data_only_error_without_sse_event_line"
    )]
    #[test_case(
        "event: response.cancelled\ndata: {\"response\":{\"status\":\"cancelled\"}}\n\n",
        500,
        RESPONSE_CANCELLED_MESSAGE
        ; "response_cancelled_without_eof"
    )]
    #[test_case(
        "event: response.completed\ndata: {\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"rate_limit_exceeded\",\"message\":\"limited\"}}}\n\n",
        429,
        "limited"
        ; "response_completed_failed_status_without_eof"
    )]
    #[tokio::test]
    async fn parse_sse_returns_terminal_errors_without_waiting_for_eof(
        sse: &str,
        expected_status: u16,
        expected_message: &str,
    ) {
        let (tx, _rx) = unbounded_channel();
        let chunks =
            stream::iter([Ok(Cursor::new(sse.as_bytes().to_vec()))]).chain(stream::pending());
        let events = sse_events(chunks, Duration::from_secs(60));

        let err = parse_sse(events, &tx)
            .now_or_never()
            .expect("terminal SSE error must not wait for stream EOF")
            .unwrap_err();
        assert!(
            matches!(err, AgentError::Api { status, ref message, .. } if status == expected_status && message == expected_message),
            "unexpected error: {err:?}"
        );
    }

    #[test_case(b": keep-alive\n\n" ; "keep_alive_comment")]
    #[test_case(b"data: {\"type\":\"response.in_progress\"}\n\n" ; "noop_in_progress")]
    #[test_case(b"data: {\"type\":\"response.output_text.delta\",\"delta\":\"\"}\n\n" ; "empty_delta")]
    #[test_case(b"data: {\"type\":\"response.in_progress\",\"prompt_progress\":{\"processed\":10,\"total\":100,\"cache\":0}}\n\n" ; "stalled_prompt_progress")]
    #[tokio::test(start_paused = true)]
    async fn parse_sse_times_out_when_only_non_progress_frames_arrive(stall_frame: &'static [u8]) {
        const PROGRESS_TIMEOUT: Duration = Duration::from_secs(10);
        const TICK: Duration = Duration::from_secs(4);

        let (tx, _rx) = unbounded_channel();
        let chunks = stream::unfold((), move |()| async move {
            tokio::time::sleep(TICK).await;
            Some((Ok(Cursor::new(stall_frame.to_vec())), ()))
        });
        let events = sse_events(chunks, PROGRESS_TIMEOUT);

        let err = parse_sse_with_timeout(events, &tx, PROGRESS_TIMEOUT)
            .await
            .unwrap_err();
        assert!(
            matches!(err, AgentError::NoData { secs } if secs == PROGRESS_TIMEOUT.as_secs()),
            "expected NoData, got {err:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn parse_sse_re_arms_progress_timeout_on_real_deltas() {
        const PROGRESS_TIMEOUT: Duration = Duration::from_secs(10);
        const HALF: Duration = Duration::from_secs(6);

        let (tx, _rx) = unbounded_channel();
        let frames: Vec<&'static [u8]> = vec![
            b"event: response.output_text.delta\ndata: {\"delta\":\"a\"}\n\n",
            b"event: response.output_text.delta\ndata: {\"delta\":\"b\"}\n\n",
            b"event: response.completed\ndata: {\"response\":{\"status\":\"completed\"}}\n\n",
        ];
        let chunks = stream::iter(frames).then(|frame| async move {
            tokio::time::sleep(HALF).await;
            Ok(Cursor::new(frame.to_vec()))
        });
        let events = sse_events(chunks, PROGRESS_TIMEOUT);

        let resp = parse_sse_with_timeout(events, &tx, PROGRESS_TIMEOUT)
            .await
            .unwrap();
        assert_eq!(resp.stop_reason, Some(StopReason::EndTurn));
        assert!(matches!(&resp.message.content[0], ContentBlock::Text { text } if text == "ab"));
    }

    const COMPLETED: &str = "response.completed";
    const ARGUMENTS_DONE: &str = "response.function_call_arguments.done";
    const ITEM_DONE: &str = "response.output_item.done";
    const KEEP_ALIVE: &str = ": keep-alive\n\n";

    fn tool_item(event: &str, index: u64, name: &str, arguments: &str) -> String {
        sse_event(
            event,
            &json!({"output_index": index, "item": {"type":"function_call", "call_id":format!("c{index}"), "name":name, "arguments":arguments}}),
        )
    }

    fn announce_tool(index: u64, name: &str) -> String {
        tool_item("response.output_item.added", index, name, "")
    }

    fn argument_delta(index: u64, delta: &str) -> String {
        sse_event(
            "response.function_call_arguments.delta",
            &json!({"output_index":index, "delta":delta}),
        )
    }

    #[test_case(json!({"type": "function_call", "name": "example"}) ; "call_id_arrives_late")]
    #[test_case(json!({"type": "function_call", "call_id": "c0"}) ; "tool_name_arrives_late")]
    #[tokio::test]
    async fn argument_deltas_keep_fragment_boundaries_and_call_ids(item: Value) {
        let frames = [
            sse_event(
                "response.output_item.added",
                &json!({"output_index": 0, "item": item}),
            ),
            announce_tool(1, "read"),
            argument_delta(0, "{ "),
            argument_delta(1, "{}"),
            argument_delta(0, r#""n": "#),
            announce_tool(0, "example"),
            argument_delta(0, "1}"),
            tool_item(ITEM_DONE, 0, "example", r#"{"n":2}"#),
            argument_delta(0, "ignored"),
            sse_event(COMPLETED, &json!({"response":{"status":"completed"}})),
        ];
        let (response, events) = run_sse(&frames.concat()).await;
        let deltas: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::ToolUseStart { id, name } => Some((id.as_str(), name.as_str())),
                ProviderEvent::ToolArgsDelta { id, text } => Some((id.as_str(), text.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            deltas,
            [
                ("c1", "read"),
                ("c1", "{}"),
                ("c0", "example"),
                ("c0", "{ "),
                ("c0", r#""n": "#),
                ("c0", "1}")
            ]
        );
        let response = response.unwrap();
        let tools: Vec<_> = response.message.tool_uses().collect();
        assert_eq!(tools[0], ("c0", "example", &json!({"n": 2})));
        assert_eq!(tools[1], ("c1", "read", &json!({})));
    }

    // Absolute offsets keep coincident frames and deadlines on the same virtual tick.
    async fn timed_response(
        frames: Vec<(u64, String)>,
        idle: Duration,
    ) -> Result<StreamResponse, AgentError> {
        let start = TokioInstant::now();
        let chunks = stream::iter(frames)
            .then(move |(secs, frame)| async move {
                let at = start + Duration::from_secs(secs);
                if TokioInstant::now() < at {
                    tokio::time::sleep_until(at).await;
                }
                Ok(Cursor::new(frame.into_bytes()))
            })
            .chain(stream::pending());
        let (tx, _rx) = unbounded_channel();
        parse_sse_with_timeout(sse_events(chunks, idle), &tx, idle).await
    }

    #[test_case(29, false ; "below_unicode_threshold")]
    #[test_case(30, true ; "exact_unicode_threshold")]
    #[tokio::test(start_paused = true)]
    async fn checkpoint_counts_only_scalars_in_the_final_minute(chars: usize, extends: bool) {
        let frames = vec![
            (0, announce_tool(0, TOOL_NAME)),
            (239, argument_delta(0, &"a".repeat(100))),
            (240, argument_delta(0, &"🦀".repeat(chars))),
            (299, KEEP_ALIVE.into()),
            (300, argument_delta(0, "x")),
            (301, sse_event(COMPLETED, &json!({}))),
        ];
        let result = timed_response(frames, TOOL_CHECKPOINT).await;
        if extends {
            assert_eq!(result.unwrap().stop_reason, Some(StopReason::ToolUse));
        } else {
            let error = result.unwrap_err();
            assert!(!error.is_retryable());
            assert!(
                matches!(error, AgentError::ToolReceiveTimeout(ToolReceiveTimeout::Stalled { ref tool, growth_chars }) if tool == TOOL_NAME && growth_chars == chars)
            );
        }
    }

    #[test_case(0, true ; "checkpoint_beats_default_idle_and_ready_terminal")]
    #[test_case(10, false ; "earlier_idle_survives_late_announcement")]
    #[tokio::test(start_paused = true)]
    async fn idle_and_tool_deadlines_keep_their_order(announced: u64, checkpoint: bool) {
        let frames = vec![
            (announced, announce_tool(0, TOOL_NAME)),
            (150, KEEP_ALIVE.into()),
            (300, sse_event(COMPLETED, &json!({}))),
        ];
        let error = timed_response(frames, Duration::from_secs(DEFAULT_STREAM_TIMEOUT_SECS))
            .await
            .unwrap_err();
        if checkpoint {
            assert!(matches!(
                error,
                AgentError::ToolReceiveTimeout(ToolReceiveTimeout::Stalled {
                    growth_chars: 0,
                    ..
                })
            ));
        } else {
            assert!(matches!(
                error,
                AgentError::NoData {
                    secs: DEFAULT_STREAM_TIMEOUT_SECS
                }
            ));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn checkpoints_follow_each_named_call() {
        let late_name = sse_event(
            "response.function_call_arguments.delta",
            &json!({"output_index":7,"name":TOOL_NAME,"delta":""}),
        );
        let start = TokioInstant::now();
        let frames = vec![
            (0, announce_tool(1, "first")),
            (1, announce_tool(7, "")),
            (100, late_name),
            (299, argument_delta(1, &"a".repeat(TOOL_MIN_GROWTH))),
            (310, tool_item(ITEM_DONE, 1, "first", "{}")),
            (
                399,
                sse_event("response.output_text.delta", &json!({"delta":"busy"})),
            ),
        ];
        let error = timed_response(frames, TOOL_RESPONSE_LIMIT)
            .await
            .unwrap_err();
        assert!(
            matches!(error, AgentError::ToolReceiveTimeout(ToolReceiveTimeout::Stalled { ref tool, growth_chars: 0 }) if tool == TOOL_NAME)
        );
        assert_eq!(start.elapsed(), Duration::from_secs(400));
    }

    #[test_case(ARGUMENTS_DONE ; "arguments_done")]
    #[test_case(ITEM_DONE ; "item_done")]
    #[tokio::test(start_paused = true)]
    async fn final_snapshot_ends_the_checkpoint_and_preserves_complete_arguments(event: &str) {
        let args = r#"{"path":"complete"}"#;
        let done = if event == ARGUMENTS_DONE {
            sse_event(event, &json!({"output_index":4, "arguments": args}))
        } else {
            tool_item(event, 4, TOOL_NAME, args)
        };
        let frames = vec![
            (0, announce_tool(4, TOOL_NAME)),
            (1, argument_delta(4, args)),
            (2, done.clone()),
            (3, done),
            (4, argument_delta(4, "late")),
            (310, tool_item(ITEM_DONE, 4, TOOL_NAME, "")),
            (311, sse_event(COMPLETED, &json!({}))),
        ];
        let response = timed_response(frames, TOOL_RESPONSE_LIMIT).await.unwrap();
        let tools: Vec<_> = response.message.tool_uses().collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].2, &json!({"path":"complete"}));
    }

    const REPEATED_CODE: &str = "for(const x of results)console.log(x);` }));";
    const REPEATED_CODE_SPACED: &str = "for(const x of results)console.log(x);` })); ";

    #[tokio::test(start_paused = true)]
    async fn tool_arguments_repetition_loop_aborts_after_one_minute() {
        let mut frames = vec![(0, announce_tool(0, TOOL_NAME))];
        for step in 0..14 {
            let chunk = if step % 2 == 0 {
                REPEATED_CODE
            } else {
                REPEATED_CODE_SPACED
            };
            frames.push((1, argument_delta(0, chunk)));
        }
        frames.push((30, argument_delta(0, REPEATED_CODE)));
        frames.push((62, argument_delta(0, REPEATED_CODE)));
        frames.push((63, sse_event(COMPLETED, &json!({}))));

        let error = timed_response(frames, TOOL_RESPONSE_LIMIT)
            .await
            .unwrap_err();
        assert!(!error.is_retryable());
        assert!(matches!(
            error,
            AgentError::RepetitionLoop {
                channel: RepetitionChannel::Tool(ref tool),
                secs,
            } if tool == TOOL_NAME && secs == REPETITION_TIMEOUT.as_secs()
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn text_repetition_loop_aborts_after_one_minute() {
        let mut frames = Vec::new();
        for _ in 0..14 {
            frames.push((
                1,
                sse_event(
                    "response.output_text.delta",
                    &json!({"delta": REPEATED_CODE}),
                ),
            ));
        }
        frames.push((
            62,
            sse_event(
                "response.output_text.delta",
                &json!({"delta": REPEATED_CODE}),
            ),
        ));
        frames.push((63, sse_event(COMPLETED, &json!({}))));

        let error = timed_response(frames, TOOL_RESPONSE_LIMIT)
            .await
            .unwrap_err();
        assert!(!error.is_retryable());
        assert!(matches!(
            error,
            AgentError::RepetitionLoop {
                channel: RepetitionChannel::Text,
                secs,
            } if secs == REPETITION_TIMEOUT.as_secs()
        ));
    }

    #[test_case(true ; "completed_arguments")]
    #[test_case(false ; "extended_arguments")]
    #[tokio::test(start_paused = true)]
    async fn response_cap_survives_completion_extension_and_siblings(done: bool) {
        let start = TokioInstant::now();
        let progress = if done {
            tool_item(ITEM_DONE, 0, TOOL_NAME, "{}")
        } else {
            argument_delta(0, &"a".repeat(TOOL_MIN_GROWTH))
        };
        let frames = vec![
            (20, announce_tool(0, TOOL_NAME)),
            (319, progress),
            (320, announce_tool(1, "sibling")),
            (
                619,
                sse_event("response.output_text.delta", &json!({"delta":"busy"})),
            ),
            (620, sse_event(COMPLETED, &json!({}))),
        ];
        let error = timed_response(frames, TOOL_RESPONSE_LIMIT)
            .await
            .unwrap_err();
        assert!(matches!(
            error,
            AgentError::ToolReceiveTimeout(ToolReceiveTimeout::ResponseDeadline)
        ));
        assert!(!error.is_retryable());
        assert_eq!(start.elapsed(), Duration::from_secs(620));
    }

    #[test_case("responses/gpt-6.2", false ; "no_implicit_exception")]
    #[test_case("responses/gpt-6.2-sol", false ; "explicitly_disabled")]
    #[test_case("responses/proxy/gpt-6.3", true ; "nested_model_id")]
    #[test_case("responses/proxy/gpt-6.3-extra", false ; "exact_match_only")]
    #[test_case("custom/proxy/gpt-6.3", false ; "other_provider")]
    #[test_case("custom/my-model", true ; "custom_model")]
    fn build_body_places_system_prompt_before_history(spec: &str, developer_prompt: bool) {
        const SYSTEM: &str = "You are a coding agent.";
        const CONFIG: &str = r#"
            [[responses.models]]
            id = "gpt-6.2-sol"
            use_developer_message = false
            [[responses.models]]
            id = "proxy/gpt-6.3"
            use_developer_message = true
            [[custom.models]]
            id = "my-model"
            use_developer_message = true
        "#;
        let model = {
            let _guard = set_override(toml::from_str(CONFIG).unwrap());
            Model::from_spec(spec).unwrap()
        };
        let messages = [
            Message::user("hello".to_string()),
            Message {
                role: Role::Assistant,
                content: vec![
                    ContentBlock::Text {
                        text: "thinking...".to_string(),
                    },
                    ContentBlock::tool_use("tc_1", "bash", json!({"command": "ls"})),
                ]
                .into(),
                ..Default::default()
            },
            Message {
                role: Role::User,
                content: vec![ContentBlock::tool_result("tc_1", "file.txt", false)].into(),
                ..Default::default()
            },
        ];

        let body = build_body(&model, &messages, SYSTEM, &json!([]), false);
        let items = body["input"].as_array().unwrap();
        let items = if developer_prompt {
            assert!(body.get("instructions").is_none());
            assert_eq!(
                items[0],
                json!({
                    "type": "message",
                    "role": "developer",
                    "content": [{"type": "input_text", "text": SYSTEM}]
                })
            );
            &items[1..]
        } else {
            assert_eq!(body["instructions"], SYSTEM);
            items.as_slice()
        };
        assert_eq!(items.len(), 4);

        assert_eq!(items[0]["type"], "message");
        assert_eq!(items[0]["role"], "user");
        assert_eq!(items[0]["content"][0]["type"], "input_text");
        assert_eq!(items[0]["content"][0]["text"], "hello");

        assert_eq!(items[1]["type"], "message");
        assert_eq!(items[1]["role"], "assistant");
        assert_eq!(items[1]["content"][0]["type"], "output_text");
        assert_eq!(items[1]["content"][0]["text"], "thinking...");

        assert_eq!(items[2]["type"], "function_call");
        assert_eq!(items[2]["call_id"], "tc_1");
        assert_eq!(items[2]["name"], "bash");

        assert_eq!(items[3]["type"], "function_call_output");
        assert_eq!(items[3]["call_id"], "tc_1");
        assert_eq!(items[3]["output"], "file.txt");
    }

    #[test_case(true, "", None ; "empty_developer_prompt")]
    #[test_case(true, " \n\t", None ; "blank_developer_prompt")]
    #[test_case(false, "", Some("") ; "empty_instructions")]
    fn build_body_handles_blank_system_prompt(
        enabled: bool,
        system: &str,
        instructions: Option<&str>,
    ) {
        let mut model = Model::from_spec(FRAME_MODEL).unwrap();
        model.use_developer_message = enabled;
        let body = build_body(&model, &[], system, &json!([]), false);

        assert_eq!(
            body.get("instructions"),
            instructions.map(Value::from).as_ref()
        );
        assert_eq!(body["input"], json!([]));
    }

    #[test_case("System prompt.", "Prefix.\n\nSystem prompt." ; "prefix_and_system")]
    #[test_case("", "Prefix.\n\n" ; "prefix_only")]
    #[tokio::test]
    async fn responses_stream_carries_prefixed_developer_prompt(system: &str, expected: &str) {
        use crate::test_support::{Canned, serve};

        const PREFIX: &str = "Prefix.";
        const SCRIPT: &[Canned] = &[Canned::json(401, r#"{"error":{"message":"no"}}"#)];

        let (base_url, requests) = serve(SCRIPT);
        let auth = ResolvedAuth::bearer("responses", "sk-test")
            .unwrap()
            .with_base_url(Some(base_url));
        let provider = ResponsesProvider::new(
            "responses".to_string(),
            None,
            Arc::new(Mutex::new(auth)),
            Timeouts::default(),
        )
        .with_system_prefix(Some(PREFIX.to_string()));
        let mut model = Model::from_spec(CHAIN_MODEL).unwrap();
        model.use_developer_message = true;
        let (tx, _rx) = unbounded_channel();
        let _ = provider
            .stream_message(
                &model,
                &[],
                system,
                &json!([]),
                &tx,
                RequestOptions::default(),
                None,
            )
            .await;

        let recorded = requests.lock().unwrap();
        assert_eq!(recorded.len(), 1);
        let body = recorded[0].json();
        assert!(body.get("instructions").is_none());
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(body["input"][0]["content"][0]["text"], expected);
    }

    const FRAME_MODEL: &str = "responses/proxy/GpT-6.2-sol";
    const FRAME_PROMPT: &str = "Follow the system prompt.";
    const FRAME_USER_TEXT: &str = "Read the file.";
    const COMPLETE: Canned = Canned::sse(
        "data: {\"type\":\"response.completed\",\"response\":{\"status\":\"completed\"}}\n\n",
    );

    fn frame_provider(base_url: String) -> ResponsesProvider {
        let auth = ResolvedAuth::bearer("responses", "sk-test")
            .unwrap()
            .with_base_url(Some(base_url));
        ResponsesProvider::new(
            "responses".to_owned(),
            None,
            Arc::new(Mutex::new(auth)),
            Timeouts::default(),
        )
    }

    const STORED: Canned = Canned::sse(concat!(
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"answer\"}\n\n",
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_1\"}}\n\n",
    ));
    const REPLACEMENT: Canned = Canned::sse(concat!(
        "data: {\"type\":\"response.created\",\"response\":{\"id\":\"resp_2\"}}\n\n",
        "data: {\"type\":\"response.output_text.delta\",\"delta\":\"again\"}\n\n",
        "data: {\"type\":\"response.done\",\"response\":{\"status\":\"completed\"}}\n\n",
    ));
    const MISSING: Canned =
        Canned::json(400, r#"{"error":{"code":"previous_response_not_found"}}"#);
    const NOT_FOUND: Canned = Canned::json(
        404,
        r#"{"error":{"param":"previous_response_id","message":"Response not found"}}"#,
    );
    const PLAIN_MISSING: Canned =
        Canned::json(404, "Previous response with id 'resp_1' not found.");
    const SSE_MISSING: Canned =
        Canned::sse("data: {\"type\":\"error\",\"code\":\"previous_response_not_found\"}\n\n");
    const FAILED: Canned = Canned::sse(
        "event: response.failed\ndata: {\"response\":{\"error\":{\"code\":\"previous_response_not_found\"}}}\n\n",
    );
    const FAILED_DONE: Canned = Canned::sse(
        "event: response.done\ndata: {\"response\":{\"status\":\"failed\",\"error\":{\"code\":\"previous_response_not_found\"}}}\n\n",
    );
    const NO_SUMMARY: Canned = Canned::json(400, r#"{"error":{"param":"reasoning.summary"}}"#);
    const CHAIN_MODEL: &str = "responses/gpt-6.1-sol";

    #[test_case(|_, _| {}, true ; "shared_append")]
    #[test_case(|input, _| input.frame = None, false ; "reasoning_frame_changed")]
    #[test_case(|input, _| input.replay_reasoning = false, false ; "reasoning_replay_changed")]
    #[test_case(|input, _| input.developer_prompt = Some(FRAME_USER_TEXT), false ; "developer_prompt_changed")]
    #[test_case(|_, body| body["model"] = json!(FRAME_MODEL), false ; "model_changed")]
    #[test_case(|_, body| body["tools"] = json!([]), false ; "tools_changed")]
    #[test_case(|_, body| body["instructions"] = json!(FRAME_PROMPT), false ; "instructions_changed")]
    fn native_continuation_matches_full_validation(
        change: fn(&mut NativeInput<'_>, &mut Value),
        reused: bool,
    ) {
        const BASE: &str = "test";
        let frame = MakiId::generate();
        let mut messages = vec![frame_user(frame, Effort::High)];
        let input = NativeInput {
            messages: &messages,
            developer_prompt: Some(FRAME_PROMPT),
            frame: Some(frame),
            replay_reasoning: true,
        };
        let mut body = json!({"model": CHAIN_MODEL, "tools": [{"name": TOOL_NAME}], "input": []});
        let (prefix, _) =
            InputPrefix::prepare(&mut body, BASE, [None, None], Some(input)).unwrap();
        let reply = Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "considering".into(),
                    signature: None,
                    duration_ms: None,
                    reasoning_id: None,
                },
                ContentBlock::tool_use("id", TOOL_NAME, json!({})),
            ]
            .into(),
            ..Default::default()
        };
        let previous = prefix.finish("resp_1".into(), &reply, true).unwrap();
        messages.push(reply);
        messages.push(Message {
            content: vec![ContentBlock::tool_result("id", "result", false)].into(),
            ..Default::default()
        });
        messages.push(frame_user(frame, Effort::Low));
        let mut input = NativeInput {
            messages: &messages,
            developer_prompt: Some(FRAME_PROMPT),
            frame: Some(frame),
            replay_reasoning: true,
        };
        body["input"] = json!([]);
        change(&mut input, &mut body);
        let mut reference = body.clone();
        reference["input"] = Value::Array(input.full());
        let (expected, _) =
            InputPrefix::prepare(&mut reference, BASE, [Some(&previous), None], None).unwrap();
        let (actual, replay) =
            InputPrefix::prepare(&mut body, BASE, [Some(&previous), None], Some(input)).unwrap();
        assert_eq!(matches!(replay, Some(Replay::Native(_))), reused);
        assert_eq!(
            serde_json::to_vec(&body).unwrap(),
            serde_json::to_vec(&reference).unwrap()
        );
        assert_eq!(actual.items, expected.items);
        assert_eq!(actual.hash.finalize(), expected.hash.finalize());
    }

    #[test_case(|m| m[0].role = Role::Assistant, false ; "role_changed")]
    #[test_case(|m| m[0].content.clear(), false ; "content_changed_in_place")]
    #[test_case(|m| m[0] = Message::user(FRAME_USER_TEXT.into()), true ; "rebuilt_identical_input")]
    #[test_case(|m| m[2] = Message::default(), false ; "no_new_wire_items")]
    fn native_continuation_revalidates_unshared_or_empty_input(
        change: fn(&mut [Message]),
        matched: bool,
    ) {
        const BASE: &str = "test";
        let mut messages = [
            Message::user(FRAME_USER_TEXT.into()),
            Message {
                role: Role::Assistant,
                ..Message::user("done".into())
            },
            Message::user("next".into()),
        ];
        let mut body = json!({"input": []});
        let input = NativeInput {
            messages: &messages[..1],
            developer_prompt: None,
            frame: None,
            replay_reasoning: false,
        };
        let (prefix, _) =
            InputPrefix::prepare(&mut body, BASE, [None, None], Some(input)).unwrap();
        let previous = prefix.finish("resp_1".into(), &messages[1], false).unwrap();
        change(&mut messages);
        let input = NativeInput {
            messages: &messages,
            developer_prompt: None,
            frame: None,
            replay_reasoning: false,
        };
        let (_, replay) =
            InputPrefix::prepare(&mut body, BASE, [Some(&previous), None], Some(input)).unwrap();
        assert_eq!(matches!(replay, Some(Replay::Saved(_))), matched);
        assert_eq!(body.get(PREVIOUS_RESPONSE_ID).is_some(), matched);
    }

    fn chain_provider(base: String) -> ResponsesProvider {
        let config = toml::from_str(
            "[responses]\nuse_previous_response_id = true\nparallel_tool_calls = false",
        )
        .unwrap();
        let _guard = set_override(config);
        frame_provider(base)
    }

    async fn chain_turn(
        provider: &ResponsesProvider,
        chain: Option<&mut ResponseChain>,
        messages: &mut Vec<Message>,
    ) -> Result<(), AgentError> {
        let (tx, _rx) = unbounded_channel();
        messages.push(Message::user(FRAME_USER_TEXT.into()));
        let result = provider
            .stream_turn(
                &Model::from_spec(CHAIN_MODEL).unwrap(),
                messages,
                FRAME_PROMPT,
                &json!([{"name": TOOL_NAME, "description": TOOL_DESCRIPTION}]),
                &tx,
                RequestOptions {
                    thinking: ThinkingConfig::Effort(Effort::High),
                    fast: true,
                },
                None,
                None,
                chain,
            )
            .await?;
        messages.push(result.message);
        Ok(())
    }

    #[test_case(&[STORED, MISSING, REPLACEMENT, COMPLETE] ; "bad_request")]
    #[test_case(&[STORED, NOT_FOUND, REPLACEMENT, COMPLETE] ; "not_found")]
    #[test_case(&[STORED, PLAIN_MISSING, REPLACEMENT, COMPLETE] ; "plain_text")]
    #[test_case(&[STORED, SSE_MISSING, REPLACEMENT, COMPLETE] ; "sse_error")]
    #[test_case(&[STORED, FAILED, REPLACEMENT, COMPLETE] ; "failed")]
    #[test_case(&[STORED, FAILED_DONE, REPLACEMENT, COMPLETE] ; "failed_done")]
    #[test_case(&[STORED, NO_SUMMARY, MISSING, REPLACEMENT, COMPLETE] ; "summary_rejected_first")]
    #[test_case(&[STORED, MISSING, NO_SUMMARY, REPLACEMENT, COMPLETE] ; "summary_rejected_last")]
    #[tokio::test]
    async fn previous_response_id_recovers_once(script: &'static [Canned]) {
        let (base, requests) = serve(script);
        let provider = chain_provider(base);
        let mut chain = ResponseChain::default();
        let mut messages = Vec::new();
        for _ in 0..3 {
            chain_turn(&provider, Some(&mut chain), &mut messages)
                .await
                .unwrap();
        }
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), script.len());
        for request in requests.iter() {
            let body = request.json();
            assert_eq!(body["store"], true);
            assert_eq!(body["instructions"], FRAME_PROMPT);
            assert_eq!(body["tools"][0]["name"], TOOL_NAME);
            assert_eq!(body["parallel_tool_calls"], false);
            assert_eq!(body["service_tier"], SERVICE_TIER_FAST);
        }
        let first = requests[0].json();
        assert!(first.get(PREVIOUS_RESPONSE_ID).is_none());
        let delta = requests[1].json();
        assert_eq!(delta[PREVIOUS_RESPONSE_ID], "resp_1");
        assert_eq!(delta["input"], first["input"]);
        let full = requests[script.len() - 2].json();
        assert!(full.get(PREVIOUS_RESPONSE_ID).is_none());
        assert_eq!(
            full["input"],
            json!(convert_input(&messages[..3], false, None, None))
        );
        let next = requests.last().unwrap().json();
        assert_eq!(next[PREVIOUS_RESPONSE_ID], "resp_2");
        assert_eq!(next["input"], first["input"]);
        if script.len() == 5 {
            assert!(has_summary(&delta));
            assert!(!has_summary(&full));
            assert!(!has_summary(&next));
        }
    }

    const AFTER_TEXT: Canned = Canned::sse(concat!(
        "event: response.output_text.delta\ndata: {\"delta\":\"partial\"}\n\n",
        "event: error\ndata: {\"error\":{\"code\":\"previous_response_not_found\"}}\n\n",
    ));
    const AFTER_THINKING: Canned = Canned::sse(concat!(
        "event: response.reasoning_text.delta\ndata: {\"delta\":\"thinking\"}\n\n",
        "event: response.failed\ndata: {\"response\":{\"error\":{\"code\":\"previous_response_not_found\"}}}\n\n",
    ));
    const AFTER_TOOL: Canned = Canned::sse(concat!(
        "event: response.output_item.added\ndata: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"read\"}}\n\n",
        "event: error\ndata: {\"code\":\"previous_response_not_found\"}\n\n",
    ));
    const MODEL_MISSING: Canned = Canned::json(
        404,
        r#"{"error":{"code":"model_not_found","message":"Model not found"}}"#,
    );

    #[test_case(&[STORED, AFTER_TEXT], true ; "after_text")]
    #[test_case(&[STORED, AFTER_THINKING], true ; "after_thinking")]
    #[test_case(&[STORED, AFTER_TOOL], true ; "after_tool_start")]
    #[test_case(&[STORED, MODEL_MISSING], false ; "unrelated_404")]
    #[test_case(&[STORED, NOT_FOUND, MISSING], true ; "full_request_failed")]
    #[tokio::test]
    async fn previous_response_id_stops_on_error(script: &'static [Canned], missing: bool) {
        let (base, requests) = serve(script);
        let provider = chain_provider(base);
        let mut chain = ResponseChain::default();
        let mut messages = Vec::new();
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();
        let error = chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap_err();
        assert_eq!(requests.lock().unwrap().len(), script.len());
        assert_eq!(
            matches!(error, AgentError::PreviousResponseNotFound { .. }),
            missing
        );
        assert!(!error.is_retryable() && !error.is_body_refused());
        if missing {
            assert!(chain.previous.is_none());
        } else {
            assert!(matches!(error, AgentError::Api { status: 404, .. }));
        }
    }

    #[tokio::test]
    async fn previous_response_id_sends_only_new_tool_results() {
        const TOOLS: Canned = Canned::sse(concat!(
            "event: response.output_item.done\ndata: {\"item\":{\"type\":\"function_call\",\"call_id\":\"a\",\"name\":\"read\",\"arguments\":\"{}\"}}\n\n",
            "event: response.output_item.done\ndata: {\"item\":{\"type\":\"function_call\",\"call_id\":\"b\",\"name\":\"read\",\"arguments\":\"{}\"}}\n\n",
            "event: response.completed\ndata: {\"response\":{\"id\":\"tools\"}}\n\n",
        ));
        let (base, requests) = serve(&[TOOLS, STORED, REPLACEMENT, COMPLETE]);
        let provider = chain_provider(base);
        let mut chain = ResponseChain::default();
        let mut messages = Vec::new();
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();
        chain_turn(&provider, None, &mut Vec::new()).await.unwrap();
        messages.push(Message {
            role: Role::User,
            content: vec![
                ContentBlock::tool_result("a", "one", false),
                ContentBlock::tool_result("b", "two", false),
            ]
            .into(),
            ..Default::default()
        });
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(requests[1].json()["store"], false);
        let delta = requests[2].json();
        assert_eq!(delta[PREVIOUS_RESPONSE_ID], "tools");
        assert_eq!(
            delta["input"],
            json!(convert_input(&messages[2..4], false, None, None))
        );
        assert_eq!(delta["input"][0]["call_id"], "a");
        assert_eq!(delta["input"][1]["call_id"], "b");
        assert_eq!(requests[3].json()[PREVIOUS_RESPONSE_ID], "resp_2");
        assert_eq!(requests[3].json()["input"], requests[0].json()["input"]);
    }

    const TRUNCATED: Canned = Canned::sse(concat!(
        "event: response.created\ndata: {\"response\":{\"id\":\"partial\"}}\n\n",
        "event: response.incomplete\ndata: {\"response\":{\"id\":\"partial\"}}\n\n",
    ));
    const ABORTED: Canned =
        Canned::sse("event: response.created\ndata: {\"response\":{\"id\":\"partial\"}}\n\n");

    #[test_case(&[STORED, COMPLETE, COMPLETE], false ; "missing_id")]
    #[test_case(&[STORED, TRUNCATED, COMPLETE], false ; "incomplete")]
    #[test_case(&[STORED, ABORTED, COMPLETE], false ; "no_terminal_frame")]
    #[test_case(&[STORED, REPLACEMENT, COMPLETE], true ; "rewritten_input")]
    #[tokio::test]
    async fn previous_response_id_requires_matching_completed_prefix(
        script: &'static [Canned],
        edit: bool,
    ) {
        let (base, requests) = serve(script);
        let provider = chain_provider(base);
        let mut chain = ResponseChain::default();
        let mut messages = Vec::new();
        for _ in 0..2 {
            chain_turn(&provider, Some(&mut chain), &mut messages)
                .await
                .unwrap();
        }
        if edit {
            messages[1] = Message::user("changed".into());
        }
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();
        let requests = requests.lock().unwrap();
        let full = requests[2].json();
        assert!(full.get(PREVIOUS_RESPONSE_ID).is_none());
        assert_eq!(
            full["input"],
            json!(convert_input(&messages[..5], false, None, None))
        );
    }

    struct ContinuationHook(Value);

    impl super::super::codec::BodyHook for ContinuationHook {
        fn call<'a>(
            &'a self,
            mut body: Value,
            _: &super::super::codec::RequestCtx<'_>,
        ) -> BoxFuture<'a, Result<Value, AgentError>> {
            body.as_object_mut()
                .unwrap()
                .extend(self.0.as_object().unwrap().clone());
            Box::pin(async move { Ok(body) })
        }
    }

    #[test_case(json!({"previous_response_id":"manual"}), &[STORED, MISSING] ; "hook_id")]
    #[test_case(json!({"store":false}), &[STORED, REPLACEMENT] ; "hook_disables_storage")]
    #[test_case(json!({"conversation":"manual"}), &[STORED, REPLACEMENT] ; "hook_conversation")]
    #[test_case(json!({"input":[]}), &[STORED, REPLACEMENT] ; "hook_input")]
    #[tokio::test]
    async fn previous_response_id_respects_hook(fields: Value, script: &'static [Canned]) {
        let (base, requests) = serve(script);
        let provider = chain_provider(base);
        let mut chain = ResponseChain::default();
        let mut messages = Vec::new();
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();
        let provider = provider.with_body_hook(Some(Arc::new(ContinuationHook(fields.clone()))));
        let result = chain_turn(&provider, Some(&mut chain), &mut messages).await;
        if fields.get(PREVIOUS_RESPONSE_ID).is_some() {
            assert!(matches!(
                result,
                Err(AgentError::PreviousResponseNotFound { .. })
            ));
        } else {
            result.unwrap();
        }
        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), script.len());
        let body = requests[1].json();
        assert_eq!(body[PREVIOUS_RESPONSE_ID], fields[PREVIOUS_RESPONSE_ID]);
        for (key, value) in fields.as_object().unwrap() {
            assert_eq!(&body[key], value);
        }
        assert!(chain.previous.is_none());
    }

    #[tokio::test]
    async fn previous_response_id_reuses_pinned_prior_after_fold() {
        const SECOND: Canned = Canned::sse(concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"second\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"second\"}}\n\n",
        ));
        const THIRD: Canned = Canned::sse(concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"third\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"third\"}}\n\n",
        ));
        const FOURTH: Canned = Canned::sse(concat!(
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"fourth\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"fourth\"}}\n\n",
        ));
        let (base, requests) = serve(&[STORED, SECOND, THIRD, FOURTH]);
        let provider = chain_provider(base);
        let mut chain = ResponseChain::default();
        let mut messages = Vec::new();
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();
        let before_scope = messages.clone();
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();
        chain.pin_prior();
        chain_turn(&provider, Some(&mut chain), &mut messages)
            .await
            .unwrap();

        let mut folded = before_scope;
        let expected_start = folded.len();
        chain_turn(&provider, Some(&mut chain), &mut folded)
            .await
            .unwrap();
        chain.unpin();

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        assert_eq!(requests[1].json()[PREVIOUS_RESPONSE_ID], "resp_1");
        assert_eq!(requests[2].json()[PREVIOUS_RESPONSE_ID], "second");
        let after_fold = requests[3].json();
        assert_eq!(after_fold[PREVIOUS_RESPONSE_ID], "resp_1");
        assert_eq!(
            after_fold["input"],
            json!(convert_input(
                &folded[expected_start..folded.len() - 1],
                false,
                None,
                None
            ))
        );
        assert!(chain.prior.is_none());
        assert!(!chain.pinned);
    }

    #[test_case("" ; "default")]
    #[test_case("use_previous_response_id = false" ; "disabled")]
    #[tokio::test]
    async fn previous_response_id_disabled_keeps_full_input(setting: &str) {
        let (base, requests) = serve(&[STORED, REPLACEMENT]);
        let provider = {
            let _guard = set_override(toml::from_str(&format!("[responses]\n{setting}")).unwrap());
            frame_provider(base)
        };
        let mut messages = Vec::new();
        let mut chain = ResponseChain::default();
        for _ in 0..2 {
            chain_turn(&provider, Some(&mut chain), &mut messages)
                .await
                .unwrap();
        }
        let requests = requests.lock().unwrap();
        let body = requests[1].json();
        assert_eq!(body["store"], false);
        assert!(body.get(PREVIOUS_RESPONSE_ID).is_none());
        assert_eq!(
            body["input"],
            json!(convert_input(&messages[..3], false, None, None))
        );
    }

    #[test_case("parallel_tool_calls = false", Some(false) ; "disabled")]
    #[test_case("parallel_tool_calls = true", Some(true) ; "enabled")]
    #[test_case("", None ; "provider_default")]
    #[tokio::test]
    async fn responses_parallel_tool_calls(setting: &str, expected: Option<bool>) {
        let (base_url, requests) = serve(&[COMPLETE]);
        let provider = {
            let config = toml::from_str(&format!("[responses]\n{setting}")).unwrap();
            let _guard = set_override(config);
            frame_provider(base_url)
        };
        let model = Model::from_spec(FRAME_MODEL).unwrap();
        let (tx, _rx) = unbounded_channel();
        provider
            .stream_message(
                &model,
                &[],
                FRAME_PROMPT,
                &json!([{"name": TOOL_NAME, "description": TOOL_DESCRIPTION}]),
                &tx,
                RequestOptions::default(),
                None,
            )
            .await
            .unwrap();
        let body = requests.lock().unwrap()[0].json();
        assert_eq!(
            body.get("parallel_tool_calls"),
            expected.map(Value::Bool).as_ref()
        );
        assert_eq!(body["tools"][0]["name"], TOOL_NAME);
    }

    fn frame_user(frame: MakiId, effort: Effort) -> Message {
        let mut message = Message::user(FRAME_USER_TEXT.to_owned());
        message
            .content
            .insert(0, ContentBlock::ReasoningEffort { frame, effort });
        message
    }

    #[tokio::test]
    async fn reasoning_frame_keeps_the_request_prefix_through_switches_and_tool_round() {
        const TURNS: [(Effort, bool); 4] = [
            (Effort::Low, false),
            (Effort::High, true),
            (Effort::High, false),
            (Effort::Low, true),
        ];
        const SCRIPT: &[Canned] = &[COMPLETE; TURNS.len() + 1];
        let (base_url, requests) = serve(SCRIPT);
        let provider = frame_provider(base_url);
        let model = Model::from_spec(FRAME_MODEL).unwrap();
        let frame = ReasoningFrame {
            id: MakiId::generate(),
            model: model.spec(),
            effort: Effort::Low,
        };
        let (tx, _rx) = unbounded_channel();
        let mut messages = Vec::new();
        for (effort, update) in TURNS {
            messages.push(if update {
                frame_user(frame.id, effort)
            } else {
                Message::user(FRAME_USER_TEXT.to_owned())
            });
            provider
                .stream_message_with_reasoning_frame(
                    &model,
                    &messages,
                    FRAME_PROMPT,
                    &json!([]),
                    &tx,
                    RequestOptions {
                        thinking: ThinkingConfig::Effort(effort),
                        fast: false,
                    },
                    None,
                    Some(&frame),
                )
                .await
                .unwrap();
            messages.push(Message::empty_marker());
        }
        messages.push(Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use("call", TOOL_NAME, json!({}))].into(),
            ..Default::default()
        });
        messages.push(Message {
            role: Role::User,
            content: vec![ContentBlock::tool_result("call", "42", false)].into(),
            ..Default::default()
        });
        provider
            .stream_message_with_reasoning_frame(
                &model,
                &messages,
                FRAME_PROMPT,
                &json!([]),
                &tx,
                RequestOptions::default(),
                None,
                Some(&frame),
            )
            .await
            .unwrap();

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), SCRIPT.len());
        let mut previous_input = Vec::new();
        for request in requests.iter() {
            let body = request.json();
            assert_eq!(body["reasoning"], json!({"effort":"low", "summary":"auto"}));
            assert_eq!(body["store"], false);
            let input = body["input"].as_array().unwrap();
            assert!(input.starts_with(&previous_input));
            previous_input.clone_from(input);
        }
        let updates: Vec<_> = previous_input
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                (item["type"] == CONFIGURATION_UPDATE)
                    .then_some((index, &item["reasoning"]["effort"]))
            })
            .collect();
        assert_eq!(updates, [(2, &json!("high")), (7, &json!("low"))]);
        for (index, _) in updates {
            assert_eq!(previous_input[index + 1]["role"], "user");
        }
        assert_eq!(
            previous_input.last().unwrap()["type"],
            "function_call_output"
        );
    }

    #[test_case(FRAME_MODEL, ThinkingConfig::Off, None ; "empty")]
    #[test_case(FRAME_MODEL, ThinkingConfig::Adaptive, Some(Effort::Medium) ; "adaptive")]
    #[test_case(FRAME_MODEL, ThinkingConfig::Effort(Effort::Minimal), Some(Effort::Low) ; "snapped")]
    #[test_case("responses/gpt-6.1-sol", ThinkingConfig::Effort(Effort::High), None ; "other_model")]
    #[test_case("responses/gpt-６.2", ThinkingConfig::Effort(Effort::High), None ; "non_ascii_lookalike")]
    fn configuration_effort_uses_explicit_native_levels(
        spec: &str,
        thinking: ThinkingConfig,
        expected: Option<Effort>,
    ) {
        let model = Model::from_spec(spec).unwrap();
        let provider = frame_provider(String::new());
        assert_eq!(
            provider.configuration_effort(
                &model,
                RequestOptions {
                    thinking,
                    fast: false
                }
            ),
            expected
        );
    }

    #[test_case(json!({"reasoning":{"effort":"high","summary":"detailed"}}), Some(Effort::High) ; "native_summary")]
    #[test_case(json!({"reasoning":{"effort":"high","summary":"auto"}}), None ; "different_summary")]
    #[test_case(json!({"reasoning":{"effort":"high","summary":"detailed"},"thinking":true}), None ; "additional_setting")]
    #[test_case(json!({"reasoning_effort":"high"}), None ; "non_native")]
    #[tokio::test]
    async fn reasoning_frame_preserves_declared_native_summary(
        fragment: Value,
        expected: Option<Effort>,
    ) {
        const SCRIPT: &[Canned] = &[COMPLETE];
        let (base_url, requests) = serve(SCRIPT);
        let provider = frame_provider(base_url);
        let mut model = Model::from_spec(FRAME_MODEL).unwrap();
        model.use_developer_message = true;
        model.thinking_fields = Some(Box::new(ThinkingFields {
            levels: [
                (
                    Effort::Low,
                    json!({"reasoning":{"effort":"low","summary":"detailed"}})
                        .as_object()
                        .unwrap()
                        .clone(),
                ),
                (Effort::High, fragment.as_object().unwrap().clone()),
            ]
            .into(),
            ..Default::default()
        }));
        let frame = ReasoningFrame {
            id: MakiId::generate(),
            model: model.spec(),
            effort: Effort::Low,
        };
        let (tx, _rx) = unbounded_channel();
        let opts = RequestOptions {
            thinking: ThinkingConfig::Effort(Effort::High),
            fast: false,
        };
        assert_eq!(provider.configuration_effort(&model, opts), expected);
        provider
            .stream_message_with_reasoning_frame(
                &model,
                &[frame_user(frame.id, Effort::High)],
                FRAME_PROMPT,
                &json!([]),
                &tx,
                opts,
                None,
                expected.map(|_| &frame),
            )
            .await
            .unwrap();
        let body = requests.lock().unwrap()[0].json();
        if expected.is_some() {
            assert_eq!(
                body["reasoning"],
                json!({"effort":"low","summary":"detailed"})
            );
            assert_eq!(body["input"][1]["type"], CONFIGURATION_UPDATE);
        } else {
            for (key, value) in fragment.as_object().unwrap() {
                assert_eq!(&body[key], value);
            }
            assert_eq!(body["input"][1]["role"], "user");
        }
    }

    #[test_case(FRAME_MODEL, true ; "matching_model")]
    #[test_case("responses/gpt-6.1-sol", false ; "other_model")]
    #[tokio::test]
    async fn reasoning_frame_filters_model_and_message_boundaries(spec: &str, supported: bool) {
        const SCRIPT: &[Canned] = &[COMPLETE; 2];
        let (base_url, requests) = serve(SCRIPT);
        let provider = frame_provider(base_url);
        let model = Model::from_spec(spec).unwrap();
        let frame = ReasoningFrame {
            id: MakiId::generate(),
            model: model.spec(),
            effort: Effort::Low,
        };
        let mut late = Message::user(FRAME_USER_TEXT.to_owned());
        late.content.push(ContentBlock::ReasoningEffort {
            frame: frame.id,
            effort: Effort::High,
        });
        let mut assistant = frame_user(frame.id, Effort::High);
        assistant.role = Role::Assistant;
        let messages = [
            frame_user(MakiId::generate(), Effort::High),
            late,
            assistant,
            frame_user(frame.id, Effort::High),
        ];
        let (tx, _rx) = unbounded_channel();
        for current in [None, Some(&frame)] {
            provider
                .stream_message_with_reasoning_frame(
                    &model,
                    &messages,
                    FRAME_PROMPT,
                    &json!([]),
                    &tx,
                    RequestOptions::default(),
                    None,
                    current,
                )
                .await
                .unwrap();
        }
        let requests = requests.lock().unwrap();
        let no_frame = requests[0].json();
        if supported {
            assert!(no_frame.get("reasoning").is_none());
        }
        assert!(
            !no_frame["input"]
                .as_array()
                .unwrap()
                .iter()
                .any(|item| item["type"] == CONFIGURATION_UPDATE)
        );
        let with_frame = requests[1].json();
        assert_eq!(
            with_frame["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == CONFIGURATION_UPDATE)
                .count(),
            usize::from(supported)
        );
        if !supported {
            assert_eq!(with_frame, no_frame);
        }
    }

    struct ReasoningHook(Option<&'static str>);

    impl super::super::codec::BodyHook for ReasoningHook {
        fn call<'a>(
            &'a self,
            mut body: Value,
            ctx: &super::super::codec::RequestCtx<'_>,
        ) -> BoxFuture<'a, Result<Value, AgentError>> {
            assert_eq!(ctx.opts.thinking, ThinkingConfig::Effort(Effort::High));
            assert_eq!(
                body["tools"][0]["description"],
                TOOL_WITH_EMPTY_ARGS_EXAMPLE
            );
            assert!(body["tools"][0].get("input_examples").is_none());
            body["metadata"] = json!({"source": "hook"});
            if let Some(effort) = self.0 {
                body["reasoning"]["effort"] = json!(effort);
            }
            Box::pin(async move { Ok(body) })
        }
    }

    #[test_case(None, "low", true, true ; "developer_message")]
    #[test_case(None, "low", true, false ; "instructions")]
    #[test_case(Some("medium"), "medium", false, true ; "rewritten_reasoning")]
    #[tokio::test]
    async fn reasoning_frame_preserves_hook_options(
        change: Option<&'static str>,
        effort: &str,
        replay: bool,
        developer: bool,
    ) {
        const SCRIPT: &[Canned] = &[COMPLETE];
        let (base_url, requests) = serve(SCRIPT);
        let provider =
            frame_provider(base_url).with_body_hook(Some(Arc::new(ReasoningHook(change))));
        let mut model = Model::from_spec(FRAME_MODEL).unwrap();
        model.use_developer_message = developer;
        let frame = ReasoningFrame {
            id: MakiId::generate(),
            model: model.spec(),
            effort: Effort::Low,
        };
        let (tx, _rx) = unbounded_channel();
        provider
            .stream_message_with_reasoning_frame(
                &model,
                &[frame_user(frame.id, Effort::High)],
                FRAME_PROMPT,
                &json!([{"name": TOOL_NAME, "description": TOOL_DESCRIPTION, "input_examples": [{}]}]),
                &tx,
                RequestOptions {
                    thinking: ThinkingConfig::Effort(Effort::High),
                    fast: false,
                },
                None,
                Some(&frame),
            )
            .await
            .unwrap();
        let body = requests.lock().unwrap()[0].json();
        assert_eq!(body["metadata"]["source"], "hook");
        assert_eq!(
            body["tools"][0]["description"],
            TOOL_WITH_EMPTY_ARGS_EXAMPLE
        );
        assert!(body["tools"][0].get("input_examples").is_none());
        assert_eq!(body["reasoning"]["effort"], effort);
        assert_eq!(body["input"][0]["role"] == "developer", developer);
        assert_eq!(body.get("instructions").is_none(), developer);
        assert_eq!(
            body["input"][usize::from(developer)]["type"] == CONFIGURATION_UPDATE,
            replay
        );
    }

    #[test]
    fn convert_input_replays_past_reasoning() {
        let assistant = |reasoning_id: Option<String>| Message {
            role: Role::Assistant,
            content: vec![
                ContentBlock::Thinking {
                    thinking: "weighing it".to_string(),
                    signature: None,
                    duration_ms: None,
                    reasoning_id,
                },
                ContentBlock::Text {
                    text: "answer".to_string(),
                },
            ]
            .into(),
            ..Default::default()
        };
        let messages = [Message::user("hello".to_string()), assistant(None)];

        let items = convert_input(&messages, true, None, None);

        assert_eq!(items[1]["type"], "reasoning");
        assert_eq!(items[1]["summary"], json!([]));
        assert_eq!(items[1]["content"][0]["type"], "reasoning_text");
        assert_eq!(items[1]["content"][0]["text"], "weighing it");
        assert!(items[1].get("id").is_none());
        assert_eq!(items[2]["type"], "message");
        assert_eq!(items[2]["role"], "assistant");
        assert_eq!(items[2]["content"][0]["text"], "answer");

        let dropped = convert_input(&messages, false, None, None);
        assert_eq!(dropped[1]["type"], "message");
        assert_eq!(dropped[1]["role"], "assistant");

        let with_id = [
            Message::user("hello".to_string()),
            assistant(Some("rs_1".to_string())),
        ];
        let input = convert_input(&with_id, true, None, None);
        assert_eq!(input[1]["id"], "rs_1");
    }

    #[test]
    fn convert_input_blank_tool_result_gets_marker() {
        let messages = vec![Message {
            role: Role::User,
            content: vec![ContentBlock::tool_result("tc_1", "", false)].into(),
            ..Default::default()
        }];

        let input = convert_input(&messages, false, None, None);
        assert_eq!(input[0]["type"], "function_call_output");
        assert_eq!(input[0]["output"], crate::types::EMPTY_RESPONSE_MARKER);
    }

    #[tokio::test]
    async fn parse_sse_reasoning_text_delta() {
        let sse = "\
event: response.output_item.added\n\
data: {\"output_index\":0,\"item\":{\"id\":\"rs_1\",\"type\":\"reasoning\",\"summary\":[],\"content\":[],\"encrypted_content\":\"\",\"status\":\"in_progress\"}}\n\
\n\
event: response.reasoning_text.delta\n\
data: {\"delta\":\"Let me think\"}\n\
\n\
event: response.reasoning_text.delta\n\
data: {\"delta\":\" about this\"}\n\
\n\
event: response.output_item.added\n\
data: {\"output_index\":1,\"item\":{\"id\":\"msg_1\",\"type\":\"message\",\"status\":\"in_progress\",\"content\":[],\"role\":\"assistant\"}}\n\
\n\
event: response.output_text.delta\n\
data: {\"delta\":\"Hello world\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":100,\"output_tokens\":20,\"input_tokens_details\":{\"cached_tokens\":10},\"output_tokens_details\":{\"reasoning_tokens\":5}}}}\n\
\n";

        let (resp, events) = run_sse(sse).await;
        let resp = resp.unwrap();

        assert_eq!(resp.usage.input, 90);
        assert_eq!(resp.usage.output, 20);
        assert_eq!(resp.usage.cache_read, 10);

        assert_eq!(resp.message.content.len(), 2);
        assert!(
            matches!(&resp.message.content[0], ContentBlock::Thinking { thinking, reasoning_id, .. } if thinking == "Let me think about this" && reasoning_id.as_deref() == Some("rs_1"))
        );
        assert!(
            matches!(&resp.message.content[1], ContentBlock::Text { text } if text == "Hello world")
        );

        let thinking_deltas: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::ThinkingDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thinking_deltas, vec!["Let me think", " about this"]);

        let text_deltas: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text_deltas, vec!["Hello world"]);
    }

    #[tokio::test]
    async fn parse_sse_reasoning_summary_text_delta() {
        let sse = "\
event: response.reasoning_summary_text.delta\n\
data: {\"delta\":\"Summary part\"}\n\
\n\
event: response.output_text.delta\n\
data: {\"delta\":\"Answer\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n\
\n";

        let (resp, events) = run_sse(sse).await;
        let resp = resp.unwrap();

        assert!(
            matches!(&resp.message.content[0], ContentBlock::Thinking { thinking, .. } if thinking == "Summary part")
        );

        let thinking_deltas: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::ThinkingDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(thinking_deltas, vec!["Summary part"]);
    }

    #[tokio::test]
    async fn parse_sse_reasoning_only_no_text() {
        let sse = "\
event: response.reasoning_text.delta\n\
data: {\"delta\":\"Thinking only\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5,\"output_tokens_details\":{\"reasoning_tokens\":5}}}}\n\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();

        assert_eq!(resp.message.content.len(), 1);
        assert!(
            matches!(&resp.message.content[0], ContentBlock::Thinking { thinking, .. } if thinking == "Thinking only")
        );
        assert_eq!(resp.usage.output, 5);
    }

    #[tokio::test]
    async fn parse_sse_malformed_tool_json_keeps_the_error_for_dispatch() {
        let sse = "\
event: response.output_item.added\n\
data: {\"output_index\":0,\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"bash\"}}\n\
\n\
event: response.function_call_arguments.delta\n\
data: {\"delta\":\"{broken\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();
        let tools: Vec<_> = resp.message.tool_uses_with_input_errors().collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].1, "bash");
        assert_eq!(*tools[0].2, Value::Object(Default::default()));
        assert!(
            tools[0].3.is_some_and(|e| e.contains("line 1")),
            "input error: {:?}",
            tools[0].3
        );
    }

    // llama.cpp's /v1/responses endpoint omits output_index in SSE events
    // (see https://github.com/ggml-org/llama.cpp/issues/20607)

    #[tokio::test]
    async fn parse_sse_tool_call_without_output_index() {
        let sse = "\
event: response.output_item.added\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"bash\"}}\n\
\n\
event: response.function_call_arguments.delta\n\
data: {\"delta\":\"{\\\"command\\\": \\\"ls\\\"}\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();

        let tools: Vec<_> = resp.message.tool_uses().collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].0, "c1");
        assert_eq!(tools[0].1, "bash");
        assert_eq!(tools[0].2["command"], "ls");
        assert_eq!(resp.stop_reason, Some(StopReason::ToolUse));
    }

    #[tokio::test]
    async fn parse_sse_sequential_tool_calls_without_output_index() {
        // Simulates llama.cpp streaming two sequential tool calls without output_index
        let sse = "\
event: response.output_item.added\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"bash\"}}\n\
\n\
event: response.function_call_arguments.delta\n\
data: {\"delta\":\"{\\\"command\\\": \\\"ls\\\"}\"}\n\
\n\
event: response.output_item.done\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"bash\",\"arguments\":\"{\\\"command\\\": \\\"ls\\\"}\"}}\n\
\n\
event: response.output_item.added\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c2\",\"name\":\"read\"}}\n\
\n\
event: response.function_call_arguments.delta\n\
data: {\"delta\":\"{\\\"path\\\": \\\"/tmp\\\"}\"}\n\
\n\
event: response.output_item.done\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c2\",\"name\":\"read\",\"arguments\":\"{\\\"path\\\": \\\"/tmp\\\"}\"}}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();

        let tools: Vec<_> = resp.message.tool_uses().collect();
        assert_eq!(tools.len(), 2);
        assert_eq!((tools[0].0, tools[0].1), ("c1", "bash"));
        assert_eq!(tools[0].2["command"], "ls");
        assert_eq!((tools[1].0, tools[1].1), ("c2", "read"));
        assert_eq!(tools[1].2["path"], "/tmp");
    }

    #[tokio::test]
    async fn parse_sse_tool_done_without_output_index_updates_last_acc() {
        // done event without output_index should update the last accumulator
        let sse = "\
event: response.output_item.added\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"glob\"}}\n\
\n\
event: response.function_call_arguments.delta\n\
data: {\"delta\":\"{\\\"pattern\\\": \\\"*.rs\\\"}\"}\n\
\n\
event: response.output_item.done\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"glob\",\"arguments\":\"{\\\"pattern\\\": \\\"*.rs\\\", \\\"path\\\": \\\"src\\\"}\"}}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}\n\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();

        let tools: Vec<_> = resp.message.tool_uses().collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].1, "glob");
        assert_eq!(tools[0].2["pattern"], "*.rs");
        assert_eq!(tools[0].2["path"], "src");
    }

    #[tokio::test]
    async fn parse_sse_prompt_progress_events() {
        let sse = "\
event: response.in_progress\n\
data: {\"prompt_progress\":{\"processed\":100,\"total\":1000,\"cache\":50}}\n\
\n\
event: response.in_progress\n\
data: {\"prompt_progress\":{\"processed\":500,\"total\":1000,\"cache\":50}}\n\
\n\
event: response.output_text.delta\n\
data: {\"delta\":\"Hello\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":100,\"output_tokens\":10}}}\n\
\n";

        let (_resp, events) = run_sse(sse).await;

        let progress: Vec<_> = events
            .iter()
            .filter_map(|e| match e {
                ProviderEvent::PromptProgress {
                    processed,
                    total,
                    cache,
                } => Some((*processed, *total, *cache)),
                _ => None,
            })
            .collect();
        assert_eq!(progress, vec![(100, 1000, 50), (500, 1000, 50)]);
    }

    #[tokio::test]
    async fn parse_sse_done_arguments_as_json_object() {
        let sse = "\
event: response.output_item.added\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"read\"}}\n\
\n\
event: response.output_item.done\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"read\",\"arguments\":{\"path\":\"/tmp/file.txt\"}}}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}
\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();

        let tools: Vec<_> = resp.message.tool_uses().collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].1, "read");
        assert_eq!(tools[0].2["path"], "/tmp/file.txt");
    }

    #[tokio::test]
    async fn parse_sse_reasoning_summary_part_added() {
        let sse = "\
event: response.reasoning_summary_part.added\n\
data: {\"id\":\"sp_1\"}\n\
\n\
event: response.reasoning_summary_text.delta\n\
data: {\"delta\":\"First part\"}\n\
\n\
event: response.reasoning_summary_part.added\n\
data: {\"id\":\"sp_2\"}\n\
\n\
event: response.reasoning_summary_text.delta\n\
data: {\"delta\":\"Second part\"}\n\
\n\
event: response.output_text.delta\n\
data: {\"delta\":\"Answer\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":10,\"output_tokens\":5}}}\n\
\n";

        let (resp, events) = run_sse(sse).await;
        let resp = resp.unwrap();
        let thinking = events
            .iter()
            .filter_map(|event| match event {
                ProviderEvent::ThinkingDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<String>();

        const EXPECTED: &str = "First part\n\nSecond part";
        assert_eq!(thinking, EXPECTED);
        assert!(
            matches!(&resp.message.content[0], ContentBlock::Thinking { thinking, .. } if thinking == EXPECTED)
        );
    }

    #[tokio::test]
    async fn parse_sse_delta_arguments_as_json_object() {
        let sse = "\
event: response.output_item.added\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"grep\"}}\n\
\n\
event: response.function_call_arguments.delta\n\
data: {\"delta\":{\"pattern\":\"TODO\",\"path\":\"src\"}}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}
\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();

        let tools: Vec<_> = resp.message.tool_uses().collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].1, "grep");
        assert_eq!(tools[0].2["pattern"], "TODO");
        assert_eq!(tools[0].2["path"], "src");
    }

    #[tokio::test]
    async fn parse_sse_done_object_args_overrides_empty_delta() {
        let sse = "\
event: response.output_item.added\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"edit\"}}\n\
\n\
event: response.output_item.done\n\
data: {\"item\":{\"type\":\"function_call\",\"call_id\":\"c1\",\"name\":\"edit\",\"arguments\":{\"path\":\"foo.rs\",\"old_string\":\"a\",\"new_string\":\"b\"}}}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":5,\"output_tokens\":3}}}
\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();

        let tools: Vec<_> = resp.message.tool_uses().collect();
        assert_eq!(tools.len(), 1);
        assert_eq!(tools[0].1, "edit");
        assert_eq!(tools[0].2["path"], "foo.rs");
        assert_eq!(tools[0].2["old_string"], "a");
        assert_eq!(tools[0].2["new_string"], "b");
    }

    #[tokio::test]
    async fn parse_sse_no_reasoning_tokens_in_usage() {
        let sse = "\
event: response.output_text.delta\n\
data: {\"delta\":\"Hello\"}\n\
\n\
event: response.completed\n\
data: {\"response\":{\"status\":\"completed\",\"usage\":{\"input_tokens\":100,\"output_tokens\":10,\"input_tokens_details\":{\"cached_tokens\":40}}}}\n\
\n";

        let (resp, _) = run_sse(sse).await;
        let resp = resp.unwrap();

        assert_eq!(resp.usage.input, 60);
        assert_eq!(resp.usage.output, 10);
        assert_eq!(resp.usage.cache_read, 40);
    }

    #[test_case(ThinkingConfig::Adaptive, "gpt-5.3-codex", "medium" ; "adaptive_codex")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Minimal), "gpt-5.3-codex", "low" ; "minimal_snaps_to_low_on_codex")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Low), "gpt-5.3-codex", "low" ; "low_codex")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Medium), "gpt-5.3-codex", "medium" ; "medium_codex")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::High), "gpt-5.3-codex", "high" ; "high_codex")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::XHigh), "gpt-5.3-codex", "xhigh" ; "xhigh_codex")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Max), "gpt-5.3-codex", "xhigh" ; "max_snaps_to_xhigh_on_codex")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::XHigh), "gpt-5.1-codex", "high" ; "xhigh_snaps_to_high_on_5_1")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::XHigh), "gpt-5.1-codex-max", "xhigh" ; "xhigh_passes_through_on_5_1_max")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Minimal), "gpt-5.5", "minimal" ; "minimal_passes_through_on_5_5")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Max), "gpt-5.5", "xhigh" ; "max_snaps_to_xhigh_on_5_5")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Minimal), "gpt-5.6-sol", "minimal" ; "minimal_passes_through_on_5_6_sol")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Max), "gpt-5.6-sol", "max" ; "max_passes_through_on_5_6_sol")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Max), "gpt-5.6-terra", "max" ; "max_passes_through_on_5_6_terra")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Max), "gpt-5.6-luna", "max" ; "max_passes_through_on_5_6_luna")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Max), "gpt-6-sol", "max" ; "max_passes_through_on_6_sol")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Minimal), "gpt-6-sol", "low" ; "minimal_snaps_to_low_on_6_sol")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Max), "gpt-6-luna", "max" ; "max_passes_through_on_6_luna")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Minimal), "gpt-6-luna", "low" ; "minimal_snaps_to_low_on_6_luna")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Max), "gpt-6-astra", "max" ; "max_passes_through_on_6_astra")]
    #[test_case(ThinkingConfig::Effort(crate::Effort::Minimal), "gpt-6-astra", "low" ; "minimal_snaps_to_low_on_6_astra")]
    #[test_case(ThinkingConfig::Adaptive, "gpt-6-astra", "medium" ; "adaptive_on_6_astra")]
    fn responses_reasoning_uses_responses_effort_object(
        thinking: ThinkingConfig,
        model_id: &str,
        expected: &str,
    ) {
        let model = Model::from_spec(&format!("responses/{model_id}")).unwrap();
        let mut body = json!({});
        let dialect = responses_dialect(&model.id, None);
        apply_responses_reasoning(&mut body, thinking, &model, &dialect);
        assert_eq!(body["reasoning"]["effort"], expected);
    }

    #[test_case("gpt-5.3-codex")]
    #[test_case("gpt-6-sol")]
    #[test_case("gpt-6-luna")]
    #[test_case("gpt-6-astra")]
    fn responses_reasoning_omits_effort_when_disabled(model_id: &str) {
        let model = Model::from_spec(&format!("responses/{model_id}")).unwrap();
        let mut body = json!({});
        let dialect = responses_dialect(&model.id, None);
        apply_responses_reasoning(&mut body, ThinkingConfig::Off, &model, &dialect);
        assert!(body.get("reasoning").is_none());
    }

    #[test_case("gpt-5.5")]
    #[test_case("gpt-5.6-luna")]
    #[test_case("gpt-5.6-terra")]
    #[test_case("gpt-5.6-sol")]
    fn responses_reasoning_sends_none_when_disabled(model_id: &str) {
        let model = Model::from_spec(&format!("responses/{model_id}")).unwrap();
        let mut body = json!({});
        let dialect = responses_dialect(&model.id, None);
        apply_responses_reasoning(&mut body, ThinkingConfig::Off, &model, &dialect);
        assert_eq!(body["reasoning"]["effort"], "none");
        assert!(body["reasoning"].get("summary").is_none());
    }

    #[test]
    fn responses_fast_sets_service_tier() {
        let mut body = json!({});
        apply_responses_fast(&mut body, true);
        assert_eq!(body["service_tier"], SERVICE_TIER_FAST);
    }

    #[test]
    fn responses_fast_off_leaves_tier_to_the_project_default() {
        let mut body = json!({});
        apply_responses_fast(&mut body, false);
        assert!(body.get("service_tier").is_none());
    }

    #[test_case(true, Some(SERVICE_TIER_FAST) ; "fast_on_sends_the_tier")]
    #[test_case(false, None ; "fast_off_omits_the_tier")]
    #[tokio::test]
    async fn responses_stream_carries_service_tier_only_when_fast(
        fast: bool,
        expected: Option<&str>,
    ) {
        use crate::test_support::{Canned, serve};
        use std::sync::{Arc, Mutex};

        const PROMPT: &str = "hi";
        const MISSING_TIER: &str = "service_tier did not match the fast flag on the wire";
        const SCRIPT: &[Canned] = &[Canned::json(401, r#"{"error":{"message":"no"}}"#)];

        let (base_url, requests) = serve(SCRIPT);
        let auth = crate::providers::ResolvedAuth::bearer("responses", "sk-fast")
            .unwrap()
            .with_base_url(Some(base_url));
        let provider = ResponsesProvider::new(
            "responses".to_string(),
            None,
            Arc::new(Mutex::new(auth)),
            Timeouts::default(),
        );
        let model = Model::from_spec("responses/gpt-6.1-sol").unwrap();
        let (tx, _rx) = unbounded_channel();
        let opts = RequestOptions {
            fast,
            ..Default::default()
        };
        let _ = provider
            .stream_message(
                &model,
                &[Message::user(PROMPT.to_owned())],
                "",
                &json!([]),
                &tx,
                opts,
                None,
            )
            .await;

        let recorded = requests.lock().unwrap();
        let [request] = recorded.as_slice() else {
            panic!("{MISSING_TIER}");
        };
        assert_eq!(
            request.json()["service_tier"].as_str(),
            expected,
            "{MISSING_TIER}"
        );
    }

    #[test_case("invalid" ; "invalid_json")]
    #[test_case(r#"{"error":"denied"}"# ; "missing_list")]
    #[test_case(r#"{"data":{}}"# ; "wrong_shape")]
    #[test_case(r#"{"models":[{}, {"id":" "}]}"# ; "no_usable_rows")]
    fn responses_discovery_rejects_invalid_lists(text: &str) {
        assert!(parse_model_list(text).is_err());
    }

    #[test_case(r#"{"data":[]}"#, &[] ; "empty_catalogue")]
    #[test_case(r#"{"models":[{"slug":"b"},{},{"id":"a"}]}"#, &["a", "b"] ; "sorted_models")]
    #[test_case(r#"{"data":[{"id":"a"}]}"#, &["a"] ; "data")]
    fn responses_discovery_accepts_valid_lists(text: &str, ids: &[&str]) {
        let models = parse_model_list(text).unwrap();
        assert_eq!(
            models.iter().map(|m| m.id.as_str()).collect::<Vec<_>>(),
            ids
        );
    }

    #[test_case(json!({"modalities":{"input":["text","image","audio"]}}), Some(true), Some(true); "all")]
    #[test_case(json!({"input_modalities":["text","audio"]}), Some(false), Some(true); "audio_without_image")]
    #[test_case(json!({"modalities":{"input":["text","image"]},"input_modalities":["audio"]}), Some(true), Some(false); "nested_first")]
    #[test_case(json!({"modalities":{"input":["text"]}}), Some(false), Some(false); "text_only")]
    #[test_case(json!({"modalities":{"input":"audio"}}), None, None; "invalid")]
    #[test_case(json!({}), None, None; "unknown")]
    fn discovered_inputs_survive_cache(mut row: Value, vision: Option<bool>, audio: Option<bool>) {
        row["id"] = json!("group/gpt-astra");
        let info = parse_model_info(&row).unwrap();
        let cached: ModelInfo =
            serde_json::from_value(serde_json::to_value(info).unwrap()).unwrap();
        assert_eq!(
            (cached.supports_vision, cached.supports_audio),
            (vision, audio)
        );
        assert!(cached.extra.is_none());
    }

    #[test_case(AudioMediaType::Wav, "audio/wav"; "wav")]
    #[test_case(AudioMediaType::Mp3, "audio/mpeg"; "mp3")]
    #[test_case(AudioMediaType::M4a, "audio/mp4"; "m4a")]
    #[test_case(AudioMediaType::Webm, "audio/webm"; "webm")]
    #[test_case(AudioMediaType::Ogg, "audio/ogg"; "ogg")]
    fn audio_tool_output_on_wire(media_type: AudioMediaType, mime: &str) {
        const PAYLOAD: &str = "YXVkaW8=";
        const CAPTION: &str = "[audio: clip]";
        let message = Message {
            role: Role::User,
            content: vec![
                ContentBlock::tool_result("read-1", CAPTION, false),
                ContentBlock::Audio {
                    source: AudioSource::new(media_type, PAYLOAD.into(), 1000),
                },
            ]
            .into(),
            ..Default::default()
        };
        let restored: Message =
            serde_json::from_value(serde_json::to_value(&message).unwrap()).unwrap();
        assert_eq!(restored.content, message.content);
        assert!(!format!("{restored:?}").contains(PAYLOAD));
        let items = convert_input(&[restored], false, None, None);
        assert_eq!(
            items,
            [
                json!({"type":"function_call_output", "call_id":"read-1", "output":CAPTION}),
                json!({"type":"message","role":"user","content":[{"type":"input_audio", "audio_url":format!("data:{mime};base64,{PAYLOAD}")}]}),
            ]
        );
    }

    #[test]
    fn changed_audio_prefix_forces_full_replay() {
        const BASE: &str = "test";
        let mut body = json!({"input":[{"role":"user","content":[{"type":"input_audio","audio_url":"data:audio/wav;base64,YQ=="}]}]});
        let (prefix, _) = InputPrefix::prepare(&mut body, BASE, [None, None], None).unwrap();
        let reply = Message {
            role: Role::Assistant,
            ..Message::user("heard".into())
        };
        let previous = prefix.finish("resp_1".into(), &reply, false).unwrap();
        let input = body["input"].as_array_mut().unwrap();
        input.extend(convert_input(
            &[reply, Message::user("again".into())],
            false,
            None,
            None,
        ));
        let mut same = body.clone();
        assert!(
            InputPrefix::prepare(&mut same, BASE, [Some(&previous), None], None)
                .unwrap()
                .1
                .is_some()
        );
        body["input"][0]["content"][0] = json!({"type":"input_text", "text":"audio omitted"});
        let original = body.clone();
        assert!(
            InputPrefix::prepare(&mut body, BASE, [Some(&previous), None], None)
                .unwrap()
                .1
                .is_none()
        );
        assert_eq!(body, original);
    }

    #[test]
    fn parse_model_info_extracts_reasoning_levels() {
        let raw = json!({
            "id": "custom-thinking-model",
            "context_length": 128000,
            "max_tokens": 16000,
            "supported_reasoning_levels": [
                {"effort": "low"},
                {"effort": "high"},
                {"effort": "none"}
            ]
        });
        let info = parse_model_info(&raw).expect("parses model info");
        assert_eq!(info.id, "custom-thinking-model");
        assert_eq!(info.supports_thinking, Some(true));
        let effort = info.effort.expect("has effort");
        assert_eq!(
            effort.supported,
            vec![crate::Effort::Low, crate::Effort::High]
        );
        assert_eq!(effort.send_off, Some(true));
    }

    #[test]
    fn parse_model_info_curl_magpie_sample() {
        let grok = json!({
            "context_length": 500000,
            "context_window": 500000,
            "id": "group/grok-4.7",
            "max_input_tokens": 500000,
            "max_output_tokens": 500000,
            "modalities": {"input": ["text", "image"]},
            "reasoning": true,
            "reasoning_levels": ["low", "medium", "high", "xhigh"],
            "supported_reasoning_levels": [
                {"effort": "low"},
                {"effort": "medium"},
                {"effort": "high"},
                {"effort": "xhigh"}
            ]
        });
        let info = parse_model_info(&grok).expect("parses grok-4.7");
        assert_eq!(info.id, "group/grok-4.7");
        assert_eq!(info.context_window, Some(500000));
        assert_eq!(info.max_output_tokens, Some(500000));
        assert_eq!(info.supports_vision, Some(true));
        assert_eq!(info.supports_thinking, Some(true));
        let effort = info.effort.expect("has effort");
        assert_eq!(
            effort.supported,
            vec![
                crate::Effort::Low,
                crate::Effort::Medium,
                crate::Effort::High,
                crate::Effort::XHigh
            ]
        );

        let composer = json!({
            "id": "cursor/composer-2.5-fast",
            "reasoning": false,
            "reasoning_levels": [],
            "supported_reasoning_levels": []
        });
        let info = parse_model_info(&composer).expect("parses composer");
        assert_eq!(info.supports_thinking, Some(false));
        assert!(info.effort.is_none());
        assert_eq!(info.supports_fast, None);

        let codex = json!({
            "id": "codex/gpt-6.1-sol",
            "context_length": 400000,
            "max_output_tokens": 128000,
            "service_tiers": [
                {"id": "priority", "name": "Fast"}
            ]
        });
        let info = parse_model_info(&codex).expect("parses codex");
        assert!(info.extra.is_some());
        assert_eq!(info.supports_fast, Some(true));
    }

    #[test_case(r#"{"id":"m","supports_fast":true}"#, Some(true) ; "explicit_support")]
    #[test_case(r#"{"id":"m","pricing":{"fast":{}}}"#, Some(true) ; "legacy_fast_tier")]
    #[test_case(r#"{"id":"m","service_tiers":[{"id":"fast"}]}"#, Some(true) ; "fast_tier")]
    #[test_case(r#"{"id":"m","service_tiers":[{"id":"priority"}]}"#, Some(true) ; "priority_tier")]
    #[test_case(r#"{"id":"m","service_tiers":[{"id":"default"}]}"#, None ; "other_tiers_only")]
    #[test_case(r#"{"id":"m"}"#, None ; "no_tiers")]
    fn parse_model_info_derives_fast_support(row: &str, expected: Option<bool>) {
        let info = parse_model_info(&serde_json::from_str(row).unwrap()).expect("parses row");
        assert_eq!(info.supports_fast, expected);
        assert!(info.extra.unwrap().get("pricing").is_none());
    }

    #[test]
    fn parse_model_info_extracts_name_and_display_name() {
        let with_name = json!({
            "id": "gpt-6.1-sol",
            "name": "GPT-6.1 Sol"
        });
        let info = parse_model_info(&with_name).expect("parses model info");
        assert_eq!(info.id, "gpt-6.1-sol");
        assert_eq!(info.name.as_deref(), Some("GPT-6.1 Sol"));

        let with_display_name = json!({
            "id": "claude-opus-4-7",
            "display_name": "Claude Opus 4.7"
        });
        let info = parse_model_info(&with_display_name).expect("parses model info");
        assert_eq!(info.id, "claude-opus-4-7");
        assert_eq!(info.name.as_deref(), Some("Claude Opus 4.7"));

        let without_name = json!({
            "id": "raw-model"
        });
        let info = parse_model_info(&without_name).expect("parses model info");
        assert_eq!(info.id, "raw-model");
        assert_eq!(info.name, None);
    }
}
