use lsp_types::{Range, TextDocumentPositionParams, request::Request};
use serde::{Deserialize, Serialize};

pub enum FlagsRequest {}

impl Request for FlagsRequest {
    type Params = TextDocumentPositionParams;
    type Result = Option<FlagInfo>;
    const METHOD: &'static str = "emmy/flags";
}

// Decimal strings preserve all 64 bits across JSON and JavaScript.
#[derive(Debug, Serialize, Deserialize)]
pub struct FlagInfo {
    pub range: Range,
    pub name: String,
    pub value: String,
    pub flags: Vec<FlagItem>,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct FlagItem {
    pub name: String,
    pub value: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}
