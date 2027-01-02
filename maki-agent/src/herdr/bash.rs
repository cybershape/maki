use std::collections::BTreeMap;
use std::env;
use std::ffi::OsString;
use std::fs;
use std::io;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, absolute};
use std::process::{Command, Stdio};

use maki_storage::eprint;
use maki_storage::id::MakiId;
use rustix::process::geteuid;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt, stderr, stdout};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command as AsyncCommand;
use tokio::signal::unix::{SignalKind, signal};
use tokio::time::timeout;

use super::{Core, LaunchConfig, LaunchKind, RPC_TIMEOUT};
use crate::child_guard::ChildGuard;
use crate::parent_mode::private_dir;
use crate::{CancelToken, TaskEnd};

const WORKER_FLAG: &str = "--herdr-bash";
const SOCKET: &str = "bash.sock";
const STDOUT: u8 = 1;
const STDERR: u8 = 2;
const EXIT: u8 = 3;
const CHUNK: usize = 8192;
const MAX_REQUEST: usize = 32 * 1024 * 1024;
const INVALID_FRAME: &str = "invalid Herdr Bash frame";
const TERMINAL_VARS: &[&str] = &["HC_TERMINAL_ID", "HC_TERMINAL_SOCKET"];
const COMMAND_PREFIX: &str = "$ ";
const COMMAND_SEPARATOR: &str = "\n\n";

#[derive(Serialize, Deserialize)]
struct Request {
    script: String,
    description: String,
    env: Vec<(Vec<u8>, Vec<u8>)>,
}

impl Request {
    fn new(script: String, description: String, command: &Command) -> Self {
        let mut env: BTreeMap<_, _> = env::vars_os().collect();
        for (key, value) in command.get_envs() {
            if let Some(value) = value {
                env.insert(key.to_owned(), value.to_owned());
            } else {
                env.remove(key);
            }
        }
        Self {
            script,
            description,
            env: env
                .into_iter()
                .map(|(k, v)| (k.into_vec(), v.into_vec()))
                .collect(),
        }
    }
}

pub async fn run(
    command: Command,
    script: String,
    description: String,
    out: impl AsyncWrite + Unpin,
    err: impl AsyncWrite + Unpin,
    cancel: CancelToken,
) -> io::Result<i32> {
    let dir = private_dir()?;
    let socket = dir.path().join(SOCKET);
    let listener = UnixListener::bind(&socket)?;
    let mut name = format!("bash-{}", MakiId::generate());
    name.make_ascii_lowercase();
    let launch = LaunchConfig {
        name: Some(name),
        args: vec![
            WORKER_FLAG.into(),
            socket
                .to_str()
                .ok_or_else(|| io::Error::other("non-UTF-8 Bash socket"))?
                .into(),
        ],
        cwd: command.get_current_dir().map(absolute).transpose()?,
        ..LaunchConfig::default()
    };
    let request = Request::new(script, description, &command);
    let core = Core::discover();
    let serve = async {
        core.launch_terminal(launch, LaunchKind::Bash)
            .await
            .map_err(io::Error::other)?;
        let mut stream = timeout(RPC_TIMEOUT, async {
            let (mut stream, _) = listener.accept().await?;
            check_peer(&stream)?;
            let data = serde_json::to_vec(&request)?;
            if data.len() > MAX_REQUEST {
                return Err(io::Error::other("Herdr Bash request too large"));
            }
            stream.write_u32(data.len() as u32).await?;
            stream.write_all(&data).await?;
            Ok::<_, io::Error>(stream)
        })
        .await??;
        drop(listener);
        drop(dir);
        receive(&mut stream, out, err).await
    };
    tokio::select! {
        biased;
        () = cancel.cancelled() => Ok(-1),
        result = serve => result,
    }
}

fn check_peer(stream: &UnixStream) -> io::Result<()> {
    if stream.peer_cred()?.uid() != geteuid().as_raw() {
        return Err(io::Error::other("unexpected Herdr Bash peer"));
    }
    Ok(())
}

