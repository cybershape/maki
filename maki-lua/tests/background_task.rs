//! Calls that move themselves with `ctx:background()`: the real task plugin
//! asked to run in the background, and the `agent` gate on the move.
//! Model selection inherits the test provider; the session APIs stay real.

#![allow(clippy::disallowed_methods)]

mod common;

use std::iter;
use std::sync::Arc;
use std::sync::mpsc::sync_channel;
use std::thread;

use common::{
    Chat, Parked, WAIT, call_ctx, done_text, exec, next_event, next_task_done, next_task_event,
    poll_until,
};
use maki_agent::permissions::PermissionManager;
use maki_agent::prompt::{PromptId, assemble};
use maki_agent::tools::{
    BackgroundFor, DescriptionContext, ToolAudience, ToolFilter, ToolRegistry,
};
use maki_agent::{
    AgentEvent, CallScope, CancelToken, Cutter, EndReason, Envelope, EventSender,
    PermissionsConfig, SessionMailbox, TaskHome, ToolDoneEvent,
};
use maki_config::{ProjectConfig, ToolOutputLines};
use maki_lua::test_support::{BundledLoad, load_source_as_bundled, runtime, wait_next};
use maki_lua::{
    Interaction, Permission, PluginHost, PluginPermissions, RestoreItem, RestoreReason, UiAction,
};
use maki_providers::{ContentBlock, Effort, Model, ThinkingConfig};
use maki_storage::id::MakiId;
use serde_json::{Value, json};
use tempfile::TempDir;
use test_case::test_case;
use tokio::sync::Mutex as AsyncMutex;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::mpsc::unbounded_channel;

const TASK_PLUGIN: &str = "task";
const GUARDED_PLUGIN: &str = "guarded_tool_test";
const MOVER_PLUGIN: &str = "self_mover_test";
const TASK_TOOL: &str = "task";
const MOVER_TOOL: &str = "self_mover";
const DEADLINE_MOVER_TOOL: &str = "deadline_mover";
const CALL_ID: &str = "toolu_background_task";
const SECOND_CALL_ID: &str = "toolu_background_task_second";
const GUARDED_CALL_ID: &str = "toolu_guarded";
const GUARDED_TOOL: &str = "guarded";
const NAME: &str = "find the answer";
const CODENAME: &str = "Hawk";
const PROMPT: &str = "Find the answer";
const RESULT: &str = "background answer";
const MOVED_RECEIPT: &str = "Subagent Hawk";
const MOVER_RECEIPT: &str = "mover moved";
const MOVER_FINAL: &str = "true: nil";
const DEFAULT_SLOTS: u64 = 8;
const MESSAGE_TOOL: &str = "task_message";
const STOP_TOOL: &str = "task_stop";
const MESSAGE_CALL_ID: &str = "toolu_message";
const MESSAGE: &str = "the user added an IOC, check it too";
const QUEUED: &str = "Message queued for Hawk.";
const INTERRUPTED: &str = "Interrupted Hawk with the message.";
const NOT_RUNNING: &str = "no running background subagent with id";
const INTERRUPT_OPEN: &str = "<parent-interrupt>";
const STEERING_MODEL: &str = "responses/gpt-6.2-sol";
const STEERING_THINKING: ThinkingConfig = ThinkingConfig::Effort(Effort::High);
const FINISHED_TASK: &str = "finished. See its background result.";
const CANCELLED_TASK: &str = "was cancelled.";
const INIT: &str = include_str!("../../plugins/task/init.lua");
const BATCH: &str = include_str!("../../plugins/batch/init.lua");
const BATCH_PLUGIN: &str = "batch";
const BATCH_TOOL: &str = "batch";
const SECOND_NAME: &str = "check the logs";
const SECOND_CODENAME: &str = "Nyx";
const LISTED_TASK: &str = "- task (task ";
const NAMED_SECTION: &str = "## task (task ";
const NESTED_STOPPED: &str = "Stopped. What it did so far arrives later as the result of task ";

// Mirrors of the runtime's wording.
const MOVED_AS_ASKED: &str = "Started in the background as asked";
const AGENT_DENIED: &str = "permission denied: 'agent' not granted";
const TIMED_OUT: &str = "timed out after";
const UNATTENDED: &str = "no one can answer a permission prompt";
const SUBAGENT_SELF_MOVE: &str =
    "background: a subagent's tool call only moves when the user moves it";
const SUBAGENT_TASK_ID: &str = "toolu_subagent";
const NESTED_CALL: &str = "background is ignored for a call inside batch or another tool; \
     call the tool directly to run it in the background";
const NO_LIVE_CHAT: &str = "no live chat";
const BACKGROUND_OFF: &str = "background tasks are turned off here (--background-timeout 0)";

/// A tool only a subagent sees, whose every call needs the user's answer.
const GUARDED_SRC: &str = r#"
maki.api.register_tool({
  name = "guarded",
  description = "needs a yes from the user",
  schema = { type = "object", properties = { target = { type = "string" } } },
  audiences = { "research_sub" },
  permission = "run",
  permission_scopes = "target",
  handler = function()
    return "ran"
  end,
})
"#;

const MOVER_SRC: &str = r#"
local parked
maki.api.register_tool({
  name = "self_mover",
  description = "moves itself to the background",
  schema = { type = "object", properties = {} },
  audiences = { "main" },
  handler = function(_, ctx)
    ctx:on_background(function()
      return "mover moved"
    end)
    local ok, err = ctx:background()
    return tostring(ok) .. ": " .. tostring(err)
  end,
})
maki.api.register_tool({
  name = "deadline_mover",
  description = "moves itself when its deadline passes",
  schema = { type = "object", properties = {} },
  audiences = { "main" },
  handler = function(_, ctx)
    ctx:on_background(function()
      return "mover moved"
    end)
    ctx:set_deadline(0, { expire = "background" })
    maki.async.await(1, function(resume) parked = resume end)
  end,
})
"#;

struct Host {
    reg: Arc<ToolRegistry>,
    host: PluginHost,
    ui: UnboundedReceiver<UiAction>,
}

impl Host {
    fn attached(reg: Arc<ToolRegistry>, mut host: PluginHost) -> Self {
        let ui = host.take_ui_action_rx().unwrap();
        Self { reg, host, ui }
    }

    /// The real task plugin with `background` exposed.
    fn task(reg: Arc<ToolRegistry>) -> Self {
        Self::task_with_slots(reg, DEFAULT_SLOTS)
    }

    fn task_with_slots(reg: Arc<ToolRegistry>, slots: u64) -> Self {
        Self::task_on(reg, Interaction::Tty, slots)
    }

    /// The task plugin under a headless driver (ACP, `-p`): no tabs.
    fn headless_task(reg: Arc<ToolRegistry>) -> Self {
        Self::task_on(reg, Interaction::None, DEFAULT_SLOTS)
    }

    fn task_on(reg: Arc<ToolRegistry>, interaction: Interaction, slots: u64) -> Self {
        let host = PluginHost::start(Arc::clone(&reg), interaction, true).unwrap();
        load_source_as_bundled(
            &host,
            TASK_PLUGIN,
            &task_source(),
            BundledLoad {
                opts: serde_json::Map::from_iter([("max_concurrent".into(), json!(slots))]),
                ..BundledLoad::default()
            },
        )
        .unwrap();
        Self::attached(reg, host)
    }

    fn mover(agent: bool) -> Self {
        let reg = Arc::new(ToolRegistry::new());
        let host = PluginHost::new(Arc::clone(&reg)).unwrap();
        let mut permissions = PluginPermissions::trusted();
        permissions.set(Permission::Agent, agent);
        host.load_source_with_permissions(MOVER_PLUGIN, MOVER_SRC, permissions)
            .unwrap();
        Self::attached(reg, host)
    }

    /// The final reply of the moved call, as its task tab gets it.
    fn task_done(&mut self) -> ToolDoneEvent {
        self.task_dones(&[CALL_ID]).remove(0)
    }

