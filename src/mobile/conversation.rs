use super::companion::Call;
use super::transport::Failure;
use anyhow::Result;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Request {}

pub(super) fn handle(_call: &Call<'_>, _request: Request) -> Result<Value> {
    Err(Failure::Unsupported.into())
}
