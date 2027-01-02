//! Local Herdr Core generation 1 JSON-RPC, in newline-delimited mode.

#[cfg(unix)]
pub mod bash;
mod launch_env;
mod result;

#[cfg(unix)]
pub use launch_env::apply_launch_env;

mod recovery;
pub(crate) use recovery::WorkerMarker;
pub use recovery::{mark_worker, persist_session};

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::OnceLock;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
#[cfg(unix)]
use tokio::net::UnixStream;
use tokio::process::{Child, Command};
use tokio::time::{sleep, timeout};

const RETRY_DELAY: Duration = Duration::from_millis(100);
const READ_RETRIES: usize = 2;
const RPC_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_LINE: u64 = 2 * 1024 * 1024;
const GENERATION: u32 = 1;
const KEY_BYTES: usize = 13;
const TAB_LABELS: [&str; 2] = ["herdr.space", "herdr.tab"];
const TERMINAL_ID: &str = "HC_TERMINAL_ID";
pub const WAIT_TIMEOUT: &str = "timeout";
static NO_PLUGINS: OnceLock<bool> = OnceLock::new();

pub async fn retry_rpc<T, F: Future<Output = Result<T, String>>>(
    mut read: impl FnMut() -> F,
) -> Result<T, String> {
    for _ in 0..READ_RETRIES {
        match read().await {
            Err(err) if err != WAIT_TIMEOUT => sleep(RETRY_DELAY).await,
            result => return result,
        }
    }
    read().await
}

pub fn set_no_plugins(disabled: bool) {
    let _ = NO_PLUGINS.set(disabled);
}

pub fn no_plugins() -> bool {
    NO_PLUGINS.get().copied().unwrap_or(false)
}

pub fn key(session_id: &str, call_id: &str) -> String {
    let hash = Sha256::new()
        .chain_update((session_id.len() as u64).to_be_bytes())
        .chain_update(session_id)
        .chain_update(call_id)
        .finalize();
    hex(&hash[..KEY_BYTES])
}

fn hex(bytes: &[u8]) -> String {
    let mut key = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut key, "{byte:02x}").expect("writing to a String");
    }
    key
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Document {
    pub value: Value,
    pub version: u64,
}

enum LaunchKind {
    Agent,
    #[cfg(unix)]
    Bash,
    Pane,
}

#[derive(Debug, Default)]
pub struct LaunchConfig {
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    pub name: Option<String>,
    pub env: BTreeMap<String, String>,
    pub labels: BTreeMap<String, String>,
}

#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    #[error("{0}")]
    Failed(String),
    #[error("{0}")]
    Rpc(String),
}

impl From<String> for LaunchError {
    fn from(message: String) -> Self {
        Self::Failed(message)
    }
}

#[derive(Clone, Debug)]
pub struct Core {
    #[cfg(unix)]
    socket: Option<PathBuf>,
}

impl Core {
    pub fn discover() -> Self {
        Self {
            #[cfg(unix)]
            socket: ["HC_SOCKET", "HC_TERMINAL_SOCKET"]
                .into_iter()
                .filter_map(env::var_os)
                .find(|s| !s.is_empty())
                .map(PathBuf::from),
        }
    }

