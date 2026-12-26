use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::{Core, Document, hex, key, retry_rpc};
use crate::{RunLedger, RunTotals, TaskEnd};

const DOCUMENT_BYTES: usize = 1024 * 1024;
const CHUNK_BYTES: usize = DOCUMENT_BYTES / 8;

#[derive(Deserialize, Serialize)]
struct Chunks {
    bytes: usize,
    count: usize,
    sha256: String,
}

fn parts(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if text.is_empty() {
            return None;
        }
        let boundary = text.floor_char_boundary(CHUNK_BYTES.min(text.len()));
        let (part, rest) = text.split_at(boundary);
        text = rest;
        Some(part)
    })
}

fn part_key(base: &str, digest: &str, index: usize) -> String {
    key(base, &format!("{digest}/{index}"))
}

impl Document {
    pub fn book_usage(&self, call_id: &str, ledger: &RunLedger) -> Result<(), String> {
        if self.value["call_id"].as_str() != Some(call_id) {
            return Err("task usage belongs to a different call".into());
        }
        let totals = RunTotals::deserialize(&self.value["totals"])
            .map_err(|e| format!("missing or invalid worker usage: {e}"))?;
        ledger.add(totals.usage);
        Ok(())
    }
}

impl Core {
    async fn publish_once(&self, name: &str, value: &Value) -> Result<(), String> {
        retry_rpc(|| async {
            match self.set(name, 0, value).await {
                Ok(_) => Ok(()),
                Err(err) => {
                    if self.get(name).await.is_ok_and(|doc| doc.value == *value) {
                        Ok(())
                    } else {
                        Err(err)
                    }
                }
            }
        })
        .await
    }

    pub async fn publish_result(
        &self,
        base: &str,
        call_id: &str,
        end: TaskEnd,
        output: &str,
        totals: RunTotals,
    ) -> Result<(), String> {
        let mut value = json!({"call_id":call_id,"end":end,"totals":totals,"llm_output":output});
        if serde_json::to_vec(&value).map_err(|e| e.to_string())?.len() > DOCUMENT_BYTES {
            let manifest = self.publish_chunks(base, output).await?;
            value
                .as_object_mut()
                .ok_or("invalid task result")?
                .remove("llm_output");
            value["chunks"] = json!(manifest);
        }
        self.publish_once(&format!("{base}-r"), &value).await
    }

    async fn publish_chunks(&self, base: &str, text: &str) -> Result<Chunks, String> {
        let digest = hex(&Sha256::digest(text.as_bytes()));
        let mut count = 0;
        for (index, part) in parts(text).enumerate() {
            self.publish_once(
                &part_key(base, &digest, index),
                &Value::String(part.to_owned()),
            )
            .await?;
            count += 1;
        }
        Ok(Chunks {
            bytes: text.len(),
            count,
            sha256: digest,
        })
    }

    pub async fn publish_request(&self, base: &str, mut value: Value) -> Result<u64, String> {
        let name = format!("{base}-q");
        // The child adds its claim before executing the request.
        if serde_json::to_vec(&value).map_err(|e| e.to_string())?.len()
            + br#","claimed":true"#.len()
            > DOCUMENT_BYTES
        {
            let json = serde_json::to_string(&value).map_err(|e| e.to_string())?;
            let manifest = self.publish_chunks(base, &json).await?;
            value = json!({"session_id":value["session_id"], "call_id":value["call_id"], "chunks":manifest});
        }
        self.set(&name, 0, &value).await
    }

    pub async fn read_request(&self, base: &str, value: Value) -> Result<Value, String> {
        match value.get("chunks") {
            Some(manifest) => {
                let result: Value = serde_json::from_str(&self.read_chunks(base, manifest).await?)
                    .map_err(|e| e.to_string())?;
                if result["call_id"] != value["call_id"]
                    || result["session_id"] != value["session_id"]
                {
                    return Err("task request identity mismatch".into());
                }
                Ok(result)
            }
            None => Ok(value),
        }
    }

    pub async fn read_result(&self, base: &str, mut doc: Document) -> Result<Document, String> {
        let Some(manifest) = doc.value.get("chunks") else {
            return Ok(doc);
        };
        let output = self.read_chunks(base, manifest).await?;
        doc.value
            .as_object_mut()
            .ok_or("invalid task result")?
            .remove("chunks");
        doc.value["llm_output"] = Value::String(output);
        Ok(doc)
    }

    async fn read_chunks(&self, base: &str, manifest: &Value) -> Result<String, String> {
        let chunks: Chunks = serde_json::from_value(manifest.clone())
            .map_err(|e| format!("invalid task result manifest: {e}"))?;
        if chunks.bytes == 0
            || chunks.count < chunks.bytes.div_ceil(CHUNK_BYTES)
            || chunks.count > chunks.bytes.div_ceil(CHUNK_BYTES - 3)
            || chunks.sha256.len() != 64
            || !chunks.sha256.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err("invalid task result manifest".into());
        }
        let mut output = String::new();
        for index in 0..chunks.count {
            let chunk = self.get(&part_key(base, &chunks.sha256, index)).await?;
            let part = chunk
                .value
                .as_str()
                .ok_or_else(|| format!("missing task result chunk {index}"))?;
            if part.is_empty()
                || part.len() > CHUNK_BYTES
                || part.len() > chunks.bytes - output.len()
            {
                return Err(format!("invalid task result chunk {index}"));
            }
            output.try_reserve(part.len()).map_err(|e| e.to_string())?;
            output.push_str(part);
        }
        if output.len() != chunks.bytes || hex(&Sha256::digest(output.as_bytes())) != chunks.sha256
        {
            return Err("task result checksum mismatch".into());
        }
        Ok(output)
    }
}

#[cfg(test)]
mod tests {
    use maki_providers::TokenUsage;
    use serde_json::{Value, json};
    use test_case::test_case;

    use super::{CHUNK_BYTES, DOCUMENT_BYTES, Document, parts};
    use crate::{RunLedger, RunTotals};

    #[test_case("other", json!(RunTotals::default()); "different_call")]
    #[test_case("expected", Value::Null; "missing_totals")]
    #[test_case("expected", json!({}); "missing_usage")]
    fn invalid_worker_receipt_cannot_change_parent_spend(call_id: &str, totals: Value) {
        let ledger = RunLedger::default();
        let doc = Document {
            version: 1,
            value: json!({"call_id": call_id, "totals": totals}),
        };
        assert!(doc.book_usage("expected", &ledger).is_err());
        assert_eq!(ledger.totals().usage, TokenUsage::default());
    }

    #[test]
    fn legacy_worker_totals_keep_only_token_usage() {
        let usage = TokenUsage {
            input: 31,
            cache_read: 17,
            ..Default::default()
        };
        let legacy = json!({"usage": usage, "cost": 0.5, "list_cost": 1.0});
        let totals: RunTotals = serde_json::from_value(legacy).unwrap();
        assert_eq!(json!(totals), json!({"usage": usage}));
    }

    #[test_case("\u{0}"; "json_escape_expansion")]
    #[test_case("🦀漢"; "multibyte_boundaries")]
    fn chunks_fit_core_and_reconstruct(text: &str) {
        let source = text.repeat(CHUNK_BYTES + 1);
        let chunks: Vec<_> = parts(&source).collect();
        assert!(chunks.len() > 1);
        assert!(
            chunks
                .iter()
                .all(|part| serde_json::to_vec(part).unwrap().len() <= DOCUMENT_BYTES)
        );
        assert_eq!(chunks.concat(), source);
    }
}
