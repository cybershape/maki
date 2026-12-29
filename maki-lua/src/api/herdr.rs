use std::future::pending;
use std::sync::Arc;
use std::time::Duration;

use maki_agent::cancel::CancelToken;
use maki_agent::tools::BackgroundFor;
use maki_agent::{
    AgentEvent, AgentInput, Cutter, Delivery, EndReason, EventSender, RunLedger, SessionControl,
    SessionMailbox,
};
use maki_storage::id::MakiId;
use mlua::{Error as LuaError, Function, Lua, Result as LuaResult, Table, UserDataRef, Value};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use tokio::sync::oneshot;
use tokio::time::timeout;

use super::agent::LuaSession;
use super::util::convert::{TableExt, json_to_lua_exact, lua_to_json, reject_unknown_fields};
use super::util::ctx::LuaCtx;
use super::util::pair::{pair, try_pair};
use crate::herdr::{
    Core, Document, LaunchConfig, LaunchError, WAIT_TIMEOUT, key, mark_worker, retry_rpc,
};
use crate::plugin_permissions::{Permission, PluginPermissions};

const DEFAULT_WAIT_MS: u64 = 30_000;
const LIVENESS_INTERVAL: Duration = Duration::from_secs(30);
const CANCEL_GRACE: Duration = Duration::from_secs(5);
const DOCUMENT_BYTES: usize = 1024 * 1024;
const STOP_RESERVE: usize = 256;
const LAUNCH_OWNER: &str = "maki.launch_owner";
const CHILD_FLAG: &str = "--herdr-task";

pub(super) struct Worker {
    pub session: MakiId,
    pub call: String,
    pub receipt: Option<String>,
    pub name: String,
    pub background: BackgroundFor,
    pub control: Arc<SessionControl>,
    pub events: EventSender,
    pub ledger: Arc<RunLedger>,
    pub stopped: oneshot::Sender<String>,
}

#[derive(Default, Serialize)]
struct Inbox {
    background: bool,
    ack: u64,
    events: Vec<Json>,
    #[serde(skip)]
    committed: u64,
    #[serde(skip)]
    version: u64,
}

#[derive(Deserialize)]
struct Outbox {
    session_id: String,
    call_id: String,
    ready: bool,
    ack: u64,
    events: Vec<Report>,
}

#[derive(Deserialize)]
struct Report {
    seq: u64,
    kind: String,
    text: String,
}

impl Inbox {
    fn push(&mut self, mut event: Json) {
        event["seq"] = (self.committed + 1).into();
        self.events.push(event);
    }

    async fn publish(&mut self, core: &Core, name: &str) -> Result<(), String> {
        let value = serde_json::to_value(&*self).map_err(|e| e.to_string())?;
        self.version = write_document(core, name, self.version, &value).await?;
        if let Some(seq) = self.events.last().and_then(|e| e["seq"].as_u64()) {
            self.committed = seq;
        }
        Ok(())
    }

    fn accept(&mut self, doc: Document, worker: &Worker) -> Result<bool, String> {
        if doc.version == 0 {
            return Ok(false);
        }
        let out: Outbox = serde_json::from_value(doc.value).map_err(|e| e.to_string())?;
        if out.session_id != worker.session.to_string() || out.call_id != worker.call || !out.ready
        {
            return Err("unexpected worker outbox identity or readiness".into());
        }
        if out.ack > self.committed {
            return Err("worker acknowledged an unsent message".into());
        }
        let before = self.events.len();
        self.events
            .retain(|e| e["seq"].as_u64().is_some_and(|seq| seq > out.ack));
        let mut changed = before != self.events.len();
        for report in out.events {
            if report.seq <= self.ack {
                continue;
            }
            if report.seq != self.ack + 1 || report.kind != "report" {
                return Err("invalid worker report sequence or kind".into());
            }
            if worker.control.ended().is_none() && worker.background.chat() == Some(worker.session)
            {
                let name = &worker.name;
                let text = &report.text;
                SessionMailbox::notify(
                    worker.session,
                    format!("[Report from {name}]\n{text}"),
                    Some(&format!("{name} reported: {text}")),
                    true,
                )
                .map_err(|e| e.to_string())?;
            }
            self.ack = report.seq;
            changed = true;
        }
        Ok(changed)
    }

