use crate::error::{Context, Result};
use serde::Serialize;

#[derive(Serialize)]
struct Discord<'a> {
    content: &'a str,
}

pub(super) fn body(text: &str) -> Result<Vec<u8>> {
    serde_json::to_vec(&Discord { content: text }).or_code("cannot encode Discord payload")
}
