//! Tests the code_execution plugin's interpreter visibility: one predicate
//! gates both `describe` text and the handler's fn-map, so what the model
//! sees is exactly what the interpreter can call.

#![allow(clippy::disallowed_methods)]

use maki_lua::test_support::wait_next;
use std::collections::HashMap;
use std::fs;
use std::iter;
use std::sync::Arc;
use std::time::UNIX_EPOCH;
use tokio::sync::mpsc::UnboundedReceiver;
use tokio::sync::mpsc::unbounded_channel;

use maki_agent::AgentMode;
use maki_agent::mcp::test_support::{echo_session, echo_session_with_output, stub_session};
use maki_agent::permissions::{PERMISSION_DENIED_PREFIX, PermissionManager};
use maki_agent::template::Vars;
use maki_agent::tools::test_support::stub_ctx;
use maki_agent::tools::{
    DescriptionContext, FileKey, READ_TOOL_NAME, ToolAudience, ToolContext, ToolFilter,
    ToolRegistry, local_tool,
};
use maki_config::{
    Effect, PermissionRule, PermissionsConfig, PluginFileConfig, PluginsConfig, ProjectConfig,
    ToolKey,
};
use maki_lua::PluginHost;
use maki_lua::test_support::{BundledLoad, load_source_as_bundled, runtime};

const CODE_EXECUTION_SRC: &str = include_str!("../../plugins/code_execution/init.lua");
const READ_SRC: &str = include_str!("../../plugins/read/init.lua");
const LIBRARY_HELP_SRC: &str = include_str!("../../plugins/library_help/init.lua");

const ECHO_PREFIX: &str = "echo:";
const FAIL_MSG: &str = "fixture blew up";
const ERROR_PREFIX: &str = "[ERROR] ";
const GATHER_HINT_SUBSTR: &str = "`gather(...)` keeps the other results";
const TASK_PREFIX: &str = "task:";
const WORKFLOW_NOTE_SUBSTR: &str = "Workflow mode: orchestrate subagents";
const WF_TASK_GATED_LINE: &str = "Not callable: wf_task";
const INTERP_ECHO_SIG: &str = "- interp_echo({ msg: string, count?: number, flag?: boolean, items?: any[], raw?: any }) -> Promise<string>";
const WF_TASK_SIG: &str = "- wf_task({ prompt: string, model?: string }) -> Promise<string>";
const SUB_TOOL_SIG: &str = "- sub_tool() -> Promise<string>";
const LIST_DIR_SIG: &str = "- list_dir({ path: string }) -> Promise<string>";
const BASH_BACKGROUND: &str = "background?:";
const MCP_NOTE_SUBSTR: &str = "External libraries";
const MCP_TOOL_QUALIFIED: &str = "srv.fetch_issue";
const MCP_TOOL_WIRE: &str = "srv__fetch_issue";
/// Servers publish names JavaScript cannot spell; the sandbox binds the alias.
const HYPHEN_QUALIFIED: &str = "srv.get-docs";
const HYPHEN_ALIAS: &str = "srv__get_docs";
/// The stub transport fails every request with this, so seeing it proves the
/// call reached MCP instead of dying at name lookup.
const MCP_REACHED_ERR: &str = "unknown MCP tool";
const NAME_ERROR: &str = "ReferenceError";
const CODE_EXECUTION: &str = "code_execution";
const TOOLS_MCP_PROBE: &str = "tools_mcp_probe";
/// Stands in for an ACP client tool: dispatched from the context, not the
/// registry.
const CLIENT_TOOL: &str = "client_probe";
const CLIENT_TOOL_OUT: &str = "client ran";
const EDIT_TARGET: &str = "f.rs";
const MARKER_A: &str = "AAA";
const MARKER_B: &str = "BBB";
const EDITED_A: &str = "aaa";
const EDITED_B: &str = "bbb";
const OPEN_TARGET: &str = "notes.txt";
const OPEN_ORIGINAL: &str = "hello\n";
const MULTILINE: &str = "hello\r\nworld\nend";
const READ_FOOTER: &str = "Truncated lines: 2-3. Use offset=2 to read further.";
const READ_DENIED: &str = "read denied by output hook";
const READ_INSTRUCTION: &str = "local instructions";
const STALE_READ_MSG: &str = "file changed since last read";
const PLAN_FILE: &str = "plan.md";
const WRITE_REFUSED: &str = "not permitted in this sandbox";
const PLAN_WRITE_RESTRICTED: &str = "write restricted to plan file in plan mode";
const OPEN_REFUSED: &str = "cannot read while a plugin hooks the read tool";
const INSPECT_REFUSED: &str = "cannot look at files while a plugin hooks the list_dir tool";
const UTF8_ONLY: &str = "JavaScript sandbox only supports UTF-8 encoding";
const MODULE_UNAVAILABLE: &str = "is not available in this JavaScript sandbox";
const USER_LINE: &str = "agent.js:2";
const BLOCKING_READ_HOOK: &str =
    r#"maki.api.set_slot("tool.read.input", function() return nil, "blocked" end)"#;
/// Points reads at a file that exists, so the read tool says yes.
const REWRITING_READ_HOOK: &str = concat!(
    r#"maki.api.set_slot("tool.read.input", function(prev, input) input.path = ""#,
    env!("CARGO_MANIFEST_DIR"),
    r#"/Cargo.toml" return input end)"#
);
const WILDCARD_INPUT_HOOK: &str =
    r#"maki.api.set_slot("tool.*.input", function(prev, input) return input end)"#;
const NO_POLICY: &str = "";
const LIST_HOOK: &str =
    r#"maki.api.set_slot("tool.list_dir.input", function(prev, input) return input end)"#;
const MADE_DIR: &str = "made/deep";
const OPEN_APPEND_REFUSED: &str = "write tool has no append option";
const WRITE_WITHOUT_APPEND: &str = r#"maki.api.register_tool({
    name = "write",
    description = "replacement write without append",
    audiences = { "main", "interpreter" },
    schema = { type = "object", properties = { path = { type = "string" }, content = { type = "string" } } },
    handler = function(input) maki.fs.write(input.path, input.content) return "ok" end,
})"#;

fn fixture_plugin() -> String {
    format!(
        r#"
maki.api.register_tool({{
    name = "wf_task",
    description = "workflow-only fixture",
    audiences = {{ "main", "workflow" }},
    schema = {{
        type = "object",
        required = {{ "prompt" }},
        properties = {{
            prompt = {{ type = "string" }},
            model = {{ type = "string" }},
        }},
    }},
    handler = function(input) return "{TASK_PREFIX}" .. input.prompt end,
}})
maki.api.register_tool({{
    name = "interp_echo",
    description = "interpreter fixture",
    audiences = {{ "main", "interpreter" }},
    schema = {{
        type = "object",
        required = {{ "msg" }},
        properties = {{
            msg = {{ type = "string" }},
            count = {{ type = "integer" }},
            flag = {{ type = "boolean" }},
            items = {{ type = "array", items = {{ type = "string" }} }},
            raw = {{ description = "no type, maps to any" }},
        }},
    }},
    handler = function(input) return "{ECHO_PREFIX}" .. input.msg end,
}})
maki.api.register_tool({{
    name = "interp_fail",
    description = "failing interpreter fixture",
    audiences = {{ "main", "interpreter" }},
    schema = {{ type = "object", properties = {{}}, additionalProperties = false }},
    handler = function() return {{ llm_output = "{FAIL_MSG}", is_error = true }} end,
}})
maki.api.register_tool({{
    name = "{TOOLS_MCP_PROBE}",
    description = "returns the code_execution description agent.tools built",
    audiences = {{ "main" }},
    schema = {{
        type = "object",
        required = {{ "mcp" }},
        properties = {{ mcp = {{ type = "boolean" }} }},
        additionalProperties = false,
    }},
    handler = function(input, ctx)
        local defs, err = maki.agent.tools(ctx, {{ audience = "main", mcp = input.mcp }})
        if err then return {{ llm_output = err, is_error = true }} end
        for _, d in ipairs(defs) do
            if d.name == "{CODE_EXECUTION}" then return d.description end
        end
        return {{ llm_output = "{CODE_EXECUTION} missing", is_error = true }}
    end,
}})
maki.api.register_tool({{
    name = "sub_tool",
    description = "subagent fixture",
    audiences = {{ "general_sub", "interpreter" }},
    schema = {{ type = "object", properties = {{}}, additionalProperties = false }},
    handler = function() return "" end,
}})
maki.api.register_tool({{
    name = "list_dir",
    description = "list_dir fixture",
    audiences = {{ "main", "interpreter" }},
    schema = {{
        type = "object",
        required = {{ "path" }},
        properties = {{
            path = {{ type = "string" }},
        }},
    }},
    handler = function(input) return "listed:" .. (input.path or "") end,
}})
"#
    )
}

fn setup_with(reg: Arc<ToolRegistry>) -> (Arc<ToolRegistry>, PluginHost) {
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    load_source_as_bundled(
        &host,
        CODE_EXECUTION,
        CODE_EXECUTION_SRC,
        BundledLoad::default(),
    )
    .expect("real plugin should load");
    load_source_as_bundled(
        &host,
        "library_help",
        LIBRARY_HELP_SRC,
        BundledLoad::default(),
    )
    .expect("library_help should load");
    host.load_source("policy_fixtures", &fixture_plugin())
        .expect("fixture plugin should load");
    (reg, host)
}

fn setup() -> (Arc<ToolRegistry>, PluginHost) {
    setup_with(Arc::new(ToolRegistry::new()))
}

static GLOBAL_REG_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

struct GlobalFixture {
    _host: PluginHost,
    _guard: std::sync::MutexGuard<'static, ()>,
}

/// `maki.agent.tools` describes the process-wide registry, so the fixtures have
/// to land there. Safe: nextest runs each test in its own process.
fn setup_global() -> (Arc<ToolRegistry>, GlobalFixture) {
    let guard = GLOBAL_REG_LOCK.lock().unwrap();
    let (reg, host) = setup_with(Arc::clone(ToolRegistry::global_arc()));
    (
        reg,
        GlobalFixture {
            _host: host,
            _guard: guard,
        },
    )
}

fn describe(
    reg: &ToolRegistry,
    filter: &ToolFilter,
    audience: ToolAudience,
    workflow: bool,
) -> String {
    let asked = reg
        .get(CODE_EXECUTION)
        .expect("code_execution registered")
        .tool
        .describe(&DescriptionContext {
            filter,
            audience,
            workflow,
            mcp: false,
            mcp_libraries: None,
        })
        .expect("code_execution asks its plugin");
    runtime()
        .block_on(asked)
        .expect("the plugin describes code_execution")
}

fn run_tool(
    reg: &ToolRegistry,
    ctx: &ToolContext,
    name: &str,
    input: serde_json::Value,
) -> Result<String, String> {
    let entry = reg.get(name).unwrap_or_else(|| panic!("{name} registered"));
    let inv = entry.tool.parse(&input).expect("parse failed");
    runtime()
        .block_on(inv.execute(ctx))
        .output
        .map(|out| match out {
            maki_agent::ToolOutput::Plain(s) => s.text,
            other => panic!("unexpected output: {other:?}"),
        })
}

fn exec_code(reg: &ToolRegistry, ctx: &ToolContext, code: &str) -> Result<String, String> {
    run_tool(
        reg,
        ctx,
        CODE_EXECUTION,
        serde_json::json!({ "code": code, "timeout": 10 }),
    )
}

/// One seam for every scenario: `shape` sets whatever the case is about
/// (audience, workflow, MCP, host tools) on an otherwise stock context.
fn shaped_ctx(reg: &Arc<ToolRegistry>, shape: impl FnOnce(&mut ToolContext)) -> ToolContext {
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.registry = Arc::clone(reg);
    shape(&mut ctx);
    ctx
}

fn run_code_with(code: &str, shape: impl FnOnce(&mut ToolContext)) -> Result<String, String> {
    let (reg, _host) = setup();
    exec_code(&reg, &shaped_ctx(&reg, shape), code)
}

fn run_code(code: &str) -> Result<String, String> {
    run_code_with(code, |_| {})
}

#[test]
fn describe_main_hides_workflow_and_sub_tools() {
    let (reg, _host) = setup();
    let desc = describe(&reg, &ToolFilter::All, ToolAudience::MAIN, false);
    assert!(
        desc.lines().any(|l| l == INTERP_ECHO_SIG),
        "expected exact line {INTERP_ECHO_SIG:?} in: {desc}"
    );
    assert!(!desc.contains(WF_TASK_SIG), "got: {desc}");
    assert!(desc.lines().any(|l| l == WF_TASK_GATED_LINE), "got: {desc}");
    assert!(!desc.contains("sub_tool"), "got: {desc}");
    assert!(!desc.contains(WORKFLOW_NOTE_SUBSTR), "got: {desc}");
}

#[test]
fn describe_workflow_adds_workflow_tools_and_note() {
    let (reg, _host) = setup();
    let desc = describe(&reg, &ToolFilter::All, ToolAudience::MAIN, true);
    assert!(desc.contains(WF_TASK_SIG), "got: {desc}");
    assert!(desc.contains(WORKFLOW_NOTE_SUBSTR), "got: {desc}");
    assert!(!desc.contains(WF_TASK_GATED_LINE), "got: {desc}");
    assert!(!desc.contains("sub_tool"), "got: {desc}");
}

#[test]
fn describe_general_sub_scopes_to_sub_audience() {
    let (reg, _host) = setup();
    let desc = describe(&reg, &ToolFilter::All, ToolAudience::GENERAL_SUB, false);
    assert!(desc.contains(SUB_TOOL_SIG), "got: {desc}");
    assert!(!desc.contains("interp_echo"), "got: {desc}");
    assert!(!desc.contains("wf_task"), "got: {desc}");
}

#[test_case::test_case("interp_echo" ; "callable")]
#[test_case::test_case("wf_task" ; "workflow_gated")]
fn except_filter_removes_tool_from_description(name: &str) {
    let (reg, _host) = setup();
    let filter = ToolFilter::AllExcept(vec![name.to_owned()]);
    let desc = describe(&reg, &filter, ToolAudience::MAIN, false);
    assert!(!desc.contains(name), "got: {desc}");
}

#[test]
fn interpreter_calls_advertised_tool_end_to_end() {
    let out = run_code("const result = await interp_echo({ msg: 'hi' });\nconsole.log(result)")
        .expect("advertised tool must be callable");
    assert!(out.contains(&format!("{ECHO_PREFIX}hi")), "got: {out}");
}

#[test]
fn describe_includes_list_dir_tool() {
    let (reg, _host) = setup();
    let desc = describe(&reg, &ToolFilter::All, ToolAudience::MAIN, false);
    assert!(
        desc.lines().any(|l| l == LIST_DIR_SIG),
        "expected exact line {LIST_DIR_SIG:?} in: {desc}"
    );
}

#[test]
fn describe_excludes_list_dir_when_filtered() {
    let (reg, _host) = setup();
    let desc = describe(
        &reg,
        &ToolFilter::AllExcept(vec!["list_dir".into()]),
        ToolAudience::MAIN,
        false,
    );
    assert!(
        !desc.contains(LIST_DIR_SIG),
        "did not expect list_dir in tool signatures: {desc}"
    );
}

fn assembled_description(
    reg: &ToolRegistry,
    audience: ToolAudience,
    filter: &ToolFilter,
    mcp_tools: &[(&str, &str)],
    supports_examples: bool,
) -> String {
    let modules = stub_session(mcp_tools).modules();
    let ctx = DescriptionContext {
        filter,
        audience,
        workflow: false,
        mcp: !modules.is_empty(),
        mcp_libraries: (!modules.is_empty()).then_some(&modules),
    };
    let defs =
        runtime().block_on(reg.described_definitions(&Vars::new(), &ctx, supports_examples, true));
    let def = defs
        .as_array()
        .unwrap()
        .iter()
        .find(|def| def["name"] == CODE_EXECUTION)
        .unwrap();
    assert!(def.get("input_examples").is_none());
    assert!(!def["input_schema"].to_string().contains("browse"));
    def["description"].as_str().unwrap().to_owned()
}