    /// The final replies of {ids}, in that order, whichever ends first.
    fn task_dones(&mut self, ids: &[&str]) -> Vec<ToolDoneEvent> {
        let mut found: Vec<Option<ToolDoneEvent>> = ids.iter().map(|_| None).collect();
        while found.iter().any(Option::is_none) {
            let envelope = next_task_event(&mut self.ui);
            if let (AgentEvent::ToolDone(done), None) = (envelope.event, envelope.subagent)
                && let Some(slot) = ids.iter().position(|id| *id == done.id)
            {
                found[slot] = Some(*done);
            }
        }
        found.into_iter().flatten().collect()
    }

    /// Waits for the moved subagent to ask the user, failing if it ends first.
    fn wait_permission_request(&mut self) {
        loop {
            let envelope = next_task_event(&mut self.ui);
            match (envelope.event, envelope.subagent) {
                (AgentEvent::PermissionRequest { .. }, _) => return,
                (AgentEvent::ToolDone(done), None) if done.id == CALL_ID => {
                    panic!("the task ended without asking: {}", done.output.as_text())
                }
                _ => {}
            }
        }
    }
}

fn task_source() -> String {
    format!(
        r#"
maki.herdr = nil
maki.agent.resolve_model = function() return {{}} end
{INIT}
"#
    )
}

fn task_input() -> Value {
    task_input_named(CODENAME)
}

fn task_input_named(codename: &str) -> Value {
    json!({ "name": codename, "description": NAME, "prompt": PROMPT })
}

/// Sends {MESSAGE} to task {id} as a model call of chat {chat}.
fn message(host: &Host, chat: MakiId, id: &str, interrupt: bool) -> (String, bool) {
    let (_run, run_token) = CancelToken::new();
    let (ctx, _events) = call_ctx(&host.reg, chat, &run_token, MESSAGE_CALL_ID);
    done_text(&exec(
        &host.reg,
        MESSAGE_TOOL,
        json!({ "id": id, "message": MESSAGE, "interrupt": interrupt }),
        &ctx,
    ))
}

fn assert_refused(host: &Host, chat: MakiId, id: &str) {
    let (output, failed) = message(host, chat, id, false);
    assert!(failed && output.starts_with(NOT_RUNNING), "{output}");
}

/// `failed` is false only for a task that finished on its own: the message
/// was merely late, so the note comes back as a plain result. A task that
/// failed, was cancelled or got lost is still reported as an error.
fn assert_ended(host: &Host, chat: MakiId, id: &str, hint: &str, failed: bool) {
    let (output, is_error) = message(host, chat, id, false);
    assert!(
        is_error == failed && output.contains(&format!("{id} {hint}")),
        "is_error {is_error}, want {failed}: {output}"
    );
}

/// The provider stays parked until released, so the receipt coming back at
/// all means the call did not wait for its subagent.
#[test_case(true ; "stop_available")]
#[test_case(false ; "stop_filtered")]
fn a_background_task_returns_a_receipt_and_its_reply_arrives_as_the_notice(offers_stop: bool) {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);

    if !offers_stop {
        ctx.tool_filter = Arc::new(ToolFilter::AllExcept(vec![STOP_TOOL.into()]));
    }

    let result = exec(&host.reg, TASK_TOOL, task_input(), &ctx);

    assert!(result.backgrounded);
    let (receipt, failed) = done_text(&result);
    assert!(!failed, "{receipt}");
    assert!(receipt.starts_with(MOVED_RECEIPT), "{receipt}");
    assert!(receipt.contains(MOVED_AS_ASKED), "{receipt}");
    assert_eq!(receipt.contains(STOP_TOOL), offers_stop);

    parked.wait_started();
    parked.release.send(()).unwrap();
    assert_eq!(done_text(&host.task_done()), (RESULT.to_owned(), false));
    let notices = chat.mailbox.drain();
    assert_eq!(notices.len(), 1);
    let notice = notices[0].first_text_content().unwrap();
    assert!(notice.contains(RESULT), "{notice}");
}

/// A task with no `background` input moves by default: a foreground task
/// holds the model's turn until it finishes, which is almost never what a
/// delegation wants.
#[test]
fn a_task_without_a_background_input_moves_by_default() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);
    let input = json!({ "name": CODENAME, "description": NAME, "prompt": PROMPT });

    let result = exec(&host.reg, TASK_TOOL, input, &ctx);

    assert!(result.backgrounded);
    let (receipt, failed) = done_text(&result);
    assert!(!failed, "{receipt}");
    assert!(receipt.starts_with(MOVED_RECEIPT), "{receipt}");

    parked.wait_started();
    parked.release.send(()).unwrap();
    assert_eq!(done_text(&host.task_done()), (RESULT.to_owned(), false));
}

/// The move comes before the wait for a slot, so a full house does not hold
/// the model's turn. The second task keeps waiting in the background.
#[test]
fn a_background_task_waiting_for_a_slot_returns_its_receipt_at_once() {
    let mut host = Host::task_with_slots(Arc::new(ToolRegistry::new()), 1);
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut first, _first_events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    first.provider = Arc::clone(&parked.provider);
    let (mut second, _second_events) = call_ctx(&host.reg, chat.id, &run_token, SECOND_CALL_ID);
    second.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &first).backgrounded);
    parked.wait_started();

    let reg = Arc::clone(&host.reg);
    let (receipt_tx, receipt_rx) = sync_channel(1);
    let waiter = thread::spawn(move || {
        receipt_tx
            .send(exec(
                &reg,
                TASK_TOOL,
                task_input_named(SECOND_CODENAME),
                &second,
            ))
            .ok();
    });
    let result = receipt_rx
        .recv_timeout(WAIT)
        .expect("the receipt must not wait for a free slot");
    waiter.join().expect("waiter thread");

    assert!(result.backgrounded);
    let (receipt, failed) = done_text(&result);
    assert!(!failed, "{receipt}");
    assert!(
        receipt.starts_with(&format!("Subagent {SECOND_CODENAME}")),
        "{receipt}"
    );
    assert!(parked.started.try_recv().is_err(), "the slot is still held");

    parked.release.send(()).unwrap();
    parked.release.send(()).unwrap();
    for done in host.task_dones(&[CALL_ID, SECOND_CALL_ID]) {
        assert_eq!(done_text(&done), (RESULT.to_owned(), false));
    }
}

/// A ctx session has its own answer channel, so its prompt reaches the user.
/// One opened inside another subagent is denied instead, because the answer
/// would go to the outer one. The subagent dispatches through the global
/// registry, so the tools live there.
#[test_case(false ; "top_level_session_asks_the_user")]
#[test_case(true ; "nested_session_is_denied_as_unattended")]
fn a_subagent_asks_for_permission_only_where_the_answer_comes_back(nested: bool) {
    let reg = Arc::clone(ToolRegistry::global_arc());
    let mut host = Host::task(Arc::clone(&reg));
    host.host.load_source(GUARDED_PLUGIN, GUARDED_SRC).unwrap();
    let chat = Chat::live();
    let project = TempDir::new().unwrap();
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, mut events) = call_ctx(&reg, chat.id, &run_token, CALL_ID);
    // The rest of `Parked` drops here, and without a release sender no turn
    // waits.
    ctx.provider = Parked::with_first_turn(
        RESULT,
        Some(ContentBlock::tool_use(
            GUARDED_CALL_ID,
            GUARDED_TOOL,
            json!({ "target": "x" }),
        )),
    )
    .provider;
    ctx.permissions = Arc::new(PermissionManager::new(
        PermissionsConfig::default(),
        project.path().to_owned(),
        ProjectConfig::discover(project.path()),
        Arc::default(),
    ));
    let (_answer_tx, answer_rx) = unbounded_channel::<String>();
    ctx.user_response_rx = Some(Arc::new(AsyncMutex::new(answer_rx)));
    if nested {
        ctx.task_id = Some(Arc::from(SUBAGENT_TASK_ID));
    }

    let result = exec(&reg, TASK_TOOL, task_input(), &ctx);

    if nested {
        let guarded = next_event(&mut events, |event| match event {
            AgentEvent::ToolDone(done) if done.id == GUARDED_CALL_ID => Some(done),
            _ => None,
        });
        let (reply, failed) = done_text(&guarded);
        assert!(failed && reply.contains(UNATTENDED), "{reply}");
    } else {
        assert!(result.backgrounded);
        host.wait_permission_request();
        host.host
            .event_handle()
            .cancel_plugin_session(chat.id, CALL_ID);
        host.task_done();
    }
}

