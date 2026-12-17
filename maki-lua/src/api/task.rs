//! `maki.task`. The host keeps the subagent transcripts, so a plugin only needs
//! to list the tasks and show one.

use std::sync::Arc;

use maki_agent::SessionMailbox;
use maki_lua_macro::{lua_fn, lua_table};
use maki_providers::RequestOptions;
use maki_storage::id::MakiId;
use mlua::{Either as LuaEither, Lua, LuaSerdeExt, Result as LuaResult, Table, UserDataRef, Value};
use tokio::sync::mpsc::UnboundedSender;

use crate::api::agent::{delivery, plugin_input};
use crate::api::session::newest_messages_table;
use crate::api::util::command::{TaskRequest, UiAction, ui_json_roundtrip};
use crate::api::util::convert::TableExt;
use crate::api::util::ctx::LuaCtx;
use crate::api::util::pair::{Pair, err_pair, try_pair};
use crate::background::{BackgroundTasks, SendMiss};
use crate::plugin_permissions::PluginPermissions;
use crate::runtime::{CANCEL_ABANDON_AFTER, is_user_action};

const USER_ACTION_ERR: &str = "stopping a task requires a user command or keybind";
const TASK_ID_ERR: &str = "stop(ctx, id): id must be a string";
const STOP_OPTS_ERR: &str = "stop(id, opts): opts must be a table";
const LAST_KEY: &str = "last";
const NAME_KEY: &str = "name";
const NAMES_SEP: &str = ", ";

async fn roundtrip(
    lua: Lua,
    tx: Option<UnboundedSender<UiAction>>,
    req: TaskRequest,
) -> LuaResult<Pair<Value>> {
    ui_json_roundtrip(&lua, tx.as_ref(), |reply_tx| UiAction::Task {
        req,
        reply_tx,
    })
    .await
}

/// Lists the focused session's chats in chat order. Entry 1 is always the main
/// chat, with id `"main"` and no `status`: its work is the session's own, and
/// `maki.session.live()` already reports that. The rest are subagents: one a
/// tool spawned has its tool call's id, one a plugin opened with
/// [maki.agent.session](#maki-agent-session) has its session id and a
/// `plugin` field.
///
/// @return (table|nil, string|nil) Array of `{id, session, name, description?, focused, status?,
///   plugin?, tool?, parent?, part?, wrapper?, started_at?, ended_at?, cost?}`, or nil and an error.
///   `description` is the task's short description beside its codename, absent
///   when the task had none.
///   `status` is `"working"`, `"idle"` (a plugin task between prompts), `"done"`,
///   `"error"` or `"cancelled"`. `session` is the chat session that `stop()` asks for.
///   `tool` is the tool whose call the task runs, like `"task"` or `"bash"`, and is
///   absent on a session a plugin opened on its own. `parent` is the id of the call
///   the task runs under, like a `batch`, which is listed only once it moved. `part`
///   is true for a piece listed with `ctx:set_parts()`: stopping it stops its whole
///   call, while a subagent the call started stops alone. `wrapper` is true for a
///   call that `/tasks` replaces with the tasks under it, so it gets no row and does
///   not count as running. `started_at` and `ended_at` are Unix seconds: when the
///   task started or moved, and when it finished. Tasks saved before they were
///   recorded lack them. `cost` is what a subagent billed so far, in dollars,
///   absent when `ui.show_cost` is false. The main chat has none of the three.
/// @example
/// for _, t in ipairs(maki.task.list() or {}) do
///   print(t.name, t.status or "main")
/// end
#[lua_fn]
async fn list(lua: Lua, #[ctx] tx: Option<UnboundedSender<UiAction>>) -> LuaResult<Pair<Value>> {
    roundtrip(lua, tx, TaskRequest::List).await
}

/// Shows a task's transcript, the way the chat cycling keys do. An id from
/// another session returns an error instead of landing on the wrong task.
///
/// @param id string Task id, as returned by `list()`. `"main"` is the main chat.
/// @return (boolean|nil, string|nil) true on success, or nil and an error.
/// @example
/// local _, err = maki.task.focus("main")
#[lua_fn]
async fn focus(
    lua: Lua,
    #[ctx] tx: Option<UnboundedSender<UiAction>>,
    id: String,
) -> LuaResult<Pair<Value>> {
    roundtrip(lua, tx, TaskRequest::Focus { id }).await
}

/// Deletes a finished task and its saved transcript. Refuses the main chat and
/// running tasks. Deleting the focused task moves focus to the chat before it.
///
/// @param id string Task id, as returned by `list()`.
/// @return (boolean|nil, string|nil) true on success, or nil and an error.
/// @example
/// local _, err = maki.task.remove("toolu_01")
#[lua_fn(guard = SessionWrite)]
async fn remove(
    lua: Lua,
    #[ctx] tx: Option<UnboundedSender<UiAction>>,
    id: String,
) -> LuaResult<Pair<Value>> {
    roundtrip(lua, tx, TaskRequest::Remove { id }).await
}