#[test_case::test_case(true ; "native_examples")]
#[test_case::test_case(false ; "inline_examples")]
fn research_gets_one_runnable_example_without_write_tools(supports_examples: bool) {
    let reg = Arc::new(ToolRegistry::new());
    let _host = PluginHost::with_all_builtins(Arc::clone(&reg)).unwrap();
    let desc = assembled_description(
        &reg,
        ToolAudience::RESEARCH_SUB,
        &ToolFilter::All,
        &[],
        supports_examples,
    );
    for hidden in [
        "edit(",
        "write(",
        "writeFileSync",
        "appendFileSync",
        "mkdirSync",
        "browse",
        "library_help",
        MCP_NOTE_SUBSTR,
    ] {
        assert!(!desc.contains(hidden), "unexpected {hidden}: {desc}");
    }
    assert!(desc.contains("Prefer `batch`"), "{desc}");
    assert!(desc.contains("- grep({"), "{desc}");
    assert_eq!(desc.matches("```json").count(), 1, "{desc}");
    let example = desc
        .split_once("```json\n")
        .and_then(|(_, rest)| rest.split_once("\n```"))
        .map(|(raw, _)| raw)
        .unwrap();
    let mut input: serde_json::Value = serde_json::from_str(example).unwrap();
    let dir = tempfile::tempdir().unwrap();
    for file in ["lib.rs", "main.ts"] {
        fs::write(
            dir.path().join(file),
            "fn render() {}\nrender(); // marker\n",
        )
        .unwrap();
    }
    fs::write(dir.path().join("other.rs"), "renders();\n").unwrap();
    input["vars"]["dir"] = serde_json::json!(dir.path());
    let ctx = shaped_ctx(&reg, |ctx| ctx.audience = ToolAudience::RESEARCH_SUB);
    let out = run_tool(&reg, &ctx, CODE_EXECUTION, input.clone()).unwrap();
    assert!(out.contains("lib.rs") && !out.contains("main.ts"), "{out}");
    assert!(
        out.contains("fn render()") && !out.contains("other.rs"),
        "{out}"
    );
    let code = input["code"].as_str().unwrap();
    let caller_pat = input["vars"]["caller_pat"].as_str().unwrap();
    assert!(
        code.contains(r"/fn render\(/") && caller_pat.contains(r"\b") && caller_pat.contains(r"\("),
        "inline example should demonstrate both /regex/ literal and vars with word boundary and escaped delimiter: {input}"
    );
}

#[test]
fn assembled_description_tracks_tools_and_mcp_functions() {
    let reg = Arc::new(ToolRegistry::new());
    let _host = PluginHost::with_all_builtins(Arc::clone(&reg)).unwrap();
    let desc = assembled_description(
        &reg,
        ToolAudience::MAIN,
        &ToolFilter::All,
        &[("browse.execute", "")],
        true,
    );
    for visible in [
        "- edit({",
        "- write({",
        "writeFileSync",
        "`browse.execute`",
        "vars.script",
        "library_help",
        "output schema",
    ] {
        assert!(desc.contains(visible), "missing {visible}: {desc}");
    }
    let filter = ToolFilter::AllExcept(vec![
        "batch".into(),
        "grep".into(),
        "library_help".into(),
        "read".into(),
        "write".into(),
    ]);
    let desc = assembled_description(
        &reg,
        ToolAudience::MAIN,
        &filter,
        &[("browse.tabs", "")],
        false,
    );
    assert!(desc.contains("Use `await gather(...)`"), "{desc}");
    assert!(desc.contains("functions: tabs"), "{desc}");
    for hidden in [
        "batch",
        "grep",
        "```json",
        "library_help",
        "browse.execute",
        "vars.script",
        "readFileSync",
        "writeFileSync",
    ] {
        assert!(!desc.contains(hidden), "unexpected {hidden}: {desc}");
    }
}

#[test]
fn list_dir_tool_is_callable() {
    let out = run_code("console.log(await list_dir({ path: 'test_path' }))")
        .expect("list_dir must be callable");
    assert!(out.contains("listed:test_path"), "got: {out}");
}

/// The list form covers a model that forgets the `*`. It must run rather than
/// cost a TypeError round-trip.
#[test_case::test_case("gather(interp_echo({ msg: 'hi' }), interp_fail())" ; "varargs")]
#[test_case::test_case("gather([interp_echo({ msg: 'hi' }), interp_fail()])" ; "single_list")]
fn gather_keeps_sibling_results_when_one_call_fails(call: &str) {
    let out = run_code(&format!(
        "const [ok, bad] = await {call};\nconsole.log(ok);\nconsole.log(bad)"
    ))
    .expect("a failed call must not fail the script");
    assert!(out.contains(&format!("{ECHO_PREFIX}hi")), "got: {out}");
    assert!(
        out.contains(&format!("{ERROR_PREFIX}interp_fail: {FAIL_MSG}")),
        "failed call must name the tool and its error: {out}"
    );
}

/// Regression, and the sibling of `parallel_edits_to_one_file_all_apply` in
/// `batch_policy`: `gather` is the other way two `edit` calls end up
/// interleaved, and a batch-only fix would miss it.
#[test]
fn parallel_edits_to_one_file_all_apply() {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join(EDIT_TARGET);
    std::fs::write(&path, format!("{MARKER_A}\n{MARKER_B}\n")).unwrap();
    let quoted = path.to_str().expect("utf-8 temp path");

    let reg = Arc::new(ToolRegistry::new());
    let _host = PluginHost::with_all_builtins(Arc::clone(&reg)).unwrap();
    let out = exec_code(
        &reg,
        &shaped_ctx(&reg, |_| {}),
        &format!(
            "await gather(\n\
             \x20 edit({{ path: '{quoted}', old_string: '{MARKER_A}', new_string: '{EDITED_A}' }}),\n\
             \x20 edit({{ path: '{quoted}', old_string: '{MARKER_B}', new_string: '{EDITED_B}' }}),\n\
             )"
        ),
    )
    .expect("both edits must succeed");

    assert!(!out.contains(ERROR_PREFIX), "got: {out}");
    assert_eq!(
        std::fs::read_to_string(&path).unwrap(),
        format!("{EDITED_A}\n{EDITED_B}\n")
    );
}

/// Runs `code` against a file holding [`OPEN_ORIGINAL`] and returns the
/// script's result with what the file holds afterwards. `code` reads the path
/// from `const path`. `policy` is Lua loaded next to the builtins, minus the
/// `disabled` ones.
fn run_on_file(
    code: &str,
    policy: &str,
    shape: fn(&mut ToolContext),
    disabled: &[&str],
) -> (Result<String, String>, String) {
    let dir = tempfile::TempDir::new().unwrap();
    let path = dir.path().join(OPEN_TARGET);
    std::fs::write(&path, OPEN_ORIGINAL).unwrap();
    let quoted = path.to_str().expect("utf-8 temp path");

    let reg = Arc::new(ToolRegistry::new());
    let mut host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_builtins(&PluginsConfig::from_plugins(
        disabled
            .iter()
            .map(|name| {
                let off = PluginFileConfig {
                    enabled: Some(false),
                    ..PluginFileConfig::default()
                };
                ((*name).to_owned(), off)
            })
            .collect(),
    ))
    .unwrap();
    host.load_source("policy", policy).unwrap();
    let out = exec_code(
        &reg,
        &shaped_ctx(&reg, shape),
        &format!("const path = {quoted:?};\n{code}"),
    );
    (out, std::fs::read_to_string(&path).unwrap())
}

#[test_case::test_case("const text = fs.readFileSync(path);\nfs.writeFileSync(path, text.toUpperCase());", "HELLO\n" ; "read_then_write")]
#[test_case::test_case("fs.appendFileSync(path, 'world\\n');\nfs.appendFileSync(path, '!');", "hello\nworld\n!" ; "append")]
#[test_case::test_case("const text = fs.readFileSync(path, 'utf-8');\nfs.writeFileSync(path, text.toUpperCase(), 'UTF-8');", "HELLO\n" ; "utf8_encoding_spellings")]
#[test_case::test_case("fs.writeFileSync(path, 'x');", "x" ; "write_is_exact")]
#[test_case::test_case("await write({path, content: 'x'});", "x" ; "write_tool_call_is_exact")]
fn fs_reads_and_writes_through_the_file_tools(code: &str, expected: &str) {
    let (out, content) = run_on_file(code, NO_POLICY, |_| {}, &[]);
    out.expect("fs must be served");
    assert_eq!(content, expected);
}

/// A script cannot move a command to the background, so the parameter is
/// neither advertised nor forwarded. Dropping it lets the command run.
#[test]
fn bash_background_is_hidden_and_dropped() {
    let reg = Arc::new(ToolRegistry::new());
    let _host = PluginHost::with_all_builtins(Arc::clone(&reg)).unwrap();
    let desc = describe(&reg, &ToolFilter::All, ToolAudience::MAIN, false);
    let bash = desc
        .lines()
        .find(|line| line.starts_with("- bash("))
        .expect("bash is advertised");
    assert!(!bash.contains(BASH_BACKGROUND), "got: {bash}");

    let out = exec_code(
        &reg,
        &shaped_ctx(&reg, |_| {}),
        "await bash({ command: 'printf hi', background: true })",
    )
    .expect("the extra parameter must not fail the call");
    assert!(out.contains("hi"), "got: {out}");
}

#[test]
fn fs_non_utf8_encoding_is_rejected_with_informative_error() {
    let code = "fs.readFileSync(path, 'gbk')";
    let (out, _) = run_on_file(code, NO_POLICY, |_| {}, &[]);
    let err = out.expect_err("non-utf8 encoding must be rejected");
    assert!(err.contains(UTF8_ONLY), "got: {err}");
}

/// Validation drops the `append` flag a replacement tool does not declare, so
/// going ahead would overwrite the file with only the new text.
#[test]
fn fs_append_is_refused_when_the_write_tool_cannot_append() {
    let code = "fs.appendFileSync(path, 'world')";
    let (out, content) = run_on_file(code, WRITE_WITHOUT_APPEND, |_| {}, &["write"]);
    let err = out.expect_err("the append must be refused");
    assert!(err.contains(OPEN_APPEND_REFUSED), "got: {err}");
    assert_eq!(content, OPEN_ORIGINAL);
}

/// `fs.readFileSync` reads the file itself, so it cannot follow a hook that
/// points the read somewhere else. Refusing is the only answer that never
/// hands the script a file the hook steered it away from.
#[test_case::test_case(BLOCKING_READ_HOOK ; "blocking_hook")]
#[test_case::test_case(REWRITING_READ_HOOK ; "rewriting_hook")]
#[test_case::test_case(WILDCARD_INPUT_HOOK ; "wildcard_hook")]
fn fs_reads_are_refused_while_the_read_tool_is_hooked(policy: &str) {
    let code = format!(
        "try {{ fs.readFileSync(path); }} catch (e) {{ console.log(String(e).includes({OPEN_REFUSED:?})); }}"
    );
    let (out, _) = run_on_file(&code, policy, |_| {}, &[]);
    let out = out.expect("the refusal must reach the script as an exception");
    assert!(out.contains("true"), "got: {out}");
}

#[test_case::test_case(|ctx| ctx.audience = ToolAudience::RESEARCH_SUB, WRITE_REFUSED ; "write_tool_not_callable")]
#[test_case::test_case(|ctx| ctx.mode = AgentMode::Plan(PLAN_FILE.into()), PLAN_WRITE_RESTRICTED ; "plan_mode_blocks_the_write_tool")]
fn fs_write_is_refused_where_the_write_tool_is(shape: fn(&mut ToolContext), reason: &str) {
    let (out, content) = run_on_file("fs.writeFileSync(path, 'x')", NO_POLICY, shape, &[]);
    let err = out.expect_err("the write must be refused");
    assert!(err.contains(reason), "got: {err}");
    assert_eq!(content, OPEN_ORIGINAL);
}

#[test_case::test_case("fs.existsSync(path)", LIST_HOOK, &[] ; "list_tool_hooked")]
fn fs_inspect_is_refused_where_the_list_tool_is(code: &str, policy: &str, disabled: &[&str]) {
    let (out, _) = run_on_file(code, policy, |_| {}, disabled);
    let err = out.expect_err("the query must be refused");
    assert!(err.contains(INSPECT_REFUSED), "got: {err}");
}

/// Disabling `list_dir` hides the tool from the model, but keeps `fs`
/// inspection and mkdir in the sandbox.
#[test_case::test_case("fs.existsSync(path)" ; "exists_with_list_tool_disabled")]
#[test_case::test_case("fs.mkdirSync(path + '.d', { recursive: true })" ; "mkdir_with_list_tool_disabled")]
fn fs_inspect_serves_even_when_list_dir_disabled(code: &str) {
    let (out, _) = run_on_file(code, NO_POLICY, |_| {}, &["list_dir"]);
    out.expect("metadata query must succeed even when list_dir is disabled");
}

#[test]
fn list_dir_tool_not_callable_when_disabled() {
    let (out, _) = run_on_file(
        "await list_dir({ path: '.' })",
        NO_POLICY,
        |_| {},
        &["list_dir"],
    );
    let err = out.expect_err("disabled list_dir tool must not be callable");
    assert!(err.contains(NAME_ERROR), "got: {err}");
}

/// `build_mode` also proves inspect is served, as a refused `statSync` would raise.
#[test_case::test_case(|_| {}, true ; "build_mode")]
#[test_case::test_case(|ctx| ctx.mode = AgentMode::Plan(PLAN_FILE.into()), false ; "plan_mode_blocks_the_write_tool")]
#[test_case::test_case(|ctx| ctx.audience = ToolAudience::RESEARCH_SUB, false ; "write_tool_not_callable")]
fn fs_mkdir_follows_the_write_tool(shape: fn(&mut ToolContext), made: bool) {
    let code = format!(
        "const target = require('path').join(require('path').dirname(path), '{MADE_DIR}');\nlet made = false;\ntry {{ fs.mkdirSync(target, {{ recursive: true }}); made = fs.statSync(target).isDirectory(); }} catch (e) {{}}\nmade"
    );
    let (out, _) = run_on_file(&code, NO_POLICY, shape, &[]);
    let out = out.expect("a refused mkdir throws, which the script catches");
    assert!(out.contains(&format!("return: {made}")), "got: {out}");
}

/// Only a failed tool call belongs in the results. Passing an uncalled
/// function still stops the run instead of hiding as an `[ERROR]` entry, while
/// synchronous values (such as `fs.existsSync` results) pass through like
/// `Promise.allSettled`.
#[test]
fn gather_lets_script_errors_through() {
    let err = run_code("await gather(interp_echo({ msg: 'hi' }), interp_echo)")
        .expect_err("passing an uncalled function must raise");
    assert!(err.contains("is a function"), "got: {err}");
    assert!(!err.contains(ERROR_PREFIX), "got: {err}");

    let out =
        run_code("return await gather(interp_echo({ msg: 'hi' }), ['a', 'b'].map(() => true))")
            .expect("sync values alongside tool calls should pass through");
    assert!(out.contains(r#"["echo:hi",[true,true]]"#), "got: {out}");
}

/// `Promise.all` fails the whole script, so its error is the one place worth
/// pointing at `gather`. A bare await is fail-fast on purpose and must not nag.
#[test_case::test_case("await interp_fail()", false ; "plain_await_stays_fail_fast")]
#[test_case::test_case("await Promise.all([interp_echo({ msg: 'hi' }), interp_fail()])", true ; "promise_all_points_at_gather")]
fn failed_call_error_names_the_tool_and_hints_only_for_promise_all(code: &str, hint: bool) {
    let err = run_code(code).expect_err("a failed call must raise");
    assert!(
        err.contains("interp_fail") && err.contains(FAIL_MSG),
        "got: {err}"
    );
    assert_eq!(err.contains(GATHER_HINT_SUBSTR), hint, "got: {err}");
}

#[test]
fn require_of_an_unknown_module_names_the_sandbox() {
    let err =
        run_code("require('openpyxl')").expect_err("an unknown module must fail in the sandbox");
    assert!(err.contains(MODULE_UNAVAILABLE), "got: {err}");
    assert!(err.contains("openpyxl"), "got: {err}");
}

/// The model counts lines in the code it wrote, so the preamble it never sees
/// must not shift them. Guards the plugin passing the preamble as its own
/// option instead of pasting it onto the code.
#[test]
fn traceback_lines_are_numbered_from_the_users_first_line() {
    let err = run_code("const x = 1;\nconsole.log(boom_undefined)")
        .expect_err("undefined name must error");
    assert!(err.contains(USER_LINE), "got: {err}");
}

#[test]
fn workflow_tool_not_callable_when_workflow_false() {
    let err = run_code("await wf_task({ prompt: 'x' })")
        .expect_err("workflow tool must not be in the fn-map when workflow=false");
    assert!(err.contains("wf_task"), "got: {err}");
}

/// Regression guard: the old `ctx:agent_context()` take() used to reset
/// audience/workflow reads, leaving workflow tools uncallable.
#[test]
fn workflow_tool_callable_when_workflow_true() {
    let out = run_code_with(
        "const result = await wf_task({ prompt: 'x' });\nconsole.log(result)",
        |ctx| ctx.workflow = true,
    )
    .expect("workflow tool must be callable when workflow=true");
    assert!(out.contains(&format!("{TASK_PREFIX}x")), "got: {out}");
}

// --- context tools (MCP, client tools) ---

fn with_mcp(qualified: &'static str) -> impl FnOnce(&mut ToolContext) {
    move |ctx| ctx.mcp = Some(stub_session(&[(qualified, "")]))
}

/// A caller that drops MCP for a subagent must not hand it a description
/// promising MCP tools that subagent cannot call.
#[test_case::test_case(true ; "session_keeps_mcp")]
#[test_case::test_case(false ; "session_drops_mcp")]
fn agent_tools_describes_mcp_only_when_the_session_keeps_it(enabled: bool) {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));
    let desc = run_tool(
        &reg,
        &ctx,
        TOOLS_MCP_PROBE,
        serde_json::json!({ "mcp": enabled }),
    )
    .expect("probe must describe code_execution");
    assert_eq!(desc.contains(MCP_NOTE_SUBSTR), enabled, "got: {desc}");
}

