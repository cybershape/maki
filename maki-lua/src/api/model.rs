//! `maki.model`. The event loop owns the model slot and the per-session
//! request options, so most calls round-trip to it; `info` resolves
//! locally and works without a UI.

use maki_lua_macro::{lua_fn, lua_table};
use maki_providers::provider::adjust_model;
use maki_providers::{Model, Timeouts};
use mlua::{Error as LuaError, Lua, LuaSerdeExt, Result as LuaResult, Table, Value};
use tokio::sync::mpsc::UnboundedSender;

use crate::api::util::command::{ModelRequest, UiAction, ui_json_roundtrip};
use crate::api::util::convert::TableExt;
use crate::api::util::pair::{Pair, err_pair};
use crate::plugin_permissions::PluginPermissions;

const SET_ARG_ERR: &str = "expected a model spec string or an options table";
const COMPACTION_SPEC: &str = "compaction";
const UNKNOWN_PICK_ERR: &str = "unknown model pick (expected: compaction)";
const CONTEXT_WINDOW_ARG_ERR: &str =
    "context_window_override must be a whole token count, 0 or false";

async fn roundtrip(
    lua: Lua,
    tx: Option<UnboundedSender<UiAction>>,
    req: ModelRequest,
) -> LuaResult<Pair<Value>> {
    ui_json_roundtrip(&lua, tx.as_ref(), |reply_tx| UiAction::Model {
        req,
        reply_tx,
    })
    .await
}

fn model_info_table(lua: &Lua, model: &Model) -> LuaResult<Table> {
    let tbl = lua.create_table()?;
    tbl.set("spec", model.spec())?;
    tbl.set("id", model.id.clone())?;
    tbl.set("provider", model.provider.to_string())?;
    tbl.set("provider_display", model.provider_display_name())?;
    tbl.set("family", lua.to_value(&model.family)?)?;
    tbl.set("context_window", model.context_window)?;
    if let Some(max) = model.max_output_tokens {
        tbl.set("max_output_tokens", max)?;
    }
    let (thinking, thinking_source) = model.thinking_with_source();
    let (vision, vision_source) = model.vision_with_source();
    tbl.set("supports_thinking", thinking)?;
    tbl.set("supports_vision", vision)?;
    let sources = lua.create_table()?;
    sources.set("context_window", model.sources.context_window.as_str())?;
    sources.set(
        "max_output_tokens",
        model.sources.max_output_tokens.as_str(),
    )?;
    sources.set("pricing", model.sources.pricing.as_str())?;
    sources.set("thinking", thinking_source.as_str())?;
    sources.set("vision", vision_source.as_str())?;
    tbl.set("sources", sources)?;
    // `None` writes nil, which is the third state: a plugin reads false as
    // "metered" and nil as "we never learned a price".
    tbl.set("free", model.free())?;
    // Top level, not under `pricing`: the subsidy is a property of the route
    // to the provider, and `pricing` is absent on exactly the subsidised
    // models whose rates never resolved, which is the case it exists for.
    tbl.set("subsidised_by", model.subsidy_source())?;
    if !model.pricing.is_zero() {
        let pricing = lua.create_table()?;
        pricing.set("input", model.pricing.input)?;
        pricing.set("output", model.pricing.output)?;
        pricing.set("cache_write", model.pricing.cache_write)?;
        pricing.set("cache_read", model.pricing.cache_read)?;
        if let Some(fast) = &model.pricing.fast {
            let f = lua.create_table()?;
            f.set("input", fast.input)?;
            f.set("output", fast.output)?;
            pricing.set("fast", f)?;
        }
        tbl.set("pricing", pricing)?;
    }
    Ok(tbl)
}

