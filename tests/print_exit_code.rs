use std::process::{Command, Stdio};

use maki_providers::test_support::{Canned, isolated_home, serve};

const MODELS: Canned = Canned::at(
    "/v1/models",
    Canned::json(200, r#"{"data":[{"id":"test-model"}]}"#),
);
/// A 400, which no provider retries.
const REFUSED: Canned = Canned::at(
    "/v1/responses",
    Canned::json(
        400,
        r#"{"type":"error","error":{"type":"invalid_request_error","message":"refused by the test"}}"#,
    ),
);
const FAILED_RUN: i32 = 1;

#[test]
fn a_failed_print_run_exits_non_zero() {
    let home = isolated_home();
    let (base_url, _requests) = serve(&[MODELS, REFUSED]);

    let output = Command::new(env!("CARGO_BIN_EXE_maki"))
        .args(["-p", "--no-plugins", "--output-format", "json"])
        .args(["-m", "responses/test-model", "hi"])
        .current_dir(home.path())
        .env("OPENAI_API_KEY", "test")
        .env("RESPONSES_BASE_URL", base_url)
        .stdin(Stdio::null())
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);

    assert!(stdout.contains(r#""is_error":true"#), "{output:?}");
    assert_eq!(output.status.code(), Some(FAILED_RUN), "{output:?}");
}