/// The stub leaves the tool deferred, so binding it means reading the MCP index
/// rather than the request's tool array.
#[test_case::test_case(MCP_TOOL_QUALIFIED, MCP_TOOL_WIRE ; "deferred_tool_binds_its_wire_name")]
#[test_case::test_case(HYPHEN_QUALIFIED, HYPHEN_ALIAS    ; "hyphenated_tool_binds_an_alias")]
#[test_case::test_case(MCP_TOOL_QUALIFIED, "srv.fetch_issue" ; "module_object_style_call")]
#[test_case::test_case(HYPHEN_QUALIFIED, "srv.get_docs" ; "hyphenated_module_object_style_call")]
fn mcp_tool_is_callable_from_the_sandbox(qualified: &'static str, bound: &str) {
    let err = run_code_with(&format!("await {bound}()"), with_mcp(qualified))
        .expect_err("the stub transport fails every call");
    assert!(err.contains(MCP_REACHED_ERR), "got: {err}");
}

const MCP_HINT_PREFIX: &str = "Hint: Parameter or runtime error in external library 'srv'";

#[test_case::test_case("await srv.fetch_issue()", MCP_TOOL_QUALIFIED, "fetch_issue" ; "module_call_hints_library_help")]
#[test_case::test_case("await srv.get_docs()", HYPHEN_QUALIFIED, "get_docs" ; "hyphenated_call_hints_library_help")]
fn failed_mcp_call_hints_library_help(code: &str, qualified: &'static str, fn_name: &str) {
    let err =
        run_code_with(code, with_mcp(qualified)).expect_err("the stub transport fails every call");
    assert!(err.contains(MCP_HINT_PREFIX), "got: {err}");
    let expected_fn =
        format!("library_help({{ library_name: \"srv\", function_name: \"{fn_name}\" }})");
    assert!(err.contains(&expected_fn), "got: {err}");
}

#[test]
fn failed_mcp_import_hints_global_object() {
    let err = run_code_with("import srv from 'srv'", with_mcp(MCP_TOOL_QUALIFIED))
        .expect_err("importing srv fails because srv is a global object, not a module");
    assert!(
        err.contains("Hint: 'srv' is an external library already injected as a global object"),
        "got: {err}"
    );
    assert!(err.contains("DO NOT import or require"), "got: {err}");
    assert!(!err.contains("DO NOT write `import srv`"), "got: {err}");
}

#[test]
fn code_execution_description_aliases_hyphenated_functions() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, with_mcp(HYPHEN_QUALIFIED));
    let desc = run_tool(
        &reg,
        &ctx,
        TOOLS_MCP_PROBE,
        serde_json::json!({ "mcp": true }),
    )
    .expect("probe must describe code_execution");
    assert!(desc.contains("functions: get_docs"), "got: {desc}");
}

#[test_case::test_case("2-srv.3-get", "_2_srv", "_3_get", "_2_srv__3_get" ; "leading_digits")]
#[test_case::test_case("class.switch", "class_", "switch_", "class__switch" ; "js_keywords")]
#[test_case::test_case("fs.from", "fs_", "from", "fs__from" ; "sandbox_global_and_js_identifier")]
#[test_case::test_case("--proto--.lookup", "__proto___", "lookup", "__proto____lookup" ; "global_prototype")]
fn mcp_js_names_match_description_help_and_dispatch(
    qualified: &'static str,
    lib: &str,
    function: &str,
    flat: &str,
) {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, with_mcp(qualified));
    let desc = run_tool(
        &reg,
        &ctx,
        TOOLS_MCP_PROBE,
        serde_json::json!({ "mcp": true }),
    )
    .unwrap();
    assert!(desc.contains(&format!("- {lib}:")), "{desc}");
    assert!(desc.contains(&format!("functions: {function}")), "{desc}");
    let help = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({"library_name": lib, "function_name": function}),
    )
    .unwrap();
    assert!(
        help.contains(&format!("async function {function}(")),
        "{help}"
    );
    for call in [format!("{lib}.{function}"), flat.to_owned()] {
        let err = exec_code(&reg, &ctx, &format!("await {call}()")).unwrap_err();
        assert!(err.contains(MCP_REACHED_ERR), "{err}");
        assert!(
            err.contains(&format!(
                "library_name: \"{lib}\", function_name: \"{function}\""
            )),
            "{err}"
        );
    }
}

#[test]
fn mcp_library_alias_collision_keeps_both_libraries_callable() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(stub_session(&[
            ("class.lookup", "keyword"),
            ("class-.lookup", "hyphen"),
        ]));
    });
    for (library, description) in [("class_", "keyword"), ("class__", "hyphen")] {
        let help = run_tool(
            &reg,
            &ctx,
            "library_help",
            serde_json::json!({"library_name": library, "function_name": "lookup"}),
        )
        .unwrap();
        assert!(help.contains(description), "{help}");
        let err = exec_code(&reg, &ctx, &format!("await {library}.lookup()")).unwrap_err();
        assert!(err.contains(MCP_REACHED_ERR), "{err}");
    }
}

#[test]
fn mcp_alias_collision_preserves_exact_route_and_permission_key() {
    const EXACT: &str = "srv.get_docs";
    const DENIED: &str = "hyphenated tool";
    const ALLOWED: &str = "underscore tool";
    let (reg, _host) = setup_global();
    let dir = tempfile::tempdir().unwrap();
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(stub_session(&[
            (HYPHEN_QUALIFIED, DENIED),
            (EXACT, ALLOWED),
        ]));
        ctx.permissions = Arc::new(PermissionManager::new(
            PermissionsConfig {
                rules: vec![
                    PermissionRule {
                        tool: ToolKey::parse(HYPHEN_QUALIFIED).unwrap(),
                        scope: None,
                        effect: Effect::Deny,
                    },
                    PermissionRule {
                        tool: ToolKey::parse(EXACT).unwrap(),
                        scope: None,
                        effect: Effect::Allow,
                    },
                ],
                ..Default::default()
            },
            dir.path().to_owned(),
            ProjectConfig::discover(dir.path()),
            Arc::default(),
        ));
    });
    let desc = run_tool(
        &reg,
        &ctx,
        TOOLS_MCP_PROBE,
        serde_json::json!({ "mcp": true }),
    )
    .unwrap();
    assert!(desc.contains("functions: get_docs_, get_docs"), "{desc}");
    for (function, expected) in [
        ("get_docs", ALLOWED),
        ("get_docs_", DENIED),
        ("get-docs", DENIED),
    ] {
        let help = run_tool(
            &reg,
            &ctx,
            "library_help",
            serde_json::json!({"library_name": "srv", "function_name": function}),
        )
        .unwrap();
        assert!(help.contains(expected), "{help}");
    }
    for call in ["srv.get_docs_", "srv['get-docs']"] {
        let err = exec_code(&reg, &ctx, &format!("await {call}()")).unwrap_err();
        assert!(err.contains(PERMISSION_DENIED_PREFIX), "{err}");
    }
    for call in ["srv.get_docs", HYPHEN_ALIAS] {
        let err = exec_code(&reg, &ctx, &format!("await {call}()")).unwrap_err();
        assert!(err.contains(MCP_REACHED_ERR), "{err}");
    }
}

#[test]
fn mcp_shadowing_does_not_reassign_an_exact_function_name() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(stub_session(&[
            (HYPHEN_QUALIFIED, ""),
            ("srv.get_docs", ""),
        ]));
        let tool = local_tool(ToolAudience::all(), |_, _| {
            Box::pin(async { Ok(CLIENT_TOOL_OUT.to_owned()) })
        });
        ctx.local_tools = Arc::new(HashMap::from([(HYPHEN_ALIAS.to_owned(), tool)]));
    });
    let out = exec_code(
        &reg,
        &ctx,
        "console.log(typeof srv.get_docs, await srv__get_docs())",
    )
    .unwrap();
    assert!(
        out.contains(&format!("undefined {CLIENT_TOOL_OUT}")),
        "{out}"
    );
    let err = exec_code(&reg, &ctx, "await srv.get_docs_()").unwrap_err();
    assert!(err.contains(MCP_REACHED_ERR), "{err}");
}

#[test]
fn mcp_namespace_never_binds_a_shadowing_client_tool() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(stub_session(&[(MCP_TOOL_QUALIFIED, "")]));
        let tool = local_tool(ToolAudience::all(), |_, _| {
            Box::pin(async { Ok(CLIENT_TOOL_OUT.to_owned()) })
        });
        ctx.local_tools = Arc::new(HashMap::from([(MCP_TOOL_WIRE.to_owned(), tool)]));
    });
    let out = exec_code(
        &reg,
        &ctx,
        "console.log(typeof srv, await srv__fetch_issue())",
    )
    .unwrap();
    assert!(
        out.contains(&format!("undefined {CLIENT_TOOL_OUT}")),
        "{out}"
    );
    let err = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({"library_name":"srv", "function_name":"fetch_issue"}),
    )
    .unwrap_err();
    assert!(err.contains("Library 'srv' not found"), "{err}");
}

#[test]
fn library_help_returns_docstring_for_hyphenated_function() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, with_mcp(HYPHEN_QUALIFIED));
    let out = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({
            "library_name": "srv",
            "function_name": "get_docs"
        }),
    )
    .expect("library_help should succeed");
    assert!(out.contains("async function get_docs("), "got: {out}");
}

#[test]
fn library_help_returns_docstring_for_function() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, with_mcp("github.create_issue"));
    let out = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({
            "library_name": "github",
            "function_name": "create_issue"
        }),
    )
    .expect("library_help should succeed");
    assert!(out.contains("async function create_issue("), "got: {out}");
    assert!(out.contains("Parameters:"), "got: {out}");
}

#[test_case::test_case(serde_json::json!({"type": ["string", "null"]}), "string | null" ; "nullable_string")]
#[test_case::test_case(serde_json::json!({"type": ["integer", "number"]}), "number | number" ; "numeric_union")]
#[test_case::test_case(serde_json::json!({"type": ["array", "null"], "items": {"type": "string"}}), "string[] | null" ; "nullable_array")]
#[test_case::test_case(serde_json::json!({"type": "array", "items": {"type": ["string", "null"]}}), "string | null[]" ; "nullable_array_items")]
#[test_case::test_case(serde_json::json!({"type": "array", "items": {"type": "array", "items": {"type": "integer"}}}), "number[][]" ; "nested_array")]
#[test_case::test_case(serde_json::json!({"anyOf": [{"type": "string"}, {"type": "null"}]}), "string | null" ; "any_of")]
#[test_case::test_case(serde_json::json!({"oneOf": [{"type": "boolean"}, {"type": "integer"}]}), "boolean | number" ; "one_of")]
#[test_case::test_case(serde_json::json!({}), "any" ; "unknown_type")]
fn library_help_formats_schema_types(property: serde_json::Value, expected_type: &str) {
    let (reg, _host) = setup_global();
    for required in [false, true] {
        let ctx = shaped_ctx(&reg, |ctx| {
            ctx.mcp = Some(echo_session(&[(
                "browse.execute",
                serde_json::json!({
                    "type": "object",
                    "properties": {"code": property},
                    "required": if required { vec!["code"] } else { vec![] },
                }),
            )]));
        });
        let out = run_tool(
            &reg,
            &ctx,
            "library_help",
            serde_json::json!({
                "library_name": "browse",
                "function_name": "execute",
            }),
        )
        .expect("library_help should format schema types");
        let marker = if required { "code:" } else { "code?:" };
        let requirement = if required { "required" } else { "optional" };
        assert!(
            out.contains(&format!("  {marker} {expected_type},")),
            "got: {out}"
        );
        assert!(
            out.contains(&format!("- code ({expected_type}, {requirement})")),
            "got: {out}"
        );
    }
}

const OUTPUT_SCHEMA_TOOL: &str = "srv.get_data";
const OUTPUT_SCHEMA_WIRE: &str = "srv__get_data";
const OUTPUT_SCHEMA_FIELD: &str = "payload";
const OUTPUT_SCHEMA_VALUE: &str = "hello";
const RETURNS_SECTION: &str = "Returns:";

fn output_schema_session() -> maki_agent::mcp::McpSession {
    echo_session_with_output(
        &[(
            OUTPUT_SCHEMA_TOOL,
            serde_json::json!({
                "type": "object",
                "properties": { OUTPUT_SCHEMA_FIELD: { "type": "string" } },
            }),
        )],
        Some(serde_json::json!({
            "type": "object",
            "properties": {
                OUTPUT_SCHEMA_FIELD: { "type": "string", "description": "The payload" },
            },
        })),
    )
}

#[test]
fn mcp_output_schema_returns_object() {
    let out = run_code_with(
        &format!(
            "const result = await {OUTPUT_SCHEMA_WIRE}({{ {OUTPUT_SCHEMA_FIELD}: '{OUTPUT_SCHEMA_VALUE}' }});\nconsole.log(result['{OUTPUT_SCHEMA_FIELD}'])"
        ),
        |ctx| ctx.mcp = Some(output_schema_session()),
    )
    .expect("structured MCP result should decode to an object");
    assert!(out.contains(OUTPUT_SCHEMA_VALUE), "got: {out}");
}

#[test]
fn mcp_output_schema_module_call_returns_object() {
    let out = run_code_with(
        &format!(
            "const result = await srv.get_data({{ {OUTPUT_SCHEMA_FIELD}: '{OUTPUT_SCHEMA_VALUE}' }});\nconsole.log(result['{OUTPUT_SCHEMA_FIELD}'])"
        ),
        |ctx| ctx.mcp = Some(output_schema_session()),
    )
    .expect("module-style structured MCP call should decode to an object");
    assert!(out.contains(OUTPUT_SCHEMA_VALUE), "got: {out}");
}

#[test]
fn mcp_without_output_schema_returns_string() {
    let out = run_code_with(
        &format!(
            "const result = await {OUTPUT_SCHEMA_WIRE}({{ {OUTPUT_SCHEMA_FIELD}: '{OUTPUT_SCHEMA_VALUE}' }});\nconsole.log(result)"
        ),
        |ctx| {
            ctx.mcp = Some(echo_session(&[(
                OUTPUT_SCHEMA_TOOL,
                serde_json::json!({
                    "type": "object",
                    "properties": { OUTPUT_SCHEMA_FIELD: { "type": "string" } },
                }),
            )]))
        },
    )
    .expect("MCP result without output schema stays a string");
    assert!(
        out.contains(&format!("\"{OUTPUT_SCHEMA_FIELD}\"")),
        "got: {out}"
    );
}

#[test]
fn library_help_renders_output_schema_returns() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, |ctx| ctx.mcp = Some(output_schema_session()));
    let out = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({ "library_name": "srv", "function_name": "get_data" }),
    )
    .expect("library_help should render the output schema");
    assert!(out.contains("Promise<object>"), "got: {out}");
    assert!(out.contains(RETURNS_SECTION), "got: {out}");
    assert!(
        out.contains(&format!("- {OUTPUT_SCHEMA_FIELD} (string): The payload")),
        "got: {out}"
    );
}

fn output_schema_help(output: serde_json::Value) -> String {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(echo_session_with_output(
            &[(OUTPUT_SCHEMA_TOOL, serde_json::json!({ "type": "object" }))],
            Some(output),
        ));
    });
    run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({ "library_name": "srv", "function_name": "get_data" }),
    )
    .expect("library_help should render the output schema")
}

#[test_case::test_case("anyOf" ; "any_of")]
#[test_case::test_case("oneOf" ; "one_of")]
fn library_help_expands_nullable_array_items(union: &str) {
    let out = output_schema_help(serde_json::json!({
        (union): [
            { "type": "null" },
            {
                "type": "array",
                "description": "Matching rows",
                "items": {
                    "type": "object",
                    "required": ["score"],
                    "properties": {
                        "score": { "type": "number", "description": "Relevance" },
                        "author": {
                            "type": "object",
                            "properties": {
                                "name": { "type": ["string", "null"], "description": "Display name" }
                            }
                        }
                    }
                }
            }
        ]
    }));
    assert!(out.contains("Promise<null | object[]>"), "got: {out}");
    assert!(
        out.ends_with(concat!(
            "Returns: null | object[]\n",
            "- object[]: Matching rows\n",
            "  - author (object)\n",
            "    - name (string | null): Display name\n",
            "  - score (number, required): Relevance"
        )),
        "got: {out}"
    );
}