/// Resolve a model spec to everything maki knows about it: identity,
/// limits, capabilities, and the price table the session would be billed by --
/// including rates resolved from provider config or the bundled catalog
/// (e.g. subsidised custom providers), which the provider's own /v1/models
/// endpoint may never report. The provider's own adjustments apply, as they do
/// for a session. Purely local -- no UI round-trip, no network -- so it also
/// works from slash commands and headless embeddings.
///
/// @param spec string `"provider/id"`, as listed by `available()`.
/// @return (table|nil, string|nil) `{spec, id, provider, provider_display,
///   family, subsidised_by?, context_window, max_output_tokens?, free?,
///   supports_thinking, supports_vision, pricing?, sources}`, or nil and an
///   error.
///
///   `family` is `"generic"`, `"claude"`, `"gpt"`, `"gemini"`, `"glm"` or
///   `"synthetic"`.
///
///   `sources` names what decided each fact, as
///   `{context_window, max_output_tokens, pricing, thinking, vision}`. Each is
///   `"config"` (`providers.toml`), `"discovery"` (the provider's live model
///   list), `"table"` (a curated or plugin model row), `"like"` (the row a
///   `like` names), `"catalog"` (models.dev) or `"default"` (nothing described
///   the model, so a provider or family default applies).
///
///   `free` has three states: `true` when the model is known to cost nothing,
///   `false` when it is metered, and nil when no source ever quoted a rate.
///   Check `~= nil` before trusting it.
///
///   `subsidised_by` names the subscription prepaying this provider (billed
///   cost is $0, the rates are the list-price reference). It sits at the top
///   level because it holds whether or not rates resolved.
///
///   `pricing` is present only when rates are known:
///   `{input, output, cache_write, cache_read}` in USD per million tokens,
///   plus optional `fast = {input, output}`.
/// @example
/// local m, err = maki.model.info("anthropic/claude-opus-4-6")
/// if m and m.subsidised_by then print(m.subsidised_by, m.pricing.input) end
#[lua_fn]
fn info(lua: &Lua, spec: String) -> LuaResult<Pair<Table>> {
    match Model::from_spec(&spec) {
        Ok(mut model) => {
            // A provider that cannot be built here leaves the model as resolved.
            let _ = adjust_model(&mut model, Timeouts::default());
            Ok((Some(model_info_table(lua, &model)?), None))
        }
        Err(e) => Ok(err_pair(e)),
    }
}

/// The user's pick for a named model slot. The only slot is `"compaction"`:
/// the cheap model that rewrites history, assigned with `$` in the `/model`
/// picker.
///
/// Resolving a models.dev model can wait for that catalog to download, so
/// like `get`, this cannot run in a callback that must not yield.
///
/// @param name string `"compaction"`.
/// @return (table|nil, string|nil) The model in the shape `info` returns.
///   nil and nil when nothing is assigned, nil and an error when the name is
///   unknown or the spec no longer resolves.
/// @example
/// local m = maki.model.pick("compaction")
/// if m then print(m.spec) end
#[lua_fn]
async fn pick(lua: Lua, name: String) -> LuaResult<Pair<Table>> {
    if name != COMPACTION_SPEC {
        return Ok(err_pair(UNKNOWN_PICK_ERR));
    }
    let Some(spec) = maki_providers::model_registry::compaction() else {
        return Ok((None, None));
    };
    let model = match Model::from_spec_or_warm_catalog(&spec).await {
        Ok(model) => model,
        Err(e) => {
            return Ok(err_pair(format!(
                "the compaction pick points at {spec}: {e}"
            )));
        }
    };
    Ok((Some(model_info_table(&lua, &model)?), None))
}

/// Reads the focused session's model, thinking level, and fast mode.
/// `thinking` comes back in the spelling `set` accepts, so a table from here
/// can go straight back in.
///
/// `thinking_options` lists named thinking choices, cheapest first, as
/// `{name, tokens?, sends}` per row. Request paths that use named `thinking_fields`
/// expose those levels without token counts. Toggle-only fields expose
/// `adaptive` and, when allowed, `off`. Otherwise the generic budget ladder applies.
/// `tokens` is absent on `off` and `adaptive` too. `sends` is the row the
/// request goes out as: the row's own name, or the level a model that does
/// not take this one snaps it to. The list is empty exactly when
/// `supports_thinking` is false.
///
/// `thinking` keeps the session's intent and delegation ceiling.
/// `thinking_shown` names the effective row to highlight, including snapped
/// effort levels and budgets sent as native levels or toggles. With declared
/// fields, a budget stays numeric only where the adapter forwards the count.
/// On the generic ladder, a model whose API has no adaptive mode leaves
/// `adaptive` out and shows its fixed level.
/// Declared effort fields keep `adaptive` separate because their fragments can
/// differ from the provider fallback.
///
/// `context_window` is the window the session runs with, under any cap.
/// `context_window_override` is the session's cap, nil when it has none.
///
/// @return (table|nil, string|nil) `{spec, id, provider, thinking,
///   thinking_shown, thinking_options, fast, supports_thinking,
///   supports_fast, context_window, context_window_override?}`, or nil and an
///   error.
/// @example
/// local m = maki.model.get()
/// if m.spec ~= "anthropic/claude-opus-4-6" then ... end
/// for _, option in ipairs(m.thinking_options) do
///   print(option.name, option.tokens, option.sends)
/// end
#[lua_fn]
async fn get(lua: Lua, #[ctx] tx: Option<UnboundedSender<UiAction>>) -> LuaResult<Pair<Value>> {
    roundtrip(lua, tx, ModelRequest::Get).await
}

