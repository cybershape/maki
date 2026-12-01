//! Runs JavaScript in the QuickJS-NG sandbox with Lua fns as tools. The
//! engine blocks on a `spawn_blocking` thread. Stdout and tool calls share one
//! FIFO channel so ordering is preserved and cancellation (dropped channel)
//! makes the blocked thread unwind instead of leaking.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures::StreamExt;
use futures::stream::FuturesUnordered;
use maki_agent::cancel::CancelToken;
use maki_agent::tools::interpreter_bridge::build_tool_input;
use maki_interpreter::host::{FileOp, PendingCall};
use maki_interpreter::js::{self, JsFileFn, JsLimits, JsOutputFn, JsRunConfig, JsToolFn};
use maki_lua_macro::{lua_fn, lua_table};
use mlua::{
    Function, IntoLuaMulti, Lua, MultiValue, Result as LuaResult, Table, Value as LuaValue,
};
use serde_json::Value;
use tokio::sync::mpsc::unbounded_channel;
use tokio::sync::oneshot;
use tokio::task::{spawn_blocking, yield_now};

use crate::api::util::convert::{TableExt, json_to_lua, lua_tool_result, required};
use crate::api::util::pair::Pair;
use crate::plugin_permissions::{Permission, PluginPermissions, denied_error};
use crate::runtime::{TaskHandle, lock_cell};

const INTERPRETER_RUN: &str = "interpreter.run";
const BRIDGE_CLOSED: &str = "tool bridge closed (cancelled)";
const FILE_OP_DENIED: &str = "not permitted in this sandbox";
/// A backlog of lines is ready on every recv, so the loop must yield on its
/// own or a chatty script holds the Lua thread until the watchdog kills it.
const LINES_PER_YIELD: usize = 256;

type FileResult = Result<String, String>;

struct CancelOnDrop(Arc<AtomicBool>);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

enum BridgeMsg {
    Line(String),
    Call(PendingCall, oneshot::Sender<Result<Value, String>>),
    File(FileOp, oneshot::Sender<FileResult>),
}

async fn call_lua_file_fn(
    f: Option<&Function>,
    args: impl IntoLuaMulti,
) -> Result<MultiValue, String> {
    let Some(f) = f else {
        return Err(FILE_OP_DENIED.to_owned());
    };
    f.call_async::<MultiValue>(args)
        .await
        .map_err(|e| e.to_string())
}

/// Every callback but `read` may answer `(true)` or pass on what a tool call
/// returned. `read` must give content, or `(true)` would pass for an empty file.
fn file_ack(values: MultiValue) -> FileResult {
    match values.front() {
        Some(LuaValue::Boolean(true)) => Ok(String::new()),
        _ => lua_tool_result(values).map(|_| String::new()),
    }
}

async fn call_lua_tool(lua: Lua, f: Option<Function>, pc: &PendingCall) -> Result<Value, String> {
    let Some(f) = f else {
        return Err("unknown tool".to_owned());
    };
    let input = build_tool_input(&pc.args, &pc.kwargs)?;
    let arg = json_to_lua(&lua, &input).map_err(|e| e.to_string())?;
    let values = f
        .call_async::<MultiValue>(arg)
        .await
        .map_err(|e| e.to_string())?;
    lua_tool_result(values).map(Value::String)
}

