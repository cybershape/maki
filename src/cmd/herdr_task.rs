mod mail;

use std::borrow::Cow;
use std::env;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use color_eyre::Result;
use color_eyre::eyre::{Context, OptionExt, bail, eyre};
use maki_agent::permissions::PermissionManager;
use maki_agent::tools::{BackgroundFor, FileAccess, ToolInvocation, ToolLive, ToolRegistry};
use maki_agent::{
    AgentEvent, AgentMode, AgentSeed, CancelToken, Cutter, EndReason, EventSender, McpSession,
    ModelSlot, RunLedger, SessionControl, SessionMailbox, TaskEnd, ToolFilter, ToolOutputLines,
    agent, mcp,
};
use maki_config::ProjectConfig;
use maki_config::project::ProjectGrant;
use maki_lua::herdr::{self, Core};
use maki_lua::{HERDR_CHILD_PLUGIN, PluginHost};
use maki_providers::models_cache::cached_model_specs;
use maki_providers::{Model, RequestOptions, ThinkingConfig, Timeouts, provider};
use maki_storage::{StateDir, println};
use maki_storage::id::{MakiId, SessionRef};
use maki_storage::sessions::{SESSIONS_DIR, StoredThinking};
use maki_storage::usage::UsageLog;
use maki_ui::chat::Chat;
use maki_ui::{TaskStatusReporter, TaskTerminalEvent};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio::sync::mpsc::unbounded_channel;
use tracing::warn;

const OFF_LABEL: &str = "off";

fn task_title(
    name: &str,
    description: &str,
    model_spec: &str,
    thinking: ThinkingConfig,
    model: &Model,
) -> String {
    let level = thinking
        .clamped(model)
        .shown(model)
        .status_label()
        .unwrap_or(Cow::Borrowed(OFF_LABEL));
    format!("{name} · {description} · {model_spec} [{level}]")
}

#[derive(Deserialize)]
struct Request {
    session_id: SessionRef,
    call_id: String,
    cwd: PathBuf,
    model_spec: String,
    prompt: String,
    input: TaskInput,
    delegation: Delegation,
}

#[derive(Deserialize)]
struct TaskInput {
    name: String,
    description: String,
}