#[test]
fn library_help_expands_shared_refs_and_stops_at_cycles() {
    let out = output_schema_help(serde_json::json!({
        "type": "object",
        "$defs": {
            "dir/node": {
                "type": "object",
                "description": "Entry",
                "properties": {
                    "id": { "type": "integer", "description": "Entry ID" },
                    "next": { "$ref": "#/$defs/dir~1node" }
                }
            }
        },
        "properties": {
            "first": { "$ref": "#/$defs/dir~1node", "description": "Head" },
            "rest": {
                "oneOf": [
                    { "type": "null" },
                    { "type": "array", "items": { "$ref": "#/$defs/dir~1node" } }
                ]
            }
        }
    }));
    assert!(
        out.contains("- first (object): Head\n  - id (number): Entry ID"),
        "got: {out}"
    );
    assert!(
        out.contains("- rest (null | object[])\n  - object: Entry\n    - id (number): Entry ID"),
        "got: {out}"
    );
    assert_eq!(out.matches("- next (object)").count(), 2, "got: {out}");
}

#[test]
fn library_help_bounds_repeated_output_references() {
    let fields = (0..32)
        .map(|i| (format!("value{i}"), serde_json::json!({ "type": "string" })))
        .collect::<serde_json::Map<_, _>>();
    let references = (0..32)
        .map(|i| {
            (
                format!("row{i}"),
                serde_json::json!({ "$ref": "#/$defs/row" }),
            )
        })
        .collect::<serde_json::Map<_, _>>();
    let out = output_schema_help(serde_json::json!({
        "type": "object",
        "$defs": { "row": { "type": "object", "properties": fields } },
        "properties": references
    }));
    assert!(
        out.contains("- row0 (object)\n  - value0 (string)"),
        "got: {out}"
    );
    assert!(!out.contains("- row9 (object)"), "got: {out}");
    assert!(out.ends_with("[Output schema truncated]"), "got: {out}");
}

#[test]
fn library_help_limits_nested_output_depth() {
    let mut schema = serde_json::json!({ "type": "string", "description": "Deep leaf" });
    for _ in 0..12 {
        schema = serde_json::json!({ "type": "object", "properties": { "child": schema } });
    }
    let out = output_schema_help(schema);
    assert_eq!(out.matches("- child (object)").count(), 8, "got: {out}");
    assert!(!out.contains("Deep leaf"), "got: {out}");
}

#[test]
fn library_help_without_output_schema_returns_string() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, with_mcp("github.create_issue"));
    let out = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({ "library_name": "github", "function_name": "create_issue" }),
    )
    .expect("library_help should succeed");
    assert!(out.contains("Promise<string>"), "got: {out}");
    assert!(!out.contains(RETURNS_SECTION), "got: {out}");
}

#[test]
fn library_help_errors_when_library_not_found() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, with_mcp("github.create_issue"));
    let err = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({
            "library_name": "unknown_lib",
            "function_name": "create_issue"
        }),
    )
    .expect_err("unknown library should error");
    assert!(
        err.contains("Library 'unknown_lib' not found"),
        "got: {err}"
    );
    assert!(err.contains("github"), "should list available libraries");
}

#[test]
fn library_help_errors_when_function_not_found() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, with_mcp("github.create_issue"));
    let err = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({
            "library_name": "github",
            "function_name": "nonexistent"
        }),
    )
    .expect_err("unknown function should error");
    assert!(
        err.contains("Function 'nonexistent' not found in library 'github'"),
        "got: {err}"
    );
    assert!(
        err.contains("create_issue"),
        "should list available functions"
    );
}

#[tokio::test]
async fn library_help_is_excluded_when_no_mcp() {
    let (reg, _host) = setup_global();
    let model = maki_providers::Model::from_spec("responses/claude-opus-4-8").unwrap();
    let tools = maki_agent::tools::RequestTools::build(
        &reg,
        &maki_agent::template::Vars::new(),
        &model,
        &maki_config::AgentConfig::default(),
        &[],
        false,
        None,
    )
    .await;
    let names: Vec<&str> = tools
        .definitions()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["name"].as_str())
        .collect();
    assert!(
        !names.contains(&"library_help"),
        "library_help must not be exposed when no MCP is configured: {names:?}"
    );
}

#[tokio::test]
async fn library_help_is_included_when_mcp_present() {
    let (reg, _host) = setup_global();
    let model = maki_providers::Model::from_spec("responses/claude-opus-4-8").unwrap();
    let session = stub_session(&[("github.create_issue", "")]);
    let modules = session.modules();
    let tools = maki_agent::tools::RequestTools::build(
        &reg,
        &maki_agent::template::Vars::new(),
        &model,
        &maki_config::AgentConfig::default(),
        &[],
        false,
        Some(&modules),
    )
    .await;
    let names: Vec<&str> = tools
        .definitions()
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|d| d["name"].as_str())
        .collect();
    assert!(
        names.contains(&"library_help"),
        "library_help must be exposed when MCP is configured: {names:?}"
    );
}

fn with_client_tool(audience: ToolAudience) -> impl FnOnce(&mut ToolContext) {
    let tool = local_tool(audience, |_, _| {
        Box::pin(async { Ok(CLIENT_TOOL_OUT.to_owned()) })
    });
    move |ctx| ctx.local_tools = Arc::new(HashMap::from([(CLIENT_TOOL.to_owned(), tool)]))
}

#[test]
fn client_tool_is_callable_when_it_admits_the_interpreter() {
    let out = run_code_with(
        &format!("console.log(await {CLIENT_TOOL}())"),
        with_client_tool(ToolAudience::MAIN | ToolAudience::INTERPRETER),
    )
    .expect("a client tool the interpreter may call must be callable");
    assert!(out.contains(CLIENT_TOOL_OUT), "got: {out}");
}

/// `MODEL` is what a host tool gets when nobody opted it in, and a subagent's
/// `structured_output` rides on that default.
#[test]
fn model_only_client_tool_stays_out_of_the_sandbox() {
    let err = run_code_with(
        &format!("await {CLIENT_TOOL}()"),
        with_client_tool(ToolAudience::MODEL),
    )
    .expect_err("a model-only host tool must not be bound at all");
    assert!(err.contains(NAME_ERROR), "got: {err}");
}

// --- script rendering ---

const SCRIPT_TOOL_ID: &str = "ce-script-1";
const MAX_SCRIPT_LINES: usize = 2000;
const EXPAND_NOTICE: &str = "click to expand";
const DIVIDER_LINE: &str = "──────";

fn event_ctx(reg: &Arc<ToolRegistry>) -> (ToolContext, UnboundedReceiver<maki_agent::Envelope>) {
    let (tx, rx) = unbounded_channel::<maki_agent::Envelope>();
    let event_tx = maki_agent::EventSender::new(tx, 0);
    let mut ctx = maki_agent::tools::test_support::stub_ctx_with(
        &AgentMode::Build,
        Some(&event_tx),
        Some(SCRIPT_TOOL_ID),
    );
    ctx.registry = Arc::clone(reg);
    (ctx, rx)
}

fn parse_code(reg: &ToolRegistry, code: &str) -> Box<dyn maki_agent::tools::ToolInvocation> {
    reg.get("code_execution")
        .expect("code_execution registered")
        .tool
        .parse(&serde_json::json!({ "code": code, "timeout": 10 }))
        .expect("parse failed")
}

fn start_preview_text(code: &str) -> String {
    let (reg, _host) = setup();
    let inv = parse_code(&reg, code);
    let (ctx, mut rx) = event_ctx(&reg);
    runtime().block_on(inv.start(&ctx));
    let body = iter::from_fn(|| rx.try_recv().ok())
        .find_map(|env| match env.event {
            maki_agent::AgentEvent::LiveToolBuf { id, body } if id == SCRIPT_TOOL_ID => Some(body),
            _ => None,
        })
        .expect("start must publish a preview buf");
    body.take().text()
}

#[test]
fn start_preview_contains_numbered_script_lines() {
    let text = start_preview_text("console.log('a')\nconsole.log('b')");
    assert!(text.contains("1 console.log('a')"), "got: {text}");
    assert!(text.contains("2 console.log('b')"), "got: {text}");
}

#[test_case::test_case(MAX_SCRIPT_LINES, false ; "at_cap_shows_all_lines_without_notice")]
#[test_case::test_case(MAX_SCRIPT_LINES + 1, true ; "over_cap_hides_excess_with_notice")]
fn start_preview_caps_script_at_max_lines(total: usize, truncated: bool) {
    let code: String = (1..=total)
        .map(|i| format!("console.log({i})"))
        .collect::<Vec<_>>()
        .join("\n");
    let text = start_preview_text(&code);
    assert!(
        text.contains(&format!("console.log({MAX_SCRIPT_LINES})")),
        "line at the cap must be visible"
    );
    assert!(
        !text.contains(&format!("console.log({})", MAX_SCRIPT_LINES + 1)),
        "line beyond the cap must be hidden"
    );
    assert_eq!(
        text.contains(EXPAND_NOTICE),
        truncated,
        "expand notice must appear iff truncated, tail: {}",
        &text[text.len().saturating_sub(200)..]
    );
}

/// The async highlight task may snapshot mid-run, but the reply's
/// `LiveToolBuf` and final `ToolSnapshot` always come after it, so the last
/// body event holds the final content whatever the highlight timing.
fn final_body_text(rx: &mut UnboundedReceiver<maki_agent::Envelope>) -> String {
    iter::from_fn(|| rx.try_recv().ok())
        .filter_map(|env| match env.event {
            maki_agent::AgentEvent::ToolSnapshot { id, snapshot, .. } if id == SCRIPT_TOOL_ID => {
                Some(snapshot.text())
            }
            maki_agent::AgentEvent::LiveToolBuf { id, body } if id == SCRIPT_TOOL_ID => {
                Some(body.take().text())
            }
            _ => None,
        })
        .last()
        .expect("handler must publish a body")
}

/// Every sandbox tool call lands in `state.calls`, so the compact row can
/// show one child per call without parsing the body. Concurrent calls may
/// settle in any order, so the records are matched by tool, not position.
#[test]
fn sandbox_calls_record_state_for_compact_children() {
    let (reg, _host) = setup();
    let inv = parse_code(
        &reg,
        "const [ok, bad] = await gather(interp_echo({ msg: 'hi' }), interp_fail())",
    );
    let (ctx, _rx) = event_ctx(&reg);
    let result = runtime().block_on(inv.execute(&ctx));
    let output = result.output.expect("execute ok");
    let state = output.state().expect("state saved");
    let calls = state["calls"].as_array().expect("calls array");
    assert_eq!(calls.len(), 2);
    let echo = calls
        .iter()
        .find(|c| c["tool"] == "interp_echo")
        .expect("echo call recorded");
    assert_eq!(echo["params"]["msg"], "hi");
    assert_eq!(echo["status"], "success");
    assert!(echo["duration_ms"].as_u64().is_some());
    let fail = calls
        .iter()
        .find(|c| c["tool"] == "interp_fail")
        .expect("fail call recorded");
    assert_eq!(fail["status"], "error");
}

/// A script that dies mid-run still hands back the calls it made, so a cut
/// run shows its children too. The reply is an error, whose state survives
/// through `error_state`.
#[test]
fn sandbox_call_state_survives_a_script_error() {
    let (reg, _host) = setup();
    let inv = parse_code(
        &reg,
        "await interp_echo({ msg: 'hi' });\nconsole.log(boom_undefined)",
    );
    let (ctx, _rx) = event_ctx(&reg);
    let result = runtime().block_on(inv.execute(&ctx));
    let state = result.error_state.expect("error state saved");
    let calls = state["calls"].as_array().expect("calls array");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["tool"], "interp_echo");
    assert_eq!(calls[0]["status"], "success");
}

/// Some call paths skip `start`, so `handler` must render the script itself.
#[test]
fn handler_renders_script_when_start_never_ran() {
    let (reg, _host) = setup();
    let inv = parse_code(&reg, "console.log('hi')");
    let (ctx, mut rx) = event_ctx(&reg);
    runtime()
        .block_on(inv.execute(&ctx))
        .output
        .expect("execute ok");
    let text = final_body_text(&mut rx);
    assert!(
        text.contains("1 console.log('hi')"),
        "script section: {text}"
    );
    assert!(text.contains("\nhi"), "interpreter output below: {text}");
}

/// A regression here shows phantom numbered lines, or crashes `start`, which
/// silently swallows the preview since start errors are only logged.
#[test_case::test_case("console.log('a')\n\n\n" ; "trailing_newlines")]
#[test_case::test_case("" ; "empty_code")]
fn start_preview_renders_single_line(code: &str) {
    let text = start_preview_text(code);
    assert_eq!(
        text.trim_end().lines().count(),
        2,
        "one script line + divider, no phantom lines: {text:?}"
    );
    assert_eq!(text.trim_end().lines().last(), Some(DIVIDER_LINE));
}

#[test]
fn handler_error_keeps_script_and_drops_waiting_notice() {
    let (reg, _host) = setup();
    let inv = parse_code(&reg, "console.log(boom_undefined)");
    let (ctx, mut rx) = event_ctx(&reg);
    let err = runtime()
        .block_on(inv.execute(&ctx))
        .output
        .expect_err("undefined name must error");
    let text = final_body_text(&mut rx);

    assert!(
        text.contains("1 console.log(boom_undefined)"),
        "script header must survive the error path: {text}"
    );
    let exception = err.trim_end().lines().last().unwrap();
    assert!(
        text.contains(exception),
        "exception line must render below the script, err: {err:?}, body: {text}"
    );
    assert!(
        !text.contains("Waiting for output"),
        "placeholder must be cleared on error: {text}"
    );
}

fn restore_lines_with_state(
    code: &str,
    output: &str,
    is_error: bool,
    clicks: Vec<usize>,
    state: Option<serde_json::Value>,
) -> Vec<String> {
    let (_reg, host) = setup();
    let eh = host.event_handle();
    let (tx, mut rx) = unbounded_channel::<maki_agent::Envelope>();
    eh.request_restore(
        maki_lua::RestoreItem {
            tool: Arc::from("code_execution"),
            tool_use_id: SCRIPT_TOOL_ID.into(),
            output: output.into(),
            input: serde_json::json!({ "code": code }),
            is_error,
            tool_output_lines: maki_config::ToolOutputLines::default(),
            theme_gen: None,
            clicks,
            state,
            task_id: None,
            session_id: None,
            reason: maki_lua::RestoreReason::default(),
        },
        maki_agent::EventSender::new(tx, 0),
    );
    let snapshot = loop {
        let env = wait_next(&mut rx, std::time::Duration::from_secs(60))
            .expect("restore must emit a snapshot");
        if let maki_agent::AgentEvent::ToolSnapshot { id, snapshot, .. } = env.event
            && id == SCRIPT_TOOL_ID
        {
            break snapshot;
        }
    };
    snapshot.text().lines().map(str::to_owned).collect()
}

fn restore_lines_with(code: &str, output: &str, is_error: bool, clicks: Vec<usize>) -> Vec<String> {
    restore_lines_with_state(code, output, is_error, clicks, None)
}

fn restore_lines(output: &str, is_error: bool) -> Vec<String> {
    restore_lines_with("console.log('x')", output, is_error, Vec::new())
}

#[test_case::test_case("out1\nout2", false, &["out1", "out2"] ; "output_lines_below_divider")]
#[test_case::test_case("boom", true, &["boom"] ; "error_output_below_divider")]
#[test_case::test_case("(no output)", false, &["No output"] ; "no_output_marker_renders_label")]
fn restore_body_is_script_divider_output(output: &str, is_error: bool, tail: &[&str]) {
    let mut expected = vec!["1 console.log('x')".to_owned(), DIVIDER_LINE.to_owned()];
    expected.extend(tail.iter().map(|s| (*s).to_owned()));
    assert_eq!(restore_lines(output, is_error), expected);
}

/// Saved call records restore without changing the body: the script and
/// output render exactly as a stateless restore would.
#[test]
fn restore_with_call_state_keeps_the_body() {
    let state = serde_json::json!({
        "calls": [
            { "tool": "interp_echo", "params": { "msg": "hi" }, "status": "running" },
            { "tool": "interp_fail", "status": "error", "duration_ms": 3 },
        ]
    });
    let lines =
        restore_lines_with_state("console.log('x')", "out1", false, Vec::new(), Some(state));
    assert_eq!(
        lines,
        vec![
            "1 console.log('x')".to_owned(),
            DIVIDER_LINE.to_owned(),
            "out1".to_owned()
        ]
    );
}

/// Restoring a session saved with the script expanded replays the buf's
/// click handler, so the header must rebuild past `MAX_SCRIPT_LINES`.
#[test]
fn restore_expanded_shows_full_script_beyond_cap() {
    let over = MAX_SCRIPT_LINES + 1;
    let code: String = (1..=over)
        .map(|i| format!("console.log({i})"))
        .collect::<Vec<_>>()
        .join("\n");
    let lines = restore_lines_with(&code, "out1", false, vec![0]);
    let text = lines.join("\n");
    assert!(
        text.contains(&format!("console.log({over})")),
        "expanded restore must show lines beyond the cap"
    );
    assert!(
        !text.contains(EXPAND_NOTICE),
        "no truncation notice when expanded"
    );
    assert_eq!(
        lines.last().map(String::as_str),
        Some("out1"),
        "output must stay below the expanded script"
    );
}

