use std::path::Path;

use futures::stream::{FuturesUnordered, StreamExt};
use maki_providers::{ContentBlock, Message, TaskAnswer, TaskEnd};
use maki_storage::id::MakiId;

use super::{BackgroundNotice, NOTICE_BODY_SEP, SessionMailbox, TaskLabel, notice, receipt_tag};
use crate::herdr::{Core, WorkerMarker};

const BATCH: &str = "batch";
const TASK: &str = "task";
const RUNNING: &str = "Still running in the background, each reports back as it finishes:";
const LOST_CHILD: &str = "No recoverable Core worker for this operation at parent restart.";

struct Child {
    label: TaskLabel,
    task: Option<String>,
    worker: Option<WorkerMarker>,
}

impl Child {
    fn from_line(line: &str) -> Option<Self> {
        let line = line.strip_prefix("- ")?;
        let (label, name) = line.split_once(": ").unwrap_or((line, ""));
        let (tool, task) = match label.split_once(" (task ") {
            Some((tool, task)) => {
                let task = task.strip_suffix(')')?;
                task.strip_prefix("session-")?.parse::<MakiId>().ok()?;
                (tool, Some(task.to_owned()))
            }
            None => (label, None),
        };
        Some(Self {
            label: TaskLabel::new(tool, Some(name)),
            task,
            worker: None,
        })
    }

    fn matches_part(&self, batch: &str, head: &str, end: TaskEnd) -> bool {
        let id = self.task.as_deref().unwrap_or(batch);
        notice(&self.label, id, end, end, "")
            .0
            .strip_suffix(NOTICE_BODY_SEP)
            == Some(head)
    }
}

pub(super) struct Recovery {
    pending: Vec<Child>,
    unsuccessful: usize,
}

impl Recovery {
    pub(super) fn from_history(
        data_dir: &Path,
        session: MakiId,
        id: &str,
        history: &[Message],
    ) -> Option<Self> {
        let (_, _, input) = history
            .iter()
            .flat_map(Message::tool_uses)
            .find(|&(call, tool, _)| call == id && tool == BATCH)?;
        let mut tools = input
            .get("tool_calls")?
            .as_array()?
            .iter()
            .filter_map(|entry| {
                let name = entry.get("tool")?.as_str()?;
                Some(name.strip_prefix("functions.").unwrap_or(name))
            });
        let receipt = history
            .iter()
            .filter(|msg| msg.receipts.iter().any(|call| call == id))
            .flat_map(|msg| &msg.content)
            .find_map(|block| match block {
                ContentBlock::ToolResult {
                    tool_use_id,
                    content,
                    ..
                } if tool_use_id == id => Some(content),
                _ => None,
            })?;
        let (body, suffix) = receipt.rsplit_once("\n\n")?;
        if !suffix.contains(&format!("{}. ", receipt_tag(id))) {
            return None;
        }
        // Only the final running list is owed. Earlier sections contain arbitrary tool output.
        let running = body
            .rsplit("\n\n")
            .next()?
            .strip_prefix(RUNNING)?
            .strip_prefix('\n')?;
        let mut pending = Vec::new();
        for line in running.lines() {
            let mut child = Child::from_line(line)?;
            if !tools.any(|tool| tool == child.label.tool) {
                return None;
            }
            if let Some(task) = &child.task {
                if pending
                    .iter()
                    .any(|c: &Child| c.task.as_ref() == Some(task))
                {
                    return None;
                }
                if child.label.tool == TASK {
                    child.worker = match WorkerMarker::read(data_dir, session, task) {
                        Ok(marker) => marker.filter(|m| m.belongs_to_batch(id)),
                        Err(error) => {
                            tracing::warn!(batch = id, task, %error, "cannot read batch child marker");
                            None
                        }
                    };
                }
            }
            pending.push(child);
        }
        if !pending.iter().any(|c| c.worker.is_some()) {
            return None;
        }
        let mut unsuccessful = 0;
        for msg in history {
            if let Some(TaskAnswer::Part(part)) = &msg.answers
                && part.task == id
            {
                let (head, _) = msg.first_text_content()?.split_once(NOTICE_BODY_SEP)?;
                // Identical non-task children are indistinguishable; consume one per landed part.
                let index = pending
                    .iter()
                    .position(|child| child.matches_part(id, head, part.end))?;
                pending.remove(index);
                unsuccessful += usize::from(part.end != TaskEnd::Finished);
            }
        }
        Some(Self {
            pending,
            unsuccessful,
        })
    }