async fn receive(
    stream: &mut UnixStream,
    mut out: impl AsyncWrite + Unpin,
    mut err: impl AsyncWrite + Unpin,
) -> io::Result<i32> {
    let mut buf = [0; CHUNK];
    loop {
        let channel = stream.read_u8().await?;
        if channel == EXIT {
            return stream.read_i32().await;
        }
        let len = stream.read_u16().await? as usize;
        let bytes = buf
            .get_mut(..len)
            .ok_or_else(|| io::Error::other(INVALID_FRAME))?;
        stream.read_exact(bytes).await?;
        match channel {
            STDOUT => out.write_all(bytes).await?,
            STDERR => err.write_all(bytes).await?,
            _ => return Err(io::Error::other(INVALID_FRAME)),
        }
    }
}

pub async fn worker<F: FnOnce(TaskEnd)>(
    path: &Path,
    on_start: impl FnOnce(&str) -> F,
) -> io::Result<i32> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("invalid Herdr Bash socket"))?;
    let meta = fs::symlink_metadata(dir)?;
    if !path.is_absolute()
        || !meta.is_dir()
        || meta.uid() != geteuid().as_raw()
        || meta.mode() & 0o077 != 0
    {
        return Err(io::Error::other(
            "Herdr Bash requires a private socket directory",
        ));
    }
    let (mut stream, request) = timeout(RPC_TIMEOUT, async {
        let mut stream = UnixStream::connect(path).await?;
        check_peer(&stream)?;
        let len = stream.read_u32().await? as usize;
        if len > MAX_REQUEST {
            return Err(io::Error::other("Herdr Bash request too large"));
        }
        let mut data = vec![0; len];
        stream.read_exact(&mut data).await?;
        Ok::<_, io::Error>((stream, serde_json::from_slice::<Request>(&data)?))
    })
    .await??;
    let finish = on_start(&request.description);
    let mut out = stdout();
    let _ = write_command_header(&mut out, &request.script).await;
    let result = execute(&mut stream, request, out, stderr()).await;
    finish(match result {
        Ok(Some(0)) => TaskEnd::Finished,
        Ok(None) => TaskEnd::Cancelled,
        _ => TaskEnd::Failed,
    });
    let code = match result {
        Ok(code) => code.unwrap_or(-1),
        Err(error) => {
            let message = format!("Herdr Bash worker: {error}\n");
            let bytes = message.as_bytes();
            for chunk in bytes.chunks(CHUNK) {
                send_output(&mut stream, STDERR, chunk).await?;
            }
            eprint!("{message}");
            -1
        }
    };
    stream.write_u8(EXIT).await?;
    stream.write_i32(code).await?;
    Ok(code)
}

async fn write_command_header(out: &mut (impl AsyncWrite + Unpin), script: &str) -> io::Result<()> {
    let body = script.trim_end_matches(['\r', '\n']);
    if body.is_empty() {
        return Ok(());
    }
    out.write_all(COMMAND_PREFIX.as_bytes()).await?;
    out.write_all(body.as_bytes()).await?;
    out.write_all(COMMAND_SEPARATOR.as_bytes()).await?;
    out.flush().await
}

async fn send_output(
    writer: &mut (impl AsyncWrite + Unpin),
    channel: u8,
    bytes: &[u8],
) -> io::Result<()> {
    writer.write_u8(channel).await?;
    writer.write_u16(bytes.len() as u16).await?;
    writer.write_all(bytes).await
}

