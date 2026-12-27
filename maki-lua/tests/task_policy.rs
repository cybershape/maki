//! Tests the task plugin's delegation policy end-to-end: real plugin
//! source, real `maki.json` / `maki.async`, with model I/O replaced by
//! scriptable Lua stubs.

#![allow(clippy::disallowed_methods)]

mod common;

use std::env;
use std::process::Command;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, sync_channel};
use std::thread;

use common::{Chat, WAIT, call_ctx, done_text, exec, next_task_done, wait_live_buf};
use maki_agent::tools::test_support::stub_ctx;
use maki_agent::tools::{DescriptionContext, ToolAudience, ToolContext, ToolFilter, ToolRegistry};
use maki_agent::{
    AgentMode, BufferSnapshot, CancelToken, Envelope, SharedBuf, ToolDoneEvent, ToolOutput,
};
use maki_config::RawConfig;
use maki_lua::PluginHost;
use maki_lua::test_support::{BundledLoad, load_source_as_bundled, runtime};
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

const TASK_PLUGIN: &str = "task";
const TASK_PLUGIN_SRC: &str = include_str!("../../plugins/task/init.lua");
const TASK_RUNNER_SRC: &str = include_str!("../../plugins/task/runner.lua");

// Mirrors of the plugin's error contracts and policy numbers.
const STRUCTURED_OUTPUT_TOOL: &str = "structured_output";
const MAX_STRUCTURED_RETRIES: usize = 2;
const MAX_SCHEMA_ERRORS: usize = 3;
const SCHEMA_COMPILE_ERROR: &str = "invalid output_schema";
const SCHEMA_ROOT_ERROR: &str = "output_schema must have type object";
const STRUCTURED_MISSING_ERROR: &str = "subagent finished without calling structured_output";
const STRUCTURED_INVALID_ERROR: &str = "subagent result does not match output_schema";
const SUMMARY_MISSING_ERROR: &str = "subagent finished without providing a summary";
const UNKNOWN_SUBAGENT_ERR: &str = "unknown subagent type: bogus";
const SUB_AGENT_ERROR_PREFIX: &str = "sub-agent error: ";

const TASK_TOOL: &str = "task";
const TASK_UNDEFINED: &str = "ReferenceError: task is not defined";
const PROBE_TOOL: &str = "probe";
const WAIT_TOOL: &str = "wait";
const RELEASE_TOOL: &str = "release";
const TASK_PROMPT: &str = "do the thing";
/// Mirrors the task plugin's `SYNC_NOTE` wording.
const SYNC_NOTE: &str = "\n\nThe parent is waiting for your final result. Include everything it needs in your final answer.";
const PLAIN_TEXT: &str = "plain text result";
const RECOVERED_TEXT: &str = "summary after nudge";
/// Mirrors the task plugin's `NUDGE_SUMMARY` wording.
const SUMMARY_NUDGE_FRAGMENT: &str = "concise summary";
const PROMPT_ERR_MSG: &str = "model exploded";
const RAISE_MSG: &str = "stub prompt kaboom";
const PARTIAL_TEXT: &str = "half a transcript";
const CANCELLED_ERR: &str = "cancelled";
const SESSION_OPEN_ERR: &str = "session admission failed";
/// Mirrors the task plugin's `COMBO_MODEL_CONTEXT` for the stub's model.
const COMBO_MODEL_CONTEXT: &str = "model `test/model`, the subagent model of the current combo: ";
const COMBO_EFFORT: &str = "high";
/// Mirrors the task plugin's `max_concurrent` default.
const TASK_DEFAULT_MAX_CONCURRENT: u64 = 8;

const FIRST_CALL_ID: &str = "toolu_first";
const SECOND_CALL_ID: &str = "toolu_second";
const MOVED_RECEIPT: &str = "Subagent parked";
const WAITING_FOR_SLOT: &str = "waiting for a free subagent slot";
/// Mirrors the task plugin's `FOREGROUND_NOTE` wording.
const FOREGROUND_NOTE_HEAD: &str = "[Could not start in the background (";
const FOREGROUND_NOTE_TAIL: &str = "Ran in the foreground.";
const NO_MODEL_CALL_PREFIX: &str = "[Could not start in the background (on_background: only the handler of a model's tool call can move to the background). Ran in the foreground.]\n\n";

const SCENARIO_PLAIN: &str = "plain";
const SCENARIO_HAPPY: &str = "happy";
const SCENARIO_INVALID_THEN_VALID: &str = "invalid_then_valid";
const SCENARIO_NEVER_STRUCTURED: &str = "never_structured";
const SCENARIO_INVALID_ONLY: &str = "invalid_only";
const SCENARIO_PROMPT_ERROR: &str = "prompt_error";
const SCENARIO_PARTIAL_ERROR: &str = "partial_error";
const SCENARIO_RAISE: &str = "raise";
const SCENARIO_NO_SUMMARY: &str = "no_summary";
const SCENARIO_NO_SUMMARY_THEN_RECOVER: &str = "no_summary_then_recover";
const SCENARIO_PARKED: &str = "parked";
const SCENARIO_PARKED_SECOND: &str = "parked_second";
const SCENARIO_SESSION_ERROR: &str = "session_error";
const SCENARIO_OPEN_PARKED: &str = "open_parked";

/// Stubs keyed by `opts.name` (the task's `description`). `maki.json` and
/// `maki.async` stay real so schema validation and semaphore behavior are tested.
const STUB_PRELUDE: &str = r#"
recorder = {
  prompts = {}, closed = 0, sessions = 0, acquired = 0, released = 0,
  notices = {}, acquire_attempts = 0,
}
local sessions = {}
local parked = {}
local waiters = {}

-- Every `wait` call rechecks its condition after any recorded step.
local function changed()
  local woken = waiters
  waiters = {}
  for _, done in ipairs(woken) do
    done()
  end
end

-- Parks the caller until the `release` tool resumes it by name.
local function park(name)
  return maki.async.await(1, function(done)
    parked[name] = done
    changed()
  end)
end