/// Moving itself makes the result wake the chat, the price of
/// `notify{ wake = true }`, so it takes the same `agent` grant.
#[test_case(true ; "with_agent_it_moves")]
#[test_case(false ; "without_agent_it_stays")]
fn ctx_background_needs_the_agent_permission(agent: bool) {
    let mut host = Host::mover(agent);
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let (ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);

    let result = exec(&host.reg, MOVER_TOOL, json!({}), &ctx);

    assert_eq!(result.backgrounded, agent);
    let (reply, failed) = done_text(&result);
    assert!(!failed, "{reply}");
    if agent {
        assert!(reply.starts_with(MOVER_RECEIPT), "{reply}");
        assert_eq!(
            done_text(&host.task_done()),
            (MOVER_FINAL.to_owned(), false)
        );
    } else {
        assert!(reply.contains(AGENT_DENIED), "{reply}");
        assert!(chat.mailbox.drain().is_empty());
    }
}

/// A deadline that expires to the background is a self-move all the same.
#[test_case(true ; "with_agent_it_moves")]
#[test_case(false ; "without_agent_it_times_out")]
fn a_background_deadline_needs_the_agent_permission(agent: bool) {
    let host = Host::mover(agent);
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let (ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);

    let result = exec(&host.reg, DEADLINE_MOVER_TOOL, json!({}), &ctx);

    assert_eq!(result.backgrounded, agent);
    let (reply, failed) = done_text(&result);
    if agent {
        assert!(reply.starts_with(MOVER_RECEIPT), "{reply}");
    } else {
        assert!(failed && reply.contains(TIMED_OUT), "{reply}");
        assert!(chat.mailbox.unsettled().is_empty());
    }
}

/// A subagent waits for its moved calls, so only the user moves one.
#[test]
fn ctx_background_refuses_a_subagents_call() {
    let host = Host::mover(true);
    let chat = Chat::live();
    let subagent = SessionMailbox::register(MakiId::generate());
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.task_id = Some(Arc::from(SUBAGENT_TASK_ID));
    ctx.mailbox = Some(subagent.clone());

    let result = exec(&host.reg, MOVER_TOOL, json!({}), &ctx);

    assert!(!result.backgrounded);
    assert_eq!(
        done_text(&result),
        (format!("nil: {SUBAGENT_SELF_MOVE}"), false)
    );
    assert!(subagent.unsettled().is_empty());
}

/// A call nested in batch shares the batch's scope but has no id of its own,
/// and the model has to learn to make it a direct call instead.
#[test]
fn ctx_background_refuses_a_call_nested_in_another_tool() {
    let host = Host::mover(true);
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.tool_use_id = None;

    let result = exec(&host.reg, MOVER_TOOL, json!({}), &ctx);

    assert!(!result.backgrounded);
    assert_eq!(done_text(&result), (format!("nil: {NESTED_CALL}"), false));
}

/// A session that is up without a seed runs with background work off, which
/// the model must not read as a missing chat.
#[test_case(false, NO_LIVE_CHAT ; "no_live_chat")]
#[test_case(true, BACKGROUND_OFF ; "background_off")]
fn ctx_background_without_a_seed_names_the_cause(session_up: bool, reason: &str) {
    let host = Host::mover(true);
    let chat = MakiId::generate();
    let _mailbox = session_up.then(|| SessionMailbox::register(chat));
    let (_run, run_token) = CancelToken::new();
    let (ctx, _events) = call_ctx(&host.reg, chat, &run_token, CALL_ID);

    let result = exec(&host.reg, MOVER_TOOL, json!({}), &ctx);

    assert!(!result.backgrounded);
    assert_eq!(done_text(&result), (format!("nil: {reason}"), false));
}

/// The receipt names the id `task_message` takes, and the subagent reads the
/// message as an interrupt from its parent once its current turn ends.
#[test]
fn a_message_reaches_a_running_background_task_at_its_next_turn() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);
    ctx.model = Arc::new(Model::from_spec(STEERING_MODEL).unwrap());
    ctx.opts.thinking = STEERING_THINKING;

    let (receipt, _) = done_text(&exec(&host.reg, TASK_TOOL, task_input(), &ctx));
    assert!(receipt.contains(CALL_ID), "{receipt}");
    parked.wait_started();
    assert_eq!(parked.user_turns.recv().unwrap(), [PROMPT]);

    assert_eq!(
        message(&host, chat.id, CALL_ID, false),
        (QUEUED.to_owned(), false)
    );
    parked.release.send(()).unwrap();
    parked.wait_started();
    let [interrupt] = &parked.user_turns.recv().unwrap()[..] else {
        panic!("the message should land alone");
    };
    assert!(
        interrupt.starts_with(INTERRUPT_OPEN) && interrupt.contains(MESSAGE),
        "{interrupt}"
    );
    parked.release.send(()).unwrap();
    assert_eq!(done_text(&host.task_done()), (RESULT.to_owned(), false));
    let thinking: Vec<_> = parked
        .request_options
        .try_iter()
        .map(|opts| opts.thinking)
        .collect();
    assert_eq!(thinking, [STEERING_THINKING; 2]);
    assert_ended(&host, chat.id, CALL_ID, FINISHED_TASK, false);
}

/// A task still waiting for a slot has opened its session but not prompted
/// it, so the message waits and the first request carries it just before the
/// prompt.
#[test]
fn a_message_to_a_task_waiting_for_a_slot_rides_with_its_first_prompt() {
    let mut host = Host::task_with_slots(Arc::new(ToolRegistry::new()), 1);
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut first, _first_events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    first.provider = Arc::clone(&parked.provider);
    let (mut second, _second_events) = call_ctx(&host.reg, chat.id, &run_token, SECOND_CALL_ID);
    second.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &first).backgrounded);
    parked.wait_started();
    assert!(
        exec(
            &host.reg,
            TASK_TOOL,
            task_input_named(SECOND_CODENAME),
            &second
        )
        .backgrounded
    );

    assert_eq!(
        message(&host, chat.id, SECOND_CALL_ID, false),
        (format!("Message queued for {SECOND_CODENAME}."), false)
    );
    parked.release.send(()).unwrap();
    parked.wait_started();
    parked.release.send(()).unwrap();
    let turns: Vec<_> = parked.user_turns.try_iter().collect();
    let [first, second] = turns.as_slice() else {
        panic!("one request per subagent: {turns:?}");
    };
    assert_eq!(first, &[PROMPT]);
    let [interrupt, prompt] = second.as_slice() else {
        panic!("the queued message should precede the task prompt: {second:?}");
    };
    assert!(interrupt.starts_with(INTERRUPT_OPEN) && interrupt.contains(MESSAGE));
    assert_eq!(prompt, PROMPT);
    host.task_dones(&[CALL_ID, SECOND_CALL_ID]);
}