    async fn deliver(
        &mut self,
        core: &Core,
        name: &str,
        input: AgentInput,
        delivery: Delivery,
        events: &EventSender,
    ) -> Result<(), String> {
        let kind = match delivery {
            Delivery::NextTurn => "message",
            Delivery::Interrupt => "interrupt",
        };
        let event = json!({"kind":kind,"text":input.message,"source":input.source.as_str(),"images":input.images});
        if serde_json::to_vec(&event).map_err(|e| e.to_string())?.len()
            > DOCUMENT_BYTES - STOP_RESERVE
        {
            return Err(
                "worker input exceeds the Core document size limit (1 MiB including envelope)"
                    .into(),
            );
        }
        self.push(event);
        self.publish(core, name).await?;
        let _ = events.send(AgentEvent::QueueItemConsumed {
            text: input.message,
            images: input.images,
        });
        Ok(())
    }
}

async fn write_document(
    core: &Core,
    name: &str,
    version: u64,
    value: &Json,
) -> Result<u64, String> {
    retry_rpc(|| async {
        match core.set(name, version, value).await {
            Ok(version) => Ok(version),
            Err(err) => match core.get(name).await {
                Ok(doc) if doc.value == *value => Ok(doc.version),
                _ => Err(err),
            },
        }
    })
    .await
}

impl Worker {
    async fn run(
        self,
        base: String,
        cwd: String,
        abandoned: CancelToken,
    ) -> Result<Document, String> {
        if let Some(reason) = self.control.ended() {
            return Err(reason.to_string());
        }
        if abandoned.is_cancelled() {
            return Err("cancelled".into());
        }
        let owner = MakiId::generate();
        if let Some(receipt) = self.receipt.as_deref() {
            mark_worker(
                self.session,
                &self.call,
                &base,
                owner,
                (receipt != self.call).then_some(receipt),
            )?;
        }
        let core = Core::discover();
        let launch = LaunchConfig {
            name: Some(base.clone()),
            args: vec![CHILD_FLAG.into(), base.clone()],
            cwd: Some(cwd.into()),
            labels: [(LAUNCH_OWNER.to_owned(), owner.to_string())].into(),
            ..LaunchConfig::default()
        };
        // The independent task keeps the launch reply even if Lua drops its future.
        let id = match core.launch(launch).await {
            Ok(id) => id,
            Err(LaunchError::Failed(error)) => return Err(error),
            Err(LaunchError::Rpc(error)) => {
                let owner = owner.to_string();
                retry_rpc(|| core.owned_terminal(&base, &owner))
                    .await?
                    .ok_or(error)?
            }
        };
        let mut inbox = Inbox {
            background: self.background.chat() == Some(self.session),
            ..Inbox::default()
        };
        let input = format!("{base}-i");
        let result = format!("{base}-r");
        let cancel = self.control.token();
        let outcome = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(self.control.ended().unwrap_or(EndReason::Cancelled).to_string()),
            () = abandoned.cancelled() => Err(EndReason::Cancelled.to_string()),
            result = self.listen(&core, &base, &id, &input, &result, &mut inbox) => result,
        };
        let stopping = cancel.is_cancelled() || abandoned.is_cancelled();
        let (doc, failure) = match outcome {
            Ok(doc) => (doc, None),
            Err(error) => {
                match timeout(CANCEL_GRACE, self.stop(&core, &input, &result, &inbox)).await {
                    Ok(Ok(doc)) => (doc, (!stopping).then_some(error)),
                    _ => {
                        if retry_rpc(|| core.state(&id)).await.as_deref() != Ok("finished") {
                            core.kill(&id).await.map_err(|e| {
                                format!("{error}; stopping owned terminal {id}: {e}")
                            })?;
                        }
                        return Err(error);
                    }
                }
            }
        };
        doc.book_usage(&self.call, &self.ledger)?;
        let doc = core.read_result(&base, doc).await?;
        if doc.value["end"] == "cancelled" {
            self.control.end(EndReason::Stopped(Cutter::User));
        }
        if self.control.ended().is_some()
            && let Some(text) = doc.value["llm_output"].as_str()
        {
            let _ = self.stopped.send(text.to_owned());
        }
        failure.map_or(Ok(doc), Err)
    }

    async fn stop(
        &self,
        core: &Core,
        input: &str,
        result: &str,
        inbox: &Inbox,
    ) -> Result<Document, String> {
        // A cancelled publish may have committed even though its reply wasn't read.
        let current = retry_rpc(|| core.get(input)).await?;
        let mut events = current.value["events"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let seq = events
            .last()
            .and_then(|e| e["seq"].as_u64())
            .unwrap_or(inbox.committed);
        events.push(json!({"seq":seq + 1,"kind":"stop","text":""}));
        let value = json!({"ack":inbox.ack,"events":events,"background":inbox.background});
        write_document(core, input, current.version, &value).await?;
        let doc = retry_rpc(|| core.wait(result, 0, CANCEL_GRACE)).await?;
        if doc.value["call_id"] != self.call {
            return Err("invalid final result".into());
        }
        Ok(doc)
    }

    async fn listen(
        &self,
        core: &Core,
        base: &str,
        id: &str,
        input: &str,
        result: &str,
        inbox: &mut Inbox,
    ) -> Result<Document, String> {
        inbox.publish(core, input).await?;
        let output = format!("{base}-o");
        let final_result = async {
            loop {
                match retry_rpc(|| core.wait_worker(result, id, LIVENESS_INTERVAL)).await {
                    Err(err) if err == WAIT_TIMEOUT => continue,
                    result => return result,
                }
            }
        };
        tokio::pin!(final_result);
        let mut version = 0;
        loop {
            tokio::select! {
                doc = &mut final_result => {
                    let doc = doc?;
                    if doc.value["call_id"] != self.call { return Err("invalid worker result identity".into()); }
                    if inbox.accept(retry_rpc(|| core.get(&output)).await?, self)? { inbox.publish(core, input).await?; }
                    return Ok(doc);
                }
                () = async {
                    match &self.background {
                        BackgroundFor::Call(call) => { call.moved().await; },
                        _ => pending().await,
                    }
                }, if !inbox.background => {
                    inbox.background = self.background.chat() == Some(self.session);
                    if !inbox.background { return Err("worker moved to a different session".into()); }
                    inbox.publish(core, input).await?;
                }
                doc = retry_rpc(|| core.wait(&output, version, LIVENESS_INTERVAL)) => {
                    match doc {
                        Ok(doc) => {
                            version = doc.version;
                            if inbox.accept(doc, self)? { inbox.publish(core, input).await?; }
                        }
                        Err(err) if err == WAIT_TIMEOUT => (),
                        Err(err) => return Err(err),
                    }
                }
                (message, delivery) = self.control.next_delivery(), if inbox.events.is_empty() => {
                    inbox.deliver(core, input, message, delivery, &self.events).await?;
                }
            }
        }
    }
}