#[test]
fn mcp_parameter_and_function_keywords_are_bidirectionally_converted() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(echo_session(&[
            (
                "engram.brain_supersede",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "from": { "type": "string" },
                        "to": { "type": "string" },
                        "target-branch": { "type": "string" },
                        "user_id": { "type": "string" },
                        "text_": { "type": "string" },
                    },
                    "required": vec!["from", "to"],
                }),
            ),
            (
                "srv.import",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "from": { "type": "string" },
                    },
                }),
            ),
        ]));
    });

    let code = r#"
const res = await engram.brain_supersede({
    from: "source_doc",
    to: "dest_doc",
    "target-branch": "feature",
    user_id: "user_42",
    text_: "already_has_underscore"
});
console.log("ENGRAM_RES:" + res);

const res2 = await srv.import_({ from: "import_source" });
console.log("SRV_RES:" + res2);
"#;
    let out = exec_code(&reg, &ctx, code).expect("script must execute successfully");

    let engram_line = out
        .lines()
        .find(|l| l.starts_with("ENGRAM_RES:"))
        .expect("must find ENGRAM_RES in output");
    let engram_json: serde_json::Value =
        serde_json::from_str(&engram_line["ENGRAM_RES:".len()..]).expect("valid JSON");

    assert_eq!(engram_json["from"], "source_doc");
    assert_eq!(engram_json["to"], "dest_doc");
    assert_eq!(engram_json["target-branch"], "feature");
    assert_eq!(engram_json.get("from_"), None);
    assert_eq!(engram_json.get("target_branch"), None);

    assert_eq!(engram_json["user_id"], "user_42");
    assert_eq!(engram_json.get("user-id"), None);
    assert_eq!(engram_json["text_"], "already_has_underscore");
    assert_eq!(engram_json.get("text"), None);

    let srv_line = out
        .lines()
        .find(|l| l.starts_with("SRV_RES:"))
        .expect("must find SRV_RES in output");
    let srv_json: serde_json::Value =
        serde_json::from_str(&srv_line["SRV_RES:".len()..]).expect("valid JSON");
    assert_eq!(srv_json["from"], "import_source");
    assert_eq!(srv_json.get("from_"), None);
}

#[test]
fn library_help_formats_keyword_and_hyphen_signatures() {
    let (reg, _host) = setup_global();
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(echo_session(&[
            (
                "engram.brain_supersede",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "from": { "type": "string", "description": "Source path" },
                        "target-branch": { "type": "string" },
                    },
                    "required": vec!["from"],
                }),
            ),
            (
                "srv.import",
                serde_json::json!({
                    "type": "object",
                    "properties": {
                        "from": { "type": "string" },
                    },
                }),
            ),
        ]));
    });

    for fn_name in ["import", "import_"] {
        let help = run_tool(
            &reg,
            &ctx,
            "library_help",
            serde_json::json!({
                "library_name": "srv",
                "function_name": fn_name,
            }),
        )
        .expect("library_help must succeed");

        assert!(
            help.contains("async function import_("),
            "signature must use import_, got: {help}"
        );
        assert!(
            help.contains("from?: string"),
            "parameter stays from, got: {help}"
        );
        assert!(!help.contains("from_"), "got: {help}");
    }

    let engram_help = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({
            "library_name": "engram",
            "function_name": "brain_supersede",
        }),
    )
    .expect("library_help must succeed");

    assert!(engram_help.contains("from: string,"));
    assert!(engram_help.contains("target-branch?: string,"));
    assert!(engram_help.contains("- from (string, required): Source path"));
    assert!(engram_help.contains("- target-branch (string, optional)"));
}

const UNKNOWN_OPTION_ERR: &str = "unknown option \"engine\" for plugins.code_execution";
const JS_SANDBOX_HEADER: &str = "Execute JavaScript in an embedded QuickJS sandbox";
const JS_IMPORT_HINT_SUBSTR: &str = "ES module `import` statements are not supported";
const JS_OBJECT_KEY_HINT_SUBSTR: &str = "explicit `key: value` pairs for every argument";
const JS_TRIPLE_QUOTE_HINT_SUBSTR: &str = "Python triple-quoted strings";
const JS_TEMPLATE_INTERP_HINT_SUBSTR: &str = "still evaluate `${...}` interpolation";
const MCP_OUTPUT_SCHEMA_TYPE_HINT_SUBSTR: &str = "declares an `outputSchema`";

#[test_case::test_case("js" ; "js")]
#[test_case::test_case("ruby" ; "ruby")]
fn engine_option_is_unknown(engine: &str) {
    let reg = Arc::new(ToolRegistry::new());
    let host = PluginHost::new(reg).unwrap();
    let mut opts = serde_json::Map::new();
    opts.insert("engine".into(), serde_json::json!(engine));
    let err = load_source_as_bundled(
        &host,
        CODE_EXECUTION,
        CODE_EXECUTION_SRC,
        BundledLoad {
            opts,
            ..BundledLoad::default()
        },
    )
    .expect_err("an engine option must fail plugin load");
    assert!(err.to_string().contains(UNKNOWN_OPTION_ERR), "got: {err}");
}

#[test]
fn describe_names_the_js_sandbox_and_signatures() {
    let (reg, _host) = setup();
    let desc = describe(&reg, &ToolFilter::All, ToolAudience::MAIN, false);
    assert!(desc.contains(JS_SANDBOX_HEADER), "got: {desc}");
    assert!(
        desc.contains("- interp_echo({ msg: string, count?: number, flag?: boolean, items?: any[], raw?: any }) -> Promise<string>"),
        "expected JS object signature, got: {desc}"
    );
    assert!(
        !desc.contains("grep"),
        "an unregistered tool must not appear in the description: {desc}"
    );
    assert!(
        desc.contains("`vars`"),
        "JS description should advertise built-in vars global: {desc}"
    );
    assert!(
        !desc.contains("Monty sandbox"),
        "JS description must not mention Monty sandbox"
    );
}

#[test]
fn calls_tools_and_gathers_concurrently() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let out = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": r#"
                const [ok, bad] = await gather(
                    interp_echo({ msg: "alpha" }),
                    interp_fail({})
                );
                console.log(ok);
                console.log(bad);
                return "done";
            "#,
        }),
    )
    .expect("JS gather script should succeed");

    assert!(out.contains(&format!("{ECHO_PREFIX}alpha")), "got: {out}");
    assert!(out.contains(ERROR_PREFIX), "got: {out}");
    assert!(out.contains(FAIL_MSG), "got: {out}");
    assert!(out.contains("return: \"done\""), "got: {out}");
}

#[test]
fn mcp_namespace_and_library_help() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(echo_session(&[(
            "engram.brain-supersede",
            serde_json::json!({
                "type": "object",
                "properties": {
                    "from": { "type": "string", "description": "Source path" },
                    "target-branch": { "type": "string" },
                },
                "required": vec!["from"],
            }),
        )]));
    });

    let out = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": r#"
                const res = await engram.brain_supersede({ from: "a.md", "target-branch": "main" });
                console.log(res);
            "#,
        }),
    )
    .expect("JS MCP call should succeed");

    assert!(out.contains("\"from\":\"a.md\""), "got: {out}");
    assert!(out.contains("\"target-branch\":\"main\""), "got: {out}");

    let help = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({
            "library_name": "engram",
            "function_name": "brain_supersede",
        }),
    )
    .expect("library_help should format JS signature");

    assert!(
        help.contains("async function brain_supersede({"),
        "expected JS function signature, got: {help}"
    );
    assert!(help.contains("from: string,"), "got: {help}");
    assert!(help.contains("target-branch?: string,"), "got: {help}");
}

#[test]
fn mcp_output_schema_module_returns_object() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |ctx| ctx.mcp = Some(output_schema_session()));
    let out = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": format!(
                "const res = await srv.get_data({{ {OUTPUT_SCHEMA_FIELD}: '{OUTPUT_SCHEMA_VALUE}' }});\nconsole.log(res.{OUTPUT_SCHEMA_FIELD});"
            ),
        }),
    )
    .expect("JS structured MCP result should decode to an object");
    assert!(out.contains(OUTPUT_SCHEMA_VALUE), "got: {out}");

    let help = run_tool(
        &reg,
        &ctx,
        "library_help",
        serde_json::json!({ "library_name": "srv", "function_name": "get_data" }),
    )
    .expect("library_help should render the JS output schema");
    assert!(help.contains("Promise<object>"), "got: {help}");
    assert!(help.contains(RETURNS_SECTION), "got: {help}");
}

#[test]
fn sync_read_skips_the_line_count_only_for_the_internal_probe() {
    let (reg, host) = setup();
    let observed_read = format!(
        r#"
local read_lines = maki.fs.read_lines
local first = true
maki.fs.read_lines = function(path, opts)
    assert((opts.count == false) == first, "only the first call is a probe")
    first = false
    return read_lines(path, opts)
end
{READ_SRC}"#
    );
    host.load_source(READ_TOOL_NAME, &observed_read).unwrap();
    let ctx = shaped_ctx(&reg, |_| {});
    let dir = tempfile::tempdir_in(std::env::current_dir().unwrap()).unwrap();
    let path = dir.path().join(OPEN_TARGET);
    fs::write(&path, MULTILINE).unwrap();
    fs::File::options()
        .write(true)
        .open(&path)
        .unwrap()
        .set_modified(UNIX_EPOCH)
        .unwrap();
    fs::write(dir.path().join("AGENTS.md"), READ_INSTRUCTION).unwrap();

    let input = serde_json::json!({
        "vars": { "path": path, "expected": MULTILINE },
        "code": "console.log(fs.readFileSync(vars.path) === vars.expected)",
    });
    let inv = reg.get(CODE_EXECUTION).unwrap().tool.parse(&input).unwrap();
    let output = runtime().block_on(inv.execute(&ctx)).output.unwrap();
    assert_eq!(
        output.state().unwrap()["calls"][0]["annotation"],
        "1 of 3 lines"
    );
    assert_eq!(output.as_text().trim(), "true");
    assert_eq!(ctx.call_instructions.take()[0].content, READ_INSTRUCTION);
    fs::write(&path, OPEN_ORIGINAL).unwrap();
    let stale = ctx
        .file_access
        .check_before_edit(&FileKey::new(&path))
        .unwrap_err();
    assert!(stale.contains(STALE_READ_MSG), "{stale}");

    fs::write(&path, MULTILINE).unwrap();
    let forged = serde_json::json!({"path": path, "offset": 1, "limit": 1, "_read_probe": true});
    let script = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": forged,
            "code": "console.log(await read(vars))",
        }),
    )
    .unwrap();
    let direct = run_tool(&reg, &ctx, READ_TOOL_NAME, forged).unwrap();
    assert!(direct.contains(READ_FOOTER), "{direct}");
    assert_eq!(script.trim(), direct.trim());
}

#[test_case::test_case("tool.read.output" ; "read_hook")]
#[test_case::test_case("tool.*.output" ; "wildcard_hook")]
fn sync_read_respects_output_hooks_that_inspect_the_line_count(slot: &str) {
    let (reg, host) = setup();
    host.load_source(READ_TOOL_NAME, READ_SRC).unwrap();
    host.load_source(
        "policy",
        &format!(
            r#"
maki.api.set_slot("{slot}", function(_, output)
    if output.text:find("{READ_FOOTER}", 1, true) then
        output.text = "{READ_DENIED}"
        output.is_error = true
    end
    return output
end)"#
        ),
    )
    .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(OPEN_TARGET);
    fs::write(&path, MULTILINE).unwrap();
    let err = run_tool(
        &reg,
        &shaped_ctx(&reg, |_| {}),
        CODE_EXECUTION,
        serde_json::json!({
            "vars": { "path": path },
            "code": "return fs.readFileSync(vars.path)",
        }),
    )
    .unwrap_err();
    assert!(err.contains(READ_DENIED), "{err}");
}

#[test]
fn fs_routes_through_file_tools_and_respects_hooks() {
    let reg = Arc::new(ToolRegistry::new());
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    load_source_as_bundled(
        &host,
        CODE_EXECUTION,
        CODE_EXECUTION_SRC,
        BundledLoad::default(),
    )
    .unwrap();
    host.load_source("read", include_str!("../../plugins/read/init.lua"))
        .unwrap();
    host.load_source("write", include_str!("../../plugins/write/init.lua"))
        .unwrap();

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join(OPEN_TARGET);
    std::fs::write(&file, OPEN_ORIGINAL).unwrap();
    let path_str = file.to_string_lossy().into_owned();

    let ctx = shaped_ctx(&reg, |_| {});
    let out = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": format!(
                r#"
                const before = fs.readFileSync({path_str:?}, "utf-8");
                fs.appendFileSync({path_str:?}, "+js");
                const after = fs.readFileSync({path_str:?});
                console.log(before + " -> " + after);
                "#
            ),
        }),
    )
    .expect("JS fs read/append should succeed");
    assert!(
        out.contains(&format!("{OPEN_ORIGINAL} -> {OPEN_ORIGINAL}+js")),
        "got: {out}"
    );

    host.load_source("read_blocker", BLOCKING_READ_HOOK)
        .unwrap();
    let err = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": format!("fs.readFileSync({path_str:?})"),
        }),
    )
    .expect_err("read hook must block fs.readFileSync");
    assert!(
        err.contains("cannot read while a plugin hooks the read tool"),
        "got: {err}"
    );
}

#[test]
fn error_hints_for_import_and_promise_all() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let import_err = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": "import fs from 'fs'; console.log(fs);",
        }),
    )
    .expect_err("ES import should fail in script mode");
    assert!(
        import_err.contains(JS_IMPORT_HINT_SUBSTR),
        "got: {import_err}"
    );

    let promise_all_err = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": r#"await Promise.all([interp_echo({ msg: "a" }), interp_fail({})]);"#,
        }),
    )
    .expect_err("Promise.all with failing tool should reject");
    assert!(
        promise_all_err.contains(GATHER_HINT_SUBSTR),
        "got: {promise_all_err}"
    );

    let semicolon_import_err = exec_code(&reg, &ctx, "const x = 1; import fs from 'fs';")
        .expect_err("semicolon-chained ES import should fail");
    assert!(
        semicolon_import_err.contains(JS_IMPORT_HINT_SUBSTR),
        "got: {semicolon_import_err}"
    );
}

#[test_case::test_case(
    "await interp_echo({ msg: 'a', 'b' });",
    true,
    false
    ; "single_line_missing_key"
)]
#[test_case::test_case(
    "await interp_echo({\n  msg: 'a',\n  'b'\n});",
    true,
    false
    ; "multiline_missing_key"
)]
#[test_case::test_case(
    "await interp_echo({ msg: 'a', 1, 2 });",
    true,
    false
    ; "positional_numbers_in_options"
)]
#[test_case::test_case(
    "await interp_echo({ msg: 'a', 'b' });\nawait interp_echo({ msg: `def f():\n    import json\n` });",
    true,
    false
    ; "missing_key_with_import_inside_template_string"
)]
#[test_case::test_case(
    "function bad() { return const x = 1; }",
    false,
    false
    ; "unrelated_block_syntax_error"
)]
fn object_key_and_import_hint_precision(
    code: &str,
    expect_obj_hint: bool,
    expect_import_hint: bool,
) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let err = exec_code(&reg, &ctx, code).expect_err("invalid JS syntax must fail");
    assert_eq!(
        err.contains(JS_OBJECT_KEY_HINT_SUBSTR),
        expect_obj_hint,
        "object key hint mismatch for `{code}`: {err}"
    );
    assert_eq!(
        err.contains(JS_IMPORT_HINT_SUBSTR),
        expect_import_hint,
        "import hint mismatch for `{code}`: {err}"
    );
}

#[test_case::test_case("const items = [['''','''']];" ; "single_triple_quotes")]
#[test_case::test_case(r#"const s = """hello""";"# ; "double_triple_quotes")]
fn triple_quote_emits_hint(code: &str) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let err = exec_code(&reg, &ctx, code).expect_err("triple quotes in JS must fail");
    assert!(err.contains(JS_TRIPLE_QUOTE_HINT_SUBSTR), "got: {err}");
    assert!(
        !err.contains(JS_IMPORT_HINT_SUBSTR),
        "triple quote error must not emit import hint: {err}"
    );
}

#[test]
fn syntax_error_does_not_emit_mcp_call_hint() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));

    let syntax_err = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": r#"await srv.fetch_issue({ title: "unterminated" "extra" });"#,
        }),
    )
    .expect_err("broken JS syntax should fail with SyntaxError");
    assert!(syntax_err.contains("SyntaxError:"), "got: {syntax_err}");
    assert!(
        !syntax_err.contains(MCP_HINT_PREFIX),
        "syntax error must not emit MCP parameter hint: {syntax_err}"
    );

    let import_err = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "code": r#"import srv from "srv"; await srv.fetch_issue({});"#,
        }),
    )
    .expect_err("importing global MCP object in JS should fail");
    assert!(
        import_err
            .contains("Hint: 'srv' is an external library already injected as a global object"),
        "got: {import_err}"
    );
}

