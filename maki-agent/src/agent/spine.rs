use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use maki_providers::{ContentBlock, Message, Role, estimate_message_tokens};
use serde_json::{Value, json};

use crate::tools::ToolRegistry;

pub const SCOPE_OPEN_TOOL: &str = "scope_open";
pub const SCOPE_CLOSE_TOOL: &str = "scope_close";
pub const SCOPE_NEXT_TOOL: &str = "scope_next";
pub const TASK_TOOL: &str = "task";

const SCOPE_CLOSED_HEADER: &str = "[Work scope folded — you already completed these steps and closed this scope; intermediate tool calls were hidden to save context. Do not re-verify completed work or call scope_close again.]";
const SCOPE_INPUT: &str = "[The preceding input arrived during the folded scope. Apply it in order and avoid repeating completed work.]";
const SCOPE_EFFORT: &str = "[Reasoning setting changed during the folded scope.]";
const GOAL_KEY: &str = "goal";
const OUTCOME_KEY: &str = "outcome";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScopeToolKind {
    Open,
    Close,
    Next,
}

impl ScopeToolKind {
    pub fn from_name(name: &str) -> Option<Self> {
        match name {
            SCOPE_OPEN_TOOL => Some(Self::Open),
            SCOPE_CLOSE_TOOL => Some(Self::Close),
            SCOPE_NEXT_TOOL => Some(Self::Next),
            _ => None,
        }
    }
}

