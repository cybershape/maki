use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::PathBuf;
use std::process;
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, RwLock};
use std::time::SystemTime;

use arc_swap::ArcSwap;
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use std::str::FromStr;
use toml_edit::{DocumentMut, Item, Table};
use tracing::debug;

use maki_storage::paths;
use maki_storage::sessions::Effort;
use serde_json::{Map as JsonMap, Value as JsonValue};

const PROVIDERS_FILE: &str = "providers.toml";
const APERTURE_SLUG: &str = "aperture";
const LOCAL_CONTEXT_ROW: &str =
    "this server reports its own context window, so a model row does not apply";
const BAD_MODEL_SPEC: &str = "model spec must be provider/model";
const BAD_APERTURE_SPEC: &str = "an Aperture model is aperture/<upstream>/<model>";
const BAD_CONFIG_EXIT_CODE: i32 = 2;
/// The only built-in that reads `enable_free_models`.
const OPENCODE_SLUG: &str = "opencode";
const LOCAL_ENDPOINT_SLUGS: [&str; 3] = ["ollama", "llama-cpp", "responses"];
const LOCAL_SERVER_SLUGS: [&str; 2] = ["ollama", "llama-cpp"];
const RESPONSES_SLUG: &str = "responses";
pub const BASE_URL_ENV_SUFFIX: &str = "_BASE_URL";

/// Where the last parse came from and what the file looked like then. The
/// config path follows the project directory, so one process can read more
/// than one of these.
type FileStamp = (PathBuf, Option<SystemTime>, u64);

/// The parse of `providers.toml`, kept until the file changes.
/// [`ProvidersConfig::load`] runs on nearly every model resolution, and once
/// per row while the model picker builds its list, so without this each of
/// those costs a read plus a full TOML parse. A broken file is kept too, so a
/// caller that polls it parses and reports it once per edit.
static PARSED: Mutex<Option<(FileStamp, Result<ProvidersConfig, String>)>> = Mutex::new(None);
static OVERRIDE: RwLock<Option<ProvidersConfig>> = RwLock::new(None);
static OVERRIDE_LOCK: Mutex<()> = Mutex::new(());

/// Valid `top_p` is in the open interval exclusive of 0, up to 1 inclusive.
const TOP_P_MIN: f64 = 0.0;
const TOP_P_MAX: f64 = 1.0;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelDef {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_tool_examples: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub requires_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_fields: Option<ThinkingFields>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_developer_message: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(
        flatten,
        with = "fast_support",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub supports_fast: bool,
    /// `<slug>/<model>` whose family, vision and tool examples fill the ones
    /// this row leaves out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like: Option<String>,
}

/// Older model declarations and cached listings marked Fast through a nested
/// tier or either of two flat keys. Only the capability survives a round trip.
#[doc(hidden)]
pub mod fast_support {
    use serde::de::IgnoredAny;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Deserialize)]
    struct LegacyTiers {
        fast: Option<IgnoredAny>,
    }

    #[derive(Deserialize)]
    struct Fields {
        supports_fast: Option<bool>,
        pricing: Option<LegacyTiers>,
        pricing_fast_input: Option<IgnoredAny>,
        pricing_fast_output: Option<IgnoredAny>,
        #[serde(rename = "pricing_input")]
        _input: Option<IgnoredAny>,
        #[serde(rename = "pricing_output")]
        _output: Option<IgnoredAny>,
        #[serde(rename = "pricing_cache_write")]
        _cache_write: Option<IgnoredAny>,
        #[serde(rename = "pricing_cache_read")]
        _cache_read: Option<IgnoredAny>,
    }

    pub fn deserialize_optional<'de, D: Deserializer<'de>>(d: D) -> Result<Option<bool>, D::Error> {
        let fields = Fields::deserialize(d)?;
        let legacy = fields.pricing.is_some_and(|tiers| tiers.fast.is_some())
            || fields.pricing_fast_input.is_some()
            || fields.pricing_fast_output.is_some();
        Ok(fields.supports_fast.or(legacy.then_some(true)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
        Ok(deserialize_optional(d)?.unwrap_or_default())
    }

    pub fn serialize<S: Serializer, T: Serialize>(
        value: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_map([("supports_fast", value)])
    }
}

/// How one model spells thinking on the wire: each mode carries the JSON
/// fragment that maki-providers merges into the request body, so any shape a
/// chat template needs works without a schema per provider. Typed rather than
/// a free-form `Value` so a typo'd level key fails the parse and says so,
/// instead of quietly leaving the model without thinking.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct ThinkingFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub off: Option<JsonMap<String, JsonValue>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive: Option<JsonMap<String, JsonValue>>,
    /// Keyed by [`Effort`]; the declared keys are the levels the model accepts.
    #[serde(flatten)]
    pub levels: BTreeMap<Effort, JsonMap<String, JsonValue>>,
}

/// Normalize a provider name into a lowercase, hyphen-separated slug.
/// "My Cool Provider" -> "my-cool-provider"
pub fn slugify(name: &str) -> String {
    name.trim()
        .to_lowercase()
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect::<String>()
        .split('-')
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    #[default]
    #[serde(alias = "responses", alias = "openai")]
    OpenaiResponses,
}

impl FromStr for Protocol {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "openai" | "openai-responses" | "responses" => Ok(Self::OpenaiResponses),
            _ => Err(format!(
                "unknown protocol: {s} (only openai-responses is supported)"
            )),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ProviderPlan {
    pub display_name: &'static str,
    pub base_url: &'static str,
    pub default_model: Option<&'static str>,
    pub login_url: Option<&'static str>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BuiltInProvider {
    pub slug: &'static str,
    pub display_name: &'static str,
    pub protocol: Protocol,
    pub default_base_url: &'static str,
    pub default_api_key_env: &'static str,
    pub default_model: Option<&'static str>,
    pub plans: Option<&'static [(&'static str, ProviderPlan)]>,
    pub login_url: Option<&'static str>,
    /// Whether the login flow should prompt for a base URL (e.g. local inference servers).
    pub needs_url: bool,
}

inventory::collect!(BuiltInProvider);