    async fn connect(&self) -> Result<Connection, String> {
        #[cfg(unix)]
        if let Some(path) = &self.socket {
            let stream = UnixStream::connect(path)
                .await
                .map_err(|e| format!("Herdr Core socket {}: {e}", path.display()))?;
            let (rx, tx) = stream.into_split();
            return Connection::hello(rx, tx, None).await;
        }
        // Core owns config, session selection, startup and Windows pipe discovery.
        let mut child = Command::new("hc")
            .arg("connect")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| format!("hc connect: {e}"))?;
        let rx = child.stdout.take().ok_or("hc connect: missing stdout")?;
        let tx = child.stdin.take().ok_or("hc connect: missing stdin")?;
        Connection::hello(rx, tx, Some(child)).await
    }

    async fn rpc<T: DeserializeOwned>(&self, method: &str, params: Value) -> Result<T, String> {
        timeout(RPC_TIMEOUT, async {
            self.connect().await?.request(method, params).await
        })
        .await
        .map_err(|_| format!("{method}: Core RPC timed out"))?
    }

    pub async fn get(&self, name: &str) -> Result<Document, String> {
        self.rpc("doc.get", json!({"name": name})).await
    }

    pub async fn set(&self, name: &str, version: u64, value: &Value) -> Result<u64, String> {
        #[derive(Deserialize)]
        struct Written {
            version: u64,
        }
        let doc: Written = self
            .rpc(
                "doc.set",
                json!({"name": name,"version": version,"value": value}),
            )
            .await?;
        Ok(doc.version)
    }

    pub async fn wait(
        &self,
        name: &str,
        version: u64,
        duration: Duration,
    ) -> Result<Document, String> {
        self.wait_document(name, version, duration, None).await
    }

    pub async fn wait_worker(
        &self,
        result: &str,
        terminal: &str,
        duration: Duration,
    ) -> Result<Document, String> {
        self.wait_document(result, 0, duration, Some(terminal))
            .await
    }

    async fn wait_document(
        &self,
        name: &str,
        version: u64,
        duration: Duration,
        terminal: Option<&str>,
    ) -> Result<Document, String> {
        let mut waiting_for_event = false;
        timeout(duration, async {
            let mut events = timeout(RPC_TIMEOUT, self.connect())
                .await
                .map_err(|_| "Core connection timed out")??;
            let subscription = timeout(
                RPC_TIMEOUT,
                events.request::<Value>(
                    "events.subscribe",
                    json!({"docs":[name], "terminal": terminal}),
                ),
            )
            .await
            .map_err(|_| "Core subscription timed out")?;
            match subscription {
                Err(error) if terminal.is_some() && error == "not_found" => {
                    return self.result_after_exit(name, version).await;
                }
                Err(error) => return Err(error),
                Ok(_) => (),
            }
            // Subscribe before reading: a write during doc.get is already queued.
            loop {
                let doc = self.get(name).await?;
                if doc.version != version {
                    return Ok(doc);
                }
                if let Some(id) = terminal {
                    match self.state(id).await {
                        Ok(state) if state == "live" => (),
                        Ok(_) => return self.result_after_exit(name, version).await,
                        Err(error) if error == "not_found" => {
                            return self.result_after_exit(name, version).await;
                        }
                        Err(error) => return Err(error),
                    }
                }
                loop {
                    waiting_for_event = true;
                    let msg = events.read().await?;
                    waiting_for_event = false;
                    match msg["method"].as_str() {
                        Some("missed") => break,
                        Some("event")
                            if matches!(
                                msg["params"]["type"].as_str(),
                                Some("doc" | "missed" | "finished" | "lost" | "removed")
                            ) =>
                        {
                            break;
                        }
                        Some(_) => (),
                        None => return Err("invalid Core event notification".into()),
                    }
                }
            }
        })
        .await
        .map_err(|_| {
            if terminal.is_some() && !waiting_for_event {
                "Core worker subscription timed out"
            } else {
                WAIT_TIMEOUT
            }
            .to_owned()
        })?
    }

    async fn result_after_exit(&self, name: &str, version: u64) -> Result<Document, String> {
        let last = self.get(name).await?;
        if last.version == version {
            Err("worker exited without publishing its result".into())
        } else {
            Ok(last)
        }
    }

    pub async fn launch(&self, config: LaunchConfig) -> Result<String, LaunchError> {
        self.launch_terminal(config, LaunchKind::Agent).await
    }

    pub async fn launch_in_tab(&self, args: Vec<String>) -> Result<String, LaunchError> {
        #[derive(Deserialize)]
        struct Terminal {
            labels: BTreeMap<String, String>,
        }
        let id = env::var(TERMINAL_ID)
            .ok()
            .filter(|id| !id.is_empty())
            .ok_or_else(|| format!("missing {TERMINAL_ID}"))?;
        let Terminal { mut labels } = self
            .rpc("terminal.get", json!({"terminal": id}))
            .await
            .map_err(LaunchError::Rpc)?;
        labels.retain(|key, value| TAB_LABELS.contains(&key.as_str()) && !value.is_empty());
        if labels.len() != TAB_LABELS.len() {
            return Err(LaunchError::Failed(format!(
                "Herdr terminal {id} has no space or tab"
            )));
        }
        self.launch_terminal(
            LaunchConfig {
                args,
                labels,
                ..LaunchConfig::default()
            },
            LaunchKind::Pane,
        )
        .await
    }

    async fn launch_terminal(
        &self,
        config: LaunchConfig,
        kind: LaunchKind,
    ) -> Result<String, LaunchError> {
        #[derive(Deserialize)]
        struct Started {
            address: String,
        }
        let exe = env::current_exe().map_err(|e| format!("current Maki executable: {e}"))?;
        let exe = exe
            .into_os_string()
            .into_string()
            .map_err(|_| "current Maki executable path is not UTF-8".to_owned())?;
        let cwd = match config.cwd {
            Some(p) => p,
            None => env::current_dir().map_err(|e| e.to_string())?,
        };
        if !cwd.is_absolute() {
            return Err(LaunchError::Failed("launch cwd must be absolute".into()));
        }
        let cwd = cwd
            .to_str()
            .ok_or_else(|| "launch cwd is not UTF-8".to_owned())?;
        let mut argv = vec![exe];
        argv.extend(config.args);
        let agent = matches!(kind, LaunchKind::Agent);
        let worker_env = if agent {
            launch_env::prepare(&argv, config.env)
                .map_err(|e| format!("Core worker environment: {e}"))?
        } else {
            launch_env::Handoff {
                env: config.env,
                delivery: None,
            }
        };
        let params = json!({
            "argv": argv,
            "cwd": cwd,
            "env": worker_env.env,
            "labels": config.labels,
            "name": config.name,
            "caller": env::var(TERMINAL_ID).ok(),
            "no_parent": matches!(kind, LaunchKind::Pane),
            "outlive_parent": agent,
            "no_notify": true,
            "wait": false,
        });
        let started: Started = self
            .rpc("terminal.run", params)
            .await
            .map_err(LaunchError::Rpc)?;
        if let Some(delivery) = worker_env.delivery
            && let Err(error) = delivery
                .await
                .map_err(io::Error::other)
                .and_then(|result| result)
        {
            let id = &started.address;
            let mut message = format!("could not deliver Core worker environment to {id}: {error}");
            if let Err(error) = self.kill(id).await {
                message.push_str(&format!("; stopping terminal {id}: {error}"));
            }
            return Err(LaunchError::Failed(message));
        }
        Ok(started.address)
    }

    pub async fn state(&self, id: &str) -> Result<String, String> {
        #[derive(Deserialize)]
        struct Terminal {
            state: String,
        }
        let terminal: Terminal = self.rpc("terminal.get", json!({"terminal":id})).await?;
        Ok(terminal.state)
    }

    pub async fn owned_terminal(
        &self,
        name: &str,
        launch_owner: &str,
    ) -> Result<Option<String>, String> {
        #[derive(Deserialize)]
        struct Terminal {
            address: String,
            name: Option<String>,
            #[serde(default)]
            labels: BTreeMap<String, String>,
        }
        let terminal: Terminal = match self.rpc("terminal.get", json!({"terminal":name})).await {
            Err(e) if e == "not_found" => return Ok(None),
            result => result?,
        };
        Ok((terminal.name.as_deref() == Some(name)
            && terminal
                .labels
                .get("maki.launch_owner")
                .is_some_and(|owner| owner == launch_owner))
        .then_some(terminal.address))
    }

    pub async fn kill(&self, id: &str) -> Result<(), String> {
        self.rpc::<Value>("terminal.kill", json!({"terminal":id}))
            .await?;
        Ok(())
    }
}