/// An interrupt does not wait for the turn to end: the parked reply is cut,
/// and the same prompt goes on with the message.
#[test]
fn an_interrupt_cuts_a_background_tasks_turn_and_it_goes_on() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &ctx).backgrounded);
    parked.wait_started();
    assert_eq!(parked.user_turns.recv().unwrap(), [PROMPT]);

    assert_eq!(
        message(&host, chat.id, CALL_ID, true),
        (INTERRUPTED.to_owned(), false)
    );
    parked.wait_started();
    let turn = parked.user_turns.recv().unwrap();
    let interrupt = turn.last().expect("the request closes on the interrupt");
    assert!(
        interrupt.starts_with(INTERRUPT_OPEN) && interrupt.contains(MESSAGE),
        "{interrupt}"
    );
    parked.release.send(()).unwrap();
    assert_eq!(done_text(&host.task_done()), (RESULT.to_owned(), false));
}

/// A user stop does not wait for the task to end, and the message must not
/// queue for a prompt that is already unwinding.
#[test]
fn a_message_is_refused_by_a_task_the_user_just_stopped() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &ctx).backgrounded);
    parked.wait_started();

    host.host
        .event_handle()
        .cancel_plugin_session(chat.id, CALL_ID);
    assert_ended(&host, chat.id, CALL_ID, CANCELLED_TASK, true);
    host.task_done();
}

/// Only the chat that started a task reaches it.
#[test]
fn a_message_is_refused_by_tasks_the_caller_cannot_reach() {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let other = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &ctx).backgrounded);
    parked.wait_started();

    assert_refused(&host, other.id, CALL_ID);
    assert_refused(&host, chat.id, SECOND_CALL_ID);
    let mut agent = chat.seed.tool_context(CancelToken::none());
    agent.mailbox = Some(chat.mailbox.clone());
    exec(&host.reg, STOP_TOOL, json!({ "id": CALL_ID }), &agent);
    assert_ended(&host, chat.id, CALL_ID, CANCELLED_TASK, true);
}

/// When a subagent sees `task_message`, the parent's steering inputs stay
/// hidden while the subagent's report path stays available.
#[test]
fn task_message_hides_steering_inputs_when_background_is_false() {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let entry = host
        .reg
        .get(MESSAGE_TOOL)
        .expect("task_message stays registered");
    let gated = entry
        .tool
        .offered_schema(ToolAudience::RESEARCH_SUB, false)
        .expect("a subagent still sees the tool");
    for param in ["id", "interrupt"] {
        assert!(
            gated["properties"].get(param).is_none(),
            "{param} must stay gated"
        );
    }
    assert!(gated["properties"].get("message").is_some());
}

/// The model sent its background tasks out in one batch, and the batch moved
/// as one call. The receipt lists each subagent's id. The batch's id reaches
/// all of them, a subagent's own id reaches just that one, and stopping one
/// leaves the rest and the batch running. Each result, early or in the final
/// reply, names the id the receipt gave it.
#[test]
fn the_tasks_of_a_moved_batch_are_reached_by_the_batchs_id_or_their_own() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    load_source_as_bundled(&host.host, BATCH_PLUGIN, BATCH, BundledLoad::default()).unwrap();
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);
    let tasks = [(NAME, CODENAME), (SECOND_NAME, SECOND_CODENAME)].map(|(desc, codename)| {
        json!({
            "tool": TASK_TOOL,
            "parameters": { "name": codename, "description": desc, "prompt": PROMPT },
        })
    });

    let result = exec(&host.reg, BATCH_TOOL, json!({ "tool_calls": tasks }), &ctx);

    assert!(result.backgrounded);
    let (receipt, _) = done_text(&result);
    let ids: Vec<&str> = receipt
        .lines()
        .filter_map(|line| line.strip_prefix(LISTED_TASK)?.split_once(')'))
        .map(|(id, _)| id)
        .collect();
    let [first, second] = ids[..] else {
        panic!("the receipt lists both tasks:\n{receipt}");
    };
    for _ in &tasks {
        parked.wait_started();
    }

    let (sent, failed) = message(&host, chat.id, CALL_ID, false);
    assert!(
        !failed && sent.contains(CODENAME) && sent.contains(SECOND_CODENAME),
        "{sent}"
    );
    let mut agent = chat.seed.tool_context(CancelToken::none());
    agent.mailbox = Some(chat.mailbox.clone());
    assert_eq!(
        done_text(&exec(&host.reg, STOP_TOOL, json!({ "id": second }), &agent)),
        (format!("{NESTED_STOPPED}{second}."), false)
    );
    assert_ended(&host, chat.id, second, CANCELLED_TASK, true);
    let notices = poll_until("the stopped subagent never reported", || {
        chat.mailbox.claim_wake().then(|| chat.mailbox.drain())
    });
    let [notice] = &notices[..] else {
        panic!("one part notice: {notices:?}");
    };
    let notice = notice.first_text_content().unwrap();
    assert!(
        notice.contains(second) && !notice.contains(CALL_ID),
        "the part is named by the id the receipt gave it: {notice}"
    );
    assert_eq!(
        message(&host, chat.id, first, false),
        (QUEUED.to_owned(), false)
    );

    // Dropping the release sender lets every turn finish, however many the
    // queued messages add.
    drop(parked);
    let (last, _) = done_text(&host.task_done());
    assert!(
        last.contains(&format!("{NAMED_SECTION}{first})")),
        "the last subagent's section names its id: {last}"
    );
}

const REPORT: &str = "the IOC list is stale, need a fresh source";
const REPORT_QUEUED: &str = "Report queued for the parent agent.";
const NO_PARENT_SESSION: &str = "no parent session to report to";
const SYNC_PROMPT_NOTE: &str = "The parent is waiting for your final result.";
const REPORT_REQUIRES_BACKGROUND: &str =
    "The parent is waiting for your final result. Put the report in your final answer.";

#[test_case(true, true, None ; "moved_batch")]
#[test_case(false, false, Some(BACKGROUND_OFF) ; "background_disabled")]
#[test_case(false, false, Some(NO_LIVE_CHAT) ; "no_live_chat")]
#[test_case(false, true, None ; "moved_task")]
fn the_first_subagent_request_uses_its_actual_execution_mode(
    batch: bool,
    live: bool,
    fallback: Option<&str>,
) {
    let mut host = Host::task(Arc::clone(ToolRegistry::global_arc()));
    host.host
        .load_source_with_permissions(BATCH_PLUGIN, BATCH, PluginPermissions::trusted())
        .unwrap();
    let chat = Chat::live();
    let id = if live { chat.id } else { MakiId::generate() };
    let _blocking_mailbox =
        (fallback == Some(BACKGROUND_OFF)).then(|| SessionMailbox::register(id));
    let moved = live;
    let report = batch && moved;
    let parked = Parked::with_first_turn(
        RESULT,
        report.then(|| {
            ContentBlock::tool_use(MESSAGE_CALL_ID, MESSAGE_TOOL, json!({ "message": REPORT }))
        }),
    );
    let (_run, run) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, id, &run, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);
    let input = task_input();
    let (tool, input) = if batch {
        (
            BATCH_TOOL,
            json!({ "tool_calls": [{ "tool": TASK_TOOL, "parameters": input }] }),
        )
    } else {
        (TASK_TOOL, input)
    };
    let reg = Arc::clone(&host.reg);
    let call = thread::spawn(move || exec(&reg, tool, input, &ctx));
    parked.wait_started();
    let (_, tools) = parked.requests.recv_timeout(WAIT).unwrap();
    let prompts = parked.user_turns.recv_timeout(WAIT).unwrap();
    assert_eq!(
        tools
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == MESSAGE_TOOL),
        moved,
        "{tools}"
    );
    assert_eq!(
        prompts
            .iter()
            .any(|prompt| prompt.contains(SYNC_PROMPT_NOTE)),
        !moved,
        "{prompts:?}"
    );
    if report {
        parked.release.send(()).unwrap();
        parked.wait_started();
        assert!(chat.mailbox.claim_wake());
    let notices = chat.mailbox.drain();
        assert!(notices.iter().any(|notice| {
            notice
                .first_text_content()
                .is_some_and(|text| text.contains(REPORT))
        }));
    }
    drop(parked);
    let result = call.join().unwrap();
    assert_eq!(result.backgrounded, moved);
    let done = if moved { host.task_done() } else { result };
    let (text, failed) = done_text(&done);
    assert!(!failed && text.contains(RESULT), "{text}");
    if let Some(reason) = fallback {
        assert!(text.contains(reason), "{text}");
    }
}