/// Stops a task in the focused session, the same way Esc in its tab does. A
/// plugin task can be stopped while idle, even before its first prompt. The
/// main chat, a finished task, or an unknown id returns an error.
///
/// Only the user may stop a task, so this works in a command the user typed
/// or a key they pressed. Tools, hooks, autocmds, `maki.async` tasks, and
/// commands run through `maki.api.run_command` get an error instead, or any
/// plugin could stop work that is not its own.
///
/// From a tool handler, `stop(ctx, id)` is the model's stop. It stops a
/// background task (a command or subagent) that the calling agent moved,
/// which is allowed because the tool call belongs to a turn the user started.
/// A subagent stopped this way ends its pending `:prompt()` with
/// `"stopped by parent agent"`.
///
/// It waits up to 5 seconds for the final reply and returns it, and the agent
/// gets no notice of the end. A later reply reaches the agent as a quiet
/// notice instead. A subagent nested in a moved call, like a `task` in a
/// `batch`, stops alone and returns at once, because that call's result
/// reports what it did. A task another agent moved, a finished task or an
/// unknown id returns an error that lists the agent's running tasks.
///
/// @param id string|LuaCtx Task id, as returned by `list()`. Or the handler's
///   ctx, for the model's stop.
/// @param opts table|string `session` (string), the chat session of the
///   `list()` row. If the user switched sessions since, this returns an error
///   rather than stopping a task with the same id in the other session. With a
///   ctx: the background task id.
/// @return (boolean|table|nil, string|nil) true on success, or nil and an
///   error. With a ctx, success is `{name, output?, parent?}`: the task's
///   name in `/tasks`, the final reply unless it was late, and the id of the
///   call a nested subagent ran in.
/// @example
/// local _, err = maki.task.stop(task.id, { session = task.session })
/// -- in a tool handler
/// local stopped, err = maki.task.stop(ctx, input.id)
#[lua_fn]
async fn stop(
    lua: Lua,
    #[ctx] tx: Option<UnboundedSender<UiAction>>,
    id: LuaEither<UserDataRef<LuaCtx>, String>,
    opts: Value,
) -> LuaResult<Pair<Value>> {
    let id = match id {
        LuaEither::Left(ctx) => {
            let Value::String(task_id) = opts else {
                return Err(mlua::Error::runtime(TASK_ID_ERR));
            };
            let task_id = String::from(&*task_id.to_str()?);
            let asker = try_pair!(asker(&ctx, "maki.task.stop"));
            drop(ctx);
            let stopped = try_pair!(
                BackgroundTasks::of(&lua)
                    .stop_by_model(asker, &task_id, CANCEL_ABANDON_AFTER)
                    .await
            );
            return Ok((Some(lua.to_value(&stopped)?), None));
        }
        LuaEither::Right(id) => id,
    };
    if !is_user_action(&lua) {
        return Ok(err_pair(USER_ACTION_ERR));
    }
    let Value::Table(opts) = opts else {
        return Err(mlua::Error::runtime(STOP_OPTS_ERR));
    };
    let session = opts.get::<String>("session")?;
    roundtrip(lua, tx, TaskRequest::Stop { id, session }).await
}

/// Whose tasks `stop`, `send` and `messages` may touch from a tool handler:
/// the mailbox its agent reads. `None` outside a run.
fn asker(ctx: &LuaCtx, method: &str) -> Result<Option<MakiId>, String> {
    let agent = ctx.agent().ok_or_else(|| ctx.cap_err(method))?;
    Ok(agent.mailbox.as_ref().map(SessionMailbox::session_id))
}

/// Messages a background subagent that the calling agent moved, the way the
/// `task_message` tool does. The subagent reads it as an interrupt from its
/// parent once its current turn ends, and one still waiting for a slot reads
/// it with its first prompt.
///
/// With `interrupt` it does not wait for the turn to end, nor for the calls
/// the subagent moved. The reply stops and running tools are cancelled (bash
/// returns what it printed so far), then the subagent reads the message and
/// carries on with its history intact. With no turn running the message
/// waits like any other.
///
/// {id} can also name a subagent nested in a call the agent moved, like a
/// `task` in a `batch`. The id of the call itself messages every subagent
/// still running in it.
///
/// @param ctx LuaCtx The tool handler's ctx.
/// @param id string Task id, from its receipt.
/// @param text string The message.
/// @param opts table? Optional fields:
///   `interrupt` (boolean?) - cut its current turn short. Default: `false`.
/// @return (table|nil, string|nil) `{name}`, the task's name in `/tasks`
///   (comma-separated when it reached several), or nil and an error. A
///   recently ended task reports its final status. An unknown target reports
///   which subagents the caller can still reach.
/// @example
/// local sent, err = maki.task.send(ctx, input.id, input.message)
/// if not sent then return { llm_output = err, is_error = true } end
/// return "Message queued for " .. sent.name .. "."
#[lua_fn]
async fn send(
    lua: Lua,
    ctx: UserDataRef<LuaCtx>,
    id: String,
    text: String,
    opts: Option<Table>,
) -> LuaResult<Pair<Table>> {
    let delivery = delivery(opts.as_ref());
    let asker = try_pair!(asker(&ctx, "maki.task.send"));
    // A sent message never picks the run's settings, so these are inert.
    let input = || plugin_input(text.clone(), RequestOptions::default());
    let names = match BackgroundTasks::of(&lua).send(asker, &id, input, delivery) {
        Ok(names) => names,
        // The target already finished on its own, so the message was only
        // late. Both slots are filled and the caller reports it as a plain
        // result; a failure flag makes the model resend the message.
        Err(SendMiss::Ended(ended)) if ended.finished() => {
            return Ok((Some(lua.create_table()?), Some(ended.to_string())));
        }
        Err(miss) => return Ok(err_pair(miss)),
    };
    let sent = lua.create_table()?;
    sent.set(NAME_KEY, names.join(NAMES_SEP))?;
    Ok((Some(sent), None))
}