#[derive(Deserialize)]
struct Delegation {
    file_history: PathBuf,
    stale_read_check: bool,
    #[serde(default)]
    record_usage: bool,
    max_turns: Option<u32>,
    mode: Mode,
    plan_path: Option<PathBuf>,
    parent_mode: Option<PathBuf>,
    tools: Vec<String>,
    mcp: bool,
    thinking: String,
    fast: bool,
    can_ask: bool,
    parent_permissions: PathBuf,
    project_grant: Option<ProjectGrant>,
    no_plugins: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Mode {
    Plan,
    Build,
}

impl Delegation {
    fn mode(&self) -> Result<AgentMode> {
        match (&self.mode, &self.plan_path) {
            (Mode::Plan, Some(path)) => Ok(AgentMode::Plan(path.clone())),
            (Mode::Build, None) => Ok(AgentMode::Build),
            _ => bail!("invalid delegated plan path"),
        }
    }
}

fn invocation(host: &PluginHost, spec: &Value) -> Result<Box<dyn ToolInvocation>> {
    let registry = ToolRegistry::global();
    host.load_herdr_child()?;
    let child = registry
        .get(HERDR_CHILD_PLUGIN)
        .filter(|entry| entry.source.plugin.as_ref() == HERDR_CHILD_PLUGIN)
        .ok_or_eyre("child runner was not registered")?;
    registry.clear_plugin(HERDR_CHILD_PLUGIN);
    child
        .tool
        .parse(&json!({"spec": spec}))
        .map_err(|e| eyre!("invalid task request: {e}"))
}

async fn execute(
    core: &Core,
    base: &str,
    value: Value,
    request: Request,
    ledger: Arc<RunLedger>,
    status: &mut TaskStatusReporter,
) -> Result<(TaskEnd, String)> {
    let Request {
        session_id: id,
        call_id,
        cwd: delegated_cwd,
        model_spec,
        prompt,
        input,
        delegation,
    } = request;
    let mode = delegation.mode()?;
    let opts = RequestOptions {
        thinking: StoredThinking::parse_setting(&delegation.thinking)?.into(),
        fast: delegation.fast,
    };
    let cwd = env::current_dir()?;
    if !delegated_cwd.is_absolute() || cwd.canonicalize()? != delegated_cwd.canonicalize()? {
        bail!("working directory differs from the delegated project");
    }
    let project = ProjectConfig::delegated(&cwd, delegation.project_grant);
    let (host, config) =
        super::cli_stack_for_project(delegation.no_plugins, false, &project, Vec::new()).await?;
    let permissions = Arc::new(
        PermissionManager::new(
            config.permissions,
            cwd.clone(),
            project.clone(),
            host.plugin_rules(),
        )
        .with_parent_permissions(delegation.parent_permissions),
    );
    let policy = Arc::new(config.provider.model_policy.clone());
    let _ = cached_model_specs(&policy);
    let timeouts = Timeouts::from(&config.provider);
    let mut model = Model::from_spec_with_policy(&model_spec, &policy).await?;
    let provider = provider::from_model_async(&mut model, timeouts).await?;
    let opts = opts.clamped(&model);
    let file_access = FileAccess::delegated(delegation.file_history.clone());
    let mut agent_config = config.agent;
    agent_config.stale_read_check = delegation.stale_read_check;
    agent_config.max_turns = delegation.max_turns;
    let allowed = ToolFilter::Only(delegation.tools.clone());
    agent_config.disabled_tools.extend(
        ToolRegistry::global()
            .names()
            .iter()
            .filter(|name| !allowed.matches(name))
            .map(ToString::to_string),
    );
    let background_for = match delegation.parent_mode.clone() {
        Some(parent_mode) => BackgroundFor::Remote {
            chat: id.id(),
            parent_mode,
        },
        None => BackgroundFor::Chat(id.id()),
    };
    let can_ask = delegation.can_ask;
    let has_mcp = delegation.mcp;
    let mcp = if has_mcp {
        mcp::start_connected(&cwd, project).await.0
    } else {
        None
    };
    let mut chat = Chat::new(
        id.id(),
        Some(&call_id),
        task_title(
            &input.name,
            &input.description,
            &model_spec,
            opts.thinking,
            &model,
        ),
        config.ui.clone(),
        host.event_handle(),
    );
    let mailbox = SessionMailbox::register(id.id());
    let context_window = model.context_window;
    let session_id = id.to_string();
    let seed = mailbox.publish_seed(AgentSeed::new(
        id,
        Arc::new(
            Arc::new(ModelSlot {
                provider: Arc::from(provider),
                model,
            })
            .into(),
        ),
        agent_config,
        ToolOutputLines::default(),
        permissions,
        mcp.clone().map(|handle| McpSession::new(handle, &[])),
        timeouts,
        policy,
    ));
    seed.set_chat_settings(opts, &mode);
    let instructions = agent::load_instructions(&cwd.to_string_lossy(), &seed.config.instructions);
    seed.instruction_files.store(instructions.files);
    let (trigger, token) = CancelToken::new();
    let (events, mut rx) = unbounded_channel();
    let (live, mut updates) = unbounded_channel();
    let mut ctx = seed.tool_context(token);
    ctx.ledger = ledger;
    ctx.file_access = file_access;
    ctx.background_for = background_for;
    ctx.live_sink = Some(live);
    ctx.mode = mode;
    ctx.tool_filter = Arc::new(allowed);
    ctx.tool_use_id = Some(call_id.clone());
    ctx.event_tx = EventSender::new(events, 1);
    chat.set_restore_channel(Some(ctx.event_tx.clone()));
    ctx.prompt_slots = Arc::new(
        host.event_handle()
            .collect_prompt_slots(Some(&session_id))
            .await,
    );
    // The child session creates its own answer channel when the host can ask.
    ctx.user_response_rx = can_ask.then(|| Arc::new(Mutex::new(unbounded_channel().1)));
    let (screen, ui_events) = unbounded_channel();
    let ui = maki_ui::interact_with_task(
        chat,
        &prompt,
        ui_events,
        config.storage.max_log_bytes,
        &config.ui,
        status,
        context_window,
    );
    let inbox_key = format!("{base}-i");
    let snapshot = core.get(&inbox_key).await.map_err(|e| eyre!(e))?;
    let invocation = invocation(&host, &value)?;
    let run = invocation.execute(&ctx);
    let mut mail = mail::Mail::new(base, session_id, call_id.clone());
    mail.receive(snapshot)?;
    mailbox.track(&call_id);
    let prefix = format!("[Report from {}]\n", input.name);
    let mut control: Option<Arc<SessionControl>> = None;
    let mut local_stop = false;
    let mut partial = String::new();
    let incoming = mail::next(core, &inbox_key, mail.input_version);
    tokio::pin!(ui, run, incoming);
    let result = loop {
        tokio::select! {
            biased;
            Some(update) = updates.recv() => {
                if let ToolLive::Task(id, session) = update && id == call_id {
                    if mail.deliver(&session, opts, &ctx.mode)? { mail.publish(core).await?; }
                    let _ = screen.send(TaskTerminalEvent::Ready(Arc::clone(&session), opts, ctx.mode.clone()));
                    control = Some(session);
                }
            },
            Some(event) = rx.recv() => {
                if let AgentEvent::TextDelta { text } = &event.event { partial.push_str(text); }
                let _ = screen.send(TaskTerminalEvent::Agent(Box::new(event)));
            },
            status = &mut ui, if !local_stop => {
                status?;
                local_stop = true;
                if let Some(control) = &control { control.end(EndReason::Stopped(Cutter::User)); } else { trigger.handle().fire(); }
            },
            doc = &mut incoming => {
                let pruned = mail.receive(doc?)?;
                if let Some(control) = &control && (mail.deliver(control, opts, &ctx.mode)? || pruned) {
                    mail.publish(core).await?;
                }
                incoming.set(mail::next(core, &inbox_key, mail.input_version));
            },
            Some(reports) = mailbox.next_wake() => {
                if mail.reports(reports, &prefix) { mail.publish(core).await?; }
            },
            out = &mut run => {
                if mail.reports(mailbox.drain(), &prefix) { mail.publish(core).await?; }
                if local_stop || mail.stopped {
                    let output = if partial.is_empty() { "Stopped by user".into() } else { format!("Stopped by user. Partial output:\n{partial}") };
                    break Ok((TaskEnd::Cancelled, output));
                }
                break out.output.map(|output| (TaskEnd::Finished, output.as_text())).map_err(|e| eyre!(e));
            },
        }
    };
    if let Some(mcp) = mcp {
        mcp.shutdown().await;
    }
    result
}

fn worker_ledger(storage: &StateDir, session: MakiId, cwd: &Path) -> Arc<RunLedger> {
    let cwd = Arc::new(cwd.to_string_lossy().into_owned());
    let log = UsageLog::new(
        storage.path().join(SESSIONS_DIR),
        session,
        Arc::new(cwd.into()),
    );
    Arc::new(RunLedger::default().with_usage(Some(Arc::new(log))))
}

pub(super) async fn run(base: &str) -> Result<()> {
    let core = Core::discover();
    let request = core.get(&format!("{base}-q")).await.map_err(|e| eyre!(e))?;
    let mut value = request.value;
    let session_id = value["session_id"]
        .as_str()
        .ok_or_eyre("missing session_id")?;
    let call_id = value["call_id"].as_str().ok_or_eyre("missing call_id")?;
    if herdr::key(session_id, call_id) != base {
        bail!("task key does not match request");
    }
    let call_id = call_id.to_owned();
    if value.get("claimed").is_some() {
        bail!("task already claimed");
    }
    value["claimed"] = Value::Bool(true);
    core.set(&format!("{base}-q"), request.version, &value)
        .await
        .map_err(|e| eyre!(e))?;
    let mut ledger = Arc::<RunLedger>::default();
    let mut status = None;
    let result: Result<(TaskEnd, String)> = async {
        let spec = core.read_request(base, value).await.map_err(|e| eyre!(e))?;
        let request: Request =
            serde_json::from_value(spec.clone()).context("invalid delegated task")?;
        if request.delegation.record_usage {
            match StateDir::resolve() {
                Ok(storage) => {
                    ledger = worker_ledger(&storage, request.session_id.id(), &request.cwd)
                }
                Err(error) => warn!(%error, "worker usage log unavailable"),
            }
        }
        let reporter = status.insert(TaskStatusReporter::new(
            &request.input.name,
            &request.input.description,
        ));
        execute(&core, base, spec, request, Arc::clone(&ledger), reporter).await
    }
    .await;
    let (end, output) = result.unwrap_or_else(|error| (TaskEnd::Failed, format!("{error:#}")));
    let published = core
        .publish_result(base, &call_id, end, &output, ledger.totals())
        .await;
    if let Some(status) = status {
        status.finish(if published.is_ok() {
            end
        } else {
            TaskEnd::Failed
        });
    }
    published.map_err(|e| eyre!(e))?;
    println!(
        "{}",
        output.replace(|c: char| c.is_control() && c != '\n' && c != '\t', "")
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{SESSIONS_DIR, task_title, worker_ledger};
    use maki_agent::RunLedger;
    use maki_lua::herdr::Document;
    use maki_providers::{Effort, Model, ThinkingConfig, ThinkingSupport, TokenUsage};
    use maki_storage::StateDir;
    use maki_storage::id::MakiId;
    use maki_storage::usage::{flush, usage_scan};
    use serde_json::json;
    use tempfile::TempDir;
    use test_case::test_case;

    #[tokio::test]
    async fn worker_receipt_updates_parent_without_recording_rounds_twice() {
        const CALL: &str = "call_worker";
        const MODEL: &str = "test/worker";
        let dir = TempDir::new().unwrap();
        let storage = StateDir::from_path(dir.path().to_owned());
        let id = MakiId::generate();
        let parent = worker_ledger(&storage, id, dir.path());
        let worker = worker_ledger(&storage, id, dir.path());
        let usage = TokenUsage {
            input: 13,
            output: 5,
            cache_read: 31,
            cache_creation: 7,
        };
        worker.add(usage);
        worker.record(MODEL, usage, Some(CALL));
        let doc = Document {
            version: 1,
            value: json!({"call_id": CALL, "totals": worker.totals()}),
        };
        doc.book_usage(CALL, &RunLedger::child(&parent)).unwrap();
        assert_eq!(parent.totals().usage, usage);
        flush().await;
        let logs = usage_scan(&storage.path().join(SESSIONS_DIR)).unwrap();
        let rows = &logs[&id];
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].task_id.as_deref(), Some(CALL));
        assert_eq!(rows[0].model, MODEL);
        assert_eq!(rows[0].usage, usage.into());
    }

