#[cfg(unix)]
use std::fs::Permissions;
use std::fs::{self, File, TryLockError};
use std::io;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use maki_storage::id::MakiId;
#[cfg(unix)]
use tempfile::Builder;
use tempfile::TempDir;

use crate::live_session::{BACKGROUND_PLAN_WRITE_DENIED, MailboxError};
use crate::tools::FileKey;

const BUILD: &str = "build";
const PLAN: &str = "plan";
#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;
const PARENT_MODE_PROTECTED: &str = "tasks cannot change the parent mode state";

/// The filename publishes the mode atomically. The lock proves the publisher
/// is alive even if it crashed and the temporary directory is still there.
pub(crate) struct ParentMode {
    _owner: File,
    dir: TempDir,
}

pub(crate) fn private_dir() -> io::Result<TempDir> {
    #[cfg(unix)]
    return Builder::new()
        .permissions(Permissions::from_mode(PRIVATE_DIR_MODE))
        .tempdir();
    #[cfg(not(unix))]
    TempDir::new()
}

impl ParentMode {
    pub(crate) fn new(planning: bool) -> io::Result<Self> {
        let dir = private_dir()?;
        let path = dir.path().join(if planning { PLAN } else { BUILD });
        let owner = File::create_new(path)?;
        owner.try_lock()?;
        Ok(Self { _owner: owner, dir })
    }

    pub(crate) fn path(&self) -> &Path {
        self.dir.path()
    }

    pub(crate) fn switch(&self, planning: bool) -> io::Result<()> {
        let (old, new) = if planning {
            (BUILD, PLAN)
        } else {
            (PLAN, BUILD)
        };
        fs::rename(self.path().join(old), self.path().join(new))
    }
}

pub(crate) fn write_block(chat: MakiId, dir: &Path, target: &FileKey) -> Option<String> {
    if target.as_path().starts_with(dir) {
        return Some(PARENT_MODE_PROTECTED.to_owned());
    }
    let held = |name| {
        File::open(dir.join(name))
            .is_ok_and(|file| matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)))
    };
    if held(BUILD) {
        None
    } else if held(PLAN) {
        Some(BACKGROUND_PLAN_WRITE_DENIED.to_owned())
    } else {
        Some(MailboxError::Session(chat).to_string())
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::io::{BufRead, BufReader, Write};
    use std::path::PathBuf;
    use std::process::{Command, Stdio};

    use super::{
        BACKGROUND_PLAN_WRITE_DENIED, BUILD, MailboxError, MakiId, PARENT_MODE_PROTECTED, PLAN,
        TempDir, io,
    };
    use crate::agent::tool_dispatch::silent_mutation_check;
    use crate::tools::BackgroundFor;
    use crate::tools::test_support::{stub_ctx, stub_seed};
    use crate::{AgentMode, AgentSeed, SessionMailbox};

    const FIXTURE: &str = "parent_mode::tests::publish_for_process_test";
    const READY: &str = "PARENT_MODE=";
    const TARGET: &str = "/tmp/parent-plan.md";
    const WRITE: &str = "write";

    #[test]
    #[ignore = "child of remote_write_tracks_switches_and_parent_death"]
    fn publish_for_process_test() {
        let id = MakiId::generate();
        let mailbox = SessionMailbox::register(id);
        let seed = mailbox.publish_seed(stub_seed(id));
        for line in io::stdin().lock().lines() {
            let mode = match line.unwrap().as_str() {
                BUILD => AgentMode::Build,
                PLAN => AgentMode::Plan(TARGET.into()),
                other => panic!("unexpected mode {other}"),
            };
            seed.set_chat_settings(Default::default(), &mode);
            println!(
                "{READY}{}",
                AgentSeed::share_parent_mode(id).unwrap().unwrap().display()
            );
        }
    }

    #[test]
    fn remote_write_tracks_switches_and_parent_death() {
        let tmp = TempDir::new().unwrap();
        let mut parent = Command::new(env::current_exe().unwrap())
            .args(["--exact", FIXTURE, "--ignored", "--nocapture"])
            .env("TMPDIR", tmp.path())
            .env("TMP", tmp.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut commands = parent.stdin.take().unwrap();
        let mut output = BufReader::new(parent.stdout.take().unwrap()).lines();
        let mut switch = |mode: &str| {
            writeln!(commands, "{mode}").unwrap();
            output
                .by_ref()
                .find_map(|line| {
                    let line = line.unwrap();
                    let (_, path) = line.split_once(READY)?;
                    Some(PathBuf::from(path))
                })
                .expect("publisher exited before confirming mode")
        };
        let dir = switch(BUILD);
        let chat = MakiId::generate();
        let mut ctx = stub_ctx(&AgentMode::Build);
        ctx.background_for = BackgroundFor::Remote {
            chat,
            parent_mode: dir.clone(),
        };
        let check = |target: &str| silent_mutation_check(&ctx, WRITE, target);
        assert_eq!(check(TARGET), Ok(()));
        assert_eq!(
            check(dir.join(BUILD).to_str().unwrap()),
            Err(PARENT_MODE_PROTECTED.to_owned())
        );
        assert_eq!(switch(PLAN), dir);
        assert_eq!(check(TARGET), Err(BACKGROUND_PLAN_WRITE_DENIED.to_owned()));
        assert_eq!(switch(BUILD), dir);
        assert_eq!(check(TARGET), Ok(()));
        parent.kill().unwrap();
        parent.wait().unwrap();
        assert!(dir.join(BUILD).exists());
        assert_eq!(check(TARGET), Err(MailboxError::Session(chat).to_string()));
    }
}