/// Login rows of Lua plugin providers. They show up at runtime, too late for
/// `inventory`, so they live here and every lookup checks both.
static REGISTERED: LazyLock<ArcSwap<Vec<&'static BuiltInProvider>>> =
    LazyLock::new(ArcSwap::default);

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OverrideFields {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_thinking: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_vision: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base: Option<String>,
    /// Path prefix sent to the gateway, replacing the default (`/v1`, or
    /// `/v1beta` for Gemini routes). Set it to `""` when the upstream's base
    /// url already carries its own path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_prefix: Option<String>,
    /// `<slug>/<model>` whose family, vision and tool examples this model
    /// borrows, in place of the row the upstream id would name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub like: Option<String>,
}

/// Overrides for a single gateway provider (Aperture), keyed by its id (e.g.
/// `zai`, `ollama`, `ikora-openai`). Provider-level fields apply to every model
/// from that provider; `models` refine individual models.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderOverride {
    #[serde(flatten)]
    pub default: OverrideFields,
    #[serde(default)]
    pub models: HashMap<String, OverrideFields>,
}

/// Every struct in a provider entry refuses unknown keys. Otherwise a key maki
/// never reads, like `drop_params` or a typo'd `api_key_evn`, parses fine and
/// quietly does nothing.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
pub struct ProviderDef {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub protocol: Option<Protocol>,
    /// Legacy v0.6.4 `plugin =` selection, parsed so the slug stays owned and
    /// the user is told to migrate. Not used for selection.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_plugin"
    )]
    pub plugin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key_env: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub api_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_model: Option<String>,
    /// Nucleus sampling threshold sent as `top_p` in the request body to this
    /// provider. When unset, no `top_p` is sent (the provider's own default
    /// applies). Must be in `(0, 1]`.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "de_top_p"
    )]
    pub top_p: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parallel_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub use_previous_response_id: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discover_models: bool,
    /// Extra HTTP headers sent with every request to this provider. Values
    /// expand `${VAR}` from the environment, so gateway credentials (e.g.
    /// Cloudflare Access service tokens in front of a private endpoint) never
    /// land in the config file:
    ///
    /// ```toml
    /// [anthropic]
    /// base_url = "https://gw.internal/anthropic"
    /// [anthropic.headers]
    /// CF-Access-Client-Id = "${CF_ACCESS_CLIENT_ID}"
    /// CF-Access-Client-Secret = "${CF_ACCESS_CLIENT_SECRET}"
    /// ```
    ///
    /// A same-name header (case-insensitive) replaces whatever maki, the
    /// plugin or the built-in auth would send under that name, and keeps
    /// winning across key rotations. `anthropic-beta` values are added to the
    /// betas maki sends rather than replacing them.
    /// An unset or empty variable fails the whole provider so callers see the
    /// missing name instead of a silent 401.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[doc(hidden)]
    #[serde(default, rename = "subsidised_by", skip_serializing)]
    pub legacy_subscription: IgnoredAny,
    /// Whether the endpoint expands `tool_reference` blocks into
    /// `defer_loading` definitions, so a deferred MCP tool loads without
    /// rewriting the cached tools prefix. Unset falls back to the built-in
    /// row at its own URL, `false` for a custom slug or another `base_url`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_deferred_tools: Option<bool>,
    /// Opencode-only: when `Some(false)`, free catalog models are hidden
    /// entirely. Defaults to `false` when `None`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enable_free_models: Option<bool>,
    /// Aperture-only: per-gateway-provider overrides for the routed native
    /// providers.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub overrides: HashMap<String, ProviderOverride>,
    /// Ceiling for every model of this provider that does not state its own
    /// `context_window`. A model row replaces it, in either direction, and so
    /// does an Aperture upstream window. Unset leaves the global ceiling from
    /// `maki.setup`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<ModelDef>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ProvidersConfig {
    #[serde(flatten)]
    pub providers: HashMap<String, ProviderDef>,
}

impl ProvidersConfig {
    /// Read and parse `providers.toml`. Hard-exits on parse errors so a typo
    /// in a field name surfaces immediately instead of silently dropping
    /// every provider and starting maki with an empty registry.
    pub fn load() -> Self {
        Self::read().unwrap_or_else(|e| {
            eprintln!("error: {e}");
            process::exit(BAD_CONFIG_EXIT_CODE);
        })
    }

    /// Same read, but a typo only costs the answer. For callers past startup,
    /// where taking the process down mid-session is never the right trade.
    pub fn load_or_default() -> Self {
        Self::read().unwrap_or_default()
    }

    fn read() -> Result<Self, String> {
        if let Some(config) = OVERRIDE.read().unwrap_or_else(|e| e.into_inner()).clone() {
            return Ok(config);
        }
        let path = providers_file_path();
        let meta = match fs::metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "cannot read providers.toml");
                return Ok(Self::default());
            }
        };
        let stamp = (path, meta.modified().ok(), meta.len());
        let mut parsed = PARSED.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((cached, result)) = parsed.as_ref()
            && *cached == stamp
        {
            return result.clone();
        }
        let content = match fs::read_to_string(&stamp.0) {
            Ok(c) => c,
            Err(e) => {
                tracing::warn!(path = %stamp.0.display(), error = %e, "cannot read providers.toml");
                return Ok(Self::default());
            }
        };
        let result = toml::from_str::<ProvidersConfig>(&content)
            .map_err(|e| format!("invalid {}: {e}", stamp.0.display()))
            .inspect(|_| debug!(path = %stamp.0.display(), "loaded providers config"))
            .inspect_err(|e| tracing::warn!(error = %e, "cannot use providers.toml"));
        *parsed = Some((stamp, result.clone()));
        result
    }

    /// Writes the file as an edit of what is already there, so comments and
    /// key order survive for everything this config did not change. A file
    /// that does not parse is an error, never something to write over.
    pub fn save(&self) -> Result<(), std::io::Error> {
        let mut override_lock = OVERRIDE.write().unwrap_or_else(|e| e.into_inner());
        if override_lock.is_some() {
            *override_lock = Some(self.clone());
            return Ok(());
        }
        drop(override_lock);
        let path = providers_file_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let existing = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e),
        };
        let invalid =
            |e: toml_edit::TomlError| std::io::Error::new(std::io::ErrorKind::InvalidData, e);
        let mut doc: DocumentMut = existing.parse().map_err(invalid)?;
        let fresh: DocumentMut = toml::to_string_pretty(self)
            .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?
            .parse()
            .map_err(invalid)?;
        merge_table(doc.as_table_mut(), fresh.as_table());
        maki_storage::atomic_write(&path, doc.to_string().as_bytes())
            .map_err(std::io::Error::other)?;
        // A write the cache cannot distinguish from what it holds (same length
        // inside one mtime tick) would otherwise serve the old parse.
        *PARSED.lock().unwrap_or_else(|e| e.into_inner()) = None;
        debug!(path = %path.display(), "saved providers config");
        Ok(())
    }

    pub fn get(&self, slug: &str) -> Option<&ProviderDef> {
        self.providers.get(slug)
    }

    pub fn upsert(&mut self, slug: String, def: ProviderDef) {
        self.providers.insert(slug, def);
    }

    pub fn remove(&mut self, slug: &str) -> bool {
        self.providers.remove(slug).is_some()
    }
}

