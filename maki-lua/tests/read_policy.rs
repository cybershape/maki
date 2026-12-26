use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::sync::Arc;

use maki_agent::tools::test_support::stub_ctx;
use maki_agent::tools::{ToolContext, ToolOutputMode, ToolRegistry};
use maki_agent::{AgentMode, ToolOutput};
use maki_config::PluginsConfig;
use maki_lua::PluginHost;
use maki_lua::test_support::runtime;
use serde_json::json;
use tempfile::tempdir;

const READ_PLUGIN_SRC: &str = include_str!("../../plugins/read/init.lua");

fn setup(index_handler: &str) -> (Arc<ToolRegistry>, PluginHost) {
    let reg = Arc::new(ToolRegistry::new());
    let host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_source("read", READ_PLUGIN_SRC)
        .expect("read plugin should load");
    if !index_handler.is_empty() {
        host.load_source(
            "index_fixture",
            &format!(
                r#"
maki.api.register_tool({{
    name = "index",
    description = "index fixture",
    schema = {{ type = "object", properties = {{ path = {{ type = "string" }} }} }},
    handler = {index_handler},
}})
"#
            ),
        )
        .expect("index fixture should load");
    }
    (reg, host)
}

fn exec_read(
    reg: &Arc<ToolRegistry>,
    path: &std::path::Path,
    offset: i64,
    limit: i64,
    ctx_modifier: impl FnOnce(&mut ToolContext),
) -> Result<String, String> {
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.registry = Arc::clone(reg);
    ctx_modifier(&mut ctx);
    let entry = reg.get("read").expect("read tool registered");
    let input = json!({
        "path": path.to_str().unwrap(),
        "offset": offset,
        "limit": limit,
    });
    let inv = entry.tool.parse(&input).expect("parse failed");
    runtime()
        .block_on(inv.execute(&ctx))
        .output
        .map(|out| match out {
            ToolOutput::Plain(s) => s.text,
            other => panic!("unexpected output: {other:?}"),
        })
}

fn create_lines_file(path: &std::path::Path, count: usize) {
    let mut content = String::new();
    for i in 1..=count {
        content.push_str(&format!("line {i}\n"));
    }
    fs::write(path, content).unwrap();
}

#[test]
fn read_accepts_a_path_relative_to_the_working_directory() {
    let (reg, _host) = setup("");
    let path = Path::new("Cargo.toml");
    let manifest = fs::read_to_string(path).unwrap();
    let out = exec_read(&reg, path, 1, 1, |_| {}).unwrap();
    assert!(out.contains(&format!("1: {}", manifest.lines().next().unwrap())));
}

#[test_case::test_case(false ; "compact")]
#[test_case::test_case(true ; "full")]
fn negative_offset_keeps_first_line_validation(full: bool) {
    const INVALID_TEXT: &str = "read error: non-utf8 content; use read_bytes";
    let (reg, _host) = setup("");
    let dir = tempdir().unwrap();
    let file = dir.path().join("log.txt");
    fs::write(
        &file,
        [b"bad\xff\n".as_slice(), &b"good\n".repeat(300)].concat(),
    )
    .unwrap();
    let err = exec_read(&reg, &file, -1, 1, |ctx| {
        if full {
            ctx.output_mode = ToolOutputMode::Full;
        }
    });
    assert_eq!(err.as_deref().map_err(String::as_str), Err(INVALID_TEXT));
}

#[test]
fn paged_reads_recount_same_size_edits() {
    let (reg, _host) = setup("");
    let dir = tempdir().unwrap();
    let file = dir.path().join("log.txt");
    fs::write(&file, "a\nb\nc").unwrap();
    let modified = fs::metadata(&file).unwrap().modified().unwrap();
    assert_eq!(exec_read(&reg, &file, -1, 1, |_| {}).unwrap(), "3: c");
    fs::write(&file, "abc\nd").unwrap();
    fs::File::options()
        .write(true)
        .open(&file)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert_eq!(exec_read(&reg, &file, -1, 1, |_| {}).unwrap(), "2: d");
}

#[test]
fn small_file_reads_completely_without_elision() {
    let (reg, _host) = setup("");
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("small.rs");
    create_lines_file(&file_path, 400);

    let out = exec_read(&reg, &file_path, 1, 0, |_| {}).unwrap();
    assert!(!out.contains("Note:"));
    assert!(out.contains("1: line 1"));
    assert!(out.contains("400: line 400"));
    assert!(!out.contains("Truncated lines:"));
}