    pub(super) async fn run(self, mailbox: SessionMailbox, id: String) {
        let core = Core::discover();
        let session = mailbox.session_id();
        let mut unsuccessful = self.unsuccessful;
        let mut results: FuturesUnordered<_> = self
            .pending
            .into_iter()
            .map(|child| {
                let core = &core;
                async move {
                    let (end, output) = match &child.worker {
                        Some(worker) => worker
                            .result(core, session)
                            .await
                            .unwrap_or_else(|error| (TaskEnd::Lost, error)),
                        None => (TaskEnd::Lost, LOST_CHILD.to_owned()),
                    };
                    (child, end, output)
                }
            })
            .collect();
        while let Some((child, end, output)) = results.next().await {
            let named = child.task.as_deref().unwrap_or(&id);
            let (text, display) = notice(&child.label, named, end, end, &output);
            if !mailbox.report_part(
                &id,
                BackgroundNotice {
                    text,
                    display: Some(&display),
                    wake: true,
                    end,
                    markdown: child.worker.is_some() && end == TaskEnd::Finished,
                },
            ) {
                return;
            }
            unsuccessful += usize::from(end != TaskEnd::Finished);
        }
        let (end, summary) = if unsuccessful == 0 {
            (
                TaskEnd::Finished,
                "All outstanding batch operations finished.".to_owned(),
            )
        } else {
            (
                TaskEnd::Failed,
                format!(
                    "{unsuccessful} outstanding batch operation(s) failed, were cancelled, or were lost."
                ),
            )
        };
        let (text, display) = notice(&TaskLabel::new(BATCH, None), &id, end, end, &summary);
        mailbox.settle(
            &id,
            Some(BackgroundNotice {
                text,
                display: Some(&display),
                wake: true,
                end,
                markdown: false,
            }),
        );
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use maki_providers::{ContentBlock, Message, TaskAnswer, TaskEnd, TaskSettled};
    use maki_storage::id::MakiId;
    use serde_json::json;
    use tempfile::tempdir;
    use test_case::test_case;

    use super::{BATCH, RUNNING, Recovery};
    use crate::{SessionMailbox, herdr::key};

    const ID: &str = "batch-call";
    const OTHER: &str = "other-batch";
    const CHILD_RESULT: &str = "already delivered";

    fn history(task: &str) -> Vec<Message> {
        let calls = json!({"tool_calls":[{"tool":"read"},{"tool":"functions.task"},{"tool":"bash"},{"tool":"bash"}]});
        let receipt = format!(
            "## read\n{RUNNING}\n- task (task {task}): fake\n\n{RUNNING}\n- task (task {task}): Finch\n- bash: probe\n- bash: probe\n\nMoved to the background by the user (task {ID}). Its result arrives as a message."
        );
        vec![
            Message {
                content: vec![ContentBlock::tool_use(ID, BATCH, calls)].into(),
                ..Message::default()
            },
            Message {
                receipts: vec![ID.into()],
                content: vec![ContentBlock::tool_result(ID, receipt, false)].into(),
                ..Message::default()
            },
        ]
    }

    #[test_case(None, false ; "builtin_only")]
    #[test_case(Some(OTHER), false ; "marker_from_another_batch")]
    #[test_case(Some(ID), true ; "consume_delivered_parts_once")]
    #[tokio::test]
    async fn accepts_only_its_workers_and_skips_landed_parts(parent: Option<&str>, accepts: bool) {
        let tmp = tempdir().unwrap();
        let session = MakiId::generate();
        let task = format!("session-{}", MakiId::generate());
        if let Some(parent) = parent {
            let dir = tmp.path().join("herdr-workers");
            fs::create_dir(&dir).unwrap();
            let marker = json!({"call":task, "owner":MakiId::generate(), "parent":parent});
            fs::write(
                dir.join(key(&session.to_string(), &task)),
                marker.to_string(),
            )
            .unwrap();
        }
        let mut history = history(&task);
        for (batch, tool, id, name) in [
            (OTHER, "bash", ID, "probe"),
            (ID, "task", task.as_str(), "Finch"),
            (ID, "bash", ID, "probe"),
        ] {
            let mut part = Message::observation(format!(
                "Background {tool} {id} ({name}) finished:\n\n{CHILD_RESULT}"
            ));
            part.answers = Some(TaskAnswer::Part(TaskSettled {
                task: batch.into(),
                end: TaskEnd::Finished,
            }));
            history.push(part);
        }
        let recovery = Recovery::from_history(tmp.path(), session, ID, &history);
        assert_eq!(recovery.is_some(), accepts);
        if let Some(recovery) = recovery {
            assert_eq!(recovery.pending.len(), 1);
            assert_eq!(recovery.pending[0].label.tool, "bash");
            let mailbox = SessionMailbox::register(session);
            assert!(mailbox.track(ID));
            recovery.run(mailbox.clone(), ID.into()).await;
            let notices = mailbox.drain();
            let [part, summary] = notices.as_slice() else {
                panic!("unexpected notices: {notices:?}");
            };
            assert!(part.settles().is_none());
            assert_eq!(part.answered().unwrap().end, TaskEnd::Lost);
            assert_eq!(summary.settles().unwrap().end, TaskEnd::Failed);
            assert!(!summary.first_text_content().unwrap().contains(CHILD_RESULT));
        }
    }
}
