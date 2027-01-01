# Upstream Tracking & Synchronization Record

This document records the synchronization point between this repository (`origin/main`) and upstream (`upstream/main`), summarizes changes specific to this fork, and provides guidance for future upstream synchronization.

---

## 1. Upstream Repository and Baseline (Merge Base / Sync Point)

- **Upstream repository**: `https://github.com/tontinton/maki.git`
- **Upstream tracking branch**: `upstream/main`
- **Current local branch**: `main` (tracking `origin/main`: `git@github.com:cybershape/maki.git`)
- **Latest synchronized upstream commit**:
  - **Commit SHA**: `aff971c50cfd16a3a830581914d185b6f54ab398`
  - **Commit date**: `Fri Jan 1 21:59:14 2027 +0200`
  - **Commit author**: `Tony Solomonik <tony.solomonik@gmail.com>`
  - **Commit message**: `fix(prompt): only name tools the model gets`
- **Initial fork point (Initial Merge Base)**:
  - **Commit SHA**: `70348ec0a50b84544003cb119550778652e0d7d8`
  - **Commit date**: `Sun Oct 25 11:34:26 2026 +0100`
  - **Commit message**: `chore(deps): move monty to crates.io 1.x`

> `upstream/main` has been synchronized through commit `aff971c5`:
>
> The single commit after `adef9a57` (`aff971c5`: `fix(prompt): only name tools the model gets`) was selectively integrated while preserving fork prompt behavior (`default_tool_usage`, `section_with_tools`, `visible_entries`, and fork `prompts/*.md` wording):
>
> - Added `tools: Vec<String>` to `SlotEntry`, `PromptHintRegistration`, and `register_prompt_hint({ tools = { ... } })` filtering in `maki-agent/src/prompt.rs` (`for_tools` and `visible_entries`), `maki-lua/src/runtime.rs`, and `maki-lua/src/api/tool.rs`, updating `SlotEntry` initializers across `maki-agent`, `maki-lua`, and `maki-ui` and adding `hint_needs_every_tool_it_names`.
> - Applied `tools = { "task_message" }` on both prompt hints in `plugins/task/message.lua`.
> - Updated `maki prompt --tools` in `src/cmd/subcmd.rs` to filter tools using `RequestTools::build` with the fork's `custom::declared_model_specs()` / `"custom/default"` default model resolution (while keeping the fork's existing `research`/`general` filtering).
> - Removed stray cross-tool references from `maki-interpreter/src/host.rs`, `plugins/{bash,edit,glob,grep,index,library_help,memory,read,scope,webfetch}/init.lua`, `plugins/index/indexer.lua`, and `plugins/memory/memory_helpers.lua` (updating `plugins/read/init.lua`'s check for `index`'s fallback note, `plugins/memory/tests/spec.lua`, `maki-lua/tests/programmatic_output.rs`, and `maki-lua/tests/snapshots/plugin_host__builtin_plugins_prompt_*.snap`), added `the_model_only_reads_about_tools_it_gets` in `maki-lua/tests/plugin_host.rs` (including `"powershell"` in `TOOL_ONLY_WORDS`), and regenerated docs via `just gen-docs` (`site/docs/content/{lua-api,plugins,tools}/_index.md`).
> - Left deleted `plugins/view_image/init.lua`, fork `plugins/task/{init,runner}.lua`, fork `plugins/batch/init.lua`, and fork `plugins/code_execution/init.lua` unchanged.
>
> Previously, `upstream/main` was synchronized through commit `adef9a57`:
>
> Four of the 5 commits after `9970c2b9` were cherry-picked (`04d7eaf1` ← `993ba38d`, `8c502815` ← `cc71d792`, `1959cdb0` ← `ddfef305`, `a1a62dd0` ← `adef9a57`), followed by a fork test update in `maki-lua/tests/read_policy.rs`:
>
> - **Skipped (1)**:
>   - `c0d34ec9` (`fix(copilot): pick the login model from the live list`): targets Copilot and deleted vendor-specific providers (`anthropic`, `aperture`, `copilot`, `google`, `llama_cpp`, `ollama`, `openai`, `xai`, `zai`) as well as `ModelTier::Medium` / `Model::from_tier_with_policy`, which this fork removed.
> - **Conflict & fork-compatibility resolutions**:
>   - `993ba38d` (`04d7eaf1`): updated `INVALID_TEXT` in fork test `negative_offset_keeps_first_line_validation` (`maki-lua/tests/read_policy.rs`) from `"read error: non-utf8 content; use read_bytes"` to `"read error: not valid UTF-8 text"`.
>   - `adef9a57` (`a1a62dd0`): kept deleted provider auth files (`copilot/auth.rs`, `oauth_loopback.rs`, `openai/auth.rs`, `xai/auth.rs`) removed; kept fork wording in `site/docs/content/headless/_index.md` while adding the output-write and broken-`stream-json`-reader exit code 1 note; kept `MaxWidth` (`src/cli.rs`), `ProjectConfig`/`install_context_ceiling`/`TaskStatusReporter` (`src/cmd/mod.rs`), `fetch_all_models` without `refresh_catalog`/deleted provider imports (`src/cmd/subcmd.rs`), no cost imports (`src/cmd/usage.rs`, `maki-agent/src/types.rs` dropping the unused `maki_storage::eprintln`), `herdr::apply_launch_env()` (`src/main.rs`), and `persist_project_model`/`read_project_model` (`src/setup.rs`); adapted `tests/unread_output.rs` to `protocol = "responses"` and `responses/test-model` (`OPENAI_API_KEY` / `RESPONSES_BASE_URL`); switched fork-only output sites in `src/cmd/herdr_task.rs` (`println`) and `maki-agent/src/herdr/bash.rs` (`eprint`) to `maki_storage` macros.
>
> Previously, `upstream/main` was synchronized through commit `9970c2b9`:
>
> Ten of the 14 commits after `1b895161` were cherry-picked (`7be8dca4` ← `bf0751a6`, `2af73f09` ← `f5e41fd4`, `eb19729e` ← `565ac0db`, `bab37c33` ← `03a90229`, `c32d6b4b` ← `0ba411ba`, `22e9de55` ← `02c44b5d`, `bafba3c8` ← `d90ab782`, `8d09ea0e` ← `1b7cb89b`, `1f78d000` ← `d630be18`, `9e228cb7` ← `9970c2b9`), and `eec50d0c` was applied selectively for `zbus 6.x`, followed by fork-compatibility fixes and `just gen-docs` regeneration of `site/docs/content/{lua-api,plugins}/_index.md`:
>
> - **Skipped (3)**:
>   - `c1ce0bb8` (`fix(mcp): name stopped servers when tool_search finds nothing`): this fork replaced `tool_search` with `code_execution` external libraries (`5b5dae02`) and removed `run_tool_search` and its tests.
>   - `97cf1b32` (`fix(copilot): update the model table and defaults to the current catalog`): this fork removed Copilot and all other vendor-specific providers.
>   - `49a9210c` (`fix(plugins): code_execution says re has no subn`): Monty/Python-specific, whereas this fork replaced Monty with QuickJS-NG (JavaScript).
> - **Dependency update (`eec50d0c`)**:
>   - Updated `zbus` (`6.9.0` → `6.11.0`), `zbus_macros` (`6.9.0` → `6.11.1`), `zbus_utils` (`6.2.0` → `6.2.2`), `zocket` (`0.2.2` → `0.3.0`), and `zruntime` (`0.2.5` → `0.3.1`) in `Cargo.lock` without re-adding `zbus 5.x` (not used on this fork).
> - **Conflict & fork-compatibility resolutions**:
>   - `bf0751a6` (`7be8dca4`): kept `task_id` / `record_round` and `legacy_rows_keep_only_token_counts_when_rewritten` (no cost fields) in `maki-storage/src/usage.rs` alongside `WRITES` and `flush()`; kept `record_round(..., Some(TASK))` in `maki-agent/src/types.rs` (`#[tokio::test]` + `flush().await`); kept `#[cfg(feature = "otel")]` around `maki_otel::shutdown` in `src/main.rs` while making `exit` async and importing `std::time::Duration` unconditionally; updated fork tests `worker_receipt_updates_parent_without_recording_rounds_twice` (`src/cmd/herdr_task.rs`, `#[tokio::test]` + `flush().await`) and `a_task_child_compacts_a_request_without_a_defer` (`maki-agent/src/agent/run.rs`, `flush().await`).
>   - `f5e41fd4` (`2af73f09`): kept `maki-providers/src/model.rs` without cost/tier methods and `maki-ui/src/components/usage_modal.rs` with the fork's single-provider quota layout (which already calls `ctx.model.provider_display_name()`); adapted `display_name_tests` in `maki-providers/src/spec.rs` to `responses` / `"Responses API"`.
>   - `565ac0db` (`eb19729e`): omitted `catalog_provider_if_available` / `catalog_providers` / `ProviderData` / deleted auth imports from `maki-providers/src/spec.rs`, `maki-ui/src/components/login_picker.rs`, and `src/cmd/subcmd.rs`; added `maki_config::providers::builtin_provider(slug)` fallback to `ProviderRegistry::display_name` (fixing `enter_on_a_keyless_provider_row_opens_its_login`); kept `maki-ui/src/components/usage_modal.rs` single-provider layout; kept `combo::split` and `prefer_model_name` in `maki-ui/src/components/model_picker.rs` using `ProviderRegistry::display_name_or_slug` (matching fork behavior so slugs without a `providers.toml` entry still list under their slug, and dropping `an_unresolvable_slug_lists_no_row`).
>   - `03a90229` (`bab37c33`): kept `plugins/glob/init.lua` returning absolute paths and its fork description (preserving `c04408af`), while adopting `plugins/lib/maki/model_path.lua` and `model_path` in `plugins/grep/init.lua` counts.
>   - `d90ab782` (`bafba3c8`) & `1b7cb89b` (`8d09ea0e`): kept deleted plugins (`mistral`, `openrouter`, `regolo`, `requesty`, `synthetic`, `tensorx`, `view_image`) removed; kept fork requires/constants in `plugins/{code_execution,glob,index,read}/init.lua` and `plugins/task/{picker,runner,tests/spec}.lua`; updated remaining fork-only plugins (`plugins/index/tests/lang/{fsharp,gomod,vue}.lua`, `plugins/library_help/init.lua`, `plugins/powershell/init.lua`, `plugins/scope/init.lua`) and `skill_discovery_respects_compatibility` mock `require` names (`maki-lua/tests/spec.rs`) to `@maki/*`.
>   - Generated docs (`site/docs/content/{lua-api,plugins}/_index.md`) were kept during cherry-pick conflicts and regenerated via `just gen-docs`.
>
> Previously, `upstream/main` was synchronized through commit `1b895161`:
>
> Eleven of the 12 commits after `fe5f0b80` were cherry-picked (`5582d4aa` ← `f2322e97`, `0c454af8` ← `258b0488`, `7c163461` ← `25e80885`, `cc70ee1f` ← `17204945`, `3f3f8b76` ← `beaee3c7`, `7493bff6` ← `68092d0b`, `474dcd72` ← `3739fff7`, `036fbbb7` ← `2df88fc9`, `70ea07ca` ← `750415c2`, `076f52e6` ← `b7c15606`, `26cbf1c5` ← `1b895161`), followed by fork-compatibility fixes and `just gen-docs` regeneration of `site/docs/content/tools/_index.md`:
>
> - **Skipped (1)**:
>   - `337bd52b` (`fix(plugins): code_execution lists more of the modules it can import`): lists Python stdlib modules for Monty, whereas this fork replaced Monty with QuickJS-NG (JavaScript).
> - **Conflict & fork-compatibility resolutions**:
>   - `f2322e97` (`5582d4aa`): kept `inject_toolcall_reason`, `strip_toolcall_reason`, and `toolcall_reason_injected` alongside `normalize_properties` (using `shift_remove("name")` for `preserve_order`) in `maki-agent/src/tools/schema.rs`; kept `BackgroundOnly::from_spec`'s `required` handling (`needs_background = "required"`) in `maki-lua/src/api/tool.rs`; converted `plugins/task/message.lua` (preserving `needs_background` and `toolcall_reason`) and `plugins/task/runner.lua` (preserving `name`, `after`, and `allow_model` without `allow_model_tier`/`allow_background`/`resume`) to ordered array form.
>   - `258b0488` (`0c454af8`): kept `plugins/view_image/init.lua` deleted; converted `plugins/bash/init.lua` (keeping `toolcall_reason`, dropping `description`), `plugins/code_execution/init.lua` (`code`, `vars`, `timeout` with fork descriptions), `plugins/grep/init.lua` (keeping `glob` and `exclude_lines` with `include`/`exclude` aliases), `plugins/index/init.lua` (keeping `"File or directory path"`), and `plugins/task/runner.lua` to ordered array form.
>   - `25e80885` (`7c163461`): kept `GREP_REGEX_HINT` and fork grep tests alongside the new `grep_count_*` tests (adapting `grep_count_default_limit_spares_scripts` to QuickJS `script(...)` and resolving leftover conflict markers) in `maki-lua/tests/programmatic_output.rs`.
>   - `beaee3c7` (`3f3f8b76`): kept `stub.name`/`stub.description` in `adopt_session` and `turn.usage.format()` (no cost) in `maki-lua/src/api/agent.rs`; kept `remember_end`/`session_end`, codename lookup via `real_id` in `begin_model_stop` (keying `waiters` by `(target.session, real_id.clone())` and calling `self.stop(chat, &real_id, Cutter::Parent)`), and `None` end arg on `abandon` in `maki-lua/src/background.rs` (adding `BegunModelStop` for `clippy::type_complexity` and updating fork test call sites in `background.rs`, `batch_policy.rs`, and `background_task.rs`); kept `ctx.set_nested(nested)` in `maki-lua/src/runtime.rs`; kept fork `batch_policy.rs` and `task_policy.rs` tests; updated `a_retired_moved_call_reports_its_end_quietly` to expect `EndReason::Stopped(Cutter::User)` matching fork `retire()`.
>   - `68092d0b` (`7493bff6`): kept `herdr` import and `job.herdr_cancel` early return before calling `sigkill_process_group(job.pid)` in `maki-lua/src/jobs.rs`.
>   - `3739fff7` (`474dcd72`): kept `McpModuleInfo` and `maki_config` imports in `maki-lua/src/api/tool.rs` and `HostPrompt` in `maki-lua/tests/plugin_host.rs` (dropping unused `tool_dispatch`).
>   - `2df88fc9` (`036fbbb7`): kept `apply_reasoning_effort` and `wake` parameter on `land_mailbox` while adding `if self.cancel.is_cancelled() { return Ok(()); }` and returning `Err(AgentError::Cancelled)` instead of `Ok(DoneReason::Dropped)` when an empty wake run is cancelled in `maki-agent/src/agent/run.rs`; kept `batch`, `peek()`, `has_wake()`, and `changed()` alongside `claim_wake() -> bool` and `give_back_wake()` in `maki-agent/src/live_session.rs`; kept `displayed` in `maki-ui/src/agent/tests/background_e2e.rs`; updated fork callers (`headless.rs`, `herdr/recovery.rs`, `maki-lua/src/api/herdr.rs`, `maki-lua/src/background.rs`, `maki-lua/tests/background_task.rs`) to `assert!(claim_wake())` + `drain()`, and updated `refresh_inbox_shows_waiting_notices_until_a_run_reads_them` (`maki-ui/src/app/tests.rs`) to call `mailbox.drain()`.
>   - `750415c2` (`70ea07ca`): kept `Serialize` derive on `Effect` alongside `ScopeSet::read` in `maki-config/src/lib.rs`, `load_permissions(project)` with `warnings.extend(config.permissions.faults.iter().cloned())` in `src/cmd/mod.rs`, and `MODELS` + `responses/test-model` + `OPENAI_API_KEY`/`RESPONSES_BASE_URL` in `tests/print_exit_code.rs`.
>   - `b7c15606` (`076f52e6`): kept `SessionPermissions` / `Publisher` / `parent_permissions` and `if answer.is_allow() { recheck(&s2)?; }` alongside `saved_allows` in `maki-agent/src/permissions.rs` (removing `saved_allows` on `remove_session_rule` alongside `session.changed()`), kept `install_context_ceiling` and `MaxWidth` in `src/cmd/tui.rs` (dropping stale `&ProjectConfig::discover(...)` arg in `cli_max_width_overrides_ui_config`), and removed unused imports (`AtomicBool`/`Ordering`, `ImageMediaType`/`ImageSource`, duplicate `TaskEnd`).
>
> Previously, `upstream/main` was synchronized through commit `fe5f0b80`:
>
> Both commits after `6dacf130` were integrated:
>
> - `596b1071` (`chore(deps): update zbus to 6.9.0 and 5.19.1`, fixing RUSTSEC-2026-0724): updated `zbus` (`6.5.0` → `6.9.0`), `zbus_macros` (`6.5.0` → `6.9.0`), `zbus_utils` (`6.1.0` → `6.2.0`), `zruntime` (`0.2.4` → `0.2.5`), and added `zocket` `0.2.2` in `Cargo.lock` without touching unrelated dependencies or re-adding `zbus 5.x` (not used on this fork).
> - `fe5f0b80` (`chore(deps): update dependency ruff to v0.17.8`): bumped `RUFF_VERSION` in `.github/workflows/python.yml` while keeping the fork's `workflow_dispatch` trigger.
>
> Previously, `upstream/main` was synchronized through commit `6dacf130`:
>
> The single commit after `7fa6d035` (`6dacf130`: `fix(agent): do not drop an owed compaction when the gauge dips`) was cherry-picked. Conflict and fork-compatibility resolutions:
>
> - `maki-providers/src/tokens.rs`: updated fork's `clear_defer()` to reset `self.deferred_under = None` and updated its `recount()` doc comment to reference `deferred_under`.
> - `maki-agent/src/agent/run.rs`: kept `try_auto_compact` returning `Result<bool, AgentError>` (`info!(context_size, owed, "auto-compacting"); self.compact_now(CompactTrigger::Auto).await`) and preserved `self.defer_nudges.push(self.history.len())` and `self.gauge.append(self.history.take_unaccounted())` in `compact_now`, passing `usable = compaction::usable(&self.model, &self.config)` to `trigger.defer`.
>
> Previously, `upstream/main` was synchronized through commit `7fa6d035` (`v0.8.3`):
>
> Forty-eight of the 66 commits after `cb1510fa` were cherry-picked (`533258a4`, `186bbf00`, `ca669bd1`, `a9059747`, `e95310d1`, `d7df8a84`, `fb05fd6e`, `8053fd48`, `7bbd842d`, `d2812a33`, `5c7b061c`, `0f26d286`, `7da2d6c6`, `402e56d9`, `51264640`, `93bda0fe`, `59f663f1`, `6557a30d`, `5005b2d4`, `f7c0e356`, `62412576`, `09d0eec0`, `8e9f832b`, `4568d741`, `fffa1792`, `758dfe5e`, `e7f06a64`, `cd416cf7`, `af11e6e5`, `e03bc629`, `ece8d8b5`, `859dc757`, `f7ce4cf5`, `c3f15fde`, `a77e8c43`, `2f339ecd`, `ded3c393`, `dd5d4600`, `96928a90`, `1606bb93`, `55f1f067`, `cff7415a`, `40d61e64`, `a74c0c98`, `8c1f358c`, `0f60a657`, `d04472e0`, `41695119`), and `7fa6d035` (`update to 0.8.3`) was applied to `Cargo.toml` and `Cargo.lock`, followed by fork-compatibility fixes:
>
> - **Skipped (17)**:
>   - `33ea4964`: targets deleted `maki-lua/src/api/card.rs`, `plugins/task/runner.lua`, and removed `Model::subagent_label` (this fork keeps codename `plugins/task/` and `plugins/batch/` and full model row annotations).
>   - `9376bc8f`: duplicates `origin/main`'s `TurnTiming` / `timing` field on `TurnCompleteEvent` and re-references `cost` (removed in `70d72ed1`).
>   - `2df14844`, `59833edb`, `c4e596fc`, `e3163880`: live chat `fork = id` subagent feature and its fork-only follow-ups (conflicts heavily with `origin/main`'s `History`/`frame.rs` changes, `ToolDeferral` removal, and Herdr/codename customizations in `maki-lua/src/api/agent.rs`).
>   - `cbdab9b0`: updates deleted `plugins/synthetic/` and goldens.
>   - `9758cffd`, `3e179e9a`: targets deleted `maki-providers/src/providers/openai_compat.rs` and custom chat-completions effort retry (this fork keeps Responses-only provider consolidation).
>   - `e08482b6`: depends on skipped `0908b729` (`provider.models` / `maki_config::model_entry` / `provider_entry`).
>   - `bbc5f0c6`: Gemini recitation handling in deleted `maki-providers/src/providers/google.rs`.
>   - `c5fa4d0c`: OpenCode Console BYOK models in deleted `catalog.rs` and `opencode.rs`.
>   - `330089eb`: requires `offset` on `read` (contradicts fork's `read` behavior where `offset` defaults to `1` and large files without slice ranges are elided via `index`/head preview).
>   - `38a40d9f`: folded bash child header in `plugins/batch/init.lua` (this fork keeps its own `plugins/batch/init.lua` without child folding).
>   - `cfca57d7`: updates deleted `plugins/openrouter/` and goldens.
>   - `df1a27f1`: ignores output limit of 0 in deleted `maki-providers/src/providers/openai_compat.rs`.
>   - `561b199b`: broad upstream 0.8.2→0.8.3 docs rewrite referencing deleted providers, removed features (`/workflow`, tiers, `provider.models`), and `read` requiring `offset`.
> - **Conflict & fork-compatibility resolutions**:
>   - `533258a4`: updated `gomod_comments_and_empty` in `plugins/index/tests/lang/gomod.lua` to expect `indexer.NO_ENTRIES_NOTE .. "\n"`.
>   - `186bbf00`: kept `history_picker` in `scroll_surface_at` (`maki-ui/src/app/mod.rs`), `compact_detail` and `ScrollOwner` drag handling in `maki-ui/src/app/mouse.rs`, and `top.saturating_add(u32::from(self.scroll.row))` in `maki-ui/src/components/messages/mod.rs`; added `ScrollOwner::HistoryPicker` and `ScrollOwner::CompactDetail` in `maki-ui/src/components/scrollbar.rs` and wired `scroll_to` in `maki-ui/src/components/history_picker.rs`, `maki-ui/src/components/compact_detail.rs`, and `maki-ui/src/app/mouse.rs`; passed `ScrollOwner::FilePicker` in `maki-ui/src/components/list_picker.rs` test; updated `refresh_keeps_the_model_a_scrollbar_drag_landed_on` in `maki-ui/src/components/model_picker.rs` to press `$` (fork compaction shortcut).
>   - `fb05fd6e`: kept `terminal_image::init(...)` alongside `terminal::detect_ctrl_h()` in `maki-ui/src/lib.rs`, and imported `KeyCode`/`KeyModifiers` in `maki-ui/src/event_loop.rs`.
>   - `8053fd48`: kept `json5`, `jsonschema = "0.60"`, and `jiff = "0.2"` while dropping `jsonrepair` from `Cargo.toml`, `maki-agent/Cargo.toml`, and `Cargo.lock`.
>   - `7bbd842d`: preserved `origin/main`'s `token_continuations` (from `dde42157`) and removed `self.ledger.exhausted()` (from `70d72ed1`) while adopting `CONTINUE_PROMPT` / `is_continue_prompt` and `final_answer` (omitting upstream `unsettled_receipts`, `requests_carry_the_configured_thinking_display`, and `spent_budget_stops_before_the_next_request`). Kept `max_continuation_turns` description aligned with `token_continuations` in `maki-config/src/lib.rs` and `site/docs/content/configuration/_index.md`.
>   - `5c7b061c` & `758dfe5e`: dropped deleted `oauth_loopback.rs`, `openai/auth.rs`, and `xai/auth.rs`; kept `maki-agent/src/mcp/oauth/` and `maki-providers/src/browser.rs`.
>   - `0f26d286`: threaded `Option<StdinWriter>` through `JobStore::start_local` in `maki-lua/src/jobs.rs`, keeping `stdin: None` for Herdr jobs.
>   - `7da2d6c6`: kept `target_file` checking `project_config.is_trusted()` in `maki-config/src/lib.rs` so delegated trusted projects can still save explicit permission answers to `.maki/permissions.toml`, and dropped unused `MutexGuard` import.
>   - `93bda0fe`: kept `DEFAULT_QUESTION_TITLE` alongside `OTHER_SUFFIX`/`OTHER_TITLE` and all test assertions in `maki-acp/src/elicitation.rs`.
>   - `59f663f1`: kept `[features] otel` alongside `[target.'cfg(unix)'.dev-dependencies] tui-test-rs` in `Cargo.toml` (regenerated `Cargo.lock` minimally), and updated `tests/tui.rs` to route `/v1/models` and `/v1/responses` against `responses/test-model`.
>   - `6557a30d` & `2f339ecd`: preserved zero-arg `check = ||` closure style in `maki-agent/src/permissions.rs` with `&deny_refs`, and added `deny_scopes: Vec::new()` in the `permissions.rs` test struct literal.
>   - `5005b2d4`: kept `#[cfg(not(windows))]` on keyboard enhancement flag imports in `maki-ui/src/terminal.rs`.
>   - `f7c0e356`: kept `index_normalizes_relative_and_tilde_paths_via_abspath` in `maki-lua/tests/plugin_host.rs`.
>   - `09d0eec0`: applied the headless double-counting fix in `src/cmd/usage.rs` without `cost`/`past_paid` fields or cost tests (removed in `70d72ed1`), summing `total_claimed` directly for `unclaimed`.
>   - `e7f06a64`: kept fork's `START_FRESH`/`START_RESUME`/`START_CONTINUE` constants in `src/resume.rs` and updated `src/snapshots/maki__cli__tests__maki.snap` and `maki__cli__tests__maki_usage.snap` for fork's `usage --by task` wording.
>   - `cd416cf7`: kept `program_state_of` and `program_state_cases` alongside `select_program_resume` in `maki-ui/src/event_loop.rs`, and kept `TaskEnd` and `clear_status_on_drop` alongside `AgentConfig` and `PROGRAM_RESUME_TOKEN` in `maki-ui/src/terminal.rs`.
>   - `af11e6e5`: kept fork's `compact_keeps_recent_rules_once_and_releases_evicted_paths` and `Scope` imports alongside `StoredSession` in `maki-agent/src/agent/compaction.rs`.
>   - `ece8d8b5`: preserved fork's `Audio` duration token estimate (`AUDIO_MS_PER_TOKEN`), `recount` (using `self.ratio()`), `clear_defer`, and `ReasoningEffort` (omitting skipped `EncryptedReasoning`) in `maki-providers/src/tokens.rs`; kept `warm_catalog`/`refresh_catalog` in `maki-providers/src/lib.rs`; kept `#[cfg(feature = "otel")] emit_api_request` and `TurnTiming` in `maki-agent/src/agent/streaming.rs`; updated `gauge.record(..., 0, 0)` in `run.rs` and `tool_round_recounts_only_after_folding` to match the learned ratio; updated `ContentBlock::Thinking` / `MessageContent` test literals in `maki-providers/src/tokens.rs`.
>   - `859dc757`: kept `accounted_len` alongside `prompt_start` in `maki-agent/src/agent/history.rs`; kept `drop_carried` filtering via `is_dropped_carried` inside `rebuilt_start` and updated all `rebuild_history` calls in `maki-agent/src/agent/compaction.rs`.
>   - `c3f15fde`: kept `self.scrollbar_drag = None;` ahead of `compact_detail` handling in `maki-ui/src/app/mouse.rs`.
>   - `1606bb93`: kept `SCROLL_TO_BOTTOM_CHAR` alongside `FILL_CHARS` in `maki-ui/src/components/messages/mod.rs`, and used `SegmentFrame::Inset.inner_width(WIDE - 1)` in `a_row_painted_wide_takes_one_row_when_narrow` (`maki-ui/src/components/messages/tests.rs`).
>   - `cff7415a`: preserved `RunTotals { usage: *usage }` (no cost fields) and `TurnCompleteEvent { timing: Default::default(), .. }` in `src/sdk_mode.rs`, and added `has_open_scope: false` to `AgentEvent::CompactionDone`.
>   - `a74c0c98`: kept fork's `spine`/`tool_retry_prompt` exports alongside `asks_to_go_on` in `maki-agent/src/agent/mod.rs`, `maki-agent/src/lib.rs`, and `maki-lua/src/api/agent.rs`, and converted `Vec<ContentBlock>` with `.into()` in the `agent.rs` test helper.
>
> Previously, `upstream/main` was synchronized through commit `cb1510fa`:
>
> Twenty-nine of the 40 commits after `8b8c60ed` were cherry-picked (`8a3c6937`, `163e840c`, `13e781b9`, `3a135e53`, `ac23fd3b`, `81c484dc`, `f3025328`, `22e6332b`, `1c88ea42`, `9fb10c97`, `cb2c0cdf`, `755c3e5b`, `d4ecc11f`, `337cfac7`, `3460aea5`, `b8cf3e1f`, `c836ed0d`, `d18a32a1`, `b190ad38`, `888f483b`, `b9944ebd`, `2b383cc7`, `616e4a25`, `ac10d5f6`, `fa22bcfb`, `12dbf025`, `3e344d35`, `492fb137`, `b4e02399`) and two (`d300b637`, `7a8beecc`) were selectively applied for fork-compatible changes, followed by fork-compatibility fixes:
>
> - **Skipped (9)**:
>   - `e8e02007`: drops generic guideline lines from `AGENTS.md` (kept fork guidelines).
>   - `db3fd70c`: discovers llama.cpp models with partial metadata in deleted `maki-providers/src/providers/local.rs`.
>   - `8fd968fe`: sends reasoning effort for custom OpenAI chat-completions models (this fork keeps Responses-only provider consolidation).
>   - `ac07e412`: remembers refused thinking fields per field/value in deleted `maki-providers/src/providers/openai_compat.rs` and `custom.rs`.
>   - `058edd35`: reads NVIDIA Dynamo `context_window` in deleted `maki-providers/src/providers/openai_compat.rs` (`maki-providers/src/providers/responses.rs` already reads `context_window`).
>   - `1d7c4f92`, `d6a43ff2`, `b5cfd41e`: adds `ContentBlock::EncryptedReasoning` with provider/model scoping across deleted `anthropic/*`, `google.rs`, `openai/responses.rs`, `openai_compat.rs`, `copilot/mod.rs`, `local.rs`, `openai/platform.rs`, and `xai/platform.rs` (this fork keeps consolidated Responses-only provider with `previous_response_id` stateful replay and plaintext `replay_reasoning`).
>   - `cb1510fa`: passes `replay_reasoning` in the `b4e02399` test added in deleted `maki-providers/src/providers/openai/responses.rs`.
> - **Conflict & fork-compatibility resolutions**:
>   - `163e840c`: kept `#[cfg(feature = "otel")]` on `maki_otel::shutdown` inside `crate::exit(code)` in `src/main.rs` and preserved `maki_agent::herdr::apply_launch_env()` at startup.
>   - `d300b637`: selectively applied `tool_input` (`null` -> `{}`) deserialization and test in `maki-providers/src/types.rs`; skipped deleted `anthropic/*` and `google.rs`.
>   - `13e781b9`: dropped deleted `maki-lua/src/api/card.rs` and `maki-lua/tests/provider_replay/main.rs`; allowed `clippy::disallowed_methods` for fork `try_recv` sites in `maki-acp/src/server.rs`, `maki-ui/src/herdr_task.rs`, and `maki-lua/tests/background_task.rs`.
>   - `7a8beecc`: dropped deleted `aperture.rs`, `copilot/auth.rs`, `local.rs`, `openai/auth.rs`, and `xai/auth.rs`, and bumped `VARIANT_COUNT` to `16` in `maki-providers/src/error.rs` (preserving `PreviousResponseNotFound` and `SystemSleep`).
>   - `3a135e53`: kept `section_with_tools`, `INPUT_MODALITIES`, and `default_tool_usage` in `maki-agent/src/prompt.rs`.
>   - `81c484dc`: kept `HC_TERMINAL_SOCKET_VAR` dual-write detection alongside `clipboard_may_be_remote` / `REX_TERM_PROGRAM` in `maki-ui/src/terminal.rs`.
>   - `3460aea5`: kept the fork's `Fork maintenance` section in `AGENTS.md`.
>   - `c836ed0d`: kept `clear_area` alongside `Dirty, Watch` in `maki-ui/src/components/command.rs`.
>   - `b190ad38`: kept `#[cfg(feature = "otel")]` on `use std::time::Duration;` alongside `use std::env;` in `src/main.rs`, and updated `tests/resume_token.rs` and `tests/print_exit_code.rs` to route `/v1/models` and `/v1/responses` against the `responses/test-model` provider.
>   - `616e4a25`: kept `index_normalizes_relative_and_tilde_paths_via_abspath` alongside `a_timer_fires_on_a_headless_host` in `maki-lua/tests/plugin_host.rs`.
>   - `ac10d5f6`: adapted `write_is_exact` / `write_tool_call_is_exact` to QuickJS `fs.writeFileSync` / `await write(...)` in `maki-lua/tests/code_execution_policy.rs`, and kept `RequestTools` alongside `ToolOutputMode` in `maki-lua/tests/plugin_host.rs`.
>   - `fa22bcfb`: kept `inject_toolcall_reason`, `strip_toolcall_reason`, and `toolcall_reason_injected` in `maki-agent/src/tools/schema.rs`.
>   - `12dbf025`: kept `"rex" => Some(ProtocolType::Kitty)` in `maki-ui/src/terminal.rs`, updated `rex_terminal` and `rex_pane_may_belong_to_a_remote_server` expectations to `(Some(ProtocolType::Kitty), ClipboardRoute::NativeAndOsc52)`, and kept fork's `CELL_SIZE` / `MermaidTheme` implementation in `maki-ui/src/terminal_image.rs` (dropping redundant `invalidate_if_font_changed` from `maki-ui/src/event_loop.rs`).
>   - `3e344d35`: preserved `instruction_budget` / `OMITTED_INSTRUCTIONS` restoration in `rebuild_history` and `ReasoningEffort` setup in `compact_history_carries_the_tail_past_the_summary`, and passed `&AgentConfig::default()` to remaining `summarize_history` calls in `maki-agent/src/agent/compaction.rs`.
>   - `492fb137`: kept `MAX_UNDELIVERED` / `REPETITION_*` and `SpineState` gauge recount in `maki-agent/src/agent/run.rs`, recomputed `has_text`/`has_tools` after clearing a refused reply, dropped deleted `google.rs` / `openai/responses.rs`, and adapted `incomplete_reason` + `parse_sse_content_filter_is_a_refusal` into `maki-providers/src/providers/responses.rs`.
>   - `b4e02399`: preserved fork constants (`TOOL_*`, `REPETITION_*`, `NonLoginError`) and `VARIANT_COUNT = 16` in `maki-providers/src/error.rs`, dropped deleted `openai/responses.rs`, and marked both HTTP and SSE errors in `post_responses` with `AgentError::without_output_cap` in `maki-providers/src/providers/responses.rs`.
>
> Previously, `upstream/main` was synchronized through commit `8b8c60ed`:
>
> Three of the 8 commits after `72c093ae` were cherry-picked (`2abbe725`, `6ec67ca2`, `8b8c60ed`) and one (`7671071e`) was selectively applied for fork-compatible changes, followed by fork-compatibility fixes:
>
> - **Skipped (4)**:
>   - `814f7058`: drops non-text output rows in deleted `maki-providers/src/providers/openai_compat.rs` (this fork keeps Responses-only provider consolidation).
>   - `af685fa5`: reads LiteLLM `max_input_tokens`/`max_output_tokens` in deleted `maki-providers/src/providers/openai_compat.rs` (`maki-providers/src/providers/responses.rs` already reads both fields).
>   - `0908b729`: adds `provider.models` thinking/context-window config table and changes session thinking seeding/switch precedence and `SessionMeta` (conflicts with this fork's per-project model/thinking memory in `read_project_model_thinking` / `update_model_with_thinking`).
>   - `3499680f`: adds `allow_model_tier = false` for subagent model tiers (this fork removed the tier system in `b6990c61`).
> - **Conflict & selective resolutions**:
>   - `2abbe725`: kept `self.ui_area(area)` / `ui: Rect`, `inbox_height` / `inbox_area`, `self.compact_detail.view(...)`, and `show_cost` / `usage_by_model()` in `maki-ui/src/app/view.rs`, and migrated `max_width_constrains_and_centers_layout` in `maki-ui/src/app/tests.rs` from `layout_geometry` to `compute_layout`.
>   - `7671071e`: selectively applied the clearer `background` description to `plugins/bash/init.lua` (keeping `Omit timeout for the configured default.`) and `site/docs/content/tools/_index.md`; skipped `plugins/task/runner.lua` because this fork forces background execution and removed `background` from `task`.
>   - `8b8c60ed`: kept fork `SESSION_SPEC` / `COMBO_SUB_SPEC` / `COMBO_SPEC`, omitted `checkpoint` doc lines and the `0908b729`-only `a_child_with_no_level_takes_its_own_models_entry` test, and read `state.inner.lock().await.params.model.clone()` (no `.run` wrapper) in `maki-lua/src/api/agent.rs`.
>
> Previously, `upstream/main` was synchronized through commit `72c093ae`:
>
> Fourteen of the 15 commits after `caab1582` were cherry-picked (`06053c23`, `59139ab3`, `582a61f8`, `78712dcf`, `05fbcdba`, `d4012116`, `8f116f65`, `1a66a2f2`, `ded615cc`, `6f11c698`, `6196f4a4`, `126d7374`, `85e657fb`, `72c093ae`), followed by fork-compatibility fixes:
>
> - **Skipped (1)**:
>   - `3c495109`: folds repeated model and tier override tests in `maki-providers/src/model.rs` and `maki-providers/src/model_registry.rs` (this fork removed the model tier system and consolidated providers onto OpenAI Responses).
> - **Conflict & fork-compatibility resolutions**:
>   - `582a61f8`: kept `adapt_media_for_model` / `refuse_sent_media` / `accept_sent_media`, fork `thinking_serde_omits_empty_tokens` (checking `duration_ms`), and `thinking_without_duration_reads_back_as_none` in `maki-providers/src/types.rs`, and updated `user_with(vec![png_block(32)])` in the audio recovery test.
>   - `78712dcf`: kept `fetch_all_models_cached` in `maki-acp/src/server.rs`, kept fork `maki-providers/src/providers/codec.rs` (without `OpenAiWire` / `serialize_dialect`), and kept `fetch_all_models` without `refresh_catalog()` in `src/cmd/subcmd.rs`.
>   - `05fbcdba`: preserved the fork's `has_live_models` / `discovery_complete` branch in `maki-providers/src/provider.rs` while forwarding unknown custom slugs to `custom::discover_entry`, adapted `discover_entry` / `remember_listing` in `maki-providers/src/providers/custom.rs` without `def.protocol` or `overlay_declared_tiers`, and adapted `headless_session_lists_a_custom_entry_that_asks` to use `isolated_home` and `set_override`.
>   - `d4012116`: kept `PlanFormAction::Refine` alongside `PlanFormAction::OpenEditor => self.run_builtin(BuiltinAction::PlanEditor)` in `maki-ui/src/app/plan_form.rs`.
>   - `8f116f65`: kept `chat.description = sa.description;` after `self.new_chat(...)` in `maki-ui/src/app/session.rs`.
>   - `1a66a2f2`: kept fork's QuickJS `console.log('a'); console.log('b')` inside `run_handler` in `maki-lua/tests/plugin_host.rs`.
>   - `6f11c698`: switched conflict hunks to `tool_start(...)` (which already sets `raw_input: None`) and passed `AGENT_ERROR_MSG` to `agent_error(...)` in `retry_then_error_clears_each_attempts_pending_tool` in `maki-ui/src/app/tests.rs`.
>   - `6196f4a4`: dropped duplicate `fast_restored_from_session_meta` / `fast_normalized_off_when_restored_onto_ineligible_model` (already covered in `maki-ui/src/app/session_state.rs`).
>   - `126d7374`: kept `compact_tools: bool` alongside the new `clock_format: ClockFormat` parameter on `history_to_display` in `maki-ui/src/chat.rs`, `maki-ui/src/app/session.rs`, and `maki-ui/src/app/tests.rs`; removed duplicate `Timestamp` import in `maki-ui/src/chat.rs`; updated remaining fork `history_to_display` test calls to pass `ClockFormat::Hour24`; and kept `jiff = "0.2"` `to_zoned` in `maki-ui/src/components/tool_display.rs`.
>
> Previously, `upstream/main` was synchronized through commit `caab1582`:
>
> Forty-two of the 59 commits after `d3c5768e` were cherry-picked (`b171bb75`, `9b2bbdba`, `09598669` (`v0.8.2`), `4b4498aa`, `5d9a8362`, `aa5b7f99`, `5d985afb`, `2bfb5623`, `3d719b62`, `ee04feb6`, `0362b805`, `0af9526e`, `84d3eed5`, `7b82a3f1`, `5da08c10`, `ccb90d22`, `a8563842`, `8f7dd32b`, `5a5eb2b2`, `328d21c9`, `9e79759b`, `4d763186`, `a4b2115c`, `93099ad1`, `8fdcf07d`, `f1e03200`, `a1ad2f11`, `3ff08094`, `8f03bb8d`, `d835e47a`, `1f496279`, `092a1e77`, `ad7a19ce`, `0195b5d7`, `aff5065e`, `27a1fc92`, `a0c4a2d4`, `c4bf60f7`, `fbeedac4`, `0d1eeb36`, `2b1597cf`, `caab1582`), followed by fork-compatibility fixes:
>
> - **Skipped (17)**:
>   - `4c10722c`, `ede89a84`, `94877ae6`, `e6c3da8f`, `ec296eb6`, `9dcede74`, `dd3febef`, `c2e698de`, `f511dc99`: Provider refactors targeting deleted providers, unused `OpenAiCompatConfig`, or `#[allow(dead_code)]` `urlenc` (this fork keeps Responses-only provider consolidation).
>   - `937ea1e3`, `2c7a87fc`, `3ce305f6`, `59aa1c1a`, `131901ff`, `57a3298a`: Subagent checkpoint/resume (this fork forces background execution on `task` without checkpoint/resume).
>   - `211f54e6`, `8c2081ce`: UI refactors conflicting heavily with fork customizations (`compact_tools`/`ToolGroup`/`is_scope_tool`, MCP `modules`, and single-provider quota layout).
> - **Conflict & fork-compatibility resolutions**:
>   - `b171bb75` & `4d763186` (`maki usage` CLI & per-round ledger): kept `jiff = "0.2"` by switching `to_zoned_datetime` to `to_zoned` in `src/cmd/usage.rs`, added `rekey_bare_usage` in `maki-storage/src/sessions.rs` for `scan_usage_jsonl`, and updated the two priced-model tests in `src/cmd/usage.rs` to configure a priced model via an isolated `providers.toml` instead of the removed `anthropic` provider.
>   - `9b2bbdba`: preserved `pending_background` settlement and `crate::herdr::persist_session` in `maki-agent/src/session.rs`, `usage_by_model` and `StoredSubagent.description` in `maki-storage/src/sessions.rs`, `pending_background` settlement in `maki-ui/src/app/session.rs`, `backfill_assistant_from_history` in `maki-ui/src/chat.rs`, and added `parent_call: None` in `maki-ui/src/app/tests.rs`.
>   - `5d9a8362`: kept `Option<Function>` `click_fn` in `maki-lua/src/api/ui/buf.rs` without `ClickHandlers` (live subagent cards remain skipped), and imported `click_fn` under `#[cfg(test)]` in `maki-lua/src/runtime.rs`.
>   - `3d719b62` & `ee04feb6`: kept `StyleToken::MathBar`, `StyleToken::Math`, and `CustomProgramStatus` in `maki-lua/src/api/ui/mod.rs`.
>   - `0362b805` & `ccb90d22`: preserved `timeout: None` in `maki-lua/src/api/tool.rs` test literals and restored `stale_read_check` parsing and `ToolMeta` field in the inlined `register_tool` closure.
>   - `a8563842`, `8f7dd32b`, & `328d21c9`: kept `mcp_js_names` alongside `manifest_keys`, `maki.model.pick` (simplified with `try_pair!`, retaining `err_pair`), `(*agent_ctx.tool_filter).clone()`, `worker_output` / `is_worker` in `maki-lua/src/api/agent.rs`, and `Vec` `fns` in `maki-lua/src/api/interpreter.rs`.
>   - `9e79759b`: kept `persist_project_model` in `maki-ui/src/event_loop.rs`.
>   - `93099ad1`: kept fork `/fast` Responses wording, omitted `/workflow`, and kept `compatibility.claude`/`compatibility.all` note in `maki-docgen/src/gen_commands.rs` `GUIDE`.
>   - `8fdcf07d`: kept `responses/{model_id}` in `src/sdk_mode.rs` `resolve_model_spec`.
>   - `aff5065e`, `a0c4a2d4`, `c4bf60f7`: kept `#[cfg(any(feature = "otel", test))]` on `changed_lines` and gated `DIFF_TIMEOUT` with `#[cfg(feature = "otel")]` in `maki-agent/src/agent/tool_dispatch.rs`, retained fork `status_bar.rs` tests, and restored test-local `TODOWRITE_TOOL_NAME` in `maki-agent/src/agent/run.rs`.
>   - `fbeedac4`: kept `restored.usage_by_model()` / `restored.meta` / `restored.token_usage` in `maki-acp/src/server.rs` and `gauge_usage_update` in `maki-acp/src/translate.rs`.
>
> Previously, `upstream/main` was synchronized through commit `d3c5768e`:
>
> Five of the 15 commits after `942eb56e` were cherry-picked (`20fbc82a`, `683ef519`, `697b25e4`, `603d9dd5`, `2ae704de`) and one (`d3c5768e`) was selectively applied for fork-compatible changes:
>
> - **Skipped**:
>   - `74b75b69`, `534a5438`: Upstream `update to 0.8.1` and its revert (superseded by `683ef519`).
>   - `31081524`, `f706e887`, `bd9bdf61`: Live card click/progress refactors touching `maki-lua/src/api/card.rs` (live subagent cards remain skipped in this fork).
>   - `20d4f9c3`, `cf7f45af`, `b4ad6a69`, `8bcfed50`: GPT-6.3 Astra 1M plan window changes in deleted `maki-providers/src/providers/openai/platform.rs` (this fork keeps Responses-only provider consolidation).
> - **Conflict & selective resolutions**:
>   - `20fbc82a`: preserved the fork's concise wording in `maki-agent/src/prompts/system_conventions.md`, `maki-agent/src/prompts/tests/system.md`, and `maki-lua/tests/snapshots/plugin_host__builtin_plugins_prompt_system.snap` while scoping the force-push ban to the default branch, allowing user override, and requiring `--force-with-lease --force-if-includes`.
>   - `683ef519`: bumped `[workspace.package].version` to `0.8.1` in `Cargo.toml` and updated only the 16 workspace crate versions in `Cargo.lock`.
>   - `d3c5768e`: applied `maki-providers/src/providers/mod.rs` (`parse_tool_input` rejects non-object JSON such as `null`/`[]`/strings, also protecting `ResponsesProvider`); deleted `maki-providers/src/providers/anthropic/mod.rs` stayed removed.
>
> Previously, `upstream/main` was synchronized through commit `942eb56e`:
>
> Five of the 11 commits after `c9191d47` were cherry-picked (`5befed4e`, `324b1095`, `e44e2381`, `d9624d15`, `fec6d977`) and one (`b4925ec0`) was selectively applied for fork-compatible changes:
>
> - **Skipped**:
>   - `e1616856`, `38799192`, `a75cadb2`: Upstream `plugins/task/init.lua` and `maki-lua/tests/task_policy.rs` checkpoint/resume fixes (this fork forces background execution on `task` without checkpoint/resume and uses its own `result_body` restore).
>   - `b8cb9a43`: Upstream folding `plugins/batch/init.lua` child `open` state persistence (this fork keeps its own `plugins/batch/init.lua` without child folding/open state).
>   - `b4925ec0` (live card parts, `card_header`, `reveal:` typewriter spans, `sess:click_view`, `plugins/task`, `plugins/batch` child rules) and `942eb56e` (`maki-lua/src/api/card.rs`): Live subagent card clickable log and wide-grapheme wrap fix (`maki-lua/src/api/card.rs` stays skipped).
> - **Conflict & selective resolutions**:
>   - `5befed4e` & `324b1095` (`maki-ui/src/event_loop.rs`): kept the fork's `is_resizing()` / `resize_debounce` check alongside the `paint_in` wait and `dirty |= self.handle_wake(wake)?` inside `drain_channels`.
>   - `fec6d977` (`maki-lua/src/runtime.rs`): updated `RECEIPT_TAIL` while keeping `STOP_TOOL` and `RECEIPT_WITHOUT_STOP`.
>   - `b4925ec0`: selectively applied the non-card tool annotations (`EXIT_ANNOTATION` in `plugins/bash/init.lua`, `diff_stat` and `fuzzy_replace.replace` match count in `plugins/edit/edit_helpers.lua`, `plugins/edit/init.lua`, and `plugins/lib/maki/fuzzy_replace.lua`, file count annotation in `plugins/glob/init.lua`, and `TIMED_OUT_ANNOTATION` in `plugins/lib/maki/partial.lua`), plus `ToolView` `footer` support in `plugins/lib/maki/tool_view.lua` and `plugins/lib/tests/spec.lua`, and regenerated `site/docs/content/{lua-api,plugins}/_index.md` via `just gen-docs`.
>
> Previously, `upstream/main` was synchronized through commit `c9191d47`:
>
> Two of the 11 commits after `850810e6` were cherry-picked (`3ec45b74`, `2c51cb76`) and three more (`ec45f09a`, `606a2c16`, `04504769`) were selectively applied for fork-compatible changes:
>
> - **Skipped**:
>   - `8fc74934`, `15314d38`, `023dc257`, `fc79fe2e`, `3783bcf1`: Catalog and OpenCode provider refactorings (`maki-providers/src/providers/catalog.rs` and `opencode.rs` stay removed under this fork's Responses-only provider consolidation).
>   - `606a2c16` (live card, `plugins/task`, `plugins/batch`, `Model::subagent_label`), `04504769` (live card parts), `c9191d47`: Live subagent card redesign and upstream `batch`/`task` status-board rewrites (`maki-lua/src/api/card.rs` stays skipped; this fork keeps forced-background codename `plugins/task/`, `after` dependency gating, custom `plugins/batch/`, and full `subagent.model` row annotations).
> - **Conflict & selective resolutions**:
>   - `3ec45b74` & `2c51cb76`: VS16 emoji `Vs16SafeBackend` workaround (`maki-ui/src/backend.rs`, `terminal.rs`, `present.rs`, `event_loop.rs`, `lib.rs`), keeping fork's `crate::terminal_image::resume()`, Windows `supports_kitty_keyboard()`, and `TerminalGuard::init_for_task` returning `Tui`.
>   - `ec45f09a`: applied only the `ResolvedAuth::access_token` case-insensitive `Bearer` check and test in `maki-providers/src/providers/mod.rs` (keeping `#[allow(dead_code)]`; `xai/platform.rs` stays removed).
>   - `606a2c16` & `04504769`: applied the `FRAME_BUDGET` (60 fps) event-paint cap in `maki-ui/src/event_loop.rs` and `maki-ui/src/repaint.rs` alongside the fork's resize debounce, and applied `Indicator::Moved(Option<(Instant, u64)>)`, `still_mark`, and `Cadence::SPINNER` for moved-row `spinner_lines` in `maki-ui/src/components/tool_display.rs` and `maki-ui/src/components/messages/mod.rs`.
>
> Previously, `upstream/main` was synchronized through commit `850810e6`:
>
> Fifteen of the 25 commits after `fb9969ae` were cherry-picked (`d2d839a9..aa016432`), followed by fork-compatibility test fixes:
>
> - **Skipped**:
>   - `acba3479`, `4d553fea`, `39b5bc15`, `a45ba2ad`, `ecbc636c`, `1e806e43`: Mistral provider updates (`plugins/mistral/` and its goldens stay removed under this fork's Responses-only provider consolidation).
>   - `668bfe45`, `db0b7346`, `629d3c82`: Task checkpoint & resume (`plugins/task/` in this fork forces background execution without a `background` input, requires unique `name` codenames and `after` dependency gating, and supports `herdr-core` out-of-process subagents).
>   - `850810e6`: Live subagent card redesign (`maki-lua/src/api/card.rs` and live subagent cards were previously skipped in `5c88ff34..4abb1592` and `b4dde114..0ea7d7bb`).
> - **Conflict & fork-compatibility resolutions**:
>   - `0229de93` (`a742dceb`): updated `docs_show_the_tested_examples` in `maki-lua/tests/compaction_plugin.rs` to check `[CHECKPOINT, ALWAYS_ON]`.
>   - `7f7ebe1d` (`903416d6`): kept `Upstream::TaskTerminal` in `maki-lua/src/api/agent.rs`, adapted `maki-lua/tests/background_task.rs` headless tests to fork's `PluginHost::start`, codename `name`, and forced background (without `allow_background`/`background: false`), and kept `timing` instead of `provider` in `src/sdk_mode.rs` `TurnCompleteEvent` test.
>   - `c857d627` (`bf28db71`) & `b54d0866` (`8541c33d`): kept `responses/default` with pricing in `testing::default_model()`, omitted `tool_search_model`, kept 5-arg `build_system_prompt` in `maki-agent/src/agent/instructions.rs`, preserved `for message in crate::types::tool_results(all_results)` and `closed_scope` cleanup in `maki-agent/src/agent/tool_dispatch.rs` while moving `event_tx` onto `ctx.event_tx`, and updated fork's `work_scope_rejects_direct_and_nested_tasks` and `directory_instructions_survive_scope_folding_and_restore` calls.
>   - `aa016432` (`529abb74`): kept fork `Cargo.lock` and ran `cargo update -p wasmtime --precise 48.0.12`.
>
> Previously, `upstream/main` was synchronized through commit `fb9969ae` (`v0.8.0`):
>
> Nineteen of the 20 commits after `09dccb2d` were cherry-picked (`24c6741a..f05d1f4e`), followed by post-sync compatibility and generated-doc fixes:
>
> - **Skipped**: `da182ede` (`fix(providers): fall back to summarized when a gateway rejects the updates beta`) targets deleted `maki-providers/src/providers/anthropic/mod.rs` and the previously skipped `thinking_display = "updates"` feature.
> - **Wasm `languages` & `index` (`62dd41c2`, `cd04468e`, `90e903e5`, `a6defef4`, `28859c81`)**: kept `.github/workflows/release.yml` fork build targets, kept `maki_agent::herdr`, kept `"infer"`, `"library_help"`, `"list_dir"`, `"powershell"`, and `"scope"` in `DEFAULT_BUILTINS` / `NON_TOOL_BUILTINS`, kept `tree-sitter-gomod-orchard`, `tree-sitter-fsharp`, and `tree-sitter-vue-next` compiled-in (`maki-lua/src/language.rs`, `plugins/index/indexer.lua`, `plugins/index/lang/vue.lua`, `plugins/index/tests/spec.lua`), verified `go.mod` and alternate `.mod` files through `indexer.resolve`, kept `output_limits` in `plugins/index/init.lua`, kept `rquickjs` & `notify` versions without re-adding `monty`, kept `SetCompatibility` in `maki-lua/src/runtime.rs`, updated `maki-lua/tests/{background_task,code_execution_policy,spec,task_policy}.rs` to use `load_source_as_bundled` (including `skill_discovery_respects_compatibility` so it can `require("skill_helpers")`) while preserving herdr tests and omitting skipped live-card tests.
> - **`agent.compact` & fork mode (`f62063ed`, `14df77bd`, `b2c94534`, `b646657c`)**: migrated fork task/background-task compaction prompt text into `plugins/compaction/compaction_prompts.lua` and checked both prompts in `maki-lua/tests/compaction_plugin.rs`, preserved `active_background_tasks_note`, `SpineState`, `active_scope_note`, `has_open_scope` on `CompactionDone`, `LoadedInstructions` `instruction_budget`/`OMITTED_INSTRUCTIONS` in `rebuild_history`, `strip_reasoning_effort`, and `timing` in `StreamedResponse`/`TurnCompleteEvent`. Kept `anthropic/*` and `openai/platform.rs` deleted (`maki-providers/src/providers/codec.rs` retained), added `prompt_cache_ttl()` (`5 * 60` secs) to `ResponsesProvider`, preserved true-queue `InterruptSource::poll` in `maki-ui/src/agent/shared_queue.rs`, preserved project model persistence & `TurnStart` in `maki-ui/src/app/queue.rs`, kept `headless.rs` `task_name: None`, `acp/server.rs` `usage`/`unstarted_tools`, `print.rs` OSC 7501 `program_status`, and `maki-lua/src/loader.rs` `HERDR_CHILD_PLUGIN`. Updated `compaction.rs` fork test `OTHER_SPEC` to `responses/other`, `frame.rs` `sent_prefix_needs_no_reset` (`late_tools` expects `true` since fork keeps MCP tools out of wire definitions), `retry.rs` `wake_grace_spares_connect_budget` (`patient: true`), and `compaction_plugin.rs` `docs_show_the_tested_examples` to check `CHECKPOINT` after upstream `ed94619b` dropped `PROMPTS` from `site/docs/content/hooks/_index.md`.
> - Regenerated `site/docs/content/{commands,providers}/_index.md` via `just gen-docs` and updated `Cargo.lock` for `wasmtime`/`wasmparser`.
>
> Previously, `upstream/main` was synchronized through commit `09dccb2d`:
>
> The single commit after `8df1519f` (`09dccb2d`: `feat: cap a model's context window from config or per session`) was cherry-picked (`bf5c4181`). Conflicts were resolved to preserve fork behavior: `maki-providers/src/providers/aperture.rs` stayed deleted (with `aperture` branching omitted from `stated_model_window`), `ModelTier` remained removed in `maki-config/src/providers.rs`, `maki-docgen/src/gen_providers.rs`, `maki-lua/src/api/model.rs`, `maki-agent/src/agent/run.rs`, and `site/docs/content/providers/_index.md`, `/workflow` stayed removed in `maki-ui/src/app/commands.rs`, `maki-ui/src/components/command.rs`, and `site/docs/content/commands/_index.md`, `maki-storage/src/sessions.rs` kept `usage_by_model` (`add_model_usage`), `maki-providers/src/providers/custom.rs` kept fast-pricing/fast-capability/name preservation before calling `apply_configured_context()`, `maki-config/src/providers.rs` separated `is_local_server` (`ollama`, `llama-cpp`) from `is_local_endpoint` so `responses` supports `context_window` overrides via `/context model` (targeting `provider/id` for combos too) and `[[responses.models]]` without ignored-field warnings, and unit tests in `maki-providers/src/model.rs`, `maki-config/src/providers.rs`, `maki-lua/src/api/model.rs`, `maki-ui/src/event_loop.rs`, and `maki-ui/src/app/tests.rs` were updated for `responses/` specs and the fork's `200_000` test model window.
>
> Previously, `upstream/main` was synchronized through commit `8df1519f`:
>
> Both commits after `26916dcb` (`f221a36f`: `fix(providers): stop waiting out an error the server says will not change`, and `8df1519f`: `fix(providers): show the server's words for an error it says will not change`) were cherry-picked (`9055d375` and `cd24560e`). In `f221a36f`, `maki-agent/src/agent/streaming.rs` was resolved to use `e.backoff_kind()` while keeping this fork's wake-grace check (`retry.is_in_wake_grace()`) and `system_sleep_triggers_retry_and_announces` test, and golden files for removed/skipped providers (`deepseek`, `mistral`, `openrouter`, `regolo`, `requesty`, `synthetic`, `tensorx`) stayed deleted. In `8df1519f`, `maki-providers/src/error.rs` kept only `SPEND_CAP` alongside the fork's existing test constants.
>
> Previously, `upstream/main` was synchronized through commit `26916dcb`:
>
> The single commit after `ebe6ca2f` (`26916dcb`: `fix(ui): align the columns of provider quota lines`) was cherry-picked and adapted in `maki-ui/src/components/usage_modal.rs` to align `quota_lines` columns (`label`, `share`, `detail`, `reset`) with `QUOTA_GAP` while preserving `show_cost` gating on `$` details, the single-provider `PREFIX`-indented quota layout without `quota_block`, and `no usage endpoint for this provider` wording.
>
> Previously, `upstream/main` was synchronized through commit `ebe6ca2f`:
>
> All 6 commits after `ad5c34ea` (`5605c99d` already present as `6554b31d`, plus `14e29a73`, `3232def2`, `798e3a66`, `cb768fe0`, and `ebe6ca2f`) are now integrated:
>
> - `3232def2` (`fix(deps): move off yanked serde and ecdsa`): kept `Cargo.lock` free of `ecdsa` (only used by removed AWS/Bedrock providers) while bumping `serde`/`serde_core`/`serde_derive` to `1.0.230` and removing the obsolete `RUSTSEC-2026-0387` ignore from `deny.toml`.
> - `798e3a66` (`feat(ui): show cache hit rate per model and provider in /usage`): adapted `maki-ui/src/components/usage_modal.rs` to show the `hit` rate in `totals_row`, `header_row`, and `model_row` while preserving `show_cost` gating, single-provider quota layout, and `no usage endpoint for this provider` wording.
> - `cb768fe0` (`fix(plugins): anchor task ids to the (task <id>) tag the model reads`): adapted `plugins/task/init.lua`, `plugins/task/message.lua`, and `plugins/task/stop.lua` to append `STEER_NOTE` unconditionally in `receipt()` (as background tasks are forced and `Runner.allow_background` was removed), require both `id` and `message`, and anchor both codenames (`'Subagent <name>'`) and `'(task <id>)'` tags.
> - `ebe6ca2f` (`fix(docgen): escape angle brackets in parameter table cells`): kept `documented_schema` and `#[tokio::test]` in `maki-docgen/src/gen_tools.rs` alongside `cell_text` escaping, and regenerated `site/docs/content/tools/_index.md`.
>
> Previously, `upstream/main` was synchronized through commit `ad5c34ea`:
>
> The single commit after `0ea7d7bb` (`ad5c34ea`: `feat(ui): add /permissions to view and remove rules`) was cherry-picked. Conflicts in `maki-config/src/lib.rs`, `maki-ui/src/app/mod.rs`, `maki-ui/src/app/view.rs`, `maki-ui/src/app/tests.rs`, and `maki-ui/src/event_loop.rs` were resolved by keeping both this fork's `Serialize` derive on `PermissionRule` and `HistoryPicker` alongside `PartialEq, Eq` and `KeyboardOwner::Permissions`, while keeping `/workflow` removed in `site/docs/content/commands/_index.md`.
>
> Previously, `upstream/main` was synchronized through commit `0ea7d7bb`:
>
> Four of the 10 commits after `4c0dbbb1` were cherry-picked (`a762407a`, `76d18408`, `f128e9f6`, and `d183243b`). In `d183243b`, the conflict in `maki-config/src/lib.rs` was resolved by keeping this fork's `START_FRESH`, `START_RESUME`, and `START_CONTINUE` constants alongside `pub const PROJECT_DIR: &str = ".maki";`.
>
> Six commits were skipped because they contradict fork behavior or target code this fork removed:
>
> - `0d355150`: updates the `background` parameter description in `plugins/task/runner.lua` and `site/docs/content/tools/_index.md`. This fork forced background tasks and removed the `background` parameter from the `task` tool schema (`a5685963`).
> - `b4dde114`, `411a07bb`, `b6e6ab15`, `8788653e`, `0ea7d7bb`: add opt-in `thinking_display = "updates"` (`ProgressUpdate`) for Anthropic models and update live subagent session cards (`maki-lua/src/api/card.rs`). This fork removed the Anthropic provider (`af42e76b`) and skipped the live subagent card (`5c88ff34..4abb1592`), so `thinking_display` has no provider or card consumer here.
>
> Twenty-eight of the 29 commits after `c840e4a8` were cherry-picked (`b1f61719`, `d0cc5caa`, `a740ad3d`, the 24 query-based `index` refactoring commits `159c21b6..04b390cc`, and `4c0dbbb1`), followed by a local fork-compatibility fix (`1539643e`).
>
> One commit was skipped because it contradicts fork behavior:
>
> - `cf5ea8e3`: adds a `default_tier` option for subagents. This fork removed the `strong`/`medium`/`weak` tier system (`b6990c61`) and rewrote `plugins/task` around Herdr and model combos, so tier defaults were left out.
>
> Conflict and fork-compatibility resolutions in `plugins/index`:
>
> - `73506036`: resolved `plugins/index/lang/c_sharp.lua` by adding `scopes` (`namespace_declaration`, `file_scoped_namespace_declaration`, `declaration_list`) so C# namespace bodies still recurse into members, and kept both `csharp_block_namespace_members` and `csharp_generics_modifiers_and_alias_imports` in `plugins/index/tests/lang/c_sharp.lua`.
> - `1539643e`: after `04b390cc` removed the legacy tree-walk helpers from `indexer.lua`, kept local `CHILD_BRIEF` and `extract_fields_truncated` in `plugins/index/lang/fsharp.lua`, exposed `U.query_entries` in `plugins/index/indexer.lua`, and updated `plugins/index/lang/vue.lua` to consume `U.query_entries` for TypeScript items outside Vue macros and Options API blocks.
>
> All 3 commits after `4656b319` were cherry-picked: `c86e5446`, `97fda52f`, and `c840e4a8`. In `c840e4a8`, the `NOTICE_DETAIL_DIM` update (`0.7` → `0.25`) was resolved beside this fork's `SCROLL_TO_BOTTOM_CHAR` constant in `maki-ui/src/components/messages/mod.rs`.
>
> The 18 commits after `5737daa9` were cherry-picked one by one, not merged as a branch. Eight applied: `4ba0bcbb`, `9edf1c93`, `52d3960e`, `5e2fa251`, `20191cf9`, `f1bb1abb`, `1b2b0645`, and `4656b319`.
>
> `4ba0bcbb` builds `ContentBlock::Thinking` without this fork's `duration_ms`, so the snapshot test sets it to `None`, the same value a block stored before the field reads back as. `9edf1c93` and `4656b319` pin prompt and help text this fork already changed (`list_dir`, the large-file read hint, `toolcall_reason`, `--max-width`), so those snapshots were accepted with the fork's text. The `insta` dev-dependency they need was added to the workspace, because this fork had dropped it.
>
> Ten commits were skipped because taking them would resurrect code this fork removed, rewrite behavior it keeps, or pull in an unreviewed dependency bump:
>
> - `5c88ff34`, `709c6369`, `9052e1c6`, `4abb1592`: the live subagent card. `prompt()` gains a `view` option and the task rows paint a card while a subagent runs. The change conflicts with this fork's Herdr worker path in `maki-lua/src/api/agent.rs` and rewrites `plugins/task`. Task rows stay as they are, and no card is painted.
> - `6ba3d0ac`: a `Cargo.lock` refresh with no `Cargo.toml` change. Regenerating the lock on this fork would move unrelated crates, so it was left out.
> - `092ad4c8`: bumps Monty to 1.7 and refuses a binary write at an offset. This fork removed the Monty sandbox, so the whole commit was left out.
> - `51e73d3e`: requires the released notify 9. The lock already resolves `notify 9.0.0`, so the version requirement was left at `9.0.0-rc.8`.
> - `da15f0ab`: bumps jsonschema from 0.60 to 0.64. `0.60` is the version this fork pinned, and the bump only landed once the skipped lock refresh was in place, so it stays on 0.60.
> - `9680e92d`: bumps jiff from 0.2 to 1 and renames `Zoned` to `ZonedDateTime` and `to_zoned` to `to_zoned_datetime`. This fork still calls the old names in `maki-ui/src/clock.rs`, `maki-ui/src/chat.rs` and `maki-providers`, so the bump was left out.
> - `817cc70f`: snapshots the replayed ACP session updates. Its `Cargo.lock` change does not apply on this fork's lock, and the test only replaces assertions with a snapshot, so it was left out.
>
> The 19 commits after `c56ad437` were cherry-picked one by one, not merged as a branch. Thirteen applied: `4579a9de`, `f5473e57`, `7595d83d`, `63eb2488`, `031bfc69`, `d6fe503c`, `515a7ab1`, `e38cfba6`, `f1c56007` (plugin-host half only), `106c4c11`, `4537e7a5`, `b26287bd`, and `5737daa9`.
>
> Two of those were trimmed where the upstream side would have changed this fork:
>
> - `7595d83d`: webfetch saves a long page, but `read` of the calling session's plugin data dir stays the whole directory. Upstream narrowed that allow to `bash/` and `webfetch/` only.
> - `f1c56007`: the bash `cd` hint test canonicalizes the tempdir. The permissions test already builds its tempdir on the canonical path, so that half was left as it was.
>
> Six commits were skipped because taking them would resurrect code this fork removed, or rewrite behavior it keeps:
>
> - `fad7b063`: only edits the deleted TensorX provider (`plugins/tensorx/`) and its goldens.
> - `065a7532`: MCP tool results can carry images, but it conflicts with this fork's `toolcall_reason` injection and `call_tool` return type. The whole commit was left out. MCP results stay text.
> - `0103d68d`: sits on top of `065a7532` and only edits `maki-agent/src/mcp/transport.rs`, which that skipped commit already rewrote.
> - `d327120f`, `1e196545`, `3ff2a6c1`: insta layout and request-body snapshots. The UI snapshots pin popups this fork has resized, and the provider snapshots cover the deleted Anthropic, Google, and OpenAI-compat codecs plus a `responses.rs` path this fork no longer has. Pending-snapshot ignore rules from `b26287bd` are in; the snapshot tests themselves are not.
>
> Fork behavior (tool rename, Responses-only providers, JS sandbox, task panel, math renderer, `show_cost`, per-project model memory, session-wide read allow, and the rest of section 3) is unchanged.

---

## 2. Local Commit History Since the Fork Point

The current branch includes the following commits since fork point `70348ec0a50b84544003cb119550778652e0d7d8`, listed from oldest to newest:

| Commit SHA | Commit summary | Notes |
|---|---|---|
| `d144281a` | `feat(acp): use on-disk model cache and wait for discovery on first run` | Use an on-disk model cache for ACP and wait for model discovery on first run |
| `676f0f5e` | `fix(code_execution): alias list tool to list_dir to avoid Python name collision` | Alias the built-in `list` tool to `list_dir` to avoid a collision with Python's built-in `list` |
| `af42e76b` | `feat(providers): retain only OpenAI Responses API and remove all built-in/third-party providers` | **Core customization**: Retain only the OpenAI Responses API and remove all other built-in and third-party provider modules and plugins |
| `0960239a` | `Merge branch 'feat/acp-wait-for-models-discovery' into main` | Merge the ACP model discovery waiting feature branch |
| `d6e7f018` | `Merge branch 'fix/code-execution-builtin-alias' into main` | Merge the code execution built-in alias fix branch |
| `aafeca09` | `refactor(tools): rename built-in tool list to list_dir` | Rename the built-in `list` tool to `list_dir` |
| `afe978f9` | `feat(providers): support thinking level and full model discovery fields for responses` | **Core customization**: Add OpenAI-standard thinking level (reasoning effort) handling and complete `/models` discovery field parsing to the Responses provider |
| `7da1e933` | `feat(acp): ensure discovered reasoning models send reasoning effort` | Ensure reasoning models discovered through ACP send the reasoning effort parameter |
| `5297e50f` | `test(lua): match reserved slug error message for responses provider` | Fix the test to match the Responses provider's reserved slug error message |
| `06b8b8ee` | `feat(acp): support thought_level session config option for reasoning effort` | Support selecting reasoning effort through the ACP `thought_level` session option |
| `6e81fa86` | `ci: run build and release only on tags for windows, linux, mac-arm64` | Build and release only on tags, targeting Windows, Linux, and macOS arm64 |
| `89d6d5c0` | `feat(ui): support model name in picker and status bar via prefer_model_name` | Add `prefer_model_name` to show friendly model names in the model picker and status bar |
| `cc5c037d` | `feat(ui): display context window usage as progress bar in status bar` | Visualize context window usage with a character-based progress bar in the status bar |
| `9fbeeaff` | `fix(code_execution): clarify description to discourage proxying single tool calls` | Clarify the code_execution prompt to discourage proxying individual tool calls |
| `5e429368` | `feat(ui): add show_cost configuration to hide cost and pricing in UI` | Add `show_cost` to hide all cost and pricing information in the UI |
| `c206adff` | `Merge branch 'upstream/main' into main` | Merge upstream through `08793b9f`, including the official OTel SDK exporter, multiline input and syntax highlighting refactoring, and sandbox filesystem access |
| `341da1ef` | `docs: update upstream tracking record to 08793b9f` | Update the upstream tracking record to `08793b9f` |
| `546567d2` | `feat(ui): add compact_tools mode for grouped tool and thinking view` | Add compact mode for grouped tool calls and thinking |
| `ce9f9fc7` | `fix(ui): align compact tool group header, status text and thinking animation with pi-my-compact-ui` | Align compact tool group headers, status text, and thinking animation styles |
| `e50c81e1` | `fix(ui): add waiting states for compact tool groups and support late tool names` | Improve compact tool group waiting states and support tool names that arrive later |
| `0b3b7569` | `fix(ui): remove redundant space after in-progress spinner in compact tool rows` | Remove the extra space after the spinner in compact tool rows |
| `5effe64b` | `fix(ui): separate compact tool groups by text output and discard empty groups` | Split compact tool groups at text output and discard empty groups |
| `42732f86` | `feat(config): control agent compatibility sources with per-agent and all switches` | Add per-agent and global switches for agent compatibility sources |
| `58af112a` | `fix(ui): reflow compact tool and thinking groups on resize` | Reflow compact tool and thinking groups when the terminal is resized |
| `7896ade1` | `fix(ui): wrap chat text at display column boundaries` | Wrap chat text at display column boundaries |
| `d32d13cb` | `feat(ui): add max_width config and cli option to center UI` | Add the `max_width` configuration and CLI option to center the UI |
| `2897baf9` | `feat(ui): refine compact tool group styles and waiting state titles` | Refine compact tool group styles and waiting state titles |
| `44cc5ef8` | `feat(acp): return model display names in config options` | Return friendly model display names in ACP configuration options |
| `45ed00a4` | `fix(acp): include enum values and map header to title for question tool` | Fix question tool enum values and header-to-title mapping in ACP |
| `4df8ab3d` | `feat(acp): emit usage_update on session/new and session/load` | Emit `usage_update` when ACP sessions are created or loaded |
| `cf98b38d` | `feat(acp): emit usage_update on model switch, model refresh, and compaction` | Emit `usage_update` on ACP model switches, model refreshes, and compaction |
| `1a6f0151` | `fix(ui): re-open plan form after refinement and queue implement while streaming` | Reopen the plan form after refinement and queue implementation while streaming |
| `26d5a75b` | `fix(acp): cache model metadata and push updates on display name resolution` | Cache ACP model metadata and push updates when display names are resolved |
| `401b5406` | `Merge branch 'upstream/main' into main` | Merge upstream through `ec1c1a62`, including model tier override precedence, release fat LTO build optimization, and numbered Kagi websearch results |
| `d6094fa8` | `docs: update upstream tracking record to ec1c1a62` | Update the upstream tracking record to `ec1c1a62` |
| `2dfe0846` | `feat(ui): show batch child tools and durations in compact groups` | Show batch child tools and their durations in compact tool groups |
| `15b7359e` | `feat(ui): unify compact group busy animations as pulsing dots` | Use pulsing dots for all compact group busy animations |
| `5bcd27ee` | `feat(ui): show per-turn stats line when a turn completes (#1)` | Show a stats line with duration and token usage when a user turn completes |
| `87dd0f13` | `docs: add personal fork notice and upstream diff summary to README (#2)` | Add a personal fork notice and upstream differences summary to README |
| `3e3cc101` | `fix(ui): preserve compact tool groups, headers, and durations on session restore` | Preserve compact tool groups, headers, and durations when restoring sessions |
| `4e5a3f45` | `fix(ui): show turn stats once when the user turn finishes (#3)` | Show turn stats only once, when the user turn finishes |
| `4265d676` | `fix(ui): fix compilation errors and dead code in chat turn stats` | Fix compilation errors and dead code in turn stats |
| `0227856d` | `feat(markdown): render LaTeX math expressions using txm` | Render LaTeX math expressions in Markdown using txm |
| `f70d08c6` | `refactor(code_execution): drop legacy list tool compatibility` | Remove the legacy `list` tool compatibility shim from the code execution sandbox |
| `2bfb89fc` | `feat(ui): add left padding to chat messages panel` | Add left padding to the chat messages panel |
| `b7d57572` | `feat(ui): capitalize tool group titles and show thinking duration` | Capitalize tool group titles and display thinking duration |
| `c72e8fa1` | `Merge branch 'upstream/main' into main` | Merge upstream through `1a8b897b`, including replacement of deprecated serde_yaml with serde-saphyr, agent-client-protocol-schema 1.13.0, `sess:send` messages to running subagents, and project identifiers in logs |
| `6069e830` | `docs: update upstream tracking record to 1a8b897b` | Update the upstream tracking record to `1a8b897b` |
| `bcaa1d21` | `feat(storage): record timestamps in session log records` | Persist Unix timestamps in session log messages |
| `9104593f` | `fix(ui): remove leading padding in compact tool groups` | Remove extra leading padding inside compact tool groups |
| `137a821e` | `feat(ui): include waiting time in compact thinking and tool call durations` | Include time spent waiting for model responses in compact thinking and first tool call durations |
| `da932b30` | `feat(ui): summarize tool calls and thoughts in tool group header` | Summarize tool calls and thinking in compact tool group headers |
| `24382572` | `fix(ui): use "thinking" instead of "thought" in group summary` | Use the term "thinking" consistently in compact tool group summaries |
| `25eb4d73` | `feat(ui): support true queue execution, steer shortcut, and recall editing` | Support queued execution, the Alt+S steer shortcut, and recalling previous input for editing |
| `4d8dcb46` | `fix(ui): use theme colors for context window progress bar in status bar` | Apply theme colors to the context window progress bar in the status bar |
| `7771692d` | `fix(ui): dim context percentage and window size in status bar` | Dim the context usage percentage and window size in the status bar |
| `19e40f75` | `feat(ui): support OSC 7501 Program Status Protocol` | Support OSC 7501 Program Status Protocol notifications (Working, Idle, Done, Error) |
| `7f136ab7` | `feat(ui): display user messages with chevron and background, remove maki prefix` | Display user messages with a background and chevron, removing the `maki> ` prefix |
| `2c3a9d79` | `feat: show a model-written reason on every tool call` | Support and display model-written `toolcall_reason` explanations on tool calls |
| `7b40aa5e` | `feat: store how long each thinking block took` | Record each thinking block's duration in sessions and the data model |
| `e6679ed4` | `feat: encourage models to fill toolcall_reason` | Encourage models to fill in `toolcall_reason` through the system prompt |
| `29a7e495` | `fix: tell an injected toolcall_reason by its description` | Identify injected `toolcall_reason` properties by their description |
| `7b20b515` | `build: leave LTO off unless a release asks for it` | Disable LTO by default for faster builds, enabling it only for the release-lto profile |
| `f26eff25` | `feat: adjust prompt tool usage when batch, code_execution, or task are disabled` | Adjust the system prompt dynamically when batch, code_execution, or task are disabled |
| `91af6fff` | `feat(ui): refine compact tool summaries with toolcall_reason` | Prefer `toolcall_reason` when rendering compact tool row summaries |
| `df344898` | `feat: tell models not to mention file names in toolcall_reason` | Explicitly instruct models to omit redundant file names from `toolcall_reason` |
| `cc535772` | `docs: update fork changes in README and add maintenance rule to AGENTS` | Update the fork differences summary in README and add a fork maintenance rule to AGENTS.md |
| `5b5dae02` | `feat(mcp): replace tool_search with code_execution external libraries` | Replace tool_search with Python external libraries in `code_execution` for MCP tool discovery and execution |
| `4a93166c` | `feat(config): enable library_help in DEFAULT_BUILTINS` | Add `library_help` to the default built-in tool list |
| `265a90e5` | `feat(ui): format batch child tool summaries with toolcall_reason in compact mode` | Format batch child tool summaries with `toolcall_reason` in compact mode |
| `cf8e3c13` | `feat(ui): enable inline image rendering for Rex terminal` | Support inline image rendering in the Rex terminal |
| `686e9a76` | `fix(mcp): await mcp ready before building frame tools and compaction` | Wait for MCP initialization before building frame tools and compacting context |
| `c2e04192` | `feat(ui): support ratio and negative offset in max_width` | Support ratios and negative offsets in `max_width` |
| `da15dc8d` | `fix(mcp): normalize hyphenated identifiers for python sandbox and library_help` | Normalize hyphens in MCP tool and parameter names to underscores for valid Python identifiers |
| `fb49721e` | `fix(ui): apply max_width once when laying out the frame` | Apply `max_width` only once at the top level during UI layout |
| `67e6fec3` | `feat(ui): sum compact thinking durations in turn completion stats line` | Sum compact thinking durations in the turn completion stats line |
| `51d9955f` | `docs: describe MCP-through-code_execution and old-session incompatibility` | Document MCP access through code execution and incompatibility with older sessions |
| `0e1f3227` | `fix(session): keep message timestamps across a headless resume` | Preserve message timestamps when resuming sessions in headless mode |
| `ce0c8984` | `Merge branch 'upstream/main' into main` | Merge upstream through `7ae4c5d1`, including slow tool call background task management (Ctrl+B), nested `/tasks` display and interaction improvements, bash output line and size limits with full logs saved to disk, and isolated Lua plugin task scheduling |
| `e289e9e1` | `docs: update upstream tracking record to 7ae4c5d1` | Update the upstream tracking record to `7ae4c5d1` |
| `502c0545` | `build: configure release profile with thin LTO, strip, and panic abort` | Configure the release profile with thin LTO, stripping, and panic abort |
| `c33902f9` | `feat: simplify toolcall_reason description and add usage rule` | Simplify the `toolcall_reason` description and add a usage rule |
| `33f1dcd3` | `feat(ui): open compact tool rows in a popup` | Open compact tool row details in a popup |
| `924c6de0` | `fix(code_execution): preserve files.inspect capability when list_dir is disabled` | Preserve the Python sandbox's `files.inspect` capability when `list_dir` is disabled |
| `55e0b38e` | `fix(ui): occlude wide characters at popup left edge to prevent border corruption` | Clip wide characters at the popup's left edge to prevent border corruption |
| `2d9d0864` | `feat(ui): improve compact group expansion and detail popup interactions` | Improve compact group expansion and detail popup interactions |
| `798e20aa` | `feat(agent): improve standby and sleep recovery resilience` | Improve network and task recovery after system standby and wake from sleep |
| `ddf287bb` | `feat(ui): add compact_lines config to control visible entries in compact groups` | Add `compact_lines` to control the default number of visible entries in compact groups |
| `161a4c53` | `feat(ui): preselect recent entry in model picker when present` | Prefer selecting the recently used model in the model picker |
| `53be365d` | `feat(ui): debounce viewport resize rendering` | Debounce rendering during terminal viewport resizing |
| `d1f3bd7d` | `fix(code_execution): document monty syntax and iterator limitations in description` | Document Monty syntax and iterator limitations in the sandbox tool description |
| `f4910029` | `feat(ui): use compact single-width unicode symbols in turn stats line` | Use compact single-width Unicode symbols in the turn stats line |
| `2a669f8e` | `feat(ui): use ↵ newline separator for compact thinking preview` | Use `↵` to separate lines in compact thinking previews |
| `48ca0d2f` | `feat(ui): merge total and thinking time in turn stats line` | Combine total and thinking time in the turn stats line |
| `f11423b7` | `Merge branch 'upstream/main' into main` | Merge upstream through `1a5d0fe8`, including migration from `smol` to `tokio`, migration from `isahc` to `reqwest`, the version bump to 0.7.0, and an async event loop, while preserving core fork customizations (the standalone Responses API provider, toolcall_reason, code execution sandbox, and others) |
| `82362790` | `docs: update upstream tracking record to 1a5d0fe8` | Update the upstream tracking record to `1a5d0fe8` |
| `f0f81c83` | `feat(tools): merge view_image into read tool` | Merge view_image into read tool |
| `98d56206` | `Revert "feat(tools): merge view_image into read tool"` | Revert merging view_image into read tool |
| `25a5e1fa` | `feat(index): add Vue SFC language support` | Add Vue SFC language support to the index tool |
| `85a0338d` | `docs: clarify fork changes and translate upstream tracking to English` | Clarify fork changes in README and translate upstream tracking record to English |
| `74865de1` | `feat(ui): add 50% min height watermark for compact detail and highlight code_execution input` | Add 50% min height watermark for compact detail popup and highlight Python code in code_execution tool calls |
| `36f4a01f` | `Merge branch 'upstream/main' into main` | Merge upstream through `e18f54a0`, including non-blocking models.dev catalog loading, OAuth loopback refactoring, background tasks UI & `/tasks` improvements, headless turn cancel handling, and other upstream fixes while preserving core fork customizations |
| `a0dd8398` | `fix(lua): prefer Git Bash over cmd.exe on Windows` | Prefer Git Bash over cmd.exe on Windows |
| `7104c7dd` | `Merge branch 'fix/windows-git-bash'` | Merge Windows Git Bash fix branch |
| `63359d71` | `docs: update upstream tracking record to e18f54a0` | Update upstream tracking record to e18f54a0 |
| `e08bd8c0` | `Merge branch 'main' of https://github.com/cybershape/maki` | Merge remote-tracking branch |
| `79358270` | `feat(tools): ship powershell and disable bash on Windows` | Ship PowerShell tool and disable bash on Windows |
| `d238a2c7` | `fix(tools): force PowerShell 5.1 pipe output to UTF-8` | Force PowerShell 5.1 pipe output to UTF-8 |
| `e9364301` | `fix(ui): drop split SGR mouse reports on Windows` | Drop split SGR mouse reports on Windows ConPTY |
| `bf30b237` | `feat(tools): prefer pwsh and describe its syntax` | Prefer pwsh and describe syntax based on PowerShell version |
| `fad38ace` | `docs: note powershell utf-8 fix and split SGR mouse swallow` | Note PowerShell UTF-8 fix and split SGR mouse swallow in README |
| `5290d387` | `fix(index): recurse into C# namespace bodies` | Recurse into C# block-scoped and file-scoped namespace bodies |
| `10a4d42e` | `Merge branch 'upstream/main' into main` | Merge upstream through `936726a5`, including u64 session token counters, restore snapshot scoping to chats with the tool, current cwd adoption on session resume, dependency updates, cargo-deny workflow gate, and other upstream improvements while preserving core fork customizations |
| `f5393a88` | `docs: update upstream tracking record to 936726a5` | Update upstream tracking record to `936726a5` |
| `399206b8` | `feat(storage): remember last thinking level per model per project` | Persist and restore the last thinking level per model per project |
| `5a1e2d5f` | `Merge branch 'upstream/main' into main` | Merge upstream through `ef3032d9`, including prompt cache reuse for `/btw`, model picker recent retired model filtering, tree-sitter-dart 0.3.0 update, lute nightly/renovate CI updates, Lua job pump wakeup refactor, headless first-turn provider discovery, and question prefix fixes while preserving core fork customizations |
| `d987ed04` | `docs: update upstream tracking record to ef3032d9` | Update upstream tracking record to `ef3032d9` |
| `a32eb9d7` | `feat(ui): close compact detail popup when clicking outside` | Close compact detail popup when clicking outside its bounds |
| `2fd55f84` | `feat(storage): remember last used model per project` | Persist and restore the last used model per project |
| `53a3ac7a` | `test(acp): use dedicated provider slug in display name resolution test` | Prevent model registry collisions in parallel tests by using an isolated provider slug |
| `b1dfd196` | `docs: update upstream tracking record with recent local commits` | Update the upstream tracking record with recent local commits |
| `168f982f` | `feat(index): add F# indexing support` | Add F# indexing support to the index tool using tree-sitter-fsharp |
| `c5f51b44` | `feat(ui): strip markdown formatting from turn response previews` | Strip markdown formatting from OSC 7501 turn response previews |
| `821c8599` | `feat(ui): activate Kitty keyboard protocol on Windows for compatible terminals` | Activate Kitty keyboard protocol on Windows for compatible terminals |
| `5bcf5517` | `feat(code_execution): hint batch execution when batch tool is disabled` | Hint parallel tool execution via `gather()` in `code_execution` description when batch tool is disabled |
| `9d786b19` | `fix(ui): silence unused warnings for kitty keyboard helpers on non-windows` | Silence unused warnings for Windows Kitty keyboard helpers on non-Windows platforms |
| `fac8c88b` | `feat(bash): strip ANSI escape sequences and inject NO_COLOR in output capture` | Strip ANSI escape sequences and inject `NO_COLOR=1` in bash output capture |
| `1d5e1764` | `fix(ui): dual-write clipboard copy to native and terminal OSC 52` | Dual-write clipboard copy to native desktop clipboard and terminal OSC 52 sequence |
| `870ea011` | `Merge branch 'upstream/main' into main` | Merge upstream through `b9897ee1`, including removing MCP from ToolRegistry, light/dark theme auto-detection via terminal background luminance probe, community plugin directory site page, and live child reporting for moved background batches while preserving core fork customizations |
| `b5209d24` | `fix(sessions): handle CJK display width and clamp titles in session picker` | Handle CJK character display width and clamp titles in session picker |
| `cf209dfd` | `feat(agent): content hash fast-path and opt-out for stale read check` | Optimize FileAccess with SHA-256 hash fast-path and opt-out for write tool |
| `d1da689c` | `feat(code_execution): builtin urllib.parse/glob, clarify sandbox limits, and preserve child tool timeouts` | Built-in urllib.parse/glob modules, document sandbox limits, and preserve child tool timeouts |
| `9adc3330` | `Merge branch 'upstream/main' into main` | Merge upstream through `66cb4f98`, including version 0.7.1 bump, XDG layout unification, `app/mod.rs` decomposition and `KeyboardOwner` architecture, subagent `SessionControl` refactoring, derive(`Merge`) for config, default `@` completion plugin, UI collapsing and background task output dimming, and site restyling, while preserving core fork customizations |
| `9f3ffaee` | `docs: update upstream tracking record to 66cb4f98` | Update the upstream tracking record to `66cb4f98` |
| `e66df122` | `fix(agent): realign message timestamps on history replace and truncate` | Realign message timestamps on history replace and truncate |
| `9b660863` | `fix(code_execution): glob against the native disk path, not the sandbox spelling` | Glob against the native disk path rather than sandbox path |
| `d342ad78` | `fix(code_execution): match CPython glob dotfile rule and skip symlinked dirs` | Match CPython glob dotfile rule and avoid descending into symlinked directories |
| `743ecc19` | `fix(code_execution): parse_qsl drops bare keys like CPython` | Drop bare keys in parse_qsl like CPython |
| `3643d0c6` | `build: drop panic=abort from the release profile` | Drop panic=abort from the release profile |
| `f0a1dd65` | `fix(headless): gate OSC program-status on a real terminal` | Gate OSC program-status on a real terminal |
| `58638ddd` | `fix(acp): sync the usage cost snapshot when a turn ends in Error` | Sync usage cost snapshot in ACP when a turn ends in Error |
| `48d0e973` | `fix(mcp): stop stealing a server-declared toolcall_reason parameter` | Avoid stealing server-declared toolcall_reason parameter |
| `3d08126f` | `fix(code_execution): stop preamble import glob from shadowing the glob tool` | Stop preamble import glob from shadowing the glob tool |
| `65c7959d` | `test(ui): make waiting timer assertion robust to elapsed-time drift` | Make waiting timer assertion robust to elapsed-time drift |
| `6e1715d0` | `fix(ui): defer plan form popup until agent turn completes` | Defer plan form popup until agent turn completes |
| `4fb237f2` | `Merge branch 'upstream/main' into main` | Merge upstream through `1748888f`, including plugin session data root (`data/<id>/`) and lifecycle sweep on session delete, Unix domain socket support in `maki.net`, OSC 7501 Program Status Protocol reporting, theme scrollbar thumb styling, session archive persistence until session deletion, prompt background guidance, and gpt-6.1-terra support, while preserving core fork customizations |
| `72481cf3` | `docs: update upstream tracking record to 1748888f` | Update the upstream tracking record to `1748888f` |
| `0390dd4c` | `fix(lua): protect async highlight tasks and lua thread against unhandled errors` | Protect async syntax highlighting tasks and Lua thread execution against unhandled errors |
| `5f92fe19` | `Merge branch 'upstream/main' into main` | Merge upstream through `e9ca885c`, including OAuth metadata discovery on path issuers, host system prompt overrides across all run paths, trusting empty folders without `.maki`, declared compaction model selection and empty summary retry, headless registry re-reads, inert tool permissions declaration, monty 1.5.0 update, read empty window explanation, OpenAI wire empty tool result marker, and tokio oneshot host requests, while preserving core fork customizations |
| `b601d06e` | `docs: update upstream tracking record to e9ca885c` | Update the upstream tracking record to `e9ca885c` |
| `33662c13` | `feat(index): add go.mod indexing support` | Add go.mod indexing support to the index tool using tree-sitter-gomod |
| `1fba316e` | `fix(bash): drop upstream's description param in favor of toolcall_reason` | Drop upstream's description param on bash tool in favor of toolcall_reason |
| `b97dc849` | `Merge branch 'upstream/main' into main` | Merge upstream through `857856f4`, including tokio::process for git operations in maki-pack, Semaphore and TaskTracker for Lua inflight gate, dropping event-listener for tokio sync primitives, isolated-home nextest setup script and test isolation, rmcp 3.9 update for RUSTSEC-2026-0462, and reasoning separators in streaming events, while preserving core fork customizations |
| `d31c2f54` | `Merge branch 'upstream/main' into main` | Merge upstream through `01f1ebd4`, including migration of wire channels, event loop channels, worker queues, and MCP manager from flume to tokio/std mpsc channels, sse-stream adoption for provider SSE parsing, compaction progress and completion indicators, user messages plain text rendering, 32-bit ARM build fixes in Lua runtime, and async storage writer drain, while preserving core fork customizations |
| `be526263` | `docs: update upstream tracking record to 01f1ebd4` | Update the upstream tracking record to `01f1ebd4` |
| `647b3bba` | `Merge branch 'upstream/main' into main` | Merge upstream through `b2a2ae19`, including migration of channels from flume to tokio mpsc/oneshot across Lua host, provider streaming, agent events, window/UI channels, and headless handles, prompt hint session callbacks, item_match style honoring, and OpenBSD launch fixes, while preserving core fork customizations |
| `e83e0856` | `docs: update upstream tracking record to b2a2ae19` | Update the upstream tracking record to `b2a2ae19` |
| `f4b077ca` | `feat(task): show the message text as task_message's header` | Show message text as task_message header instead of task id |
| `0617fcca` | `fix(task): keep /tasks, Ctrl+X and task_stop when the plugin is disabled` | Keep /tasks, Ctrl+X, and task_stop available even when the task plugin is disabled |
| `2b2d531c` | `test(permissions): fix symlink scope tests on macOS temp roots` | Fix symlink scope tests on macOS temp roots and landing dir assertions |
| `b9d4db00` | `feat(ui): render background bash standalone in compact_tools mode` | Render background bash commands as standalone tool rows and split compact groups |
| `07eff86e` | `Merge branch 'upstream/main' into main` | Merge upstream through `684e9bc0`, including dropping flume across the codebase in favor of tokio and std channels, ArcSwap for whole-value registries in highlight and providers, LazyLock for fixed statics, reading session archived windows one at a time, recording sealed_by on archived windows, async stdout for ACP and SDK, and tokio::process for tmux queries, while preserving core fork customizations |
| `cd74ef20` | `Merge branch 'upstream/main' into main` | Merge upstream through `f78edb16`, including shared tokio stdin reader, 6 recent models, folded model picker rows by default with expanded-providers state, per-message wall clock, maki.list_nav and maki.version Lua API, stepping thinking effort via Alt+,/Alt+., user_bg/user_text styles, past reasoning and reasoning_id replay on Responses wire, and Claude Code subagent lifecycle task messages, while preserving core fork customizations |
| `1b9a041b` | `Merge branch 'upstream/main' into main` | Merge upstream through `2d07edfc`, including version 0.7.2 bump, chat messages marker gutter column rendering, user message tinting in bundled themes, archiving compaction that keeps message count, preserving user-typed title across rewrites, `agent.compact.before` deferral, subagent task ID notification, nested subagent ask denial, and UI gutter refactoring, while preserving core fork customizations |
| `b9f0ae6b` | `docs: update upstream tracking record to 2d07edfc` | Update the upstream tracking record to `2d07edfc` |
| `c47561f1` | `feat(providers): send service_tier=fast on Responses requests` | Send `service_tier: "fast"` on Responses provider requests |
| `c7e98f3d` | `Merge branch 'upstream/main' into main` | Merge upstream through `6c85344b`, including marking free-form tool schemas with additionalProperties=true, reading write diffs on tokio::fs in ACP, non-blocking OAuth token reads, reading and renaming stored sessions off the UI event loop, and waiting for storage file locks on the tokio timer, while preserving core fork customizations |
| `71863cc6` | `docs: update upstream tracking record to 6c85344b` | Update upstream tracking record to `6c85344b` |
| `68eb4815` | `feat(ui): display right-aligned timestamp for user messages` | Display right-aligned timestamp for user messages |
| `8a500399` | `fix(markdown): replace txm with grok-build latex-to-unicode port` | Replace txm with grok-build LaTeX-to-Unicode port |
| `31d8fb8e` | `feat(ui): brighten user_bg across themes and set ANSI 236 for system theme` | Brighten user_bg across themes and set ANSI 236 for system theme |
| `df8f43f2` | `feat(ui): display scroll-to-bottom indicator when scrolled up` | Display scroll-to-bottom indicator when scrolled up |
| `0cc11ab5` | `feat(ui): display right-aligned completion timestamp for turn stats line` | Display right-aligned completion timestamp for turn stats line |
| `64a4fee8` | `fix(ui): dedicate full row and stabilize style for scroll-to-bottom indicator` | Dedicate full row and stabilize style for scroll-to-bottom indicator |
| `e575827b` | `feat(ui): add disable_bold and disable_italic options` | Add disable_bold and disable_italic options |
| `63077f0d` | `feat(ui): display real-time execution elapsed timer in status bar` | Display real-time execution elapsed timer in status bar |
| `97c2ead5` | `feat(ui): open compact tool details via hover icon and add modal divider` | Open compact tool details via hover icon and add modal divider |
| `e9696eb8` | `feat(ui): allow clicking tool name on hover to open compact details` | Allow clicking tool name on hover to open compact details |
| `25fdaa52` | `feat(ui): refuse /workflow when task or code_execution is disabled by config` | Refuse /workflow when task or code_execution is disabled by config |
| `55703657` | `Merge branch 'upstream/main' into main` | Merge upstream through `6c3c4463`, including model requested compaction (`maki.session.request_compact`), agent slot layer prompt-like pricing, blocking pool panic re-raising helper (`maki_storage::blocking`/`joined`), OAuth token refresh file lock protection, and `TurnComplete` host event message payload and deferred reply building, while preserving core fork customizations |
| `fc3d982a` | `docs: update upstream tracking record to 6c3c4463` | Update the upstream tracking record to `6c3c4463` |
| `c7b3e68b` | `fix(providers): keep fast capability across cache replay and config-only pricing` | Keep fast capability across cache replay and config-only pricing |
| `f230c081` | `feat(build): gate telemetry behind off-by-default otel feature` | Gate OTel telemetry export behind an off-by-default `otel` Cargo feature |
| `b2512aef` | `fix(task): measure picker rows in terminal cells so CJK names align` | Measure picker row width in terminal cells so CJK task names align properly |
| `dd975567` | `feat(ui): hide task cost when show_cost is false` | Hide task cost in task picker and status when `show_cost` is false |
| `a775e775` | `fix(library_help): render MCP union schema types` | Render MCP union / oneOf / anyOf schema types in `library_help` |
| `22c44740` | `Merge branch 'upstream/main' into main` | Merge upstream through `a52b443e`, including dynamic cwd resolution for relative tool paths, async headless interactive session spawning with blocking instruction load, updated todo_write status summary, and tokio::process async jobs with non-IO line cutting in Lua runtime, while preserving core fork customizations |
| `165884d2` | `docs: update upstream tracking record to a52b443e` | Update the upstream tracking record to `a52b443e` |
| `eaed68d4` | `feat(bash): collapse multi-line command headers to one line` | Collapse multi-line bash command headers into a single line |
| `f550ee8b` | `style: run cargo fmt and stylua across the workspace` | Run cargo fmt and stylua across the workspace |
| `987cc7b6` | `feat(ui): clearer hover affordance for compact tool rows` | Provide clearer hover affordance for compact tool rows |
| `0fe68e0c` | `feat(ui): report plan-approval popup as blocked over OSC 7501` | Report plan-approval popup as blocked state over OSC 7501 protocol |
| `a60b5153` | `Merge branch 'upstream/main' into main` | Merge upstream through `cc85b51b`, including child process reaping delegation to tokio, SharedBuf backed by tokio watch channel, non-blocking URL opening, cwd fast-fail and memory skip on missing cwd, batch tool_calls items schema fix, Lua host closure weak VM holding, TaskTracker for Lua restore items, providers.toml provider setup from model picker, and monty 1.6 update, while preserving core fork customizations |
| `35ffc3cb` | `Merge branch 'upstream/main' into main` | Merge upstream through `e5ae8850` (v0.7.3), including ACP multi-session relay architecture, async tool/run-context building, streaming image retry, and doc updates, while preserving core fork customizations |
| `b040d76c` | `docs: update upstream tracking record to e5ae8850` | Update the upstream tracking record to `e5ae8850` |
| `22b4530f` | `feat(ui): show compact tool durations while active or hovered` | Show compact tool durations while active or hovered |
| `addca4e9` | `test(providers): isolate provider configuration tests in subprocesses` | Isolate provider configuration tests in subprocesses |
| `c4b964a7` | `build(android): support Android Termux builds with HTTPS` | Support Android Termux builds with native HTTPS CA bundle detection |
| `efdf7444` | `Merge branch 'upstream/main' into main` | Merge upstream through `9a28e3f7`, including building model slots once off the event loop (`ModelSlots`), storage writer as tokio task, off-loop /btw and image pasting, in-memory picker recents and folds (`PickerMemory`), cancellation during context build, and read tool negative offset support, while preserving core fork customizations |
| `8cdf0afd` | `feat(plugins): optimize code_execution framing and add read rule-based elision` | Optimize code_execution framing for Monty sandbox and add read tool rule-based elision for large files |
| `5863a0ac` | `feat(ui): add theme color blend syntax and adaptive system user background` | Support theme color blending syntax and adaptive system/user background colors |
| `bea92282` | `feat(powershell): harden powershell tool execution, output limits, and syntax shimming` | Harden PowerShell tool execution with strict output limits and syntax shimming |
| `b245f2cd` | `fix(ui): lay out streaming markdown at gutter body width` | Lay out streaming markdown content matching gutter body width |
| `f511fb56` | `Merge branch 'upstream/main' into main` | Merge upstream through `f44a38c4`, including `todo_write.toggle` action registration and its test coverage |
| `9a04c18c` | `fix(plugins): strip redirections in cd hints and harden code_execution prompt` | Strip redirections in cd hints and harden code_execution prompt |
| `00a36a01` | `feat(mcp): bidirectionally map Python keywords and identifiers in tools` | Bidirectionally map Python keywords and identifiers in MCP tools |
| `3aabc746` | `fix(plugins): pre-import pathlib and Path in code_execution preamble` | Pre-import pathlib and bind Path in code_execution preamble |
| `b125f902` | `Merge branch 'upstream/main' into main` | Merge upstream through `31e149d6`, including MCP `startup_timeout` configuration, `--max-budget-usd` enforcement, model capability borrowing with `like`, `maki.model.info` fact source tracking, compile-time update disabling via `MAKI_DISABLE_UPDATE`, terminal capability detection refactoring, append-only headless turns, strict Luau typing across plugins, and dependency updates, while preserving core fork customizations |
| `a1972a91` | `docs: update upstream tracking record to 31e149d6` | Update the upstream tracking record to `31e149d6` |
| `e9efa48f` | `fix(ui): enable clipboard dual writes in herdr-app` | Enable clipboard dual writes in herdr-app |
| `06085d9c` | `feat(prompt): instruct models to issue independent tool calls concurrently when code_execution is enabled` | Instruct models to issue independent tool calls concurrently when code_execution is enabled |
| `07019f1b` | `Merge branch 'upstream/main' into main` | Merge upstream through `cdef2f59`, including bash `file_tool_note` recommending dedicated file tools, grep `count` parameter, code_execution exception-line matching and gather error slot documentation, focused float keyboard event resolution and `<C-c>` permission denial, file_access `Seen` digest caching without stale read on unchanged file rewrites, `htmd` 0.6 bump and `maki.text.html_to_text`, edit tool lines shift reporting, direct Kagi Search API integration, and exposing provider usage limits to Lua plugins, while preserving core fork customizations |

| `e0fcaba4` | `docs: update upstream tracking record to cdef2f59` | Update the upstream tracking record to `cdef2f59` |
| `6c775edb` | `feat(code-execution): add runtime recovery hints for compound statement and positional arg syntax errors` | Add runtime recovery hints for compound statement and positional arg syntax errors in code_execution |
| `1d68039f` | `feat(ui): add Ctrl+R input history picker` | Add Ctrl+R input history picker |
| `8f98600f` | `feat(models): support partial model name matching in resolve_model` | Support partial model name matching in `resolve_model` |
| `17b1a641` | `feat(code-execution): add configurable QuickJS-NG JavaScript sandbox engine` | Add configurable QuickJS-NG JavaScript sandbox engine |
| `1e71c7ca` | `style(plugins): apply stylua formatting to code_execution, read, powershell` | Apply stylua formatting to `code_execution`, `read`, `powershell` |
| `b6990c61` | `feat(models): add model combos and remove the tier system` | Add model combos and remove the strong/medium/weak tier system |
| `68ec231d` | `feat(ui): show both thinking levels in the status bar for combos` | Show both thinking levels in the status bar for model combos |
| `912784b8` | `feat(ui): show sandbox tool calls as compact children of code_execution` | Show sandbox tool calls as compact children of `code_execution` |
| `7778d5ba` | `fix(ui): keep code_execution compact children hover-only, not clickable` | Keep `code_execution` compact children hover-only and non-clickable |
| `89f5760a` | `Merge remote-tracking branch 'upstream/main'` | Merge upstream through `2b6aaeeb`, including bracketed tool notes, schema shorthand aliases/hints (`accept_single`, `value_alias`), malformed tool JSON error reporting (adapted to Responses provider), `read` default `offset=1` (preserving fork elision), dropping `block_anchor` edit fallback and approximate-span warnings, and Lua job events / `maki.ui.chat_item` / `maki.ui.status_segment`, while preserving core fork customizations |
| `2512d1f0` | `docs: update upstream tracking record to 2b6aaeeb` | Update the upstream tracking record to `2b6aaeeb` |
| `f923a569` | `fix(build): enable rquickjs bindgen feature on android` | Enable rquickjs bindgen feature on Android targets |
| `2b925fa6` | `feat(ui): merge reasonless code_execution children per tool in compact mode` | Merge reasonless `code_execution` children per tool in compact mode |
| `b7365067` | `fix(tools): keep .git and .gitignore exclusions under **/* globs` | Keep `.git` and `.gitignore` exclusions under `**/*` globs |
| `8c0003fb` | `fix(plugins): ignore parse and SyntaxError in mcp_library_hint` | Ignore parse and `SyntaxError` in `mcp_library_hint` |
| `f646a7d3` | `fix(plugins): enforce output_limits on index and read index fallback` | Enforce `output_limits` on `index` and `read` index fallback |
| `8384305e` | `fix(providers): split model partial-match queries on delimiters` | Split model partial-match queries on delimiters |
| `7f4a686e` | `feat(mcp): use outputSchema and structuredContent for typed sandbox results` | Use `outputSchema` and `structuredContent` for typed sandbox results |
| `333ebd79` | `feat(task): bidirectional task_message and Inbox panel for waiting notices` | Add bidirectional `task_message` and Inbox panel for waiting notices |
| `90874e4e` | `feat(ui): show mcp: dotted names for MCP tools in compact rows` | Show `mcp:` dotted names for MCP tools in compact rows |
| `7fe01358` | `style(mcp): rustfmt leftovers from structuredContent change` | Format `structuredContent` leftovers with rustfmt |
| `96c7f04e` | `feat(ui): mark mid-task report notices with a ✉ icon` | Mark mid-task report notices with a `✉` icon |
| `8b8b7bfe` | `feat(agent): carry the subagent codename to its tools as task_name` | Carry subagent codename to its tools as `task_name` |
| `e7860357` | `feat(task): require a unique codename per subagent and address tasks by it` | Require a unique codename per subagent and address tasks by codename |
| `b8507abd` | `docs: document task codenames, background-by-default and the report icon` | Document task codenames, background-by-default, and the report icon |
| `86b9c981` | `feat(task): show the task description beside its codename` | Show task description beside its codename |
| `a940ed0f` | `feat(task): name the recipient on every task_message row` | Name the recipient on every `task_message` row |
| `78e338e5` | `fix(task): keep the selection bar continuous through the description` | Keep selection bar continuous through the description |
| `c1a90852` | `Merge remote-tracking branch 'upstream/main'` | Merge upstream through `2d842582`, including lazy viewport-based session call restore with foreground/background highlight lanes, `grep` `exclude` regex, `edit_lines` last-line reporting, `bash` plain-word `cd` hint and `head`/`rg --type` file tool hints, `compact.prepare` `is_error` flags, missing required tool param enumeration, MCP embedded text resource preservation, `maki.uv.gettimeofday`, and waiting session `attention`/`resumable` status, while preserving core fork customizations (`compact_tools`, `PlanReady => BlockedKind::Permission`, `maki.uv.hrtime`, `structuredContent`, `highlight` unwind guard) |
| `b1054afc` | `docs: update upstream tracking record to 2d842582` | Update the upstream tracking record to `2d842582` |
| `5c8e531f` | `fix(plugins): enforce max_output_bytes on read slices and head elision` | Enforce `max_output_bytes` on `read` slices and head elision |
| `c04408af` | `fix(plugins): return absolute paths from glob and normalize index paths` | Return absolute paths from `glob` and normalize `index` paths |
| `e2c9be86` | `fix(interpreter): report raw NUL bytes in JS source with location and hint` | Report raw NUL bytes in JS source with location and hint |
| `ae69173a` | `fix(tasks): make subagent messaging and inbox delivery reliable` | Make subagent messaging and inbox delivery reliable |
| `ad7e5a22` | `fix(agent): scope tool stall nudges to the current run` | Scope tool stall nudges to the current run |
| `a3a23d8e` | `Merge remote-tracking branch 'upstream/main' into main` | Merge upstream through `aa6c1f55` (v0.7.4), including `mcp` `startup_timeout` fallback to `timeout`, `edit` bare `...` `expect` match fix, restore schema validation, unreadable dir errors in `list_dir`/`glob`/`grep`, `code_execution` missing stdlib hint, `bash` `file_tool_note` tightening, `read` cut-line note and `max_single_line_bytes`, `grep` cut-line note, `ctx:context_usage()`, subagent gauge isolation, and draining-turn plan offering (`on_queue_drained`), while preserving core fork customizations (`list_dir`, `read` elision & `max_output_bytes`, `code_execution` JS/Python hints, `task_name`, `toolcall_reason`, `compact_tools`, `PlanReady => BlockedKind::Permission`, `batch` eager move for `task_message` delivery) |
| `4ba57d06` | `docs: update upstream tracking record to aa6c1f55` | Update the upstream tracking record to `aa6c1f55` |
| `0179090b` | `fix(plugins): tighten mcp_library_hint attribution and add QuickJS-NG global hints` | Tighten `mcp_library_hint` attribution and add QuickJS-NG global hints |
| `76388847` | `feat(plugins): add task after dependency gating and clarify subagent lifecycle prompts` | Add `task` `after` dependency gating and clarify subagent lifecycle prompts |
| `b9a90402` | `feat(ui): report final turn output in OSC 7501 program status` | Report final turn output in OSC 7501 program status |
| `9e7f27d8` | `fix(ui): truncate inbox panel lines by display width` | Truncate inbox panel lines by display width |
| `d19c386a` | `fix(providers): stop SSE parsing on terminal Responses events without waiting for EOF` | Stop SSE parsing on terminal Responses events without waiting for EOF |
| `3e239a5a` | `docs(plugins): remind parent main loop not to sleep waiting for task` | Remind parent main loop not to sleep waiting for task |
| `9da63a1f` | `Merge remote-tracking branch 'upstream/main'` | Merge upstream through `3d2c5e61`, including `memory` frontmatter handling (`take_frontmatter` / `read` / `write` tags), while preserving all core fork customizations |
| `797ede05` | `docs: update upstream tracking record to 3d2c5e61` | Update the upstream tracking record to `3d2c5e61` |
| `0f613ccf` | `fix(plugins): tighten JS import hint and add object-key/triple-quote hints` | Tighten the JS import hint and add object-key and triple-quote hints |
| `0f90ac10` | `fix(tools): refine MCP runtime, grep regex, stale-read, and read-exists hints` | Refine MCP runtime, grep regex, stale-read, and read-exists hints |
| `0545e921` | `refactor(plugins): consolidate tool hints, descriptions, and batch adaptation` | Consolidate tool hints, descriptions, and batch adaptation |
| `a5685963` | `feat(task): make tasks panel persistent, force background tasks, and remove /workflow` | Make the tasks panel persistent, force background tasks, and remove `/workflow` |
| `7279de5e` | `feat(ui,task): refine tasks, inbox, and queue panels` | Refine the tasks, inbox, and queue panels |
| `d3192031` | `fix(providers): stop a stream that never delivers and resend once` | Stop a stream that never delivers and resend once |
| `0fe05e83` | `fix(plugins): hint when a built-in method is passed as a value` | Apply upstream `51fadc46`, `91ad1181`, `f4f1ebba`, and `86dcaac7` by hand, keeping the fork's compound-statement and positional-argument hints |
| `db674724` | `fix(task): a late message to a finished subagent is not an error` | A late message to a finished subagent is not an error |
| `c19ba83d` | `fix(tools): keep truncated output in a log and name the read offset` | Keep truncated tool output in a log and name the read offset |
| `53a55d58` | `feat(ui): carry activity text in the OSC 7501 title and stop sending msg` | Carry activity text in the OSC 7501 title and stop sending `msg` |
| `030c805a` | `fix(ui): honor BROWSER at every URL open` | Upstream `64da530d`: open links through `webbrowser` so `$BROWSER` is honored; deleted OpenAI and xAI auth files stay deleted |
| `507badf6` | `feat(memory): let a note grow by delta with append` | Upstream `aa522618`: `memory` `append` adds `content` to a note |
| `8c05a756` | `fix(skill): maki-plugin-dev points to the MCP docs for mcp.toml` | Upstream `766f19a9` |
| `2d3bcb55` | `fix(bash): the file tool note says the command still ran` | Upstream `21972d22` |
| `486165f5` | `chore(deps): update github actions` | Upstream `ea5d43a1` |
| `23838f9f` | `chore(deps): update ruff and ty` | Upstream `e7713663` |
| `aa3875d0` | `chore(scripts): use the renamed ty rule import-not-found` | Upstream `6cc81ac8` |
| `171ad665` | `fix(ui): keep a space between a flash and the path it squeezes` | Upstream `2f613353` |
| `6f70386c` | `fix(ui): explain why ctrl+z cannot suspend without a job control shell` | Upstream `2764b764` |
| `0ed0a5ba` | `Tell the model a background result wakes it` | Upstream `c56ad437` |
| `0c1de4d2` | `feat(plugins): webfetch keeps only the main element` | Upstream `4579a9de` |
| `842e3c7e` | `test(lua): skip the markdown compile in the content restore test` | Upstream `f5473e57` |
| `0c08dea3` | `feat(plugins): webfetch saves a long page and replies with its outline` | Upstream `7595d83d`. Session data dir stays readable as a whole |
| `6f25e139` | `fix(plugins): webfetch names a saved page by its call id` | Upstream `63eb2488` |
| `4b93d568` | `fix(plugins): webfetch cuts a saved line without spaces between characters` | Upstream `031bfc69` |
| `25f4caf1` | `fix(plugins): webfetch wraps a long line without copying its rest` | Upstream `d6fe503c` |
| `24edafde` | `feat(plugins): webfetch keeps pages up to 32 KB inline` | Upstream `515a7ab1` |
| `be764e43` | `feat(plugins): webfetch outline keeps the heading levels that fit and names grep` | Upstream `e38cfba6` |
| `9e7ac729` | `test: pass where the tempdir sits behind a symlink, as on macOS` | Upstream `f1c56007`, plugin-host half only |
| `9d40ce1a` | `refactor(ui): centre the modal with Rect::centered` | Upstream `106c4c11` |
| `a8e9c8ee` | `refactor(ui): use Block::bordered and HorizontalAlignment` | Upstream `4537e7a5` |
| `5834ae52` | `chore: ignore pending insta snapshots and document accepting them` | Upstream `b26287bd` |
| `41921402` | `build(deps): bump htmd to 0.7 and let it write tables unpadded` | Upstream `5737daa9` |

---

## 3. Core Fork Customizations and Affected Areas

Pay particular attention to the following potential conflicts and integration requirements when synchronizing with `upstream/main`:

### 3.1. Provider Consolidation Around the OpenAI Responses API

- **Affected files**: `maki-providers/`, `plugins/`, `site/docs/content/providers/`
- **Key changes**:
  - Remove all vendor-specific client implementations and plugins, including Anthropic, Google, Copilot, Z.AI, and xAI, consolidating them into `ResponsesProvider`.
  - Implement reasoning effort dialect mappings for OpenAI-family models (such as GPT-5.5, GPT-5.6, GPT-6, and Codex) in `maki-providers/src/providers/responses.rs`, using `dialect::GPT_5_6`, `dialect::GPT_6`, `dialect::CODEX`, and related dialects.
  - Support complete field parsing in dynamic `/models` discovery responses, including normalization between per-token and per-million-token pricing, vision support, reasoning flags and effort levels, and accelerated service tiers.

### 3.2. Built-in Tool Renaming

- **Affected files**: `maki-agent/src/tools/`, `plugins/`
- **Key changes**:
  - Rename the built-in directory listing tool from `list` to `list_dir` to avoid shadowing Python's built-in `list` in the sandbox.

### 3.3. ACP Model Caching and Discovery

- **Affected files**: `maki-acp/`
- **Key changes**:
  - Add a persistent local model discovery cache and wait for discovery on cold starts.
  - Support the `thought_level` session configuration option to select reasoning effort levels.

### 3.4. UI Customization and Display Enhancements

- **Affected files**: `maki-ui/`, `maki-config/`
- **Key changes**:
  - Token usage and cache statistics remain available. The fork omits monetary budgets, pricing, and cost displays. Fast mode uses `supports_fast` independently of pricing.
  - `prefer_model_name`: Prefer friendly model names (such as "GPT-6.1 Sol") over raw slugs in the status bar and model picker.
  - Context usage progress bar: Visualize the current session's context window usage in the status bar, for example, `[████░░░░░░] 40.0%/1.0M`.
  - Adaptive space for long notifications: Prioritize displaying the full flash notification in the status bar, automatically shrinking or hiding the persistent path and model displays when necessary.

### 3.5. CI and Release Workflow Simplification

- **Affected files**: `.github/workflows/`
- **Key changes**:
  - Limit builds and releases to `windows`, `linux`, and `mac-arm64`, removing targets such as NetBSD; trigger releases only on Git tags.

### 3.6. Interpreter, Sandbox and Read Tool Adaptations

- **Affected files**: `plugins/code_execution/`, `plugins/read/`, `maki-lua/`
- **Key changes**:
  - Update sandbox filesystem operations to use the renamed built-in `list_dir` tool.
  - Reframe `code_execution` sandbox as a minimal embedded Python subset (Monty), directing package/runtime tasks to host shell, injecting MCP libraries as pre-bound global objects, adding diagnostic hints for unsupported syntax and library calls, and providing an `open()` polyfill that absorbs defensive parameters.
  - Implement rule-based elision for `read` on large files (> 400 lines) without slice ranges, delegating directly to `index` for supported file types or head preview with navigation hints.

### 3.7. Storage & Per-Project Model Memory

- **Affected files**: `maki-storage/`, `maki-ui/`, `src/`
- **Key changes**:
  - Persist and restore the last used model and thinking level per model per project under `<state>/projects/<project-id>/`.

### 3.8. Math Rendering Ported from grok build (replaces vendored `txm`)

- **Affected files**: `maki-markdown/src/math/`, `maki-markdown/src/lib.rs`, `Cargo.toml`
- **Key changes**:
  - The initial fix for streaming-math panics vendored `txm` 0.1.6 with EOF/argument guards. That vendor was later **removed**: both grok build and codex CLI render math with self-contained, bounded, never-panicking LaTeX→Unicode converters, which fit terminal streaming better than a typesetting engine (and handle CJK `\text{...}` for free).
  - `maki-markdown/src/math/` now ports grok build's `xai-grok-markdown/src/latex` module (Apache-2.0, xai-org/grok-build): inline (`latex_to_unicode_inline`, single line) and display (`latex_to_unicode_display`, multi-line) entry points, 4 KiB input cap, depth cap 32, unknown commands degrade to bare names. Local extension: display-mode `\frac` stacks numerator/bar/denominator via `MathBox::push_fraction`; inline keeps linear/vulgar forms.
  - **Merge note**: upstream maki still depends on crates.io `txm`; merges touching `maki-markdown` math or the `txm` dependency must keep this port instead of re-adding `txm`.

---

## 4. Upstream Tracking and Synchronization Guide

Use the following workflow when fetching and integrating the latest commits from `upstream/main`:

### 4.1. Fetch Upstream Changes

```bash
git fetch upstream main
```

### 4.2. Review New Upstream Commits and Changes

```bash
# List upstream commits since the fork point
git log --oneline 70348ec0a50b84544003cb119550778652e0d7d8..upstream/main

# Show a summary of upstream changes since the fork point
git diff 70348ec0a50b84544003cb119550778652e0d7d8..upstream/main --stat
```

### 4.3. Recommended Synchronization Options

#### Option A: Rebase

Use this option to maintain a clean commit history when preserving existing merge commits is not required:

```bash
# Switch branches and verify that the working tree is clean
git checkout main
git status

# Rebase onto the latest upstream main branch
git rebase upstream/main
```

> **Conflict resolution priorities**:
>
> - If upstream modifies a removed provider (such as `maki-providers/src/providers/anthropic`), discard those changes or retain the local deletion when resolving rebase conflicts.
> - If upstream updates shared modules such as the agent core, UI, interpreter, or configuration system, preserve local changes related to `list_dir` and the Responses API.

#### Option B: Selective Integration / Cherry-pick

Use cherry-pick when only specific upstream bug fixes or features are needed:

```bash
git cherry-pick <upstream-commit-sha>
```

### 4.4. Update This Document After Synchronization

After synchronization, run:

```bash
git merge-base main upstream/main
```

Update Section 1 with the resulting commit SHA, date, and commit message to provide a reference for the next synchronization.