/// A subagent's task_message goes the other way: the report lands in the
/// parent chat's mailbox as a waking observation named by the subagent's id.
#[test_case(ToolAudience::RESEARCH_SUB ; "research_sub")]
#[test_case(ToolAudience::GENERAL_SUB ; "general_sub")]
fn a_subagents_message_reports_to_the_parent_chat(audience: ToolAudience) {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, SUBAGENT_TASK_ID);
    ctx.audience = audience;
    ctx.task_id = Some(Arc::from(SUBAGENT_TASK_ID));
    ctx.task_name = Some(Arc::from(CODENAME));
    let owner = Arc::new(CallScope::new(CALL_ID.to_owned(), &run_token));
    ctx.background_for = BackgroundFor::Call(Arc::clone(&owner));
    let (reply, failed) = done_text(&exec(
        &host.reg,
        MESSAGE_TOOL,
        json!({ "message": REPORT }),
        &ctx,
    ));
    assert_eq!(
        (reply, failed),
        (REPORT_REQUIRES_BACKGROUND.to_owned(), true)
    );
    assert!(!chat.mailbox.claim_wake());
    let _moved = owner
        .move_to(TaskHome {
            chat: chat.id,
            id: CALL_ID.to_owned(),
            plugin: Arc::from(TASK_PLUGIN),
        })
        .unwrap();
    ctx.background_for = BackgroundFor::Call(owner);

    let (reply, failed) = done_text(&exec(
        &host.reg,
        MESSAGE_TOOL,
        json!({ "message": REPORT }),
        &ctx,
    ));

    assert!(!failed, "{reply}");
    assert_eq!(reply, REPORT_QUEUED);
    assert!(chat.mailbox.claim_wake());
    let notices = chat.mailbox.drain();
    let [notice] = &notices[..] else {
        panic!("one report: {notices:?}");
    };
    let body = notice.first_text_content().unwrap();
    assert!(body.contains(CODENAME) && body.contains(REPORT), "{body}");
    assert_eq!(
        notice.display_text.as_deref(),
        Some(format!("{CODENAME} reported: {REPORT}").as_str())
    );
}

#[test_case(json!({ "message": MESSAGE }) ; "missing")]
#[test_case(json!({ "message": MESSAGE, "id": " " }) ; "blank")]
fn steering_requires_a_target(input: Value) {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let ctx = chat.seed.tool_context(CancelToken::none());
    let (reply, failed) = done_text(&exec(&host.reg, MESSAGE_TOOL, input, &ctx));
    assert!(failed && reply.contains("codename or call id"), "{reply}");
}

/// Without a session there is no parent to report to.
#[test]
fn a_subagents_message_without_a_session_is_refused() {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, MakiId::generate(), &run_token, SUBAGENT_TASK_ID);
    ctx.audience = ToolAudience::GENERAL_SUB;
    ctx.session_id = None;

    let (reply, failed) = done_text(&exec(
        &host.reg,
        MESSAGE_TOOL,
        json!({ "message": REPORT }),
        &ctx,
    ));

    assert!(failed && reply.contains(NO_PARENT_SESSION), "{reply}");
}

const MESSAGE_REASON: &str = "steering the subagent";
const SEND_ARROW: &str = "→ ";
const PARENT_RECIPIENT: &str = "parent";
const REASON_SEP: &str = " · ";
const RESTORE_CALL_ID: &str = "toolu_message_restore";
const NO_HEADER: &str = "the call never named its recipient";

fn header_snapshot(events: &mut UnboundedReceiver<Envelope>) -> String {
    next_event(events, |event| match event {
        AgentEvent::ToolHeaderSnapshot { snapshot, .. } => Some(snapshot.text()),
        _ => None,
    })
}

/// The header names who the message went to, whichever handle addressed the
/// task, and a reason replaces the message text without hiding the recipient.
#[test_case(CODENAME, None, format!("{SEND_ARROW}{CODENAME}: {MESSAGE}") ; "by_codename")]
#[test_case(CALL_ID, None, format!("{SEND_ARROW}{CODENAME}: {MESSAGE}") ; "by_call_id_resolves_the_codename")]
#[test_case(CODENAME, Some(MESSAGE_REASON), format!("{SEND_ARROW}{CODENAME}{REASON_SEP}{MESSAGE_REASON}") ; "with_a_reason")]
fn a_message_header_names_its_recipient(id: &str, reason: Option<&str>, expected: String) {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &ctx).backgrounded);
    parked.wait_started();

    let (mut msg_ctx, mut events) = call_ctx(&host.reg, chat.id, &run_token, MESSAGE_CALL_ID);
    msg_ctx.provider = Arc::clone(&parked.provider);
    let mut input = json!({ "id": id, "message": MESSAGE });
    if let Some(reason) = reason {
        input["toolcall_reason"] = json!(reason);
    }
    let (reply, failed) = done_text(&exec(&host.reg, MESSAGE_TOOL, input, &msg_ctx));
    assert!(!failed, "{reply}");

    assert_eq!(header_snapshot(&mut events), expected);

    drop(parked);
    host.task_done();
}

/// A report's header names the parent as the recipient.
#[test]
fn a_report_header_names_the_parent() {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, mut events) = call_ctx(&host.reg, chat.id, &run_token, SUBAGENT_TASK_ID);
    ctx.audience = ToolAudience::GENERAL_SUB;
    ctx.task_id = Some(Arc::from(SUBAGENT_TASK_ID));
    ctx.task_name = Some(Arc::from(CODENAME));
    let owner = Arc::new(CallScope::new(CALL_ID.to_owned(), &run_token));
    let _moved = owner
        .move_to(TaskHome {
            chat: chat.id,
            id: CALL_ID.to_owned(),
            plugin: Arc::from(TASK_PLUGIN),
        })
        .unwrap();
    ctx.background_for = BackgroundFor::Call(owner);

    let (reply, failed) = done_text(&exec(
        &host.reg,
        MESSAGE_TOOL,
        json!({ "message": REPORT }),
        &ctx,
    ));
    assert!(!failed, "{reply}");

    assert_eq!(
        header_snapshot(&mut events),
        format!("{SEND_ARROW}{PARENT_RECIPIENT}: {REPORT}")
    );
}

/// The recipient survives a restore through the state the handler saved; an
/// old call without it falls back to the id the input still carries.
#[test_case(Some(json!({ "name": CODENAME })), format!("{SEND_ARROW}{CODENAME}: {MESSAGE}") ; "with_saved_name")]
#[test_case(None, format!("{SEND_ARROW}{CALL_ID}: {MESSAGE}") ; "without_state_falls_back_to_the_id")]
fn restore_shows_the_recipient_as_the_header(state: Option<Value>, expected: String) {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let (tx, mut rx) = unbounded_channel();
    let item = RestoreItem {
        tool: Arc::from(MESSAGE_TOOL),
        tool_use_id: RESTORE_CALL_ID.to_owned(),
        output: QUEUED.to_owned(),
        input: json!({ "id": CALL_ID, "message": MESSAGE }),
        is_error: false,
        tool_output_lines: ToolOutputLines::DEFAULT,
        theme_gen: None,
        clicks: Vec::new(),
        state,
        session_id: None,
        task_id: None,
        reason: RestoreReason::default(),
    };

    let handle = host.host.event_handle();
    handle.request_restore(item, EventSender::new(tx, 0));
    handle.wait_restore_complete_for_test();

    let header = iter::from_fn(|| rx.try_recv().ok())
        .find_map(|env| match env.event {
            AgentEvent::ToolHeaderSnapshot { snapshot, .. } => Some(snapshot.text()),
            _ => None,
        })
        .expect(NO_HEADER);
    assert_eq!(header, expected);
}