#[test]
fn large_file_with_targeted_slice_reads_without_elision() {
    let (reg, _host) = setup("");
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("large.rs");
    create_lines_file(&file_path, 500);

    let out = exec_read(&reg, &file_path, 1, 50, |_| {}).unwrap();
    assert!(!out.contains("Note:"));
    assert!(out.contains("1: line 1"));
    assert!(out.contains("50: line 50"));
    assert!(!out.contains("51: line 51"));
    assert!(out.contains("Truncated lines: 51-500. Use offset=51 to read further."));
}

#[test_case::test_case(0 ; "unbounded")]
#[test_case::test_case(450 ; "large_explicit_slice")]
fn large_file_with_indexable_type_returns_index_skeleton(limit: i64) {
    let index_handler = r#"function(input)
        local path = input.path or ""
        if path:match("%.rs$") then
            return "fn main() [1-10]\nfn helper() [12-50]"
        end
        return { llm_output = "Unsupported file type", is_error = true }
    end"#;
    let (reg, _host) = setup(index_handler);
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("large.rs");
    create_lines_file(&file_path, 500);

    let out = exec_read(&reg, &file_path, 1, limit, |_| {}).unwrap();
    assert!(out.contains(&format!("Compact read (limit={limit})")));
    assert!(out.contains("500 lines"));
    assert!(out.contains("fn main() [1-10]"));
    assert!(out.contains("fn helper() [12-50]"));
    assert!(!out.contains("500: line 500"));
}

#[test]
fn large_file_unbounded_with_unsupported_index_type_returns_head_elision() {
    let index_handler = r#"function(input)
        local path = input.path or ""
        if path:match("%.rs$") then
            return "fn main() [1-10]"
        end
        return { llm_output = "Unsupported file type: .txt. Use the read tool instead.", is_error = true }
    end"#;
    let (reg, _host) = setup(index_handler);
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("large.txt");
    create_lines_file(&file_path, 500);

    let out = exec_read(&reg, &file_path, 1, 0, |_| {}).unwrap();
    assert!(out.contains("Note:"));
    assert!(out.contains("500 lines"));
    assert!(out.contains("showing lines 1-200"));
    assert!(out.contains("1: line 1"));
    assert!(out.contains("200: line 200"));
    assert!(!out.contains("201: line 201"));
    assert!(out.contains("Truncated lines: 201-500. Use offset=201 to read further."));
}

#[test]
fn large_file_targeted_non_initial_offset_returns_slice_not_index() {
    let index_handler = r#"function(input)
        return "fn main() [1-10]"
    end"#;
    let (reg, _host) = setup(index_handler);
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("large.rs");
    create_lines_file(&file_path, 500);

    let out = exec_read(&reg, &file_path, 100, 0, |_| {}).unwrap();
    assert!(out.contains("Note:"));
    assert!(out.contains("showing lines 100-299"));
    assert!(out.contains("100: line 100"));
    assert!(out.contains("299: line 299"));
    assert!(!out.contains("300: line 300"));
    assert!(!out.contains("fn main() [1-10]"));
    assert!(out.contains("Truncated lines: 300-500. Use offset=300 to read further."));
}

#[test]
fn full_output_mode_bypasses_elision() {
    let (reg, _host) = setup("");
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("large.rs");
    create_lines_file(&file_path, 500);

    let out = exec_read(&reg, &file_path, 1, 0, |ctx| {
        ctx.output_mode = ToolOutputMode::Full;
    })
    .unwrap();
    assert!(!out.contains("Note:"));
    assert!(out.contains("1: line 1"));
    assert!(out.contains("500: line 500"));
}

const COMPACT_BYTE_LIMIT: usize = 50 * 1024;

#[test]
fn large_file_unbounded_with_oversized_index_caps_output_and_keeps_hint() {
    let index_handler = r#"function(input, ctx)
        assert(ctx:output_mode() == "compact", "read should invoke index in compact mode")
        local lines = {}
        for i = 1, 1500 do
            lines[i] = string.format("fn item_%04d_%s() [%d-%d]", i, string.rep("x", 32), i, i)
        end
        return table.concat(lines, "\n")
    end"#;
    let (reg, _host) = setup(index_handler);
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("large.rs");
    create_lines_file(&file_path, 500);

    let out = exec_read(&reg, &file_path, 1, 0, |_| {}).unwrap();
    assert!(
        out.len() <= COMPACT_BYTE_LIMIT,
        "expected <= {COMPACT_BYTE_LIMIT} bytes, got {}",
        out.len()
    );
    assert!(out.contains("[truncated "), "got: {out}");
    assert!(
        out.contains("Hint: Call `read` with `offset` and `limit`"),
        "expected Hint footer to be preserved, got tail: {}",
        &out[out.len().saturating_sub(300)..]
    );
}