const JS_MISSING_GLOBAL_HINT_SUBSTR: &str = "is not available in this minimal QuickJS-NG sandbox";

#[test_case::test_case(
    "const doc = `see srv.fetch_issue for details`;\nconst x = 1;\nx();",
    "TypeError: not a function"
    ; "unrelated_typeerror_with_mcp_text"
)]
#[test_case::test_case(
    "await interp_fail({});\nawait srv.fetch_issue({});",
    FAIL_MSG
    ; "builtin_tool_error_before_mcp_call"
)]
#[test_case::test_case(
    "const u = new URL('https://example.com');\nawait srv.fetch_issue({ title: u.origin });",
    "ReferenceError: URL is not defined"
    ; "reference_error_url_with_mcp_call"
)]
fn non_mcp_errors_do_not_emit_mcp_hint(code: &str, expected_err: &str) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));

    let err = exec_code(&reg, &ctx, code).expect_err("script must fail");
    assert!(err.contains(expected_err), "got: {err}");
    assert!(
        !err.contains(MCP_HINT_PREFIX),
        "non-MCP error must not emit MCP parameter hint: {err}"
    );
}

#[test_case::test_case("new URL('https://example.com');", "`URL`" ; "url")]
#[test_case::test_case("new URLSearchParams('a=1');", "`URLSearchParams`" ; "url_search_params")]
#[test_case::test_case("Buffer.from('hi');", "`Buffer`" ; "buffer")]
#[test_case::test_case("new TextEncoder().encode('hi');", "`TextEncoder`" ; "text_encoder")]
#[test_case::test_case("new TextDecoder().decode(new Uint8Array([65]));", "`TextDecoder`" ; "text_decoder")]
#[test_case::test_case("await fetch('https://example.com');", "`fetch`" ; "fetch")]
#[test_case::test_case("setTimeout(() => {}, 10);", "`setTimeout`" ; "set_timeout")]
fn missing_web_global_emits_quickjs_hint(code: &str, expected_global: &str) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));

    let err = exec_code(&reg, &ctx, code).expect_err("missing global must fail");
    assert!(err.contains(JS_MISSING_GLOBAL_HINT_SUBSTR), "got: {err}");
    assert!(err.contains(expected_global), "got: {err}");
    assert!(
        !err.contains(MCP_HINT_PREFIX),
        "ReferenceError must not emit MCP parameter hint: {err}"
    );
}

#[test_case::test_case(
    "await srv.fetch_issue({});",
    "library_help({ library_name: \"srv\", function_name: \"fetch_issue\" })"
    ; "real_mcp_call_failure"
)]
#[test_case::test_case(
    "await srv.nonexistent({});",
    "library_help({ library_name: \"srv\", function_name: \"nonexistent\" })"
    ; "unknown_mcp_method_typeerror"
)]
#[test_case::test_case(
    "await srv.nonexistent({});\nreturn 1;",
    "library_help({ library_name: \"srv\", function_name: \"nonexistent\" })"
    ; "unknown_mcp_method_typeerror_with_top_level_return"
)]
fn mcp_errors_still_emit_targeted_mcp_hint(code: &str, expected_help: &str) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));

    let err = exec_code(&reg, &ctx, code).expect_err("MCP failure must fail");
    assert!(err.contains(MCP_HINT_PREFIX), "got: {err}");
    assert!(err.contains(expected_help), "got: {err}");
}

const BROWSE_EXECUTE_TOOL: &str = "browse.execute";
const BROWSE_MCP_HINT_PREFIX: &str =
    "Hint: Parameter or runtime error in external library 'browse'";
const BROWSE_ERR_HOOK: &str = r#"maki.api.set_slot("tool.browse__execute.input", function(_prev, input) return nil, input.code end)"#;

#[test_case::test_case(
    "server browse timed out after 30000ms",
    false
    ; "server_timeout"
)]
#[test_case::test_case(
    "server browse returned error -1: tab: 1\n\nTimeoutError: Timed out after 5000 ms\n    at <anonymous> (execute.js:1:857)",
    false
    ; "playwright_timeout_error"
)]
#[test_case::test_case(
    "server browse returned error -1: tab: 1\n\nError: The page navigated to http://localhost:5174/ while eval ran",
    false
    ; "page_navigated_error"
)]
#[test_case::test_case(
    "server browse returned error -1: tab: 1\n\nError: Navigation aborted (net::ERR_ABORTED)\n    at <anonymous> (execute.js:1:427)",
    false
    ; "net_err_aborted"
)]
#[test_case::test_case(
    "server browse returned error -1: tab: 1\n\nError: Another extension's popup is covering the page, and Chrome blocks browse from the tab while it's open.",
    false
    ; "extension_popup_blocks_browse"
)]
#[test_case::test_case(
    "server browse returned error -1: tab: 1\n\nError: extra text between tags\n    at check (execute.js:1:589)",
    false
    ; "in_page_execute_js_runtime_error"
)]
#[test_case::test_case(
    "server browse returned error -1: tab: 518086468\n\nError: execute timed out after 12000 ms (pass a larger timeoutMs, or split the work into several calls)",
    false
    ; "execute_timeout_with_space_before_ms"
)]
#[test_case::test_case(
    "server browse returned error -32602: Invalid params: missing field `code`",
    true
    ; "schema_invalid_params_still_hints"
)]
#[test_case::test_case(
    "server browse returned error -32600: Invalid Request",
    true
    ; "schema_invalid_request_still_hints"
)]
#[test_case::test_case(
    "server browse returned error -32601: Method not found",
    true
    ; "schema_method_not_found_still_hints"
)]
#[test_case::test_case(
    "server browse tool error: tab: 1\n\nError: Detached while handling command",
    false
    ; "tool_error_detached_does_not_hint"
)]
#[test_case::test_case(
    "server mdserver tool error: target text not found",
    false
    ; "tool_error_target_text_not_found_does_not_hint"
)]
fn mcp_runtime_vs_schema_error_hint(simulated_err: &str, expect_mcp_hint: bool) {
    let (reg, host) = setup();
    host.load_source("browse_err_hook", BROWSE_ERR_HOOK)
        .expect("browse error hook should load");
    let ctx = shaped_ctx(&reg, with_mcp(BROWSE_EXECUTE_TOOL));

    let code = format!(
        "await browse.execute({{ code: {} }});",
        serde_json::to_string(simulated_err).unwrap()
    );
    let err = exec_code(&reg, &ctx, &code).expect_err("simulated browse failure must fail");
    assert_eq!(
        err.contains(BROWSE_MCP_HINT_PREFIX),
        expect_mcp_hint,
        "MCP hint mismatch for `{simulated_err}`: {err}"
    );
}

#[test_case::test_case("await srv.tabs({ action: 'navigate' });" ; "invalid_enum")]
#[test_case::test_case("await srv.tabs({});" ; "missing_required")]
fn mcp_local_schema_validation_hints_library_help(code: &str) {
    let (reg, _host) = setup();
    let schema = serde_json::json!({
        "type": "object",
        "properties": {
            "action": { "type": "string", "enum": ["list", "new", "close"] }
        },
        "required": ["action"]
    });
    let ctx = shaped_ctx(&reg, |ctx| {
        ctx.mcp = Some(echo_session(&[("srv.tabs", schema)]));
    });

    let err = exec_code(&reg, &ctx, code).expect_err("schema violation must fail locally");
    assert!(err.contains("invalid parameters for "), "got: {err}");
    assert!(err.contains(MCP_HINT_PREFIX), "got: {err}");
    assert!(
        err.contains("library_help({ library_name: \"srv\", function_name: \"tabs\" })"),
        "got: {err}"
    );
}

const JS_EXISTS_HINT_SUBSTR: &str = "Use `fs.existsSync(path)`";

#[test]
fn read_path_not_found_emits_exists_sync_hint() {
    let (reg, host) = setup();
    host.load_source("read", include_str!("../../plugins/read/init.lua"))
        .unwrap();
    let dir = tempfile::tempdir().unwrap();
    let missing = dir.path().join("missing.txt");
    let ctx = shaped_ctx(&reg, |_| {});

    let code = format!(
        "await read({{ path: {}, limit: 10 }});",
        serde_json::to_string(&missing.to_string_lossy()).unwrap()
    );
    let err = exec_code(&reg, &ctx, &code).expect_err("missing read must fail");
    assert!(err.contains(JS_EXISTS_HINT_SUBSTR), "got: {err}");
}

#[test]
fn error_emits_at_most_one_hint_by_priority() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));

    // Promise.all + missing object key: object-key syntax hint wins, GATHER_HINT is suppressed.
    let err_obj_with_promise_all = exec_code(
        &reg,
        &ctx,
        "await Promise.all([interp_echo({ msg: 'a', 'b' })]);",
    )
    .expect_err("broken syntax inside Promise.all must fail");
    assert!(
        err_obj_with_promise_all.contains(JS_OBJECT_KEY_HINT_SUBSTR),
        "got: {err_obj_with_promise_all}"
    );
    assert!(
        !err_obj_with_promise_all.contains(GATHER_HINT_SUBSTR),
        "must not stack GATHER_HINT onto syntax hint: {err_obj_with_promise_all}"
    );

    // Importing an MCP library inside Promise.all: targeted MCP global hint wins alone.
    let err_mcp_import = exec_code(
        &reg,
        &ctx,
        "import srv from 'srv';\nawait Promise.all([srv.fetch_issue({})]);",
    )
    .expect_err("importing global MCP object must fail");
    assert!(
        err_mcp_import.contains("external library already injected as a global object"),
        "got: {err_mcp_import}"
    );
    assert!(
        !err_mcp_import.contains(JS_IMPORT_HINT_SUBSTR),
        "must not stack generic JS_IMPORT_HINT onto MCP import hint: {err_mcp_import}"
    );
    assert!(
        !err_mcp_import.contains(GATHER_HINT_SUBSTR),
        "must not stack GATHER_HINT onto MCP import hint: {err_mcp_import}"
    );

    // Missing object key when template string mentions `import srv`: JS_OBJECT_KEY_HINT wins, no false MCP import hint.
    let err_obj_with_mcp_str = exec_code(
        &reg,
        &ctx,
        "await interp_echo({ msg: 'a', 'b' });\nawait interp_echo({ msg: `import srv` });",
    )
    .expect_err("missing key must fail");
    assert!(
        err_obj_with_mcp_str.contains(JS_OBJECT_KEY_HINT_SUBSTR),
        "got: {err_obj_with_mcp_str}"
    );
    assert!(
        !err_obj_with_mcp_str.contains("external library already injected"),
        "must not emit false MCP import hint from string literal: {err_obj_with_mcp_str}"
    );
}

#[test_case::test_case(
    "await interp_fail();\nawait srv.fetch_issue({});",
    FAIL_MSG
    ; "builtin_tool_failure_with_mcp_call"
)]
#[test_case::test_case(
    "const doc = 'srv.fetch_issue';\nnull.foo;",
    "TypeError"
    ; "script_typeerror_with_mcp_text"
)]
fn script_non_mcp_errors_do_not_emit_mcp_hint(code: &str, expected_err: &str) {
    let err =
        run_code_with(code, with_mcp(MCP_TOOL_QUALIFIED)).expect_err("non-MCP error must fail");
    assert!(err.contains(expected_err), "got: {err}");
    assert!(
        !err.contains(MCP_HINT_PREFIX),
        "non-MCP error must not emit MCP parameter hint: {err}"
    );
}

const OUTPUT_LINES: usize = 400;
const LINE_TEXT: &str = "0123456789abcdef";
const FULL_OUTPUT: &str = "Full output: ";
const READ_FURTHER: &str = "Read them with the read tool: offset=";

/// Output past the reply budget is kept whole in a log, and the reply names
/// the first line it cut so a `read` from there recovers the gap.
#[test]
fn output_past_the_budget_names_the_log_and_the_read_offset() {
    let session = maki_storage::id::MakiId::generate();
    let call_id = "toolu_overflow".to_owned();
    let code = format!(
        "for (let i = 0; i < {OUTPUT_LINES}; i++) console.log('{LINE_TEXT}' + String(i).padStart(4, '0'))"
    );

    let out = run_code_with(&code, |ctx| {
        ctx.session_id = Some(maki_storage::id::SessionRef::from_id(session));
        ctx.tool_use_id = Some(call_id.clone());
        ctx.config.max_output_bytes = 2 * 1024;
        ctx.config.max_output_lines = 40;
    })
    .expect("a long print must still succeed");

    let log_path = out
        .lines()
        .find_map(|line| line.strip_prefix(FULL_OUTPUT))
        .expect("the reply names the full output log");
    let offset: usize = out
        .lines()
        .find_map(|line| line.rsplit_once(READ_FURTHER))
        .map(|(_, rest)| rest.trim_end_matches('.'))
        .expect("the reply names the read offset")
        .parse()
        .expect("the offset is a line number");

    let log = std::fs::read_to_string(log_path).expect("the log holds the whole output");
    let lines: Vec<&str> = log.lines().collect();
    assert_eq!(
        lines.len(),
        OUTPUT_LINES,
        "every printed line reaches the log"
    );
    let recovered = lines[offset - 1];
    assert!(
        !out.contains(recovered),
        "offset {offset} must point at a line the reply cut: {recovered}"
    );
    assert_eq!(recovered, lines[offset - 1]);
}

const GATHER_BRACKET_HINT_SUBSTR: &str =
    "`gather(...)` takes comma-separated arguments closed with `)`, not `])`";
const GATHER_UNCLOSED_HINT_SUBSTR: &str =
    "`gather(...)` is missing a closing `)` before the end of the script.";
const REGEX_FLAGS_HINT_SUBSTR: &str = "Invalid regex flags or an unexpected token after `/regex/` usually mean an unescaped `/` inside a `/regex/` literal terminated it early.";
const REGEX_UNCLOSED_HINT_SUBSTR: &str =
    "A `/regex/` literal was not closed with `/` before the end of the line";
const OBJECT_KEY_HINT_SUBSTR: &str = "Never pass bare positional values inside `{ ... }`.";

#[test_case::test_case(
    "return await gather(interp_echo({ msg: 'a' }), interp_echo({ msg: 'b' })",
    true
    ; "single_line_return_gather_unclosed"
)]
#[test_case::test_case(
    "return await gather(\n  interp_echo({ msg: 'a' }),\n  interp_echo({ msg: 'b' })\n",
    true
    ; "multiline_return_gather_unclosed"
)]
#[test_case::test_case(
    "return { msg: 'a' ",
    false
    ; "unclosed_object_is_not_misattributed_to_gather"
)]
#[test_case::test_case(
    "return await gather(interp_echo({ msg: 'a' }), interp_echo({ msg: 'b' }))",
    false
    ; "closed_return_gather_succeeds"
)]
fn gather_unclosed_paren_syntax_hint(code: &str, expect_hint: bool) {
    let res = run_code(code);
    if !expect_hint && res.is_ok() {
        return;
    }
    let err = res.expect_err("broken syntax must fail");
    assert_eq!(
        err.contains(GATHER_UNCLOSED_HINT_SUBSTR),
        expect_hint,
        "unexpected unclosed gather hint state for {code:?}: {err}"
    );
}

#[test_case::test_case(
    "const p = /ACP session/load/;\nreturn String(p);",
    REGEX_FLAGS_HINT_SUBSTR
    ; "unescaped_slash_in_regex_literal"
)]
#[test_case::test_case(
    "return await grep({ path: 'server', pattern: /recordings/:recording_id/(events|files)/, limit: 10 });",
    REGEX_FLAGS_HINT_SUBSTR
    ; "unescaped_slash_unexpected_token_in_grep_options"
)]
#[test_case::test_case(
    r#"return await grep({ path: 'server/consultation', pattern: /retest/(round|scene|baselines)/?",?/, limit: 10 });"#,
    REGEX_FLAGS_HINT_SUBSTR
    ; "unescaped_slash_lowercase_unexpected_token_in_grep_options"
)]
#[test_case::test_case(
    "return await grep({ path: 'server', pattern: /ok/, limit: ? });",
    ""
    ; "syntax_error_in_later_property_is_not_blamed_on_regex"
)]
#[test_case::test_case(
    r"return await grep({ path: 'app', pattern: /expired\(|task_type=', limit: 9 });",
    REGEX_UNCLOSED_HINT_SUBSTR
    ; "unclosed_regex_literal_with_mismatched_quote"
)]
#[test_case::test_case(
    r"const p = /ACP session\/load/; return String(p);",
    ""
    ; "escaped_slash_in_regex_literal_succeeds"
)]
fn regex_literal_syntax_hints(code: &str, expect_hint: &str) {
    let res = run_code(code);
    if expect_hint.is_empty() {
        if let Err(err) = res {
            assert!(
                !err.contains(REGEX_FLAGS_HINT_SUBSTR) && !err.contains(REGEX_UNCLOSED_HINT_SUBSTR),
                "unexpected regex hint for {code:?}: {err}"
            );
        }
        return;
    }
    let err = res.expect_err("broken regex literal must fail");
    assert!(
        err.contains(expect_hint),
        "expected hint {expect_hint:?} for {code:?}: {err}"
    );
}