/// One name, two schemas: the parent keeps id and interrupt, a subagent's
/// array offers only the message, and each audience reads its own description.
#[test]
fn task_message_offers_each_audience_its_own_direction() {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let entry = host.reg.get(MESSAGE_TOOL).expect("task_message registered");
    let parent = entry
        .tool
        .offered_schema(ToolAudience::MAIN, true)
        .expect("the parent sees the tool");
    assert!(
        parent["required"]
            .as_array()
            .unwrap()
            .contains(&json!("id"))
    );
    assert!(
        entry
            .tool
            .offered_schema(ToolAudience::MAIN, false)
            .is_none()
    );
    assert!(parent["properties"].get("id").is_some());
    assert!(parent["properties"].get("interrupt").is_some());
    let sub = entry
        .tool
        .offered_schema(ToolAudience::RESEARCH_SUB, false)
        .expect("a subagent sees the tool");
    assert!(!sub["required"].as_array().unwrap().contains(&json!("id")));
    assert!(sub["properties"].get("id").is_none());
    assert!(sub["properties"].get("interrupt").is_none());
    assert!(sub["properties"].get("message").is_some());
}

/// A codename is the handle the model uses: `task_message` and `task_stop`
/// reach a task by it just as by its call id.
#[test]
fn a_task_is_reached_by_its_codename() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &ctx).backgrounded);
    parked.wait_started();

    assert_eq!(
        message(&host, chat.id, CODENAME, false),
        (QUEUED.to_owned(), false)
    );

    let mut agent = chat.seed.tool_context(CancelToken::none());
    agent.mailbox = Some(chat.mailbox.clone());
    let stopped = exec(&host.reg, STOP_TOOL, json!({ "id": CODENAME }), &agent);
    assert!(!stopped.is_error, "{}", stopped.output.as_text());

    drop(parked);
    host.task_done();
}

/// A blank or oversized codename is refused before any session opens.
#[test]
fn a_bad_codename_is_refused() {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let (ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    for bad in ["", "   ", "has\nnewline", &"x".repeat(41)] {
        let input = json!({ "name": bad, "description": NAME, "prompt": PROMPT });
        let result = exec(&host.reg, TASK_TOOL, input, &ctx);
        assert!(result.is_error, "codename {bad:?} must be refused");
    }
}

const DOWNSTREAM_RESULT: &str = "downstream answer";
const DOWNSTREAM_PROMPT: &str = "Verify UI against API";
const DEP_CONTEXT_MARKER: &str = "Dependency results (completed before this task started):";
const UNKNOWN_DEP_ERR: &str = "unknown dependency";
const SELF_DEP_ERR: &str = "cannot depend on itself";
const CYCLE_DEP_ERR: &str = "dependency cycle";
const DEP_FAILED_ERR: &str = "dependency 'Hawk' failed";
const NON_ARRAY_AFTER_ERR: &str = "expected array, got string";
const AFTER_EMPTY_ERR: &str = "after entries must be non-empty task codenames";

#[test]
fn after_waits_for_upstream_and_prepends_output() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let hawk = Parked::new(RESULT);
    let nyx = Parked::new(DOWNSTREAM_RESULT);
    let (_run, run_token) = CancelToken::new();

    let (mut hawk_ctx, _hawk_events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    hawk_ctx.provider = Arc::clone(&hawk.provider);
    assert!(exec(&host.reg, TASK_TOOL, task_input(), &hawk_ctx).backgrounded);
    hawk.wait_started();

    let (mut nyx_ctx, _nyx_events) = call_ctx(&host.reg, chat.id, &run_token, SECOND_CALL_ID);
    nyx_ctx.provider = Arc::clone(&nyx.provider);
    let nyx_input = json!({
        "name": SECOND_CODENAME,
        "description": SECOND_NAME,
        "prompt": DOWNSTREAM_PROMPT,
        "after": [CODENAME],
    });
    assert!(exec(&host.reg, TASK_TOOL, nyx_input, &nyx_ctx).backgrounded);

    assert!(
        nyx.started.try_recv().is_err(),
        "downstream must not start LLM turn while upstream runs"
    );

    let _ = hawk.release.send(());
    let first_done = next_task_done(&mut host.ui);
    assert_eq!(done_text(&first_done), (RESULT.to_owned(), false));

    nyx.wait_started();
    let user_turns = nyx.user_turns.recv_timeout(WAIT).expect("nyx user turns");
    let combined = user_turns.join("\n");
    assert!(combined.contains(DEP_CONTEXT_MARKER), "{combined}");
    assert!(
        combined.contains(&format!("[{CODENAME}]\n{RESULT}")),
        "{combined}"
    );
    assert!(combined.contains(DOWNSTREAM_PROMPT), "{combined}");

    let _ = nyx.release.send(());
    let second_done = next_task_done(&mut host.ui);
    assert_eq!(
        done_text(&second_done),
        (DOWNSTREAM_RESULT.to_owned(), false)
    );
}

#[test]
fn after_in_batch_works_even_when_downstream_is_listed_first() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    host.host
        .load_source_with_permissions(BATCH_PLUGIN, BATCH, PluginPermissions::trusted())
        .unwrap();
    let chat = Chat::live();
    let shared = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&shared.provider);

    let batch_input = json!({
        "tool_calls": [
            {
                "tool": TASK_TOOL,
                "parameters": {
                    "name": SECOND_CODENAME,
                    "description": SECOND_NAME,
                    "prompt": DOWNSTREAM_PROMPT,
                    "after": [CODENAME],
                }
            },
            {
                "tool": TASK_TOOL,
                "parameters": {
                    "name": CODENAME,
                    "description": NAME,
                    "prompt": PROMPT,
                }
            }
        ]
    });

    let batch_done = exec(&host.reg, BATCH_TOOL, batch_input, &ctx);
    assert!(batch_done.backgrounded);

    shared.wait_started();
    let first_turns = shared.user_turns.recv_timeout(WAIT).expect("first turn");
    assert_eq!(
        first_turns.join("\n"),
        PROMPT,
        "upstream Hawk must run first"
    );
    assert!(
        shared.started.try_recv().is_err(),
        "downstream Nyx must stay queued until Hawk finishes"
    );

    let _ = shared.release.send(());
    shared.wait_started();
    let second_turns = shared.user_turns.recv_timeout(WAIT).expect("second turn");
    let second_combined = second_turns.join("\n");
    assert!(
        second_combined.contains(&format!("[{CODENAME}]\n{RESULT}")),
        "downstream Nyx must receive Hawk output: {second_combined}"
    );
    assert!(
        second_combined.contains(DOWNSTREAM_PROMPT),
        "{second_combined}"
    );

    let _ = shared.release.send(());
    let final_done = host.task_done();
    assert!(!final_done.is_error, "{}", final_done.output.as_text());
}

#[test]
fn after_accepts_already_completed_dependency() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let hawk = Parked::new(RESULT);
    let nyx = Parked::new(DOWNSTREAM_RESULT);
    let (_run, run_token) = CancelToken::new();

    let (mut hawk_ctx, _hawk_events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    hawk_ctx.provider = Arc::clone(&hawk.provider);
    assert!(exec(&host.reg, TASK_TOOL, task_input(), &hawk_ctx).backgrounded);
    hawk.wait_started();
    let _ = hawk.release.send(());
    assert_eq!(
        done_text(&next_task_done(&mut host.ui)),
        (RESULT.to_owned(), false)
    );

    let (mut nyx_ctx, _nyx_events) = call_ctx(&host.reg, chat.id, &run_token, SECOND_CALL_ID);
    nyx_ctx.provider = Arc::clone(&nyx.provider);
    let nyx_input = json!({
        "name": SECOND_CODENAME,
        "description": SECOND_NAME,
        "prompt": DOWNSTREAM_PROMPT,
        "after": [CODENAME],
    });
    assert!(exec(&host.reg, TASK_TOOL, nyx_input, &nyx_ctx).backgrounded);
    nyx.wait_started();
    let combined = nyx.user_turns.recv_timeout(WAIT).unwrap().join("\n");
    assert!(
        combined.contains(&format!("[{CODENAME}]\n{RESULT}")),
        "{combined}"
    );
    let _ = nyx.release.send(());
    assert_eq!(
        done_text(&next_task_done(&mut host.ui)),
        (DOWNSTREAM_RESULT.to_owned(), false)
    );
}