/// Lists the model specs you can switch to: what the providers you are logged
/// into offer, minus what your model policy blocks. The list fills in the
/// background at startup, so right after launch it can still be empty.
///
/// @return (table|nil, string|nil) Array of `"provider/id"` specs, or nil and an error.
/// @example
/// local specs = maki.model.available()
#[lua_fn]
async fn available(
    lua: Lua,
    #[ctx] tx: Option<UnboundedSender<UiAction>>,
) -> LuaResult<Pair<Value>> {
    roundtrip(lua, tx, ModelRequest::Available).await
}

/// Switches the focused session's model, thinking level, fast mode, or context
/// window cap. Fields you leave out stay as they are, so this doubles as a
/// thinking-only switch. Answers with the new state, in the same shape `get`
/// returns.
///
/// @param opts string|table A model spec, or a table with any of:
///   `spec` (string) `"provider/id"`, as listed by `available()`;
///   `thinking` (string|number) `"off"`, `"adaptive"`, an effort level
///   (`"minimal"` to `"max"`), a token budget, or `""` to toggle it on and off;
///   `fast` (boolean) Anthropic fast mode;
///   `context_window_override` (integer|false) caps this session's context
///   window in tokens, or `false` (or `0`) to lift the cap. A cap only lowers
///   the window, so a session compacts earlier. It is not `context_window`, the
///   effective window `get` reports, so `get` fed back into `set` never pins
///   it. Compaction reads the window that is left.
/// @return (table|nil, string|nil) The new state, or nil and an error.
/// @example
/// maki.model.set("anthropic/claude-opus-4-6")
/// maki.model.set({ spec = "zai/glm-5", thinking = "high" })
/// maki.model.set({ context_window_override = 50000 })
/// maki.keymap.set({ "n", "i" }, "<M-t>", function() maki.model.set({ thinking = "" }) end)
#[lua_fn(guard = SessionSettings)]
async fn set(
    lua: Lua,
    #[ctx] tx: Option<UnboundedSender<UiAction>>,
    opts: Value,
) -> LuaResult<Pair<Value>> {
    let req = match opts {
        Value::String(spec) => ModelRequest::Set {
            spec: Some(spec.to_str()?.to_owned()),
            thinking: None,
            fast: None,
            context_window: None,
        },
        Value::Table(opts) => ModelRequest::Set {
            spec: opts.opt("spec")?,
            thinking: opts.opt("thinking")?,
            fast: opts.opt("fast")?,
            context_window: context_window_override(opts.opt("context_window_override")?)?,
        },
        other => {
            return Err(LuaError::runtime(format!(
                "{SET_ARG_ERR}, got {}",
                other.type_name()
            )));
        }
    };
    roundtrip(lua, tx, req).await
}

lua_table! {
    /// The model behind the focused session. Good for a keybind that flips
    /// between your two go-to models, or lifts thinking for one hard question.
    /// Without an interactive UI every function returns
    /// `nil, "no interactive UI attached"`.
    "maki.model" => pub(crate) fn create_model_table(
        tx: Option<UnboundedSender<UiAction>>,
        perms: &PluginPermissions,
    ),
    DOCS [get(tx), available(tx), set(perms, tx), pick(), info()]
}