-- Spy wrapper: the real semaphore does the work, counters track that every
-- permit is explicitly released (gc would silently hide a leak).
local real_semaphore = maki.async.semaphore
maki.async.semaphore = function(n)
  recorder.sem_size = n
  local sem = real_semaphore(n)
  local function spied(permit)
    recorder.acquired = recorder.acquired + 1
    return {
      release = function(p)
        recorder.released = recorder.released + 1
        return permit:release()
      end,
    }
  end
  return {
    try_acquire = function(self)
      local permit = sem:try_acquire()
      if permit then
        recorder.acquire_attempts = recorder.acquire_attempts + 1
        changed()
        return spied(permit)
      end
    end,
    acquire = function(self)
      recorder.acquire_attempts = recorder.acquire_attempts + 1
      changed()
      return spied(sem:acquire())
    end,
  }
end

maki.agent.resolve_model = function(ctx, opts)
  recorder.resolve_opts = opts
  if opts and opts.spec then
    return { spec = "test/model", combo = false }
  end
  return { spec = "test/model", combo = true, thinking = "@COMBO_EFFORT@" }
end

maki.agent.delegation = function()
  return maki.json.decode('{"thinking":"high","fast":false,"tools":[],"parent_permissions":"permissions-dir","project_grant":{"root":"checkout","files":[]}}')
end
local docs = {}
maki.herdr = @IN_HERDR@ and {
  key = function(session, call) return session .. "-" .. call end,
  publish_request = function(base, request)
    local key = base .. "-q"
    assert(not docs[key])
    docs[key] = request
    recorder.request = request
    return 1
  end,
  run = function(sess, base, cwd, prompt)
    local request = assert(docs[base .. "-q"])
    assert(sess:id() == request.call_id and prompt == request.prompt and cwd == request.cwd)
    local name = request.input.name
    if name:match("^parked") then park(name) end
    if name == "no_result" then return nil, "terminal exited without publishing a result" end
    local call = name == "mismatch" and "other" or request.call_id
    local status = name == "child_error" and "failed" or name == "cut" and "cancelled" or "finished"
    local output = name == "cut" and "@CANCELLED_ERR@" or "@PLAIN_TEXT@"
    return { version = 1, value = { call_id = call, ["end"] = status, llm_output = output } }
  end,
} or nil

maki.agent.system_prompt = function(ctx, opts)
  return "sys"
end

maki.agent.tools = function(ctx, opts)
  recorder.tool_opts = opts
  return {}
end

local behaviors = {}

behaviors.plain = function(sess, msg)
  return { text = "@PLAIN_TEXT@" }
end
behaviors.open_parked = behaviors.plain

behaviors.happy = function(sess, msg)
  local h = sess.opts.local_tools.structured_output.handler
  recorder.first_ack, recorder.first_err = h({ answer = "42" })
  return { text = "raw text ignored" }
end

behaviors.invalid_then_valid = function(sess, msg)
  local h = sess.opts.local_tools.structured_output.handler
  recorder.first_ack, recorder.first_err = h({ answer = 42 })
  recorder.second_ack, recorder.second_err = h({ answer = "42" })
  return { text = "raw text ignored" }
end

behaviors.never_structured = function(sess, msg)
  return { text = "no structured call" }
end

behaviors.invalid_only = function(sess, msg)
  local h = sess.opts.local_tools.structured_output.handler
  recorder.first_ack, recorder.first_err = h({ a = 1, b = 2, c = 3, d = 4 })
  return { text = "still invalid" }
end

behaviors.prompt_error = function(sess, msg)
  return nil, "@PROMPT_ERR@"
end

behaviors.partial_error = function(sess, msg)
  return { text = "@PARTIAL_TEXT@" }, "@CANCELLED_ERR@"
end

behaviors.no_summary = function(sess, msg)
  return { text = "" }
end

behaviors.no_summary_then_recover = function(sess, msg)
  if #recorder.prompts == 1 then
    return { text = "" }
  end
  return { text = "@RECOVERED_TEXT@" }
end

behaviors.raise = function(sess, msg)
  error("@RAISE_MSG@")
end

behaviors.parked = function(sess, msg)
  return park(sess.opts.name)
end
behaviors.parked_second = behaviors.parked