/// Reads the transcript of a background subagent that the calling agent
/// moved, oldest first, while it works. The messages have the shape
/// `maki.session.messages` returns. It takes the ids `send(ctx, id)` takes,
/// except the id of a call, since it reads one subagent. Works without an
/// interactive UI.
///
/// @param ctx LuaCtx The tool handler's ctx.
/// @param id string Task id, from its receipt.
/// @param opts table? `last` (integer?) only the newest `last` messages.
/// @return (table|nil, string|nil) Array of messages, or nil and
///   `"no running background subagent with id <id>; running: ..."`.
/// @example
/// local msgs = maki.task.messages(ctx, input.id, { last = 1 })
/// local last = msgs and msgs[1]
/// if last and last.content[1].type == "text" then
///   print(last.content[1].text)
/// end
#[lua_fn(guard = SessionRead)]
async fn messages(
    lua: Lua,
    ctx: UserDataRef<LuaCtx>,
    id: String,
    opts: Option<Table>,
) -> LuaResult<Pair<Table>> {
    let last = opts
        .map(|opts| opts.opt::<usize>(LAST_KEY))
        .transpose()?
        .flatten();
    let asker = try_pair!(asker(&ctx, "maki.task.messages"));
    drop(ctx);
    let control = try_pair!(BackgroundTasks::of(&lua).subagent(asker, &id));
    let history = Arc::clone(&control.transcript().load().messages);
    Ok((
        Some(newest_messages_table(&lua, &history, last).await?),
        None,
    ))
}