async fn execute(
    stream: &mut UnixStream,
    request: Request,
    mut out: impl AsyncWrite + Unpin,
    mut err: impl AsyncWrite + Unpin,
) -> io::Result<Option<i32>> {
    let mut cmd = AsyncCommand::new("bash");
    cmd.arg("-c")
        .arg(request.script)
        .env_clear()
        .envs(
            request
                .env
                .into_iter()
                .map(|(k, v)| (OsString::from_vec(k), OsString::from_vec(v))),
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    for key in TERMINAL_VARS {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let mut interrupt = signal(SignalKind::interrupt())?;
    let mut hangup = signal(SignalKind::hangup())?;
    let mut terminate = signal(SignalKind::terminate())?;
    let mut child = cmd.spawn()?;
    let mut stdout = child
        .stdout
        .take()
        .ok_or_else(|| io::Error::other("missing Bash stdout"))?;
    let mut stderr = child
        .stderr
        .take()
        .ok_or_else(|| io::Error::other("missing Bash stderr"))?;
    let mut child = ChildGuard::new(child);
    let (mut control, mut writer) = stream.split();
    let run = async {
        let (mut a, mut b) = ([0; CHUNK], [0; CHUNK]);
        let (mut stdout_open, mut stderr_open) = (true, true);
        while stdout_open || stderr_open {
            let (channel, bytes) = tokio::select! {
                n = stdout.read(&mut a), if stdout_open => (STDOUT, &a[..n?]),
                n = stderr.read(&mut b), if stderr_open => (STDERR, &b[..n?]),
            };
            if bytes.is_empty() {
                if channel == STDOUT {
                    stdout_open = false;
                } else {
                    stderr_open = false;
                }
                continue;
            }
            send_output(&mut writer, channel, bytes).await?;
            if channel == STDOUT {
                out.write_all(bytes).await?;
            } else {
                err.write_all(bytes).await?;
            }
        }
        out.flush().await?;
        err.flush().await?;
        Ok::<_, io::Error>(child.status().await?.code().unwrap_or(-1))
    };
    tokio::select! {
        result = run => return result.map(Some),
        _ = control.read_u8() => {},
        _ = interrupt.recv() => {},
        _ = hangup.recv() => {},
        _ = terminate.recv() => {},
    }
    child.kill_and_reap().await;
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use rustix::io::Errno;
    use rustix::process::{Pid, test_kill_process};
    use test_case::test_case;
    use tokio::io::{AsyncReadExt, AsyncWriteExt, sink};
    use tokio::net::UnixStream;
    use tokio::time::timeout;

    use super::{EXIT, RPC_TIMEOUT, Request, STDOUT, execute, receive, write_command_header};

    #[test_case("cargo test", "$ cargo test\n\n" ; "single_line")]
    #[test_case("set -e\necho hi\n\r\n", "$ set -e\necho hi\n\n" ; "multiline_trims_trailing_newlines")]
    #[test_case("", "" ; "empty_script_writes_nothing")]
    #[tokio::test]
    async fn writes_command_header_to_terminal(script: &str, expected: &str) {
        let mut out = Vec::new();
        write_command_header(&mut out, script).await.unwrap();
        assert_eq!(out, expected.as_bytes());
    }

    #[tokio::test]
    async fn disconnect_stops_a_silent_bash_job() {
        let (mut parent, mut worker) = UnixStream::pair().unwrap();
        let request = Request::new(
            "printf '%s' $$; exec sleep 60".into(),
            String::new(),
            &Command::new("bash"),
        );
        let task =
            tokio::spawn(
                async move { execute(&mut worker, request, sink(), sink()).await.unwrap() },
            );
        timeout(RPC_TIMEOUT, async {
            assert_eq!(parent.read_u8().await.unwrap(), STDOUT);
            let mut pid = vec![0; parent.read_u16().await.unwrap() as usize];
            parent.read_exact(&mut pid).await.unwrap();
            let pid = Pid::from_raw(String::from_utf8(pid).unwrap().parse().unwrap()).unwrap();
            drop(parent);
            assert_eq!(task.await.unwrap(), None);
            assert_eq!(test_kill_process(pid), Err(Errno::SRCH));
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn mirrors_streams_without_line_or_encoding_changes() {
        const SCRIPT: &str = "printf '%s' \"$MAKI_BASH_TEST\"; printf '\\377' >&2; exit 7";
        let mut command = Command::new("bash");
        command.env("MAKI_BASH_TEST", "no newline");
        command.env_remove("HOME");
        let request = Request::new(SCRIPT.to_owned(), String::new(), &command);
        assert!(!request.env.iter().any(|(key, _)| key == b"HOME"));
        let (mut parent, mut worker) = UnixStream::pair().unwrap();
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let (mut terminal_out, mut terminal_err) = (Vec::new(), Vec::new());
        let work = async {
            let code = execute(&mut worker, request, &mut terminal_out, &mut terminal_err)
                .await
                .unwrap()
                .unwrap();
            worker.write_u8(EXIT).await.unwrap();
            worker.write_i32(code).await.unwrap();
        };
        let (result, ()) = tokio::join!(receive(&mut parent, &mut out, &mut err), work);
        assert_eq!(result.unwrap(), 7);
        assert_eq!(out, b"no newline");
        assert_eq!(err, [0xff]);
        assert_eq!((out, err), (terminal_out, terminal_err));
    }
}