struct Connection {
    rx: BufReader<Box<dyn AsyncRead + Send + Unpin>>,
    tx: Box<dyn AsyncWrite + Send + Unpin>,
    _relay: Option<Child>,
    id: u32,
}

impl Connection {
    async fn hello(
        rx: impl AsyncRead + Send + Unpin + 'static,
        tx: impl AsyncWrite + Send + Unpin + 'static,
        relay: Option<Child>,
    ) -> Result<Self, String> {
        let mut conn = Self {
            rx: BufReader::new(Box::new(rx)),
            tx: Box::new(tx),
            _relay: relay,
            id: 0,
        };
        let hello: Value = conn
            .request("hello", json!({"generation": GENERATION, "framed":false}))
            .await?;
        if hello["generation"] != GENERATION || hello["framed"] != false {
            return Err("incompatible Core handshake".into());
        }
        Ok(conn)
    }

    async fn read(&mut self) -> Result<Value, String> {
        let mut bytes = Vec::new();
        (&mut self.rx)
            .take(MAX_LINE)
            .read_until(b'\n', &mut bytes)
            .await
            .map_err(|e| e.to_string())?;
        if bytes.last() != Some(&b'\n') {
            return Err("incomplete or oversized Core response".into());
        }
        serde_json::from_slice(&bytes).map_err(|e| format!("invalid Core response: {e}"))
    }

