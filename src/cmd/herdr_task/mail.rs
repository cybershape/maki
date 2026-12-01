use std::collections::VecDeque;
use std::mem;
use std::time::Duration;

use color_eyre::Result;
use color_eyre::eyre::{bail, eyre};
use maki_agent::herdr::{Core, Document, WAIT_TIMEOUT};
use maki_agent::{
    AgentInput, AgentMode, Cutter, Delivery, EndReason, ImageSource, InputSource, SessionControl,
};
use maki_providers::{Message, RequestOptions};
use serde::{Deserialize, Serialize};
use serde_json::json;

const WAIT: Duration = Duration::from_secs(60);
const RECONNECT_DELAYS: [Duration; 3] = [
    Duration::from_millis(100),
    Duration::from_millis(500),
    Duration::from_secs(2),
];

#[derive(Deserialize, Default)]
struct Inbox {
    ack: u64,
    events: Vec<Input>,
}

#[derive(Deserialize)]
struct Input {
    seq: u64,
    kind: Kind,
    #[serde(default)]
    text: String,
    #[serde(default)]
    images: Vec<ImageSource>,
    source: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Message,
    Interrupt,
    Stop,
}

#[derive(Serialize)]
struct Report {
    seq: u64,
    kind: &'static str,
    text: String,
}

pub(super) struct Mail {
    inbox: Inbox,
    pub(super) input_version: u64,
    output_version: u64,
    ack: u64,
    sent: u64,
    reports: VecDeque<Report>,
    pub(super) stopped: bool,
    ready: bool,
    output_key: String,
    session_id: String,
    call_id: String,
}

impl Mail {
    pub(super) fn new(base: &str, session_id: String, call_id: String) -> Self {
        Self {
            inbox: Inbox::default(),
            input_version: 0,
            output_version: 0,
            ack: 0,
            sent: 0,
            reports: VecDeque::new(),
            stopped: false,
            ready: false,
            output_key: format!("{base}-o"),
            session_id,
            call_id,
        }
    }

    pub(super) fn receive(&mut self, doc: Document) -> Result<bool> {
        self.inbox = if doc.version == 0 {
            Inbox::default()
        } else {
            serde_json::from_value(doc.value)?
        };
        if self.inbox.ack > self.sent {
            bail!("parent acknowledged an unknown report");
        }
        let before = self.reports.len();
        self.reports.retain(|r| r.seq > self.inbox.ack);
        self.input_version = doc.version;
        Ok(before != self.reports.len())
    }

    pub(super) fn deliver(
        &mut self,
        control: &SessionControl,
        opts: RequestOptions,
        mode: &AgentMode,
    ) -> Result<bool> {
        let mut changed = !self.ready;
        self.ready = true;
        for input in mem::take(&mut self.inbox.events) {
            if input.seq <= self.ack {
                continue;
            }
            if input.seq != self.ack + 1 {
                bail!("missing parent message after sequence {}", self.ack);
            }
            match input.kind {
                Kind::Stop => {
                    control.end(EndReason::Stopped(Cutter::Parent));
                    self.stopped = true;
                }
                Kind::Message | Kind::Interrupt if !self.stopped => {
                    let source = match input.source.as_deref() {
                        Some("tui") => InputSource::Tui,
                        Some("acp") => InputSource::Acp,
                        Some("headless") => InputSource::Headless,
                        Some("plugin") | None => InputSource::Plugin,
                        Some(other) => bail!("unknown task input source {other}"),
                    };
                    let mut message = AgentInput::from_defaults(
                        input.text,
                        mode.clone(),
                        input.images,
                        Default::default(),
                        source,
                    );
                    message.thinking = opts.thinking;
                    message.fast = opts.fast;
                    let delivery = if matches!(input.kind, Kind::Interrupt) {
                        Delivery::Interrupt
                    } else {
                        Delivery::NextTurn
                    };
                    control.send(message, delivery)?;
                }
                _ => {}
            }
            self.ack = input.seq;
            changed = true;
        }
        Ok(changed)
    }

    pub(super) fn reports(&mut self, messages: Vec<Message>, prefix: &str) -> bool {
        let before = self.sent;
        for msg in messages {
            if let Some(text) = msg
                .first_text_content()
                .and_then(|s| s.strip_prefix(prefix))
            {
                self.sent += 1;
                self.reports.push_back(Report {
                    seq: self.sent,
                    kind: "report",
                    text: text.into(),
                });
            }
        }
        before != self.sent
    }

    pub(super) async fn publish(&mut self, core: &Core) -> Result<()> {
        let doc = json!({"session_id":self.session_id,"call_id":self.call_id,"ready":self.ready,"ack":self.ack,"events":self.reports});
        let mut delays = RECONNECT_DELAYS.iter();
        loop {
            match core.set(&self.output_key, self.output_version, &doc).await {
                Ok(version) => self.output_version = version,
                Err(error) => {
                    if let Ok(current) = core.get(&self.output_key).await
                        && current.version != self.output_version
                    {
                        if current.value != doc {
                            bail!("worker outbox changed concurrently");
                        }
                        self.output_version = current.version;
                        return Ok(());
                    }
                    let Some(delay) = delays.next() else {
                        return Err(eyre!(error));
                    };
                    tokio::time::sleep(*delay).await;
                    continue;
                }
            }
            return Ok(());
        }
    }
}

pub(super) async fn next(core: &Core, key: &str, version: u64) -> Result<Document> {
    let mut delays = RECONNECT_DELAYS.iter();
    loop {
        match core.wait(key, version, WAIT).await {
            Ok(doc) => return Ok(doc),
            Err(reason) if reason == WAIT_TIMEOUT => delays = RECONNECT_DELAYS.iter(),
            Err(e) => {
                let Some(delay) = delays.next() else {
                    return Err(eyre!(e));
                };
                tokio::time::sleep(*delay).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Mail;
    use maki_agent::herdr::Document;
    use maki_agent::{AgentMode, Cutter, EndReason, SessionControl};
    use maki_providers::Message;
    use serde_json::json;

    #[tokio::test]
    async fn repeated_delivery_after_ack_removes_only_acknowledged_reports() {
        const NAME: &str = "Lynx";
        const PREFIX: &str = "[Report from Lynx]\n";
        const GUIDANCE: &str = "read the log";
        let mut mail = Mail::new("task", "session".into(), NAME.into());
        let event = json!({"seq":1,"kind":"interrupt","text":GUIDANCE,"source":"tui"});
        let control = SessionControl::default();
        let mode = AgentMode::Plan("plan.md".into());
        mail.receive(Document {
            value: json!({"ack":0,"events":[event]}),
            version: 1,
        })
        .unwrap();
        assert!(mail.deliver(&control, Default::default(), &mode).unwrap());
        assert_eq!(control.texts(), [GUIDANCE]);
        let notices =
            ["first", "second"].map(|text| Message::observation(format!("{PREFIX}{text}")));
        assert!(mail.reports(notices.into(), PREFIX));
        assert!(
            mail.receive(Document {
                value: json!({"ack":1,"events":[event,{"seq":2,"kind":"stop"}]}),
                version: 2
            })
            .unwrap()
        );
        assert!(mail.deliver(&control, Default::default(), &mode).unwrap());
        assert_eq!(control.texts(), [GUIDANCE]);
        assert_eq!(control.next_delivery().await.0.mode, mode);
        assert_eq!(mail.ack, 2);
        assert_eq!(control.ended(), Some(EndReason::Stopped(Cutter::Parent)));
        assert_eq!(mail.reports.len(), 1);
        assert_eq!(mail.reports[0].text, "second");
    }
}