pub fn is_scope_tool(name: &str) -> bool {
    ScopeToolKind::from_name(name).is_some()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveScope {
    pub open_msg_idx: usize,
    pub open_call_id: String,
    pub goal: String,
    pub started_at_ms: Option<u64>,
    pub started_by_next: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClosedScope {
    pub open_msg_idx: usize,
    /// Message index where this scope stops when compiling.
    /// For `scope_close`, this is the message containing the `ToolResult` (+1 exclusive).
    /// For `scope_next`, this is the assistant message calling `scope_next` (exclusive),
    /// so the `scope_next` turn stays intact as the opening turn of the next scope.
    pub span_end_exclusive: usize,
    /// Message index of the assistant message calling `scope_close` / `scope_next`.
    pub close_msg_idx: usize,
    /// Inclusive message index of the `ToolResult` message for `scope_close` / `scope_next`.
    pub close_result_msg_idx: usize,
    pub open_call_id: String,
    pub close_call_id: String,
    pub goal: String,
    pub outcome: String,
    pub started_at_ms: Option<u64>,
    pub ended_at_ms: Option<u64>,
    pub turn_count: usize,
    pub tool_count: usize,
    pub saved_tokens: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SpineState {
    pub closed: Vec<ClosedScope>,
    pub active: Option<ActiveScope>,
}

struct ScopeResultInfo {
    msg_idx: usize,
    is_error: bool,
    created_at: Option<u64>,
}

impl SpineState {
    pub fn from_messages(messages: &[Message]) -> Self {
        let mut results: HashMap<&str, ScopeResultInfo> = HashMap::new();
        for (msg_idx, msg) in messages.iter().enumerate() {
            if !matches!(msg.role, Role::User) {
                continue;
            }
            for block in &msg.content {
                if let ContentBlock::ToolResult {
                    tool_use_id,
                    is_error,
                    ..
                } = block
                {
                    results.insert(
                        tool_use_id.as_str(),
                        ScopeResultInfo {
                            msg_idx,
                            is_error: *is_error,
                            created_at: msg.created_at,
                        },
                    );
                }
            }
        }

        let mut closed = Vec::new();
        let mut active: Option<ActiveScope> = None;

        for (msg_idx, msg) in messages.iter().enumerate() {
            if !matches!(msg.role, Role::Assistant) {
                continue;
            }
            for (call_id, name, input) in msg.tool_uses() {
                let Some(kind) = ScopeToolKind::from_name(name) else {
                    continue;
                };
                let Some(result) = results.get(call_id) else {
                    continue;
                };
                if result.is_error || result.msg_idx <= msg_idx {
                    continue;
                }
                match kind {
                    ScopeToolKind::Open => {
                        if active.is_none() {
                            active = Some(ActiveScope {
                                open_msg_idx: msg_idx,
                                open_call_id: call_id.to_owned(),
                                goal: string_field(input, GOAL_KEY),
                                started_at_ms: msg.created_at,
                                started_by_next: false,
                            });
                        }
                    }
                    ScopeToolKind::Close => {
                        if let Some(open) = active.take() {
                            let span_end_exclusive = (result.msg_idx + 1).min(messages.len());
                            let outcome = string_field(input, OUTCOME_KEY);
                            let (turn_count, tool_count) =
                                count_scope_work(&messages[open.open_msg_idx..=msg_idx]);
                            let saved_tokens = estimate_saved_tokens(
                                &messages[open.open_msg_idx..span_end_exclusive],
                                &open.open_call_id,
                                &open.goal,
                                &outcome,
                            );
                            closed.push(ClosedScope {
                                open_msg_idx: open.open_msg_idx,
                                span_end_exclusive,
                                close_msg_idx: msg_idx,
                                close_result_msg_idx: result.msg_idx,
                                open_call_id: open.open_call_id,
                                close_call_id: call_id.to_owned(),
                                goal: open.goal,
                                outcome,
                                started_at_ms: open.started_at_ms,
                                ended_at_ms: result.created_at.or(msg.created_at),
                                turn_count,
                                tool_count,
                                saved_tokens,
                            });
                        }
                    }
                    ScopeToolKind::Next => {
                        if let Some(open) = active.take() {
                            let span_end_exclusive = msg_idx;
                            let outcome = string_field(input, OUTCOME_KEY);
                            let next_goal = string_field(input, GOAL_KEY);
                            let (turn_count, tool_count) =
                                count_scope_work(&messages[open.open_msg_idx..msg_idx]);
                            let saved_tokens = estimate_saved_tokens(
                                &messages[open.open_msg_idx..span_end_exclusive],
                                &open.open_call_id,
                                &open.goal,
                                &outcome,
                            );
                            closed.push(ClosedScope {
                                open_msg_idx: open.open_msg_idx,
                                span_end_exclusive,
                                close_msg_idx: msg_idx,
                                close_result_msg_idx: result.msg_idx,
                                open_call_id: open.open_call_id,
                                close_call_id: call_id.to_owned(),
                                goal: open.goal,
                                outcome,
                                started_at_ms: open.started_at_ms,
                                ended_at_ms: msg.created_at,
                                turn_count,
                                tool_count,
                                saved_tokens,
                            });
                            active = Some(ActiveScope {
                                open_msg_idx: msg_idx,
                                open_call_id: call_id.to_owned(),
                                goal: next_goal,
                                started_at_ms: result.created_at.or(msg.created_at),
                                started_by_next: true,
                            });
                        }
                    }
                }
            }
        }

        Self { closed, active }
    }

    pub fn active_scope(&self, registry: &ToolRegistry) -> Option<&ActiveScope> {
        self.active
            .as_ref()
            .filter(|_| registry.has(SCOPE_CLOSE_TOOL))
    }

    pub fn has_open_scope(&self) -> bool {
        self.active.is_some()
    }

    pub fn scope_receipts(&self, messages: &[Message]) -> Vec<String> {
        let Some(active) = &self.active else {
            return Vec::new();
        };
        collect_receipts(&messages[active.open_msg_idx..])
    }

    /// Returns the index range (in `messages`) of the open scope if one exists,
    /// starting at `open_msg_idx`.
    pub fn active_open_msg_idx(&self) -> Option<usize> {
        self.active.as_ref().map(|s| s.open_msg_idx)
    }

    /// Compiles `messages` for sending to the model:
    /// - Messages outside closed scopes pass through unchanged (preserving KV cache prefixes).
    /// - Each closed scope `[open_msg_idx .. span_end_exclusive]` collapses into a synthetic
    ///   `scope_open` + `ToolResult` pair containing only `goal` and `outcome`.
    /// - Replay earlier inputs, context updates, outer notifications and reasoning changes
    ///   in their original order after the pair. The stored transcript stays untouched.
    pub fn compile_for_model(&self, messages: &[Message]) -> Vec<Message> {
        self.model_view(messages).into_owned()
    }

    pub(super) fn model_view<'a>(&self, messages: &'a [Message]) -> Cow<'a, [Message]> {
        if self.closed.is_empty() {
            return Cow::Borrowed(messages);
        }
        let mut compiled = Vec::with_capacity(messages.len());
        let mut cursor = 0;

        for (closed_idx, scope) in self.closed.iter().enumerate() {
            if cursor < scope.open_msg_idx {
                let slice = &messages[cursor..scope.open_msg_idx];
                push_with_stripped_next_thinking(&mut compiled, slice, cursor, closed_idx, self);
            }
            let span = &messages[scope.open_msg_idx..scope.span_end_exclusive];
            let (call_msg, result_msg) =
                collapsed_pair(&scope.open_call_id, &scope.goal, &scope.outcome);
            compiled.push(call_msg);
            compiled.push(result_msg);
            compiled.extend(collect_hoisted(span));
            cursor = scope.span_end_exclusive;
        }

        if cursor < messages.len() {
            let strip_first_thinking = self
                .active
                .as_ref()
                .is_some_and(|a| a.started_by_next && a.open_msg_idx == cursor);
            for (offset, msg) in messages[cursor..].iter().enumerate() {
                if offset == 0 && strip_first_thinking {
                    compiled.push(strip_message_thinking(msg));
                } else {
                    compiled.push(msg.clone());
                }
            }
        }

        Cow::Owned(compiled)
    }
}

fn push_with_stripped_next_thinking(
    out: &mut Vec<Message>,
    slice: &[Message],
    start_idx: usize,
    closed_idx: usize,
    state: &SpineState,
) {
    let starts_at_prev_next = closed_idx > 0
        && state.closed[closed_idx - 1].span_end_exclusive == start_idx
        && state.closed[closed_idx - 1].close_msg_idx == start_idx;
    for (offset, msg) in slice.iter().enumerate() {
        if offset == 0 && starts_at_prev_next {
            out.push(strip_message_thinking(msg));
        } else {
            out.push(msg.clone());
        }
    }
}

fn strip_message_thinking(msg: &Message) -> Message {
    let mut cloned = msg.clone();
    cloned.content.retain(|b| !b.is_thinking());
    cloned
}

fn string_field(input: &Value, key: &str) -> String {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default()
        .to_owned()
}

fn count_scope_work(messages: &[Message]) -> (usize, usize) {
    let mut turn_count = 0;
    let mut tool_count = 0;
    for msg in messages {
        if !matches!(msg.role, Role::Assistant) {
            continue;
        }
        let non_scope_tools = msg
            .tool_uses()
            .filter(|(_, name, _)| !is_scope_tool(name))
            .count();
        let has_text = msg.first_text_content().is_some();
        if non_scope_tools > 0 || has_text {
            turn_count += 1;
        }
        tool_count += non_scope_tools;
    }
    (turn_count, tool_count)
}

fn collect_receipts(messages: &[Message]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for msg in messages {
        for receipt in &msg.receipts {
            if seen.insert(receipt.clone()) {
                out.push(receipt.clone());
            }
        }
    }
    out
}

fn is_scope_input(msg: &Message) -> bool {
    if msg.role != Role::User || msg.is_from_host() || msg.display_text.as_deref() == Some("") {
        return false;
    }
    let mut content = msg.content.as_slice();
    if let [ContentBlock::ReasoningEffort { .. }, rest @ ..] = content {
        content = rest;
    }
    !content.is_empty()
        && content.iter().all(|block| {
            matches!(
                block,
                ContentBlock::Text { .. } | ContentBlock::Image { .. } | ContentBlock::Audio { .. }
            )
        })
}

fn collect_hoisted(span: &[Message]) -> Vec<Message> {
    let inner_receipts: HashSet<&str> = span
        .iter()
        .flat_map(|m| m.receipts.iter().map(String::as_str))
        .collect();
    let mut hoisted = Vec::new();
    for msg in span {
        if is_scope_input(msg) {
            let mut input = msg.clone();
            input.content.push(ContentBlock::Text {
                text: SCOPE_INPUT.into(),
            });
            hoisted.push(input);
            continue;
        }
        if msg.is_context_update() {
            hoisted.push(msg.clone());
            continue;
        }
        if msg.is_observation() {
            let belongs_to_inner = msg
                .answered()
                .is_some_and(|settled| inner_receipts.contains(settled.task.as_str()));
            if !belongs_to_inner {
                hoisted.push(msg.clone());
                continue;
            }
        }
        if let Some(block @ ContentBlock::ReasoningEffort { frame, .. }) = msg.content.first()
            && msg.reasoning_effort(*frame).is_some()
        {
            let mut update = Message::synthetic(SCOPE_EFFORT.into());
            update.content.insert(0, block.clone());
            hoisted.push(update);
        }
    }
    hoisted
}

fn collapsed_pair(call_id: &str, goal: &str, outcome: &str) -> (Message, Message) {
    let call_msg = Message {
        role: Role::Assistant,
        content: vec![ContentBlock::tool_use(
            call_id,
            SCOPE_OPEN_TOOL,
            json!({ GOAL_KEY: goal }),
        )]
        .into(),
        ..Default::default()
    };
    let body = format!("{SCOPE_CLOSED_HEADER}\nGoal: {goal}\nOutcome: {outcome}");
    let result_msg = Message {
        role: Role::User,
        content: vec![ContentBlock::tool_result(call_id, body, false)].into(),
        ..Default::default()
    };
    (call_msg, result_msg)
}

fn estimate_saved_tokens(span: &[Message], call_id: &str, goal: &str, outcome: &str) -> u32 {
    let raw = estimate_message_tokens(span);
    let (a, u) = collapsed_pair(call_id, goal, outcome);
    let compact = estimate_message_tokens(&[a, u])
        .saturating_add(estimate_message_tokens(&collect_hoisted(span)));
    raw.saturating_sub(compact)
}

#[cfg(test)]
mod tests {
    use maki_providers::{MessageKind, TaskAnswer, TaskEnd, TaskSettled};
    use maki_storage::frame::FactsUpdate;
    use std::sync::Arc;

    use super::*;

    fn tool_call_msg(id: &str, name: &str, input: Value, ts: u64) -> Message {
        Message {
            role: Role::Assistant,
            content: vec![ContentBlock::tool_use(id, name, input)].into(),
            created_at: Some(ts),
            ..Default::default()
        }
    }

    fn tool_result_msg(id: &str, content: &str, is_error: bool, ts: u64) -> Message {
        Message {
            role: Role::User,
            content: vec![ContentBlock::tool_result(id, content, is_error)].into(),
            created_at: Some(ts),
            ..Default::default()
        }
    }

    #[test]
    fn open_scope_compiles_verbatim_and_tracks_active_state() {
        let msgs = vec![
            Message::user("fix tests".into()),
            tool_call_msg("c1", SCOPE_OPEN_TOOL, json!({ "goal": "run tests" }), 1000),
            tool_result_msg("c1", "opened", false, 1001),
            tool_call_msg("c2", "bash", json!({ "command": "cargo test" }), 2000),
            tool_result_msg("c2", "ok", false, 2500),
        ];

        let state = SpineState::from_messages(&msgs);
        assert!(state.closed.is_empty());
        let active = state.active.as_ref().expect("active scope");
        assert_eq!(active.open_msg_idx, 1);
        assert_eq!(active.goal, "run tests");
        assert_eq!(active.started_at_ms, Some(1000));
        assert_eq!(state.compile_for_model(&msgs), msgs);
    }

    #[test]
    fn closed_scope_collapses_while_preserving_prefix_and_hoisting_updates() {
        let ctx_update = Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "<context-update>Plan ended</context-update>".into(),
            }]
            .into(),
            kind: MessageKind::ContextUpdate(Arc::new(FactsUpdate::default())),
            ..Default::default()
        };
        let outer_obs = Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "Outer task Atlas finished".into(),
            }]
            .into(),
            kind: MessageKind::Observation,
            answers: Some(TaskAnswer::Settles(TaskSettled {
                task: "t_outer".into(),
                end: TaskEnd::Finished,
            })),
            ..Default::default()
        };
        let mut inner_bg_result = tool_result_msg("c_bg", "started", false, 2001);
        inner_bg_result.receipts.push("c_bg".into());
        let inner_obs = Message {
            role: Role::User,
            content: vec![ContentBlock::Text {
                text: "Inner bg finished".into(),
            }]
            .into(),
            kind: MessageKind::Observation,
            answers: Some(TaskAnswer::Settles(TaskSettled {
                task: "c_bg".into(),
                end: TaskEnd::Finished,
            })),
            ..Default::default()
        };

        let msgs = vec![
            Message::user("main task".into()),
            tool_call_msg(
                "c_open",
                SCOPE_OPEN_TOOL,
                json!({ "goal": "check api" }),
                1000,
            ),
            tool_result_msg("c_open", "opened", false, 1001),
            tool_call_msg(
                "c_bg",
                "bash",
                json!({ "command": "server", "background": true }),
                2000,
            ),
            inner_bg_result,
            ctx_update.clone(),
            outer_obs.clone(),
            inner_obs,
            tool_call_msg(
                "c_close",
                SCOPE_CLOSE_TOOL,
                json!({ "outcome": "API returns 200" }),
                5000,
            ),
            tool_result_msg("c_close", "closed", false, 5001),
            Message::user("next prompt".into()),
        ];

        let state = SpineState::from_messages(&msgs);
        assert!(state.active.is_none());
        assert_eq!(state.closed.len(), 1);
        let closed = &state.closed[0];
        assert_eq!(closed.goal, "check api");
        assert_eq!(closed.outcome, "API returns 200");
        assert_eq!(closed.turn_count, 1);
        assert_eq!(closed.tool_count, 1);
        assert_eq!(closed.started_at_ms, Some(1000));
        assert_eq!(closed.ended_at_ms, Some(5001));

        let compiled = state.compile_for_model(&msgs);
        assert_eq!(compiled[0], msgs[0]);
        assert!(matches!(
            &compiled[1].content[0],
            ContentBlock::ToolUse { id, name, .. } if id == "c_open" && name == SCOPE_OPEN_TOOL
        ));
        assert!(matches!(
            &compiled[2].content[0],
            ContentBlock::ToolResult { tool_use_id, content, is_error: false, .. }
                if tool_use_id == "c_open"
                    && content.contains(SCOPE_CLOSED_HEADER)
                    && content.contains("you already completed")
                    && content.contains("API returns 200")
        ));
        assert_eq!(compiled[3], ctx_update);
        assert_eq!(compiled[4], outer_obs);
        assert_eq!(compiled[5], msgs[10]);
        assert_eq!(compiled.len(), 6);
    }

    #[test]
    fn scope_next_collapses_previous_and_strips_transition_thinking() {
        let mut next_turn = tool_call_msg(
            "c_next",
            SCOPE_NEXT_TOOL,
            json!({ "outcome": "step 1 ok", "goal": "step 2" }),
            3000,
        );
        next_turn.content.insert(
            0,
            ContentBlock::Thinking {
                thinking: "bound to step 1".into(),
                signature: Some("sig".into()),
                duration_ms: None,
                reasoning_id: Some("rs_1".into()),
            },
        );

        let msgs = vec![
            Message::user("start".into()),
            tool_call_msg("c_open", SCOPE_OPEN_TOOL, json!({ "goal": "step 1" }), 1000),
            tool_result_msg("c_open", "opened", false, 1001),
            tool_call_msg("c_read", "read", json!({ "path": "a.rs" }), 2000),
            tool_result_msg("c_read", &"x".repeat(400), false, 2001),
            next_turn,
            tool_result_msg("c_next", "next opened", false, 3001),
            tool_call_msg("c_edit", "edit", json!({ "path": "b.rs" }), 4000),
            tool_result_msg("c_edit", "edited", false, 4001),
        ];

        let state = SpineState::from_messages(&msgs);
        assert_eq!(state.closed.len(), 1);
        let active = state.active.as_ref().expect("second scope active");
        assert_eq!(active.goal, "step 2");
        assert!(active.started_by_next);

        let compiled = state.compile_for_model(&msgs);
        assert_eq!(compiled.len(), 7);
        assert!(compiled[3].content.iter().all(|b| !b.is_thinking()));
        assert_eq!(compiled[5], msgs[7]);
        assert_eq!(compiled[6], msgs[8]);
    }

    #[test]
    fn an_orphan_result_cannot_close_a_later_scope() {
        let messages = [
            tool_result_msg("close", "orphan", false, 1),
            Message::user("inspect".into()),
            tool_call_msg("open", SCOPE_OPEN_TOOL, json!({"goal": "inspect"}), 2),
            tool_result_msg("open", "opened", false, 3),
            tool_call_msg("close", SCOPE_CLOSE_TOOL, json!({"outcome": "done"}), 4),
        ];
        let spine = SpineState::from_messages(&messages);
        assert!(spine.closed.is_empty());
        assert!(spine.has_open_scope());
    }

    #[test]
    fn failed_scope_calls_do_not_mutate_spine_state() {
        let msgs = vec![
            Message::user("go".into()),
            tool_call_msg(
                "c_err",
                SCOPE_CLOSE_TOOL,
                json!({ "outcome": "oops" }),
                1000,
            ),
            tool_result_msg("c_err", "no scope open", true, 1001),
        ];
        let state = SpineState::from_messages(&msgs);
        assert!(state.active.is_none());
        assert!(state.closed.is_empty());
        assert_eq!(state.compile_for_model(&msgs), msgs);
    }
}