/// Makes `target` state what `fresh` does, keeping the comments and order of
/// every entry whose value did not change, and dropping entries `fresh` no
/// longer has.
fn merge_table(target: &mut Table, fresh: &Table) {
    target.retain(|key, _| fresh.contains_key(key));
    for (key, new) in fresh {
        match (target.get_mut(key), new) {
            (Some(Item::Table(old)), Item::Table(new)) => merge_table(old, new),
            (Some(Item::ArrayOfTables(old)), Item::ArrayOfTables(new))
                if old.len() == new.len() =>
            {
                for (old, new) in old.iter_mut().zip(new.iter()) {
                    merge_table(old, new);
                }
            }
            (Some(old), new) if old.to_string() == new.to_string() => {}
            (Some(old), new) => *old = new.clone(),
            (None, new) => {
                target.insert(key, new.clone());
            }
        }
    }
}

/// Writes `context_window` on the row for `spec` (`provider/model`, or
/// `aperture/<upstream>/<model>`). `None` clears that row's window. A local
/// endpoint refuses the write: its server is the window.
pub fn set_model_context_window(spec: &str, window: Option<u32>) -> Result<(), String> {
    let (slug, model_id) = spec.split_once('/').ok_or(BAD_MODEL_SPEC)?;
    if is_local_server(slug) {
        return Err(LOCAL_CONTEXT_ROW.to_string());
    }
    // A file that does not parse is an error, never an empty config to save over.
    let mut config = ProvidersConfig::read()?;
    if slug == APERTURE_SLUG {
        let (upstream, id) = model_id.split_once('/').ok_or(BAD_APERTURE_SPEC)?;
        set_aperture_window(&mut config, upstream, id, window);
    } else {
        set_row_window(&mut config, slug, model_id, window);
    }
    config.save().map_err(|e| e.to_string())
}

fn set_row_window(config: &mut ProvidersConfig, slug: &str, model_id: &str, window: Option<u32>) {
    if window.is_none() && !config.providers.contains_key(slug) {
        return;
    }
    let def = config.providers.entry(slug.to_string()).or_default();
    if let Some(row) = def.models.iter_mut().find(|row| row.id == model_id) {
        row.context_window = window;
    } else if let Some(window) = window {
        def.models.push(ModelDef {
            id: model_id.to_string(),
            context_window: Some(window),
            ..ModelDef::default()
        });
    } else {
        return;
    }
    // A built-in's rows only override its catalog, so clearing the window of a
    // row that states nothing drops that row alone. A custom provider's rows
    // declare its models, so they always stay.
    if (builtin_provider(slug).is_some() || slug == RESPONSES_SLUG)
        && let Some(idx) = def.models.iter().position(|row| row.id == model_id)
        && row_states_nothing(&def.models[idx])
    {
        def.models.remove(idx);
    }
}

fn set_aperture_window(
    config: &mut ProvidersConfig,
    upstream: &str,
    model_id: &str,
    window: Option<u32>,
) {
    if window.is_none() && !config.providers.contains_key(APERTURE_SLUG) {
        return;
    }
    let def = config
        .providers
        .entry(APERTURE_SLUG.to_string())
        .or_default();
    let entry = def.overrides.entry(upstream.to_string()).or_default();
    if let Some(window) = window {
        entry
            .models
            .entry(model_id.to_string())
            .or_default()
            .context_window = Some(window);
    } else if let Some(fields) = entry.models.get_mut(model_id) {
        fields.context_window = None;
    }
    if let Some(entry) = def.overrides.get_mut(upstream) {
        entry.models.retain(|_, fields| !override_is_blank(fields));
        if entry.models.is_empty() && override_is_blank(&entry.default) {
            def.overrides.remove(upstream);
        }
    }
}

/// A row written only to hold a window. Dropping it on a clear leaves the
/// curated tier alone. Equality against a default row keeps this true when a
/// field is added later.
fn row_states_nothing(row: &ModelDef) -> bool {
    *row == ModelDef {
        id: row.id.clone(),
        ..ModelDef::default()
    }
}

fn override_is_blank(fields: &OverrideFields) -> bool {
    *fields == OverrideFields::default()
}

/// The `providers.toml` we already read, or where a fresh one goes; one file
/// under the config dir is both.
fn providers_file_path() -> PathBuf {
    paths::config_dir()
        .unwrap_or_else(|_| PathBuf::from("."))
        .join(PROVIDERS_FILE)
}

pub struct ConfigOverrideGuard {
    _lock: MutexGuard<'static, ()>,
}