    #[test_case(ThinkingConfig::Effort(Effort::High), ThinkingSupport::Yes, None => "Lynx · find bugs · responses/default [high]" ; "effort_shown")]
    #[test_case(ThinkingConfig::Adaptive, ThinkingSupport::Yes, None => "Lynx · find bugs · responses/default [adaptive]" ; "adaptive_shown")]
    #[test_case(ThinkingConfig::Budget(8192), ThinkingSupport::Yes, None => "Lynx · find bugs · responses/default [8192 tokens]" ; "budget_shown")]
    #[test_case(ThinkingConfig::Off, ThinkingSupport::Yes, None => "Lynx · find bugs · responses/default [off]" ; "off_shown")]
    #[test_case(ThinkingConfig::Effort(Effort::High), ThinkingSupport::No, None => "Lynx · find bugs · responses/default [off]" ; "unsupported_clamps_to_off")]
    #[test_case(ThinkingConfig::Effort(Effort::High), ThinkingSupport::Yes, Some(r#"{"low":{"reasoning_effort":"low"}}"#) => "Lynx · find bugs · responses/default [low]" ; "snaps_to_supported_level")]
    #[test_case(ThinkingConfig::Effort(Effort::High), ThinkingSupport::Yes, Some(r#"{"adaptive":{"enable_thinking":true}}"#) => "Lynx · find bugs · responses/default [adaptive]" ; "toggle_only_shows_adaptive")]
    fn task_title_includes_effective_thinking(
        thinking: ThinkingConfig,
        support: ThinkingSupport,
        fields_json: Option<&str>,
    ) -> String {
        let mut model = Model::from_spec("responses/default").unwrap();
        model.thinking_override = Some(support);
        model.thinking_fields = fields_json.map(|s| Box::new(serde_json::from_str(s).unwrap()));
        task_title("Lynx", "find bugs", "responses/default", thinking, &model)
    }
}