maki.agent.session = function(ctx, opts)
  if opts == nil then
    opts = ctx
    recorder.scope = opts.scope
    recorder.owner = opts.session
  end
  recorder.sessions = recorder.sessions + 1
  if opts.name == "@SESSION_ERROR_SCENARIO@" then
    return nil, "@SESSION_OPEN_ERR@"
  end
  recorder.has_local_tools = opts.local_tools ~= nil
  recorder.thinking = opts.thinking
  recorder.thinking_unclamped = opts.thinking_unclamped
  local sess = { opts = opts }
  sessions[opts.name] = sess
  function sess:id() return opts.name end
  function sess:prompt(msg)
    recorder.prompts[#recorder.prompts + 1] = msg
    return behaviors[opts.name](self, msg)
  end
  function sess:close()
    if self.closed then return end
    self.closed = true
    recorder.closed = recorder.closed + 1
  end
  if opts.name == "@OPEN_PARKED_SCENARIO@" then
    park(opts.name)
  end
  return sess
end

maki.agent.list = function(opts)
  local out = {}
  for name, session in pairs(sessions) do
    if session.opts.session == opts.session and not session.closed then
      out[#out + 1] = { id = name }
    end
  end
  return out
end

maki.session.notify = function(text, opts)
  recorder.notices[#recorder.notices + 1] = {
    text = text, session = opts.session, wake = opts.wake,
  }
  changed()
  return true
end

maki.api.register_tool({
  name = "wait",
  description = "wait until a step is parked and enough acquires and notices happened",
  schema = {
    type = "object",
    properties = {
      parked = { type = "string" },
      acquires = { type = "integer" },
      notices = { type = "integer" },
    },
  },
  audiences = { "main" },
  handler = function(input)
    local function ready()
      return (not input.parked or parked[input.parked] ~= nil)
        and recorder.acquire_attempts >= (input.acquires or 0)
        and #recorder.notices >= (input.notices or 0)
    end
    while not ready() do
      maki.async.await(1, function(done)
        waiters[#waiters + 1] = done
      end)
    end
    return "ready"
  end,
})

maki.api.register_tool({
  name = "release",
  description = "resume a parked prompt or session open",
  schema = { type = "object", properties = { name = { type = "string" } } },
  audiences = { "main" },
  handler = function(input)
    local done = assert(parked[input.name], "nothing parked")
    parked[input.name] = nil
    done({ text = "@PLAIN_TEXT@" })
    return "released"
  end,
})

maki.api.register_tool({
  name = "probe",
  description = "recorder snapshot",
  schema = { type = "object", properties = {}, additionalProperties = false },
  audiences = { "main" },
  handler = function(input, ctx)
    local snap = {
      request = recorder.request,
      sessions = recorder.sessions,
      closed = recorder.closed,
      prompt_count = #recorder.prompts,
      has_local_tools = recorder.has_local_tools,
      thinking = recorder.thinking,
      thinking_unclamped = recorder.thinking_unclamped,
      first_ack = recorder.first_ack,
      first_err = recorder.first_err,
      second_ack = recorder.second_ack,
      second_err = recorder.second_err,
      acquired = recorder.acquired,
      released = recorder.released,
      sem_size = recorder.sem_size,
      notices = recorder.notices,
      notice_count = #recorder.notices,
      scope = recorder.scope,
      owner = recorder.owner,
    }
    if recorder.resolve_opts then
      snap.resolve_opts = recorder.resolve_opts
    end
    if recorder.tool_opts then
      snap.tool_opts = recorder.tool_opts
    end
    if #recorder.prompts > 0 then
      snap.prompts = recorder.prompts
    end
    return (maki.json.encode(snap))
  end,
})
"#;

fn load_task_host() -> (Arc<ToolRegistry>, PluginHost) {
    load_task_host_with_opts(serde_json::Map::new(), false)
}

fn load_task_host_with_opts(
    opts: serde_json::Map<String, serde_json::Value>,
    in_herdr: bool,
) -> (Arc<ToolRegistry>, PluginHost) {
    let reg = Arc::new(ToolRegistry::new());
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let prelude = STUB_PRELUDE
        .replace("@IN_HERDR@", &in_herdr.to_string())
        .replace("@COMBO_EFFORT@", COMBO_EFFORT)
        .replace("@PLAIN_TEXT@", PLAIN_TEXT)
        .replace("@RECOVERED_TEXT@", RECOVERED_TEXT)
        .replace("@PROMPT_ERR@", PROMPT_ERR_MSG)
        .replace("@RAISE_MSG@", RAISE_MSG)
        .replace("@PARTIAL_TEXT@", PARTIAL_TEXT)
        .replace("@CANCELLED_ERR@", CANCELLED_ERR)
        .replace("@SESSION_ERROR_SCENARIO@", SCENARIO_SESSION_ERROR)
        .replace("@OPEN_PARKED_SCENARIO@", SCENARIO_OPEN_PARKED)
        .replace("@SESSION_OPEN_ERR@", SESSION_OPEN_ERR);
    load_source_as_bundled(
        &host,
        TASK_PLUGIN,
        &format!("{prelude}\n{TASK_PLUGIN_SRC}"),
        BundledLoad {
            opts,
            ..BundledLoad::default()
        },
    )
    .unwrap();
    (reg, host)
}

#[test]
fn task_backend_follows_the_terminal_environment() {
    const EXPECT_CORE: &str = "MAKI_TEST_EXPECT_CORE";
    if let Ok(expected) = env::var(EXPECT_CORE) {
        let expected = expected.parse::<bool>().unwrap();
        let legacy = if expected { "builtin" } else { "herdr-core" };
        let raw: RawConfig = serde_json::from_value(json!({
            "plugins": {"task": {"backend": legacy, "allow_model": true}}
        }))
        .unwrap();
        let mut config = raw.into_config(&[]).unwrap();
        assert_eq!(config.agent.core_tasks, expected);
        let reg = Arc::new(ToolRegistry::new());
        let host = PluginHost::new(Arc::clone(&reg)).unwrap();
        load_source_as_bundled(
            &host,
            TASK_PLUGIN,
            &format!("assert((maki.herdr ~= nil) == {expected})\n{TASK_PLUGIN_SRC}"),
            BundledLoad {
                opts: config.plugins.opts.remove(TASK_PLUGIN).unwrap(),
                ..BundledLoad::default()
            },
        )
        .unwrap();
        assert!(reg.get(TASK_TOOL).unwrap().tool.schema()["properties"]["model"].is_object());
        return;
    }
    for (id, socket, expected) in [("", "", false), ("t1", "", true), ("", "core.sock", true)] {
        let output = Command::new(env::current_exe().unwrap())
            .args([
                "--exact",
                "task_backend_follows_the_terminal_environment",
                "--nocapture",
            ])
            .env(EXPECT_CORE, expected.to_string())
            .env("HC_SOCKET", "client.sock")
            .env("HC_SESSION", "test")
            .env("HC_TERMINAL_ID", id)
            .env("HC_TERMINAL_SOCKET", socket)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{id:?} {socket:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }
}

#[test]
fn herdr_move_during_tool_setup_changes_the_first_prompt() {
    const CHILD: &str = include_str!("../../plugins/task/herdr_child.lua");
    const SCRIPT: &str = r#"
local background = false
local report = "task_message"
maki.worker_backgrounded = function() return background end
maki.agent.tools = function(_, opts) return opts.only end
maki.agent.system_prompt = function(_, opts)
  if not background then assert(#opts.tools == 0) end
  background = true
  return "fixture system"
end
maki.agent.session = function()
  return {
    prompt = function(_, message, setup)
      assert(message == "fixture prompt")
      assert(#setup.tools == 1 and setup.tools[1] == report)
      return { text = message }
    end,
    close = function() end,
  }
end
"#;
    let reg = Arc::new(ToolRegistry::new());
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    let source =
        format!("local Runner = (function()\n{TASK_RUNNER_SRC}\nend)()\n{SCRIPT}\n{CHILD}");
    host.load_source("fixture_child", &source).unwrap();
    const PROMPT: &str = "fixture prompt";
    let spec = json!({ "input": { "name": "Lynx" }, "background": false, "prompt": PROMPT,
        "model_spec": "test/model", "delegation": { "tools": ["task_message"] } });
    assert_eq!(
        exec_tool(&reg, "herdr_task_child", json!({ "spec": spec })).unwrap(),
        PROMPT
    );
}

fn strip_no_model_call_note(s: String) -> String {
    s.strip_prefix(NO_MODEL_CALL_PREFIX)
        .map(str::to_owned)
        .unwrap_or(s)
}

fn exec_tool(reg: &ToolRegistry, name: &str, input: Value) -> Result<String, String> {
    exec_tool_raw(reg, name, input)
        .map(strip_no_model_call_note)
        .map_err(strip_no_model_call_note)
}

fn exec_tool_raw(reg: &ToolRegistry, name: &str, input: Value) -> Result<String, String> {
    exec_tool_with_ctx(reg, name, input, &stub_ctx(&AgentMode::Build))
}

fn exec_tool_with_ctx(
    reg: &ToolRegistry,
    name: &str,
    input: Value,
    ctx: &ToolContext,
) -> Result<String, String> {
    let entry = reg
        .get(name)
        .unwrap_or_else(|| panic!("tool {name} not registered"));
    let inv = entry.tool.parse(&input).expect("parse failed");
    runtime()
        .block_on(inv.execute(ctx))
        .output
        .map(|out| match out {
            ToolOutput::Plain(s) | ToolOutput::Markdown(s) => s.text,
            other => panic!("unexpected output: {other:?}"),
        })
}

/// Blocks until every condition holds: `parked` (a scenario name),
/// `acquires` and `notices` (minimum counts).
fn wait(reg: &ToolRegistry, conditions: Value) {
    exec_tool(reg, WAIT_TOOL, conditions).expect("wait failed");
}

fn release(reg: &ToolRegistry, scenario: &str) {
    exec_tool(reg, RELEASE_TOOL, json!({ "name": scenario })).expect("release failed");
}

fn probe(reg: &ToolRegistry) -> Value {
    let out = exec_tool(reg, PROBE_TOOL, json!({})).expect("probe failed");
    serde_json::from_str(&out).expect("probe returned invalid json")
}

fn task_input(scenario: &str, output_schema: Option<Value>) -> Value {
    let mut input = json!({ "name": scenario, "description": scenario, "prompt": TASK_PROMPT });
    if let Some(schema) = output_schema {
        input["output_schema"] = schema;
    }
    input
}

const FULL_MODEL_SPEC: &str = "aperture/ollama/glm-5.2";

/// Advertised to the model, so the wording lives in the docs, not here: what
/// matters is that the property exists and that whatever the model writes
/// reaches the session verbatim, capping being the session's job. With nothing
/// written, the stub combo's effort is what reaches the session.
#[test_case::test_case(Some(json!("high")), json!("high") ; "effort")]
#[test_case::test_case(Some(json!(4096)), json!(4096) ; "token_budget")]
#[test_case::test_case(None, json!(COMBO_EFFORT) ; "combo_effort_when_omitted")]
fn thinking_forwards_to_session(thinking: Option<Value>, expected: Value) {
    let (reg, _host) = load_task_host();
    let entry = reg.get(TASK_TOOL).expect("task tool missing");
    assert!(entry.tool.schema()["properties"]["thinking"].is_object());
    let mut input = task_input(SCENARIO_PLAIN, None);
    if let Some(thinking) = &thinking {
        input["thinking"] = thinking.clone();
    }

    exec_tool(&reg, TASK_TOOL, input).expect("task failed");
    let snap = probe(&reg);
    assert_eq!(snap.get("thinking"), Some(&expected));
}

#[test]
fn model_spec_forwards_full_spec_to_resolve_model() {
    let mut opts = serde_json::Map::new();
    opts.insert("allow_model".into(), json!(true));
    let (reg, _host) = load_task_host_with_opts(opts, false);
    let mut input = task_input(SCENARIO_PLAIN, None);
    input["model"] = json!(FULL_MODEL_SPEC);
    let out = exec_tool(&reg, TASK_TOOL, input).expect("task with model spec failed");
    assert_eq!(out, PLAIN_TEXT);

    let snap = probe(&reg);
    let opts = snap["resolve_opts"]
        .as_object()
        .expect("resolve_opts missing");
    assert_eq!(opts["spec"], json!(FULL_MODEL_SPEC));
}

#[test]
fn model_spec_rejected_when_allow_model_off() {
    let (reg, _host) = load_task_host();
    let entry = reg.get(TASK_TOOL).expect("task tool missing");
    let mut input = task_input(SCENARIO_PLAIN, None);
    input["model"] = json!(FULL_MODEL_SPEC);
    let err = match entry.tool.parse(&input) {
        Err(err) => err.to_string(),
        Ok(_) => panic!("model must be rejected when allow_model is off"),
    };
    assert!(err.contains(r#"Unknown keys: "model""#), "err: {err}");
}

fn answer_schema() -> Value {
    json!({
        "type": "object",
        "properties": { "answer": { "type": "string" } },
        "required": ["answer"],
        "additionalProperties": false,
    })
}

/// Four wrong-typed properties, one more than MAX_SCHEMA_ERRORS, so
/// truncation in `bounded_errors` is observable.
fn multi_error_schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "a": { "type": "string" },
            "b": { "type": "string" },
            "c": { "type": "string" },
            "d": { "type": "string" },
        },
        "required": ["a", "b", "c", "d"],
    })
}

#[test_case::test_case(json!({"subagent_type": "bogus"}), UNKNOWN_SUBAGENT_ERR ; "unknown_subagent_type")]
#[test_case::test_case(json!({"output_schema": {"type": "object", "properties": {"x": {"type": 42}}}}), SCHEMA_COMPILE_ERROR ; "invalid_output_schema")]
#[test_case::test_case(json!({"output_schema": {"type": "array"}}), SCHEMA_ROOT_ERROR ; "non_object_output_schema")]
fn bad_input_errors_before_any_session(extra: Value, expected_prefix: &str) {
    let (reg, _host) = load_task_host();
    let mut input = task_input(SCENARIO_PLAIN, None);
    for (k, v) in extra.as_object().unwrap() {
        input[k.as_str()] = v.clone();
    }
    let err = exec_tool(&reg, TASK_TOOL, input).unwrap_err();
    assert!(err.starts_with(expected_prefix), "got: {err}");
    let snap = probe(&reg);
    assert_eq!(snap["sessions"], json!(0));
    assert_eq!(snap["prompt_count"], json!(0));
}

fn typeless_answer_schema() -> Value {
    let mut schema = answer_schema();
    schema.as_object_mut().unwrap().remove("type");
    schema
}

#[test_case::test_case(answer_schema() ; "typed_root")]
#[test_case::test_case(typeless_answer_schema() ; "missing_root_type_defaults_to_object")]
fn structured_happy_path_returns_validated_json(schema: Value) {
    let (reg, _host) = load_task_host();
    let out = exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_HAPPY, Some(schema)))
        .expect("structured task failed");
    let parsed: Value = serde_json::from_str(&out).expect("result is not json");
    assert_eq!(parsed, json!({ "answer": "42" }));

    let snap = probe(&reg);
    assert_eq!(snap["sessions"], json!(1));
    assert_eq!(snap["closed"], json!(1));
    assert_eq!(snap["prompt_count"], json!(1));
    assert_eq!(snap["has_local_tools"], json!(true));
    assert!(snap["first_ack"].is_string(), "valid input must be acked");
    assert!(snap.get("first_err").is_none_or(Value::is_null));
    let prompt = snap["prompts"][0].as_str().expect("prompt missing");
    assert!(prompt.starts_with(TASK_PROMPT), "got: {prompt}");
    assert!(
        prompt.contains(STRUCTURED_OUTPUT_TOOL),
        "prompt must point at the structured_output tool: {prompt}"
    );
}

#[test]
fn invalid_then_valid_recovers_within_one_prompt() {
    let (reg, _host) = load_task_host();
    let out = exec_tool(
        &reg,
        TASK_TOOL,
        task_input(SCENARIO_INVALID_THEN_VALID, Some(answer_schema())),
    )
    .expect("task should succeed after inline retry");
    let parsed: Value = serde_json::from_str(&out).expect("result is not json");
    assert_eq!(parsed, json!({ "answer": "42" }));

    let snap = probe(&reg);
    assert!(snap.get("first_ack").is_none_or(Value::is_null));
    let first_err = snap["first_err"].as_str().expect("first_err missing");
    assert!(
        first_err.contains("/answer"),
        "inline error should point at the failing path: {first_err}"
    );
    assert!(snap["second_ack"].is_string(), "valid retry must be acked");
    assert!(snap.get("second_err").is_none_or(Value::is_null));
    assert_eq!(snap["prompt_count"], json!(1));
    assert_eq!(snap["closed"], json!(1));
}

#[test]
fn missing_structured_output_nudges_then_errors() {
    let (reg, _host) = load_task_host();
    let err = exec_tool(
        &reg,
        TASK_TOOL,
        task_input(SCENARIO_NEVER_STRUCTURED, Some(answer_schema())),
    )
    .unwrap_err();
    assert_eq!(err, STRUCTURED_MISSING_ERROR);

    let snap = probe(&reg);
    assert_eq!(snap["prompt_count"], json!(1 + MAX_STRUCTURED_RETRIES));
    for i in 1..=MAX_STRUCTURED_RETRIES {
        let nudge = snap["prompts"][i].as_str().expect("nudge prompt missing");
        assert!(nudge.contains(STRUCTURED_OUTPUT_TOOL), "got: {nudge}");
    }
    assert_eq!(snap["closed"], json!(1));
}

#[test]
fn invalid_only_errors_with_bounded_schema_errors() {
    let (reg, _host) = load_task_host();
    let err = exec_tool(
        &reg,
        TASK_TOOL,
        task_input(SCENARIO_INVALID_ONLY, Some(multi_error_schema())),
    )
    .unwrap_err();
    assert!(err.starts_with(STRUCTURED_INVALID_ERROR), "got: {err}");
    assert_eq!(err.lines().count(), 1 + MAX_SCHEMA_ERRORS, "got: {err}");

    let snap = probe(&reg);
    assert_eq!(snap["prompt_count"], json!(1 + MAX_STRUCTURED_RETRIES));
    let first_err = snap["first_err"].as_str().expect("first_err missing");
    assert_eq!(
        first_err.lines().count(),
        1 + MAX_SCHEMA_ERRORS,
        "inline error must carry at most MAX_SCHEMA_ERRORS validation lines: {first_err}"
    );
}

#[test]
fn prompt_error_maps_to_sub_agent_error() {
    let (reg, _host) = load_task_host();
    let err = exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_PROMPT_ERROR, None)).unwrap_err();
    assert_eq!(
        err,
        format!("{SUB_AGENT_ERROR_PREFIX}{COMBO_MODEL_CONTEXT}{PROMPT_ERR_MSG}")
    );
    let snap = probe(&reg);
    assert_eq!(snap["closed"], json!(1));
}