lua_table! {
    /// The subagents of the focused session and their transcripts. Tasks are
    /// spawned by the `task` tool and addressed by an id that survives a reload.
    /// Without an interactive UI every function returns
    /// `nil, "no interactive UI attached"`, except the ones that take a tool
    /// handler's ctx: they reach the background tasks its agent moved.
    "maki.task" => pub(crate) fn create_task_table(
        tx: Option<UnboundedSender<UiAction>>,
        perms: &PluginPermissions,
    ),
    DOCS [list(tx), focus(tx), remove(perms, tx), stop(tx), send, messages(perms)]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::util::command::{NO_UI_ERR, UiReply};
    use crate::api::util::fake_picker::{
        DOWN, ESC, PAGE_DOWN, UP, load_picker, real_display_width,
    };
    use mlua::Table;
    use serde_json::json;
    use std::thread::JoinHandle;
    use test_case::test_case;
    use tokio::sync::mpsc::UnboundedReceiver;
    use tokio::sync::mpsc::UnboundedSender;
    use tokio::sync::mpsc::unbounded_channel;
    use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

    use crate::runtime::{TaskCell, TaskScope, run_command_scoped};
    use maki_agent::cancel::CancelToken;

    const TASK_ID: &str = "toolu_01";
    const DONE_ID: &str = "toolu_02";
    const ERROR_ID: &str = "toolu_03";
    const MAIN_ID: &str = "main";
    const MAIN_NAME: &str = "chat";
    const SUBAGENT_NAME: &str = "explore repo";
    const WORKING_STATUS: &str = "working";
    const DONE_STATUS: &str = "done";
    const ERROR_STATUS: &str = "error";
    const NIL_STATUS: &str = "nil";
    const CHAT_SESSION: &str = "chat-session";
    const JOB_ID: u32 = 7;
    const UNKNOWN_TASK_ERR: &str = "unknown task: toolu_01";
    const NO_REQUEST_ERR: &str = "expected a task request";
    const LIST_CALL: &str = "return task.list()";
    const FOCUS_CALL: &str = "return task.focus('toolu_01')";
    const REMOVE_CALL: &str = "return task.remove('toolu_01')";
    const STOP_CALL: &str = "return task.stop('toolu_01', {session='chat-session'})";
    const LIST_SCRIPT: &str = "
        local tasks = task.list()
        local ids, statuses = {}, {}
        for i, t in ipairs(tasks) do
            ids[i] = t.id
            statuses[i] = tostring(t.status)
        end
        return table.concat(ids, ','), table.concat(statuses, ','), tasks[1].name
    ";
    const CTRL_S: &str = "<C-s>";
    const CTRL_X: &str = "<C-x>";
    const VIM_UP: &str = "k";
    const VIM_DOWN: &str = "j";
    const TASK_NAME: &str = "work";
    const OLDEST_ID: &str = "toolu_04";
    const MIDDLE_ID: &str = "toolu_05";
    const NEWEST_ID: &str = "toolu_06";
    const SPAWN_ORDER: [&str; 3] = [OLDEST_ID, MIDDLE_ID, NEWEST_ID];

    fn lua_with_task(tx: Option<UnboundedSender<UiAction>>) -> Lua {
        let lua = Lua::new();
        let t = create_task_table(&lua, tx, &PluginPermissions::trusted()).unwrap();
        lua.globals().set("task", t).unwrap();
        lua
    }

    /// Answers the first request with {reply} and hands it back to assert on.
    /// Join only after dropping the `Lua` that holds the sender, or a missing
    /// request parks the thread forever.
    fn spawn_host(mut rx: UnboundedReceiver<UiAction>, reply: UiReply) -> JoinHandle<TaskRequest> {
        std::thread::spawn(move || {
            let Some(UiAction::Task { req, reply_tx }) = rx.blocking_recv() else {
                panic!("{NO_REQUEST_ERR}");
            };
            reply_tx.send(reply).unwrap();
            req
        })
    }

    #[test_case(LIST_CALL ; "list")]
    #[test_case(FOCUS_CALL ; "focus")]
    #[test_case(REMOVE_CALL ; "remove")]
    #[tokio::test]
    async fn without_ui_returns_error_pair(code: &str) {
        let lua = lua_with_task(None);
        let (val, err): (Value, Option<String>) = lua.load(code).eval_async().await.unwrap();
        assert!(val.is_nil());
        assert_eq!(err.as_deref(), Some(NO_UI_ERR));
    }

    /// A stale id should be visible but not fatal: the host's `Err` comes back
    /// as the `(nil, err)` pair, word for word, without raising into the plugin.
    #[test_case(LIST_CALL ; "list")]
    #[test_case(FOCUS_CALL ; "focus")]
    #[test_case(REMOVE_CALL ; "remove")]
    #[tokio::test]
    async fn host_error_reply_surfaces_as_error_pair(code: &str) {
        let (tx, rx) = unbounded_channel::<UiAction>();
        let lua = lua_with_task(Some(tx));
        let host = spawn_host(rx, Err(UNKNOWN_TASK_ERR.to_owned()));

        let (val, err): (Value, Option<String>) = lua
            .load(code)
            .eval_async()
            .await
            .expect("error reply must not throw");
        assert!(val.is_nil());
        assert_eq!(err.as_deref(), Some(UNKNOWN_TASK_ERR));

        drop(lua);
        host.join().unwrap();
    }

    /// `plugins/task/picker_rows.lua` spots the main chat with `if not task.status`,
    /// so a missing key has to stay missing on the Lua side.
    #[tokio::test]
    async fn list_passes_host_array_through_unchanged() {
        let (tx, rx) = unbounded_channel::<UiAction>();
        let lua = lua_with_task(Some(tx));
        let host = spawn_host(
            rx,
            Ok(json!([
                { "id": MAIN_ID, "name": MAIN_NAME, "focused": true },
                { "id": TASK_ID, "name": SUBAGENT_NAME, "status": WORKING_STATUS, "focused": false },
                { "id": DONE_ID, "name": SUBAGENT_NAME, "status": DONE_STATUS, "focused": false },
                { "id": ERROR_ID, "name": SUBAGENT_NAME, "status": ERROR_STATUS, "focused": false },
            ])),
        );

        let (ids, statuses, main_name): (String, String, String) =
            lua.load(LIST_SCRIPT).eval_async().await.unwrap();
        assert_eq!(ids, format!("{MAIN_ID},{TASK_ID},{DONE_ID},{ERROR_ID}"));
        assert_eq!(
            statuses,
            format!("{NIL_STATUS},{WORKING_STATUS},{DONE_STATUS},{ERROR_STATUS}")
        );
        assert_eq!(main_name, MAIN_NAME);

        drop(lua);
        assert!(matches!(host.join().unwrap(), TaskRequest::List));
    }

    #[tokio::test]
    async fn focus_roundtrips_through_ui_channel() {
        let (tx, mut rx) = unbounded_channel::<UiAction>();
        let lua = lua_with_task(Some(tx));
        std::thread::spawn(move || {
            let Some(UiAction::Task {
                req: TaskRequest::Focus { id },
                reply_tx,
            }) = rx.blocking_recv()
            else {
                panic!("expected focus request");
            };
            reply_tx.send(Ok(json!({ "focused": id }))).unwrap();
        });
        let (val, err): (Table, Option<String>) = lua
            .load(format!("return task.focus('{TASK_ID}')"))
            .eval_async()
            .await
            .unwrap();
        assert_eq!(err, None);
        assert_eq!(val.get::<String>("focused").unwrap(), TASK_ID);
    }

    #[tokio::test]
    async fn remove_roundtrips_through_ui_channel() {
        let (tx, rx) = unbounded_channel::<UiAction>();
        let lua = lua_with_task(Some(tx));
        let host = spawn_host(rx, Ok(json!(true)));

        let (val, err): (bool, Option<String>) = lua.load(REMOVE_CALL).eval_async().await.unwrap();
        assert!(val);
        assert_eq!(err, None);

        drop(lua);
        assert!(matches!(host.join().unwrap(), TaskRequest::Remove { id } if id == TASK_ID));
    }

    #[tokio::test]
    async fn stop_from_a_user_command_roundtrips_through_ui_channel() {
        let (tx, rx) = unbounded_channel::<UiAction>();
        let lua = lua_with_task(Some(tx));
        let host = spawn_host(rx, Ok(json!(true)));

        let (val, err): (bool, Option<String>) =
            run_command_scoped(&lua, 0, lua.load(STOP_CALL).eval_async())
                .await
                .unwrap();
        assert!(val);
        assert_eq!(err, None);

        drop(lua);
        assert!(matches!(
            host.join().unwrap(),
            TaskRequest::Stop { id, session } if id == TASK_ID && session == CHAT_SESSION
        ));
    }

    enum Caller {
        Hook,
        CommandAlias,
        ChildOfUserCommand,
    }

    #[test_case(Caller::Hook ; "hook_outside_any_command")]
    #[test_case(Caller::CommandAlias ; "command_run_by_run_command")]
    #[test_case(Caller::ChildOfUserCommand ; "task_nested_in_a_user_command")]
    #[tokio::test]
    async fn stop_without_user_authority_never_reaches_the_host(caller: Caller) {
        let (tx, rx) = unbounded_channel::<UiAction>();
        let lua = lua_with_task(Some(tx));
        let stop = lua.load(STOP_CALL).eval_async();
        let (val, err): (Value, Option<String>) = async {
            match caller {
                Caller::Hook => stop.await,
                Caller::CommandAlias => run_command_scoped(&lua, 1, stop).await,
                Caller::ChildOfUserCommand => {
                    run_command_scoped(&lua, 0, async {
                        let child =
                            TaskScope::new(&lua, TaskCell::new(CancelToken::none(), None, None));
                        child.scope_future(stop).await
                    })
                    .await
                }
            }
        }
        .await
        .unwrap();
        assert!(val.is_nil());
        assert_eq!(err.as_deref(), Some(USER_ACTION_ERR));
        assert!(rx.is_empty());
    }

    /// A refusal means the rows on screen are stale, so the picker flashes it
    /// and lists again either way.
    #[test_case(None ; "stopped")]
    #[test_case(Some(UNKNOWN_TASK_ERR) ; "refused")]
    fn tasks_picker_stops_the_selected_row_and_refreshes(stop_error: Option<&str>) {
        let lua = picker_lua(stop_error, &[DOWN, CTRL_S, ESC], &[TASK_ID], false);
        lua.load("open_tasks()").exec().unwrap();

        let globals = lua.globals();
        assert_eq!(globals.get::<String>("stopped_id").unwrap(), TASK_ID);
        assert_eq!(
            globals.get::<String>("stopped_session").unwrap(),
            CHAT_SESSION
        );
        assert_eq!(globals.get::<u32>("list_calls").unwrap(), 2);
        assert_eq!(
            globals.get::<Option<String>>("flashed").unwrap().as_deref(),
            stop_error
        );
    }

    /// Rows are main, then the running tasks newest first, and Ctrl+S stops
    /// whatever the keys left selected. Search is gone, so j/k navigate too.
    #[test_case(&[DOWN], NEWEST_ID ; "down_from_main_selects_the_next_row")]
    #[test_case(&[UP], OLDEST_ID ; "up_from_the_first_row_wraps_to_the_last")]
    #[test_case(&[PAGE_DOWN], OLDEST_ID ; "page_down_clamps_to_the_last_row")]
    #[test_case(&[VIM_UP], OLDEST_ID ; "k_moves_up_without_a_filter")]
    #[test_case(&[VIM_DOWN], NEWEST_ID ; "j_moves_down_without_a_filter")]
    fn tasks_picker_keys_move_the_selection(moves: &[&str], selected: &str) {
        let keys: Vec<&str> = moves.iter().copied().chain([CTRL_S, ESC]).collect();
        let lua = picker_lua(None, &keys, &SPAWN_ORDER, false);
        lua.load("open_tasks()").exec().unwrap();

        assert_eq!(lua.globals().get::<String>("stopped_id").unwrap(), selected);
    }

    const CJK_NAME: &str = "审查队列合并约束";
    const FAKE_WIN_WIDTH: usize = 80;
    const ROW_WIDTH_SCRIPT: &str = "
        local widths = {}
        for _, line in ipairs(drawn) do
            if #line > 1 then
                local w = 0
                for _, span in ipairs(line) do
                    w = w + maki.ui.display_width(span[1])
                end
                widths[#widths + 1] = w
            end
        end
        return widths
    ";

    /// A CJK name costs two cells per char. Counting codepoints instead pads
    /// the row past the border by one cell per char, so the trailers drift
    /// right row by row. Every task row must fill the window exactly.
    #[test]
    fn tasks_picker_rows_fill_the_window_with_cjk_names() {
        let lua = picker_lua(None, &[ESC], &[TASK_ID], false);
        lua.load(format!(
            "tasks[2].name = '{CJK_NAME}'
             tasks[2].started_at = os.time() - 17
             tasks[2].cost = 0.03
             tasks[3] = {{id = '{DONE_ID}', session = chat_session, name = 'lint',
                         status = 'done', started_at = os.time() - 40,
                         ended_at = os.time() - 10, cost = 0.25}}
             open_tasks()"
        ))
        .exec()
        .unwrap();

        let widths: Vec<usize> = lua.load(ROW_WIDTH_SCRIPT).eval().unwrap();
        assert_eq!(widths.len(), 3, "expected one width per task row");
        assert!(
            widths.iter().all(|&w| w == FAKE_WIN_WIDTH),
            "every task row must fill the window, got {widths:?}"
        );
    }

    const LONG_BASH_CMD: &str = "执行全量后端构建，检查新增队列与现有归档流程的兼容性。 in zhuhuo-wecom-sidebar/backend-app";
    const BASH_TOOL: &str = "bash";
    const ELLIPSIS_GAP: &str = "… ";
    const BASH_TRAILER_FULL: &str = "100s  bash ";
    const BASH_TRAILER_OWNER_ONLY: &str = "bash ";
    const BASH_ELAPSED_SECS: u64 = 100;
    const NARROW_WIN_WIDTH: usize = 20;

    fn install_truncate_text(lua: &Lua) {
        let ui: Table = lua
            .globals()
            .get::<Table>("maki")
            .unwrap()
            .get("ui")
            .unwrap();
        ui.set(
            "truncate_text",
            lua.create_function(|lua, (text, max_width): (String, usize)| {
                let mut width = 0;
                let mut idx = 0;
                for (i, c) in text.char_indices() {
                    let w = UnicodeWidthChar::width(c).unwrap_or(0);
                    if width + w > max_width {
                        break;
                    }
                    width += w;
                    idx = i + c.len_utf8();
                }
                let tbl = lua.create_table()?;
                tbl.set("head", &text[..idx])?;
                tbl.set("tail", &text[idx..])?;
                Ok(tbl)
            })
            .unwrap(),
        )
        .unwrap();
    }

    #[test_case(FAKE_WIN_WIDTH, BASH_TRAILER_FULL ; "wide_row_keeps_time")]
    #[test_case(NARROW_WIN_WIDTH, BASH_TRAILER_OWNER_ONLY ; "narrow_row_keeps_owner_only")]
    fn tasks_picker_truncated_bash_row_keeps_gap_before_trailer(
        width: usize,
        expected_trailer: &str,
    ) {
        let lua = picker_lua(None, &[ESC], &[TASK_ID], false);
        install_truncate_text(&lua);
        lua.load(format!(
            "local orig_open = maki.ui.open_win
             maki.ui.open_win = function(buf, opts)
                 local w = orig_open(buf, opts)
                 w.width = {width}
                 return w
             end
             tasks[2].name = '{LONG_BASH_CMD}'
             tasks[2].tool = '{BASH_TOOL}'
             tasks[2].started_at = os.time() - {BASH_ELAPSED_SECS}
             open_tasks()"
        ))
        .exec()
        .unwrap();

        let bash_row: String = lua
            .load(format!(
                "for _, line in ipairs(drawn) do
                     local parts = {{}}
                     for _, span in ipairs(line) do
                         parts[#parts + 1] = span[1]
                     end
                     local text = table.concat(parts)
                     if text:find('{BASH_TOOL}', 1, true) then
                         return text
                     end
                 end
                 return ''"
            ))
            .eval()
            .unwrap();

        assert_eq!(
            bash_row.width(),
            width,
            "row must match window width: {bash_row:?}"
        );
        let prefix = bash_row
            .strip_suffix(expected_trailer)
            .unwrap_or_else(|| panic!("expected trailer {expected_trailer:?} in {bash_row:?}"));
        assert!(
            prefix.contains(ELLIPSIS_GAP) && prefix.ends_with(' '),
            "expected ellipsis and space gap before trailer in {bash_row:?}"
        );
    }

    /// A shared job is listed and stopped by the picker even though another
    /// plugin started it, and stopping a job never touches the task path.
    #[test]
    fn tasks_picker_stops_a_listed_job() {
        let lua = picker_lua(None, &[DOWN, DOWN, CTRL_S, ESC], &[TASK_ID], true);
        lua.load("open_tasks()").exec().unwrap();

        let globals = lua.globals();
        assert_eq!(globals.get::<u32>("stopped_job").unwrap(), JOB_ID);
        assert!(
            globals
                .get::<Option<String>>("stopped_id")
                .unwrap()
                .is_none()
        );
        assert_eq!(globals.get::<u32>("list_calls").unwrap(), 2);
    }

    const TASK_DESCRIPTION: &str = "find auth middleware";
    const SELECTED_STYLE: &str = "selected";
    const DIM_STYLE: &str = "dim";
    /// Each span of the first row carrying {TASK_ID} as "text:style" pairs.
    const ROW_STYLES_SCRIPT: &str = "
        for _, line in ipairs(drawn) do
            for _, span in ipairs(line) do
                if span[1]:find(task_name, 1, true) then
                    local out = {}
                    for _, s in ipairs(line) do
                        out[#out + 1] = s[1] .. ':' .. tostring(s[2])
                    end
                    return table.concat(out, '|')
                end
            end
        end
        return ''
    ";

    /// The description reads dim on a plain row, but the selection bar must
    /// run through it too, or the row breaks into a dark gap mid-label.
    #[test_case(&[DOWN, ESC], SELECTED_STYLE ; "selected_description_wears_the_selection")]
    #[test_case(&[ESC], DIM_STYLE ; "unselected_description_stays_dim")]
    fn tasks_picker_description_keeps_the_row_background(keys: &[&str], desc_style: &str) {
        let lua = picker_lua(None, keys, &[TASK_ID], false);
        lua.load(format!(
            "tasks[2].description = '{TASK_DESCRIPTION}'
             open_tasks()"
        ))
        .exec()
        .unwrap();

        let row: String = lua.load(ROW_STYLES_SCRIPT).eval().unwrap();
        assert!(
            row.contains(&format!("{TASK_DESCRIPTION}:{desc_style}")),
            "expected description styled {desc_style}: {row}"
        );
        assert!(!row.contains("nil"), "every span carries a style: {row}");
    }

    #[test]
    fn tasks_panel_caps_height_at_ten_and_opens_as_panel() {
        let many: Vec<String> = (1..=12).map(|i| format!("toolu_{i:02}")).collect();
        let refs: Vec<&str> = many.iter().map(String::as_str).collect();
        let lua = picker_lua(None, &[ESC], &refs, false);
        lua.load("open_tasks()").exec().unwrap();

        let globals = lua.globals();
        assert_eq!(globals.get::<String>("last_win_split").unwrap(), "panel");
        assert!(globals.get::<bool>("last_win_focus").unwrap());
        assert_eq!(globals.get::<u16>("last_height").unwrap(), 10);
    }

    #[test]
    fn tasks_panel_ctrl_x_unfocuses_and_restores_origin() {
        let lua = picker_lua(None, &[DOWN, CTRL_X], &[TASK_ID], false);
        lua.load("open_tasks()").exec().unwrap();

        let globals = lua.globals();
        assert_eq!(globals.get::<String>("focused_id").unwrap(), MAIN_ID);
        assert_eq!(globals.get::<u32>("focus_calls").unwrap(), 2);
    }

    const BUILTIN_RUNNER: &str = "return {backend = 'builtin'}";
    const HERDR_RUNNER: &str = "return {backend = 'herdr-core'}";

    fn panel_lua(runner: &str, keys: &[&str]) -> Lua {
        let lua = Lua::new();
        load_picker(
            &lua,
            keys,
            r#"
            tasks = {
                {id = 'main', session = 's1', name = 'chat', focused = true},
                {id = 't1', session = 's1', name = 'hawk', status = 'working', tool = 'task', focused = false},
            }
            jobs = {}
            autocmds = {}
            windows = {}
            maki = {
                async = {
                    run = function(fn) fn() end,
                    spawn = function(fn)
                        panel_events = coroutine.wrap(fn)
                        panel_events()
                    end,
                },
                task = {
                    list = function() return tasks end,
                    focus = function() return true end,
                    stop = function() return true end,
                },
                session = { current = function() return 's1' end },
                fn = { joblist = function() return jobs end },
                ui = {
                    buf = function() return { set_lines = function(_, lines) drawn = lines end } end,
                    open_win = function(_, opts)
                        local w = fake_win(opts.focus and picker_keys or {})
                        if not opts.focus then
                            function w:recv() return coroutine.yield() end
                        end
                        w.opts = opts
                        w.shown = opts.visible ~= false
                        w.open = true
                        function w:show() self.shown = true end
                        function w:hide() self.shown = false end
                        function w:is_open() return self.open end
                        function w:set_config(c) if c.height then self.cfg_height = c.height end end
                        local orig_close = w.close
                        function w:close() self.open = false; orig_close(self) end
                        windows[#windows + 1] = w
                        return w
                    end,
                    humantime = function(n) return n .. 's' end,
                    flash = function(s) flashed = s end,
                },
                api = {
                    create_autocmd = function(ev, opts)
                        if type(ev) == 'table' then
                            for _, name in ipairs(ev) do autocmds[name] = opts.callback end
                        else
                            autocmds[ev] = opts.callback
                        end
                    end,
                    register_command = function(opts) open_tasks = opts.handler end,
                },
                keymap = { set = function(_, key, handler) if key == '<C-x>' then ctrl_x = handler end end },
            }
            "#,
            &[
                ("runner", runner),
                (
                    "picker_rows",
                    include_str!("../../../plugins/task/picker_rows.lua"),
                ),
            ],
            include_str!("../../../plugins/task/picker.lua"),
        );
        real_display_width(&lua);
        lua
    }

    #[test]
    fn herdr_tasks_panel_stays_closed_until_toggled() {
        let lua = panel_lua(HERDR_RUNNER, &[CTRL_X, CTRL_X]);
        lua.load(
            r#"
            autocmds.TaskStatusChanged()
            assert(#windows == 0)
            ctrl_x()
            assert(#windows == 1 and windows[1].opts.focus and not windows[1].open)
            jobs = { {id = 1, command = 'cargo test', status = 'running'} }
            autocmds.JobStart()
            assert(#windows == 1)
            open_tasks()
            assert(#windows == 2 and windows[2].opts.focus and not windows[2].open)
            "#,
        )
        .exec()
        .unwrap();
    }

    #[test]
    fn tasks_panel_dual_mode_auto_shows_passive_and_toggles_focus() {
        let lua = panel_lua(BUILTIN_RUNNER, &[DOWN, CTRL_X, DOWN, CTRL_X]);
        lua.load(
            r#"
            autocmds.TaskStatusChanged()
            assert(#windows == 1, 'expected passive panel window')
            passive = windows[1]
            assert(passive.opts.split == 'panel')
            assert(passive.opts.focus == false)
            assert(passive.shown == true)
            assert(passive.cfg_height == 5)
            for _, width in ipairs({ passive.width + 12, passive.width - 12 }) do
                panel_events({ type = 'resize', width = width, height = passive.cfg_height - 2 })
                local text = ''
                for _, span in ipairs(drawn[#drawn]) do text = text .. span[1] end
                assert(text:sub(-5) == 'task ' and maki.ui.display_width(text) == width,
                    'tool column must follow the right edge while the panel is passive')
            end
            for _, line in ipairs(drawn) do
                local first = line[1] and line[1][1] or ''
                assert(first:sub(1, 1) ~= ' ', 'task panel lines must align flush left: ' .. first)
                for _, span in ipairs(line) do
                    assert(span[2] ~= 'selected', 'passive mode must not highlight selection')
                end
            end
            open_tasks()
            assert(#windows == 2)
            assert(windows[2].opts.focus == true)
            assert(windows[2].open == false, 'focused window closed after Ctrl+X')
            assert(passive.shown == true, 'passive panel stays visible after unfocus')

            tasks = {
                {id = 'main', session = 's1', name = 'chat', focused = true},
                {id = 't1', session = 's1', name = 'hawk', status = 'done', focused = false},
            }
            jobs = { {id = 1, command = 'echo ok', status = 'exited', exit_code = 0} }
            autocmds.TaskStatusChanged()
            assert(passive.shown == false, 'passive panel auto-hides once all tasks and jobs finish')

            open_tasks()
            assert(#windows == 3)
            assert(windows[3].opts.focus == true, 'Ctrl+X opens and focuses panel even after auto-hide')
            assert(windows[3].open == false, 'focused window closes again on Ctrl+X')
            assert(passive.shown == false, 'panel stays hidden after closing focused view with no running work')
            local saw_done_task, saw_exited_job = false, false
            for _, line in ipairs(drawn) do
                for _, span in ipairs(line) do
                    if span[1]:find('hawk', 1, true) then saw_done_task = true end
                    if span[1]:find('echo ok', 1, true) then saw_exited_job = true end
                end
            end
            assert(saw_done_task and saw_exited_job, 'Ctrl+X still shows finished tasks and exited jobs')

            tasks = { {id = 'main', session = 's1', name = 'chat', focused = true} }
            jobs = {}
            autocmds.TaskStatusChanged()
            assert(passive.shown == false, 'passive panel hides when no tasks remain')
            "#,
        )
        .exec()
        .unwrap();
    }

    /// Runs `plugins/task/picker.lua` against a fake `maki` that lists the main
    /// chat, then {task_ids} in spawn order and, when {with_job}, one shared
    /// job, and presses {keys}.
    fn picker_lua(
        stop_error: Option<&str>,
        keys: &[&str],
        task_ids: &[&str],
        with_job: bool,
    ) -> Lua {
        let lua = Lua::new();
        let globals = lua.globals();
        globals
            .set(
                "task_ids",
                lua.create_sequence_from(task_ids.iter().copied()).unwrap(),
            )
            .unwrap();
        globals.set("task_name", TASK_NAME).unwrap();
        globals.set("chat_session", CHAT_SESSION).unwrap();
        globals.set("stop_error", stop_error).unwrap();
        globals.set("with_job", with_job).unwrap();
        load_picker(
            &lua,
            keys,
            r#"
            tasks = {{id = 'main', session = chat_session, name = 'chat', focused = true}}
            for _, id in ipairs(task_ids) do
                tasks[#tasks + 1] = {id = id, session = chat_session, name = task_name, status = 'working'}
            end
            local jobs = with_job and {{id = 7, command = 'cargo test', status = 'running'}} or {{}}
            list_calls = 0
            focus_calls = 0
            maki = {
                task = {
                    list = function() list_calls = list_calls + 1; return tasks end,
                    focus = function(id) focus_calls = focus_calls + 1; focused_id = id; return true end,
                    stop = function(id, opts)
                        stopped_id, stopped_session = id, opts.session
                        if stop_error then return nil, stop_error end
                        return true
                    end,
                },
                session = {current = function() return chat_session end},
                fn = {
                    joblist = function(_) return jobs end,
                    jobstop = function(id) stopped_job = id end,
                },
                ui = {
                    buf = function() return {set_lines = function(_, lines) drawn = lines end} end,
                    open_win = function(_, opts)
                        last_win_split = opts and opts.split
                        last_win_focus = opts and opts.focus
                        local w = fake_win(picker_keys)
                        function w:set_config(c) if c.height then last_height = c.height end end
                        return w
                    end,
                    humantime = function(n) return n .. 's' end,
                    flash = function(s) flashed = s end,
                },
                api = {
                    create_autocmd = function() end,
                    register_command = function(opts) open_tasks = opts.handler end,
                },
                keymap = {set = function() end},
            }
        "#,
            &[
                ("runner", BUILTIN_RUNNER),
                (
                    "picker_rows",
                    include_str!("../../../plugins/task/picker_rows.lua"),
                ),
            ],
            include_str!("../../../plugins/task/picker.lua"),
        );
        real_display_width(&lua);
        lua
    }
}