const GATE_NAME: &str = "Gate";
const GATE_CALL_ID: &str = "toolu_gate";
const GATE_RESULT: &str = "gate opened";
const REPLACEMENT_CALL_ID: &str = "toolu_replacement";
const REPLACEMENT_RESULT: &str = "replacement answer";

#[test_case(false, false ; "completed_output_survives_reuse")]
#[test_case(true, false ; "stopped_dependency_stays_failed")]
#[test_case(false, true ; "reuse_is_not_a_cycle")]
fn after_keeps_the_original_task_when_its_name_is_reused(stopped: bool, chained: bool) {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let reg = Arc::clone(&host.reg);
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let launch = |id: &str, input: Value, parked: &Parked| {
        let (mut ctx, events) = call_ctx(&reg, chat.id, &run_token, id);
        ctx.provider = Arc::clone(&parked.provider);
        let receipt = exec(&reg, TASK_TOOL, input, &ctx);
        assert!(receipt.backgrounded, "{}", receipt.output.as_text());
        events
    };

    let gate = Parked::new(GATE_RESULT);
    let hawk = Parked::new(RESULT);
    let nyx = Parked::new(DOWNSTREAM_RESULT);
    let replacement = Parked::new(REPLACEMENT_RESULT);
    let _gate_events = launch(GATE_CALL_ID, task_input_named(GATE_NAME), &gate);
    gate.wait_started();
    let _hawk_events = launch(CALL_ID, task_input(), &hawk);
    hawk.wait_started();
    let mut input = task_input_named(SECOND_CODENAME);
    input["after"] = json!([GATE_NAME, CODENAME, CODENAME]);
    let _nyx_events = launch(SECOND_CALL_ID, input, &nyx);

    if stopped {
        let mut agent = chat.seed.tool_context(CancelToken::none());
        agent.mailbox = Some(chat.mailbox.clone());
        let stop = exec(&reg, STOP_TOOL, json!({ "id": CODENAME }), &agent);
        assert!(!stop.is_error, "{}", stop.output.as_text());
    } else {
        hawk.release.send(()).unwrap();
    }
    assert_eq!(host.task_done().is_error, stopped);

    let mut input = task_input();
    if chained {
        input["after"] = json!([SECOND_CODENAME]);
    }
    let _replacement_events = launch(REPLACEMENT_CALL_ID, input, &replacement);
    replacement.release.send(()).unwrap();
    if !chained {
        assert!(!host.task_dones(&[REPLACEMENT_CALL_ID])[0].is_error);
    }
    nyx.release.send(()).unwrap();
    gate.release.send(()).unwrap();
    let ids = if chained {
        &[SECOND_CALL_ID, REPLACEMENT_CALL_ID][..]
    } else {
        &[SECOND_CALL_ID][..]
    };
    let done = host.task_dones(ids);
    if stopped {
        assert!(done[0].is_error);
        assert!(done[0].output.as_text().contains(DEP_FAILED_ERR));
        assert!(nyx.started.try_recv().is_err());
    } else {
        assert!(done.iter().all(|task| !task.is_error));
        let prompt = nyx.user_turns.recv_timeout(WAIT).unwrap().join("\n");
        assert_eq!(
            prompt,
            format!(
                "{DEP_CONTEXT_MARKER}\n\n[{GATE_NAME}]\n{GATE_RESULT}\n\n[{CODENAME}]\n{RESULT}\n\n{PROMPT}"
            )
        );
    }
}