    async fn request<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<T, String> {
        self.id += 1;
        let mut line = serde_json::to_vec(
            &json!({"jsonrpc":"2.0","id":self.id,"method":method,"params":params}),
        )
        .map_err(|e| e.to_string())?;
        line.push(b'\n');
        self.tx.write_all(&line).await.map_err(|e| e.to_string())?;
        self.tx.flush().await.map_err(|e| e.to_string())?;
        let mut msg = self.read().await?;
        if msg["id"] != self.id || msg["jsonrpc"] != "2.0" {
            return Err(format!("{method}: invalid Core response id or protocol"));
        }
        if let Some(error) = msg.get("error") {
            if let Some(kind) = error["data"]["kind"].as_str() {
                // Only an idle local subscription uses the retry-forever timeout sentinel.
                if kind == WAIT_TIMEOUT {
                    return Err(format!("{method}: Core RPC timed out"));
                }
                return Err(kind.to_owned());
            }
            return Err(format!("{method}: {error}"));
        }
        let result = msg
            .get_mut("result")
            .ok_or_else(|| format!("{method}: missing Core result"))?
            .take();
        serde_json::from_value(result).map_err(|e| format!("{method}: invalid Core result: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use std::io::Cursor;
    use tokio::io::{BufReader, sink};

    use super::{Connection, READ_RETRIES, WAIT_TIMEOUT, retry_rpc};

    #[tokio::test]
    async fn remote_timeout_retries_then_returns_an_error() {
        const METHOD: &str = "events.subscribe";
        let response = json!({"id":1,"jsonrpc":"2.0","error":{"data":{"kind":WAIT_TIMEOUT}}})
            .to_string()
            + "\n";
        let mut attempts = 0;
        let error = retry_rpc(|| {
            attempts += 1;
            let mut connection = Connection {
                rx: BufReader::new(Box::new(Cursor::new(response.clone().into_bytes()))),
                tx: Box::new(sink()),
                _relay: None,
                id: 0,
            };
            async move { connection.request::<Value>(METHOD, json!({})).await }
        })
        .await
        .unwrap_err();
        assert_eq!(attempts, READ_RETRIES + 1);
        assert_eq!(error, format!("{METHOD}: Core RPC timed out"));
    }
}
