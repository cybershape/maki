use std::collections::HashSet;
use std::fs;
use std::io::ErrorKind;
use std::path::Path;
use std::time::Duration;

use crate::SessionMailbox;
use crate::session::StoredSession;
use maki_providers::{ContentBlock, Message, TaskEnd};
use maki_storage::atomic_write;
use maki_storage::id::MakiId;
use maki_storage::paths::{session_data_dir, state_dir};
use maki_storage::sessions::{SessionClaim, SessionError};
use serde::{Deserialize, Serialize};

use super::{Core, Document, WAIT_TIMEOUT, key, retry_rpc};

const WORKERS: &str = "herdr-workers";
const SUBSCRIPTION_INTERVAL: Duration = Duration::from_secs(30);

#[derive(Serialize, Deserialize)]
pub(crate) struct WorkerMarker {
    call: String,
    owner: MakiId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parent: Option<String>,
}

/// The filename is both the Core document base and the stable terminal name.
/// No provider or plugin supplied path component reaches the filesystem.
pub fn mark_worker(
    session: MakiId,
    call: &str,
    base: &str,
    owner: MakiId,
    parent: Option<&str>,
) -> Result<(), String> {
    let dir = state_dir().map_err(|e| e.to_string())?;
    let marker = WorkerMarker {
        call: call.to_owned(),
        owner,
        parent: parent.map(str::to_owned),
    };
    marker.write(&session_data_dir(&dir, session), session, base)?;
    if let Ok(mailbox) = SessionMailbox::open(session) {
        mailbox.retain_worker_receipt(parent.unwrap_or(call));
    }
    Ok(())
}

/// Retire markers only after the snapshot carrying the answer is durable.
pub fn persist_session(claim: &SessionClaim, session: &StoredSession) -> Result<(), SessionError> {
    claim.persist(session)?;
    prune_workers(
        &claim.data_dir(),
        session.id,
        &session.meta.pending_background,
        session.messages(),
    );
    Ok(())
}

fn prune_workers(data_dir: &Path, session: MakiId, pending: &[String], history: &[Message]) {
    let dir = data_dir.join(WORKERS);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == ErrorKind::NotFound => return,
        Err(e) => {
            tracing::warn!(%session, error=%e, "cannot list worker markers");
            return;
        }
    };
    let mut entries = entries.peekable();
    if entries.peek().is_none() {
        return;
    }
    let settled: HashSet<_> = history
        .iter()
        .filter_map(Message::settles)
        .map(|s| s.task.as_str())
        .collect();
    let results: HashSet<_> = history
        .iter()
        .flat_map(|msg| &msg.content)
        .filter_map(|block| match block {
            ContentBlock::ToolResult { tool_use_id, .. } => Some(tool_use_id.as_str()),
            _ => None,
        })
        .collect();
    let mailbox = SessionMailbox::open(session).ok();
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(marker) = fs::read(&path)
            .ok()
            .and_then(|b| serde_json::from_slice::<WorkerMarker>(&b).ok())
        else {
            continue;
        };
        if entry.file_name().to_str() != Some(&key(&session.to_string(), &marker.call)) {
            continue;
        }
        let id = marker.parent.as_ref().unwrap_or(&marker.call);
        // A call that stayed in the foreground, or whose task_stop took the answer, has no pending receipt.
        if settled.contains(id.as_str()) || (results.contains(id.as_str()) && !pending.contains(id))
        {
            if let Err(error) = fs::remove_file(path) {
                tracing::warn!(%session, %id, %error, "cannot remove worker marker");
            }
            if let Some(mailbox) = &mailbox {
                mailbox.saved_worker_receipt(id);
            }
        }
    }
}

impl WorkerMarker {
    fn write(&self, data_dir: &Path, session: MakiId, base: &str) -> Result<(), String> {
        if self.call.is_empty()
            || self
                .parent
                .as_deref()
                .is_some_and(|p| p.is_empty() || p == self.call)
            || key(&session.to_string(), &self.call) != base
        {
            return Err("invalid Herdr worker identity".into());
        }
        let dir = data_dir.join(WORKERS);
        fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let data = serde_json::to_vec(self).map_err(|e| e.to_string())?;
        atomic_write(&dir.join(base), &data).map_err(|e| e.to_string())
    }

