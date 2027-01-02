#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use maki_providers::test_support::{Canned, isolated_home, serve};
use serde_json::{Value, json};
use test_case::test_case;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::time::timeout;
use tui_test::logger::Logger;
use tui_test::terminal::emu::{KeyboardMode, TerminalMode};
use tui_test::{
    Backend, Engine, KeyAction, LocatorQuery, Operation, OperationResult, RunOptions, State,
    Timeouts,
};
use unicode_width::UnicodeWidthStr;

const ARROW: &str = "↗";
const USAGE: &str = "↑ 10 ↓ 5";
const TERMINAL: &str = "t3";
const TIMEOUT_MS: u64 = 30_000;
const PROMPT: &str = "hello from the pty";
const REPLY: &str = "canned reply on screen";
const QUIT_KEY: &str = "Ctrl+C";
/// Shown until the turn ends. Before that, the quit key only cancels the turn.
const QUEUE_HINT: &str = "Queue another prompt...";
const RESPONSES_PATH: &str = "/v1/responses";
const MODELS_PATH: &str = "/v1/models";
const MODEL: &str = "test-model";
const MODEL_SPEC: &str = "responses/test-model";
const TTY_RESTORED: &str = "line settings restored";
/// Raw mode is only visible to the shell maki returns to.
const FROM_A_SHELL: &str = r#"before=$(stty -g)
"$0" "$@"
code=$?
[ "$before" = "$(stty -g)" ] && echo "line settings restored"
exit $code"#;

const ANSWER: Canned = Canned::sse(concat!(
    "event: response.output_item.added\n",
    r#"data: {"output_index":0,"item":{"id":"msg_1","type":"message","role":"assistant","content":[]}}"#,
    "\n\nevent: response.output_text.delta\n",
    r#"data: {"output_index":0,"content_index":0,"delta":"canned reply on screen"}"#,
    "\n\nevent: response.completed\n",
    r#"data: {"response":{"status":"completed","usage":{"input_tokens":10,"output_tokens":5}}}"#,
    "\n\n",
));

