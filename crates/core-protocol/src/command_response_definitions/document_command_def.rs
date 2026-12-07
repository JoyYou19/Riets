use crate::command_response_definitions::{Command, ResponseData, parse_json_command};
//from abstract http text to our commands, useful for complex commands like search, retrieve....
use crate::command_response_helpers::escape_json_text;
use crate::document_out::DocumentOut;
use crate::errors::CorelamoError;
use indexmap::IndexMap;
use serde::Deserialize;
use simd_json::{OwnedValue, json};






#[derive(Deserialize)]
pub struct AnalyzeRequest {
    #[serde(default)]
    pub options: AnalyzeOptions,
    pub docs: serde_json::Value,
}

#[derive(Deserialize, Default)]
pub struct AnalyzeOptions {
    #[serde(default = "default_true")]
    pub full: bool,
}

const fn default_true() -> bool {
    true
}

/// A request body that is a JSON array of document ids: `retrieve` and `delete`.
#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct DocumentIds {
    pub ids: Vec<String>,
}

impl Command for DocumentIds {}

pub struct RetrieveResponse {
    documents: Vec<(String, Vec<u8>)>,
    not_found: Vec<String>,
    skipped: Vec<String>,
}

impl RetrieveResponse {
    #[must_use]
    pub const fn new(
        documents: Vec<(String, Vec<u8>)>,
        not_found: Vec<String>,
        skipped: Vec<String>,
    ) -> Self {
        Self {
            documents,
            not_found,
            skipped,
        }
    }
}

impl ResponseData for RetrieveResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let docs = self
            .documents
            .iter()
            .map(|(id, bytes)| {
                let mut buf = bytes.clone();
                let data: OwnedValue = simd_json::from_slice(&mut buf).map_err(|e| {
                    CorelamoError::Internal(format!(
                        "stored document '{id}' is not valid JSON (corruption): {e}"
                    ))
                })?;

                Ok(simd_json::json!({
                    "id": id,
                    "data": data
                }))
            })
            .collect::<Result<Vec<OwnedValue>, CorelamoError>>()?;

        Ok(simd_json::json!({
            "documents": docs,
            "not_found": self.not_found,
            "skipped_ids": self.skipped,
        }))
    }
}


#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LookupCommand {
    pub ids: Vec<String>,
    pub return_fields: Option<IndexMap<String, bool>>,
}

impl Command for LookupCommand {}
pub struct LookupResponse {
    pub docs: Vec<(String, DocumentOut)>,
    pub not_found: Vec<String>,
    strip_id: Option<String>,
}

impl LookupResponse {
    #[must_use]
    pub const fn new(
        docs: Vec<(String, DocumentOut)>,
        not_found: Vec<String>,
        id_field: Option<String>,
    ) -> Self {
        Self {
            docs,
            not_found,
            strip_id: id_field,
        }
    }
}

impl ResponseData for LookupResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        let documents: Vec<OwnedValue> = self
            .docs
            .iter()
            .map(|(id, doc)| {
                let data = doc.value()?;
                Ok(json!({ "id": id, "data": data }))
            })
            .collect::<Result<_, CorelamoError>>()?;
        Ok(json!({ "documents": documents, "not_found": self.not_found }))
    }

    fn to_raw_json(&self) -> Option<Vec<u8>> {
        if self.strip_id.is_some() {
            return None;
        }
        let mut out = Vec::with_capacity(self.docs.len().saturating_mul(64) + 32);
        out.extend_from_slice(b"{\"documents\":[");
        for (i, (id, doc)) in self.docs.iter().enumerate() {
            let bytes = doc.raw_bytes()?;
            if i > 0 {
                out.push(b',');
            }
            out.extend_from_slice(b"{\"id\":\"");
            out.extend_from_slice(escape_json_text(id).as_bytes());
            out.extend_from_slice(b"\",\"data\":");
            out.extend_from_slice(bytes);
            out.push(b'}');
        }
        out.extend_from_slice(b"],\"not_found\":[");
        for (i, id) in self.not_found.iter().enumerate() {
            if i > 0 {
                out.push(b',');
            }
            out.push(b'"');
            out.extend_from_slice(escape_json_text(id).as_bytes());
            out.push(b'"');
        }
        out.extend_from_slice(b"]}");
        Some(out)
    }
}
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PartialReplaceItem {
    pub id: String,
    pub patch: OwnedValue,
}

#[derive(Debug, Deserialize)]
#[serde(transparent)]
pub struct PartialReplaceCommand {
    pub items: Vec<PartialReplaceItem>,
}

impl Command for PartialReplaceCommand {
    fn from_json(body: &str) -> Result<Self, CorelamoError> {
        // Go through the shared fancy-error path first...
        let cmd: Self = parse_json_command(body)?;

        // ...then layer this command's own semantic validation on top.
        if cmd.items.is_empty() {
            return Err(CorelamoError::InvalidData(
                "partial-replace requires at least one document".into(),
            ));
        }

        Ok(cmd)
    }
}