/// The stub reports the combo's subagent model, so both the session open and
/// the prompt failure must name the combo that picked the model.
#[test_case::test_case(SCENARIO_SESSION_ERROR, format!("{COMBO_MODEL_CONTEXT}{SESSION_OPEN_ERR}") ; "session_open")]
#[test_case::test_case(SCENARIO_PROMPT_ERROR, format!("{SUB_AGENT_ERROR_PREFIX}{COMBO_MODEL_CONTEXT}{PROMPT_ERR_MSG}") ; "prompt")]
fn combo_failure_names_the_combo(scenario: &str, expected: String) {
    let (reg, _host) = load_task_host();
    let err = exec_tool(&reg, TASK_TOOL, task_input(scenario, None)).unwrap_err();
    assert_eq!(err, expected);
}

/// With no explicit model or thinking, the combo's effort reaches the session
/// unclamped: it is the user's pick, not the calling model's ask.
#[test]
fn combo_effort_forwards_unclamped_to_session() {
    let (reg, _host) = load_task_host();
    exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_PLAIN, None)).expect("task failed");
    let snap = probe(&reg);
    assert_eq!(snap.get("thinking"), Some(&json!(COMBO_EFFORT)));
    assert_eq!(snap.get("thinking_unclamped"), Some(&json!(true)));
}

