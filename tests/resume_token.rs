use std::process::{Command, Stdio};

use maki_providers::test_support::{Canned, isolated_home, serve};

const TOKEN_VAR: &str = "OSC7577_TOKEN";
const TOKEN: &str = "dummy-token-replace-me";
const NO_TOKEN: &str = "token=[]";
const MODELS: Canned = Canned::at(
    "/v1/models",
    Canned::json(200, r#"{"data":[{"id":"test-model"}]}"#),
);
const PRINT_TOKEN: Canned = Canned::at(
    "/v1/responses",
    Canned::sse(concat!(
        "event: response.output_item.added\n",
        r#"data: {"output_index":0,"item":{"id":"fc_1","type":"function_call","call_id":"call_1","name":"bash","arguments":""}}"#,
        "\n\nevent: response.function_call_arguments.done\n",
        r#"data: {"output_index":0,"call_id":"call_1","arguments":"{\"command\":\"echo token=[$OSC7577_TOKEN]\"}"}"#,
        "\n\nevent: response.completed\n",
        r#"data: {"response":{"status":"completed","usage":{"input_tokens":1,"output_tokens":1}}}"#,
        "\n\n",
    )),
);
const STOP: Canned = Canned::at(
    "/v1/responses",
    Canned::json(
        400,
        r#"{"error":{"type":"invalid_request_error","message":"the test has what it needs"}}"#,
    ),
);

#[test]
fn a_tool_does_not_inherit_the_resume_token() {
    let home = isolated_home();
    let (base_url, requests) = serve(&[MODELS, PRINT_TOKEN, STOP]);

    let output = Command::new(env!("CARGO_BIN_EXE_maki"))
        .args(["-p", "--no-plugins", "--yolo"])
        .args(["-m", "responses/test-model", "hi"])
        .current_dir(home.path())
        .env("OPENAI_API_KEY", "test")
        .env("RESPONSES_BASE_URL", base_url)
        .env(TOKEN_VAR, TOKEN)
        .stdin(Stdio::null())
        .output()
        .unwrap();

    let requests = requests.lock().unwrap();
    let input = &requests.last().unwrap().json()["input"];
    let tool_result = input.as_array().unwrap().last().unwrap().to_string();

    assert!(tool_result.contains(NO_TOKEN), "{tool_result} {output:?}");
}
