use std::collections::BTreeMap;
use std::env;
use std::io;

use maki_config::env_var_refs;
use maki_config::providers::{ProvidersConfig, base_url_env_var, resolve_api_key_env};
use maki_providers::spec::ProviderRegistry;
use tokio::task::JoinHandle;

const LOCATION_VARS: &[&str] = &[
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_STATE_HOME",
    "XDG_DATA_HOME",
    "XDG_CACHE_HOME",
    "XDG_RUNTIME_DIR",
];

type Overrides = BTreeMap<String, Option<String>>;

fn inherit(values: &mut Overrides, name: &str) -> io::Result<()> {
    if !name.is_empty() {
        let value = match env::var(name) {
            Ok(value) => Some(value),
            Err(env::VarError::NotPresent) => None,
            Err(env::VarError::NotUnicode(_)) => {
                return Err(io::Error::other(format!(
                    "worker environment {name} is not UTF-8"
                )));
            }
        };
        values.insert(name.to_owned(), value);
    }
    Ok(())
}

pub(super) struct Handoff {
    pub env: BTreeMap<String, String>,
    pub delivery: Option<JoinHandle<io::Result<()>>>,
}

pub(super) fn prepare(args: &[String], explicit: BTreeMap<String, String>) -> io::Result<Handoff> {
    let mut values = Overrides::new();
    for spec in ProviderRegistry::all() {
        inherit(&mut values, spec.api_key_env)?;
        inherit(&mut values, &base_url_env_var(spec.slug))?;
    }
    for (slug, def) in ProvidersConfig::load_or_default().providers {
        if ProviderRegistry::get(&slug).is_none() {
            inherit(&mut values, &resolve_api_key_env(&slug, Some(&def)))?;
            inherit(&mut values, &base_url_env_var(&slug))?;
        }
        for var in def.headers.values().flat_map(|value| env_var_refs(value)) {
            inherit(&mut values, var)?;
        }
    }
    values.extend(
        explicit
            .into_iter()
            .map(|(name, value)| (name, Some(value))),
    );
    #[cfg(unix)]
    {
        for name in LOCATION_VARS {
            if !values.contains_key(*name) {
                inherit(&mut values, name)?;
            }
        }
        unix::serve(args, values)
    }
    #[cfg(not(unix))]
    {
        let _ = args;
        if values.values().any(Option::is_some) {
            return Err(io::Error::other(
                "private Core environment handoff requires Unix. Use stored provider credentials and provider configuration, or run Maki outside Herdr Core",
            ));
        }
        Ok(Handoff {
            env: LOCATION_VARS
                .iter()
                .filter_map(|&name| env::var(name).ok().map(|v| (name.to_owned(), v)))
                .collect(),
            delivery: None,
        })
    }
}

#[cfg(unix)]
pub use unix::apply_launch_env;

#[cfg(unix)]
mod unix {
    use std::collections::BTreeMap;
    use std::env;
    use std::fs::{self, Permissions};
    use std::io;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::Command;

    use rustix::process::geteuid;
    use sha2::{Digest, Sha256};
    use tempfile::Builder;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{UnixListener, UnixStream};
    use tokio::time::timeout;

    use super::{Handoff, Overrides};
    use crate::herdr::RPC_TIMEOUT;

    const SOCKET_ENV: &str = "MAKI_HERDR_LAUNCH_SOCKET";
    const PRIVATE_MODE: u32 = 0o700;
    const SOCKET: &str = "env.sock";

    fn fingerprint(args: impl Iterator<Item = impl AsRef<[u8]>>) -> [u8; 32] {
        let mut hash = Sha256::new();
        for arg in args {
            let bytes = arg.as_ref();
            hash.update((bytes.len() as u64).to_be_bytes());
            hash.update(bytes);
        }
        hash.finalize().into()
    }

    pub(super) fn serve(args: &[String], values: Overrides) -> io::Result<Handoff> {
        let dir = Builder::new()
            .permissions(Permissions::from_mode(PRIVATE_MODE))
            .tempdir()?;
        let path = dir.path().join(SOCKET);
        let listener = UnixListener::bind(&path)?;
        let path = path
            .into_os_string()
            .into_string()
            .map_err(|_| io::Error::other("worker socket path is not UTF-8"))?;
        let expected = fingerprint(args.iter());
        let payload = serde_json::to_vec(&values)?;
        // A lost terminal.run reply can still leave a live worker. Its handoff
        // outlives the RPC future, but only until the launch timeout.
        let delivery = tokio::spawn(async move {
            let _dir = dir;
            timeout(RPC_TIMEOUT, async {
                let (mut stream, _) = listener.accept().await?;
                let mut actual = [0; 32];
                stream.read_exact(&mut actual).await?;
                if stream.peer_cred()?.uid() != geteuid().as_raw() || actual != expected {
                    return Err(io::Error::other("unexpected worker"));
                }
                stream.write_all(&payload).await
            })
            .await?
        });
        Ok(Handoff {
            env: BTreeMap::from([(SOCKET_ENV.to_owned(), path)]),
            delivery: Some(delivery),
        })
    }

    pub async fn apply_launch_env() -> io::Result<()> {
        let Some(path) = env::var_os(SOCKET_ENV).map(PathBuf::from) else {
            return Ok(());
        };
        if env::var_os("HC_TERMINAL_ID").is_none() || env::var_os("HC_TERMINAL_SOCKET").is_none() {
            return Ok(());
        }
        let dir = path
            .parent()
            .ok_or_else(|| io::Error::other("invalid worker socket"))?;
        let meta = fs::symlink_metadata(dir)?;
        if !path.is_absolute()
            || !meta.is_dir()
            || meta.uid() != geteuid().as_raw()
            || meta.mode() & 0o777 != PRIVATE_MODE
        {
            return Err(io::Error::other(
                "worker socket requires a private directory",
            ));
        }
        let exe = env::current_exe()?;
        let args = env::args_os().skip(1).collect::<Vec<_>>();
        let identity = fingerprint(
            std::iter::once(exe.as_os_str())
                .chain(args.iter().map(|arg| arg.as_os_str()))
                .map(|arg| arg.as_encoded_bytes()),
        );
        let values: Overrides = timeout(RPC_TIMEOUT, async {
            let mut stream = UnixStream::connect(path).await?;
            if stream.peer_cred()?.uid() != geteuid().as_raw() {
                return Err(io::Error::other("unexpected worker environment sender"));
            }
            stream.write_all(&identity).await?;
            let mut data = Vec::new();
            stream.read_to_end(&mut data).await?;
            serde_json::from_slice(&data)
                .map_err(|_| io::Error::other("invalid worker environment"))
        })
        .await??;
        let mut cmd = Command::new(exe);
        cmd.args(args);
        for (key, value) in values {
            match value {
                Some(val) => cmd.env(key, val),
                None => cmd.env_remove(key),
            };
        }
        Err(cmd.env_remove(SOCKET_ENV).exec())
    }
}
