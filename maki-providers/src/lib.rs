pub mod browser;
mod child_env;
pub(crate) mod error;
pub mod headers;
pub mod http;
pub(crate) mod image;
pub(crate) mod manifest;
pub mod model;
pub mod model_registry;
pub mod models_cache;
pub mod pricing;
pub mod provider;
pub(crate) mod providers;
pub mod retry;
pub mod spec;
/// Tests only, here and in other crates. Always built because a cargo feature
/// gating it would pass in the workspace build and fail a lone crate.
pub mod test_support;
#[cfg(webpki_store)]
mod tls;
pub mod tokens;
pub(crate) mod types;

pub use browser::open_url;
pub use child_env::{shell_command, strip_provider_keys};
pub use error::{AgentError, Overflow, RepetitionChannel};
pub use maki_storage::sessions::add_cost;
pub use model::{
    FactSource, FactSources, FastPricing, FastSupport, Model, ModelEntry, ModelError, ModelFamily,
    ModelInfo, ModelPricing, ThinkingOption, ThinkingSupport, TokenUsage, format_tokens,
};
pub use pricing::{model_cost, settle_session};
pub use providers::custom;
pub use providers::plugin;
pub use providers::responses::{
    ResponseChain, ResponsesProvider, append_tool_examples, apply_responses_reasoning, build_body,
    responses_dialect, responses_tool_description,
};
pub use providers::{KeyHeader, KeyPool, KeyRotation, ResolvedAuth};
pub use providers::{Timeouts, user_agent};
pub use providers::{client_builder, with_system_trust};

pub fn warm_catalog() {}
pub fn refresh_catalog() -> Result<(), AgentError> {
    Ok(())
}
pub use tokens::{ContextGauge, estimate_message_tokens, estimate_prompt_tokens};
pub use types::{
    CONTEXT_UPDATE_WITHOUT_FACTS, CompactionMark, ContentBlock, DEFER_LOADING_KEY,
    EMPTY_RESPONSE_MARKER, Effort, EffortDialect, FACTS_WITHOUT_CONTEXT_UPDATE, IMAGE_EVICTED_NOTE,
    IMAGE_OMITTED_NOTE, IMAGE_PLACEHOLDER, IMAGE_UNUSABLE_NOTE, ImageMediaType, ImageSource,
    InputTransformation, Message, MessageKind, ModelUsageRow, ProviderEvent, ProviderUsage,
    RequestOptions, Role, StopReason, StreamResponse, THINKING_USAGE, TaskAnswer, TaskEnd,
    TaskSettled, ThinkingConfig, ThinkingFallback, UNKNOWN_IMAGE_MEDIA_TYPE, UNTYPED_BLOCK,
    UsageLimit, accept_sent_images, adapt_images_for_model, dialect, forgive_refused_images,
    is_deferred_tool, non_empty_tool_result, refuse_sent_images,
};