const SCRIPT: &[Canned] = &[
    Canned::at(RESPONSES_PATH, ANSWER),
    Canned::at(
        MODELS_PATH,
        Canned::json(200, r#"{"data":[{"id":"test-model"}]}"#),
    ),
];

fn state(tui: &Engine) -> Box<State> {
    match tui.execute(Operation::State) {
        Ok(OperationResult::State(state)) => state,
        other => panic!("no terminal state: {other:?}"),
    }
}

async fn core_rpc(listener: &UnixListener, method: &str, result: Value) -> Value {
    let (stream, _) = listener.accept().await.unwrap();
    let mut stream = BufReader::new(stream);
    for (name, response) in [
        ("hello", json!({"generation": 1, "framed": false})),
        (method, result),
    ] {
        let mut line = String::new();
        stream.read_line(&mut line).await.unwrap();
        let request: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(request["method"], name);
        let reply = json!({"id":request["id"], "jsonrpc":"2.0", "result":response});
        stream
            .write_all(format!("{reply}\n").as_bytes())
            .await
            .unwrap();
        if name == method {
            return request["params"].clone();
        }
    }
    unreachable!()
}

async fn check_reply_pane(listener: &UnixListener) {
    let labels = json!({"herdr.space": "s2", "herdr.tab": "tab4"});
    let mut source = labels.clone();
    source["maki.launch_owner"] = json!("private");
    let get = core_rpc(listener, "terminal.get", json!({"labels":source})).await;
    assert_eq!(get["terminal"], TERMINAL);
    let run = core_rpc(listener, "terminal.run", json!({"address":"t4"})).await;
    assert_eq!(run["labels"], labels);
    assert_eq!(run["caller"], TERMINAL);
    assert_eq!(run["no_parent"], true);
    assert_eq!(run["env"], json!({}));
    assert_eq!(run["argv"][1], "--herdr-reply");
    assert!(!run.to_string().contains(REPLY));
    let mut data = Vec::new();
    UnixStream::connect(run["argv"][2].as_str().unwrap())
        .await
        .unwrap()
        .read_to_end(&mut data)
        .await
        .unwrap();
    let reply: Value = serde_json::from_slice(&data).unwrap();
    assert_eq!(reply["markdown"], REPLY);
}

#[test_case(false ; "standalone")]
#[test_case(true ; "herdr")]
#[tokio::test]
async fn a_prompt_is_answered_and_quitting_restores_the_terminal(herdr: bool) {
    let home = isolated_home();
    let (base_url, requests) = serve(SCRIPT);
    let socket = home.path().join("core.sock");
    let listener = herdr.then(|| UnixListener::bind(&socket).unwrap());
    let tui = Engine::new(
        "maki".into(),
        Arc::new(Logger::disabled()),
        home.path().join("maki.cast"),
    );
    let execute = |operation| {
        tui.execute(operation)
            .unwrap_or_else(|error| panic!("{error}\n{}", state(&tui).text));
    };
    let wait_for = |text: &str| {
        execute(Operation::WaitLocator {
            query: LocatorQuery::text(text),
            not: false,
            timeout_ms: None,
        });
    };

    let run = |resume: bool| {
        let mut args = vec![
            "-c".into(),
            FROM_A_SHELL.into(),
            env!("CARGO_BIN_EXE_maki").into(),
            "-m".into(),
            MODEL_SPEC.into(),
        ];
        if resume {
            args.push("--continue".into());
        }
        execute(Operation::Run(RunOptions {
            backend: Backend::default(),
            program: "sh".into(),
            args,
            profile: Default::default(),
            cols: 100,
            rows: 30,
            cwd: Some(home.path().to_string_lossy().into_owned()),
            env: vec![
                (
                    "HC_TERMINAL_ID".into(),
                    if herdr { TERMINAL } else { "" }.into(),
                ),
                (
                    "HC_TERMINAL_SOCKET".into(),
                    if herdr {
                        socket.to_string_lossy().into_owned()
                    } else {
                        String::new()
                    },
                ),
                ("HC_SOCKET".into(), String::new()),
                ("OPENAI_API_KEY".into(), "test".into()),
                ("RESPONSES_BASE_URL".into(), base_url.clone()),
                // A dead port, so startup neither downloads anything nor lists
                // models with real keys from the environment.
                ("HTTPS_PROXY".into(), "http://127.0.0.1:1".into()),
            ],
            wait_ready: None,
            restart: resume,
            timeouts: Timeouts {
                text: Some(TIMEOUT_MS),
                exit: Some(TIMEOUT_MS),
                ..Timeouts::default()
            },
            recording: Default::default(),
            style: Default::default(),
        }));
    };
    let quit = || {
        execute(Operation::Key {
            keys: vec![QUIT_KEY.into()],
            action: KeyAction::Press,
        });
        execute(Operation::WaitExit { timeout_ms: None });
    };
    run(false);
    wait_for(MODEL);
    let up = state(&tui);
    for mode in ["alternate_screen", "bracketed_paste", "focus_events"] {
        assert!(up.modes[mode], "{mode}");
    }

    execute(Operation::Submit {
        data: Some(PROMPT.into()),
    });
    wait_for(REPLY);
    execute(Operation::WaitLocator {
        query: LocatorQuery::text(QUEUE_HINT),
        not: true,
        timeout_ms: None,
    });
    wait_for(USAGE);
    let stats = || {
        let screen = state(&tui);
        let mut lines = screen.text.lines().filter(|line| line.contains(USAGE));
        let line = lines.next().unwrap().trim().to_owned();
        assert!(lines.next().is_none());
        line
    };
    let resume = || {
        let live = stats();
        assert_eq!(live.contains(ARROW), herdr);
        quit();
        run(true);
        wait_for(REPLY);
        wait_for(USAGE);
        assert_eq!(stats(), live);
    };
    if let Some(listener) = listener {
        wait_for(ARROW);
        let click_arrow = || {
            let screen = state(&tui);
            let (row, prefix) = screen
                .text
                .lines()
                .enumerate()
                .find_map(|(row, line)| line.split_once(ARROW).map(|(prefix, _)| (row + 1, prefix)))
                .unwrap();
            let col = prefix.width() + 1;
            execute(Operation::Write {
                data: format!("\x1b[<0;{col};{row}M\x1b[<0;{col};{row}m"),
            });
        };
        let wait = Duration::from_millis(TIMEOUT_MS);
        click_arrow();
        timeout(
            wait,
            core_rpc(
                &listener,
                "terminal.get",
                json!({"labels":{"herdr.space":"s2"}}),
            ),
        )
        .await
        .unwrap();
        wait_for("has no space or tab");
        click_arrow();
        timeout(wait, check_reply_pane(&listener)).await.unwrap();
        resume();
        click_arrow();
        timeout(wait, check_reply_pane(&listener)).await.unwrap();
    } else {
        resume();
        assert!(!state(&tui).text.contains(ARROW));
    }
    quit();

    let left = state(&tui);
    for mode in TerminalMode::ALL {
        assert_eq!(left.modes[mode.name()], mode.default_enabled(), "{mode:?}");
    }
    assert_eq!(left.mouse_mode, "none");
    assert_eq!(tui.frame().unwrap().keyboard_mode, KeyboardMode::empty());
    assert!(left.text.contains(TTY_RESTORED), "{}", left.text);
    assert_eq!(left.exited, Some(0), "{}", left.text);
    let requests = requests.lock().unwrap();
    let sent = requests
        .iter()
        .find(|request| request.path == RESPONSES_PATH)
        .expect("the prompt was sent");
    assert!(String::from_utf8_lossy(&sent.body).contains(PROMPT));
}