fn exec_index(
    reg: &Arc<ToolRegistry>,
    path: &std::path::Path,
    ctx_modifier: impl FnOnce(&mut ToolContext),
) -> Result<String, String> {
    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.registry = Arc::clone(reg);
    ctx_modifier(&mut ctx);
    let entry = reg.get("index").expect("index tool registered");
    let inv = entry
        .tool
        .parse(&json!({ "path": path.to_str().unwrap() }))
        .expect("parse failed");
    runtime()
        .block_on(inv.execute(&ctx))
        .output
        .map(|out| match out {
            ToolOutput::Plain(s) => s.text,
            other => panic!("unexpected output: {other:?}"),
        })
}

#[test]
fn builtin_index_and_read_cap_oversized_skeleton_in_compact_mode() {
    let reg = Arc::new(ToolRegistry::new());
    let mut host = PluginHost::new(Arc::clone(&reg)).unwrap();
    host.load_builtins(&PluginsConfig::from_plugins(HashMap::new()))
        .unwrap();

    let dir = tempdir().unwrap();
    let file_path = dir.path().join("huge.md");
    let mut md = String::new();
    for i in 1..=1200 {
        md.push_str(&format!("## Section {i:04} {}\n\nbody\n\n", "x".repeat(45)));
    }
    fs::write(&file_path, md).unwrap();

    let index_compact = exec_index(&reg, &file_path, |_| {}).unwrap();
    assert!(
        index_compact.len() <= COMPACT_BYTE_LIMIT + 64,
        "compact index should be capped near 50KB, got {}",
        index_compact.len()
    );
    assert!(index_compact.contains("[truncated "));

    let index_full = exec_index(&reg, &file_path, |ctx| {
        ctx.output_mode = ToolOutputMode::Full;
    })
    .unwrap();
    assert!(
        index_full.len() > COMPACT_BYTE_LIMIT + 1024,
        "full mode index should remain uncapped, got {}",
        index_full.len()
    );
    assert!(!index_full.contains("[truncated "));

    let read_compact = exec_read(&reg, &file_path, 1, 0, |_| {}).unwrap();
    assert!(
        read_compact.len() <= COMPACT_BYTE_LIMIT,
        "read index fallback should be <= {COMPACT_BYTE_LIMIT}, got {}",
        read_compact.len()
    );
    assert!(read_compact.contains("[truncated "));
    assert!(read_compact.contains("Hint: Call `read` with `offset` and `limit`"));
}

fn parse_trunc_next_offset(output: &str, expected_end: usize) -> usize {
    let marker = "Truncated lines: ";
    let idx = output
        .rfind(marker)
        .unwrap_or_else(|| panic!("missing `{marker}` in output"));
    let rest = &output[idx + marker.len()..];
    let (range, _) = rest.split_once('.').expect("missing `.` after range");
    let (start_str, end_str) = range.split_once('-').expect("missing `-` in range");
    assert_eq!(
        end_str.parse::<usize>().unwrap(),
        expected_end,
        "unexpected truncation end in `{range}`"
    );
    let next_offset = start_str.parse::<usize>().unwrap();
    assert!(
        output.contains(&format!("Use offset={next_offset} to read further.")),
        "missing continuation hint for offset={next_offset}"
    );
    next_offset
}

#[test]
fn targeted_slice_with_dense_cjk_caps_bytes_and_advances_offset() {
    let (reg, _host) = setup("");
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("cjk.md");
    let cjk_chunk = "测试中文内容".repeat(14);
    let mut content = String::new();
    for i in 1..=400 {
        content.push_str(&format!("第{i}行 {cjk_chunk}\n"));
    }
    fs::write(&file_path, &content).unwrap();

    let mut seen_lines = 0usize;
    let mut page_count = 0usize;
    let mut offset = 1usize;
    loop {
        let page = exec_read(&reg, &file_path, offset as i64, 400, |_| {}).unwrap();
        page_count += 1;
        assert!(
            page.len() <= COMPACT_BYTE_LIMIT,
            "page {page_count} exceeded byte cap: {}",
            page.len()
        );
        assert!(
            page.contains(&format!("{offset}: 第{offset}行")),
            "page {page_count} did not start at expected line {offset}"
        );
        if page.contains("Truncated lines:") {
            let next_offset = parse_trunc_next_offset(&page, 400);
            assert!(next_offset > offset && next_offset <= 400);
            let last_shown = next_offset - 1;
            assert!(page.contains(&format!("{last_shown}: 第{last_shown}行")));
            assert!(!page.contains(&format!("{next_offset}: 第{next_offset}行")));
            seen_lines += next_offset - offset;
            offset = next_offset;
        } else {
            assert!(page.contains("400: 第400行"));
            seen_lines += 400 - offset + 1;
            break;
        }
    }
    assert!(page_count >= 2, "expected multiple pages, got {page_count}");
    assert_eq!(seen_lines, 400);

    let full_page = exec_read(&reg, &file_path, 1, 400, |ctx| {
        ctx.output_mode = ToolOutputMode::Full;
    })
    .unwrap();
    assert!(
        full_page.len() > COMPACT_BYTE_LIMIT,
        "full mode should not be capped at 50KB, got {}",
        full_page.len()
    );
    assert!(full_page.contains("400: 第400行"));
}