#[test_case::test_case(
    "const out = await gather(interp_echo({ msg: 'a' }), interp_echo({ msg: 'b' })]);",
    true
    ; "single_line_gather_extra_bracket"
)]
#[test_case::test_case(
    "const out = await gather(\n  interp_echo({ msg: 'a' }),\n  interp_echo({ msg: '中文参数' })\n]);",
    true
    ; "multiline_utf8_gather_extra_bracket"
)]
#[test_case::test_case(
    "const x = [1]];\nawait gather([interp_echo({ msg: 'a' })]);",
    false
    ; "stray_bracket_outside_gather_is_not_misattributed"
)]
#[test_case::test_case(
    "const out = await gather([interp_echo({ msg: 'a' })]);",
    false
    ; "valid_array_gather_succeeds"
)]
fn gather_closing_bracket_syntax_hint(code: &str, expect_hint: bool) {
    let res = run_code(code);
    if !expect_hint && res.is_ok() {
        return;
    }
    let err = res.expect_err("broken syntax must fail");
    assert_eq!(
        err.contains(GATHER_BRACKET_HINT_SUBSTR),
        expect_hint,
        "unexpected gather hint state for {code:?}: {err}"
    );
    assert!(
        !err.contains("ES module `import`"),
        "bracket error must not emit import hint: {err}"
    );
}

#[test_case::test_case(
    "await interp_echo({ 'hi' });",
    true
    ; "single_line_bare_positional_value"
)]
#[test_case::test_case(
    "await interp_echo({\n  'a.rs',\n  'old',\n});",
    true
    ; "multiline_bare_positional_values"
)]
#[test_case::test_case(
    "const r = await gather(...['a'].map(async d => [d, await interp_echo({ msg: d }).then(s => s)}]));",
    false
    ; "single_line_array_brace_mismatch_after_valid_tool_call"
)]
#[test_case::test_case(
    "for (const [o, n] of [['a', 'b']}) { await interp_echo({ msg: o + n }); }",
    false
    ; "mismatched_array_brace_before_valid_tool_call"
)]
fn object_key_syntax_hint_precision(code: &str, expect_hint: bool) {
    let err = run_code(code).expect_err("broken syntax must fail");
    assert!(err.contains("SyntaxError:"), "got: {err}");
    assert_eq!(
        err.contains(OBJECT_KEY_HINT_SUBSTR),
        expect_hint,
        "unexpected object-key hint state for {code:?}: {err}"
    );
}

const OCTAL_TEMPLATE_HINT_SUBSTR: &str = "JS template literals forbid octal escapes";
const STRING_QUOTE_HINT_SUBSTR: &str = "broke out of a JavaScript string literal";
const BROWSE_DEAD_TAB_HINT_SUBSTR: &str = "That browser tab is closed or detached";
const BROWSE_NEWLINE_HINT_SUBSTR: &str = "vars.script";
const SLEEP_TIMEOUT_HINT_SUBSTR: &str = "counts toward the 1s script execution budget";
const NESTED_GREP_BALANCED_HINT: &str = "Check balanced parentheses and backslash escapes";
const NESTED_GREP_DELIMITER_HINT: &str = "strip `\\(` to `(`";
const NESTED_GREP_WORD_BOUNDARY_HINT: &str = "into backspace `U+0008`";
const NESTED_GREP_EXCLUDE_HINT: &str = "in exclude_lines";
const NESTED_GREP_REGEX_LITERAL_HINT: &str = "pattern: /\\bfoo\\(/";
const NESTED_GREP_ESCAPING_NOTE: &str = "backslashes in JSON `vars`";
const NESTED_GREP_JS_QUOTE_NOTE: &str = "JS string note: Normal quotes stripped";
const NESTED_GREP_JS_CTRL_NOTE: &str =
    "JS string note: Normal quotes turned escapes into control characters";

#[test]
fn octal_escape_in_template_string_emits_hint() {
    let err = run_code(r#"const s = `tr "\000" "\n"`;"#)
        .expect_err("octal escape in template string must fail");
    assert!(
        err.contains("Octal escape sequences are not allowed"),
        "got: {err}"
    );
    assert!(
        err.contains(OCTAL_TEMPLATE_HINT_SUBSTR),
        "expected octal template hint, got: {err}"
    );
    assert!(
        !err.contains(GATHER_HINT_SUBSTR),
        "must not stack gather hint: {err}"
    );
}

#[test_case::test_case("await sleep(5000);", true  ; "sleep_polling_timeout_hints")]
#[test_case::test_case("while (true) {}",    false ; "cpu_loop_timeout_skips_sleep_hint")]
fn timeout_emits_sleep_hint_only_when_script_calls_sleep(code: &str, expect_hint: bool) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let err = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({ "code": code, "timeout": 1 }),
    )
    .expect_err("timed out script must fail");
    assert!(err.contains("[timed out after 1s"), "got: {err}");
    assert_eq!(
        err.contains(SLEEP_TIMEOUT_HINT_SUBSTR),
        expect_hint,
        "unexpected sleep timeout hint state for {code:?}: {err}"
    );
}

#[test_case::test_case("os\x08error",  Some("U+0008"), false ; "backspace_deduplicates_hint")]
#[test_case::test_case("foo\x0cbar",   Some("U+000C"), false ; "form_feed_deduplicates_hint")]
#[test_case::test_case("foo\x0bbar",   Some("U+000B"), false ; "vertical_tab_deduplicates_hint")]
#[test_case::test_case("(unclosed",    None,           true  ; "regex_syntax_still_gets_lua_hint")]
fn nested_grep_control_char_hint_does_not_stack_generic_hint(
    pattern: &str,
    expected_codepoint: Option<&str>,
    expect_lua_hint: bool,
) {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});

    let code = format!(
        "await grep({{ pattern: {} }});",
        serde_json::to_string(pattern).unwrap()
    );
    let err = exec_code(&reg, &ctx, &code).expect_err("invalid nested grep pattern must fail");
    if let Some(cp) = expected_codepoint {
        assert!(err.contains(cp), "expected {cp} in: {err}");
        assert!(
            err.contains(NESTED_GREP_ESCAPING_NOTE),
            "expected JSON escaping note in: {err}"
        );
    }
    assert_eq!(
        err.contains(NESTED_GREP_BALANCED_HINT),
        expect_lua_hint,
        "unexpected generic grep hint stacking for {pattern:?}: {err}"
    );
}

#[test_case::test_case("watch(|flush", true ; "unclosed_paren_gets_delimiter_hint")]
#[test_case::test_case("Knowledge{", true ; "unclosed_brace_gets_delimiter_hint")]
#[test_case::test_case("methods: []", true ; "unclosed_bracket_gets_delimiter_hint")]
#[test_case::test_case("foo)", true ; "unopened_paren_gets_delimiter_hint")]
#[test_case::test_case("*foo", false ; "other_regex_error_keeps_generic_hint")]
fn nested_grep_delimiter_hint_targets_literal_brackets(pattern: &str, expect_delimiter_hint: bool) {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});

    let code = format!(
        "await grep({{ pattern: {} }});",
        serde_json::to_string(pattern).unwrap()
    );
    let err = exec_code(&reg, &ctx, &code).expect_err("invalid nested grep pattern must fail");
    assert!(
        err.contains(NESTED_GREP_BALANCED_HINT),
        "expected base hint in: {err}"
    );
    assert_eq!(
        err.contains(NESTED_GREP_DELIMITER_HINT),
        expect_delimiter_hint,
        "unexpected delimiter hint for {pattern:?}: {err}"
    );
    assert_eq!(
        err.contains(NESTED_GREP_WORD_BOUNDARY_HINT),
        expect_delimiter_hint,
        "unexpected word-boundary U+0008 note for {pattern:?}: {err}"
    );
    assert!(
        err.contains(NESTED_GREP_ESCAPING_NOTE),
        "expected JSON String.raw escaping note for {pattern:?}: {err}"
    );
    assert!(
        err.contains(NESTED_GREP_REGEX_LITERAL_HINT),
        "expected /regex/ literal guidance for {pattern:?}: {err}"
    );
    assert!(
        err.contains("vars.pat"),
        "expected vars guidance for {pattern:?}: {err}"
    );
    if expect_delimiter_hint {
        assert!(
            !err.contains(r"\bfoo\b"),
            "delimiter hint must not nudge toward \\b word boundaries: {err}"
        );
    }
}

#[test]
fn json_decoded_backspace_inside_string_raw_reports_json_escaping_and_vars_recovery() {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.rs"), "fn loadKnowledge() {}\n").unwrap();

    // JSON decodes `\b` to U+0008 before QuickJS sees `String.raw`
    let raw_json_code = serde_json::json!({
        "code": format!(
            "return await grep({{ pattern: String.raw`loadKnowledge\x08|loadKnowledge\\(`, path: {} }});",
            serde_json::to_string(&dir.path().to_string_lossy()).unwrap()
        )
    });
    let err = run_tool(&reg, &ctx, CODE_EXECUTION, raw_json_code)
        .expect_err("JSON-decoded backspace inside String.raw must fail");
    assert!(err.contains("U+0008"), "got: {err}");
    assert!(err.contains(NESTED_GREP_ESCAPING_NOTE), "got: {err}");
    assert!(err.contains("vars"), "got: {err}");
    assert!(
        !err.contains(NESTED_GREP_JS_CTRL_NOTE),
        "JSON-decoded backspace must not claim JS normal quotes converted it: {err}"
    );

    let recovered = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": {
                "pat": r"loadKnowledge\b|loadKnowledge\(",
                "dir": dir.path().to_string_lossy(),
            },
            "code": "return await grep({ pattern: vars.pat, path: vars.dir });",
        }),
    )
    .expect("vars pattern with literal \\b and \\( must succeed");
    assert!(recovered.contains("fn loadKnowledge()"), "got: {recovered}");
}

#[test_case::test_case(
    r#"await bash({ command: 'ssh host '\''docker inspect'\''' });"#
    ; "bash_single_quote_escape"
)]
#[test_case::test_case(
    r#"await bash({ command: "... python3 -c 'from pathlib import Path; import sys; f.name=="AGENTS.md"'" });"#
    ; "bash_nested_python_import_with_broken_double_quote"
)]
fn broken_js_string_quotes_emit_quote_hint_without_false_positives(code: &str) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));

    let err = exec_code(&reg, &ctx, code).expect_err("broken JS string quotes must fail");
    assert!(err.contains("SyntaxError:"), "got: {err}");
    assert!(
        err.contains(STRING_QUOTE_HINT_SUBSTR),
        "expected string quote hint for {code:?}, got: {err}"
    );
    assert!(
        !err.contains(JS_TRIPLE_QUOTE_HINT_SUBSTR),
        "must not false-trigger triple quote hint for {code:?}: {err}"
    );
    assert!(
        !err.contains(JS_IMPORT_HINT_SUBSTR),
        "must not false-trigger ES import hint for {code:?}: {err}"
    );
}

#[test]
fn broken_bash_string_with_mcp_lib_import_does_not_emit_mcp_import_hint() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));

    let code = r#"await bash({ command: "python3 -c 'import srv; f.name=="AGENTS.md"'" });"#;
    let err = exec_code(&reg, &ctx, code).expect_err("broken JS string quotes must fail");
    assert!(err.contains("SyntaxError:"), "got: {err}");
    assert!(
        err.contains(STRING_QUOTE_HINT_SUBSTR),
        "expected string quote hint, got: {err}"
    );
    assert!(
        !err.contains("is an external library"),
        "must not false-trigger external library import hint: {err}"
    );
}

#[test_case::test_case(
    "server browse tool error: tab: 1\n\nError: Detached while handling command",
    BROWSE_DEAD_TAB_HINT_SUBSTR
    ; "detached_tab"
)]
#[test_case::test_case(
    "server browse tool error: tab went away",
    BROWSE_DEAD_TAB_HINT_SUBSTR
    ; "tab_went_away"
)]
#[test_case::test_case(
    "server browse tool error: Target page 1 is gone (the tab was closed)",
    BROWSE_DEAD_TAB_HINT_SUBSTR
    ; "tab_was_closed"
)]
#[test_case::test_case(
    "server browse tool error: SyntaxError: unexpected end of string\n    at <anonymous> (execute.js:1:23)",
    BROWSE_NEWLINE_HINT_SUBSTR
    ; "execute_js_expanded_newline"
)]
fn browse_runtime_errors_emit_targeted_hints_without_mcp_hint(
    simulated_err: &str,
    expected_hint: &str,
) {
    let (reg, host) = setup();
    host.load_source("browse_err_hook", BROWSE_ERR_HOOK)
        .expect("browse error hook should load");
    let ctx = shaped_ctx(&reg, with_mcp(BROWSE_EXECUTE_TOOL));

    let code = format!(
        "await browse.execute({{ code: {} }});",
        serde_json::to_string(simulated_err).unwrap()
    );
    let err = exec_code(&reg, &ctx, &code).expect_err("simulated browse error must fail");
    assert!(
        err.contains(expected_hint),
        "expected browse hint {expected_hint:?}, got: {err}"
    );
    assert!(
        !err.contains(BROWSE_MCP_HINT_PREFIX),
        "must not stack MCP hint: {err}"
    );
    assert!(
        !err.contains(STRING_QUOTE_HINT_SUBSTR),
        "runtime browse error must not trigger JS syntax hint: {err}"
    );
}

#[test]
fn vars_binds_payload_without_js_escaping_or_line_shift() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let out = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": {
                "pat": r"foo\(|bar\{",
                "cmd": "python3 -c 'import sys'\n\"AGENTS.md\"",
                "items": ["a", "b"],
                "nul": "x\0y",
                "__proto__": "safe",
                "empty": null,
            },
            "code": r#"
                return JSON.stringify({
                    pat: vars.pat,
                    cmd: vars.cmd,
                    second: vars.items[1],
                    nulLen: vars.nul.length,
                    nulMid: vars.nul.charCodeAt(1),
                    protoOwn: Object.prototype.hasOwnProperty.call(vars, "__proto__"),
                    protoVal: vars["__proto__"],
                    emptyUndefined: vars.empty === undefined,
                });
            "#,
        }),
    )
    .expect("vars script should succeed");

    let json_line = out
        .strip_prefix("return: ")
        .and_then(|s| serde_json::from_str::<String>(s.trim()).ok())
        .expect("return line should be a JSON string");
    let parsed: serde_json::Value =
        serde_json::from_str(&json_line).expect("inner return JSON should parse");
    assert_eq!(parsed["pat"], r"foo\(|bar\{");
    assert_eq!(parsed["cmd"], "python3 -c 'import sys'\n\"AGENTS.md\"");
    assert_eq!(parsed["second"], "b");
    assert_eq!(parsed["nulLen"], 3);
    assert_eq!(parsed["nulMid"], 0);
    assert_eq!(parsed["protoOwn"], true);
    assert_eq!(parsed["protoVal"], "safe");
    assert_eq!(parsed["emptyUndefined"], true);

    let err = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": { "cmd": "line1\nline2" },
            "code": "boom_on_line_1();",
        }),
    )
    .expect_err("error should report user line 1");
    assert!(
        err.contains("agent.js:1:"),
        "vars preamble must not shift user line numbers: {err}"
    );
}

#[test]
fn vars_defaults_to_empty_object_and_can_be_shadowed() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let empty = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({ "code": "return JSON.stringify(vars);" }),
    )
    .expect("omitted vars should default to empty object");
    assert!(empty.contains(r#""{}""#), "got: {empty}");

    let shadowed = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": { "x": 1 },
            "code": "const vars = 42; return vars;",
        }),
    )
    .expect("local const vars should shadow globalThis.vars");
    assert!(shadowed.contains("return: 42"), "got: {shadowed}");
}

#[test]
fn vars_passes_regex_patterns_to_nested_grep_without_string_raw() {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("lib.rs"), "fn parse_config() {}\n").unwrap();

    let out = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": {
                "pat": r"fn parse_config\(",
                "dir": dir.path().to_string_lossy(),
            },
            "code": "return await grep({ pattern: vars.pat, path: vars.dir });",
        }),
    )
    .expect("nested grep with vars pattern must succeed");
    assert!(out.contains("fn parse_config()"), "got: {out}");
}

#[test_case::test_case(serde_json::json!(["not", "an", "object"]) ; "array_rejected")]
#[test_case::test_case(serde_json::json!("not_json_object") ; "plain_string_rejected")]
fn vars_rejects_non_object_values(bad_vars: serde_json::Value) {
    let (reg, _host) = setup();
    let entry = reg.get(CODE_EXECUTION).expect("code_execution registered");
    let err = match entry.tool.parse(&serde_json::json!({
        "vars": bad_vars,
        "code": "return vars;",
    })) {
        Ok(_) => panic!("non-object vars must fail schema validation"),
        Err(err) => err.to_string(),
    };
    assert!(err.contains("object"), "got: {err}");
}