/// An explicit thinking input stays the caller's ask: capped, not unclamped.
#[test]
fn explicit_thinking_overrides_the_combo_effort() {
    let (reg, _host) = load_task_host();
    let mut input = task_input(SCENARIO_PLAIN, None);
    input["thinking"] = json!("low");
    exec_tool(&reg, TASK_TOOL, input).expect("task failed");
    let snap = probe(&reg);
    assert_eq!(snap.get("thinking"), Some(&json!("low")));
    assert_eq!(snap.get("thinking_unclamped"), Some(&json!(false)));
}

/// Esc during a sub-agent run: the prompt hands back both an error and
/// whatever the sub-agent managed to say, and half a transcript is worth
/// more to the model than a bare "cancelled".
#[test]
fn interrupted_prompt_reports_the_partial_transcript() {
    let (reg, _host) = load_task_host();
    let err = exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_PARTIAL_ERROR, None)).unwrap_err();
    assert_eq!(
        err,
        format!(
            "sub-agent interrupted ({COMBO_MODEL_CONTEXT}{CANCELLED_ERR}). Partial output:\n{PARTIAL_TEXT}"
        )
    );
}

#[test]
fn plain_path_returns_text_without_local_tools() {
    let (reg, _host) = load_task_host();
    let out = exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_PLAIN, None)).unwrap();
    assert_eq!(out, PLAIN_TEXT);

    let snap = probe(&reg);
    assert_eq!(snap["has_local_tools"], json!(false));
    assert_eq!(snap["prompt_count"], json!(1));
    assert_eq!(
        snap["prompts"][0],
        json!(format!("{TASK_PROMPT}{SYNC_NOTE}"))
    );
    assert_eq!(snap["closed"], json!(1));
}