#[test]
fn head_elision_with_dense_cjk_caps_bytes_and_aligns_header_and_footer() {
    let index_handler = r#"function()
        return { llm_output = "Unsupported file type: .txt. Use the read tool instead.", is_error = true }
    end"#;
    let (reg, _host) = setup(index_handler);
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("dense.txt");
    let cjk_chunk = "中文长行测试内容".repeat(18);
    let mut content = String::new();
    for i in 1..=500 {
        content.push_str(&format!("行{i} {cjk_chunk}\n"));
    }
    fs::write(&file_path, &content).unwrap();

    let out = exec_read(&reg, &file_path, 1, 0, |_| {}).unwrap();
    assert!(
        out.len() <= COMPACT_BYTE_LIMIT,
        "head elision exceeded byte cap: {}",
        out.len()
    );
    let next_offset = parse_trunc_next_offset(&out, 500);
    let shown_end = next_offset - 1;
    assert!(
        out.contains(&format!("showing lines 1-{shown_end}.")),
        "header range did not match truncated body: {out}"
    );
    assert!(out.contains(&format!("{shown_end}: 行{shown_end}")));
    assert!(!out.contains(&format!("{next_offset}: 行{next_offset}")));
}

#[test]
fn near_limit_exact_fit_does_not_falsely_truncate() {
    const BYTE_CAP: usize = 2048;
    let (reg, _host) = setup("");
    let dir = tempdir().unwrap();
    let file_path = dir.path().join("boundary.txt");
    let mut content = String::new();
    for _ in 1..=9 {
        content.push_str(&"x".repeat(217));
        content.push('\n');
    }
    content.push_str("end\n");
    fs::write(&file_path, &content).unwrap();

    let out = exec_read(&reg, &file_path, 1, 10, |ctx| {
        ctx.config.max_output_bytes = BYTE_CAP;
    })
    .unwrap();
    assert!(
        out.len() <= BYTE_CAP,
        "output exceeded cap: {} > {BYTE_CAP}",
        out.len()
    );
    assert!(out.contains("10: end"), "last line should fit: {out}");
    assert!(
        !out.contains("Truncated lines:"),
        "exact fit should not emit truncation footer: {out}"
    );
}

#[test]
fn read_of_aliased_instruction_file_skips_reinjecting_instructions() {
    let (reg, _host) = setup("");
    let dir = tempfile::Builder::new()
        .prefix(".read-instr-")
        .tempdir_in(std::env::current_dir().unwrap())
        .unwrap();
    let agents = dir.path().join("AGENTS.md");
    let alias = dir.path().join("alias.md");
    fs::write(&agents, "line 1\nline 2\nline 3\n").unwrap();
    fs::hard_link(&agents, &alias).unwrap();

    let mut ctx = stub_ctx(&AgentMode::Build);
    ctx.registry = Arc::clone(&reg);
    let entry = reg.get("read").expect("read tool registered");
    let input = json!({
        "path": alias.to_str().unwrap(),
        "offset": 1,
        "limit": 1,
    });
    let inv = entry.tool.parse(&input).expect("parse failed");
    let out = runtime()
        .block_on(inv.execute(&ctx))
        .output
        .map(|o| match o {
            ToolOutput::Plain(s) => s.text,
            other => panic!("unexpected output: {other:?}"),
        })
        .unwrap();
    assert!(out.contains("1: line 1"));
    assert!(
        ctx.call_instructions.take().is_empty(),
        "reading an aliased instruction file must not inject AGENTS.md again"
    );
}