impl Drop for ConfigOverrideGuard {
    fn drop(&mut self) {
        *OVERRIDE.write().unwrap_or_else(|e| e.into_inner()) = None;
        *PARSED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl ConfigOverrideGuard {
    pub fn update(&mut self, config: ProvidersConfig) {
        *OVERRIDE.write().unwrap_or_else(|e| e.into_inner()) = Some(config);
        *PARSED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

pub fn set_override(config: ProvidersConfig) -> ConfigOverrideGuard {
    let lock = OVERRIDE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    *OVERRIDE.write().unwrap_or_else(|e| e.into_inner()) = Some(config);
    *PARSED.lock().unwrap_or_else(|e| e.into_inner()) = None;
    ConfigOverrideGuard { _lock: lock }
}

pub fn set_registered_providers(rows: Vec<&'static BuiltInProvider>) {
    REGISTERED.store(Arc::new(rows));
}

pub fn builtin_provider(slug: &str) -> Option<&'static BuiltInProvider> {
    inventory::iter::<BuiltInProvider>()
        .into_iter()
        .find(|p| p.slug == slug)
        .or_else(|| REGISTERED.load().iter().copied().find(|p| p.slug == slug))
}

pub fn all_builtins() -> Vec<&'static BuiltInProvider> {
    let registered = REGISTERED.load();
    inventory::iter::<BuiltInProvider>()
        .chain(registered.iter().copied())
        .collect()
}

pub fn resolve_api_key_env(slug: &str, def: Option<&ProviderDef>) -> String {
    if let Some(d) = def
        && let Some(env) = &d.api_key_env
    {
        return env.clone();
    }
    if let Some(builtin) = builtin_provider(slug) {
        return builtin.default_api_key_env.to_string();
    }
    format!("{}_API_KEY", slug.to_uppercase().replace('-', "_"))
}

/// The `<SLUG>_BASE_URL` env var name (e.g. `anthropic` -> `ANTHROPIC_BASE_URL`,
/// `llama-cpp` -> `LLAMA_CPP_BASE_URL`).
pub fn base_url_env_var(slug: &str) -> String {
    format!(
        "{}{BASE_URL_ENV_SUFFIX}",
        slug.to_uppercase().replace('-', "_")
    )
}

/// The `<SLUG>_BASE_URL` override, or `None` when unset or empty.
pub fn base_url_override(slug: &str) -> Option<String> {
    std::env::var(base_url_env_var(slug))
        .ok()
        .filter(|url| !url.is_empty())
}

/// Env override then `providers.toml`, without the built-in default. Callers
/// that already carry a default (the openai-compat layer, whose static default
/// can be more specific than the inventory one) use this.
pub fn configured_base_url(slug: &str, def: Option<&ProviderDef>) -> Option<String> {
    base_url_override(slug)
        .or_else(|| def?.base_url.clone())
        .or_else(|| plan_base_url(slug, def))
}

fn builtin_plan(slug: &str, name: &str) -> Option<&'static ProviderPlan> {
    builtin_provider(slug)?
        .plans?
        .iter()
        .find(|(key, _)| *key == name)
        .map(|(_, plan)| plan)
}

pub fn plan_base_url(slug: &str, def: Option<&ProviderDef>) -> Option<String> {
    builtin_plan(slug, def?.plan.as_deref()?).map(|plan| plan.base_url.to_string())
}

pub fn resolve_base_url(slug: &str, def: Option<&ProviderDef>) -> Option<String> {
    configured_base_url(slug, def)
        .or_else(|| builtin_provider(slug).map(|b| b.default_base_url.to_string()))
}

/// Whether a built-in slug runs on `LocalEndpoint`. Unlike the other built-ins
/// it reads `protocol` and the model thinking keys (`supports_thinking`,
/// `requires_thinking`, `thinking_fields`) from its `providers.toml` entry, so
/// an `OLLAMA_HOST` setup can describe its models without a second slug. Auth
/// and the rest of the model catalog stay compiled in.
pub fn is_local_endpoint(slug: &str) -> bool {
    LOCAL_ENDPOINT_SLUGS.contains(&slug)
}

pub fn is_local_server(slug: &str) -> bool {
    LOCAL_SERVER_SLUGS.contains(&slug)
}

/// The rest of a local `[[slug.models]]` entry, which still loses to the
/// compiled-in catalog. Named key by key so exempting `models` from the
/// built-in warning does not quietly swallow the other half of it. A new
/// [`ModelDef`] field has to be classified here or in the overlay;
/// `every_model_def_field_is_read_or_reported` stops compiling until it is.
fn ignored_local_model_fields(slug: &str, models: &[ModelDef]) -> Vec<&'static str> {
    let any = |is_set: fn(&ModelDef) -> bool| models.iter().any(is_set);
    let mut ignored = Vec::new();
    if is_local_server(slug) && any(|m| m.context_window.is_some()) {
        ignored.push("models.context_window");
    }
    if any(|m| m.max_output_tokens.is_some()) {
        ignored.push("models.max_output_tokens");
    }
    if any(|m| m.supports_tool_examples.is_some()) {
        ignored.push("models.supports_tool_examples");
    }
    if any(|m| m.supports_vision.is_some()) {
        ignored.push("models.supports_vision");
    }
    if any(|m| m.like.is_some()) {
        ignored.push("models.like");
    }
    ignored
}

/// Fields a `providers.toml` entry sets that a built-in slug ignores, because
/// built-ins keep their compiled protocol, model catalog and auth wiring.
/// Callers decide what counts as built-in (the inventory misses the `opencode`
/// slugs) and when to report it.
///
/// [`is_local_endpoint`] slugs read part of their `models` table, so only the
/// keys nobody reads are named. They also read `protocol`, but `LocalEndpoint`
/// only branches on `openai-responses` and sends every other value over chat
/// completions, so only `openai` and `openai-responses` are honored.
pub fn ignored_builtin_fields(slug: &str, def: &ProviderDef) -> Vec<&'static str> {
    let local = is_local_endpoint(slug);
    let honored_protocol = local && matches!(def.protocol, Some(Protocol::OpenaiResponses));
    let mut ignored = Vec::new();
    if def.protocol.is_some() && !honored_protocol {
        ignored.push("protocol");
    }
    if def.api_key_env.is_some() {
        ignored.push("api_key_env");
    }
    if def.discover_models {
        ignored.push("discover_models");
    }
    if !def.models.is_empty() {
        if local {
            ignored.extend(ignored_local_model_fields(slug, &def.models));
        } else if def.models.iter().any(row_sets_ignored_builtin_field) {
            ignored.push("models");
        }
    }
    if def.enable_free_models.is_some() && slug != OPENCODE_SLUG {
        ignored.push("enable_free_models");
    }
    ignored
}