/// `nil` leaves the cap alone, `false` or `0` lifts it. Anything else that
/// is not a whole token count throws, so a typo never lifts a cap silently.
fn context_window_override(value: Option<Value>) -> LuaResult<Option<Option<u32>>> {
    let tokens = match &value {
        None => return Ok(None),
        Some(Value::Boolean(false)) => return Ok(Some(None)),
        Some(Value::Integer(n)) => Some(*n as f64),
        Some(Value::Number(n)) => Some(*n),
        Some(_) => None,
    };
    match tokens {
        Some(0.0) => Ok(Some(None)),
        Some(n) if n.fract() == 0.0 && (1.0..=f64::from(u32::MAX)).contains(&n) => {
            Ok(Some(Some(n as u32)))
        }
        Some(n) => Err(LuaError::runtime(format!(
            "{CONTEXT_WINDOW_ARG_ERR}, got {n}"
        ))),
        None => Err(LuaError::runtime(format!(
            "{CONTEXT_WINDOW_ARG_ERR}, got {}",
            value.map_or("nil", |v| v.type_name())
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::util::command::{NO_UI_ERR, UI_DROPPED_ERR, UiReply};
    use crate::api::util::convert::lua_to_json;
    use maki_providers::model_registry;
    use serde_json::{Value as Json, json};
    use test_case::test_case;
    use tokio::sync::mpsc::UnboundedSender;
    use tokio::sync::mpsc::unbounded_channel;

    const SPEC: &str = "responses/claude-opus-4-6";
    const THINKING: &str = "high";
    const WINDOW: u32 = 200_000;
    const UI_FAILURE: &str = "Model is not allowed by policy: responses/claude-opus-4-6";

    /// Assignments live in a process-global registry, so a test that needs one
    /// writes it and hands back the spec used to clear it afterwards.
    fn assign_compaction(spec: &str) -> (Lua, String) {
        model_registry::set_compaction(spec.into());
        (lua_with_model(None), spec.into())
    }

    fn clear_compaction(spec: String) {
        model_registry::unset_compaction(&spec);
    }

    fn lua_with_model(tx: Option<UnboundedSender<UiAction>>) -> Lua {
        let lua = Lua::new();
        let t = create_model_table(&lua, tx, &PluginPermissions::trusted()).unwrap();
        lua.globals().set("model", t).unwrap();
        lua
    }

    /// The receiver is dropped up front, so the request cannot even leave.
    fn closed_ui() -> Lua {
        let (tx, rx) = unbounded_channel::<UiAction>();
        drop(rx);
        lua_with_model(Some(tx))
    }

    /// Answering `None` drops the reply channel, like a UI that took the
    /// request and then vanished.
    fn stub_ui(answer: fn(ModelRequest) -> Option<UiReply>) -> Lua {
        let (tx, mut rx) = unbounded_channel::<UiAction>();
        std::thread::spawn(move || {
            while let Some(UiAction::Model { req, reply_tx }) = rx.blocking_recv() {
                if let Some(reply) = answer(req) {
                    let _ = reply_tx.send(reply);
                }
            }
        });
        lua_with_model(Some(tx))
    }

    /// Echoes the request back, so a test can assert on what the UI would have
    /// acted on. Fields left out stay `nil` on the way back.
    fn echo(req: ModelRequest) -> Option<UiReply> {
        Some(Ok(match req {
            ModelRequest::Get => {
                json!({ "spec": SPEC, "thinking": THINKING, "fast": true, "context_window": WINDOW })
            }
            ModelRequest::Available => json!([SPEC]),
            ModelRequest::Set {
                spec,
                thinking,
                fast,
                context_window,
            } => json!({
                "spec": spec,
                "thinking": thinking,
                "fast": fast,
                "context_window_override": context_window.map(|cap| cap.map_or(json!(false), Json::from)),
            }),
        }))
    }

    /// The value comes back as JSON so assertions outlive the Lua state.
    async fn eval(lua: &Lua, script: &str) -> (Json, Option<String>) {
        let (val, err): (Value, Option<String>) = lua.load(script).eval_async().await.unwrap();
        (lua_to_json(lua, &val).unwrap(), err)
    }

    /// `set` forwards only the fields it was given, so whatever you leave out
    /// the UI leaves alone. `false` and `""` are values though, not omissions:
    /// `""` is the thinking toggle. The last case is the documented loop, `get`
    /// straight back into `set`, read-only extras and all.
    #[test_case("return model.get()", json!({ "spec": SPEC, "thinking": THINKING, "fast": true, "context_window": WINDOW }) ; "get")]
    #[test_case("return model.available()", json!([SPEC]) ; "available")]
    #[test_case("return model.set('responses/claude-opus-4-6')", json!({ "spec": SPEC }) ; "set_bare_spec_string")]
    #[test_case("return model.set({ thinking = 8192, fast = true })", json!({ "thinking": "8192", "fast": true }) ; "set_table_without_spec")]
    #[test_case("return model.set({ thinking = '', fast = false })", json!({ "thinking": "", "fast": false }) ; "set_empty_thinking_and_false_fast")]
    #[test_case("return model.set({ context_window_override = 50000 })", json!({ "context_window_override": 50000 }) ; "cap_context_window")]
    #[test_case("return model.set({ context_window_override = false })", json!({ "context_window_override": false }) ; "false_lifts_the_cap")]
    #[test_case("return model.set({ context_window_override = 0 })", json!({ "context_window_override": false }) ; "zero_lifts_the_cap")]
    #[test_case("local m = model.get() return model.set(m)", json!({ "spec": SPEC, "thinking": THINKING, "fast": true }) ; "set_fed_by_get")]
    #[tokio::test]
    async fn requests_cross_the_channel_and_answer_with_the_new_state(
        script: &str,
        expected: Json,
    ) {
        assert_eq!(eval(&stub_ui(echo), script).await, (expected, None));
    }

    /// Every way of not getting an answer lands in the error slot, instead of
    /// throwing or parking forever.
    #[test_case(lua_with_model(None), NO_UI_ERR ; "no_ui_attached")]
    #[test_case(closed_ui(), NO_UI_ERR ; "event_loop_closed")]
    #[test_case(stub_ui(|_| None), UI_DROPPED_ERR ; "reply_channel_dropped")]
    #[test_case(stub_ui(|_| Some(Err(UI_FAILURE.to_owned()))), UI_FAILURE ; "ui_refused")]
    #[tokio::test]
    async fn unanswered_request_returns_an_error_pair(lua: Lua, expected: &str) {
        assert_eq!(
            eval(&lua, "return model.get()").await,
            (Json::Null, Some(expected.to_owned()))
        );
    }

    #[tokio::test]
    async fn info_resolves_a_model_without_a_ui() {
        let lua = lua_with_model(None);
        let (val, err) = eval(&lua, "return model.info('responses/test-model')").await;
        assert_eq!(err, None);
        assert_eq!(val["spec"], json!("responses/test-model"));
        assert_eq!(val["provider"], json!("responses"));
        assert!(val["context_window"].as_u64().unwrap() > 0);
    }

    #[tokio::test]
    async fn info_names_what_decided_each_fact() {
        let lua = lua_with_model(None);
        let (val, err) = eval(&lua, "return model.info('responses/test-model')").await;
        assert_eq!(err, None);
        assert_eq!(val["family"], json!("gpt"));
        for fact in ["context_window", "max_output_tokens", "pricing", "vision"] {
            assert!(val["sources"][fact].is_string(), "{fact}");
        }
    }
    #[tokio::test]
    async fn info_free_unknown_price() {
        let lua = lua_with_model(None);
        let (val, err) = eval(&lua, "return model.info('responses/test-model')").await;
        assert_eq!(err, None);
        assert_eq!(val["free"], Json::Null);
    }

    /// `pick` answers the assigned model in the same shape `info` does, so a
    /// plugin can hand the spec straight to `set`.
    #[tokio::test]
    async fn pick_returns_the_assigned_compaction_model() {
        let (lua, spec) = assign_compaction(SPEC);
        let (val, err) = eval(&lua, "return model.pick('compaction')").await;
        clear_compaction(spec);
        assert_eq!(err, None);
        assert_eq!(val["spec"], json!(SPEC));
    }

    #[tokio::test]
    async fn pick_with_nothing_assigned_answers_nil() {
        let (val, err) = eval(&lua_with_model(None), "return model.pick('compaction')").await;
        assert_eq!((val, err), (Json::Null, None));
    }

    /// A name maki does not know reports through the error slot, the same way
    /// `set` reports a spec it cannot parse.
    #[tokio::test]
    async fn pick_with_an_unknown_name_returns_an_error_pair() {
        let (val, err) = eval(&lua_with_model(None), "return model.pick('turbo')").await;
        assert_eq!(val, Json::Null);
        assert_eq!(err.as_deref(), Some(UNKNOWN_PICK_ERR));
    }

    /// An assignment left over from a provider that is gone is an error, not a
    /// silent `nil`: the user did pick something, it just no longer resolves.
    /// The spec has no provider slug, so it fails before the catalog is
    /// fetched and the test stays off the network.
    #[tokio::test]
    async fn pick_with_a_stale_assignment_returns_an_error_pair() {
        let (lua, spec) = assign_compaction("removed-model");
        let (val, err) = eval(&lua, "return model.pick('compaction')").await;
        clear_compaction(spec);
        assert_eq!(val, Json::Null);
        assert!(err.is_some());
    }

    /// An unresolvable spec answers `(nil, err)` instead of throwing.
    #[tokio::test]
    async fn info_unknown_provider_returns_an_error_pair() {
        let lua = lua_with_model(None);
        let (val, err) = eval(&lua, "return model.info('no-such-provider/nope')").await;
        assert_eq!(val, Json::Null);
        assert!(err.is_some());
    }

    /// The subsidy sits at the top level so pickers can render "$0 (Max)"
    /// rows without re-deriving it.
    #[test]
    fn info_table_carries_the_subsidy_source() {
        let lua = Lua::new();
        let mut model = Model::from_spec("responses/test-model").unwrap();
        model.subsidised_by = Some(std::sync::Arc::from("Max"));
        let tbl = model_info_table(&lua, &model).unwrap();
        let json = lua_to_json(&lua, &Value::Table(tbl)).unwrap();
        assert_eq!(json["subsidised_by"], json!("Max"));
    }

    /// The case the feature exists for: a subsidised provider whose rates
    /// never resolved. Nesting the source under `pricing` hid it exactly
    /// here, because `pricing` is omitted at zero rates.
    #[test]
    fn info_table_reports_a_subsidy_with_no_price_table() {
        let lua = Lua::new();
        let mut model = Model::from_spec("responses/test-model").unwrap();
        model.subsidised_by = Some(std::sync::Arc::from("Max"));
        let tbl = model_info_table(&lua, &model).unwrap();
        let json = lua_to_json(&lua, &Value::Table(tbl)).unwrap();
        assert_eq!(json["pricing"], Json::Null);
        assert_eq!(json["subsidised_by"], json!("Max"));
    }

    /// A non-spec argument is a programmer error, so it throws instead of
    /// answering with a pair.
    #[test_case("return model.set(42)" ; "number")]
    #[test_case("return model.set()" ; "no_argument")]
    #[test_case("return model.set(nil)" ; "explicit_nil")]
    #[tokio::test]
    async fn set_throws_on_a_non_spec_argument(script: &str) {
        let lua = lua_with_model(None);
        let err = lua.load(script).eval_async::<Value>().await.unwrap_err();
        assert!(err.to_string().contains(SET_ARG_ERR));
    }

    #[test_case("model.set({ context_window_override = -1 })" ; "negative")]
    #[test_case("model.set({ context_window_override = 100000.5 })" ; "fractional")]
    #[test_case("model.set({ context_window_override = 2 ^ 40 })" ; "out_of_range")]
    #[test_case("model.set({ context_window_override = '50000' })" ; "string")]
    #[test_case("model.set({ context_window_override = true })" ; "true")]
    #[tokio::test]
    async fn set_throws_on_a_bad_context_window_override(script: &str) {
        let lua = lua_with_model(None);
        let err = lua.load(script).exec_async().await.unwrap_err();
        assert!(err.to_string().contains(CONTEXT_WINDOW_ARG_ERR), "{err}");
    }
}
