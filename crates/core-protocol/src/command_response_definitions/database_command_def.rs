use crate::command_response_definitions::{Command, ResponseData};
use crate::errors::CorelamoError;
use serde::Deserialize;
use simd_json::{OwnedValue, json};






#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GetLogsRequest {
    pub date: Option<String>,
    pub max_lines: Option<usize>,
}

impl Command for GetLogsRequest {}

pub struct LoginResponse {
    pub token: String,
}
impl ResponseData for LoginResponse {
    fn to_json(&self) -> Result<OwnedValue, CorelamoError> {
        Ok(json!({"token":self.token}))
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenameDatabaseRequest {
    pub name: String,
}

impl Command for RenameDatabaseRequest {}

#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CreateDatabaseRequest {
    pub shard_count: Option<u16>,
}

impl Command for CreateDatabaseRequest {}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TimingsRequest {
    pub categories: Option<Vec<String>>,
    pub file: Option<String>,
}

impl Command for TimingsRequest {}