fn row_sets_ignored_builtin_field(row: &ModelDef) -> bool {
    let mut probe = row.clone();
    probe.context_window = None;
    probe.use_developer_message = false;
    probe.supports_fast = false;
    !row_states_nothing(&probe)
}

pub fn resolve_protocol(slug: &str, def: Option<&ProviderDef>) -> Option<Protocol> {
    if let Some(d) = def
        && let Some(p) = &d.protocol
    {
        return Some(*p);
    }
    builtin_provider(slug)
        .map(|b| b.protocol)
        .or(Some(Protocol::OpenaiResponses))
}

pub fn resolve_display_name(slug: &str, def: Option<&ProviderDef>) -> String {
    if let Some(d) = def
        && let Some(name) = &d.display_name
    {
        return name.clone();
    }
    builtin_provider(slug)
        .map(|b| b.display_name.to_string())
        .unwrap_or_else(|| slug.to_string())
}

pub fn resolve_default_model(slug: &str, def: Option<&ProviderDef>) -> Option<String> {
    def.and_then(|d| d.default_model.clone()).or_else(|| {
        def.and_then(|d| builtin_plan(slug, d.plan.as_deref()?)?.default_model)
            .or_else(|| builtin_provider(slug)?.default_model)
            .map(str::to_owned)
    })
}

pub fn resolve_login_url(slug: &str, plan: Option<&str>) -> Option<String> {
    plan.and_then(|name| builtin_plan(slug, name)?.login_url)
        .or_else(|| builtin_provider(slug)?.login_url)
        .map(str::to_owned)
}

/// The `top_p` configured for `slug`. Read with `load_or_default` so a
/// mid-session typo in `providers.toml` degrades to the default instead of
/// taking the process down.
pub fn top_p_for(slug: &str) -> Option<f64> {
    ProvidersConfig::load_or_default()
        .get(slug)
        .and_then(|def| def.top_p)
}

fn de_plugin<'de, D>(de: D) -> Result<Option<String>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<String>::deserialize(de)?;
    if let Some(name) = &value
        && (name.is_empty() || name.trim() != name)
    {
        return Err(serde::de::Error::custom(
            "plugin must name an owner without surrounding whitespace",
        ));
    }
    Ok(value)
}

fn de_top_p<'de, D>(de: D) -> Result<Option<f64>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let value = Option::<f64>::deserialize(de)?;
    if let Some(v) = value
        && (v.is_nan() || v <= TOP_P_MIN || v > TOP_P_MAX)
    {
        return Err(serde::de::Error::custom(format!(
            "top_p must be in ({TOP_P_MIN}, {TOP_P_MAX}], got {v}"
        )));
    }
    Ok(value)
}

#[cfg(test)]
mod tests {
    use super::*;
    use test_case::test_case;

    #[test]
    fn provider_def_parses_custom_headers() {
        let def: ProviderDef = toml::from_str(
            "base_url = \"https://gw.example.com/v1\"\n[headers]\n\"CF-Access-Client-Id\" = \"${CF_ID}\"\n\"CF-Access-Client-Secret\" = \"${CF_SECRET}\"\n",
        )
        .unwrap();
        assert_eq!(def.headers.len(), 2);
        assert_eq!(def.headers["CF-Access-Client-Id"], "${CF_ID}");
    }

    #[test]
    fn provider_def_without_headers_is_empty() {
        let def: ProviderDef = toml::from_str("base_url = \"https://x\"\n").unwrap();
        assert!(def.headers.is_empty());
    }

    #[test]
    fn provider_def_roundtrip() {
        let mut config = ProvidersConfig::default();
        config.upsert(
            "my-provider".into(),
            ProviderDef {
                protocol: Some(Protocol::OpenaiResponses),
                base_url: Some("https://api.example.com/v1".into()),
                api_key_env: Some("MY_API_KEY".into()),
                discover_models: true,
                enable_free_models: Some(false),
                ..Default::default()
            },
        );
        let toml_str = toml::to_string_pretty(&config).unwrap();
        let parsed: ProvidersConfig = toml::from_str(&toml_str).unwrap();
        assert_eq!(
            parsed.get("my-provider").unwrap().protocol,
            Some(Protocol::OpenaiResponses)
        );
        assert_eq!(
            parsed.get("my-provider").unwrap().base_url,
            Some("https://api.example.com/v1".into())
        );
        assert_eq!(
            parsed.get("my-provider").unwrap().enable_free_models,
            Some(false)
        );
    }

    const EMPTY_PROVIDER_DEF_TOML: &str = "";

    #[test_case(EMPTY_PROVIDER_DEF_TOML, false; "omitted")]
    #[test_case("use_previous_response_id = false", false; "disabled")]
    #[test_case("use_previous_response_id = true", true; "enabled")]
    fn previous_response_id_requires_opt_in(config: &str, expected: bool) {
        let def: ProviderDef = toml::from_str(config).unwrap();
        assert_eq!(def.use_previous_response_id, expected);
    }

    #[test]
    fn provider_def_enable_free_models_defaults_none() {
        let def: ProviderDef = toml::from_str(EMPTY_PROVIDER_DEF_TOML).unwrap();
        assert_eq!(def.enable_free_models, None);
    }

    #[test]
    fn legacy_plugin_selection_parses() {
        let config: ProvidersConfig =
            toml::from_str("[my-slug]\nplugin = \"my-package\"\n").unwrap();
        assert_eq!(
            config.get("my-slug").unwrap().plugin.as_deref(),
            Some("my-package")
        );
    }

    #[test]
    fn legacy_plugin_selection_rejects_empty_or_padded_name() {
        assert!(toml::from_str::<ProvidersConfig>("[slug]\nplugin = \"\"\n").is_err());
        assert!(toml::from_str::<ProvidersConfig>("[slug]\nplugin = \" padded\"\n").is_err());
    }

