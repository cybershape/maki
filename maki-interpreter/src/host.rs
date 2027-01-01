//! What a sandbox script may ask the host for.

use serde_json::Value;

use crate::error::InterpreterError;

pub(crate) const OS_CALLS_DENIED: &str = "OS calls are not permitted";
pub(crate) const REMOVAL_UNSUPPORTED: &str =
    "removing or renaming files is not supported in the sandbox, use a shell command";
pub(crate) const HOST_TIME_EXCEEDED: &str =
    "time limit exceeded: sleeps and filesystem queries may add up to the script timeout at most";
/// Environment variables often hold secrets, and nobody approves what a script
/// reads, so it only sees these. The rest read as unset.
pub(crate) const ENV_ALLOWLIST: &[&str] = &[
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "PATH",
    "LANG",
    "TERM",
    "TMPDIR",
    "USERPROFILE",
    "USERNAME",
    "TEMP",
    "TMP",
];

pub struct FileWrite {
    pub path: String,
    pub content: String,
    pub append: bool,
}

pub struct DirCreate {
    pub path: String,
    pub parents: bool,
}

pub enum FileOp {
    Read(String),
    Write(FileWrite),
    /// May the script read metadata at this absolute path and list what is
    /// under it?
    Inspect(String),
    /// Always an absolute path that just passed `Inspect`.
    Mkdir(DirCreate),
}

pub struct PendingCall {
    pub call_id: u32,
    pub name: String,
    pub args: Vec<Value>,
    pub kwargs: Vec<(String, Value)>,
}

pub type AsyncResolver =
    Box<dyn Fn(Vec<PendingCall>) -> Result<Vec<(u32, Result<Value, String>)>, InterpreterError>>;

#[derive(Debug)]
pub struct InterpreterResult {
    pub output: Option<Value>,
    pub stdout: String,
}