/// A subagent whose call could not move to background cannot report mid-task:
/// it gets no task_message tool and its prompt says to put everything in the
/// final answer. A background subagent keeps the tool and the plain prompt.
#[test_case::test_case(false ; "no_live_chat")]
#[test_case::test_case(true ; "moved")]
fn first_prompt_matches_execution_mode(moved: bool) {
    let (reg, mut host) = load_task_host();
    let input = task_input(SCENARIO_PLAIN, None);
    if moved {
        let mut ui = host.take_ui_action_rx().unwrap();
        let chat = Chat::live();
        let (_trigger, token) = CancelToken::new();
        assert!(
            ModelCall::start(&reg, &chat, &token, FIRST_CALL_ID, input)
                .finish()
                .backgrounded
        );
        assert_eq!(
            done_text(&next_task_done(&mut ui)),
            (PLAIN_TEXT.to_owned(), false)
        );
    } else {
        exec_tool_raw(&reg, TASK_TOOL, input).unwrap();
    }

    let snap = probe(&reg);
    let except = snap["tool_opts"]["except"].as_array();
    if !moved {
        assert_eq!(except, Some(&vec![json!("task_message")]));
        assert_eq!(
            snap["prompts"][0],
            json!(format!("{TASK_PROMPT}{SYNC_NOTE}"))
        );
    } else {
        assert!(except.is_none(), "background keeps every tool: {snap}");
        assert_eq!(snap["prompts"][0], json!(TASK_PROMPT));
    }
}

#[test]
fn no_summary_nudges_then_recovers() {
    let (reg, _host) = load_task_host();
    let out = exec_tool(
        &reg,
        TASK_TOOL,
        task_input(SCENARIO_NO_SUMMARY_THEN_RECOVER, None),
    )
    .unwrap();
    assert_eq!(out, RECOVERED_TEXT);

    let snap = probe(&reg);
    assert_eq!(snap["prompt_count"], json!(2));
    let nudge = snap["prompts"][1].as_str().expect("nudge prompt missing");
    assert!(nudge.contains(SUMMARY_NUDGE_FRAGMENT), "got: {nudge}");
    assert_eq!(snap["closed"], json!(1));
}

#[test]
fn no_summary_errors_after_nudges() {
    let (reg, _host) = load_task_host();
    let err = exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_NO_SUMMARY, None)).unwrap_err();
    assert_eq!(err, SUMMARY_MISSING_ERROR);

    let snap = probe(&reg);
    assert_eq!(snap["prompt_count"], json!(1 + MAX_STRUCTURED_RETRIES));
    assert_eq!(snap["closed"], json!(1));
}

/// Spy counters catch a leaked permit even when gc would silently reclaim it.
#[test]
fn raising_prompt_does_not_leak_semaphore_permit() {
    let (reg, _host) = load_task_host();
    let err = exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_RAISE, None)).unwrap_err();
    assert!(err.contains(RAISE_MSG), "got: {err}");

    let snap = probe(&reg);
    assert_eq!(
        snap["sem_size"],
        json!(TASK_DEFAULT_MAX_CONCURRENT),
        "semaphore not sized from the default max_concurrent option"
    );
    assert_eq!(snap["acquired"], json!(1));
    assert_eq!(snap["released"], json!(1), "permit not explicitly released");

    // Pool is full again (released == acquired), so this cannot block.
    let out = exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_PLAIN, None)).unwrap();
    assert_eq!(out, PLAIN_TEXT);
}

/// The session opens before the wait for a slot, so a refused open takes no
/// slot and leaves nothing to close.
#[test]
fn a_session_that_fails_to_open_takes_no_slot() {
    let (reg, _host) = load_task_host();
    let err = exec_tool(&reg, TASK_TOOL, task_input(SCENARIO_SESSION_ERROR, None)).unwrap_err();
    assert!(err.contains(SESSION_OPEN_ERR), "got: {err}");

    let snap = probe(&reg);
    assert_eq!(snap["acquired"], json!(0));
    assert_eq!(snap["closed"], json!(0));
}