/// Run JavaScript in a sandboxed interpreter with memory and time limits.
/// Stdout lines are streamed to your {on_output} callback as they are produced.
/// If the code calls tools, those calls are dispatched to the Lua functions you
/// provide in {opts}.tools.
///
/// The result table has optional fields: `stdout` (string, trimmed combined
/// output) and `output` (string, the final expression value). On error, the
/// table is empty and the second return value is the error message.
///
/// @param code string JavaScript source code to execute.
/// @param opts table Required fields:
///   `timeout` (integer) - execution time limit in seconds.
///   `max_memory_mb` (integer) - memory limit in megabytes.
///   `on_output` (function) - called with each stdout line (string) as it is
///     produced. Must not yield.
/// Optional fields:
///   `preamble` (string?) - Source (helpers) evaluated ahead of {code}.
///     Tracebacks keep line 1 at {code} line 1.
///   `tools` (table?) - map of `name -> function` for tools the sandbox may call.
///     Each function receives the tool input table and must return `(string)` or
///     `(nil, err)`. Tool calls are batched and dispatched concurrently.
///   `files` (table?) - callbacks that serve `fs`.
///     Without it, any filesystem call ends the run. A missing callback refuses
///     that access, and `(nil, err)` refuses one call. Removing and renaming
///     always raise. `process.env` sees only non-secret variables like `HOME`.
///     Sleeps and metadata queries, `inspect` included, share a budget of
///     `timeout` seconds, and going over ends the run.
///     - `read(path)` returns `(content)`. A refusal raises.
///     - `write(path, content, append)` returns `(string)` or `(true)`. A
///       cancelled run drops a write still in flight. A failed write ends the
///       run, unless a read triggered it, then the read raises.
///     - `inspect(path)` gets the absolute path of each metadata query
///       (`statSync`, `readdirSync`) and returns `(true)` to allow it. A
///       listing covers everything under {path}. A refusal raises. Needs the
///       `fs_read` permission.
///     - `mkdir(path, parents)` returns `(true)` once the directory exists.
///       It only gets missing paths that passed `inspect`. A refusal raises.
/// @return (table, string?) Result table, plus an error string on failure.
/// @example
/// local result, err = maki.interpreter.run("console.log(2 + 2)", {
///   timeout = 30,
///   max_memory_mb = 256,
///   on_output = function(line) print("js: " .. line) end,
/// })
/// if err then error(err) end
/// if result.stdout then print(result.stdout) end
#[lua_fn(guard = Run, name = "run")]
async fn interpreter_run(
    lua: Lua,
    #[ctx] fs_read: bool,
    code: String,
    opts: Table,
) -> LuaResult<Pair<Table>> {
    let timeout_secs: u64 = required(&opts, INTERPRETER_RUN, "timeout")?;
    let max_memory_mb: usize = required(&opts, INTERPRETER_RUN, "max_memory_mb")?;
    let on_output: Function = required(&opts, INTERPRETER_RUN, "on_output")?;
    let preamble: String = opts.opt::<String>("preamble")?.unwrap_or_default();
    let tools_tbl: Option<Table> = opts.opt("tools")?;
    let files_tbl: Option<Table> = opts.opt("files")?;
    let file_fn = |name: &str| -> LuaResult<Option<Function>> {
        files_tbl.as_ref().map_or(Ok(None), |t| t.opt(name))
    };
    let read_fn = file_fn("read")?;
    let write_fn = file_fn("write")?;
    let inspect_fn = file_fn("inspect")?;
    let mkdir_fn = file_fn("mkdir")?;
    if inspect_fn.is_some() && !fs_read {
        return Err(denied_error(Permission::FsRead));
    }

    let mut fns = Vec::new();
    if let Some(t) = tools_tbl {
        for pair in t.pairs::<String, Function>() {
            let (name, f) = pair?;
            fns.push((name, f));
        }
    }
    let names: Vec<String> = fns.iter().map(|(name, _)| name.clone()).collect();

    let cancel = lua
        .app_data_ref::<TaskHandle>()
        .map(|h| lock_cell(&h).cancel.clone())
        .unwrap_or_else(CancelToken::none);

    let timeout = Duration::from_secs(timeout_secs);
    let max_memory = max_memory_mb * 1024 * 1024;
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_bg = Arc::clone(&cancelled);

    let (tx, mut rx) = unbounded_channel::<BridgeMsg>();
    let run = spawn_blocking(move || {
        let call_tool: JsToolFn = {
            let tx = tx.clone();
            Arc::new(move |pc| {
                let tx = tx.clone();
                Box::pin(async move {
                    let (reply_tx, reply_rx) = oneshot::channel();
                    tx.send(BridgeMsg::Call(pc, reply_tx))
                        .map_err(|_| BRIDGE_CLOSED.to_owned())?;
                    reply_rx.await.map_err(|_| BRIDGE_CLOSED.to_owned())?
                })
            })
        };
        let files: JsFileFn = {
            let tx = tx.clone();
            Arc::new(move |op| {
                let (reply_tx, reply_rx) = oneshot::channel();
                tx.send(BridgeMsg::File(op, reply_tx))
                    .map_err(|_| BRIDGE_CLOSED.to_owned())?;
                reply_rx
                    .blocking_recv()
                    .map_err(|_| BRIDGE_CLOSED.to_owned())?
            })
        };
        let on_output: JsOutputFn = {
            let tx = tx.clone();
            Arc::new(move |chunk| {
                for line in chunk.lines() {
                    let _ = tx.send(BridgeMsg::Line(line.to_owned()));
                }
            })
        };

        js::run(
            &code,
            JsRunConfig {
                preamble,
                tool_names: names,
                call_tool,
                files: Some(files),
                limits: JsLimits {
                    timeout,
                    max_memory,
                },
                cancelled: cancelled_bg,
                on_output,
            },
        )
        .map_err(|e| e.to_string())
    });

    let recv_loop = async {
        let _cancel_guard = CancelOnDrop(Arc::clone(&cancelled));
        let mut lines = 0usize;
        let mut in_flight: FuturesUnordered<Pin<Box<dyn Future<Output = ()> + Send>>> =
            FuturesUnordered::new();
        let mut rx_closed = false;

        while !rx_closed || !in_flight.is_empty() {
            tokio::select! {
                msg = rx.recv(), if !rx_closed => {
                    let Some(msg) = msg else {
                        rx_closed = true;
                        continue;
                    };
                    match msg {
                        BridgeMsg::Line(line) => {
                            on_output.call::<()>(line)?;
                            lines += 1;
                            if lines.is_multiple_of(LINES_PER_YIELD) {
                                yield_now().await;
                            }
                        }
                        BridgeMsg::Call(pc, reply) => {
                            let f = fns
                                .iter()
                                .find(|(name, _)| name == &pc.name)
                                .map(|(_, f)| f.clone());
                            let lua = lua.clone();
                            in_flight.push(Box::pin(async move {
                                let result = call_lua_tool(lua, f, &pc).await;
                                let _ = reply.send(result.map_err(|e| format!("{}: {e}", pc.name)));
                            }));
                        }
                        BridgeMsg::File(op, reply) => {
                            let result = match op {
                                FileOp::Read(path) => call_lua_file_fn(read_fn.as_ref(), path)
                                    .await
                                    .and_then(lua_tool_result),
                                FileOp::Write(w) => {
                                    call_lua_file_fn(write_fn.as_ref(), (w.path, w.content, w.append))
                                        .await
                                        .and_then(file_ack)
                                }
                                FileOp::Inspect(path) => call_lua_file_fn(inspect_fn.as_ref(), path)
                                    .await
                                    .and_then(file_ack),
                                FileOp::Mkdir(dir) => {
                                    call_lua_file_fn(mkdir_fn.as_ref(), (dir.path, dir.parents))
                                        .await
                                        .and_then(file_ack)
                                }
                            };
                            let _ = reply.send(result);
                        }
                    }
                }
                Some(()) = in_flight.next(), if !in_flight.is_empty() => {}
            }
        }
        Ok::<(), mlua::Error>(())
    };

    // A cancel comes back as a pair error, not a raise, so the caller can
    // still report the lines it streamed before the cut.
    let (result, cb) = match cancel.race(async { tokio::join!(run, recv_loop) }).await {
        Ok(v) => v,
        Err(e) => return Ok((None, Some(e))),
    };
    cb?;
    let result = result.map_err(mlua::Error::external)?;

    let tbl = lua.create_table()?;
    match result {
        Ok(ir) => {
            if !ir.stdout.is_empty() {
                tbl.set("stdout", ir.stdout.trim_end())?;
            }
            if let Some(val) = ir.output {
                tbl.set("output", val.to_string())?;
            }
            Ok((Some(tbl), None))
        }
        Err(e) => Ok((Some(tbl), Some(e))),
    }
}

lua_table! {
    /// Run JavaScript in a memory-safe, time-limited sandbox.
    ///
    /// The sandbox uses QuickJS-NG. Code can call back into Lua-defined tools,
    /// and stdout is streamed line by line.
    ///
    /// ```lua
    /// local r, err = maki.interpreter.run("console.log('hello')", {
    ///   timeout = 10,
    ///   max_memory_mb = 128,
    ///   on_output = function(line) print(line) end,
    /// })
    /// ```
    "maki.interpreter" => pub(crate) fn create_interpreter_table(
        perms: &PluginPermissions,
        fs_read: bool,
    ), DOCS [
        interpreter_run(perms, fs_read),
    ]
}