#[test]
fn after_fails_fast_when_upstream_is_stopped() {
    let mut host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let hawk = Parked::new(RESULT);
    let nyx = Parked::new(DOWNSTREAM_RESULT);
    let (_run, run_token) = CancelToken::new();

    let (mut hawk_ctx, _hawk_events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    hawk_ctx.provider = Arc::clone(&hawk.provider);
    assert!(exec(&host.reg, TASK_TOOL, task_input(), &hawk_ctx).backgrounded);
    hawk.wait_started();

    let (mut nyx_ctx, _nyx_events) = call_ctx(&host.reg, chat.id, &run_token, SECOND_CALL_ID);
    nyx_ctx.provider = Arc::clone(&nyx.provider);
    let nyx_input = json!({
        "name": SECOND_CODENAME,
        "description": SECOND_NAME,
        "prompt": DOWNSTREAM_PROMPT,
        "after": [CODENAME],
    });
    assert!(exec(&host.reg, TASK_TOOL, nyx_input, &nyx_ctx).backgrounded);

    let mut agent = chat.seed.tool_context(CancelToken::none());
    agent.mailbox = Some(chat.mailbox.clone());
    let stopped = exec(&host.reg, STOP_TOOL, json!({ "id": CODENAME }), &agent);
    assert!(!stopped.is_error, "{}", stopped.output.as_text());

    let nyx_done = host.task_dones(&[SECOND_CALL_ID]).remove(0);
    let (nyx_text, nyx_err) = done_text(&nyx_done);
    assert!(
        nyx_err,
        "downstream must fail when upstream was stopped: {nyx_text}"
    );
    assert!(nyx_text.contains(DEP_FAILED_ERR), "{nyx_text}");
    assert!(
        nyx.started.try_recv().is_err(),
        "failed dependency must prevent downstream LLM turn"
    );
    drop(hawk);
}

#[test_case(json!({ "name": CODENAME, "description": NAME, "prompt": PROMPT, "after": ["Missing"] }), UNKNOWN_DEP_ERR ; "unknown_dependency")]
#[test_case(json!({ "name": CODENAME, "description": NAME, "prompt": PROMPT, "after": [CODENAME] }), SELF_DEP_ERR ; "self_dependency")]
#[test_case(json!({ "name": CODENAME, "description": NAME, "prompt": PROMPT, "after": ["  "] }), AFTER_EMPTY_ERR ; "empty_dependency")]
#[test_case(json!({ "name": CODENAME, "description": NAME, "prompt": PROMPT, "after": CODENAME }), NON_ARRAY_AFTER_ERR ; "non_array_after")]
fn after_rejects_invalid_dependencies(input: Value, expected_err: &str) {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let (ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    let result = exec(&host.reg, TASK_TOOL, input, &ctx);
    assert!(result.is_error, "invalid after must fail");
    let text = result.output.as_text();
    assert!(text.contains(expected_err), "got: {text}");
}

#[test]
fn after_rejects_dependency_cycles_in_batch() {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    host.host
        .load_source_with_permissions(BATCH_PLUGIN, BATCH, PluginPermissions::trusted())
        .unwrap();
    let chat = Chat::live();
    let (_run, run_token) = CancelToken::new();
    let (ctx, _events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);

    let batch_input = json!({
        "tool_calls": [
            {
                "tool": TASK_TOOL,
                "parameters": {
                    "name": CODENAME,
                    "description": NAME,
                    "prompt": PROMPT,
                    "after": [SECOND_CODENAME],
                }
            },
            {
                "tool": TASK_TOOL,
                "parameters": {
                    "name": SECOND_CODENAME,
                    "description": SECOND_NAME,
                    "prompt": DOWNSTREAM_PROMPT,
                    "after": [CODENAME],
                }
            }
        ]
    });

    let done = exec(&host.reg, BATCH_TOOL, batch_input, &ctx);
    let text = done.output.as_text();
    assert!(text.contains(CYCLE_DEP_ERR), "got: {text}");
    assert!(text.contains("0/2 successfully. 2 failed."), "got: {text}");
}

#[test]
fn task_schema_and_prompts_document_lifecycle_and_after() {
    let host = Host::task(Arc::new(ToolRegistry::new()));
    let task_entry = host.reg.get(TASK_TOOL).expect("task registered");
    let task_schema = task_entry
        .tool
        .offered_schema(ToolAudience::MAIN, true)
        .expect("schema");
    assert_eq!(task_schema["properties"]["after"]["type"], "array");
    let main_dctx = DescriptionContext {
        filter: &ToolFilter::All,
        audience: ToolAudience::MAIN,
        workflow: false,
        mcp: false,
        mcp_libraries: None,
    };
    let task_desc = task_entry.tool.description(&main_dctx);
    assert!(task_desc.contains("run-to-completion"), "got: {task_desc}");
    assert!(task_desc.contains("after"), "got: {task_desc}");
    assert!(task_desc.contains("foreground"), "got: {task_desc}");
    assert!(
        task_desc.contains("Do not poll or sleep"),
        "got: {task_desc}"
    );

    let msg_entry = host.reg.get(MESSAGE_TOOL).expect("task_message registered");
    let sub_desc = runtime()
        .block_on(
            msg_entry
                .tool
                .describe(&DescriptionContext {
                    filter: &ToolFilter::All,
                    audience: ToolAudience::RESEARCH_SUB,
                    workflow: false,
                    mcp: false,
                    mcp_libraries: None,
                })
                .expect("task_message describes"),
        )
        .expect("sub description");
    assert!(sub_desc.contains("run-to-completion"), "got: {sub_desc}");
    assert!(sub_desc.contains("NEVER sleep"), "got: {sub_desc}");

    let prompts = runtime().block_on(host.host.event_handle().collect_prompt_slots(None));
    let research_prompt = assemble(PromptId::Research, &prompts, "");
    assert!(
        research_prompt.contains("run-to-completion"),
        "{research_prompt}"
    );
    assert!(
        research_prompt.contains("NEVER call `sleep`"),
        "{research_prompt}"
    );

    let system_prompt = assemble(PromptId::System, &prompts, "");
    assert!(
        system_prompt.contains("`after` for dependencies")
            && system_prompt.contains("continue independent work"),
        "{system_prompt}"
    );
}

/// Every envelope of the chat's stream up to the moved task's transcript,
/// which is the last thing it says there.
fn until_history(events: &mut UnboundedReceiver<Envelope>) -> Vec<Envelope> {
    let mut seen = Vec::new();
    loop {
        let envelope = wait_next(events, WAIT).expect("the task reports to the chat's stream");
        let last = matches!(
            &envelope.event,
            AgentEvent::SubagentHistory { tool_use_id, .. } if tool_use_id == CALL_ID
        );
        seen.push(envelope);
        if last {
            return seen;
        }
    }
}

/// What a headless driver gets of a moved task: its events stamped with
/// the call's id, as a foreground task's are, and never a `Done`, an `Error`
/// or a `StreamClosed`, which would read as the chat's own.
fn assert_reported_as_a_task(seen: &[Envelope]) {
    let stamped: Vec<_> = seen
        .iter()
        .filter_map(|envelope| envelope.subagent.as_ref())
        .collect();
    assert!(!stamped.is_empty(), "no subagent event reached the chat");
    assert!(
        stamped
            .iter()
            .all(|info| info.parent_tool_use_id == CALL_ID),
        "every event carries the task id"
    );
    assert!(
        !seen.iter().any(|envelope| matches!(
            envelope.event,
            AgentEvent::Done { .. } | AgentEvent::Error { .. } | AgentEvent::StreamClosed
        ) && envelope.subagent.is_some()),
        "a run end of the task reached the chat"
    );
}

#[test]
fn a_headless_background_task_reports_to_its_chats_stream() {
    let host = Host::headless_task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::new(RESULT);
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, mut events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &ctx).backgrounded);
    parked.wait_started();

    parked.release.send(()).unwrap();

    let seen = until_history(&mut events);
    assert_reported_as_a_task(&seen);
    let AgentEvent::SubagentHistory { messages, .. } = &seen.last().unwrap().event else {
        unreachable!()
    };
    assert!(
        messages
            .iter()
            .any(|message| message.first_text_content() == Some(RESULT)),
        "the transcript holds the answer"
    );
}

/// The control a headless driver took from the task's events stops it. Its
/// first turn calls a tool, so it has spoken before it parks on the second.
#[test]
fn a_headless_background_task_stops_through_its_reported_control() {
    let host = Host::headless_task(Arc::new(ToolRegistry::new()));
    let chat = Chat::live();
    let parked = Parked::with_first_turn(
        RESULT,
        Some(ContentBlock::tool_use(
            GUARDED_CALL_ID,
            GUARDED_TOOL,
            json!({ "target": "x" }),
        )),
    );
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, mut events) = call_ctx(&host.reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Arc::clone(&parked.provider);

    assert!(exec(&host.reg, TASK_TOOL, task_input(), &ctx).backgrounded);
    parked.wait_started();
    parked.release.send(()).unwrap();
    parked.wait_started();
    let control = loop {
        let envelope = wait_next(&mut events, WAIT).expect("the task reports to the chat's stream");
        if let Some(info) = envelope.subagent {
            break info.control;
        }
    };
    control.end(EndReason::Stopped(Cutter::User));

    assert_reported_as_a_task(&until_history(&mut events));
    assert!(control.ended().is_some());
}

/// With no tab to ask in, a moved task's prompt goes to the chat's stream,
/// like a foreground task's, for a driver that answers prompts (ACP, the
/// SDK) to answer on the task's own channel. A driver that cannot answer
/// (`-p`) never sees it, and the prompt is denied as before.
#[test_case(true ; "a_driver_that_answers_is_asked")]
#[test_case(false ; "a_driver_that_cannot_answer_is_not")]
fn a_headless_background_task_asks_on_its_chats_stream(answerable: bool) {
    let reg = Arc::clone(ToolRegistry::global_arc());
    let host = Host::headless_task(Arc::clone(&reg));
    host.host.load_source(GUARDED_PLUGIN, GUARDED_SRC).unwrap();
    let chat = Chat::live();
    let project = TempDir::new().unwrap();
    let (_run, run_token) = CancelToken::new();
    let (mut ctx, mut events) = call_ctx(&reg, chat.id, &run_token, CALL_ID);
    ctx.provider = Parked::with_first_turn(
        RESULT,
        Some(ContentBlock::tool_use(
            GUARDED_CALL_ID,
            GUARDED_TOOL,
            json!({ "target": "x" }),
        )),
    )
    .provider;
    ctx.permissions = Arc::new(PermissionManager::new(
        PermissionsConfig::default(),
        project.path().to_owned(),
        ProjectConfig::discover(project.path()),
        Arc::default(),
    ));
    let (_answer_tx, answer_rx) = unbounded_channel::<String>();
    if answerable {
        ctx.user_response_rx = Some(Arc::new(AsyncMutex::new(answer_rx)));
    }

    assert!(exec(&reg, TASK_TOOL, task_input(), &ctx).backgrounded);

    if !answerable {
        let seen = until_history(&mut events);
        assert!(
            !seen
                .iter()
                .any(|envelope| matches!(envelope.event, AgentEvent::PermissionRequest { .. })),
            "nobody could answer the prompt"
        );
        return;
    }

    let asked = loop {
        let envelope = wait_next(&mut events, WAIT).expect("the task asks on the chat's stream");
        if let AgentEvent::PermissionRequest { .. } = envelope.event {
            break envelope.subagent;
        }
    };
    let info = asked.expect("the ask names its task");
    assert_eq!(info.parent_tool_use_id, CALL_ID);
    assert!(info.answer_tx.is_some(), "the driver can answer it");
    host.host
        .event_handle()
        .cancel_plugin_session(chat.id, CALL_ID);
}