    #[test]
    fn config_override_replaces_loaded_config_and_resets_on_drop() {
        const SLUG: &str = "test-override-slug";
        let mut config = ProvidersConfig::default();
        config.upsert(
            SLUG.into(),
            ProviderDef {
                plugin: Some("test-plugin".into()),
                ..ProviderDef::default()
            },
        );
        {
            let mut guard = set_override(config.clone());
            assert_eq!(
                ProvidersConfig::load_or_default()
                    .get(SLUG)
                    .unwrap()
                    .plugin
                    .as_deref(),
                Some("test-plugin")
            );
            config.upsert(
                SLUG.into(),
                ProviderDef {
                    plugin: Some("updated-plugin".into()),
                    ..ProviderDef::default()
                },
            );
            guard.update(config);
            assert_eq!(
                ProvidersConfig::load_or_default()
                    .get(SLUG)
                    .unwrap()
                    .plugin
                    .as_deref(),
                Some("updated-plugin")
            );
        }
        assert!(ProvidersConfig::load_or_default().get(SLUG).is_none());
    }

    #[test]
    fn config_override_intercepts_save() {
        const SLUG: &str = "test-save-override-slug";
        let mut config = ProvidersConfig::default();
        config.upsert(
            SLUG.into(),
            ProviderDef {
                plugin: Some("p1".into()),
                ..ProviderDef::default()
            },
        );
        let _guard = set_override(config.clone());
        let mut updated = config;
        updated.upsert(
            SLUG.into(),
            ProviderDef {
                plugin: Some("p2".into()),
                ..ProviderDef::default()
            },
        );
        updated.save().unwrap();
        assert_eq!(
            ProvidersConfig::load_or_default()
                .get(SLUG)
                .unwrap()
                .plugin
                .as_deref(),
            Some("p2")
        );
    }

    const TIER_TOML: &str = r#"id = "x"
tier = "strong"
"#;