fn document(lua: &Lua, doc: Document) -> LuaResult<Table> {
    let table = lua.create_table()?;
    table.set("value", json_to_lua_exact(lua, &doc.value)?)?;
    table.set("version", doc.version)?;
    Ok(table)
}

pub(super) fn worker_backgrounded(lua: &Lua) -> LuaResult<Function> {
    lua.create_async_function(|_, ctx: UserDataRef<LuaCtx>| async move {
        let agent = ctx
            .agent()
            .ok_or_else(|| LuaError::runtime("missing worker context"))?;
        let session = agent
            .session_id
            .as_ref()
            .ok_or_else(|| LuaError::runtime("missing worker session"))?;
        let call = agent
            .tool_use_id
            .as_deref()
            .ok_or_else(|| LuaError::runtime("missing worker call"))?;
        let inbox = format!("{}-i", key(&session.id().to_string(), call));
        drop(ctx);
        let core = Core::discover();
        let doc = retry_rpc(|| core.get(&inbox))
            .await
            .map_err(LuaError::runtime)?;
        Ok(doc.value["background"].as_bool().unwrap_or(false))
    })
}

pub(super) fn create_table(lua: &Lua, perms: &PluginPermissions) -> LuaResult<Table> {
    let api = lua.create_table()?;
    api.set(
        "key",
        lua.create_function(|_, (session, call): (String, String)| Ok(key(&session, &call)))?,
    )?;
    api.set(
        "get",
        perms.guard_async(&[Permission::Run], lua, |lua, name: String| async move {
            let doc = try_pair!(Core::discover().get(&name).await);
            Ok(pair(document(&lua, doc)))
        })?,
    )?;
    api.set(
        "set",
        perms.guard_async(
            &[Permission::Run],
            lua,
            |lua, (name, version, value): (String, u64, Value)| async move {
                let value = try_pair!(lua_to_json(&lua, &value));
                Ok(pair(Core::discover().set(&name, version, &value).await))
            },
        )?,
    )?;
    api.set(
        "wait",
        perms.guard_async(
            &[Permission::Run],
            lua,
            |lua, (name, version, ms): (String, u64, Option<u64>)| async move {
                let duration = Duration::from_millis(ms.unwrap_or(DEFAULT_WAIT_MS));
                let doc = try_pair!(Core::discover().wait(&name, version, duration).await);
                Ok(pair(document(&lua, doc)))
            },
        )?,
    )?;
    api.set(
        "publish_request",
        perms.guard_async(
            &[Permission::Run],
            lua,
            |lua, (base, value): (String, Value)| async move {
                let value = try_pair!(lua_to_json(&lua, &value));
                Ok(pair(Core::discover().publish_request(&base, value).await))
            },
        )?,
    )?;
    api.set(
        "run",
        perms.guard_async(
            &[Permission::Run, Permission::Env, Permission::Agent, Permission::SessionWrite],
            lua,
            |lua, (sess, base, cwd, prompt): (UserDataRef<LuaSession>, String, String, String)| async move {
                let worker = try_pair!(sess.worker(&base, prompt));
                drop(sess);
                let (_lifetime, abandoned) = CancelToken::new();
                let doc = try_pair!(try_pair!(tokio::spawn(worker.run(base, cwd, abandoned)).await));
                Ok(pair(document(&lua, doc)))
            },
        )?,
    )?;
    api.set(
        "launch",
        perms.guard_async(
            &[Permission::Run, Permission::Env],
            lua,
            |_, opts: Table| async move {
                reject_unknown_fields(
                    &opts,
                    &["args", "cwd", "name", "env", "labels"],
                    "herdr.launch",
                )?;
                let config = LaunchConfig {
                    args: opts.opt("args")?.unwrap_or_default(),
                    cwd: opts.opt::<String>("cwd")?.map(Into::into),
                    name: opts.opt("name")?,
                    env: opts.opt("env")?.unwrap_or_default(),
                    labels: opts.opt("labels")?.unwrap_or_default(),
                };
                Ok(pair(Core::discover().launch(config).await))
            },
        )?,
    )?;
    api.set(
        "state",
        perms.guard_async(&[Permission::Run], lua, |_, id: String| async move {
            Ok(pair(Core::discover().state(&id).await))
        })?,
    )?;
    api.set(
        "kill",
        perms.guard_async(&[Permission::Run], lua, |_, id: String| async move {
            Ok(pair(Core::discover().kill(&id).await.map(|()| true)))
        })?,
    )?;
    Ok(api)
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::io::{self, IsTerminal};

    use maki_agent::tools::BackgroundFor;
    use maki_agent::{EndReason, EventSender, SessionControl, SessionMailbox};
    use maki_storage::id::MakiId;
    use mlua::Lua;
    use serde_json::{Value, json};
    use std::sync::Arc;
    use test_case::test_case;
    use tokio::sync::mpsc::unbounded_channel;

    use super::{Inbox, Worker, create_table};
    use crate::herdr::{Core, Document, key};
    use crate::plugin_permissions::PluginPermissions;

    const TEST_SESSION: &str = "maki-rpc-test";
    const FIXTURE_DOC: &str = "MAKI_TEST_HERDR_READY_DOC";

    #[test]
    fn worker_reports_wake_the_origin_once_and_stay_quiet_after_stop() {
        const CALL: &str = "call-1";
        const NAME: &str = "Atlas";
        const FINDING: &str = "found it";
        let session = MakiId::generate();
        let mailbox = SessionMailbox::register(session);
        let control = Arc::new(SessionControl::default());
        let worker = Worker {
            session,
            call: CALL.into(),
            name: NAME.into(),
            receipt: None,
            background: BackgroundFor::Chat(session),
            events: EventSender::new(unbounded_channel().0, 1),
            stopped: control.worker_stop_channel(),
            control,
            ledger: Arc::default(),
        };
        let mut inbox = Inbox::default();
        let out = |origin, seq| Document {
            version: seq,
            value: json!({"ready":true,"session_id":origin,"call_id":CALL,"ack":0,
                "events":[{"seq":seq,"kind":"report","text":FINDING}]}),
        };
        assert!(inbox.accept(out(MakiId::generate(), 1), &worker).is_err());
        assert!(inbox.accept(out(session, 1), &worker).unwrap());
        assert!(!inbox.accept(out(session, 1), &worker).unwrap());
        assert!(mailbox.claim_wake());
        let reports = mailbox.drain();
        assert_eq!(reports.len(), 1);
        assert_eq!(
            reports[0].first_text_content(),
            Some("[Report from Atlas]\nfound it")
        );
        worker.control.end(EndReason::Cancelled);
        assert!(inbox.accept(out(session, 2), &worker).unwrap());
        assert!(!mailbox.claim_wake());
    }

    #[test]
    fn recovery_key_is_stable_and_separates_fields() {
        assert_eq!(key("session", "call"), "291c057a2667cf031b2e076932");
        assert_ne!(key("a", "bc"), key("ab", "c"));
    }

    #[test_case("get", vec![], "run" ; "rpc_requires_run")]
    #[test_case("launch", vec!["run"], "env" ; "launch_requires_env")]
    #[tokio::test]
    async fn checks_manifest_before_opening_core(method: &str, grants: Vec<&str>, missing: &str) {
        let lua = Lua::new();
        let api = create_table(&lua, &PluginPermissions::from_approved(grants)).unwrap();
        lua.globals().set("api", api).unwrap();
        let err = lua
            .load(format!("return api.{method}({{}})"))
            .exec_async()
            .await
            .unwrap_err();
        assert!(err.to_string().contains(missing), "{err}");
    }

    #[tokio::test]
    #[ignore = "interactive child for isolated_core_lua_lifecycle"]
    async fn isolated_pty_child() {
        #[cfg(unix)]
        crate::herdr::apply_launch_env().await.unwrap();
        let Ok(doc) = env::var(FIXTURE_DOC) else {
            return;
        };
        assert_eq!(env::var("HC_SESSION").unwrap(), TEST_SESSION);
        assert!(io::stdin().is_terminal() && io::stdout().is_terminal());
        Core::discover()
            .set(&doc, 0, &Value::Bool(true))
            .await
            .unwrap();
        let mut input = String::new();
        io::stdin().read_line(&mut input).unwrap();
    }

    #[tokio::test]
    #[ignore = "requires hc and an isolated HC_SESSION=maki-rpc-test"]
    async fn isolated_core_lua_lifecycle() {
        assert_eq!(env::var("HC_SESSION").unwrap(), TEST_SESSION);
        let lua = Lua::new();
        let api = create_table(&lua, &PluginPermissions::trusted()).unwrap();
        let globals = lua.globals();
        globals.set("core", api).unwrap();
        globals
            .set(
                "doc_name",
                key(TEST_SESSION, &fastrand::u64(..).to_string()),
            )
            .unwrap();
        globals.set("null", mlua::Value::NULL).unwrap();
        globals.set("fixture_doc", FIXTURE_DOC).unwrap();
        lua.load(
            r#"
            local original = assert(core.get(doc_name))
            assert(original.version == 0 and original.value == null)
            local value = { prompt = "line one\nline two", history = {false, null, true} }
            local version = assert(core.set(doc_name, original.version, value))
            local stale, conflict = core.set(doc_name, original.version, {})
            assert(stale == nil and conflict == "conflict")
            local updated = assert(core.wait(doc_name, original.version))
            assert(updated.version == version and updated.value.prompt == value.prompt)
            assert(updated.value.history[2] == null)
            local unchanged, timeout = core.wait(doc_name, version, 100)
            assert(unchanged == nil and timeout == "timeout")
            assert(core.set(doc_name, version, null) > version)
            assert(assert(core.get(doc_name)).value == null)
            local ready = doc_name .. "-pty"
            local config = {name = doc_name, env = {[fixture_doc] = ready}, args = {
                "--ignored", "--exact", "api::herdr::tests::isolated_pty_child", "--nocapture"
            }}
            local id = assert(core.launch(config))
            local ok, err = pcall(function()
                assert(core.state(id) == "live")
                local doc = assert(core.wait(ready, 0, 5000))
                assert(doc.value == true)
                local other, taken = core.launch(config)
                assert(other == nil and taken == "name_taken")
            end)
            assert(core.kill(id))
            assert(ok, err)
            assert(core.state(id) == "finished")
        "#,
        )
        .exec_async()
        .await
        .unwrap();
    }
}