#[test]
fn background_parameter_is_removed_and_rejected() {
    let (reg, _host) = load_task_host();
    let entry = reg.get(TASK_TOOL).expect("task tool missing");
    assert!(
        entry.tool.schema()["properties"]
            .get("background")
            .is_none()
    );
    assert!(
        entry
            .tool
            .offered_schema(ToolAudience::MAIN, true)
            .unwrap()
            .get("properties")
            .and_then(|p| p.get("background"))
            .is_none()
    );

    // Closed schema rejects the removed `background` parameter instead of
    // silently running in the background.
    let mut input = task_input(SCENARIO_PLAIN, None);
    input["background"] = json!(false);
    let err = match entry.tool.parse(&input) {
        Err(err) => err.to_string(),
        Ok(_) => panic!("removed background parameter must be rejected"),
    };
    assert!(err.contains(r#"Unknown keys: "background""#), "err: {err}");
}

#[test]
fn task_is_not_exposed_inside_code_execution() {
    let reg = Arc::new(ToolRegistry::new());
    let mut host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_builtins(&maki_config::PluginsConfig::from_plugins(
        std::collections::HashMap::new(),
    ))
    .unwrap();

    let task_entry = reg.get(TASK_TOOL).expect("task tool registered");
    assert_eq!(task_entry.tool.audience(), ToolAudience::MAIN);

    let code_exec = reg
        .get("code_execution")
        .expect("code_execution tool registered");
    for workflow in [false, true] {
        let desc = runtime()
            .block_on(
                code_exec
                    .tool
                    .describe(&DescriptionContext {
                        filter: &ToolFilter::All,
                        audience: ToolAudience::MAIN,
                        workflow,
                        mcp: false,
                        mcp_libraries: None,
                    })
                    .expect("code_execution describes"),
            )
            .unwrap();
        assert!(
            !desc.contains("task("),
            "workflow={workflow} must not expose task() in code_execution: {desc}"
        );
        assert!(
            !desc.contains("Not callable: task"),
            "task must not appear in Not callable: {desc}"
        );
    }

    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.registry = Arc::clone(&reg);
    ctx.workflow = true;
    let err = exec_tool_with_ctx(
        &reg,
        "code_execution",
        json!({ "code": "await task({ name: 'Hawk', description: 'd', prompt: 'p' })" }),
        &ctx,
    )
    .unwrap_err();
    assert!(err.contains(TASK_UNDEFINED), "{err}");
}

#[test]
fn background_without_a_chat_session_runs_blocking() {
    let (reg, _host) = load_task_host();
    let out = exec_tool_raw(&reg, TASK_TOOL, task_input(SCENARIO_PLAIN, None)).unwrap();
    assert!(out.starts_with(FOREGROUND_NOTE_HEAD), "{out}");
    assert!(out.contains(FOREGROUND_NOTE_TAIL), "{out}");
    assert!(out.ends_with(PLAIN_TEXT), "{out}");
    let snap = probe(&reg);
    assert_eq!(snap["scope"], Value::Null);
    assert_eq!(snap["released"], json!(1));
    assert_eq!(snap["notice_count"], json!(0));
}

/// A blocking `task` call as dispatch makes it: one scope under the run
/// token and its own event channel, executing on its own thread.
struct ModelCall {
    events: UnboundedReceiver<Envelope>,
    result: Receiver<ToolDoneEvent>,
}

impl ModelCall {
    fn start(
        reg: &Arc<ToolRegistry>,
        chat: &Chat,
        run: &CancelToken,
        id: &str,
        input: Value,
    ) -> Self {
        let (ctx, events) = call_ctx(reg, chat.id, run, id);
        let reg = Arc::clone(reg);
        let (result_tx, result) = sync_channel(1);
        thread::spawn(move || {
            let _ = result_tx.send(exec(&reg, TASK_TOOL, input, &ctx));
        });
        Self { events, result }
    }

    fn finish(&self) -> ToolDoneEvent {
        self.result
            .recv_timeout(WAIT)
            .expect("task call never replied")
    }
}

fn buf_text(buf: &SharedBuf) -> String {
    BufferSnapshot::from_arc(buf.read()).text()
}

fn reply_text(done: ToolDoneEvent) -> String {
    let text = done.output.as_text();
    assert!(!done.is_error, "task call failed: {text}");
    text
}

#[test_case::test_case(false ; "builtin")]
#[test_case::test_case(true ; "herdr_core")]
fn a_moved_task_keeps_its_slot_and_the_next_task_waits_visibly(in_herdr: bool) {
    let opts = serde_json::Map::from_iter([("max_concurrent".into(), json!(1))]);
    let (reg, mut host) = load_task_host_with_opts(opts, in_herdr);
    let mut ui = host.take_ui_action_rx().unwrap();
    let chat = Chat::live();
    let (_run_trigger, run) = CancelToken::new();

    let first = ModelCall::start(
        &reg,
        &chat,
        &run,
        FIRST_CALL_ID,
        task_input(SCENARIO_PARKED, None),
    );
    let receipt = first.finish();
    assert!(receipt.backgrounded);
    let receipt = reply_text(receipt);
    assert!(receipt.starts_with(MOVED_RECEIPT), "{receipt}");

    let mut second = ModelCall::start(
        &reg,
        &chat,
        &run,
        SECOND_CALL_ID,
        task_input(SCENARIO_PARKED_SECOND, None),
    );
    assert!(second.finish().backgrounded);
    let waiting = wait_live_buf(&mut second.events, SECOND_CALL_ID);
    assert_eq!(buf_text(&waiting), WAITING_FOR_SLOT);
    wait(&reg, json!({ "acquires": 2 }));
    assert_eq!(probe(&reg)["acquired"], json!(1));

    wait(&reg, json!({ "parked": SCENARIO_PARKED }));
    release(&reg, SCENARIO_PARKED);
    assert_eq!(
        done_text(&next_task_done(&mut ui)),
        (PLAIN_TEXT.to_owned(), false)
    );
    assert_eq!(probe(&reg)["released"], json!(1));

    wait(&reg, json!({ "parked": SCENARIO_PARKED_SECOND }));
    assert_eq!(buf_text(&waiting), "");
    release(&reg, SCENARIO_PARKED_SECOND);
    assert_eq!(
        done_text(&next_task_done(&mut ui)),
        (PLAIN_TEXT.to_owned(), false)
    );
}

#[test_case::test_case("mismatch", "invalid result for task" ; "mismatched_call_id")]
#[test_case::test_case("cut", CANCELLED_ERR ; "cancelled_result")]
#[test_case::test_case("child_error", PLAIN_TEXT ; "reported_error")]
#[test_case::test_case("no_result", "terminal exited without publishing a result" ; "terminal_exited")]
fn herdr_errors_fail_dependencies_without_launching_them(scenario: &str, reason: &str) {
    let (reg, _host) = load_task_host_with_opts(serde_json::Map::new(), true);
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.session_id = Some(Chat::live().id.into());
    let error = exec_tool_with_ctx(&reg, TASK_TOOL, task_input(scenario, None), &ctx).unwrap_err();
    assert!(
        error.contains(FOREGROUND_NOTE_TAIL) && error.contains(reason),
        "{error}"
    );
    let mut input = task_input(SCENARIO_PLAIN, None);
    input["after"] = json!([scenario]);
    let error = exec_tool_with_ctx(&reg, TASK_TOOL, input, &ctx).unwrap_err();
    assert!(
        error.contains(scenario) && error.contains(reason),
        "{error}"
    );
    let snap = probe(&reg);
    assert_eq!(snap["request"]["input"]["name"], scenario);
    assert_eq!(snap["request"]["background"], false);
    assert_eq!(snap["released"], 1);
}

#[test]
fn herdr_receives_completed_dependencies_and_the_parent_delegation() {
    let (reg, mut host) = load_task_host_with_opts(serde_json::Map::new(), true);
    let mut ui = host.take_ui_action_rx().unwrap();
    let chat = Chat::live();
    let (_trigger, run) = CancelToken::new();
    let first = ModelCall::start(
        &reg,
        &chat,
        &run,
        FIRST_CALL_ID,
        task_input(SCENARIO_PARKED, None),
    );
    assert!(first.finish().backgrounded);
    wait(&reg, json!({"parked": SCENARIO_PARKED}));
    let mut input = task_input(SCENARIO_PLAIN, None);
    input["after"] = json!([SCENARIO_PARKED]);
    let mut second = ModelCall::start(&reg, &chat, &run, SECOND_CALL_ID, input);
    assert!(second.finish().backgrounded);
    let buf = wait_live_buf(&mut second.events, SECOND_CALL_ID);
    assert!(buf_text(&buf).contains(SCENARIO_PARKED));
    assert_eq!(probe(&reg)["request"]["input"]["name"], SCENARIO_PARKED);
    release(&reg, SCENARIO_PARKED);
    for _ in 0..2 {
        assert_eq!(
            done_text(&next_task_done(&mut ui)),
            (PLAIN_TEXT.to_owned(), false)
        );
    }
    let snap = probe(&reg);
    let request = &snap["request"];
    let prompt = request["prompt"].as_str().unwrap();
    assert!(prompt.contains(PLAIN_TEXT) && prompt.ends_with(TASK_PROMPT));
    assert_eq!(request["delegation"]["tools"], json!([]));
    assert_eq!(
        request["delegation"]["parent_permissions"],
        "permissions-dir"
    );
    assert_eq!(request["delegation"]["project_grant"]["files"], json!([]));
    assert_eq!(request["background"], true);
    assert_eq!(snap["prompt_count"], 0);
    assert_eq!(snap["closed"], 2);
}

/// A codename a live task holds is refused with the taken names listed, so
/// the model picks another. Once the task closes the name is free again.
#[test]
fn a_duplicate_codename_is_refused_until_the_task_closes() {
    let (reg, mut host) = load_task_host();
    let mut ui = host.take_ui_action_rx().unwrap();
    let chat = Chat::live();
    let (_run_trigger, run) = CancelToken::new();

    let first = ModelCall::start(
        &reg,
        &chat,
        &run,
        FIRST_CALL_ID,
        task_input(SCENARIO_PARKED, None),
    );
    assert!(first.finish().backgrounded);
    wait(&reg, json!({ "parked": SCENARIO_PARKED }));

    let (dup_ctx, _dup_events) = call_ctx(&reg, chat.id, &run, SECOND_CALL_ID);
    let dup = exec(&reg, TASK_TOOL, task_input(SCENARIO_PARKED, None), &dup_ctx);
    assert!(dup.is_error);
    let err = dup.output.as_text();
    assert!(
        err.contains(SCENARIO_PARKED) && err.contains("taken"),
        "{err}"
    );

    release(&reg, SCENARIO_PARKED);
    assert!(!next_task_done(&mut ui).is_error);

    let reuse = ModelCall::start(
        &reg,
        &chat,
        &run,
        SECOND_CALL_ID,
        task_input(SCENARIO_PARKED, None),
    );
    assert!(reuse.finish().backgrounded);
    wait(&reg, json!({ "parked": SCENARIO_PARKED }));
    release(&reg, SCENARIO_PARKED);
    assert!(
        !next_task_done(&mut ui).is_error,
        "the name is free once the task closed"
    );
}

/// A blank, multiline or oversized codename is refused before a session opens.
#[test]
fn a_bad_codename_is_refused() {
    let (reg, _host) = load_task_host();
    let chat = Chat::live();
    let (_run_trigger, run) = CancelToken::new();
    for bad in ["", "   ", "has\nnewline", "has\rreturn", &"é".repeat(21)] {
        let (ctx, _events) = call_ctx(&reg, chat.id, &run, FIRST_CALL_ID);
        let input = json!({ "name": bad, "description": "d", "prompt": TASK_PROMPT });
        let result = exec(&reg, TASK_TOOL, input, &ctx);
        assert!(result.is_error, "codename {bad:?} must be refused");
    }
    assert_eq!(probe(&reg)["sessions"], json!(0));
}

#[test]
fn task_description_works_without_batch() {
    let (reg, _host) = load_task_host();
    let task = reg.get(TASK_TOOL).unwrap();
    let ctx = DescriptionContext {
        filter: &ToolFilter::All,
        audience: ToolAudience::MAIN,
        workflow: false,
        mcp: false,
        mcp_libraries: None,
    };
    let description = match task.tool.describe(&ctx) {
        Some(description) => runtime().block_on(description).unwrap(),
        None => task.tool.description(&ctx).into_owned(),
    };
    assert!(!description.contains("batch"), "{description}");
    for rule in ["`after`", "run-to-completion", "Do not poll or sleep"] {
        assert!(description.contains(rule), "{description}");
    }
}