    pub(crate) fn read(
        data_dir: &Path,
        session: MakiId,
        call: &str,
    ) -> Result<Option<Self>, String> {
        let path = data_dir.join(WORKERS).join(key(&session.to_string(), call));
        let bytes = match fs::read(path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            other => other.map_err(|e| e.to_string())?,
        };
        let marker: Self = serde_json::from_slice(&bytes).map_err(|e| e.to_string())?;
        if marker.call != call || marker.parent.as_deref() == Some(call) {
            return Err("Herdr worker marker call id mismatch".into());
        }
        Ok(Some(marker))
    }

    pub(crate) fn belongs_to_batch(&self, batch: &str) -> bool {
        self.parent.as_deref() == Some(batch)
    }

    pub(crate) fn top_level(&self) -> bool {
        self.parent.is_none()
    }

    async fn wait_result(&self, core: &Core, base: &str, name: &str) -> Result<Document, String> {
        let doc = core.get(name).await?;
        if doc.version > 0 {
            return Ok(doc);
        }
        let owner = self.owner.to_string();
        let Some(id) = core.owned_terminal(base, &owner).await? else {
            return core.result_after_exit(name, 0).await;
        };
        loop {
            match core.wait_worker(name, &id, SUBSCRIPTION_INTERVAL).await {
                Err(e) if e == WAIT_TIMEOUT => continue,
                result => return result,
            }
        }
    }

    pub(crate) async fn result(
        &self,
        core: &Core,
        session: MakiId,
    ) -> Result<(TaskEnd, String), String> {
        let base = key(&session.to_string(), &self.call);
        let name = format!("{base}-r");
        let Document { value, .. } = retry_rpc(|| async {
            let doc = self.wait_result(core, &base, &name).await?;
            core.read_result(&base, doc).await
        })
        .await?;
        #[derive(Deserialize)]
        struct ResultBody {
            call_id: String,
            end: TaskEnd,
            llm_output: String,
        }
        let body: ResultBody =
            serde_json::from_value(value).map_err(|e| format!("invalid worker result: {e}"))?;
        if body.call_id != self.call || body.end == TaskEnd::Lost {
            return Err("invalid worker result identity or status".into());
        }
        Ok((body.end, body.llm_output))
    }
}

#[cfg(test)]
mod tests {
    use maki_providers::{ContentBlock, Message, TaskEnd};
    use maki_storage::id::MakiId;
    use maki_storage::sessions::SessionClaim;
    use tempfile::tempdir;
    use test_case::test_case;

    use super::{WorkerMarker, persist_session};
    use crate::herdr::key;
    use crate::session::StoredSession;
    use crate::{BackgroundNotice, SessionMailbox};

    const CALL: &str = "call_finch";
    const ANSWER: &str = "recovered answer";
    const BATCH: &str = "call_batch";

    #[test_case("", None ; "empty_call")]
    #[test_case(CALL, Some("") ; "empty_batch")]
    #[test_case(CALL, Some(CALL) ; "self_parent")]
    fn rejects_invalid_worker_identity(call: &str, parent: Option<&str>) {
        let tmp = tempdir().unwrap();
        let session = MakiId::generate();
        let marker = WorkerMarker {
            call: call.into(),
            owner: MakiId::generate(),
            parent: parent.map(str::to_owned),
        };
        assert!(
            marker
                .write(tmp.path(), session, &key(&session.to_string(), call))
                .is_err()
        );
        assert!(marker.write(tmp.path(), session, "../escape").is_err());
        assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
    }