#[test]
fn nested_grep_exclude_lines_glob_skips_generic_hint_but_delimiter_error_keeps_it() {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});

    let glob_err = exec_code(
        &reg,
        &ctx,
        "await grep({ pattern: 'needle', exclude_lines: '*.test.ts' });",
    )
    .expect_err("glob in exclude_lines must fail");
    assert!(
        glob_err.contains(NESTED_GREP_EXCLUDE_HINT),
        "got: {glob_err}"
    );
    assert!(
        !glob_err.contains(NESTED_GREP_BALANCED_HINT),
        "exclude_lines glob error should not stack pattern escaping hint: {glob_err}"
    );

    let delim_err = exec_code(
        &reg,
        &ctx,
        r#"await grep({ pattern: 'needle', exclude_lines: String.raw`expect\(|foo(` });"#,
    )
    .expect_err("unclosed group in exclude_lines must fail");
    assert!(
        delim_err.contains(NESTED_GREP_EXCLUDE_HINT),
        "got: {delim_err}"
    );
    assert!(
        delim_err.contains(NESTED_GREP_DELIMITER_HINT),
        "exclude_lines delimiter error should keep JS delimiter hint: {delim_err}"
    );
}

#[test_case::test_case("const s = `${it.startLine}`;", true ; "backtick_template")]
#[test_case::test_case("const s = String.raw`lines ${it.startLine}-${it.endLine}`;", true ; "string_raw_template")]
#[test_case::test_case("const s = String.raw`中文 · ${it.startLine}`;", true ; "string_raw_utf8_prefix")]
#[test_case::test_case("const items = [1]; const s = `${items.map(x => it)}`;", true ; "nested_expr_in_template")]
#[test_case::test_case("const s = `${it.startLine}`;\nreturn s;", true ; "top_level_return_template")]
#[test_case::test_case("const s = `ok ${1 + 2}` + it;", false ; "outside_template_after_interp")]
#[test_case::test_case("const a = `${1}`; const b = it;", false ; "outside_template_next_stmt")]
#[test_case::test_case("const u = new URL('https://example.com');", false ; "missing_global_outside_template")]
fn template_interp_reference_error_hint_precision(code: &str, expect_hint: bool) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let err = exec_code(&reg, &ctx, code).expect_err("ReferenceError must fail");
    assert!(err.contains(NAME_ERROR), "got: {err}");
    assert_eq!(
        err.contains(JS_TEMPLATE_INTERP_HINT_SUBSTR),
        expect_hint,
        "template interpolation hint mismatch for `{code}`: {err}"
    );
    assert!(
        !err.contains(JS_IMPORT_HINT_SUBSTR) && !err.contains(JS_TRIPLE_QUOTE_HINT_SUBSTR),
        "must not emit unrelated syntax hints: {err}"
    );
}

#[test_case::test_case(
    "const res = await srv.get_data({ payload: 'hello' });\nres.slice(0, 10);",
    true
    ; "direct_assign_string_method"
)]
#[test_case::test_case(
    "const [res, echo] = await gather(srv.get_data({ payload: 'hello' }), interp_echo({ msg: 'ok' }));\nres.slice(0, 10);",
    true
    ; "gather_destructure_string_method"
)]
#[test_case::test_case(
    "(await srv.get_data({ payload: 'hello' })).slice(0, 10);",
    true
    ; "chained_string_method"
)]
#[test_case::test_case(
    "const [res, echo] = await gather(srv.get_data({ payload: 'hello' }), interp_echo({ msg: 'ok' }));\nconst obj = {};\nobj.slice(0, 10);",
    false
    ; "unrelated_object_not_misattributed"
)]
fn mcp_output_schema_type_error_hint_precision(code: &str, expect_hint: bool) {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |ctx| ctx.mcp = Some(output_schema_session()));

    let err = exec_code(&reg, &ctx, code).expect_err("TypeError must fail");
    assert!(err.contains("TypeError: not a function"), "got: {err}");
    assert_eq!(
        err.contains(MCP_OUTPUT_SCHEMA_TYPE_HINT_SUBSTR),
        expect_hint,
        "outputSchema hint mismatch for `{code}`: {err}"
    );
    assert!(
        !err.contains("library_help"),
        "outputSchema TypeError must not redirect to library_help: {err}"
    );
}

#[test_case::test_case(
    r#"await grep({ pattern: 'typeById\(' });"#,
    true
    ; "single_quoted_stripped_paren_standalone"
)]
#[test_case::test_case(
    r#"await grep({ pattern: "return \{" });"#,
    true
    ; "double_quoted_stripped_brace_standalone"
)]
#[test_case::test_case(
    r#"await grep({ pattern: 'needle', exclude_lines: 'expect\(' });"#,
    true
    ; "exclude_lines_stripped_paren"
)]
#[test_case::test_case(
    r#"await grep({ pattern: '`foo\(' });"#,
    true
    ; "backtick_in_pattern_suggests_vars_only"
)]
#[test_case::test_case(
    "await grep({ pattern: 'watch(' });",
    false
    ; "no_backslash_in_source_skips_js_quote_note"
)]
fn nested_grep_js_stripped_delimiter_note_precision(code: &str, expect_note: bool) {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});

    let err = exec_code(&reg, &ctx, code).expect_err("invalid nested grep pattern must fail");
    assert!(err.contains(NESTED_GREP_DELIMITER_HINT), "got: {err}");
    assert_eq!(
        err.contains(NESTED_GREP_JS_QUOTE_NOTE),
        expect_note,
        "JS quote note mismatch for `{code}`: {err}"
    );
    if expect_note {
        let note = err
            .split(NESTED_GREP_JS_QUOTE_NOTE)
            .nth(1)
            .expect("expected JS string note");
        assert!(note.contains("vars.pat"), "got: {err}");
        assert!(note.contains('/'), "expected /regex/ rewrite hint: {err}");
        assert!(
            !note.contains("String.raw`"),
            "JS quote note must steer to /regex/ or vars rather than String.raw: {err}"
        );
    }
}

#[test_case::test_case(
    r#"await grep({ pattern: 'fn new\b' });"#,
    r#"-> "fn new\u0008""#,
    r"`/fn new\b/`"
    ; "single_quoted_backspace_suggests_regex_literal"
)]
#[test_case::test_case(
    r#"await grep({ pattern: "foo\fbar" });"#,
    r#"-> "foo\u000cbar""#,
    r"`/foo\fbar/`"
    ; "double_quoted_form_feed_suggests_regex_literal"
)]
#[test_case::test_case(
    r#"await grep({ pattern: 'a/b\v' });"#,
    r#"-> "a/b\u000b""#,
    "escape `/` as `\\/`"
    ; "slash_and_vertical_tab_notes_slash_escaping"
)]
fn nested_grep_js_control_char_note_gives_rewrite_example(
    code: &str,
    expected_preview: &str,
    expected_rewrite: &str,
) {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});

    let err = exec_code(&reg, &ctx, code).expect_err("invalid nested grep pattern must fail");
    assert!(err.contains(NESTED_GREP_JS_CTRL_NOTE), "got: {err}");
    assert!(
        err.contains(expected_preview),
        "expected escaped control char preview {expected_preview:?} in: {err}"
    );
    assert!(
        err.contains(expected_rewrite),
        "expected rewrite {expected_rewrite:?} in: {err}"
    );
    assert!(err.contains("vars.pat"), "got: {err}");
    assert!(
        !err.contains(['\x08', '\x0b', '\x0c']),
        "note must not echo raw control bytes: {err:?}"
    );
}

#[test]
fn gather_nested_grep_surfaces_js_stripped_delimiter_note() {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});

    let out = exec_code(
        &reg,
        &ctx,
        r#"const [a] = await gather(grep({ pattern: 'typeById\(' })); console.log(a);"#,
    )
    .expect("gather catches child error and keeps result");
    assert!(out.contains(NESTED_GREP_JS_QUOTE_NOTE), "got: {out}");
    assert!(out.contains("vars.pat"), "got: {out}");
}

#[test]
fn script_error_reports_completed_side_effects_outside_truncation() {
    let (reg, host) = setup();
    host.load_source(
        "side_effects",
        r#"
        maki.api.register_tool({
            name = "edit",
            description = "edit stub",
            audiences = { "main", "interpreter" },
            schema = {
                type = "object",
                required = { "path" },
                properties = { path = { type = "string" } },
            },
            handler = function(input)
                return { llm_output = "edited " .. input.path }
            end,
        })
        maki.api.register_tool({
            name = "bash",
            description = "bash stub",
            audiences = { "main", "interpreter" },
            schema = {
                type = "object",
                required = { "command" },
                properties = { command = { type = "string" } },
            },
            handler = function(input)
                if input.command == "fail" then
                    local huge = string.rep("x\n", 400)
                    return { llm_output = huge .. "test failed", is_error = true }
                end
                return { llm_output = "ok" }
            end,
        })
        "#,
    )
    .expect("side_effects stub should load");
    let ctx = shaped_ctx(&reg, |_| {});

    let code = r#"
        await edit({ path: "src/a.ts" });
        await edit({ path: "src/a.ts" });
        await edit({ path: "src/b.ts" });
        await bash({ command: "fmt" });
        await bash({ command: "fail" });
    "#;
    let err = exec_code(&reg, &ctx, code).expect_err("failing bash must fail script");
    assert!(
        err.contains(
            "Completed before error (already applied): edit x3 (src/a.ts, src/b.ts); bash"
        ),
        "expected side-effect summary after error: {err}"
    );

    let read_only_err = exec_code(
        &reg,
        &ctx,
        r#"await interp_echo({ msg: "hi" }); await bash({ command: "fail" });"#,
    )
    .expect_err("failing bash must fail script");
    assert!(
        !read_only_err.contains("Completed before error"),
        "non-mutating calls must not trigger side-effect footer: {read_only_err}"
    );
}

#[test]
fn script_error_caps_side_effect_path_list() {
    let (reg, host) = setup();
    host.load_source(
        "many_edits",
        r#"
        maki.api.register_tool({
            name = "edit",
            description = "edit stub",
            audiences = { "main", "interpreter" },
            schema = {
                type = "object",
                required = { "path" },
                properties = { path = { type = "string" } },
            },
            handler = function(input)
                return { llm_output = "edited " .. input.path }
            end,
        })
        "#,
    )
    .expect("many_edits stub should load");
    let ctx = shaped_ctx(&reg, |_| {});

    let code = r#"
        for (const f of ["f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8"]) {
            await edit({ path: f });
        }
        await interp_fail();
    "#;
    let err = exec_code(&reg, &ctx, code).expect_err("failing call must fail script");
    assert!(
        err.contains(
            "Completed before error (already applied): edit x8 (f1, f2, f3, f4, f5, f6, +2 more)"
        ),
        "expected capped path list: {err}"
    );
}

#[test]
fn grep_accepts_js_regexp_literals_and_supported_flags() {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("sample.rs"),
        "fn render(x: i32) {}\nRENDER(1);\n// test(skip)\nsrc/main\n",
    )
    .unwrap();
    let dir_json = serde_json::to_string(&dir.path().to_string_lossy()).unwrap();

    let code = format!(
        "const [defs, ci, slash, filtered] = await gather(\
            grep({{ pattern: /\\bfn render\\(/, path: {dir_json} }}),\
            grep({{ pattern: /render\\(/i, path: {dir_json} }}),\
            grep({{ pattern: /src\\/main/, path: {dir_json} }}),\
            grep({{ pattern: /\\(/, exclude_lines: /test\\(/, path: {dir_json} }})\
        );\
        return {{ defs, ci, slash, filtered }};"
    );
    let out = exec_code(&reg, &ctx, &code).expect("RegExp literals should work in grep");
    assert!(out.contains("fn render(x: i32)"), "defs: {out}");
    assert!(out.contains("RENDER(1);"), "case-insensitive flag: {out}");
    assert!(out.contains("src/main"), "escaped slash: {out}");
    assert!(!out.contains("test(skip)"), "exclude_lines RegExp: {out}");

    let bad = exec_code(
        &reg,
        &ctx,
        &format!("return await grep({{ pattern: /render/g, path: {dir_json} }});"),
    )
    .expect_err("unsupported RegExp flag must fail explicitly");
    assert!(
        bad.contains("unsupported RegExp flag 'g'"),
        "expected unsupported flag error, got: {bad}"
    );
}

#[test_case::test_case(r#"grep({ pattern: 'fn render\(', path: vars.dir })"# ; "stripped_paren")]
#[test_case::test_case(r#"grep({ pattern: '\brender\b', path: vars.dir })"# ; "decoded_backspace")]
fn gather_swallowed_grep_escape_error_appends_footer_even_when_filtered(bad_grep: &str) {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});
    let dir = tempfile::tempdir().unwrap();
    fs::write(dir.path().join("ok.rs"), "fn render() {}\n").unwrap();

    let out = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": { "dir": dir.path().to_string_lossy() },
            "code": format!(
                "await gather({bad_grep}, interp_echo({{ msg: 'ok' }})); return 'filtered';"
            ),
        }),
    )
    .expect("gather catches child error");
    assert!(out.contains("filtered"), "got: {out}");
    assert!(
        out.contains("Note: A nested `grep` failed due to JS/JSON string escaping."),
        "expected escape footer even when script hides [ERROR]: {out}"
    );
}

#[test_case::test_case(r#"grep({ path: vars.dir })"# ; "missing_required_pattern")]
#[test_case::test_case(r#"grep({ pattern: 'foo(', path: vars.dir })"# ; "plain_unbalanced_paren")]
fn gather_non_escape_grep_error_omits_escape_footer(bad_grep: &str) {
    let (reg, host) = setup();
    host.load_source("grep", include_str!("../../plugins/grep/init.lua"))
        .expect("grep plugin should load");
    let ctx = shaped_ctx(&reg, |_| {});
    let dir = tempfile::tempdir().unwrap();

    let out = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": { "dir": dir.path().to_string_lossy() },
            "code": format!("const [res] = await gather({bad_grep}); return res;"),
        }),
    )
    .expect("gather catches child error");
    assert!(out.contains("[ERROR]"), "got: {out}");
    assert!(
        !out.contains("JS/JSON string escaping"),
        "non-escape grep error must not append escaping footer: {out}"
    );
}

#[test]
fn lib_prefix_reference_error_points_at_global_mcp_library() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, with_mcp(MCP_TOOL_QUALIFIED));

    let err = exec_code(&reg, &ctx, "await lib.srv.fetch_issue({});")
        .expect_err("lib. prefix must raise ReferenceError");
    assert!(
        err.contains("ReferenceError: lib is not defined"),
        "got: {err}"
    );
    assert!(
        err.contains("without a `lib.` prefix") && err.contains("await srv.<function>"),
        "expected global MCP guidance, got: {err}"
    );
}

#[test]
fn oom_emits_sandbox_memory_limit_hint() {
    let (reg, _host) = setup();
    let ctx = shaped_ctx(&reg, |_| {});

    let err = exec_code(
        &reg,
        &ctx,
        "const chunks = []; for (let i = 0; i < 80; i++) chunks.push('a'.repeat(1024 * 1024)); return chunks.length;",
    )
    .expect_err("excessive allocation must hit OOM");
    assert!(err.contains("memory limit exceeded"), "got: {err}");
    assert!(
        err.contains("Sandbox memory limit exceeded (50 MB)"),
        "expected OOM recovery hint, got: {err}"
    );
}

#[test]
fn sync_read_refuses_files_over_limit_with_hint() {
    let (reg, host) = setup();
    host.load_source(
        "read_stub",
        r#"
        maki.api.register_tool({
            name = "read",
            description = "read stub",
            audiences = { "main", "interpreter" },
            schema = {
                type = "object",
                required = { "path" },
                properties = {
                    path = { type = "string" },
                    offset = { type = "integer" },
                    limit = { type = "integer" },
                },
            },
            handler = function()
                return { llm_output = "ok" }
            end,
        })
        "#,
    )
    .expect("read stub should load");
    let ctx = shaped_ctx(&reg, |_| {});
    let dir = tempfile::tempdir().unwrap();
    let huge = dir.path().join("huge.jsonl");
    let f = fs::File::create(&huge).unwrap();
    f.set_len(10 * 1024 * 1024 + 1).unwrap();

    let err = run_tool(
        &reg,
        &ctx,
        CODE_EXECUTION,
        serde_json::json!({
            "vars": { "path": huge.to_string_lossy() },
            "code": "return fs.readFileSync(vars.path, 'utf8');",
        }),
    )
    .expect_err("oversized fs.readFileSync must fail fast");
    assert!(err.contains("10 MB limit"), "got: {err}");
    assert!(err.contains("read({ offset, limit })"), "got: {err}");
}