    /// The tier system is gone; a leftover key must take the parse down with
    /// its name so the user knows what to delete.
    #[test]
    fn model_def_rejects_tier_field() {
        let err = toml::from_str::<ModelDef>(TIER_TOML).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("tier"), "expected field hint, got: {msg}");
    }

    #[test_case("supports_fast = true", true ; "explicit")]
    #[test_case("pricing_fast_input = 0", true ; "legacy_input")]
    #[test_case("pricing_fast_output = 0", true ; "legacy_output")]
    #[test_case("pricing.fast = { input = 1, output = 2 }", true ; "legacy_tier")]
    #[test_case("pricing_input = 1\npricing_output = 2\npricing_cache_read = 3\npricing_cache_write = 4", false ; "legacy_standard_only")]
    fn fast_support_survives_config_migration(fields: &str, expected: bool) {
        let source = format!("subsidised_by = 'Max'\n[[models]]\nid = 'm'\n{fields}");
        let provider: ProviderDef = toml::from_str(&source).unwrap();
        assert_eq!(provider.models[0].supports_fast, expected);
        let saved = toml::to_string(&provider).unwrap();
        assert!(!saved.contains("pricing"));
        assert!(!saved.contains("subsidised_by"));
        assert_eq!(
            toml::from_str::<ProviderDef>(&saved).unwrap().models,
            provider.models
        );
    }

    #[test_case("[litellm]\nprotocol = \"openai\"\ndrop_params = true\n", "drop_params" ; "provider_key")]
    #[test_case("[litellm]\nprotocol = \"openai\"\n[[litellm.models]]\nid = \"m\"\ncontext_windw = 1\n", "context_windw" ; "model_key")]
    #[test_case("[aperture.overrides.zai]\nbsae = \"zai\"\n", "bsae" ; "override_provider_key")]
    #[test_case("[aperture.overrides.zai.models.glm]\npath_prefx = \"\"\n", "path_prefx" ; "override_model_key")]
    fn an_unknown_key_fails_the_parse_and_names_itself(toml_src: &str, key: &str) {
        let error = toml::from_str::<ProvidersConfig>(toml_src)
            .unwrap_err()
            .to_string();
        assert!(error.contains(key), "{error}");
    }

    /// serde does not promise `deny_unknown_fields` works with `flatten`, and
    /// `ProviderOverride` uses both. This checks real keys still get through.
    #[test]
    fn override_keys_parse_at_provider_and_model_level() {
        let config: ProvidersConfig = toml::from_str(
            "[aperture.overrides.zai]\nbase = \"zai\"\n\
             [aperture.overrides.zai.models.glm]\npath_prefix = \"\"\n",
        )
        .unwrap();
        let zai = &config.get("aperture").unwrap().overrides["zai"];
        assert_eq!(zai.default.base.as_deref(), Some("zai"));
        assert_eq!(zai.models["glm"].path_prefix.as_deref(), Some(""));
    }

    #[test_case("anthropic", None => "ANTHROPIC_API_KEY".to_string(); "builtin_default")]
    #[test_case("my-custom", None => "MY_CUSTOM_API_KEY".to_string(); "custom_default")]
    fn resolve_api_key_env_tests(slug: &str, def: Option<&ProviderDef>) -> String {
        resolve_api_key_env(slug, def)
    }

    #[test]
    fn resolve_base_url_prefers_def_over_none() {
        // Unique slug: `openai` would pick up a real OPENAI_BASE_URL from the shell.
        let slug = "maki-test-def-over-none-slug";
        let def = ProviderDef {
            base_url: Some("http://proxy.local/v1".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_base_url(slug, Some(&def)).as_deref(),
            Some("http://proxy.local/v1")
        );
        assert_ne!(
            resolve_base_url(slug, Some(&def)),
            resolve_base_url(slug, None)
        );
    }

    #[test]
    fn resolve_base_url_empty_def_matches_none() {
        let slug = "maki-test-empty-def-slug";
        let def = ProviderDef::default();
        assert_eq!(
            resolve_base_url(slug, Some(&def)),
            resolve_base_url(slug, None)
        );
    }

    #[test]
    fn resolve_base_url_custom_slug_uses_def() {
        let slug = "maki-test-custom-base-url-slug";
        let def = ProviderDef {
            base_url: Some("http://xxxx:1234/v1".into()),
            ..Default::default()
        };
        assert_eq!(
            resolve_base_url(slug, Some(&def)).as_deref(),
            Some("http://xxxx:1234/v1")
        );
        assert_eq!(resolve_base_url(slug, None), None);
    }

    #[test]
    fn resolve_base_url_env_beats_def() {
        let slug = "maki-test-env-base-url-slug";
        let env_var = base_url_env_var(slug);
        // SAFETY: setting a variable is only sound while no other thread reads
        // the environment, and the runner is what holds that up: `just test`
        // runs `cargo nextest`, which gives every test its own process.
        unsafe {
            std::env::set_var(&env_var, "http://env.local/v1");
        }
        let def = ProviderDef {
            base_url: Some("http://toml.local/v1".into()),
            ..Default::default()
        };
        let got = resolve_base_url(slug, Some(&def));
        // SAFETY: same one process per test rule as above.
        unsafe {
            std::env::remove_var(&env_var);
        }
        assert_eq!(got.as_deref(), Some("http://env.local/v1"));
    }

    #[test]
    fn ignored_builtin_fields_lists_custom_only_fields() {
        let def = ProviderDef {
            base_url: Some("http://proxy.local/v1".into()),
            protocol: Some(Protocol::OpenaiResponses),
            api_key_env: Some("MY_KEY".into()),
            discover_models: true,
            ..Default::default()
        };
        assert_eq!(
            ignored_builtin_fields("anthropic", &def),
            ["protocol", "api_key_env", "discover_models"]
        );
    }

    #[test]
    fn ignored_builtin_fields_keeps_opencode_free_models() {
        let def = ProviderDef {
            enable_free_models: Some(false),
            ..Default::default()
        };
        assert!(ignored_builtin_fields(OPENCODE_SLUG, &def).is_empty());
        assert_eq!(
            ignored_builtin_fields("openrouter", &def),
            ["enable_free_models"]
        );
    }

    const THINKING_MODEL: &str = r#"models = [{ id = "qwen", thinking_fields = { high = { reasoning_effort = "xhigh" } } }]"#;
    const RICH_MODEL: &str = r#"models = [{ id = "qwen", context_window = 131072, supports_vision = true, supports_fast = true }]"#;
    const WINDOW_MODEL: &str = r#"models = [{ id = "qwen", context_window = 131072 }]"#;

    /// Local slugs read only part of a model row. Warn about the remaining keys.
    #[test_case("ollama", THINKING_MODEL, Vec::new() ; "local_slug_reads_thinking_keys")]
    #[test_case("responses", THINKING_MODEL, Vec::new() ; "responses_slug_reads_thinking_keys")]
    #[test_case("responses", WINDOW_MODEL, Vec::new() ; "responses_slug_reads_context_window")]
    #[test_case("responses", r#"models = [{ id = "m", use_developer_message = true }]"#, Vec::new() ; "responses_reads_developer_message")]
    #[test_case("anthropic", r#"models = [{ id = "m", supports_fast = true }]"#, Vec::new() ; "builtin_reads_fast_support")]
    #[test_case("anthropic", THINKING_MODEL, vec!["models"] ; "other_builtins_keep_their_catalog")]
    #[test_case("anthropic", WINDOW_MODEL, Vec::new() ; "builtin_reads_a_context_row")]
    #[test_case("ollama", WINDOW_MODEL, vec!["models.context_window"] ; "local_slug_drops_a_context_row")]
    #[test_case("ollama", RICH_MODEL, vec!["models.context_window", "models.supports_vision"] ; "local_slug_names_what_it_dropped")]
    fn ignored_builtin_fields_on_declared_models(slug: &str, entry: &str, expected: Vec<&str>) {
        let def: ProviderDef = toml::from_str(entry).unwrap();
        assert_eq!(ignored_builtin_fields(slug, &def), expected);
    }

    #[test_case("ollama", Protocol::OpenaiResponses, Vec::new() ; "local_honors_responses")]
    fn ignored_builtin_fields_on_local_protocol(
        slug: &str,
        protocol: Protocol,
        expected: Vec<&str>,
    ) {
        let def = ProviderDef {
            protocol: Some(protocol),
            ..ProviderDef::default()
        };
        assert_eq!(ignored_builtin_fields(slug, &def), expected);
    }

    /// The literal below stops compiling when [`ModelDef`] grows a field, which
    /// is the one reminder to decide what a local slug does with it: read it in
    /// the overlay, or name it here as dropped. Otherwise the warning slowly
    /// stops covering the table it describes.
    #[test]
    fn every_model_def_field_is_read_or_reported() {
        let every_field_set = ModelDef {
            id: "qwen".to_string(),
            name: Some("Qwen".to_string()),
            context_window: Some(131_072),
            max_output_tokens: Some(8192),
            supports_tool_examples: Some(true),
            supports_thinking: Some(true),
            requires_thinking: Some(true),
            thinking_fields: Some(ThinkingFields::default()),
            use_developer_message: true,
            supports_vision: Some(true),
            supports_fast: true,
            like: Some("deepseek/deepseek-chat".to_string()),
        };
        assert_eq!(
            ignored_local_model_fields("ollama", &[every_field_set]),
            vec![
                "models.context_window",
                "models.max_output_tokens",
                "models.supports_tool_examples",
                "models.supports_vision",
                "models.like",
            ]
        );
    }

    /// A level key nobody reads would leave the model thinking-less with no
    /// hint why, so a typo takes the startup down instead.
    #[test_case(r#"{ high = { reasoning_effort = "xhigh" } }"#, true ; "known_level")]
    #[test_case(r#"{ hight = { reasoning_effort = "xhigh" } }"#, false ; "typo")]
    fn thinking_level_keys_are_checked_at_parse(fields: &str, parses: bool) {
        let entry = format!(r#"models = [{{ id = "m", thinking_fields = {fields} }}]"#);
        assert_eq!(toml::from_str::<ProviderDef>(&entry).is_ok(), parses);
    }

    #[test_case(0.0; "zero")]
    #[test_case(-0.1; "negative")]
    #[test_case(1.5; "above_one")]
    fn top_p_out_of_range_rejected(value: f64) {
        let res = toml::from_str::<ProviderDef>(&format!("top_p = {value}"));
        assert!(res.is_err());
    }

    #[test]
    fn top_p_nan_rejected() {
        let err = toml::from_str::<ProviderDef>("top_p = nan")
            .unwrap_err()
            .to_string();
        assert!(err.contains("top_p must be in"), "{err}");
    }

    #[test]
    fn top_p_boundaries_accepted() {
        let def: ProviderDef = toml::from_str("top_p = 1.0").unwrap();
        assert_eq!(def.top_p, Some(1.0));
        let def2: ProviderDef = toml::from_str(&format!("top_p = {}", f64::MIN_POSITIVE)).unwrap();
        assert!(def2.top_p.unwrap() > 0.0);
    }

    /// One config dir per test process; nextest runs each test in its own.
    fn with_config_dir(dir: &tempfile::TempDir) {
        unsafe {
            std::env::set_var("HOME", dir.path());
            std::env::set_var("XDG_CONFIG_HOME", dir.path());
        }
    }

    fn write_config(config: &ProvidersConfig) {
        config.save().expect("save providers.toml");
    }

    /// A custom provider's rows declare its models, so clearing one window
    /// must leave every other row, even an id-only one, in the picker.
    #[test]
    fn clearing_a_window_keeps_a_custom_providers_rows() {
        let tmp = tempfile::tempdir().unwrap();
        with_config_dir(&tmp);
        write_config(&ProvidersConfig {
            providers: HashMap::from([(
                "my-proxy".to_string(),
                ProviderDef {
                    protocol: Some(Protocol::OpenaiResponses),
                    base_url: Some("https://gw.example.com/v1".into()),
                    api_key_env: Some("MY_KEY".into()),
                    models: vec![
                        ModelDef {
                            id: "fast".into(),
                            ..ModelDef::default()
                        },
                        ModelDef {
                            id: "smart".into(),
                            context_window: Some(1_000),
                            ..ModelDef::default()
                        },
                    ],
                    ..ProviderDef::default()
                },
            )]),
        });

        set_model_context_window("my-proxy/smart", None).unwrap();

        let config = ProvidersConfig::load();
        let rows = &config.get("my-proxy").unwrap().models;
        let ids: Vec<&str> = rows.iter().map(|row| row.id.as_str()).collect();
        assert_eq!(ids, ["fast", "smart"]);
        assert_eq!(rows[1].context_window, None);
    }

    /// The built-in rows come from `inventory` in the real binary, too late
    /// for this test crate, so one is registered by hand.
    static ANTHROPIC: BuiltInProvider = BuiltInProvider {
        slug: "anthropic",
        display_name: "Anthropic",
        protocol: Protocol::OpenaiResponses,
        default_base_url: "https://api.anthropic.com",
        default_api_key_env: "ANTHROPIC_API_KEY",
        default_model: None,
        plans: None,
        login_url: None,
        needs_url: false,
    };

    /// A built-in's rows only override its catalog, so a cleared row that
    /// states nothing goes, and only that row.
    #[test]
    fn clearing_a_window_drops_only_the_edited_row() {
        let tmp = tempfile::tempdir().unwrap();
        with_config_dir(&tmp);
        set_registered_providers(vec![&ANTHROPIC]);
        write_config(&ProvidersConfig {
            providers: HashMap::from([(
                "anthropic".to_string(),
                ProviderDef {
                    models: vec![
                        ModelDef {
                            id: "untouched".into(),
                            ..ModelDef::default()
                        },
                        ModelDef {
                            id: "edited".into(),
                            context_window: Some(5_000),
                            ..ModelDef::default()
                        },
                    ],
                    ..ProviderDef::default()
                },
            )]),
        });

        set_model_context_window("anthropic/edited", None).unwrap();

        let config = ProvidersConfig::load();
        let ids: Vec<&str> = config
            .get("anthropic")
            .unwrap()
            .models
            .iter()
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(ids, ["untouched"]);
        set_registered_providers(Vec::new());
    }

    /// A file that does not parse is an error, never an empty config to save
    /// over: the user's providers stay as they wrote them.
    #[test]
    fn an_unparsable_providers_file_is_not_overwritten() {
        let tmp = tempfile::tempdir().unwrap();
        with_config_dir(&tmp);
        let path = providers_file_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let broken = "[anthropic\nbase_url = ";
        fs::write(&path, broken).unwrap();

        let err = set_model_context_window("anthropic/claude-x", Some(1_000)).unwrap_err();

        assert!(err.contains("invalid"), "{err}");
        assert_eq!(fs::read_to_string(&path).unwrap(), broken);
    }

    /// A save is an edit of the file, so comments and key order survive for
    /// everything the change did not touch.
    #[test]
    fn save_keeps_comments_and_order() {
        let tmp = tempfile::tempdir().unwrap();
        with_config_dir(&tmp);
        let path = providers_file_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            "# my providers\n[zai]\n# keep me\nplan = \"coding\"\n\n[my-proxy]\nbase_url = \"https://gw.example.com/v1\"\n\n# model list\n[[my-proxy.models]]\nid = \"fast\"\n\n[[my-proxy.models]]\nid = \"smart\"\ncontext_window = 1000\n",
        )
        .unwrap();

        set_model_context_window("my-proxy/smart", Some(2_000)).unwrap();

        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# my providers"), "{text}");
        assert!(text.contains("# keep me"), "{text}");
        assert!(text.contains("# model list"), "{text}");
        assert!(text.find("[zai]").unwrap() < text.find("[my-proxy]").unwrap());
        assert!(text.contains("context_window = 2000"), "{text}");
        assert!(!text.contains("context_window = 1000"), "{text}");
    }

    #[test_case("MyProvider", "myprovider"; "mixed_case")]
    #[test_case("My Cool Provider", "my-cool-provider"; "spaces")]
    #[test_case("  my-provider  ", "my-provider"; "trimmed")]
    #[test_case("My--Provider", "my-provider"; "double_dash")]
    #[test_case("-my-provider-", "my-provider"; "leading_trailing_dash")]
    #[test_case("My_Provider", "my-provider"; "underscores")]
    #[test_case("My.Cool@Provider!", "my-cool-provider"; "special_chars")]
    fn slugify_tests(input: &str, expected: &str) {
        assert_eq!(slugify(input), expected);
    }
}