    #[test]
    fn opaque_provider_id_never_becomes_a_path() {
        let tmp = tempdir().unwrap();
        let session = MakiId::generate();
        let id = r"../alias\call";
        let marker = WorkerMarker {
            call: id.into(),
            owner: MakiId::generate(),
            parent: None,
        };
        assert!(marker.write(tmp.path(), session, id).is_err());
        let base = key(&session.to_string(), id);
        marker.write(tmp.path(), session, &base).unwrap();
        let recovered = WorkerMarker::read(tmp.path(), session, id)
            .unwrap()
            .unwrap();
        assert_eq!(recovered.call, id);
        assert!(tmp.path().join(super::WORKERS).join(base).is_file());
        assert!(!tmp.path().join("alias").exists());
    }

    #[test_case(None ; "foreground_task")]
    #[test_case(Some(BATCH) ; "foreground_batch")]
    fn foreground_worker_never_creates_a_receipt(parent: Option<&str>) {
        let tmp = tempdir().unwrap();
        let mut stored = StoredSession::new("model", "/test");
        let claim = SessionClaim::acquire_in(stored.id, tmp.path()).unwrap();
        let receipt = parent.unwrap_or(CALL);
        let marker = WorkerMarker {
            call: CALL.into(),
            owner: MakiId::generate(),
            parent: parent.map(str::to_owned),
        };
        marker
            .write(
                &claim.data_dir(),
                stored.id,
                &key(&stored.id.to_string(), CALL),
            )
            .unwrap();
        let mailbox = SessionMailbox::register(stored.id);
        mailbox.retain_worker_receipt(receipt);
        assert!(mailbox.checkpoint_receipts().is_empty());
        stored.push_message(Message {
            content: vec![ContentBlock::tool_result(receipt, ANSWER, false)].into(),
            ..Default::default()
        });
        persist_session(&claim, &stored).unwrap();
        assert!(
            WorkerMarker::read(&claim.data_dir(), stored.id, CALL)
                .unwrap()
                .is_none()
        );
    }

    #[test_case(None ; "direct_task")]
    #[test_case(Some(BATCH) ; "nested_task")]
    fn keeps_marker_across_delivery_until_settlement_reaches_disk(parent: Option<&str>) {
        let tmp = tempdir().unwrap();
        let mut stored = StoredSession::new("model", "/test");
        let claim = SessionClaim::acquire_in(stored.id, tmp.path()).unwrap();
        let dir = claim.data_dir();
        let receipt = parent.unwrap_or(CALL);
        let marker = WorkerMarker {
            call: CALL.into(),
            owner: MakiId::generate(),
            parent: parent.map(str::to_owned),
        };
        marker
            .write(&dir, stored.id, &key(&stored.id.to_string(), CALL))
            .unwrap();
        let exists = || {
            WorkerMarker::read(&dir, claim.id(), CALL)
                .unwrap()
                .is_some()
        };
        let mailbox = SessionMailbox::register(stored.id);
        mailbox.retain_worker_receipt(receipt);
        assert!(mailbox.checkpoint_receipts().is_empty());
        mailbox.track(receipt);
        assert_eq!(mailbox.checkpoint_receipts(), [receipt]);
        stored.push_message(Message {
            receipts: vec![receipt.into()],
            ..Default::default()
        });
        mailbox.settle(
            receipt,
            Some(BackgroundNotice {
                text: ANSWER.into(),
                display: None,
                wake: true,
                end: TaskEnd::Finished,
                markdown: true,
            }),
        );
        assert!(mailbox.claim_wake());
        let answer = mailbox.drain().pop().unwrap();
        assert!(mailbox.unsettled().is_empty());
        stored.meta.pending_background = mailbox.checkpoint_receipts();
        assert_eq!(stored.meta.pending_background, [receipt]);
        persist_session(&claim, &stored).unwrap();
        assert!(exists());
        let wrong_claim = SessionClaim::acquire_in(MakiId::generate(), tmp.path()).unwrap();
        stored.push_message(answer);
        stored.meta.pending_background.clear();
        assert!(persist_session(&wrong_claim, &stored).is_err());
        assert!(exists());
        persist_session(&claim, &stored).unwrap();
        assert!(!exists());
        assert!(mailbox.checkpoint_receipts().is_empty());
        mailbox.restore_background(&[receipt.into()], stored.messages(), &dir);
        assert!(mailbox.drain().is_empty());
    }
}
